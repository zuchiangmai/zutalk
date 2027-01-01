//! Keys, and whose they are. The person's Zu identity, received from a device that holds it
//! already (login.md) or made here, which signs every request to our server; the services'
//! keys, the person's own or short-lived ones our server draws from granted quota; the keys
//! each recording's audio and each room is sealed with. Secrets live in one place, and do not
//! print.

use crate::capture::clock::wall_ms;
use crate::id::quota::{self, Quota};
use crate::rt::supervise::End;
use base64::prelude::{BASE64_STANDARD, Engine};
use keyring_core::{Entry, Error};
use reqwest::{
    Client, StatusCode,
    header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, RETRY_AFTER},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU8, AtomicU32, AtomicU64, Ordering, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::{fmt, fs, time::Duration};
use ts_rs::TS;
use zeroize::Zeroizing;
use zu::{Cid, Codec, Record, SecretKey, Value, auth, did, login};
use zutalk_log::warn;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Service {
    Soniox,
    OpenRouter,
}

impl Service {
    pub const ALL: [Service; 2] = [Service::Soniox, Service::OpenRouter];

    pub fn name(self) -> &'static str {
        ["soniox", "openrouter"][self as usize]
    }
}

/// A secret that does not print.
#[derive(Clone)]
pub struct Secret(String);

impl Secret {
    pub fn new(secret: impl Into<String>) -> Self {
        Self(secret.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(…)")
    }
}

/// A key to open one connection, or make requests, with; and the longest one connection made
/// with it may last, when the issuer set a limit.
#[derive(Debug, Clone)]
pub struct Lease {
    pub key: Secret,
    pub session_cap: Option<Duration>,
    pub meter: Option<LiveMeter>,
}

/// Shared only by the connections issued for one city reservation.
#[derive(Clone, Debug, Default)]
pub struct LiveMeter(Arc<AtomicU64>);

impl LiveMeter {
    pub fn note_sent(&self, ms: u64) {
        self.0.fetch_add(ms, Relaxed);
    }

    fn seconds(&self) -> u64 {
        self.0.load(Relaxed).div_ceil(MS_PER_S)
    }
}

pub trait Keys: Send + Sync {
    /// `End::Fatal` when there is no key to be had; `End::Retry` when asking again may help.
    fn lease(&self, service: Service) -> impl Future<Output = Result<Lease, End>> + Send;
    /// The service refused the key just leased: do not hand the same one out again.
    fn refused(&self, service: Service);
    /// City `zu-svc` handle when `service` draws from a signed-in city host rather than an own key.
    fn city_svc(&self, _service: Service) -> Option<(Ours, Arc<AtomicU8>)> {
        None
    }
    /// Remaining live-caption rate-limit cooldown in ms (`0` when ready to dial).
    fn busy_remaining_ms(&self) -> u64 {
        0
    }
    /// True when a fresh live key is already cached locally and needs no network lease call.
    fn has_fresh_live_key(&self) -> bool {
        false
    }
    /// Clears any active shared host rate-limit cooldown after an explicit user reconnect.
    fn clear_busy_cooldown(&self) {}
}

/// Where secrets live when it is not the system's key store: a folder only this account may
/// enter, holding one file only it may read. macOS keeps them there while releases are ad-hoc
/// signed, since each update changes the signature and the keychain then asks for a password.
static FILE: Mutex<Option<PathBuf>> = Mutex::new(None);
/// Cached key or confirmed absence per service, invalidated on store changes.
static OWN_CACHE: RwLock<[Option<CachedKey>; 2]> = RwLock::new([None, None]);
struct CachedKey {
    store: Option<Arc<keyring_core::CredentialStore>>,
    value: Option<Secret>,
}

impl CachedKey {
    fn new(value: Option<Secret>) -> Self {
        Self { store: keyring_core::get_default_store(), value }
    }
    fn current(&self) -> bool {
        match (&self.store, keyring_core::get_default_store()) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, &b),
            (None, None) => true,
            _ => false,
        }
    }
}
/// Serializes cold reads with credential changes, without blocking cached reads.
static OWN_IO: Mutex<()> = Mutex::new(());
/// Serializes first-time secret creation in [`derive`] so concurrent callers cannot overwrite
/// a freshly generated master secret.
static DERIVE: Mutex<()> = Mutex::new(());

/// The secrets in the file, each name with its secret in base64.
type Kept = Zeroizing<Vec<(String, String)>>;

/// Opens where this device keeps secrets: on macOS the file under `data`, elsewhere the
/// system's key store. Call once, before anything is kept or read.
pub fn open_store(data: &Path) -> Result<(), End> {
    let _io = OWN_IO.lock().map_err(|_| End::Fatal("keys.store"))?;
    *OWN_CACHE.write().map_err(|_| End::Fatal("keys.store"))? = [None, None];
    if cfg!(target_os = "macos") {
        *FILE.lock().map_err(|_| End::Fatal("keys.store"))? = Some(data.join("Secrets"));
        return Ok(());
    }
    #[cfg(target_os = "windows")]
    let store = windows_native_keyring_store::Store::new();
    #[cfg(target_os = "linux")]
    let store = dbus_secret_service_keyring_store::Store::new();
    #[cfg(not(target_os = "macos"))]
    keyring_core::set_default_store(store.map_err(|_| End::Fatal("keys.store"))?);
    Ok(())
}

fn read(dir: &Path) -> Result<Kept, End> {
    let json = match fs::read(dir.join("secrets.json")) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Kept::default()),
        read => Zeroizing::new(read.map_err(|_| End::Fatal("keys.store"))?),
    };
    serde_json::from_slice(&json).map(Zeroizing::new).map_err(|_| End::Fatal("keys.store"))
}

/// Written whole beside the file, then moved over it: a crash leaves the old or the new. The
/// folder is closed to others first, so that nobody can open the new file meanwhile.
fn write(dir: &Path, kept: &Kept) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    private(dir, 0o700)?;
    let (json, new) = (Zeroizing::new(serde_json::to_vec(&**kept)?), dir.join("secrets.new"));
    let mut file = fs::File::create(&new)?;
    private(&new, 0o600)?;
    file.write_all(&json).and_then(|()| file.sync_all())?;
    fs::rename(new, dir.join("secrets.json"))
}

/// Only this account may open `path`. Only macOS keeps the file, so other systems need not.
#[cfg_attr(not(unix), allow(unused_variables))]
fn private(path: &Path, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    fs::set_permissions(path, std::os::unix::fs::PermissionsExt::from_mode(mode))?;
    Ok(())
}

/// A secret kept under `name`, if there is one.
pub fn get(name: &str) -> Result<Option<Zeroizing<Vec<u8>>>, End> {
    if let Some(dir) = FILE.lock().map_err(|_| End::Fatal("keys.store"))?.as_deref() {
        let kept = read(dir)?;
        let found = kept.iter().find(|(kept, _)| kept == name).map(|(_, secret)| secret);
        let secret = found.map(|secret| BASE64_STANDARD.decode(secret).map(Zeroizing::new));
        return secret.transpose().map_err(|_| End::Fatal("keys.store"));
    }
    let entry = Entry::new("ZuTalk", name).map_err(|_| End::Fatal("keys.store"))?;
    match entry.get_secret() {
        Ok(secret) => Ok(Some(Zeroizing::new(secret))),
        Err(Error::NoEntry) => Ok(None),
        Err(_) => Err(End::Fatal("keys.store")),
    }
}

/// Keeps `secret` under `name`, or forgets it.
pub fn set(name: &str, secret: Option<&[u8]>) -> Result<(), End> {
    let service = Service::ALL.into_iter().find(|s| s.name() == name);
    let _io = OWN_IO.lock().map_err(|_| End::Fatal("keys.store"))?;
    store_secret(name, secret)?;
    if let Some(service) = service {
        let value = secret.map(|s| std::str::from_utf8(s).map(Secret::new)).transpose();
        OWN_CACHE.write().map_err(|_| End::Fatal("keys.store"))?[service as usize] =
            value.ok().map(CachedKey::new);
    }
    Ok(())
}

fn store_secret(name: &str, secret: Option<&[u8]>) -> Result<(), End> {
    // Held until the file is written: two changes at once would lose one.
    if let Some(dir) = FILE.lock().map_err(|_| End::Fatal("keys.store"))?.clone() {
        let mut kept = read(&dir)?;
        kept.retain(|(kept, _)| kept != name);
        kept.extend(secret.map(|secret| (name.to_owned(), BASE64_STANDARD.encode(secret))));
        write(&dir, &kept).map_err(|_| End::Fatal("keys.store"))?;
        return Ok(());
    }
    let entry = Entry::new("ZuTalk", name).map_err(|_| End::Fatal("keys.store"))?;
    let done = match secret {
        Some(secret) => entry.set_secret(secret),
        None => entry
            .delete_credential()
            .or_else(|e| if let Error::NoEntry = e { Ok(()) } else { Err(e) }),
    };
    done.map_err(|_| End::Fatal("keys.store"))
}

fn own_cached(service: Service) -> Result<Option<Secret>, End> {
    let cached = || {
        OWN_CACHE.read().map_err(|_| End::Fatal("keys.store")).map(|c| {
            c[service as usize]
                .as_ref()
                .filter(|item| item.current())
                .map(|item| item.value.clone())
        })
    };
    if let Some(hit) = cached()? {
        return Ok(hit);
    }
    let _io = OWN_IO.lock().map_err(|_| End::Fatal("keys.store"))?;
    if let Some(hit) = cached()? {
        return Ok(hit);
    }
    let value = get(service.name())?
        .map(|bytes| String::from_utf8(bytes.to_vec()).map(Secret))
        .transpose()
        .map_err(|_| End::Fatal("keys.store"))?;
    OWN_CACHE.write().map_err(|_| End::Fatal("keys.store"))?[service as usize] =
        Some(CachedKey::new(value.clone()));
    Ok(value)
}

pub fn random<const N: usize>() -> Result<[u8; N], End> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|_| End::Fatal("keys.random"))?;
    Ok(bytes)
}

/// A key nobody can guess, for a room or a record (path.md asks for random keys): 128 bits.
pub fn fresh() -> Result<String, End> {
    Ok(format!("{:032x}", u128::from_be_bytes(random()?)))
}

/// The key one thing is sealed with: a recording's audio (`tape`), a room (`room`). Each is
/// its own, drawn from one secret per purpose this device keeps, so there is one secret to
/// keep however many there are.
pub fn derive(purpose: &str, id: &str) -> Result<[u8; 32], End> {
    let secret = {
        let _guard = DERIVE.lock().map_err(|_| End::Fatal("keys.store"))?;
        match get(purpose)? {
            Some(secret) => secret,
            None => {
                let fresh = Zeroizing::new(random::<32>()?.to_vec());
                set(purpose, Some(&fresh))?;
                fresh
            }
        }
    };
    draw(&secret, id)
}

/// Read-only access to an existing tape. Opening a view must never create a key.
pub(crate) fn existing_tape(id: &str) -> Result<[u8; 32], End> {
    let secret = get("tape")?.ok_or(End::Fatal("tape.none"))?;
    draw(&secret, id)
}

fn draw(secret: &[u8], id: &str) -> Result<[u8; 32], End> {
    let mut key = [0; 32];
    let drawn = hkdf::Hkdf::<Sha256>::new(None, secret).expand(id.as_bytes(), &mut key);
    drawn.map_err(|_| End::Fatal("keys.derive"))?;
    Ok(key)
}

/// Rebuilds the same city retry key from a tape and its public, per-segment nonce.
pub(crate) fn transcription_key(tape: &[u8; 32], nonce: &str) -> Result<Secret, End> {
    use std::fmt::Write as _;

    let bytes = Zeroizing::new(draw(tape, &format!("zutalk/transcription/{nonce}"))?);
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes.iter() {
        write!(&mut hex, "{byte:02x}").map_err(|_| End::Fatal("keys.derive"))?;
    }
    Ok(Secret(hex))
}

/// A person signed in on this device. Their key signs records and requests alike.
#[derive(Clone)]
pub struct Me {
    pub did: String,
    pub key: Arc<SecretKey>,
}

/// The identity kept on this device, if any: its 32-byte seed, then its DID.
pub fn kept() -> Result<Option<Me>, End> {
    let Some(kept) = get("identity")? else { return Ok(None) };
    let (seed, did) = kept.split_at_checked(32).ok_or(End::Fatal("id.kept"))?;
    let did = String::from_utf8(did.to_vec()).map_err(|_| End::Fatal("id.kept"))?;
    let seed: &[u8; 32] = seed.try_into().map_err(|_| End::Fatal("id.kept"))?;
    Ok(Some(Me { did, key: Arc::new(SecretKey::from_seed(seed)) }))
}

/// Keeps an identity on this device, as [`kept`] reads it.
pub(crate) fn keep_me(seed: &[u8; 32], did: String) -> Result<Me, End> {
    keep(seed, did)
}

/// Keeps an identity on this device, as [`kept`] reads it.
fn keep(seed: &[u8; 32], did: String) -> Result<Me, End> {
    set("identity", Some(&Zeroizing::new([seed.as_slice(), did.as_bytes()].concat())))?;
    Ok(Me { did, key: Arc::new(SecretKey::from_seed(seed)) })
}

/// Saves a newly created identity's rotation key scoped to `did` until backed up.
pub(crate) fn save_unsaved_rotation(did: &str, secret: &[u8; 32]) -> Result<(), End> {
    set(UNSAVED, Some(secret.as_slice()))?;
    set(ROTATION_DID, Some(did.as_bytes()))
}

/// The device's own identity if one was already made on this device, without creating a new seed.
pub fn local_kept() -> Result<Option<Me>, End> {
    let Some(kept) = get("identity.local")? else { return Ok(None) };
    let seed: [u8; 32] = kept.as_slice().try_into().map_err(|_| End::Fatal("keys.store"))?;
    let seed = Zeroizing::new(seed);
    let key = Arc::new(SecretKey::from_seed(&seed));
    let did = did::local(&key.public());
    Ok(Some(Me { did, key }))
}

/// The device's own identity, made the first time it is asked for and kept with the secrets
/// as `identity.local` (a 32-byte seed). No network. `true`: it was made just now.
pub fn local() -> Result<(Me, bool), End> {
    let (seed, made) = match get("identity.local")? {
        Some(kept) => {
            let seed: [u8; 32] =
                kept.as_slice().try_into().map_err(|_| End::Fatal("keys.store"))?;
            (Zeroizing::new(seed), false)
        }
        None => {
            let seed = Zeroizing::new(random::<32>()?);
            set("identity.local", Some(seed.as_slice()))?;
            (seed, true)
        }
    };
    let key = Arc::new(SecretKey::from_seed(&seed));
    let did = did::local(&key.public());
    Ok((Me { did, key }, made))
}

/// Who signs on this device now. A recording is signed to its end by whoever signed its start.
pub enum Who {
    /// The secrets cannot be read or kept: nothing can be signed; the code says why.
    Nobody(&'static str),
    /// Nobody is signed in: the device's own identity.
    Local(Me),
    /// The person signed in: their Zu DID.
    Person(Me),
}

impl Who {
    /// Pure transition: the signed-in person, else the device's own identity, else nobody.
    pub fn of(kept: Option<Me>, local: Result<Me, End>) -> Who {
        if let Some(me) = kept {
            return Who::Person(me);
        }
        match local {
            Ok(me) => Who::Local(me),
            Err(End::Retry(code) | End::Fatal(code)) => Who::Nobody(code),
            Err(End::Done) => Who::Nobody("keys.store"),
        }
    }

    /// The state as the log says it: never a DID.
    pub fn code(&self) -> &'static str {
        match self {
            Who::Nobody(_) => "nobody",
            Who::Local(_) => "local",
            Who::Person(_) => "person",
        }
    }

    /// Who signs records, and whose shelf is open.
    pub fn me(&self) -> Result<&Me, &'static str> {
        match self {
            Who::Nobody(code) => Err(*code),
            Who::Local(me) | Who::Person(me) => Ok(me),
        }
    }

    /// Who may ask our server, host a room, or file to a city.
    pub fn person(&self) -> Option<&Me> {
        match self {
            Who::Person(me) => Some(me),
            Who::Nobody(_) | Who::Local(_) => None,
        }
    }
}

/// The rotation key of an identity made here, kept until the person says they saved it
/// elsewhere. did.md asks for that before going on; the owner chose to remind them later.
const UNSAVED: &str = "rotation.unsaved";
/// The DID that owns the stored rotation key so it never leaks to another signed-in account.
const ROTATION_DID: &str = "rotation.did";

/// How long the directory has to take a new DID. Origin to be traced.
pub(crate) const CREATE_WAIT_MS: u64 = 30_000;
/// How often a sign-in asks the relay whether the other device has sent the key. Origin to
/// be traced.
pub(crate) const SIGN_IN_POLL_MS: u64 = 1_000;
/// Fast-scan window before an idle sign-in relay room slows down its polling interval.
pub(crate) const SIGN_IN_IDLE_AFTER_MS: u64 = 30_000;
/// Idle sign-in relay polling interval once the fast-scan window has passed.
pub(crate) const SIGN_IN_IDLE_POLL_MS: u64 = 2_000;
/// Base backoff step when a sign-in relay answers with HTTP 408, 429, or 5xx without Retry-After.
pub(crate) const SIGN_IN_BUSY_BASE_MS: u64 = 1_500;
/// Upper bound on a single sign-in relay backoff sleep so pairing stays responsive.
pub(crate) const SIGN_IN_MAX_BACKOFF_MS: u64 = 10_000;
/// How long a sign-in code stays good: five minutes to scan it. Origin to be traced.
pub(crate) const SIGN_IN_WAIT_MS: u64 = 300_000;
/// The issuer says a connection's cap in seconds (`session_cap_s`); time here is in ms.
const MS_PER_S: u64 = 1_000;

/// Pure delay policy (in ms) before the next sign-in relay poll.
pub fn sign_in_poll_ms(
    status: Option<u16>,
    retry_after_s: Option<u64>,
    busy_streak: u32,
    elapsed_ms: u64,
) -> u64 {
    if matches!(status, Some(408 | 429 | 500..=599)) {
        if let Some(secs) = retry_after_s.filter(|s| *s > 0) {
            return secs.saturating_mul(MS_PER_S).clamp(SIGN_IN_POLL_MS, SIGN_IN_MAX_BACKOFF_MS);
        }
        let shift = busy_streak.saturating_sub(1).min(3);
        return (SIGN_IN_BUSY_BASE_MS << shift).min(SIGN_IN_MAX_BACKOFF_MS);
    }
    if elapsed_ms >= SIGN_IN_IDLE_AFTER_MS { SIGN_IN_IDLE_POLL_MS } else { SIGN_IN_POLL_MS }
}

pub(crate) fn retry_after_seconds(headers: &HeaderMap) -> Option<u64> {
    headers
        .get(RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

/// A Zu identity made on this device for someone who has none (did-zu.md § DID Creation): a
/// signing key, and a rotation key that is kept here too. Nothing is kept unless the
/// directory at `directory` took the DID.
pub async fn create(http: &Client, directory: &str) -> Result<Me, End> {
    let (seed, secret) = (Zeroizing::new(random::<32>()?), Zeroizing::new(random::<32>()?));
    // About one draw in 2^32 is no P-256 key: the next attempt draws again.
    let rotation = did::Rotation::from_bytes(&secret).map_err(|_| End::Retry("keys.random"))?;
    let made = did::create(&rotation, &SecretKey::from_seed(&seed).public());
    let (did, op) = made.map_err(|_| End::Fatal("id.sign"))?;
    let post = http.post(format!("{directory}/{did}")).header(CONTENT_TYPE, "application/json");
    let sent = post.body(op).timeout(Duration::from_millis(CREATE_WAIT_MS)).send().await;
    match sent.map_err(|_| End::Retry("offline"))?.status() {
        status if status.is_success() => {}
        status if status.is_server_error() => return Err(End::Retry("server")),
        _ => return Err(End::Fatal("id.directory")), // it refused the operation
    }
    set(UNSAVED, Some(secret.as_slice()))?;
    set(ROTATION_DID, Some(did.as_bytes()))?;
    keep(&seed, did)
}

/// Whether the stored rotation key belongs to `did`. If `ROTATION_DID` is absent (legacy data or
/// tests seeding `rotation.unsaved` directly), returns `true` for backward compatibility.
fn rotation_matches(did: &str) -> Result<bool, End> {
    let Some(owner) = get(ROTATION_DID)? else { return Ok(true) };
    let owner = String::from_utf8(owner.to_vec()).map_err(|_| End::Fatal("keys.store"))?;
    Ok(owner == did)
}

/// The rotation key of the identity made here, formatted in Pol's `p256:<base64url>` recovery
/// standard, whether or not the person said they saved it already. `None`: this device made no
/// identity.
pub fn rotation() -> Result<Option<Zeroizing<String>>, End> {
    let Some(secret) = (match get(UNSAVED)? {
        None => get("rotation")?,
        unsaved => unsaved,
    }) else {
        return Ok(None);
    };
    let secret: &[u8; 32] = secret.as_slice().try_into().map_err(|_| End::Fatal("keys.store"))?;
    let rotation = did::Rotation::from_bytes(secret).map_err(|_| End::Fatal("keys.store"))?;
    Ok(Some(rotation.to_recovery_text()))
}

/// The rotation key of `did` if this device created it; `None` if owned by another DID or absent.
pub fn rotation_for(did: &str) -> Result<Option<Zeroizing<String>>, End> {
    if !rotation_matches(did)? {
        return Ok(None);
    }
    rotation()
}

/// Whether the person is still to be reminded to save the rotation key made here.
pub fn unsaved() -> bool {
    get(UNSAVED).is_ok_and(|key| key.is_some())
}

/// Whether `did` is still to be reminded to save the rotation key made here.
pub fn unsaved_for(did: &str) -> bool {
    get(UNSAVED).is_ok_and(|key| key.is_some()) && rotation_matches(did).unwrap_or(false)
}

/// The person saved the rotation key made here: it is kept still, and they are not reminded.
pub fn saved() -> Result<(), End> {
    if let Some(key) = get(UNSAVED)? {
        set("rotation", Some(&key))?;
        set(UNSAVED, None)?;
    }
    Ok(())
}

/// Marks `did`'s rotation key as saved, leaving keys owned by another DID untouched.
pub fn saved_for(did: &str) -> Result<(), End> {
    if !rotation_matches(did)? {
        return Ok(());
    }
    saved()
}

/// The access token of a community invite the 0.8 app left at `path`, as
/// `{"version":1,"accessToken":"…"}`, unless it was carried over already. Only that file is
/// read, and it is left as it is.
pub fn invite(path: &Path) -> Result<Option<Secret>, End> {
    let json = match fs::read(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        read => Zeroizing::new(read.map_err(|_| End::Fatal("invite.file"))?),
    };
    let json: Json = serde_json::from_slice(&json).map_err(|_| End::Fatal("invite.file"))?;
    let raw_token = json["access_token"].as_str().or_else(|| json["accessToken"].as_str());
    let token = raw_token.map(str::trim).filter(|token| !token.is_empty());
    let token = token.filter(|_| json["version"] == 1).ok_or(End::Fatal("invite.file"))?;
    let token = Secret::new(token);
    Ok((get("invite.carried")?.as_deref() != Some(&mark(&token))).then_some(token))
}

/// The invite went over, or was refused for good: it is not sent again.
pub fn carried(token: &Secret) -> Result<(), End> {
    set("invite.carried", Some(&mark(token)))
}

fn mark(token: &Secret) -> Vec<u8> {
    Sha256::digest(token.expose()).to_vec()
}

/// A sign-in under way: the code to show, how to open what comes back, and the relay URL to poll.
pub struct SignIn {
    code: login::Code,
    relay_room: String,
}

/// Consecutive transport errors tolerated while polling a sign-in relay before declaring offline.
pub const SIGN_IN_OFFLINE_TRIES_TIMES: u32 = 2;

impl SignIn {
    /// `origin` relays the key: our server. Loopback `http://127.0.0.1:` / `http://localhost:`
    /// origins used by local tests wrap as `https://` inside the `zu::login` code while polling
    /// the loopback relay over plain HTTP; every other origin must already be `https://`.
    pub fn begin(origin: &str) -> Result<SignIn, End> {
        let (secret, room) = (Zeroizing::new(random::<32>()?), random::<16>()?);
        let local_http =
            origin.starts_with("http://127.0.0.1:") || origin.starts_with("http://localhost:");
        let code_origin = if local_http {
            format!("https://{}", &origin["http://".len()..])
        } else {
            origin.to_owned()
        };
        let code =
            login::Code::new(&code_origin, &secret, &room).map_err(|_| End::Fatal("id.code"))?;
        let relay_room = if local_http {
            code.room.replacen("https://", "http://", 1)
        } else {
            code.room.clone()
        };
        Ok(SignIn { code, relay_room })
    }

    /// What to show as a QR code for the other device to scan.
    pub fn code(&self) -> &str {
        &self.code.url
    }

    pub(crate) fn login_code(&self) -> &login::Code {
        &self.code
    }

    pub(crate) fn relay_room(&self) -> &str {
        &self.relay_room
    }

    /// Waits for the key, checks it is a current key of its DID, and keeps it.
    pub async fn finish(&self, http: &Client) -> Result<Me, End> {
        let started_ms = wall_ms();
        let (deadline, offline) = (started_ms + SIGN_IN_WAIT_MS, |_| End::Retry("offline"));
        let mut offline_tries = 0u32;
        let mut busy_streak = 0u32;
        let sealed = loop {
            let (status_code, retry_after_s) = match http.get(&self.relay_room).send().await {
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
        let received = self.code.open(&sealed, None).map_err(|_| End::Fatal("id.sealed"))?;
        let url = did::url(&received.did, false).map_err(|_| End::Fatal("id.did"))?;
        let doc = http.get(url).send().await.and_then(|r| r.error_for_status()).map_err(offline)?;
        let doc = did::resolve(&received.did, &doc.bytes().await.map_err(offline)?);
        let seed = received.seed(&doc.map_err(|_| End::Fatal("id.did"))?);
        keep(seed.map_err(|_| End::Fatal("id.key"))?, received.did.clone())
    }
}

/// Minimum spacing in ms between consecutive background `zu-svc` POST requests to a remote host
/// so startup bursts (`write`, `titles`, `quota`) stay well below edge proxy rate limits.
const ZU_SVC_BG_PACE_MS: u64 = 750;
/// Base shared host cooldown in ms after an edge proxy or host answers `429` / `busy` without
/// a `Retry-After` header.
const ZU_SVC_BUSY_BASE_MS: u64 = 15_000;
/// Longest shared host cooldown in ms when repeated `429` / `busy` responses arrive without
/// `Retry-After`.
const ZU_SVC_BUSY_MAX_MS: u64 = 60_000;
/// Minimum cooldown in ms when honoring a `Retry-After` header on `zu-svc` `429` / `busy`.
const ZU_SVC_RETRY_AFTER_MIN_MS: u64 = 5_000;
/// Maximum cooldown in ms when honoring a `Retry-After` header on `zu-svc` `429` / `busy`.
const ZU_SVC_RETRY_AFTER_MAX_MS: u64 = 300_000;
/// Highest exponent shift applied to `ZU_SVC_BUSY_BASE_MS` (`15s -> 30s -> 60s`).
const ZU_SVC_BUSY_MAX_SHIFT: u32 = 2;

/// Returns true when `server` points at a loopback host used by local dev/tests.
pub(crate) fn is_local_origin(server: &str) -> bool {
    let rest = server
        .trim()
        .strip_prefix("http://")
        .or_else(|| server.trim().strip_prefix("https://"))
        .unwrap_or(server.trim());
    let host_port = rest.split('/').next().unwrap_or("");
    if host_port.starts_with("[::1]") {
        return true;
    }
    let host = host_port.split(':').next().unwrap_or("");
    host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1"
}

/// Computes the shared cooldown in ms for a `zu-svc` `429` / `busy` response.
pub(crate) fn zu_svc_cooldown_ms(retry_after_s: Option<u64>, streak: u32) -> u64 {
    if let Some(secs) = retry_after_s {
        return secs
            .saturating_mul(MS_PER_S)
            .clamp(ZU_SVC_RETRY_AFTER_MIN_MS, ZU_SVC_RETRY_AFTER_MAX_MS);
    }
    let shift = streak.saturating_sub(1).min(ZU_SVC_BUSY_MAX_SHIFT);
    (ZU_SVC_BUSY_BASE_MS << shift).min(ZU_SVC_BUSY_MAX_MS)
}

struct Cooldown {
    until_ms: AtomicU64,
    streak: AtomicU32,
}

impl Cooldown {
    fn new() -> Self {
        Self { until_ms: AtomicU64::new(0), streak: AtomicU32::new(0) }
    }

    fn remaining_ms(&self) -> u64 {
        self.until_ms.load(Relaxed).saturating_sub(wall_ms())
    }

    fn note_ok(&self) {
        self.streak.store(0, Relaxed);
        self.until_ms.store(0, Relaxed);
    }

    fn note_busy(&self, retry_after_s: Option<u64>) {
        let prev = self.streak.fetch_add(1, Relaxed);
        let streak = prev.saturating_add(1);
        let wait_ms = zu_svc_cooldown_ms(retry_after_s, streak);
        let target = wall_ms().saturating_add(wait_ms);
        self.until_ms.fetch_max(target, Ordering::AcqRel);
    }

    fn clear(&self) {
        self.streak.store(0, Relaxed);
        self.until_ms.store(0, Relaxed);
    }
}

struct ZuSvcThrottle {
    live: Cooldown,
    stt: Cooldown,
    ai: Cooldown,
    other: Cooldown,
    bg_pace: tokio::sync::Mutex<Option<tokio::time::Instant>>,
}

impl ZuSvcThrottle {
    fn new() -> Self {
        Self {
            live: Cooldown::new(),
            stt: Cooldown::new(),
            ai: Cooldown::new(),
            other: Cooldown::new(),
            bg_pace: tokio::sync::Mutex::new(None),
        }
    }

    fn bucket(&self, call: &str) -> &Cooldown {
        match call {
            "live" | "settle" => &self.live,
            "upload" | "job" => &self.stt,
            "translate" | "titles" => &self.ai,
            _ => &self.other,
        }
    }

    fn busy_remaining_ms(&self) -> u64 {
        self.live
            .remaining_ms()
            .max(self.stt.remaining_ms())
            .max(self.ai.remaining_ms())
            .max(self.other.remaining_ms())
    }

    fn live_busy_remaining_ms(&self) -> u64 {
        self.live.remaining_ms()
    }

    fn clear_busy(&self) {
        self.live.clear();
        self.stt.clear();
        self.ai.clear();
        self.other.clear();
    }

    async fn pace_background(&self, call: &str, local: bool) {
        if local || matches!(call, "live" | "settle") {
            return;
        }
        let mut last = self.bg_pace.lock().await;
        if let Some(prev) = *last {
            let gap = Duration::from_millis(ZU_SVC_BG_PACE_MS);
            let elapsed = prev.elapsed();
            if elapsed < gap {
                tokio::time::sleep(gap.saturating_sub(elapsed)).await;
            }
        }
        *last = Some(tokio::time::Instant::now());
    }
}

/// Our server, to the person signed in here. Every request is a record they sign, made for
/// this server and made now; the server keeps what it needs as its proof.
#[derive(Clone)]
pub struct Ours {
    pub server: String,
    pub me: Me,
    pub http: Client,
    last_at_ms: Arc<AtomicI64>,
    throttle: Arc<ZuSvcThrottle>,
}

/// The server's refusals that mean something here, by their stable code; the rest is trouble
/// that may pass, or a person the server does not take as who they say.
const REFUSED: [(&str, &str); 8] = [
    ("quota", "keys.quota"),
    ("quota.daily", "keys.quota.daily"),
    ("claimed", "invite.claimed"),
    ("invite", "invite.unknown"),
    ("room", "room.gone"),
    ("owner", "room.owner"),
    ("full", "room.full"),
    ("rooms", "room.rooms"),
];

/// Unknown host protocol state before the first `zu-svc` probe.
pub const BACKEND_UNKNOWN: u8 = 0;
/// Host speaks Zu `/.well-known/zu-svc/zutalk/*` (`pol` city host).
pub const BACKEND_ZU_SVC: u8 = 1;
/// Host speaks legacy `zutalk-server` JSON routes (`/quota`, `/lease`, `/claim`).
pub const BACKEND_LEGACY: u8 = 2;
/// Maximum concurrent caption lanes batched in one `zutalk/live` call.
const MAX_LIVE_LANES: usize = 4;
/// MIME media type for DRISL-encoded `zu-svc` requests and responses.
const DRISL_MIME: &str = "application/vnd.ipld.drisl";

fn val_str<'a>(map: &'a BTreeMap<String, Value>, key: &str) -> Option<&'a str> {
    match map.get(key)? {
        Value::Str(s) => Some(s.as_str()),
        _ => None,
    }
}

fn val_u64(map: &BTreeMap<String, Value>, key: &str) -> Option<u64> {
    match map.get(key)? {
        Value::Int(n) => u64::try_from(*n).ok(),
        _ => None,
    }
}

enum ZuSvcErr {
    Gone,
    End(End),
}

impl Ours {
    /// Binds one retry nonce to the signed request's origin and DID without storing either.
    pub(crate) fn transcription_scope(&self, tape: &[u8; 32], nonce: &str) -> Result<String, End> {
        let origin = self.server.trim_end_matches('/');
        let scope = format!("zutalk/transcription-scope/{nonce}\0{origin}\0{}", self.me.did);
        Ok(BASE64_STANDARD.encode(draw(tape, &scope)?))
    }

    /// Creates an authenticated server client with a per-instance monotonic timestamp clock.
    pub fn new(server: String, me: Me, http: Client) -> Self {
        Self {
            server,
            me,
            http,
            last_at_ms: Arc::new(AtomicI64::new(0)),
            throttle: Arc::new(ZuSvcThrottle::new()),
        }
    }

    /// Clones this client targeting another origin while sharing its monotonic timestamp counter.
    pub fn with_server(&self, server: String) -> Self {
        let throttle = if server == self.server {
            self.throttle.clone()
        } else {
            Arc::new(ZuSvcThrottle::new())
        };
        Self {
            server,
            me: self.me.clone(),
            http: self.http.clone(),
            last_at_ms: self.last_at_ms.clone(),
            throttle,
        }
    }

    /// Remaining host cooldown across any capability bucket in ms (`0` when ready).
    pub fn busy_remaining_ms(&self) -> u64 {
        self.throttle.busy_remaining_ms()
    }

    /// Remaining host cooldown for live-caption `live`/`settle` calls in ms (`0` when ready).
    pub fn live_busy_remaining_ms(&self) -> u64 {
        self.throttle.live_busy_remaining_ms()
    }

    /// Clears the shared host cooldown so an explicit user reconnect can probe immediately.
    pub fn clear_busy_cooldown(&self) {
        self.throttle.clear_busy();
    }

    /// Strictly monotonic wall-clock timestamp in milliseconds for signed `ask` records.
    fn next_at_ms(&self) -> i64 {
        let now = wall_ms() as i64;
        self.last_at_ms
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |prev| {
                Some(now.max(prev.saturating_add(1)))
            })
            .map_or(now, |prev| now.max(prev.saturating_add(1)))
    }

    async fn call_zu_svc_raw(
        &self,
        call: &str,
        args: Value,
        backend: &AtomicU8,
    ) -> Result<Option<Value>, ZuSvcErr> {
        if call != "settle" && backend.load(Relaxed) == BACKEND_LEGACY {
            return Ok(None);
        }
        let bucket = self.throttle.bucket(call);
        if bucket.remaining_ms() > 0 {
            return Err(ZuSvcErr::End(End::Retry("busy")));
        }
        self.throttle.pace_background(call, is_local_origin(&self.server)).await;
        if bucket.remaining_ms() > 0 {
            return Err(ZuSvcErr::End(End::Retry("busy")));
        }
        let nonce = random::<16>().map_err(ZuSvcErr::End)?;
        let origin = self.server.trim_end_matches('/');
        let statement = auth::sign(&self.me.key, &self.me.did, origin, wall_ms() as i64, &nonce)
            .map_err(|_| ZuSvcErr::End(End::Fatal("id.sign")))?;
        let url = format!("{origin}/.well-known/zu-svc/zutalk/{call}");
        let reply = self
            .http
            .post(url)
            .header(AUTHORIZATION, statement)
            .header(CONTENT_TYPE, DRISL_MIME)
            .body(args.encode())
            .send()
            .await
            .map_err(|_| ZuSvcErr::End(End::Retry("offline")))?;
        let status = reply.status();
        let retry_after = retry_after_seconds(reply.headers());
        let is_drisl = reply
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.contains("drisl"));
        let bytes = reply.bytes().await.map_err(|_| ZuSvcErr::End(End::Retry("offline")))?;
        if status == StatusCode::NOT_FOUND && !is_drisl {
            if call == "settle" || backend.load(Relaxed) == BACKEND_ZU_SVC {
                return Err(ZuSvcErr::End(End::Retry("server")));
            }
            backend.store(BACKEND_LEGACY, Relaxed);
            return Ok(None);
        }
        backend.store(BACKEND_ZU_SVC, Relaxed);
        if status.is_success() {
            bucket.note_ok();
            let decoded = Value::decode(&bytes).map_err(|_| ZuSvcErr::End(End::Retry("server")))?;
            return Ok(Some(decoded));
        }
        if status == StatusCode::UNAUTHORIZED {
            return Err(ZuSvcErr::End(End::Fatal("id.refused")));
        }
        let decoded = Value::decode(&bytes);
        let map = match decoded.as_ref() {
            Ok(Value::Map(m)) => Some(m),
            _ => None,
        };
        let word = map.and_then(|m| val_str(m, "err")).unwrap_or("");
        let text = map.and_then(|m| val_str(m, "text")).unwrap_or("");
        if word == "gone" {
            return Err(ZuSvcErr::Gone);
        }
        let end = match word {
            "quota" if text.contains("daily") => End::Fatal("keys.quota.daily"),
            "quota" => End::Fatal("keys.quota"),
            "deny" => End::Fatal("keys.refused"),
            "full" => End::Fatal("keys.quota.daily"),
            "big" => End::Fatal("city.big"),
            "bad" => End::Fatal("request-refused"),
            "busy" if text.contains("key is configured") => End::Fatal("keys.none"),
            "busy" if text.contains("reserved by an active live session") => {
                End::Retry("quota.held")
            }
            "busy" => End::Retry("busy"),
            _ if status == StatusCode::TOO_MANY_REQUESTS => End::Retry("busy"),
            _ => End::Retry("server"),
        };
        if end == End::Retry("busy") {
            bucket.note_busy(retry_after);
        }
        Err(ZuSvcErr::End(end))
    }

    /// Calls `POST {server}/.well-known/zu-svc/zutalk/{call}` with a fresh `zu::auth` statement
    /// and DRISL body. Returns `Ok(None)` when the server is a legacy `zutalk-server` without
    /// `zu-svc` routes so callers fall back seamlessly.
    pub async fn call_zu_svc(
        &self,
        call: &str,
        args: Value,
        backend: &AtomicU8,
    ) -> Result<Option<Value>, End> {
        self.call_zu_svc_raw(call, args, backend).await.map_err(|err| match err {
            ZuSvcErr::Gone => End::Retry("server"),
            ZuSvcErr::End(end) => end,
        })
    }

    /// Calls a `zu-svc` route while preserving `"gone"` (`Ok(Some(None))`) for stale job lookups.
    pub async fn call_zu_svc_or_gone(
        &self,
        call: &str,
        args: Value,
        backend: &AtomicU8,
    ) -> Result<Option<Option<Value>>, End> {
        match self.call_zu_svc_raw(call, args, backend).await {
            Ok(Some(value)) => Ok(Some(Some(value))),
            Ok(None) => Ok(None),
            Err(ZuSvcErr::Gone) => Ok(Some(None)),
            Err(ZuSvcErr::End(end)) => Err(end),
        }
    }

    /// Sends `body`, with this server as its `aud`, as a fresh record of type `ty`.
    pub async fn ask(&self, route: &str, ty: &str, mut body: Json) -> Result<Json, End> {
        let failed = |_| End::Fatal("id.sign");
        body["aud"] = json!(self.server);
        let value = Value::from_json(&body.to_string()).map_err(failed)?;
        let path = zu::Path::new(&self.me.did, ty, &fresh()?);
        let (cid, at) = (Cid::of(Codec::Drisl, &value.encode()), self.next_at_ms());
        let record = Record::sign(&self.me.key, path.map_err(failed)?, Some(cid), [], at, None);
        let header = record.map_err(failed)?.header().to_json().map_err(failed)?;
        let header: Json = serde_json::from_str(&header).map_err(|_| End::Fatal("id.sign"))?;
        let sent = json!({ "record": header, "body": body });
        let reply = self.http.post(format!("{}/{route}", self.server)).json(&sent).send().await;
        let reply = reply.map_err(|_| End::Retry("offline"))?;
        let status = reply.status();
        let said: Json = reply.json().await.unwrap_or_default();
        if status.is_success() {
            return Ok(said);
        }
        let refused = REFUSED.iter().find(|(theirs, _)| said["error"] == *theirs);
        Err(match refused {
            Some((_, ours)) => End::Fatal(ours),
            None if [StatusCode::UNAUTHORIZED, StatusCode::FORBIDDEN].contains(&status) => {
                End::Fatal("id.refused")
            }
            None => End::Retry("server"),
        })
    }

    /// A short-lived key drawn from granted quota, what is left of it, and any updated daily quota.
    async fn issue(&self, service: Service) -> Result<(Lease, u64, Option<Quota>), End> {
        let issued = self.ask("lease", "talk/lease", json!({ "service": service.name() })).await?;
        let key = Secret::new(issued["key"].as_str().ok_or(End::Retry("server"))?);
        let session_cap = issued["session_cap_s"].as_u64().map(|cap_s| {
            let cap_ms = cap_s.saturating_mul(MS_PER_S);
            Duration::from_millis(cap_ms)
        });
        let quota = issued.get("quota").and_then(quota::parse_quota);
        Ok((
            Lease { key, session_cap, meter: None },
            issued["left"].as_u64().ok_or(End::Retry("server"))?,
            quota,
        ))
    }
}

/// Where a service's key comes from.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, TS)]
pub enum From {
    #[default]
    Nowhere,
    Own,
    Granted,
}

impl From {
    /// Own key wins over a granted lease; with neither there is nowhere to get one.
    pub fn of(own: bool, person: bool) -> From {
        if own {
            From::Own
        } else if person {
            From::Granted
        } else {
            From::Nowhere
        }
    }
}

/// Store key holding an unsettled `zu-svc` live reservation across network blips or exits.
const PENDING_LIVE_SETTLE: &str = "live.pending_settle";
/// Freshness window in ms for pre-warmed or queued Soniox single-use keys (`expires_in_seconds` is
/// 300 s on `@pol/svc-zutalk`; 240 s leaves a 60 s handshake margin).
pub const LIVE_KEY_FRESH_MS: u64 = 240_000;

#[derive(Clone, Serialize, Deserialize)]
struct PendingLiveSettle {
    did: String,
    server: String,
    session_id: String,
    used_seconds: u64,
}

/// Bound the recovery journal and refuse new reservations if older receipts cannot be settled.
const MAX_PENDING_SETTLEMENTS: usize = 12;
/// Limit the local credential to a bounded number of receipts even after many account switches.
const MAX_DEVICE_RECEIPTS: usize = 96;
static JOURNAL: Mutex<()> = Mutex::new(());

fn pending_entries() -> Result<Vec<PendingLiveSettle>, End> {
    let Some(raw) = get(PENDING_LIVE_SETTLE)? else { return Ok(Vec::new()) };
    serde_json::from_slice(&raw)
        .or_else(|_| serde_json::from_slice(&raw).map(|entry| vec![entry]))
        .map_err(|_| End::Fatal("keys.store"))
}

fn full_for(entries: &[PendingLiveSettle], issuer: &Ours) -> bool {
    entries.len() >= MAX_DEVICE_RECEIPTS
        || entries.iter().filter(|p| p.did == issuer.me.did && p.server == issuer.server).count()
            >= MAX_PENDING_SETTLEMENTS
}

fn update_receipt(issuer: &Ours, session_id: &str, used: Option<u64>) -> Result<(), End> {
    let _journal = JOURNAL.lock().unwrap_or_else(PoisonError::into_inner);
    write_receipt(issuer, session_id, used)
}

fn write_receipt(issuer: &Ours, session_id: &str, used: Option<u64>) -> Result<(), End> {
    let mut entries = pending_entries()?;
    let old = entries.iter().position(|p| {
        p.did == issuer.me.did && p.server == issuer.server && p.session_id == session_id
    });
    match (old, used) {
        (Some(i), Some(seconds)) => {
            if entries[i].used_seconds >= seconds {
                return Ok(());
            }
            entries[i].used_seconds = seconds;
        }
        (Some(i), None) => {
            entries.remove(i);
        }
        (None, None) => return Ok(()),
        (None, Some(seconds)) => {
            if full_for(&entries, issuer) {
                return Err(End::Retry("busy"));
            }
            entries.push(PendingLiveSettle {
                did: issuer.me.did.clone(),
                server: issuer.server.clone(),
                session_id: session_id.to_owned(),
                used_seconds: seconds,
            });
        }
    }
    let raw = serde_json::to_vec(&entries).map_err(|_| End::Fatal("keys.store"))?;
    set(PENDING_LIVE_SETTLE, (!entries.is_empty()).then_some(raw.as_slice()))
}

struct QueuedLease {
    lease: Lease,
    minted_at: std::time::Instant,
    minted_wall_ms: u64,
}

impl QueuedLease {
    fn is_fresh(&self) -> bool {
        wall_ms().abs_diff(self.minted_wall_ms) < LIVE_KEY_FRESH_MS
            && self.minted_at.elapsed() < Duration::from_millis(LIVE_KEY_FRESH_MS)
    }
}

struct LiveSession {
    generation: u64,
    meter: LiveMeter,
    lanes: usize,
    in_use: bool,
    session_id: Option<String>,
    queued: Vec<QueuedLease>,
    retired: Vec<(String, u64)>,
}

impl Default for LiveSession {
    fn default() -> Self {
        Self {
            generation: 0,
            meter: LiveMeter::default(),
            lanes: 1,
            in_use: false,
            session_id: None,
            queued: Vec::new(),
            retired: Vec::new(),
        }
    }
}

/// The person's own key for a service if they set one, else the issuer's. A key the service
/// refused is not handed out again until it is replaced.
pub struct Chain {
    pub(crate) epoch: Arc<()>,
    refused: Mutex<Vec<Service>>,
    issuer: Option<Ours>,
    backend: Arc<AtomicU8>,
    quota_gate: tokio::sync::Mutex<()>,
    live_gate: tokio::sync::Mutex<()>,
    live: Mutex<LiveSession>,
    left: AtomicU64,
    quota: Mutex<Option<Quota>>,
}

impl Chain {
    pub fn new(issuer: Option<Ours>) -> Self {
        Self {
            epoch: Arc::new(()),
            refused: Mutex::default(),
            issuer,
            backend: Arc::new(AtomicU8::new(BACKEND_UNKNOWN)),
            quota_gate: tokio::sync::Mutex::new(()),
            live_gate: tokio::sync::Mutex::new(()),
            live: Mutex::new(LiveSession::default()),
            left: AtomicU64::new(u64::MAX),
            quota: Mutex::new(None),
        }
    }

    pub fn backend(&self) -> &Arc<AtomicU8> {
        &self.backend
    }

    /// Serializes `quota` fetches so startup `net.quota` and concurrent `write` workers never
    /// issue duplicate `zu-svc/zutalk/quota` probes while the backend kind is still unknown.
    pub(crate) async fn refresh_balance(&self, ours: &Ours) -> Result<(u64, Quota), End> {
        let _gate = self.live_gate.lock().await;
        let (left, quota) = self.fetch_quota_serialized(ours).await?;
        self.set_quota(left, quota.clone());
        Ok((left, quota))
    }

    pub async fn fetch_quota_serialized(&self, ours: &Ours) -> Result<(u64, Quota), End> {
        let _gate = self.quota_gate.lock().await;
        quota::fetch_with(ours, &self.backend).await
    }

    /// Probes the city host's `quota` endpoint at most once when `backend` is still unknown.
    pub async fn probe_backend_once(&self) -> Option<(u64, Quota)> {
        if self.backend.load(Relaxed) != BACKEND_UNKNOWN {
            return None;
        }
        let ours = self.issuer.as_ref()?;
        let _gate = self.quota_gate.lock().await;
        if self.backend.load(Relaxed) != BACKEND_UNKNOWN {
            return None;
        }
        let (left, q) = quota::fetch_with(ours, &self.backend).await.ok()?;
        self.set_quota(left, q.clone());
        Some((left, q))
    }

    /// Remaining live-caption host cooldown in ms (`0` when using own keys or live is ready).
    pub fn busy_remaining_ms(&self) -> u64 {
        self.issuer.as_ref().map_or(0, Ours::live_busy_remaining_ms)
    }

    /// Remaining shared host cooldown across all capability buckets in ms (`0` when ready).
    pub fn all_busy_remaining_ms(&self) -> u64 {
        self.issuer.as_ref().map_or(0, Ours::busy_remaining_ms)
    }

    /// True when a fresh live key is cached locally without needing a network request.
    pub fn has_fresh_live_key(&self) -> bool {
        if self.has_own(Service::Soniox) {
            return true;
        }
        let mut guard = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        guard.queued.retain(QueuedLease::is_fresh);
        !guard.queued.is_empty()
    }

    /// Clears any active shared host cooldown on explicit user reconnect.
    pub fn clear_busy_cooldown(&self) {
        if let Some(issuer) = self.issuer.as_ref() {
            issuer.clear_busy_cooldown();
        }
    }

    /// True once this chain's issuer is confirmed to be a `pol` `zu-svc` city host.
    pub fn is_zu_svc(&self) -> bool {
        self.backend.load(Relaxed) == BACKEND_ZU_SVC
    }

    /// Prepares a live-caption session with `lanes` concurrent WebSocket streams, reusing any
    /// fresh pre-warmed session of matching lane count or retiring stale pre-warmed sessions.
    pub fn begin_live(&self, lanes: usize) -> u64 {
        let target = lanes.clamp(1, MAX_LIVE_LANES);
        let mut guard = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        guard.generation = guard.generation.wrapping_add(1);
        guard.queued.retain(QueuedLease::is_fresh);
        let reuse = !guard.in_use && guard.lanes == target && !guard.queued.is_empty();
        if !reuse {
            if let Some(old_id) = guard.session_id.take() {
                let used = guard.meter.seconds();
                guard.retired.push((old_id, used));
            }
            guard.queued.clear();
        }
        guard.meter = LiveMeter::default();
        guard.lanes = target;
        guard.in_use = true;
        guard.generation
    }

    /// Sum across lanes before rounding. Inspecting the total never drains the reservation.
    pub fn live_sent_seconds(&self) -> u64 {
        self.live.lock().unwrap_or_else(PoisonError::into_inner).meter.seconds()
    }

    /// Called on a blocking worker. Serialize with deletion so a late checkpoint cannot revive a receipt.
    pub fn checkpoint_live(&self, generation: u64) -> Result<(), End> {
        let Some(issuer) = self.issuer.as_ref() else { return Ok(()) };
        let _journal = JOURNAL.lock().unwrap_or_else(PoisonError::into_inner);
        let (id, seconds) = {
            let live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
            if !live.in_use || live.generation != generation {
                return Ok(());
            }
            let Some(id) = live.session_id.clone() else { return Ok(()) };
            (id, live.meter.seconds())
        };
        write_receipt(issuer, &id, Some(seconds))
    }

    async fn settle_one(&self, issuer: &Ours, session_id: &str, used_lane_seconds: u64) -> bool {
        let mut args = BTreeMap::new();
        args.insert("session".into(), Value::Str(session_id.to_owned()));
        args.insert("usedSeconds".into(), Value::Int(used_lane_seconds as i64));
        match issuer.call_zu_svc_raw("settle", Value::Map(args), &self.backend).await {
            Ok(Some(Value::Map(map))) => {
                let Some(left) = val_u64(&map, "left") else { return false };
                if !matches!(map.get("alreadyClosed"), Some(Value::Bool(_))) {
                    return false;
                }
                if let Some((_, q)) = quota::parse_zu_svc(&Value::Map(map)) {
                    self.set_quota(left, q);
                } else {
                    self.left.store(left, Relaxed);
                }
                true
            }
            Err(ZuSvcErr::Gone) => true,
            Ok(_) | Err(ZuSvcErr::End(_)) => false,
        }
    }

    fn persist_retired(&self, issuer: &Ours) -> Result<(), End> {
        let retired = {
            let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
            std::mem::take(&mut live.retired)
        };
        for (index, (id, seconds)) in retired.iter().enumerate() {
            if let Err(err) = update_receipt(issuer, id, Some(*seconds)) {
                self.live
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .retired
                    .extend_from_slice(&retired[index..]);
                return Err(err);
            }
        }
        Ok(())
    }

    async fn flush_pending_locked(&self, issuer: &Ours) -> Result<(), End> {
        self.persist_retired(issuer)?;
        let active_id = self.live.lock().unwrap_or_else(PoisonError::into_inner).session_id.clone();
        let entries = pending_entries()?;
        for p in entries {
            if p.did == issuer.me.did
                && p.server == issuer.server
                && active_id.as_ref() != Some(&p.session_id)
                && self.settle_one(issuer, &p.session_id, p.used_seconds).await
            {
                update_receipt(issuer, &p.session_id, None)?;
            }
        }
        Ok(())
    }

    /// Retries any persisted unsettled `zu-svc` live session from an earlier stop failure or exit.
    pub async fn flush_pending_settle(&self) {
        let Some(issuer) = self.issuer.as_ref() else {
            return;
        };
        let _gate = self.live_gate.lock().await;
        if self.flush_pending_locked(issuer).await.is_err() {
            warn!("job.done", kind = "settle", job = 0u64, code = "keys.store", ms = 0u64);
        }
    }

    /// Pre-fetches single-use Soniox keys for `lanes` streams while idle on a `zu-svc` city host
    /// so clicking Record starts WebSocket handshakes with zero key-lease round-trip.
    pub async fn warm_live(&self, lanes: usize) -> Result<(), End> {
        if self.has_own(Service::Soniox) || !self.is_zu_svc() {
            return Ok(());
        }
        let Some(issuer) = self.issuer.as_ref() else {
            return Ok(());
        };
        let _gate = self.live_gate.lock().await;
        self.flush_pending_locked(issuer).await?;
        if self.quota().is_some_and(|q| q.live_intent) {
            return Ok(());
        }
        let target = lanes.clamp(1, MAX_LIVE_LANES);
        let stale = {
            let mut guard = self.live.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.in_use {
                return Ok(());
            }
            guard.queued.retain(QueuedLease::is_fresh);
            if guard.session_id.is_some() && guard.lanes == target && guard.queued.len() >= target {
                return Ok(());
            }
            guard.queued.clear();
            guard.lanes = target;
            guard.session_id.take()
        };
        if let Some(old_id) = stale
            && self.settle_one(issuer, &old_id, 0).await
        {
            update_receipt(issuer, &old_id, None)?;
        }
        let mut args = BTreeMap::new();
        if full_for(&pending_entries()?, issuer) {
            return Err(End::Retry("busy"));
        }
        args.insert("lanes".into(), Value::Int(target as i64));
        args.insert("count".into(), Value::Int(target as i64));
        args.insert("warm".into(), Value::Bool(true));
        self.prepare_live_intent(issuer, &mut args)?;
        let Some(val) = issuer.call_zu_svc("live", Value::Map(args), &self.backend).await? else {
            return Ok(());
        };
        let (session_id, mut leases) = self.decode_live_reply(issuer, &val, 0, false)?;
        let discard = {
            let mut guard = self.live.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.in_use && (guard.session_id.is_some() || guard.lanes != target) {
                true
            } else {
                guard.lanes = target;
                guard.session_id = Some(session_id.clone());
                leases.reverse();
                guard.queued = leases;
                false
            }
        };
        if discard && self.settle_one(issuer, &session_id, 0).await {
            update_receipt(issuer, &session_id, None)?;
        }
        Ok(())
    }

    /// Retires any unused pre-warmed `zu-svc` live reservation at zero seconds so manual quota
    /// refreshes report exact un-held balance and reclaim the daily call slot.
    pub async fn retire_idle_warm(&self) {
        let Some(issuer) = self.issuer.as_ref() else {
            return;
        };
        if !self.is_zu_svc() {
            return;
        }
        let _gate = self.live_gate.lock().await;
        let idle_id = {
            let mut guard = self.live.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.in_use {
                None
            } else {
                guard.queued.clear();
                guard.session_id.take()
            }
        };
        if let Some(old_id) = idle_id
            && self.settle_one(issuer, &old_id, 0).await
            && update_receipt(issuer, &old_id, None).is_err()
        {
            warn!("job.done", kind = "settle", job = 0u64, code = "keys.store", ms = 0u64);
        }
    }

    /// An older recording may finish sealing after the next one has already started.
    pub fn retire_live(&self, generation: u64) -> bool {
        let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
        if !live.in_use || live.generation != generation {
            return false;
        }
        live.in_use = false;
        live.queued.clear();
        let Some(id) = live.session_id.take() else { return false };
        let used = live.meter.seconds();
        live.retired.push((id, used));
        drop(live);
        if let Some(issuer) = self.issuer.as_ref()
            && self.persist_retired(issuer).is_err()
        {
            warn!("job.done", kind = "settle", job = 0u64, code = "keys.store", ms = 0u64);
        }
        true
    }

    pub fn own(&self, service: Service, key: Option<&str>) -> Result<(), End> {
        set(service.name(), key.map(str::as_bytes))?;
        self.refused.lock().iter_mut().for_each(|refused| refused.retain(|s| *s != service));
        Ok(())
    }

    pub fn has_own(&self, service: Service) -> bool {
        own_cached(service).is_ok_and(|key| key.is_some())
    }

    /// Where a key for `service` would come from right now.
    pub fn from(&self, service: Service) -> From {
        From::of(self.has_own(service), self.issuer.is_some())
    }

    pub fn left(&self) -> Option<u64> {
        Some(self.left.load(Relaxed)).filter(|left| *left != u64::MAX)
    }

    pub fn quota(&self) -> Option<Quota> {
        self.quota.lock().ok().and_then(|q| q.clone())
    }

    pub fn set_quota(&self, left: u64, mut quota: Quota) {
        let mut stored = self.quota.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(prev) = stored.as_ref() {
            quota.live_intent |= prev.live_intent;
            quota.micros_per_second = quota.micros_per_second.or(prev.micros_per_second);
            quota.max_async_per_user = quota.max_async_per_user.or(prev.max_async_per_user);
        }
        self.left.store(left, Relaxed);
        *stored = Some(quota);
    }

    /// The opening query may finish after live captions have already reserved or settled a newer balance.
    pub(crate) fn set_opening_quota(&self, left: u64, quota: &Quota) -> bool {
        let mut stored = self.quota.lock().unwrap_or_else(PoisonError::into_inner);
        if self.is_zu_svc()
            && let Some(current) = stored.as_mut()
        {
            current.live_intent |= quota.live_intent;
            current.max_async_per_user = current.max_async_per_user.or(quota.max_async_per_user);
            current.micros_per_second = current.micros_per_second.or(quota.micros_per_second);
            return false;
        }
        self.left.store(left, Relaxed);
        *stored = Some(quota.clone());
        true
    }

    /// Carries the hours left on a 0.8 community invite into what is granted here. On a `pol`
    /// city host (`zu-svc`), quota comes directly from city residency and `talk/grant` records,
    /// so `zutalk/quota` refreshes the balance and retires the local invite prompt.
    pub async fn claim(&self, token: &Secret) -> Result<(), End> {
        let issuer = self.issuer.as_ref().ok_or(End::Fatal("sign_in.first"))?;
        if let Some(val) =
            issuer.call_zu_svc("quota", Value::Map(BTreeMap::new()), &self.backend).await?
        {
            let (left, q) = quota::parse_zu_svc(&val).ok_or(End::Retry("server"))?;
            self.set_quota(left, q);
            return Ok(());
        }
        let said = issuer.ask("claim", "talk/claim", json!({ "token": token.expose() })).await?;
        self.left.store(said["left"].as_u64().ok_or(End::Retry("server"))?, Relaxed);
        if let Some(q) = said.get("quota").and_then(quota::parse_quota)
            && let Ok(mut guard) = self.quota.lock()
        {
            *guard = Some(q);
        }
        Ok(())
    }

    fn prepare_live_intent(
        &self,
        issuer: &Ours,
        args: &mut BTreeMap<String, Value>,
    ) -> Result<(), End> {
        if self.quota().is_some_and(|q| q.live_intent) {
            let id = fresh()?;
            update_receipt(issuer, &id, Some(0))?;
            args.insert("intent".into(), Value::Str(id));
        }
        Ok(())
    }

    fn decode_live_reply(
        &self,
        issuer: &Ours,
        val: &Value,
        used_seconds: u64,
        update_quota: bool,
    ) -> Result<(String, Vec<QueuedLease>), End> {
        let Value::Map(map) = val else {
            return Err(End::Retry("server"));
        };
        let session_id = val_str(map, "session").ok_or(End::Retry("server"))?.to_owned();
        let cap_s = val_u64(map, "sessionCapS");
        let session_cap = cap_s.map(|s| {
            let cap_ms = s.saturating_mul(MS_PER_S);
            Duration::from_millis(cap_ms)
        });
        let Some(Value::List(raw_keys)) = map.get("keys") else {
            return Err(End::Retry("server"));
        };
        let minted_at = std::time::Instant::now();
        let leases: Vec<QueuedLease> = raw_keys
            .iter()
            .filter_map(|item| match item {
                Value::Str(k) if !k.is_empty() => Some(QueuedLease {
                    lease: Lease { key: Secret::new(k.clone()), session_cap, meter: None },
                    minted_at,
                    minted_wall_ms: wall_ms(),
                }),
                _ => None,
            })
            .collect();
        if leases.is_empty() {
            return Err(End::Retry("server"));
        }
        if update_quota {
            if let Some((left, q)) = quota::parse_zu_svc(val) {
                self.set_quota(left, q);
            } else if let Some(left) = val_u64(map, "left") {
                self.left.store(left, Relaxed);
            }
        }
        update_receipt(issuer, &session_id, Some(used_seconds))?;
        Ok((session_id, leases))
    }

    async fn lease_live_zu_svc(&self, issuer: &Ours) -> Result<Option<Lease>, End> {
        let _gate = self.live_gate.lock().await;
        self.flush_pending_locked(issuer).await?;
        let (existing_session, lanes, generation) = {
            let mut guard = self.live.lock().unwrap_or_else(PoisonError::into_inner);
            guard.queued.retain(QueuedLease::is_fresh);
            if let Some(mut next) = guard.queued.pop() {
                next.lease.meter = Some(guard.meter.clone());
                guard.in_use = true;
                return Ok(Some(next.lease));
            }
            (guard.session_id.clone(), guard.lanes.max(1), guard.generation)
        };
        let mut args = BTreeMap::new();
        if let Some(ref id) = existing_session {
            args.insert("session".into(), Value::Str(id.clone()));
            args.insert("count".into(), Value::Int(1));
            if self.quota().is_some_and(|q| q.live_intent) {
                args.insert("usedSeconds".into(), Value::Int(self.live_sent_seconds() as i64));
            }
        } else {
            if full_for(&pending_entries()?, issuer) {
                return Err(End::Retry("busy"));
            }
            args.insert("lanes".into(), Value::Int(lanes as i64));
            args.insert("count".into(), Value::Int(lanes as i64));
            self.prepare_live_intent(issuer, &mut args)?;
        }
        let reply = match issuer.call_zu_svc_raw("live", Value::Map(args), &self.backend).await {
            Err(ZuSvcErr::Gone) if existing_session.is_some() => {
                if let Some(id) = &existing_session {
                    let used = self.live_sent_seconds();
                    update_receipt(issuer, id, Some(used))?;
                    if self.settle_one(issuer, id, used).await {
                        update_receipt(issuer, id, None)?;
                    }
                }
                {
                    let mut guard = self.live.lock().unwrap_or_else(PoisonError::into_inner);
                    if guard.generation != generation {
                        return Err(End::Done);
                    }
                    guard.meter = LiveMeter::default();
                    guard.session_id = None;
                }
                let mut fresh_args = BTreeMap::new();
                fresh_args.insert("lanes".into(), Value::Int(lanes as i64));
                fresh_args.insert("count".into(), Value::Int(1));
                self.prepare_live_intent(issuer, &mut fresh_args)?;
                issuer.call_zu_svc("live", Value::Map(fresh_args), &self.backend).await?
            }
            Err(ZuSvcErr::Gone) => return Err(End::Retry("server")),
            Err(ZuSvcErr::End(end)) => return Err(end),
            Ok(ok) => ok,
        };
        let Some(val) = reply else {
            return Ok(None);
        };
        let used = {
            let guard = self.live.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.generation == generation { guard.meter.seconds() } else { 0 }
        };
        let (session_id, mut leases) = self.decode_live_reply(issuer, &val, used, true)?;
        if self.live.lock().unwrap_or_else(PoisonError::into_inner).generation != generation {
            self.flush_pending_locked(issuer).await?;
            return Err(End::Done);
        }
        let mut first = leases.remove(0).lease;
        {
            let mut guard = self.live.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.generation != generation {
                return Err(End::Done);
            }
            first.meter = Some(guard.meter.clone());
            guard.in_use = true;
            guard.session_id = Some(session_id);
            leases.reverse();
            guard.queued.extend(leases);
        }
        Ok(Some(first))
    }
}

impl Keys for Chain {
    async fn lease(&self, service: Service) -> Result<Lease, End> {
        let refused = self.refused.lock().is_ok_and(|refused| refused.contains(&service));
        if let Some(key) = own_cached(service)? {
            if refused {
                return Err(End::Fatal("keys.refused"));
            }
            return Ok(Lease { key, session_cap: None, meter: None });
        }
        let issuer = self.issuer.as_ref().ok_or(End::Fatal(if refused {
            "keys.refused"
        } else {
            "keys.none"
        }))?;
        if service == Service::Soniox
            && let Some(lease) = self.lease_live_zu_svc(issuer).await?
        {
            return Ok(lease);
        }
        let (lease, left, quota) = issuer.issue(service).await?;
        self.left.store(left, Relaxed);
        if let Some(q) = quota
            && let Ok(mut guard) = self.quota.lock()
        {
            *guard = Some(q);
        }
        Ok(lease)
    }

    fn refused(&self, service: Service) {
        if service == Service::Soniox {
            self.live.lock().unwrap_or_else(PoisonError::into_inner).queued.clear();
        }
        if let Ok(mut refused) = self.refused.lock()
            && !refused.contains(&service)
        {
            refused.push(service);
        }
    }

    fn city_svc(&self, service: Service) -> Option<(Ours, Arc<AtomicU8>)> {
        if self.has_own(service) || self.backend.load(Relaxed) == BACKEND_LEGACY {
            return None;
        }
        Some((self.issuer.clone()?, self.backend.clone()))
    }

    fn busy_remaining_ms(&self) -> u64 {
        if self.has_own(Service::Soniox) {
            return 0;
        }
        Chain::busy_remaining_ms(self)
    }

    fn has_fresh_live_key(&self) -> bool {
        Chain::has_fresh_live_key(self)
    }

    fn clear_busy_cooldown(&self) {
        Chain::clear_busy_cooldown(self);
    }
}
