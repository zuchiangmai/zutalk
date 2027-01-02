//! Crash-safe atomic file replacement and corrupted-file preservation.
//!
//! Writes go to a unique sibling staging file, flush to disk with `sync_all`, replace the target
//! atomically (retrying briefly on Windows antivirus/indexer handle contention), and sync the
//! parent directory on Unix.

use sha2::{Digest, Sha256};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Maximum symlink hops followed so a symlinked config file replaces its target without looping.
const MAX_SYMLINK_DIRS: usize = 40;
/// Prefix hex characters of SHA-256 appended to a preserved corrupt settings backup filename.
const CORRUPT_HASH_BYTES: usize = 8;

/// Atomically replaces `path` with `contents`, preserving symlink targets and syncing parent dir.
pub fn write(path: &Path, contents: &[u8]) -> io::Result<()> {
    write_with_mode(path, contents, false)
}

/// Atomically replaces `path` with `contents`, creating the staging file owner-only (`0600`) on
/// Unix before any bytes are written.
pub fn write_private(path: &Path, contents: &[u8]) -> io::Result<()> {
    write_with_mode(path, contents, true)
}

/// Preserves an unreadable or unparseable file beside `path` as `<path>.corrupt-<sha256>` with
/// owner-only permissions (`0600` on Unix).
pub fn backup_corrupt(path: &Path, raw: &[u8]) -> io::Result<PathBuf> {
    let digest = Sha256::digest(raw);
    let mut suffix = String::with_capacity(CORRUPT_HASH_BYTES * 2);
    for byte in &digest[..CORRUPT_HASH_BYTES] {
        use std::fmt::Write as _;
        let _ = write!(suffix, "{byte:02x}"); // dropped: fmt::Write to a String is infallible
    }
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".corrupt-{suffix}"));
    let backup = path.with_file_name(name);
    if !backup.exists() {
        write_private(&backup, raw)?;
    }
    Ok(backup)
}

/// Preserves unknown top-level JSON object keys from `original` when serializing `next`, so a
/// downgrade from a newer version does not erase settings introduced by that version.
pub fn preserve_unknown_json_keys(next: &[u8], original: &[u8]) -> Vec<u8> {
    let Ok(serde_json::Value::Object(mut next_obj)) = serde_json::from_slice(next) else {
        return next.to_vec();
    };
    let Ok(serde_json::Value::Object(orig_obj)) = serde_json::from_slice(original) else {
        return next.to_vec();
    };
    let mut merged = false;
    for (key, value) in orig_obj {
        if !next_obj.contains_key(&key) {
            next_obj.insert(key, value);
            merged = true;
        }
    }
    if !merged {
        return next.to_vec();
    }
    serde_json::to_vec(&serde_json::Value::Object(next_obj)).unwrap_or_else(|_| next.to_vec())
}

fn write_with_mode(path: &Path, contents: &[u8], private: bool) -> io::Result<()> {
    let target = symlink_target(path)?;
    let parent =
        target.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(Path::new("."));
    fs::create_dir_all(parent)?;
    let staging = staging_path(&target);
    let written = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        if private {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        #[cfg(not(unix))]
        let _ = private; // dropped: Windows profile ACL owns per-user files
        let mut file = options.open(&staging)?;
        file.write_all(contents)?;
        file.sync_all()
    })();
    if let Err(error) = written.and_then(|()| rename_atomic(&staging, &target)) {
        let _ = fs::remove_file(&staging); // dropped: best-effort cleanup of failed staging file
        return Err(error);
    }
    sync_directory(parent)
}

#[cfg(not(windows))]
fn rename_atomic(from: &Path, to: &Path) -> io::Result<()> {
    fs::rename(from, to)
}

#[cfg(windows)]
fn rename_atomic(from: &Path, to: &Path) -> io::Result<()> {
    /// Win32 `ERROR_ACCESS_DENIED` returned when a filter driver briefly holds the target.
    const ERROR_ACCESS_DENIED: i32 = 5;
    /// Win32 `ERROR_SHARING_VIOLATION` returned during transient antivirus/indexer scans.
    const ERROR_SHARING_VIOLATION: i32 = 32;
    /// Incremental retry delays in ms before surfacing a Windows atomic rename contention error.
    const RENAME_BACKOFF_MS: [u64; 7] = [5, 10, 15, 20, 30, 40, 50];

    let mut attempt = 0;
    loop {
        match fs::rename(from, to) {
            Ok(()) => return Ok(()),
            Err(error)
                if attempt < RENAME_BACKOFF_MS.len()
                    && matches!(
                        error.raw_os_error(),
                        Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
                    ) =>
            {
                let wait_ms = RENAME_BACKOFF_MS[attempt];
                std::thread::sleep(std::time::Duration::from_millis(wait_ms));
                attempt += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

fn sync_directory(directory: &Path) -> io::Result<()> {
    #[cfg(unix)]
    fs::File::open(directory)?.sync_all()?;
    #[cfg(windows)]
    let _ = directory; // dropped: NTFS journals rename metadata without directory handles
    Ok(())
}

fn symlink_target(path: &Path) -> io::Result<PathBuf> {
    let mut current = path.to_path_buf();
    for _ in 0..MAX_SYMLINK_DIRS {
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let link = fs::read_link(&current)?;
                current = match current.parent() {
                    Some(parent) => parent.join(link),
                    None => link,
                };
            }
            Ok(_) => return Ok(current),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(current),
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other("symlink loop"))
}

fn staging_path(path: &Path) -> PathBuf {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let seq = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(format!(".{}.{seq}.tmp", std::process::id()));
    path.with_file_name(name)
}
