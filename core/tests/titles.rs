//! Offline title lifecycle, disclosure boundaries and stale-result handling.

use crate::hub::{App, STORE, config, local_shelf, nobody};
use futures_util::future::BoxFuture;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use wiremock::MockServer;
use zutalk_core::ai::titles::{GeneratedMeta, LocalTitles, ModelAction, Qwen, TitleModelStatus};
use zutalk_core::app::hub::Config;
use zutalk_core::app::proto::{Change, Command, Query, QueryValue, TitleBy};
use zutalk_core::id::keys;
use zutalk_core::knowledge::title_excerpt::TitleExcerpt;
use zutalk_core::live::lines::Line;
use zutalk_core::record::shelf::{About, LINE, RECORDING, Said};

const NOW: i64 = 1_800_000_000_000;
const ID: &str = "19a00000001titleone";
const OTHER: &str = "19a00000002titletwo";
const THIRD: &str = "19a00000003titlethree";

fn seed(data: &Path, id: &str) {
    let shelf = local_shelf(data);
    let about = About {
        started: NOW,
        length_ms: 30_000,
        spoken: vec!["zh".into()],
        shown: vec!["zh".into()],
        source: "mic".into(),
        take: 1,
        ..About::default()
    };
    shelf.put(id, RECORDING, &[(id.into(), Some(about))], NOW).unwrap();
    for (i, s) in [
        "编号 AB-4391，今天讨论双语字幕延迟问题。",
        "同声传译需要降低字幕延迟，检查麦克风回声。",
        "记录字幕延迟以便后续对比。",
    ]
    .iter()
    .enumerate()
    {
        let said = Said {
            line: Line {
                t0: i as u32 * 1000,
                t1: i as u32 * 1000 + 950,
                speaker: "private-speaker".into(),
                language: "zh".into(),
                text: s.to_string(),
                translations: std::collections::BTreeMap::from([(
                    "en".into(),
                    "private translation".into(),
                )]),
                ..Line::default()
            },
            via: Default::default(),
        };
        shelf.put(id, LINE, &[(format!("{id}.1.{i:05}"), Some(said))], NOW + i as i64 + 1).unwrap();
    }
}

#[derive(Default)]
struct Controlled {
    downloaded: AtomicU32,
    calls: AtomicUsize,
    started: Notify,
    release: Notify,
}

impl LocalTitles for Controlled {
    fn downloaded_bytes(&self) -> u32 {
        self.downloaded.load(Ordering::Relaxed)
    }

    fn manage(
        &self,
        action: ModelAction,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<TitleModelStatus, &'static str>> {
        Box::pin(async move {
            match action {
                ModelAction::Automatic(false) => Ok(TitleModelStatus::Manual),
                ModelAction::Remove => Ok(TitleModelStatus::Missing),
                ModelAction::Download => {
                    cancel.cancelled().await;
                    Err("titles.cancelled")
                }
                _ => Ok(TitleModelStatus::Ready),
            }
        })
    }
    fn generate(&self, sample: TitleExcerpt) -> BoxFuture<'_, Result<GeneratedMeta, &'static str>> {
        Box::pin(async move {
            assert!(sample.text.contains("字幕"));
            assert!(!sample.text.contains("private"));
            assert!(!sample.text.contains("4391"));
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.started.notify_one();
            self.release.notified().await;
            Ok(GeneratedMeta { titles: vec!["双语字幕延迟优化".into()], tags: sample.tags })
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn no_model_never_requests_a_title_even_with_cloud_credentials() {
    let _store = STORE.lock().await;
    nobody();
    keys::set("openrouter", Some(b"or-own-test-key")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    seed(dir.path(), ID);
    let remote = MockServer::start().await;
    let mut app = App::with(Config { openrouter: remote.uri(), ..config(dir.path()) });
    app.wait_library(|rows| rows.len() == 1).await;
    app.send(Command::GenerateTitle { id: ID.into() });
    app.notice("titles.unavailable").await;
    assert!(remote.received_requests().await.unwrap().is_empty());
    assert_eq!(app.recording(ID).await.unwrap().row.title_by, TitleBy::None);
}

#[tokio::test(flavor = "multi_thread")]
async fn local_titles_are_bounded_cancelable_and_cannot_overwrite_newer_edits() {
    let _store = STORE.lock().await;
    nobody();
    let dir = tempfile::tempdir().unwrap();
    for id in [ID, OTHER, THIRD] {
        seed(dir.path(), id);
    }
    let model = Arc::new(Controlled::default());
    let mut app = App::with(Config { title_model: Some(model.clone()), ..config(dir.path()) });
    app.wait_library(|rows| rows.len() == 3).await;
    app.until(|state| state.title_model == TitleModelStatus::Ready).await;
    let generate = |id: &str| Command::GenerateTitle { id: id.into() };
    app.send(generate(ID));
    model.started.notified().await;
    app.wait_progress(|p| p.title.as_ref().is_some_and(|v| v.id == ID)).await;
    assert!(matches!(app.query(Query::Topics).await.unwrap().value, QueryValue::Topics(_)));
    app.send(generate(OTHER));
    app.send(generate(THIRD));
    app.notice("titles.busy").await;
    assert_eq!(model.calls.load(Ordering::SeqCst), 1);
    app.send(Command::Change {
        id: ID.into(), change: Change::Title { text: "手写标题".into() }
    });
    app.wait_recording(ID, |r| r.is_some_and(|r| r.row.title_by == TitleBy::Hand)).await;
    model.release.notify_one();
    app.notice("titles.stale").await;
    model.started.notified().await;
    app.send(Command::Remove { id: OTHER.into() });
    app.wait_progress(|p| p.title.is_none()).await;
    app.wait_library(|rows| rows.len() == 2).await;
    assert!(app.recording(OTHER).await.is_none());
    assert!(app.recording(ID).await.unwrap().title_candidates.is_empty());
    app.send(generate(ID));
    model.started.notified().await;
    model.release.notify_one();
    let v = app
        .wait_recording(ID, |v| v.is_some_and(|r| !r.title_candidates.is_empty()))
        .await
        .unwrap();
    assert_eq!(v.row.title, "手写标题");
    assert_eq!(v.title_candidates[0].text, "双语字幕延迟优化");
    assert!(!v.row.tags.is_empty());
    app.send(generate(THIRD));
    model.started.notified().await;
    app.send(Command::Start);
    app.session(|s| s.is_some()).await;
    app.wait_progress(|p| p.title.is_none()).await;
    app.send(generate(THIRD));
    app.notice("titles.busy").await;
    app.send(Command::Stop);
    app.session(|s| s.is_none()).await;
    assert_eq!(app.recording(THIRD).await.unwrap().row.title_by, TitleBy::None);
    let logs = format!("{:?}", app.seen.all());
    for sentinel in ["手写标题", "双语字幕", "private-speaker", "4391"] {
        assert!(!logs.contains(sentinel));
    }
    assert_eq!(app.seen.refused(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn model_controls_work_without_an_account_and_cancel_does_not_enable_download() {
    let _store = STORE.lock().await;
    nobody();
    let dir = tempfile::tempdir().unwrap();
    let model = Arc::new(Controlled::default());
    let mut app = App::with(Config { title_model: Some(model.clone()), ..config(dir.path()) });
    app.wait_library(|rows| rows.is_empty()).await;
    app.until(|s| s.title_model == TitleModelStatus::Ready).await;
    app.send(Command::SetAutoTitles { enabled: false });
    app.until(|s| s.title_model == TitleModelStatus::Manual).await;
    app.send(Command::RemoveTitleModel);
    app.until(|s| s.title_model == TitleModelStatus::Missing).await;
    app.send(Command::DownloadTitleModel);
    let starting = app.until(|s| s.title_model == TitleModelStatus::Downloading).await;
    assert_eq!(starting.title_download_bytes, Some(0));
    for bytes in [11_423_591, 346_874_175] {
        model.downloaded.store(bytes, Ordering::Relaxed);
        let progress = app.until(|s| s.title_download_bytes == Some(bytes)).await;
        assert_eq!(progress.title_model, TitleModelStatus::Downloading);
    }
    app.send(Command::CancelTitleDownload);
    let stopped = app.until(|s| s.title_model == TitleModelStatus::Missing).await;
    assert!(serde_json::to_value(stopped).unwrap().get("title_download_bytes").is_none());
    model.downloaded.store(0, Ordering::Relaxed);
    app.send(Command::DownloadTitleModel);
    let retry = app.until(|s| s.title_model == TitleModelStatus::Downloading).await;
    assert_eq!(retry.title_download_bytes, Some(0));
    app.send(Command::CancelTitleDownload);
    app.until(|s| s.title_model == TitleModelStatus::Missing).await;
}

#[tokio::test]
async fn partial_or_corrupt_model_never_activates() {
    let dir = tempfile::tempdir().unwrap();
    let qwen = Qwen::new(dir.path(), dir.path().join("absent"), || true);
    let token = CancellationToken::new();
    assert_eq!(
        qwen.manage(ModelAction::Inspect, token.clone()).await,
        Ok(TitleModelStatus::Missing)
    );
    token.cancel();
    assert_eq!(qwen.manage(ModelAction::Download, token).await, Err("titles.cancelled"));
    assert_eq!(
        qwen.manage(ModelAction::Inspect, CancellationToken::new()).await,
        Ok(TitleModelStatus::Missing)
    );
    let sample = TitleExcerpt { text: "双语字幕".into(), language: "zh".into(), tags: vec![] };
    assert!(matches!(qwen.generate(sample).await, Err("titles.unavailable")));
    let broken = dir.path().join("models/qwen3-0.6b-4bit-73e3e38d981303bc594367cd910ea6eb48349da8");
    std::fs::create_dir_all(&broken).unwrap();
    std::fs::write(broken.join("model.safetensors"), b"partial").unwrap();
    assert_eq!(
        qwen.manage(ModelAction::Inspect, CancellationToken::new()).await,
        Err("titles.failed")
    );
    assert_eq!(
        qwen.manage(ModelAction::Remove, CancellationToken::new()).await,
        Ok(TitleModelStatus::Missing)
    );
    assert!(!broken.exists());
}

#[tokio::test]
async fn automatic_titles_require_an_explicit_opt_in() {
    let dir = tempfile::tempdir().unwrap();
    let pack = dir.path().join("models/qwen3-0.6b-4bit-73e3e38d981303bc594367cd910ea6eb48349da8");
    std::fs::create_dir_all(&pack).unwrap();
    for (name, bytes) in
        [("config.json", 937), ("tokenizer.bin", 1_212_230), ("model.safetensors", 335_450_584)]
    {
        std::fs::File::create(pack.join(name)).unwrap().set_len(bytes).unwrap();
    }
    let fresh = || Qwen::new(dir.path(), dir.path().join("absent"), || true);
    for (action, expected) in [
        (ModelAction::Inspect, TitleModelStatus::Manual),
        (ModelAction::Automatic(true), TitleModelStatus::Ready),
        (ModelAction::Inspect, TitleModelStatus::Ready),
        (ModelAction::Automatic(false), TitleModelStatus::Manual),
        (ModelAction::Inspect, TitleModelStatus::Manual),
    ] {
        assert_eq!(fresh().manage(action, CancellationToken::new()).await, Ok(expected));
    }
}

#[tokio::test]
async fn resource_pressure_rejects_inference_before_loading_model() {
    let dir = tempfile::tempdir().unwrap();
    let model = Qwen::new(dir.path(), dir.path().join("absent"), || false);
    let sample = TitleExcerpt { text: "字幕延迟".into(), language: "zh".into(), tags: vec![] };
    assert!(matches!(model.generate(sample).await, Err("titles.busy")));
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[tokio::test(flavor = "multi_thread")]
async fn native_title_install_generate_restart_and_remove() {
    let Some(helper) = std::env::var_os("ZUTALK_TEST_TITLE_HELPER") else { return };
    let _store = STORE.lock().await;
    nobody();
    let data = tempfile::tempdir().unwrap();
    seed(data.path(), ID);
    let provider = Arc::new(Qwen::new(data.path(), helper.into(), || true));
    let token = CancellationToken::new();
    assert_eq!(
        provider.manage(ModelAction::Download, token.clone()).await,
        Ok(TitleModelStatus::Manual)
    );
    assert_eq!(provider.downloaded_bytes(), 346_874_175);
    let pack = data.path().join("models/qwen3-0.6b-4bit-73e3e38d981303bc594367cd910ea6eb48349da8");
    assert!(!pack.join("tokenizer.json").exists());
    assert_eq!(std::fs::metadata(pack.join("tokenizer.bin")).unwrap().len(), 1_212_230);
    let mut app = App::with(Config { title_model: Some(provider.clone()), ..config(data.path()) });
    app.wait_library(|rows| rows.len() == 1).await;
    app.until(|s| s.title_model == TitleModelStatus::Manual).await;
    app.send(Command::GenerateTitle { id: ID.into() });
    let view =
        app.wait_recording(ID, |v| v.is_some_and(|r| r.row.title_by == TitleBy::Ai)).await.unwrap();
    assert!(view.row.title.contains("字幕"));
    assert!(!view.row.title.contains("4391"));
    assert!(!view.row.tags.is_empty());
    assert!(!format!("{:?}", app.seen.all()).contains("字幕"));
    app.send(Command::RemoveTitleModel);
    app.until(|s| s.title_model == TitleModelStatus::Missing).await;
    assert_eq!(provider.manage(ModelAction::Inspect, token).await, Ok(TitleModelStatus::Missing));
    assert_eq!(app.recording(ID).await.unwrap().row.title, view.row.title);
}
