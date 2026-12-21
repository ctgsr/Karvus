//! Nostr: share a render. Keys (BIP-340 Schnorr on secp256k1), signed events (NIP-01),
//! npub / nsec (NIP-19), the key kept encrypted with a password (NIP-49 `ncryptsec`),
//! uploads to a Blossom media server (BUD-01 / BUD-02, authorised by a kind 24242 event)
//! and publishing to relays over websockets.
//!
//! Nothing here runs by itself: the Share window starts a `Job` when the user clicks
//! Publish. The secret key never leaves the process; only signed events and the file are
//! sent.

use anyhow::{anyhow, bail, Context, Result};
use k256::schnorr::{Signature, SigningKey, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::Duration;

pub const DEFAULT_RELAYS: [&str; 3] = ["wss://relay.damus.io", "wss://nos.lol", "wss://relay.primal.net"];

/// Public Blossom servers that take uploads signed with any key (as listed on
/// blossomservers.com), tried in this order. Each sets its own size limit and keeps files
/// as long as it likes.
pub const DEFAULT_SERVERS: [&str; 7] = [
    "https://blossom.primal.net",
    "https://nostr.download",
    "https://blossom.band",
    "https://cdn.nostrcheck.me",
    "https://nostr.media",
    "https://blossom.f7z.io",
    "https://blossom.oxtr.dev",
];

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if s.len() % 2 != 0 {
        return None;
    }
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).map_err(|e| anyhow!("no random numbers: {e}"))?;
    Ok(b)
}

pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn bech32_encode(hrp: &str, data: &[u8]) -> String {
    bech32::encode::<bech32::Bech32>(bech32::Hrp::parse_unchecked(hrp), data).unwrap_or_default()
}

fn bech32_decode(want: &str, s: &str) -> Result<Vec<u8>> {
    let (hrp, data) = bech32::decode(s.trim()).map_err(|e| anyhow!("not a valid {want}: {e}"))?;
    if hrp.as_str() != want {
        bail!("expected {want}…, got {}…", hrp.as_str());
    }
    Ok(data)
}

/// A key pair. The secret is wiped when this is dropped.
pub struct Keys {
    sk: SigningKey,
}

impl Keys {
    pub fn generate() -> Result<Keys> {
        loop {
            // (almost every 32 random bytes are a valid key)
            if let Ok(sk) = SigningKey::from_slice(&random::<32>()?) {
                return Ok(Keys { sk });
            }
        }
    }

    /// From an `nsec1…` or 64 hex digits.
    pub fn from_secret(s: &str) -> Result<Keys> {
        let s = s.trim();
        let bytes = if s.starts_with("nsec1") { bech32_decode("nsec", s)? } else { unhex(s).ok_or_else(|| anyhow!("enter an nsec1… key or 64 hex digits"))? };
        if bytes.len() != 32 {
            bail!("a secret key has 32 bytes, this has {}", bytes.len());
        }
        Ok(Keys { sk: SigningKey::from_slice(&bytes).map_err(|_| anyhow!("not a valid secret key"))? })
    }

    pub fn pubkey(&self) -> [u8; 32] {
        self.sk.verifying_key().to_bytes().into()
    }
    pub fn pubkey_hex(&self) -> String {
        hex(&self.pubkey())
    }
    pub fn npub(&self) -> String {
        bech32_encode("npub", &self.pubkey())
    }
    /// The secret as `nsec1…`, for a backup the user asked to see.
    pub fn nsec(&self) -> String {
        bech32_encode("nsec", &self.sk.to_bytes())
    }

    pub fn sign(&self, kind: u16, tags: Vec<Vec<String>>, content: String, created_at: u64) -> Result<Event> {
        let pubkey = self.pubkey_hex();
        let id = Event::hash(&pubkey, created_at, kind, &tags, &content);
        let sig = self.sk.sign_raw(&id, &random::<32>()?).map_err(|_| anyhow!("signing failed"))?;
        Ok(Event { id: hex(&id), pubkey, created_at, kind, tags, content, sig: hex(&sig.to_bytes()) })
    }
}

/// `npub1…` -> hex public key (checked).
#[cfg(test)]
pub fn npub_to_hex(npub: &str) -> Result<String> {
    let b = bech32_decode("npub", npub)?;
    VerifyingKey::from_slice(&b).map_err(|_| anyhow!("not a valid public key"))?;
    Ok(hex(&b))
}

/// A signed event (NIP-01).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub id: String,
    pub pubkey: String,
    pub created_at: u64,
    pub kind: u16,
    pub tags: Vec<Vec<String>>,
    pub content: String,
    pub sig: String,
}

impl Event {
    fn hash(pubkey: &str, created_at: u64, kind: u16, tags: &[Vec<String>], content: &str) -> [u8; 32] {
        let ser = serde_json::to_string(&(0, pubkey, created_at, kind, tags, content)).unwrap_or_default();
        Sha256::digest(ser.as_bytes()).into()
    }

    /// The id matches the content and the signature matches the id.
    pub fn verify(&self) -> Result<()> {
        let id = Self::hash(&self.pubkey, self.created_at, self.kind, &self.tags, &self.content);
        if hex(&id) != self.id {
            bail!("event id doesn't match its content");
        }
        let pk = VerifyingKey::from_slice(&unhex(&self.pubkey).unwrap_or_default()).map_err(|_| anyhow!("bad public key"))?;
        let sig = Signature::try_from(unhex(&self.sig).unwrap_or_default().as_slice()).map_err(|_| anyhow!("bad signature"))?;
        pk.verify_raw(&id, &sig).map_err(|_| anyhow!("signature doesn't verify"))
    }

    /// `nevent1…`-free link form: the `note1…` id (NIP-19).
    pub fn note_id(&self) -> String {
        bech32_encode("note", &unhex(&self.id).unwrap_or_default())
    }

    pub fn json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }
}

// ---- NIP-49: the secret key encrypted with a password ----

/// scrypt cost (2^16: about a tenth of a second, 64 MiB).
pub const LOG_N: u8 = 16;

fn nip49_key(password: &str, salt: &[u8], log_n: u8) -> Result<[u8; 32]> {
    use unicode_normalization::UnicodeNormalization;
    let pw: String = password.nfkc().collect();
    let params = scrypt::Params::new(log_n, 8, 1).map_err(|e| anyhow!("{e}"))?;
    let mut key = [0u8; 32];
    scrypt::scrypt(pw.as_bytes(), salt, &params, &mut key).map_err(|e| anyhow!("{e}"))?;
    Ok(key)
}

pub fn encrypt_key(keys: &Keys, password: &str, log_n: u8) -> Result<String> {
    use chacha20poly1305::aead::{Aead, KeyInit, Payload};
    let salt = random::<16>()?;
    let nonce = random::<24>()?;
    // key security byte 0x02: we don't know whether the key was ever handled insecurely
    let ksb = [0x02u8];
    let key = nip49_key(password, &salt, log_n)?;
    let cipher = chacha20poly1305::XChaCha20Poly1305::new_from_slice(&key).map_err(|e| anyhow!("{e}"))?;
    let secret = keys.sk.to_bytes();
    let ct = cipher.encrypt(&nonce.into(), Payload { msg: &secret, aad: &ksb }).map_err(|_| anyhow!("encryption failed"))?;
    let mut out = vec![0x02, log_n];
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ksb);
    out.extend_from_slice(&ct);
    Ok(bech32_encode("ncryptsec", &out))
}

pub fn decrypt_key(ncryptsec: &str, password: &str) -> Result<Keys> {
    use chacha20poly1305::aead::{Aead, KeyInit, Payload};
    let b = bech32_decode("ncryptsec", ncryptsec)?;
    if b.len() != 91 || b[0] != 0x02 {
        bail!("unsupported encrypted key");
    }
    let (log_n, salt, nonce, ksb, ct) = (b[1], &b[2..18], &b[18..42], &b[42..43], &b[43..]);
    let key = nip49_key(password, salt, log_n)?;
    let cipher = chacha20poly1305::XChaCha20Poly1305::new_from_slice(&key).map_err(|e| anyhow!("{e}"))?;
    let nonce: [u8; 24] = nonce.try_into()?;
    let secret = cipher.decrypt(&nonce.into(), Payload { msg: ct, aad: ksb }).map_err(|_| anyhow!("wrong password"))?;
    let keys = Keys { sk: SigningKey::from_slice(&secret).map_err(|_| anyhow!("not a valid secret key"))? };
    Ok(keys)
}

// ---- the saved keys (accounts) ----

/// `~/.config/karvus/nostr-key`: the single key of older versions (moved into
/// [`keys_dir`] as an account by [`migrate`]).
pub fn key_path() -> PathBuf {
    crate::settings::config_dir().join("nostr-key")
}

/// `~/.config/karvus/nostr-keys/`: one `ncryptsec1…` file per account (never the plain key).
pub fn keys_dir() -> PathBuf {
    crate::settings::config_dir().join("nostr-keys")
}

/// An account id names its key file: hex digits only, so a hand-edited settings file can't
/// point outside [`keys_dir`].
fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn account_key_path(id: &str) -> Option<PathBuf> {
    valid_id(id).then(|| keys_dir().join(id))
}

/// A fresh account id.
pub fn new_account_id() -> Result<String> {
    Ok(hex(&random::<8>()?))
}

fn read_key(p: &Path) -> Option<String> {
    std::fs::read_to_string(p).ok().map(|s| s.trim().to_string()).filter(|s| s.starts_with("ncryptsec1"))
}

/// The encrypted key of account `id`.
pub fn saved_key(id: &str) -> Option<String> {
    read_key(&account_key_path(id)?)
}

/// Save account `id`'s encrypted key (a private file, written then renamed).
pub fn save_key(id: &str, ncryptsec: &str) -> Result<()> {
    let p = account_key_path(id).ok_or_else(|| anyhow!("bad account id"))?;
    if let Some(d) = p.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = p.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    {
        use std::io::Write;
        let mut f = crate::platform::create_private(&tmp)?;
        f.write_all(ncryptsec.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, &p)?;
    Ok(())
}

/// Delete account `id`'s key file.
pub fn forget_key(id: &str) -> Result<()> {
    let p = account_key_path(id).ok_or_else(|| anyhow!("bad account id"))?;
    match std::fs::remove_file(p) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
        _ => Ok(()),
    }
}

/// Bring settings up to date: the old single key becomes an account, and a current account
/// that is gone falls back to the first. Returns true when `n` changed.
pub fn migrate(n: &mut crate::settings::NostrSettings) -> bool {
    let mut changed = false;
    if let Some(enc) = read_key(&key_path()) {
        if let Ok(id) = new_account_id() {
            if save_key(&id, &enc).is_ok() {
                let _ = std::fs::remove_file(key_path());
                let name = if n.accounts.is_empty() { "Main".to_string() } else { format!("Account {}", n.accounts.len() + 1) };
                n.accounts.push(crate::settings::NostrAccount { id: id.clone(), name, npub: std::mem::take(&mut n.npub) });
                if n.current.is_empty() {
                    n.current = id;
                }
                changed = true;
            }
        }
    }
    n.accounts.retain(|a| valid_id(&a.id));
    if !n.accounts.iter().any(|a| a.id == n.current) {
        n.current = n.accounts.first().map(|a| a.id.clone()).unwrap_or_default();
        changed = true;
    }
    changed
}

// ---- addresses ----

/// A relay address: `wss://…` (or `ws://` to this machine, for a local test relay).
pub fn check_relay(url: &str) -> Result<()> {
    let u: tungstenite::http::Uri = url.parse().map_err(|_| anyhow!("{url}: not an address"))?;
    let host = u.host().unwrap_or("");
    match u.scheme_str() {
        Some("wss") if !host.is_empty() => Ok(()),
        Some("ws") if is_local(host) => Ok(()),
        _ => bail!("{url}: relays start with wss://"),
    }
}

/// A Blossom server: `https://…` (or `http://` to this machine).
pub fn check_server(url: &str) -> Result<()> {
    let u: tungstenite::http::Uri = url.parse().map_err(|_| anyhow!("{url}: not an address"))?;
    let host = u.host().unwrap_or("");
    match u.scheme_str() {
        Some("https") if !host.is_empty() => Ok(()),
        Some("http") if is_local(host) => Ok(()),
        _ => bail!("{url}: servers start with https://"),
    }
}

fn is_local(host: &str) -> bool {
    matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1")
}

// ---- Blossom ----

/// MIME type by extension.
pub fn mime(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mov") => "video/quicktime",
        Some("mkv") => "video/x-matroska",
        Some("mp3") => "audio/mpeg",
        Some("flac") => "audio/flac",
        Some("wav") => "audio/wav",
        Some("ogg") => "audio/ogg",
        Some("opus") => "audio/opus",
        Some("m4a") => "audio/mp4",
        _ => "application/octet-stream",
    }
}

pub fn is_video(path: &Path) -> bool {
    mime(path).starts_with("video/")
}

/// A file on a Blossom server.
#[derive(Clone, Debug)]
pub struct Blob {
    pub url: String,
    pub sha256: String,
    pub size: u64,
    pub mime: String,
}

/// The `Authorization` header for an upload (BUD-02): a kind 24242 event, base64.
pub fn upload_auth(keys: &Keys, sha256: &str, now: u64) -> Result<String> {
    use base64::Engine;
    let tags = vec![vec!["t".into(), "upload".into()], vec!["x".into(), sha256.into()], vec!["expiration".into(), (now + 600).to_string()]];
    let ev = keys.sign(24242, tags, "Upload a render".into(), now)?;
    Ok(format!("Nostr {}", base64::engine::general_purpose::STANDARD.encode(ev.json())))
}

#[derive(Deserialize)]
struct Descriptor {
    url: String,
    sha256: Option<String>,
}

pub fn upload(server: &str, data: &[u8], mime: &str, keys: &Keys) -> Result<Blob> {
    check_server(server)?;
    let sha = hex(&Sha256::digest(data));
    let auth = upload_auth(keys, &sha, now())?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(30)))
        .timeout_send_body(Some(Duration::from_secs(600)))
        .timeout_recv_body(Some(Duration::from_secs(120)))
        .max_redirects(0)
        .http_status_as_error(false)
        .https_only(!server.starts_with("http://"))
        .build()
        .into();
    let url = format!("{}/upload", server.trim_end_matches('/'));
    let resp = agent.put(&url).header("Authorization", &auth).header("Content-Type", mime).header("X-SHA-256", &sha).send(data).with_context(|| format!("uploading to {server}"))?;
    let status = resp.status();
    let reason = resp.headers().get("x-reason").and_then(|v| v.to_str().ok()).map(str::to_string);
    let body = resp.into_body().read_to_string().unwrap_or_default();
    if !status.is_success() {
        let why = reason.unwrap_or_else(|| body.chars().take(200).collect());
        bail!("{server} refused the upload ({status}){}", if why.trim().is_empty() { String::new() } else { format!(": {}", why.trim()) });
    }
    let d: Descriptor = serde_json::from_str(&body).map_err(|_| anyhow!("{server} sent an unexpected answer"))?;
    if d.sha256.as_deref().is_some_and(|s| !s.eq_ignore_ascii_case(&sha)) {
        bail!("{server} stored a different file");
    }
    if !(d.url.starts_with("https://") || d.url.starts_with("http://")) {
        bail!("{server} sent no link to the file");
    }
    Ok(Blob { url: d.url, sha256: sha, size: data.len() as u64, mime: mime.into() })
}

// ---- relays ----

fn tls() -> Result<Arc<rustls::ClientConfig>> {
    let roots = rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() };
    let cfg = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::aws_lc_rs::default_provider())).with_safe_default_protocol_versions()?.with_root_certificates(roots).with_no_client_auth();
    Ok(Arc::new(cfg))
}

/// Send `ev` to a relay and wait for its `OK`.
pub fn publish(relay: &str, ev: &Event) -> Result<()> {
    use std::net::{TcpStream, ToSocketAddrs};
    use tungstenite::{Message, client::IntoClientRequest};
    check_relay(relay)?;
    let req = relay.into_client_request().map_err(|e| anyhow!("{relay}: {e}"))?;
    let u = req.uri();
    let host = u.host().unwrap_or("").trim_matches(|c| c == '[' || c == ']').to_string();
    let port = u.port_u16().unwrap_or(if u.scheme_str() == Some("wss") { 443 } else { 80 });
    let addrs: Vec<_> = (host.as_str(), port).to_socket_addrs().with_context(|| format!("{relay}: can't find the server"))?.collect();
    let stream = addrs.iter().find_map(|a| TcpStream::connect_timeout(a, Duration::from_secs(10)).ok()).ok_or_else(|| anyhow!("{relay}: can't connect"))?;
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
    let (mut ws, _) = tungstenite::client_tls_with_config(req, stream, None, Some(tungstenite::Connector::Rustls(tls()?))).map_err(|e| anyhow!("{relay}: {e}"))?;
    let msg = serde_json::to_string(&("EVENT", ev)).unwrap_or_default();
    ws.send(Message::Text(msg.into())).map_err(|e| anyhow!("{relay}: {e}"))?;
    let deadline = std::time::Instant::now() + Duration::from_secs(15);
    let r = loop {
        if std::time::Instant::now() > deadline {
            break Err(anyhow!("{relay}: no answer"));
        }
        match ws.read() {
            Ok(Message::Text(t)) => {
                let v: serde_json::Value = serde_json::from_str(t.as_str()).unwrap_or_default();
                if v[0] == "OK" && v[1] == ev.id.as_str() {
                    break if v[2] == true { Ok(()) } else { Err(anyhow!("{relay} refused it: {}", v[3].as_str().unwrap_or(""))) };
                }
            }
            Ok(Message::Close(_)) => break Err(anyhow!("{relay} closed the connection")),
            Ok(_) => {}
            Err(e) => break Err(anyhow!("{relay}: {e}")),
        }
    };
    let _ = ws.close(None);
    r
}

// ---- the post ----

/// How the render is posted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PostKind {
    /// A text note with the link (kind 1): every client shows it.
    #[default]
    Note,
    /// A video event (NIP-71, kind 21, or 22 for vertical videos): video clients.
    Video,
}

#[derive(Clone, Debug, Default)]
pub struct Post {
    pub kind: PostKind,
    pub title: String,
    pub text: String,
    /// Hashtags, without `#`.
    pub hashtags: Vec<String>,
    /// Width and height, for videos.
    pub dim: Option<(u32, u32)>,
}

/// Hashtags from a line like `ytpmv #music, remix`.
pub fn parse_hashtags(s: &str) -> Vec<String> {
    let mut v: Vec<String> = Vec::new();
    for w in s.split(|c: char| c.is_whitespace() || c == ',') {
        let w = w.trim_start_matches('#').to_lowercase();
        if !w.is_empty() && !v.contains(&w) {
            v.push(w);
        }
    }
    v
}

pub fn post_event(keys: &Keys, post: &Post, blob: &Blob, now: u64) -> Result<Event> {
    let mut imeta = vec!["imeta".to_string(), format!("url {}", blob.url), format!("m {}", blob.mime), format!("x {}", blob.sha256), format!("size {}", blob.size)];
    if let Some((w, h)) = post.dim {
        imeta.push(format!("dim {w}x{h}"));
    }
    let title = post.title.trim();
    let text = post.text.trim();
    let mut tags = vec![imeta];
    tags.extend(post.hashtags.iter().map(|t| vec!["t".to_string(), t.clone()]));
    let (kind, content) = match post.kind {
        PostKind::Note => {
            let mut c = String::new();
            for part in [title, text] {
                if !part.is_empty() {
                    c.push_str(part);
                    c.push_str("\n\n");
                }
            }
            c.push_str(&blob.url);
            if !post.hashtags.is_empty() {
                c.push_str("\n\n");
                c.push_str(&post.hashtags.iter().map(|t| format!("#{t}")).collect::<Vec<_>>().join(" "));
            }
            (1, c)
        }
        PostKind::Video => {
            let title = if title.is_empty() { "Untitled" } else { title };
            tags.push(vec!["title".into(), title.into()]);
            tags.push(vec!["published_at".into(), now.to_string()]);
            tags.push(vec!["alt".into(), format!("Video: {title}")]);
            let vertical = post.dim.is_some_and(|(w, h)| h > w);
            (if vertical { 22 } else { 21 }, text.to_string())
        }
    };
    keys.sign(kind, tags, content, now)
}

// ---- the background job ----

pub struct Done {
    pub url: String,
    pub note: String,
    /// Each relay, and whether it took the post.
    pub relays: Vec<(String, std::result::Result<(), String>)>,
}

pub struct Job {
    pub stage: Arc<parking_lot::Mutex<String>>,
    pub cancel: Arc<AtomicBool>,
    pub rx: Receiver<std::result::Result<Done, String>>,
}

/// Upload `file` to the first server that takes it, then post to every relay.
pub fn start(keys: Arc<Keys>, file: PathBuf, post: Post, servers: Vec<String>, relays: Vec<String>) -> Job {
    let stage = Arc::new(parking_lot::Mutex::new("Reading the file".to_string()));
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = channel();
    let (st, c) = (stage.clone(), cancel.clone());
    std::thread::spawn(move || {
        let r = (|| -> Result<Done> {
            if servers.is_empty() {
                bail!("add a media server first");
            }
            if relays.is_empty() {
                bail!("add a relay first");
            }
            let data = std::fs::read(&file).with_context(|| format!("reading {}", file.display()))?;
            let mut errors = Vec::new();
            let mut blob = None;
            for s in &servers {
                if c.load(Ordering::Relaxed) {
                    bail!("cancelled");
                }
                *st.lock() = format!("Uploading {:.1} MB to {s}", data.len() as f64 / 1e6);
                match upload(s, &data, mime(&file), &keys) {
                    Ok(b) => {
                        blob = Some(b);
                        break;
                    }
                    Err(e) => errors.push(format!("{e:#}")),
                }
            }
            let blob = blob.ok_or_else(|| anyhow!("{}", errors.join("; ")))?;
            if c.load(Ordering::Relaxed) {
                bail!("cancelled (the file was uploaded to {}, but nothing was posted)", blob.url);
            }
            *st.lock() = "Posting".into();
            let ev = post_event(&keys, &post, &blob, now())?;
            let results: Vec<_> = std::thread::scope(|sc| {
                let hs: Vec<_> = relays.iter().map(|r| sc.spawn(|| publish(r, &ev).map_err(|e| format!("{e:#}")))).collect();
                hs.into_iter().zip(&relays).map(|(h, r)| (r.clone(), h.join().unwrap_or_else(|_| Err("failed".into())))).collect()
            });
            Ok(Done { url: blob.url, note: ev.note_id(), relays: results })
        })();
        let _ = tx.send(r.map_err(|e| format!("{e:#}")));
    });
    Job { stage, cancel, rx }
}

/// `--nostr-test`: everything that needs no network.
pub fn self_test() -> Result<()> {
    let k = Keys::generate()?;
    println!("generated {}", k.npub());
    let blob = Blob { url: "https://example.com/abc.mp4".into(), sha256: "ab".repeat(32), size: 123, mime: "video/mp4".into() };
    for kind in [PostKind::Note, PostKind::Video] {
        let post = Post { kind, title: "Test \"render\"\n".into(), text: "made with Karvus ✓".into(), hashtags: parse_hashtags("ytpmv #Karvus"), dim: Some((1080, 1920)) };
        let ev = post_event(&k, &post, &blob, now())?;
        ev.verify()?;
        println!("kind {} signed and verified: {}", ev.kind, ev.note_id());
    }
    let enc = encrypt_key(&k, "test password", 12)?;
    let back = decrypt_key(&enc, "test password")?;
    if back.pubkey() != k.pubkey() || decrypt_key(&enc, "wrong").is_ok() {
        bail!("encrypted key round trip failed");
    }
    println!("encrypted key round trip ok");
    let auth = upload_auth(&k, &blob.sha256, now())?;
    println!("upload auth header: {} bytes", auth.len());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// NIP-19's example keys.
    #[test]
    fn bech32_keys() {
        let k = Keys::from_secret("nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5").unwrap();
        assert_eq!(k.nsec(), "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5");
        let k2 = Keys::from_secret("67dea2ed018072d675f5415ecfaed7d2597555e202d85b3d65ea4e58d2d92ffa").unwrap();
        assert_eq!(k.pubkey(), k2.pubkey());
        assert_eq!(npub_to_hex("npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg").unwrap(), "7e7e9c42a91bfef19fa929e5fda1b72e0ebc1a4c1141673e2794234d86addf4e");
        assert!(Keys::from_secret("npub10elfcs4fr0l0r8af98jlmgdh9c8tcxjvz9qkw038js35mp4dma8qzvjptg").is_err());
        assert!(Keys::from_secret("xyz").is_err());
    }

    /// Ids and signatures check out, and a changed event doesn't.
    #[test]
    fn events_sign_and_verify() {
        let k = Keys::generate().unwrap();
        let ev = k.sign(1, vec![vec!["t".into(), "ytpmv".into()]], "hi \"there\"\né ✓ \u{1}".into(), 1_700_000_000).unwrap();
        ev.verify().unwrap();
        let back: Event = serde_json::from_str(&ev.json()).unwrap();
        back.verify().unwrap();
        let mut bad = ev.clone();
        bad.content.push('!');
        assert!(bad.verify().is_err());
        assert!(ev.note_id().starts_with("note1"));
        // the id is the hash of NIP-01's serialisation
        let ser = format!(r#"[0,"{}",1700000000,1,[["t","ytpmv"]],"hi \"there\"\né ✓ \u0001"]"#, ev.pubkey);
        assert_eq!(ev.id, hex(&Sha256::digest(ser.as_bytes())));
    }

    /// Account ids name files in the keys folder: nothing else gets a path.
    #[test]
    fn account_ids() {
        let id = new_account_id().unwrap();
        assert_eq!(account_key_path(&id).unwrap(), keys_dir().join(&id));
        for bad in ["", "../x", "a/b", "nostr-key", &"a".repeat(40)] {
            assert!(account_key_path(bad).is_none(), "{bad}");
        }
    }

    /// NIP-49's test vector, and a round trip.
    #[test]
    fn encrypted_key() {
        let k = decrypt_key("ncryptsec1qgg9947rlpvqu76pj5ecreduf9jxhselq2nae2kghhvd5g7dgjtcxfqtd67p9m0w57lspw8gsq6yphnm8623nsl8xn9j4jdzz84zm3frztj3z7s35vpzmqf6ksu8r89qk5z2zxfmu5gv8th8wclt0h4p", "nostr").unwrap();
        assert_eq!(hex(&k.sk.to_bytes()), "3501454135014541350145413501453fefb02227e449e57cf4d3a3ce05378683");
        let enc = encrypt_key(&k, "pässwörd", 10).unwrap();
        assert!(enc.starts_with("ncryptsec1"));
        // NFKC: a decomposed ä is the same password
        assert_eq!(decrypt_key(&enc, "pa\u{308}sswörd").unwrap().pubkey(), k.pubkey());
        assert!(decrypt_key(&enc, "password").is_err());
    }

    #[test]
    fn posts() {
        let k = Keys::generate().unwrap();
        let blob = Blob { url: "https://cdn.example/x.mp4".into(), sha256: "00".repeat(32), size: 9, mime: "video/mp4".into() };
        let mut p = Post { kind: PostKind::Note, title: "Song".into(), text: "".into(), hashtags: parse_hashtags("#YTPMV, karvus ytpmv"), dim: Some((1280, 720)) };
        assert_eq!(p.hashtags, ["ytpmv", "karvus"]);
        let n = post_event(&k, &p, &blob, 5).unwrap();
        assert_eq!((n.kind, n.content.as_str()), (1, "Song\n\nhttps://cdn.example/x.mp4\n\n#ytpmv #karvus"));
        assert_eq!(n.tags[0], ["imeta", "url https://cdn.example/x.mp4", "m video/mp4", &format!("x {}", "00".repeat(32)), "size 9", "dim 1280x720"]);
        p.kind = PostKind::Video;
        assert_eq!(post_event(&k, &p, &blob, 5).unwrap().kind, 21);
        p.dim = Some((720, 1280));
        let v = post_event(&k, &p, &blob, 5).unwrap();
        assert_eq!(v.kind, 22);
        assert!(v.tags.contains(&vec!["title".to_string(), "Song".to_string()]));
    }

    #[test]
    fn addresses() {
        for ok in ["wss://relay.damus.io", "wss://nos.lol/", "ws://127.0.0.1:7777"] {
            check_relay(ok).unwrap();
        }
        for bad in ["ws://relay.example", "https://relay.example", "relay.example", "wss://"] {
            assert!(check_relay(bad).is_err(), "{bad}");
        }
        check_server("https://blossom.example").unwrap();
        for s in DEFAULT_SERVERS {
            check_server(s).unwrap();
        }
        for r in DEFAULT_RELAYS {
            check_relay(r).unwrap();
        }
        check_server("http://localhost:3000").unwrap();
        assert!(check_server("http://blossom.example").is_err());
        assert!(check_server("file:///etc/passwd").is_err());
    }

    /// The whole share on this machine: a Blossom server and a relay that check what they
    /// get (auth event, hash, signature), then the job's result.
    #[test]
    fn share_end_to_end() {
        use std::io::{BufRead, BufReader, Read, Write};
        use std::net::TcpListener;
        let k = Arc::new(Keys::generate().unwrap());
        let dir = std::env::temp_dir().join(format!("karvus_nostr_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("render.mp4");
        std::fs::write(&file, b"not really a video").unwrap();
        let want_sha = hex(&Sha256::digest(b"not really a video"));

        // Blossom: one PUT /upload
        let http = TcpListener::bind("127.0.0.1:0").unwrap();
        let server = format!("http://127.0.0.1:{}", http.local_addr().unwrap().port());
        let (pk, sha) = (k.pubkey_hex(), want_sha.clone());
        let blossom = std::thread::spawn(move || {
            let (mut c, _) = http.accept().unwrap();
            let mut r = BufReader::new(c.try_clone().unwrap());
            let mut line = String::new();
            r.read_line(&mut line).unwrap();
            assert!(line.starts_with("PUT /upload "), "{line}");
            let (mut len, mut auth) = (0usize, String::new());
            loop {
                let mut h = String::new();
                r.read_line(&mut h).unwrap();
                let h = h.trim_end();
                if h.is_empty() {
                    break;
                }
                let (n, v) = h.split_once(':').unwrap();
                match n.to_ascii_lowercase().as_str() {
                    "content-length" => len = v.trim().parse().unwrap(),
                    "authorization" => auth = v.trim().to_string(),
                    _ => {}
                }
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).unwrap();
            use base64::Engine;
            let ev: Event = serde_json::from_slice(&base64::engine::general_purpose::STANDARD.decode(auth.strip_prefix("Nostr ").unwrap()).unwrap()).unwrap();
            ev.verify().unwrap();
            assert_eq!((ev.kind, ev.pubkey.as_str()), (24242, pk.as_str()));
            assert!(ev.tags.contains(&vec!["x".to_string(), sha.clone()]));
            assert_eq!(hex(&Sha256::digest(&body)), sha);
            let j = format!(r#"{{"url":"https://cdn.example/{sha}.mp4","sha256":"{sha}","size":{len},"type":"video/mp4"}}"#);
            write!(c, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{j}", j.len()).unwrap();
        });

        // relay: one EVENT, answered OK
        let ws = TcpListener::bind("127.0.0.1:0").unwrap();
        let relay = format!("ws://127.0.0.1:{}", ws.local_addr().unwrap().port());
        let got = std::thread::spawn(move || {
            let (c, _) = ws.accept().unwrap();
            let mut s = tungstenite::accept(c).unwrap();
            let m = s.read().unwrap();
            let v: serde_json::Value = serde_json::from_str(m.to_text().unwrap()).unwrap();
            assert_eq!(v[0], "EVENT");
            let ev: Event = serde_json::from_value(v[1].clone()).unwrap();
            ev.verify().unwrap();
            s.send(tungstenite::Message::Text(format!(r#"["OK","{}",true,""]"#, ev.id).into())).unwrap();
            let _ = s.read();
            ev
        });

        let post = Post { kind: PostKind::Video, title: "Test".into(), text: "hi".into(), hashtags: vec!["ytpmv".into()], dim: Some((1280, 720)) };
        let job = start(k.clone(), file, post, vec![server], vec![relay.clone(), "ws://127.0.0.1:1".into()]);
        let done = job.rx.recv_timeout(Duration::from_secs(30)).unwrap().unwrap();
        blossom.join().unwrap();
        let ev = got.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert_eq!(done.url, format!("https://cdn.example/{want_sha}.mp4"));
        assert_eq!(done.note, ev.note_id());
        assert_eq!(ev.kind, 21);
        assert!(ev.tags[0].contains(&format!("url {}", done.url)));
        // the live relay took it, the closed port didn't
        assert_eq!(done.relays[0], (relay, Ok(())));
        assert!(done.relays[1].1.is_err());
    }
}
