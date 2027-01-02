//! The shell: thin wiring between Tauri, the supervised `shell` tree, and `zutalk-core`
//! (`P1.md` §3.9, `P1-23`, `P1-24`). All commands are async, nothing holds a lock, and nothing
//! waits on the main thread.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

#[cfg(target_os = "macos")]
mod native;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};
use tauri::{Manager, RunEvent, State, WebviewWindow, WindowEvent, ipc::Channel};
use tauri_plugin_clipboard_manager::ClipboardExt;
use zutalk::pump::{self, Joins, SHELL_JOINS_MSGS};
use zutalk::{beat, instance, updates, windows};
use zutalk_core::app::hub::{Clip, Config, Core};
use zutalk_core::app::proto::{Command, Event, Query, QueryReply, Session};
use zutalk_core::app::reporting::TelemetryConfig;
use zutalk_core::id::keys;
use zutalk_core::record::migrate::HANDOVER_HELPER_NAME;
use zutalk_core::rt::queue::{self, Full};
use zutalk_core::rt::signal::Reading;
use zutalk_core::rt::stats::{Counter, Spread};
use zutalk_core::rt::supervise::Tree;
use zutalk_log::{LOG_FLUSH_WAIT_MS, info, warn};

/// Exit lifecycle state before any quit or main-window close request.
const EXIT_IDLE: u8 = 0;
/// Exit lifecycle state while awaiting active recording seal and outbound room teardown.
const EXIT_DRAINING: u8 = 1;
/// Exit lifecycle state once teardown and log flush have completed.
const EXIT_READY: u8 = 2;
/// Max wait for active recording teardown and outbound room `gone` during clean desktop exit (`P5.md` §3.4).
const EXIT_CLEANUP_WAIT_MS: u64 = 2_000;

/// Locates the optional bundled 0.8 handover helper inside the macOS app bundle so users
/// upgrading directly from 0.8.5/0.8.6 on the main Sparkle channel migrate in one hop.
fn find_handover_helper() -> Option<PathBuf> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let macos_dir = exe.parent()?;
    let contents_dir = macos_dir.parent();
    let candidates = [
        contents_dir.map(|c| c.join("Helpers").join(HANDOVER_HELPER_NAME)),
        Some(macos_dir.join(HANDOVER_HELPER_NAME)),
        contents_dir.map(|c| c.join("Resources").join(HANDOVER_HELPER_NAME)),
    ];
    candidates.into_iter().flatten().find(|path| path.is_file())
}

struct UiVitals {
    gap_ms: Spread,
    gaps: Counter,
}

#[tauri::command]
async fn dispatch(
    command: Command,
    app: tauri::AppHandle,
    core: State<'_, Core>,
) -> Result<(), String> {
    #[cfg(not(target_os = "macos"))]
    if matches!(command, Command::Captions { show: false }) {
        let _ = windows::hide_captions(&app); // dropped: the webview may already be gone
    }
    #[cfg(target_os = "macos")]
    let _ = app; // dropped: native panels observe the resulting application state
    core.send(command).map_err(str::to_owned)
}

/// Only the main window can open this fixed OS privacy panel. No caller-supplied URL or command.
#[tauri::command]
async fn microphone_settings(window: WebviewWindow) -> bool {
    if window.label() != "main" {
        return false;
    }
    #[cfg(target_os = "macos")]
    let target = (
        "/usr/bin/open",
        "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone",
    );
    #[cfg(target_os = "windows")]
    let target = ("explorer.exe", "ms-settings:privacy-microphone");
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    {
        tokio::process::Command::new(target.0)
            .arg(target.1)
            .status()
            .await
            .is_ok_and(|s| s.success())
    }
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    false
}

#[tauri::command]
async fn caption_output(
    window: WebviewWindow,
    action: serde_json::Value,
) -> Result<(), &'static str> {
    #[cfg(target_os = "macos")]
    if window.label() == "main" {
        return native::output(window.app_handle().clone(), action).await;
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (window, action); // dropped: only the native Mac presenter accepts this control
    Err("captions.output")
}

#[tauri::command]
async fn query(query: Query, core: State<'_, Core>) -> Result<QueryReply, String> {
    core.query(query).await.map_err(str::to_owned)
}

#[tauri::command]
async fn subscribe(
    window: WebviewWindow,
    channel: Channel<Event>,
    joins: State<'_, Joins<Channel<Event>>>,
) -> Result<(), String> {
    joins.send((window.label().to_owned(), channel)).await.map_err(|_| "busy".to_owned())
}

#[tauri::command(rename_all = "snake_case")]
async fn drawn(
    window: WebviewWindow,
    seq: u64,
    gap_ms: u32,
    gaps: u32,
    core: State<'_, Core>,
    vitals: State<'_, UiVitals>,
) -> Result<(), String> {
    core.drawn(seq);
    beat::note_frame_gap(window.label(), gap_ms, gaps, &vitals.gap_ms, &vitals.gaps);
    Ok(())
}

fn main() {
    let context = tauri::generate_context!();
    #[cfg(target_os = "macos")]
    let context = {
        let mut native = context;
        native.config_mut().app.windows.retain(|window| window.label != "captions");
        native
    };
    let built = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init()) // the paths of an import and an export
        // For the core alone: the page has no permission to the clipboard through it.
        .plugin(tauri_plugin_clipboard_manager::init())
        // For the shell alone: the page can neither look for a version nor install one.
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            let data = app.path().app_data_dir()?;
            let server = option_env!("ZUTALK_SERVER").unwrap_or("https://zuchiangmai.com");
            let rooms = option_env!("ZUTALK_ROOMS").unwrap_or("https://zutalk.exe.xyz");
            let base = Config::new(data.clone(), server).from_env();
            // The log first, so that all after it is said; without one the app still starts.
            let telemetry_tap =
                match zutalk_log::install(&base.logs(), "zutalk", base.log, cfg!(debug_assertions))
                {
                    Ok(guard) => {
                        let tap = guard.tap();
                        let _ = app.manage(guard); // dropped: `false` only if one was managed already
                        tap
                    }
                    Err(error) => {
                        eprintln!("ZuTalk has no log: {error}"); // before the log: none
                        None
                    }
                };
            info!(
                "app.start",
                version = env!("CARGO_PKG_VERSION"),
                os = std::env::consts::OS,
                arch = std::env::consts::ARCH,
                level = base.log.code()
            );
            match instance::acquire(&data) {
                Ok(lock) => {
                    let _ = app.manage(lock); // dropped: `false` only if one was managed already
                }
                Err(instance::AcquireError::AlreadyRunning) => {
                    warn!("app.instance", code = "busy");
                    let _ = zutalk_log::flush(LOG_FLUSH_WAIT_MS); // dropped: exiting duplicate instance
                    std::process::exit(0);
                }
                Err(instance::AcquireError::Io(error)) => {
                    warn!("app.instance", code = "error");
                    return Err(error.into());
                }
            }
            keys::open_store(&data).map_err(|end| format!("{end:?}"))?;
            let primary = app.config().identifier == "xyz.voice.zutalk";
            let old = (cfg!(target_os = "macos") && primary)
                .then_some(app.path().data_dir()?.join("ZuTalk"));
            let handover_helper = find_handover_helper();
            let clipboard = app.handle().clone();
            let clip: Clip = Arc::new(move |text| {
                let app_clip = clipboard.clone();
                let owned = text.to_owned();
                clipboard
                    .run_on_main_thread(move || {
                        let _ = app_clip.clipboard().write_text(owned); // dropped: best-effort main-thread pasteboard write
                    })
                    .is_ok()
            });

            // Enter Tauri's Tokio runtime synchronously: Core::start and Tree only spawn tasks.
            let runtime = tauri::async_runtime::handle();
            let _entered = runtime.inner().enter();

            let update_slot = Arc::new(OnceLock::new());
            let check_update = updates::checker(update_slot.clone());
            let install = updates::installer(update_slot.clone());
            let config = Config {
                rooms: rooms.into(),
                old,
                handover_helper,
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                title_model: native::title_model(&data),
                clip,
                check_update,
                install,
                telemetry: TelemetryConfig::production(rooms, telemetry_tap),
                ..base
            };
            let (core, outlet) = Core::start(config).map_err(|end| format!("{end:?}"))?;
            let shell = Tree::root("shell", core.stats());
            let ui_vitals = UiVitals {
                gap_ms: shell.stats().spread("ui.gap_ms"),
                gaps: shell.stats().counter("ui.gaps"),
            };
            let (update_tx, update_rx) = updates::channel(shell.stats());
            app.manage(updates::Options::load(data.join("update-channel"), update_tx.clone()));
            let _ = update_slot.set(update_tx); // dropped: initialized once before any update call
            let (joins_tx, joins_rx) = queue::bounded::<(String, Channel<Event>)>(
                shell.stats(),
                "shell.joins",
                SHELL_JOINS_MSGS,
                Full::Wait,
            );
            // Manage Core before starting shell tasks so handle.state::<Core>() is always ready.
            app.manage(core);
            app.manage(ui_vitals);
            app.manage(outlet.state.clone());
            #[cfg(not(target_os = "macos"))]
            let state_reading = outlet.state.clone();
            let sleep_reading = outlet.state.clone();
            let sleep_session = outlet.session.clone();
            let _ = app.manage(outlet.session.clone()); // dropped: `false` only if one was managed already
            let handle_pushed = app.handle().clone();
            #[cfg(target_os = "macos")]
            let output = native::install(app.handle(), &outlet)?;
            #[cfg(not(target_os = "macos"))]
            let output = {
                let handle = app.handle().clone();
                pump::CaptionOutput::Web(Box::new(move |ops| windows::apply_captions(&handle, ops)))
            };
            let _kept = pump::start(
                &shell,
                outlet,
                joins_rx,
                move |seq| handle_pushed.state::<Core>().pushed(seq),
                output,
            );
            if let Some(main_win) = app.get_webview_window("main") {
                windows::sync_macos_webview_bounds(&main_win);
                let main_close_handle = app.handle().clone();
                let main_win_hide = main_win.clone();
                let main_win_resize = main_win.clone();
                main_win.on_window_event(move |event| match event {
                    WindowEvent::Resized(_) => {
                        windows::sync_macos_webview_bounds(&main_win_resize);
                    }
                    WindowEvent::CloseRequested { api, .. } => {
                        #[cfg(target_os = "macos")]
                        {
                            api.prevent_close();
                            let _ = main_win_hide.hide(); // dropped: best-effort macOS window hide so Dock reopen restores main
                        }
                        #[cfg(not(target_os = "macos"))]
                        {
                            let _ = windows::hide_captions(&main_close_handle); // dropped: immediate idempotent OS hide when main window closes
                            let sent = main_close_handle
                                .state::<Core>()
                                .send(Command::Captions { show: false });
                            let _ = sent; // dropped: core closed on exit
                            let recording_active = main_close_handle
                                .try_state::<Reading<Option<Session>>>()
                                .is_some_and(|s| s.now().1.is_some());
                            let core = main_close_handle.state::<Core>();
                            let scheduled =
                                main_close_handle.state::<updates::Options>().scheduled();
                            if recording_active || core.is_recording_or_hosting() || scheduled {
                                api.prevent_close();
                                let _ = main_win_hide.hide(); // dropped: hide window while active recording/hosting shuts down cleanly
                            } else {
                                let _ = (&api, &main_win_hide); // dropped: non-macOS closes main window and exits app
                            }
                            main_close_handle.exit(0);
                        }
                    }
                    WindowEvent::Destroyed => {
                        #[cfg(not(target_os = "macos"))]
                        let _ = windows::hide_captions(&main_close_handle); // dropped: hide captions if main window is destroyed
                        let sent = main_close_handle
                            .state::<Core>()
                            .send(Command::Captions { show: false });
                        let _ = sent; // dropped: core closed on exit
                    }
                    _ => {}
                });
            }
            #[cfg(not(target_os = "macos"))]
            if let Some(cap_win) = app.get_webview_window("captions") {
                let (geo, geo_rx) = windows::CaptionGeo::new();
                let _ = app.manage(geo.clone()); // dropped: `false` only if one was managed already
                let close_handle = app.handle().clone();
                let cap_win_resize = cap_win.clone();
                let geo_move = geo.clone();
                let geo_resize = geo.clone();
                cap_win.on_window_event(move |event| match event {
                    WindowEvent::Moved(pos) => {
                        geo_move.note_move(pos.x, pos.y);
                    }
                    WindowEvent::Resized(size) => {
                        windows::sync_macos_webview_bounds(&cap_win_resize);
                        geo_resize.note_resize(size.width, size.height);
                    }
                    WindowEvent::CloseRequested { api, .. } => {
                        api.prevent_close();
                        let _ = windows::hide_captions(&close_handle); // dropped: immediate idempotent OS hide on window close request
                        let sent =
                            close_handle.state::<Core>().send(Command::Captions { show: false });
                        let _ = sent; // dropped: core closed on exit
                    }
                    _ => {}
                });
                let geo_handle = app.handle().clone();
                shell.spawn(
                    "shell.captions_geo",
                    windows::run_geometry_saver_guarded(
                        geo_rx,
                        state_reading,
                        geo.suppress(),
                        windows::monotonic_ms,
                        move |cmd| {
                            let _ = geo_handle.state::<Core>().send(cmd); // dropped: core closed on exit
                        },
                    ),
                );
            }
            let beat_handle = app.handle().clone();
            shell.spawn(
                "shell.power_guard",
                windows::run_power_guard(shell.clone(), sleep_reading, sleep_session),
            );
            shell.spawn(
                "shell.beat",
                beat::run(
                    move |work| beat_handle.run_on_main_thread(work).is_ok(),
                    shell.stats().clone(),
                ),
            );
            updates::start(&shell, app.handle().clone(), update_rx, primary && !tauri::is_dev());
            #[cfg(target_os = "macos")]
            if let Ok(menu) = tauri::menu::Menu::default(app.handle()) {
                if let Ok(items) = menu.items()
                    && let Some(tauri::menu::MenuItemKind::Submenu(app_menu)) = items.first()
                    && let Ok(check_item) = tauri::menu::MenuItem::with_id(
                        app,
                        "check_updates",
                        "Check for Updates…",
                        true,
                        None::<&str>,
                    )
                {
                    let _ = app_menu.insert(&check_item, 1); // dropped: menu falls back to default items if insertion fails
                }
                let _ = app.set_menu(menu); // dropped: app still runs if native menu replacement fails
                app.on_menu_event(|handle, event| {
                    if event.id().as_ref() == "check_updates" {
                        let _ = handle.state::<Core>().send(Command::CheckUpdate); // dropped: core busy or closing
                    }
                });
            }
            let _ = app.manage(shell); // dropped: `false` only if one was managed already
            app.manage(joins_tx);
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            dispatch,
            microphone_settings,
            caption_output,
            subscribe,
            drawn,
            query,
            zutalk::updates::update_options,
            zutalk::diagnostics::diagnostic_file
        ])
        .build(context);
    match built {
        // On clean exit while recording or hosting, stop cleanly before exiting; always flush logs.
        Ok(app) => {
            let exit_phase = Arc::new(AtomicU8::new(EXIT_IDLE));
            app.run(move |handle, event| match event {
                #[cfg(target_os = "macos")]
                RunEvent::Reopen { .. } => {
                    if let Some(main_win) = handle.get_webview_window("main") {
                        let _ = main_win.show(); // dropped: best-effort restore when Dock icon is clicked
                        let _ = main_win.set_focus(); // dropped: best-effort focus when Dock icon is clicked
                    }
                }
                RunEvent::ExitRequested { api, .. } => {
                    match exit_phase.load(Ordering::Acquire) {
                        EXIT_READY => {}
                        EXIT_DRAINING => {
                            api.prevent_exit();
                        }
                        _ => {
                            if exit_phase
                                .compare_exchange(
                                    EXIT_IDLE,
                                    EXIT_DRAINING,
                                    Ordering::AcqRel,
                                    Ordering::Acquire,
                                )
                                .is_ok()
                            {
                                #[cfg(target_os = "macos")]
                                native::shutdown();
                                #[cfg(not(target_os = "macos"))]
                                let _ = windows::hide_captions(handle); // dropped: ensure captions overlay hides on app exit
                                let core = handle.state::<Core>();
                                let mut session = handle
                                    .try_state::<Reading<Option<Session>>>()
                                    .map(|s| (*s).clone());
                                let recording_active =
                                    session.as_ref().is_some_and(|s| s.now().1.is_some());
                                let hosting_active = core.is_hosting();
                                let scheduled = handle.state::<updates::Options>().scheduled();
                                if scheduled
                                    || recording_active
                                    || hosting_active
                                    || core.is_recording_or_hosting()
                                {
                                    api.prevent_exit();
                                    if recording_active {
                                        let _ = core.send(Command::Stop); // dropped: core closed on exit
                                    }
                                    if hosting_active {
                                        let _ = core.send(Command::StopOutbound); // dropped: core closed on exit
                                    }
                                    let exit_handle = handle.clone();
                                    let exit_flag = exit_phase.clone();
                                    let watchdog_done =
                                        Arc::new(std::sync::atomic::AtomicBool::new(false));
                                    instance::arm_exit_watchdog(watchdog_done.clone(), scheduled);
                                    handle.state::<Tree>().spawn("shell.exit_clean", async move {
                                        if let Some(ref mut sess) = session {
                                            windows::await_clean_exit(
                                                &exit_handle.state::<Core>(),
                                                sess,
                                                EXIT_CLEANUP_WAIT_MS,
                                            )
                                            .await;
                                        }
                                        exit_handle
                                            .state::<Core>()
                                            .wait_exit_idle(EXIT_CLEANUP_WAIT_MS)
                                            .await;
                                        let _ = zutalk_log::flush(LOG_FLUSH_WAIT_MS); // dropped: quitting goes on anyway
                                        if scheduled {
                                            updates::apply_on_quit(&exit_handle).await;
                                        }
                                        watchdog_done.store(true, Ordering::Release);
                                        exit_flag.store(EXIT_READY, Ordering::Release);
                                        exit_handle.exit(0);
                                    });
                                } else {
                                    exit_phase.store(EXIT_READY, Ordering::Release);
                                }
                            } else {
                                api.prevent_exit();
                            }
                        }
                    }
                }
                RunEvent::Exit => {
                    handle.state::<Core>().mark_clean_exit();
                    let _ = zutalk_log::flush(LOG_FLUSH_WAIT_MS); // dropped: quitting goes on anyway
                }
                _ => {}
            });
        }
        Err(error) => {
            eprintln!("ZuTalk could not start: {error}"); // before the log: it may not be there
            std::process::exit(1);
        }
    }
}
