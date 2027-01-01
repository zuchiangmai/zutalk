//! Non-blocking caption window state machine, lock-free geometry debouncer, and Tauri adapter
//! (`P1.md` §3.9, `P5.md` §3.4, `P5-03`).
//!
//! Never holds locks, never calls `block_on`, and never queries main-thread window properties
//! (`inner_size`, `outer_position`, `scale_factor`, etc. — enforced by `shell.sh`).

use std::sync::Arc;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};
#[cfg(not(target_os = "macos"))]
use tauri::{AppHandle, Manager};
use tokio::sync::watch;
use zutalk_core::app::hub::Core;
use zutalk_core::app::proto::{CaptionScene, Command, Session, State, VenuePhase, WindowRect};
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
/// Default floating `SelfView` width in logical/Cocoa points (`tauri.conf.json`).
pub const DEFAULT_SELF_VIEW_WIDTH_PT: f64 = 900.0;
/// Default floating `SelfView` height in logical/Cocoa points (`tauri.conf.json`).
pub const DEFAULT_SELF_VIEW_HEIGHT_PT: f64 = 220.0;
/// Returns monotonic process-local milliseconds for lock-free suppression deadlines.
pub fn monotonic_ms() -> u64 {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    ORIGIN.get_or_init(Instant::now).elapsed().as_millis() as u64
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

/// Immediately exits fullscreen and orders out the `captions` window on the OS main thread,
/// reconciling any visibility drift even when `State.captions` is already `false`.
#[cfg(not(target_os = "macos"))]
pub fn hide_captions(app: &AppHandle) -> CaptionWindow {
    apply_captions(app, FORCE_HIDE_OPS)
}

/// Positions the default window inside the monitor work area, including negative origins.
pub fn caption_default_rect(
    area: WindowRect,
    dpi: u32,
    scene: CaptionScene,
    top: bool,
) -> WindowRect {
    /// Windows logical pixels are defined at 96 DPI.
    const BASE_DPI: f64 = 96.0;
    let scale = f64::from(dpi) / BASE_DPI;
    let width = if scene == CaptionScene::Band {
        area.width
    } else {
        area.width.min((DEFAULT_SELF_VIEW_WIDTH_PT * scale).round() as u32)
    };
    let height = area.height.min((DEFAULT_SELF_VIEW_HEIGHT_PT * scale).round() as u32);
    let y_offset = if scene == CaptionScene::Band {
        if top { 0 } else { area.height - height }
    } else {
        (area.height - height) / 2
    };
    WindowRect {
        x: area.x.saturating_add_unsigned((area.width - width) / 2),
        y: area.y.saturating_add_unsigned(y_offset),
        width,
        height,
    }
}

#[cfg(target_os = "windows")]
fn place_default(win: &tauri::WebviewWindow, scene: CaptionScene, top: bool) -> tauri::Result<()> {
    use windows_sys::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow,
    };
    use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;

    let hwnd = win.hwnd()?.0;
    let mut info =
        MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    let monitor = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi == 0 || unsafe { GetMonitorInfoW(monitor, &mut info) } == 0 {
        return win.center();
    }
    let work = info.rcWork;
    let area = WindowRect {
        x: work.left,
        y: work.top,
        width: work.right.abs_diff(work.left),
        height: work.bottom.abs_diff(work.top),
    };
    let rect = caption_default_rect(area, dpi, scene, top);
    win.set_size(tauri::PhysicalSize::new(rect.width, rect.height))?;
    win.set_position(tauri::PhysicalPosition::new(rect.x, rect.y))
}

/// Applies ordered [`CaptionWindowOp`]s to the `captions` window asynchronously on the OS main
/// thread so the Tokio pump task never blocks on WindowServer or AppKit animations.
#[cfg(not(target_os = "macos"))]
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
        for op in ops {
            let result = match op {
                CaptionWindowOp::SetFullscreen(full) => win.set_fullscreen(full),
                #[cfg(target_os = "windows")]
                CaptionWindowOp::PlaceDefault { scene, top } => place_default(&win, scene, top),
                #[cfg(not(target_os = "windows"))]
                CaptionWindowOp::PlaceDefault { scene: CaptionScene::SelfView, .. } => win
                    .set_size(tauri::LogicalSize::new(
                        DEFAULT_SELF_VIEW_WIDTH_PT,
                        DEFAULT_SELF_VIEW_HEIGHT_PT,
                    )),
                #[cfg(not(target_os = "windows"))]
                CaptionWindowOp::PlaceDefault { .. } => Ok(()),
                CaptionWindowOp::SetSize { width, height } => {
                    win.set_size(tauri::PhysicalSize::new(width, height))
                }
                CaptionWindowOp::SetPosition { x, y } => {
                    win.set_position(tauri::PhysicalPosition::new(x, y))
                }
                CaptionWindowOp::SetAlwaysOnTop(top) => {
                    let result = win.set_always_on_top(top);
                    let _ = win.set_visible_on_all_workspaces(top); // dropped: some window managers do not expose workspaces
                    result
                }
                CaptionWindowOp::SetIgnoreCursorEvents(pass) => win.set_ignore_cursor_events(pass),
                CaptionWindowOp::Show => win.show(),
                CaptionWindowOp::Hide => win.hide(),
            };
            if result.is_err() {
                zutalk_log::warn!("shell.captions.style", code = "failed");
            }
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

/// One policy may wait while the power thread applies the previous change.
#[cfg(target_os = "windows")]
const POWER_POLICY_MSGS: usize = 1;

/// Keeps continuous requests and their reset on the same OS thread.
#[cfg(target_os = "windows")]
struct PowerThread {
    tx: zutalk_core::rt::queue::ThreadTx<PowerPolicy>,
    handle: std::thread::JoinHandle<()>,
}

#[cfg(target_os = "windows")]
impl PowerThread {
    fn start(stats: &zutalk_core::rt::stats::Stats) -> Self {
        use zutalk_core::rt::queue;
        let (tx, rx) = queue::threads(stats, "shell.power", POWER_POLICY_MSGS, queue::Full::Wait);
        let handle = zutalk_core::rt::supervise::thread("shell.power", move || {
            while let Some(policy) = rx.recv() {
                if unsafe { SetThreadExecutionState(windows_execution_flags(policy)) } == 0 {
                    zutalk_log::warn!("shell.power", code = "failed");
                }
            }
            if unsafe { SetThreadExecutionState(WIN_ES_CONTINUOUS) } == 0 {
                zutalk_log::warn!("shell.power", code = "reset");
            }
        });
        Self { tx, handle }
    }

    fn stop(self) {
        drop(self.tx);
        if self.handle.join().is_err() {
            zutalk_log::warn!("shell.power", code = "join");
        }
    }
}

/// Dual-tier system and display sleep guard owned by a single supervised shell task: zero locks,
/// and on macOS `caffeinate -w <pid>` automatically exits if the process ever crashes.
#[derive(Default)]
pub struct PowerGuard {
    applied: PowerPolicy,
    #[cfg(target_os = "windows")]
    worker: Option<PowerThread>,
    #[cfg(target_os = "windows")]
    stats: zutalk_core::rt::stats::Stats,
    #[cfg(target_os = "macos")]
    child: Option<std::process::Child>,
}

impl PowerGuard {
    pub fn new() -> Self {
        Self::default()
    }

    fn supervised(tree: &Tree) -> Self {
        #[cfg(target_os = "windows")]
        {
            let mut guard = Self::new();
            guard.stats = tree.stats().clone();
            guard
        }
        #[cfg(not(target_os = "windows"))]
        {
            let _tree = tree;
            Self::new()
        }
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
                if policy == PowerPolicy::default() {
                    if let Some(worker) = self.worker.take() {
                        worker.stop();
                    }
                } else if self
                    .worker
                    .get_or_insert_with(|| PowerThread::start(&self.stats))
                    .tx
                    .send_blocking(policy)
                    .is_err()
                {
                    zutalk_log::warn!("shell.power", code = "closed");
                    if let Some(worker) = self.worker.take() {
                        worker.stop();
                    }
                    let replacement = PowerThread::start(&self.stats);
                    if replacement.tx.send_blocking(policy).is_err() {
                        replacement.stop();
                        self.applied = PowerPolicy::default();
                        return;
                    }
                    self.worker = Some(replacement);
                }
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
    let mut guard = Some(PowerGuard::supervised(&tree));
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
    let mut guard = Some(DisplaySleep { guard: PowerGuard::supervised(&tree) });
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
