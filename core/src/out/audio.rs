//! A recording's audio written out for other software, as the tape keeps it: the Opus tiers as
//! Ogg Opus, the master tier as FLAC, both without encoding again; a recording on the first tape
//! as the 16 kHz WAV it is. Audio is read only through `tape::Pass::Export`.

use crate::ai::write::wav_header;
use crate::capture::codec::{self, Codec, Format};
pub use crate::capture::codec::{OggOpus, PACKET_GRANULES, opus_packets};
use crate::capture::tape::{self, Pass};
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};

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
