//! Lock-free update checker and installer on the shell's supervision tree (`P1.md` §3.9, `P1-23`).
//!
//! One task (`updates`) owns the downloaded `(Update, Vec<u8>)` exclusively with no mutex.
//! The core's non-blocking `CheckUpdate` port wakes the task immediately, and the blocking
//! `Install` port sends a oneshot reply channel through a bounded channel (`shell.updates`,
//! `Full::Reject`) and waits for the reply; if installation succeeds, `app.restart()` ends the
//! process.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};
use tokio::sync::oneshot;
use zutalk_core::app::hub::{CheckUpdate, Core, Install, UpdateReport};
use zutalk_core::rt::queue::{self, Full, Rx, Tx};
use zutalk_core::rt::stats::Stats;
use zutalk_core::rt::supervise::Tree;
use zutalk_log::{info, warn};

/// How long between looks for a newer version, after the one at start-up: six hours
/// (DESIGN.md, updates). Origin to be traced.
pub const LOOK_MS: u64 = 6 * 60 * 60 * 1_000;

/// Bounded shell update queue: holds manual check wake-ups plus at most one install request (`P1-23`).
const UPDATE_REQ_MSGS: usize = 4;

/// Request sent from the core's `CheckUpdate` or `Install` port to the `updates` task.
pub enum UpdateReq {
    Check,
    Quit(oneshot::Sender<bool>),
    Install(oneshot::Sender<()>),
}

/// Sender handed to [`checker`] and [`installer`] once `Core::start` has created the shell's `Stats`.
pub type UpdateTx = Tx<UpdateReq>;

/// Builds the core's non-blocking `CheckUpdate` port backed by a lock-free `OnceLock`.
pub fn checker(tx: Arc<OnceLock<UpdateTx>>) -> CheckUpdate {
    Arc::new(move || {
        let Some(tx) = tx.get() else { return };
        let _ = tx.offer(UpdateReq::Check); // dropped: check already queued or shell shutting down
    })
}

/// Builds the core's blocking `Install` port backed by a lock-free `OnceLock` bound right after
/// `Core::start`.
pub fn installer(tx: Arc<OnceLock<UpdateTx>>) -> Install {
    Arc::new(move || {
        let Some(tx) = tx.get() else { return };
        let (reply_tx, reply_rx) = oneshot::channel();
        if tx.offer(UpdateReq::Install(reply_tx)).is_ok() {
            let _ = reply_rx.blocking_recv(); // dropped: app restarts on success or task ended
        }
    })
}

/// Creates the bounded update request channel tracked under `stats`.
pub fn channel(stats: &Stats) -> (UpdateTx, Rx<UpdateReq>) {
    queue::bounded::<UpdateReq>(stats, "shell.updates", UPDATE_REQ_MSGS, Full::Reject)
}

/// Outcome of one check for a newer release, emitted as `update.look`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Ready,
    None,
    Failed,
}

/// Emits the `update.look` event for one update check (`P1.md` §3.13.3).
pub fn note_look(look: Look) {
    match look {
        Look::Ready => info!("update.look", code = "ready"),
        Look::None => info!("update.look", code = "none"),
        Look::Failed => warn!("update.look", code = "update"),
    }
}

/// Starts the `updates` task on `shell`. When `check_enabled` is false (dev builds), no automatic
/// check is made. The UI reports that updates are disabled.
pub fn start(shell: &Tree, app: AppHandle, rx: Rx<UpdateReq>, check_enabled: bool) {
    shell.spawn("updates", run(shell.clone(), app, rx, check_enabled));
}

/// Limit the plain-text release summary carried on each state snapshot to a short changelog.
const UPDATE_NOTES_CHARS: usize = 2048;

/// Returns `true` when `remote` is a strictly newer SemVer release than `staged`.
pub fn should_replace_staged(staged: &str, remote: &str) -> bool {
    match (semver::Version::parse(staged), semver::Version::parse(remote)) {
        (Ok(have), Ok(found)) => found > have,
        _ => false,
    }
}

fn ready_report(update: &Update) -> UpdateReport {
    let notes = update
        .body
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(|text| text.chars().take(UPDATE_NOTES_CHARS).collect());
    UpdateReport::Ready { version: update.version.clone(), notes }
}

async fn run(shell: Tree, app: AppHandle, mut rx: Rx<UpdateReq>, check_enabled: bool) {
    let mut ready: Option<(Update, Vec<u8>)> = None;

    if !check_enabled {
        app.state::<Core>().report_update(UpdateReport::Disabled).await;
        while let Some(req) = rx.recv().await {
            match req {
                UpdateReq::Quit(reply) => {
                    if reply.send(false).is_err() {
                        warn!("update.exit", code = "closed");
                    }
                    return;
                }
                UpdateReq::Check => {
                    app.state::<Core>().report_update(UpdateReport::Disabled).await;
                }
                UpdateReq::Install(reply) => {
                    let _ = reply.send(()); // dropped: caller was cancelled
                }
            }
        }
        return;
    }

    loop {
        if ready.is_none() {
            ready = check_and_download(&shell, &app).await;
        }

        if let Some((ref update, _)) = ready {
            let report = ready_report(update);
            let sleep = tokio::time::sleep(Duration::from_millis(LOOK_MS));
            tokio::pin!(sleep);
            let recheck = tokio::select! {
                () = &mut sleep => true,
                req = rx.recv() => match req {
                    Some(UpdateReq::Quit(reply)) => {
                        let installed = if let Some((update, bytes)) = ready.take() {
                            shell
                                .blocking("update.quit", move || {
                                    update.restart_after_install(false).install(&bytes).is_ok()
                                })
                                .await
                                .unwrap_or(false)
                        } else {
                            false
                        };
                        if reply.send(installed).is_err() {
                            warn!("update.exit", code = "closed");
                        }
                        return;
                    }
                    Some(UpdateReq::Install(reply)) => {
                        try_install(&shell, &app, &mut ready, reply).await;
                        false
                    }
                    Some(UpdateReq::Check) => true,
                    None => return,
                },
            };
            if recheck && let Some((ref staged, _)) = ready {
                if let Ok(Some(newer)) = latest(&app).await
                    && should_replace_staged(&staged.version, &newer.version)
                    && let Ok(bytes) = bundle(&shell, &app, &newer).await
                {
                    note_look(Look::Ready);
                    app.state::<Core>().report_update(ready_report(&newer)).await;
                    ready = Some((newer, bytes));
                } else {
                    app.state::<Core>().report_update(report).await;
                }
            }
        } else {
            let sleep = tokio::time::sleep(Duration::from_millis(LOOK_MS));
            tokio::pin!(sleep);
            loop {
                tokio::select! {
                    () = &mut sleep => break,
                    req = rx.recv() => match req {
                        Some(UpdateReq::Check) => break,
                        Some(UpdateReq::Quit(reply)) => {
                            if reply.send(false).is_err() {
                                warn!("update.exit", code = "closed");
                            }
                            return;
                        }
                        Some(UpdateReq::Install(reply)) => try_install(&shell, &app, &mut ready, reply).await,
                        None => return,
                    },
                }
            }
        }
    }
}

async fn try_install(
    shell: &Tree,
    app: &AppHandle,
    ready: &mut Option<(Update, Vec<u8>)>,
    reply: oneshot::Sender<()>,
) {
    if app.state::<Options>().current()
        && let Some(package) = ready.take()
        && let Ok((installed, package)) = shell
            .blocking("update.apply", move || {
                let installed = package.0.install(&package.1).is_ok();
                (installed, package)
            })
            .await
    {
        if installed {
            app.state::<Core>().mark_clean_exit();
            let _ = zutalk_log::flush(zutalk_log::LOG_FLUSH_WAIT_MS); // dropped: best-effort flush before restart
            app.state::<crate::instance::InstanceLock>().release();
            app.restart();
        }
        *ready = Some(package);
    }
    let _ = reply.send(()); // dropped: caller was cancelled
}

/// Do not delay quit when the core has stopped responding.
const EXIT_RESERVATION_MS: u64 = 2_000;
/// Bound UI progress events to about seven per second.
const PROGRESS_INTERVAL_MS: u64 = 150;
/// Keep manual checks responsive on a stalled endpoint.
const MANIFEST_TIMEOUT_MS: u64 = 20_000;
/// Budget for a full desktop bundle on slow links.
const DOWNLOAD_TIMEOUT_MS: u64 = 600_000;
const BETA_URL: &str = "https://github.com/zuchiangmai/ZuTalk/releases/download/beta/latest.json";

/// Only the channel survives a new process. Consent to quit-install is for this session only.
pub struct Options {
    path: std::path::PathBuf,
    beta: bool,
    selected: AtomicBool,
    at_exit: AtomicBool,
    progress: tokio::sync::watch::Sender<(u64, Option<u64>)>,
    tx: UpdateTx,
}

impl Options {
    pub fn load(path: std::path::PathBuf, tx: UpdateTx) -> Self {
        let beta = match std::fs::read(&path) {
            Ok(contents) => contents == b"beta",
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(_) => {
                warn!("update.channel", code = "read");
                false
            }
        };
        Self {
            path,
            beta,
            selected: AtomicBool::new(beta),
            at_exit: AtomicBool::new(false),
            progress: tokio::sync::watch::channel((0, None)).0,
            tx,
        }
    }

    fn current(&self) -> bool {
        self.selected.load(Ordering::Acquire) == self.beta
    }

    pub fn scheduled(&self) -> bool {
        self.at_exit.load(Ordering::Acquire) && self.current()
    }
}

/// Updates are signed, native operations. The WebView may choose a channel, never a URL or key.
#[tauri::command]
pub async fn update_options(
    window: tauri::WebviewWindow,
    options: tauri::State<'_, Options>,
    tree: tauri::State<'_, Tree>,
    beta: Option<bool>,
    at_exit: Option<bool>,
) -> Result<serde_json::Value, &'static str> {
    if window.label() != "main" {
        return Err("update");
    }
    if let Some(selected) = beta {
        let path = options.path.clone();
        tree.blocking("update.channel", move || {
            crate::update_cache::replace(&path, if selected { b"beta" } else { b"stable" })
        })
        .await
        .map_err(|_| "update")?
        .map_err(|_| "update")?;
        options.selected.store(selected, Ordering::Release);
        options.at_exit.store(false, Ordering::Release);
    }
    if let Some(scheduled) = at_exit {
        if scheduled && !options.current() {
            return Err("update");
        }
        options.at_exit.store(scheduled, Ordering::Release);
    }
    Ok(serde_json::json!({
        "beta": options.beta,
        "selected": options.selected.load(Ordering::Acquire),
        "atExit": options.scheduled(),
        "progress": *options.progress.borrow(),
    }))
}

/// Reserve the same exclusive install phase as a manual restart, after normal exit cleanup.
pub async fn apply_on_quit(app: &AppHandle) {
    let options = app.state::<Options>();
    let core = app.state::<Core>();
    if !options.scheduled()
        || core.is_recording_or_hosting()
        || tokio::time::timeout(
            Duration::from_millis(EXIT_RESERVATION_MS),
            core.reserve_exit_update(),
        )
        .await
            != Ok(true)
    {
        info!("update.exit", code = "deferred");
        return;
    }
    let (reply, result) = oneshot::channel();
    if options.tx.offer(UpdateReq::Quit(reply)).is_err() || !result.await.unwrap_or(false) {
        warn!("update.exit", code = "failed");
    }
}

async fn release(app: &AppHandle, beta: bool) -> Result<Option<Update>, &'static str> {
    let mut builder = app.updater_builder().timeout(Duration::from_millis(MANIFEST_TIMEOUT_MS));
    if beta {
        builder = builder
            .endpoints(vec![BETA_URL.parse().map_err(|_| "update")?])
            .map_err(|_| "update")?;
    }
    let updater = builder
        .version_comparator(move |current, remote| {
            remote.version > current && (remote.version.pre.is_empty() || beta)
        })
        .build()
        .map_err(|_| "update")?;
    match updater.check().await {
        Ok(mut result) => {
            if let Some(update) = result.as_mut() {
                update.timeout = Some(Duration::from_millis(DOWNLOAD_TIMEOUT_MS));
            }
            Ok(result)
        }
        Err(tauri_plugin_updater::Error::ReleaseNotFound) if beta => Ok(None),
        Err(_) => Err("update"),
    }
}

async fn latest(app: &AppHandle) -> Result<Option<Update>, &'static str> {
    if !app.state::<Options>().beta {
        return release(app, false).await;
    }
    let (stable, beta) = tokio::join!(release(app, false), release(app, true));
    match (stable, beta) {
        (Ok(Some(stable)), Ok(Some(beta))) => {
            let version = |u: &Update| semver::Version::parse(&u.version).map_err(|_| "update");
            Ok(Some(if version(&beta)? > version(&stable)? { beta } else { stable }))
        }
        (Ok(Some(found)), _) | (_, Ok(Some(found))) => Ok(Some(found)),
        (Ok(None), Ok(None)) => Ok(None),
        _ => Err("update"),
    }
}

fn cache_path(app: &AppHandle) -> Option<std::path::PathBuf> {
    app.path().app_cache_dir().ok().map(|dir| dir.join("update.bundle"))
}

async fn bundle(shell: &Tree, app: &AppHandle, update: &Update) -> Result<Vec<u8>, &'static str> {
    let cache = cache_path(app);
    let config = app.config().plugins.0.get("updater").ok_or("update")?;
    let key = config["pubkey"].as_str().ok_or("update")?.to_owned();
    let version = update.version.clone();
    let signature = update.signature.clone();
    if let Some(path) = cache.clone()
        && let Ok(Some(bytes)) = shell
            .blocking("update.cache.read", move || {
                crate::update_cache::verified(&path, &key, &signature, &version)
            })
            .await
    {
        info!("update.cache", code = "hit");
        return Ok(bytes);
    }
    let options = app.state::<Options>();
    options.progress.send_replace((0, None));
    if app.emit_to("main", "update-progress", (0_u64, None::<u64>)).is_err() {
        warn!("update.progress", code = "emit");
    }
    app.state::<Core>().report_update(UpdateReport::Downloading(update.version.clone())).await;
    let mut downloaded = 0_u64;
    let mut last = std::time::Instant::now();
    let bytes = update
        .download(
            |chunk, total| {
                downloaded += chunk as u64;
                if last.elapsed() >= Duration::from_millis(PROGRESS_INTERVAL_MS)
                    || Some(downloaded) == total
                {
                    last = std::time::Instant::now();
                    options.progress.send_replace((downloaded, total));
                    if app.emit_to("main", "update-progress", (downloaded, total)).is_err() {
                        warn!("update.progress", code = "emit");
                    }
                }
            },
            || {},
        )
        .await
        .map_err(|_| "update")?;
    if let Some(path) = cache {
        return shell
            .blocking("update.cache.write", move || {
                if crate::update_cache::replace(&path, &bytes).is_err() {
                    warn!("update.cache", code = "write");
                }
                bytes
            })
            .await
            .map_err(|_| "update");
    }
    Ok(bytes)
}

async fn check_and_download(shell: &Tree, app: &AppHandle) -> Option<(Update, Vec<u8>)> {
    app.state::<Core>().report_update(UpdateReport::Checking).await;
    let update = match latest(app).await {
        Ok(Some(update)) => update,
        Ok(None) => {
            if let Some(path) = cache_path(app)
                && !matches!(
                    shell
                        .blocking("update.cache.clear", move || crate::update_cache::clear(&path))
                        .await,
                    Ok(Ok(()))
                )
            {
                warn!("update.cache", code = "clear");
            }
            note_look(Look::None);
            app.state::<Core>().report_update(UpdateReport::UpToDate).await;
            return None;
        }
        Err(code) => {
            note_look(Look::Failed);
            app.state::<Core>().report_update(UpdateReport::Failed(code)).await;
            return None;
        }
    };

    match bundle(shell, app, &update).await {
        Ok(bytes) => {
            note_look(Look::Ready);
            app.state::<Core>().report_update(ready_report(&update)).await;
            Some((update, bytes))
        }
        Err(code) => {
            note_look(Look::Failed);
            app.state::<Core>().report_update(UpdateReport::Failed(code)).await;
            None
        }
    }
}
