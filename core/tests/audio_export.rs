//! A recording's audio written out as the tape keeps it, and opened again by a demuxer that did
//! not write it: FLAC for the master tier, Ogg Opus for the others, WAV for the first tape.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatReader, TrackType};
use symphonia::core::io::MediaSourceStream;
use zutalk_core::capture::clock::{BLOCK, Block, Wide};
use zutalk_core::capture::codec::{Format, named};
use zutalk_core::capture::tape::{Writer, reels};
use zutalk_core::out::audio;

const KEY: [u8; 32] = [4; 32];
const WIDE_FRAMES: usize = 4_800;

fn wide(n: u32, sources: u8, onset: u32) -> Block {
    let samples = (0..WIDE_FRAMES)
        .flat_map(|i| {
            let k = (n as usize * WIDE_FRAMES + i) as f32;
            let on = if n >= onset { 1.0 } else { 0.0 };
            let left = on * 0.4 * (k * 0.011 + (k * 0.0003).sin()).sin();
            let right = on * 0.2 * (k * 0.017).cos();
            [left, right].into_iter().take(usize::from(sources))
        })
        .map(|s| (s * 8_388_608.0).round() / 8_388_608.0)
        .collect();
    let wide = Wide { rate_hz: 48_000, sources, samples };
    Block { t_ms: n * 100, pcm: vec![0; BLOCK], wide: Some(Arc::new(wide)) }
}

fn narrow(n: u32, onset: u32) -> Block {
    let pcm = (0..BLOCK)
        .map(|i| {
            let k = (n as usize * BLOCK + i) as f32;
            if n >= onset { ((k * 0.09 + (k * 0.001).sin()).sin() * 9_000.0) as i16 } else { 0 }
        })
        .collect();
    Block { t_ms: n * 100, pcm, wide: None }
}

fn tape(dir: &Path, format: &'static Format, blocks: impl Iterator<Item = Block>) {
    let mut reel = (reels())(dir, &KEY, format).unwrap();
    for block in blocks {
        reel.append(&block).unwrap();
    }
    reel.sync().unwrap();
}

fn open(path: &Path) -> Box<dyn FormatReader> {
    let stream =
        MediaSourceStream::new(Box::new(fs::File::open(path).unwrap()), Default::default());
    let mut hint = Hint::new();
    hint.with_extension(path.extension().unwrap().to_str().unwrap());
    symphonia::default::get_probe()
        .probe(&hint, stream, Default::default(), Default::default())
        .unwrap()
}

/// Every sample of the file, interleaved, as a player would decode it.
fn decoded(path: &Path) -> (u32, usize, Vec<f32>) {
    let mut reader = open(path);
    let track = reader.default_track(TrackType::Audio).unwrap();
    let (id, params) = (track.id, track.codec_params.as_ref().unwrap().audio().unwrap().clone());
    let mut decoder =
        symphonia::default::get_codecs().make_audio_decoder(&params, &Default::default()).unwrap();
    let (mut all, mut buffer, mut shape) = (Vec::new(), Vec::new(), (0, 0));
    while let Some(packet) = reader.next_packet().unwrap() {
        if packet.track_id != id {
            continue;
        }
        let audio = decoder.decode(&packet).unwrap();
        shape = (audio.spec().rate(), audio.spec().channels().count());
        audio.copy_to_vec_interleaved(&mut buffer);
        all.extend_from_slice(&buffer);
    }
    (shape.0, shape.1, all)
}

/// An Ogg Opus file's packets decoded at 48 kHz, as RFC 7845 says to play them, with the
/// samples its head says to skip skipped; and how many that was.
fn opus_played(path: &Path) -> (u8, usize, Vec<f32>) {
    let bytes = fs::read(path).unwrap();
    let mut reader = ogg::reading::PacketReader::new(std::io::Cursor::new(bytes));
    let head = reader.read_packet().unwrap().unwrap().data;
    assert_eq!(&head[..8], b"OpusHead");
    let (channels, pre_skip) = (head[9], usize::from(u16::from_le_bytes([head[10], head[11]])));
    assert_eq!(&reader.read_packet().unwrap().unwrap().data[..8], b"OpusTags");
    let layout = if channels == 1 { opus::Channels::Mono } else { opus::Channels::Stereo };
    let mut decoder = opus::Decoder::new(48_000, layout).unwrap();
    let (mut played, mut frame) = (Vec::new(), vec![0.0f32; 5_760 * usize::from(channels)]);
    let mut last_granule = 0;
    while let Some(packet) = reader.read_packet().unwrap() {
        let n = decoder.decode_float(&packet.data, &mut frame, false).unwrap();
        played.extend_from_slice(&frame[..n * usize::from(channels)]);
        last_granule = packet.absgp_page();
    }
    assert_eq!(last_granule as usize, played.len() / usize::from(channels));
    (channels, pre_skip, played.split_off(pre_skip * usize::from(channels)))
}

fn exported(dir: &Path, to: &Path) -> PathBuf {
    audio::export(dir, &KEY, to).unwrap()
}

#[test]
fn master_goes_out_as_flac_any_player_opens_and_bit_for_bit() {
    let (dir, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let sent: Vec<Block> = (0..25).map(|n| wide(n, 2, 0)).collect();
    tape(dir.path(), named("master").unwrap(), sent.iter().cloned());
    let path = exported(dir.path(), &out.path().join("talk"));
    assert_eq!(path, out.path().join("talk.flac"));
    let (rate, channels, samples) = decoded(&path);
    assert_eq!((rate, channels), (48_000, 2));
    let expected: Vec<f32> =
        sent.iter().flat_map(|block| block.wide.as_ref().unwrap().samples.clone()).collect();
    assert_eq!(samples.len(), expected.len());
    assert!(samples == expected, "the master tier came back changed");
}

#[test]
fn opus_tiers_go_out_as_ogg_opus_that_starts_on_time() {
    for (id, block) in
        [("podcast", (|n| wide(n, 1, 10)) as fn(u32) -> Block), ("meeting", |n| narrow(n, 10))]
    {
        let (dir, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        tape(dir.path(), named(id).unwrap(), (0..30).map(block));
        let path = exported(dir.path(), &out.path().join("talk"));
        assert_eq!(path.extension().unwrap(), "opus", "{id}");
        let (channels, skipped, played) = opus_played(&path);
        assert_eq!(channels, 1, "{id}");
        assert!(skipped < WIDE_FRAMES / 10, "{id}: skips {skipped}, more than the lookahead");
        assert_eq!(
            played.len() + skipped,
            30 * WIDE_FRAMES,
            "{id}: all but the encoder's lookahead"
        );
        let heard = played.iter().position(|s| s.abs() > 0.05).unwrap();
        let onset = 10 * WIDE_FRAMES;
        assert!(heard.abs_diff(onset) <= 96, "{id}: heard at {heard}, taped at {onset}");
        assert!(open(&path).default_track(TrackType::Audio).is_some(), "{id}: a demuxer opens it");
    }
}

#[test]
fn a_recording_on_the_first_tape_goes_out_as_its_wav() {
    let (dir, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut writer = Writer::create(dir.path(), &KEY).unwrap();
    for n in 0..12 {
        writer.append(&narrow(n, 0)).unwrap();
    }
    writer.sync().unwrap();
    drop(writer);
    let path = exported(dir.path(), &out.path().join("talk"));
    assert_eq!(path.extension().unwrap(), "wav");
    let (rate, channels, samples) = decoded(&path);
    assert_eq!((rate, channels, samples.len()), (16_000, 1, 12 * BLOCK));
}

#[test]
fn a_name_with_an_ending_keeps_it_and_no_partial_file_stays() {
    let (dir, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    tape(dir.path(), named("meeting").unwrap(), (0..5).map(|n| narrow(n, 0)));
    let to = out.path().join("minutes.ogg");
    assert_eq!(exported(dir.path(), &to), to);
    let names: Vec<_> = fs::read_dir(out.path()).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, ["minutes.ogg"]);
}

#[test]
fn without_audio_there_is_nothing_to_export_and_nothing_left_behind() {
    let (dir, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let error = audio::export(dir.path(), &KEY, &out.path().join("talk")).unwrap_err();
    assert_eq!(error.to_string(), "export.no_audio");
    assert_eq!(fs::read_dir(out.path()).unwrap().count(), 0);
}

#[test]
fn a_wrong_key_fails_and_leaves_no_partial_file() {
    let (dir, out) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    tape(dir.path(), named("meeting").unwrap(), (0..5).map(|n| narrow(n, 0)));
    assert!(audio::export(dir.path(), &[1; 32], &out.path().join("talk.opus")).is_err());
    assert_eq!(fs::read_dir(out.path()).unwrap().count(), 0);
}
