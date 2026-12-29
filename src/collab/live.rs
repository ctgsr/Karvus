//! A session that is running, on `DawState::collab`: it looks at the project after each
//! gesture, sends what changed, and puts in what the others did in between gestures.

use super::net::{Door, Ev, Invite, Invited, Net, Relays, Shelf, INVITE, Post, Way};
use super::proto::*;
use super::session::{Host, Sync, To};
use super::tree::Node;
use super::{blobs, folders, ids};
use crate::daw::file::shared::{self, Memory};
use crate::audio::AudioBuf;
use crate::daw::DawState;
use crate::nostr::{self, crypt, relay, Keys};
use anyhow::{bail, Context, Result};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

const DAY: u64 = 24 * 3600;

/// Someone who was invited and wants to come in.
pub struct Knock {
    conn: u64,
    /// Public key (hex).
    pub npub: String,
    pub name: String,
}

pub struct Guestlist {
    pub npub: String,
    pub role: Role,
    /// None: on its way. How many relays took it, or what went wrong.
    pub sent: Option<Result<usize, String>>,
    /// The invitation as text, encrypted for them.
    pub code: String,
}

/// A file that isn't here yet.
#[derive(Clone, Debug, PartialEq)]
pub enum Coming {
    Asked,
    Part { done: u64, size: u64 },
    /// Large: waits for a yes.
    Big(u64),
    /// Asked for again then.
    Later(Instant, String),
}

/// A folder of someone's, as it is unfolded here.
#[derive(Default)]
pub struct Listing {
    pub entries: Option<Result<Vec<Entry>, String>>,
}

/// Where something is in someone's folder.
pub type Spot = (u32, u64, Vec<String>);

pub struct Config {
    pub name: String,
    pub relays: Relays,
    /// Nostr relays for invitations.
    pub nostr: Vec<String>,
    pub max_file: u64,
    pub room: u64,
    pub ask_above: u64,
    pub wake: super::net::Wake,
}

impl Config {
    pub fn of(s: &crate::settings::Settings, account: &str, wake: super::net::Wake) -> Config {
        let m = &s.multiplayer;
        Config {
            name: if m.name.trim().is_empty() { account.into() } else { m.name.clone() },
            relays: if m.relay.trim().is_empty() { Relays::Usual } else { Relays::Own(m.relay.trim().into()) },
            nostr: s.nostr.relays.clone(),
            max_file: (m.max_file_mb as u64) << 20,
            room: (m.room_gb as u64) << 30,
            ask_above: (m.ask_mb as u64) << 20,
            wake,
        }
    }
}

impl Config {
    /// Where messages go when there is no connection.
    fn post_relays(&self) -> Vec<String> {
        self.nostr.iter().take(super::net::MAX_POST_RELAYS).cloned().collect()
    }
}

pub struct Live {
    pub title: String,
    keys: Arc<Keys>,
    cfg: Config,
    net: Net,
    pub store: blobs::Store,
    pub shelf: Arc<Shelf>,
    pub dir: PathBuf,
    mem: Memory,
    /// None: waiting to be let in.
    pub sync: Option<Sync>,
    /// This is the host's side.
    pub host: Option<Host>,
    door: Arc<Mutex<Door>>,
    /// Guests' connections (host).
    conns: HashMap<u64, u32>,
    pub knocks: Vec<Knock>,
    pub guestlist: Vec<Guestlist>,
    /// Invitations that wait until this computer knows how it can be reached.
    to_send: Vec<usize>,
    /// My key for messages over Nostr (host).
    post: String,
    addr: Option<iroh::EndpointAddr>,
    sent: (Sender<(usize, Result<usize, String>)>, Receiver<(usize, Result<usize, String>)>),

    pub people: Vec<Person>,
    pub here: HashMap<u32, Here>,
    pub chat: Vec<Line>,
    /// Messages since the chat was last in view.
    pub unread: usize,
    pub bin: Vec<BinFile>,
    pub folders: Vec<Folder>,
    /// How tracks sound, for those without their plugins.
    pub rendered: Vec<Rendered>,
    /// The ones in use here (track, file).
    heard: HashMap<u64, String>,
    /// Tracks with plugins that aren't here.
    lacking: HashSet<u64>,
    /// A track being rendered for the others, then on its way into the store.
    rendering: Option<(u64, Receiver<AudioBuf>)>,
    sounds_out: Vec<(u64, Arc<AudioBuf>)>,
    /// Mine: number, name shown, place here.
    pub mine: Vec<(u64, String, PathBuf)>,
    pub listings: HashMap<Spot, Listing>,
    /// Files got out of folders.
    pub fetched: HashMap<Spot, Result<String, String>>,
    asks: HashMap<u64, Spot>,
    /// Files being looked at to go into the bin.
    sharing: Vec<PathBuf>,
    pub coming: HashMap<String, Coming>,
    needed: (Option<Arc<Node>>, HashSet<String>),
    pub state: String,
    /// The user has had enough: the next turn ends it.
    pub over: bool,
    /// The connection works.
    pub up: bool,

    n: u64,
    started: Instant,
    looked: Instant,
    cost: Duration,
    commit_due: bool,
    /// The project was changed to the song, but couldn't be looked at since.
    settle: bool,
    last_here: Here,
    here_at: Instant,
    compared: Instant,
    fetch_at: Instant,
    trouble: u32,
}

/// What became of a session after a turn.
enum After {
    Going,
    Over(String),
}

pub fn sessions_dir() -> PathBuf {
    crate::daw::file::data_dir().join("multiplayer")
}

impl Live {
    fn new(title: String, keys: Arc<Keys>, cfg: Config, start: impl FnOnce(Arc<Mutex<Door>>, Arc<Shelf>, &Config) -> Result<Net>, dir: PathBuf) -> Result<Live> {
        let mut store = blobs::Store::new(dir)?;
        store.max_file = cfg.max_file;
        let dir = store.dir.clone();
        let shelf = Arc::new(Shelf::new(dir.clone(), cfg.max_file, cfg.room, cfg.ask_above));
        let door = Arc::new(Mutex::new(Door::default()));
        let net = start(door.clone(), shelf.clone(), &cfg)?;
        let now = Instant::now();
        Ok(Live {
            title,
            keys,
            cfg,
            net,
            store,
            shelf,
            dir,
            mem: Memory::default(),
            sync: None,
            host: None,
            door,
            conns: HashMap::new(),
            knocks: Vec::new(),
            guestlist: Vec::new(),
            to_send: Vec::new(),
            post: String::new(),
            addr: None,
            sent: channel(),
            people: Vec::new(),
            here: HashMap::new(),
            chat: Vec::new(),
            unread: 0,
            bin: Vec::new(),
            folders: Vec::new(),
            rendered: Vec::new(),
            heard: HashMap::new(),
            lacking: HashSet::new(),
            rendering: None,
            sounds_out: Vec::new(),
            mine: Vec::new(),
            listings: HashMap::new(),
            fetched: HashMap::new(),
            asks: HashMap::new(),
            sharing: Vec::new(),
            coming: HashMap::new(),
            needed: (None, HashSet::new()),
            state: String::new(),
            up: false,
            over: false,
            n: 0,
            started: now,
            looked: now,
            cost: Duration::ZERO,
            commit_due: false,
            settle: false,
            last_here: Here::default(),
            here_at: now,
            compared: now,
            fetch_at: now,
            trouble: 0,
        })
    }

    /// Open the project here to others (it is looked at first: `host` is set once that's done).
    pub fn host(d: &DawState, keys: Arc<Keys>, cfg: Config, dir: PathBuf) -> Result<Live> {
        let post = Keys::generate()?;
        let title = if d.project.path.is_some() { d.project.name.clone() } else { "Untitled song".into() };
        let mut l = Self::new(title, keys, cfg, |door, shelf, c| Net::host(door, shelf, c.relays.clone(), c.wake.clone(), Some(Post { keys: post.duplicate(), relays: c.post_relays() })), dir)?;
        l.post = post.pubkey_hex();
        l.state = "Looking at the song's files…".into();
        l.up = true;
        Ok(l)
    }

    /// Knock at someone's door. The project becomes theirs once they say yes.
    pub fn join(invite: Invite, keys: Arc<Keys>, cfg: Config, dir: PathBuf) -> Result<Live> {
        let title = clean_name(&invite.title);
        let k = keys.clone();
        let mut l = Self::new(title, keys, cfg, |_, shelf, c| Net::join(invite, k, c.name.clone(), shelf, c.relays.clone(), c.wake.clone()), dir)?;
        l.state = "Connecting…".into();
        Ok(l)
    }

    pub fn me(&self) -> u32 {
        self.sync.as_ref().map_or(0, |s| s.me)
    }
    pub fn is_host(&self) -> bool {
        self.host.is_some()
    }
    pub fn viewer(&self) -> bool {
        self.sync.as_ref().is_some_and(|s| s.role == Role::Viewer)
    }
    pub fn person(&self, id: u32) -> Option<&Person> {
        self.people.iter().find(|p| p.id == id)
    }
    /// How is someone reached? (A guest only has one to the host.)
    pub fn way(&self, id: u32) -> Option<Way> {
        match self.is_host() {
            true => self.net.way(*self.conns.iter().find(|(_, w)| **w == id)?.0),
            false if id == 0 => self.net.way(0),
            false => None,
        }
    }
    /// Sounds that aren't here yet.
    pub fn waiting(&self, d: &DawState) -> usize {
        shared::waiting(&d.project, &self.store)
    }

    // ---- what the user does ----

    /// Ask someone in (host). `to`: `npub1…`.
    pub fn invite(&mut self, to: &str, role: Role) -> Result<()> {
        let npub = nostr::npub_to_hex(to.trim().trim_start_matches("nostr:"))?;
        if npub == self.keys.pubkey_hex() {
            bail!("That's you");
        }
        if self.guestlist.len() >= 100 {
            bail!("Too many invitations");
        }
        self.guestlist.retain(|g| g.npub != npub);
        // (the numbers in `to_send` are places in the list: all of them go out again)
        self.guestlist.push(Guestlist { npub, role, sent: None, code: String::new() });
        self.to_send = self.guestlist.iter().enumerate().filter(|(_, g)| g.sent.is_none()).map(|(i, _)| i).collect();
        Ok(())
    }

    fn send_invites(&mut self) {
        while let Ok((i, r)) = self.sent.1.try_recv() {
            if let Some(g) = self.guestlist.get_mut(i) {
                g.sent = Some(r);
            }
        }
        // the address of a relay comes a moment after the start
        let Some(addr) = self.addr.clone() else { return };
        let ready = addr.addrs.iter().any(|a| a.is_relay()) || self.started.elapsed().as_secs() > 8;
        if self.to_send.is_empty() || !ready || self.host.is_none() {
            return;
        }
        for i in std::mem::take(&mut self.to_send) {
            let Some(g) = self.guestlist.get_mut(i) else { continue };
            let Ok(secret) = nostr::random::<16>().map(blobs::hash_hex) else { continue };
            let until = nostr::now() + DAY;
            let inv = Invite { v: VERSION, secret: secret.clone(), title: self.title.clone(), name: self.cfg.name.clone(), addr: addr.clone(), until, post: self.post.clone(), relays: self.cfg.post_relays() };
            let ev = serde_json::to_string(&inv).map_err(Into::into).and_then(|t| crypt::wrap(&self.keys, &g.npub, INVITE, t, until));
            let ev = match ev {
                Ok(e) => e,
                Err(e) => {
                    g.sent = Some(Err(format!("{e:#}")));
                    continue;
                }
            };
            self.door.lock().invited.entry(g.npub.clone()).or_default().push(Invited { secret, until });
            g.code = code_of(&ev);
            let (tx, keys, relays, wake) = (self.sent.0.clone(), self.keys.clone(), self.cfg.nostr.clone(), self.cfg.wake.clone());
            std::thread::spawn(move || {
                let jobs: Vec<_> = relays.into_iter().take(10).map(|r| {
                    let (ev, keys) = (ev.clone(), keys.clone());
                    std::thread::spawn(move || relay::publish(&r, &ev, Some(&keys)))
                }).collect();
                let (mut n, mut why) = (0, "no relays are set".to_string());
                for j in jobs {
                    match j.join() {
                        Ok(Ok(())) => n += 1,
                        Ok(Err(e)) => why = format!("{e:#}"),
                        Err(_) => {}
                    }
                }
                let _ = tx.send((i, if n > 0 { Ok(n) } else { Err(why) }));
                wake();
            });
        }
    }

    /// Let the person at the door in, or not.
    pub fn answer(&mut self, npub: &str, yes: bool) -> Result<()> {
        let Some(i) = self.knocks.iter().position(|k| k.npub == npub) else { return Ok(()) };
        let k = self.knocks.remove(i);
        if !yes {
            self.net.close(k.conn, "The host didn't let you in");
            return Ok(());
        }
        let role = self.guestlist.iter().find(|g| g.npub == k.npub).map(|g| g.role).unwrap_or_default();
        self.welcome(k, role)
    }

    fn welcome(&mut self, k: Knock, role: Role) -> Result<()> {
        let Some(h) = &mut self.host else { return Ok(()) };
        // (back from a dropout, or from another computer)
        let before: Vec<u32> = h.guests.values().filter(|g| g.person.npub == k.npub).map(|g| g.person.id).collect();
        for b in before {
            h.leave(b);
            self.conns.retain(|_, w| *w != b);
        }
        match h.join(&k.name, &k.npub, role) {
            Ok(who) => {
                self.conns.insert(k.conn, who);
                self.net.accept(k.conn, who);
                Ok(())
            }
            Err(e) => {
                self.net.close(k.conn, &format!("{e:#}"));
                Err(e)
            }
        }
    }

    /// Put someone out (host): they can't come back without a new invitation.
    pub fn remove(&mut self, who: u32) {
        let Some(h) = &mut self.host else { return };
        let Some(npub) = h.guests.get(&who).map(|g| g.person.npub.clone()) else { return };
        h.leave(who);
        self.conns.retain(|_, w| *w != who);
        self.guestlist.retain(|g| g.npub != npub);
        self.to_send = self.guestlist.iter().enumerate().filter(|(_, g)| g.sent.is_none()).map(|(i, _)| i).collect();
        self.net.ban(&npub);
    }

    pub fn set_role(&mut self, who: u32, role: Role) {
        let Some(h) = &mut self.host else { return };
        h.set_role(who, role);
        if let Some(g) = h.guests.get(&who).and_then(|g| self.guestlist.iter_mut().find(|x| x.npub == g.person.npub)) {
            g.role = role;
        }
    }

    pub fn say(&mut self, text: &str) {
        self.tell(ToHost::Say(clean_text(text, MAX_CHAT)));
    }

    /// Give everyone a copy of a file (it goes into the bin once it was looked at).
    pub fn share_file(&mut self, p: &Path) -> Result<()> {
        if self.viewer() {
            bail!("You are here as a viewer");
        }
        if !blobs::is_shareable(p) {
            bail!("{} isn't a sound, video or picture", p.file_name().unwrap_or_default().to_string_lossy());
        }
        self.sharing.push(p.to_path_buf());
        Ok(())
    }

    pub fn busy_sharing(&self) -> bool {
        !self.sharing.is_empty()
    }

    /// Take a file out of the bin: mine, or as the host.
    pub fn unshare_file(&mut self, file: &str) {
        self.tell(ToHost::Unbin(file.into()));
    }

    /// Let the others look into a folder, read-only, until the session ends.
    pub fn share_folder(&mut self, p: &Path) -> Result<()> {
        if self.viewer() {
            bail!("You are here as a viewer");
        }
        let p = folders::may_share(p)?;
        if self.mine.iter().any(|m| m.2 == p) {
            return Ok(());
        }
        if self.mine.len() >= 20 {
            bail!("That's enough folders");
        }
        self.n += 1;
        let name = clean_name(&p.file_name().unwrap_or_default().to_string_lossy());
        self.shelf.folders.lock().insert(self.n, p.clone());
        self.mine.push((self.n, name, p));
        self.tell_folders();
        Ok(())
    }

    pub fn unshare_folder(&mut self, id: u64) {
        self.shelf.folders.lock().remove(&id);
        self.mine.retain(|m| m.0 != id);
        self.tell_folders();
    }

    fn tell_folders(&mut self) {
        let me = self.me();
        self.tell(ToHost::Folders(self.mine.iter().map(|(id, name, _)| Folder { who: me, id: *id, name: name.clone() }).collect()));
    }

    pub fn look(&mut self, at: Spot) {
        self.n += 1;
        self.asks.insert(self.n, at.clone());
        self.net.look(self.n, at.0, at.1, at.2.clone());
        self.listings.insert(at, Listing::default());
    }

    pub fn fetch(&mut self, at: Spot) {
        self.n += 1;
        self.asks.insert(self.n, at.clone());
        self.net.fetch(self.n, at.0, at.1, at.2);
    }

    pub fn fetching(&self, at: &Spot) -> bool {
        self.asks.values().any(|a| a == at)
    }

    /// Say yes to a large file.
    pub fn allow(&mut self, file: &str) {
        self.shelf.allowed.lock().insert(file.into());
        self.coming.remove(file);
    }

    /// A file of the session under a name one can read, to be put on a track.
    pub fn named(&self, file: &str, label: &str) -> Option<PathBuf> {
        let from = self.store.file(file)?;
        let ext = file.rsplit('.').next()?;
        let stem = Path::new(label).file_stem()?.to_string_lossy().into_owned();
        // (the end keeps two different files apart, and names Windows reserves harmless)
        let to = self.dir.join("named").join(format!("{} {}.{ext}", blobs::plain(&stem), &file[..6]));
        if crate::platform::stat(&to).is_err() {
            std::fs::create_dir_all(to.parent()?).ok()?;
            if from.parent() != Some(&self.dir) || std::fs::hard_link(&from, &to).is_err() {
                std::fs::copy(&from, &to).ok()?;
            }
        }
        Some(to)
    }

    // ---- to and from the others ----

    /// Something for the host, who may be right here.
    fn tell(&mut self, m: ToHost) {
        let now = nostr::now();
        let Some(h) = &mut self.host else {
            self.net.send(&[0], &m);
            return;
        };
        match m {
            ToHost::Edit { n, ops } => {
                if let Err(e) = h.edit(0, n, ops) {
                    h.out.push((To::One(0), ToGuest::Refused { n, why: format!("{e:#}") }));
                }
            }
            ToHost::Say(t) => {
                h.say(0, &t, now);
            }
            ToHost::Here(here) => h.out.push((To::But(0), ToGuest::Here { who: 0, here })),
            ToHost::Bin(f) => {
                h.add_file(0, f);
            }
            ToHost::Unbin(f) => h.remove_file(0, &f),
            ToHost::Rendered(r) => h.add_rendered(0, r),
            ToHost::Folders(l) => h.set_folders(0, l),
            ToHost::Again | ToHost::Hello { .. } => {}
        }
    }

    /// Send what the host's side has to say (to myself, too).
    fn deliver(&mut self, d: &mut DawState) -> Result<()> {
        for _ in 0..100 {
            let out = match &mut self.host {
                Some(h) if !h.out.is_empty() => std::mem::take(&mut h.out),
                _ => return Ok(()),
            };
            for (to, m) in out {
                let conns: Vec<u64> = self.conns.iter().filter(|(_, w)| match to {
                    To::All => true,
                    To::But(x) => **w != x,
                    To::One(x) => **w == x,
                }).map(|(c, _)| *c).collect();
                if !conns.is_empty() {
                    self.net.send(&conns, &m);
                }
                if match to { To::All => true, To::But(x) => x != 0, To::One(x) => x == 0 } {
                    self.hear(d, m)?;
                }
            }
        }
        Ok(())
    }

    /// What the host says. Err: the session is over.
    fn hear(&mut self, d: &mut DawState, m: ToGuest) -> Result<()> {
        match m {
            ToGuest::Wait => {}
            ToGuest::No(why) => bail!("{}", clean_text(&why, 200)),
            ToGuest::Welcome { you, range, title, seq, song, chat, max_file: _ } => {
                shared::check(&song, None).context("The host's song can't be opened here")?;
                self.net.set_me(you);
                self.title = clean_name(&title);
                self.chat = chat.into_iter().take(KEEP_CHAT).map(clean_line).collect();
                self.state.clear();
                self.trouble = 0;
                enter_range(d, range);
                match &mut self.sync {
                    // back again: what I did meanwhile goes out now
                    Some(s) => {
                        s.me = you;
                        s.restart(seq, song);
                        for m in s.unsent() {
                            self.net.send(&[0], &m);
                        }
                    }
                    None => {
                        shared::adopt(d, &mut self.store, &mut self.mem, &song, None)?;
                        d.project.name.clone_from(&self.title);
                        d.clear_history();
                        d.selected_track = d.project.tracks.first().map(|t| t.id);
                        self.sync = Some(Sync::new(you, Role::Editor, seq, song, None));
                        self.settle = true;
                        d.status = Some(format!("You're in “{}”", self.title));
                    }
                }
                if !self.mine.is_empty() {
                    self.tell_folders();
                }
            }
            ToGuest::Edits { seq, by, n, ops } => {
                let Some(s) = &mut self.sync else { return Ok(()) };
                if s.edits(seq, by, n, &ops).is_err() {
                    self.tell(ToHost::Again);
                }
            }
            ToGuest::Refused { n, why } => {
                if let Some(s) = &mut self.sync {
                    s.refused(n);
                }
                d.status = Some(format!("The session didn't take that change: {}", clean_text(&why, 200)));
            }
            ToGuest::Song { seq, song } => {
                shared::check(&song, None).context("The host's song can't be opened here")?;
                if let Some(s) = &mut self.sync {
                    s.restart(seq, song);
                }
            }
            ToGuest::Hash { seq, hash } => {
                if self.sync.as_ref().is_some_and(|s| s.matches(seq, &hash) == Some(false)) {
                    // mine is another song: keep it, and take the host's
                    self.trouble += 1;
                    if self.trouble > 5 {
                        bail!("The songs kept drifting apart");
                    }
                    self.backup(d);
                    self.tell(ToHost::Again);
                }
            }
            ToGuest::People(l) => {
                let l: Vec<Person> = l.into_iter().take(MAX_PEOPLE).map(|p| Person { name: clean_name(&p.name), ..p }).collect();
                let me = self.me();
                if !self.people.is_empty() {
                    for p in l.iter().filter(|p| p.id != me && !self.people.iter().any(|q| q.npub == p.npub)) {
                        d.status = Some(format!("{} joined", p.name));
                    }
                    for p in self.people.iter().filter(|p| !l.iter().any(|q| q.npub == p.npub)) {
                        d.status = Some(format!("{} left", p.name));
                    }
                }
                if let (Some(s), Some(p)) = (&mut self.sync, l.iter().find(|p| p.id == me)) {
                    if s.role != p.role {
                        d.status = Some(if p.role == Role::Viewer { "You can watch, but not change the song now".into() } else { "You can change the song now".into() });
                        s.role = p.role;
                    }
                }
                self.here.retain(|w, _| l.iter().any(|p| p.id == *w));
                self.listings.retain(|s, _| l.iter().any(|p| p.id == s.0));
                self.people = l;
            }
            ToGuest::Here { who, here } => {
                if self.people.iter().any(|p| p.id == who) {
                    self.here.insert(who, here.clean());
                }
            }
            ToGuest::Chat(l) => {
                if l.who != self.me() {
                    self.unread += 1;
                }
                self.chat.push(clean_line(l));
                if self.chat.len() > KEEP_CHAT {
                    self.chat.remove(0);
                }
            }
            ToGuest::Bin(l) => self.bin = l.into_iter().filter(|b| blobs::is_name(&b.file)).take(MAX_BIN).map(|b| BinFile { name: clean_text(&b.name, 80), ..b }).collect(),
            ToGuest::Rendered(l) => self.rendered = l.into_iter().filter(|r| blobs::is_name(&r.file)).take(200).collect(),
            ToGuest::Folders(l) => {
                self.folders = l.into_iter().take(200).map(|f| Folder { name: clean_name(&f.name), ..f }).collect();
                self.listings.retain(|s, _| self.folders.iter().any(|f| f.who == s.0 && f.id == s.1));
            }
        }
        Ok(())
    }

    fn backup(&self, d: &mut DawState) {
        let p = self.dir.join(format!("before resync {}.karvus", self.trouble));
        d.status = Some(match crate::daw::file::save(d, &p) {
            Ok(()) => "Your song differed from the host's: theirs is used now, yours is kept in the session's folder".into(),
            Err(e) => format!("Your song differed from the host's, and couldn't be kept: {e:#}"),
        });
    }

    fn event(&mut self, d: &mut DawState, e: Ev) -> Result<()> {
        match e {
            Ev::Addr(a) => self.addr = Some(a),
            Ev::Knock { conn, npub, name } => {
                let k = Knock { conn, npub, name };
                if self.door.lock().known.contains(&k.npub) {
                    let role = self.guestlist.iter().find(|g| g.npub == k.npub).map(|g| g.role).unwrap_or(Role::Viewer);
                    let _ = self.welcome(k, role);
                } else {
                    d.status = Some(format!("{} wants to join the session", k.name));
                    self.knocks.push(k);
                }
            }
            Ev::FromGuest(conn, m) => {
                let (Some(h), Some(who)) = (&mut self.host, self.conns.get(&conn).copied()) else { return Ok(()) };
                if let Err(e) = h.hear(who, m, nostr::now()) {
                    self.net.close(conn, &format!("{e:#}"));
                    self.conns.remove(&conn);
                    h.leave(who);
                }
            }
            Ev::FromHost(m) => self.hear(d, m)?,
            Ev::Up => {
                self.up = true;
                self.state = if self.sync.is_some() { String::new() } else { "Waiting for the host to let you in…".into() };
            }
            Ev::Gone { conn, why, over } => {
                if self.host.is_some() {
                    self.knocks.retain(|k| k.conn != conn);
                    if let (Some(w), Some(h)) = (self.conns.remove(&conn), &mut self.host) {
                        h.leave(w);
                    }
                } else {
                    self.up = false;
                    let why = if why.is_empty() { "the host is gone".to_string() } else { why };
                    if over {
                        bail!("{why}");
                    }
                    self.state = format!("Trying to reach the host again ({why})");
                }
            }
            Ev::Progress { file, done, size } => {
                if let Some(c) = self.coming.get_mut(&file) {
                    *c = Coming::Part { done, size };
                }
            }
            Ev::Big { file, size } => {
                self.coming.insert(file, Coming::Big(size));
            }
            Ev::File { file, r } => match r {
                Ok(()) => {
                    self.coming.remove(&file);
                    self.arrived(d, &file);
                }
                Err(why) => {
                    self.coming.insert(file, Coming::Later(Instant::now() + Duration::from_secs(2), why));
                }
            },
            Ev::Entries { id, r } => {
                if let Some(l) = self.asks.remove(&id).and_then(|a| self.listings.get_mut(&a)) {
                    l.entries = Some(r);
                }
            }
            Ev::Fetched { id, r } => {
                let r = r.map(|(file, _)| {
                    self.arrived(d, &file);
                    file
                });
                if let Some(a) = self.asks.remove(&id) {
                    self.fetched.insert(a, r);
                }
            }
        }
        Ok(())
    }

    fn arrived(&mut self, d: &mut DawState, file: &str) {
        self.store.arrived(file);
        // (what looked for it before found nothing)
        d.video_cache.forget(&self.dir.join(file));
        d.invalidate_video();
    }

    /// Ask for the files that are missing, a few at a time.
    fn get_files(&mut self) {
        let Some(s) = &self.sync else { return };
        if self.fetch_at.elapsed().as_millis() < 200 {
            return;
        }
        self.fetch_at = Instant::now();
        let shown = s.shown();
        if !self.needed.0.as_ref().is_some_and(|n| Arc::ptr_eq(n, shown)) {
            self.needed = (Some(shown.clone()), shared::files(shown));
        }
        let renders = self.rendered.iter().filter(|r| self.lacking.contains(&r.track)).map(|r| &r.file);
        let missing: Vec<String> = self.needed.1.iter().chain(self.bin.iter().map(|b| &b.file)).chain(renders).filter(|f| self.store.file(f).is_none()).cloned().collect();
        self.coming.retain(|f, _| missing.contains(f));
        self.store.offer(&mut self.shelf.files.lock());
        let from: Vec<u64> = if self.is_host() { self.conns.keys().copied().collect() } else { vec![0] };
        if from.is_empty() || !self.up {
            return;
        }
        let mut busy = self.coming.values().filter(|c| matches!(c, Coming::Asked | Coming::Part { .. })).count();
        for f in missing {
            let go = match self.coming.get(&f) {
                None => true,
                Some(Coming::Later(t, _)) => *t <= Instant::now(),
                _ => false,
            };
            if go && busy < 4 {
                busy += 1;
                self.net.get(&f, from.clone());
                self.coming.insert(f, Coming::Asked);
            }
        }
    }

    pub fn is_rendering(&self) -> bool {
        self.rendering.is_some() || !self.sounds_out.is_empty()
    }

    /// Send how a track sounds here to those who don't have its plugins.
    pub fn send_sound(&mut self, d: &DawState, track: u64) -> Result<(), String> {
        if self.viewer() || self.sync.is_none() {
            return Err("Only editors can do that".into());
        }
        if self.is_rendering() {
            return Err("Wait for the track that's being sent".into());
        }
        if d.project.track(track).is_some_and(|t| !shared::not_here(t).is_empty()) {
            return Err("Its plugins aren't all installed here either".into());
        }
        let f = d.freeze_render(track)?.0;
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(f(&|_| {}));
        });
        self.rendering = Some((track, rx));
        Ok(())
    }

    fn renders(&mut self, d: &mut DawState) {
        if let Some((t, rx)) = &self.rendering {
            match rx.try_recv() {
                Ok(b) => {
                    self.sounds_out.push((*t, Arc::new(b)));
                    self.rendering = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.rendering = None,
                _ => {}
            }
        }
        for (track, b) in std::mem::take(&mut self.sounds_out) {
            match self.store.sound(&b) {
                Some(file) => {
                    let who = self.me();
                    self.tell(ToHost::Rendered(Rendered { track, file, who }));
                    d.status = Some("Sent how that track sounds".into());
                }
                None => self.sounds_out.push((track, b)),
            }
        }
        if self.sync.is_none() {
            return;
        }
        self.lacking = d.project.tracks.iter().filter(|t| !shared::not_here(t).is_empty()).map(|t| t.id).collect();
        // (each once: who unfreezes the track wants it that way)
        let new: Vec<Rendered> = self.rendered.iter().filter(|r| self.lacking.contains(&r.track) && self.heard.get(&r.track) != Some(&r.file) && self.store.file(&r.file).is_some()).cloned().collect();
        for r in new {
            let audio = self.store.audio(&r.file, None);
            if self.store.waits_for(&audio).is_some() {
                if self.store.bad.contains_key(&r.file) {
                    self.heard.insert(r.track, r.file);
                }
                continue;
            }
            let key = d.project.freeze_key(r.track, d.engine.sample_rate());
            let by = self.person(r.who).map(|p| p.name.clone()).unwrap_or_default();
            if let Some(t) = d.project.track_mut(r.track) {
                t.frozen = Some(crate::daw::project::Frozen { audio, key });
                d.status = Some(format!("{} plays as it sounds at {by}'s", t.name));
                d.snap_dirty = true;
            }
            self.heard.insert(r.track, r.file);
        }
    }

    fn share_files(&mut self, d: &mut DawState) {
        for p in std::mem::take(&mut self.sharing) {
            match self.store.share(&p) {
                None => self.sharing.push(p),
                Some(n) => match blobs::name_of(&n).map(String::from) {
                    Some(file) => {
                        let size = crate::platform::stat(&p).map(|m| m.len()).unwrap_or(0);
                        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                        let who = self.me();
                        self.tell(ToHost::Bin(BinFile { file, name, size, who }));
                    }
                    None => {
                        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                        let why = self.store.bad.get(&name).cloned().unwrap_or_else(|| "it can't be read".into());
                        d.status = Some(format!("{name} wasn't shared: {why}"));
                    }
                },
            }
        }
    }

    // ---- the song ----

    /// Look at the project, and send what I changed. False: not possible now.
    fn look_at(&mut self, d: &mut DawState, dragging: bool) -> Result<bool> {
        let t = Instant::now();
        let Some(raw) = shared::describe(d, &mut self.store, &mut self.mem, !dragging)? else { return Ok(false) };
        self.looked = Instant::now();
        self.cost = t.elapsed();
        let Some(s) = &mut self.sync else { return Ok(false) };
        if self.settle {
            self.settle = false;
            s.caught_up(raw);
            return Ok(true);
        }
        if let Some(m) = s.local(raw) {
            self.send_edit(d, m);
        }
        Ok(true)
    }

    fn send_edit(&mut self, d: &mut DawState, m: ToHost) {
        if let ToHost::Edit { n, ops } = &m {
            let size = serde_json::to_vec(&m).map_or(usize::MAX, |v| v.len());
            if size > MAX_UP || ops.len() > MAX_OPS {
                if let Some(s) = &mut self.sync {
                    s.refused(*n);
                }
                d.status = Some("That change is too large for the session: it was taken back".into());
                return;
            }
        }
        self.tell(m);
    }

    /// Make the project what the song says now.
    fn catch_up(&mut self, d: &mut DawState) -> Result<()> {
        let Some(s) = &self.sync else { return Ok(()) };
        if !s.behind() {
            return Ok(());
        }
        let (new, old) = (s.shown().clone(), s.adopted().clone());
        shared::adopt(d, &mut self.store, &mut self.mem, &new, Some(&old))?;
        self.settle = true;
        self.look_at(d, true)?;
        Ok(())
    }

    /// A gesture is done.
    fn commit(&mut self, d: &mut DawState) -> Result<()> {
        if self.looked.elapsed().as_millis() < 40 || self.settle || !self.look_at(d, false)? {
            self.commit_due = true;
            return Ok(());
        }
        self.commit_due = false;
        if let Some(s) = &mut self.sync {
            s.commit();
        }
        self.deliver(d)
    }

    fn undo(&mut self, d: &mut DawState, redo: bool) -> Result<()> {
        if self.settle || !self.look_at(d, false)? {
            d.status = Some("Files are still being looked at: try again in a moment".into());
            return Ok(());
        }
        let m = self.sync.as_mut().and_then(|s| s.undo(redo));
        match m {
            Some(m) => self.send_edit(d, m),
            None => d.status = Some(format!("Nothing of yours to {}", if redo { "redo" } else { "undo" })),
        }
        self.deliver(d)?;
        self.catch_up(d)
    }

    /// Start hosting once the song's files have names.
    fn open_up(&mut self, d: &mut DawState) -> Result<()> {
        // everything there is counts below my range, so ids stay as they are
        let range = ids::above(shared::top_id(&d.project));
        enter_range(d, range);
        let Some(raw) = shared::describe(d, &mut self.store, &mut self.mem, true)? else { return Ok(()) };
        let song = Arc::new(raw);
        let me = Person { id: 0, name: clean_name(&self.cfg.name), npub: self.keys.pubkey_hex(), role: Role::Editor };
        self.people = vec![me.clone()];
        self.host = Some(Host::new(self.title.clone(), song.clone(), me, range, self.cfg.max_file, shared::check)?);
        self.sync = Some(Sync::new(0, Role::Editor, 0, song.clone(), Some(song)));
        self.state.clear();
        d.clear_history();
        Ok(())
    }

    fn run(&mut self, d: &mut DawState, dragging: bool) -> Result<()> {
        self.store.poll();
        if self.host.is_none() && self.people.is_empty() && self.addr_is_host() {
            self.open_up(d)?;
        }
        let events: Vec<Ev> = self.net.rx.try_iter().take(2000).collect();
        for e in events {
            self.event(d, e)?;
            self.deliver(d)?;
        }
        self.share_files(d);
        self.renders(d);
        self.send_invites();
        self.get_files();
        if shared::waiting(&d.project, &self.store) > 0 {
            shared::place_sounds(d, &mut self.store);
        }
        if self.sync.is_some() {
            let rest = if dragging { Duration::from_millis(100) } else { Duration::from_millis(if self.commit_due || self.settle { 40 } else { 250 }) };
            let behind = !dragging && self.sync.as_ref().is_some_and(|s| s.behind());
            if (behind && !self.settle) || self.looked.elapsed() > rest.max(self.cost * 15) {
                let seen = self.look_at(d, dragging)?;
                if seen && self.commit_due && !dragging {
                    self.commit_due = false;
                    if let Some(s) = &mut self.sync {
                        s.commit();
                    }
                }
                self.deliver(d)?;
                // (never in the middle of someone's drag)
                if seen && !dragging && !self.settle {
                    self.catch_up(d)?;
                }
            }
            self.presence(d);
        }
        if self.compared.elapsed().as_secs() >= 5 {
            self.compared = Instant::now();
            if let Some(h) = &mut self.host {
                h.compare();
            }
        }
        self.deliver(d)
    }

    fn addr_is_host(&self) -> bool {
        self.net.is_host()
    }

    fn presence(&mut self, d: &DawState) {
        if self.here_at.elapsed().as_millis() < 200 {
            return;
        }
        let playing = d.engine.shared.is_playing();
        let mut clips: Vec<u64> = d.selected_clips();
        clips.truncate(64);
        let h = Here { beat: (d.position_beats() * 16.0).round() / 16.0, playing, track: d.selected_track, clips };
        if h != self.last_here {
            self.here_at = Instant::now();
            self.last_here = h.clone();
            self.tell(ToHost::Here(h));
        }
    }
}

fn enter_range(d: &mut DawState, range: u64) {
    ids::enter(Some(range));
    let first = ids::first(range);
    d.project.next_id = first;
    d.project.video.next_id = first;
    d.project.automation.next_id = first;
}

fn clean_line(l: Line) -> Line {
    Line { name: clean_name(&l.name), text: clean_text(&l.text, MAX_CHAT), ..l }
}

// ---- invitations as text ----

const CODE: &str = "karvus-invite:";

fn code_of(ev: &nostr::Event) -> String {
    use base64::Engine as _;
    format!("{CODE}{}", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(ev.json()))
}

/// An invitation someone passed on as text.
pub fn read_code(s: &str) -> Result<nostr::Event> {
    use base64::Engine as _;
    let s = s.trim().strip_prefix(CODE).context("That isn't an invitation to a Karvus session")?;
    if s.len() > 100_000 {
        bail!("That isn't an invitation to a Karvus session");
    }
    let b = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(s).context("The invitation isn't whole")?;
    serde_json::from_slice(&b).context("The invitation isn't whole")
}

/// Open an invitation: who it is from (hex), and what it says.
pub fn open_invite(keys: &Keys, ev: &nostr::Event) -> Result<(String, Invite)> {
    let (from, _, text) = crypt::unwrap(keys, ev, INVITE).context("The invitation isn't for this account")?;
    let mut i: Invite = serde_json::from_str(&text)?;
    if i.until < nostr::now() {
        bail!("The invitation is too old: ask for a new one");
    }
    i.title = clean_name(&i.title);
    i.name = clean_name(&i.name);
    Ok((from, i))
}

/// A new folder for a session's files.
pub fn new_dir() -> Result<PathBuf> {
    let name = blobs::hash_hex(nostr::random::<8>()?);
    Ok(sessions_dir().join(name))
}

impl DawState {
    /// A session is open: the song belongs to several people.
    pub fn in_session(&self) -> bool {
        self.collab.as_ref().is_some_and(|c| c.sync.is_some())
    }

    /// Every frame. `dragging`: a gesture is under way.
    pub fn collab_tick(&mut self, dragging: bool) {
        if self.collab.as_ref().is_some_and(|c| c.over) {
            return self.leave_session("");
        }
        self.collab_do(|c, d| c.run(d, dragging));
    }

    fn collab_do(&mut self, f: impl FnOnce(&mut Live, &mut DawState) -> Result<()>) {
        let Some(mut c) = self.collab.take() else { return };
        let r = match f(&mut c, self) {
            Ok(()) => After::Going,
            Err(e) => After::Over(format!("{e:#}")),
        };
        self.collab = Some(c);
        if let After::Over(why) = r {
            self.leave_session("");
            self.status = Some(format!("The session has ended: {why}. The song stays here as it was."));
        }
    }

    /// `checkpoint`, in a session.
    pub(crate) fn collab_commit(&mut self) {
        self.collab_do(|c, d| c.commit(d));
    }

    pub(crate) fn collab_undo(&mut self, redo: bool) {
        self.collab_do(|c, d| c.undo(d, redo));
    }

    /// Leave the session (the host: end it). The song stays, as a project of one's own.
    pub fn leave_session(&mut self, why: &str) {
        let Some(mut c) = self.collab.take() else { return };
        if c.sync.is_some() {
            // the last thing I did, if there is time
            let _ = c.look_at(self, false);
            let _ = c.deliver(self);
        }
        let lost = c.waiting(self);
        let why = if why.is_empty() && c.is_host() { "The host ended the session" } else { why };
        c.net.end(why, false);
        ids::enter(None);
        self.clear_history();
        self.status = Some(match lost {
            0 => "You left the session. The song stays here: save it to keep it.".into(),
            n => format!("You left the session. {n} sound{} never arrived and stay{} silent.", if n == 1 { "" } else { "s" }, if n == 1 { "s" } else { "" }),
        });
    }

    /// Karvus closes: tell the others.
    pub fn quit_session(&mut self) {
        if let Some(c) = self.collab.take() {
            let why = if c.is_host() { "The host ended the session" } else { "" };
            c.net.end(why, true);
        }
    }

    pub fn can_undo(&self) -> bool {
        match self.collab.as_ref().and_then(|c| c.sync.as_ref()) {
            Some(s) => s.can_undo(),
            None => !self.undo.is_empty(),
        }
    }
    pub fn can_redo(&self) -> bool {
        match self.collab.as_ref().and_then(|c| c.sync.as_ref()) {
            Some(s) => s.can_redo(),
            None => !self.redo.is_empty(),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::daw::file::shared::tests::{rich, scratch, Peer};
    use crate::daw::project::{ClipData, Note, TrackKind};
    use crate::nostr::relay::tests::local_relay;

    pub fn config(name: &str, relay: &str) -> Config {
        Config { name: name.into(), relays: Relays::None, nostr: vec![relay.into()], max_file: 1 << 24, room: 1 << 26, ask_above: 1 << 23, wake: Arc::new(|| {}) }
    }

    /// Run all of them until `f` is true.
    pub fn until(all: &mut [&mut DawState], what: &str, mut f: impl FnMut(&[&mut DawState]) -> bool) {
        let t = Instant::now();
        while !f(all) {
            for d in all.iter_mut() {
                // (each of them has the thread's ids to itself)
                if let Some(r) = d.collab.as_ref().filter(|c| c.sync.is_some()).map(|_| d.project.next_id / ids::RANGE) {
                    ids::enter(Some(r));
                }
                d.collab_tick(false);
                ids::enter(None);
            }
            if t.elapsed().as_secs() > 30 {
                let s: Vec<_> = all.iter().map(|d| (d.status.clone(), d.collab.as_ref().map(|c| (c.state.clone(), c.coming.clone(), c.store.bad.clone())))).collect();
                panic!("{what}: {s:?}");
            }
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    pub fn song(d: &DawState) -> serde_json::Value {
        d.collab.as_ref().unwrap().sync.as_ref().unwrap().shown().to_json()
    }

    /// A host with `rich`'s song, and guests who are in.
    pub fn session(dir: &Path, guests: &[Role]) -> (DawState, Vec<DawState>) {
        session_by(dir, guests, false)
    }

    /// `post`: no connection can be made, only Nostr is there.
    fn session_by(dir: &Path, guests: &[Role], post: bool) -> (DawState, Vec<DawState>) {
        let relay = local_relay();
        let mut p = Peer::new(dir, "x");
        rich(&mut p, dir);
        let mut h = p.d;
        let hk = Arc::new(Keys::generate().unwrap());
        h.collab = Some(Box::new(Live::host(&h, hk, config("Host", &relay), dir.join("host")).unwrap()));
        until(&mut [&mut h], "hosting", |a| a[0].in_session());
        let mut out: Vec<DawState> = Vec::new();
        for (i, role) in guests.iter().enumerate() {
            let k = Arc::new(Keys::generate().unwrap());
            let inbox = relay::Inbox::start(k.clone(), std::slice::from_ref(&relay));
            h.collab.as_mut().unwrap().invite(&k.npub(), *role).unwrap();
            // (without relays of iroh's, the invitation would wait for one)
            h.collab.as_mut().unwrap().started -= Duration::from_secs(60);
            let mut got = None;
            until(&mut [&mut h], "the invitation", |_| {
                got = got.take().or_else(|| inbox.rx.try_recv().ok());
                got.is_some()
            });
            let (from, mut inv) = open_invite(&k, &got.unwrap()).unwrap();
            if post {
                inv.addr = iroh::SecretKey::from_bytes(&[3; 32]).public().into();
            }
            assert_eq!(from, h.collab.as_ref().unwrap().keys.pubkey_hex());
            let mut g = DawState::new();
            g.new_project();
            g.collab = Some(Box::new(Live::join(inv, k.clone(), config(&format!("G{}", i + 1), &relay), dir.join(format!("g{i}"))).unwrap()));
            until(&mut [&mut h, &mut g], "a knock", |a| !a[0].collab.as_ref().unwrap().knocks.is_empty());
            assert!(!g.in_session(), "not before the host says yes");
            h.collab.as_mut().unwrap().answer(&k.pubkey_hex(), true).unwrap();
            until(&mut [&mut h, &mut g], "being let in", |a| a[1].in_session());
            out.push(g);
        }
        (h, out)
    }

    fn same(a: &[&mut DawState]) -> bool {
        let s = song(a[0]);
        a.iter().all(|d| {
            let c = d.collab.as_ref().unwrap();
            !c.settle && !c.sync.as_ref().unwrap().behind() && song(d) == s
        })
    }

    /// Only Nostr is left: the song, edits both ways and the chat still get through.
    #[test]
    fn working_by_post() {
        let dir = scratch("live_post");
        let (mut h, mut g) = session_by(&dir, &[Role::Editor], true);
        let mut a = g.remove(0);
        let mut all = [&mut h, &mut a];
        assert_eq!(all[1].collab.as_ref().unwrap().way(0), Some(Way::Nostr));
        all[0].project.tracks[0].volume = 0.31;
        all[1].project.tracks[1].name = "By post".into();
        all[1].collab.as_mut().unwrap().say("slow but sure");
        until(&mut all, "edits", |x| same(x) && x.iter().all(|d| d.project.tracks[0].volume == 0.31 && d.project.tracks[1].name == "By post" && d.collab.as_ref().unwrap().chat.len() == 1));
        assert!(all[1].collab.as_ref().unwrap().waiting(all[1]) > 0, "sounds wait for a connection");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Who lacks a plugin gets the track as it sounds elsewhere, and may turn that off.
    #[test]
    fn a_track_without_its_plugin() {
        use crate::plugins::{missing::Missing, Format, PluginRef};
        let dir = scratch("live_render");
        let (mut h, mut g) = session(&dir, &[Role::Editor]);
        let mut a = g.remove(0);
        let r = PluginRef { format: Format::Vst3, path: "/x/Secret.vst3".into(), sub_id: Some("ABCD".into()), name: "Secret".into() };
        let (id, plugin) = (h.project.new_id(), crate::plugins::share(Box::new(Missing::new(r.clone(), false))));
        h.project.tracks[0].fx.push(crate::daw::project::PluginSlot { id, plugin, r, name: "Secret".into(), enabled: true, mix: 1.0, builtin: None, sidechain: None });
        let t = h.project.tracks[0].id;
        let mut all = [&mut h, &mut a];
        until(&mut all, "the effect", |x| same(x) && shared::not_here(&x[1].project.tracks[0]) == ["Secret"]);
        assert!(all[1].collab.take().map(|mut c| { let r = c.send_sound(all[1], t); all[1].collab = Some(c); r }).unwrap().is_err());
        all[0].send_track_sound(t);
        until(&mut all, "its sound", |x| x[1].project.tracks[0].frozen.is_some());
        assert!(all[1].project.tracks[0].frozen.as_ref().unwrap().audio.len() > 1000 && all[0].project.tracks[0].frozen.is_none());
        // others' edits leave it there; once unfrozen it stays so
        all[0].project.tracks[0].volume = 0.4;
        until(&mut all, "a fader", |x| same(x) && x[1].project.tracks[0].volume == 0.4);
        assert!(all[1].project.tracks[0].frozen.is_some());
        all[1].unfreeze_track(t);
        all[0].project.tracks[0].volume = 0.5;
        until(&mut all, "a fader", |x| same(x) && x[1].project.tracks[0].volume == 0.5);
        assert!(all[1].project.tracks[0].frozen.is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn working_on_one_song() {
        let dir = scratch("live");
        let (mut h, mut g) = session(&dir, &[Role::Editor, Role::Viewer]);
        let (mut a, mut b) = (g.remove(0), g.remove(0));
        let mut all = [&mut h, &mut a, &mut b];
        until(&mut all, "every sound", |x| x.iter().all(|d| d.collab.as_ref().unwrap().waiting(d) == 0) && same(x));
        assert_eq!(all[1].project.tracks[0].clips[0].played_notes().len(), 3);
        // the file came along, under its hash
        let ClipData::Audio(c) = &all[2].project.tracks[1].clips[0].data else { panic!() };
        assert!(c.video.as_ref().unwrap().starts_with(dir.join("g1")) && c.buf.len() > 1000);
        until(&mut all, "the picture", |x| x[2].collab.as_ref().unwrap().coming.is_empty());

        // both at once: the host moves a fader, a guest adds a track, a note, turns a knob
        all[0].project.tracks[0].volume = 0.31;
        ids::enter(Some(all[1].project.next_id / ids::RANGE));
        let new = all[1].project.add_track(TrackKind::Instrument, "Mika's");
        ids::enter(None);
        if let ClipData::Midi(n) = &mut all[1].project.tracks[0].clips[0].data {
            n.push(Note { start: 3.0, len: 0.5, key: 72, vel: 90, ..Default::default() });
        }
        all[1].selected_clip = Some(all[1].project.tracks[0].clips[0].id);
        all[1].project.tracks[0].fx[0].builtin.as_ref().unwrap().set(1, 8.0);
        until(&mut all, "edits", |x| same(x) && x.iter().all(|d| d.project.tracks[0].volume == 0.31 && d.project.track(new).is_some() && d.project.tracks[0].clips[1].played_notes().len() == 4 && d.project.tracks[0].fx[0].builtin.as_ref().unwrap().get(1) == 8.0));

        // undo is one's own: the guest's changes go, the host's stay
        all[1].undo();
        until(&mut all, "undo", |x| same(x) && x.iter().all(|d| d.project.track(new).is_none() && d.project.tracks[0].volume == 0.31 && d.project.tracks[0].clips[0].played_notes().len() == 3));
        all[1].redo();
        until(&mut all, "redo", |x| same(x) && x[0].project.track(new).is_some());

        // a viewer's change goes back
        all[2].project.tracks[0].volume = 0.9;
        until(&mut all, "the viewer", |x| same(x) && x[2].project.tracks[0].volume == 0.31);

        // the chat, the bin and a folder
        all[2].collab.as_mut().unwrap().say("the drop needs more kick");
        let kick = dir.join("kick.wav");
        crate::audio::save_wav(&kick, &crate::daw::file::shared::tests::tone(60.0, 44100), crate::audio::WavFormat::Pcm16, &Default::default()).unwrap();
        all[1].collab.as_mut().unwrap().share_file(&kick).unwrap();
        assert!(all[2].collab.as_mut().unwrap().share_file(&kick).is_err(), "viewers don't");
        until(&mut all, "chat and bin", |x| x.iter().all(|d| {
            let c = d.collab.as_ref().unwrap();
            c.chat.len() == 1 && c.chat[0].name == "G2" && c.bin.len() == 1 && c.store.file(&c.bin[0].file).is_some()
        }));
        let c = all[2].collab.as_ref().unwrap();
        let named = c.named(&c.bin[0].file, "../kick.wav").unwrap();
        assert!(named.starts_with(dir.join("g1/named")) && named.file_name().unwrap().to_str().unwrap().starts_with("kick "), "{named:?}");
        assert_eq!((all[0].collab.as_ref().unwrap().unread, c.unread), (1, 0));

        // put out: they keep the song, and it can be saved and changed alone
        all[0].collab.as_mut().unwrap().remove(1);
        until(&mut all[..2], "removal", |x| x[1].collab.is_none());
        let (h, rest) = all.split_first_mut().unwrap();
        assert!(rest[0].status.as_ref().unwrap().contains("removed you"));
        assert_eq!(rest[0].project.tracks.len(), h.project.tracks.len());
        crate::daw::file::save(rest[0], &dir.join("mine.karvus")).unwrap();
        until(&mut [h], "one less", |x| x[0].collab.as_ref().unwrap().people.len() == 2);
        let v = rest[0].project.tracks[0].volume;
        rest[0].checkpoint();
        rest[0].project.tracks[0].volume = 0.5;
        rest[0].checkpoint();
        rest[0].undo();
        assert_eq!(rest[0].project.tracks[0].volume, v);
        // the host ends it
        h.leave_session("");
        until(&mut [&mut *rest[1]], "the end", |x| x[0].collab.is_none());
        assert!(rest[1].status.as_ref().unwrap().contains("host ended"), "{:?}", rest[1].status);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Two people busy at the same time, for a while.
    #[test]
    fn a_busy_session() {
        use super::super::tree::tests::Rng;
        let dir = scratch("busy");
        let (mut h, mut g) = session(&dir, &[Role::Editor]);
        let mut a = g.remove(0);
        until(&mut [&mut h, &mut a], "start", same);
        let mut r = Rng(77);
        for i in 0..400 {
            let who = r.below(2);
            let d = if who == 0 { &mut h } else { &mut a };
            ids::enter(Some(d.project.next_id / ids::RANGE));
            let n = d.project.tracks.len();
            let t = r.below(n);
            match r.below(9) {
                0 if n < 8 => {
                    d.project.add_track(TrackKind::Audio, "new");
                }
                1 if n > 3 => {
                    let id = d.project.tracks[t].id;
                    d.remove_track(id);
                }
                2 => d.project.tracks[t].volume = i as f32 / 400.0,
                3 => {
                    let x = d.project.tracks.remove(t);
                    let to = r.below(n);
                    d.project.tracks.insert(to, x);
                }
                4 => d.project.tracks[t].name = format!("t{i}"),
                5 => {
                    if let Some(ClipData::Midi(v)) = d.project.tracks[t].clips.first_mut().map(|c| &mut c.data) {
                        v.push(Note { start: r.below(16) as f64 / 4.0, len: 0.25, key: 60 + r.below(12) as u8, vel: 100, ..Default::default() });
                    }
                }
                6 => {
                    if let Some(s) = d.project.tracks[t].fx.first().and_then(|f| f.builtin.clone()) {
                        s.set(1, r.below(5) as f32);
                    }
                }
                7 => d.undo(),
                _ => d.checkpoint(),
            }
            ids::enter(None);
            if r.below(3) == 0 {
                until(&mut [&mut h, &mut a], "", {
                    let mut n = 0;
                    move |_| {
                        n += 1;
                        n > 2
                    }
                });
            }
            assert!(h.collab.is_some() && a.collab.is_some(), "{:?} {:?}", h.status, a.status);
        }
        let t = Instant::now();
        until(&mut [&mut h, &mut a], "the same song", |x| t.elapsed().as_millis() > 800 && same(x));
        assert!(a.collab.as_ref().unwrap().trouble == 0, "never drifted apart");
        let names = |d: &DawState| d.project.tracks.iter().map(|t| (t.id, t.name.clone(), t.volume.to_bits())).collect::<Vec<_>>();
        assert_eq!(names(&h), names(&a));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn invitations_as_text() {
        let (a, b) = (Keys::generate().unwrap(), Keys::generate().unwrap());
        let inv = |until| {
            let id = iroh::SecretKey::from_bytes(&[5; 32]).public();
            let i = Invite { v: 1, secret: "s".into(), title: "summer\u{202E} collab".into(), name: "Mika".into(), addr: id.into(), until, post: String::new(), relays: Vec::new() };
            code_of(&crypt::wrap(&a, &b.pubkey_hex(), INVITE, serde_json::to_string(&i).unwrap(), until).unwrap())
        };
        let code = inv(nostr::now() + 100);
        let (from, i) = open_invite(&b, &read_code(&format!(" {code}\n")).unwrap()).unwrap();
        assert_eq!((from, i.title.as_str()), (a.pubkey_hex(), "summer collab"));
        assert!(open_invite(&a, &read_code(&code).unwrap()).is_err(), "for someone else");
        assert!(open_invite(&b, &read_code(&inv(5)).unwrap()).is_err(), "too old");
        assert!(read_code("hello").is_err() && read_code("karvus-invite:zzz").is_err());
    }
}
