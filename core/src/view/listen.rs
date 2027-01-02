//! A recording played back to the person: its audio fetched by range, one stretch per query, so
//! what crosses to the interface never grows with the recording.

use crate::capture::codec::NARROW_RATE_HZ;
use crate::record::listen;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::Serialize;
use std::fmt;
use std::path::Path;
use ts_rs::TS;

pub use crate::record::listen::STRETCH_MS;

/// One stretch of a recording's audio: mono 16-bit little-endian samples at `rate_hz`, in
/// base64. `pcm` is empty at and past the end of the tape; `length_ms` is the whole tape.
#[derive(Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct ListenChunk {
    pub id: String,
    pub stretch: u32,
    pub from_ms: u32,
    pub length_ms: u32,
    pub rate_hz: u32,
    pub pcm: String,
}

/// The audio stays out of `Debug`: only where the stretch lies and how much of it there is.
impl fmt::Debug for ListenChunk {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ListenChunk")
            .field("id", &self.id)
            .field("stretch", &self.stretch)
            .field("from_ms", &self.from_ms)
            .field("length_ms", &self.length_ms)
            .field("pcm_len", &self.pcm.len())
            .finish()
    }
}

/// Stretch `stretch` of recording `id` under `tapes`. The recording under way has no playback,
/// and an id that is not a plain folder name has no audio.
pub(super) fn stretch(
    tapes: &Path,
    id: String,
    stretch: u32,
    under_way: bool,
) -> Result<ListenChunk, &'static str> {
    if under_way {
        return Err("listen.under_way");
    }
    if Path::new(&id).file_name().and_then(|name| name.to_str()) != Some(id.as_str()) {
        return Err("listen.no_audio");
    }
    let heard = listen::read(&tapes.join(&id), &id, stretch)?;
    let bytes: Vec<u8> = heard.pcm.iter().flat_map(|sample| sample.to_le_bytes()).collect();
    Ok(ListenChunk {
        id,
        stretch,
        from_ms: heard.from_ms,
        length_ms: heard.length_ms,
        rate_hz: NARROW_RATE_HZ,
        pcm: STANDARD.encode(bytes),
    })
}
