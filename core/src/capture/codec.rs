//! How each recording tier keeps its sound: one row of `FORMATS` per tier. A block of samples
//! goes in, the bytes for that block come out, and back. Files are `tape`'s; nothing here does IO.

use crate::capture::clock::Wide;
use flacenc::bitsink::MemSink;
use flacenc::component::{BitRepr, StreamInfo};
use flacenc::config;
use flacenc::error::{Verified, Verify};
use flacenc::source::{Fill, FrameBuf};
use ogg::writing::{PacketWriteEndInfo, PacketWriter};
use opus::{Application, Bitrate, Channels, Signal};
use std::io::{self, Write};
use symphonia::core::codecs::audio::well_known::CODEC_ID_FLAC;
use symphonia::core::codecs::audio::{AudioCodecParameters, AudioDecoder, AudioDecoderOptions};
use symphonia::core::packet::Packet;
use symphonia::core::units::{Duration, Timestamp};

/// The live path's rate: what a tier at this rate and mono needs nothing wider than.
pub const NARROW_RATE_HZ: u32 = 16_000;
/// Blocks in a second: a block is 100 ms on the capture clock.
pub const BLOCKS_PER_SECOND: u32 = 10;
/// Opus packets in a block: Opus frames are 20 ms, so a 100 ms block is five of them.
pub const OPUS_PACKETS_PER_BLOCK: usize = 5;
/// The largest Opus packet libopus writes for one frame (RFC 6716 §3.4: 1275 bytes per frame).
const OPUS_PACKET_MAX_BYTES: usize = 1_275;
/// The tier a recording uses when nothing was chosen.
pub const DEFAULT_TIER: &str = "meeting";

/// The encoders a tier can use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Opus,
    Flac,
}

/// One tier: how its sound is encoded, at what rate, in how many channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    /// The tier as the settings name it.
    pub id: &'static str,
    /// The tier as a tape header names it.
    pub code: u8,
    pub codec: Codec,
    pub rate_hz: u32,
    pub channels: u8,
    /// Bits a decoded sample keeps: 16 for Opus, the FLAC sample depth for FLAC.
    pub bits: u8,
    /// Opus only: the target bitrate. FLAC is as large as the sound needs.
    pub bitrate_bps: i32,
    /// Opus only: tuned for speech rather than for everything.
    pub voice: bool,
    /// Filed to a city as the tape keeps it; otherwise as the live path's 16 kHz WAV
    /// (`docs/录音音质.md` §8).
    pub files_as_kept: bool,
}

/// The three tiers the owner chose on 2026-12-05 (`docs/录音音质.md` §1): adding a tier is
/// adding a row.
pub static FORMATS: &[Format] = &[
    Format {
        id: "meeting",
        code: 1,
        codec: Codec::Opus,
        rate_hz: 16_000,
        channels: 1,
        bits: 16,
        bitrate_bps: 32_000,
        voice: true,
        files_as_kept: false,
    },
    Format {
        id: "podcast",
        code: 2,
        codec: Codec::Opus,
        rate_hz: 48_000,
        channels: 1,
        bits: 16,
        bitrate_bps: 64_000,
        voice: false,
        files_as_kept: true,
    },
    Format {
        id: "master",
        code: 3,
        codec: Codec::Flac,
        rate_hz: 48_000,
        channels: 2,
        bits: 24,
        bitrate_bps: 0,
        voice: false,
        files_as_kept: true,
    },
];

/// The tier the settings call `id`.
pub fn named(id: &str) -> Option<&'static Format> {
    FORMATS.iter().find(|format| format.id == id)
}

/// The tier a tape header calls `code`.
pub fn coded(code: u8) -> Option<&'static Format> {
    FORMATS.iter().find(|format| format.code == code)
}

impl Format {
    /// Sample frames (one sample per channel) in a 100 ms block.
    pub fn block_frames(&self) -> usize {
        (self.rate_hz / BLOCKS_PER_SECOND) as usize
    }

    /// Interleaved samples in a 100 ms block.
    pub fn block_samples(&self) -> usize {
        self.block_frames() * usize::from(self.channels)
    }

    /// Whether the tape needs more than the 16 kHz mono the live path hears.
    pub fn wide(&self) -> bool {
        self.rate_hz != NARROW_RATE_HZ || self.channels != 1
    }

    /// The media type of a file in this tier's codec.
    pub fn mime(&self) -> &'static str {
        match self.codec {
            Codec::Opus => "audio/ogg",
            Codec::Flac => "audio/flac",
        }
    }

    fn opus_channels(&self) -> Channels {
        if self.channels == 2 { Channels::Stereo } else { Channels::Mono }
    }

    fn full_scale(&self) -> f32 {
        (1u32 << (self.bits - 1)) as f32
    }
}

/// A block's samples, interleaved and in -1..1, to the bytes the tape keeps for it.
pub struct Encoder {
    format: &'static Format,
    coder: Coder,
}

enum Coder {
    Opus { encoder: opus::Encoder, packet: Vec<u8> },
    Flac { config: Verified<config::Encoder>, info: StreamInfo, frame: FrameBuf, ints: Vec<i32> },
}

impl Encoder {
    pub fn new(format: &'static Format) -> Result<Self, &'static str> {
        let coder = match format.codec {
            Codec::Opus => {
                let application = if format.voice { Application::Voip } else { Application::Audio };
                let mut encoder =
                    opus::Encoder::new(format.rate_hz, format.opus_channels(), application)
                        .map_err(|_| "codec.open")?;
                encoder.set_bitrate(Bitrate::Bits(format.bitrate_bps)).map_err(|_| "codec.open")?;
                let signal = if format.voice { Signal::Voice } else { Signal::Music };
                encoder.set_signal(signal).map_err(|_| "codec.open")?;
                Coder::Opus { encoder, packet: vec![0; OPUS_PACKET_MAX_BYTES] }
            }
            Codec::Flac => {
                let config =
                    config::Encoder::default().into_verified().map_err(|_| "codec.open")?;
                let (rate, channels) = (format.rate_hz as usize, usize::from(format.channels));
                let info = StreamInfo::new(rate, channels, usize::from(format.bits))
                    .map_err(|_| "codec.open")?;
                let frame = FrameBuf::with_size(channels, format.block_frames())
                    .map_err(|_| "codec.open")?;
                Coder::Flac { config, info, frame, ints: Vec::new() }
            }
        };
        Ok(Self { format, coder })
    }

    /// Samples at the start of what a decoder gives back that came before the first sample in:
    /// Opus looks ahead; FLAC does not.
    pub fn delay(&mut self) -> Result<u32, &'static str> {
        match &mut self.coder {
            Coder::Opus { encoder, .. } => {
                let ahead = encoder.get_lookahead().map_err(|_| "codec.open")?;
                u32::try_from(ahead).map_err(|_| "codec.open")
            }
            Coder::Flac { .. } => Ok(0),
        }
    }

    /// One block: `samples` holds `block_samples()` interleaved values, `index` is the block's
    /// position since the recording began. Opus writes each packet after its length (u16, big
    /// endian); FLAC writes one frame numbered `index`.
    pub fn block(&mut self, index: u32, samples: &[f32]) -> Result<Vec<u8>, &'static str> {
        if samples.len() != self.format.block_samples() {
            return Err("codec.block");
        }
        match &mut self.coder {
            Coder::Opus { encoder, packet } => {
                let per_packet = samples.len() / OPUS_PACKETS_PER_BLOCK;
                let mut out = Vec::new();
                for frame in samples.chunks_exact(per_packet) {
                    let size = encoder.encode_float(frame, packet).map_err(|_| "codec.encode")?;
                    out.extend_from_slice(&(size as u16).to_be_bytes());
                    out.extend_from_slice(&packet[..size]);
                }
                Ok(out)
            }
            Coder::Flac { config, info, frame, ints } => {
                let scale = self.format.full_scale();
                let top = scale - 1.0;
                ints.clear();
                ints.extend(samples.iter().map(|s| (s * scale).round().clamp(-scale, top) as i32));
                frame.fill_interleaved(ints).map_err(|_| "codec.encode")?;
                let coded = flacenc::encode_fixed_size_frame(config, frame, index as usize, info)
                    .map_err(|_| "codec.encode")?;
                let mut sink = MemSink::<u8>::new();
                coded.write(&mut sink).map_err(|_| "codec.encode")?;
                Ok(sink.into_inner())
            }
        }
    }
}

/// The bytes the tape keeps for a block, back to its samples, interleaved and in -1..1.
pub struct Decoder {
    format: &'static Format,
    coder: Uncoder,
}

enum Uncoder {
    Opus(opus::Decoder),
    Flac(Box<dyn AudioDecoder>),
}

impl Decoder {
    pub fn new(format: &'static Format) -> Result<Self, &'static str> {
        let coder = match format.codec {
            Codec::Opus => Uncoder::Opus(
                opus::Decoder::new(format.rate_hz, format.opus_channels())
                    .map_err(|_| "codec.open")?,
            ),
            Codec::Flac => {
                let mut params = AudioCodecParameters::new();
                params.for_codec(CODEC_ID_FLAC).with_extra_data(Box::new(streaminfo(format, 0)));
                let decoder = symphonia::default::get_codecs()
                    .make_audio_decoder(&params, &AudioDecoderOptions::default())
                    .map_err(|_| "codec.open")?;
                Uncoder::Flac(decoder)
            }
        };
        Ok(Self { format, coder })
    }

    /// Appends the block's samples to `out`: exactly `block_samples()` of them, unless the
    /// bytes are not a block of this format.
    pub fn block(&mut self, bytes: &[u8], out: &mut Vec<f32>) -> Result<(), &'static str> {
        let want = self.format.block_samples();
        let from = out.len();
        match &mut self.coder {
            Uncoder::Opus(decoder) => {
                let per_packet = want / OPUS_PACKETS_PER_BLOCK;
                let mut rest = bytes;
                for _ in 0..OPUS_PACKETS_PER_BLOCK {
                    let (packet, after) = split_sized(rest).ok_or("codec.decode")?;
                    let at = out.len();
                    out.resize(at + per_packet, 0.0);
                    let frames = decoder
                        .decode_float(packet, &mut out[at..], false)
                        .map_err(|_| "codec.decode")?;
                    out.truncate(at + frames * usize::from(self.format.channels));
                    rest = after;
                }
                if !rest.is_empty() {
                    return Err("codec.decode");
                }
            }
            Uncoder::Flac(decoder) => {
                let frames = self.format.block_frames() as u64;
                let packet = Packet::new(0, Timestamp::new(0), Duration::new(frames), bytes);
                let audio = decoder.decode(&packet).map_err(|_| "codec.decode")?;
                let mut samples: Vec<f32> = Vec::new();
                audio.copy_to_vec_interleaved(&mut samples);
                out.extend(samples);
            }
        }
        if out.len() - from != want {
            out.truncate(from);
            return Err("codec.decode");
        }
        Ok(())
    }
}

/// A length (u16, big endian) and that many bytes, and what follows them.
fn split_sized(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let (size, rest) = bytes.split_first_chunk::<2>()?;
    let size = usize::from(u16::from_be_bytes(*size));
    (rest.len() >= size).then(|| rest.split_at(size))
}

/// The 34 bytes of a FLAC STREAMINFO block for this format and `frames` sample frames (0:
/// unknown). Frame sizes are left unknown and there is no MD5.
pub fn streaminfo(format: &Format, frames: u64) -> [u8; 34] {
    let block = format.block_frames() as u64;
    let fields = [
        (block, 16),
        (block, 16),
        (0, 24),
        (0, 24),
        (u64::from(format.rate_hz), 20),
        (u64::from(format.channels - 1), 3),
        (u64::from(format.bits - 1), 5),
        (frames, 36),
    ];
    let mut out = [0u8; 34];
    let mut at = 0usize;
    for (value, width) in fields {
        for bit in (0..width).rev() {
            if value >> bit & 1 == 1 {
                out[at / 8] |= 0x80 >> (at % 8);
            }
            at += 1;
        }
    }
    out
}

/// Where sources that are added together bend instead of clipping, as a share of full scale:
/// the live mix's knee (`audio::mix`, 24 000 of 32 767).
const KNEE: f32 = 0.732;

/// What the tape encodes for a block in this format: the live path's 16 kHz mono as it is; the
/// wide sources added into one channel; or set side by side, the microphone left and the
/// computer's sound right, one source filling both.
pub fn fit(format: &Format, pcm: &[i16], wide: Option<&Wide>) -> Result<Vec<f32>, &'static str> {
    if !format.wide() {
        return Ok(pcm.iter().map(|&s| f32::from(s) / 32_768.0).collect());
    }
    let wide = wide.ok_or("tape.narrow")?;
    let sources = usize::from(wide.sources.max(1));
    if wide.rate_hz != format.rate_hz || wide.samples.len() != format.block_frames() * sources {
        return Err("tape.narrow");
    }
    let frames = wide.samples.chunks_exact(sources);
    Ok(match (format.channels, sources) {
        (1, _) => frames.map(|frame| bend(frame.iter().sum())).collect(),
        (2, 1) => frames.flat_map(|frame| [frame[0], frame[0]]).collect(),
        (2, _) => frames.flat_map(|frame| [frame[0], frame[1]]).collect(),
        _ => return Err("tape.narrow"),
    })
}

fn bend(sum: f32) -> f32 {
    let size = sum.abs();
    if size <= KNEE {
        sum
    } else {
        (KNEE + (1.0 - KNEE) * ((size - KNEE) / (1.0 - KNEE)).tanh()).copysign(sum)
    }
}

/// A FLAC frame numbered `number` instead: the coded number and both checksums written again,
/// the samples untouched (FLAC format §9.1). `None` when `frame` is not a whole FLAC frame.
pub fn renumber_flac_frame(frame: &[u8], number: u32) -> Option<Vec<u8>> {
    if frame.len() < 8 || frame[0] != 0xFF || frame[1] & 0xFE != 0xF8 {
        return None;
    }
    let lead = frame[4].leading_ones() as usize;
    let coded_len = match lead {
        0 => 1,
        2..=6 => lead,
        _ => return None,
    };
    let block_extra = match frame[2] >> 4 {
        6 => 1,
        7 => 2,
        _ => 0,
    };
    let rate_extra = match frame[2] & 0x0F {
        12 => 1,
        13 | 14 => 2,
        _ => 0,
    };
    let extra_at = 4 + coded_len;
    let crc8_at = extra_at + block_extra + rate_extra;
    if frame.len() < crc8_at + 3 {
        return None;
    }
    let mut out = frame[..4].to_vec();
    out.extend(utf8_number(number));
    out.extend_from_slice(&frame[extra_at..crc8_at]);
    out.push(crc8(&out));
    out.extend_from_slice(&frame[crc8_at + 1..frame.len() - 2]);
    out.extend_from_slice(&crc16(&out).to_be_bytes());
    Some(out)
}

fn utf8_number(n: u32) -> Vec<u8> {
    if n < 0x80 {
        return vec![n as u8];
    }
    let bytes = match n {
        0..0x800 => 2,
        0x800..0x1_0000 => 3,
        0x1_0000..0x20_0000 => 4,
        0x20_0000..0x400_0000 => 5,
        _ => 6,
    };
    let mut out = vec![0u8; bytes];
    let mut rest = n;
    for byte in out[1..].iter_mut().rev() {
        *byte = 0x80 | (rest & 0x3F) as u8;
        rest >>= 6;
    }
    out[0] = (0xFF00u16 >> bytes) as u8 | rest as u8;
    out
}

fn crc8(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0u8, |crc, &byte| {
        (0..8).fold(crc ^ byte, |c, _| if c & 0x80 != 0 { (c << 1) ^ 0x07 } else { c << 1 })
    })
}

fn crc16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0u16, |crc, &byte| {
        (0..8).fold(crc ^ (u16::from(byte) << 8), |c, _| {
            if c & 0x8000 != 0 { (c << 1) ^ 0x8005 } else { c << 1 }
        })
    })
}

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

/// Streaming 16 kHz mono 32 kbps Ogg Opus encoder for uncompressed or non-Opus tape tiers.
pub struct OggOpusPcmEncoder<W: Write> {
    encoder: opus::Encoder,
    stream: OggOpus<W>,
    scratch: Vec<u8>,
}

impl<W: Write> OggOpusPcmEncoder<W> {
    pub fn new(out: W) -> io::Result<Self> {
        let format = &FORMATS[0];
        let mut encoder = opus::Encoder::new(NARROW_RATE_HZ, Channels::Mono, Application::Voip)
            .map_err(|e| io::Error::other(e.to_string()))?;
        encoder
            .set_bitrate(Bitrate::Bits(format.bitrate_bps))
            .map_err(|e| io::Error::other(e.to_string()))?;
        encoder.set_signal(Signal::Voice).map_err(|e| io::Error::other(e.to_string()))?;
        let skip =
            encoder.get_lookahead().map_err(|e| io::Error::other(e.to_string()))?.max(0) as u32;
        let stream = OggOpus::new(out, format, skip)?;
        Ok(Self { encoder, stream, scratch: vec![0u8; OPUS_PACKET_MAX_BYTES] })
    }

    pub fn push_block(&mut self, pcm: &[i16]) -> io::Result<()> {
        let frame_samples = (NARROW_RATE_HZ / BLOCKS_PER_SECOND) as usize / OPUS_PACKETS_PER_BLOCK;
        for frame in pcm.chunks_exact(frame_samples) {
            let n = self
                .encoder
                .encode(frame, &mut self.scratch)
                .map_err(|e| io::Error::other(e.to_string()))?;
            self.stream.push(&self.scratch[..n])?;
        }
        Ok(())
    }

    pub fn finish(self) -> io::Result<W> {
        self.stream.finish()
    }
}
