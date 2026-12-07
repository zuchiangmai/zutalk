use zutalk_core::capture::codec::{
    Codec, Decoder, Encoder, FORMATS, Format, coded, named, streaminfo,
};

fn tone(format: &Format, blocks: u32) -> Vec<f32> {
    let frames = format.block_frames() * blocks as usize;
    let rate = format.rate_hz as f32;
    (0..frames)
        .flat_map(|n| {
            let t = n as f32 / rate;
            let left = 0.4 * (2.0 * std::f32::consts::PI * 440.0 * t).sin();
            let right = 0.3 * (2.0 * std::f32::consts::PI * 660.0 * t).sin();
            [left, right].into_iter().take(usize::from(format.channels))
        })
        .collect()
}

fn round_trip(format: &'static Format, blocks: u32) -> (Vec<f32>, Vec<f32>, usize, u32) {
    let input = tone(format, blocks);
    let (mut encoder, mut decoder) = (Encoder::new(format).unwrap(), Decoder::new(format).unwrap());
    let delay = encoder.delay().unwrap();
    let (mut output, mut bytes) = (Vec::new(), 0);
    for (n, block) in input.chunks_exact(format.block_samples()).enumerate() {
        let coded = encoder.block(n as u32, block).unwrap();
        bytes += coded.len();
        decoder.block(&coded, &mut output).unwrap();
    }
    (input, output, bytes, delay)
}

#[test]
fn the_tiers_are_the_three_the_owner_chose() {
    let ids: Vec<_> = FORMATS.iter().map(|format| format.id).collect();
    assert_eq!(ids, ["meeting", "podcast", "master"]);
    let meeting = named("meeting").unwrap();
    assert_eq!(
        (meeting.codec, meeting.rate_hz, meeting.bitrate_bps),
        (Codec::Opus, 16_000, 32_000)
    );
    assert!(!meeting.wide());
    let podcast = named("podcast").unwrap();
    assert_eq!(
        (podcast.codec, podcast.rate_hz, podcast.bitrate_bps),
        (Codec::Opus, 48_000, 64_000)
    );
    let master = named("master").unwrap();
    assert_eq!(
        (master.codec, master.rate_hz, master.bits, master.channels),
        (Codec::Flac, 48_000, 24, 2)
    );
    for format in FORMATS {
        assert_eq!(coded(format.code), Some(format));
    }
    assert_eq!(named("lecture"), None);
}

#[test]
fn master_is_lossless_to_twenty_four_bits() {
    let (input, output, _, delay) = round_trip(named("master").unwrap(), 20);
    assert_eq!(delay, 0);
    assert_eq!(output.len(), input.len());
    let step = 1.0 / 8_388_608.0;
    let worst = input.iter().zip(&output).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
    assert!(worst <= step, "worst error {worst}");
}

#[test]
fn opus_tiers_start_on_time_once_the_lookahead_is_skipped_and_keep_the_loudness() {
    for id in ["meeting", "podcast"] {
        let format = named(id).unwrap();
        let onset_block = 10;
        let mut input = tone(format, 30);
        input[..format.block_samples() * onset_block].fill(0.0);
        let (mut encoder, mut decoder) =
            (Encoder::new(format).unwrap(), Decoder::new(format).unwrap());
        let delay = encoder.delay().unwrap() as usize;
        let mut output = Vec::new();
        for (n, block) in input.chunks_exact(format.block_samples()).enumerate() {
            decoder.block(&encoder.block(n as u32, block).unwrap(), &mut output).unwrap();
        }
        assert_eq!(output.len(), input.len(), "{id}");
        let heard = output.iter().position(|s| s.abs() > 0.1).unwrap();
        let onset = format.block_frames() * onset_block + delay;
        let millisecond = format.rate_hz as usize / 1_000;
        assert!(heard.abs_diff(onset) <= millisecond, "{id}: heard at {heard}, onset {onset}");
        let energy = |s: &[f32]| s.iter().map(|x| x * x).sum::<f32>() / s.len() as f32;
        let tail = format.block_samples() * 20;
        let ratio = energy(&output[tail..]) / energy(&input[tail..]);
        assert!((0.7..1.3).contains(&ratio), "{id}: energy ratio {ratio}");
    }
}

#[test]
fn each_tier_keeps_to_its_size() {
    let minute = 600;
    let (_, _, meeting, _) = round_trip(named("meeting").unwrap(), minute);
    let (_, _, podcast, _) = round_trip(named("podcast").unwrap(), minute);
    let (_, _, master, _) = round_trip(named("master").unwrap(), minute);
    assert!(meeting <= 260_000, "meeting {meeting} bytes a minute");
    assert!(podcast <= 500_000, "podcast {podcast} bytes a minute");
    assert!(master < 48_000 * 2 * 3 * 60, "master {master} bytes a minute, no smaller than raw");
}

#[test]
fn a_block_of_the_wrong_size_or_bytes_is_refused() {
    let format = named("meeting").unwrap();
    let (mut encoder, mut decoder) = (Encoder::new(format).unwrap(), Decoder::new(format).unwrap());
    assert_eq!(encoder.block(0, &[0.0; 10]), Err("codec.block"));
    let mut out = vec![1.0];
    assert_eq!(decoder.block(&[0, 9, 1], &mut out), Err("codec.decode"));
    assert_eq!(out, [1.0]);
}

#[test]
fn streaminfo_says_the_rate_channels_depth_and_length() {
    let info = streaminfo(named("master").unwrap(), 4_800 * 600);
    assert_eq!(u16::from_be_bytes([info[0], info[1]]), 4_800);
    let packed = u64::from_be_bytes(info[10..18].try_into().unwrap());
    assert_eq!(packed >> 44, 48_000);
    assert_eq!((packed >> 41) & 0x7, 1);
    assert_eq!((packed >> 36) & 0x1f, 23);
    assert_eq!(packed & 0xf_ffff_ffff, 4_800 * 600);
}
