//! One bounded, local ZIP per export. Only a receipt crosses into the webview.

mod timeline;

use super::work::DIAGNOSE_LOG_FILES;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use time::OffsetDateTime;
use timeline::Timeline;
pub use timeline::{DiagnosticKind, DiagnosticMoment, DiagnosticPreview};
use ts_rs::TS;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipArchive, ZipWriter};

/// The two newest slots of the application logger, in chronological rotation order.
const LOG_NAMES: [&str; DIAGNOSE_LOG_FILES] = ["zutalk.1.jsonl", "zutalk.jsonl"];
/// Bounds the summary and six preview rows on restart. The timeline itself stays on disk.
const REPORT_MAX_BYTES: u64 = 4096;
/// Fast deflate keeps this sequential disk job short even at the rotation limit.
const FAST_DEFLATE: i64 = 1;

/// Observed events only. The first and last timestamps do not guarantee continuous coverage.
#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[ts(export)]
pub struct DiagnosticReport {
    #[ts(type = "number")]
    pub created_ms: u64,
    pub log_files: u32,
    #[ts(type = "number | null")]
    pub first_ms: Option<u64>,
    #[ts(type = "number | null")]
    pub last_ms: Option<u64>,
    pub events: u32,
    pub skipped: u32,
    pub incomplete: bool,
    pub link_changes: u32,
    pub caption_gaps: u32,
    pub refine_failures: u32,
    pub timeline: Option<DiagnosticPreview>,
}

/// A single verified export, with no local directory or conversation identifiers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct DiagnosticFile {
    pub name: String,
    #[ts(type = "number")]
    pub bytes: u64,
    pub report: DiagnosticReport,
}

/// State shared by Settings and the health overlay, including after a view is reopened.
#[derive(Clone, Default, Debug, PartialEq, Eq, Serialize, TS)]
#[serde(tag = "is")]
#[ts(export)]
pub enum Diagnostics {
    #[default]
    Idle,
    Preparing,
    Ready {
        file: DiagnosticFile,
    },
    Failed,
}

fn timestamp(ms: u64) -> io::Result<OffsetDateTime> {
    OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000).map_err(io::Error::other)
}

fn name(stamp: u64) -> io::Result<String> {
    let date = timestamp(stamp)?;
    Ok(format!(
        "ZuTalk-{:04}{:02}{:02}-{:02}{:02}{:02}-{:03}Z.zip",
        date.year(),
        u8::from(date.month()),
        date.day(),
        date.hour(),
        date.minute(),
        date.second(),
        date.millisecond()
    ))
}

fn directory(path: &Path) -> io::Result<()> {
    if !path.symlink_metadata()?.is_dir() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(())
}

fn archive_path(data: &Path, stamp: u64) -> io::Result<PathBuf> {
    let base = data.join("diagnose");
    directory(&base)?;
    let dir = base.join(stamp.to_string());
    directory(&dir)?;
    let path = dir.join(name(stamp)?);
    if !path.symlink_metadata()?.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(path)
}

impl DiagnosticFile {
    /// Resolve only this published ZIP. Reject stale requests and files moved or replaced by links.
    pub fn resolve(&self, data: &Path, stamp: u64) -> io::Result<PathBuf> {
        if stamp != self.report.created_ms || name(stamp)? != self.name {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let path = archive_path(data, stamp)?;
        if path.metadata()?.len() != self.bytes {
            return Err(io::ErrorKind::InvalidData.into());
        }
        Ok(path)
    }
}

pub(crate) fn restore(data: &Path) -> io::Result<Diagnostics> {
    let base = data.join("diagnose");
    match directory(&base) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Diagnostics::Idle),
        other => other?,
    }
    let mut newest = None;
    for entry in fs::read_dir(&base)? {
        let entry = entry?;
        if entry.file_type()?.is_dir()
            && let Some(stamp) = entry.file_name().to_str().and_then(|s| s.parse::<u64>().ok())
        {
            newest = newest.max(Some(stamp));
        }
    }
    let Some(stamp) = newest else { return Ok(Diagnostics::Idle) };
    let path = match archive_path(data, stamp) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Diagnostics::Idle),
        other => other?,
    };
    let input = File::open(path)?;
    let bytes = input.metadata()?.len();
    let mut zip = ZipArchive::new(BufReader::new(input))?;
    let mut report_file = zip.by_name("report.json")?;
    if report_file.size() > REPORT_MAX_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let report: DiagnosticReport =
        serde_json::from_reader((&mut report_file).take(REPORT_MAX_BYTES))?;
    if report.created_ms != stamp
        || report.first_ms.is_some_and(|ms| timestamp(ms).is_err())
        || report.last_ms.is_some_and(|ms| timestamp(ms).is_err())
        || report.first_ms > report.last_ms
        || report.timeline.as_ref().is_some_and(|preview| !preview.valid())
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Diagnostics::Ready { file: DiagnosticFile { name: name(stamp)?, bytes, report } })
}

#[derive(Default, Serialize)]
struct ArchiveReport {
    #[serde(flatten)]
    summary: DiagnosticReport,
    latest: Latest,
    #[serde(skip)]
    timeline: Timeline,
}

#[derive(Default, Serialize)]
struct Latest {
    link_warning: Option<Incident>,
    caption_gap: Option<Incident>,
    refine_failure: Option<Incident>,
}

#[derive(Serialize)]
struct Incident {
    t_ms: u64,
    why: Option<String>,
}

fn sanitize_file_field(value: &str) -> String {
    let normalized = value.replace('\\', "/");
    let suspicious = normalized.starts_with('/')
        || normalized.as_bytes().get(1) == Some(&b':')
        || normalized.contains("/Users/")
        || normalized.contains("/home/")
        || normalized.contains("Users/")
        || normalized.contains("home/")
        || normalized.contains("..");
    if !suspicious {
        return normalized;
    }
    let segments: Vec<&str> = normalized.split('/').filter(|p| !p.is_empty()).collect();
    let trimmed = match segments.as_slice() {
        [.., root, _user, leaf]
            if root.eq_ignore_ascii_case("users") || root.eq_ignore_ascii_case("home") =>
        {
            (*leaf).to_owned()
        }
        [.., parent, leaf] => format!("{parent}/{leaf}"),
        [leaf] => (*leaf).to_owned(),
        [] => String::new(),
    };
    if !trimmed.is_empty() && zutalk_log::is_plain(&trimmed) { trimmed } else { "!".to_owned() }
}

fn sanitize_string_field(key: &str, value: &str) -> Option<String> {
    if key == "file" {
        return Some(sanitize_file_field(value));
    }
    if value.starts_with("did:")
        || value.starts_with('/')
        || value.as_bytes().get(1) == Some(&b':')
        || value.contains("/Users/")
        || value.contains("/home/")
    {
        return Some("!".to_owned());
    }
    if key == "component" {
        return (!value.contains('/') && zutalk_log::is_plain(value)).then(|| value.to_owned());
    }
    Some(value.to_owned())
}

impl ArchiveReport {
    fn observe(&mut self, row: &[u8]) -> Option<serde_json::Map<String, Value>> {
        let Value::Object(mut fields) = serde_json::from_slice(row).ok()? else { return None };
        let ms = fields.get("t_ms")?.as_u64()?;
        let at = timestamp(ms).ok()?;
        let event = fields.get("event")?.as_str()?.to_owned();
        if !zutalk_log::is_code(&event)
            || !fields.get("seq").is_some_and(Value::is_u64)
            || !fields.get("component").is_some_and(Value::is_string)
            || !matches!(
                fields.get("level").and_then(Value::as_str),
                Some("info" | "debug" | "warn" | "error")
            )
            || !fields.iter().all(|(key, val)| {
                zutalk_log::is_plain(key)
                    && match val {
                        Value::Bool(_) | Value::Number(_) => true,
                        Value::String(s) => zutalk_log::is_plain(s) || s == "!",
                        _ => false,
                    }
            })
        {
            return None;
        }
        for (key, val) in fields.iter_mut() {
            if let Value::String(text) = val {
                let cleaned = sanitize_string_field(key, text)?;
                *text = cleaned;
            }
        }
        self.timeline.observe(&event, ms, at, &fields);
        let summary = &mut self.summary;
        summary.first_ms = Some(summary.first_ms.map_or(ms, |first| first.min(ms)));
        summary.last_ms = Some(summary.last_ms.map_or(ms, |last| last.max(ms)));
        summary.events += 1;
        let record = |latest: &mut Option<Incident>| {
            if latest.as_ref().is_none_or(|last| last.t_ms <= ms) {
                let why = fields
                    .get("why")
                    .and_then(Value::as_str)
                    .filter(|why| !why.is_empty() && *why != "!")
                    .map(str::to_owned);
                *latest = Some(Incident { t_ms: ms, why });
            }
        };
        match event.as_str() {
            "lane.link" => {
                summary.link_changes += 1;
                if fields.get("level").and_then(Value::as_str) == Some("warn") {
                    record(&mut self.latest.link_warning);
                }
            }
            "lane.gap" => {
                summary.caption_gaps += 1;
                record(&mut self.latest.caption_gap);
            }
            "refine.state" if fields.get("to").and_then(Value::as_str) == Some("Failed") => {
                summary.refine_failures += 1;
                record(&mut self.latest.refine_failure);
            }
            "log.lost" => summary.incomplete = true,
            _ => {}
        }
        Some(fields)
    }
}

fn log_bytes(path: &Path, report: &mut ArchiveReport) -> io::Result<Vec<u8>> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut data = Vec::new();
    File::open(path)?.take(zutalk_log::LOG_FILE_BYTES).read_to_end(&mut data)?;
    report.summary.incomplete |= meta.len() > zutalk_log::LOG_FILE_BYTES;
    let mut valid = Vec::new();
    for line in data.split_inclusive(|&byte| byte == b'\n') {
        if line.ends_with(b"\n")
            && let Some(fields) = report.observe(line)
        {
            serde_json::to_writer(&mut valid, &fields)?;
            valid.push(b'\n');
        } else {
            report.summary.incomplete = true;
            report.summary.skipped += 1;
            report.timeline.discontinuity();
        }
    }
    Ok(valid)
}

pub(super) fn write(
    tmp: &Path,
    stamp: u64,
    logs: &Path,
    snapshots: [(&str, Vec<u8>); 4],
) -> io::Result<DiagnosticFile> {
    let filename = name(stamp)?;
    let out = File::create_new(tmp.join(&filename))?;
    let (mut output, summary) = write_archive(BufWriter::new(out), stamp, logs, snapshots)?;
    output.flush()?;
    let bytes = output.get_ref().metadata()?.len();
    Ok(DiagnosticFile { name: filename, bytes, report: summary })
}

/// Builds the exact same audited diagnostics ZIP in memory for one-click feedback upload.
pub(super) fn build_bytes(
    stamp: u64,
    logs: &Path,
    snapshots: [(&str, Vec<u8>); 4],
) -> io::Result<Vec<u8>> {
    let (cursor, _) = write_archive(io::Cursor::new(Vec::new()), stamp, logs, snapshots)?;
    Ok(cursor.into_inner())
}

fn write_archive<W: Write + io::Seek>(
    sink: W,
    stamp: u64,
    logs: &Path,
    snapshots: [(&str, Vec<u8>); 4],
) -> io::Result<(W, DiagnosticReport)> {
    let mut report = ArchiveReport::default();
    report.summary.created_ms = stamp;
    report.summary.incomplete = !zutalk_log::flush(zutalk_log::LOG_FLUSH_WAIT_MS);
    let mut writer = ZipWriter::new(sink);
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(FAST_DEFLATE))
        .unix_permissions(0o600);
    for (key, bytes) in snapshots {
        writer.start_file(key, options)?;
        writer.write_all(&bytes)?;
    }
    match directory(logs) {
        Ok(()) => {
            for key in LOG_NAMES {
                match log_bytes(&logs.join(key), &mut report) {
                    Ok(data) if !data.is_empty() => {
                        writer.start_file(format!("logs/{key}"), options)?;
                        writer.write_all(&data)?;
                        report.summary.log_files += 1;
                    }
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(_) => report.summary.incomplete = true,
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(_) => report.summary.incomplete = true,
    }
    let (index, preview) = std::mem::take(&mut report.timeline).finish(report.summary.incomplete);
    report.summary.timeline = Some(preview);
    writer.start_file("timeline.json", options)?;
    serde_json::to_writer_pretty(&mut writer, &index)?;
    writer.start_file("report.json", options)?;
    serde_json::to_writer_pretty(&mut writer, &report)?;
    let finished = writer.finish()?;
    Ok((finished, report.summary))
}
