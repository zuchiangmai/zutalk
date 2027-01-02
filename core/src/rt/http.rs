//! Bounded HTTP client construction, OS/env proxy resolution, and Happy Eyeballs TCP dialing.
//!
//! Centralizes TLS provider installation, proxy discovery (`HTTP CONNECT` and `SOCKS5`), and
//! staggered dual-stack/multi-address TCP racing so outbound HTTP and WebSocket connections share
//! one bounded transport policy.

use crate::rt::supervise::End;
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use reqwest::Client;
use std::collections::BTreeMap;
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, lookup_host};
use url::Url;

/// Socket connect timeout for outbound HTTP requests: matches lane `PATIENCE_MS` (`P1-18`).
pub const HTTP_CONNECT_TIMEOUT_MS: u64 = 10_000;
/// Idle socket read timeout for outbound HTTP requests: 120 s gives headroom above `pol`'s 90 s
/// LLM translation timeout and slow chunked uploads while still killing stalled connections.
pub const HTTP_READ_TIMEOUT_MS: u64 = 120_000;
/// RFC 8305 Happy Eyeballs stagger delay before starting the next candidate socket address.
pub const HAPPY_EYEBALLS_DELAY_MS: u64 = 250;
/// Upper bound on HTTP CONNECT proxy response headers so a broken proxy cannot grow memory.
const PROXY_HEADER_MAX_BYTES: usize = 8_192;
/// Maximum domain byte length encoded in a SOCKS5 domain-name address (`u8::MAX`).
const SOCKS_DOMAIN_MAX_BYTES: usize = 255;

const ENV_PROXY_KEYS: &[&str] = &[
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
];

/// Wire protocol spoken to an outbound proxy server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxyKind {
    Http,
    Socks5,
}

/// Where a resolved proxy configuration came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProxySource {
    Env,
    System,
}

/// Normalized outbound proxy endpoint ready for `reqwest` or WebSocket tunneling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyTarget {
    pub kind: ProxyKind,
    pub source: ProxySource,
    pub host: String,
    pub port: u16,
    pub auth: Option<(String, String)>,
    pub reqwest_url: String,
}

/// Snapshot of OS-level proxy settings (macOS `SCDynamicStore` or Windows Internet Settings).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemProxies {
    pub http: Option<String>,
    pub https: Option<String>,
    pub socks: Option<String>,
    pub exceptions: Vec<String>,
}

/// Builds an outbound HTTP client with the standard connect and idle-read timeouts.
pub fn client() -> Result<Client, End> {
    client_with_timeouts(HTTP_CONNECT_TIMEOUT_MS, HTTP_READ_TIMEOUT_MS)
}

/// Builds an outbound HTTP client with explicit millisecond connect and idle-read timeouts,
/// honoring environment and OS system proxies while bypassing loopback and `NO_PROXY` hosts.
pub fn client_with_timeouts(connect_ms: u64, read_ms: u64) -> Result<Client, End> {
    builder(connect_ms, read_ms).build().map_err(|_| End::Fatal("tls"))
}

pub(crate) fn reporting_client(timeout_ms: u64) -> Result<Client, End> {
    builder(timeout_ms, timeout_ms)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_millis(timeout_ms))
        .build()
        .map_err(|_| End::Fatal("tls"))
}

fn builder(connect_ms: u64, read_ms: u64) -> reqwest::ClientBuilder {
    install_tls_provider();
    Client::builder()
        .connect_timeout(Duration::from_millis(connect_ms))
        .read_timeout(Duration::from_millis(read_ms))
        .no_proxy()
        .proxy(reqwest::Proxy::custom(|url| {
            current_proxy_for(url.as_str()).and_then(|p| Url::parse(&p.reqwest_url).ok())
        }))
}

pub(crate) fn install_tls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default(); // dropped: installing the same TLS provider again is harmless
}

/// Parses a proxy URL (`http://`, `https://`, `socks5://`, `socks5h://`, `socks://`, or `host:port`).
pub fn parse_proxy_target(raw: &str, source: ProxySource) -> Option<ProxyTarget> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate =
        if trimmed.contains("://") { trimmed.to_owned() } else { format!("http://{trimmed}") };
    let parsed = Url::parse(&candidate).ok()?;
    let (kind, norm_scheme, default_port) = match parsed.scheme() {
        "http" => (ProxyKind::Http, "http", 80u16),
        "https" => (ProxyKind::Http, "https", 443u16),
        "socks5" | "socks5h" | "socks" => (ProxyKind::Socks5, "socks5h", 1080u16),
        _ => return None,
    };
    let raw_host = parsed.host_str()?;
    let host = raw_host.trim_start_matches('[').trim_end_matches(']').to_owned();
    if host.is_empty() {
        return None;
    }
    let port = parsed.port().unwrap_or(default_port);
    let auth = (!parsed.username().is_empty())
        .then(|| (parsed.username().to_owned(), parsed.password().unwrap_or_default().to_owned()));
    let host_for_url = if host.contains(':') { format!("[{host}]") } else { host.clone() };
    let mut reqwest_parsed = Url::parse(&format!("{norm_scheme}://{host_for_url}:{port}")).ok()?;
    if let Some((ref user, ref pass)) = auth {
        let _ = reqwest_parsed.set_username(user); // dropped: host-bearing URL always accepts username
        if !pass.is_empty() {
            let _ = reqwest_parsed.set_password(Some(pass)); // dropped: host-bearing URL always accepts password
        }
    }
    Some(ProxyTarget { kind, source, host, port, auth, reqwest_url: reqwest_parsed.into() })
}

/// Selects the outbound proxy for `target_url` from `env` and `sys`, bypassing loopback/link-local
/// addresses, `NO_PROXY` rules, and OS proxy exception patterns.
pub fn select_proxy(
    target_url: &str,
    env: &BTreeMap<String, String>,
    sys: &SystemProxies,
) -> Option<ProxyTarget> {
    let parsed = Url::parse(target_url).ok()?;
    let scheme = parsed.scheme();
    if !matches!(scheme, "http" | "https" | "ws" | "wss") {
        return None;
    }
    let raw_host = parsed.host_str()?;
    let host = raw_host.trim_start_matches('[').trim_end_matches(']').to_ascii_lowercase();
    if host.is_empty() || is_loopback_or_local(&host) {
        return None;
    }
    let port = parsed.port_or_known_default()?;
    if let Some(no_proxy) = env.get("NO_PROXY").or_else(|| env.get("no_proxy"))
        && no_proxy.split(',').any(|rule| matches_bypass(&host, port, rule))
    {
        return None;
    }
    let https_like = matches!(scheme, "https" | "wss");
    let env_keys: &[&str] = if https_like {
        &["HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"]
    } else {
        &["HTTP_PROXY", "http_proxy", "ALL_PROXY", "all_proxy"]
    };
    for key in env_keys {
        if let Some(val) = env.get(*key)
            && !val.trim().is_empty()
        {
            return parse_proxy_target(val, ProxySource::Env);
        }
    }
    if sys.exceptions.iter().any(|rule| matches_bypass(&host, port, rule)) {
        return None;
    }
    let sys_raw = if https_like {
        sys.https.as_deref().or(sys.http.as_deref()).or(sys.socks.as_deref())
    } else {
        sys.http.as_deref().or(sys.socks.as_deref())
    };
    sys_raw.and_then(|raw| parse_proxy_target(raw, ProxySource::System))
}

fn current_proxy_for(target_url: &str) -> Option<ProxyTarget> {
    let mut env = BTreeMap::new();
    for key in ENV_PROXY_KEYS {
        if let Ok(val) = std::env::var(key) {
            env.insert((*key).to_owned(), val);
        }
    }
    let sys = read_system_proxies();
    select_proxy(target_url, &env, &sys)
}

fn is_loopback_or_local(host: &str) -> bool {
    if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => v4.is_loopback() || v4.is_link_local(),
        Ok(IpAddr::V6(v6)) => v6.is_loopback() || v6.is_unicast_link_local(),
        Err(_) => false,
    }
}

fn matches_bypass(host: &str, port: u16, raw_rule: &str) -> bool {
    let rule = raw_rule.trim().to_ascii_lowercase();
    if rule.is_empty() {
        return false;
    }
    if rule == "*" || rule == "<local>" && !host.contains('.') {
        return true;
    }
    if let Some((net_str, prefix_str)) = rule.split_once('/')
        && let (Ok(IpAddr::V4(target_ip)), Ok(prefix)) =
            (host.parse::<IpAddr>(), prefix_str.parse::<u32>())
        && prefix <= 32
    {
        let padded = match net_str.split('.').count() {
            1 => format!("{net_str}.0.0.0"),
            2 => format!("{net_str}.0.0"),
            3 => format!("{net_str}.0"),
            _ => net_str.to_owned(),
        };
        if let Ok(IpAddr::V4(net_ip)) = padded.parse::<IpAddr>() {
            let mask = if prefix == 0 { 0 } else { u32::MAX << (32 - prefix) };
            return (u32::from(target_ip) & mask) == (u32::from(net_ip) & mask);
        }
    }
    let (rule_host, rule_port) = if !rule.starts_with('[')
        && let Some((h, p)) = rule.rsplit_once(':')
        && let Ok(parsed_port) = p.parse::<u16>()
    {
        (h, Some(parsed_port))
    } else {
        (rule.as_str(), None)
    };
    if let Some(expected_port) = rule_port
        && expected_port != port
    {
        return false;
    }
    let trimmed = rule_host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_start_matches("*.")
        .trim_start_matches('.');
    if trimmed.is_empty() {
        return false;
    }
    host == trimmed || host.strip_suffix(trimmed).is_some_and(|prefix| prefix.ends_with('.'))
}

/// Interleaves resolved socket addresses across IPv6 and IPv4 families (`RFC 8305`).
pub fn interleave_families(addrs: &[SocketAddr]) -> Vec<SocketAddr> {
    let first_is_v6 = addrs.first().is_none_or(SocketAddr::is_ipv6);
    let mut primary: Vec<SocketAddr> =
        addrs.iter().copied().filter(|a| a.is_ipv6() == first_is_v6).collect();
    let mut secondary: Vec<SocketAddr> =
        addrs.iter().copied().filter(|a| a.is_ipv6() != first_is_v6).collect();
    primary.reverse();
    secondary.reverse();
    let mut out = Vec::with_capacity(addrs.len());
    while !primary.is_empty() || !secondary.is_empty() {
        if let Some(a) = primary.pop() {
            out.push(a);
        }
        if let Some(b) = secondary.pop() {
            out.push(b);
        }
    }
    out
}

/// Races `candidates` with an `RFC 8305` stagger of `stagger_ms`, returning the first success and
/// cancelling remaining in-flight attempts on drop.
pub async fn happy_eyeballs_race<T, F, Fut>(
    candidates: &[SocketAddr],
    stagger_ms: u64,
    connect: F,
) -> Result<T, End>
where
    F: Fn(SocketAddr) -> Fut,
    Fut: Future<Output = Result<T, End>>,
{
    if candidates.is_empty() {
        return Err(End::Retry("connect"));
    }
    let mut attempts: FuturesUnordered<Fut> = FuturesUnordered::new();
    let mut next_idx = 1usize;
    attempts.push(connect(candidates[0]));
    let stagger = tokio::time::sleep(Duration::from_millis(stagger_ms));
    tokio::pin!(stagger);
    let mut last_err = End::Retry("connect");

    loop {
        tokio::select! {
            biased;
            maybe_res = attempts.next(), if !attempts.is_empty() => {
                match maybe_res {
                    Some(Ok(val)) => return Ok(val),
                    Some(Err(err)) => {
                        last_err = err;
                        if attempts.is_empty() {
                            if next_idx < candidates.len() {
                                attempts.push(connect(candidates[next_idx]));
                                next_idx += 1;
                                stagger.as_mut().reset(
                                    tokio::time::Instant::now() + Duration::from_millis(stagger_ms),
                                );
                            } else {
                                return Err(last_err);
                            }
                        }
                    }
                    None => return Err(last_err),
                }
            }
            () = &mut stagger, if next_idx < candidates.len() => {
                attempts.push(connect(candidates[next_idx]));
                next_idx += 1;
                stagger.as_mut().reset(
                    tokio::time::Instant::now() + Duration::from_millis(stagger_ms),
                );
            }
        }
    }
}

/// Connects to the first responsive address in `addrs` using Happy Eyeballs family interleaving.
pub async fn happy_eyeballs_connect(
    addrs: &[SocketAddr],
    stagger_ms: u64,
) -> Result<TcpStream, End> {
    let ordered = interleave_families(addrs);
    happy_eyeballs_race(&ordered, stagger_ms, |addr| async move {
        let stream = TcpStream::connect(addr).await.map_err(|_| End::Retry("connect"))?;
        let _ = stream.set_nodelay(true); // dropped: best-effort TCP_NODELAY on connected socket
        Ok(stream)
    })
    .await
}

async fn connect_host(host: &str, port: u16) -> Result<TcpStream, End> {
    let addrs: Vec<SocketAddr> =
        lookup_host((host, port)).await.map_err(|_| End::Retry("connect"))?.collect();
    happy_eyeballs_connect(&addrs, HAPPY_EYEBALLS_DELAY_MS).await
}

fn format_authority(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

async fn connect_http_tunnel(
    mut stream: TcpStream,
    proxy: &ProxyTarget,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream, End> {
    let authority = format_authority(target_host, target_port);
    let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some((ref user, ref pass)) = proxy.auth {
        let token = BASE64.encode(format!("{user}:{pass}").as_bytes());
        req.push_str(&format!("Proxy-Authorization: Basic {token}\r\n"));
    }
    req.push_str("\r\n");
    stream.write_all(req.as_bytes()).await.map_err(|_| End::Retry("connect"))?;

    let mut header = Vec::with_capacity(128);
    let mut byte = [0u8; 1];
    while !header.ends_with(b"\r\n\r\n") {
        if header.len() >= PROXY_HEADER_MAX_BYTES {
            return Err(End::Retry("connect"));
        }
        stream.read_exact(&mut byte).await.map_err(|_| End::Retry("connect"))?;
        header.push(byte[0]);
    }
    let first_line = std::str::from_utf8(&header)
        .ok()
        .and_then(|s| s.lines().next())
        .ok_or(End::Retry("connect"))?;
    let status_ok = first_line.split_whitespace().nth(1).is_some_and(|code| code == "200");
    if !status_ok {
        return Err(End::Retry("connect"));
    }
    Ok(stream)
}

async fn connect_socks5_tunnel(
    mut stream: TcpStream,
    proxy: &ProxyTarget,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream, End> {
    if proxy.auth.is_some() {
        stream.write_all(&[0x05, 0x02, 0x00, 0x02]).await.map_err(|_| End::Retry("connect"))?;
    } else {
        stream.write_all(&[0x05, 0x01, 0x00]).await.map_err(|_| End::Retry("connect"))?;
    }
    let mut method_reply = [0u8; 2];
    stream.read_exact(&mut method_reply).await.map_err(|_| End::Retry("connect"))?;
    if method_reply[0] != 0x05 {
        return Err(End::Retry("connect"));
    }
    match method_reply[1] {
        0x00 => {}
        0x02 => {
            let Some((ref user, ref pass)) = proxy.auth else {
                return Err(End::Retry("connect"));
            };
            let (ub, pb) = (user.as_bytes(), pass.as_bytes());
            if ub.len() > SOCKS_DOMAIN_MAX_BYTES || pb.len() > SOCKS_DOMAIN_MAX_BYTES {
                return Err(End::Retry("connect"));
            }
            let mut auth_msg = Vec::with_capacity(3 + ub.len() + pb.len());
            auth_msg.push(0x01);
            auth_msg.push(ub.len() as u8);
            auth_msg.extend_from_slice(ub);
            auth_msg.push(pb.len() as u8);
            auth_msg.extend_from_slice(pb);
            stream.write_all(&auth_msg).await.map_err(|_| End::Retry("connect"))?;
            let mut auth_reply = [0u8; 2];
            stream.read_exact(&mut auth_reply).await.map_err(|_| End::Retry("connect"))?;
            if auth_reply[1] != 0x00 {
                return Err(End::Retry("connect"));
            }
        }
        _ => return Err(End::Retry("connect")),
    }

    let mut connect_req = Vec::with_capacity(7 + target_host.len());
    connect_req.extend_from_slice(&[0x05, 0x01, 0x00]);
    match target_host.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => {
            connect_req.push(0x01);
            connect_req.extend_from_slice(&v4.octets());
        }
        Ok(IpAddr::V6(v6)) => {
            connect_req.push(0x04);
            connect_req.extend_from_slice(&v6.octets());
        }
        Err(_) => {
            let domain = target_host.as_bytes();
            if domain.is_empty() || domain.len() > SOCKS_DOMAIN_MAX_BYTES {
                return Err(End::Retry("connect"));
            }
            connect_req.push(0x03);
            connect_req.push(domain.len() as u8);
            connect_req.extend_from_slice(domain);
        }
    }
    connect_req.extend_from_slice(&target_port.to_be_bytes());
    stream.write_all(&connect_req).await.map_err(|_| End::Retry("connect"))?;

    let mut reply_hdr = [0u8; 4];
    stream.read_exact(&mut reply_hdr).await.map_err(|_| End::Retry("connect"))?;
    if reply_hdr[0] != 0x05 || reply_hdr[1] != 0x00 {
        return Err(End::Retry("connect"));
    }
    let drain_len = match reply_hdr[3] {
        0x01 => 4 + 2,
        0x04 => 16 + 2,
        0x03 => {
            let mut dlen = [0u8; 1];
            stream.read_exact(&mut dlen).await.map_err(|_| End::Retry("connect"))?;
            usize::from(dlen[0]) + 2
        }
        _ => return Err(End::Retry("connect")),
    };
    let mut rest = vec![0u8; drain_len];
    stream.read_exact(&mut rest).await.map_err(|_| End::Retry("connect"))?;
    Ok(stream)
}

/// Opens a TCP tunnel through `proxy` to `target_host:target_port`.
pub async fn connect_via_proxy(
    proxy: &ProxyTarget,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream, End> {
    let stream = connect_host(&proxy.host, proxy.port).await?;
    match proxy.kind {
        ProxyKind::Http => connect_http_tunnel(stream, proxy, target_host, target_port).await,
        ProxyKind::Socks5 => connect_socks5_tunnel(stream, proxy, target_host, target_port).await,
    }
}

fn parse_endpoint_host_port(endpoint: &str) -> Result<(String, u16), End> {
    let parsed = Url::parse(endpoint).map_err(|_| End::Retry("connect"))?;
    let host = parsed
        .host_str()
        .map(|h| h.trim_start_matches('[').trim_end_matches(']').to_owned())
        .filter(|h| !h.is_empty())
        .ok_or(End::Retry("connect"))?;
    let port = parsed.port_or_known_default().ok_or(End::Retry("connect"))?;
    Ok((host, port))
}

/// Opens a TCP stream to `endpoint` through an explicit `proxy`.
pub async fn connect_endpoint_via(endpoint: &str, proxy: &ProxyTarget) -> Result<TcpStream, End> {
    install_tls_provider();
    let (host, port) = parse_endpoint_host_port(endpoint)?;
    connect_via_proxy(proxy, &host, port).await
}

/// Opens a TCP stream (direct Happy Eyeballs or env/system proxy tunnel) for `endpoint`.
/// If an OS system proxy refuses or fails the tunnel, falls back to direct Happy Eyeballs so a
/// closed local proxy app does not strand live captions.
pub async fn connect_endpoint(endpoint: &str) -> Result<TcpStream, End> {
    install_tls_provider();
    let (host, port) = parse_endpoint_host_port(endpoint)?;
    match current_proxy_for(endpoint) {
        Some(proxy) => match connect_via_proxy(&proxy, &host, port).await {
            Ok(stream) => Ok(stream),
            Err(_) if proxy.source == ProxySource::System => connect_host(&host, port).await,
            Err(err) => Err(err),
        },
        None => connect_host(&host, port).await,
    }
}

#[cfg(target_os = "macos")]
fn read_system_proxies() -> SystemProxies {
    use system_configuration::core_foundation::array::CFArray;
    use system_configuration::core_foundation::base::{CFType, CFTypeRef, TCFType};
    use system_configuration::core_foundation::dictionary::CFDictionary;
    use system_configuration::core_foundation::number::CFNumber;
    use system_configuration::core_foundation::string::{CFString, CFStringRef};
    use system_configuration::dynamic_store::SCDynamicStoreBuilder;
    use system_configuration::sys::schema_definitions::{
        kSCPropNetProxiesExceptionsList, kSCPropNetProxiesHTTPEnable, kSCPropNetProxiesHTTPPort,
        kSCPropNetProxiesHTTPProxy, kSCPropNetProxiesHTTPSEnable, kSCPropNetProxiesHTTPSPort,
        kSCPropNetProxiesHTTPSProxy, kSCPropNetProxiesSOCKSEnable, kSCPropNetProxiesSOCKSPort,
        kSCPropNetProxiesSOCKSProxy,
    };

    fn read_entry(
        map: &CFDictionary<CFString, CFType>,
        enable_key: CFStringRef,
        host_key: CFStringRef,
        port_key: CFStringRef,
        scheme: &str,
    ) -> Option<String> {
        let enabled = map
            .find(enable_key)
            .and_then(|v| v.downcast::<CFNumber>())
            .and_then(|n| n.to_i32())
            .unwrap_or(0)
            == 1;
        if !enabled {
            return None;
        }
        let host = map
            .find(host_key)
            .and_then(|v| v.downcast::<CFString>())
            .map(|s| s.to_string())
            .filter(|s| !s.trim().is_empty())?;
        let port =
            map.find(port_key).and_then(|v| v.downcast::<CFNumber>()).and_then(|n| n.to_i32());
        let host_fmt =
            if host.contains(':') && !host.starts_with('[') { format!("[{host}]") } else { host };
        match port {
            Some(p) if p > 0 => Some(format!("{scheme}://{host_fmt}:{p}")),
            _ => Some(format!("{scheme}://{host_fmt}")),
        }
    }

    let Some(store) = SCDynamicStoreBuilder::new("zutalk").build() else {
        return SystemProxies::default();
    };
    let Some(map) = store.get_proxies() else {
        return SystemProxies::default();
    };
    let http = read_entry(
        &map,
        unsafe { kSCPropNetProxiesHTTPEnable },
        unsafe { kSCPropNetProxiesHTTPProxy },
        unsafe { kSCPropNetProxiesHTTPPort },
        "http",
    );
    let https = read_entry(
        &map,
        unsafe { kSCPropNetProxiesHTTPSEnable },
        unsafe { kSCPropNetProxiesHTTPSProxy },
        unsafe { kSCPropNetProxiesHTTPSPort },
        "http",
    );
    let socks = read_entry(
        &map,
        unsafe { kSCPropNetProxiesSOCKSEnable },
        unsafe { kSCPropNetProxiesSOCKSProxy },
        unsafe { kSCPropNetProxiesSOCKSPort },
        "socks5h",
    );
    let exceptions = map
        .find(unsafe { kSCPropNetProxiesExceptionsList })
        .and_then(|v| v.downcast::<CFArray>())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| {
                    let cf = unsafe { CFType::wrap_under_get_rule(*item as CFTypeRef) };
                    cf.downcast::<CFString>().map(|s| s.to_string())
                })
                .collect()
        })
        .unwrap_or_default();
    SystemProxies { http, https, socks, exceptions }
}

#[cfg(target_os = "windows")]
fn read_system_proxies() -> SystemProxies {
    let Ok(settings) = windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings")
    else {
        return SystemProxies::default();
    };
    if settings.get_u32("ProxyEnable").unwrap_or(0) != 1 {
        return SystemProxies::default();
    }
    let Ok(raw_server) = settings.get_string("ProxyServer") else {
        return SystemProxies::default();
    };
    let mut out = SystemProxies::default();
    if raw_server.contains('=') {
        for part in raw_server.split(';') {
            let Some((k, v)) = part.split_once('=') else { continue };
            let v = v.trim();
            if v.is_empty() {
                continue;
            }
            match k.trim().to_ascii_lowercase().as_str() {
                "http" => out.http = Some(format!("http://{v}")),
                "https" => out.https = Some(format!("http://{v}")),
                "socks" => out.socks = Some(format!("socks5h://{v}")),
                _ => {}
            }
        }
    } else if !raw_server.trim().is_empty() {
        let v = raw_server.trim();
        out.http = Some(format!("http://{v}"));
        out.https = Some(format!("http://{v}"));
    }
    if let Ok(override_str) = settings.get_string("ProxyOverride") {
        out.exceptions = override_str
            .split(';')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
    }
    out
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn read_system_proxies() -> SystemProxies {
    SystemProxies::default()
}
