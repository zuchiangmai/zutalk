//! The second tape: each block encoded in the recording's tier (`codec::FORMATS`), sealed a
//! second at a time. One file a minute, `NNNNN.tape2`: an 8-byte header naming the tier, then
//! records. A record is a head (sealed length u32, blocks u8, flags u8, salt u32) and the
//! AES-256-GCM seal of its blocks, each block its length (u16) and its bytes. The seal's nonce
//! is the record's first block position and the writer's salt; its associated data is the file
//! header, that position, the block count and the flags. So nothing can be reordered, spliced
//! or relabelled, a writer that starts again after a crash never reuses a nonce, and a crash
//! leaves at most a short tail on the last file.

use crate::capture::audio::Resampler;
use crate::capture::clock::{BLOCK, Block};
use crate::capture::codec::{self, Decoder, Encoder, Format, fit};
use aes_gcm::Aes256Gcm;
use aes_gcm::aead::{Aead, KeyInit, Payload};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use zutalk_log::warn;

use super::{BLOCK_MS, Place, place};

const MAGIC: [u8; 4] = *b"ZTAP";
const VERSION: u8 = 2;
/// Bytes of a file header: magic, version, tier code, codec delay (u16).
const HEADER_BYTES: usize = 8;
/// Bytes of a record head: sealed length (u32), blocks (u8), flags (u8), salt (u32).
const HEAD_BYTES: usize = 10;
/// Bytes AES-GCM adds to what it seals.
const TAG_BYTES: usize = 16;
/// Blocks sealed together: a second, so a crash loses at most a second, and a record's head and
/// tag add about 0.5% to the meeting tier instead of the 5% one seal per block would.
const RECORD_BLOCKS: u8 = 10;
/// Blocks in one minute file (60 000 ms of 100 ms blocks).
const MINUTE_BLOCKS: u32 = 600;
/// The record begins a new encoder: a decoder starts again here and skips the codec's delay.
const FRESH: u8 = 1;
/// The largest sealed record a reader accepts: ten FLAC blocks of 48 kHz stereo at 24 bits,
/// stored verbatim at worst, with their lengths and the tag.
const RECORD_MAX_BYTES: usize = 10 * (2 + 4_800 * 2 * 3 + 64) + TAG_BYTES;
/// Blocks of silence fed through the resampler at the end so its delay comes out: one block
/// holds 100 ms, far more than any resampler here delays.
const FLUSH_BLOCKS: u32 = 2;
/// File name ending of the second tape.
pub const EXTENSION: &str = "tape2";

fn bad(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

fn file(dir: &Path, minute: u32) -> PathBuf {
    dir.join(format!("{minute:05}.{EXTENSION}"))
}

fn nonce(start: u32, salt: u32) -> [u8; 12] {
    let mut n = [0; 12];
    n[..4].copy_from_slice(&start.to_be_bytes());
    n[4..8].copy_from_slice(&salt.to_be_bytes());
    n
}

fn aad(header: &[u8; HEADER_BYTES], start: u32, blocks: u8, flags: u8) -> Vec<u8> {
    let mut aad = header.to_vec();
    aad.extend_from_slice(&start.to_be_bytes());
    aad.extend_from_slice(&[blocks, flags]);
    aad
}

/// The minutes of the second tape on the disk, in order.
pub fn minutes(dir: &Path) -> io::Result<Vec<u32>> {
    let suffix = format!(".{EXTENSION}");
    let names = fs::read_dir(dir)?.filter_map(|entry| entry.ok()?.file_name().into_string().ok());
    let mut minutes: Vec<u32> =
        names.filter_map(|n| n.strip_suffix(suffix.as_str())?.parse().ok()).collect();
    minutes.sort_unstable();
    Ok(minutes)
}

/// The tier a file header names, and the codec delay it was written with.
fn parse_header(header: &[u8; HEADER_BYTES]) -> io::Result<(&'static Format, u32)> {
    if header[..4] != MAGIC || header[4] != VERSION {
        return Err(bad("not a tape"));
    }
    let format = codec::coded(header[5]).ok_or(bad("tape.format"))?;
    Ok((format, u32::from(u16::from_be_bytes([header[6], header[7]]))))
}

fn make_header(format: &Format, delay: u32) -> io::Result<[u8; HEADER_BYTES]> {
    let delay = u16::try_from(delay).map_err(|_| bad("codec delay"))?;
    let mut header = [0; HEADER_BYTES];
    header[..4].copy_from_slice(&MAGIC);
    header[4] = VERSION;
    header[5] = format.code;
    header[6..].copy_from_slice(&delay.to_be_bytes());
    Ok(header)
}

/// One record as a file holds it, before it is opened.
struct Head {
    sealed: usize,
    blocks: u8,
    flags: u8,
    salt: u32,
}

fn parse_head(head: &[u8; HEAD_BYTES]) -> io::Result<Head> {
    let sealed = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
    let blocks = head[4];
    if !(TAG_BYTES..=RECORD_MAX_BYTES).contains(&sealed) || !(1..=RECORD_BLOCKS).contains(&blocks) {
        return Err(bad("a record does not fit"));
    }
    Ok(Head {
        sealed,
        blocks,
        flags: head[5],
        salt: u32::from_be_bytes([head[6], head[7], head[8], head[9]]),
    })
}

/// A minute file as its heads describe it: its header, and its whole records' block counts.
struct Span {
    minute: u32,
    header: Option<[u8; HEADER_BYTES]>,
    blocks: u32,
}

/// Walks each file's record heads without opening a seal. A torn tail is cut off the last file
/// when `repair`, and is an error anywhere else, as is a minute inside the recording that is not
/// whole or a header that names another tier than the first.
fn inspect(dir: &Path, repair: bool) -> io::Result<Vec<Span>> {
    let mins = match minutes(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        other => other?,
    };
    let mut spans = Vec::with_capacity(mins.len());
    let mut first_header: Option<[u8; HEADER_BYTES]> = None;
    for (i, &minute) in mins.iter().enumerate() {
        let last = i + 1 == mins.len();
        let path = file(dir, minute);
        let mut f = File::open(&path)?;
        let len = f.metadata()?.len();
        let (mut whole, mut blocks, mut header) = (0u64, 0u32, None);
        let mut h = [0u8; HEADER_BYTES];
        if len >= HEADER_BYTES as u64 {
            f.read_exact(&mut h)?;
            parse_header(&h)?;
            if first_header.is_some_and(|first| first[..6] != h[..6]) {
                return Err(bad("a minute of another tier"));
            }
            first_header.get_or_insert(h);
            header = Some(h);
            whole = HEADER_BYTES as u64;
            let mut head = [0u8; HEAD_BYTES];
            while whole + HEAD_BYTES as u64 <= len {
                f.read_exact(&mut head)?;
                let head = parse_head(&head)?;
                let end = whole + (HEAD_BYTES + head.sealed) as u64;
                if end > len {
                    break;
                }
                f.seek(SeekFrom::Start(end))?;
                whole = end;
                blocks += u32::from(head.blocks);
            }
        }
        if whole < len || header.is_none() && len > 0 {
            if !last {
                return Err(bad("a short block inside the recording"));
            }
            if repair {
                OpenOptions::new().write(true).open(&path)?.set_len(if header.is_some() {
                    whole
                } else {
                    0
                })?;
            }
        }
        if !last && blocks != MINUTE_BLOCKS {
            return Err(bad("a short minute inside the recording"));
        }
        spans.push(Span { minute, header, blocks });
    }
    Ok(spans)
}

/// Writes blocks in a tier: encodes each, seals them a second at a time, a file a minute.
pub struct CodedWriter {
    dir: PathBuf,
    cipher: Aes256Gcm,
    format: &'static Format,
    encoder: Encoder,
    header: [u8; HEADER_BYTES],
    salt: u32,
    minute: u32,
    file: File,
    next_ms: u32,
    plain: Vec<u8>,
    blocks: u8,
    start: u32,
    fresh: bool,
    dirty: bool,
    padded_since: u64,
}

impl CodedWriter {
    /// A tape in `format`, or, when `dir` already holds one, that tape continued in the tier it
    /// began in: its torn tail is cut, and the next record starts a new encoder.
    pub fn create(dir: &Path, key: &[u8; 32], format: &'static Format) -> io::Result<Self> {
        fs::create_dir_all(dir)?;
        let spans = inspect(dir, true)?;
        let format = match spans.iter().find_map(|span| span.header) {
            Some(header) => parse_header(&header)?.0,
            None => format,
        };
        let (minute, next_ms) = match spans.last() {
            Some(span) => (span.minute, (span.minute * MINUTE_BLOCKS + span.blocks) * BLOCK_MS),
            None => (0, 0),
        };
        let mut encoder = Encoder::new(format).map_err(bad)?;
        let header = make_header(format, encoder.delay().map_err(bad)?)?;
        let salt = getrandom::u32().map_err(|_| bad("random"))?;
        let file = Self::open(dir, minute, &header)?;
        Ok(Self {
            dir: dir.into(),
            cipher: Aes256Gcm::new(key.into()),
            format,
            encoder,
            header,
            salt,
            minute,
            file,
            next_ms,
            plain: Vec::new(),
            blocks: 0,
            start: 0,
            fresh: true,
            dirty: false,
            padded_since: 0,
        })
    }

    fn open(dir: &Path, minute: u32, header: &[u8; HEADER_BYTES]) -> io::Result<File> {
        let mut f = OpenOptions::new().create(true).append(true).open(file(dir, minute))?;
        if f.metadata()?.len() == 0 {
            f.write_all(header)?;
        }
        Ok(f)
    }

    /// The tier this tape is written in.
    pub fn format(&self) -> &'static Format {
        self.format
    }

    fn seal(&mut self) -> io::Result<()> {
        if self.blocks == 0 {
            return Ok(());
        }
        let flags = if self.fresh { FRESH } else { 0 };
        let aad = aad(&self.header, self.start, self.blocks, flags);
        let payload = Payload { msg: &self.plain, aad: &aad };
        let sealed = self.cipher.encrypt(&nonce(self.start, self.salt).into(), payload);
        let sealed = sealed.map_err(|_| bad("block does not seal"))?;
        let mut record = Vec::with_capacity(HEAD_BYTES + sealed.len());
        record.extend_from_slice(&(sealed.len() as u32).to_be_bytes());
        record.extend_from_slice(&[self.blocks, flags]);
        record.extend_from_slice(&self.salt.to_be_bytes());
        record.extend_from_slice(&sealed);
        self.file.write_all(&record)?;
        self.plain.clear();
        (self.blocks, self.fresh, self.dirty) = (0, false, true);
        Ok(())
    }

    fn write_samples(&mut self, t_ms: u32, samples: &[f32]) -> io::Result<()> {
        let index = t_ms / BLOCK_MS;
        let minute = index / MINUTE_BLOCKS;
        if minute != self.minute {
            self.seal()?;
            self.file.sync_data()?;
            self.dirty = false;
            self.file = Self::open(&self.dir, minute, &self.header)?;
            self.minute = minute;
        }
        if self.blocks == 0 {
            self.start = index;
        }
        let bytes = self.encoder.block(index, samples).map_err(bad)?;
        let size = u16::try_from(bytes.len()).map_err(|_| bad("block too large"))?;
        self.plain.extend_from_slice(&size.to_be_bytes());
        self.plain.extend_from_slice(&bytes);
        self.blocks += 1;
        self.next_ms = t_ms + BLOCK_MS;
        if self.blocks == RECORD_BLOCKS { self.seal() } else { Ok(()) }
    }

    /// Appends `block` in this tape's tier: skips blocks before `next_ms`, and pads any hole
    /// ahead of it with encoded silence, across minute boundaries.
    pub fn append(&mut self, block: &Block) -> io::Result<()> {
        match place(self.next_ms, block.t_ms) {
            Place::Before => return Ok(()),
            Place::Next => {}
            Place::Ahead { blocks } => {
                let (from_ms, silence) = (self.next_ms, vec![0.0; self.format.block_samples()]);
                for i in 0..blocks {
                    self.write_samples(from_ms + i * BLOCK_MS, &silence)?;
                    self.padded_since += 1;
                }
                warn!("tape.pad", from_ms = from_ms, blocks = blocks);
            }
        }
        let samples = fit(self.format, &block.pcm, block.wide.as_deref()).map_err(bad)?;
        self.write_samples(block.t_ms, &samples)
    }

    /// Seals what is waiting and makes the file durable.
    pub fn sync(&mut self) -> io::Result<()> {
        self.seal()?;
        self.file.sync_data()?;
        self.dirty = false;
        Ok(())
    }

    pub fn take_padded(&mut self) -> u64 {
        std::mem::take(&mut self.padded_since)
    }
}

impl super::Reel for CodedWriter {
    fn append(&mut self, block: &Block) -> io::Result<()> {
        CodedWriter::append(self, block)
    }

    fn sync(&mut self) -> io::Result<()> {
        CodedWriter::sync(self)
    }

    fn take_padded(&mut self) -> u64 {
        CodedWriter::take_padded(self)
    }
}

/// A tape that is closed is on the disk, all of it sealed.
impl Drop for CodedWriter {
    fn drop(&mut self) {
        if self.blocks > 0 || self.dirty {
            let _ = self.sync(); // dropped: Drop cannot return errors; normal close syncs explicitly via Reel::sync
        }
    }
}

/// Intact audio in ms, from the record heads alone.
pub fn length_ms(dir: &Path) -> io::Result<u32> {
    Ok(inspect(dir, false)?.iter().map(|span| span.blocks * BLOCK_MS).sum())
}

/// One block as the tape keeps it: its position, whether a new encoder began with it, its bytes.
pub struct Coded<'a> {
    pub index: u32,
    pub fresh: bool,
    pub bytes: &'a [u8],
}

/// The tier a tape is in and its codec delay; `None` when it holds no second tape.
pub fn describe(dir: &Path) -> io::Result<Option<(&'static Format, u32)>> {
    for minute in minutes(dir)? {
        let mut f = File::open(file(dir, minute))?;
        let mut header = [0u8; HEADER_BYTES];
        if f.read_exact(&mut header).is_ok() {
            return parse_header(&header).map(Some);
        }
    }
    Ok(None)
}

/// Opens every record in order and hands each block over as the tape keeps it. Returns the
/// tier, its codec delay, and the length in ms; `limit` stops after that many records (all:
/// `usize::MAX`), which is how `recover` authenticates without decoding.
pub(crate) fn each_coded(
    dir: &Path,
    key: &[u8; 32],
    limit: usize,
    each: impl FnMut(Coded),
) -> io::Result<Option<(&'static Format, u32, u32)>> {
    each_coded_range(dir, key, limit, 0, u32::MAX, each)
}

pub(crate) fn each_coded_range(
    dir: &Path,
    key: &[u8; 32],
    limit: usize,
    from_block: u32,
    to_block: u32,
    mut each: impl FnMut(Coded),
) -> io::Result<Option<(&'static Format, u32, u32)>> {
    let spans = inspect(dir, false)?;
    let cipher = Aes256Gcm::new(key.into());
    let mut described = None;
    let (mut opened, mut total) = (0usize, 0u32);
    for span in &spans {
        let Some(header) = span.header else { continue };
        let (format, delay) = parse_header(&header)?;
        described.get_or_insert((format, delay));
        let mut start = span.minute * MINUTE_BLOCKS;
        let end = start + span.blocks;
        total += span.blocks;
        if end <= from_block || start >= to_block || opened >= limit {
            continue;
        }
        let mut f = File::open(file(dir, span.minute))?;
        f.seek(SeekFrom::Start(HEADER_BYTES as u64))?;
        while start < end && opened < limit && start < to_block {
            let mut head = [0u8; HEAD_BYTES];
            f.read_exact(&mut head)?;
            let head = parse_head(&head)?;
            let rec_end = start + u32::from(head.blocks);
            if rec_end <= from_block {
                f.seek(SeekFrom::Current(head.sealed as i64))?;
                start = rec_end;
                continue;
            }
            let mut sealed = vec![0u8; head.sealed];
            f.read_exact(&mut sealed)?;
            let aad = aad(&header, start, head.blocks, head.flags);
            let payload = Payload { msg: &sealed, aad: &aad };
            let plain = cipher.decrypt(&nonce(start, head.salt).into(), payload);
            let plain = plain.map_err(|_| bad("block does not open"))?;
            let mut rest = plain.as_slice();
            for n in 0..u32::from(head.blocks) {
                let (size, after) =
                    rest.split_first_chunk::<2>().ok_or(bad("block does not open"))?;
                let size = usize::from(u16::from_be_bytes(*size));
                if after.len() < size {
                    return Err(bad("block does not open"));
                }
                let (bytes, after) = after.split_at(size);
                let idx = start + n;
                if idx >= from_block && idx < to_block {
                    each(Coded { index: idx, fresh: n == 0 && head.flags & FRESH != 0, bytes });
                }
                rest = after;
            }
            if !rest.is_empty() {
                return Err(bad("block does not open"));
            }
            start = rec_end;
            opened += 1;
        }
    }
    Ok(described.map(|(format, delay)| (format, delay, total * BLOCK_MS)))
}

/// After a crash: cuts the torn tail off, opens the first and last records against `key`, and
/// returns how much audio is intact, in ms.
pub fn recover(dir: &Path, key: &[u8; 32]) -> io::Result<u32> {
    let spans = inspect(dir, true)?;
    each_coded(dir, key, 1, |_| {})?;
    let cipher = Aes256Gcm::new(key.into());
    if let Some(span) = spans.iter().rev().find(|span| span.blocks > 0)
        && let Some(header) = span.header
    {
        let mut f = File::open(file(dir, span.minute))?;
        f.seek(SeekFrom::Start(HEADER_BYTES as u64))?;
        let mut start = span.minute * MINUTE_BLOCKS;
        let end = start + span.blocks;
        loop {
            let mut head = [0u8; HEAD_BYTES];
            f.read_exact(&mut head)?;
            let head = parse_head(&head)?;
            if start + u32::from(head.blocks) < end {
                f.seek(SeekFrom::Current(head.sealed as i64))?;
                start += u32::from(head.blocks);
                continue;
            }
            let mut sealed = vec![0u8; head.sealed];
            f.read_exact(&mut sealed)?;
            let aad = aad(&header, start, head.blocks, head.flags);
            cipher
                .decrypt(&nonce(start, head.salt).into(), Payload { msg: &sealed, aad: &aad })
                .map_err(|_| bad("block does not open"))?;
            break;
        }
    }
    Ok(spans.iter().map(|span| span.blocks * BLOCK_MS).sum())
}

/// Decoded blocks in the tier's own rate and channels, positions kept exact: after each new
/// encoder its delay is skipped, and the stretch it covered is padded with silence at its end.
struct Unpack {
    format: &'static Format,
    delay: usize,
    decoder: Decoder,
    skip: usize,
    owed: u64,
    given: u64,
    held: Vec<f32>,
    out: Vec<f32>,
}

impl Unpack {
    fn new(format: &'static Format, delay: u32) -> io::Result<Self> {
        Ok(Self {
            format,
            delay: delay as usize * usize::from(format.channels),
            decoder: Decoder::new(format).map_err(bad)?,
            skip: 0,
            owed: 0,
            given: 0,
            held: Vec::new(),
            out: Vec::new(),
        })
    }

    fn block(&mut self, coded: &Coded, give: &mut impl FnMut(&[f32])) -> io::Result<()> {
        if coded.fresh {
            self.finish(give);
            self.decoder = Decoder::new(self.format).map_err(bad)?;
            self.skip = self.delay;
        }
        self.out.clear();
        self.decoder.block(coded.bytes, &mut self.out).map_err(bad)?;
        let skipped = self.skip.min(self.out.len());
        self.skip -= skipped;
        self.held.extend_from_slice(&self.out[skipped..]);
        self.owed += 1;
        let size = self.format.block_samples();
        while self.given < self.owed && self.held.len() >= size {
            give(&self.held[..size]);
            self.held.drain(..size);
            self.given += 1;
        }
        Ok(())
    }

    fn finish(&mut self, give: &mut impl FnMut(&[f32])) {
        let size = self.format.block_samples();
        while self.given < self.owed {
            self.held.resize(self.held.len().max(size), 0.0);
            give(&self.held[..size]);
            self.held.drain(..size);
            self.given += 1;
        }
        self.held.clear();
    }
}

/// Wide blocks down to the live path's 16 kHz mono, positions kept exact: the resampler's delay
/// is skipped at the start and made up with silence at the end.
struct Narrow {
    format: &'static Format,
    resampler: Option<Resampler>,
    skip: usize,
    held: Vec<i16>,
    mono: Vec<f32>,
    owed: u64,
    given: u64,
}

impl Narrow {
    fn new(format: &'static Format) -> io::Result<Self> {
        let resampler = if format.rate_hz == codec::NARROW_RATE_HZ {
            None
        } else {
            Some(Resampler::new(format.rate_hz).ok_or(bad("tape.format"))?)
        };
        let skip = resampler.as_ref().map_or(0, Resampler::delay);
        Ok(Self { format, resampler, skip, held: Vec::new(), mono: Vec::new(), owed: 0, given: 0 })
    }

    fn push(&mut self, samples: &[f32], each: &mut impl FnMut(Block)) {
        let channels = usize::from(self.format.channels);
        self.mono.clear();
        self.mono.extend(
            samples.chunks_exact(channels).map(|f| f.iter().sum::<f32>() / channels as f32),
        );
        self.owed += 1;
        self.feed(each);
    }

    fn feed(&mut self, each: &mut impl FnMut(Block)) {
        let at = self.held.len();
        match &mut self.resampler {
            Some(resampler) => resampler.push(&self.mono, &mut self.held),
            None => self
                .held
                .extend(self.mono.iter().map(|s| (s * 32_768.0).clamp(-32_768.0, 32_767.0) as i16)),
        }
        let skipped = self.skip.min(self.held.len() - at);
        self.held.drain(at..at + skipped);
        self.skip -= skipped;
        while self.given < self.owed && self.held.len() >= BLOCK {
            let pcm = self.held.drain(..BLOCK).collect();
            each(Block { t_ms: self.given as u32 * BLOCK_MS, pcm, wide: None });
            self.given += 1;
        }
    }

    fn finish(&mut self, each: &mut impl FnMut(Block)) {
        let silence = vec![0.0; self.format.block_frames()];
        let mut rounds = 0;
        while self.given < self.owed && self.resampler.is_some() && rounds < FLUSH_BLOCKS {
            self.mono.clone_from(&silence);
            self.feed(each);
            rounds += 1;
        }
        while self.given < self.owed {
            self.held.resize(self.held.len().max(BLOCK), 0);
            let pcm = self.held.drain(..BLOCK).collect();
            each(Block { t_ms: self.given as u32 * BLOCK_MS, pcm, wide: None });
            self.given += 1;
        }
    }
}

/// Every block in order as the live path's 16 kHz mono, and the length in ms.
pub(crate) fn read(dir: &Path, key: &[u8; 32], each: impl FnMut(Block)) -> io::Result<u32> {
    read_range(dir, key, 0, u32::MAX, each)
}

/// Decodes blocks covering `[from_ms, to_ms)` as 16 kHz mono PCM without decrypting outside minutes.
pub(crate) fn read_range(
    dir: &Path,
    key: &[u8; 32],
    from_ms: u32,
    to_ms: u32,
    mut each: impl FnMut(Block),
) -> io::Result<u32> {
    let Some((format, delay)) = describe(dir)? else { return Ok(0) };
    let (mut unpack, mut narrow) = (Unpack::new(format, delay)?, Narrow::new(format)?);
    let from_block = (from_ms / BLOCK_MS).saturating_sub(20);
    let to_block = if to_ms == u32::MAX { u32::MAX } else { to_ms.div_ceil(BLOCK_MS) };
    let offset_ms = from_block * BLOCK_MS;
    let mut emit = |mut block: Block| {
        block.t_ms = block.t_ms.saturating_add(offset_ms);
        if block.t_ms >= from_ms && block.t_ms < to_ms {
            each(block);
        }
    };
    let mut failed = None;
    let read = each_coded_range(dir, key, usize::MAX, from_block, to_block, |coded| {
        if failed.is_none()
            && let Err(e) = unpack.block(&coded, &mut |samples| narrow.push(samples, &mut emit))
        {
            failed = Some(e);
        }
    })?;
    if let Some(e) = failed {
        return Err(e);
    }
    unpack.finish(&mut |samples| narrow.push(samples, &mut emit));
    narrow.finish(&mut emit);
    Ok(read.map_or(0, |(_, _, ms)| ms))
}

/// Every block in order in the tier's own rate and channels, interleaved, and the tier.
pub(crate) fn read_wide(
    dir: &Path,
    key: &[u8; 32],
    mut each: impl FnMut(u32, &[f32]),
) -> io::Result<Option<&'static Format>> {
    let Some((format, delay)) = describe(dir)? else { return Ok(None) };
    let mut unpack = Unpack::new(format, delay)?;
    let (mut failed, mut index) = (None, 0u32);
    let mut give = |samples: &[f32]| {
        each(index, samples);
        index += 1;
    };
    each_coded(dir, key, usize::MAX, |coded| {
        if failed.is_none()
            && let Err(e) = unpack.block(&coded, &mut give)
        {
            failed = Some(e);
        }
    })?;
    if let Some(e) = failed {
        return Err(e);
    }
    unpack.finish(&mut give);
    Ok(Some(format))
}

/// Every block as the tape keeps it, with the samples it decodes to (a new decoder at each new
/// encoder, the codec delay not skipped): what a filing needs to name a part's loudness.
pub(crate) fn each_heard(
    dir: &Path,
    key: &[u8; 32],
    mut each: impl FnMut(Coded, &[f32]),
) -> io::Result<Option<(&'static Format, u32, u32)>> {
    let Some((format, _)) = describe(dir)? else { return Ok(None) };
    let mut decoder = Decoder::new(format).map_err(bad)?;
    let (mut samples, mut failed) = (Vec::new(), None);
    let read = each_coded(dir, key, usize::MAX, |coded| {
        if failed.is_some() {
            return;
        }
        if coded.fresh {
            match Decoder::new(format) {
                Ok(fresh) => decoder = fresh,
                Err(code) => return failed = Some(bad(code)),
            }
        }
        samples.clear();
        match decoder.block(coded.bytes, &mut samples) {
            Ok(()) => each(coded, &samples),
            Err(code) => failed = Some(bad(code)),
        }
    })?;
    failed.map_or(Ok(read), Err)
}
