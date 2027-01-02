//! Whether this computer can hand over what it plays. The rule is a table and a pure function
//! of the system and its version; reading the version is the one thin port at the bottom.

/// An operating system version, as far as the rule looks: `14.6.1` is `14.6`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct OsVersion {
    pub major: u32,
    pub minor: u32,
}

/// The systems whose capture of computer sound differs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Macos,
    Windows,
    Linux,
    Other,
}

/// What a system must be before it can capture what the computer plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SystemAudioNeed {
    /// Every version this app runs on can.
    Any,
    /// Only from this version on.
    AtLeast(OsVersion),
}

/// The code said when computer sound is asked for on a system that cannot capture it.
pub const SYSTEM_AUDIO_UNSUPPORTED: &str = "audio.system.unsupported";

/// One row for each system that can capture computer sound: macOS through cpal's process tap,
/// which the system offers from 14.6; Windows through WASAPI loopback and Linux through a
/// PipeWire sink, on every version the app runs on. A system without a row cannot.
pub const SYSTEM_AUDIO_NEEDS: [(Os, SystemAudioNeed); 3] = [
    (Os::Macos, SystemAudioNeed::AtLeast(OsVersion { major: 14, minor: 6 })),
    (Os::Windows, SystemAudioNeed::Any),
    (Os::Linux, SystemAudioNeed::Any),
];

/// The system this build runs on.
pub const HOST_OS: Os = if cfg!(target_os = "macos") {
    Os::Macos
} else if cfg!(target_os = "windows") {
    Os::Windows
} else if cfg!(target_os = "linux") {
    Os::Linux
} else {
    Os::Other
};

/// Whether `os` at `version` can capture what the computer plays. A version that could not be
/// read (`None`) on a system that needs one counts as able: the option stays, and opening the
/// device says what is wrong, as it did before this rule existed.
pub fn system_audio_supported(os: Os, version: Option<OsVersion>) -> bool {
    SYSTEM_AUDIO_NEEDS.iter().find(|(row, _)| *row == os).is_some_and(|(_, need)| match need {
        SystemAudioNeed::Any => true,
        SystemAudioNeed::AtLeast(least) => version.is_none_or(|have| have >= *least),
    })
}

/// Reads `major.minor` from a version written as `14.6.1`, `15.0` or `26`; a missing minor is 0.
pub fn parse_os_version(text: &str) -> Option<OsVersion> {
    let mut parts = text.trim().split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = match parts.next() {
        Some(part) => part.parse().ok()?,
        None => 0,
    };
    Some(OsVersion { major, minor })
}

/// The most bytes the system's version text is read into: `kern.osproductversion` is a short
/// dotted number such as `14.6.1`.
#[cfg(target_os = "macos")]
const OS_VERSION_TEXT_BYTES: usize = 64;

#[cfg(target_os = "macos")]
unsafe extern "C" {
    fn sysctlbyname(
        name: *const std::ffi::c_char,
        oldp: *mut std::ffi::c_void,
        oldlenp: *mut usize,
        newp: *mut std::ffi::c_void,
        newlen: usize,
    ) -> std::ffi::c_int;
}

/// The running system's version where the rule needs one: macOS's `kern.osproductversion`.
#[cfg(target_os = "macos")]
pub fn os_version() -> Option<OsVersion> {
    let mut text = [0u8; OS_VERSION_TEXT_BYTES];
    let mut len = text.len();
    let status = unsafe {
        sysctlbyname(
            c"kern.osproductversion".as_ptr(),
            text.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    };
    if status != 0 {
        return None;
    }
    let text = text.get(..len)?;
    let end = text.iter().position(|byte| *byte == 0).unwrap_or(text.len());
    parse_os_version(std::str::from_utf8(&text[..end]).ok()?)
}

/// The running system's version where the rule needs one: no other system's row asks for it.
#[cfg(not(target_os = "macos"))]
pub fn os_version() -> Option<OsVersion> {
    None
}
