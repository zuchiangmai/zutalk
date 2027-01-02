//! Real-WAV end-to-end audio benchmark covering capture decoding, multi-channel power-weighted
//! downmix, adaptive silence gating, live caption latency metrics (`caption.start_ms`,
//! `caption.first_ms`, `caption.lag_ms`), encrypted tape sealing, and `Query::Listen` playback.

use crate::hub::{self, App};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep, timeout};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{WebSocketStream, accept_async, client_async};
use zutalk_core::ai::write::wav_header;
use zutalk_core::app::proto::{Command, Query, QueryValue};
use zutalk_core::capture::audio::{
    Downmix, Hear, Hearing, Notice, Resampler, Sink, Source, Tell, decode_file,
};
use zutalk_core::capture::clock::{BLOCK, Block, Clock, Gap, RATE};
use zutalk_core::capture::codec::Format;
use zutalk_core::capture::vad::rms_dbfs;
use zutalk_core::live::wire::{Dial, Wire};
use zutalk_core::rt::stats::Stats;
use zutalk_core::rt::supervise::End;

/// Audio block cadence in ms matching capture's 100 ms blocks (1600 samples at 16 kHz).
const BLOCK_MS: u64 = 100;
/// In-memory duplex buffer size in bytes for the mock WebSocket ASR connection.
const DUPLEX_BUF_BYTES: usize = 64 * 1024;
/// Simulated ASR latency in ms from audio block arrival to non-final guess token.
const ASR_GUESS_MS: u64 = 200;
/// Simulated ASR latency in ms from audio block arrival to final caption token.
const ASR_FINAL_MS: u64 = 450;
/// Product latency ceiling in ms for live caption p99 (`docs/PLAN.md`).
const CAPTION_P99_BUDGET_MS: u64 = 1_000;
/// Sample rate in Hz of high-rate desktop microphones / WAV fixtures before resampling.
const WAV_48K_HZ: u32 = 48_000;
/// Target quiet speech level in dBFS used to verify the adaptive silence gate forwards quiet voices.
const QUIET_SPEECH_DBFS: f64 = -56.0;
/// Quiet room noise floor in dBFS paired with quiet speech.
const QUIET_FLOOR_DBFS: f64 = -72.0;
/// Steady room/HVAC noise level in dBFS used to verify the adaptive silence gate closes.
const STEADY_NOISE_DBFS: f64 = -45.0;
/// Normal conversational speech level in dBFS for the baseline WAV benchmark.
const NORMAL_SPEECH_DBFS: f64 = -22.0;
/// Minimum active speech energy threshold in dBFS for the mock ASR server to emit a word.
const ASR_VOICE_DBFS_MIN: f32 = -62.0;
/// Multi-channel audio interface channel count used to verify power-weighted downmix.
const SIX_CH: usize = 6;
/// Number of 100 ms blocks in the standard benchmark WAV (8 seconds).
const BENCH_BLOCKS: usize = 80;
/// Number of 100 ms blocks in the adaptive-gate WAV scenarios (10 seconds).
const GATE_BLOCKS: usize = 100;
/// RIFF PCM WAV header byte size.
const WAV_HEADER_BYTES: usize = 44;
/// Maximum allowed dB drop between mono and single-active-channel multi-channel downmix.
const DOWNMIX_TOLERANCE_DB: f32 = 1.0;

fn write_pcm16_wav(path: &Path, sample_rate_hz: u32, channels: u16, samples: &[i16]) {
    let data_bytes = (samples.len() * 2) as u32;
    let byte_rate = sample_rate_hz * u32::from(channels) * 2;
    let block_align = channels * 2;
    let mut buf = Vec::with_capacity(WAV_HEADER_BYTES + data_bytes as usize);
    buf.extend_from_slice(b"RIFF");
    buf.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    buf.extend_from_slice(b"WAVE");
    buf.extend_from_slice(b"fmt ");
    buf.extend_from_slice(&16u32.to_le_bytes());
    buf.extend_from_slice(&1u16.to_le_bytes());
    buf.extend_from_slice(&channels.to_le_bytes());
    buf.extend_from_slice(&sample_rate_hz.to_le_bytes());
    buf.extend_from_slice(&byte_rate.to_le_bytes());
    buf.extend_from_slice(&block_align.to_le_bytes());
    buf.extend_from_slice(&16u16.to_le_bytes());
    buf.extend_from_slice(b"data");
    buf.extend_from_slice(&data_bytes.to_le_bytes());
    for &sample in samples {
        buf.extend_from_slice(&sample.to_le_bytes());
    }
    std::fs::write(path, buf).expect("write wav fixture");
}

fn scale_to_dbfs(raw: &[f64], target_dbfs: f64) -> Vec<i16> {
    let cur_rms = (raw.iter().map(|x| x * x).sum::<f64>() / raw.len().max(1) as f64).sqrt();
    let target_rms = 32_768.0 * 10.0f64.powf(target_dbfs / 20.0);
    let gain = if cur_rms > 1e-12 { target_rms / cur_rms } else { 0.0 };
    raw.iter().map(|&x| (x * gain).round().clamp(-32_768.0, 32_767.0) as i16).collect()
}

fn noise_samples(
    sample_rate_hz: u32,
    total_samples: usize,
    target_dbfs: f64,
    seed: u64,
) -> Vec<i16> {
    let mut state = 0x9E37_79B9_7F4A_7C15u64 ^ seed;
    let raw: Vec<f64> = (0..total_samples)
        .map(|i| {
            state ^= state >> 12;
            state ^= state << 25;
            state ^= state >> 27;
            let rnd = ((state.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as f64
                / (u32::MAX >> 1) as f64)
                - 0.5;
            let t = i as f64 / f64::from(sample_rate_hz);
            let hum = (2.0 * std::f64::consts::PI * 100.0 * t).sin();
            0.55 * hum + 0.45 * rnd * 3.464
        })
        .collect();
    scale_to_dbfs(&raw, target_dbfs)
}

fn speech_samples(
    sample_rate_hz: u32,
    total_samples: usize,
    speech_dbfs: f64,
    floor_dbfs: f64,
) -> Vec<i16> {
    let floor = noise_samples(sample_rate_hz, total_samples, floor_dbfs, 77);
    let raw_speech: Vec<f64> = (0..total_samples)
        .map(|i| {
            let t = i as f64 / f64::from(sample_rate_hz);
            let syll = (2.0 * std::f64::consts::PI * 4.2 * t).sin().max(0.0).powi(2);
            let carrier = 0.55 * (2.0 * std::f64::consts::PI * 190.0 * t).sin()
                + 0.30 * (2.0 * std::f64::consts::PI * 520.0 * t).sin()
                + 0.15 * (2.0 * std::f64::consts::PI * 1_150.0 * t).sin();
            (0.25 + 0.75 * syll) * carrier
        })
        .collect();
    let voice = scale_to_dbfs(&raw_speech, speech_dbfs);
    voice
        .into_iter()
        .zip(floor)
        .map(|(s, f)| (i32::from(s) + i32::from(f)).clamp(-32_768, 32_767) as i16)
        .collect()
}

fn decode_wav_blocks(path: &Path) -> Vec<Block> {
    let stop = AtomicBool::new(false);
    let mut blocks = Vec::new();
    decode_file(path, &stop, |block| blocks.push(block)).expect("decode wav fixture");
    blocks
}

fn decode_multichannel_wav_via_downmix(
    interleaved: &[i16],
    channels: usize,
    sample_rate_hz: u32,
) -> Vec<Block> {
    let floats: Vec<f32> = interleaved.iter().map(|&s| f32::from(s) / 32_768.0).collect();
    let mut downmix = Downmix::new(channels, sample_rate_hz);
    let callback_samples = ((sample_rate_hz as usize) / 50).max(1) * channels;
    let mut mono = Vec::with_capacity(floats.len() / channels);
    let mut chunk_out = Vec::new();
    for chunk in floats.chunks(callback_samples) {
        downmix.mix_into(chunk, &mut chunk_out);
        mono.extend_from_slice(&chunk_out);
    }
    let mut resampler = Resampler::new(sample_rate_hz).expect("resampler for wav rate");
    let mut pcm = Vec::new();
    resampler.push(&mono, &mut pcm);
    let mut clock = Clock::new(|_| Gap::Keep);
    let mut blocks = Vec::new();
    clock.push(&pcm, 0, &mut blocks);
    blocks
}

struct WavHearing {
    stopped: Arc<AtomicBool>,
    wake: Arc<Notify>,
    sink: Arc<Mutex<Option<Sink>>>,
    tell: Arc<Mutex<Option<Tell>>>,
}

impl Hearing for WavHearing {
    fn pause(&self) {}
    fn resume(&self) {}
}

impl Drop for WavHearing {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.wake.notify_waiters();
        let _ = self.sink.lock().map(|mut guard| guard.take()); // dropped: test teardown
        let _ = self.tell.lock().map(|mut guard| guard.take()); // dropped: test teardown
    }
}

fn wav_hear(blocks: Arc<Vec<Block>>) -> Hear {
    Arc::new(
        move |_source: Source, _format: &'static Format, sink: Sink, tell: Tell, _stats: &Stats| {
            let stopped = Arc::new(AtomicBool::new(false));
            let wake = Arc::new(Notify::new());
            let shared_sink = Arc::new(Mutex::new(Some(sink)));
            let shared_tell = Arc::new(Mutex::new(Some(tell)));
            let feed_blocks = blocks.clone();
            let feed_stopped = stopped.clone();
            let feed_wake = wake.clone();
            let feed_sink = shared_sink.clone();
            let feed_tell = shared_tell.clone();
            tokio::spawn(zutalk_log::carry(async move {
                for block in feed_blocks.iter() {
                    if feed_stopped.load(Ordering::Acquire) {
                        return;
                    }
                    tokio::select! {
                        _ = sleep(Duration::from_millis(BLOCK_MS)) => {}
                        _ = feed_wake.notified() => {
                            if feed_stopped.load(Ordering::Acquire) {
                                return;
                            }
                        }
                    }
                    if let Ok(mut guard) = feed_sink.lock()
                        && let Some(cb) = guard.as_mut()
                    {
                        cb(block.clone());
                    }
                }
                if !feed_stopped.load(Ordering::Acquire)
                    && let Ok(mut guard) = feed_tell.lock()
                    && let Some(cb) = guard.as_mut()
                {
                    cb(Notice::Ended);
                }
            }));
            Ok(Box::new(WavHearing { stopped, wake, sink: shared_sink, tell: shared_tell }))
        },
    )
}

#[derive(Clone, Default)]
struct WavAsrStats {
    audio_blocks_received: Arc<AtomicUsize>,
    voiced_blocks_received: Arc<AtomicUsize>,
    words_emitted: Arc<AtomicUsize>,
}

fn wav_asr_dial(asr: WavAsrStats) -> Dial {
    Arc::new(move |_endpoint: &str| {
        let asr = asr.clone();
        Box::pin(async move {
            let (client_io, server_io) = tokio::io::duplex(DUPLEX_BUF_BYTES);
            tokio::spawn(async move {
                if let Ok(ws) = accept_async(server_io).await {
                    serve_wav_asr(ws, asr).await;
                }
            });
            let (ws, _) = client_async("ws://wav-bench.local/transcribe-websocket", client_io)
                .await
                .map_err(|_| End::Retry("connect"))?;
            Ok(Box::new(ws) as Wire)
        })
    })
}

async fn serve_wav_asr(mut ws: WebSocketStream<tokio::io::DuplexStream>, asr: WavAsrStats) {
    let mut audio_ms: u32 = 0;
    let mut word_seq: usize = 0;
    let mut pending: Vec<(Instant, Value)> = Vec::new();
    while let Some(Ok(msg)) = ws.next().await {
        match msg {
            Message::Text(_) => {}
            Message::Binary(bytes) if bytes.is_empty() => {
                for (_, frame) in pending.drain(..) {
                    let _ = ws.send(Message::Text(frame.to_string().into())).await; // dropped: peer closing
                }
                let fin = json!({
                    "tokens": [],
                    "final_audio_proc_ms": audio_ms,
                    "total_audio_proc_ms": audio_ms,
                    "finished": true,
                });
                let _ = ws.send(Message::Text(fin.to_string().into())).await; // dropped: end of stream
                break;
            }
            Message::Binary(bytes) => {
                let pcm: Vec<i16> = bytes
                    .chunks_exact(2)
                    .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
                    .collect();
                let start_ms = audio_ms;
                let block_len_ms = ((pcm.len() as u64 * 1_000) / RATE) as u32;
                audio_ms = audio_ms.saturating_add(block_len_ms);
                asr.audio_blocks_received.fetch_add(1, Ordering::Relaxed);
                let now = Instant::now();
                if rms_dbfs(&pcm) >= ASR_VOICE_DBFS_MIN {
                    asr.voiced_blocks_received.fetch_add(1, Ordering::Relaxed);
                    word_seq += 1;
                    let text = if word_seq == 1 {
                        format!("word{word_seq:03}")
                    } else {
                        format!(" word{word_seq:03}")
                    };
                    let guess = json!({
                        "tokens": [{
                            "text": text,
                            "start_ms": start_ms,
                            "end_ms": audio_ms,
                            "is_final": false,
                            "language": "en",
                            "speaker": "1",
                        }],
                        "final_audio_proc_ms": start_ms.saturating_sub(ASR_FINAL_MS as u32),
                        "total_audio_proc_ms": audio_ms,
                    });
                    let settled = json!({
                        "tokens": [{
                            "text": text,
                            "start_ms": start_ms,
                            "end_ms": audio_ms,
                            "is_final": true,
                            "language": "en",
                            "speaker": "1",
                        }],
                        "final_audio_proc_ms": audio_ms,
                        "total_audio_proc_ms": audio_ms,
                    });
                    pending.push((now + Duration::from_millis(ASR_GUESS_MS), guess));
                    pending.push((now + Duration::from_millis(ASR_FINAL_MS), settled));
                    asr.words_emitted.fetch_add(1, Ordering::Relaxed);
                }
                let mut due = Vec::new();
                let mut later = Vec::new();
                for item in pending.drain(..) {
                    if item.0 <= now {
                        due.push(item.1);
                    } else {
                        later.push(item);
                    }
                }
                pending = later;
                for frame in due {
                    if ws.send(Message::Text(frame.to_string().into())).await.is_err() {
                        return;
                    }
                }
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
}

async fn start_wav_app(data: &Path, blocks: Vec<Block>, asr: WavAsrStats) -> App {
    let mut cfg = hub::config(data);
    cfg.hear = wav_hear(Arc::new(blocks));
    cfg.dial = wav_asr_dial(asr);
    cfg.realtime = "ws://wav-bench.local/transcribe-websocket".into();
    let mut app = App::with(cfg);
    app.until(|s| !s.version.is_empty()).await;
    app
}

async fn run_wav_recording(app: &mut App) -> String {
    let (_, current) = app.outlet.state.now();
    let mut setup = current.setup.clone();
    setup.shown = vec!["en".into()];
    setup.spoken = vec!["en".into()];
    app.send(Command::Setup { setup });
    app.until(|s| s.setup.shown == vec!["en".to_owned()]).await;
    app.send(Command::Start);
    let active = app.session(|s| s.is_some()).await.expect("active session");
    app.session(|s| s.is_none()).await;
    active.id
}

async fn query_listen(app: &App, id: &str, stretch: u32) -> Vec<i16> {
    let chunk = timeout(Duration::from_secs(10), async {
        loop {
            match app.query(Query::Listen { id: id.into(), stretch }).await {
                Ok(reply) => {
                    let QueryValue::Listen(chunk) = reply.value else {
                        panic!("expected QueryValue::Listen");
                    };
                    return chunk;
                }
                Err("listen.under_way") => sleep(Duration::from_millis(50)).await,
                Err(code) => panic!("listen query failed: {code}"),
            }
        }
    })
    .await
    .expect("listen query completes");
    let bytes = STANDARD.decode(&chunk.pcm).expect("decode listen base64");
    bytes.chunks_exact(2).map(|pair| i16::from_le_bytes([pair[0], pair[1]])).collect()
}

/// Real 48 kHz WAV file -> decode_file -> Core recording -> live captions -> latency spreads
/// (`caption.start_ms`, `caption.first_ms`, `caption.lag_ms` p99 <= 1000 ms) -> sealed encrypted
/// tape -> `Query::Listen` playback returns non-silent audio matching the WAV duration.
#[tokio::test(start_paused = true)]
async fn wav_recording_captions_and_playback_meet_latency_budget() {
    let _guard = hub::STORE.lock().await;
    hub::nobody();
    let dir = tempfile::tempdir().expect("tempdir");

    let total_48k = (WAV_48K_HZ as usize * BENCH_BLOCKS) / 10;
    let samples = speech_samples(WAV_48K_HZ, total_48k, NORMAL_SPEECH_DBFS, QUIET_FLOOR_DBFS);
    let wav_path = dir.path().join("bench-48k.wav");
    write_pcm16_wav(&wav_path, WAV_48K_HZ, 1, &samples);
    let blocks = decode_wav_blocks(&wav_path);
    assert!(blocks.len() >= BENCH_BLOCKS - 2, "decoded blocks={}", blocks.len());

    let asr = WavAsrStats::default();
    let mut app = start_wav_app(dir.path(), blocks, asr.clone()).await;
    let rec_id = run_wav_recording(&mut app).await;

    let tally = app.core.stats().tally();
    let lag = tally
        .spreads
        .iter()
        .find(|s| s.name == "caption.lag_ms")
        .expect("caption.lag_ms spread recorded");
    let start_ms = tally
        .spreads
        .iter()
        .find(|s| s.name == "caption.start_ms")
        .expect("caption.start_ms spread recorded");
    let first_ms = tally
        .spreads
        .iter()
        .find(|s| s.name == "caption.first_ms")
        .expect("caption.first_ms spread recorded");

    assert!(lag.n > 0, "caption.lag_ms must have samples");
    assert!(
        lag.p99 <= CAPTION_P99_BUDGET_MS,
        "caption.lag_ms p99 {} exceeded {} ms",
        lag.p99,
        CAPTION_P99_BUDGET_MS
    );
    assert_eq!(start_ms.n, 1, "caption.start_ms recorded once per recording");
    assert_eq!(first_ms.n, 1, "caption.first_ms recorded once per recording");
    assert!(
        first_ms.most <= start_ms.most,
        "first_ms ({}) must not exceed start_ms ({})",
        first_ms.most,
        start_ms.most
    );
    let first_word_events = app.seen.of("recording.first_word");
    assert_eq!(first_word_events.len(), 1, "recording.first_word logged once");
    assert!(asr.words_emitted.load(Ordering::Relaxed) >= 20);

    let heard = query_listen(&app, &rec_id, 0).await;
    assert!(heard.len() >= (BENCH_BLOCKS - 4) * BLOCK, "playback samples={}", heard.len());
    let playback_dbfs = rms_dbfs(&heard);
    assert!(
        playback_dbfs > -30.0,
        "decrypted playback audio should preserve speech level, got {playback_dbfs:.2} dBFS"
    );
    assert_eq!(wav_header(BLOCK as u32).len(), WAV_HEADER_BYTES);
}

/// Real WAV containing quiet speech (-56 dBFS on -72 dBFS room noise) passes through the adaptive
/// silence gate to live ASR without losing speech blocks.
#[tokio::test(start_paused = true)]
async fn quiet_speech_wav_passes_adaptive_gate_end_to_end() {
    let _guard = hub::STORE.lock().await;
    hub::nobody();
    let dir = tempfile::tempdir().expect("tempdir");

    let lead_noise = noise_samples(RATE as u32, 20 * BLOCK, QUIET_FLOOR_DBFS, 11);
    let quiet_voice = speech_samples(
        RATE as u32,
        (GATE_BLOCKS - 20) * BLOCK,
        QUIET_SPEECH_DBFS,
        QUIET_FLOOR_DBFS,
    );
    let combined = [lead_noise, quiet_voice].concat();
    let wav_path = dir.path().join("quiet-speech.wav");
    write_pcm16_wav(&wav_path, RATE as u32, 1, &combined);
    let blocks = decode_wav_blocks(&wav_path);

    let asr = WavAsrStats::default();
    let mut app = start_wav_app(dir.path(), blocks, asr.clone()).await;
    let _rec_id = run_wav_recording(&mut app).await;

    let voiced = asr.voiced_blocks_received.load(Ordering::Relaxed);
    assert!(
        voiced >= 60,
        "adaptive silence gate must forward quiet -56 dBFS speech, only received {voiced} voiced blocks"
    );
    assert!(asr.words_emitted.load(Ordering::Relaxed) >= 60);
}

/// Real WAV containing constant -45 dBFS room/HVAC noise with no speech causes the adaptive
/// silence gate to close and stop sending audio to live ASR.
#[tokio::test(start_paused = true)]
async fn steady_noise_wav_closes_adaptive_gate_end_to_end() {
    let _guard = hub::STORE.lock().await;
    hub::nobody();
    let dir = tempfile::tempdir().expect("tempdir");

    let steady = noise_samples(RATE as u32, GATE_BLOCKS * BLOCK, STEADY_NOISE_DBFS, 29);
    let wav_path = dir.path().join("steady-noise.wav");
    write_pcm16_wav(&wav_path, RATE as u32, 1, &steady);
    let blocks = decode_wav_blocks(&wav_path);
    let total_blocks = blocks.len();

    let asr = WavAsrStats::default();
    let mut app = start_wav_app(dir.path(), blocks, asr.clone()).await;
    let _rec_id = run_wav_recording(&mut app).await;

    let sent = asr.audio_blocks_received.load(Ordering::Relaxed);
    assert!(
        sent < total_blocks / 2,
        "adaptive silence gate should close on steady -45 dBFS noise: sent {sent} of {total_blocks}"
    );
}

/// 48 kHz 6-channel WAV with speech on only channel 0 preserves full vocal level through
/// power-weighted `Downmix` and delivers captions without multi-channel attenuation.
#[tokio::test(start_paused = true)]
async fn multichannel_single_active_mic_wav_preserves_level_through_downmix() {
    let _guard = hub::STORE.lock().await;
    hub::nobody();
    let dir = tempfile::tempdir().expect("tempdir");

    let total_48k = (WAV_48K_HZ as usize * BENCH_BLOCKS) / 10;
    let mono_speech = speech_samples(WAV_48K_HZ, total_48k, NORMAL_SPEECH_DBFS, QUIET_FLOOR_DBFS);
    let mono_wav = dir.path().join("mono.wav");
    write_pcm16_wav(&mono_wav, WAV_48K_HZ, 1, &mono_speech);
    let mono_blocks = decode_wav_blocks(&mono_wav);

    let mut interleaved = vec![0i16; total_48k * SIX_CH];
    for (frame, &sample) in mono_speech.iter().enumerate() {
        interleaved[frame * SIX_CH] = sample;
    }
    let multi_blocks = decode_multichannel_wav_via_downmix(&interleaved, SIX_CH, WAV_48K_HZ);
    assert!(multi_blocks.len() >= BENCH_BLOCKS - 4);

    let start = multi_blocks.len() / 4;
    let end = (multi_blocks.len() * 3) / 4;
    let mono_slice: Vec<i16> =
        mono_blocks[start..end].iter().flat_map(|b| b.pcm.iter().copied()).collect();
    let multi_slice: Vec<i16> =
        multi_blocks[start..end].iter().flat_map(|b| b.pcm.iter().copied()).collect();
    let mono_db = rms_dbfs(&mono_slice);
    let multi_db = rms_dbfs(&multi_slice);
    assert!(
        (mono_db - multi_db).abs() <= DOWNMIX_TOLERANCE_DB,
        "6-ch single-mic downmix drifted from mono: mono={mono_db:.2} dBFS, multi={multi_db:.2} dBFS"
    );

    let asr = WavAsrStats::default();
    let mut app = start_wav_app(dir.path(), multi_blocks, asr.clone()).await;
    let _rec_id = run_wav_recording(&mut app).await;

    assert!(asr.words_emitted.load(Ordering::Relaxed) >= 20);
}
