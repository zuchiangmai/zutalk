//! Integration tests for single-instance locking, exit watchdog budgets, and staged update checks.

use zutalk::instance::{
    AcquireError, EXIT_UPDATE_WATCHDOG_MS, EXIT_WATCHDOG_MS, acquire, exit_watchdog_ms,
};
use zutalk::updates::should_replace_staged;

/// Acquiring a lock blocks a second caller in the same directory and releases cleanly on drop.
#[test]
fn instance_lock_is_exclusive_and_releases_on_drop() {
    let dir = tempfile::tempdir().expect("tempdir");
    let first = acquire(dir.path()).expect("first lock");
    assert!(matches!(acquire(dir.path()), Err(AcquireError::AlreadyRunning)));

    let other = tempfile::tempdir().expect("other tempdir");
    let _other_lock = acquire(other.path()).expect("separate data dir gets its own lock");

    drop(first);
    let second = acquire(dir.path()).expect("lock reacquired after drop");
    assert!(matches!(acquire(dir.path()), Err(AcquireError::AlreadyRunning)));
    second.release();
    let _third = acquire(dir.path()).expect("lock reacquired immediately after explicit release");
}

/// Exit watchdog grants extra headroom only when a quit-time update installation is scheduled.
#[test]
fn exit_watchdog_budget_expands_for_scheduled_update() {
    assert_eq!(exit_watchdog_ms(false), EXIT_WATCHDOG_MS);
    assert_eq!(exit_watchdog_ms(true), EXIT_UPDATE_WATCHDOG_MS);
    const { assert!(EXIT_UPDATE_WATCHDOG_MS > EXIT_WATCHDOG_MS) };
}

/// Staged updates are replaced only when the remote manifest advertises a strictly newer version.
#[test]
fn staged_update_replaces_only_on_strictly_newer_semver() {
    assert!(should_replace_staged("0.9.40", "0.9.41"));
    assert!(should_replace_staged("0.9.41-beta.1", "0.9.41-beta.2"));
    assert!(should_replace_staged("0.9.41-beta.2", "0.9.41"));
    assert!(!should_replace_staged("0.9.41", "0.9.41"));
    assert!(!should_replace_staged("0.9.41", "0.9.40"));
    assert!(!should_replace_staged("0.9.41", "0.9.41-beta.1"));
    assert!(!should_replace_staged("not-semver", "0.9.41"));
    assert!(!should_replace_staged("0.9.41", "not-semver"));
}
