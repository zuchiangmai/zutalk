//! Latest-only delivery to AppKit. The four Swift entry points run on the OS thread.
//! Each slice is borrowed only for the enclosing call, including the reverse callback.

use serde_json::{Value, json};
use std::cell::OnceCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{AppHandle, Emitter, Manager};
use zutalk::pump::CaptionOutput;
use zutalk_core::app::hub::{Core, Outlet};
use zutalk_core::app::proto::{CaptionScene, Command, Frame, Level, NoteOp, Session, WindowRect};
use zutalk_core::rt::signal::Reading;
use zutalk_core::rt::stats::Peak;
use zutalk_log::{info, warn};

type Callback = extern "C" fn(*const u8, usize);

unsafe extern "C" {
    fn zt_captions_start(data: *const u8, size: usize, callback: Callback) -> bool;
    fn zt_captions_update(data: *const u8, size: usize) -> bool;
    fn zt_captions_action(data: *const u8, size: usize) -> bool;
    fn zt_captions_end();
}

struct Context {
    app: AppHandle,
    frame: Reading<Frame>,
    level: Reading<Level>,
    personal: Peak,
    audience: Peak,
}

thread_local! {
    static HOST: OnceCell<Context> = const { OnceCell::new() };
}

fn failed() {
    warn!("shell.captions.native", code = "failed");
}

extern "C" fn receive(bytes: *const u8, size: usize) {
    if bytes.is_null() || size == 0 {
        return failed();
    }
    let data = unsafe { std::slice::from_raw_parts(bytes, size) };
    let Ok(event) = serde_json::from_slice::<Value>(data) else { return failed() };
    HOST.with(|host| {
        if let Some(host) = host.get()
            && host.accept(event).is_err()
        {
            failed();
        }
    });
}

impl Context {
    fn accept(&self, event: Value) -> Result<(), ()> {
        let core = self.app.state::<Core>();
        let send = |cmd| core.send(cmd).map_err(|_| ());
        match event["op"].as_str() {
            Some("drawn") => {
                let seq = event["seq"].as_u64().ok_or(())?;
                let progress =
                    if event["scene"] == "SelfView" { &self.personal } else { &self.audience };
                progress.set(seq);
                core.drawn(seq);
                Ok(())
            }
            Some("outputs") => self.app.emit_to("main", "caption-outputs", event).map_err(|_| ()),
            Some("geometry") => {
                let rect: WindowRect =
                    serde_json::from_value(event["rect"].clone()).map_err(|_| ())?;
                send(Command::CaptionGeometry { scene: CaptionScene::SelfView, rect })
            }
            Some(action @ ("settings" | "generalSettings" | "showMain")) => {
                let window = self.app.get_webview_window("main").ok_or(())?;
                window.show().map_err(|_| ())?;
                window.unminimize().map_err(|_| ())?;
                window.set_focus().map_err(|_| ())?;
                if action == "settings" {
                    window.emit("caption-settings", ()).map_err(|_| ())?;
                } else if action == "generalSettings" {
                    window.emit("general-settings", ()).map_err(|_| ())?;
                }
                Ok(())
            }
            Some("recover") => {
                send(Command::CaptionLock { locked: false })?;
                send(Command::Captions { show: true })
            }
            Some("open") => send(Command::Captions { show: true }),
            Some("close") => send(Command::Captions { show: false }),
            Some("lock") => send(Command::CaptionLock { locked: true }),
            Some("unlock") => send(Command::CaptionLock { locked: false }),
            Some("reconnect") => send(Command::Reconnect),
            Some("quit") => {
                self.app.exit(0);
                Ok(())
            }
            Some("start") => self.app.emit_to("main", "tray-start", ()).map_err(|_| ()),
            Some("pause") => send(Command::Pause),
            Some("resume") => send(Command::Resume),
            Some("mark") => {
                let (_, session) = self.app.state::<Reading<Option<Session>>>().now();
                let id = session.as_ref().as_ref().ok_or(())?.id.clone();
                send(Command::Note {
                    id,
                    op: NoteOp::Add {
                        at_ms: self.level.now().1.at_ms.unwrap_or(self.frame.now().1.t_audio),
                        text: String::new(),
                        anchor: None,
                        quote: None,
                        anchors: None,
                    },
                })
            }
            Some("stopRecording") => send(Command::Stop),
            Some("disconnected") => {
                warn!("shell.captions.native", code = "disconnected");
                Ok(())
            }
            _ => Err(()),
        }
    }
}

fn words() -> Result<Vec<u8>, serde_json::Error> {
    let mut table = serde_json::Map::new();
    for (lang, text) in [
        ("en", include_str!("../../ui/lang/en.json")),
        ("zh-Hans", include_str!("../../ui/lang/zh-Hans.json")),
        ("de", include_str!("../../ui/lang/de.json")),
        ("es", include_str!("../../ui/lang/es.json")),
        ("fr", include_str!("../../ui/lang/fr.json")),
        ("ja", include_str!("../../ui/lang/ja.json")),
        ("ko", include_str!("../../ui/lang/ko.json")),
        ("th", include_str!("../../ui/lang/th.json")),
    ] {
        let mut dict = serde_json::from_str::<serde_json::Map<String, Value>>(text)?;
        dict.retain(|key, _| {
            key.starts_with("captions.")
                || key.starts_with("tray.")
                || key.starts_with("status.")
                || key.starts_with("health.")
                || key.starts_with("venue.phase.")
                || matches!(
                    key.as_str(),
                    "listening"
                        | "viewer.waiting"
                        | "viewer.error_title"
                        | "reconnect"
                        | "meter.behind"
                        | "live.captions_paused"
                        | "live.not_started"
                        | "nav.settings"
                        | "start"
                        | "pause"
                        | "resume"
                        | "stop"
                        | "mark"
                        | "confirm"
                )
        });
        table.insert(lang.into(), Value::Object(dict));
    }
    serde_json::to_vec(&table)
}

pub fn install(app: &AppHandle, outlet: &Outlet) -> Result<CaptionOutput, &'static str> {
    let stats = app.state::<Core>().stats();
    let host = Context {
        app: app.clone(),
        frame: outlet.frame.clone(),
        level: outlet.level.clone(),
        personal: stats.peak("shell.personal.drawn"),
        audience: stats.peak("shell.audience.drawn"),
    };
    HOST.with(|slot| slot.set(host).map_err(|_| "captions.output"))?;
    let data = words().map_err(|_| "captions.output")?;
    if !unsafe { zt_captions_start(data.as_ptr(), data.len(), receive) } {
        return Err("captions.output");
    }
    let state = outlet.state.clone();
    let frame = outlet.frame.clone();
    let level = outlet.level.clone();
    let session = outlet.session.clone();
    let app = app.clone();
    let pending = Arc::new(AtomicBool::new(false));
    let refresh = move || {
        if pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let queued = pending.clone();
        let state = state.clone();
        let frame = frame.clone();
        let level = level.clone();
        let session = session.clone();
        if app
            .run_on_main_thread(move || {
                queued.store(false, Ordering::Release);
                let (_, state) = state.now();
                let (_, session) = session.now();
                let (seq, frame) = frame.now();
                let current = session.as_ref().as_ref();
                let elapsed_ms = if current.is_some() {
                    u64::from(level.now().1.at_ms.unwrap_or(frame.t_audio))
                } else {
                    state.venue.elapsed_ms
                };
                let packet = json!({
                    "input": state.setup.sound,
                    "micTest": state.mic_check.as_deref() == Some("checking"),
                    "seconds": elapsed_ms / 1_000,
                    "shown": state.captions,
                    "language": state.setup.language,
                    "scenes": state.setup.caption.scenes,
                    "status": current.map(|s| s.status.code()),
                    "venue": state.venue.phase.code(),
                    "venueLive": state.setup.venue.live_captions,
                    "session": current.map_or(0, |s| s.started),
                    "seq": seq,
                    "frame": frame,
                });
                match serde_json::to_vec(&packet) {
                    Ok(bytes) if unsafe { zt_captions_update(bytes.as_ptr(), bytes.len()) } => {}
                    _ => failed(),
                }
            })
            .is_err()
        {
            pending.store(false, Ordering::Release);
            failed();
        }
    };
    refresh();
    info!("shell.captions.native", code = "ready");
    Ok(CaptionOutput::Native(Box::new(refresh)))
}

pub async fn output(app: AppHandle, action: Value) -> Result<(), &'static str> {
    let bytes = serde_json::to_vec(&action).map_err(|_| "captions.output")?;
    let (done, result) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        let accepted = unsafe { zt_captions_action(bytes.as_ptr(), bytes.len()) };
        let _ = done.send(accepted); // dropped: the requesting page closed
    })
    .map_err(|_| "captions.output")?;
    match result.await {
        Ok(true) => Ok(()),
        _ => Err("captions.output"),
    }
}

pub fn shutdown() {
    unsafe { zt_captions_end() }
}

#[cfg(target_arch = "aarch64")]
pub fn title_model(
    data: &std::path::Path,
) -> Option<Arc<dyn zutalk_core::ai::titles::LocalTitles>> {
    unsafe extern "C" {
        fn zt_titles_supported() -> bool;
        fn zt_titles_available() -> bool;
    }
    if !unsafe { zt_titles_supported() } {
        return None;
    }
    let executable = std::env::current_exe().ok()?;
    let path = executable.parent()?.parent()?.join("Helpers/zutalk-title");
    #[cfg(debug_assertions)]
    let path = if path.is_file() {
        path
    } else {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../target/title-helper/zutalk-title")
    };
    path.is_file().then(|| {
        Arc::new(zutalk_core::ai::titles::Qwen::new(data, path, || unsafe {
            zt_titles_available()
        })) as Arc<dyn zutalk_core::ai::titles::LocalTitles>
    })
}
