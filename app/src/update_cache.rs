//! A single replaceable bundle, rechecked against the current channel's fresh manifest.
use base64::{Engine, engine::general_purpose::STANDARD};
use minisign_verify::{PublicKey, Signature};
use std::io::{self, Read};
use std::path::Path;

/// Never read more than half a GiB from an untrusted cache entry.
const MAX_CACHE_BYTES: u64 = 512 * 1024 * 1024;

/// Atomic replacement keeps a previous verified download intact across interrupted writes.
pub fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    zutalk_core::rt::durable::write(path, bytes)
}

/// Only an authoritative no-update response can retire the cache after an upgrade.
pub fn clear(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

fn decode(value: &str) -> Option<String> {
    String::from_utf8(STANDARD.decode(value).ok()?).ok()
}

/// Return exactly the bytes checked by Minisign. No path is reopened for installation.
pub fn verified(path: &Path, key: &str, signature: &str, version: &str) -> Option<Vec<u8>> {
    let file = std::fs::File::open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > MAX_CACHE_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_CACHE_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_CACHE_BYTES {
        return None;
    }
    let public = PublicKey::decode(&decode(key)?).ok()?;
    let signed = Signature::decode(&decode(signature)?).ok()?;
    public.verify(&bytes, &signed, true).ok()?;
    let bound = signed.trusted_comment().split('\t').find_map(|s| s.strip_prefix("version:"))?;
    (bound == version).then_some(bytes)
}
