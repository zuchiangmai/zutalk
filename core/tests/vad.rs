//! Pure state-machine tests for adaptive noise-floor VAD, 15-second pre-roll flushing,
//! 55m/60m 0 ms-loss reel rotation, 3m silence auto-seal with 5s decay trim, quiet hours,
//! manual privacy pause, and 60s live-caption silence gating.

use zutalk_core::capture::vad::{
    Phase, SealReason, VAD_BLOCK_MS, VAD_FLOOR_MAX_DB, VAD_FLOOR_MIN_DB,
    VENUE_CAPTION_SILENCE_GATE_MS, VENUE_HARD_CUT_MS, VENUE_PREROLL_BLOCKS, VENUE_PREROLL_MS,
    VENUE_SILENCE_SEAL_MS, VENUE_SOFT_CUT_MS, VENUE_TAIL_DECAY_MS, Vad, VadGate, VadOp,
    in_quiet_hours, local_minute_of_day,
};

fn active_gate() -> VadGate {
    VadGate { enabled: true, quiet_hours_on: false, ..VadGate::default() }
}

fn steady_fan_block(block_idx: u64, dbfs: f32) -> Vec<i16> {
    let target_rms = 10.0f32.powf(dbfs / 20.0);
    let mut state = 0x9E37_79B9_7F4A_7C15u64 ^ (block_idx.wrapping_mul(0xBF58_476D_1CE4_E5B9));
    (0..1_600)
        .map(|i| {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            let rnd = ((state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as f32
                / (u32::MAX >> 1) as f32)
                - 0.5;
            let t = (block_idx * 1_600 + i) as f32 / 16_000.0;
            let hum = (2.0 * std::f32::consts::PI * 100.0 * t).sin();
            let sample = (0.7 * hum * std::f32::consts::SQRT_2 + 0.3 * rnd * 3.464) * target_rms;
            (sample * 32_767.0).round().clamp(-32_768.0, 32_767.0) as i16
        })
        .collect()
}

fn speech_block(block_idx: u64, peak_dbfs: f32, floor_dbfs: f32) -> Vec<i16> {
    let speech_amp = 10.0f32.powf(peak_dbfs / 20.0) * std::f32::consts::SQRT_2;
    let floor_amp = 10.0f32.powf(floor_dbfs / 20.0);
    (0..1_600)
        .map(|i| {
            let t = (block_idx * 1_600 + i) as f32 / 16_000.0;
            let syllable = (2.0 * std::f32::consts::PI * 4.2 * t).sin().max(0.0).powi(2);
            let carrier = (2.0 * std::f32::consts::PI * 190.0 * t).sin() * 0.65
                + (2.0 * std::f32::consts::PI * 520.0 * t).sin() * 0.35;
            let sample = syllable * carrier * speech_amp + floor_amp * 0.2;
            (sample * 32_767.0).round().clamp(-32_768.0, 32_767.0) as i16
        })
        .collect()
}

#[test]
fn steady_ac_and_projector_fan_never_false_trigger_capture() {
    let mut vad = Vad::<u64>::new();
    let gate = active_gate();
    let mut now_ms = 1_800_000_000_000i64;

    for b in 0..600 {
        now_ms += VAD_BLOCK_MS as i64;
        let pcm = steady_fan_block(b, -38.0);
        let out = vad.step(&pcm, b, &gate, now_ms, 600);
        assert_eq!(out.phase, Phase::Armed, "steady -38 dBFS AC fan triggered at block {b}");
        assert!(out.ops.is_empty());
        assert!(out.floor_db >= VAD_FLOOR_MIN_DB && out.floor_db <= VAD_FLOOR_MAX_DB);
    }

    for b in 600..1_200 {
        now_ms += VAD_BLOCK_MS as i64;
        let pcm = steady_fan_block(b, -32.0);
        let out = vad.step(&pcm, b, &gate, now_ms, 601);
        assert_eq!(out.phase, Phase::Armed, "step to -32 dBFS projector fan triggered at {b}");
        assert!(out.ops.is_empty());
    }
    assert!(vad.preroll_len() == VENUE_PREROLL_BLOCKS);
}

#[test]
fn brief_cough_or_door_slam_stays_in_preroll_without_opening_a_reel() {
    let mut vad = Vad::<u64>::new();
    let gate = active_gate();
    let mut now_ms = 1_800_000_000_000i64;

    for b in 0..200 {
        now_ms += VAD_BLOCK_MS as i64;
        let pcm = if (100..118).contains(&b) {
            speech_block(b, -18.0, -52.0)
        } else {
            steady_fan_block(b, -52.0)
        };
        let out = vad.step(&pcm, b, &gate, now_ms, 600);
        assert_eq!(out.phase, Phase::Armed);
        assert!(out.ops.is_empty());
    }
}

#[test]
fn speech_onset_flushes_full_15_second_preroll_with_exact_start_ms() {
    let mut vad = Vad::<u64>::new();
    let gate = active_gate();
    let mut now_ms = 1_800_000_000_000i64;

    for b in 0..200 {
        now_ms += VAD_BLOCK_MS as i64;
        let out = vad.step(&steady_fan_block(b, -48.0), b, &gate, now_ms, 600);
        assert_eq!(out.phase, Phase::Armed);
    }

    let mut opened = None;
    for b in 200..260 {
        now_ms += VAD_BLOCK_MS as i64;
        let out = vad.step(&speech_block(b, -20.0, -48.0), b, &gate, now_ms, 600);
        for op in out.ops {
            if let VadOp::OpenReel { start_ms, preroll } = op {
                opened = Some((now_ms, start_ms, preroll));
            }
        }
        if opened.is_some() {
            assert_eq!(out.phase, Phase::Capturing);
            assert!(out.captions_gate_open);
            break;
        }
    }

    let (trigger_ms, start_ms, preroll) = opened.expect("speech must trigger OpenReel");
    assert_eq!(preroll.len(), VENUE_PREROLL_BLOCKS);
    assert_eq!(start_ms, trigger_ms - VENUE_PREROLL_MS);
    assert!(preroll.contains(&200), "first spoken syllable at block 200 must be inside pre-roll");
    assert_eq!(
        *preroll.first().unwrap() + (VENUE_PREROLL_BLOCKS as u64 - 1),
        *preroll.last().unwrap()
    );
}

#[test]
fn three_minute_silence_auto_seals_trimming_dead_air_past_five_seconds_and_gates_captions_at_60s() {
    let mut vad = Vad::<u64>::new();
    let gate = active_gate();
    let mut now_ms = 1_800_000_000_000i64;
    let mut b = 0u64;

    for _ in 0..160 {
        now_ms += 100;
        vad.step(&steady_fan_block(b, -50.0), b, &gate, now_ms, 700);
        b += 1;
    }

    let mut reel_start = None;
    let mut written_count = 0usize;
    for _ in 0..60 {
        now_ms += 100;
        let out = vad.step(&speech_block(b, -18.0, -50.0), b, &gate, now_ms, 700);
        for op in out.ops {
            match op {
                VadOp::OpenReel { start_ms, preroll } => {
                    reel_start = Some(start_ms);
                    written_count += preroll.len();
                }
                VadOp::Append(batch) => written_count += batch.len(),
                VadOp::SealReel { .. } => panic!("unexpected seal during speech"),
            }
        }
        b += 1;
    }
    let reel_start = reel_start.expect("reel opened");
    let last_speech_ms = now_ms;

    let mut sealed_end = None;
    let mut captions_dropped_at = None;
    for _ in 0..(VENUE_SILENCE_SEAL_MS / VAD_BLOCK_MS + 10) {
        now_ms += 100;
        let out = vad.step(&steady_fan_block(b, -50.0), b, &gate, now_ms, 700);
        if !out.captions_gate_open && captions_dropped_at.is_none() {
            captions_dropped_at = Some(now_ms - last_speech_ms);
        }
        for op in out.ops {
            match op {
                VadOp::Append(batch) => written_count += batch.len(),
                VadOp::SealReel { end_ms, reason } => {
                    assert_eq!(reason, SealReason::Silence);
                    sealed_end = Some(end_ms);
                }
                VadOp::OpenReel { .. } => panic!("unexpected reopen during silence"),
            }
        }
        b += 1;
        if sealed_end.is_some() {
            assert_eq!(out.phase, Phase::Armed);
            break;
        }
    }

    assert_eq!(captions_dropped_at, Some(VENUE_CAPTION_SILENCE_GATE_MS as i64));
    let end_ms = sealed_end.expect("3m silence must auto-seal");
    assert_eq!(end_ms, last_speech_ms + VENUE_TAIL_DECAY_MS as i64);
    assert_eq!(end_ms - reel_start, (written_count as i64) * 100);
}

#[test]
fn soft_cut_at_55_min_pause_and_hard_cut_at_60_min_rotate_with_zero_ms_loss() {
    let mut vad = Vad::<u64>::new();
    let gate = active_gate();
    let mut now_ms = 1_800_000_000_000i64;
    let mut b = 0u64;

    while vad.phase() != Phase::Capturing {
        now_ms += 100;
        vad.step(&speech_block(b, -18.0, -55.0), b, &gate, now_ms, 800);
        b += 1;
    }

    while vad.reel_elapsed_ms() < VENUE_SOFT_CUT_MS {
        now_ms += 100;
        let out = vad.step(&speech_block(b, -18.0, -55.0), b, &gate, now_ms, 800);
        assert_eq!(out.phase, Phase::Capturing);
        b += 1;
    }

    let mut soft_rotation = None;
    for _ in 0..20 {
        now_ms += 100;
        let out = vad.step(&steady_fan_block(b, -55.0), b, &gate, now_ms, 800);
        let mut sealed = None;
        let mut opened = None;
        for op in out.ops {
            match op {
                VadOp::SealReel { end_ms, reason } => sealed = Some((end_ms, reason)),
                VadOp::OpenReel { start_ms, preroll } => opened = Some((start_ms, preroll.len())),
                VadOp::Append(_) => {}
            }
        }
        if let (Some((end_ms, reason)), Some((start_ms, pre_len))) = (sealed, opened) {
            soft_rotation = Some((end_ms, reason, start_ms, pre_len));
            break;
        }
        b += 1;
    }
    let (end_ms, reason, start_ms, pre_len) = soft_rotation.expect("55m + 1.5s pause rotates");
    assert_eq!(reason, SealReason::SoftCut);
    assert_eq!(end_ms, start_ms, "0 ms loss across soft-cut boundary");
    assert_eq!(pre_len, 0);
    assert_eq!(vad.phase(), Phase::Capturing);

    let mut hard_rotation = None;
    for _ in 0..(VENUE_HARD_CUT_MS / VAD_BLOCK_MS + 5) {
        now_ms += 100;
        let out = vad.step(&speech_block(b, -18.0, -55.0), b, &gate, now_ms, 800);
        let mut sealed = None;
        let mut opened = None;
        for op in out.ops {
            match op {
                VadOp::SealReel { end_ms, reason } => sealed = Some((end_ms, reason)),
                VadOp::OpenReel { start_ms, .. } => opened = Some(start_ms),
                VadOp::Append(_) => {}
            }
        }
        if let (Some((s_end, s_reason)), Some(o_start)) = (sealed, opened) {
            hard_rotation = Some((s_end, s_reason, o_start));
            break;
        }
        b += 1;
    }
    let (h_end, h_reason, h_start) = hard_rotation.expect("continuous speech hits 60m hard-cut");
    assert_eq!(h_reason, SealReason::HardCut);
    assert_eq!(h_end, h_start);
    assert_eq!(h_end - start_ms, VENUE_HARD_CUT_MS as i64);
}

#[test]
fn quiet_hours_and_manual_pause_seal_active_reel_and_release_microphone() {
    assert!(in_quiet_hours(true, 23 * 60 + 30, 7 * 60 + 30, 23 * 60 + 45));
    assert!(in_quiet_hours(true, 23 * 60 + 30, 7 * 60 + 30, 6 * 60));
    assert!(!in_quiet_hours(true, 23 * 60 + 30, 7 * 60 + 30, 12 * 60));
    assert_eq!(local_minute_of_day(0, 420), 7 * 60);

    let mut vad = Vad::<u64>::new();
    let mut gate = VadGate {
        enabled: true,
        quiet_hours_on: true,
        quiet_start_min: 23 * 60 + 30,
        quiet_end_min: 7 * 60 + 30,
        paused_until_ms: None,
    };
    let mut now_ms = 1_800_000_000_000i64;

    let quiet_out = vad.sync_gate(&gate, now_ms, 2 * 60);
    assert_eq!(quiet_out.phase, Phase::Quiet);
    assert!(quiet_out.release_mic);

    let armed_out = vad.sync_gate(&gate, now_ms, 9 * 60);
    assert_eq!(armed_out.phase, Phase::Armed);
    assert!(!armed_out.release_mic);

    let mut b = 0u64;
    while vad.phase() != Phase::Capturing {
        now_ms += 100;
        vad.step(&speech_block(b, -18.0, -55.0), b, &gate, now_ms, 9 * 60);
        b += 1;
    }

    gate.paused_until_ms = Some(now_ms + 30 * 60_000);
    let paused_out = vad.sync_gate(&gate, now_ms, 9 * 60);
    assert_eq!(paused_out.phase, Phase::Paused);
    assert!(paused_out.release_mic);
    assert!(matches!(
        paused_out.ops.as_slice(),
        [VadOp::SealReel { reason: SealReason::Paused, .. }]
    ));

    let resumed_out = vad.sync_gate(&gate, now_ms + 30 * 60_000, 9 * 60 + 30);
    assert_eq!(resumed_out.phase, Phase::Armed);
    assert!(!resumed_out.release_mic);
}
