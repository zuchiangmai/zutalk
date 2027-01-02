//! What the operator is told without asking: a crash at a place not seen before, a failure
//! reaching more installs than usual, no report for hours, and once a day what the day came
//! to. The rules are functions of values and a time; the only port is a Telegram bot's
//! `sendMessage`. A message holds codes, numbers, versions and the first digits of an
//! install's number: never a word a person wrote.

use crate::limit::Limiter;
use crate::telemetry::store::{Crash, DAY_MS, Digest, Store};
use crate::{Server, lock};
use std::sync::Mutex;
use std::time::Duration;
use zutalk_log::{info, warn};

/// How far back a failure's installs are counted for a spike.
pub const SPIKE_WINDOW_MS: i64 = 3_600_000;
/// A failure that reached fewer installs than this in the window is no spike, however few
/// installs there are: one person's bad hour is not an incident.
pub const SPIKE_LEAST_INSTALLS: i64 = 3;
/// The share, in percent, of the installs heard from in the last day that a failure must
/// reach in the window to be a spike once there are many installs.
pub const SPIKE_SHARE_PERCENT: i64 = 5;
/// No batch for this long is an outage of the pipeline, not a quiet night: installs send a
/// heartbeat a day each, at different hours.
pub const SILENT_AFTER_MS: i64 = 6 * 3_600_000;
/// The same rule does not alert about the same thing again sooner than this.
pub const ALERT_AGAIN_MS: i64 = 6 * 3_600_000;
/// How often the watch looks: soon enough for a spike in an hour's window to be seen early.
pub const WATCH_EVERY_MS: u64 = 300_000;
/// How often old rows and files are removed: a retention of days needs no more.
pub const SWEEP_EVERY_MS: i64 = 3_600_000;
/// The most messages sent in an hour: a client inventing crashes fills this, not a chat.
pub const ALERT_HOUR_MAX_MSGS: u64 = 20;
/// How long the bot's API has to take a message before it is given up.
const ALERT_SEND_WAIT_MS: u64 = 10_000;
/// The digits of an install's number a message shows: enough to find it on the page.
const INSTALL_SHOWN_BYTES: usize = 6;

/// A Telegram bot and the chat it writes to. The token is a secret: it is in no log and this
/// has no `Debug`.
#[derive(Clone)]
pub struct Telegram {
    pub http: reqwest::Client,
    /// The Bot API's base address: `https://api.telegram.org` unless the operator says otherwise.
    pub api: String,
    pub token: String,
    pub chat: String,
}

/// One thing to tell the operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Alert {
    Crash(Crash),
    Spike { event: String, code: String, installs: i64, floor: i64, active: i64 },
    Silent { idle_ms: i64 },
    Digest(Digest),
}

/// The installs a failure must reach within `SPIKE_WINDOW_MS` to be a spike, given how many
/// were heard from in the last day.
pub fn spike_floor(active: i64) -> i64 {
    SPIKE_LEAST_INSTALLS.max((active * SPIKE_SHARE_PERCENT + 99) / 100)
}

/// Whether nothing has come for too long at `now`. A server that never heard a batch is not
/// silent: it is new.
pub fn is_silent(last_ms: Option<i64>, now: i64) -> bool {
    last_ms.is_some_and(|last| now - last >= SILENT_AFTER_MS)
}

/// Whether a rule that last alerted about a thing at `last_ms` may do so again at `now`.
pub fn may_alert(last_ms: Option<i64>, now: i64) -> bool {
    last_ms.is_none_or(|last| now - last >= ALERT_AGAIN_MS)
}

/// A UTC day as `2027-01-02`.
pub fn day_text(day: i64) -> String {
    let day_ms = day.max(0) as u64 * DAY_MS as u64;
    let at = std::time::UNIX_EPOCH + Duration::from_millis(day_ms);
    humantime::format_rfc3339_seconds(at).to_string().chars().take(10).collect()
}

impl Alert {
    /// The rule that raised it, as the log says it.
    pub fn rule(&self) -> &'static str {
        match self {
            Alert::Crash(_) => "crash",
            Alert::Spike { .. } => "spike",
            Alert::Silent { .. } => "silent",
            Alert::Digest(_) => "digest",
        }
    }

    /// The message: codes, numbers, versions, and an install's first digits.
    pub fn text(&self) -> String {
        match self {
            Alert::Crash(crash) => {
                let install: String = crash.install.chars().take(INSTALL_SHOWN_BYTES).collect();
                format!(
                    "ZuTalk 新崩溃位置\n版本 {}\n位置 {}:{}\n安装 {install}…",
                    crash.version, crash.file, crash.line
                )
            }
            Alert::Spike { event, code, installs, floor, active } => format!(
                "ZuTalk 错误突增\n{event} {code}\n1 小时内影响 {installs} 个安装（门槛 {floor}，24 小时活跃 {active}）"
            ),
            Alert::Silent { idle_ms } => {
                format!("ZuTalk 上报中断\n已 {} 小时没有收到任何上报", idle_ms / 3_600_000)
            }
            Alert::Digest(digest) => {
                let mut text = format!(
                    "ZuTalk 日报 {}\n活跃安装 {}，新安装 {}\n启动 {}，未正常退出 {}，panic {}\n反馈 {} 份",
                    day_text(digest.day),
                    digest.installs,
                    digest.fresh,
                    digest.starts,
                    digest.unclean,
                    digest.panics,
                    digest.feedback
                );
                if !digest.failing.is_empty() {
                    text.push_str("\n影响安装最多的错误：");
                }
                for failing in &digest.failing {
                    text.push_str(&format!(
                        "\n· {} {}：{} 个安装，{} 次",
                        failing.event, failing.code, failing.installs, failing.count
                    ));
                }
                if !digest.versions.is_empty() {
                    let versions: Vec<String> = digest
                        .versions
                        .iter()
                        .map(|(version, installs)| format!("{version}（{installs}）"))
                        .collect();
                    text.push_str(&format!("\n版本：{}", versions.join("、")));
                }
                text
            }
        }
    }
}

/// How many messages went out this hour.
pub(crate) struct Sent(Mutex<Limiter>);

impl Sent {
    pub(crate) fn new() -> Sent {
        Sent(Mutex::new(Limiter::new(1)))
    }
}

/// Says an alert in the log, and sends it to the bot if one is configured and the hour's
/// allowance is not spent.
pub(crate) fn raise(server: &Server, alert: Alert, now: i64) {
    let rule = alert.rule();
    if !lock(&server.sent.0).take("", 1, ALERT_HOUR_MAX_MSGS, SPIKE_WINDOW_MS, now) {
        warn!("alert.dropped", rule = rule);
        return;
    }
    let Some(telegram) = server.config.watch.telegram.clone() else {
        info!("alert.raised", rule = rule, sent = false);
        return;
    };
    info!("alert.raised", rule = rule, sent = true);
    let text = alert.text();
    server.tasks.spawn("alert.send", async move {
        let url =
            format!("{}/bot{}/sendMessage", telegram.api.trim_end_matches('/'), telegram.token);
        let body = serde_json::json!({
            "chat_id": telegram.chat,
            "text": text,
            "disable_web_page_preview": true,
        });
        let wait = Duration::from_millis(ALERT_SEND_WAIT_MS);
        let answer = telegram.http.post(url).timeout(wait).json(&body).send().await;
        let status = answer.map_or(0, |answer| answer.status().as_u16());
        if !(200..300).contains(&status) {
            warn!("alert.unsent", rule = rule, status = status);
        }
    });
}

fn looked(store: &mut Store, now: i64, alerts: &mut Vec<Alert>) -> rusqlite::Result<Vec<String>> {
    let mut gone = Vec::new();
    store.roll(now)?;
    if store.meta("swept_ms")?.is_none_or(|last| now - last >= SWEEP_EVERY_MS) {
        let swept = store.sweep(now)?;
        store.set_meta("swept_ms", now)?;
        info!(
            "telemetry.sweep",
            events = swept.events,
            installs = swept.installs,
            daily = swept.daily,
            feedback = swept.feedback.len()
        );
        gone = swept.feedback;
    }
    let active = store.active(now - DAY_MS)?;
    let floor = spike_floor(active);
    for failing in store.failing(now - SPIKE_WINDOW_MS, now + 1, 50)? {
        let key = format!("{} {}", failing.event, failing.code);
        if failing.installs >= floor && may_alert(store.alerted("spike", &key)?, now) {
            store.note_alert("spike", &key, now)?;
            alerts.push(Alert::Spike {
                event: failing.event,
                code: failing.code,
                installs: failing.installs,
                floor,
                active,
            });
        }
    }
    let last = store.meta("got_ms")?;
    if is_silent(last, now) && may_alert(store.alerted("silent", "")?, now) {
        store.note_alert("silent", "", now)?;
        alerts.push(Alert::Silent { idle_ms: now - last.unwrap_or(now) });
    }
    let today = now.div_euclid(DAY_MS);
    match store.meta("digest_day")? {
        Some(done) if done >= today => {}
        Some(_) => {
            store.set_meta("digest_day", today)?;
            alerts.push(Alert::Digest(store.digest(today - 1)?));
        }
        None => store.set_meta("digest_day", today)?,
    }
    Ok(gone)
}

impl Server {
    /// What the watch does each time it looks, at `now`: removes what is past its keeping,
    /// writes what the last two days came to, and raises what the rules find. The alerts
    /// raised are returned.
    pub fn watch(&self, now: i64) -> Vec<Alert> {
        let mut alerts = Vec::new();
        let gone = looked(&mut lock(&self.telemetry.store), now, &mut alerts);
        match gone {
            Ok(receipts) => {
                for receipt in receipts {
                    let file = crate::feedback::path(&self.config.data, &receipt);
                    let _ = std::fs::remove_file(file); // dropped: feedback with no diagnostics has no file
                }
            }
            Err(_) => warn!("telemetry.watch", code = "disk"),
        }
        for alert in &alerts {
            raise(self, alert.clone(), now);
        }
        alerts
    }
}
