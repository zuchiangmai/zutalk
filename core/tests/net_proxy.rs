use futures_util::{SinkExt, StreamExt};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::accept_async;
use tokio_tungstenite::tungstenite::Message;
use zutalk_core::live::wire::dial_with_proxy;
use zutalk_core::rt::http::{
    HAPPY_EYEBALLS_DELAY_MS, ProxyKind, ProxySource, ProxyTarget, SystemProxies,
    happy_eyeballs_race, interleave_families, parse_proxy_target, select_proxy,
};
use zutalk_core::rt::supervise::End;

#[test]
fn proxy_selection_honors_scheme_no_proxy_loopback_and_system_socks() {
    let mut env = BTreeMap::new();
    env.insert("HTTPS_PROXY".to_string(), "http://user:secret@10.0.0.2:7890".to_string());
    env.insert("NO_PROXY".to_string(), ".internal.example,api.direct.org:443".to_string());
    let sys = SystemProxies::default();

    let picked =
        select_proxy("wss://stt-rt.soniox.com/transcribe-websocket", &env, &sys).expect("proxy");
    assert_eq!(picked.kind, ProxyKind::Http);
    assert_eq!(picked.source, ProxySource::Env);
    assert_eq!(picked.host, "10.0.0.2");
    assert_eq!(picked.port, 7890);
    assert_eq!(picked.auth, Some(("user".into(), "secret".into())));

    assert!(select_proxy("http://127.0.0.1:8787/api", &env, &sys).is_none());
    assert!(select_proxy("ws://[::1]:9000/ws", &env, &sys).is_none());
    assert!(select_proxy("https://localhost:3000/test", &env, &sys).is_none());
    assert!(select_proxy("wss://node.internal.example/ws", &env, &sys).is_none());
    assert!(select_proxy("https://api.direct.org/v1", &env, &sys).is_none());

    let empty_env = BTreeMap::new();
    let sys_socks = SystemProxies {
        http: None,
        https: None,
        socks: Some("socks5://127.0.0.1:1080".into()),
        exceptions: vec!["*.local".into(), "zuchiangmai.internal".into()],
    };
    let socks_picked =
        select_proxy("wss://stt-rt.soniox.com/transcribe-websocket", &empty_env, &sys_socks)
            .expect("system socks proxy");
    assert_eq!(socks_picked.kind, ProxyKind::Socks5);
    assert_eq!(socks_picked.source, ProxySource::System);
    assert_eq!(socks_picked.host, "127.0.0.1");
    assert_eq!(socks_picked.port, 1080);
    assert!(socks_picked.reqwest_url.starts_with("socks5h://"));
    assert!(select_proxy("https://printer.local/status", &empty_env, &sys_socks).is_none());
    assert!(select_proxy("https://zuchiangmai.internal/api", &empty_env, &sys_socks).is_none());
}

#[tokio::test]
async fn happy_eyeballs_interleaves_address_families_and_races_stalled_first_candidate() {
    let v4_a = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 1)), 443);
    let v4_b = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 2)), 443);
    let v6_a = SocketAddr::new(IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1)), 443);
    let v6_b = SocketAddr::new(IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 2)), 443);

    let ordered = interleave_families(&[v6_a, v6_b, v4_a, v4_b]);
    assert_eq!(ordered, vec![v6_a, v4_a, v6_b, v4_b]);

    let started = Instant::now();
    let winner = happy_eyeballs_race(&[v6_a, v4_a], HAPPY_EYEBALLS_DELAY_MS, |addr| async move {
        if addr == v6_a {
            tokio::time::sleep(Duration::from_millis(10_000)).await;
            Err(End::Retry("connect"))
        } else {
            tokio::time::sleep(Duration::from_millis(20)).await;
            Ok(addr)
        }
    })
    .await
    .expect("second candidate wins");
    let elapsed_ms = started.elapsed().as_millis() as u64;
    assert_eq!(winner, v4_a);
    assert!(
        (HAPPY_EYEBALLS_DELAY_MS..900).contains(&elapsed_ms),
        "expected ~270ms staggered fallback, took {elapsed_ms}ms"
    );

    let fast_started = Instant::now();
    let fast_winner =
        happy_eyeballs_race(&[v6_a, v4_a], HAPPY_EYEBALLS_DELAY_MS, |addr| async move {
            if addr == v6_a { Err(End::Retry("connect")) } else { Ok(addr) }
        })
        .await
        .expect("immediate fallback on fast error");
    assert_eq!(fast_winner, v4_a);
    assert!(fast_started.elapsed() < Duration::from_millis(100));
}

#[tokio::test]
async fn websocket_dials_through_http_connect_proxy_and_exchanges_frames() {
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.expect("ws bind");
    let ws_addr = ws_listener.local_addr().expect("ws addr");
    let ws_server = tokio::spawn(async move {
        let (stream, _) = ws_listener.accept().await.expect("ws accept");
        let mut ws = accept_async(stream).await.expect("ws handshake");
        let Some(Ok(Message::Text(msg))) = ws.next().await else { panic!("expected text") };
        ws.send(Message::text(format!("ack:{msg}"))).await.expect("ws reply");
    });

    let seen_connect = Arc::new(Mutex::new(String::new()));
    let seen_clone = seen_connect.clone();
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.expect("proxy bind");
    let proxy_addr = proxy_listener.local_addr().expect("proxy addr");
    let proxy_server = tokio::spawn(async move {
        let (mut client, _) = proxy_listener.accept().await.expect("proxy accept");
        let mut buf = Vec::new();
        let mut byte = [0u8; 1];
        while !buf.ends_with(b"\r\n\r\n") {
            client.read_exact(&mut byte).await.expect("read header");
            buf.push(byte[0]);
        }
        *seen_clone.lock().expect("lock") = String::from_utf8_lossy(&buf).into_owned();
        let mut upstream = TcpStream::connect(ws_addr).await.expect("connect upstream");
        client.write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n").await.expect("write 200");
        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    });

    let proxy: ProxyTarget =
        parse_proxy_target(&format!("http://alice:pw@{proxy_addr}"), ProxySource::Env)
            .expect("parse http proxy");
    let dial = dial_with_proxy(proxy);
    let mut wire = (dial)("ws://stt-rt.soniox.test:8080/transcribe-websocket")
        .await
        .expect("dial via http connect proxy");
    wire.send(Message::text("hello-http-proxy")).await.expect("ws send");
    let Some(Ok(Message::Text(reply))) = wire.next().await else { panic!("expected ws reply") };
    assert_eq!(reply.as_str(), "ack:hello-http-proxy");

    let req = seen_connect.lock().expect("lock").clone();
    assert!(req.starts_with("CONNECT stt-rt.soniox.test:8080 HTTP/1.1\r\n"), "{req}");
    assert!(req.contains("Proxy-Authorization: Basic YWxpY2U6cHc=\r\n"), "{req}");

    drop(wire);
    let _ = ws_server.await;
    let _ = proxy_server.await;
}

#[tokio::test]
async fn websocket_dials_through_socks5_proxy_and_exchanges_frames() {
    let ws_listener = TcpListener::bind("127.0.0.1:0").await.expect("ws bind");
    let ws_addr = ws_listener.local_addr().expect("ws addr");
    let ws_server = tokio::spawn(async move {
        let (stream, _) = ws_listener.accept().await.expect("ws accept");
        let mut ws = accept_async(stream).await.expect("ws handshake");
        let Some(Ok(Message::Text(msg))) = ws.next().await else { panic!("expected text") };
        ws.send(Message::text(format!("socks:{msg}"))).await.expect("ws reply");
    });

    let seen_target = Arc::new(Mutex::new((String::new(), 0u16)));
    let seen_clone = seen_target.clone();
    let proxy_listener = TcpListener::bind("127.0.0.1:0").await.expect("socks bind");
    let proxy_addr = proxy_listener.local_addr().expect("socks addr");
    let proxy_server = tokio::spawn(async move {
        let (mut client, _) = proxy_listener.accept().await.expect("socks accept");
        let mut greet_hdr = [0u8; 2];
        client.read_exact(&mut greet_hdr).await.expect("greet hdr");
        assert_eq!(greet_hdr[0], 0x05);
        let mut methods = vec![0u8; usize::from(greet_hdr[1])];
        client.read_exact(&mut methods).await.expect("methods");
        assert!(methods.contains(&0x00));
        client.write_all(&[0x05, 0x00]).await.expect("method reply");

        let mut req_hdr = [0u8; 4];
        client.read_exact(&mut req_hdr).await.expect("req hdr");
        assert_eq!(&req_hdr[..3], &[0x05, 0x01, 0x00]);
        assert_eq!(req_hdr[3], 0x03);
        let mut dlen = [0u8; 1];
        client.read_exact(&mut dlen).await.expect("domain len");
        let mut domain = vec![0u8; usize::from(dlen[0])];
        client.read_exact(&mut domain).await.expect("domain");
        let mut port_bytes = [0u8; 2];
        client.read_exact(&mut port_bytes).await.expect("port");
        *seen_clone.lock().expect("lock") =
            (String::from_utf8_lossy(&domain).into_owned(), u16::from_be_bytes(port_bytes));

        let mut upstream = TcpStream::connect(ws_addr).await.expect("connect upstream");
        client
            .write_all(&[0x05, 0x00, 0x00, 0x01, 127, 0, 0, 1, 0x00, 0x00])
            .await
            .expect("socks5 ok");
        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    });

    let proxy = parse_proxy_target(&format!("socks5://{proxy_addr}"), ProxySource::System)
        .expect("parse socks5 proxy");
    let dial = dial_with_proxy(proxy);
    let mut wire = (dial)("ws://stt-rt.soniox.test:9443/transcribe-websocket")
        .await
        .expect("dial via socks5 proxy");
    wire.send(Message::text("hello-socks5")).await.expect("ws send");
    let Some(Ok(Message::Text(reply))) = wire.next().await else { panic!("expected ws reply") };
    assert_eq!(reply.as_str(), "socks:hello-socks5");

    assert_eq!(*seen_target.lock().expect("lock"), ("stt-rt.soniox.test".to_string(), 9443u16));

    drop(wire);
    let _ = ws_server.await;
    let _ = proxy_server.await;
}
