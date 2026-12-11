//! Plaintext `.ogg` spooler, `< 50 ms` hot space switcher, privacy mic release, Ogg CRC crash
//! recovery, and incremental 5-minute `tape/reel` background uploader for Venue Mode.
//!
//! Venue Mode writes standard unencrypted 16 kHz 32 kbps Ogg Opus segments under
//! `<data>/venue-spool/<reel_key>/`, never touching `.tape2` encryption or the secret store.

use crate::capture::audio::{Hear, Hearing, Notice, Source};
use crate::capture::clock::{Block, wall_ms};
use crate::capture::codec::{self, Encoder, Format, OPUS_PACKETS_PER_BLOCK, named as named_format};
use crate::capture::vad::{
    Phase as VadPhase, VAD_BLOCK_MS, Vad, VadGate, VadOp, local_minute_of_day,
};
use crate::id::keys::{self, Chain, Me, Service};
use crate::live::frame::{Composer, Frame};
use crate::live::lane::{self, LANE_NAMES, Mode as LaneMode};
use crate::live::wire::Dial;
use crate::out::audio::{OggOpus, opus_packets};
use crate::out::city::{self, CitySpace, Levels, ReelPart, ReelSpec, ReelState};
use crate::rt::queue::{self, Fanout, Full, Rx, Tx};
use crate::rt::signal::Register;
use crate::rt::supervise::{End, Tree};
use futures_util::stream;
use reqwest::header::{CONTENT_LENGTH, CONTENT_TYPE};
use reqwest::{Body, Client};
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tokio::sync::{Notify, watch};
use tokio::time::{MissedTickBehavior, interval};
use ts_rs::TS;
use zu::{Blob, Cid, Codec};
use zutalk_log::{info, warn};

/// Default local minute-of-day when Venue Mode enters overnight quiet hours (23:30 = 1_410).
pub const VENUE_QUIET_START_DEFAULT_MIN: u16 = 23 * 60 + 30;
/// Default local minute-of-day when Venue Mode exits overnight quiet hours (07:30 = 450).
pub const VENUE_QUIET_END_DEFAULT_MIN: u16 = 7 * 60 + 30;
/// Duration of each plaintext `.ogg` segment written to `venue-spool` (5 minutes).
pub const VENUE_PART_MS: u32 = 300_000;
/// Hard disk ceiling on `<data>/venue-spool/` (8 GiB = ~550 hours of 32 kbps speech).
pub const VENUE_SPOOL_MAX_BYTES: u64 = 8 * 1_024 * 1_024 * 1_024;
/// Opus 20 ms packets repeated from the previous 5-minute segment for seamless RFC 7845 pre-roll.
pub const VENUE_PART_PREROLL_FRAMES: usize = 4;
/// Maximum recent venue reel transfer rows published in `State` (`I8` bounded state).
pub const VENUE_RECENT_TRANSFERS_ROWS: usize = 8;
/// Maximum city spaces retained in [`VenueStatus`] (`I8` bounded state).
pub const VENUE_MAX_SPACES_ROWS: usize = 32;
/// Control messages buffered for the supervised `venue.capture` task.
pub const VENUE_CMD_QUEUE_MSGS: usize = 64;
/// Audio blocks buffered between the capture pump and `venue.capture` (16 seconds).
pub const VENUE_AUDIO_QUEUE_BLOCKS: usize = 160;
/// Streaming file-read chunks buffered between `venue.blob` and `reqwest` (2 × 64 KiB = 128 KiB).
pub const VENUE_BLOB_QUEUE_CHUNKS: usize = 2;
/// Chunk size read per disk read while streaming `.ogg` blobs to the city host (64 KiB).
pub const VENUE_STREAM_CHUNK_BYTES: usize = 65_536;
/// Periodic gate, pause-expiry, and elapsed-time check cadence in `venue.capture` (1 Hz).
pub const VENUE_TICK_MS: u64 = 1_000;
/// Initial retry wait when `venue.upload` encounters a transient network or 5xx error (2 seconds).
pub const VENUE_UPLOAD_RETRY_MS: u64 = 2_000;
/// Maximum retry wait for `venue.upload` while offline (30 seconds).
pub const VENUE_UPLOAD_RETRY_MAX_MS: u64 = 30_000;
/// Audio blocks fanned out to optional live screen caption lanes in Venue Mode (16 seconds).
pub const VENUE_LIVE_FANOUT_BLOCKS: usize = 160;
/// Caption events buffered between live lanes and the Venue frame composer.
pub const VENUE_LIVE_EVENTS: usize = 64;
/// Frame composer publish cadence for optional Venue live captions (10 Hz).
pub const VENUE_LIVE_FRAME_MS: u64 = 100;
/// Ogg Opus granule sample rate per RFC 7845 §4.
const OGG_GRANULE_RATE_HZ: u64 = 48_000;
/// Minutes in a 24-hour day.
const MINUTES_PER_DAY: u16 = 1_440;
/// Maximum valid UTC offset in minutes (±14 hours).
const MAX_TZ_OFFSET_MIN: i32 = 14 * 60;
/// Subdirectory under `<data>/` holding unencrypted `.ogg` segments awaiting city upload.
pub const VENUE_SPOOL_DIR: &str = "venue-spool";

fn clone_source(source: &Source) -> Source {
    match source {
        Source::Mic { device } => Source::Mic { device: device.clone() },
        Source::System => Source::System,
        Source::Both { device } => Source::Both { device: device.clone() },
        Source::File(path) => Source::File(path.clone()),
    }
}

fn same_source(a: &Source, b: &Source) -> bool {
    match (a, b) {
        (Source::Mic { device: da }, Source::Mic { device: db }) => da == db,
        (Source::System, Source::System) => true,
        (Source::Both { device: da }, Source::Both { device: db }) => da == db,
        (Source::File(pa), Source::File(pb)) => pa == pb,
        _ => false,
    }
}

/// Persisted Venue Mode configuration inside `Setup` (`settings.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
#[serde(default)]
pub struct VenueSetup {
    pub enabled: bool,
    pub city: String,
    pub space: String,
    pub space_name: String,
    pub quiet_hours_on: bool,
    pub quiet_start_min: u16,
    pub quiet_end_min: u16,
    pub live_captions: bool,
    pub stage_view: bool,
    #[serde(default)]
    pub tz_offset_min: i32,
}

impl Default for VenueSetup {
    fn default() -> Self {
        Self {
            enabled: false,
            city: String::new(),
            space: String::new(),
            space_name: String::new(),
            quiet_hours_on: true,
            quiet_start_min: VENUE_QUIET_START_DEFAULT_MIN,
            quiet_end_min: VENUE_QUIET_END_DEFAULT_MIN,
            live_captions: false,
            stage_view: false,
            tz_offset_min: 0,
        }
    }
}

impl VenueSetup {
    /// Clamps minute-of-day and timezone fields and trims city/space strings.
    pub fn normalized(mut self) -> Self {
        self.city = self.city.trim().to_owned();
        self.space = self.space.trim().to_owned();
        self.space_name = self.space_name.trim().to_owned();
        self.quiet_start_min %= MINUTES_PER_DAY;
        self.quiet_end_min %= MINUTES_PER_DAY;
        self.tz_offset_min = self.tz_offset_min.clamp(-MAX_TZ_OFFSET_MIN, MAX_TZ_OFFSET_MIN);
        self
    }
}

/// UI-facing Venue Mode operating phase (`State.venue.phase`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub enum VenuePhase {
    #[default]
    Off,
    Quiet,
    Paused,
    Armed,
    Capturing,
}

impl VenuePhase {
    /// Stable plain log code for `venue.phase`.
    pub const fn code(self) -> &'static str {
        match self {
            VenuePhase::Off => "Off",
            VenuePhase::Quiet => "Quiet",
            VenuePhase::Paused => "Paused",
            VenuePhase::Armed => "Armed",
            VenuePhase::Capturing => "Capturing",
        }
    }

    fn from_vad(phase: VadPhase) -> Self {
        match phase {
            VadPhase::Off => VenuePhase::Off,
            VadPhase::Quiet => VenuePhase::Quiet,
            VadPhase::Paused => VenuePhase::Paused,
            VadPhase::Armed => VenuePhase::Armed,
            VadPhase::Capturing => VenuePhase::Capturing,
        }
    }
}

/// Transfer status of one venue reel row in the `Server Transfers` rail.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub enum VenueTransferState {
    #[default]
    Recording,
    Uploading,
    Queued,
    Synced,
    Failed,
}

/// Bounded summary of one active, queued, or recently synced `tape/reel`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct VenueTransfer {
    pub reel_key: String,
    pub space: String,
    pub space_name: String,
    #[ts(type = "number")]
    pub start: i64,
    #[ts(type = "number")]
    pub end: i64,
    pub parts_done: u32,
    pub parts_total: u32,
    #[ts(type = "number")]
    pub bytes_queued: u64,
    pub state: VenueTransferState,
    pub error: Option<String>,
}

/// Bounded live Venue Mode snapshot carried inside `State` (`<= 8` transfer rows, `<= 32` spaces).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct VenueStatus {
    pub phase: VenuePhase,
    pub space: String,
    pub space_name: String,
    #[ts(type = "number | null")]
    pub reel_started_ms: Option<i64>,
    #[ts(type = "number")]
    pub elapsed_ms: u64,
    #[ts(type = "number | null")]
    pub paused_until_ms: Option<i64>,
    pub queued_segments: u32,
    #[ts(type = "number")]
    pub queued_bytes: u64,
    pub synced_reels: u32,
    pub offline: bool,
    pub last_error: Option<String>,
    pub spaces: Vec<CitySpace>,
    pub transfers: Vec<VenueTransfer>,
}

/// Persisted metadata for one 5-minute `.ogg` file inside `<data>/venue-spool/<reel_key>/reel.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpoolPartMeta {
    pub n: u32,
    pub file_name: String,
    pub cid: String,
    pub size: u64,
    pub t0: u32,
    pub dur: u32,
    pub lv: String,
}

impl SpoolPartMeta {
    fn to_reel_part(&self) -> Result<ReelPart, &'static str> {
        let cid: Cid = self.cid.parse().map_err(|_| "city.bad")?;
        Ok(ReelPart {
            t0: self.t0,
            dur: self.dur,
            lv: self.lv.clone(),
            file: Blob { cid, mime: "audio/ogg".into(), size: self.size },
        })
    }
}

/// Atomic manifest persisted at `<data>/venue-spool/<reel_key>/reel.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ReelManifest {
    pub reel_key: String,
    pub city: String,
    pub city_did: String,
    pub space: String,
    pub space_name: String,
    pub start: i64,
    pub end: i64,
    pub state: ReelState,
    pub last_at: i64,
    pub parts: Vec<SpoolPartMeta>,
    pub uploaded_mask: u64,
    pub sealed_delivered: bool,
    pub fatal_error: Option<String>,
    pub spoken: Vec<String>,
    pub shown: Vec<String>,
    pub terms: Vec<String>,
}

impl ReelManifest {
    /// Number of finished `.ogg` parts already uploaded (`201`/`204`/`200`).
    pub fn parts_uploaded(&self) -> u32 {
        (0..self.parts.len())
            .filter(|&idx| idx < 64 && ((self.uploaded_mask >> idx) & 1) == 1)
            .count() as u32
    }

    /// True when every part in `parts` has been uploaded and deleted from local disk.
    pub fn all_parts_uploaded(&self) -> bool {
        (0..self.parts.len()).all(|idx| idx < 64 && ((self.uploaded_mask >> idx) & 1) == 1)
    }

    /// Remaining unuploaded `.ogg` bytes referenced by this manifest.
    pub fn queued_bytes(&self) -> u64 {
        self.parts
            .iter()
            .enumerate()
            .filter(|&(idx, _)| idx >= 64 || ((self.uploaded_mask >> idx) & 1) == 0)
            .map(|(_, p)| p.size)
            .sum()
    }
}

/// Computes the standard Ogg page CRC-32 (RFC 3533 §6, polynomial `0x04C11DB7`, MSB-first,
/// bytes `22..26` zeroed).
pub fn ogg_page_crc32(page: &[u8]) -> u32 {
    let mut crc = 0u32;
    for (idx, &raw) in page.iter().enumerate() {
        let byte = if (22..26).contains(&idx) { 0 } else { raw };
        crc ^= u32::from(byte) << 24;
        for _ in 0..8 {
            crc = if (crc & 0x8000_0000) != 0 { (crc << 1) ^ 0x04C1_1DB7 } else { crc << 1 };
        }
    }
    crc
}

/// Validates and truncates an unsealed `.ogg.part` file to its last CRC-valid Ogg audio page,
/// stamps the Ogg EOS flag (`0x04`) with a fresh page CRC, renames it to `<stem>.ogg`, and
/// returns `(duration_ms, Blob)` — or deletes the `.ogg.part` and returns `None` if no audio
/// page survived before the crash.
pub fn recover_ogg_part_file(part_path: &Path) -> io::Result<Option<(u32, PathBuf, Blob)>> {
    let mut bytes = match fs::read(part_path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut offset = 0usize;
    let mut page_idx = 0usize;
    let mut pre_skip_48k = 0u16;
    let mut last_audio_page: Option<(usize, usize, u64)> = None;

    while offset + 27 <= bytes.len() {
        if &bytes[offset..offset + 4] != b"OggS" || bytes[offset + 4] != 0 {
            break;
        }
        let n_segs = usize::from(bytes[offset + 26]);
        let header_end = offset + 27 + n_segs;
        if header_end > bytes.len() {
            break;
        }
        let body_len: usize =
            bytes[offset + 27..header_end].iter().map(|&seg| usize::from(seg)).sum();
        let page_end = header_end + body_len;
        if page_end > bytes.len() {
            break;
        }
        let stored_crc = u32::from_le_bytes([
            bytes[offset + 22],
            bytes[offset + 23],
            bytes[offset + 24],
            bytes[offset + 25],
        ]);
        if ogg_page_crc32(&bytes[offset..page_end]) != stored_crc {
            break;
        }
        if page_idx == 0 && body_len >= 12 && &bytes[header_end..header_end + 8] == b"OpusHead" {
            pre_skip_48k = u16::from_le_bytes([bytes[header_end + 10], bytes[header_end + 11]]);
        }
        let granule = u64::from_le_bytes([
            bytes[offset + 6],
            bytes[offset + 7],
            bytes[offset + 8],
            bytes[offset + 9],
            bytes[offset + 10],
            bytes[offset + 11],
            bytes[offset + 12],
            bytes[offset + 13],
        ]);
        if page_idx >= 2 && granule > 0 {
            last_audio_page = Some((offset, page_end, granule));
        }
        offset = page_end;
        page_idx += 1;
    }

    let Some((last_start, valid_end, last_granule)) = last_audio_page else {
        let _ = fs::remove_file(part_path); // dropped: empty or header-only partial file discarded on crash recovery
        return Ok(None);
    };

    bytes.truncate(valid_end);
    bytes[last_start + 5] |= 0x04;
    let eos_crc = ogg_page_crc32(&bytes[last_start..valid_end]).to_le_bytes();
    bytes[last_start + 22..last_start + 26].copy_from_slice(&eos_crc);

    let file_name =
        part_path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let final_name = file_name.strip_suffix(".part").unwrap_or(&file_name);
    let final_path = part_path.with_file_name(final_name);
    write_atomic(&final_path, &bytes)?;
    if final_path != part_path {
        let _ = fs::remove_file(part_path); // dropped: superseded `.ogg.part` removed once `.ogg` is synced
    }

    let net_granules = last_granule.saturating_sub(u64::from(pre_skip_48k));
    let dur_ms = ((net_granules * 1_000) / OGG_GRANULE_RATE_HZ).max(VAD_BLOCK_MS) as u32;
    let blob = Blob {
        cid: Cid::of(Codec::Raw, &bytes),
        mime: "audio/ogg".into(),
        size: bytes.len() as u64,
    };
    Ok(Some((dur_ms, final_path, blob)))
}

fn write_atomic(dest: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut tmp_os = dest.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp = PathBuf::from(tmp_os);
    let written = File::create(&tmp).and_then(|mut f| {
        f.write_all(bytes)?;
        f.sync_all()
    });
    match written {
        Ok(()) => fs::rename(&tmp, dest),
        Err(e) => {
            let _ = fs::remove_file(&tmp); // dropped: preserve primary write error
            Err(e)
        }
    }
}

fn save_manifest(reel_dir: &Path, manifest: &ReelManifest) -> io::Result<()> {
    let bytes =
        serde_json::to_vec(manifest).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    write_atomic(&reel_dir.join("reel.json"), &bytes)
}

fn load_manifest(reel_dir: &Path) -> io::Result<ReelManifest> {
    let bytes = fs::read(reel_dir.join("reel.json"))?;
    serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Total bytes currently stored under `<data>/venue-spool/`.
pub fn spool_bytes(spool_root: &Path) -> u64 {
    let Ok(entries) = fs::read_dir(spool_root) else {
        return 0;
    };
    let mut total = 0u64;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir()
            && let Ok(sub) = fs::read_dir(&path)
        {
            for child in sub.flatten() {
                if let Ok(meta) = child.metadata()
                    && meta.is_file()
                {
                    total = total.saturating_add(meta.len());
                }
            }
        }
    }
    total
}

/// Scans `<data>/venue-spool/` on boot: recovers any interrupted `.ogg.part` files to their last
/// valid Ogg page CRC, marks unsealed reels as `sealed`, and removes empty orphan directories.
pub fn recover_spool(spool_root: &Path) -> u32 {
    let Ok(entries) = fs::read_dir(spool_root) else {
        return 0;
    };
    let mut recovered_reels = 0u32;
    let mut dirs: Vec<PathBuf> =
        entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    dirs.sort();

    for reel_dir in dirs {
        let Ok(mut manifest) = load_manifest(&reel_dir) else {
            let _ = fs::remove_dir_all(&reel_dir); // dropped: directory without readable reel.json cannot be signed
            continue;
        };
        let mut touched = false;
        if let Ok(children) = fs::read_dir(&reel_dir) {
            let mut part_files: Vec<PathBuf> = children
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.ends_with(".ogg.part"))
                })
                .collect();
            part_files.sort();
            for part_path in part_files {
                touched = true;
                if let Ok(Some((dur, final_path, blob))) = recover_ogg_part_file(&part_path) {
                    let file_name = final_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_default();
                    if !manifest.parts.iter().any(|p| p.file_name == file_name)
                        && manifest.parts.len() < city::REEL_PARTS_MAX
                    {
                        let t0: u32 = manifest.parts.iter().map(|p| p.dur).sum();
                        let n = manifest.parts.len() as u32;
                        manifest.parts.push(SpoolPartMeta {
                            n,
                            file_name,
                            cid: blob.cid.to_string(),
                            size: blob.size,
                            t0,
                            dur,
                            lv: String::new(),
                        });
                    }
                }
            }
        }
        if manifest.state != ReelState::Sealed {
            touched = true;
            manifest.state = ReelState::Sealed;
            let total_dur_ms: i64 = manifest.parts.iter().map(|p| i64::from(p.dur)).sum();
            manifest.end = manifest.end.max(manifest.start + total_dur_ms);
        }
        if manifest.parts.is_empty() {
            let _ = fs::remove_dir_all(&reel_dir); // dropped: empty unsealed reel directory cleaned on boot
            continue;
        }
        if touched && save_manifest(&reel_dir, &manifest).is_ok() {
            recovered_reels += 1;
            info!(
                "venue.reel",
                op = "recover",
                why = "boot",
                parts = manifest.parts.len() as u32,
                ms = (manifest.end - manifest.start).max(0) as u64,
            );
        }
    }
    recovered_reels
}

#[derive(Clone)]
struct EncodedFrame {
    coded: Vec<u8>,
    peak: i32,
}

struct OpenPart {
    n: u32,
    t0: u32,
    blocks: u32,
    part_path: PathBuf,
    final_path: PathBuf,
    file_name: String,
    levels: Levels,
    stream: OggOpus<BufWriter<File>>,
}

/// Active unencrypted `.ogg` reel writer under `<data>/venue-spool/<reel_key>/`.
pub struct ActiveReelWriter {
    reel_dir: PathBuf,
    manifest: ReelManifest,
    format: &'static Format,
    delay: u32,
    blocks_written: u32,
    preroll_packets: VecDeque<Vec<u8>>,
    open_part: Option<OpenPart>,
}

struct ReelCreateMeta {
    reel_key: String,
    city: String,
    city_did: String,
    space: String,
    space_name: String,
    spoken: Vec<String>,
    shown: Vec<String>,
    terms: Vec<String>,
}

impl ActiveReelWriter {
    fn create(
        spool_root: &Path,
        meta: ReelCreateMeta,
        start_ms: i64,
        format: &'static Format,
        delay: u32,
    ) -> io::Result<Self> {
        let reel_dir = spool_root.join(&meta.reel_key);
        fs::create_dir_all(&reel_dir)?;
        let manifest = ReelManifest {
            reel_key: meta.reel_key,
            city: meta.city,
            city_did: meta.city_did,
            space: meta.space,
            space_name: meta.space_name,
            start: start_ms,
            end: start_ms,
            state: ReelState::Recording,
            spoken: meta.spoken,
            shown: meta.shown,
            terms: meta.terms,
            ..ReelManifest::default()
        };
        save_manifest(&reel_dir, &manifest)?;
        Ok(Self {
            reel_dir,
            manifest,
            format,
            delay,
            blocks_written: 0,
            preroll_packets: VecDeque::with_capacity(VENUE_PART_PREROLL_FRAMES),
            open_part: None,
        })
    }

    fn push_frame(&mut self, frame: &EncodedFrame) -> io::Result<bool> {
        let rel_ms = self.blocks_written * (VAD_BLOCK_MS as u32);
        let mut sealed_checkpoint = false;
        if self
            .open_part
            .as_ref()
            .is_some_and(|open| rel_ms / VENUE_PART_MS != open.t0 / VENUE_PART_MS)
        {
            self.finish_open_part()?;
            sealed_checkpoint = true;
        }
        if self.open_part.is_none() {
            if self.manifest.parts.len() >= city::REEL_PARTS_MAX {
                return Ok(sealed_checkpoint);
            }
            let n = self.manifest.parts.len() as u32;
            let file_name = format!("{n:04}.ogg");
            let final_path = self.reel_dir.join(&file_name);
            let part_path = self.reel_dir.join(format!("{n:04}.ogg.part"));
            let file = File::create(&part_path)?;
            let packet_frames = self.format.block_frames() as u32 / OPUS_PACKETS_PER_BLOCK as u32;
            let skip = self.delay + (self.preroll_packets.len() as u32) * packet_frames;
            let mut stream = OggOpus::new(BufWriter::new(file), self.format, skip)?;
            for pkt in &self.preroll_packets {
                stream.push(pkt)?;
            }
            self.open_part = Some(OpenPart {
                n,
                t0: rel_ms,
                blocks: 0,
                part_path,
                final_path,
                file_name,
                levels: Levels::new(rel_ms),
                stream,
            });
        }
        let Some(open) = self.open_part.as_mut() else {
            return Ok(sealed_checkpoint);
        };
        open.levels.push(rel_ms, frame.peak);
        for pkt in opus_packets(&frame.coded)? {
            open.stream.push(pkt)?;
            if self.preroll_packets.len() >= VENUE_PART_PREROLL_FRAMES {
                self.preroll_packets.pop_front();
            }
            self.preroll_packets.push_back(pkt.to_vec());
        }
        open.blocks += 1;
        self.blocks_written += 1;
        self.manifest.end =
            self.manifest.start + i64::from(self.blocks_written) * (VAD_BLOCK_MS as i64);
        Ok(sealed_checkpoint)
    }

    fn finish_open_part(&mut self) -> io::Result<bool> {
        let Some(open) = self.open_part.take() else {
            return Ok(false);
        };
        if open.blocks == 0 {
            drop(open.stream);
            let _ = fs::remove_file(&open.part_path); // dropped: zero-block partial segment discarded
            return Ok(false);
        }
        let mut buf = open.stream.finish()?;
        buf.flush()?;
        let file = buf.into_inner().map_err(|e| e.into_error())?;
        file.sync_all()?;
        drop(file);
        fs::rename(&open.part_path, &open.final_path)?;
        let bytes = fs::read(&open.final_path)?;
        let cid = Cid::of(Codec::Raw, &bytes);
        let dur = open.blocks * (VAD_BLOCK_MS as u32);
        self.manifest.parts.push(SpoolPartMeta {
            n: open.n,
            file_name: open.file_name,
            cid: cid.to_string(),
            size: bytes.len() as u64,
            t0: open.t0,
            dur,
            lv: open.levels.finish(),
        });
        save_manifest(&self.reel_dir, &self.manifest)?;
        info!(
            "venue.reel",
            op = "part",
            why = "checkpoint",
            parts = self.manifest.parts.len() as u32,
            ms = u64::from(dur),
        );
        Ok(true)
    }

    fn seal(mut self, end_ms: i64, why: &'static str) -> io::Result<ReelManifest> {
        let _checkpointed = self.finish_open_part()?;
        self.manifest.state = ReelState::Sealed;
        let computed_end =
            self.manifest.start + i64::from(self.blocks_written) * (VAD_BLOCK_MS as i64);
        self.manifest.end = end_ms.max(computed_end).max(self.manifest.start);
        if self.manifest.parts.is_empty() {
            let _ = fs::remove_dir_all(&self.reel_dir); // dropped: empty reel directory needs no upload
            return Ok(self.manifest);
        }
        save_manifest(&self.reel_dir, &self.manifest)?;
        info!(
            "venue.reel",
            op = "seal",
            why = why,
            parts = self.manifest.parts.len() as u32,
            ms = (self.manifest.end - self.manifest.start).max(0) as u64,
        );
        Ok(self.manifest)
    }
}

/// Shared runtime state between `venue.capture` and `venue.upload`.
struct SharedVenue {
    active: bool,
    setup: VenueSetup,
    me: Option<Me>,
    city_did: Option<String>,
    spaces: Vec<CitySpace>,
    phase: VenuePhase,
    reel_started_ms: Option<i64>,
    elapsed_ms: u64,
    paused_until_ms: Option<i64>,
    active_reel: Option<(String, String, String, i64, i64, u32)>,
    uploading_key: Option<String>,
    synced_reels: u32,
    offline: bool,
    last_error: Option<String>,
    recent_synced: VecDeque<VenueTransfer>,
    spoken: Vec<String>,
    shown: Vec<String>,
    terms: Vec<String>,
    sound_source: Source,
    keys: Arc<Chain>,
    lane_setup: lane::Setup,
}

impl SharedVenue {
    fn snapshot(&self, spool_root: &Path) -> VenueStatus {
        let mut manifests = list_manifests(spool_root);
        if let Some((ref active_key, _, _, _, _, _)) = self.active_reel {
            manifests.retain(|m| &m.reel_key != active_key);
        }
        let mut queued_segments = 0u32;
        let mut queued_bytes = 0u64;
        let mut transfers = Vec::with_capacity(VENUE_RECENT_TRANSFERS_ROWS);

        if let Some((ref key, ref space, ref space_name, start, end, parts_done_disk)) =
            self.active_reel
        {
            let manifest = load_manifest(&spool_root.join(key)).ok(); // dropped: transient missing manifest reports 0 uploaded until flushed
            let uploaded = manifest.as_ref().map_or(0, ReelManifest::parts_uploaded);
            let pending_bytes = manifest.as_ref().map_or(0, ReelManifest::queued_bytes);
            let unuploaded = parts_done_disk.saturating_sub(uploaded);
            queued_segments = queued_segments.saturating_add(unuploaded);
            queued_bytes = queued_bytes.saturating_add(pending_bytes);
            transfers.push(VenueTransfer {
                reel_key: key.clone(),
                space: space.clone(),
                space_name: space_name.clone(),
                start,
                end,
                parts_done: uploaded,
                parts_total: parts_done_disk.max(1),
                bytes_queued: pending_bytes,
                state: VenueTransferState::Recording,
                error: None,
            });
        }

        manifests.sort_by_key(|b| std::cmp::Reverse(b.start));
        for m in manifests {
            let total = m.parts.len() as u32;
            let done = m.parts_uploaded();
            let unuploaded = total.saturating_sub(done);
            let bytes = m.queued_bytes();
            queued_segments = queued_segments.saturating_add(unuploaded);
            queued_bytes = queued_bytes.saturating_add(bytes);
            if transfers.len() < VENUE_RECENT_TRANSFERS_ROWS {
                let state = if m.fatal_error.is_some() {
                    VenueTransferState::Failed
                } else if self.uploading_key.as_deref() == Some(m.reel_key.as_str())
                    && !self.offline
                {
                    VenueTransferState::Uploading
                } else {
                    VenueTransferState::Queued
                };
                transfers.push(VenueTransfer {
                    reel_key: m.reel_key,
                    space: m.space,
                    space_name: m.space_name,
                    start: m.start,
                    end: m.end,
                    parts_done: done,
                    parts_total: total,
                    bytes_queued: bytes,
                    state,
                    error: m.fatal_error,
                });
            }
        }

        for synced in self.recent_synced.iter().rev() {
            if transfers.len() >= VENUE_RECENT_TRANSFERS_ROWS {
                break;
            }
            if !transfers.iter().any(|t| t.reel_key == synced.reel_key) {
                transfers.push(synced.clone());
            }
        }

        VenueStatus {
            phase: self.phase,
            space: self.setup.space.clone(),
            space_name: self.setup.space_name.clone(),
            reel_started_ms: self.reel_started_ms,
            elapsed_ms: self.elapsed_ms,
            paused_until_ms: self.paused_until_ms,
            queued_segments,
            queued_bytes,
            synced_reels: self.synced_reels,
            offline: self.offline,
            last_error: self.last_error.clone(),
            spaces: self.spaces.iter().take(VENUE_MAX_SPACES_ROWS).cloned().collect(),
            transfers,
        }
    }
}

fn list_manifests(spool_root: &Path) -> Vec<ReelManifest> {
    let Ok(entries) = fs::read_dir(spool_root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir()
            && let Ok(manifest) = load_manifest(&path)
        {
            out.push(manifest);
        }
    }
    out
}

/// Boxed payload for [`VenueCmd::Configure`] keeping `VenueCmd` compact on the bounded queue.
pub struct VenueConfigure {
    pub active: bool,
    pub setup: VenueSetup,
    pub spoken: Vec<String>,
    pub shown: Vec<String>,
    pub terms: Vec<String>,
    pub source: Source,
    pub keys: Arc<Chain>,
    pub lane_setup: lane::Setup,
}

/// Control messages sent to the supervised `venue.capture` task.
pub enum VenueCmd {
    Configure(Box<VenueConfigure>),
    SetIdentity { me: Option<Me>, keys: Arc<Chain> },
    SetSpaces { city_did: String, clock_offset_ms: i64, spaces: Vec<CitySpace> },
    SwitchSpace { space: String, space_name: String },
    Pause { minutes: u32 },
    Resume,
    Seal,
}

/// Construction ports for [`VenueHandle::start`].
pub struct VenuePorts {
    pub data: PathBuf,
    pub realtime: String,
    pub http: Client,
    pub hear: Hear,
    pub dial: Dial,
    pub frame: Register<Frame>,
    pub on_status: Arc<dyn Fn(VenueStatus) + Send + Sync>,
    pub on_level: Arc<dyn Fn(u16, u16) + Send + Sync>,
    pub on_notice: Arc<dyn Fn(&'static str) + Send + Sync>,
}

/// Running handle to the supervised `venue.capture` and `venue.upload` tasks.
#[derive(Clone)]
pub struct VenueHandle {
    cmds: Tx<VenueCmd>,
    upload_wake: Arc<Notify>,
    clock_offset_ms: Arc<AtomicI64>,
    shared: Arc<Mutex<SharedVenue>>,
    spool_root: PathBuf,
}

struct LiveBridge {
    tree: Tree,
    audio_bus: Fanout<Arc<Block>>,
    mode_tx: watch::Sender<LaneMode>,
}

impl VenueHandle {
    /// Recovers `<data>/venue-spool/` on boot and starts `venue.capture` + `venue.upload` on `tree`.
    pub fn start(tree: &Tree, ports: VenuePorts) -> Self {
        let spool_root = ports.data.join(VENUE_SPOOL_DIR);
        let _recovered = recover_spool(&spool_root);
        let stats = tree.stats();
        let (cmds, cmd_rx) = queue::bounded(stats, "venue.cmd", VENUE_CMD_QUEUE_MSGS, Full::Wait);
        let upload_wake = Arc::new(Notify::new());
        let clock_offset_ms = Arc::new(AtomicI64::new(0));
        let shared = Arc::new(Mutex::new(SharedVenue {
            active: false,
            setup: VenueSetup::default(),
            me: None,
            city_did: None,
            spaces: Vec::new(),
            phase: VenuePhase::Off,
            reel_started_ms: None,
            elapsed_ms: 0,
            paused_until_ms: None,
            active_reel: None,
            uploading_key: None,
            synced_reels: 0,
            offline: false,
            last_error: None,
            recent_synced: VecDeque::with_capacity(VENUE_RECENT_TRANSFERS_ROWS),
            spoken: Vec::new(),
            shown: Vec::new(),
            terms: Vec::new(),
            sound_source: Source::Mic { device: None },
            keys: Arc::new(Chain::new(None)),
            lane_setup: lane::Setup {
                endpoint: ports.realtime.clone(),
                model: "stt-rt-v6".into(),
                ..lane::Setup::default()
            },
        }));

        let handle = Self {
            cmds,
            upload_wake: upload_wake.clone(),
            clock_offset_ms: clock_offset_ms.clone(),
            shared: shared.clone(),
            spool_root: spool_root.clone(),
        };

        let cap_tree = tree.clone();
        let cap_shared = shared.clone();
        let cap_wake = upload_wake.clone();
        let cap_offset = clock_offset_ms.clone();
        let cap_spool = spool_root.clone();
        let cap_status = ports.on_status.clone();
        let cap_level = ports.on_level.clone();
        let cap_notice = ports.on_notice.clone();
        let cap_hear = ports.hear.clone();
        let cap_dial = ports.dial.clone();
        let cap_frame = ports.frame.clone();
        tree.spawn("venue.capture", async move {
            run_capture_loop(
                cap_tree, cmd_rx, cap_shared, cap_spool, cap_wake, cap_offset, cap_hear, cap_dial,
                cap_frame, cap_status, cap_level, cap_notice,
            )
            .await;
        });

        let up_tree = tree.clone();
        let up_shared = shared;
        let up_wake = upload_wake;
        let up_offset = clock_offset_ms;
        let up_spool = spool_root;
        let up_http = ports.http;
        let up_status = ports.on_status;
        tree.spawn("venue.upload", async move {
            run_upload_loop(up_tree, up_http, up_shared, up_spool, up_wake, up_offset, up_status)
                .await;
        });

        handle
    }

    /// Sends a control message without blocking the hub; returns `"busy"` only if full/closed.
    pub fn offer(&self, cmd: VenueCmd) -> Result<(), &'static str> {
        let wake = matches!(
            cmd,
            VenueCmd::Configure(_)
                | VenueCmd::SetIdentity { .. }
                | VenueCmd::SetSpaces { .. }
                | VenueCmd::SwitchSpace { .. }
                | VenueCmd::Pause { .. }
                | VenueCmd::Seal
        );
        self.cmds.offer(cmd).map_err(|_| "busy")?;
        if wake {
            self.upload_wake.notify_one();
        }
        Ok(())
    }

    /// Current aligned UTC clock in milliseconds (`wall_ms + clock_offset_ms`).
    pub fn aligned_now_ms(&self) -> i64 {
        (wall_ms() as i64).saturating_add(self.clock_offset_ms.load(Ordering::Relaxed))
    }

    /// Immediate bounded snapshot of [`VenueStatus`].
    pub fn status(&self) -> VenueStatus {
        let guard = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        guard.snapshot(&self.spool_root)
    }

    /// Wakes `venue.upload` immediately (used in tests or on manual retry).
    pub fn wake_uploader(&self) {
        self.upload_wake.notify_one();
    }
}

fn pcm_peak_rms(pcm: &[i16]) -> (u16, u16, i32) {
    if pcm.is_empty() {
        return (0, 0, 0);
    }
    let mut peak = 0u16;
    let mut sum_sq = 0u64;
    for &s in pcm {
        let amp = s.unsigned_abs();
        peak = peak.max(amp);
        sum_sq += u64::from(amp) * u64::from(amp);
    }
    let rms = (sum_sq as f64 / pcm.len() as f64).sqrt().round() as u16;
    (peak, rms, i32::from(peak.min(i16::MAX as u16)))
}

#[allow(clippy::too_many_arguments)]
async fn run_capture_loop(
    tree: Tree,
    mut cmd_rx: Rx<VenueCmd>,
    shared: Arc<Mutex<SharedVenue>>,
    spool_root: PathBuf,
    upload_wake: Arc<Notify>,
    clock_offset_ms: Arc<AtomicI64>,
    hear: Hear,
    dial: Dial,
    frame_reg: Register<Frame>,
    on_status: Arc<dyn Fn(VenueStatus) + Send + Sync>,
    on_level: Arc<dyn Fn(u16, u16) + Send + Sync>,
    on_notice: Arc<dyn Fn(&'static str) + Send + Sync>,
) {
    let format = named_format(codec::DEFAULT_TIER).unwrap_or(&codec::FORMATS[0]);
    let mut encoder: Option<Encoder> = None;
    let mut delay = 0u32;
    let mut encode_idx = 0u32;
    let mut vad = Vad::<EncodedFrame>::new();
    let mut hearing: Option<Box<dyn Hearing>> = None;
    let mut audio_rx: Option<Rx<Block>> = None;
    let mut writer: Option<ActiveReelWriter> = None;
    let mut live_bridge: Option<LiveBridge> = None;

    let mut ticker = interval(Duration::from_millis(VENUE_TICK_MS));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);

    let aligned_now =
        || -> i64 { (wall_ms() as i64).saturating_add(clock_offset_ms.load(Ordering::Relaxed)) };

    loop {
        let timer_active = hearing.is_some()
            || writer.is_some()
            || shared.lock().unwrap_or_else(PoisonError::into_inner).active;
        tokio::select! {
            biased;
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else { break };
                let now_ms = aligned_now();
                let mut reset_fatal = false;
                match cmd {
                    VenueCmd::Configure(cfg) => {
                        let VenueConfigure {
                            active,
                            setup,
                            spoken,
                            shown,
                            terms,
                            source,
                            keys,
                            lane_setup,
                        } = *cfg;
                        let setup = setup.normalized();
                        let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
                        let space_changed = guard.setup.space != setup.space && !setup.space.is_empty();
                        let city_changed = guard.setup.city != setup.city;
                        let source_changed = !same_source(&guard.sound_source, &source);
                        let langs_changed = guard.spoken != spoken || guard.shown != shown;
                        let captions_off = !active || !setup.live_captions;
                        if guard.active != active {
                            guard.paused_until_ms = None;
                        }
                        guard.active = active;
                        guard.setup = setup;
                        guard.spoken = spoken;
                        guard.shown = shown;
                        guard.terms = terms;
                        guard.sound_source = source;
                        guard.keys = keys;
                        guard.lane_setup = lane_setup;
                        if city_changed {
                            guard.city_did = None;
                            reset_fatal = true;
                        }
                        drop(guard);
                        if (captions_off || langs_changed) && let Some(bridge) = live_bridge.take() {
                            stop_live_bridge(bridge, &frame_reg);
                        }
                        if source_changed && hearing.is_some() {
                            hearing = None;
                            audio_rx = None;
                        }
                        if active && space_changed && vad.phase() == VadPhase::Capturing {
                            let out = vad.switch_space(now_ms);
                            apply_vad_ops(
                                out.ops,
                                &spool_root,
                                &shared,
                                &mut writer,
                                &mut encoder,
                                format,
                                delay,
                                &upload_wake,
                                &on_notice,
                            );
                        }
                    }
                    VenueCmd::SetIdentity { me, keys } => {
                        let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
                        if me.is_some() {
                            reset_fatal = true;
                        }
                        guard.me = me;
                        guard.keys = keys;
                    }
                    VenueCmd::SetSpaces { city_did, clock_offset_ms: off, spaces } => {
                        clock_offset_ms.store(off, Ordering::Relaxed);
                        let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
                        guard.city_did = Some(city_did);
                        guard.spaces = spaces.into_iter().take(VENUE_MAX_SPACES_ROWS).collect();
                        if guard.setup.space.is_empty()
                            && let Some((path, name)) =
                                guard.spaces.first().map(|s| (s.path.clone(), s.name.clone()))
                        {
                            guard.setup.space = path;
                            guard.setup.space_name = name;
                        }
                        guard.offline = false;
                        guard.last_error = None;
                        reset_fatal = true;
                    }
                    VenueCmd::SwitchSpace { space, space_name } => {
                        {
                            let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
                            guard.setup.space = space.trim().to_owned();
                            guard.setup.space_name = space_name.trim().to_owned();
                        }
                        let out = vad.switch_space(now_ms);
                        apply_vad_ops(
                            out.ops,
                            &spool_root,
                            &shared,
                            &mut writer,
                            &mut encoder,
                            format,
                            delay,
                            &upload_wake,
                            &on_notice,
                        );
                    }
                    VenueCmd::Pause { minutes } => {
                        let mins = i64::from(minutes.clamp(1, 720));
                        let until = now_ms.saturating_add(mins * 60_000);
                        let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
                        guard.paused_until_ms = Some(until);
                    }
                    VenueCmd::Resume => {
                        let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
                        guard.paused_until_ms = None;
                    }
                    VenueCmd::Seal => {
                        let out = vad.manual_seal();
                        apply_vad_ops(
                            out.ops,
                            &spool_root,
                            &shared,
                            &mut writer,
                            &mut encoder,
                            format,
                            delay,
                            &upload_wake,
                            &on_notice,
                        );
                    }
                }
                if reset_fatal {
                    clear_fatal_errors(&spool_root);
                    upload_wake.notify_one();
                }
                reconcile_gate_and_device(
                    &tree,
                    &shared,
                    &spool_root,
                    &mut vad,
                    &mut hearing,
                    &mut audio_rx,
                    &mut writer,
                    &mut live_bridge,
                    &mut encoder,
                    format,
                    delay,
                    &hear,
                    &frame_reg,
                    &upload_wake,
                    &on_status,
                    &on_level,
                    &on_notice,
                    aligned_now(),
                );
            }
            maybe_block = async {
                match audio_rx.as_mut() {
                    Some(rx) => rx.recv().await,
                    None => std::future::pending().await,
                }
            } => {
                let Some(block) = maybe_block else {
                    hearing = None;
                    audio_rx = None;
                    continue;
                };
                let (peak_u16, rms_u16, peak_i32) = pcm_peak_rms(&block.pcm);
                on_level(peak_u16, rms_u16);

                if encoder.is_none()
                    && let Ok(mut enc) = Encoder::new(format)
                {
                    delay = enc.delay().unwrap_or(0);
                    encoder = Some(enc);
                }
                let coded = match encoder
                    .as_mut()
                    .ok_or("codec.open")
                    .and_then(|enc| {
                        let floats = codec::fit(format, &block.pcm, block.wide.as_deref())?;
                        let out = enc.block(encode_idx, &floats)?;
                        encode_idx = encode_idx.wrapping_add(1);
                        Ok(out)
                    }) {
                    Ok(bytes) => bytes,
                    Err(_) => continue,
                };

                let now_ms = aligned_now();
                let (gate, want_captions, spoken, shown, keys, lane_setup) = {
                    let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    if guard.paused_until_ms.is_some_and(|until| now_ms >= until) {
                        guard.paused_until_ms = None;
                    }
                    let gate = VadGate {
                        enabled: guard.active
                            && guard.setup.enabled
                            && !guard.setup.space.is_empty(),
                        quiet_hours_on: guard.setup.quiet_hours_on,
                        quiet_start_min: guard.setup.quiet_start_min,
                        quiet_end_min: guard.setup.quiet_end_min,
                        paused_until_ms: guard.paused_until_ms,
                    };
                    let local_min = local_minute_of_day(now_ms, guard.setup.tz_offset_min);
                    (
                        (gate, local_min),
                        guard.setup.live_captions,
                        guard.spoken.clone(),
                        guard.shown.clone(),
                        guard.keys.clone(),
                        guard.lane_setup.clone(),
                    )
                };

                let out = vad.step(
                    &block.pcm,
                    EncodedFrame { coded, peak: peak_i32 },
                    &gate.0,
                    now_ms,
                    gate.1,
                );
                let had_ops = !out.ops.is_empty();
                apply_vad_ops(
                    out.ops,
                    &spool_root,
                    &shared,
                    &mut writer,
                    &mut encoder,
                    format,
                    delay,
                    &upload_wake,
                    &on_notice,
                );

                if want_captions && out.captions_gate_open {
                    if live_bridge.is_none() {
                        live_bridge = start_live_bridge(
                            &tree,
                            &dial,
                            &spoken,
                            &shown,
                            &keys,
                            &lane_setup,
                            &frame_reg,
                        );
                    }
                    if let Some(ref bridge) = live_bridge {
                        let _readers = bridge.audio_bus.send(Arc::new(block));
                    }
                } else if let Some(bridge) = live_bridge.take() {
                    stop_live_bridge(bridge, &frame_reg);
                }

                let phase_changed = sync_shared_phase(&shared, &vad, &writer, hearing.is_some());
                if out.release_mic && hearing.is_some() {
                    hearing = None;
                    audio_rx = None;
                    on_level(0, 0);
                }
                if had_ops || phase_changed {
                    let snap = shared
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .snapshot(&spool_root);
                    on_status(snap);
                }
            }
            () = async {
                if timer_active {
                    let _tick = ticker.tick().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => {
                reconcile_gate_and_device(
                    &tree,
                    &shared,
                    &spool_root,
                    &mut vad,
                    &mut hearing,
                    &mut audio_rx,
                    &mut writer,
                    &mut live_bridge,
                    &mut encoder,
                    format,
                    delay,
                    &hear,
                    &frame_reg,
                    &upload_wake,
                    &on_status,
                    &on_level,
                    &on_notice,
                    aligned_now(),
                );
            }
        }
    }

    if let Some(bridge) = live_bridge.take() {
        stop_live_bridge(bridge, &frame_reg);
    }
    drop(hearing);
    if let Some(active) = writer.take() {
        let end_ms = aligned_now();
        let _ = active.seal(end_ms, "shutdown"); // dropped: best-effort seal on shutdown; boot recovery covers power loss
        upload_wake.notify_one();
    }
}

#[allow(clippy::too_many_arguments)]
fn reconcile_gate_and_device(
    tree: &Tree,
    shared: &Arc<Mutex<SharedVenue>>,
    spool_root: &Path,
    vad: &mut Vad<EncodedFrame>,
    hearing: &mut Option<Box<dyn Hearing>>,
    audio_rx: &mut Option<Rx<Block>>,
    writer: &mut Option<ActiveReelWriter>,
    live_bridge: &mut Option<LiveBridge>,
    encoder: &mut Option<Encoder>,
    format: &'static Format,
    delay: u32,
    hear: &Hear,
    frame_reg: &Register<Frame>,
    upload_wake: &Arc<Notify>,
    on_status: &Arc<dyn Fn(VenueStatus) + Send + Sync>,
    on_level: &Arc<dyn Fn(u16, u16) + Send + Sync>,
    on_notice: &Arc<dyn Fn(&'static str) + Send + Sync>,
    now_ms: i64,
) {
    let (gate, local_min, source) = {
        let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.paused_until_ms.is_some_and(|until| now_ms >= until) {
            guard.paused_until_ms = None;
        }
        let gate = VadGate {
            enabled: guard.active && guard.setup.enabled && !guard.setup.space.is_empty(),
            quiet_hours_on: guard.setup.quiet_hours_on,
            quiet_start_min: guard.setup.quiet_start_min,
            quiet_end_min: guard.setup.quiet_end_min,
            paused_until_ms: guard.paused_until_ms,
        };
        let local_min = local_minute_of_day(now_ms, guard.setup.tz_offset_min);
        (gate, local_min, clone_source(&guard.sound_source))
    };

    let out = vad.sync_gate(&gate, now_ms, local_min);
    apply_vad_ops(
        out.ops,
        spool_root,
        shared,
        writer,
        encoder,
        format,
        delay,
        upload_wake,
        on_notice,
    );

    if out.release_mic {
        if hearing.is_some() {
            *hearing = None;
            *audio_rx = None;
            on_level(0, 0);
        }
        if let Some(bridge) = live_bridge.take() {
            stop_live_bridge(bridge, frame_reg);
        }
    } else if hearing.is_none() {
        let (tx, rx) =
            queue::bounded(tree.stats(), "venue.capture", VENUE_AUDIO_QUEUE_BLOCKS, Full::Drop);
        let notice_cb = on_notice.clone();
        let opened = (hear)(
            source,
            format,
            Box::new(move |block| {
                let _ = tx.offer(block); // dropped: overflow counted on `venue.capture` queue stats
            }),
            Box::new(move |notice| match notice {
                Notice::Restarted(c) | Notice::Fatal(c) => notice_cb(c),
                Notice::Ended => {}
            }),
            tree.stats(),
        );
        match opened {
            Ok(dev) => {
                *hearing = Some(dev);
                *audio_rx = Some(rx);
            }
            Err(End::Retry(c) | End::Fatal(c)) => {
                on_notice(c);
            }
            Err(End::Done) => {}
        }
    }

    let _changed = sync_shared_phase(shared, vad, writer, hearing.is_some());
    let snap = shared.lock().unwrap_or_else(PoisonError::into_inner).snapshot(spool_root);
    on_status(snap);
}

#[allow(clippy::too_many_arguments)]
fn apply_vad_ops(
    ops: Vec<VadOp<EncodedFrame>>,
    spool_root: &Path,
    shared: &Arc<Mutex<SharedVenue>>,
    writer: &mut Option<ActiveReelWriter>,
    encoder: &mut Option<Encoder>,
    format: &'static Format,
    delay: u32,
    upload_wake: &Arc<Notify>,
    on_notice: &Arc<dyn Fn(&'static str) + Send + Sync>,
) {
    for op in ops {
        match op {
            VadOp::OpenReel { start_ms, preroll } => {
                if let Some(prev) = writer.take() {
                    let _ = prev.seal(start_ms, "rotate"); // dropped: sealed manifest written before opening next reel
                    upload_wake.notify_one();
                }
                let used = spool_bytes(spool_root);
                if used >= VENUE_SPOOL_MAX_BYTES {
                    warn!("venue.reel", op = "full", why = "spool_cap", parts = 0u32, ms = 0u64);
                    on_notice("city.full");
                    continue;
                }
                let Ok(reel_key) = keys::fresh() else {
                    continue;
                };
                let meta = {
                    let guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    ReelCreateMeta {
                        reel_key,
                        city: guard.setup.city.clone(),
                        city_did: guard.city_did.clone().unwrap_or_default(),
                        space: guard.setup.space.clone(),
                        space_name: guard.setup.space_name.clone(),
                        spoken: guard.spoken.clone(),
                        shown: guard.shown.clone(),
                        terms: guard.terms.clone(),
                    }
                };
                if meta.space.is_empty() {
                    continue;
                }
                *encoder = Encoder::new(format).ok(); // dropped: capture loop skips encode if libopus open fails
                if let Ok(mut active) =
                    ActiveReelWriter::create(spool_root, meta, start_ms, format, delay)
                {
                    info!("venue.reel", op = "open", why = "speech", parts = 0u32, ms = 0u64);
                    let mut checkpointed = false;
                    for frame in &preroll {
                        if let Ok(true) = active.push_frame(frame) {
                            checkpointed = true;
                        }
                    }
                    if checkpointed {
                        upload_wake.notify_one();
                    }
                    *writer = Some(active);
                }
            }
            VadOp::Append(frames) => {
                if let Some(active) = writer.as_mut() {
                    let mut checkpointed = false;
                    for frame in &frames {
                        if let Ok(true) = active.push_frame(frame) {
                            checkpointed = true;
                        }
                    }
                    if checkpointed {
                        upload_wake.notify_one();
                    }
                }
            }
            VadOp::SealReel { end_ms, reason } => {
                if let Some(active) = writer.take() {
                    let _ = active.seal(end_ms, reason.code()); // dropped: seal logs and leaves `.ogg` for recovery if IO fails
                    upload_wake.notify_one();
                }
            }
        }
    }
}

fn sync_shared_phase(
    shared: &Arc<Mutex<SharedVenue>>,
    vad: &Vad<EncodedFrame>,
    writer: &Option<ActiveReelWriter>,
    mic_open: bool,
) -> bool {
    let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
    let next_phase = VenuePhase::from_vad(vad.phase());
    let prev_phase = guard.phase;
    let changed = prev_phase != next_phase;
    if changed {
        info!(
            "venue.phase",
            from = prev_phase.code(),
            to = next_phase.code(),
            mic = mic_open && !vad.phase().releases_mic(),
        );
        guard.phase = next_phase;
    }
    guard.reel_started_ms = vad.reel_start_ms();
    guard.elapsed_ms = vad.reel_elapsed_ms();
    guard.active_reel = writer.as_ref().map(|w| {
        (
            w.manifest.reel_key.clone(),
            w.manifest.space.clone(),
            w.manifest.space_name.clone(),
            w.manifest.start,
            w.manifest.end,
            w.manifest.parts.len() as u32,
        )
    });
    changed
}

fn clear_fatal_errors(spool_root: &Path) {
    let Ok(entries) = fs::read_dir(spool_root) else {
        return;
    };
    for entry in entries.flatten() {
        let dir = entry.path();
        if dir.is_dir()
            && let Ok(mut manifest) = load_manifest(&dir)
            && manifest.fatal_error.is_some()
        {
            manifest.fatal_error = None;
            let _ = save_manifest(&dir, &manifest); // dropped: best-effort retry reset
        }
    }
}

fn stop_live_bridge(bridge: LiveBridge, frame_reg: &Register<Frame>) {
    bridge.mode_tx.send_replace(LaneMode::Stopped);
    bridge.tree.cancel();
    frame_reg.set(Frame::default());
}

fn start_live_bridge(
    parent: &Tree,
    dial: &Dial,
    spoken: &[String],
    shown: &[String],
    keys: &Arc<Chain>,
    lane_setup: &lane::Setup,
    frame_reg: &Register<Frame>,
) -> Option<LiveBridge> {
    let has_key = keys.from(Service::Soniox) != keys::From::Nowhere;
    let streams = lane::captions_for(false, spoken, shown, has_key).ok()?;
    let live_tree = parent.child("venue.live");
    let stats = live_tree.stats();
    let audio_bus = queue::fanout(stats, "venue.audio", VENUE_LIVE_FANOUT_BLOCKS);
    let (events_tx, mut events_rx) =
        queue::bounded(stats, "venue.lane_events", VENUE_LIVE_EVENTS, Full::Wait);
    let (mode_tx, mode_rx) = watch::channel(LaneMode::Recording);
    let (_kick_tx, kick_rx) = watch::channel(0u64);

    for (idx, stream_spec) in streams.iter().cloned().enumerate() {
        let name = LANE_NAMES.get(idx).copied().unwrap_or("lane.0");
        let audio_sub = audio_bus.subscribe();
        let lane_keys = keys.clone();
        let lane_dial = dial.clone();
        let lane_events = events_tx.clone();
        let lane_mode = mode_rx.clone();
        let lane_kick = kick_rx.clone();
        let setup_clone = lane_setup.clone();
        let gauges = lane::Gauges::default();
        let lane_stats = stats.clone();
        live_tree.spawn(name, async move {
            let _end = lane::run(
                idx,
                stream_spec,
                &setup_clone,
                lane_keys,
                lane_dial,
                lane_stats,
                gauges,
                audio_sub,
                lane_mode,
                lane_kick,
                lane_events,
            )
            .await;
        });
    }
    drop(events_tx);

    let composer_shown = shown.to_vec();
    let composer_streams = streams;
    let frame_out = frame_reg.clone();
    let cancel_tok = live_tree.clone();
    live_tree.spawn("venue.frame", async move {
        let mut composer = Composer::new(&composer_shown, composer_streams);
        let mut tick = interval(Duration::from_millis(VENUE_LIVE_FRAME_MS));
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                biased;
                () = cancel_tok.cancelled() => break,
                ev = events_rx.recv() => match ev {
                    Some(event) => composer.take(event),
                    None => break,
                },
                _ = tick.tick(), if composer.dirty() => {
                    if let Some((frame, _)) = composer.frame() {
                        frame_out.set(frame);
                    }
                }
            }
        }
    });

    Some(LiveBridge { tree: live_tree, audio_bus, mode_tx })
}

async fn run_upload_loop(
    tree: Tree,
    http: Client,
    shared: Arc<Mutex<SharedVenue>>,
    spool_root: PathBuf,
    wake: Arc<Notify>,
    clock_offset_ms: Arc<AtomicI64>,
    on_status: Arc<dyn Fn(VenueStatus) + Send + Sync>,
) {
    let mut backoff_ms = VENUE_UPLOAD_RETRY_MS;

    loop {
        if tree.is_cancelled() {
            break;
        }
        let outcome =
            upload_pass(&tree, &http, &shared, &spool_root, &clock_offset_ms, &on_status).await;
        match outcome {
            Ok(true) => {
                backoff_ms = VENUE_UPLOAD_RETRY_MS;
                continue;
            }
            Ok(false) => {
                backoff_ms = VENUE_UPLOAD_RETRY_MS;
                tokio::select! {
                    biased;
                    () = tree.cancelled() => break,
                    () = wake.notified() => {}
                }
            }
            Err(wait_code) => {
                {
                    let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    guard.uploading_key = None;
                    guard.offline = wait_code == "city.unreachable";
                    guard.last_error = Some(wait_code.into());
                }
                let snap =
                    shared.lock().unwrap_or_else(PoisonError::into_inner).snapshot(&spool_root);
                on_status(snap);
                let sleep_ms = backoff_ms;
                backoff_ms = (backoff_ms * 2).min(VENUE_UPLOAD_RETRY_MAX_MS);
                tokio::select! {
                    biased;
                    () = tree.cancelled() => break,
                    () = wake.notified() => {}
                    () = tokio::time::sleep(Duration::from_millis(sleep_ms)) => {}
                }
            }
        }
    }
}

async fn upload_pass(
    tree: &Tree,
    http: &Client,
    shared: &Arc<Mutex<SharedVenue>>,
    spool_root: &Path,
    clock_offset_ms: &Arc<AtomicI64>,
    on_status: &Arc<dyn Fn(VenueStatus) + Send + Sync>,
) -> Result<bool, &'static str> {
    let (me, fallback_city, cached_did, active_key) = {
        let guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
        (
            guard.me.clone(),
            guard.setup.city.clone(),
            guard.city_did.clone(),
            guard.active_reel.as_ref().map(|a| a.0.clone()),
        )
    };
    let Some(me) = me else {
        return Ok(false);
    };

    let mut manifests = list_manifests(spool_root);
    manifests.sort_by_key(|m| m.start);

    for mut manifest in manifests {
        if manifest.fatal_error.is_some() {
            continue;
        }
        let is_active = active_key.as_deref() == Some(manifest.reel_key.as_str());
        let needs_part_upload = !manifest.all_parts_uploaded();
        let needs_seal_delivery =
            !is_active && manifest.state == ReelState::Sealed && !manifest.sealed_delivered;
        if !needs_part_upload && !needs_seal_delivery {
            if !is_active && manifest.state == ReelState::Sealed {
                let reel_dir = spool_root.join(&manifest.reel_key);
                let _ = fs::remove_dir_all(&reel_dir); // dropped: fully uploaded sealed directory removed
                record_synced_reel(shared, &manifest);
                let snap =
                    shared.lock().unwrap_or_else(PoisonError::into_inner).snapshot(spool_root);
                on_status(snap);
                return Ok(true);
            }
            continue;
        }
        if manifest.parts.is_empty() {
            if !is_active && manifest.state == ReelState::Sealed {
                let _ = fs::remove_dir_all(spool_root.join(&manifest.reel_key)); // dropped: empty sealed directory cleaned
                return Ok(true);
            }
            continue;
        }

        let city_addr = if !manifest.city.trim().is_empty() {
            manifest.city.clone()
        } else {
            fallback_city.clone()
        };
        if city_addr.trim().is_empty() {
            continue;
        }

        {
            let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
            guard.uploading_key = Some(manifest.reel_key.clone());
        }
        let snap = shared.lock().unwrap_or_else(PoisonError::into_inner).snapshot(spool_root);
        on_status(snap);

        let started_req = std::time::Instant::now();
        let reel_dir = spool_root.join(&manifest.reel_key);

        let origin = match city::origin(&city_addr) {
            Ok(o) => o,
            Err(code) => {
                mark_manifest_fatal(shared, spool_root, &reel_dir, &mut manifest, code, on_status);
                continue;
            }
        };

        let city_did = if !manifest.city_did.is_empty() {
            manifest.city_did.clone()
        } else if let Some(ref did) = cached_did {
            did.clone()
        } else {
            match city::resolve_city_did(http, &origin).await {
                Ok((did, maybe_off)) => {
                    if let Some(off) = maybe_off {
                        clock_offset_ms.store(off, Ordering::Relaxed);
                    }
                    let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    guard.city_did = Some(did.clone());
                    did
                }
                Err(End::Retry(c)) => {
                    warn!(
                        "venue.upload",
                        code = c,
                        parts = 0u32,
                        bytes = 0u64,
                        ms = started_req.elapsed().as_millis() as u64
                    );
                    return Err(c);
                }
                Err(End::Fatal(c)) => {
                    warn!(
                        "venue.upload",
                        code = c,
                        parts = 0u32,
                        bytes = 0u64,
                        ms = started_req.elapsed().as_millis() as u64
                    );
                    mark_manifest_fatal(shared, spool_root, &reel_dir, &mut manifest, c, on_status);
                    continue;
                }
                Err(End::Done) => return Ok(false),
            }
        };

        if manifest.city_did.is_empty() {
            manifest.city_did = city_did.clone();
        }
        if manifest.city.is_empty() {
            manifest.city = city_addr;
        }

        let parts: Result<Vec<ReelPart>, &'static str> =
            manifest.parts.iter().map(SpoolPartMeta::to_reel_part).collect();
        let parts = match parts {
            Ok(p) => p,
            Err(c) => {
                mark_manifest_fatal(shared, spool_root, &reel_dir, &mut manifest, c, on_status);
                continue;
            }
        };

        let sending_sealed = !is_active && manifest.state == ReelState::Sealed;
        let spec = ReelSpec {
            space: manifest.space.clone(),
            space_name: (!manifest.space_name.is_empty()).then(|| manifest.space_name.clone()),
            start: manifest.start,
            end: manifest.end,
            state: if sending_sealed { ReelState::Sealed } else { ReelState::Recording },
            parts,
            spoken: manifest.spoken.clone(),
            shown: manifest.shown.clone(),
            terms: manifest.terms.clone(),
        };
        let now_aligned =
            (wall_ms() as i64).saturating_add(clock_offset_ms.load(Ordering::Relaxed));
        let at = now_aligned.max(manifest.last_at + 1);
        let held = match city::sign_reel(&me, &city_did, &manifest.reel_key, &spec, at) {
            Ok(h) => h,
            Err(c) => {
                mark_manifest_fatal(shared, spool_root, &reel_dir, &mut manifest, c, on_status);
                continue;
            }
        };

        if let Err(end) = city::deliver_records(http, &origin, &held).await {
            let ms = started_req.elapsed().as_millis() as u64;
            match end {
                End::Retry(c) => {
                    warn!("venue.upload", code = c, parts = 0u32, bytes = 0u64, ms = ms);
                    return Err(c);
                }
                End::Fatal(c) => {
                    warn!("venue.upload", code = c, parts = 0u32, bytes = 0u64, ms = ms);
                    mark_manifest_fatal(shared, spool_root, &reel_dir, &mut manifest, c, on_status);
                    continue;
                }
                End::Done => return Ok(false),
            }
        }

        merge_latest_parts(&reel_dir, &mut manifest);
        manifest.last_at = at;
        let _ = save_manifest(&reel_dir, &manifest); // dropped: best-effort checkpoint of monotonic `last_at`

        let mut uploaded_bytes = 0u64;
        let mut uploaded_parts = 0u32;
        let snapshot_parts = manifest.parts.clone();
        for (idx, part) in snapshot_parts.iter().enumerate() {
            if idx >= 64 || ((manifest.uploaded_mask >> idx) & 1) == 1 {
                continue;
            }
            if idx >= spec.parts.len() {
                break;
            }
            let part_file = reel_dir.join(&part.file_name);
            if part_file.is_file() {
                let cid: Cid = match part.cid.parse() {
                    Ok(c) => c,
                    Err(_) => {
                        mark_manifest_fatal(
                            shared,
                            spool_root,
                            &reel_dir,
                            &mut manifest,
                            "city.bad",
                            on_status,
                        );
                        break;
                    }
                };
                match stream_blob_put(tree, http, &origin, &cid, &part_file, part.size).await {
                    Ok(()) => {
                        let _ = fs::remove_file(&part_file); // dropped: immediate cleanup once city stores `.ogg`
                        uploaded_bytes = uploaded_bytes.saturating_add(part.size);
                        uploaded_parts += 1;
                    }
                    Err(End::Retry(c)) => {
                        let ms = started_req.elapsed().as_millis() as u64;
                        warn!(
                            "venue.upload",
                            code = c,
                            parts = uploaded_parts,
                            bytes = uploaded_bytes,
                            ms = ms
                        );
                        return Err(c);
                    }
                    Err(End::Fatal(c)) => {
                        let ms = started_req.elapsed().as_millis() as u64;
                        warn!(
                            "venue.upload",
                            code = c,
                            parts = uploaded_parts,
                            bytes = uploaded_bytes,
                            ms = ms
                        );
                        mark_manifest_fatal(
                            shared,
                            spool_root,
                            &reel_dir,
                            &mut manifest,
                            c,
                            on_status,
                        );
                        break;
                    }
                    Err(End::Done) => return Ok(false),
                }
            }
            merge_latest_parts(&reel_dir, &mut manifest);
            manifest.uploaded_mask |= 1u64 << idx;
            let _ = save_manifest(&reel_dir, &manifest); // dropped: persisted bitmask avoids re-uploading deleted segment
        }

        if manifest.fatal_error.is_some() {
            continue;
        }

        merge_latest_parts(&reel_dir, &mut manifest);
        if sending_sealed
            && manifest.parts.len() == spec.parts.len()
            && manifest.all_parts_uploaded()
        {
            manifest.sealed_delivered = true;
            let _ = fs::remove_dir_all(&reel_dir); // dropped: sealed and completely uploaded reel removed from disk
            record_synced_reel(shared, &manifest);
        } else {
            let _ = save_manifest(&reel_dir, &manifest); // dropped: updated upload bitmask saved for next pass
            let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
            guard.uploading_key = None;
            guard.offline = false;
            guard.last_error = None;
        }

        let ms = started_req.elapsed().as_millis() as u64;
        info!("venue.upload", code = "ok", parts = uploaded_parts, bytes = uploaded_bytes, ms = ms,);
        let snap = shared.lock().unwrap_or_else(PoisonError::into_inner).snapshot(spool_root);
        on_status(snap);
        return Ok(true);
    }

    {
        let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
        guard.uploading_key = None;
    }
    Ok(false)
}

fn merge_latest_parts(reel_dir: &Path, manifest: &mut ReelManifest) {
    if let Ok(disk) = load_manifest(reel_dir) {
        if disk.parts.len() > manifest.parts.len() {
            manifest.parts = disk.parts;
        }
        manifest.end = manifest.end.max(disk.end);
        if disk.state == ReelState::Sealed {
            manifest.state = ReelState::Sealed;
        }
    }
}

fn mark_manifest_fatal(
    shared: &Arc<Mutex<SharedVenue>>,
    spool_root: &Path,
    reel_dir: &Path,
    manifest: &mut ReelManifest,
    code: &'static str,
    on_status: &Arc<dyn Fn(VenueStatus) + Send + Sync>,
) {
    merge_latest_parts(reel_dir, manifest);
    manifest.fatal_error = Some(code.into());
    let _ = save_manifest(reel_dir, manifest); // dropped: fatal status persisted on manifest
    {
        let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
        guard.uploading_key = None;
        guard.offline = false;
        guard.last_error = Some(code.into());
    }
    let snap = shared.lock().unwrap_or_else(PoisonError::into_inner).snapshot(spool_root);
    on_status(snap);
}

fn record_synced_reel(shared: &Arc<Mutex<SharedVenue>>, manifest: &ReelManifest) {
    let mut guard = shared.lock().unwrap_or_else(PoisonError::into_inner);
    guard.uploading_key = None;
    guard.offline = false;
    guard.last_error = None;
    guard.synced_reels = guard.synced_reels.saturating_add(1);
    let total = manifest.parts.len() as u32;
    if guard.recent_synced.len() >= VENUE_RECENT_TRANSFERS_ROWS {
        guard.recent_synced.pop_front();
    }
    guard.recent_synced.push_back(VenueTransfer {
        reel_key: manifest.reel_key.clone(),
        space: manifest.space.clone(),
        space_name: manifest.space_name.clone(),
        start: manifest.start,
        end: manifest.end,
        parts_done: total,
        parts_total: total,
        bytes_queued: 0,
        state: VenueTransferState::Synced,
        error: None,
    });
}

async fn stream_blob_put(
    tree: &Tree,
    http: &Client,
    origin: &str,
    cid: &Cid,
    path: &Path,
    expected_size: u64,
) -> Result<(), End> {
    let url = zu::blob::upload(origin, cid).map_err(|_| End::Fatal("id.sign"))?;
    let actual_size = fs::metadata(path).map(|m| m.len()).unwrap_or(expected_size);
    let file_path = path.to_path_buf();
    let (tx, mut rx) = queue::bounded::<io::Result<Vec<u8>>>(
        tree.stats(),
        "venue.blob",
        VENUE_BLOB_QUEUE_CHUNKS,
        Full::Wait,
    );
    let blocking_tree = tree.clone();
    tree.spawn("venue.blob", async move {
        let tx_block = tx.clone();
        let outcome = blocking_tree
            .blocking("venue.blob", move || {
                let mut file = match File::open(&file_path) {
                    Ok(f) => f,
                    Err(e) => {
                        let _ = tx_block.send_blocking(Err(e)); // dropped: receiver already closed on abort
                        return;
                    }
                };
                let mut buf = vec![0u8; VENUE_STREAM_CHUNK_BYTES];
                loop {
                    match file.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => {
                            if tx_block.send_blocking(Ok(buf[..n].to_vec())).is_err() {
                                break;
                            }
                        }
                        Err(e) => {
                            let _ = tx_block.send_blocking(Err(e)); // dropped: receiver already closed on abort
                            break;
                        }
                    }
                }
            })
            .await;
        if outcome.is_err() {
            let _ = tx.send(Err(io::Error::other("venue blob stream broke"))).await; // dropped: receiver already closed on abort
        }
    });

    let body = Body::wrap_stream(stream::poll_fn(move |cx| rx.poll_recv(cx)));
    let put = http
        .put(url)
        .header(CONTENT_TYPE, "application/octet-stream")
        .header(CONTENT_LENGTH, actual_size)
        .body(body);
    let reply = put.send().await.map_err(|_| End::Retry("city.unreachable"))?;
    city::check_status(reply).map(|_| ())
}
