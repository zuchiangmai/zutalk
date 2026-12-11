//! Non-blocking caption window state machine, lock-free geometry debouncer, and geometry clamping
//! (`P5.md` §3.4, `P5-03`).

use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::watch;
use zutalk::windows::{
    CAPTION_GEO_DEBOUNCE_MS, CAPTION_GEO_SUPPRESS_MS, CAPTION_MIN_SCREEN_OVERLAP_PX, CaptionGeo,
    CaptionWindowOp, CaptionWindowSpec, CaptionWindowTracker, DEFAULT_SELF_VIEW_HEIGHT_PT,
    DEFAULT_SELF_VIEW_WIDTH_PT, DisplayInfo, DisplaySleep, FORCE_HIDE_OPS, GeometrySample,
    MacCaptionPolicy, MacCollectionMode, MacWindowLevel, PowerPolicy, ScreenPoints,
    WIN_ES_CONTINUOUS, WIN_ES_DISPLAY_REQUIRED, WIN_ES_SYSTEM_REQUIRED, await_clean_exit_with,
    caffeinate_args, clamp_rect_to_screens, default_scene_frame_cocoa, macos_caption_policy,
    ops_place_window, physical_rect_to_cocoa_points, resolve_cocoa_frame, resolve_cocoa_position,
    run_display_sleep, run_geometry_saver, run_geometry_saver_guarded, run_power_guard_with,
    windows_execution_flags,
};
use zutalk_core::app::proto::{
    CAPTION_MAX_EXTENT_PX, CAPTION_MIN_HEIGHT_PX, CAPTION_MIN_WIDTH_PX, CaptionPrefs, CaptionScene,
    Command, Session, State, Status, VenuePhase, WindowRect,
};
use zutalk_core::rt::signal::Register;
use zutalk_core::rt::stats::Stats;
use zutalk_core::rt::supervise::Tree;

#[test]
fn tracker_diff_orders_fullscreen_geometry_and_show_cleanly() {
    let mut tracker = CaptionWindowTracker::new();

    // 1. Initial hidden state never emits a spurious Hide.
    let hidden = CaptionWindowSpec {
        shown: false,
        scene: CaptionScene::SelfView,
        top: false,
        always_on_top: false,
        click_through: false,
        fullscreen: false,
        geometry: None,
    };
    assert!(tracker.diff(hidden.clone()).is_empty());
    assert!(tracker.diff(hidden).is_empty());

    // 2. First show applies SetSize -> SetPosition -> SetIgnoreCursorEvents -> Show -> SetAlwaysOnTop.
    let self_rect = WindowRect { x: 120, y: 80, width: 900, height: 220 };
    let shown_self = CaptionWindowSpec {
        shown: true,
        scene: CaptionScene::SelfView,
        top: false,
        always_on_top: false,
        click_through: false,
        fullscreen: false,
        geometry: Some(self_rect),
    };
    assert_eq!(
        tracker.diff(shown_self.clone()),
        vec![
            CaptionWindowOp::SetSize { width: 900, height: 220 },
            CaptionWindowOp::SetPosition { x: 120, y: 80 },
            CaptionWindowOp::SetIgnoreCursorEvents(false),
            CaptionWindowOp::Show,
            CaptionWindowOp::SetAlwaysOnTop(false),
        ]
    );

    // 3. Repeating the exact same spec emits zero ops (prevents OS Moved/Resized feedback loop).
    assert!(tracker.diff(shown_self).is_empty());

    // 4. Switching to Stage fullscreen emits SetFullscreen(true) and skips SetSize/SetPosition.
    let stage_spec = CaptionWindowSpec {
        shown: true,
        scene: CaptionScene::Stage,
        top: false,
        always_on_top: false,
        click_through: false,
        fullscreen: true,
        geometry: Some(WindowRect { x: 10, y: 10, width: 800, height: 600 }),
    };
    assert_eq!(tracker.diff(stage_spec.clone()), vec![CaptionWindowOp::SetFullscreen(true)]);

    // Geometry change while staying fullscreen is ignored.
    let stage_geo_changed = CaptionWindowSpec {
        geometry: Some(WindowRect { x: 50, y: 50, width: 1000, height: 700 }),
        ..stage_spec
    };
    assert!(tracker.diff(stage_geo_changed).is_empty());

    // 5. Switching from Stage fullscreen to Band exits fullscreen first, then restores Band rect,
    //    always_on_top, and click_through.
    let band_rect = WindowRect { x: 0, y: 900, width: 1440, height: 140 };
    let band_spec = CaptionWindowSpec {
        shown: true,
        scene: CaptionScene::Band,
        top: true,
        always_on_top: true,
        click_through: true,
        fullscreen: false,
        geometry: Some(band_rect),
    };
    assert_eq!(
        tracker.diff(band_spec.clone()),
        vec![
            CaptionWindowOp::SetFullscreen(false),
            CaptionWindowOp::SetSize { width: 1440, height: 140 },
            CaptionWindowOp::SetPosition { x: 0, y: 900 },
            CaptionWindowOp::SetAlwaysOnTop(true),
            CaptionWindowOp::SetIgnoreCursorEvents(true),
        ]
    );

    // 6. Hiding from windowed Band emits only Hide.
    let hide_band = CaptionWindowSpec { shown: false, ..band_spec };
    assert_eq!(tracker.diff(hide_band), vec![CaptionWindowOp::Hide]);

    // 7. Showing directly into fullscreen Stage, then hiding exits fullscreen before Hide.
    let show_stage = CaptionWindowSpec {
        shown: true,
        scene: CaptionScene::Stage,
        top: false,
        always_on_top: false,
        click_through: false,
        fullscreen: true,
        geometry: Some(self_rect),
    };
    assert_eq!(
        tracker.diff(show_stage.clone()),
        vec![
            CaptionWindowOp::SetIgnoreCursorEvents(false),
            CaptionWindowOp::Show,
            CaptionWindowOp::SetFullscreen(true),
        ]
    );
    assert_eq!(
        tracker.diff(CaptionWindowSpec { shown: false, ..show_stage }),
        vec![CaptionWindowOp::SetFullscreen(false), CaptionWindowOp::Hide]
    );
}

#[test]
fn tracker_restores_default_frame_when_leaving_fullscreen_or_switching_unplaced_scenes() {
    let mut tracker = CaptionWindowTracker::new();

    // 1. First show into Stage fullscreen (`geometry: None`), then switch to SelfView (`geometry: None`):
    //    MUST emit `PlaceDefault { scene: SelfView, top: false }` so macOS shrinks back from maximized!
    let stage = CaptionWindowSpec {
        shown: true,
        scene: CaptionScene::Stage,
        top: false,
        always_on_top: false,
        click_through: false,
        fullscreen: true,
        geometry: None,
    };
    assert_eq!(
        tracker.diff(stage),
        vec![
            CaptionWindowOp::SetIgnoreCursorEvents(false),
            CaptionWindowOp::Show,
            CaptionWindowOp::SetFullscreen(true),
        ]
    );

    let unplaced_self = CaptionWindowSpec {
        shown: true,
        scene: CaptionScene::SelfView,
        top: false,
        always_on_top: true,
        click_through: false,
        fullscreen: false,
        geometry: None,
    };
    assert_eq!(
        tracker.diff(unplaced_self.clone()),
        vec![
            CaptionWindowOp::SetFullscreen(false),
            CaptionWindowOp::PlaceDefault { scene: CaptionScene::SelfView, top: false },
            CaptionWindowOp::SetAlwaysOnTop(true),
        ]
    );

    // 2. Switching from unplaced SelfView to unplaced Band (top: true) places the top banner natively.
    let unplaced_band_top = CaptionWindowSpec {
        shown: true,
        scene: CaptionScene::Band,
        top: true,
        always_on_top: true,
        click_through: false,
        fullscreen: false,
        geometry: None,
    };
    assert_eq!(
        tracker.diff(unplaced_band_top.clone()),
        vec![CaptionWindowOp::PlaceDefault { scene: CaptionScene::Band, top: true }]
    );

    // 3. Flipping Band edge from top -> bottom with `geometry: None` re-places the banner at bottom.
    let unplaced_band_bottom = CaptionWindowSpec { top: false, ..unplaced_band_top };
    assert_eq!(
        tracker.diff(unplaced_band_bottom.clone()),
        vec![CaptionWindowOp::PlaceDefault { scene: CaptionScene::Band, top: false }]
    );

    // 4. Resetting custom geometry back to `None` while visible re-applies default placement.
    let manual_band = CaptionWindowSpec {
        geometry: Some(WindowRect { x: 40, y: 80, width: 1200, height: 180 }),
        ..unplaced_band_bottom.clone()
    };
    let _ = tracker.diff(manual_band);
    assert_eq!(
        tracker.diff(unplaced_band_bottom),
        vec![CaptionWindowOp::PlaceDefault { scene: CaptionScene::Band, top: false }]
    );
}

#[test]
fn default_scene_frame_cocoa_handles_negative_origin_secondary_monitors_accurately() {
    // Secondary monitor arranged to the left and below primary in Cocoa points (bottom-left origin).
    let secondary = ScreenPoints { x: -1920.0, y: -240.0, width: 1920.0, height: 1055.0 };

    let self_frame = default_scene_frame_cocoa(secondary, CaptionScene::SelfView, false);
    assert_eq!(self_frame.width, DEFAULT_SELF_VIEW_WIDTH_PT);
    assert_eq!(self_frame.height, DEFAULT_SELF_VIEW_HEIGHT_PT);
    assert_eq!(self_frame.x, -1920.0 + (1920.0 - 900.0) * 0.5);
    assert_eq!(self_frame.y, -240.0 + 48.0);

    let band_top = default_scene_frame_cocoa(secondary, CaptionScene::Band, true);
    assert_eq!(band_top.x, -1920.0);
    assert_eq!(band_top.width, 1920.0);
    assert!((band_top.y + band_top.height - (-240.0 + 1055.0)).abs() < 1e-6);

    let band_bottom = default_scene_frame_cocoa(secondary, CaptionScene::Band, false);
    assert_eq!(band_bottom.x, -1920.0);
    assert_eq!(band_bottom.y, -240.0);
    assert_eq!(band_bottom.width, 1920.0);
    assert_eq!(band_bottom.height, band_top.height);

    let retina = physical_rect_to_cocoa_points(
        WindowRect { x: 200, y: 120, width: 1800, height: 440 },
        982.0,
        2.0,
    );
    assert_eq!(
        retina,
        ScreenPoints { x: 100.0, y: 982.0 - 60.0 - 220.0, width: 900.0, height: 220.0 }
    );

    let fallback_scale = physical_rect_to_cocoa_points(
        WindowRect { x: -300, y: 100, width: 900, height: 220 },
        1080.0,
        0.0,
    );
    assert_eq!(fallback_scale, ScreenPoints { x: -300.0, y: 760.0, width: 900.0, height: 220.0 });
}

#[tokio::test(start_paused = true)]
async fn geometry_saver_debounces_and_skips_while_fullscreen() {
    let state_reg = Register::new({
        let mut s = State { captions: true, ..State::default() };
        s.setup.caption = CaptionPrefs::default();
        s
    });
    let (geo_tx, geo_rx) = watch::channel::<Option<GeometrySample>>(None);
    let sent: Arc<Mutex<Vec<Command>>> = Arc::new(Mutex::new(Vec::new()));
    let sent_cb = sent.clone();

    let saver = tokio::spawn(run_geometry_saver(geo_rx, state_reg.read(), move |cmd| {
        sent_cb.lock().unwrap().push(cmd);
    }));
    tokio::task::yield_now().await;

    // Rapid burst of 5 move/resize events within 400 ms collapses into a single Command.
    for i in 0..5i32 {
        geo_tx.send_modify(|slot| {
            let s = slot.get_or_insert_with(Default::default);
            s.merge_move(100 + i * 20, 200 + i * 10);
            s.merge_resize(800 + (i as u32) * 40, 200 + (i as u32) * 10);
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(sent.lock().unwrap().is_empty(), "must not emit before debounce settles");

    tokio::time::sleep(Duration::from_millis(CAPTION_GEO_DEBOUNCE_MS + 10)).await;
    let expected = WindowRect { x: 180, y: 240, width: 960, height: 240 };
    assert_eq!(
        *sent.lock().unwrap(),
        vec![Command::CaptionGeometry { scene: CaptionScene::SelfView, rect: expected }]
    );

    // While fullscreen (`Stage`), move/resize events must NOT dispatch CaptionGeometry.
    state_reg.change(|cur| {
        let mut next = cur.clone();
        next.setup.caption.scene = CaptionScene::Stage;
        Some(next)
    });
    geo_tx.send_modify(|slot| {
        let s = slot.get_or_insert_with(Default::default);
        s.merge_move(0, 0);
        s.merge_resize(1920, 1080);
    });
    tokio::time::sleep(Duration::from_millis(CAPTION_GEO_DEBOUNCE_MS + 50)).await;
    assert_eq!(sent.lock().unwrap().len(), 1, "fullscreen geometry must not be persisted");

    // While hidden (`captions == false`), move/resize events must NOT dispatch CaptionGeometry.
    state_reg.change(|cur| {
        let mut next = cur.clone();
        next.setup.caption.scene = CaptionScene::Band;
        next.captions = false;
        Some(next)
    });
    geo_tx.send_modify(|slot| {
        let s = slot.get_or_insert_with(Default::default);
        s.merge_move(40, 60);
        s.merge_resize(1000, 160);
    });
    tokio::time::sleep(Duration::from_millis(CAPTION_GEO_DEBOUNCE_MS + 50)).await;
    assert_eq!(sent.lock().unwrap().len(), 1, "hidden window geometry must not be persisted");

    drop(geo_tx);
    saver.await.unwrap();
}

#[test]
fn window_rect_clamping_rejects_degenerate_dimensions() {
    let tiny = WindowRect { x: -999_999, y: 999_999, width: 0, height: 12 }.clamp();
    assert_eq!(
        tiny,
        WindowRect {
            x: -(CAPTION_MAX_EXTENT_PX as i32),
            y: CAPTION_MAX_EXTENT_PX as i32,
            width: CAPTION_MIN_WIDTH_PX,
            height: CAPTION_MIN_HEIGHT_PX,
        }
    );

    let huge = WindowRect { x: 50, y: -40, width: 999_999, height: 500_000 }.clamp();
    assert_eq!(
        huge,
        WindowRect { x: 50, y: -40, width: CAPTION_MAX_EXTENT_PX, height: CAPTION_MAX_EXTENT_PX }
    );

    let mut sample = GeometrySample::default();
    assert_eq!(sample.to_rect(), None);
    sample.merge_move(30, 40);
    assert_eq!(sample.to_rect(), None);
    sample.merge_resize(10, 10);
    assert_eq!(
        sample.to_rect(),
        Some(WindowRect {
            x: 30,
            y: 40,
            width: CAPTION_MIN_WIDTH_PX,
            height: CAPTION_MIN_HEIGHT_PX,
        })
    );
}

#[tokio::test]
async fn display_sleep_watcher_tracks_caption_visibility_and_releases_on_drop() {
    let mut guard = DisplaySleep::new();
    guard.set_active(false);
    drop(guard);

    let stats = Stats::new();
    let tree = Tree::root("shell_sleep_test", stats);
    let state_reg = Register::new(State { captions: false, ..State::default() });
    let handle = tokio::spawn(run_display_sleep(tree.clone(), state_reg.read()));
    tokio::task::yield_now().await;
    state_reg.change(|cur| Some(State { captions: false, ..cur.clone() }));
    state_reg.change(|cur| Some(State { captions: true, ..cur.clone() }));
    tokio::time::sleep(Duration::from_millis(20)).await;
    state_reg.change(|cur| Some(State { captions: false, ..cur.clone() }));
    drop(state_reg);
    handle.await.expect("display sleep watcher exits cleanly");
    tree.cancel();
}

#[test]
fn macos_caption_policy_never_orders_front_when_hidden_and_maps_all_eight_states() {
    // Hidden window (`currently_visible == false`) must NEVER call `orderFrontRegardless`,
    // regardless of `pinned` or `fullscreen` — otherwise AppKit maps a `"visible": false` window
    // onto the screen while `State.captions` remains `false`.
    for pinned in [false, true] {
        for fullscreen in [false, true] {
            let policy = macos_caption_policy(false, pinned, fullscreen);
            assert!(
                !policy.order_front,
                "hidden window must never order_front (pinned={pinned}, fullscreen={fullscreen}): {policy:?}"
            );
        }
    }

    assert_eq!(
        macos_caption_policy(true, false, true),
        MacCaptionPolicy {
            level: MacWindowLevel::Normal,
            collection: MacCollectionMode::ActiveSpaceAuxiliary,
            maximize_to_visible_frame: true,
            order_front: true,
        }
    );
    assert_eq!(
        macos_caption_policy(true, true, true),
        MacCaptionPolicy {
            level: MacWindowLevel::Floating,
            collection: MacCollectionMode::ActiveSpaceAuxiliary,
            maximize_to_visible_frame: true,
            order_front: true,
        }
    );

    // Visible + windowed + pinned (`always_on_top == true`): status level across all Spaces.
    assert_eq!(
        macos_caption_policy(true, true, false),
        MacCaptionPolicy {
            level: MacWindowLevel::Status,
            collection: MacCollectionMode::AllSpacesPinned,
            maximize_to_visible_frame: false,
            order_front: true,
        }
    );

    // Visible + windowed + unpinned (`always_on_top == false`): normal window level, no forced front.
    assert_eq!(
        macos_caption_policy(true, false, false),
        MacCaptionPolicy {
            level: MacWindowLevel::Normal,
            collection: MacCollectionMode::ActiveSpaceAuxiliary,
            maximize_to_visible_frame: false,
            order_front: false,
        }
    );
}

#[test]
fn tracker_leaving_fullscreen_always_restores_always_on_top_even_when_unpinned_and_exposes_force_hide()
 {
    let mut tracker = CaptionWindowTracker::new();

    let stage_unpinned = CaptionWindowSpec {
        shown: true,
        scene: CaptionScene::Stage,
        top: false,
        always_on_top: false,
        click_through: false,
        fullscreen: true,
        geometry: None,
    };
    let _ = tracker.diff(stage_unpinned);

    // Leaving Stage (`always_on_top: false`) into unpinned SelfView (`always_on_top: false`)
    // MUST still emit `SetAlwaysOnTop(false)` so macOS drops from `NSFloatingWindowLevel` back to
    // `NSNormalWindowLevel`.
    let self_unpinned = CaptionWindowSpec {
        shown: true,
        scene: CaptionScene::SelfView,
        top: false,
        always_on_top: false,
        click_through: false,
        fullscreen: false,
        geometry: None,
    };
    assert_eq!(
        tracker.diff(self_unpinned),
        vec![
            CaptionWindowOp::SetFullscreen(false),
            CaptionWindowOp::PlaceDefault { scene: CaptionScene::SelfView, top: false },
            CaptionWindowOp::SetAlwaysOnTop(false),
        ]
    );

    // Explicit close (`Command::Captions { show: false }` / `CloseRequested`) always executes
    // idempotent `[SetFullscreen(false), Hide]` even if `State.captions` was already `false`.
    assert_eq!(FORCE_HIDE_OPS, [CaptionWindowOp::SetFullscreen(false), CaptionWindowOp::Hide]);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_collection_behavior_never_combines_can_join_all_spaces_and_move_to_active_space() {
    use objc2_app_kit::NSWindowCollectionBehavior;

    fn assert_valid_space_bits(bits: NSWindowCollectionBehavior) {
        let both = bits.contains(NSWindowCollectionBehavior::CanJoinAllSpaces)
            && bits.contains(NSWindowCollectionBehavior::MoveToActiveSpace);
        assert!(!both, "conflicting AppKit collectionBehavior bits: {bits:?}");
    }

    fn apply_mac_ops(
        shown: &mut bool,
        behavior: &mut NSWindowCollectionBehavior,
        ops: &[CaptionWindowOp],
    ) {
        for op in ops {
            match *op {
                CaptionWindowOp::SetFullscreen(full) => {
                    let policy = macos_caption_policy(*shown, false, full);
                    *behavior = policy.collection.collection_behavior();
                    if policy.order_front {
                        *shown = true;
                    }
                }
                CaptionWindowOp::SetAlwaysOnTop(top) => {
                    let policy = macos_caption_policy(*shown, top, false);
                    *behavior = policy.collection.collection_behavior();
                    if policy.order_front {
                        *shown = true;
                    }
                }
                CaptionWindowOp::Show => *shown = true,
                CaptionWindowOp::Hide => *shown = false,
                CaptionWindowOp::PlaceDefault { .. }
                | CaptionWindowOp::SetSize { .. }
                | CaptionWindowOp::SetPosition { .. }
                | CaptionWindowOp::SetIgnoreCursorEvents(_) => {}
            }
            assert_valid_space_bits(*behavior);
        }
    }

    let mut tracker = CaptionWindowTracker::new();
    let mut shown = false;
    let mut behavior = NSWindowCollectionBehavior::empty();

    apply_mac_ops(&mut shown, &mut behavior, FORCE_HIDE_OPS);
    assert!(behavior.contains(NSWindowCollectionBehavior::MoveToActiveSpace));

    let pinned_self = CaptionWindowSpec {
        shown: true,
        scene: CaptionScene::SelfView,
        top: false,
        always_on_top: true,
        click_through: false,
        fullscreen: false,
        geometry: None,
    };
    let ops = tracker.diff(pinned_self.clone());
    apply_mac_ops(&mut shown, &mut behavior, &ops);
    assert_eq!(
        behavior,
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle
    );

    let hidden_self = CaptionWindowSpec { shown: false, ..pinned_self };
    let ops = tracker.diff(hidden_self);
    apply_mac_ops(&mut shown, &mut behavior, &ops);
    apply_mac_ops(&mut shown, &mut behavior, FORCE_HIDE_OPS);
    assert!(behavior.contains(NSWindowCollectionBehavior::MoveToActiveSpace));

    let pinned_band = CaptionWindowSpec {
        shown: true,
        scene: CaptionScene::Band,
        top: true,
        always_on_top: true,
        click_through: false,
        fullscreen: false,
        geometry: None,
    };
    let ops = tracker.diff(pinned_band.clone());
    apply_mac_ops(&mut shown, &mut behavior, &ops);
    assert_eq!(
        behavior,
        NSWindowCollectionBehavior::CanJoinAllSpaces
            | NSWindowCollectionBehavior::FullScreenAuxiliary
            | NSWindowCollectionBehavior::IgnoresCycle
    );

    let stage_full = CaptionWindowSpec {
        shown: true,
        scene: CaptionScene::Stage,
        top: false,
        always_on_top: false,
        click_through: false,
        fullscreen: true,
        geometry: None,
    };
    let ops = tracker.diff(stage_full);
    apply_mac_ops(&mut shown, &mut behavior, &ops);
    assert!(behavior.contains(NSWindowCollectionBehavior::MoveToActiveSpace));

    let ops = tracker.diff(pinned_band.clone());
    apply_mac_ops(&mut shown, &mut behavior, &ops);
    assert!(behavior.contains(NSWindowCollectionBehavior::CanJoinAllSpaces));

    let unpinned_band = CaptionWindowSpec { always_on_top: false, ..pinned_band.clone() };
    let ops = tracker.diff(unpinned_band);
    apply_mac_ops(&mut shown, &mut behavior, &ops);
    assert!(behavior.contains(NSWindowCollectionBehavior::MoveToActiveSpace));

    let ops = tracker.diff(pinned_band);
    apply_mac_ops(&mut shown, &mut behavior, &ops);
    assert!(behavior.contains(NSWindowCollectionBehavior::CanJoinAllSpaces));
}

#[test]
fn stage_fullscreen_never_enables_click_through_and_restores_on_exit() {
    let mut state = State { captions: true, ..State::default() };
    state.setup.caption.scene = CaptionScene::Stage;
    state.setup.caption.scenes.stage.click_through = true;
    let spec_from_state = CaptionWindowSpec::from_state(&state);
    assert!(!spec_from_state.click_through);
    assert!(spec_from_state.fullscreen);

    let mut tracker = CaptionWindowTracker::new();
    let direct_stage_click_through = CaptionWindowSpec {
        shown: true,
        scene: CaptionScene::Stage,
        top: false,
        always_on_top: false,
        click_through: true,
        fullscreen: true,
        geometry: None,
    };
    let show_ops = tracker.diff(direct_stage_click_through.clone());
    assert!(!show_ops.contains(&CaptionWindowOp::SetIgnoreCursorEvents(true)));
    assert!(show_ops.contains(&CaptionWindowOp::SetIgnoreCursorEvents(false)));

    let band_click_through = CaptionWindowSpec {
        shown: true,
        scene: CaptionScene::Band,
        top: true,
        always_on_top: true,
        click_through: true,
        fullscreen: false,
        geometry: None,
    };
    let exit_ops = tracker.diff(band_click_through.clone());
    assert!(exit_ops.contains(&CaptionWindowOp::SetIgnoreCursorEvents(true)));

    let enter_ops = tracker.diff(direct_stage_click_through);
    assert!(enter_ops.contains(&CaptionWindowOp::SetIgnoreCursorEvents(false)));
    assert!(!enter_ops.contains(&CaptionWindowOp::SetIgnoreCursorEvents(true)));

    let pinned_stage =
        CaptionWindowSpec { always_on_top: true, ..CaptionWindowSpec::from_state(&state) };
    let pin_ops = tracker.diff(pinned_stage);
    assert_eq!(pin_ops, vec![CaptionWindowOp::SetAlwaysOnTop(true)]);

    let back_to_band = tracker.diff(band_click_through);
    assert!(back_to_band.contains(&CaptionWindowOp::SetIgnoreCursorEvents(true)));
}

#[test]
fn clamp_rect_to_screens_rescues_unplugged_projector_onto_primary() {
    let primary = WindowRect { x: 0, y: 0, width: 1512, height: 982 };
    let projector = WindowRect { x: 1512, y: 0, width: 1920, height: 1080 };
    let left_monitor = WindowRect { x: -1920, y: 0, width: 1920, height: 1080 };

    let on_primary = WindowRect { x: 120, y: 180, width: 900, height: 220 };
    assert_eq!(clamp_rect_to_screens(on_primary, &[primary], 80), on_primary);

    let on_projector = WindowRect { x: 1800, y: 240, width: 900, height: 220 };
    assert_eq!(clamp_rect_to_screens(on_projector, &[primary, projector], 80), on_projector);

    let rescued_right = clamp_rect_to_screens(on_projector, &[primary], 80);
    assert_eq!(rescued_right, WindowRect { x: 306, y: 381, width: 900, height: 220 });

    let on_left = WindowRect { x: -1400, y: 200, width: 900, height: 220 };
    assert_eq!(clamp_rect_to_screens(on_left, &[primary, left_monitor], 80), on_left);
    assert_eq!(
        clamp_rect_to_screens(on_left, &[primary], 80),
        WindowRect { x: 306, y: 381, width: 900, height: 220 }
    );

    let barely_visible_x = WindowRect { x: 1460, y: 200, width: 900, height: 220 };
    assert_eq!(
        clamp_rect_to_screens(barely_visible_x, &[primary], 80),
        WindowRect { x: 306, y: 381, width: 900, height: 220 }
    );

    let barely_visible_y = WindowRect { x: 200, y: 950, width: 900, height: 220 };
    assert_eq!(
        clamp_rect_to_screens(barely_visible_y, &[primary], 80),
        WindowRect { x: 306, y: 381, width: 900, height: 220 }
    );

    let enough_overlap = WindowRect { x: 1432, y: 942, width: 900, height: 220 };
    assert_eq!(clamp_rect_to_screens(enough_overlap, &[primary], 80), enough_overlap);

    let oversized = WindowRect { x: 2000, y: 2000, width: 2560, height: 1440 };
    assert_eq!(
        clamp_rect_to_screens(oversized, &[primary], CAPTION_MIN_SCREEN_OVERLAP_PX),
        WindowRect { x: 0, y: 0, width: 1512, height: 982 }
    );
}

#[test]
fn resolve_cocoa_frame_handles_mixed_dpi_and_unplugged_projector() {
    let macbook = DisplayInfo {
        frame: ScreenPoints { x: 0.0, y: 0.0, width: 1512.0, height: 982.0 },
        visible: ScreenPoints { x: 0.0, y: 62.0, width: 1512.0, height: 882.0 },
        scale: 2.0,
    };
    let projector_right = DisplayInfo {
        frame: ScreenPoints { x: 1512.0, y: -98.0, width: 1920.0, height: 1080.0 },
        visible: ScreenPoints { x: 1512.0, y: -98.0, width: 1920.0, height: 1055.0 },
        scale: 1.0,
    };
    let projector_left = DisplayInfo {
        frame: ScreenPoints { x: -1920.0, y: -98.0, width: 1920.0, height: 1080.0 },
        visible: ScreenPoints { x: -1920.0, y: -98.0, width: 1920.0, height: 1055.0 },
        scale: 1.0,
    };

    let projector_self = WindowRect { x: 2022, y: 812, width: 900, height: 220 };
    let (pts, _) = resolve_cocoa_frame(projector_self, &[macbook, projector_right], 0, 982.0)
        .expect("projector frame resolves");
    assert_eq!(pts.width, 900.0);
    assert_eq!(pts.height, 220.0);
    assert_eq!(pts.x, 2022.0);
    assert_eq!(pts.y, 982.0 - 812.0 - 220.0);

    let projector_band = WindowRect { x: 1512, y: 25, width: 1920, height: 263 };
    let (band_pts, _) = resolve_cocoa_frame(projector_band, &[macbook, projector_right], 0, 982.0)
        .expect("projector band resolves");
    assert_eq!(band_pts.x, 1512.0);
    assert_eq!(band_pts.width, 1920.0);
    assert_eq!(band_pts.height, 263.0);

    let retina_self = WindowRect { x: 612, y: 1380, width: 1800, height: 440 };
    let (retina_pts, _) = resolve_cocoa_frame(retina_self, &[macbook, projector_right], 0, 982.0)
        .expect("retina frame resolves");
    assert_eq!(retina_pts.width, 900.0);
    assert_eq!(retina_pts.height, 220.0);
    assert_eq!(retina_pts.x, 306.0);

    let left_self = WindowRect { x: -1410, y: 812, width: 900, height: 220 };
    let (left_pts, _) = resolve_cocoa_frame(left_self, &[macbook, projector_left], 0, 982.0)
        .expect("left projector resolves");
    assert_eq!(left_pts.x, -1410.0);
    assert_eq!(left_pts.width, 900.0);
    assert_eq!(left_pts.height, 220.0);

    let (rescued_pts, _) =
        resolve_cocoa_frame(left_self, &[macbook], 0, 982.0).expect("unplugged rescues");
    assert!(rescued_pts.x >= macbook.visible.x);
    assert!(rescued_pts.x + rescued_pts.width <= macbook.visible.x + macbook.visible.width);
    assert!(rescued_pts.y >= macbook.visible.y);
    assert!(rescued_pts.y + rescued_pts.height <= macbook.visible.y + macbook.visible.height);

    let (pos_pts, _) =
        resolve_cocoa_position(-1410, 812, 900.0, 220.0, &[macbook, projector_left], 0, 982.0)
            .expect("cross-dpi position resolves");
    assert_eq!(pos_pts.x, -1410.0);
    assert_eq!(pos_pts.width, 900.0);
    assert_eq!(pos_pts.height, 220.0);
}

#[tokio::test(start_paused = true)]
async fn caption_geo_suppresses_synthetic_place_default_and_clears_stale_samples() {
    assert!(ops_place_window(&[CaptionWindowOp::PlaceDefault {
        scene: CaptionScene::SelfView,
        top: false,
    }]));
    assert!(ops_place_window(&[CaptionWindowOp::SetFullscreen(true)]));
    assert!(ops_place_window(&[CaptionWindowOp::SetPosition { x: 10, y: 20 }]));
    assert!(ops_place_window(&[CaptionWindowOp::SetSize { width: 900, height: 220 }]));
    assert!(!ops_place_window(&[CaptionWindowOp::Show, CaptionWindowOp::SetAlwaysOnTop(true)]));

    let state_reg = Register::new({
        let mut s = State { captions: true, ..State::default() };
        s.setup.caption = CaptionPrefs::default();
        s
    });
    let (geo, geo_rx) = CaptionGeo::new();
    let sent: Arc<Mutex<Vec<Command>>> = Arc::new(Mutex::new(Vec::new()));
    let sent_cb = sent.clone();
    let clock = Arc::new(AtomicU64::new(1_000));
    let clock_read = clock.clone();

    let saver = tokio::spawn(run_geometry_saver_guarded(
        geo_rx,
        state_reg.read(),
        geo.suppress(),
        move || clock_read.load(Ordering::Acquire),
        move |cmd| sent_cb.lock().unwrap().push(cmd),
    ));
    tokio::task::yield_now().await;

    geo.suppress_at(clock.load(Ordering::Acquire), CAPTION_GEO_SUPPRESS_MS);
    geo.seed_baseline(WindowRect { x: 300, y: 700, width: 900, height: 220 });
    geo.note_move_at(clock.load(Ordering::Acquire) + 20, 300, 700);
    geo.note_resize_at(clock.load(Ordering::Acquire) + 30, 900, 220);

    clock.fetch_add(CAPTION_GEO_DEBOUNCE_MS + 100, Ordering::AcqRel);
    tokio::time::sleep(Duration::from_millis(CAPTION_GEO_DEBOUNCE_MS + 100)).await;
    assert!(sent.lock().unwrap().is_empty(), "PlaceDefault events must leave geometry: None");

    clock.store(1_000 + CAPTION_GEO_SUPPRESS_MS + 50, Ordering::Release);
    geo.note_move_at(clock.load(Ordering::Acquire), 420, 610);
    tokio::time::sleep(Duration::from_millis(CAPTION_GEO_DEBOUNCE_MS + 50)).await;
    assert_eq!(
        *sent.lock().unwrap(),
        vec![Command::CaptionGeometry {
            scene: CaptionScene::SelfView,
            rect: WindowRect { x: 420, y: 610, width: 900, height: 220 },
        }]
    );

    geo.note_move_at(clock.load(Ordering::Acquire) + 10, 500, 620);
    tokio::time::sleep(Duration::from_millis(100)).await;
    state_reg.change(|cur| {
        let mut next = cur.clone();
        next.setup.caption.scene = CaptionScene::Band;
        Some(next)
    });
    clock.fetch_add(150, Ordering::AcqRel);
    geo.suppress_at(clock.load(Ordering::Acquire), CAPTION_GEO_SUPPRESS_MS);
    geo.seed_baseline(WindowRect { x: 0, y: 25, width: 1512, height: 245 });
    clock.fetch_add(CAPTION_GEO_DEBOUNCE_MS + 50, Ordering::AcqRel);
    tokio::time::sleep(Duration::from_millis(CAPTION_GEO_DEBOUNCE_MS + 50)).await;
    assert_eq!(sent.lock().unwrap().len(), 1, "programmatic scene switch cancels pending drag");

    clock.fetch_add(CAPTION_GEO_SUPPRESS_MS + 50, Ordering::AcqRel);
    geo.note_move_at(clock.load(Ordering::Acquire), 0, 40);
    tokio::time::sleep(Duration::from_millis(CAPTION_GEO_DEBOUNCE_MS + 50)).await;
    assert_eq!(
        *sent.lock().unwrap(),
        vec![
            Command::CaptionGeometry {
                scene: CaptionScene::SelfView,
                rect: WindowRect { x: 420, y: 610, width: 900, height: 220 },
            },
            Command::CaptionGeometry {
                scene: CaptionScene::Band,
                rect: WindowRect { x: 0, y: 40, width: 1512, height: 245 },
            },
        ]
    );

    drop(geo);
    saver.await.unwrap();
}

#[tokio::test(start_paused = true)]
async fn await_clean_exit_waits_for_session_clear_and_bounds_on_timeout() {
    let reg = Register::new(Some(Session {
        id: "rec-1".into(),
        started: 1,
        status: Status::Recording,
        outbound: false,
        viewers: 0,
        event_title: None,
    }));
    let mut reading = reg.read();
    let rec_busy = Arc::new(AtomicBool::new(true));
    let host_waited = Arc::new(AtomicBool::new(false));
    let polls = Arc::new(AtomicUsize::new(0));

    let reg_clear = reg.clone();
    let rec_busy_clear = rec_busy.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        reg_clear.set(None);
        tokio::time::sleep(Duration::from_millis(50)).await;
        rec_busy_clear.store(false, Ordering::Release);
    });

    let polls_read = polls.clone();
    let rec_busy_read = rec_busy.clone();
    let host_waited_set = host_waited.clone();
    await_clean_exit_with(
        move || {
            polls_read.fetch_add(1, Ordering::AcqRel);
            rec_busy_read.load(Ordering::Acquire)
        },
        move |_| async move {
            host_waited_set.store(true, Ordering::Release);
        },
        &mut reading,
        2_000,
    )
    .await;

    assert!(reading.now().1.is_none());
    assert!(!rec_busy.load(Ordering::Acquire));
    assert!(host_waited.load(Ordering::Acquire));
    assert!(polls.load(Ordering::Acquire) >= 2);

    let stuck = Register::new(Some(Session {
        id: "rec-stuck".into(),
        started: 2,
        status: Status::Recording,
        outbound: true,
        viewers: 1,
        event_title: None,
    }));
    let mut stuck_reading = stuck.read();
    let started = tokio::time::Instant::now();
    await_clean_exit_with(|| true, |_| async {}, &mut stuck_reading, 2_000).await;
    assert_eq!(started.elapsed(), Duration::from_millis(2_000));
}

#[tokio::test(start_paused = true)]
async fn dual_power_guard_separates_system_awake_and_display_awake_conditions() {
    let _unused_legacy = (DisplaySleep::new, run_display_sleep, Tree::root, Stats::new);
    let idle = PowerPolicy::default();
    assert_eq!(caffeinate_args(idle, "4242"), None);
    assert_eq!(windows_execution_flags(idle), WIN_ES_CONTINUOUS);

    let sys_only = PowerPolicy { system_awake: true, display_awake: false };
    assert_eq!(
        caffeinate_args(sys_only, "4242"),
        Some(vec!["-i".into(), "-m".into(), "-s".into(), "-w".into(), "4242".into()])
    );
    assert_eq!(windows_execution_flags(sys_only), WIN_ES_CONTINUOUS | WIN_ES_SYSTEM_REQUIRED);

    let disp_only = PowerPolicy { system_awake: false, display_awake: true };
    assert_eq!(
        caffeinate_args(disp_only, "4242"),
        Some(vec!["-d".into(), "-w".into(), "4242".into()])
    );
    assert_eq!(windows_execution_flags(disp_only), WIN_ES_CONTINUOUS | WIN_ES_DISPLAY_REQUIRED);

    let both = PowerPolicy { system_awake: true, display_awake: true };
    assert_eq!(
        caffeinate_args(both, "4242"),
        Some(vec!["-d".into(), "-i".into(), "-m".into(), "-s".into(), "-w".into(), "4242".into(),])
    );
    assert_eq!(
        windows_execution_flags(both),
        WIN_ES_CONTINUOUS | WIN_ES_SYSTEM_REQUIRED | WIN_ES_DISPLAY_REQUIRED
    );

    let state_reg = Register::new(State::default());
    let session_reg = Register::new(None);
    let log: Arc<Mutex<Vec<PowerPolicy>>> = Arc::new(Mutex::new(Vec::new()));
    let log_cb = log.clone();

    let runner =
        tokio::spawn(run_power_guard_with(state_reg.read(), session_reg.read(), move |policy| {
            let log_inner = log_cb.clone();
            async move {
                log_inner.lock().unwrap().push(policy);
            }
        }));
    tokio::task::yield_now().await;
    assert!(log.lock().unwrap().is_empty());

    state_reg.change(|cur| {
        let mut next = cur.clone();
        next.setup.venue.enabled = true;
        next.setup.venue.stage_view = true;
        next.venue.phase = VenuePhase::Off;
        Some(next)
    });
    tokio::task::yield_now().await;
    assert!(
        log.lock().unwrap().is_empty(),
        "Home screen with VenuePhase::Off must never hold display_awake even when stage_view=true"
    );

    state_reg.change(|cur| {
        let mut next = cur.clone();
        next.setup.venue.stage_view = false;
        next.venue.phase = VenuePhase::Armed;
        Some(next)
    });
    tokio::task::yield_now().await;
    assert_eq!(*log.lock().unwrap(), vec![sys_only]);

    state_reg.change(|cur| {
        let mut next = cur.clone();
        next.setup.venue.stage_view = true;
        Some(next)
    });
    tokio::task::yield_now().await;
    assert_eq!(*log.lock().unwrap(), vec![sys_only, both]);

    state_reg.change(|cur| {
        let mut next = cur.clone();
        next.venue.phase = VenuePhase::Paused;
        Some(next)
    });
    tokio::task::yield_now().await;
    assert_eq!(*log.lock().unwrap(), vec![sys_only, both, disp_only]);

    state_reg.change(|cur| {
        let mut next = cur.clone();
        next.venue.phase = VenuePhase::Off;
        Some(next)
    });
    tokio::task::yield_now().await;
    assert_eq!(*log.lock().unwrap(), vec![sys_only, both, disp_only, idle]);

    session_reg.set(Some(Session {
        id: "rec-power".into(),
        started: 1,
        status: Status::Recording,
        outbound: false,
        viewers: 0,
        event_title: None,
    }));
    tokio::task::yield_now().await;
    assert_eq!(*log.lock().unwrap(), vec![sys_only, both, disp_only, idle, sys_only]);

    drop(state_reg);
    drop(session_reg);
    runner.await.unwrap();
    assert_eq!(*log.lock().unwrap(), vec![sys_only, both, disp_only, idle, sys_only, idle]);
}
