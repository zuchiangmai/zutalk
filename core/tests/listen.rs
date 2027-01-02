use crate::hub;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use std::fs;
use std::path::Path;
use zutalk_core::capture::clock::{BLOCK, Block};
use zutalk_core::capture::codec::named;
use zutalk_core::capture::tape::{self, reels};
use zutalk_core::id::keys;
use zutalk_core::rt::stats::Stats;
use zutalk_core::rt::supervise::Tree;
use zutalk_core::view::listen::{ListenChunk, STRETCH_MS};
use zutalk_core::view::query::{Query, QueryValue, ViewEngine};

const STRETCH_BLOCKS: usize = (STRETCH_MS / tape::BLOCK_MS) as usize;

fn engine(tapes: &Path) -> (ViewEngine, Tree) {
    let tree = Tree::root("core", Stats::new());
    let (engine, _changes) = ViewEngine::new(tree.clone(), tapes.to_path_buf());
    engine.set_source(None, None, false, true);
    (engine, tree)
}

fn first_tape(tapes: &Path, id: &str, blocks: u32) {
    let key = keys::derive("tape", id).unwrap();
    let mut writer = tape::Writer::create(&tapes.join(id), &key).unwrap();
    for n in 0..blocks {
        writer
            .append(&Block { t_ms: n * 100, pcm: vec![n as i16 + 1; BLOCK], wide: None })
            .unwrap();
    }
    writer.sync().unwrap();
}

fn tone(n: u32) -> Block {
    let pcm = (0..BLOCK)
        .map(|i| {
            let t = (n as usize * BLOCK + i) as f32 / 16_000.0;
            ((2.0 * std::f32::consts::PI * 300.0 * t).sin() * 9_000.0) as i16
        })
        .collect();
    Block { t_ms: n * 100, pcm, wide: None }
}

async fn listen(engine: &ViewEngine, id: &str, stretch: u32) -> Result<ListenChunk, &'static str> {
    match engine.query(Query::Listen { id: id.into(), stretch }).await?.value {
        QueryValue::Listen(chunk) => Ok(chunk),
        other => panic!("expected a stretch of audio, got {other:?}"),
    }
}

fn samples(chunk: &ListenChunk) -> Vec<i16> {
    let bytes = STANDARD.decode(&chunk.pcm).unwrap();
    bytes.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect()
}

#[tokio::test]
async fn listen_reads_one_stretch_at_a_time_and_ends_with_an_empty_one() {
    let _guard = hub::STORE.lock().await;
    hub::store(false);
    let dir = tempfile::tempdir().unwrap();
    let tapes = dir.path().join("tapes");
    first_tape(&tapes, "talk", 250);
    let (engine, tree) = engine(&tapes);

    let first = listen(&engine, "talk", 0).await.unwrap();
    assert_eq!((first.from_ms, first.length_ms, first.stretch), (0, 25_000, 0));
    assert_eq!(first.rate_hz, 16_000);
    let heard = samples(&first);
    assert_eq!(heard.len(), STRETCH_BLOCKS * BLOCK);
    assert!(heard[..BLOCK].iter().all(|&s| s == 1));
    assert!(heard[heard.len() - BLOCK..].iter().all(|&s| s == STRETCH_BLOCKS as i16));

    let last = listen(&engine, "talk", 2).await.unwrap();
    assert_eq!(last.from_ms, 20_000);
    let heard = samples(&last);
    assert_eq!(heard.len(), 50 * BLOCK, "the last stretch is only what is left of the tape");
    assert!(heard[..BLOCK].iter().all(|&s| s == 201));
    assert!(heard[heard.len() - BLOCK..].iter().all(|&s| s == 250));

    for past in [3, 4, u32::MAX] {
        let over = listen(&engine, "talk", past).await.unwrap();
        assert_eq!((over.from_ms, over.length_ms), (25_000, 25_000));
        assert!(over.pcm.is_empty(), "past the end is an empty stretch, never an error");
    }
    assert!(!format!("{first:?}").contains(&first.pcm), "the audio stays out of Debug");
    tree.cancel();
    tree.wait().await;
}

#[tokio::test]
async fn listen_decodes_the_second_tape_to_the_capture_clock() {
    let _guard = hub::STORE.lock().await;
    hub::store(false);
    let dir = tempfile::tempdir().unwrap();
    let tapes = dir.path().join("tapes");
    let key = keys::derive("tape", "coded").unwrap();
    let mut reel = (reels())(&tapes.join("coded"), &key, named("meeting").unwrap()).unwrap();
    for n in 0..130 {
        reel.append(&tone(n)).unwrap();
    }
    reel.sync().unwrap();
    drop(reel);
    let (engine, tree) = engine(&tapes);

    let whole = listen(&engine, "coded", 0).await.unwrap();
    assert_eq!((whole.from_ms, whole.length_ms), (0, 13_000));
    assert_eq!(samples(&whole).len(), STRETCH_BLOCKS * BLOCK);

    let tail = listen(&engine, "coded", 1).await.unwrap();
    assert_eq!(tail.from_ms, STRETCH_MS);
    let heard = samples(&tail);
    assert_eq!(heard.len(), 30 * BLOCK);
    let loud = heard.iter().filter(|s| s.unsigned_abs() > 2_000).count();
    assert!(loud > heard.len() / 3, "a seek into the middle still decodes the tone, got {loud}");
    tree.cancel();
    tree.wait().await;
}

#[tokio::test]
async fn listen_says_why_there_is_nothing_to_hear() {
    let _guard = hub::STORE.lock().await;
    hub::store(false);
    let dir = tempfile::tempdir().unwrap();
    let tapes = dir.path().join("tapes");
    fs::create_dir_all(tapes.join("text-only")).unwrap();
    first_tape(&tapes, "talk", 20);
    let (engine, tree) = engine(&tapes);

    assert_eq!(listen(&engine, "text-only", 0).await.unwrap_err(), "listen.no_audio");
    assert_eq!(listen(&engine, "never", 0).await.unwrap_err(), "listen.no_audio");
    assert_eq!(listen(&engine, "../talk", 0).await.unwrap_err(), "listen.no_audio");
    assert_eq!(listen(&engine, "", 0).await.unwrap_err(), "listen.no_audio");

    engine.set_active_recording(Some("talk".into()));
    assert_eq!(listen(&engine, "talk", 0).await.unwrap_err(), "listen.under_way");
    engine.set_active_recording(None);
    assert!(listen(&engine, "talk", 0).await.is_ok());

    let minute = tapes.join("talk").join("00000.tape");
    let sealed = fs::read(&minute).unwrap();
    fs::write(&minute, vec![0u8; sealed.len()]).unwrap();
    assert_eq!(listen(&engine, "talk", 0).await.unwrap_err(), "listen.read");
    fs::write(&minute, &sealed).unwrap();

    hub::store(false);
    assert_eq!(listen(&engine, "talk", 0).await.unwrap_err(), "keys.store");

    tape::destroy(&tapes.join("talk")).unwrap();
    assert_eq!(listen(&engine, "talk", 0).await.unwrap_err(), "listen.no_audio");

    engine.set_source(None, None, false, false);
    assert_eq!(listen(&engine, "talk", 0).await.unwrap_err(), "starting");
    tree.cancel();
    tree.wait().await;
}
