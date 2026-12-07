//! A recording's audio written out for other software, as the tape keeps it: the Opus tiers as
//! Ogg Opus, the master tier as FLAC, both without encoding again; a recording on the first tape
//! as the 16 kHz WAV it is. Audio is read only through `tape::Pass::Export`.

use crate::ai::write::wav_header;
use crate::capture::codec::{self, Codec, Format, OPUS_PACKETS_PER_BLOCK};
use crate::capture::tape::{self, Pass};
use ogg::writing::{PacketWriteEndInfo, PacketWriter};
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

/// Ogg Opus counts time at 48 kHz whatever the input rate was (RFC 7845 §4).
const OGG_OPUS_RATE_HZ: u32 = 48_000;
/// Opus packets on one Ogg page: a second of audio, so a player can seek to the second.
const PACKETS_PER_PAGE: u64 = 50;
/// Ogg granules (48 kHz samples) in one Opus packet of 20 ms.
pub const PACKET_GRANULES: u64 = 960;
/// The logical stream's serial number; a file holds one stream.
const SERIAL: u32 = 1;
/// What the file says made it.
const VENDOR: &[u8] = b"ZuTalk";

/// The file name ending for a recording's audio, by the tape it is on.
pub fn extension(dir: &Path) -> io::Result<&'static str> {
    if !tape::kept(dir) {
        return Err(io::Error::new(io::ErrorKind::NotFound, "export.no_audio"));
    }
    Ok(match tape::coded::describe(dir)? {
        Some((format, _)) if format.codec == Codec::Flac => "flac",
        Some(_) => "opus",
        None => "wav",
    })
}

/// Writes the recording's audio to `to`, adding the right extension when it has none, through a
/// partial file renamed into place only when whole. Returns where it went.
pub fn export(dir: &Path, key: &[u8; 32], to: &Path) -> io::Result<PathBuf> {
    let mut to = to.to_path_buf();
    if to.extension().is_none() {
        to.set_extension(extension(dir)?);
    }
    let mut part = to.clone().into_os_string();
    part.push(".part");
    let part = PathBuf::from(part);
    let written = File::create(&part).and_then(|file| {
        let mut out = BufWriter::new(file);
        write(dir, key, &mut out)?;
        out.into_inner().map_err(|e| e.into_error())?.sync_all()
    });
    match written {
        Ok(()) => fs::rename(&part, &to).map(|()| to),
        Err(e) => {
            let _ = fs::remove_file(&part); // dropped: the export already failed with its own error
            Err(e)
        }
    }
}

/// The recording's audio as one file in the format `extension` names, to `out`.
pub fn write(dir: &Path, key: &[u8; 32], out: &mut impl Write) -> io::Result<()> {
    match tape::coded::describe(dir)? {
        Some((format, delay)) if format.codec == Codec::Opus => {
            ogg_opus(dir, key, format, delay, out)
        }
        Some((format, _)) => flac(dir, key, format, out),
        None => wav(dir, key, out),
    }
}

fn wav(dir: &Path, key: &[u8; 32], out: &mut impl Write) -> io::Result<()> {
    let samples = tape::length_ms(dir)? / tape::BLOCK_MS * crate::capture::clock::BLOCK as u32;
    out.write_all(&wav_header(samples))?;
    let mut failed = None;
    tape::read(dir, key, &Pass::Export, |block| {
        let bytes: Vec<u8> = block.pcm.iter().flat_map(|s| s.to_le_bytes()).collect();
        if failed.is_none()
            && let Err(e) = out.write_all(&bytes)
        {
            failed = Some(e);
        }
    })?;
    failed.map_or(Ok(()), Err)
}

/// The bytes before a FLAC file's frames: the marker and a STREAMINFO block for `frames` sample
/// frames in `format`.
pub fn flac_head(format: &Format, frames: u64) -> Vec<u8> {
    let mut head = b"fLaC".to_vec();
    head.extend_from_slice(&[0x80, 0, 0, 34]);
    head.extend_from_slice(&codec::streaminfo(format, frames));
    head
}

fn flac(
    dir: &Path,
    key: &[u8; 32],
    format: &'static Format,
    out: &mut impl Write,
) -> io::Result<()> {
    let blocks = u64::from(tape::length_ms(dir)? / tape::BLOCK_MS);
    out.write_all(&flac_head(format, blocks * format.block_frames() as u64))?;
    let mut failed = None;
    tape::read_coded(dir, key, &Pass::Export, |coded| {
        if failed.is_none()
            && let Err(e) = out.write_all(coded.bytes)
        {
            failed = Some(e);
        }
    })?;
    failed.map_or(Ok(()), Err)
}

/// Opus packets as an Ogg Opus stream (RFC 7845): a head saying the tier's rate and channels and
/// how many leading samples to skip, then the packets, a second to a page.
pub struct OggOpus<W: Write> {
    ogg: PacketWriter<'static, W>,
    held: Option<Vec<u8>>,
    written: u64,
}

impl<W: Write> OggOpus<W> {
    /// `skip` is in samples at the tier's rate.
    pub fn new(out: W, format: &Format, skip: u32) -> io::Result<Self> {
        let mut ogg = PacketWriter::new(out);
        ogg.write_packet(opus_head(format, skip), SERIAL, PacketWriteEndInfo::EndPage, 0)?;
        ogg.write_packet(opus_tags(), SERIAL, PacketWriteEndInfo::EndPage, 0)?;
        Ok(Self { ogg, held: None, written: 0 })
    }

    pub fn push(&mut self, packet: &[u8]) -> io::Result<()> {
        match self.held.replace(packet.to_vec()) {
            Some(previous) => self.put(previous, false),
            None => Ok(()),
        }
    }

    /// Ends the stream on the last packet, and gives the writer back.
    pub fn finish(mut self) -> io::Result<W> {
        if let Some(last) = self.held.take() {
            self.put(last, true)?;
        }
        Ok(self.ogg.into_inner())
    }

    fn put(&mut self, packet: Vec<u8>, last: bool) -> io::Result<()> {
        self.written += 1;
        let end = if last {
            PacketWriteEndInfo::EndStream
        } else if self.written.is_multiple_of(PACKETS_PER_PAGE) {
            PacketWriteEndInfo::EndPage
        } else {
            PacketWriteEndInfo::NormalPacket
        };
        self.ogg.write_packet(packet, SERIAL, end, self.written * PACKET_GRANULES)
    }
}

/// An Opus block's packets, each after its length (u16, big endian).
pub fn opus_packets(block: &[u8]) -> io::Result<Vec<&[u8]>> {
    let (mut rest, mut packets) = (block, Vec::with_capacity(OPUS_PACKETS_PER_BLOCK));
    while let Some((size, after)) = rest.split_first_chunk::<2>() {
        let size = usize::from(u16::from_be_bytes(*size));
        if after.len() < size {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "block does not open"));
        }
        let (packet, after) = after.split_at(size);
        packets.push(packet);
        rest = after;
    }
    Ok(packets)
}

fn opus_head(format: &Format, skip: u32) -> Vec<u8> {
    let pre_skip = u64::from(skip) * u64::from(OGG_OPUS_RATE_HZ) / u64::from(format.rate_hz);
    let mut head = b"OpusHead".to_vec();
    head.extend_from_slice(&[1, format.channels]);
    head.extend_from_slice(&(pre_skip.min(u64::from(u16::MAX)) as u16).to_le_bytes());
    head.extend_from_slice(&format.rate_hz.to_le_bytes());
    head.extend_from_slice(&0i16.to_le_bytes());
    head.push(0);
    head
}

fn opus_tags() -> Vec<u8> {
    let mut tags = b"OpusTags".to_vec();
    tags.extend_from_slice(&(VENDOR.len() as u32).to_le_bytes());
    tags.extend_from_slice(VENDOR);
    tags.extend_from_slice(&0u32.to_le_bytes());
    tags
}

fn ogg_opus(
    dir: &Path,
    key: &[u8; 32],
    format: &'static Format,
    delay: u32,
    out: &mut impl Write,
) -> io::Result<()> {
    let mut stream = OggOpus::new(out, format, delay)?;
    let mut failed = None;
    tape::read_coded(dir, key, &Pass::Export, |coded| {
        if failed.is_some() {
            return;
        }
        let pushed = opus_packets(coded.bytes)
            .and_then(|packets| packets.into_iter().try_for_each(|packet| stream.push(packet)));
        if let Err(e) = pushed {
            failed = Some(e);
        }
    })?;
    if let Some(e) = failed {
        return Err(e);
    }
    stream.finish().map(|_| ())
}
