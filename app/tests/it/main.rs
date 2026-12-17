//! Consolidated integration test suite for the `zutalk` desktop shell.

#[path = "../beat.rs"]
mod beat;
#[path = "../diagnostics.rs"]
mod diagnostics;
#[cfg(target_os = "macos")]
#[path = "../native_panels.rs"]
mod native_panels;
#[path = "../pump.rs"]
mod pump;
#[path = "../updates.rs"]
mod updates;
#[path = "../windows.rs"]
mod windows;
