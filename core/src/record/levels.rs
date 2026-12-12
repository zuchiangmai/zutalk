//! Disposable envelope of a sealed local tape. Only aggregate levels leave this module.

use crate::capture::tape::{self, BLOCK_MS, Pass};
use crate::id::keys;
use crate::live::lane::block_rms;
use crate::rt::supervise::Tree;
use std::path::Path;
use zeroize::Zeroizing;

/// Keep 100 ms resolution for a typical hour, with bounded memory for longer sessions.
const MAX_CELLS: u32 = 48_000;
/// Same conservative threshold as the live meter, about -46 dBFS for signed PCM.
const ACTIVE_RMS: u16 = 160;

#[derive(Default, Clone, Copy)]
pub(crate) struct Level {
    pub peak: u16,
    pub blocks: u32,
    pub active: u32,
}

/// Cell boundaries always fall on the original capture clock.
pub(crate) fn step(duration: u32) -> u32 {
    duration.div_ceil(MAX_CELLS).div_ceil(BLOCK_MS).max(1) * BLOCK_MS
}

/// Read once in time order, including legacy recordings, without retaining PCM.
pub(crate) fn read(
    dir: &Path,
    id: &str,
    duration: u32,
    tree: Tree,
) -> Result<Vec<Level>, &'static str> {
    if tree.is_cancelled() {
        return Err("query.cancelled");
    }
    let key = Zeroizing::new(keys::existing_tape(id).map_err(|_| "keys.store")?);
    let width = step(duration);
    let mut cells = vec![Level::default(); duration.div_ceil(width) as usize];
    tape::read_range(dir, &key, &Pass::Review(tree), 0, duration, |block| {
        let cell = &mut cells[(block.t_ms / width) as usize];
        let rms = block_rms(&block.pcm).round() as u16;
        cell.blocks += 1;
        cell.active += u32::from(rms >= ACTIVE_RMS);
        cell.peak = cell.peak.max(rms);
    })
    .map_err(|_| "audio.file.open")?;
    Ok(cells)
}
