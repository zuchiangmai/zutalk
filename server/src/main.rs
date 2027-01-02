//! One process. What it needs comes from the environment. The two master keys, and the old
//! invite service's admin token, are read here and go nowhere but to their services.

use axum::http::StatusCode;
use std::{sync::Arc, time::Duration};
use zu::Doc;
use zutalk_server::{
    BoxFuture, Config, DEFAULT_DAILY_OPENROUTER_TIMES, DEFAULT_DAILY_SONIOX_TIMES, Directory,
    Hosts, Invites, OpenRouter, Refusal, Server, Soniox, Telegram, ops::OPS_KEY_MIN_BYTES, serve,
};

/// How long a DID's host has to give its document; the same as for any upstream
/// (`ledger.rs`). Origin to be traced.
const DIRECTORY_WAIT_MS: u64 = 10_000;

/// How long a city's host has to answer one page of a query; the same as for a DID's document.
const CITY_HOST_WAIT_MS: u64 = 10_000;

/// The largest answer read from a city's host. A page of governance records is a few hundred
/// bytes a record; this holds a page far larger than a host sends.
const CITY_ANSWER_MAX_BYTES: usize = 16 * 1024 * 1024;

/// A city's host, asked over HTTPS where the city's DID document says (`zutalk_server::host_of`).
struct Web(reqwest::Client);

impl Hosts for Web {
    fn get<'a>(&'a self, url: &'a str) -> BoxFuture<'a, Option<Vec<u8>>> {
        Box::pin(async move {
            let wait = Duration::from_millis(CITY_HOST_WAIT_MS);
            let mut answer = self.0.get(url).timeout(wait).send().await.ok()?;
            if answer.status() != StatusCode::OK {
                return None;
            }
            let mut body = Vec::new();
            while let Some(chunk) = answer.chunk().await.ok()? {
                body.extend_from_slice(&chunk);
                if body.len() > CITY_ANSWER_MAX_BYTES {
                    return None;
                }
            }
            Some(body)
        })
    }
}

/// DID documents fetched where `zu::did::url` says, each time: only requests that spend or
/// make something are checked, and those are few.
struct Resolver(reqwest::Client);

impl Directory for Resolver {
    fn doc<'a>(&'a self, did: &'a str) -> BoxFuture<'a, Result<Doc, Refusal>> {
        let (signer, away) = (
            Refusal(StatusCode::FORBIDDEN, "signer"),
            Refusal(StatusCode::BAD_GATEWAY, "directory"),
        );
        Box::pin(async move {
            let url = zu::did::url(did, false).map_err(|_| signer)?;
            let fetched =
                self.0.get(url).timeout(Duration::from_millis(DIRECTORY_WAIT_MS)).send().await;
            let fetched = fetched.and_then(|answer| answer.error_for_status()).map_err(|_| away)?;
            zu::did::resolve(did, &fetched.bytes().await.map_err(|_| away)?).map_err(|_| signer)
        })
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // One TLS provider in the whole workspace, as in the core: ring.
    _ = rustls::crypto::ring::default_provider().install_default(); // dropped: installing the same TLS provider again is harmless
    let env = |name: &str, or: &str| std::env::var(name).unwrap_or_else(|_| or.to_owned());
    // The log first, beside the ledger and the rooms, and on standard error for whoever deploys.
    let (data, level) = (env("ZUTALK_DATA", "data"), std::env::var("ZUTALK_LOG").ok());
    let level = zutalk_log::Level::from_setting(level.as_deref());
    let logs = std::path::Path::new(&data).join("logs");
    let _log = match zutalk_log::install(&logs, "zutalk-server", level, true) {
        Ok(guard) => Some(guard),
        Err(error) => {
            eprintln!("zutalk-server has no log: {error}"); // before the log: none
            None
        }
    };
    zutalk_log::info!("server.start", version = env!("CARGO_PKG_VERSION"));
    let coordinators = env("ZUTALK_COORDINATORS", "");
    let coordinators = coordinators.split(',').filter(|did| !did.is_empty()).map(str::to_owned);
    let origin = env("ZUTALK_ORIGIN", "http://127.0.0.1:8000");
    let mut config = Config::new(&origin, data, coordinators.collect());
    // The cities whose coordinators' grants count, by each city's governance chain.
    let cities = env("ZUTALK_CITIES", "");
    config.cities =
        cities.split(',').map(str::trim).filter(|did| !did.is_empty()).map(str::to_owned).collect();
    if let Some(wrong) = config.cities.iter().find(|did| !zu::did::is_did(did)) {
        return Err(format!("ZUTALK_CITIES: {wrong} is not a DID").into());
    }
    zutalk_log::info!("server.cities", cities = config.cities.len());
    config.daily = [
        env("ZUTALK_DAILY_SONIOX", &DEFAULT_DAILY_SONIOX_TIMES.to_string()).parse()?,
        env("ZUTALK_DAILY_OPENROUTER", &DEFAULT_DAILY_OPENROUTER_TIMES.to_string()).parse()?,
    ];
    let http = reqwest::Client::new();
    // The 0.8 line's invite service: its `ZULANGUE_ADMIN_TOKEN`, so that claims retire invites.
    let (url, key) =
        (env("INVITES_URL", "https://zulangue-invite.exe.xyz"), env("INVITES_TOKEN", ""));
    config.invites = Some(Invites { http: http.clone(), url, key });
    let soniox = Soniox {
        http: http.clone(),
        url: env("SONIOX_URL", "https://api.soniox.com"),
        key: env("SONIOX_API_KEY", ""),
        // A second of stream came to about 46 µ$ over the 0.8 line, translation included.
        micros_per_s: env("SONIOX_MICROS_PER_SECOND", "50").parse()?,
        // Charged whole, so short: a lane hands over to a fresh key at a pause.
        cap_s: env("SONIOX_SESSION_CAP_S", "300").parse()?,
    };
    let openrouter = OpenRouter {
        http: http.clone(),
        url: env("OPENROUTER_URL", "https://openrouter.ai/api/v1"),
        key: env("OPENROUTER_MANAGEMENT_KEY", ""),
        // Charged whole, so small: a long write leases again.
        slice: env("OPENROUTER_SLICE_MICROS", "100000").parse()?,
    };
    let secret = |name: &str| std::env::var(name).ok().filter(|value| !value.is_empty());
    config.watch.ops_key = secret("ZUTALK_OPS_KEY");
    if config.watch.ops_key.as_ref().is_some_and(|key| key.len() < OPS_KEY_MIN_BYTES) {
        return Err(format!("ZUTALK_OPS_KEY: shorter than {OPS_KEY_MIN_BYTES} bytes").into());
    }
    config.watch.source_header = secret("ZUTALK_SOURCE_HEADER");
    config.watch.telegram = match (secret("TELEGRAM_BOT_TOKEN"), secret("TELEGRAM_CHAT_ID")) {
        (Some(token), Some(chat)) => Some(Telegram {
            http: http.clone(),
            api: env("TELEGRAM_API", "https://api.telegram.org"),
            token,
            chat,
        }),
        (None, None) => None,
        _ => return Err("TELEGRAM_BOT_TOKEN and TELEGRAM_CHAT_ID go together".into()),
    };
    zutalk_log::info!(
        "server.watch",
        pages = config.watch.ops_key.is_some(),
        bot = config.watch.telegram.is_some(),
        header = config.watch.source_header.is_some()
    );
    let (directory, hosts) = (Arc::new(Resolver(http.clone())), Arc::new(Web(http)));
    let server = Server::open(config, directory, hosts, [Arc::new(soniox), Arc::new(openrouter)])?;
    let listener = tokio::net::TcpListener::bind(env("ZUTALK_LISTEN", "127.0.0.1:8000")).await?;
    Ok(serve(listener, server).await?)
}
