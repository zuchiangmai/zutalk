//! Device-only title inference. Model installation is the sole network operation.

use crate::knowledge::title_excerpt::TitleExcerpt;
use crate::record::shelf::ContentTag;
use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::fs;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;
use ts_rs::TS;

/// Lifecycle of the optional, device-wide title model.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug, Serialize, Deserialize, TS)]
#[ts(export)]
pub enum TitleModelStatus {
    #[default]
    Unsupported,
    Missing,
    Downloading,
    Ready,
    Manual,
    Failed,
}

/// Only an explicit download action may retrieve public model files.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ModelAction {
    Inspect,
    Download,
    Remove,
    Automatic(bool),
}

/// Title candidates and tags from the selected transcript version.
pub struct GeneratedMeta {
    pub titles: Vec<String>,
    pub tags: Vec<ContentTag>,
}

/// A local inference port. It receives no account, audio handle or network client.
pub trait LocalTitles: Send + Sync {
    /// Bytes written across all assets in this download. Installation is a separate result.
    fn downloaded_bytes(&self) -> u32 {
        0
    }

    fn manage(
        &self,
        action: ModelAction,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<TitleModelStatus, &'static str>>;
    fn generate(&self, sample: TitleExcerpt) -> BoxFuture<'_, Result<GeneratedMeta, &'static str>>;
}

const REVISION: &str = "73e3e38d981303bc594367cd910ea6eb48349da8";
const FAILED: &str = "titles.failed";
const UNAVAILABLE: &str = "titles.unavailable";
const CANCELLED: &str = "titles.cancelled";
/// Bound any helper response independently of the helper's own generation limit.
const MAX_REPLY_BYTES: u64 = 2048;
/// Recheck thermal and memory pressure during generation.
const PRESSURE_CHECK_MS: u64 = 150;
/// Allow a slow network to fetch the weights while bounding a hung installation.
const MAX_DOWNLOAD_MS: u64 = 1_800_000;
/// Bound local conversion of the vocabulary before the download is installed.
const PACK_TIMEOUT_MS: u64 = 30_000;
const PACKED_TABLE: &str = "tokenizer.bin";
/// The pinned tokenizer contains 303,030 little-endian word IDs and a 110-byte pattern.
const PACKED_BYTES: u64 = 1_212_230;

struct Asset {
    name: &'static str,
    size: u64,
    digest: &'static str,
}

const ASSETS: &[Asset] = &[
    Asset {
        name: "config.json",
        size: 937,
        digest: "15d3ac26c043ae477273ed5802ee0f0b33bb14f18c9d3dd70910c02d906e3f1f",
    },
    Asset {
        name: "tokenizer.json",
        size: 11_422_654,
        digest: "aeb13307a71acd8fe81861d94ad54ab689df773318809eed3cbe794b4492dae4",
    },
    Asset {
        name: "model.safetensors",
        size: 335_450_584,
        digest: "392e8d466d56100ada00eb82031fb854297fc9e389b7d303eba3af114e87bce2",
    },
];

/// One versioned model shared by local profiles, outside recordings and exports.
pub struct Qwen {
    root: PathBuf,
    helper: PathBuf,
    available: fn() -> bool,
    downloaded: AtomicU32,
}

impl Qwen {
    /// The executable is resolved by the shell and cannot be set by a UI command.
    pub fn new(data: &Path, helper: PathBuf, available: fn() -> bool) -> Self {
        Self {
            root: data.join("models").join(format!("qwen3-0.6b-4bit-{REVISION}")),
            helper,
            available,
            downloaded: AtomicU32::new(0),
        }
    }

    async fn inspect(&self) -> Result<TitleModelStatus, &'static str> {
        if !fs::try_exists(&self.root).await.map_err(|_| FAILED)? {
            return Ok(TitleModelStatus::Missing);
        }
        for asset in ASSETS {
            let (name, size) = if asset.name == "tokenizer.json" {
                (PACKED_TABLE, PACKED_BYTES)
            } else {
                (asset.name, asset.size)
            };
            let stat = fs::symlink_metadata(self.root.join(name)).await.map_err(|_| FAILED)?;
            if !stat.is_file() || stat.len() != size {
                return Err(FAILED);
            }
        }
        let automatic = fs::try_exists(self.root.join("automatic")).await.map_err(|_| FAILED)?;
        Ok(if automatic { TitleModelStatus::Ready } else { TitleModelStatus::Manual })
    }

    async fn download(&self, stage: &Path) -> Result<(), &'static str> {
        let client = crate::rt::http::client().map_err(|_| FAILED)?;
        fs::create_dir_all(stage).await.map_err(|_| FAILED)?;
        for asset in ASSETS {
            let url = format!(
                "https://huggingface.co/mlx-community/Qwen3-0.6B-4bit/resolve/{REVISION}/{}",
                asset.name
            );
            let mut response = client
                .get(url)
                .timeout(Duration::from_millis(MAX_DOWNLOAD_MS))
                .send()
                .await
                .map_err(|_| FAILED)?
                .error_for_status()
                .map_err(|_| FAILED)?;
            if response.url().scheme() != "https"
                || response.content_length().is_some_and(|n| n != asset.size)
            {
                return Err(FAILED);
            }
            let mut file =
                fs::File::create_new(stage.join(asset.name)).await.map_err(|_| FAILED)?;
            let mut size = 0;
            let mut digest = Sha256::new();
            while let Some(chunk) = response.chunk().await.map_err(|_| FAILED)? {
                size += chunk.len() as u64;
                if size > asset.size {
                    return Err(FAILED);
                }
                digest.update(&chunk);
                file.write_all(&chunk).await.map_err(|_| FAILED)?;
                self.downloaded.fetch_add(chunk.len() as u32, Ordering::Relaxed);
            }
            let actual: String =
                digest.finalize().iter().map(|byte| format!("{byte:02x}")).collect();
            if size != asset.size || actual != asset.digest {
                return Err(FAILED);
            }
            file.flush().await.map_err(|_| FAILED)?;
            file.sync_all().await.map_err(|_| FAILED)?;
        }
        let packed = fs::File::create_new(stage.join(PACKED_TABLE)).await.map_err(|_| FAILED)?;
        let mut pack = Command::new(&self.helper);
        pack.arg("--pack")
            .arg(stage)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(packed.into_std().await)
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let status = tokio::time::timeout(Duration::from_millis(PACK_TIMEOUT_MS), pack.status())
            .await
            .map_err(|_| FAILED)?
            .map_err(|_| FAILED)?;
        if !status.success()
            || fs::metadata(stage.join(PACKED_TABLE)).await.map_err(|_| FAILED)?.len()
                != PACKED_BYTES
        {
            return Err(FAILED);
        }
        fs::remove_file(stage.join("tokenizer.json")).await.map_err(|_| FAILED)
    }

    async fn infer(&self, sample: TitleExcerpt) -> Result<GeneratedMeta, &'static str> {
        if !(self.available)() {
            return Err("titles.busy");
        }
        if !matches!(self.inspect().await?, TitleModelStatus::Ready | TitleModelStatus::Manual) {
            return Err(UNAVAILABLE);
        }
        let input = serde_json::to_vec(
            &serde_json::json!({"text":sample.model_text(),"language":sample.language}),
        )
        .map_err(|_| FAILED)?;
        let mut child = Command::new(&self.helper)
            .arg(&self.root)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|_| UNAVAILABLE)?;
        let mut stdin = child.stdin.take().ok_or(FAILED)?;
        stdin.write_all(&input).await.map_err(|_| FAILED)?;
        drop(stdin);
        let mut buf = Vec::new();
        let mut stdout = child.stdout.take().ok_or(FAILED)?.take(MAX_REPLY_BYTES + 1);
        {
            let read = async {
                stdout.read_to_end(&mut buf).await.map_err(|_| FAILED)?;
                if buf.len() as u64 > MAX_REPLY_BYTES
                    || !child.wait().await.map_err(|_| FAILED)?.success()
                {
                    return Err(FAILED);
                }
                Ok(())
            };
            tokio::pin!(read);
            loop {
                tokio::select! {
                    result = &mut read => {result?;break;}
                    () = tokio::time::sleep(Duration::from_millis(PRESSURE_CHECK_MS)) => {
                        if !(self.available)() { return Err("titles.busy"); }
                    }
                }
            }
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Reply {
            title: String,
        }
        let reply: Reply = serde_json::from_slice(&buf).map_err(|_| FAILED)?;
        let title = sample.validated_title(&reply.title).ok_or("titles.empty")?;
        Ok(GeneratedMeta { titles: vec![title], tags: sample.tags })
    }
}

async fn remove_pack(path: &Path) -> Result<(), &'static str> {
    match fs::remove_dir_all(path).await {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err(FAILED),
    }
}

impl LocalTitles for Qwen {
    fn downloaded_bytes(&self) -> u32 {
        self.downloaded.load(Ordering::Relaxed)
    }

    fn manage(
        &self,
        action: ModelAction,
        cancel: CancellationToken,
    ) -> BoxFuture<'_, Result<TitleModelStatus, &'static str>> {
        Box::pin(async move {
            let stage = self.root.with_file_name(format!("qwen3-{REVISION}.partial"));
            match action {
                ModelAction::Inspect => {
                    remove_pack(&stage).await?;
                }
                ModelAction::Download => {
                    self.downloaded.store(0, Ordering::Relaxed);
                    remove_pack(&stage).await?;
                    let result = tokio::select! {
                        biased;
                        () = cancel.cancelled() => Err(CANCELLED),
                        result = self.download(&stage) => result,
                    };
                    let installed = async {
                        result?;
                        if cancel.is_cancelled() {
                            return Err(CANCELLED);
                        }
                        remove_pack(&self.root).await?;
                        fs::rename(&stage, &self.root).await.map_err(|_| FAILED)
                    }
                    .await;
                    if let Err(code) = installed {
                        remove_pack(&stage).await?;
                        return Err(code);
                    }
                }
                ModelAction::Remove => {
                    remove_pack(&stage).await?;
                    remove_pack(&self.root).await?;
                }
                ModelAction::Automatic(enabled) => {
                    let automatic = self.root.join("automatic");
                    if enabled {
                        fs::write(automatic, []).await.map_err(|_| FAILED)?;
                    } else if fs::try_exists(&automatic).await.map_err(|_| FAILED)? {
                        fs::remove_file(automatic).await.map_err(|_| FAILED)?;
                    }
                }
            }
            self.inspect().await
        })
    }

    fn generate(&self, sample: TitleExcerpt) -> BoxFuture<'_, Result<GeneratedMeta, &'static str>> {
        Box::pin(self.infer(sample))
    }
}
