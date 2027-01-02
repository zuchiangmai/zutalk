//! Adaptive silence-gate tests for live caption streaming (`live::lane`) and whole-session
//! refinement uploads (`ai::write`).

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::io::Cursor;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{WebSocketStream, accept_async, client_async};
use wiremock::matchers::{method, path, path_regex};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};
use zu::SecretKey;
use zutalk_core::ai::write::{Plan, write_with};
use zutalk_core::capture::clock::{BLOCK, Block};
use zutalk_core::capture::tape::Writer;
use zutalk_core::capture::vad::{
    SILENCE_ABS_FLOOR_DBFS, SILENCE_GATE_BLOCKS, SILENCE_PREROLL_BLOCKS, SILENCE_WARMUP_BLOCKS,
    SilenceGate, rms_dbfs as vad_rms_dbfs,
};
use zutalk_core::id::keys::{Keys, Lease, Secret, Service};
use zutalk_core::live::lane::{Gauges, Mode, Setup, Stream, block_rms, run};
use zutalk_core::live::wire::{Dial, Wire};
use zutalk_core::record::shelf::{About, RECORDING, Shelf};
use zutalk_core::rt::queue::{self, Full};
use zutalk_core::rt::stats::Stats;
use zutalk_core::rt::supervise::{End, Tree};

const BLOCK_MS: u32 = 100;
const ME: &str = "did:zu:ewvi7nxzyoun6zhxrhs64oiz";
const REC_ID: &str = "kx7q2m5v4tbn3hpw";
const TAPE_KEY: [u8; 32] = [9; 32];
const NOW_MS: i64 = 1_800_000_000_000;
const ZEROED_BLOCK_DBFS_MAX: f64 = -78.0;

fn rms_dbfs(pcm: &[i16]) -> f64 {
    let rms = block_rms(pcm) / 32_768.0;
    if rms <= 1e-6 { -120.0 } else { 20.0 * rms.log10() }
}

fn normalized_to_dbfs(raw: &[f64], target_dbfs: f64) -> Vec<i16> {
    let cur_rms = (raw.iter().map(|x| x * x).sum::<f64>() / raw.len().max(1) as f64).sqrt();
    let target_rms = 32_768.0 * 10.0f64.powf(target_dbfs / 20.0);
    let gain = if cur_rms > 1e-12 { target_rms / cur_rms } else { 0.0 };
    raw.iter().map(|&x| (x * gain).round().clamp(-32_768.0, 32_767.0) as i16).collect()
}

fn steady_noise_block(block_idx: usize, target_dbfs: f64) -> Vec<i16> {
    let mut state =
        0x9E37_79B9_7F4A_7C15u64 ^ ((block_idx as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9));
    let raw: Vec<f64> = (0..BLOCK)
        .map(|i| {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            let rnd = ((state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as f64
                / (u32::MAX >> 1) as f64)
                - 0.5;
            let t = (block_idx * BLOCK + i) as f64 / 16_000.0;
            let hum = (2.0 * std::f64::consts::PI * 100.0 * t).sin();
            0.55 * hum + 0.45 * rnd * 3.464
        })
        .collect();
    normalized_to_dbfs(&raw, target_dbfs)
}

fn speech_block(block_idx: usize, speech_dbfs: f64, floor_dbfs: f64) -> Vec<i16> {
    let floor = steady_noise_block(block_idx.wrapping_add(10_000), floor_dbfs);
    let raw_speech: Vec<f64> = (0..BLOCK)
        .map(|i| {
            let t = (block_idx * BLOCK + i) as f64 / 16_000.0;
            let syll = (2.0 * std::f64::consts::PI * 4.2 * t).sin().max(0.0).powi(2);
            let carrier = 0.55 * (2.0 * std::f64::consts::PI * 190.0 * t).sin()
                + 0.30 * (2.0 * std::f64::consts::PI * 520.0 * t).sin()
                + 0.15 * (2.0 * std::f64::consts::PI * 1_150.0 * t).sin();
            (0.20 + 0.80 * syll) * carrier
        })
        .collect();
    let speech = normalized_to_dbfs(&raw_speech, speech_dbfs);
    speech
        .into_iter()
        .zip(floor)
        .map(|(s, f)| (i32::from(s) + i32::from(f)).clamp(-32_768, 32_767) as i16)
        .collect()
}

fn zero_block() -> Vec<i16> {
    vec![0i16; BLOCK]
}

fn dc_offset_block(offset: i16) -> Vec<i16> {
    vec![offset; BLOCK]
}

struct DummyKeys;

impl Keys for DummyKeys {
    async fn lease(&self, _: Service) -> Result<Lease, End> {
        Ok(Lease { meter: None, key: Secret::new("test-key".to_string()), session_cap: None })
    }

    fn refused(&self, _: Service) {}
}

type DuplexSocket = WebSocketStream<tokio::io::DuplexStream>;

fn duplex_dial() -> (Dial, mpsc::Receiver<DuplexSocket>) {
    let (tx, rx) = mpsc::channel(8);
    let dial: Dial = Arc::new(move |_| {
        let tx = tx.clone();
        Box::pin(async move {
            let (client_io, server_io) = tokio::io::duplex(256 * 1024);
            tokio::spawn(async move {
                if let Ok(ws) = accept_async(server_io).await {
                    let _ = tx.send(ws).await;
                }
            });
            let (ws, _) = client_async("ws://duplex.local/transcribe-websocket", client_io)
                .await
                .map_err(|_| End::Retry("connect"))?;
            Ok(Box::new(ws) as Wire)
        })
    });
    (dial, rx)
}

#[derive(Debug, Default)]
struct LiveReport {
    sent_blocks: usize,
    finalizes: usize,
    keepalives: usize,
    sent_per_step: Vec<usize>,
}

async fn run_live_sequence(blocks: &[Vec<i16>]) -> LiveReport {
    let stats = Stats::new();
    let (dial, mut conns) = duplex_dial();
    let audio = queue::fanout(&stats, "audio", 64);
    let heard = audio.subscribe();
    let (mode, mode_rx) = watch::channel(Mode::Recording);
    let (_kick, kick_rx) = watch::channel(0u64);
    let (out, mut events) = queue::bounded(&stats, "lane.events", 2_048, Full::Wait);
    let gauges = Gauges::default();
    let setup = Setup {
        endpoint: "ws://duplex.local".into(),
        model: "stt-rt-v6".into(),
        spoken: vec!["en".into()],
        ..Setup::default()
    };

    let lane_task = tokio::spawn(zutalk_log::carry(async move {
        run(
            0,
            Stream::Transcribe,
            &setup,
            Arc::new(DummyKeys),
            dial,
            stats,
            gauges,
            heard,
            mode_rx,
            kick_rx,
            out,
        )
        .await
    }));

    let drain_events = tokio::spawn(async move { while events.recv().await.is_some() {} });

    let mut ws = timeout(Duration::from_secs(10), conns.recv())
        .await
        .expect("duplex accept timeout")
        .expect("duplex socket");
    let config_msg = timeout(Duration::from_secs(10), ws.next()).await.unwrap().unwrap().unwrap();
    assert!(matches!(config_msg, Message::Text(_)));

    let report = Arc::new(Mutex::new(LiveReport::default()));
    let srv_report = report.clone();
    let srv_task = tokio::spawn(async move {
        let mut proc_ms = 0u32;
        while let Some(Ok(msg)) = ws.next().await {
            match msg {
                Message::Binary(bytes) => {
                    assert_eq!(bytes.len(), BLOCK * 2);
                    proc_ms += BLOCK_MS;
                    srv_report.lock().unwrap().sent_blocks += 1;
                    let ack = json!({"tokens": [], "total_audio_proc_ms": proc_ms});
                    let _ = ws.send(Message::text(ack.to_string())).await;
                }
                Message::Text(text) if text.is_empty() => {
                    let done =
                        json!({"tokens": [], "finished": true, "total_audio_proc_ms": proc_ms});
                    let _ = ws.send(Message::text(done.to_string())).await;
                    break;
                }
                Message::Text(text) => {
                    let val: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
                    match val["type"].as_str() {
                        Some("finalize") => {
                            srv_report.lock().unwrap().finalizes += 1;
                            let fin = json!({
                                "tokens": [{"text": "<fin>", "is_final": true}],
                                "total_audio_proc_ms": proc_ms
                            });
                            let _ = ws.send(Message::text(fin.to_string())).await;
                        }
                        Some("keepalive") => {
                            srv_report.lock().unwrap().keepalives += 1;
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    });

    let mut sent_per_step = Vec::with_capacity(blocks.len());
    for (idx, pcm) in blocks.iter().enumerate() {
        let before = report.lock().unwrap().sent_blocks;
        let _ = audio.send(Arc::new(Block {
            wide: None,
            t_ms: idx as u32 * BLOCK_MS,
            pcm: pcm.clone(),
        }));
        tokio::time::sleep(Duration::from_millis(u64::from(BLOCK_MS))).await;
        let after = report.lock().unwrap().sent_blocks;
        sent_per_step.push(after - before);
    }

    mode.send(Mode::Stopped).unwrap();
    let end = timeout(Duration::from_secs(30), lane_task).await.unwrap().unwrap();
    assert_eq!(end, End::Done);
    let _ = srv_task.await;
    drain_events.abort();

    let mut final_report = std::mem::take(&mut *report.lock().unwrap());
    final_report.sent_per_step = sent_per_step;
    final_report
}

fn extract_ogg_from_multipart(body: &[u8]) -> Vec<u8> {
    let start = body
        .windows(4)
        .position(|w| w == b"OggS")
        .expect("multipart upload must contain OggS header");
    let mut end = body.len();
    for pos in (start + 4..body.len().saturating_sub(4)).rev() {
        if &body[pos..pos + 4] == b"\r\n--" {
            end = pos;
            break;
        }
    }
    body[start..end].to_vec()
}

fn decode_ogg_opus_16k(ogg_bytes: &[u8]) -> Vec<i16> {
    let mut reader = ogg::reading::PacketReader::new(Cursor::new(ogg_bytes));
    let head = reader.read_packet().unwrap().unwrap().data;
    assert_eq!(&head[..8], b"OpusHead");
    let pre_skip_48k = usize::from(u16::from_le_bytes([head[10], head[11]]));
    let pre_skip_16k = pre_skip_48k / 3;
    let tags = reader.read_packet().unwrap().unwrap().data;
    assert_eq!(&tags[..8], b"OpusTags");
    let mut decoder = opus::Decoder::new(16_000, opus::Channels::Mono).unwrap();
    let mut pcm = Vec::new();
    let mut frame = vec![0i16; 1_920];
    while let Some(pkt) = reader.read_packet().unwrap() {
        let n = decoder.decode(&pkt.data, &mut frame, false).unwrap();
        pcm.extend_from_slice(&frame[..n]);
    }
    pcm.split_off(pre_skip_16k.min(pcm.len()))
}

#[derive(Debug)]
struct WriteReport {
    block_dbfs: Vec<f64>,
    zeroed_flags: Vec<bool>,
    zeroed_count: usize,
    zeroed_spans: Vec<(usize, usize)>,
}

async fn run_write_sequence(blocks: &[Vec<i16>]) -> WriteReport {
    let dir = tempfile::tempdir().unwrap();
    let tape_dir = dir.path().join("tapes").join(REC_ID);
    let shelf = Shelf::new(dir.path().join("shelf"), ME, Arc::new(SecretKey::from_seed(&[5; 32])));
    let mut writer = Writer::create(&tape_dir, &TAPE_KEY).unwrap();
    for (idx, pcm) in blocks.iter().enumerate() {
        writer
            .append(&Block { wide: None, t_ms: idx as u32 * BLOCK_MS, pcm: pcm.clone() })
            .unwrap();
    }
    writer.sync().unwrap();
    drop(writer);

    let about = About {
        started: NOW_MS,
        length_ms: blocks.len() as u32 * BLOCK_MS,
        preview: String::new(),
        spoken: vec!["en".into()],
        ..About::default()
    };
    shelf.put(REC_ID, RECORDING, &[(REC_ID.to_string(), Some(about))], NOW_MS).unwrap();

    let captured_ogg: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(None));
    let cap_clone = captured_ogg.clone();
    let server = MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/files"))
        .respond_with(move |req: &Request| {
            *cap_clone.lock().unwrap() = Some(extract_ogg_from_multipart(&req.body));
            ResponseTemplate::new(201).set_body_json(json!({"id": "file-1"}))
        })
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/v1/transcriptions"))
        .respond_with(ResponseTemplate::new(201).set_body_json(json!({"id": "tr-1"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/transcriptions/tr-1"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"status": "completed"})))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/transcriptions/tr-1/transcript"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"id": "tr-1", "tokens": []})))
        .mount(&server)
        .await;
    for kind in ["files", "transcriptions"] {
        Mock::given(method("GET"))
            .and(path(format!("/v1/{kind}")))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({ kind: [], "next_page_cursor": null })),
            )
            .mount(&server)
            .await;
    }
    Mock::given(method("DELETE"))
        .and(path_regex("^/v1/(files|transcriptions)/"))
        .respond_with(ResponseTemplate::new(204))
        .mount(&server)
        .await;

    let plan = Plan {
        id: REC_ID.into(),
        spoken: vec!["en".into()],
        into: vec![],
        terms: vec![],
        topic: String::new(),
        general: vec![],
        background: String::new(),
        translation_pairs: vec![],
        model: "stt-async-v6".into(),
        soniox: format!("{}/v1", server.uri()),
        openrouter: "http://127.0.0.1:9".into(),
        segment_max_ms: None,
    };

    let end = write_with(
        &zutalk_core::rt::http::client().unwrap(),
        10_000,
        &Tree::root("test", Stats::new()),
        &shelf,
        (&tape_dir, &TAPE_KEY),
        &plan,
        &DummyKeys,
        || NOW_MS,
        |_, _, _| {},
    )
    .await;
    assert_eq!(end, End::Done);

    let ogg_bytes = captured_ogg.lock().unwrap().take().expect("uploaded ogg captured");
    let decoded = decode_ogg_opus_16k(&ogg_bytes);
    let mut block_dbfs = Vec::with_capacity(blocks.len());
    for i in 0..blocks.len() {
        let start = i * BLOCK;
        let stop = ((i + 1) * BLOCK).min(decoded.len());
        let db = if start < stop { rms_dbfs(&decoded[start..stop]) } else { -120.0 };
        block_dbfs.push(db);
    }
    let zeroed_flags: Vec<bool> =
        block_dbfs.iter().map(|&db| db <= ZEROED_BLOCK_DBFS_MAX).collect();
    let zeroed_count = zeroed_flags.iter().filter(|&&z| z).count();
    let mut zeroed_spans = Vec::new();
    let mut span_start = None;
    for (idx, &z) in zeroed_flags.iter().enumerate() {
        match (span_start, z) {
            (None, true) => span_start = Some(idx),
            (Some(s), false) => {
                zeroed_spans.push((s, idx));
                span_start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = span_start {
        zeroed_spans.push((s, zeroed_flags.len()));
    }
    WriteReport { block_dbfs, zeroed_flags, zeroed_count, zeroed_spans }
}

fn build_soft_speech_fixture() -> (Vec<Vec<i16>>, Vec<bool>) {
    let mut blocks = Vec::new();
    let mut is_speech = Vec::new();
    for i in 0..20 {
        blocks.push(steady_noise_block(i, -72.0));
        is_speech.push(false);
    }
    for i in 20..100 {
        blocks.push(speech_block(i, -56.0, -72.0));
        is_speech.push(true);
    }
    for i in 100..150 {
        blocks.push(steady_noise_block(i, -72.0));
        is_speech.push(false);
    }
    for i in 150..210 {
        blocks.push(speech_block(i, -58.0, -72.0));
        is_speech.push(true);
    }
    (blocks, is_speech)
}

fn build_steady_noisy_room_fixture() -> Vec<Vec<i16>> {
    (0..150).map(|i| steady_noise_block(i, -45.0)).collect()
}

fn build_normal_speech_fixture() -> Vec<Vec<i16>> {
    let mut blocks = Vec::new();
    for i in 0..50 {
        blocks.push(speech_block(i, -20.0, -65.0));
    }
    for i in 50..110 {
        blocks.push(steady_noise_block(i, -65.0));
    }
    for i in 110..160 {
        blocks.push(speech_block(i, -20.0, -65.0));
    }
    for i in 160..220 {
        blocks.push(steady_noise_block(i, -65.0));
    }
    for i in 220..270 {
        blocks.push(speech_block(i, -20.0, -65.0));
    }
    for i in 270..300 {
        blocks.push(steady_noise_block(i, -65.0));
    }
    blocks
}

/// Soft speech (-55 to -58 dBFS) over a quieter room floor (-72 dBFS) is streamed completely on
/// the live lane (with preroll on pause resume) and never zeroed during refine upload.
#[tokio::test(start_paused = true)]
async fn soft_speech_is_not_gated_in_live_or_zeroed_in_write() {
    let (blocks, is_speech) = build_soft_speech_fixture();
    let total_speech = is_speech.iter().filter(|&&sp| sp).count();

    let live = run_live_sequence(&blocks).await;
    let live_speech_sent: usize =
        live.sent_per_step.iter().zip(&is_speech).filter(|(_, sp)| **sp).map(|(&n, _)| n).sum();
    assert_eq!(
        live_speech_sent,
        total_speech + SILENCE_PREROLL_BLOCKS,
        "every soft speech block plus 300 ms preroll on resume must be sent"
    );
    assert_eq!(live.sent_blocks, 192, "20 lead + 80 speech + 29 pause + 3 preroll + 60 speech");
    assert_eq!(live.finalizes, 1, "only the 5 s mid-pause should trigger silence-gate finalize");

    tokio::time::resume();
    let write = run_write_sequence(&blocks).await;
    let speech_zeroed =
        write.zeroed_flags.iter().zip(&is_speech).filter(|&(&z, &sp)| z && sp).count();
    assert_eq!(speech_zeroed, 0, "no soft speech block may be zeroed in refine upload");
    assert_eq!(
        write.zeroed_spans,
        vec![(103, 147)],
        "only the interior of the 5 s mid-pause (leaving 300 ms margins) should be zeroed"
    );
}

/// Steady -45 dBFS background noise with no speech closes the silence gate after 3 s on the live
/// lane (switching to keepalives) and zeroes the interior on refine upload.
#[tokio::test(start_paused = true)]
async fn steady_noisy_room_closes_silence_gate_in_live_and_write() {
    let blocks = build_steady_noisy_room_fixture();

    let live = run_live_sequence(&blocks).await;
    assert_eq!(
        live.sent_blocks,
        SILENCE_GATE_BLOCKS - 1,
        "only 2.9 s of pre-gate audio should be sent before closing"
    );
    assert_eq!(live.finalizes, 1);
    assert!(live.keepalives >= 1, "gated socket must emit keepalives instead of PCM");

    tokio::time::resume();
    let write = run_write_sequence(&blocks).await;
    assert!(
        write.zeroed_spans == vec![(SILENCE_PREROLL_BLOCKS, blocks.len())]
            || write.zeroed_spans == vec![(SILENCE_PREROLL_BLOCKS + 1, blocks.len())],
        "steady -45 dBFS noise must zero everything past the 300 ms leading margin (allowing one Opus ring-out block): {:?}",
        write.zeroed_spans
    );
    assert!(
        write.block_dbfs[SILENCE_PREROLL_BLOCKS] <= -60.0,
        "transition block after 300 ms margin must drop sharply from -45 dBFS: {:.2}",
        write.block_dbfs[SILENCE_PREROLL_BLOCKS]
    );
    assert!(write.zeroed_count >= blocks.len() - SILENCE_PREROLL_BLOCKS - 1);
}

/// Speech sitting only +6 dB above steady -45 dBFS background noise reopens the gate with 300 ms
/// preroll and passes completely in both live and refine paths.
#[tokio::test(start_paused = true)]
async fn speech_slightly_above_steady_room_noise_reopens_with_preroll() {
    let mut blocks = Vec::new();
    let mut is_speech = Vec::new();
    for i in 0..50 {
        blocks.push(steady_noise_block(i, -45.0));
        is_speech.push(false);
    }
    for i in 50..100 {
        blocks.push(speech_block(i, -39.0, -45.0));
        is_speech.push(true);
    }
    for i in 100..150 {
        blocks.push(steady_noise_block(i, -45.0));
        is_speech.push(false);
    }

    let live = run_live_sequence(&blocks).await;
    assert_eq!(live.sent_per_step[50], SILENCE_PREROLL_BLOCKS + 1);
    let speech_sent: usize =
        live.sent_per_step.iter().zip(&is_speech).filter(|(_, sp)| **sp).map(|(&n, _)| n).sum();
    assert_eq!(speech_sent, 50 + SILENCE_PREROLL_BLOCKS);

    tokio::time::resume();
    let write = run_write_sequence(&blocks).await;
    let speech_zeroed =
        write.zeroed_flags.iter().zip(&is_speech).filter(|&(&z, &sp)| z && sp).count();
    assert_eq!(speech_zeroed, 0);
    assert_eq!(write.zeroed_spans.len(), 2);
    assert!(
        write.zeroed_spans[0].0 <= SILENCE_PREROLL_BLOCKS + 1 && write.zeroed_spans[0].1 == 47,
        "leading noise span must keep 300 ms onset margin before block 50: {:?}",
        write.zeroed_spans
    );
    assert!(
        write.zeroed_spans[1].0 <= 100 + SILENCE_PREROLL_BLOCKS + 1
            && write.zeroed_spans[1].1 == 150,
        "trailing noise span must zero interior past 300 ms release margin: {:?}",
        write.zeroed_spans
    );
}

/// Cold-start behavior is conservative: immediate soft speech from block 0 with no leading room
/// silence is never dropped or zeroed, and short clips under warmup never gate.
#[tokio::test(start_paused = true)]
async fn cold_start_is_conservative_for_immediate_soft_speech_and_short_clips() {
    let mut gate = SilenceGate::new();
    for _ in 0..SILENCE_WARMUP_BLOCKS {
        let d = gate.step(&zero_block());
        assert!(!d.gated, "gate must not close during warmup");
    }

    let soft_from_zero: Vec<Vec<i16>> = (0..60).map(|i| speech_block(i, -57.0, -72.0)).collect();
    let live = run_live_sequence(&soft_from_zero).await;
    assert_eq!(live.sent_blocks, soft_from_zero.len());
    assert_eq!(live.finalizes, 0);

    tokio::time::resume();
    let write = run_write_sequence(&soft_from_zero).await;
    assert_eq!(write.zeroed_count, 0);
}

/// Sudden upward floor jump (AC turning on: -72 dBFS to -45 dBFS) biases toward sending during
/// adaptation and then closes the gate within a bounded time; sudden downward drop (-45 to -72
/// dBFS) recovers fast enough that subsequent soft speech (-56 dBFS) is not dropped.
#[tokio::test(start_paused = true)]
async fn noise_floor_jumps_adapt_up_and_down_while_biasing_toward_sending() {
    let mut blocks = Vec::new();
    for i in 0..40 {
        blocks.push(steady_noise_block(i, -72.0));
    }
    for i in 40..200 {
        blocks.push(steady_noise_block(i, -45.0));
    }

    let mut gate = SilenceGate::new();
    let mut reopened_at = None;
    let mut regated_at = None;
    for (idx, pcm) in blocks.iter().enumerate() {
        let d = gate.step(pcm);
        if idx >= 40 && d.just_reopened && reopened_at.is_none() {
            reopened_at = Some(idx);
        }
        if idx >= 40 && d.just_gated && regated_at.is_none() {
            regated_at = Some(idx);
        }
    }
    let reopened = reopened_at.expect("upward floor jump must conservatively reopen gate");
    let regated = regated_at.expect("gate must adapt to new -45 dBFS floor and re-close");
    assert_eq!(reopened, 40);
    assert!(
        regated - 40 <= 130,
        "expected floor adaptation + 3 s gate within 13 s, took {} blocks",
        regated - 40
    );

    let live = run_live_sequence(&blocks).await;
    assert!(live.sent_blocks < blocks.len() - 40, "adapted jump must save quota afterwards");
    assert!(live.finalizes >= 2, "must close before jump and again after adaptation");

    let mut drop_blocks = Vec::new();
    let mut drop_is_speech = Vec::new();
    for i in 0..40 {
        drop_blocks.push(steady_noise_block(i, -45.0));
        drop_is_speech.push(false);
    }
    for i in 40..48 {
        drop_blocks.push(steady_noise_block(i, -72.0));
        drop_is_speech.push(false);
    }
    for i in 48..98 {
        drop_blocks.push(speech_block(i, -56.0, -72.0));
        drop_is_speech.push(true);
    }

    let live_drop = run_live_sequence(&drop_blocks).await;
    let drop_speech_sent: usize = live_drop
        .sent_per_step
        .iter()
        .zip(&drop_is_speech)
        .filter(|(_, sp)| **sp)
        .map(|(&n, _)| n)
        .sum();
    assert_eq!(
        drop_speech_sent,
        50 + SILENCE_PREROLL_BLOCKS,
        "soft speech 0.8 s after AC turns off must not be dropped"
    );
}

/// Normal-volume speech (-20 dBFS with 6 s pauses at -65 dBFS) keeps essentially the same sent
/// block count and zeroed silence spans as before.
#[tokio::test(start_paused = true)]
async fn normal_speech_matches_baseline_gating_behavior() {
    let blocks = build_normal_speech_fixture();

    let live = run_live_sequence(&blocks).await;
    assert_eq!(live.finalizes, 3);
    assert_eq!(
        live.sent_blocks, 252,
        "normal speech sent blocks should stay near baseline 243 (+9 blocks during initial floor discovery)"
    );

    tokio::time::resume();
    let write = run_write_sequence(&blocks).await;
    assert_eq!(write.zeroed_spans, vec![(62, 107), (163, 217), (273, 300)]);
    assert_eq!(write.zeroed_count, 126);
}

/// Pure digital silence (all zeros) and constant DC-offset-only frames are still classified as
/// silence and gated/zeroed cleanly.
#[tokio::test(start_paused = true)]
async fn digital_silence_and_dc_offset_are_gated_as_silence() {
    let zeros: Vec<Vec<i16>> = (0..80).map(|_| zero_block()).collect();
    let live_zero = run_live_sequence(&zeros).await;
    assert_eq!(live_zero.sent_blocks, SILENCE_GATE_BLOCKS - 1);
    assert_eq!(live_zero.finalizes, 1);

    let dc_only: Vec<Vec<i16>> = (0..80).map(|_| dc_offset_block(1_500)).collect();
    assert!(vad_rms_dbfs(&dc_only[0]) <= SILENCE_ABS_FLOOR_DBFS);
    let live_dc = run_live_sequence(&dc_only).await;
    assert_eq!(live_dc.sent_blocks, SILENCE_GATE_BLOCKS - 1);
    assert_eq!(live_dc.finalizes, 1);

    tokio::time::resume();
    let write_zero = run_write_sequence(&zeros).await;
    assert_eq!(write_zero.zeroed_spans, vec![(0, zeros.len())]);

    let write_dc = run_write_sequence(&dc_only).await;
    assert_eq!(
        write_dc.zeroed_spans.last(),
        Some(&(SILENCE_PREROLL_BLOCKS + 1, dc_only.len())),
        "constant DC-offset silence must be zeroed past the 300 ms margin (allowing one Opus step-edge block): {:?}",
        write_dc.zeroed_spans
    );
}

/// Shared `SilenceGate` directly produces consistent per-block transitions (30-block gate,
/// immediate reopen on soft speech, conservative floor-drop reset) used by both live and write.
#[test]
fn shared_silence_gate_state_transitions_and_floor_drop_reset() {
    let mut gate = SilenceGate::new();
    for i in 0..SILENCE_GATE_BLOCKS - 1 {
        let d = gate.step(&steady_noise_block(i, -45.0));
        assert!(d.block_quiet);
        assert!(!d.gated);
        assert!(!d.just_gated);
    }
    let at_gate = gate.step(&steady_noise_block(SILENCE_GATE_BLOCKS - 1, -45.0));
    assert!(at_gate.block_quiet && at_gate.gated && at_gate.just_gated);

    let reopen = gate.step(&speech_block(SILENCE_GATE_BLOCKS, -39.0, -45.0));
    assert!(!reopen.block_quiet && !reopen.gated && reopen.just_reopened);

    let mut drop_gate = SilenceGate::new();
    for i in 0..5 {
        let _ = drop_gate.step(&steady_noise_block(i, -56.0));
    }
    let mut saw_reset = false;
    for i in 5..12 {
        let d = drop_gate.step(&steady_noise_block(i, -72.0));
        if d.floor_reset {
            saw_reset = true;
        }
    }
    assert!(saw_reset, "a -16 dB floor drop during an open quiet run must reset conservatively");
}

/// Continuous soft speech running past 10 s does not falsely trigger `overlong` pause finalize.
#[tokio::test(start_paused = true)]
async fn continuous_soft_speech_does_not_false_pause_at_ten_seconds() {
    let mut blocks = Vec::new();
    for i in 0..10 {
        blocks.push(steady_noise_block(i, -72.0));
    }
    for i in 10..160 {
        blocks.push(speech_block(i, -56.0, -72.0));
    }
    let live = run_live_sequence(&blocks).await;
    assert_eq!(live.sent_blocks, blocks.len());
    assert_eq!(live.finalizes, 0, "soft speech must not be treated as a 200 ms pause at 10 s");
}
