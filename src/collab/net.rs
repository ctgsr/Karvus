//! Connections between the people in a session, over iroh (encrypted QUIC). Guests connect to
//! the host with the key from their invitation, and say who they are with an event signed by
//! the invited account that names both connections' keys. Files go over streams of their own.
//! All of it runs on its own threads; the UI thread sends orders and takes `Ev`s.

use super::blobs;
use super::folders;
use super::post::{self, Bye, Wire};
use super::proto::*;
use crate::nostr::{self, relay, Event, Keys};
use anyhow::{anyhow, bail, Context, Result};
use iroh::endpoint::{presets, Connection, QuicTransportConfig, RecvStream, SendStream, VarInt};
use iroh::{Endpoint, EndpointAddr, RelayMode, SecretKey, TransportAddr};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::mpsc as chan;
use tokio::time::timeout;

const ALPN: &[u8] = b"karvus/session/1";
/// The kind of the event that proves an account (never published).
const PROOF: u16 = 22243;
/// The kind of an invitation (inside a wrap).
pub const INVITE: u16 = 24244;
/// Messages waiting for one person before they count as gone.
const MAX_QUEUE: usize = 4096;
/// What one person has sent may take up so much (in KB) until it is looked at: from a guest,
/// and from the host. Then they have to wait.
const WAITING_UP: usize = 32 << 10;
const WAITING_DOWN: usize = 128 << 10;
/// People at the door at once.
const MAX_KNOCKS: usize = 16;
const CHUNK: usize = 1 << 16;
/// How long a question for a file waits for it to get here.
const PATIENCE: Duration = Duration::from_secs(8);
pub const MAX_POST_RELAYS: usize = 4;
/// Why a connection was ended by the one at the other end.
const BYE: u32 = 1;

/// What an invitation says (sent encrypted, to one account).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Invite {
    pub v: u32,
    /// Random, to be shown at the door.
    pub secret: String,
    pub title: String,
    pub name: String,
    pub addr: EndpointAddr,
    pub until: u64,
    /// Where to write when that can't be reached: a key made for this session, and relays.
    #[serde(default)]
    pub post: String,
    #[serde(default)]
    pub relays: Vec<String>,
}

pub struct Invited {
    pub secret: String,
    pub until: u64,
}

/// Who may come in.
#[derive(Default)]
pub struct Door {
    /// By public key (hex).
    pub invited: HashMap<String, Vec<Invited>>,
    /// Let in before: they may come back after a dropout.
    pub known: HashSet<String>,
}

/// What others may have from this computer.
pub struct Shelf {
    pub files: Mutex<HashMap<String, PathBuf>>,
    pub folders: Mutex<HashMap<u64, PathBuf>>,
    pub max_file: u64,
    /// Bytes this session may still take in.
    pub room: AtomicU64,
    /// Files above `ask_above` that were said yes to.
    pub allowed: Mutex<HashSet<String>>,
    pub ask_above: u64,
    dir: PathBuf,
    /// Files on their way in, by name: they can be passed on already.
    parts: Mutex<HashMap<String, Arc<Growing>>>,
    /// What is in the folders of earlier sessions.
    before: Mutex<HashMap<PathBuf, HashMap<String, String>>>,
}

/// A file that is still being received.
struct Growing {
    path: PathBuf,
    size: u64,
    /// Bytes that are on disk.
    done: AtomicU64,
    /// It won't get any further.
    dead: AtomicBool,
}

/// Takes a file off the list of those on their way, however it ends.
struct Arriving<'a>(&'a Shelf, String, Arc<Growing>);
impl Drop for Arriving<'_> {
    fn drop(&mut self) {
        self.2.dead.store(true, Ordering::Release);
        self.0.parts.lock().remove(&self.1);
    }
}

impl Shelf {
    pub fn new(dir: PathBuf, max_file: u64, room: u64, ask_above: u64) -> Self {
        Self { files: Default::default(), folders: Default::default(), max_file, room: AtomicU64::new(room), allowed: Default::default(), ask_above, dir, parts: Default::default(), before: Default::default() }
    }
}

pub enum Ev {
    /// Host: where guests can reach me now.
    Addr(EndpointAddr),
    /// Someone invited is at the door.
    Knock { conn: u64, npub: String, name: String },
    FromGuest(u64, ToHost, Held),
    FromHost(ToGuest, Held),
    /// Guest: connected. Host: (never)
    Up,
    /// A guest is gone; or (0) the host is, for good or until it is reached again.
    Gone { conn: u64, why: String, over: bool },
    Progress { file: String, done: u64, size: u64 },
    /// A file asked for by name is in the session's folder, or not.
    File { file: String, r: Result<(), String> },
    /// It is large: ask first.
    Big { file: String, size: u64 },
    /// An answer to `look` or `fetch`.
    Entries { id: u64, r: Result<Vec<Entry>, String> },
    Fetched { id: u64, r: Result<(String, u64), String> },
}

/// Room that a message takes up until it was looked at (`WAITING_UP`).
pub struct Held(#[allow(dead_code)] tokio::sync::OwnedSemaphorePermit);

/// What a message of so many bytes takes of `all` (one that is larger can still come by itself).
fn weight(bytes: usize, all: usize) -> u32 {
    (bytes / 1024 + 1).min(all) as u32
}

/// How someone is reached.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Way {
    Direct,
    Relayed,
    /// Only edits and chat, slowly.
    Nostr,
}

#[derive(Clone)]
enum Line {
    Iroh(Connection),
    /// Says why it ends.
    Post(chan::UnboundedSender<String>),
}

impl Line {
    fn close(&self, code: u32, why: &str) {
        match self {
            Line::Iroh(c) => c.close(code.into(), why.as_bytes()),
            Line::Post(p) => {
                let _ = p.send(why.into());
            }
        }
    }
    fn iroh(&self) -> Result<Connection> {
        match self {
            Line::Iroh(c) => Ok(c.clone()),
            Line::Post(_) => bail!("files need a connection, and there are only messages over Nostr now"),
        }
    }
}

/// The host's place on Nostr relays for guests who can't connect.
pub struct Post {
    pub keys: Keys,
    pub relays: Vec<String>,
}

struct Link {
    line: Line,
    out: chan::Sender<Arc<[u8]>>,
    npub: String,
    who: Option<u32>,
}

struct Inner {
    host: bool,
    ep: Endpoint,
    ev: mpsc::Sender<Ev>,
    wake: Wake,
    links: Mutex<HashMap<u64, Link>>,
    next: AtomicU64,
    door: Arc<Mutex<Door>>,
    shelf: Arc<Shelf>,
    /// Guest: my number.
    me: AtomicU64,
    stop: AtomicBool,
    /// Host: messages over Nostr.
    post: Option<Post>,
    /// Files fetched out of folders at once.
    fetches: tokio::sync::Semaphore,
}

/// Called when there is something in `rx`.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

pub struct Net {
    inner: Arc<Inner>,
    pub rx: mpsc::Receiver<Ev>,
    rt: Option<tokio::runtime::Runtime>,
}

/// Which relays help people behind routers to find each other.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Relays {
    #[default]
    Usual,
    Own(String),
    /// Only this computer (checks).
    None,
}

async fn endpoint(relays: &Relays) -> Result<Endpoint> {
    let mode = match relays {
        Relays::Usual => RelayMode::Default,
        Relays::Own(u) => RelayMode::custom([u.parse().map_err(|e| anyhow!("{u}: {e}"))?]),
        Relays::None => RelayMode::Disabled,
    };
    let quic = QuicTransportConfig::builder()
        .keep_alive_interval(Duration::from_secs(5))
        .max_idle_timeout(Some(Duration::from_secs(30).try_into()?))
        .max_concurrent_bidi_streams(32u32.into())
        // (room for a fast line over a long way: 100 MB/s at 80 ms)
        .stream_receive_window((8u32 << 20).into())
        .receive_window((32u32 << 20).into())
        .send_window(32 << 20)
        .max_concurrent_uni_streams(0u32.into())
        .build();
    let b = Endpoint::builder(presets::Minimal).secret_key(SecretKey::from_bytes(&nostr::random()?)).relay_mode(mode).transport_config(quic).alpns(vec![ALPN.to_vec()]);
    let b = if *relays == Relays::None { b.bind_addr("127.0.0.1:0")? } else { b };
    Ok(b.bind().await?)
}

fn frame<T: Serialize>(m: &T) -> Result<Arc<[u8]>> {
    let mut v = vec![0u8; 4];
    serde_json::to_writer(&mut v, m)?;
    let n = u32::try_from(v.len() - 4)?;
    v[..4].copy_from_slice(&n.to_le_bytes());
    Ok(v.into())
}

/// The next message. None: the other side has finished.
async fn message<T: serde::de::DeserializeOwned>(r: &mut RecvStream, max: usize) -> Result<Option<T>> {
    Ok(sized_message(r, max).await?.map(|m| m.0))
}

/// The same, with its size.
async fn sized_message<T: serde::de::DeserializeOwned>(r: &mut RecvStream, max: usize) -> Result<Option<(T, usize)>> {
    let mut n = [0u8; 4];
    match r.read(&mut n[..1]).await? {
        None | Some(0) => return Ok(None),
        _ => r.read_exact(&mut n[1..]).await?,
    }
    let n = u32::from_le_bytes(n) as usize;
    if n > max {
        bail!("a message is too long");
    }
    // (room only for what has come)
    let mut v = Vec::with_capacity(n.min(CHUNK));
    while v.len() < n {
        let c = r.read_chunk((n - v.len()).min(CHUNK)).await?.context("cut off")?;
        v.extend_from_slice(&c);
    }
    Ok(Some((serde_json::from_slice(&v)?, n)))
}

/// The messages in some bytes with their sizes, at most `most`.
fn unpack<T: serde::de::DeserializeOwned>(mut b: &[u8], most: usize) -> Result<Vec<(T, usize)>> {
    let mut out = Vec::new();
    while let Some((n, rest)) = b.split_first_chunk::<4>() {
        let n = u32::from_le_bytes(*n) as usize;
        if n > rest.len() || out.len() >= most {
            bail!("damaged");
        }
        out.push((serde_json::from_slice(&rest[..n])?, n));
        b = &rest[n..];
    }
    Ok(out)
}

fn proof_tags(secret: &str, host: &str, guest: &str) -> Vec<Vec<String>> {
    [["karvus", secret], ["host", host], ["guest", guest]].map(|t| t.map(String::from).to_vec()).to_vec()
}

fn reason(e: &iroh::endpoint::ConnectionError) -> (String, bool) {
    use iroh::endpoint::ConnectionError::*;
    match e {
        ApplicationClosed(c) => (clean_text(&String::from_utf8_lossy(&c.reason), 200), c.error_code == VarInt::from_u32(BYE)),
        TimedOut => ("the connection was lost".into(), false),
        LocallyClosed => (String::new(), true),
        e => (e.to_string(), false),
    }
}

impl Net {
    fn start(host: bool, door: Arc<Mutex<Door>>, shelf: Arc<Shelf>, relays: Relays, wake: Wake, post: Option<Post>) -> Result<Net> {
        let rt = tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("multiplayer").enable_all().build()?;
        let (ev, rx) = mpsc::channel();
        let ep = rt.block_on(async { timeout(Duration::from_secs(10), endpoint(&relays)).await })??;
        let inner = Arc::new(Inner { host, ep, ev, wake, links: Default::default(), next: AtomicU64::new(1), door, shelf, me: AtomicU64::new(0), stop: AtomicBool::new(false), post, fetches: tokio::sync::Semaphore::new(4) });
        Ok(Net { inner, rx, rt: Some(rt) })
    }

    pub fn host(door: Arc<Mutex<Door>>, shelf: Arc<Shelf>, relays: Relays, wake: Wake, post: Option<Post>) -> Result<Net> {
        let n = Self::start(true, door, shelf, relays, wake, post)?;
        if n.inner.post.as_ref().is_some_and(|p| !p.relays.is_empty()) {
            let (i, rt) = (n.inner.clone(), n.rt.as_ref().context("stopped")?.handle().clone());
            std::thread::Builder::new().name("multiplayer post".into()).spawn(move || i.post_office(&rt))?;
        }
        let i = n.inner.clone();
        n.spawn(async move {
            let mut last = None;
            while !i.stop.load(Ordering::Relaxed) {
                let a = i.ep.addr();
                if last.as_ref() != Some(&a) && !a.addrs.is_empty() {
                    i.tell(Ev::Addr(a.clone()));
                    last = Some(a);
                }
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        });
        let i = n.inner.clone();
        n.spawn(async move {
            let knocks = Arc::new(tokio::sync::Semaphore::new(MAX_KNOCKS));
            while let Some(c) = i.ep.accept().await {
                let Ok(p) = knocks.clone().try_acquire_owned() else {
                    c.refuse();
                    continue;
                };
                let i = i.clone();
                tokio::spawn(async move {
                    // (who isn't invited learns nothing)
                    if let Ok(Ok((conn, tx, rx, npub, name))) = timeout(Duration::from_secs(15), i.meet(c)).await {
                        drop(p);
                        i.guest(conn, tx, rx, npub, name).await;
                    }
                });
            }
        });
        Ok(n)
    }

    pub fn join(invite: Invite, keys: Arc<Keys>, name: String, shelf: Arc<Shelf>, relays: Relays, wake: Wake) -> Result<Net> {
        let n = Self::start(false, Default::default(), shelf, relays, wake, None)?;
        let i = n.inner.clone();
        n.spawn(async move {
            let mut tries = 0;
            while !i.stop.load(Ordering::Relaxed) {
                let was_up = AtomicBool::new(false);
                let (mut why, mut over) = match i.visit(&invite, &keys, &name, &was_up).await {
                    Ok(x) => x,
                    Err(e) => (format!("{e:#}"), false),
                };
                // no way to the host: by post, while trying again now and then
                if !over && !was_up.load(Ordering::Relaxed) && !invite.post.is_empty() && !i.stop.load(Ordering::Relaxed) {
                    i.links.lock().clear();
                    let better = async {
                        loop {
                            tokio::time::sleep(Duration::from_secs(60)).await;
                            if let Ok(Ok(c)) = timeout(Duration::from_secs(25), i.ep.connect(invite.addr.clone(), ALPN)).await {
                                c.close(0u32.into(), b"");
                                return;
                            }
                        }
                    };
                    tokio::select! {
                        r = i.write_to(&invite, &keys, &name, &was_up) => match r {
                            Ok(x) => (why, over) = x,
                            Err(e) if was_up.load(Ordering::Relaxed) => why = format!("{e:#}"),
                            // (the first reason says more)
                            Err(_) => {}
                        },
                        _ = better => {
                            why = "there is a connection now".into();
                            was_up.store(true, Ordering::Relaxed);
                        }
                    }
                }
                tries = if was_up.load(Ordering::Relaxed) { 0 } else { tries + 1 };
                i.links.lock().clear();
                let over = over || tries >= 40;
                i.tell(Ev::Gone { conn: 0, why, over });
                if over {
                    break;
                }
                tokio::time::sleep(Duration::from_secs(if cfg!(test) { 0 } else { 3 })).await;
            }
        });
        Ok(n)
    }

    fn spawn(&self, f: impl std::future::Future<Output = ()> + Send + 'static) {
        if let Some(rt) = &self.rt {
            rt.spawn(f);
        }
    }

    /// This connection's key, as invitations name it.
    #[cfg(test)]
    pub fn addr(&self) -> EndpointAddr {
        self.inner.ep.addr()
    }

    /// Host: let someone at the door in, as person `who`.
    pub fn accept(&self, conn: u64, who: u32) {
        let old = {
            let mut l = self.inner.links.lock();
            let Some(npub) = l.get(&conn).map(|x| x.npub.clone()) else { return };
            self.inner.door.lock().known.insert(npub.clone());
            let old: Vec<u64> = l.iter().filter(|(c, x)| **c != conn && x.npub == npub).map(|(c, _)| *c).collect();
            if let Some(x) = l.get_mut(&conn) {
                x.who = Some(who);
            }
            old
        };
        old.into_iter().for_each(|c| self.close(c, "You joined from somewhere else"));
    }

    /// Host: end a connection, saying why.
    pub fn close(&self, conn: u64, why: &str) {
        if let Some(l) = self.inner.links.lock().remove(&conn) {
            l.line.close(BYE, why);
        }
    }

    /// Nobody by this name comes in any more.
    pub fn ban(&self, npub: &str) {
        let mut d = self.inner.door.lock();
        d.known.remove(npub);
        d.invited.remove(npub);
        drop(d);
        let gone: Vec<u64> = self.inner.links.lock().iter().filter(|(_, l)| l.npub == npub).map(|(c, _)| *c).collect();
        gone.into_iter().for_each(|c| self.close(c, REMOVED));
    }

    /// To some guests (host), or to the host (`&[0]`).
    pub fn send<T: Serialize>(&self, to: &[u64], m: &T) {
        let f = match frame(m) {
            Ok(f) => f,
            Err(_) => return,
        };
        let full: Vec<u64> = {
            let l = self.inner.links.lock();
            to.iter().filter(|c| l.get(c).is_some_and(|l| l.out.try_send(f.clone()).is_err())).copied().collect()
        };
        for c in full {
            self.close(c, "The connection is too slow");
            self.inner.tell(Ev::Gone { conn: c, why: "their connection is too slow".into(), over: false });
        }
    }

    pub fn is_host(&self) -> bool {
        self.inner.host
    }

    /// Guest: my number, once I'm in.
    pub fn set_me(&self, who: u32) {
        self.inner.me.store(who as u64, Ordering::Relaxed);
    }

    pub fn way(&self, conn: u64) -> Option<Way> {
        let l = self.inner.links.lock().get(&conn).map(|l| l.line.clone())?;
        let Line::Iroh(c) = l else { return Some(Way::Nostr) };
        let direct = c.paths().iter().any(|p| p.is_selected() && matches!(p.remote_addr(), TransportAddr::Ip(_)));
        Some(if direct { Way::Direct } else { Way::Relayed })
    }

    /// Get a file of the session from one of `from`. Ends in `File` or `Big`.
    pub fn get(&self, file: &str, from: Vec<u64>) {
        let (i, file) = (self.inner.clone(), file.to_string());
        self.spawn(async move {
            // from an earlier session?
            let (sh, f) = (i.shelf.clone(), file.clone());
            if let Ok(true) = tokio::task::spawn_blocking(move || sh.from_before(&f)).await {
                return i.tell(Ev::File { file, r: Ok(()) });
            }
            let mut why = "nobody here has it".to_string();
            for c in from {
                let conn = match i.conn(c) {
                    Ok(c) => c,
                    Err(e) => {
                        why = format!("{e:#}");
                        continue;
                    }
                };
                match i.take(&conn, None, &file, Some(&file)).await {
                    Ok(Got::File(..)) => return i.tell(Ev::File { file, r: Ok(()) }),
                    Ok(Got::Big(size)) => return i.tell(Ev::Big { file, size }),
                    Err(e) => why = format!("{e:#}"),
                }
            }
            i.tell(Ev::File { file, r: Err(why) });
        });
    }

    /// The connection questions about person `who`'s folders go to.
    fn way_to(&self, who: u32) -> Result<Connection> {
        match self.inner.host {
            true => self.inner.links.lock().values().find(|l| l.who == Some(who)).context("they are gone")?.line.iroh(),
            false => self.inner.conn(0),
        }
    }

    /// What is in a folder of someone's. Ends in `Entries`.
    pub fn look(&self, id: u64, who: u32, folder: u64, at: Vec<String>) {
        let (i, conn) = (self.inner.clone(), self.way_to(who));
        self.spawn(async move {
            let r = async {
                let (_s, mut r) = ask(&conn?, &Ask::Look { who, id: folder, at }).await?;
                match timeout(Duration::from_secs(30), message::<Answer>(&mut r, 4 << 20)).await?? {
                    Some(Answer::Entries(v)) => Ok(clean_entries(v)),
                    Some(Answer::No(w)) => bail!(clean_text(&w, 200)),
                    _ => bail!("no answer"),
                }
            };
            let r: Result<_> = r.await;
            i.tell(Ev::Entries { id, r: r.map_err(|e| format!("{e:#}")) });
        });
    }

    /// Get a file out of someone's folder. Ends in `Fetched`.
    pub fn fetch(&self, id: u64, who: u32, folder: u64, at: Vec<String>) {
        let (i, conn) = (self.inner.clone(), self.way_to(who));
        self.spawn(async move {
            let name = at.last().cloned().unwrap_or_default();
            let r = async {
                let _turn = i.fetches.acquire().await?;
                match i.take(&conn?, Some(Ask::Fetch { who, id: folder, at }), &name, None).await? {
                    Got::File(n, size) => Ok((n, size)),
                    Got::Big(_) => bail!("too big"),
                }
            };
            let r: Result<_> = r.await;
            i.tell(Ev::Fetched { id, r: r.map_err(|e| format!("{e:#}")) });
        });
    }

    /// Say goodbye to everyone and stop. `wait`: until they have heard it (quitting).
    pub fn end(mut self, why: &str, wait: bool) {
        self.goodbye(why, wait);
    }

    fn goodbye(&mut self, why: &str, wait: bool) {
        let Some(rt) = self.rt.take() else { return };
        self.inner.stop.store(true, Ordering::Relaxed);
        let mut by_post = false;
        for (_, l) in self.inner.links.lock().drain() {
            l.line.close(BYE, if why.is_empty() && self.inner.host { ENDED } else { why });
            by_post |= matches!(l.line, Line::Post(_));
        }
        let ep = self.inner.ep.clone();
        let go = move || {
            rt.block_on(async { timeout(Duration::from_secs(1), ep.close()).await.ok() });
            if by_post {
                std::thread::sleep(Duration::from_millis(400));
            }
            rt.shutdown_background();
        };
        if wait {
            go();
        } else {
            std::thread::spawn(go);
        }
    }
}

impl Drop for Net {
    fn drop(&mut self) {
        self.goodbye("", false);
    }
}

enum Got {
    /// The name it has in the session, and its size.
    File(String, u64),
    Big(u64),
}

fn clean_entries(v: Vec<Entry>) -> Vec<Entry> {
    // (a name that would look different is left out: asking for it would fail anyway)
    v.into_iter().take(MAX_ENTRIES).filter(|e| clean_text(&e.name, 255) == e.name).collect()
}

async fn ask(c: &Connection, a: &Ask) -> Result<(SendStream, RecvStream)> {
    let (mut s, r) = timeout(Duration::from_secs(20), c.open_bi()).await??;
    s.write_all(&frame(a)?).await?;
    s.finish()?;
    Ok((s, r))
}

/// A file being received: gone if it isn't finished, unless the rest can still come.
struct Part(PathBuf, bool);
impl Drop for Part {
    fn drop(&mut self) {
        if !self.1 {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}

impl Shelf {
    /// Take a file from the folder of another session on this computer, if one has it.
    fn from_before(&self, file: &str) -> bool {
        let Some(all) = self.dir.parent().filter(|_| blobs::is_name(file)) else { return false };
        for d in std::fs::read_dir(all).into_iter().flatten().flatten() {
            let name = self.before.lock().entry(d.path()).or_insert_with(|| blobs::index(&d.path())).get(file).cloned();
            let p = d.path().join(name.as_deref().unwrap_or(file));
            if d.path() == self.dir || !std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_file() && m.len() <= self.max_file) {
                continue;
            }
            // (it may have been changed since)
            if blobs::name_file(&p, self.max_file).is_ok_and(|n| n == file) {
                let to = self.dir.join(file);
                if std::fs::hard_link(&p, &to).is_ok() || std::fs::copy(&p, &to).is_ok() {
                    return true;
                }
            }
        }
        false
    }

    /// Forget what was only half received.
    pub fn clear_parts(&self) {
        for e in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            if e.path().extension().is_some_and(|x| x == "part") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
}

/// End a file that can't be sent to its end, so that nobody takes what else would be said for
/// a part of it.
fn broken(s: &mut SendStream) {
    let _ = s.reset(1u32.into());
}

impl Inner {
    fn tell(&self, e: Ev) {
        let _ = self.ev.send(e);
        (self.wake)();
    }

    fn conn(&self, c: u64) -> Result<Connection> {
        self.links.lock().get(&c).context("nobody here has it")?.line.iroh()
    }

    /// Host: find out who is knocking.
    async fn meet(&self, c: iroh::endpoint::Incoming) -> Result<(Connection, SendStream, RecvStream, String, String)> {
        let conn = c.await?;
        let (tx, mut rx) = conn.accept_bi().await?;
        let Some(ToHost::Hello { version, name, proof }) = message(&mut rx, MAX_HELLO).await? else { bail!("no hello") };
        self.check(&self.ep.id().to_string(), &conn.remote_id().to_string(), &proof)?;
        if version != VERSION {
            conn.close(BYE.into(), b"You and the host need the same version of Karvus");
            bail!("another version");
        }
        Ok((conn, tx, rx, proof.pubkey, clean_name(&name)))
    }

    fn check(&self, host: &str, guest: &str, proof: &Event) -> Result<()> {
        if proof.kind != PROOF {
            bail!("not a proof");
        }
        let d = self.door.lock();
        let now = nostr::now();
        let known = d.known.contains(&proof.pubkey);
        let ok = d.invited.get(&proof.pubkey).into_iter().flatten().any(|i| (known || i.until > now) && proof.tags == proof_tags(&i.secret, host, guest));
        drop(d);
        if !ok {
            bail!("not invited");
        }
        proof.verify()
    }

    /// Host: a guest's connection, from the door to the end.
    async fn guest(self: &Arc<Self>, conn: Connection, mut tx: SendStream, mut rx: RecvStream, npub: String, name: String) {
        let (id, mut queue) = self.arrive(Line::Iroh(conn.clone()), npub, name);
        let _ = tx.set_priority(10);
        let write = async {
            while let Some(m) = queue.recv().await {
                timeout(Duration::from_secs(120), tx.write_all(&m)).await??;
            }
            anyhow::Ok(())
        };
        let read = async {
            // (nothing is heard before the host says yes)
            while self.who(id).is_none() {
                if !self.links.lock().contains_key(&id) {
                    return anyhow::Ok(());
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let i = self.clone();
            let c = conn.clone();
            let serve = async move {
                while let Ok((s, r)) = c.accept_bi().await {
                    let Some(asker) = i.who(id) else { break };
                    let i = i.clone();
                    tokio::spawn(async move { i.answer(asker, s, r).await });
                }
            };
            let listen = async {
                let room = Arc::new(tokio::sync::Semaphore::new(WAITING_UP));
                while let Some((m, n)) = sized_message::<ToHost>(&mut rx, MAX_UP).await? {
                    let held = room.clone().acquire_many_owned(weight(n, WAITING_UP)).await?;
                    self.tell(Ev::FromGuest(id, m, Held(held)));
                }
                anyhow::Ok(())
            };
            tokio::select! { _ = serve => Ok(()), r = listen => r }
        };
        let r = tokio::select! { r = write => r, r = read => r, e = conn.closed() => Err(e.into()) };
        let why = match conn.close_reason() {
            Some(e) => reason(&e).0,
            None => r.err().map(|e| format!("{e:#}")).unwrap_or_default(),
        };
        conn.close(BYE.into(), b"");
        if self.links.lock().remove(&id).is_some() {
            self.tell(Ev::Gone { conn: id, why, over: false });
        }
    }

    /// Host: someone proven is at the door.
    fn arrive(&self, line: Line, npub: String, name: String) -> (u64, chan::Receiver<Arc<[u8]>>) {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (out, queue) = chan::channel::<Arc<[u8]>>(MAX_QUEUE);
        {
            let mut l = self.links.lock();
            // one of them at the door at a time
            let again: Vec<u64> = l.iter().filter(|(_, x)| x.npub == npub && x.who.is_none()).map(|(c, _)| *c).collect();
            for c in again {
                if let Some(x) = l.remove(&c) {
                    x.line.close(0, "");
                    self.tell(Ev::Gone { conn: c, why: String::new(), over: true });
                }
            }
            l.insert(id, Link { line, out, npub: npub.clone(), who: None });
        }
        self.tell(Ev::Knock { conn: id, npub, name });
        (id, queue)
    }

    fn who(&self, conn: u64) -> Option<u32> {
        self.links.lock().get(&conn)?.who
    }

    /// Guest: one connection to the host, to its end: why, and whether that was the last.
    async fn visit(self: &Arc<Self>, invite: &Invite, keys: &Keys, name: &str, was_up: &AtomicBool) -> Result<(String, bool)> {
        let conn = timeout(Duration::from_secs(25), self.ep.connect(invite.addr.clone(), ALPN)).await.map_err(|_| anyhow!("the host can't be reached"))?.map_err(|e| anyhow!("the host can't be reached: {e}"))?;
        let (mut tx, mut rx) = conn.open_bi().await?;
        // (words and edits go before files)
        let _ = tx.set_priority(10);
        let tags = proof_tags(&invite.secret, &invite.addr.id.to_string(), &self.ep.id().to_string());
        let proof = keys.sign(PROOF, tags, String::new(), nostr::now())?;
        // (before the hello: the host may answer at once, and what is sent without a link is lost)
        let (out, mut queue) = chan::channel::<Arc<[u8]>>(MAX_QUEUE);
        self.links.lock().insert(0, Link { line: Line::Iroh(conn.clone()), out, npub: String::new(), who: Some(0) });
        tx.write_all(&frame(&ToHost::Hello { version: VERSION, name: name.into(), proof })?).await?;
        self.tell(Ev::Up);
        let write = async {
            while let Some(m) = queue.recv().await {
                tx.write_all(&m).await?;
            }
            anyhow::Ok(())
        };
        let listen = async {
            let room = Arc::new(tokio::sync::Semaphore::new(WAITING_DOWN));
            while let Some((m, n)) = sized_message::<ToGuest>(&mut rx, MAX_DOWN).await? {
                let held = room.clone().acquire_many_owned(weight(n, WAITING_DOWN)).await?;
                if matches!(m, ToGuest::Welcome { .. }) {
                    was_up.store(true, Ordering::Relaxed);
                }
                self.tell(Ev::FromHost(m, Held(held)));
            }
            anyhow::Ok(())
        };
        let serve = async {
            while let Ok((s, r)) = conn.accept_bi().await {
                let i = self.clone();
                tokio::spawn(async move { i.answer(0, s, r).await });
            }
        };
        let r = tokio::select! { r = write => r, r = listen => r, _ = serve => Ok(()), e = conn.closed() => Err(e.into()) };
        // (the reason may be a moment behind the end of the stream)
        let _ = timeout(Duration::from_millis(500), conn.closed()).await;
        let end = conn.close_reason();
        conn.close(BYE.into(), b"");
        match end {
            Some(e) => Ok(reason(&e)),
            None => Err(r.err().unwrap_or_else(|| anyhow!("the connection was lost"))),
        }
    }

    // ---- over Nostr ----

    /// Host: sort what comes in by who wrote it.
    fn post_office(self: Arc<Self>, rt: &tokio::runtime::Handle) {
        let Some(p) = &self.post else { return };
        let (ex, inbox) = relay::Outbox::start(Arc::new(p.keys.duplicate()), &p.relays, post::KIND);
        let ex = Arc::new(ex);
        let mut boxes: HashMap<String, chan::Sender<Event>> = HashMap::new();
        let strangers = Arc::new(tokio::sync::Semaphore::new(2 * MAX_KNOCKS));
        let mut new = std::collections::VecDeque::new();
        while !self.stop.load(Ordering::Relaxed) {
            let Ok(ev) = inbox.rx.recv_timeout(Duration::from_millis(300)) else { continue };
            boxes.retain(|_, b| !b.is_closed());
            if let Some(b) = boxes.get(&ev.pubkey) {
                // (one that is full loses it: it comes again)
                let _ = b.try_send(ev);
                continue;
            }
            // strangers are only looked at now and then
            new.retain(|t: &std::time::Instant| t.elapsed().as_secs() < 30);
            if new.len() >= 2 * MAX_KNOCKS {
                continue;
            }
            let Ok(turn) = strangers.clone().try_acquire_owned() else { continue };
            new.push_back(std::time::Instant::now());
            let Ok(wire) = Wire::new(p.keys.duplicate(), &ev.pubkey) else { continue };
            let (tx, rx) = chan::channel(64);
            let from = ev.pubkey.clone();
            let _ = tx.try_send(ev);
            boxes.insert(from.clone(), tx);
            let (i, ex, host) = (self.clone(), ex.clone(), p.keys.pubkey_hex());
            rt.spawn(async move { i.pen_friend(wire, rx, &ex, &host, &from, turn).await });
        }
    }

    /// Host: one guest who writes.
    async fn pen_friend(self: Arc<Self>, mut wire: Wire, mut rx: chan::Receiver<Event>, ex: &relay::Outbox, host: &str, guest: &str, turn: tokio::sync::OwnedSemaphorePermit) {
        // who are they?
        let hello = async {
            loop {
                wire.due(std::time::Instant::now())?.into_iter().for_each(|e| ex.send(e));
                let Ok(ev) = timeout(Duration::from_millis(200), rx.recv()).await else { continue };
                if let Some(b) = wire.take(&ev.context("stopped")?, MAX_HELLO)?.into_iter().next() {
                    return anyhow::Ok(b);
                }
            }
        };
        let Ok(Ok(b)) = timeout(Duration::from_secs(20), hello).await else { return };
        let Ok(mut l) = unpack::<ToHost>(&b, 1) else { return };
        let Some((ToHost::Hello { version, name, proof }, _)) = l.pop() else { return };
        if self.check(host, guest, &proof).is_err() {
            return;
        }
        // (no stranger any more)
        drop(turn);
        if version != VERSION {
            if let Ok(e) = wire.bye("You and the host need the same version of Karvus") {
                ex.send(e);
            }
            return;
        }
        let (end, ended) = chan::unbounded_channel();
        let (id, queue) = self.arrive(Line::Post(end), proof.pubkey, clean_name(&name));
        let mut early = Vec::new();
        let room = Arc::new(tokio::sync::Semaphore::new(WAITING_UP));
        let r = self.correspond(&mut wire, &mut rx, ex, queue, ended, MAX_UP, |b| {
            // (nothing is heard before the host says yes)
            match b {
                Some(b) if early.len() + b.len() > MAX_UP => bail!("too much at once"),
                Some(b) => early.extend(b),
                None => {}
            }
            if !early.is_empty() && self.who(id).is_some() {
                for (m, n) in unpack::<ToHost>(&std::mem::take(&mut early), 10_000)? {
                    // (little fits into letters: who sends that much means no good)
                    let held = room.clone().try_acquire_many_owned(weight(n, WAITING_UP)).ok().context("too much at once")?;
                    self.tell(Ev::FromGuest(id, m, Held(held)));
                }
            }
            Ok(())
        }).await;
        let why = match r {
            Ok(()) => String::new(),
            Err(e) => {
                if e.downcast_ref::<Bye>().is_none() {
                    let _ = wire.bye("").map(|e| ex.send(e));
                }
                clean_text(&format!("{e:#}"), 200)
            }
        };
        if self.links.lock().remove(&id).is_some() {
            self.tell(Ev::Gone { conn: id, why, over: false });
        }
    }

    /// Guest: be in the session by writing to the host.
    async fn write_to(self: &Arc<Self>, invite: &Invite, keys: &Keys, name: &str, was_up: &AtomicBool) -> Result<(String, bool)> {
        // (addresses on this computer or in the clear are nothing an invitation should name)
        let relays: Vec<String> = invite.relays.iter().filter(|r| cfg!(test) || r.starts_with("wss://")).take(MAX_POST_RELAYS).cloned().collect();
        let own = Keys::generate()?;
        let me = own.pubkey_hex();
        let (ex, inbox) = relay::Outbox::start(Arc::new(own.duplicate()), &relays, post::KIND);
        let mut wire = Wire::new(own, &invite.post)?;
        let proof = keys.sign(PROOF, proof_tags(&invite.secret, &invite.post, &me), String::new(), nostr::now())?;
        wire.push(&frame(&ToHost::Hello { version: VERSION, name: name.into(), proof })?)?;
        let (tx, mut rx) = chan::channel(64);
        let i = self.clone();
        std::thread::Builder::new().name("multiplayer post".into()).spawn(move || {
            while !tx.is_closed() && !i.stop.load(Ordering::Relaxed) {
                if let Ok(ev) = inbox.rx.recv_timeout(Duration::from_millis(300)) {
                    let _ = tx.try_send(ev);
                }
            }
        })?;
        // is there anyone?
        let t = std::time::Instant::now();
        while !wire.open() {
            if t.elapsed().as_secs() > 20 {
                bail!("the host can't be reached over Nostr either");
            }
            wire.due(std::time::Instant::now())?.into_iter().for_each(|e| ex.send(e));
            if let Ok(ev) = timeout(Duration::from_millis(200), rx.recv()).await {
                wire.take(&ev.context("stopped")?, MAX_DOWN)?;
            }
        }
        let (out, queue) = chan::channel::<Arc<[u8]>>(MAX_QUEUE);
        let (end, ended) = chan::unbounded_channel();
        self.links.lock().insert(0, Link { line: Line::Post(end), out, npub: String::new(), who: Some(0) });
        self.tell(Ev::Up);
        let room = Arc::new(tokio::sync::Semaphore::new(WAITING_DOWN));
        let r = self.correspond(&mut wire, &mut rx, &ex, queue, ended, MAX_DOWN, |b| {
            for (m, n) in b.map(|b| unpack::<ToGuest>(&b, 100_000)).transpose()?.unwrap_or_default() {
                let held = room.clone().try_acquire_many_owned(weight(n, WAITING_DOWN)).ok().context("too much at once")?;
                if matches!(m, ToGuest::Welcome { .. }) {
                    was_up.store(true, Ordering::Relaxed);
                }
                self.tell(Ev::FromHost(m, Held(held)));
            }
            Ok(())
        }).await;
        match r {
            Ok(()) => Ok((String::new(), true)),
            Err(e) => match e.downcast_ref::<Bye>() {
                // (without a reason it was the connection, not the host's wish)
                Some(b) => Ok((clean_text(&b.0, 200), !b.0.is_empty())),
                None => Err(e),
            },
        }
    }

    /// Send and hear until one of us ends it (Ok: it was me). `hear` is also called without
    /// anything now and then.
    #[allow(clippy::too_many_arguments)]
    async fn correspond(&self, wire: &mut Wire, rx: &mut chan::Receiver<Event>, ex: &relay::Outbox, mut queue: chan::Receiver<Arc<[u8]>>, mut ended: chan::UnboundedReceiver<String>, max: usize, mut hear: impl FnMut(Option<Vec<u8>>) -> Result<()>) -> Result<()> {
        let mut tick = tokio::time::interval(Duration::from_millis(400));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                why = ended.recv() => {
                    ex.send(wire.bye(&why.unwrap_or_default())?);
                    // (the threads at the relays need a moment)
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    return Ok(());
                }
                ev = rx.recv() => {
                    for b in wire.take(&ev.context("stopped")?, max)? {
                        hear(Some(b))?;
                    }
                    // (an answer may let more go out)
                    if !wire.idle() {
                        wire.due(std::time::Instant::now())?.into_iter().for_each(|e| ex.send(e));
                    }
                }
                _ = tick.tick() => {
                    hear(None)?;
                    if wire.lost(std::time::Instant::now()) {
                        bail!("the connection was lost");
                    }
                    // what gathered meanwhile goes together
                    let mut b: Vec<u8> = Vec::new();
                    while wire.idle() && b.len() < 1 << 20 {
                        let Ok(m) = queue.try_recv() else { break };
                        b.extend_from_slice(&m);
                    }
                    if !b.is_empty() {
                        wire.push(&b)?;
                    }
                    wire.due(std::time::Instant::now())?.into_iter().for_each(|e| ex.send(e));
                }
            }
        }
    }

    /// Answer a question of person `asker`.
    async fn answer(self: Arc<Self>, asker: u32, mut s: SendStream, mut r: RecvStream) {
        let go = async {
            let Some(q) = timeout(Duration::from_secs(20), message::<Ask>(&mut r, 1 << 16)).await?? else { return Ok(()) };
            match q {
                Ask::File { file, from } => {
                    let t = std::time::Instant::now();
                    loop {
                        let here = self.shelf.files.lock().get(&file).cloned();
                        if let Some(p) = here {
                            let size = crate::platform::stat(&p)?.len();
                            return self.give(&mut s, std::fs::File::open(&p)?, size, from, None).await;
                        }
                        // on its way: passed on as it comes
                        let part = self.shelf.parts.lock().get(&file).cloned();
                        if let Some(g) = part {
                            return self.give(&mut s, std::fs::File::open(&g.path)?, g.size, from, Some(&g)).await;
                        }
                        if t.elapsed() > PATIENCE || !blobs::is_name(&file) {
                            bail!("not here yet");
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
                Ask::Look { who, id, at } if self.mine(who) => {
                    let root = self.folder(id)?;
                    let v = tokio::task::spawn_blocking(move || folders::look(&root, &at)).await??;
                    s.write_all(&frame(&Answer::Entries(v))?).await?;
                    Ok(())
                }
                Ask::Fetch { who, id, at } if self.mine(who) => {
                    let (root, max) = (self.folder(id)?, self.shelf.max_file);
                    let (f, size) = tokio::task::spawn_blocking(move || folders::fetch(&root, &at, max)).await??;
                    self.give(&mut s, f, size, 0, None).await
                }
                // someone else's folder: the host passes it on
                Ask::Look { who, .. } | Ask::Fetch { who, .. } => {
                    if !self.host || who == asker {
                        bail!("no such folder");
                    }
                    let c = self.links.lock().values().find(|l| l.who == Some(who)).context("they are gone")?.line.iroh()?;
                    let (_s, mut from) = ask(&c, &q).await?;
                    let _ = s.set_priority(-1);
                    let mut left = self.shelf.max_file + (4 << 20);
                    let pass = async {
                        while let Some(b) = timeout(Duration::from_secs(60), from.read_chunk(CHUNK)).await?? {
                            left = left.checked_sub(b.len() as u64).context("too big")?;
                            timeout(Duration::from_secs(60), s.write_chunk(b)).await??;
                        }
                        anyhow::Ok(())
                    };
                    if pass.await.is_err() {
                        broken(&mut s);
                    }
                    Ok(())
                }
            }
        };
        let r: Result<()> = go.await;
        if let Err(e) = r {
            // (without saying more about this computer than that)
            let why = if e.downcast_ref::<std::io::Error>().is_some() { "it can't be read".into() } else { format!("{e}") };
            if let Ok(f) = frame(&Answer::No(why)) {
                let _ = s.write_all(&f).await;
            }
        }
        let _ = s.finish();
        let _ = timeout(Duration::from_secs(30), s.stopped()).await;
    }

    fn mine(&self, who: u32) -> bool {
        who as u64 == self.me.load(Ordering::Relaxed)
    }

    fn folder(&self, id: u64) -> Result<PathBuf> {
        self.shelf.folders.lock().get(&id).cloned().context("no such folder")
    }

    /// Send a file from byte `from` on. `growing`: it is still being received here.
    async fn give(&self, s: &mut SendStream, f: std::fs::File, size: u64, from: u64, growing: Option<&Growing>) -> Result<()> {
        if from > size {
            bail!("there isn't that much of it");
        }
        s.write_all(&frame(&Answer::File { size })?).await?;
        let _ = s.set_priority(-1);
        let go = async {
            let mut f = tokio::fs::File::from_std(f);
            f.seek(std::io::SeekFrom::Start(from)).await?;
            let mut b = vec![0u8; CHUNK * 4];
            let mut at = from;
            while at < size {
                let ready = match growing {
                    Some(g) => {
                        // (in this order: the last bytes come before the end)
                        let dead = g.dead.load(Ordering::Acquire);
                        let done = g.done.load(Ordering::Acquire);
                        if done <= at {
                            if dead {
                                bail!("it stopped coming");
                            }
                            tokio::time::sleep(Duration::from_millis(15)).await;
                            continue;
                        }
                        done
                    }
                    None => size,
                };
                let most = (ready - at).min(b.len() as u64) as usize;
                let n = f.read(&mut b[..most]).await?;
                if n == 0 {
                    bail!("it got shorter");
                }
                at += n as u64;
                timeout(Duration::from_secs(60), s.write_all(&b[..n])).await??;
            }
            anyhow::Ok(())
        };
        if go.await.is_err() {
            broken(s);
        }
        Ok(())
    }

    /// Ask for a file and take it in. `want`: its name in the session, when it is known (else
    /// `q` asks for it, and it gets a name with the ending of `called`).
    async fn take(&self, conn: &Connection, q: Option<Ask>, called: &str, want: Option<&str>) -> Result<Got> {
        let shelf = &self.shelf;
        // what came before a break is still here
        let (path, had) = match want {
            Some(w) if blobs::is_name(w) => {
                let p = shelf.dir.join(format!("{w}.part"));
                let n = std::fs::symlink_metadata(&p).ok().filter(|m| m.is_file()).map_or(0, |m| m.len());
                (p, n)
            }
            Some(_) => bail!("no such file"),
            None => (shelf.dir.join(format!("{}.part", blobs::hash_hex(nostr::random::<8>()?))), 0),
        };
        if want.is_some_and(|w| shelf.parts.lock().contains_key(w)) {
            bail!("it is on its way already");
        }
        let q = q.unwrap_or_else(|| Ask::File { file: called.into(), from: had });
        let (_s, mut r) = ask(conn, &q).await?;
        let size = match timeout(Duration::from_secs(30), message::<Answer>(&mut r, 1 << 16)).await?? {
            Some(Answer::File { size }) => size,
            Some(Answer::No(w)) => {
                // (more of it than there is: it can't be the start of this one)
                if had > 0 && w.contains("isn't that much") && std::fs::remove_file(&path).is_ok() {
                    shelf.room.fetch_add(had, Ordering::Relaxed);
                }
                bail!(clean_text(&w, 200))
            }
            _ => bail!("no answer"),
        };
        if size > shelf.max_file {
            bail!("it is larger than {} MB", shelf.max_file >> 20);
        }
        if want.is_some_and(|w| size > shelf.ask_above && !shelf.allowed.lock().contains(w)) {
            let _ = r.stop(0u32.into());
            return Ok(Got::Big(size));
        }
        // (what is here of it took its room when it came)
        let more = size.saturating_sub(had);
        if shelf.room.try_update(Ordering::Relaxed, Ordering::Relaxed, |x| x.checked_sub(more)).is_err() {
            bail!("the session's files take too much room");
        }
        let r = self.take_in(r, path.clone(), had, size, called, want).await;
        if r.is_err() {
            // what is kept for the next try stays counted: else files that never end fill the disk
            let kept = std::fs::symlink_metadata(&path).map_or(0, |m| m.len());
            shelf.room.fetch_add((had + more).saturating_sub(kept), Ordering::Relaxed);
        }
        Ok(Got::File(r?, size))
    }

    /// The bytes themselves, after the `had` that are here. Returns the file's name.
    async fn take_in(&self, mut r: RecvStream, path: PathBuf, had: u64, size: u64, called: &str, want: Option<&str>) -> Result<String> {
        let shelf = &self.shelf;
        let ext = Path::new(called).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let mut part = Part(path, false);
        let (mut h, mut head) = (Sha256::new(), Vec::new());
        let file = if had > 0 {
            let p = part.0.clone();
            let (f, a, b) = tokio::task::spawn_blocking(move || -> Result<_> {
                use std::io::Read;
                let mut f = std::fs::OpenOptions::new().read(true).append(true).open(&p)?;
                let (mut h, mut head, mut b, mut left) = (Sha256::new(), Vec::new(), vec![0u8; 1 << 18], had);
                while left > 0 {
                    let n = f.read(&mut b)?.min(left as usize);
                    if n == 0 {
                        bail!("it got shorter");
                    }
                    if head.len() < 512 {
                        head.extend_from_slice(&b[..n.min(512)]);
                    }
                    h.update(&b[..n]);
                    left -= n as u64;
                }
                if f.metadata()?.len() != had {
                    bail!("it changed");
                }
                Ok((f, h, head))
            }).await??;
            (h, head) = (a, b);
            f
        } else {
            let _ = std::fs::remove_file(&part.0);
            crate::platform::create_private(&part.0)?
        };
        let g = Arc::new(Growing { path: part.0.clone(), size, done: AtomicU64::new(had), dead: AtomicBool::new(false) });
        let arriving = want.map(|w| {
            shelf.parts.lock().insert(w.into(), g.clone());
            Arriving(shelf, w.into(), g.clone())
        });
        // (what is here is worth keeping when only the connection fails)
        part.1 = want.is_some();
        let mut f = tokio::fs::File::from_std(file);
        let (mut done, mut told) = (had, std::time::Instant::now());
        let come = async {
            while let Some(b) = timeout(Duration::from_secs(60), r.read_chunk(CHUNK * 4)).await?? {
                done += b.len() as u64;
                if done > size {
                    bail!("it is larger than it said");
                }
                if head.len() < 512 {
                    head.extend_from_slice(&b[..b.len().min(512)]);
                }
                h.update(&b);
                f.write_all(&b).await?;
                f.flush().await?;
                g.done.store(done, Ordering::Release);
                if told.elapsed().as_millis() > 100 {
                    told = std::time::Instant::now();
                    self.tell(Ev::Progress { file: want.unwrap_or(called).into(), done, size });
                }
            }
            anyhow::Ok(())
        };
        let r = come.await;
        if done > size {
            part.1 = false;
        }
        r?;
        if done != size {
            bail!("it was cut off");
        }
        part.1 = false;
        f.sync_all().await?;
        head.truncate(512);
        if !blobs::is_what_it_says(&ext, &head) {
            bail!("it isn't a .{ext} file");
        }
        let name = format!("{}.{ext}", blobs::hash_hex(h.finalize()));
        if !blobs::is_name(&name) || want.is_some_and(|w| w != name) {
            bail!("it isn't the file it should be");
        }
        drop(f);
        let to = shelf.dir.join(&name);
        std::fs::rename(&part.0, &to)?;
        // others can have it right away
        shelf.files.lock().insert(name.clone(), to);
        drop(arriving);
        Ok(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daw::file::shared::tests::scratch;
    use std::time::Instant;

    fn shelf(dir: &Path) -> Arc<Shelf> {
        std::fs::create_dir_all(dir).unwrap();
        // (not side by side: files of other sessions here are used, too)
        let dir = dir.join("s");
        std::fs::create_dir_all(&dir).unwrap();
        Arc::new(Shelf::new(dir, 1 << 20, 1 << 21, 100_000))
    }

    fn invite(host: &Net, door: &Mutex<Door>, k: &Keys, until: u64) -> Invite {
        let secret = blobs::hash_hex(nostr::random::<16>().unwrap());
        door.lock().invited.entry(k.pubkey_hex()).or_default().push(Invited { secret: secret.clone(), until });
        Invite { v: 1, secret, title: "t".into(), name: "h".into(), addr: host.addr(), until, post: String::new(), relays: Vec::new() }
    }

    #[track_caller]
    fn wait<T>(n: &Net, mut f: impl FnMut(Ev) -> Option<T>) -> T {
        let t = Instant::now();
        while t.elapsed().as_secs() < 20 {
            if let Some(x) = n.rx.recv_timeout(Duration::from_millis(100)).ok().and_then(&mut f) {
                return x;
            }
        }
        panic!("nothing came");
    }

    fn quiet(n: &Net) {
        let t = Instant::now();
        while t.elapsed().as_millis() < 700 {
            if let Ok(Ev::Knock { npub, .. }) = n.rx.recv_timeout(Duration::from_millis(100)) {
                panic!("{npub} is at the door");
            }
        }
    }

    #[test]
    fn only_the_invited_come_in() {
        let dir = scratch("net_door");
        let door = Arc::new(Mutex::new(Door::default()));
        let host = Net::host(door.clone(), shelf(&dir.join("h")), Relays::None, Arc::new(|| {}), None).unwrap();
        let (mika, eve) = (Arc::new(Keys::generate().unwrap()), Arc::new(Keys::generate().unwrap()));
        let inv = invite(&host, &door, &mika, nostr::now() + 100);
        // someone with a copy of the invitation, but another key
        let bad = Net::join(inv.clone(), eve.clone(), "Mika".into(), shelf(&dir.join("e")), Relays::None, Arc::new(|| {})).unwrap();
        quiet(&host);
        drop(bad);
        // one that is too old, one with a made-up secret
        let old = invite(&host, &door, &eve, 5);
        let bad = Net::join(old, eve.clone(), "Eve".into(), shelf(&dir.join("e")), Relays::None, Arc::new(|| {})).unwrap();
        let bad2 = Net::join(Invite { secret: "x".into(), ..inv.clone() }, mika.clone(), "Mika".into(), shelf(&dir.join("e")), Relays::None, Arc::new(|| {})).unwrap();
        quiet(&host);
        drop((bad, bad2));
        // a proof made for another connection
        let tags = proof_tags(&inv.secret, &inv.addr.id.to_string(), "someone else");
        assert!(host.inner.check(&inv.addr.id.to_string(), "me", &mika.sign(PROOF, tags, String::new(), 0).unwrap()).is_err());

        let g = Net::join(inv, mika.clone(), "Mika\u{202E}".into(), shelf(&dir.join("g")), Relays::None, Arc::new(|| {})).unwrap();
        let conn = wait(&host, |e| match e {
            Ev::Knock { conn, npub, name } => {
                assert_eq!((npub, name.as_str()), (mika.pubkey_hex(), "Mika"));
                Some(conn)
            }
            _ => None,
        });
        // nothing gets through before the host's yes
        g.send(&[0], &ToHost::Say("hello?".into()));
        std::thread::sleep(Duration::from_millis(300));
        assert!(!host.rx.try_iter().any(|e| matches!(e, Ev::FromGuest(..))));
        host.accept(conn, 1);
        wait(&host, |e| matches!(e, Ev::FromGuest(c, ToHost::Say(t), _) if c == conn && t == "hello?").then_some(()));
        assert_eq!(host.way(conn), Some(Way::Direct));
        host.send(&[conn], &ToGuest::Refused { n: 3, why: "x".into() });
        wait(&g, |e| matches!(e, Ev::FromHost(ToGuest::Refused { n: 3, .. }, _)).then_some(()));
        // put out: they are told, and don't come back
        host.ban(&mika.pubkey_hex());
        let why = wait(&g, |e| if let Ev::Gone { why, over, .. } = e { over.then_some(why) } else { None });
        assert!(why.contains("removed you"), "{why}");
        quiet(&host);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_go_around() {
        let dir = scratch("net_files");
        let door = Arc::new(Mutex::new(Door::default()));
        let hs = shelf(&dir.join("h"));
        let host = Net::host(door.clone(), hs.clone(), Relays::None, Arc::new(|| {}), None).unwrap();
        let mut guests = Vec::new();
        for who in 1..=2u32 {
            let k = Arc::new(Keys::generate().unwrap());
            let sh = shelf(&dir.join(format!("g{who}")));
            let g = Net::join(invite(&host, &door, &k, nostr::now() + 100), k, "g".into(), sh.clone(), Relays::None, Arc::new(|| {})).unwrap();
            let conn = wait(&host, |e| if let Ev::Knock { conn, .. } = e { Some(conn) } else { None });
            host.accept(conn, who);
            g.set_me(who);
            guests.push((g, sh, conn));
        }
        let (a, b) = (&guests[0], &guests[1]);
        let put = |sh: &Shelf, data: &[u8], lie: Option<String>| {
            let name = lie.unwrap_or_else(|| format!("{}.wav", blobs::hash_hex(Sha256::digest(data))));
            let p = dir.join(format!("src{}", data.len()));
            std::fs::write(&p, data).unwrap();
            sh.files.lock().insert(name.clone(), p);
            name
        };
        let wav = |n: usize| [&b"RIFF\0\0\0\0WAVEfmt "[..], &vec![5; n]].concat();
        let got = |n: &Net, want: &str| wait(n, |e| if let Ev::File { file, r } = e { (file == want).then_some(r) } else { None });
        // from a guest to the host, and on to the other
        let f = put(&a.1, &wav(50_000), None);
        b.0.get(&f, vec![0]);
        assert!(got(&b.0, &f).unwrap_err().contains("not here yet"));
        // one that an earlier session left here, unless it was changed since
        assert!(!b.1.from_before("../x.wav"));
        let old = format!("{}.wav", blobs::hash_hex(Sha256::digest(wav(77))));
        std::fs::create_dir_all(dir.join("g2/earlier")).unwrap();
        std::fs::write(dir.join("g2/earlier").join(&old), wav(78)).unwrap();
        assert!(!b.1.from_before(&old));
        std::fs::write(dir.join("g2/earlier").join(&old), wav(77)).unwrap();
        b.0.get(&old, vec![0]);
        got(&b.0, &old).unwrap();
        assert_eq!(std::fs::read(dir.join("g2/s").join(&old)).unwrap(), wav(77));
        host.get(&f, vec![b.2, a.2]);
        got(&host, &f).unwrap();
        assert_eq!(std::fs::read(dir.join("h/s").join(&f)).unwrap(), wav(50_000));
        b.0.get(&f, vec![0]);
        got(&b.0, &f).unwrap();
        // the rest of one that was cut off: what is here isn't sent again
        let f = put(&hs, &wav(90_000), None);
        std::fs::write(dir.join("g2/s").join(format!("{f}.part")), &wav(90_000)[..70_000]).unwrap();
        b.0.get(&f, vec![0]);
        got(&b.0, &f).unwrap();
        assert_eq!(std::fs::read(dir.join("g2/s").join(&f)).unwrap(), wav(90_000));
        // a wrong start is noticed, and the next try is a fresh one
        let f = put(&hs, &wav(90_001), None);
        std::fs::write(dir.join("g2/s").join(format!("{f}.part")), [9; 60_000]).unwrap();
        b.0.get(&f, vec![0]);
        assert!(got(&b.0, &f).is_err());
        b.0.get(&f, vec![0]);
        got(&b.0, &f).unwrap();
        // passed on while it is still coming, and broken off when it stops
        let data = wav(80_000);
        for whole in [true, false] {
            let f = format!("{}.wav", blobs::hash_hex(Sha256::digest(&data)));
            let _ = std::fs::remove_file(dir.join("g2/s").join(&f));
            let p = dir.join("growing");
            std::fs::write(&p, &data[..30_000]).unwrap();
            let g = Arc::new(Growing { path: p.clone(), size: data.len() as u64, done: AtomicU64::new(30_000), dead: AtomicBool::new(false) });
            hs.parts.lock().insert(f.clone(), g.clone());
            b.0.get(&f, vec![0]);
            std::thread::sleep(Duration::from_millis(300));
            if whole {
                std::fs::write(&p, &data).unwrap();
                g.done.store(data.len() as u64, Ordering::Release);
            }
            g.dead.store(true, Ordering::Release);
            hs.parts.lock().clear();
            assert_eq!(got(&b.0, &f).is_ok(), whole);
            assert_eq!(dir.join("g2/s").join(format!("{f}.part")).exists(), !whole);
        }
        b.1.clear_parts();
        // a large one asks first
        let big = put(&hs, &wav(200_000), None);
        b.0.get(&big, vec![0]);
        assert!(wait(&b.0, |e| if let Ev::Big { size, .. } = e { Some(size) } else { None }) > 200_000);
        b.1.allowed.lock().insert(big.clone());
        b.0.get(&big, vec![0]);
        got(&b.0, &big).unwrap();
        // too large, not what its name says, not a sound at all
        let huge = put(&hs, &wav(2 << 20), None);
        let lie = put(&hs, &wav(70), Some(format!("{}.wav", "a".repeat(64))));
        let elf = b"\x7fELF and so on";
        let exe = put(&hs, elf, None);
        for bad in [&huge, &lie, &exe] {
            b.0.get(bad, vec![0]);
            assert!(got(&b.0, bad).is_err());
        }
        b.0.get("../../etc/passwd", vec![0]);
        assert!(got(&b.0, "../../etc/passwd").is_err());
        let left: Vec<String> = std::fs::read_dir(dir.join("g2/s")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        assert_eq!(left.len(), 5, "nothing half done stays: {left:?}");

        // folders: the host's, and one guest's for the other
        let root = dir.join("shared/samples");
        std::fs::create_dir_all(root.join("drums")).unwrap();
        std::fs::write(root.join("drums/kick.wav"), wav(10)).unwrap();
        std::fs::write(dir.join("shared/secret.wav"), wav(11)).unwrap();
        let look = |n: &Net, who, id, at: &[&str]| {
            n.look(9, who, id, at.iter().map(|s| s.to_string()).collect());
            wait(n, |e| if let Ev::Entries { id: 9, r } = e { Some(r) } else { None })
        };
        assert!(look(&b.0, 0, 7, &[]).is_err());
        hs.folders.lock().insert(7, root.clone());
        assert_eq!(look(&b.0, 0, 7, &[]).unwrap()[0].name, "drums");
        a.1.folders.lock().insert(4, root.clone());
        assert_eq!(look(&b.0, 1, 4, &["drums"]).unwrap()[0].name, "kick.wav");
        assert_eq!(look(&host, 1, 4, &["drums"]).unwrap()[0].name, "kick.wav");
        assert!(look(&b.0, 1, 7, &[]).is_err() && look(&b.0, 1, 4, &[".."]).is_err() && look(&b.0, 2, 4, &[]).is_err());
        let fetch = |n: &Net, at: &[&str]| {
            n.fetch(3, 1, 4, at.iter().map(|s| s.to_string()).collect());
            wait(n, |e| if let Ev::Fetched { id: 3, r, .. } = e { Some(r) } else { None })
        };
        let (name, _) = fetch(&b.0, &["drums", "kick.wav"]).unwrap();
        assert_eq!(std::fs::read(dir.join("g2/s").join(name)).unwrap(), wav(10));
        assert!(fetch(&b.0, &["..", "secret.wav"]).is_err());
        a.1.folders.lock().clear();
        assert!(look(&b.0, 1, 4, &["drums"]).is_err(), "sharing has ended");
        // the session's room fills up
        b.1.room.store(100, Ordering::Relaxed);
        let f = put(&hs, &wav(300), None);
        b.0.get(&f, vec![0]);
        assert!(got(&b.0, &f).unwrap_err().contains("room"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// What is kept of files that were cut off takes up room, too.
    #[test]
    fn halves_count_as_well() {
        let dir = scratch("net_halves");
        let door = Arc::new(Mutex::new(Door::default()));
        let hs = shelf(&dir.join("h"));
        let host = Net::host(door.clone(), hs.clone(), Relays::None, Arc::new(|| {}), None).unwrap();
        let k = Arc::new(Keys::generate().unwrap());
        let sh = shelf(&dir.join("g"));
        let g = Net::join(invite(&host, &door, &k, nostr::now() + 100), k, "g".into(), sh.clone(), Relays::None, Arc::new(|| {})).unwrap();
        let conn = wait(&host, |e| if let Ev::Knock { conn, .. } = e { Some(conn) } else { None });
        host.accept(conn, 1);
        let room = 200_000;
        sh.room.store(room, Ordering::Relaxed);
        let get = |f: &str| {
            g.get(f, vec![0]);
            wait(&g, |e| if let Ev::File { file, r } = e { (file == f).then_some(r) } else { None })
        };
        // files that always stop before their end
        let src = dir.join("src");
        std::fs::write(&src, [&b"RIFF\0\0\0\0WAVEfmt "[..], &vec![5; 80_000]].concat()).unwrap();
        for i in 0..6 {
            let f = format!("{i:064x}.wav");
            for _ in 0..2 {
                let growing = Arc::new(Growing { path: src.clone(), size: 90_000, done: AtomicU64::new(80_000), dead: AtomicBool::new(false) });
                hs.parts.lock().insert(f.clone(), growing.clone());
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(250));
                    growing.dead.store(true, Ordering::Release);
                });
                assert!(get(&f).is_err());
            }
        }
        let on_disk = || std::fs::read_dir(dir.join("g/s")).unwrap().flatten().map(|e| e.metadata().unwrap().len()).sum::<u64>();
        assert!(on_disk() > 0 && on_disk() <= room, "{} bytes in a room of {room}", on_disk());
        assert_eq!(sh.room.load(Ordering::Relaxed), room - on_disk());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Someone who sends without end can't fill the memory of one who is busy.
    #[test]
    fn a_flood_waits_outside() {
        let dir = scratch("net_flood");
        let door = Arc::new(Mutex::new(Door::default()));
        let host = Net::host(door.clone(), shelf(&dir.join("h")), Relays::None, Arc::new(|| {}), None).unwrap();
        let k = Arc::new(Keys::generate().unwrap());
        let g = Net::join(invite(&host, &door, &k, nostr::now() + 100), k, "g".into(), shelf(&dir.join("g")), Relays::None, Arc::new(|| {})).unwrap();
        let conn = wait(&host, |e| if let Ev::Knock { conn, .. } = e { Some(conn) } else { None });
        host.accept(conn, 1);
        let big = "x".repeat(8 << 20);
        for _ in 0..30 {
            g.send(&[0], &ToHost::Say(big.clone()));
        }
        // (the host's window is held up)
        std::thread::sleep(Duration::from_secs(3));
        let held = host.rx.try_iter().filter(|e| matches!(e, Ev::FromGuest(..))).count();
        assert!(held > 0 && held * big.len() <= 100 << 20, "{held} messages of 8 MB");
        // nothing is lost once it has time again
        let mut n = held;
        wait(&host, |e| {
            n += usize::from(matches!(e, Ev::FromGuest(..)));
            (n == 30).then_some(())
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A lost connection comes back by itself.
    #[test]
    fn back_after_a_dropout() {
        let dir = scratch("net_back");
        let door = Arc::new(Mutex::new(Door::default()));
        let host = Net::host(door.clone(), shelf(&dir.join("h")), Relays::None, Arc::new(|| {}), None).unwrap();
        let k = Arc::new(Keys::generate().unwrap());
        let g = Net::join(invite(&host, &door, &k, nostr::now() + 100), k, "g".into(), shelf(&dir.join("g")), Relays::None, Arc::new(|| {})).unwrap();
        let knock = || wait(&host, |e| if let Ev::Knock { conn, .. } = e { Some(conn) } else { None });
        let one = knock();
        host.accept(one, 1);
        host.inner.links.lock().get(&one).unwrap().line.close(0, "oops");
        assert!(!wait(&g, |e| if let Ev::Gone { over, .. } = e { Some(over) } else { None }));
        let two = knock();
        assert!(two != one);
        host.accept(two, 2);
        g.send(&[0], &ToHost::Again);
        wait(&host, |e| matches!(e, Ev::FromGuest(c, ToHost::Again, _) if c == two).then_some(()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// No connection can be made: edits and chat go over a relay, files say why they don't.
    #[test]
    fn by_post() {
        let dir = scratch("net_post");
        let url = relay::tests::local_relay();
        let door = Arc::new(Mutex::new(Door::default()));
        let pk = Keys::generate().unwrap();
        let post = pk.pubkey_hex();
        let host = Net::host(door.clone(), shelf(&dir.join("h")), Relays::None, Arc::new(|| {}), Some(Post { keys: pk, relays: vec![url.clone()] })).unwrap();
        let (mika, eve) = (Arc::new(Keys::generate().unwrap()), Arc::new(Keys::generate().unwrap()));
        let nowhere: EndpointAddr = SecretKey::from_bytes(&[9; 32]).public().into();
        let inv = Invite { addr: nowhere, post, relays: vec![url], ..invite(&host, &door, &mika, nostr::now() + 100) };
        let bad = Net::join(inv.clone(), eve, "Mika".into(), shelf(&dir.join("e")), Relays::None, Arc::new(|| {})).unwrap();
        quiet(&host);
        drop(bad);
        let g = Net::join(inv, mika.clone(), "Mika".into(), shelf(&dir.join("g")), Relays::None, Arc::new(|| {})).unwrap();
        let conn = wait(&host, |e| if let Ev::Knock { conn, npub, .. } = e { (npub == mika.pubkey_hex()).then_some(conn) } else { None });
        wait(&g, |e| matches!(e, Ev::Up).then_some(()));
        g.send(&[0], &ToHost::Say("hello?".into()));
        std::thread::sleep(Duration::from_millis(1200));
        assert!(!host.rx.try_iter().any(|e| matches!(e, Ev::FromGuest(..))), "not before the yes");
        host.accept(conn, 1);
        wait(&host, |e| matches!(e, Ev::FromGuest(c, ToHost::Say(t), _) if c == conn && t == "hello?").then_some(()));
        assert_eq!((host.way(conn), g.way(0)), (Some(Way::Nostr), Some(Way::Nostr)));
        // something long, in pieces
        let long = blobs::hash_hex((0..50_000u32).flat_map(|i| Sha256::digest(i.to_le_bytes())[..4].to_vec()).collect::<Vec<u8>>());
        host.send(&[conn], &ToGuest::No(long.clone()));
        wait(&g, |e| matches!(e, Ev::FromHost(ToGuest::No(t), _) if t == long).then_some(()));
        g.get(&format!("{}.wav", "a".repeat(64)), vec![0]);
        assert!(wait(&g, |e| if let Ev::File { r, .. } = e { r.err() } else { None }).contains("Nostr"));
        host.ban(&mika.pubkey_hex());
        let why = wait(&g, |e| if let Ev::Gone { why, over: true, .. } = e { Some(why) } else { None });
        assert!(why.contains("removed you"), "{why}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
