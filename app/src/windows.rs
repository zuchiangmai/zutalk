//! Non-blocking caption window state machine, lock-free geometry debouncer, and Tauri adapter
//! (`P1.md` §3.9, `P5.md` §3.4, `P5-03`).
//!
//! Never holds locks, never calls `block_on`, and never queries main-thread window properties
//! (`inner_size`, `outer_position`, `scale_factor`, etc. — enforced by `shell.sh`).

use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Manager};
use tokio::sync::watch;
use zutalk_core::app::hub::Core;
use zutalk_core::app::proto::{
    CAPTION_MIN_HEIGHT_PX, CAPTION_MIN_WIDTH_PX, CaptionScene, Command, Session, State, VenuePhase,
    WindowRect,
};
use zutalk_core::rt::signal::Reading;
use zutalk_core::rt::supervise::Tree;

/// Wait after the last OS move/resize event before persisting caption window geometry (`P5-03`).
pub const CAPTION_GEO_DEBOUNCE_MS: u64 = 400;
/// Settling window after programmatic caption placement during which synthetic OS move/resize events
/// are suppressed so `geometry: None` stays responsive across monitors.
pub const CAPTION_GEO_SUPPRESS_MS: u64 = 650;
/// Poll interval while waiting for local recording seal tasks to finish during clean exit.
const EXIT_CLEANUP_POLL_MS: u64 = 25;
/// Maximum physical-pixel delta treated as OS/Retina clamping jitter rather than a user move/resize.
const GEOMETRY_JITTER_PX: u32 = 2;
/// Minimum horizontal overlap in pixels required for a saved caption rectangle to remain on a display.
pub const CAPTION_MIN_SCREEN_OVERLAP_PX: i32 = 80;
/// Minimum vertical overlap in pixels paired with [`CAPTION_MIN_SCREEN_OVERLAP_PX`].
const CAPTION_MIN_SCREEN_OVERLAP_Y_PX: i32 = 40;
/// Default floating `SelfView` width in logical/Cocoa points (`tauri.conf.json`).
pub const DEFAULT_SELF_VIEW_WIDTH_PT: f64 = 900.0;
/// Default floating `SelfView` height in logical/Cocoa points (`tauri.conf.json`).
pub const DEFAULT_SELF_VIEW_HEIGHT_PT: f64 = 220.0;
/// Bottom margin above Dock / visible frame edge for default `SelfView` placement in points.
const DEFAULT_SELF_VIEW_BOTTOM_MARGIN_PT: f64 = 48.0;
/// Minimum height of the `Band` banner strip in points.
const MIN_BAND_HEIGHT_PT: f64 = 120.0;

/// Returns monotonic process-local milliseconds for lock-free suppression deadlines.
pub fn monotonic_ms() -> u64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn valid_scale(backing_scale: f64) -> f64 {
    if backing_scale > 0.0 && backing_scale.is_finite() { backing_scale } else { 1.0 }
}

/// Usable screen rectangle in macOS Cocoa points (bottom-left origin) or logical points.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ScreenPoints {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

/// Display bounds in macOS Cocoa points paired with the display's backing scale factor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DisplayInfo {
    pub frame: ScreenPoints,
    pub visible: ScreenPoints,
    pub scale: f64,
}

fn rect_overlap_px(a: WindowRect, b: WindowRect) -> (i64, i64) {
    let ax0 = i64::from(a.x);
    let ay0 = i64::from(a.y);
    let ax1 = ax0 + i64::from(a.width);
    let ay1 = ay0 + i64::from(a.height);
    let bx0 = i64::from(b.x);
    let by0 = i64::from(b.y);
    let bx1 = bx0 + i64::from(b.width);
    let by1 = by0 + i64::from(b.height);
    ((ax1.min(bx1) - ax0.max(bx0)).max(0), (ay1.min(by1) - ay0.max(by0)).max(0))
}

fn has_screen_overlap(rect: WindowRect, screen: WindowRect, min_w: i64, min_h: i64) -> Option<i64> {
    if screen.width == 0 || screen.height == 0 {
        return None;
    }
    let (ow, oh) = rect_overlap_px(rect, screen);
    let req_w = min_w.min(i64::from(rect.width)).min(i64::from(screen.width));
    let req_h = min_h.min(i64::from(rect.height)).min(i64::from(screen.height));
    (ow >= req_w && oh >= req_h).then_some(ow * oh)
}

/// Ensures `rect` overlaps at least one active screen by `min_overlap_px` x `(min_overlap_px / 2)`;
/// otherwise clamps its dimensions and centers it on `screens[0]` so unplugging an external display
/// never leaves the caption window stranded off-screen.
pub fn clamp_rect_to_screens(
    rect: WindowRect,
    screens: &[WindowRect],
    min_overlap_px: i32,
) -> WindowRect {
    let rect = rect.clamp();
    let Some(&primary) = screens.first() else {
        return rect;
    };
    let min_w = i64::from(min_overlap_px.max(1));
    let min_h = i64::from((min_overlap_px / 2).max(1));
    if screens.iter().any(|&s| has_screen_overlap(rect, s, min_w, min_h).is_some()) {
        return rect;
    }
    if primary.width == 0 || primary.height == 0 {
        return rect;
    }
    let min_rw = CAPTION_MIN_WIDTH_PX.min(primary.width);
    let min_rh = CAPTION_MIN_HEIGHT_PX.min(primary.height);
    let width = rect.width.clamp(min_rw, primary.width);
    let height = rect.height.clamp(min_rh, primary.height);
    let x = i64::from(primary.x) + (i64::from(primary.width) - i64::from(width)) / 2;
    let y = i64::from(primary.y) + (i64::from(primary.height) - i64::from(height)) / 2;
    WindowRect {
        x: x.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        y: y.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32,
        width,
        height,
    }
    .clamp()
}

fn cocoa_points_to_physical_rect(
    pts: ScreenPoints,
    primary_height_pt: f64,
    backing_scale: f64,
) -> WindowRect {
    let scale = valid_scale(backing_scale);
    let top_y_pt = primary_height_pt - (pts.y + pts.height);
    WindowRect {
        x: (pts.x * scale).round() as i32,
        y: (top_y_pt * scale).round() as i32,
        width: (pts.width * scale).round().max(1.0) as u32,
        height: (pts.height * scale).round().max(1.0) as u32,
    }
}

/// Converts a physical top-left pixel rectangle into macOS Cocoa bottom-left points using the
/// primary screen height in points and the window's backing display factor.
pub fn physical_rect_to_cocoa_points(
    rect: WindowRect,
    primary_height_pt: f64,
    backing_scale: f64,
) -> ScreenPoints {
    let scale = valid_scale(backing_scale);
    let width = f64::from(rect.width) / scale;
    let height = f64::from(rect.height) / scale;
    let x = f64::from(rect.x) / scale;
    let top_y = f64::from(rect.y) / scale;
    let y = primary_height_pt - top_y - height;
    ScreenPoints { x, y, width, height }
}

/// Resolves which active display a saved physical `WindowRect` belongs to, clamps off-screen
/// rects back onto the fallback display's `visible` frame, and converts physical pixels to Cocoa
/// points using the target display's `scale` so mixed-DPI moves never halve window dimensions.
pub fn resolve_cocoa_frame(
    rect: WindowRect,
    displays: &[DisplayInfo],
    fallback_idx: usize,
    primary_height_pt: f64,
) -> Option<(ScreenPoints, WindowRect)> {
    let fallback = displays.get(fallback_idx).copied().or_else(|| displays.first().copied())?;
    let rect = rect.clamp();
    let min_w = i64::from(CAPTION_MIN_SCREEN_OVERLAP_PX);
    let min_h = i64::from(CAPTION_MIN_SCREEN_OVERLAP_Y_PX);

    let mut best: Option<(usize, i64, f64)> = None;
    for (idx, d) in displays.iter().enumerate() {
        let s_rect = cocoa_points_to_physical_rect(d.frame, primary_height_pt, d.scale);
        let Some(area) = has_screen_overlap(rect, s_rect, min_w, min_h) else {
            continue;
        };
        let scale = valid_scale(d.scale);
        let width_delta = (f64::from(rect.width) / scale - DEFAULT_SELF_VIEW_WIDTH_PT).abs();
        let better = match best {
            None => true,
            Some((_, best_area, best_delta)) => {
                area > best_area || (area == best_area && width_delta < best_delta)
            }
        };
        if better {
            best = Some((idx, area, width_delta));
        }
    }

    let (target, candidate) = if let Some((idx, _, _)) = best {
        let target = displays[idx];
        let vis_rect =
            cocoa_points_to_physical_rect(target.visible, primary_height_pt, target.scale);
        if has_screen_overlap(rect, vis_rect, min_w, min_h).is_some() {
            (target, rect)
        } else {
            (target, clamp_rect_to_screens(rect, &[vis_rect], CAPTION_MIN_SCREEN_OVERLAP_PX))
        }
    } else {
        let fb_vis =
            cocoa_points_to_physical_rect(fallback.visible, primary_height_pt, fallback.scale);
        let rescued = clamp_rect_to_screens(rect, &[fb_vis], CAPTION_MIN_SCREEN_OVERLAP_PX);
        (fallback, rescued)
    };

    let scale = valid_scale(target.scale);
    let pts = physical_rect_to_cocoa_points(candidate, primary_height_pt, scale);
    Some((pts, candidate))
}

/// Resolves a target Cocoa origin `(x, y)` for a `SetPosition` operation without changing the
/// window's current Cocoa point dimensions `(width_pt, height_pt)`.
pub fn resolve_cocoa_position(
    x: i32,
    y: i32,
    width_pt: f64,
    height_pt: f64,
    displays: &[DisplayInfo],
    fallback_idx: usize,
    primary_height_pt: f64,
) -> Option<(ScreenPoints, WindowRect)> {
    let fallback = displays.get(fallback_idx).copied().or_else(|| displays.first().copied())?;
    let w_pt = width_pt.max(1.0);
    let h_pt = height_pt.max(1.0);
    let min_w = i64::from(CAPTION_MIN_SCREEN_OVERLAP_PX);
    let min_h = i64::from(CAPTION_MIN_SCREEN_OVERLAP_Y_PX);

    let mut best: Option<(usize, i64)> = None;
    for (idx, d) in displays.iter().enumerate() {
        let scale = valid_scale(d.scale);
        let probe = WindowRect {
            x,
            y,
            width: (w_pt * scale).round().max(1.0) as u32,
            height: (h_pt * scale).round().max(1.0) as u32,
        }
        .clamp();
        let s_rect = cocoa_points_to_physical_rect(d.frame, primary_height_pt, scale);
        let Some(area) = has_screen_overlap(probe, s_rect, min_w, min_h) else {
            continue;
        };
        if best.is_none_or(|(_, best_area)| area > best_area) {
            best = Some((idx, area));
        }
    }

    if let Some((idx, _)) = best {
        let target = displays[idx];
        let scale = valid_scale(target.scale);
        let probe = WindowRect {
            x,
            y,
            width: (w_pt * scale).round().max(1.0) as u32,
            height: (h_pt * scale).round().max(1.0) as u32,
        }
        .clamp();
        let vis_rect = cocoa_points_to_physical_rect(target.visible, primary_height_pt, scale);
        let final_rect = if has_screen_overlap(probe, vis_rect, min_w, min_h).is_some() {
            probe
        } else {
            clamp_rect_to_screens(probe, &[vis_rect], CAPTION_MIN_SCREEN_OVERLAP_PX)
        };
        let pts = physical_rect_to_cocoa_points(final_rect, primary_height_pt, scale);
        Some((pts, final_rect))
    } else {
        let scale = valid_scale(fallback.scale);
        let probe = WindowRect {
            x,
            y,
            width: (w_pt * scale).round().max(1.0) as u32,
            height: (h_pt * scale).round().max(1.0) as u32,
        }
        .clamp();
        let fb_vis = cocoa_points_to_physical_rect(fallback.visible, primary_height_pt, scale);
        let rescued = clamp_rect_to_screens(probe, &[fb_vis], CAPTION_MIN_SCREEN_OVERLAP_PX);
        let pts = physical_rect_to_cocoa_points(rescued, primary_height_pt, scale);
        Some((pts, rescued))
    }
}

/// Pure Cocoa-point frame layout for unplaced scenes (`geometry == None`), handling negative-origin
/// secondary monitors and mixed-DPI setups without WebView `devicePixelRatio` coordinate drift.
pub fn default_scene_frame_cocoa(
    visible: ScreenPoints,
    scene: CaptionScene,
    top: bool,
) -> ScreenPoints {
    match scene {
        CaptionScene::Stage => visible,
        CaptionScene::SelfView => {
            let width = DEFAULT_SELF_VIEW_WIDTH_PT.min(visible.width).max(320.0);
            let height = DEFAULT_SELF_VIEW_HEIGHT_PT.min(visible.height).max(96.0);
            let x = visible.x + (visible.width - width) * 0.5;
            let margin = DEFAULT_SELF_VIEW_BOTTOM_MARGIN_PT.min((visible.height - height).max(0.0));
            let y = visible.y + margin;
            ScreenPoints { x, y, width, height }
        }
        CaptionScene::Band => {
            let width = visible.width.max(320.0);
            let min_h = MIN_BAND_HEIGHT_PT.min(visible.height);
            let max_h = (visible.height * 0.5).max(min_h);
            let height = (visible.height * 0.25).clamp(min_h, max_h);
            let x = visible.x;
            let y = if top { visible.y + visible.height - height } else { visible.y };
            ScreenPoints { x, y, width, height }
        }
    }
}

fn rect_close(a: WindowRect, b: WindowRect) -> bool {
    a.x.abs_diff(b.x) <= GEOMETRY_JITTER_PX
        && a.y.abs_diff(b.y) <= GEOMETRY_JITTER_PX
        && a.width.abs_diff(b.width) <= GEOMETRY_JITTER_PX
        && a.height.abs_diff(b.height) <= GEOMETRY_JITTER_PX
}

/// Outcome of applying caption window operations without waiting for a main-thread reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptionWindow {
    Ok,
    Missing,
    Failed,
}

impl CaptionWindow {
    /// Stable plain code recorded in `shell.captions` and `shell.captions.style`.
    pub const fn code(self) -> &'static str {
        match self {
            CaptionWindow::Ok => "ok",
            CaptionWindow::Missing => "missing",
            CaptionWindow::Failed => "failed",
        }
    }
}

/// Desired OS-level state of the standalone captions window derived from bounded `State`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptionWindowSpec {
    pub shown: bool,
    pub scene: CaptionScene,
    pub top: bool,
    pub always_on_top: bool,
    pub click_through: bool,
    pub fullscreen: bool,
    pub geometry: Option<WindowRect>,
}

impl CaptionWindowSpec {
    pub fn from_state(state: &State) -> Self {
        let scene = state.setup.caption.scene;
        let style = state.setup.caption.active();
        Self {
            shown: state.captions,
            scene,
            top: style.top,
            always_on_top: style.always_on_top,
            click_through: style.click_through && !style.fullscreen,
            fullscreen: style.fullscreen,
            geometry: style.geometry,
        }
    }
}

const fn effective_click_through(spec: &CaptionWindowSpec) -> bool {
    spec.click_through && !spec.fullscreen
}

/// Atomic OS window operation emitted in deterministic order by [`CaptionWindowTracker::diff`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptionWindowOp {
    SetFullscreen(bool),
    PlaceDefault { scene: CaptionScene, top: bool },
    SetSize { width: u32, height: u32 },
    SetPosition { x: i32, y: i32 },
    SetAlwaysOnTop(bool),
    SetIgnoreCursorEvents(bool),
    Show,
    Hide,
}

/// Idempotent operation sequence for explicit user/OS close actions (`Command::Captions { show: false }`
/// and `WindowEvent::CloseRequested`), guaranteeing the OS window exits fullscreen and hides even
/// if `State.captions` was already `false`.
pub const FORCE_HIDE_OPS: &[CaptionWindowOp] =
    &[CaptionWindowOp::SetFullscreen(false), CaptionWindowOp::Hide];

/// macOS `NSWindowLevel` target computed purely from caption window state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacWindowLevel {
    Normal,
    Floating,
    Status,
}

/// macOS Spaces & Cmd+` cycle behavior computed purely from caption window state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MacCollectionMode {
    /// Moves with the active Space and joins fullscreen Spaces as an auxiliary overlay.
    ActiveSpaceAuxiliary,
    /// Appears across all Spaces, joins fullscreen Spaces, and is excluded from Cmd+` cycling.
    AllSpacesPinned,
}

#[cfg(target_os = "macos")]
impl MacCollectionMode {
    /// Complete `NSWindowCollectionBehavior` mask written atomically to `NSWindow`, never bitwise-ORed
    /// onto prior state so `CanJoinAllSpaces` and `MoveToActiveSpace` cannot coexist.
    pub fn collection_behavior(self) -> objc2_app_kit::NSWindowCollectionBehavior {
        use objc2_app_kit::NSWindowCollectionBehavior;
        match self {
            Self::ActiveSpaceAuxiliary => {
                NSWindowCollectionBehavior::MoveToActiveSpace
                    | NSWindowCollectionBehavior::FullScreenAuxiliary
            }
            Self::AllSpacesPinned => {
                NSWindowCollectionBehavior::CanJoinAllSpaces
                    | NSWindowCollectionBehavior::FullScreenAuxiliary
                    | NSWindowCollectionBehavior::IgnoresCycle
            }
        }
    }
}

/// Pure macOS AppKit window policy (`CLAUDE.md` Principle 4: rules are values).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MacCaptionPolicy {
    pub level: MacWindowLevel,
    pub collection: MacCollectionMode,
    pub maximize_to_visible_frame: bool,
    pub order_front: bool,
}

/// Computes the AppKit window policy for the standalone captions window.
///
/// `order_front` is strictly gated on `currently_shown`: calling `-[NSWindow orderFrontRegardless]`
/// on an ordered-out (`"visible": false`) window forces macOS WindowServer to map it onto the
/// screen immediately while `State.captions` is still `false`.
pub const fn macos_caption_policy(
    currently_shown: bool,
    pinned: bool,
    fullscreen: bool,
) -> MacCaptionPolicy {
    if fullscreen {
        MacCaptionPolicy {
            level: if pinned { MacWindowLevel::Floating } else { MacWindowLevel::Normal },
            collection: MacCollectionMode::ActiveSpaceAuxiliary,
            maximize_to_visible_frame: true,
            order_front: currently_shown,
        }
    } else if pinned {
        MacCaptionPolicy {
            level: MacWindowLevel::Status,
            collection: MacCollectionMode::AllSpacesPinned,
            maximize_to_visible_frame: false,
            order_front: currently_shown,
        }
    } else {
        MacCaptionPolicy {
            level: MacWindowLevel::Normal,
            collection: MacCollectionMode::ActiveSpaceAuxiliary,
            maximize_to_visible_frame: false,
            order_front: false,
        }
    }
}

/// Pure diff tracker for the captions window: emits only changed properties in safe order and
/// suppresses duplicate geometry writes so OS `Moved`/`Resized` events never feedback-loop.
#[derive(Debug, Default, Clone)]
pub struct CaptionWindowTracker {
    applied: Option<CaptionWindowSpec>,
}

impl CaptionWindowTracker {
    pub fn new() -> Self {
        Self { applied: None }
    }

    /// Computes the ordered window operations needed to move from the last applied spec to `next`.
    pub fn diff(&mut self, next: CaptionWindowSpec) -> Vec<CaptionWindowOp> {
        let mut ops = Vec::new();
        let Some(prev) = self.applied.as_ref() else {
            if !next.shown {
                self.applied = Some(next);
                return ops;
            }
            push_show_ops(&mut ops, &next);
            self.applied = Some(next);
            return ops;
        };

        if !next.shown {
            if prev.shown {
                if prev.fullscreen {
                    ops.push(CaptionWindowOp::SetFullscreen(false));
                }
                ops.push(CaptionWindowOp::Hide);
            }
            self.applied = Some(next);
            return ops;
        }

        if !prev.shown {
            push_show_ops(&mut ops, &next);
            self.applied = Some(next);
            return ops;
        }

        // Window is already visible: diff fullscreen, geometry, always-on-top, and click-through.
        let mut emitted_top = false;
        match (prev.fullscreen, next.fullscreen) {
            (false, true) => {
                ops.push(CaptionWindowOp::SetFullscreen(true));
                if next.always_on_top {
                    ops.push(CaptionWindowOp::SetAlwaysOnTop(true));
                }
                emitted_top = true;
            }
            (true, false) => {
                ops.push(CaptionWindowOp::SetFullscreen(false));
                if let Some(rect) = next.geometry {
                    ops.push(CaptionWindowOp::SetSize { width: rect.width, height: rect.height });
                    ops.push(CaptionWindowOp::SetPosition { x: rect.x, y: rect.y });
                } else {
                    ops.push(CaptionWindowOp::PlaceDefault { scene: next.scene, top: next.top });
                }
                // Always re-apply `always_on_top` after leaving macOS fullscreen so both pinned
                // (`NSStatusWindowLevel`) and unpinned (`NSNormalWindowLevel`) levels are restored.
                ops.push(CaptionWindowOp::SetAlwaysOnTop(next.always_on_top));
                emitted_top = true;
            }
            (false, false) => {
                if let Some(rect) = next.geometry {
                    if next.geometry != prev.geometry
                        && !prev.geometry.is_some_and(|g| rect_close(g, rect))
                    {
                        let prev_size = prev.geometry.map(|g| (g.width, g.height));
                        let prev_pos = prev.geometry.map(|g| (g.x, g.y));
                        if prev_size != Some((rect.width, rect.height)) {
                            ops.push(CaptionWindowOp::SetSize {
                                width: rect.width,
                                height: rect.height,
                            });
                        }
                        if prev_pos != Some((rect.x, rect.y)) {
                            ops.push(CaptionWindowOp::SetPosition { x: rect.x, y: rect.y });
                        }
                    }
                } else if prev.geometry.is_some()
                    || next.scene != prev.scene
                    || (next.scene == CaptionScene::Band && next.top != prev.top)
                {
                    ops.push(CaptionWindowOp::PlaceDefault { scene: next.scene, top: next.top });
                }
            }
            (true, true) => {
                // Ignore geometry updates while staying in fullscreen.
            }
        }

        if !emitted_top && next.always_on_top != prev.always_on_top {
            ops.push(CaptionWindowOp::SetAlwaysOnTop(next.always_on_top));
        }
        let prev_click = effective_click_through(prev);
        let next_click = effective_click_through(&next);
        if next_click != prev_click {
            ops.push(CaptionWindowOp::SetIgnoreCursorEvents(next_click));
        }

        self.applied = Some(next);
        ops
    }
}

fn push_show_ops(ops: &mut Vec<CaptionWindowOp>, next: &CaptionWindowSpec) {
    if !next.fullscreen {
        if let Some(rect) = next.geometry {
            ops.push(CaptionWindowOp::SetSize { width: rect.width, height: rect.height });
            ops.push(CaptionWindowOp::SetPosition { x: rect.x, y: rect.y });
        } else {
            ops.push(CaptionWindowOp::PlaceDefault { scene: next.scene, top: next.top });
        }
    }
    ops.push(CaptionWindowOp::SetIgnoreCursorEvents(effective_click_through(next)));
    ops.push(CaptionWindowOp::Show);
    if next.fullscreen {
        ops.push(CaptionWindowOp::SetFullscreen(true));
        if next.always_on_top {
            ops.push(CaptionWindowOp::SetAlwaysOnTop(true));
        }
    } else {
        // Apply always-on-top after Show so macOS preserves the floating window level, all-Spaces
        // behavior, and front ordering above other apps and fullscreen Spaces.
        ops.push(CaptionWindowOp::SetAlwaysOnTop(next.always_on_top));
    }
}

/// Coalesced physical-pixel window coordinates captured from OS `Moved`/`Resized` events.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GeometrySample {
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
}

impl GeometrySample {
    pub fn merge_move(&mut self, x: i32, y: i32) {
        self.x = Some(x);
        self.y = Some(y);
    }

    pub fn merge_resize(&mut self, width: u32, height: u32) {
        self.width = Some(width);
        self.height = Some(height);
    }

    /// Returns a clamped [`WindowRect`] once both position and size have been observed.
    pub fn to_rect(&self) -> Option<WindowRect> {
        Some(
            WindowRect { x: self.x?, y: self.y?, width: self.width?, height: self.height? }.clamp(),
        )
    }
}

/// Lock-free monotonic suppression window and epoch guard that prevents synthetic OS
/// `Moved`/`Resized` events from programmatic placement (`PlaceDefault` / `SetPosition` /
/// `SetSize` / `SetFullscreen`) from overwriting `geometry: None` or leaking stale partial
/// coordinates across scene changes.
pub struct GeoSuppress {
    until_ms: AtomicU64,
    epoch: AtomicU64,
}

impl Default for GeoSuppress {
    fn default() -> Self {
        Self::new()
    }
}

impl GeoSuppress {
    pub const fn new() -> Self {
        Self { until_ms: AtomicU64::new(0), epoch: AtomicU64::new(0) }
    }

    /// Arms or extends the monotonic suppression deadline and increments the placement epoch.
    pub fn suppress_for(&self, now_ms: u64, duration_ms: u64) -> u64 {
        let deadline = now_ms.saturating_add(duration_ms);
        self.until_ms.fetch_max(deadline, Ordering::AcqRel);
        self.epoch.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
    }

    pub fn is_suppressed(&self, now_ms: u64) -> bool {
        now_ms < self.until_ms.load(Ordering::Acquire)
    }

    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }
}

struct CaptionGeoInner {
    suppress: Arc<GeoSuppress>,
    seen_epoch: AtomicU64,
    has_pos: AtomicBool,
    has_size: AtomicBool,
    base_x: AtomicI32,
    base_y: AtomicI32,
    base_w: AtomicU32,
    base_h: AtomicU32,
    tx: watch::Sender<Option<GeometrySample>>,
}

/// Shared lock-free caption geometry coordinator pairing [`GeoSuppress`], latest observed
/// physical window bounds, and the debounced [`watch::Sender`] channel.
#[derive(Clone)]
pub struct CaptionGeo(Arc<CaptionGeoInner>);

impl CaptionGeo {
    pub fn new() -> (Self, watch::Receiver<Option<GeometrySample>>) {
        let (tx, rx) = watch::channel(None);
        let geo = Self(Arc::new(CaptionGeoInner {
            suppress: Arc::new(GeoSuppress::new()),
            seen_epoch: AtomicU64::new(0),
            has_pos: AtomicBool::new(false),
            has_size: AtomicBool::new(false),
            base_x: AtomicI32::new(0),
            base_y: AtomicI32::new(0),
            base_w: AtomicU32::new(0),
            base_h: AtomicU32::new(0),
            tx,
        }));
        (geo, rx)
    }

    pub fn suppress(&self) -> Arc<GeoSuppress> {
        self.0.suppress.clone()
    }

    pub fn suppress_now(&self) {
        self.suppress_at(monotonic_ms(), CAPTION_GEO_SUPPRESS_MS);
    }

    pub fn suppress_at(&self, now_ms: u64, duration_ms: u64) {
        self.0.suppress.suppress_for(now_ms, duration_ms);
        self.0.tx.send_if_modified(|slot| slot.take().is_some());
    }

    /// Updates baseline physical window coordinates after programmatic placement without
    /// queueing a persistence write-back.
    pub fn seed_baseline(&self, rect: WindowRect) {
        let rect = rect.clamp();
        self.0.base_x.store(rect.x, Ordering::Release);
        self.0.base_y.store(rect.y, Ordering::Release);
        self.0.base_w.store(rect.width, Ordering::Release);
        self.0.base_h.store(rect.height, Ordering::Release);
        self.0.has_pos.store(true, Ordering::Release);
        self.0.has_size.store(true, Ordering::Release);
    }

    fn commit_sample(&self, now_ms: u64, update: impl FnOnce(&mut GeometrySample)) {
        let epoch = self.0.suppress.epoch();
        let prev_epoch = self.0.seen_epoch.swap(epoch, Ordering::AcqRel);
        if self.0.suppress.is_suppressed(now_ms) {
            self.0.tx.send_if_modified(|slot| slot.take().is_some());
            return;
        }
        let pos = self.0.has_pos.load(Ordering::Acquire).then(|| {
            (self.0.base_x.load(Ordering::Acquire), self.0.base_y.load(Ordering::Acquire))
        });
        let size = self.0.has_size.load(Ordering::Acquire).then(|| {
            (self.0.base_w.load(Ordering::Acquire), self.0.base_h.load(Ordering::Acquire))
        });
        self.0.tx.send_modify(|slot| {
            if prev_epoch != epoch {
                *slot = None;
            }
            let s = slot.get_or_insert_with(Default::default);
            update(s);
            if let Some((x, y)) = pos
                && (s.x.is_none() || s.y.is_none())
            {
                s.merge_move(x, y);
            }
            if let Some((w, h)) = size
                && (s.width.is_none() || s.height.is_none())
            {
                s.merge_resize(w, h);
            }
        });
    }

    pub fn note_move(&self, x: i32, y: i32) {
        self.note_move_at(monotonic_ms(), x, y);
    }

    pub fn note_move_at(&self, now_ms: u64, x: i32, y: i32) {
        self.0.base_x.store(x, Ordering::Release);
        self.0.base_y.store(y, Ordering::Release);
        self.0.has_pos.store(true, Ordering::Release);
        self.commit_sample(now_ms, |s| s.merge_move(x, y));
    }

    pub fn note_resize(&self, width: u32, height: u32) {
        self.note_resize_at(monotonic_ms(), width, height);
    }

    pub fn note_resize_at(&self, now_ms: u64, width: u32, height: u32) {
        self.0.base_w.store(width, Ordering::Release);
        self.0.base_h.store(height, Ordering::Release);
        self.0.has_size.store(true, Ordering::Release);
        self.commit_sample(now_ms, |s| s.merge_resize(width, height));
    }
}

/// Returns `true` when `ops` contains any programmatic placement or fullscreen transition that
/// triggers synthetic OS `Moved`/`Resized` events.
pub fn ops_place_window(ops: &[CaptionWindowOp]) -> bool {
    ops.iter().any(|op| {
        matches!(
            op,
            CaptionWindowOp::PlaceDefault { .. }
                | CaptionWindowOp::SetPosition { .. }
                | CaptionWindowOp::SetSize { .. }
                | CaptionWindowOp::SetFullscreen(_)
        )
    })
}

/// Lock-free debouncer for OS caption-window `Moved`/`Resized` events: waits
/// `CAPTION_GEO_DEBOUNCE_MS` after the latest event, then persists the merged `WindowRect` for
/// the active scene iff the captions window is shown, not fullscreen, and actually changed.
pub async fn run_geometry_saver<F>(
    samples: watch::Receiver<Option<GeometrySample>>,
    state: Reading<State>,
    send_cmd: F,
) where
    F: Fn(Command) + Send + 'static,
{
    run_geometry_saver_guarded(samples, state, Arc::new(GeoSuppress::new()), || 0, send_cmd).await;
}

/// Suppression-aware debouncer variant that drops any pending `GeometrySample` captured before or
/// during a programmatic placement (`PlaceDefault` / `SetPosition` / `SetSize` / `SetFullscreen`)
/// or across a scene switch.
pub async fn run_geometry_saver_guarded<F, N>(
    mut samples: watch::Receiver<Option<GeometrySample>>,
    state: Reading<State>,
    suppress: Arc<GeoSuppress>,
    now_ms: N,
    send_cmd: F,
) where
    F: Fn(Command) + Send + 'static,
    N: Fn() -> u64 + Send + Sync + 'static,
{
    while samples.changed().await.is_ok() {
        if samples.borrow_and_update().is_none() {
            continue;
        }
        let start_epoch = suppress.epoch();
        let start_scene = state.now().1.setup.caption.scene;
        loop {
            let sleep = tokio::time::sleep(Duration::from_millis(CAPTION_GEO_DEBOUNCE_MS));
            tokio::pin!(sleep);
            tokio::select! {
                changed = samples.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    if samples.borrow_and_update().is_none() {
                        break;
                    }
                }
                () = &mut sleep => {
                    let sample = *samples.borrow_and_update();
                    let now = now_ms();
                    if suppress.is_suppressed(now) || suppress.epoch() != start_epoch {
                        break;
                    }
                    if let Some(rect) = sample.and_then(|s| s.to_rect()) {
                        let current = state.now().1;
                        let scene = current.setup.caption.scene;
                        let active = current.setup.caption.active();
                        if scene == start_scene
                            && current.captions
                            && !active.fullscreen
                            && active.geometry != Some(rect)
                        {
                            send_cmd(Command::CaptionGeometry { scene, rect });
                        }
                    }
                    break;
                }
            }
        }
    }
}

/// Waits until `session` becomes `None`, `is_recording_busy()` returns `false`, and
/// `wait_host_idle()` finishes, bounded by `max_ms`.
pub async fn await_clean_exit_with<B, H, HFut>(
    mut is_recording_busy: B,
    wait_host_idle: H,
    session: &mut Reading<Option<Session>>,
    max_ms: u64,
) where
    B: FnMut() -> bool,
    H: FnOnce(u64) -> HFut,
    HFut: std::future::Future<Output = ()>,
{
    let wait = tokio::time::timeout(Duration::from_millis(max_ms), async {
        while session.now().1.is_some() {
            if session.next().await.is_none() {
                break;
            }
        }
        while is_recording_busy() {
            tokio::time::sleep(Duration::from_millis(EXIT_CLEANUP_POLL_MS)).await;
        }
        wait_host_idle(max_ms).await;
    })
    .await;
    let _ = wait; // dropped: clean-exit wait budget elapsed; flush and quit proceed
}

/// Waits until `session` becomes `None`, active recording/seal tasks on `core` exit, and any
/// outbound hosting room finishes tearing down, bounded by `max_ms`.
pub async fn await_clean_exit(core: &Core, session: &mut Reading<Option<Session>>, max_ms: u64) {
    await_clean_exit_with(
        || core.running().iter().any(|r| r.tree == "recording" || r.task == "recording.seal"),
        |budget_ms| core.wait_host_idle(budget_ms),
        session,
        max_ms,
    )
    .await;
}

/// Synchronizes the macOS `NSWindow` content view and `WKWebView` subview bounds to match the
/// window frame on the OS main thread so entering or exiting fullscreen never leaves the webview
/// pinned at its prior size.
pub fn sync_macos_webview_bounds(window: &tauri::WebviewWindow) {
    #[cfg(target_os = "macos")]
    {
        let win = window.clone();
        let dispatch = window.run_on_main_thread(move || {
            sync_macos_content_bounds_on_main(&win);
        });
        let _ = dispatch; // dropped: fire-and-forget main-thread layout sync fails only during shutdown
    }
    #[cfg(not(target_os = "macos"))]
    let _ = window; // dropped: non-macOS platforms resize webview surfaces natively
}

/// Borrows the Tauri-owned `NSWindow` and `MainThreadMarker` strictly on the macOS main thread.
#[cfg(target_os = "macos")]
fn with_ns_window_on_main<R>(
    window: &tauri::WebviewWindow,
    f: impl FnOnce(&objc2_app_kit::NSWindow, objc2::MainThreadMarker) -> R,
) -> Option<R> {
    let raw = window.ns_window().ok()?;
    if raw.is_null() {
        return None;
    }
    let ns_win = unsafe { &*(raw as *const objc2_app_kit::NSWindow) };
    let mtm = unsafe { objc2::MainThreadMarker::new_unchecked() };
    Some(f(ns_win, mtm))
}

#[cfg(target_os = "macos")]
fn sync_macos_content_bounds_on_main(window: &tauri::WebviewWindow) {
    use objc2_app_kit::NSAutoresizingMaskOptions;

    with_ns_window_on_main(window, |ns_win, _| {
        let Some(content_view) = ns_win.contentView() else {
            return;
        };
        let target_size = ns_win.contentRectForFrameRect(ns_win.frame()).size;
        if content_view.frame().size != target_size {
            content_view.setFrameSize(target_size);
        }
        let mask = NSAutoresizingMaskOptions::ViewWidthSizable
            | NSAutoresizingMaskOptions::ViewHeightSizable;
        content_view.setAutoresizingMask(mask);
        content_view.setAutoresizesSubviews(true);
        let bounds = content_view.bounds();
        for subview in content_view.subviews() {
            subview.setAutoresizingMask(mask);
            if subview.frame() != bounds {
                subview.setFrame(bounds);
            }
        }
    });
}

#[cfg(target_os = "macos")]
fn screen_display_info(screen: &objc2_app_kit::NSScreen) -> DisplayInfo {
    let sf = screen.frame();
    let sv = screen.visibleFrame();
    DisplayInfo {
        frame: ScreenPoints {
            x: sf.origin.x,
            y: sf.origin.y,
            width: sf.size.width,
            height: sf.size.height,
        },
        visible: ScreenPoints {
            x: sv.origin.x,
            y: sv.origin.y,
            width: sv.size.width,
            height: sv.size.height,
        },
        scale: valid_scale(screen.backingScaleFactor()),
    }
}

#[cfg(target_os = "macos")]
fn macos_displays_on_main(mtm: objc2::MainThreadMarker) -> (Vec<DisplayInfo>, usize, f64) {
    use objc2_app_kit::NSScreen;

    let screens = NSScreen::screens(mtm);
    let main_frame = NSScreen::mainScreen(mtm).map(|s| s.frame());
    let mut displays = Vec::with_capacity(screens.len());
    let mut fallback_idx = 0usize;
    let mut primary_h = 0.0f64;

    for (idx, screen) in screens.into_iter().enumerate() {
        let sf = screen.frame();
        if idx == 0 {
            primary_h = sf.size.height;
        }
        if let Some(mf) = main_frame
            && sf == mf
        {
            fallback_idx = idx;
        }
        displays.push(screen_display_info(&screen));
    }

    if displays.is_empty()
        && let Some(main) = NSScreen::mainScreen(mtm)
    {
        primary_h = main.frame().size.height;
        displays.push(screen_display_info(&main));
    }

    (displays, fallback_idx, primary_h)
}

#[cfg(target_os = "macos")]
fn set_macos_frame_on_main(
    ns_win: &objc2_app_kit::NSWindow,
    pts: ScreenPoints,
    applied_px: WindowRect,
    geo: Option<&CaptionGeo>,
) {
    let mut frame = ns_win.frame();
    frame.origin.x = pts.x;
    frame.origin.y = pts.y;
    frame.size.width = pts.width;
    frame.size.height = pts.height;
    if let Some(g) = geo {
        g.suppress_now();
        g.seed_baseline(applied_px);
    }
    ns_win.setFrame_display_animate(frame, true, false);
    if let Some(g) = geo {
        g.suppress_now();
    }
}

#[cfg(target_os = "macos")]
fn apply_macos_physical_rect_on_main(
    window: &tauri::WebviewWindow,
    rect: WindowRect,
    geo: Option<&CaptionGeo>,
) {
    with_ns_window_on_main(window, |ns_win, mtm| {
        let (displays, fallback_idx, primary_h) = macos_displays_on_main(mtm);
        let Some((pts, applied_px)) = resolve_cocoa_frame(rect, &displays, fallback_idx, primary_h)
        else {
            return;
        };
        set_macos_frame_on_main(ns_win, pts, applied_px, geo);
    });
    sync_macos_content_bounds_on_main(window);
}

#[cfg(target_os = "macos")]
fn apply_macos_physical_size_on_main(
    window: &tauri::WebviewWindow,
    width: u32,
    height: u32,
    geo: Option<&CaptionGeo>,
) {
    use objc2_app_kit::NSScreen;

    with_ns_window_on_main(window, |ns_win, mtm| {
        let screens = NSScreen::screens(mtm);
        let primary_h = screens
            .firstObject()
            .or_else(|| NSScreen::mainScreen(mtm))
            .map_or(0.0, |s| s.frame().size.height);
        let factor = ns_win
            .screen()
            .or_else(|| NSScreen::mainScreen(mtm))
            .or_else(|| screens.firstObject())
            .map_or_else(
                || valid_scale(ns_win.backingScaleFactor()),
                |s| valid_scale(s.backingScaleFactor()),
            );
        let frame = ns_win.frame();
        let w_pt = f64::from(width) / factor;
        let h_pt = f64::from(height) / factor;
        let pts = ScreenPoints {
            x: frame.origin.x,
            y: frame.origin.y + frame.size.height - h_pt,
            width: w_pt,
            height: h_pt,
        };
        let applied_px = cocoa_points_to_physical_rect(pts, primary_h, factor);
        set_macos_frame_on_main(ns_win, pts, applied_px, geo);
    });
    sync_macos_content_bounds_on_main(window);
}

#[cfg(target_os = "macos")]
fn apply_macos_physical_position_on_main(
    window: &tauri::WebviewWindow,
    x: i32,
    y: i32,
    geo: Option<&CaptionGeo>,
) {
    with_ns_window_on_main(window, |ns_win, mtm| {
        let (displays, fallback_idx, primary_h) = macos_displays_on_main(mtm);
        let frame = ns_win.frame();
        let Some((pts, applied_px)) = resolve_cocoa_position(
            x,
            y,
            frame.size.width,
            frame.size.height,
            &displays,
            fallback_idx,
            primary_h,
        ) else {
            return;
        };
        set_macos_frame_on_main(ns_win, pts, applied_px, geo);
    });
    sync_macos_content_bounds_on_main(window);
}

/// Configures static creation-time invariants on the standalone captions window at startup without
/// touching dynamic visibility or window ordering (which belong exclusively to `CaptionWindowTracker`).
pub fn prepare_captions_window(window: &tauri::WebviewWindow) {
    #[cfg(target_os = "macos")]
    {
        let win = window.clone();
        let dispatch = window.run_on_main_thread(move || {
            use objc2_app_kit::NSWindow;

            let Ok(raw) = win.ns_window() else {
                return;
            };
            if raw.is_null() {
                return;
            }
            // SAFETY: `tauri::WebviewWindow::ns_window` returns a valid `NSWindow` pointer owned by
            // Tauri for the lifetime of the app, and this closure runs strictly on the main thread.
            let ns_win = unsafe { &*(raw as *const NSWindow) };
            ns_win.setHidesOnDeactivate(false);
            let _: () = unsafe { objc2::msg_send![ns_win, setRestorable: false] };
            ns_win.orderOut(None);
        });
        let _ = dispatch; // dropped: fire-and-forget startup invariant setup fails only during shutdown
    }
    #[cfg(not(target_os = "macos"))]
    let _ = window; // dropped: non-macOS platforms need no AppKit startup setup
}

#[cfg(target_os = "macos")]
static MACOS_CAPTION_PINNED: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "macos")]
static MACOS_CAPTION_FULLSCREEN: AtomicBool = AtomicBool::new(false);

#[cfg(target_os = "macos")]
fn apply_macos_caption_policy_on_main(
    window: &tauri::WebviewWindow,
    pinned: bool,
    fullscreen: bool,
    geo: Option<&CaptionGeo>,
) {
    use objc2_app_kit::{
        NSFloatingWindowLevel, NSNormalWindowLevel, NSScreen, NSStatusWindowLevel, NSWindow,
    };

    let Ok(raw) = window.ns_window() else {
        return;
    };
    if raw.is_null() {
        return;
    }
    // SAFETY: `tauri::WebviewWindow::ns_window` returns a valid `NSWindow` pointer owned by
    // Tauri for the lifetime of the app, and this helper runs strictly on the macOS main thread.
    let ns_win = unsafe { &*(raw as *const NSWindow) };
    ns_win.setHidesOnDeactivate(false);
    let shown_now = ns_win.isVisible();
    let policy = macos_caption_policy(shown_now, pinned, fullscreen);
    let level = match policy.level {
        MacWindowLevel::Normal => NSNormalWindowLevel,
        MacWindowLevel::Floating => NSFloatingWindowLevel,
        MacWindowLevel::Status => NSStatusWindowLevel,
    };
    ns_win.setLevel(level);
    ns_win.setCollectionBehavior(policy.collection.collection_behavior());
    if policy.maximize_to_visible_frame {
        // SAFETY: called strictly on the macOS main thread.
        let mtm = unsafe { objc2::MainThreadMarker::new_unchecked() };
        let screens = NSScreen::screens(mtm);
        if let Some(screen) =
            ns_win.screen().or_else(|| NSScreen::mainScreen(mtm)).or_else(|| screens.firstObject())
        {
            if let Some(g) = geo {
                g.suppress_now();
            }
            ns_win.setFrame_display_animate(screen.visibleFrame(), true, false);
            if let Some(g) = geo {
                g.suppress_now();
            }
            sync_macos_content_bounds_on_main(window);
        }
    }
    if policy.order_front {
        ns_win.orderFrontRegardless();
    }
}

#[cfg(target_os = "macos")]
fn apply_macos_default_frame_on_main(
    window: &tauri::WebviewWindow,
    scene: CaptionScene,
    top: bool,
    geo: Option<&CaptionGeo>,
) {
    use objc2_app_kit::NSScreen;

    with_ns_window_on_main(window, |ns_win, mtm| {
        let screens = NSScreen::screens(mtm);
        let Some(screen) =
            ns_win.screen().or_else(|| NSScreen::mainScreen(mtm)).or_else(|| screens.firstObject())
        else {
            return;
        };
        let primary_h =
            screens.firstObject().map_or(screen.frame().size.height, |s| s.frame().size.height);
        let info = screen_display_info(&screen);
        let target = default_scene_frame_cocoa(info.visible, scene, top);
        let applied_px = cocoa_points_to_physical_rect(target, primary_h, info.scale);
        set_macos_frame_on_main(ns_win, target, applied_px, geo);
    });
    sync_macos_content_bounds_on_main(window);
}

#[cfg(target_os = "macos")]
fn apply_macos_visibility_on_main(window: &tauri::WebviewWindow, show: bool) {
    use objc2_app_kit::NSWindow;

    let Ok(raw) = window.ns_window() else {
        return;
    };
    if raw.is_null() {
        return;
    }
    // SAFETY: `tauri::WebviewWindow::ns_window` returns a valid `NSWindow` pointer owned by
    // Tauri for the lifetime of the app, and this helper runs strictly on the macOS main thread.
    let ns_win = unsafe { &*(raw as *const NSWindow) };
    if show {
        if let Some(content_view) = ns_win.contentView() {
            for subview in content_view.subviews() {
                subview.setHidden(false);
            }
        }
        sync_macos_content_bounds_on_main(window);
        ns_win.orderFrontRegardless();
    } else {
        ns_win.orderOut(None);
    }
}

/// Immediately exits fullscreen and orders out the `captions` window on the OS main thread,
/// reconciling any visibility drift even when `State.captions` is already `false`.
pub fn hide_captions(app: &AppHandle) -> CaptionWindow {
    apply_captions(app, FORCE_HIDE_OPS)
}

/// Applies ordered [`CaptionWindowOp`]s to the `captions` window asynchronously on the OS main
/// thread so the Tokio pump task never blocks on WindowServer or AppKit animations.
pub fn apply_captions(app: &AppHandle, ops: &[CaptionWindowOp]) -> CaptionWindow {
    let Some(window) = app.get_webview_window("captions") else {
        return CaptionWindow::Missing;
    };
    let geo = app.try_state::<CaptionGeo>().map(|s| (*s).clone());
    if ops_place_window(ops)
        && let Some(ref g) = geo
    {
        g.suppress_now();
    }
    let ops = ops.to_vec();
    let win = window.clone();
    match window.run_on_main_thread(move || {
        let mut idx = 0usize;
        while idx < ops.len() {
            #[cfg(target_os = "macos")]
            match (&ops[idx], ops.get(idx + 1)) {
                (
                    CaptionWindowOp::SetSize { width, height },
                    Some(CaptionWindowOp::SetPosition { x, y }),
                )
                | (
                    CaptionWindowOp::SetPosition { x, y },
                    Some(CaptionWindowOp::SetSize { width, height }),
                ) => {
                    apply_macos_physical_rect_on_main(
                        &win,
                        WindowRect { x: *x, y: *y, width: *width, height: *height },
                        geo.as_ref(),
                    );
                    idx += 2;
                    continue;
                }
                _ => {}
            }
            let res = match ops[idx] {
                CaptionWindowOp::SetFullscreen(full) => {
                    #[cfg(target_os = "macos")]
                    {
                        MACOS_CAPTION_FULLSCREEN.store(full, Ordering::Release);
                        MACOS_CAPTION_PINNED.store(false, Ordering::Release);
                        apply_macos_caption_policy_on_main(&win, false, full, geo.as_ref());
                        Ok(())
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        if let Some(ref g) = geo {
                            g.suppress_now();
                        }
                        win.set_fullscreen(full)
                    }
                }
                CaptionWindowOp::PlaceDefault { scene, top } => {
                    #[cfg(target_os = "macos")]
                    {
                        apply_macos_default_frame_on_main(&win, scene, top, geo.as_ref());
                        Ok(())
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        let _ = top; // dropped: non-macOS default fallback uses window-manager placement
                        if let Some(ref g) = geo {
                            g.suppress_now();
                        }
                        if scene == CaptionScene::SelfView {
                            win.set_size(tauri::LogicalSize::new(
                                DEFAULT_SELF_VIEW_WIDTH_PT,
                                DEFAULT_SELF_VIEW_HEIGHT_PT,
                            ))
                        } else {
                            Ok(())
                        }
                    }
                }
                CaptionWindowOp::SetSize { width, height } => {
                    #[cfg(target_os = "macos")]
                    {
                        apply_macos_physical_size_on_main(&win, width, height, geo.as_ref());
                        Ok(())
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        if let Some(ref g) = geo {
                            g.suppress_now();
                        }
                        win.set_size(tauri::PhysicalSize::new(width, height))
                    }
                }
                CaptionWindowOp::SetPosition { x, y } => {
                    #[cfg(target_os = "macos")]
                    {
                        apply_macos_physical_position_on_main(&win, x, y, geo.as_ref());
                        Ok(())
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        if let Some(ref g) = geo {
                            g.suppress_now();
                        }
                        win.set_position(tauri::PhysicalPosition::new(x, y))
                    }
                }
                CaptionWindowOp::SetAlwaysOnTop(top) => {
                    #[cfg(target_os = "macos")]
                    {
                        MACOS_CAPTION_PINNED.store(top, Ordering::Release);
                        let full = MACOS_CAPTION_FULLSCREEN.load(Ordering::Acquire);
                        apply_macos_caption_policy_on_main(&win, top, full, geo.as_ref());
                        Ok(())
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        let top_res = win.set_always_on_top(top);
                        let _ = win.set_visible_on_all_workspaces(top); // dropped: best-effort cross-space pin on non-macOS window managers
                        top_res
                    }
                }
                CaptionWindowOp::SetIgnoreCursorEvents(pass) => win.set_ignore_cursor_events(pass),
                CaptionWindowOp::Show => {
                    #[cfg(target_os = "macos")]
                    {
                        apply_macos_visibility_on_main(&win, true);
                        Ok(())
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        win.show()
                    }
                }
                CaptionWindowOp::Hide => {
                    #[cfg(target_os = "macos")]
                    {
                        apply_macos_visibility_on_main(&win, false);
                        Ok(())
                    }
                    #[cfg(not(target_os = "macos"))]
                    {
                        win.hide()
                    }
                }
            };
            let _ = res; // dropped: best-effort main-thread OS window mutation; failures are non-fatal
            idx += 1;
        }
    }) {
        Ok(()) => CaptionWindow::Ok,
        Err(_) => CaptionWindow::Failed,
    }
}

/// Orthogonal OS power-prevention requirements derived purely from `State` and active recording.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PowerPolicy {
    pub system_awake: bool,
    pub display_awake: bool,
}

impl PowerPolicy {
    /// Computes system-awake (`recording || venue_active_not_paused`) and display-awake
    /// (`state.captions || venue_stage_view`) flags.
    pub const fn from_state(state: &State, recording: bool) -> Self {
        let venue_active_not_paused =
            matches!(state.venue.phase, VenuePhase::Armed | VenuePhase::Capturing);
        let venue_stage_view =
            !matches!(state.venue.phase, VenuePhase::Off) && state.setup.venue.stage_view;
        Self {
            system_awake: recording || venue_active_not_paused,
            display_awake: state.captions || venue_stage_view,
        }
    }
}

/// macOS `/usr/bin/caffeinate` argument vector for `policy`, or `None` when idle.
pub fn caffeinate_args(policy: PowerPolicy, pid: &str) -> Option<Vec<String>> {
    match (policy.system_awake, policy.display_awake) {
        (false, false) => None,
        (true, false) => Some(vec!["-i".into(), "-m".into(), "-s".into(), "-w".into(), pid.into()]),
        (false, true) => Some(vec!["-d".into(), "-w".into(), pid.into()]),
        (true, true) => {
            Some(vec!["-d".into(), "-i".into(), "-m".into(), "-s".into(), "-w".into(), pid.into()])
        }
    }
}

/// Win32 `ES_CONTINUOUS` flag for `SetThreadExecutionState`.
pub const WIN_ES_CONTINUOUS: u32 = 0x8000_0000;
/// Win32 `ES_SYSTEM_REQUIRED` flag preventing idle system sleep.
pub const WIN_ES_SYSTEM_REQUIRED: u32 = 0x0000_0001;
/// Win32 `ES_DISPLAY_REQUIRED` flag preventing display sleep.
pub const WIN_ES_DISPLAY_REQUIRED: u32 = 0x0000_0002;

/// Win32 `SetThreadExecutionState` bitmask for `policy`.
pub const fn windows_execution_flags(policy: PowerPolicy) -> u32 {
    let mut flags = WIN_ES_CONTINUOUS;
    if policy.system_awake {
        flags |= WIN_ES_SYSTEM_REQUIRED;
    }
    if policy.display_awake {
        flags |= WIN_ES_DISPLAY_REQUIRED;
    }
    flags
}

#[cfg(target_os = "windows")]
unsafe extern "system" {
    fn SetThreadExecutionState(es_flags: u32) -> u32;
}

/// Applies Win32 `EXECUTION_STATE` bitmask on the calling worker thread (`SetThreadExecutionState`
/// accepts a plain `u32` flag value with no pointers).
#[cfg(target_os = "windows")]
fn apply_windows_execution_state(flags: u32) {
    let _ = unsafe { SetThreadExecutionState(flags) }; // dropped: Win32 returns previous execution flags
}

/// Dual-tier system and display sleep guard owned by a single supervised shell task: zero locks,
/// and on macOS `caffeinate -w <pid>` automatically exits if the process ever crashes.
#[derive(Default)]
pub struct PowerGuard {
    applied: PowerPolicy,
    #[cfg(target_os = "macos")]
    child: Option<std::process::Child>,
}

impl PowerGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub const fn applied(&self) -> PowerPolicy {
        self.applied
    }

    pub fn set_policy(&mut self, policy: PowerPolicy) {
        #[cfg(target_os = "macos")]
        {
            use std::process::{Command as ProcessCommand, Stdio};
            let child_alive =
                self.child.as_mut().is_some_and(|c| c.try_wait().ok().flatten().is_none());
            if policy == self.applied && (policy == PowerPolicy::default() || child_alive) {
                return;
            }
            if let Some(mut prev) = self.child.take() {
                let _ = prev.kill(); // dropped: child may already have exited
                let _ = prev.wait(); // dropped: best-effort reap before applying next power policy
            }
            let pid = std::process::id().to_string();
            if let Some(args) = caffeinate_args(policy, &pid) {
                self.child = ProcessCommand::new("/usr/bin/caffeinate")
                    .args(&args)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .ok(); // dropped: caffeinate is best-effort sleep guard on macOS
            }
            self.applied = policy;
        }
        #[cfg(target_os = "windows")]
        {
            if policy != self.applied {
                apply_windows_execution_state(windows_execution_flags(policy));
                self.applied = policy;
            }
        }
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        {
            self.applied = policy;
        }
    }
}

impl Drop for PowerGuard {
    fn drop(&mut self) {
        self.set_policy(PowerPolicy::default());
    }
}

/// Prevents the display from sleeping while the standalone captions window is open.
#[derive(Default)]
pub struct DisplaySleep {
    guard: PowerGuard,
}

impl DisplaySleep {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_active(&mut self, active: bool) {
        self.guard.set_policy(PowerPolicy { system_awake: false, display_awake: active });
    }
}

/// Watches `state` and `session` and applies orthogonal system-awake and display-awake policies
/// through `apply` whenever the computed [`PowerPolicy`] changes.
pub async fn run_power_guard_with<F>(
    mut state: Reading<State>,
    mut session: Reading<Option<Session>>,
    mut apply: F,
) where
    F: AsyncFnMut(PowerPolicy),
{
    let mut current = PowerPolicy::default();
    let initial = PowerPolicy::from_state(&state.now().1, session.now().1.is_some());
    if initial != current {
        current = initial;
        apply(current).await;
    }
    loop {
        tokio::select! {
            res = state.next() => {
                if res.is_none() {
                    break;
                }
            }
            res = session.next() => {
                if res.is_none() {
                    break;
                }
            }
        }
        let want = PowerPolicy::from_state(&state.now().1, session.now().1.is_some());
        if want != current {
            current = want;
            apply(current).await;
        }
    }
    if current != PowerPolicy::default() {
        apply(PowerPolicy::default()).await;
    }
}

/// Watches `state` and `session` and updates the OS [`PowerGuard`] on `tree`'s blocking pool.
pub async fn run_power_guard(tree: Tree, state: Reading<State>, session: Reading<Option<Session>>) {
    let mut guard = Some(PowerGuard::new());
    run_power_guard_with(state, session, async move |policy| {
        if let Some(mut g) = guard.take()
            && let Ok(returned) = tree
                .blocking("shell.sleep", move || {
                    g.set_policy(policy);
                    g
                })
                .await
        {
            guard = Some(returned);
        }
    })
    .await;
}

/// Watches `state.captions` and toggles display-sleep prevention on the blocking pool without
/// holding any lock or stalling Tokio async workers on process spawn/wait syscalls.
pub async fn run_display_sleep(tree: Tree, mut state: Reading<State>) {
    let mut guard = Some(DisplaySleep::new());
    let mut active = false;

    let initial = state.now().1.captions;
    if initial {
        active = true;
        if let Some(mut current) = guard.take()
            && let Ok(returned) = tree
                .blocking("shell.sleep", move || {
                    current.set_active(true);
                    current
                })
                .await
        {
            guard = Some(returned);
        }
    }
    while let Some((_, next)) = state.next().await {
        let want = next.captions;
        if want == active {
            continue;
        }
        active = want;
        if let Some(mut current) = guard.take()
            && let Ok(returned) = tree
                .blocking("shell.sleep", move || {
                    current.set_active(want);
                    current
                })
                .await
        {
            guard = Some(returned);
        }
    }
    if active && let Some(mut current) = guard.take() {
        let _ = tree.blocking("shell.sleep", move || current.set_active(false)).await; // dropped: best-effort reap on shutdown
    }
}
