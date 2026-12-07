use std::fs::{self, OpenOptions};
use std::path::Path;
use std::sync::Arc;
use zutalk_core::app::proto::{Quality, Setup};
use zutalk_core::capture::clock::{BLOCK, Block, Wide};
use zutalk_core::capture::codec::{Format, named};
use zutalk_core::capture::tape::coded::{self, CodedWriter};
use zutalk_core::capture::tape::{self, Pass, Writer, kept, length_ms, read, recover, reels};

const KEY: [u8; 32] = [9; 32];

fn meeting() -> &'static Format {
    named("meeting").unwrap()
}

fn master() -> &'static Format {
    named("master").unwrap()
}

fn narrow(n: u32) -> Block {
    let pcm = (0..BLOCK)
        .map(|i| {
            let t = (n as usize * BLOCK + i) as f32 / 16_000.0;
            ((2.0 * std::f32::consts::PI * 300.0 * t).sin() * 9_000.0) as i16
        })
        .collect();
    Block { t_ms: n * 100, pcm, wide: None }
}

fn wide(n: u32, sources: u8) -> Block {
    let frames = 4_800usize;
    let samples = (0..frames)
        .flat_map(|i| {
            let k = (n as usize * frames + i) as f32;
            [(k * 0.013).sin() * 0.5, (k * 0.007).cos() * 0.25]
                .into_iter()
                .take(usize::from(sources))
        })
        .map(|s| (s * 8_388_608.0).round() / 8_388_608.0)
        .collect();
    let wide = Wide { rate_hz: 48_000, sources, samples };
    Block { t_ms: n * 100, pcm: vec![0; BLOCK], wide: Some(Arc::new(wide)) }
}

fn write(dir: &Path, format: &'static Format, blocks: impl Iterator<Item = Block>) {
    let mut reel = (reels())(dir, &KEY, format).unwrap();
    for block in blocks {
        reel.append(&block).unwrap();
    }
    reel.sync().unwrap();
}

fn read_all(dir: &Path) -> std::io::Result<(u32, Vec<Block>)> {
    let mut got = Vec::new();
    let ms = read(dir, &KEY, &Pass::Write, |block| got.push(block))?;
    Ok((ms, got))
}

#[test]
fn a_new_recording_is_written_on_the_second_tape_in_its_tier() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), meeting(), (0..25).map(narrow));
    assert!(dir.path().join("00000.tape2").exists());
    assert!(!dir.path().join("00000.tape").exists());
    assert!(kept(dir.path()));
    assert_eq!(coded::describe(dir.path()).unwrap().map(|(format, _)| format.id), Some("meeting"));
    assert_eq!(length_ms(dir.path()).unwrap(), 2_500);
}

#[test]
fn what_was_written_reads_back_as_the_live_paths_blocks_in_place() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), meeting(), (0..30).map(narrow));
    let (ms, got) = read_all(dir.path()).unwrap();
    assert_eq!(ms, 3_000);
    assert_eq!(got.len(), 30);
    for (n, block) in got.iter().enumerate() {
        assert_eq!((block.t_ms, block.pcm.len()), (n as u32 * 100, BLOCK));
    }
    let energy = |blocks: &[Block]| {
        let all: Vec<f64> =
            blocks.iter().flat_map(|b| b.pcm.iter().map(|&s| f64::from(s))).collect();
        all.iter().map(|s| s * s).sum::<f64>() / all.len() as f64
    };
    let sent: Vec<Block> = (0..30).map(narrow).collect();
    let ratio = energy(&got[5..]) / energy(&sent[5..]);
    assert!((0.7..1.3).contains(&ratio), "energy ratio {ratio}");
}

#[test]
fn a_meeting_hour_is_about_fifteen_megabytes() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), meeting(), (0..600).map(narrow));
    let bytes = fs::metadata(dir.path().join("00000.tape2")).unwrap().len();
    assert!(bytes <= 260_000, "{bytes} bytes a minute");
}

#[test]
fn master_keeps_both_sources_side_by_side_and_bit_for_bit() {
    let dir = tempfile::tempdir().unwrap();
    let sent: Vec<Block> = (0..12).map(|n| wide(n, 2)).collect();
    write(dir.path(), master(), sent.iter().cloned());
    let mut got = Vec::new();
    let format = tape::read_wide(dir.path(), &KEY, &Pass::Export, |index, samples| {
        got.push((index, samples.to_vec()))
    })
    .unwrap()
    .unwrap();
    assert_eq!(format.id, "master");
    assert_eq!(got.len(), 12);
    for ((index, samples), block) in got.iter().zip(&sent) {
        assert_eq!(*index * 100, block.t_ms);
        assert_eq!(samples, &block.wide.as_ref().unwrap().samples);
    }
    let (ms, narrow) = read_all(dir.path()).unwrap();
    assert_eq!((ms, narrow.len()), (1_200, 12));
}

#[test]
fn master_with_one_source_puts_it_in_both_channels() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), master(), (0..3).map(|n| wide(n, 1)));
    let mut got = Vec::new();
    tape::read_wide(dir.path(), &KEY, &Pass::Export, |_, samples| got.extend_from_slice(samples))
        .unwrap();
    assert!(got.chunks_exact(2).all(|frame| frame[0] == frame[1]));
    assert!(got.iter().any(|&s| s != 0.0));
}

#[test]
fn a_wide_tier_refuses_a_block_without_its_wide_samples() {
    let dir = tempfile::tempdir().unwrap();
    let mut reel = (reels())(dir.path(), &KEY, master()).unwrap();
    assert!(reel.append(&narrow(0)).is_err());
}

#[test]
fn a_hole_is_padded_with_silence_and_positions_hold() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), meeting(), [0, 1, 7, 8].into_iter().map(narrow));
    let (ms, got) = read_all(dir.path()).unwrap();
    assert_eq!((ms, got.len()), (900, 9));
    assert!(got[3].pcm.iter().all(|&s| s.abs() < 200));
}

#[test]
fn minutes_follow_one_another_across_files() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), meeting(), (0..605).map(narrow));
    assert!(dir.path().join("00001.tape2").exists());
    assert_eq!(length_ms(dir.path()).unwrap(), 60_500);
    let (ms, got) = read_all(dir.path()).unwrap();
    assert_eq!((ms, got.len()), (60_500, 605));
    assert_eq!(got[604].t_ms, 60_400);
}

#[test]
fn after_a_crash_at_most_a_second_is_lost_and_the_tape_goes_on() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), meeting(), (0..35).map(narrow));
    let path = dir.path().join("00000.tape2");
    let len = fs::metadata(&path).unwrap().len();
    OpenOptions::new().write(true).open(&path).unwrap().set_len(len - 7).unwrap();
    let kept_ms = recover(dir.path(), &KEY).unwrap();
    assert!((2_500..3_500).contains(&kept_ms), "kept {kept_ms} ms");
    let resumed = kept_ms / 100;
    let mut writer = CodedWriter::create(dir.path(), &KEY, meeting()).unwrap();
    for n in resumed..resumed + 20 {
        writer.append(&narrow(n)).unwrap();
    }
    writer.sync().unwrap();
    drop(writer);
    let (ms, got) = read_all(dir.path()).unwrap();
    assert_eq!(ms, kept_ms + 2_000);
    assert_eq!(got.len() as u32, resumed + 20);
}

#[test]
fn a_recording_goes_on_in_the_tier_it_began_in() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), meeting(), (0..5).map(narrow));
    let writer = CodedWriter::create(dir.path(), &KEY, master()).unwrap();
    assert_eq!(writer.format().id, "meeting");
}

#[test]
fn records_moved_or_relabelled_do_not_open() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), meeting(), (0..20).map(narrow));
    let path = dir.path().join("00000.tape2");
    let bytes = fs::read(&path).unwrap();
    let mut relabelled = bytes.clone();
    relabelled[5] = 2;
    fs::write(&path, &relabelled).unwrap();
    assert!(read_all(dir.path()).is_err());
    let mut flipped = bytes.clone();
    let last = flipped.len() - 1;
    flipped[last] ^= 1;
    fs::write(&path, &flipped).unwrap();
    assert!(read_all(dir.path()).is_err());
    fs::write(&path, &bytes).unwrap();
    assert!(read_all(dir.path()).is_ok());
    assert!(read(dir.path(), &[1; 32], &Pass::Write, |_| {}).is_err());
}

#[test]
fn a_recording_on_the_first_tape_goes_on_there() {
    let dir = tempfile::tempdir().unwrap();
    let mut old = Writer::create(dir.path(), &KEY).unwrap();
    old.append(&narrow(0)).unwrap();
    old.sync().unwrap();
    drop(old);
    write(dir.path(), meeting(), (1..4).map(narrow));
    assert!(dir.path().join("00000.tape").exists());
    assert!(!dir.path().join("00000.tape2").exists());
    let (ms, got) = read_all(dir.path()).unwrap();
    assert_eq!((ms, got.len()), (400, 4));
}

#[test]
fn both_tapes_in_one_folder_is_an_error_not_a_guess() {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), meeting(), (0..3).map(narrow));
    fs::write(dir.path().join("00001.tape"), [0u8; 3_216]).unwrap();
    assert!(length_ms(dir.path()).is_err());
    assert!(read_all(dir.path()).is_err());
}

#[test]
fn destroying_takes_the_second_tape_too() {
    let dir = tempfile::tempdir().unwrap();
    let tape_dir = dir.path().join("rec");
    write(&tape_dir, meeting(), (0..3).map(narrow));
    tape::destroy(&tape_dir).unwrap();
    assert!(!kept(&tape_dir));
    assert!(!tape_dir.exists());
}

#[test]
fn settings_from_before_quality_existed_record_meetings() {
    let setup: Setup = serde_json::from_str(r#"{"spoken":["zh"],"keep":30}"#).unwrap();
    assert_eq!(setup.quality, Quality::Meeting);
    assert_eq!(setup.quality.format().id, "meeting");
    assert_eq!(Quality::Podcast.format().id, "podcast");
    assert_eq!(Quality::Master.format().id, "master");
}
