//! Count allowlisted failures only. No identity, raw logs, audio, prompt or device name enters the payload.
use super::proto::{Notices, State};
use crate::rt::{signal::Reading, supervise::Tree};
use std::collections::BTreeMap;
use std::time::Duration;
use zutalk_log::{REPORTABLE_ERRORS, warn};

/// Batch at most once a minute. Individual notice timing is never sent.
const REPORT_INTERVAL_MS: u64 = 60_000;
/// Drop a batch if the operator is unreachable. Never retry or persist it.
const REPORT_TIMEOUT_MS: u64 = 5_000;

#[derive(Default)]
struct Counts {
    through: u64,
    errors: BTreeMap<&'static str, u16>,
}

impl Counts {
    fn observe(&mut self, notices: &Notices, enabled: bool) {
        let unseen = notices.next.saturating_sub(self.through).min(Notices::KEEP_CODES as u64);
        self.through = notices.next;
        if !enabled {
            self.errors.clear();
            return;
        }
        for code in notices.codes.iter().rev().take(unseen as usize) {
            if let Some(&known) = REPORTABLE_ERRORS.iter().find(|&&known| known == code) {
                let count = self.errors.entry(known).or_default();
                *count = count.saturating_add(1);
            }
        }
    }

    fn drain(&mut self) -> serde_json::Value {
        serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "errors": std::mem::take(&mut self.errors),
        })
    }
}

pub(super) fn start(
    tree: &Tree,
    origin: &str,
    mut state: Reading<State>,
    mut notices: Reading<Notices>,
) {
    let url = format!("{}/v1/errors", origin.trim_end_matches('/'));
    tree.spawn("errors.report", async move {
        let Ok(client) = crate::rt::http::reporting_client(REPORT_TIMEOUT_MS) else {
            warn!("report.unavailable");
            return;
        };
        let mut counts = Counts::default();
        let mut enabled = false;
        let mut interval = tokio::time::interval(Duration::from_millis(REPORT_INTERVAL_MS));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        interval.tick().await;
        loop {
            tokio::select! {
                biased;
                next = state.next() => {
                    let Some((_, current)) = next else { break };
                    let allow = !current.version.is_empty() && current.setup.error_reporting != Some(false);
                    if allow != enabled {
                        counts.observe(&notices.now().1, false);
                        enabled = allow;
                    }
                }
                next = notices.next() => {
                    let Some((_, latest)) = next else { break };
                    counts.observe(&latest, enabled);
                }
                _ = interval.tick() => {
                    if !enabled || counts.errors.is_empty() || state.now().1.setup.error_reporting == Some(false) { continue; }
                    let response = client.post(&url).json(&counts.drain()).send().await;
                    if !response.is_ok_and(|r| r.status().is_success()) { warn!("report.unavailable"); }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reports_have_a_closed_vocabulary_and_opt_out_discards_pending_counts() {
        let mut counts = Counts::default();
        let input = Notices {
            next: 4,
            codes: ["settings", "copied", "settings", "unknown/path"].map(str::to_owned).to_vec(),
        };
        counts.observe(&input, true);
        counts.observe(&input, true);
        let value = counts.drain();
        assert_eq!(value["errors"], serde_json::json!({"settings":2}));
        assert_eq!(value.as_object().unwrap().len(), 4);
        counts.observe(&Notices { next: 5, codes: vec!["disk".into()] }, true);
        counts.observe(&Notices { next: 6, codes: vec!["settings".into()] }, false);
        counts.observe(&Notices { next: 6, codes: vec!["settings".into()] }, true);
        assert!(counts.errors.is_empty());
    }
}
