//! Audio on disk. One file per minute; inside it, one sealed 100 ms block after another.
//!
//! A sealed block is AES-256-GCM over the block's samples, and its nonce is its position:
//! the minute, and the index within the minute. Sealed blocks are all the same size, so
//! position is just offset. Nothing can be reordered or spliced in, and a crash can only
//! leave a short tail on the file that was being written.

pub mod coded;
pub(crate) mod venue;

use crate::capture::clock::{BLOCK, Block};
use crate::capture::codec::Format;
use aes_gcm::Aes256Gcm;
use aes_gcm::aead::{Aead, KeyInit};
use std::fs::{self, File, OpenOptions};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use zutalk_log::warn;

/// Duration of one audio block on the capture clock (100 ms, matching `clock::BLOCK` at 16 kHz).
pub const BLOCK_MS: u32 = 100;
/// Duration of one minute file on disk (60 000 ms = 600 blocks).
const MINUTE_MS: u32 = 60_000;
/// Bytes of one sealed block: the samples, plus the authentication tag.
const SEALED: usize = BLOCK * 2 + 16;
/// Pre-zeroed PCM payload for padding a hole on disk with sealed silence without allocating.
const SILENT_PLAIN: [u8; BLOCK * 2] = [0; BLOCK * 2];

/// How an incoming block's timestamp relates to the next block expected on disk (`P1.md` §3.6).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// Earlier than what is already written (e.g. written before a restart): skip it.
    Before,
    /// Exactly the next expected block: write it directly.
    Next,
    /// Ahead of the next expected block: pad `blocks` silent blocks first, then write it.
    Ahead { blocks: u32 },
}

/// Pure classification of `block_ms` against the writer's next expected timestamp `next_ms`.
pub fn place(next_ms: u32, block_ms: u32) -> Place {
    if block_ms < next_ms {
        Place::Before
    } else {
        let blocks = (block_ms - next_ms) / BLOCK_MS;
        if blocks == 0 { Place::Next } else { Place::Ahead { blocks } }
    }
}

/// Audio leaves this module only for a stated purpose. There is no other way to read it.
pub enum Pass {
    /// To measure local input levels for a finished recording until the reader moves on.
    Review(crate::rt::supervise::Tree),
    /// To transcribe the recording after it has ended.
    Write,
    /// To export the audio because the person asked for it.
    Export,
    /// To play a finished recording back to the person on this device, one stretch at a time.
    Listen,
    /// To file the recording with its audio in a city's archive, the one place audio may stay.
    City,
}

impl Pass {
    fn check(&self) -> io::Result<()> {
        if matches!(self, Self::Review(tree) if tree.is_cancelled()) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        Ok(())
    }
}

fn file(dir: &Path, minute: u32) -> PathBuf {
    dir.join(format!("{minute:05}.tape"))
}

fn open(dir: &Path, minute: u32) -> io::Result<File> {
    OpenOptions::new().create(true).append(true).open(file(dir, minute))
}

fn nonce(minute: u32, index: u32) -> [u8; 12] {
    let mut n = [0; 12];
    n[..4].copy_from_slice(&minute.to_be_bytes());
    n[8..].copy_from_slice(&index.to_be_bytes());
    n
}

fn bad(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

pub struct Writer {
    dir: PathBuf,
    cipher: Aes256Gcm,
    minute: u32,
    file: File,
    next_ms: u32,
    dirty: bool,
    padded_since: u64,
}

impl Writer {
    /// `key` belongs to this recording alone: positions repeat across recordings.
    /// When `dir` already holds minute files, computes the next expected block timestamp from file
    /// sizes without decrypting and truncates any partial tail block on the last minute file.
    pub fn create(dir: &Path, key: &[u8; 32]) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let spans = inspect_minutes(dir, true)?;
        let (minute, next_ms) = match spans.last() {
            Some(&(last_min, blocks_in_last)) => {
                (last_min, last_min * MINUTE_MS + blocks_in_last * BLOCK_MS)
            }
            None => (0, 0),
        };
        Ok(Self {
            dir: dir.into(),
            cipher: Aes256Gcm::new(key.into()),
            minute,
            file: open(dir, minute)?,
            next_ms,
            dirty: false,
            padded_since: 0,
        })
    }

    fn write_plain(&mut self, t_ms: u32, plain: &[u8]) -> io::Result<()> {
        let (minute, index) = (t_ms / MINUTE_MS, t_ms % MINUTE_MS / BLOCK_MS);
        if minute != self.minute {
            // A finished minute is made durable. The current one rides the page cache:
            // syncing ten times a second is far too slow on macOS.
            self.file.sync_data()?;
            self.dirty = false;
            self.file = open(&self.dir, minute)?;
            self.minute = minute;
        }
        let sealed = self.cipher.encrypt(&nonce(minute, index).into(), plain);
        self.file.write_all(&sealed.map_err(|_| bad("block does not seal"))?)?;
        self.dirty = true;
        self.next_ms = t_ms + BLOCK_MS;
        Ok(())
    }

    /// Appends `block`: skips blocks before `next_ms`, writes exact successors directly, and pads
    /// any hole ahead of `next_ms` with sealed silence across minute boundaries.
    pub fn append(&mut self, block: &Block) -> io::Result<()> {
        match place(self.next_ms, block.t_ms) {
            Place::Before => return Ok(()),
            Place::Next => {}
            Place::Ahead { blocks } => {
                let from_ms = self.next_ms;
                for i in 0..blocks {
                    self.write_plain(from_ms + i * BLOCK_MS, &SILENT_PLAIN)?;
                    self.padded_since += 1;
                }
                warn!("tape.pad", from_ms = from_ms, blocks = blocks);
            }
        }
        let plain: Vec<u8> = block.pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
        self.write_plain(block.t_ms, &plain)
    }

    pub fn sync(&mut self) -> io::Result<()> {
        self.file.sync_data()?;
        self.dirty = false;
        Ok(())
    }

    /// Silent blocks padded by this writer since the last call, resetting the tally.
    pub fn take_padded(&mut self) -> u64 {
        std::mem::take(&mut self.padded_since)
    }
}

/// A tape being written. Dropped, it is on the disk.
pub trait Reel: Send {
    fn append(&mut self, block: &Block) -> io::Result<()>;

    /// Flushes buffered audio to disk. Explicit close calls this so errors are reported.
    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }

    /// Silent blocks padded by this reel since the last call, resetting the tally.
    fn take_padded(&mut self) -> u64 {
        0
    }
}

impl Reel for Writer {
    fn append(&mut self, block: &Block) -> io::Result<()> {
        Writer::append(self, block)
    }

    fn sync(&mut self) -> io::Result<()> {
        Writer::sync(self)
    }

    fn take_padded(&mut self) -> u64 {
        Writer::take_padded(self)
    }
}

/// Opens a recording's tape for writing in a tier. Reading audio still goes only through
/// `tape::Pass`.
pub type Reels =
    Arc<dyn Fn(&Path, &[u8; 32], &'static Format) -> io::Result<Box<dyn Reel>> + Send + Sync>;

/// The real tape port: a recording that began on the first tape goes on there; any other is
/// written in its tier on the second ([`coded::CodedWriter`]).
pub fn reels() -> Reels {
    Arc::new(|dir, key, format| {
        if first_tape(dir) {
            Ok(Box::new(Writer::create(dir, key)?) as Box<dyn Reel>)
        } else {
            Ok(Box::new(coded::CodedWriter::create(dir, key, format)?) as Box<dyn Reel>)
        }
    })
}

/// Whether `dir` holds minutes of the first tape (raw 16 kHz PCM).
fn first_tape(dir: &Path) -> bool {
    minutes(dir).is_ok_and(|minutes| !minutes.is_empty())
}

/// Whether `dir` holds minutes of the second tape.
fn second_tape(dir: &Path) -> bool {
    coded::minutes(dir).is_ok_and(|minutes| !minutes.is_empty())
}

/// Which tape a folder holds; both at once is not a recording ZuTalk wrote.
fn which(dir: &Path) -> io::Result<bool> {
    match (first_tape(dir), second_tape(dir)) {
        (true, true) => Err(bad("two tapes in one recording")),
        (_, second) => Ok(second),
    }
}

/// A tape that is closed is on the disk.
impl Drop for Writer {
    fn drop(&mut self) {
        if self.dirty {
            let _ = self.file.sync_data(); // dropped: Drop cannot return errors; normal close syncs explicitly via Reel::sync
        }
    }
}

/// The minutes on the disk, in order.
fn minutes(dir: &Path) -> io::Result<Vec<u32>> {
    let names = fs::read_dir(dir)?.filter_map(|entry| entry.ok()?.file_name().into_string().ok());
    let mut minutes: Vec<u32> =
        names.filter_map(|n| n.strip_suffix(".tape")?.parse().ok()).collect();
    minutes.sort_unstable();
    Ok(minutes)
}

/// Inspects minute files in `dir`, rejecting torn inner files and optionally truncating a torn
/// tail on the final minute file. Returns `(minute, whole_blocks)` in ascending order.
fn inspect_minutes(dir: &Path, repair: bool) -> io::Result<Vec<(u32, u32)>> {
    let mins = match minutes(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        other => other?,
    };
    let mut out = Vec::with_capacity(mins.len());
    for (i, &minute) in mins.iter().enumerate() {
        let path = file(dir, minute);
        let len = fs::metadata(&path)?.len();
        let whole = len / SEALED as u64 * SEALED as u64;
        if whole < len {
            // Only a crash leaves a short tail, and only on the file being written.
            if i + 1 < mins.len() {
                return Err(bad("a short block inside the recording"));
            }
            if repair {
                OpenOptions::new().write(true).open(&path)?.set_len(whole)?;
            }
        }
        out.push((minute, (whole / SEALED as u64) as u32));
    }
    Ok(out)
}

fn verify_block_at(cipher: &Aes256Gcm, dir: &Path, minute: u32, index: u32) -> io::Result<()> {
    let mut f = File::open(file(dir, minute))?;
    f.seek(SeekFrom::Start(u64::from(index) * SEALED as u64))?;
    let mut sealed = vec![0u8; SEALED];
    f.read_exact(&mut sealed)?;
    cipher
        .decrypt(&nonce(minute, index).into(), sealed.as_slice())
        .map(|_| ())
        .map_err(|_| bad("block does not open"))
}

fn scan_range(
    dir: &Path,
    pass: &Pass,
    key: &[u8; 32],
    from_ms: u32,
    to_ms: u32,
    mut each: impl FnMut(Block),
) -> io::Result<u32> {
    let (cipher, minutes) = (Aes256Gcm::new(key.into()), minutes(dir)?);
    let mut blocks = 0;
    for (i, &minute) in minutes.iter().enumerate() {
        let min_start_ms = minute * MINUTE_MS;
        let path = file(dir, minute);
        if min_start_ms >= to_ms {
            break;
        }
        let meta_blocks = (fs::metadata(&path)?.len() / SEALED as u64) as u32;
        if min_start_ms.saturating_add(MINUTE_MS) <= from_ms {
            blocks += meta_blocks;
            continue;
        }
        let bytes = fs::read(&path)?;
        let whole = bytes.len() / SEALED * SEALED;
        if whole < bytes.len() && i + 1 < minutes.len() {
            return Err(bad("a short block inside the recording"));
        }
        for (index, sealed) in bytes[..whole].chunks_exact(SEALED).enumerate() {
            pass.check()?;
            let t_ms = min_start_ms + index as u32 * BLOCK_MS;
            blocks += 1;
            if t_ms < from_ms || t_ms >= to_ms {
                continue;
            }
            let plain = cipher.decrypt(&nonce(minute, index as u32).into(), sealed);
            let plain = plain.map_err(|_| bad("block does not open"))?;
            let pcm = plain.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect();
            each(Block { wide: None, t_ms, pcm });
        }
    }
    Ok(blocks * BLOCK_MS)
}

/// Measures intact audio duration in `dir` in `O(minutes)` via file sizes alone (no decryption).
/// Missing folder returns `Ok(0)`.
pub fn length_ms(dir: &Path) -> io::Result<u32> {
    if which(dir)? {
        return coded::length_ms(dir);
    }
    let spans = inspect_minutes(dir, false)?;
    Ok(spans.into_iter().map(|(_, blocks)| blocks * BLOCK_MS).sum())
}

/// After a crash: cuts the torn tail off in `O(minutes)` via file sizes, authenticates boundary
/// blocks against `key`, and returns how much audio is intact, in ms.
/// A missing folder means nothing was written yet (0 ms), matching [`destroy`].
pub fn recover(dir: &Path, key: &[u8; 32]) -> io::Result<u32> {
    if which(dir)? {
        return coded::recover(dir, key);
    }
    let spans = inspect_minutes(dir, true)?;
    let cipher = Aes256Gcm::new(key.into());
    let non_empty: Vec<(u32, u32)> = spans.iter().copied().filter(|&(_, b)| b > 0).collect();
    if let Some(&(first_min, _)) = non_empty.first() {
        verify_block_at(&cipher, dir, first_min, 0)?;
    }
    if let Some(&(last_min, last_blocks)) = non_empty.last()
        && (non_empty.len() > 1 || last_blocks > 1)
    {
        verify_block_at(&cipher, dir, last_min, last_blocks - 1)?;
    }
    Ok(spans.into_iter().map(|(_, blocks)| blocks * BLOCK_MS).sum())
}

/// Every block in order, and the length of the recording in ms. Needs a `Pass`.
pub fn read(dir: &Path, key: &[u8; 32], _pass: &Pass, each: impl FnMut(Block)) -> io::Result<u32> {
    read_range(dir, key, _pass, 0, u32::MAX, each)
}

/// Every block covering `[from_ms, to_ms)` without reading or decrypting outside minute files.
pub fn read_range(
    dir: &Path,
    key: &[u8; 32],
    _pass: &Pass,
    from_ms: u32,
    to_ms: u32,
    each: impl FnMut(Block),
) -> io::Result<u32> {
    if which(dir)? {
        coded::read_range(dir, key, _pass, from_ms, to_ms, each)
    } else {
        scan_range(dir, _pass, key, from_ms, to_ms, each)
    }
}

/// Every block of the second tape as it keeps it, encoded, for a stated purpose: the tier, its
/// codec delay and the length in ms; `None` when the recording is on the first tape.
pub fn read_coded(
    dir: &Path,
    key: &[u8; 32],
    _pass: &Pass,
    each: impl FnMut(coded::Coded),
) -> io::Result<Option<(&'static Format, u32, u32)>> {
    coded::each_coded(dir, key, usize::MAX, each)
}

/// Coded blocks covering `[from_ms, to_ms)` (including one pre-roll block before `from_ms`).
pub fn read_coded_range(
    dir: &Path,
    key: &[u8; 32],
    _pass: &Pass,
    from_ms: u32,
    to_ms: u32,
    each: impl FnMut(coded::Coded),
) -> io::Result<Option<(&'static Format, u32, u32)>> {
    let from_block = (from_ms / BLOCK_MS).saturating_sub(1);
    let to_block = if to_ms == u32::MAX { u32::MAX } else { to_ms.div_ceil(BLOCK_MS) };
    coded::each_coded_range(dir, key, usize::MAX, from_block, to_block, || Ok(()), each)
}

/// Every block of the second tape as it keeps it, with the samples it decodes to, for a stated
/// purpose; `None` when the recording is on the first tape.
pub fn read_heard(
    dir: &Path,
    key: &[u8; 32],
    _pass: &Pass,
    each: impl FnMut(coded::Coded, &[f32]),
) -> io::Result<Option<(&'static Format, u32, u32)>> {
    coded::each_heard(dir, key, each)
}

/// Every block of the second tape decoded at the tier's own rate and channels, interleaved, for
/// a stated purpose; `None` when the recording is on the first tape.
pub fn read_wide(
    dir: &Path,
    key: &[u8; 32],
    _pass: &Pass,
    each: impl FnMut(u32, &[f32]),
) -> io::Result<Option<&'static Format>> {
    coded::read_wide(dir, key, each)
}

/// Whether any of the audio is on the disk.
pub fn kept(dir: &Path) -> bool {
    first_tape(dir) || second_tape(dir)
}

/// In-process identity of the minute files for disposable views. Journals aren't audio.
pub(crate) fn revision(dir: &Path) -> io::Result<Option<u64>> {
    let entries = match fs::read_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let mut files = Vec::new();
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let Some((n, ext)) = name.to_str().and_then(|s| s.split_once('.')) else { continue };
        if matches!(ext, "tape" | coded::EXTENSION) && n.parse::<u32>().is_ok() {
            let meta = entry.metadata()?;
            files.push((name, meta.len(), meta.modified()?));
        }
    }
    if files.is_empty() {
        return Ok(None);
    }
    files.sort_unstable();
    let mut hash = DefaultHasher::new();
    files.hash(&mut hash);
    Ok(Some(hash.finish()))
}

/// Maximum automatic recovery attempts per tape before stopping to prevent crash-loops.
pub const RECOVERY_MAX_TIMES: u32 = 3;
/// Sidecar marker tracking automatic recovery attempts for an unsealed tape directory.
const RECOVERY_ATTEMPTS_FILE: &str = "recover.attempts";

/// Increments and persists the recovery attempt count inside `dir`, returning the new count.
pub fn note_recovery_attempt(dir: &Path) -> io::Result<u32> {
    let path = dir.join(RECOVERY_ATTEMPTS_FILE);
    let prior = match fs::read_to_string(&path) {
        Ok(text) => text.trim().parse::<u32>().unwrap_or(0),
        Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
        Err(error) => return Err(error),
    };
    let next = prior.saturating_add(1);
    crate::rt::durable::write(&path, next.to_string().as_bytes())?;
    Ok(next)
}

/// Returns `true` when `attempts` has exceeded [`RECOVERY_MAX_TIMES`].
pub const fn recovery_exhausted(attempts: u32) -> bool {
    attempts > RECOVERY_MAX_TIMES
}

/// Removes the recovery attempt marker after a tape recovers cleanly.
pub fn clear_recovery_attempts(dir: &Path) -> io::Result<()> {
    match fs::remove_file(dir.join(RECOVERY_ATTEMPTS_FILE)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// Deletes the audio for good: every minute, then the folder, unless something else is in it
/// (a write's journal that still owes the service a deletion). Gone already is gone.
pub fn destroy(dir: &Path) -> io::Result<()> {
    let minutes = match minutes(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        minutes => minutes?,
    };
    minutes.into_iter().try_for_each(|minute| fs::remove_file(file(dir, minute)))?;
    for minute in coded::minutes(dir)? {
        fs::remove_file(dir.join(format!("{minute:05}.{}", coded::EXTENSION)))?;
    }
    let _ = clear_recovery_attempts(dir); // dropped: marker may not exist
    match fs::remove_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(()),
        done => done,
    }
}
