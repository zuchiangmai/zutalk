//! One bounded stretch of a finished recording's audio, for the person to hear on this device.
//! Audio is read only through `tape::Pass::Listen`, and never more than one stretch at a time.

use crate::capture::clock::BLOCK;
use crate::capture::tape::{self, BLOCK_MS, Pass};
use crate::id::keys;
use std::path::Path;
use zeroize::Zeroizing;

/// Length of one stretch of playback: a seek decodes at most this much (well inside the view
/// budget) and a stretch is a third of a megabyte of samples, however long the recording runs.
pub const STRETCH_MS: u32 = 10_000;

/// The samples of one stretch at the capture clock's 16 kHz, mono, and the tape's whole length.
pub(crate) struct Heard {
    pub from_ms: u32,
    pub length_ms: u32,
    pub pcm: Vec<i16>,
}

/// Reads stretch number `stretch` of the tape in `dir`. Past the end is an empty stretch, not an
/// error; silence stands where a block is missing, so a sample's place is always its time.
pub(crate) fn read(dir: &Path, id: &str, stretch: u32) -> Result<Heard, &'static str> {
    if !tape::kept(dir) {
        return Err("listen.no_audio");
    }
    let length_ms = tape::length_ms(dir).map_err(|_| "listen.read")?;
    let from_ms = stretch.saturating_mul(STRETCH_MS);
    if from_ms >= length_ms {
        return Ok(Heard { from_ms: length_ms, length_ms, pcm: Vec::new() });
    }
    let to_ms = from_ms.saturating_add(STRETCH_MS).min(length_ms);
    let key = Zeroizing::new(keys::existing_tape(id).map_err(|_| "keys.store")?);
    let mut pcm = vec![0i16; (to_ms - from_ms).div_ceil(BLOCK_MS) as usize * BLOCK];
    tape::read_range(dir, &key, &Pass::Listen, from_ms, to_ms, |block| {
        let at = ((block.t_ms - from_ms) / BLOCK_MS) as usize * BLOCK;
        if let Some(slot) = pcm.get_mut(at..at + BLOCK)
            && block.pcm.len() == BLOCK
        {
            slot.copy_from_slice(&block.pcm);
        }
    })
    .map_err(|_| "listen.read")?;
    Ok(Heard { from_ms, length_ms, pcm })
}
