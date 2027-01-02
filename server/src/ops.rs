//! The pages the operator reads what installs reported on: failures and crashes by code and
//! by version, how many installs are heard from, one install's events, and the feedback
//! people sent. Served by this process as plain HTML, read-only, and only to whoever has the
//! key the operator set: with no key set, these pages are not there at all (404). Every text
//! that came from outside is escaped, and every list has an end.

use crate::limit::Limiter;
use crate::telemetry::store::{DAY_MS, Failing, Feedback, Install, Seen, Store};
use crate::telemetry::{MINUTE_MS, Source, is_hex};
use crate::{Server, feedback, lock, now};
use axum::extract::{FromRequestParts, Query, State};
use axum::http::{HeaderValue, StatusCode, header, request::Parts};
use axum::response::{IntoResponse, Response};
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::Deserialize;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use zutalk_log::warn;

/// The shortest key the pages open to: shorter ones can be guessed, so the server refuses to
/// start with one.
pub const OPS_KEY_MIN_BYTES: usize = 16;
/// Wrong keys one source may try a minute before it is told to wait.
pub const OPS_MINUTE_MAX_TIMES: u64 = 10;
/// Sources whose wrong tries are held at once.
const LIMIT_MAX_ROWS: usize = 10_000;
/// Failures listed on the overview.
const FAILING_MAX_ROWS: usize = 50;
/// Versions listed on the overview.
const VERSION_MAX_ROWS: usize = 20;
/// Days of the trend on the overview.
const TREND_MAX_ROWS: usize = 30;
/// Crash places listed on the overview.
const PLACE_MAX_ROWS: usize = 20;
/// Events on one page of an install.
const EVENT_PAGE_ROWS: usize = 200;
/// Installs listed for the first digits of a number.
const INSTALL_MAX_ROWS: usize = 20;
/// Feedback on one page.
const FEEDBACK_PAGE_ROWS: usize = 20;
/// The widest window the overview looks back over: as long as raw events are kept.
const WINDOW_MAX_HOURS: i64 = 720;
/// The shortest start of an install's number the pages look one up by.
const PREFIX_MIN_BYTES: usize = 6;

pub(crate) struct Tries(Mutex<Limiter>);

impl Tries {
    pub(crate) fn new() -> Tries {
        Tries(Mutex::new(Limiter::new(LIMIT_MAX_ROWS)))
    }
}

/// Whoever holds the operator's key. Extracting it is the gate of every page here.
pub struct Operator;

use sha2::{Digest, Sha256};
/// Compares fixed-length SHA-256 digests so neither byte content nor key length leaks by timing.
fn same(a: &[u8], b: &[u8]) -> bool {
    let ha = Sha256::digest(a);
    let hb = Sha256::digest(b);
    ha.iter().zip(hb.iter()).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

/// The key a request offers: a bearer token, or the password of HTTP basic authentication
/// (what a browser asks a person for), whatever the user name.
fn offered(parts: &Parts) -> Option<String> {
    let value = parts.headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    if let Some(token) = value.strip_prefix("Bearer ") {
        return Some(token.to_owned());
    }
    let pair = STANDARD.decode(value.strip_prefix("Basic ")?).ok()?;
    let pair = String::from_utf8(pair).ok()?;
    pair.split_once(':').map(|(_, password)| password.to_owned())
}

impl FromRequestParts<Arc<Server>> for Operator {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, server: &Arc<Server>) -> Result<Self, Response> {
        let Some(key) = server.config.watch.ops_key.as_deref() else {
            return Err(StatusCode::NOT_FOUND.into_response());
        };
        let Source(source) =
            Source::from_request_parts(parts, server).await.map_err(IntoResponse::into_response)?;
        let at = now();
        if lock(&server.tries.0).is_exhausted(&source, OPS_MINUTE_MAX_TIMES, at) {
            warn!("ops.refused", code = "busy");
            return Err(StatusCode::TOO_MANY_REQUESTS.into_response());
        }
        if offered(parts).is_some_and(|offer| same(offer.as_bytes(), key.as_bytes())) {
            return Ok(Operator);
        }
        if !lock(&server.tries.0).take(&source, 1, OPS_MINUTE_MAX_TIMES, MINUTE_MS, at) {
            warn!("ops.refused", code = "busy");
            return Err(StatusCode::TOO_MANY_REQUESTS.into_response());
        }
        let ask = HeaderValue::from_static("Basic realm=\"ZuTalk\", charset=\"UTF-8\"");
        Err((StatusCode::UNAUTHORIZED, [(header::WWW_AUTHENTICATE, ask)]).into_response())
    }
}

/// Text from outside, made safe to put in a page: in an element or a quoted attribute.
pub fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn when(at_ms: i64) -> String {
    let since_ms = at_ms.max(0) as u64;
    let at = std::time::UNIX_EPOCH + Duration::from_millis(since_ms);
    let text = humantime::format_rfc3339_seconds(at).to_string();
    text.replace('T', " ").trim_end_matches('Z').to_owned()
}

const STYLE: &str = "
:root{color-scheme:light dark;--ink:#1c1b1a;--soft:#6b6762;--line:#e3dfd8;--paper:#faf8f4;--card:#fff;--hot:#b3261e;--bar:#3b6ea5}
@media(prefers-color-scheme:dark){:root{--ink:#eceae6;--soft:#a39e96;--line:#34312d;--paper:#171614;--card:#1f1e1b;--hot:#ff8a80;--bar:#7fb0e6}}
*{box-sizing:border-box}body{margin:0;background:var(--paper);color:var(--ink);font:14px/1.5 system-ui,sans-serif}
main{max-width:1080px;margin:0 auto;padding:16px}nav{display:flex;gap:16px;align-items:baseline;flex-wrap:wrap;margin-bottom:8px}
nav b{font-size:16px}a{color:var(--bar)}h2{font-size:15px;margin:28px 0 8px}.k{color:var(--soft);font-size:12px}
table{width:100%;border-collapse:collapse;background:var(--card);border:1px solid var(--line)}
th,td{text-align:left;padding:6px 10px;border-bottom:1px solid var(--line);vertical-align:top}th{font-size:12px;color:var(--soft);font-weight:600}
td.n,th.n{text-align:right;font-variant-numeric:tabular-nums}code{font:12px ui-monospace,monospace;overflow-wrap:anywhere}
.hot{color:var(--hot);font-weight:600}.bar{height:10px;background:var(--bar);border-radius:2px;min-width:1px}
.note{white-space:pre-wrap;overflow-wrap:anywhere;max-width:520px}form{display:flex;gap:8px;flex-wrap:wrap;margin:8px 0}
input{font:inherit;padding:5px 8px;border:1px solid var(--line);background:var(--card);color:var(--ink);border-radius:4px;min-width:260px}
button{font:inherit;padding:5px 12px;border:1px solid var(--line);background:var(--card);color:var(--ink);border-radius:4px}
.wide{overflow-x:auto}
";

fn page(title: &str, body: &str) -> Response {
    let html = format!(
        "<!doctype html><html lang=\"zh-Hans\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <meta name=\"robots\" content=\"noindex\"><title>{} · ZuTalk</title><style>{STYLE}</style></head>\
         <body><main><nav><b>ZuTalk 监控</b><a href=\"/ops\">概览</a>\
         <a href=\"/ops/install\">按安装编号查</a><a href=\"/ops/feedback\">反馈</a></nav>{body}</main></body></html>",
        escape(title)
    );
    let headers = [
        (header::CONTENT_TYPE, "text/html; charset=utf-8"),
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; style-src 'unsafe-inline'; form-action 'self'; base-uri 'none'; frame-ancestors 'none'",
        ),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
    ];
    (headers, html).into_response()
}

fn failed() -> Response {
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}

fn short(install: &str) -> String {
    install.chars().take(PREFIX_MIN_BYTES).collect()
}

fn install_link(install: &str) -> String {
    format!(
        "<a href=\"/ops/install?id={0}\"><code>{1}…</code></a>",
        escape(install),
        escape(&short(install))
    )
}

fn failing_rows(rows: &[Failing]) -> String {
    let mut html = String::from(
        "<div class=\"wide\"><table><tr><th>事件</th><th>代码</th><th class=\"n\">受影响安装</th>\
         <th class=\"n\">次数</th><th>最近一次（UTC）</th></tr>",
    );
    for row in rows {
        html.push_str(&format!(
            "<tr><td><code>{}</code></td><td><code>{}</code></td><td class=\"n\">{}</td>\
             <td class=\"n\">{}</td><td>{}</td></tr>",
            escape(&row.event),
            escape(&row.code),
            row.installs,
            row.count,
            when(row.last_ms)
        ));
    }
    if rows.is_empty() {
        html.push_str("<tr><td colspan=\"5\" class=\"k\">这段时间没有错误上报。</td></tr>");
    }
    html.push_str("</table></div>");
    html
}

#[derive(Deserialize)]
pub(super) struct Window {
    hours: Option<i64>,
}

fn overview_body(store: &Store, hours: i64, now: i64) -> rusqlite::Result<String> {
    let since = now - hours * 3_600_000;
    let failing = store.failing(since, now + 1, FAILING_MAX_ROWS)?;
    let versions = store.versions(since, now + 1, VERSION_MAX_ROWS)?;
    let mut days = store.days(TREND_MAX_ROWS)?;
    let today = now.div_euclid(DAY_MS);
    days.retain(|day| day.day != today);
    let (held, held_bytes) = store.feedback_held(0)?;
    let mut html = format!(
        "<p class=\"k\">现在 {} UTC · 最近 24 小时活跃安装 {} · 最后一次收到上报 {} · 在存反馈 {} 份（诊断包共 {} KiB）</p>\
         <form method=\"get\" action=\"/ops\"><label>窗口（小时，最多 {WINDOW_MAX_HOURS}）\
         <input name=\"hours\" type=\"number\" min=\"1\" max=\"{WINDOW_MAX_HOURS}\" value=\"{hours}\"></label>\
         <button>查看</button></form>\
         <h2>最近 {hours} 小时的错误与崩溃（按代码，前 {FAILING_MAX_ROWS} 项）</h2>",
        when(now),
        store.active(now - DAY_MS)?,
        store.meta("got_ms")?.map_or_else(|| "从未".to_owned(), when),
        held,
        held_bytes / 1024
    );
    html.push_str(&failing_rows(&failing));
    html.push_str(&format!(
        "<h2>最近 {hours} 小时按版本</h2><div class=\"wide\"><table><tr><th>版本</th>\
         <th class=\"n\">安装</th><th class=\"n\">启动</th><th class=\"n\">未正常退出</th>\
         <th class=\"n\">panic</th><th class=\"n\">未正常退出 ÷ 启动</th></tr>"
    ));
    for row in &versions {
        let rate = if row.starts > 0 {
            format!("{:.1}%", row.unclean as f64 * 100.0 / row.starts as f64)
        } else {
            "—".to_owned()
        };
        html.push_str(&format!(
            "<tr><td><code>{}</code></td><td class=\"n\">{}</td><td class=\"n\">{}</td>\
             <td class=\"n{}\">{}</td><td class=\"n{}\">{}</td><td class=\"n\">{rate}</td></tr>",
            escape(&row.version),
            row.installs,
            row.starts,
            if row.unclean > 0 { " hot" } else { "" },
            row.unclean,
            if row.panics > 0 { " hot" } else { "" },
            row.panics
        ));
    }
    if versions.is_empty() {
        html.push_str("<tr><td colspan=\"6\" class=\"k\">这段时间没有上报。</td></tr>");
    }
    html.push_str("</table></div><h2>活跃安装趋势（UTC 日，最近 30 天）</h2><div class=\"wide\"><table>\
                   <tr><th>日期</th><th class=\"n\">活跃安装</th><th class=\"n\">新安装</th><th></th></tr>");
    let most = days.iter().map(|day| day.installs).max().unwrap_or(0).max(1);
    for day in &days {
        html.push_str(&format!(
            "<tr><td>{}</td><td class=\"n\">{}</td><td class=\"n\">{}</td>\
             <td style=\"width:50%\"><div class=\"bar\" style=\"width:{}%\"></div></td></tr>",
            crate::alert::day_text(day.day),
            day.installs,
            day.fresh,
            day.installs * 100 / most
        ));
    }
    if days.is_empty() {
        html.push_str("<tr><td colspan=\"4\" class=\"k\">还没有过完的一天。</td></tr>");
    }
    html.push_str(
        "</table></div><h2>最近首次出现的崩溃位置</h2><div class=\"wide\"><table>\
                   <tr><th>版本</th><th>位置</th><th>首次出现（UTC）</th></tr>",
    );
    let places = store.places(PLACE_MAX_ROWS)?;
    for (version, file, line, first_ms) in &places {
        html.push_str(&format!(
            "<tr><td><code>{}</code></td><td><code>{}:{line}</code></td><td>{}</td></tr>",
            escape(version),
            escape(file),
            when(*first_ms)
        ));
    }
    if places.is_empty() {
        html.push_str("<tr><td colspan=\"3\" class=\"k\">还没有崩溃上报。</td></tr>");
    }
    html.push_str("</table></div>");
    Ok(html)
}

pub(super) async fn overview(
    _: Operator,
    State(server): State<Arc<Server>>,
    Query(window): Query<Window>,
) -> Response {
    let hours = window.hours.unwrap_or(24).clamp(1, WINDOW_MAX_HOURS);
    let body = overview_body(&lock(&server.telemetry.store), hours, now());
    body.map_or_else(|_| failed(), |body| page("概览", &body))
}

#[derive(Deserialize)]
pub(super) struct Lookup {
    id: Option<String>,
    page: Option<usize>,
}

fn install_rows(found: &[Install]) -> String {
    let mut html = String::from(
        "<div class=\"wide\"><table><tr><th>安装编号</th><th>版本</th><th>系统</th>\
         <th>首次（UTC）</th><th>最近（UTC）</th></tr>",
    );
    for install in found {
        html.push_str(&format!(
            "<tr><td><a href=\"/ops/install?id={0}\"><code>{0}</code></a></td><td><code>{1}</code></td>\
             <td>{2} {3}</td><td>{4}</td><td>{5}</td></tr>",
            escape(&install.install),
            escape(&install.version),
            escape(&install.os),
            escape(&install.arch),
            when(install.first_ms),
            when(install.last_ms)
        ));
    }
    if found.is_empty() {
        html.push_str("<tr><td colspan=\"5\" class=\"k\">没有这个编号的安装（可能已关闭遥测或超过 30 天）。</td></tr>");
    }
    html.push_str("</table></div>");
    html
}

fn event_rows(install: &str, events: &[Seen], at: usize) -> String {
    let mut html = format!(
        "<h2>事件序列（新的在前，每页 {EVENT_PAGE_ROWS} 条，第 {} 页）</h2><div class=\"wide\"><table>\
         <tr><th>客户端时间（UTC）</th><th>收到（UTC）</th><th>会话</th><th class=\"n\">行号</th>\
         <th>版本</th><th>事件</th><th>字段</th></tr>",
        at + 1
    );
    for event in events {
        html.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td><code>{}</code></td><td class=\"n\">{}</td>\
             <td><code>{}</code></td><td><code>{}</code></td><td><code>{}</code></td></tr>",
            when(event.t_ms),
            when(event.got_ms),
            escape(&event.session),
            event.seq,
            escape(&event.version),
            escape(&event.event),
            escape(&event.fields)
        ));
    }
    if events.is_empty() {
        html.push_str("<tr><td colspan=\"7\" class=\"k\">这一页没有事件。</td></tr>");
    }
    html.push_str("</table></div><p>");
    if at > 0 {
        html.push_str(&format!(
            "<a href=\"/ops/install?id={}&amp;page={}\">上一页</a> ",
            escape(install),
            at - 1
        ));
    }
    if events.len() == EVENT_PAGE_ROWS {
        html.push_str(&format!(
            "<a href=\"/ops/install?id={}&amp;page={}\">下一页</a>",
            escape(install),
            at + 1
        ));
    }
    html.push_str("</p>");
    html
}

pub(super) async fn install(
    _: Operator,
    State(server): State<Arc<Server>>,
    Query(lookup): Query<Lookup>,
) -> Response {
    let id = lookup.id.unwrap_or_default().trim().to_ascii_lowercase();
    let mut body = format!(
        "<form method=\"get\" action=\"/ops/install\"><input name=\"id\" value=\"{}\" \
         placeholder=\"安装编号，或它的前 {PREFIX_MIN_BYTES} 位以上\" autocomplete=\"off\">\
         <button>查</button></form>",
        escape(&id)
    );
    if id.is_empty() {
        return page("按安装编号查", &body);
    }
    if !(PREFIX_MIN_BYTES..=32).contains(&id.len()) || !is_hex(&id, id.len()) {
        body.push_str("<p class=\"hot\">安装编号是 32 位小写十六进制，至少给出前 6 位。</p>");
        return page("按安装编号查", &body);
    }
    let at = lookup.page.unwrap_or(0);
    let store = lock(&server.telemetry.store);
    let Ok(found) = store.installs(&id, INSTALL_MAX_ROWS) else { return failed() };
    body.push_str(&install_rows(&found));
    if let [one] = found.as_slice() {
        let Ok(events) =
            store.events(&one.install, EVENT_PAGE_ROWS, at.saturating_mul(EVENT_PAGE_ROWS))
        else {
            return failed();
        };
        body.push_str(&event_rows(&one.install, &events, at));
    }
    page("按安装编号查", &body)
}

#[derive(Deserialize)]
pub(super) struct Listing {
    receipt: Option<String>,
    page: Option<usize>,
}

fn feedback_rows(rows: &[Feedback]) -> String {
    let mut html = String::from(
        "<div class=\"wide\"><table><tr><th>回执码</th><th>时间（UTC）</th><th>版本</th>\
         <th>安装</th><th>说明</th><th>诊断包</th></tr>",
    );
    for row in rows {
        let bundle = if row.bundle_bytes > 0 {
            format!(
                "<a href=\"/ops/feedback/bundle?receipt={}\">下载</a> <span class=\"k\">{} KiB</span>",
                escape(&row.receipt),
                row.bundle_bytes / 1024
            )
        } else {
            "<span class=\"k\">无</span>".to_owned()
        };
        html.push_str(&format!(
            "<tr><td><code>{}</code></td><td>{}</td><td><code>{}</code><div class=\"k\">{} {}</div></td>\
             <td>{}</td><td><div class=\"note\">{}</div></td><td>{bundle}</td></tr>",
            escape(&row.receipt),
            when(row.at_ms),
            escape(&row.version),
            escape(&row.os),
            escape(&row.arch),
            row.install.as_deref().map_or_else(|| "<span class=\"k\">未附</span>".to_owned(), install_link),
            escape(&row.note)
        ));
    }
    if rows.is_empty() {
        html.push_str("<tr><td colspan=\"6\" class=\"k\">没有反馈。</td></tr>");
    }
    html.push_str("</table></div>");
    html
}

pub(super) async fn feedback_list(
    _: Operator,
    State(server): State<Arc<Server>>,
    Query(listing): Query<Listing>,
) -> Response {
    let receipt = listing.receipt.unwrap_or_default().trim().to_ascii_uppercase();
    let at = listing.page.unwrap_or(0);
    let mut body = format!(
        "<form method=\"get\" action=\"/ops/feedback\"><input name=\"receipt\" value=\"{}\" \
         placeholder=\"回执码（8 位）\" autocomplete=\"off\"><button>查</button></form>",
        escape(&receipt)
    );
    let wanted = (!receipt.is_empty()).then_some(receipt.as_str());
    if wanted.is_some_and(|receipt| !feedback::is_receipt(receipt)) {
        body.push_str("<p class=\"hot\">回执码是 8 位，由 2–9 和不含 I、O 的大写字母组成。</p>");
        return page("反馈", &body);
    }
    let skip = at.saturating_mul(FEEDBACK_PAGE_ROWS);
    let Ok(rows) = lock(&server.telemetry.store).feedback(wanted, FEEDBACK_PAGE_ROWS, skip) else {
        return failed();
    };
    body.push_str(&format!(
        "<p class=\"k\">新的在前，每页 {FEEDBACK_PAGE_ROWS} 份，保留 30 天。</p>"
    ));
    body.push_str(&feedback_rows(&rows));
    body.push_str("<p>");
    if at > 0 {
        body.push_str(&format!("<a href=\"/ops/feedback?page={}\">上一页</a> ", at - 1));
    }
    if wanted.is_none() && rows.len() == FEEDBACK_PAGE_ROWS {
        body.push_str(&format!("<a href=\"/ops/feedback?page={}\">下一页</a>", at + 1));
    }
    body.push_str("</p>");
    page("反馈", &body)
}

#[derive(Deserialize)]
pub(super) struct Wanted {
    receipt: String,
}

pub(super) async fn bundle(
    _: Operator,
    State(server): State<Arc<Server>>,
    Query(wanted): Query<Wanted>,
) -> Response {
    if !feedback::is_receipt(&wanted.receipt) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Ok(bytes) = std::fs::read(feedback::path(&server.config.data, &wanted.receipt)) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let name = format!("attachment; filename=\"zutalk-feedback-{}.zip\"", wanted.receipt);
    let Ok(name) = HeaderValue::from_str(&name) else { return failed() };
    let headers = [
        (header::CONTENT_TYPE, HeaderValue::from_static("application/zip")),
        (header::CONTENT_DISPOSITION, name),
        (header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff")),
    ];
    (headers, bytes).into_response()
}
