//! Where secrets live, what the 0.8 app left behind, and an identity made on this device.

use crate::common;
use crate::hub::STORE;
use std::fs;
use std::path::Path;
use wiremock::matchers::method;
use wiremock::{Mock, MockServer, ResponseTemplate};
use zutalk_core::id::keys::{self, Secret};
use zutalk_core::rt::supervise::End;

/// Runs macOS file-store tests in a child invocation under `cargo test` so `keys::open_store`
/// does not switch the shared test binary away from `keyring_core::mock::Store`.
fn isolated_macos_store(test_name: &str) -> bool {
    if !cfg!(target_os = "macos")
        || std::env::var_os("NEXTEST_EXECUTION_MODE").is_some()
        || std::env::var_os("ZUTALK_KEYS_CHILD").is_some()
    {
        return false;
    }
    let status = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .env("ZUTALK_KEYS_CHILD", "1")
        .args(["--exact", &format!("keys::{test_name}"), "--nocapture"])
        .status()
        .expect("isolated child runs");
    assert!(status.success(), "keys::{test_name} failed in isolated child");
    true
}

/// Secrets kept under `dir`, as the app keeps them on macOS; elsewhere a store in memory.
fn store(dir: &Path) {
    if cfg!(target_os = "macos") {
        keys::open_store(dir).expect("the store opens");
    } else {
        keyring_core::set_default_store(keyring_core::mock::Store::new().expect("a mock store"));
    }
}

#[test]
fn a_secret_is_kept_replaced_and_forgotten_by_its_name() {
    if isolated_macos_store("a_secret_is_kept_replaced_and_forgotten_by_its_name") {
        return;
    }
    let _one = STORE.blocking_lock();
    let dir = tempfile::tempdir().expect("a folder");
    store(dir.path());
    assert!(keys::get("soniox").expect("it reads").is_none());
    keys::set("soniox", Some(b"sk-first")).expect("it is kept");
    keys::set("openrouter", Some(b"or-key")).expect("it is kept");
    keys::set("soniox", Some(b"sk-second")).expect("it is replaced");
    assert_eq!(
        keys::get("soniox").expect("it reads").as_deref().map(Vec::as_slice),
        Some(&b"sk-second"[..])
    );
    keys::set("soniox", None).expect("it is forgotten");
    keys::set("never-kept", None).expect("forgetting nothing is no error");
    assert!(keys::get("soniox").expect("it reads").is_none());
    assert_eq!(
        keys::get("openrouter").expect("it reads").as_deref().map(Vec::as_slice),
        Some(&b"or-key"[..])
    );
    // A secret does not print.
    assert_eq!(format!("{:?}", Secret::new("sk-second")), "Secret(…)");
}

/// On macOS, while releases are ad-hoc signed, secrets live in one file only this account can
/// read, in a folder only it can enter; written whole, so nothing is left beside it.
#[cfg(target_os = "macos")]
#[test]
fn on_macos_secrets_live_in_one_file_only_this_account_can_read() {
    use std::os::unix::fs::PermissionsExt;
    if isolated_macos_store("on_macos_secrets_live_in_one_file_only_this_account_can_read") {
        return;
    }
    let _one = STORE.blocking_lock();
    let dir = tempfile::tempdir().expect("a folder");
    store(dir.path());
    let threads: Vec<_> = (0..8)
        .map(|n| std::thread::spawn(move || keys::set(&format!("k{n}"), Some(&[n; 32])).unwrap()))
        .collect();
    threads.into_iter().for_each(|thread| thread.join().unwrap());
    for n in 0..8 {
        let kept = keys::get(&format!("k{n}")).expect("it reads").expect("no change was lost");
        assert_eq!(kept.as_slice(), &[n; 32]);
    }
    let secrets = dir.path().join("Secrets");
    let names: Vec<_> = fs::read_dir(&secrets).unwrap().map(|e| e.unwrap().file_name()).collect();
    assert_eq!(names, ["secrets.json"]);
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!((mode(&secrets), mode(&secrets.join("secrets.json"))), (0o700, 0o600));
    // A file that does not read is said, not taken for an empty one.
    fs::write(secrets.join("secrets.json"), b"not json").unwrap();
    assert_eq!(keys::get("k1").err(), Some(End::Fatal("keys.store")));
    assert_eq!(keys::set("k1", None), Err(End::Fatal("keys.store")));
}

#[test]
fn the_old_apps_invite_is_read_from_its_one_file_left_as_it_is_and_carried_once() {
    if isolated_macos_store(
        "the_old_apps_invite_is_read_from_its_one_file_left_as_it_is_and_carried_once",
    ) {
        return;
    }
    let _one = STORE.blocking_lock();
    let dir = tempfile::tempdir().expect("a folder");
    store(dir.path());
    let file = dir.path().join("community-invite.json");
    assert!(keys::invite(&file).expect("none is no error").is_none());
    let json = br#"{"version":1,"accessToken":" zl-token \n"}"#;
    fs::write(&file, json).unwrap();
    let token = keys::invite(&file).expect("it reads").expect("there is one");
    assert_eq!(token.expose(), "zl-token");
    keys::carried(&token).expect("it is remembered");
    assert!(keys::invite(&file).expect("it reads").is_none(), "carried over, it is not sent again");
    assert_eq!(fs::read(&file).unwrap(), json, "the old file is left as it is");
    fs::write(&file, br#"{"version":1,"accessToken":"another"}"#).unwrap();
    assert_eq!(
        keys::invite(&file).expect("it reads").map(|t| t.expose().to_owned()).as_deref(),
        Some("another")
    );
    fs::write(&file, br#"{"version":1,"access_token":" zl-snake \n"}"#).unwrap();
    assert_eq!(
        keys::invite(&file).expect("it reads").map(|t| t.expose().to_owned()).as_deref(),
        Some("zl-snake")
    );
    for damaged in
        [&br#"{"version":2,"accessToken":"t"}"#[..], br#"{"version":1,"accessToken":" "}"#, b"{"]
    {
        fs::write(&file, damaged).unwrap();
        assert_eq!(keys::invite(&file).err(), Some(End::Fatal("invite.file")));
    }
}

/// did-zu.md § DID Creation: the genesis operation goes to the directory, and the identity is
/// kept only once the directory took it. Its rotation key is kept too, and reminded of.
#[tokio::test]
async fn an_identity_is_made_here_once_the_directory_takes_it() {
    if isolated_macos_store("an_identity_is_made_here_once_the_directory_takes_it") {
        return;
    }
    let _one = STORE.lock().await;
    let dir = tempfile::tempdir().expect("a folder");
    store(dir.path());
    let directory = MockServer::start().await;
    _ = rustls::crypto::ring::default_provider().install_default();
    let http = reqwest::Client::new();
    for (status, end) in [(400, End::Fatal("id.directory")), (503, End::Retry("server"))] {
        let refusing = Mock::given(method("POST")).respond_with(ResponseTemplate::new(status));
        let refusing = refusing.mount_as_scoped(&directory).await;
        assert_eq!(keys::create(&http, &directory.uri()).await.err(), Some(end));
        drop(refusing);
    }
    let away = keys::create(&http, "http://127.0.0.1:9").await.err();
    assert_eq!(away, Some(End::Retry("offline")));
    assert!(keys::kept().expect("it reads").is_none() && !keys::unsaved(), "nothing was kept");
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(200)).mount(&directory).await;
    let me = keys::create(&http, &directory.uri()).await.expect("it is made");
    let posted = directory.received_requests().await.unwrap();
    let posted = posted.last().unwrap();
    assert_eq!(posted.url.path(), format!("/{}", me.did));
    // What was posted is the operation the kernel makes: it resolves to the key kept here.
    let op: serde_json::Value = serde_json::from_slice(&posted.body).unwrap();
    let doc = zu::did::resolve(&me.did, &common::audit(&me.did, &op)).expect("it resolves");
    assert!(doc.key_now(&me.key.public()));
    let kept = keys::kept().expect("it reads").expect("it is kept");
    assert_eq!((kept.did, kept.key.public()), (me.did.clone(), me.key.public()));
    // The person is reminded of the rotation key until they say they saved it; it is kept on.
    assert!(keys::unsaved());
    keys::saved().expect("it is noted");
    assert!(
        !keys::unsaved() && keys::get("rotation").expect("it reads").is_some_and(|k| k.len() == 32)
    );
}

#[test]
fn who_signs_is_the_person_else_the_device_else_nobody() {
    use std::sync::Arc;
    use zu::SecretKey;
    use zutalk_core::id::keys::{Me, Who};

    let person_did = "did:zu:ewvi7nxzyoun6zhxrhs64oiz";
    let person = || Me { did: person_did.into(), key: Arc::new(SecretKey::from_seed(&[5; 32])) };
    let local_key = SecretKey::from_seed(&[7; 32]);
    let local_did = zu::did::local(&local_key.public());
    let local = || Me { did: local_did.clone(), key: Arc::new(SecretKey::from_seed(&[7; 32])) };

    type Case<'a> =
        (Option<Me>, Result<Me, End>, &'a str, Result<&'a str, &'a str>, Option<&'a str>);
    let cases: [Case<'_>; 4] = [
        (Some(person()), Ok(local()), "person", Ok(person_did), Some(person_did)),
        (Some(person()), Err(End::Fatal("keys.store")), "person", Ok(person_did), Some(person_did)),
        (None, Ok(local()), "local", Ok(local_did.as_str()), None),
        (None, Err(End::Fatal("keys.store")), "nobody", Err("keys.store"), None),
    ];

    for (kept, dev, expected_code, expected_me, expected_person) in cases {
        let who = Who::of(kept, dev);
        assert_eq!(who.code(), expected_code);
        assert_eq!(who.me().map(|m| m.did.as_str()), expected_me);
        assert_eq!(who.person().map(|m| m.did.as_str()), expected_person);
    }
}

#[test]
fn the_devices_identity_is_made_once_and_is_the_same_ever_after() {
    if isolated_macos_store("the_devices_identity_is_made_once_and_is_the_same_ever_after") {
        return;
    }
    let _one = STORE.blocking_lock();
    let dir = tempfile::tempdir().expect("a folder");
    store(dir.path());

    let (first, made_first) = keys::local().expect("first local identity");
    let (second, made_second) = keys::local().expect("second local identity");
    assert!(made_first);
    assert!(!made_second);
    assert!(first.did.starts_with("did:key:z6Mk"), "{}", first.did);
    assert_eq!(first.did, second.did);
    assert_eq!(first.key.public(), second.key.public());

    let path = zu::Path::new(&first.did, "talk/recording", "rec1").expect("a local path");
    let record =
        zu::Record::sign(&first.key, path, None, [], 1_800_000_000_000, None).expect("signed");
    assert_eq!(record.verify(|by, key, _| zu::did::local_key(by) == Some(*key), |_| None), Ok(()));
}

#[test]
fn a_key_comes_from_the_person_from_a_grant_or_from_nowhere() {
    use std::sync::Arc;
    use zu::SecretKey;
    use zutalk_core::id::keys::{Chain, From, Me, Ours, Service};

    let table = [
        (true, true, From::Own),
        (true, false, From::Own),
        (false, true, From::Granted),
        (false, false, From::Nowhere),
    ];
    for (own, person, expected) in table {
        assert_eq!(From::of(own, person), expected, "own={own} person={person}");
    }

    if isolated_macos_store("a_key_comes_from_the_person_from_a_grant_or_from_nowhere") {
        return;
    }
    let _one = STORE.blocking_lock();
    let dir = tempfile::tempdir().expect("a folder");
    store(dir.path());

    let _ = rustls::crypto::ring::default_provider().install_default();
    let ours = Ours::new(
        "https://127.0.0.1:9".into(),
        Me {
            did: "did:zu:ewvi7nxzyoun6zhxrhs64oiz".into(),
            key: Arc::new(SecretKey::from_seed(&[5; 32])),
        },
        reqwest::Client::new(),
    );
    let alone = Chain::new(None);
    let granted = Chain::new(Some(ours));

    assert_eq!(alone.from(Service::Soniox), From::Nowhere);
    assert_eq!(granted.from(Service::Soniox), From::Granted);

    alone.own(Service::Soniox, Some("sk-own")).expect("own key set");
    assert_eq!(alone.from(Service::Soniox), From::Own);
    assert_eq!(granted.from(Service::Soniox), From::Own);
    // Other services remain unaffected.
    assert_eq!(alone.from(Service::OpenRouter), From::Nowhere);
    assert_eq!(granted.from(Service::OpenRouter), From::Granted);

    use zutalk_core::id::keys::Keys;
    granted.refused(Service::Soniox);
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    assert_eq!(rt.block_on(granted.lease(Service::Soniox)).err(), Some(End::Fatal("keys.refused")));
    alone.own(Service::Soniox, None).expect("own key cleared");
    assert_eq!(alone.from(Service::Soniox), From::Nowhere);
    assert_eq!(granted.from(Service::Soniox), From::Granted);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn chain_leases_own_keys_from_memory_without_touching_secrets_file_on_live_path() {
    use zutalk_core::id::keys::{Chain, Keys, Service};

    if isolated_macos_store(
        "chain_leases_own_keys_from_memory_without_touching_secrets_file_on_live_path",
    ) {
        return;
    }
    let _one = STORE.lock().await;
    let dir = tempfile::tempdir().expect("a folder");
    store(dir.path());

    let chain = Chain::new(None);
    chain.own(Service::Soniox, Some("sk-live-ram")).expect("set own soniox key");

    // Temporarily sabotage secrets.json on disk: `Chain::lease` and `Chain::has_own` must serve
    // directly from the in-memory own-key cache without doing disk IO or contending on `FILE`,
    // while direct `keys::get` still reports disk corruption.
    let secrets_file = dir.path().join("Secrets").join("secrets.json");
    let saved_bytes = fs::read(&secrets_file).expect("read valid secrets");
    fs::write(&secrets_file, b"corrupt-on-disk").expect("corrupt disk copy");

    assert!(chain.has_own(Service::Soniox));
    let lease = chain.lease(Service::Soniox).await.expect("lease from RAM cache without disk IO");
    assert_eq!(lease.key.expose(), "sk-live-ram");
    assert_eq!(keys::get("soniox").err(), Some(End::Fatal("keys.store")));

    // Restore valid bytes so subsequent `own(None)` writes cleanly and updates RAM cache.
    fs::write(&secrets_file, saved_bytes).expect("restore valid secrets");
    chain.own(Service::Soniox, None).expect("clear own key");
    assert!(!chain.has_own(Service::Soniox));
}

#[tokio::test]
async fn ours_ask_stamps_strictly_monotonic_record_timestamps() {
    use std::sync::{Arc, Mutex};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};
    use zu::SecretKey;
    use zutalk_core::id::keys::{Me, Ours};

    let server = MockServer::start().await;
    let seen_at = Arc::new(Mutex::new(Vec::<i64>::new()));
    let seen_ref = seen_at.clone();
    Mock::given(method("POST"))
        .and(path("/ping"))
        .respond_with(move |req: &Request| {
            let body: serde_json::Value = req.body_json().expect("json");
            let at = body["record"]["at"].as_i64().expect("record.at");
            seen_ref.lock().unwrap().push(at);
            ResponseTemplate::new(200).set_body_json(serde_json::json!({ "ok": true }))
        })
        .mount(&server)
        .await;

    let ours = Ours::new(
        server.uri(),
        Me {
            did: "did:zu:ewvi7nxzyoun6zhxrhs64oiz".into(),
            key: Arc::new(SecretKey::from_seed(&[9; 32])),
        },
        zutalk_core::rt::http::client().expect("http"),
    );
    let cloned = ours.with_server(server.uri());
    for i in 0..8 {
        let client = if i % 2 == 0 { &ours } else { &cloned };
        client.ask("ping", "talk/ping", serde_json::json!({ "n": i })).await.expect("ask");
    }
    let stamps = seen_at.lock().unwrap();
    assert_eq!(stamps.len(), 8);
    for pair in stamps.windows(2) {
        assert!(pair[1] > pair[0], "timestamps must be strictly monotonic: {stamps:?}");
    }
}

#[tokio::test]
async fn chain_resets_live_sent_ms_when_reopening_after_zu_svc_gone() {
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};
    use zu::{SecretKey, Value};
    use zutalk_core::id::keys::{Chain, Keys, Me, Ours, Service};

    if isolated_macos_store("chain_resets_live_sent_ms_when_reopening_after_zu_svc_gone") {
        return;
    }
    let _one = STORE.lock().await;
    let dir = tempfile::tempdir().expect("tempdir");
    store(dir.path());

    let server = MockServer::start().await;
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = calls.clone();
    Mock::given(method("POST"))
        .and(path("/.well-known/zu-svc/zutalk/live"))
        .respond_with(move |_req: &Request| {
            let n = calls_ref.fetch_add(1, Ordering::SeqCst);
            let drisl = |m: BTreeMap<String, Value>| {
                ResponseTemplate::new(200)
                    .insert_header("content-type", "application/vnd.ipld.drisl")
                    .set_body_bytes(Value::Map(m).encode())
            };
            match n {
                0 => drisl(BTreeMap::from([
                    ("session".into(), Value::Str("sess-1".into())),
                    ("keys".into(), Value::List(vec![Value::Str("sk-1".into())])),
                    ("left".into(), Value::Int(50_000)),
                ])),
                1 => ResponseTemplate::new(410)
                    .insert_header("content-type", "application/vnd.ipld.drisl")
                    .set_body_bytes(
                        Value::Map(BTreeMap::from([
                            ("err".into(), Value::Str("gone".into())),
                            ("text".into(), Value::Str("session expired".into())),
                        ]))
                        .encode(),
                    ),
                _ => drisl(BTreeMap::from([
                    ("session".into(), Value::Str("sess-2".into())),
                    ("keys".into(), Value::List(vec![Value::Str("sk-2".into())])),
                    ("left".into(), Value::Int(50_000)),
                ])),
            }
        })
        .mount(&server)
        .await;

    let ours = Ours::new(
        server.uri(),
        Me {
            did: "did:zu:ewvi7nxzyoun6zhxrhs64oiz".into(),
            key: Arc::new(SecretKey::from_seed(&[11; 32])),
        },
        zutalk_core::rt::http::client().expect("http"),
    );
    let chain = Chain::new(Some(ours));
    chain.begin_live(1);
    let first = chain.lease(Service::Soniox).await.expect("first session");
    assert_eq!(first.key.expose(), "sk-1");
    first.meter.as_ref().unwrap().note_sent(12_000);
    let second = chain.lease(Service::Soniox).await.expect("reopened fresh session");
    assert_eq!(second.key.expose(), "sk-2");
    assert_eq!(chain.live_sent_seconds(), 0);
}
