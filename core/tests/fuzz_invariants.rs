//! Property-based and state-machine simulation tests (`proptest`) for core timing, live line
//! assembly, and bounded-queue backpressure invariants.

use proptest::prelude::*;
use std::collections::VecDeque;
use zutalk_core::capture::clock::{BLOCK, Block, Clock, wall_clock_policy};
use zutalk_core::live::lines::{Assembler, Boundary, Line, Token};
use zutalk_core::rt::queue::{Back, Full, TryRecvError, bounded};
use zutalk_core::rt::stats::{QueueRow, Stats};
use zutalk_log::{Level, capture};

fn arb_clock_steps() -> impl Strategy<Value = Vec<(usize, u64)>> {
    prop::collection::vec(
        (
            prop_oneof![Just(0usize), 1usize..=800, Just(BLOCK), (BLOCK + 1)..=(3 * BLOCK),],
            prop_oneof![0u64..=300, 301u64..=2_500, 60_001u64..=75_000,],
        ),
        1..=32,
    )
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(80))]

    #[test]
    fn capture_clock_conserves_samples_pads_exact_gaps_and_keeps_100ms_grid(
        steps in arb_clock_steps()
    ) {
        let mut clock = Clock::new(wall_clock_policy);
        let mut out: Vec<Block> = Vec::new();
        let mut now_ms: u64 = 10_000;
        let mut delivered_samples: usize = 0;

        for (sample_len, delta_ms) in steps {
            now_ms = now_ms.saturating_add(delta_ms);
            let pcm = vec![7i16; sample_len];
            let prev_blocks = out.len();
            let prev_padded_ms = clock.padded_ms();

            let running = if sample_len == 0 {
                clock.tick(now_ms, &mut out)
            } else {
                clock.push(&pcm, now_ms, &mut out)
            };

            if !running {
                prop_assert_eq!(out.len(), prev_blocks);
                prop_assert_eq!(clock.padded_ms(), prev_padded_ms);
                break;
            }

            delivered_samples += sample_len;
            let total_samples = delivered_samples + (clock.padded_ms() as usize) * 16;
            prop_assert_eq!(out.len(), total_samples / BLOCK);
            prop_assert!(total_samples - out.len() * BLOCK < BLOCK);
        }

        for (idx, block) in out.iter().enumerate() {
            prop_assert_eq!(block.t_ms, (idx as u32) * 100);
            prop_assert_eq!(block.pcm.len(), BLOCK);
        }
    }
}

#[derive(Debug, Clone)]
struct RawTok {
    word: &'static str,
    dur_ms: u32,
    gap_ms: u32,
    is_final: bool,
    speaker: &'static str,
    language: &'static str,
    into: Option<&'static str>,
}

fn arb_raw_tok() -> impl Strategy<Value = RawTok> {
    (
        prop_oneof![
            Just(" hello"),
            Just(" world"),
            Just("."),
            Just(" 你好"),
            Just(" 世界"),
            Just(" こんにちは"),
            Just("   "),
            Just(" 42"),
        ],
        0u32..=400,
        0u32..=900,
        any::<bool>(),
        prop_oneof![Just(""), Just("s1"), Just("s2")],
        prop_oneof![Just(""), Just("en"), Just("zh"), Just("ja")],
        prop_oneof![Just(None), Just(Some("en")), Just(Some("zh"))],
    )
        .prop_map(|(word, dur_ms, gap_ms, is_final, speaker, language, into)| RawTok {
            word,
            dur_ms,
            gap_ms,
            is_final,
            speaker,
            language,
            into,
        })
}

fn arb_boundary() -> impl Strategy<Value = Boundary> {
    prop_oneof![Just(Boundary::None), Just(Boundary::Provider), Just(Boundary::Seam),]
}

fn assert_valid_line(line: &Line) -> Result<(), TestCaseError> {
    prop_assert!(!line.text.trim().is_empty());
    prop_assert!(!line.language.is_empty());
    prop_assert!(line.t0 <= line.t1);
    for (into_lang, tr_text) in &line.translations {
        prop_assert_ne!(into_lang, &line.language);
        prop_assert!(!tr_text.trim().is_empty());
    }
    Ok(())
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(80))]

    #[test]
    fn live_line_assembler_preserves_timestamps_non_empty_lines_and_seam_equivalence(
        batches in prop::collection::vec(
            (prop::collection::vec(arb_raw_tok(), 0..=8), arb_boundary()),
            1..=16
        )
    ) {
        let mut asm = Assembler::new(&["en", "zh", "ja"]);
        let mut cursor_ms: u32 = 0;

        for (raw_batch, boundary) in batches {
            let mut tokens = Vec::with_capacity(raw_batch.len());
            for r in raw_batch {
                if r.into.is_some() {
                    tokens.push(Token {
                        text: r.word.to_string(),
                        start_ms: 0,
                        end_ms: 0,
                        is_final: r.is_final,
                        speaker: r.speaker.to_string(),
                        language: r.language.to_string(),
                        into: r.into.map(str::to_string),
                    });
                } else {
                    cursor_ms = cursor_ms.saturating_add(r.gap_ms);
                    let start_ms = cursor_ms;
                    let end_ms = start_ms.saturating_add(r.dur_ms);
                    cursor_ms = end_ms;
                    tokens.push(Token {
                        text: r.word.to_string(),
                        start_ms,
                        end_ms,
                        is_final: r.is_final,
                        speaker: r.speaker.to_string(),
                        language: r.language.to_string(),
                        into: None,
                    });
                }
            }

            let mut clone_for_seam = asm.clone();
            let emitted = asm.push(&tokens, boundary);
            if boundary == Boundary::None {
                prop_assert!(emitted.is_empty());
                let preview = asm.tail();
                for line in &preview {
                    assert_valid_line(line)?;
                }
                let seam_closed = clone_for_seam.push(&tokens, Boundary::Seam);
                prop_assert_eq!(preview, seam_closed);
            } else {
                for line in &emitted {
                    assert_valid_line(line)?;
                }
                prop_assert!(asm.tail().is_empty());
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
enum QueueOp {
    Offer(u32),
    TryRecv,
    DropRx,
}

fn arb_queue_ops() -> impl Strategy<Value = Vec<QueueOp>> {
    prop::collection::vec(
        prop_oneof![
            4 => (0u32..1_000).prop_map(QueueOp::Offer),
            3 => Just(QueueOp::TryRecv),
            1 => Just(QueueOp::DropRx),
        ],
        1..=40,
    )
}

fn arb_full_policy() -> impl Strategy<Value = Full> {
    prop_oneof![Just(Full::Wait), Just(Full::Drop), Just(Full::Reject), Just(Full::End),]
}

fn read_queue_row(stats: &Stats, name: &str) -> QueueRow {
    stats.tally().queues.into_iter().find(|r| r.name == name).expect("registered queue stat row")
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(80))]

    #[test]
    fn bounded_queue_state_machine_matches_fifo_watermarks_and_edge_events(
        cap in 1usize..=6,
        policy in arb_full_policy(),
        ops in arb_queue_ops()
    ) {
        let seen = capture(Level::Debug);
        let stats = Stats::new();
        let (tx, rx_init) = bounded::<u32>(&stats, "sim.queue", cap, policy);
        let mut rx_opt = Some(rx_init);

        let mut model_q: VecDeque<u32> = VecDeque::new();
        let mut sent_ok: u64 = 0;
        let mut rejected_full: u64 = 0;
        let mut max_depth: usize = 0;

        for op in ops {
            match op {
                QueueOp::Offer(v) => {
                    let res = tx.offer(v);
                    if rx_opt.is_none() {
                        prop_assert_eq!(res, Err(Back::Closed(v)));
                    } else if model_q.len() < cap {
                        prop_assert_eq!(res, Ok(()));
                        model_q.push_back(v);
                        sent_ok += 1;
                        max_depth = max_depth.max(model_q.len());
                    } else {
                        prop_assert_eq!(res, Err(Back::Full(v)));
                        rejected_full += 1;
                    }
                }
                QueueOp::TryRecv => {
                    if let Some(rx) = rx_opt.as_mut() {
                        match model_q.pop_front() {
                            Some(expected) => prop_assert_eq!(rx.try_recv(), Ok(expected)),
                            None => prop_assert_eq!(rx.try_recv(), Err(TryRecvError::Empty)),
                        }
                    }
                }
                QueueOp::DropRx => {
                    if let Some(rx) = rx_opt.take() {
                        drop(rx);
                        model_q.clear();
                    }
                }
            }

            let row = read_queue_row(&stats, "sim.queue");
            prop_assert_eq!(row.capacity, cap as u64);
            prop_assert_eq!(row.depth, model_q.len() as u64);
            prop_assert_eq!(row.deepest, max_depth as u64);
            prop_assert!(row.deepest <= cap as u64);
            prop_assert_eq!(row.sent, sent_ok);
            prop_assert_eq!(row.full, rejected_full);
            prop_assert_eq!(row.lost, rejected_full);

            let full_ev = seen.count("queue.full");
            let clear_ev = seen.count("queue.clear");
            prop_assert!(clear_ev <= full_ev);
            prop_assert!(full_ev <= clear_ev + 1);
        }
    }
}
