//! Single-instance data-directory lock and hard exit-drain watchdog for the desktop shell.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use zutalk_core::rt::supervise;
use zutalk_log::{LOG_FLUSH_WAIT_MS, warn};

/// Hard deadline in ms for normal clean exit before forcing termination if native teardown wedges.
pub const EXIT_WATCHDOG_MS: u64 = 8_000;
/// Extended hard deadline in ms when applying a staged update on quit so installer writes finish.
pub const EXIT_UPDATE_WATCHDOG_MS: u64 = 60_000;
/// Watchdog poll slice in ms so a completed clean exit stops waiting promptly.
const WATCHDOG_POLL_MS: u64 = 100;

/// Exclusive process lock guarding `<data>/zutalk.lock` for the lifetime of the desktop process.
pub struct InstanceLock {
    file: File,
    released: AtomicBool,
}

impl InstanceLock {
    /// Explicitly unlocks the lock file before `restart()` / `exit()` without locking.
    pub fn release(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            let _ = self.file.unlock(); // dropped: best-effort unlock before exit or restart
        }
    }
}

impl Drop for InstanceLock {
    fn drop(&mut self) {
        self.release();
    }
}

/// Outcome of trying to claim the single-instance lock for a data directory.
#[derive(Debug)]
pub enum AcquireError {
    AlreadyRunning,
    Io(io::Error),
}

/// Acquires an exclusive non-blocking lock on `<data>/zutalk.lock`.
pub fn acquire(data: &Path) -> Result<InstanceLock, AcquireError> {
    fs::create_dir_all(data).map_err(AcquireError::Io)?;
    let path = data.join("zutalk.lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&path)
        .map_err(AcquireError::Io)?;
    match file.try_lock() {
        Ok(()) => Ok(InstanceLock { file, released: AtomicBool::new(false) }),
        Err(TryLockError::WouldBlock) => Err(AcquireError::AlreadyRunning),
        Err(TryLockError::Error(error)) => Err(AcquireError::Io(error)),
    }
}

/// Returns the hard exit watchdog budget in ms based on whether a quit-time update is scheduled.
pub const fn exit_watchdog_ms(scheduled_update: bool) -> u64 {
    if scheduled_update { EXIT_UPDATE_WATCHDOG_MS } else { EXIT_WATCHDOG_MS }
}

/// Starts a supervised OS thread that forces exit if graceful teardown fails to finish within the
/// hard budget.
pub fn arm_exit_watchdog(done: Arc<AtomicBool>, scheduled_update: bool) {
    let budget_ms = exit_watchdog_ms(scheduled_update);
    let _handle = supervise::thread("shell.exit_guard", move || {
        let deadline = std::time::Instant::now() + Duration::from_millis(budget_ms);
        while !done.load(Ordering::Acquire) {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                warn!("app.exit", code = "timeout", budget_ms = budget_ms);
                let _ = zutalk_log::flush(LOG_FLUSH_WAIT_MS); // dropped: hard exit proceeds regardless
                std::process::exit(0);
            }
            let sleep_ms = left.as_millis().min(u128::from(WATCHDOG_POLL_MS)) as u64;
            std::thread::sleep(Duration::from_millis(sleep_ms));
        }
    });
}
