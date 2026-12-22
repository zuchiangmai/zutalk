//! Identity flows: explicit [`AuthFlow`] state machine, handle normalization, two-step QR
//! sign-in confirmation (`DECISIONS.md` #5), identity creation with handle, recovery via rotation
//! key, and offline handle caching. Secrets stay in `Zeroizing` buffers and never reach logs or
//! `State`.

use crate::capture::clock::wall_ms;
use crate::id::keys::{
    self, CREATE_WAIT_MS, Me, SIGN_IN_OFFLINE_TRIES_TIMES, SIGN_IN_WAIT_MS, SignIn,
    retry_after_seconds, sign_in_poll_ms,
};
use crate::rt::supervise::End;
use reqwest::{Client, StatusCode, header::CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::time::Duration;
use ts_rs::TS;
use zeroize::Zeroizing;
use zu::{SecretKey, did};

/// Default domain suffix appended when a person enters a short handle label (`P4.md` §3.4).
pub const DEFAULT_HANDLE_DOMAIN: &str = "zuzalu.ink";
/// Minimum byte length of a short handle label (`Recovery.dc.html`).
pub const HANDLE_MIN_BYTES: usize = 2;
/// Maximum byte length of a short handle label (`Recovery.dc.html`).
pub const HANDLE_MAX_BYTES: usize = 32;
/// Timeout for fetching a DID audit log or document from its directory.
pub const DIRECTORY_WAIT_MS: u64 = 15_000;
/// Maximum NDJSON lines plc.zuzalu.ink serves per `/export` page (`did-method-zu` `count` cap).
pub const DIRECTORY_EXPORT_PAGE_LINES: usize = 1_000;
/// Upper bound on `/export` page fetches during rotation-key lookup (1,000,000 operations).
pub const DIRECTORY_EXPORT_MAX_TIMES: usize = 1_000;

/// Explicit state machine for an in-flight identity flow (`P4.md` §3.4).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
#[serde(tag = "is")]
pub enum AuthFlow {
    #[default]
    Idle,
    Scanning {
        url: String,
        #[ts(type = "number")]
        expires_at: i64,
    },
    Confirm {
        did: String,
        handle: Option<String>,
        /// Reserved for future 6-digit verification once zu login.md specifies it (DECISIONS.md #5).
        code: Option<String>,
    },
    Confirming {
        did: String,
        handle: Option<String>,
    },
    Creating,
    Recovering,
}

impl AuthFlow {
    /// Stable state code for `identity.auth` structured log events (never carries a DID or URL).
    pub const fn code(&self) -> &'static str {
        match self {
            AuthFlow::Idle => "Idle",
            AuthFlow::Scanning { .. } => "Scanning",
            AuthFlow::Confirm { .. } => "Confirm",
            AuthFlow::Confirming { .. } => "Confirming",
            AuthFlow::Creating => "Creating",
            AuthFlow::Recovering => "Recovering",
        }
    }
}

/// Transition input for [`auth_step`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthEvent {
    BeginScan { url: String, expires_at: i64 },
    Received { did: String, handle: Option<String>, code: Option<String> },
    BeginConfirm,
    BeginCreate,
    BeginRecover,
    Completed,
    Cancelled,
    Failed,
}

/// Pure transition table for [`AuthFlow`].
pub fn auth_step(flow: &AuthFlow, event: AuthEvent) -> AuthFlow {
    match (flow, event) {
        (
            AuthFlow::Idle | AuthFlow::Scanning { .. } | AuthFlow::Confirm { .. },
            AuthEvent::BeginScan { url, expires_at },
        ) => AuthFlow::Scanning { url, expires_at },
        (AuthFlow::Scanning { .. }, AuthEvent::Received { did, handle, code }) => {
            AuthFlow::Confirm { did, handle, code }
        }
        (AuthFlow::Confirm { did, handle, .. }, AuthEvent::BeginConfirm) => {
            AuthFlow::Confirming { did: did.clone(), handle: handle.clone() }
        }
        (
            AuthFlow::Idle | AuthFlow::Scanning { .. } | AuthFlow::Confirm { .. },
            AuthEvent::BeginCreate,
        ) => AuthFlow::Creating,
        (
            AuthFlow::Idle | AuthFlow::Scanning { .. } | AuthFlow::Confirm { .. },
            AuthEvent::BeginRecover,
        ) => AuthFlow::Recovering,
        (_, AuthEvent::Completed | AuthEvent::Cancelled | AuthEvent::Failed) => AuthFlow::Idle,
        (same, _) => same.clone(),
    }
}

/// Normalizes an optional handle input:
/// - blank/whitespace -> `Ok(None)`
/// - leading `@` stripped and lowercased
/// - dotted name validated with `zu::did::handle`
/// - short label (2–32 ASCII `[a-z0-9-]`, not leading/trailing `-`) suffixed with
///   [`DEFAULT_HANDLE_DOMAIN`].
pub fn normalize_handle(input: &str) -> Result<Option<String>, &'static str> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let bare = trimmed.strip_prefix('@').unwrap_or(trimmed).to_ascii_lowercase();
    if bare.contains('.') {
        return did::handle(&bare).map(Some).ok_or("id.handle");
    }
    let valid_len = (HANDLE_MIN_BYTES..=HANDLE_MAX_BYTES).contains(&bare.len());
    let valid_chars =
        bare.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
    if !valid_len || !valid_chars || bare.starts_with('-') || bare.ends_with('-') {
        return Err("id.handle");
    }
    let full = format!("{bare}.{DEFAULT_HANDLE_DOMAIN}");
    did::handle(&full).map(Some).ok_or("id.handle")
}

/// Resolves the HTTP URL to fetch a DID's audit log (`did:zu:`) or document (`did:web:`),
/// routing `did:zu:` through `directory` so tests can point at a local stand-in directory.
pub fn did_doc_url(did_str: &str, directory: &str) -> Result<String, End> {
    let canonical = did::url(did_str, false).map_err(|_| End::Fatal("id.did"))?;
    if did_str.starts_with("did:zu:") {
        let base = directory.trim_end_matches('/');
        Ok(format!("{base}/{did_str}/log/audit"))
    } else {
        Ok(canonical)
    }
}

/// Verified sign-in payload waiting for the person to confirm before it is written to disk.
/// All sensitive fields are hidden from `Debug` and the signing seed is zeroized on drop.
pub struct PendingSignIn {
    did: String,
    handle: Option<String>,
    seed: Zeroizing<[u8; 32]>,
    code: Option<String>,
}

impl fmt::Debug for PendingSignIn {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PendingSignIn { .. }")
    }
}

impl PendingSignIn {
    pub fn did(&self) -> &str {
        &self.did
    }

    pub fn handle(&self) -> Option<&str> {
        self.handle.as_deref()
    }

    pub fn code(&self) -> Option<&str> {
        self.code.as_deref()
    }

    /// Persists the verified identity on this device once the person confirms.
    pub fn commit(self) -> Result<(Me, Option<String>), End> {
        let me = keys::keep_me(&self.seed, self.did)?;
        Ok((me, self.handle))
    }
}

/// Polls the sign-in relay, decrypts the sealed seed, verifies it against the DID's document or
/// audit log, and returns a [`PendingSignIn`] without writing anything to the key store yet.
pub async fn receive_sign_in(
    sign_in: &SignIn,
    http: &Client,
    directory: &str,
) -> Result<PendingSignIn, End> {
    let started_ms = wall_ms();
    let (deadline, offline) = (started_ms + SIGN_IN_WAIT_MS, |_| End::Retry("offline"));
    let mut offline_tries = 0u32;
    let mut busy_streak = 0u32;
    let sealed = loop {
        let (status_code, retry_after_s) = match http.get(sign_in.relay_room()).send().await {
            Ok(reply) => {
                offline_tries = 0;
                let status = reply.status();
                if status == StatusCode::OK {
                    break reply.bytes().await.map_err(offline)?;
                }
                let transient = status == StatusCode::NOT_FOUND
                    || status == StatusCode::REQUEST_TIMEOUT
                    || status == StatusCode::TOO_MANY_REQUESTS
                    || status.is_server_error();
                if !transient || wall_ms() >= deadline {
                    return Err(End::Fatal("id.expired"));
                }
                if status == StatusCode::NOT_FOUND {
                    busy_streak = 0;
                } else {
                    busy_streak = busy_streak.saturating_add(1);
                }
                (Some(status.as_u16()), retry_after_seconds(reply.headers()))
            }
            Err(err) => {
                if offline_tries >= SIGN_IN_OFFLINE_TRIES_TIMES || wall_ms() >= deadline {
                    return Err(offline(err));
                }
                offline_tries += 1;
                (None, None)
            }
        };
        let now_ms = wall_ms();
        if now_ms >= deadline {
            return Err(End::Fatal("id.expired"));
        }
        let elapsed_ms = now_ms.saturating_sub(started_ms);
        let wait_ms = sign_in_poll_ms(status_code, retry_after_s, busy_streak, elapsed_ms);
        let sleep_ms = wait_ms.min(deadline.saturating_sub(now_ms));
        tokio::time::sleep(Duration::from_millis(sleep_ms)).await;
    };
    let received = sign_in.login_code().open(&sealed, None).map_err(|_| End::Fatal("id.sealed"))?;
    let url = did_doc_url(&received.did, directory)?;
    let reply = http
        .get(url)
        .timeout(Duration::from_millis(DIRECTORY_WAIT_MS))
        .send()
        .await
        .and_then(|r| r.error_for_status())
        .map_err(offline)?;
    let bytes = reply.bytes().await.map_err(offline)?;
    let doc = did::resolve(&received.did, &bytes).map_err(|_| End::Fatal("id.did"))?;
    let seed_ref = received.seed(&doc).map_err(|_| End::Fatal("id.key"))?;
    let seed = Zeroizing::new(*seed_ref);
    let handle = doc.handles.into_iter().next();
    Ok(PendingSignIn { did: received.did.clone(), handle, seed, code: None })
}

/// Creates a new `did:zu` with an optional handle, registers its genesis operation at `directory`,
/// keeps the rotation key as unsaved for later backup reminder, and persists the identity.
pub async fn create_identity(
    http: &Client,
    directory: &str,
    handle: Option<String>,
) -> Result<(Me, Option<String>), End> {
    let normalized = match handle {
        Some(raw) => normalize_handle(&raw).map_err(End::Fatal)?,
        None => None,
    };
    let (seed, secret) =
        (Zeroizing::new(keys::random::<32>()?), Zeroizing::new(keys::random::<32>()?));
    let rotation = did::Rotation::from_bytes(&secret).map_err(|_| End::Retry("keys.random"))?;
    let aka: Vec<String> = normalized.iter().map(|h| format!("zu://{h}")).collect();
    let (did_str, op) =
        did::create_with_aka(&rotation, &SecretKey::from_seed(&seed).public(), &aka)
            .map_err(|_| End::Fatal("id.sign"))?;
    let base = directory.trim_end_matches('/');
    let sent = http
        .post(format!("{base}/{did_str}"))
        .header(CONTENT_TYPE, "application/json")
        .body(op)
        .timeout(Duration::from_millis(CREATE_WAIT_MS))
        .send()
        .await;
    match sent.map_err(|_| End::Retry("offline"))?.status() {
        status if status.is_success() => {}
        status if status.is_server_error() => return Err(End::Retry("server")),
        _ => return Err(End::Fatal("id.directory")),
    }
    keys::save_unsaved_rotation(&did_str, &secret)?;
    let me = keys::keep_me(&seed, did_str)?;
    Ok((me, normalized))
}

/// Pure classification of the optional account input during recovery sign-in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryTarget {
    Did(String),
    ByRotationKey,
    ShortHandle(String),
    DomainHandle(String),
}

/// Checks whether `did_str` is a syntactically valid `did:zu:[a-z2-7]{24}` identifier.
pub fn is_zu_did(did_str: &str) -> bool {
    did_str.strip_prefix("did:zu:").is_some_and(|id| {
        id.len() == 24 && id.bytes().all(|b| matches!(b, b'a'..=b'z' | b'2'..=b'7'))
    })
}

fn is_loopback_host_port(host: &str) -> bool {
    host.strip_prefix("127.0.0.1:")
        .or_else(|| host.strip_prefix("localhost:"))
        .is_some_and(|port| !port.is_empty() && port.parse::<u16>().is_ok())
}

fn extract_embedded_dids(text: &str) -> Vec<&str> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 <= bytes.len() {
        let boundary = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
        if boundary && &bytes[i..i + 4] == b"did:" {
            let method_start = i + 4;
            let mut m = method_start;
            while m < bytes.len() && (bytes[m].is_ascii_lowercase() || bytes[m].is_ascii_digit()) {
                m += 1;
            }
            if m > method_start && m < bytes.len() && bytes[m] == b':' {
                let id_start = m + 1;
                let mut end = id_start;
                while end < bytes.len()
                    && (bytes[end].is_ascii_alphanumeric()
                        || matches!(bytes[end], b'.' | b'_' | b':' | b'%' | b'-'))
                {
                    end += 1;
                }
                if end > id_start {
                    let token = text[i..end].trim_end_matches(['.', ':', '%']);
                    out.push(token);
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

/// Pure classifier for optional recovery account input (`Rules do no IO`), aligned with Pol
/// `accountOf` plus blank-account rotation-key discovery and `zu-recovery:` QR DID binding.
pub fn classify_recovery_account(
    raw_account: &str,
    sheet_did: Option<&str>,
) -> Result<RecoveryTarget, End> {
    if let Some(s) = sheet_did
        && !is_zu_did(s)
    {
        return Err(End::Fatal("id.did"));
    }

    let embedded = extract_embedded_dids(raw_account);
    if !embedded.is_empty() {
        let first = embedded[0];
        if !is_zu_did(first) || embedded.iter().any(|d| *d != first) {
            return Err(End::Fatal("id.did"));
        }
        if let Some(s) = sheet_did
            && s != first
        {
            return Err(End::Fatal("id.did"));
        }
        return Ok(RecoveryTarget::Did(first.to_owned()));
    }
    if raw_account.to_ascii_lowercase().contains("did:") {
        return Err(End::Fatal("id.did"));
    }

    let trimmed = raw_account.trim();
    if trimmed.is_empty() {
        return match sheet_did {
            Some(s) => Ok(RecoveryTarget::Did(s.to_owned())),
            None => Ok(RecoveryTarget::ByRotationKey),
        };
    }

    let without_scheme = if trimmed.len() >= 5 && trimmed[..5].eq_ignore_ascii_case("zu://") {
        &trimmed[5..]
    } else {
        trimmed
    };
    let without_at = without_scheme.strip_prefix('@').unwrap_or(without_scheme);
    let cleaned = without_at.trim_end_matches('/').to_ascii_lowercase();
    if cleaned.is_empty() {
        return Err(End::Fatal("id.did"));
    }
    if is_loopback_host_port(&cleaned) {
        return Ok(RecoveryTarget::DomainHandle(cleaned));
    }
    if cleaned.contains('.') {
        let domain = did::handle(&cleaned).ok_or(End::Fatal("id.did"))?;
        return Ok(RecoveryTarget::DomainHandle(domain));
    }
    let valid_short = (1..=63).contains(&cleaned.len())
        && cleaned.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        && !cleaned.starts_with('-')
        && !cleaned.ends_with('-');
    if !valid_short {
        return Err(End::Fatal("id.did"));
    }
    Ok(RecoveryTarget::ShortHandle(cleaned))
}

#[derive(Deserialize)]
struct ExportLine {
    seq: Option<u64>,
    did: String,
    nullified: Option<bool>,
    operation: ExportOperation,
}

#[derive(Deserialize)]
struct ExportOperation {
    #[serde(rename = "type")]
    kind: Option<String>,
    #[serde(rename = "rotationKeys")]
    rotation_keys: Option<Vec<String>>,
    #[serde(rename = "recoveryKey")]
    recovery_key: Option<String>,
    #[serde(rename = "signingKey")]
    signing_key: Option<String>,
}

fn apply_export_page(
    ndjson: &str,
    rotation_did_key: &str,
    candidates: &mut Vec<String>,
) -> Result<(usize, Option<u64>), End> {
    let mut lines_count = 0usize;
    let mut last_seq = None;
    for raw_line in ndjson.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        lines_count += 1;
        let row: ExportLine = serde_json::from_str(line).map_err(|_| End::Fatal("id.directory"))?;
        if let Some(seq) = row.seq {
            last_seq = Some(seq);
        }
        if row.nullified == Some(true) || !is_zu_did(&row.did) {
            continue;
        }
        let matches_key = match row.operation.kind.as_deref() {
            Some("plc_operation") => row
                .operation
                .rotation_keys
                .as_deref()
                .unwrap_or(&[])
                .iter()
                .any(|k| k == rotation_did_key),
            Some("create") => {
                row.operation.recovery_key.as_deref() == Some(rotation_did_key)
                    || row.operation.signing_key.as_deref() == Some(rotation_did_key)
            }
            _ => false,
        };
        candidates.retain(|d| d != &row.did);
        if matches_key {
            candidates.push(row.did);
        }
    }
    Ok((lines_count, last_seq))
}

async fn find_dids_by_rotation_key(
    http: &Client,
    directory: &str,
    rotation_did_key: &str,
) -> Result<Vec<String>, End> {
    let base = directory.trim_end_matches('/');
    let mut after_seq = 0u64;
    let mut candidates = Vec::new();
    for _ in 0..DIRECTORY_EXPORT_MAX_TIMES {
        let url = format!("{base}/export?count={DIRECTORY_EXPORT_PAGE_LINES}&after={after_seq}");
        let reply = http
            .get(url)
            .timeout(Duration::from_millis(DIRECTORY_WAIT_MS))
            .send()
            .await
            .map_err(|_| End::Retry("offline"))?;
        match reply.status() {
            status if status.is_success() => {}
            status if status.is_server_error() => return Err(End::Retry("server")),
            _ => return Err(End::Fatal("id.directory")),
        }
        let body = reply.text().await.map_err(|_| End::Retry("offline"))?;
        let (lines_count, last_seq) = apply_export_page(&body, rotation_did_key, &mut candidates)?;
        if lines_count < DIRECTORY_EXPORT_PAGE_LINES {
            break;
        }
        let Some(next_seq) = last_seq.filter(|&seq| seq > after_seq) else {
            break;
        };
        after_seq = next_seq;
    }
    candidates.reverse();
    if candidates.is_empty() {
        return Err(End::Fatal("id.recovery_key"));
    }
    Ok(candidates)
}

/// Resolves the single most recent active `did:zu` currently governed by `rotation_did_key`
/// from `{directory}/export`.
pub async fn find_did_by_rotation_key(
    http: &Client,
    directory: &str,
    rotation_did_key: &str,
) -> Result<String, End> {
    let mut candidates = find_dids_by_rotation_key(http, directory, rotation_did_key).await?;
    Ok(candidates.swap_remove(0))
}

async fn fetch_and_plan_recovery(
    http: &Client,
    directory: &str,
    did_str: &str,
    rotation: &did::Rotation,
) -> Result<(Zeroizing<[u8; 32]>, Option<String>, Vec<String>), End> {
    let url = did_doc_url(did_str, directory)?;
    let reply = http
        .get(url)
        .timeout(Duration::from_millis(DIRECTORY_WAIT_MS))
        .send()
        .await
        .map_err(|_| End::Retry("offline"))?;
    match reply.status() {
        status if status.is_success() => {}
        status if status.is_server_error() => return Err(End::Retry("server")),
        _ => return Err(End::Fatal("id.did")),
    }
    let audit_bytes = reply.bytes().await.map_err(|_| End::Retry("offline"))?;
    let seed = Zeroizing::new(keys::derive("device", did_str)?);
    let new_pub = SecretKey::from_seed(&seed).public();
    let (planned_op, handles) = did::plan_signing_key(did_str, &audit_bytes, rotation, &new_pub)
        .map_err(|err| match err {
            zu::Error::Signer => End::Fatal("id.recovery_key"),
            _ => End::Fatal("id.did"),
        })?;
    Ok((seed, planned_op, handles))
}

async fn probe_did_endpoint(http: &Client, url: String) -> Option<String> {
    let reply =
        http.get(url).timeout(Duration::from_millis(DIRECTORY_WAIT_MS)).send().await.ok()?;
    if reply.status() != StatusCode::OK {
        return None;
    }
    let text = reply.text().await.ok()?;
    let trimmed = text.trim();
    is_zu_did(trimmed).then(|| trimmed.to_owned())
}

fn short_handle_matches(handles: &[String], short: &str) -> bool {
    handles.iter().any(|h| {
        h.eq_ignore_ascii_case(short)
            || h.to_ascii_lowercase().strip_prefix(short).is_some_and(|rest| rest.starts_with('.'))
    })
}

async fn select_verified_candidate<F>(
    http: &Client,
    directory: &str,
    candidates: Vec<String>,
    sheet_did: Option<&str>,
    rotation: &did::Rotation,
    accept_handles: F,
    mismatch_err: End,
) -> Result<(String, Zeroizing<[u8; 32]>, Option<String>, Vec<String>), End>
where
    F: Fn(&[String]) -> bool,
{
    let mut last_err = mismatch_err;
    for candidate in candidates {
        if sheet_did.is_some_and(|s| s != candidate) {
            continue;
        }
        match fetch_and_plan_recovery(http, directory, &candidate, rotation).await {
            Ok((seed, planned_op, handles)) => {
                if accept_handles(&handles) {
                    return Ok((candidate, seed, planned_op, handles));
                }
                last_err = mismatch_err;
            }
            Err(End::Retry(code)) => return Err(End::Retry(code)),
            Err(err) => last_err = err,
        }
    }
    Err(last_err)
}

/// Recovers an existing `did:zu` using a Pol `p256:`/`k256:` recovery key, `zu-recovery:` QR
/// payload, or legacy `z...` multikey, with optional account input (blank account resolved via
/// directory `/export`, password-manager `"Name · did:zu:..."`, short city handle, or dotted
/// domain handle). Uses a deterministic per-device signing seed (`keys::derive("device", did)`)
/// and skips posting to the directory when this device's key is already active.
pub async fn recover_identity(
    http: &Client,
    directory: &str,
    server: &str,
    account: &str,
    key: Zeroizing<String>,
) -> Result<(Me, Option<String>), End> {
    let (rotation, sheet_did) =
        did::Rotation::from_recovery_input(&key).map_err(|_| End::Fatal("id.recovery_key"))?;
    let target = classify_recovery_account(account, sheet_did.as_deref())?;

    let (resolved_did, seed, planned_op, handles) = match target {
        RecoveryTarget::Did(did_str) => {
            let (seed, planned_op, handles) =
                fetch_and_plan_recovery(http, directory, &did_str, &rotation).await?;
            (did_str, seed, planned_op, handles)
        }
        RecoveryTarget::ByRotationKey => {
            let candidates =
                find_dids_by_rotation_key(http, directory, &rotation.did_key()).await?;
            select_verified_candidate(
                http,
                directory,
                candidates,
                sheet_did.as_deref(),
                &rotation,
                |_| true,
                End::Fatal("id.recovery_key"),
            )
            .await?
        }
        RecoveryTarget::ShortHandle(name) => {
            let server_base = server.trim().trim_end_matches('/');
            let garden_did = if server_base.is_empty() {
                None
            } else {
                let url = format!("{server_base}/.well-known/pol-garden/name/{name}");
                probe_did_endpoint(http, url).await
            };
            if let Some(did_str) = garden_did {
                if sheet_did.as_deref().is_some_and(|s| s != did_str) {
                    return Err(End::Fatal("id.did"));
                }
                let (seed, planned_op, handles) =
                    fetch_and_plan_recovery(http, directory, &did_str, &rotation).await?;
                (did_str, seed, planned_op, handles)
            } else {
                let candidates =
                    find_dids_by_rotation_key(http, directory, &rotation.did_key()).await?;
                select_verified_candidate(
                    http,
                    directory,
                    candidates,
                    sheet_did.as_deref(),
                    &rotation,
                    |h| short_handle_matches(h, &name),
                    End::Fatal("id.did"),
                )
                .await?
            }
        }
        RecoveryTarget::DomainHandle(domain) => {
            let scheme = if is_loopback_host_port(&domain) || domain.ends_with(".localhost") {
                "http"
            } else {
                "https"
            };
            let well_known = format!("{scheme}://{domain}/.well-known/zu-did");
            if let Some(did_str) = probe_did_endpoint(http, well_known).await {
                if sheet_did.as_deref().is_some_and(|s| s != did_str) {
                    return Err(End::Fatal("id.did"));
                }
                let (seed, planned_op, handles) =
                    fetch_and_plan_recovery(http, directory, &did_str, &rotation).await?;
                (did_str, seed, planned_op, handles)
            } else {
                let candidates =
                    find_dids_by_rotation_key(http, directory, &rotation.did_key()).await?;
                select_verified_candidate(
                    http,
                    directory,
                    candidates,
                    sheet_did.as_deref(),
                    &rotation,
                    |h| h.iter().any(|claimed| claimed.eq_ignore_ascii_case(&domain)),
                    End::Fatal("id.did"),
                )
                .await?
            }
        }
    };

    if let Some(op) = planned_op {
        let base = directory.trim_end_matches('/');
        let sent = http
            .post(format!("{base}/{resolved_did}"))
            .header(CONTENT_TYPE, "application/json")
            .body(op)
            .timeout(Duration::from_millis(CREATE_WAIT_MS))
            .send()
            .await;
        match sent.map_err(|_| End::Retry("offline"))?.status() {
            status if status.is_success() => {}
            status if status.is_server_error() => return Err(End::Retry("server")),
            _ => return Err(End::Fatal("id.directory")),
        }
    }

    let me = keys::keep_me(&seed, resolved_did)?;
    Ok((me, handles.into_iter().next()))
}

/// Fetches the primary handle currently claimed by `did_str` from its directory or domain.
pub async fn fetch_handle(
    http: &Client,
    directory: &str,
    did_str: &str,
) -> Result<Option<String>, End> {
    let url = did_doc_url(did_str, directory)?;
    let reply = http
        .get(url)
        .timeout(Duration::from_millis(DIRECTORY_WAIT_MS))
        .send()
        .await
        .map_err(|_| End::Retry("offline"))?;
    match reply.status() {
        status if status.is_success() => {}
        status if status.is_server_error() => return Err(End::Retry("server")),
        _ => return Err(End::Fatal("id.did")),
    }
    let bytes = reply.bytes().await.map_err(|_| End::Retry("offline"))?;
    let doc = did::resolve(did_str, &bytes).map_err(|_| End::Fatal("id.did"))?;
    Ok(doc.handles.into_iter().next())
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct ProfileCache {
    handle: Option<String>,
}

/// Reads the offline-cached handle stored beside a person's shelf (`profile.json`).
pub fn read_cached_handle(shelf_root: &Path) -> Option<String> {
    let bytes = fs::read(shelf_root.join("profile.json")).ok()?;
    serde_json::from_slice::<ProfileCache>(&bytes).ok()?.handle
}

/// Atomically writes the person's handle (never any secret) beside their shelf (`profile.json`).
pub fn write_cached_handle(shelf_root: &Path, handle: Option<&str>) -> Result<(), End> {
    fs::create_dir_all(shelf_root).map_err(|_| End::Fatal("disk"))?;
    let payload = serde_json::to_vec(&ProfileCache { handle: handle.map(str::to_owned) })
        .map_err(|_| End::Fatal("disk"))?;
    let tmp = shelf_root.join("profile.json.tmp");
    let mut file = fs::File::create(&tmp).map_err(|_| End::Fatal("disk"))?;
    file.write_all(&payload).and_then(|()| file.sync_all()).map_err(|_| End::Fatal("disk"))?;
    fs::rename(tmp, shelf_root.join("profile.json")).map_err(|_| End::Fatal("disk"))
}
