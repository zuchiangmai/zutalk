//! Aggregate operational errors from desktop clients, without accepting arbitrary diagnostic text.
use axum::{Json, http::StatusCode};
use serde::Deserialize;
use std::collections::BTreeMap;
use zutalk_log::{Id, REPORTABLE_ERRORS, info};

/// The complete allowlist fits in a single small JSON message.
pub(super) const MAX_BYTES: usize = 1536;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Batch {
    version: String,
    os: String,
    arch: String,
    errors: BTreeMap<String, u16>,
}

impl Batch {
    fn valid(&self) -> bool {
        let mut parts = self.version.split('.');
        (0..3).all(|_| {
            parts.next().is_some_and(|v| v.parse::<u16>().is_ok_and(|n| n.to_string() == v))
        }) && parts.next().is_none()
            && matches!(self.os.as_str(), "macos" | "windows" | "linux")
            && matches!(self.arch.as_str(), "x86_64" | "aarch64" | "x86" | "arm")
            && !self.errors.is_empty()
            && self.errors.iter().all(|(k, &n)| n > 0 && REPORTABLE_ERRORS.contains(&k.as_str()))
    }
}

pub(super) async fn receive(Json(batch): Json<Batch>) -> StatusCode {
    if !batch.valid() {
        return StatusCode::BAD_REQUEST;
    }
    for &code in REPORTABLE_ERRORS {
        if let Some(&count) = batch.errors.get(code) {
            info!(
                "client.errors",
                version = Id(&batch.version),
                os = Id(&batch.os),
                arch = Id(&batch.arch),
                code = code,
                count = u64::from(count)
            );
        }
    }
    StatusCode::NO_CONTENT
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn only_counts_and_build_identifiers_are_accepted() {
        let mut value = serde_json::json!({"version":"0.9.40","os":"macos","arch":"aarch64","errors":{"disk":1}});
        assert_eq!(
            receive(Json(serde_json::from_value(value.clone()).unwrap())).await,
            StatusCode::NO_CONTENT
        );
        value["errors"] = serde_json::json!({"unknown":1});
        assert_eq!(
            receive(Json(serde_json::from_value(value.clone()).unwrap())).await,
            StatusCode::BAD_REQUEST
        );
        value["did"] = "not allowed".into();
        assert!(serde_json::from_value::<Batch>(value).is_err());
    }
}
