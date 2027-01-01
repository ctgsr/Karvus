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

/// The folder of the project's bin that what others share goes to.
pub const SHARED: &str = "Shared";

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
    /// My picture (base64), if I have one.
    pub face: String,
    /// Only plugins that everyone has can be added.
    pub common_plugins: bool,
    /// Plugins that may read settings from the others (`Memory::allowed`).
    pub plugins: HashSet<String>,
    /// What others share goes into the project's bin, too.
    pub to_bin: bool,
    /// The others see where my pointer is.
    pub pointer: bool,
    pub wake: super::net::Wake,
}

impl Config {
    pub fn of(s: &crate::settings::Settings, account: &str, wake: super::net::Wake) -> Config {
        let m = &s.multiplayer;
        Config {
            name: if m.name.trim().is_empty() { account.into() } else { m.name.clone() },
            relays: if m.relay.trim().is_empty() { Relays::Usual } else { Relays::Own(m.relay.trim().into()) },
            nostr: s.nostr.relays.clone(),
            common_plugins: m.common_plugins,
            max_file: (m.max_file_mb as u64) << 20,
            room: (m.room_gb as u64) << 30,
            ask_above: (m.ask_mb as u64) << 20,
            face: nostr::profile::face(&s.nostr.current).unwrap_or_default(),
            plugins: m.plugins.iter().cloned().collect(),
            to_bin: m.to_bin,
            pointer: m.pointer,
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
    pub cfg: Config,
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
    /// Relays where people are found, by key, besides my own (host).
    found_at: HashMap<String, Vec<String>>,
    /// The invitation I came with (`invite_id`).
    pub invited: Option<String>,
    /// Says that the session's folder is in use.
    _held: Option<std::fs::File>,
    /// Invitations that wait until this computer knows how it can be reached.
    to_send: Vec<usize>,
    /// My key for messages over Nostr (host).
    post: String,
    addr: Option<iroh::EndpointAddr>,
    sent: (Sender<(usize, Result<usize, String>)>, Receiver<(usize, Result<usize, String>)>),

    pub people: Vec<Person>,
    pub here: HashMap<u32, Here>,
    /// When that came.
    pub here_when: HashMap<u32, Instant>,
    /// Pictures (small JPEGs or PNGs, checked).
    pub faces: HashMap<u32, Arc<Vec<u8>>>,
    /// The plugins the others have.
    pub has: HashMap<u32, HashSet<u64>>,
    /// The list of mine that was sent (it is worked out on a thread).
    told: Option<Arc<Vec<crate::plugins::db::Entry>>>,
    listing: Option<Receiver<Vec<u64>>>,
    /// The arrangement goes along with this person...
    pub follow: Option<u32>,
    /// ... and so does what plays.
    pub along: bool,
    /// What the followed one was seen doing last: playing, and where.
    followed: Option<(bool, f64)>,
    /// When I last wrote something in the chat's field.
    pub typing: Option<Instant>,
    /// Where my pointer is over the arrangement (set each frame).
    pub pointer: Option<(f64, u64, f32)>,
    /// News to be shown for a moment.
    pub news: Vec<(Instant, Line)>,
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
    paces: HashMap<String, Pace>,
    /// Files that were put into the project's bin (taken out there, they stay out).
    binned: HashSet<String>,
    /// What is added to the project's bin is shared, except these (None: it isn't).
    adds: Option<HashSet<u64>>,
    /// Settings of plugins may go in now: the song is put in again.
    again: bool,
    /// When people without a connection were last told where the others are.
    posted: HashMap<u64, Instant>,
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
    /// This is what it was changed to.
    settle: Option<Arc<Node>>,
    /// That took longer than the turn it was done in.
    late: bool,
    last_here: Here,
    here_at: Instant,
    compared: Instant,
    fetch_at: Instant,
    trouble: u32,
}

/// Where a file in transit is, with how fast it comes.
struct Pace {
    at: Instant,
    done: u64,
    /// Bytes a second, evened out.
    rate: f64,
}

/// What became of a session after a turn.
enum After {
    Going,
    Over(String),
}

impl Live {
    fn new(title: String, keys: Arc<Keys>, cfg: Config, start: impl FnOnce(Arc<Mutex<Door>>, Arc<Shelf>, &Config) -> Result<Net>, dir: PathBuf) -> Result<Live> {
        let mut store = blobs::Store::new(dir)?;
        store.max_file = cfg.max_file;
        let mut mem = Memory::default();
        mem.allowed.clone_from(&cfg.plugins);
        let dir = store.dir.clone();
        let shelf = Arc::new(Shelf::new(dir.clone(), cfg.max_file, cfg.room, cfg.ask_above));
        let held = super::kept::hold(&dir);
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
            mem,
            sync: None,
            host: None,
            door,
            conns: HashMap::new(),
            knocks: Vec::new(),
            guestlist: Vec::new(),
            found_at: HashMap::new(),
            invited: None,
            _held: held,
            to_send: Vec::new(),
            post: String::new(),
            addr: None,
            sent: channel(),
            people: Vec::new(),
            here: HashMap::new(),
            here_when: HashMap::new(),
            faces: HashMap::new(),
            has: HashMap::new(),
            told: None,
            listing: None,
            follow: None,
            along: false,
            followed: None,
            typing: None,
            pointer: None,
            news: Vec::new(),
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
            paces: HashMap::new(),
            binned: HashSet::new(),
            adds: None,
            again: false,
            posted: HashMap::new(),
            needed: (None, HashSet::new()),
            state: String::new(),
            up: false,
            over: false,
            n: 0,
            started: now,
            looked: now,
            cost: Duration::ZERO,
            commit_due: false,
            settle: None,
            late: false,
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
        let (k, id) = (keys.clone(), invite_id(&invite.secret));
        let mut l = Self::new(title, keys, cfg, |_, shelf, c| Net::join(invite, k, c.name.clone(), shelf, c.relays.clone(), c.wake.clone()), dir)?;
        l.invited = Some(id);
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

    /// Ask someone in (host). `to`: `npub1…` or `nprofile1…`.
    pub fn invite(&mut self, to: &str, role: Role) -> Result<()> {
        self.invite_person(nostr::person::read(to)?, role)
    }

    pub fn invite_person(&mut self, to: nostr::person::Person, role: Role) -> Result<()> {
        let npub = to.key;
        if npub == self.keys.pubkey_hex() {
            bail!("That's you");
        }
        // (what went to a relay before has to be taken back there, too)
        let l = self.found_at.entry(npub.clone()).or_default();
        for r in to.relays {
            if !l.contains(&r) && l.len() < 8 {
                l.push(r);
            }
        }
        self.guestlist.retain(|g| g.npub != npub);
        // (the numbers in `to_send` are places in the list: all of them go out again)
        self.guestlist.push(Guestlist { npub, role, sent: None, code: String::new() });
        self.to_send = self.guestlist.iter().enumerate().filter(|(_, g)| g.sent.is_none()).map(|(i, _)| i).collect();
        Ok(())
    }

    /// The relays for messages to someone: mine, and where they are said to be.
    fn relays_to(&self, npub: &str) -> Vec<String> {
        let mut l: Vec<String> = self.cfg.nostr.iter().take(10).cloned().collect();
        for r in self.found_at.get(npub).into_iter().flatten() {
            if !l.iter().any(|x| x.trim_end_matches('/') == r) {
                l.push(r.clone());
            }
        }
        l
    }

    /// Tell people that their invitations are no good any more (`only`: one of them), so that
    /// nobody is offered a session that is over. Ends with a word for each relay.
    fn take_back(&self, only: Option<&str>) -> (usize, Receiver<()>) {
        let (tx, rx) = channel();
        let mut to: HashMap<String, Vec<nostr::Event>> = HashMap::new();
        for (npub, l) in self.door.lock().invited.iter().filter(|(n, _)| only.is_none_or(|o| o == n.as_str())) {
            let Ok(text) = serde_json::to_string(&Over { over: l.iter().map(|i| i.secret.clone()).collect() }) else { continue };
            let Some(until) = l.iter().map(|i| i.until).max() else { continue };
            let Ok(ev) = crypt::wrap(&self.keys, npub, OVER, text, until) else { continue };
            for r in self.relays_to(npub) {
                to.entry(r).or_default().push(ev.clone());
            }
        }
        let n = to.len();
        for (r, evs) in to {
            let (keys, tx) = (self.keys.clone(), tx.clone());
            std::thread::spawn(move || {
                let _ = relay::publish_all(&r, &evs, Some(&keys));
                let _ = tx.send(());
            });
        }
        (n, rx)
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
            let Some(relays) = self.guestlist.get(i).map(|g| self.relays_to(&g.npub)) else { continue };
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
            let (tx, keys, relays, wake) = (self.sent.0.clone(), self.keys.clone(), relays, self.cfg.wake.clone());
            std::thread::spawn(move || {
                let jobs: Vec<_> = relays.into_iter().map(|r| {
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
        self.take_back(Some(&npub));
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

    /// Files being looked at before they are shared.
    pub fn busy_sharing(&self) -> usize {
        self.sharing.len()
    }

    /// Several files at once. Err: what went wrong with those that can't be.
    pub fn share(&mut self, files: &[PathBuf]) -> Result<()> {
        let bad: Vec<String> = files.iter().filter_map(|p| self.share_file(p).err()).map(|e| format!("{e:#}")).collect();
        match bad.as_slice() {
            [] => Ok(()),
            [one] => bail!("{one}"),
            [one, ..] => bail!("{one} ({} files like that)", bad.len()),
        }
    }

    /// Is this file in the shared bin (by where it is here)?
    pub fn is_shared(&self, p: &Path) -> bool {
        self.store.known(p).is_some_and(|n| self.bin.iter().any(|b| b.file == n))
    }

    /// Share what the user adds to the project's bin from now on.
    pub fn share_adds(&mut self, d: &DawState, on: bool) {
        self.adds = on.then(|| d.project.bin.iter().map(|b| b.id).collect());
    }

    pub fn shares_adds(&self) -> bool {
        self.adds.is_some()
    }

    /// Bytes a second a file comes in with.
    pub fn pace(&self, file: &str) -> Option<f64> {
        self.paces.get(file).map(|p| p.rate).filter(|r| *r > 0.0)
    }

    /// Plugins that wait for a yes before settings from the others go in.
    pub fn plugins_asked(&self) -> Vec<&str> {
        self.mem.asks.values().map(|n| n.as_str()).collect()
    }

    /// That yes. What to remember of it.
    pub fn allow_plugins(&mut self) -> Vec<String> {
        self.again = true;
        self.mem.allow()
    }

    pub fn can_follow(&self, who: u32) -> bool {
        who != self.me() && self.person(who).is_some()
    }

    pub fn follow(&mut self, who: Option<u32>, along: bool) {
        (self.follow, self.along, self.followed) = (who, along, None);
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

    // ---- to and from the others ----

    /// Something for the host, who may be right here.
    pub(super) fn tell(&mut self, m: ToHost) {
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
            ToHost::Here(here) => {
                h.here = here.clone();
                h.out.push((To::But(0), ToGuest::Here { who: 0, here }));
            }
            ToHost::Bin(f) => h.add_files(0, f),
            ToHost::Face(f) => h.set_face(0, f),
            ToHost::Plugins(l) => h.set_plugins(0, l),
            ToHost::Unbin(f) => h.remove_file(0, &f),
            ToHost::Names(l) => h.add_names(0, l),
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
                let mut conns: Vec<u64> = self.conns.iter().filter(|(_, w)| match to {
                    To::All => true,
                    To::But(x) => **w != x,
                    To::One(x) => **w == x,
                }).map(|(c, _)| *c).collect();
                if matches!((&to, &m), (To::But(_), ToGuest::Here { .. })) {
                    // (a pointer isn't worth many letters)
                    conns.retain(|c| self.net.way(*c) != Some(Way::Nostr) || {
                        let ok = self.posted.get(c).is_none_or(|t| t.elapsed().as_millis() > 1500);
                        if ok {
                            self.posted.insert(*c, Instant::now());
                        }
                        ok
                    });
                }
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
            ToGuest::Welcome { you, range, title, seq, song, chat, max_file: _, last } => {
                shared::check(&song, None).context("The host's song can't be opened here")?;
                self.net.set_me(you);
                self.title = clean_name(&title);
                self.chat = chat.into_iter().take(KEEP_CHAT).map(clean_line).collect();
                self.last_here = Here::default();
                self.here_at = Instant::now() - Duration::from_secs(5);
                self.state.clear();
                self.trouble = 0;
                enter_range(d, range);
                match &mut self.sync {
                    // back again: what I did meanwhile goes out now
                    Some(s) => {
                        s.me = you;
                        s.seen(last);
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
                        let mut s = Sync::new(you, Role::Editor, seq, song.clone(), None);
                        s.seen(last);
                        self.sync = Some(s);
                        (self.settle, self.again) = (Some(song), true);
                        d.status = Some(format!("You're in “{}”", self.title));
                    }
                }
                if !self.mine.is_empty() {
                    self.tell_folders();
                }
                self.show_face();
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
                let l: Vec<Person> = l.into_iter().map(|p| Person { name: clean_name(&p.name), ..p }).collect();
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
                self.follow = self.follow.filter(|w| l.iter().any(|p| p.id == *w));
                self.listings.retain(|s, _| l.iter().any(|p| p.id == s.0));
                self.people = l;
            }
            ToGuest::Here { who, here } => {
                if self.people.iter().any(|p| p.id == who) {
                    self.here.insert(who, here.clean());
                    self.here_when.insert(who, Instant::now());
                }
            }
            ToGuest::Chat(l) => {
                let l = clean_line(l);
                let again = self.chat.last().is_some_and(|x| x.n == l.n);
                if l.who != self.me() {
                    if l.what == What::Said {
                        self.unread += 1;
                    }
                    self.news.retain(|(_, x)| x.n != l.n);
                    self.news.push((Instant::now(), l.clone()));
                    if self.news.len() > 4 {
                        self.news.remove(0);
                    }
                }
                if again {
                    self.chat.pop();
                }
                self.chat.push(l);
                if self.chat.len() > KEEP_CHAT {
                    self.chat.remove(0);
                }
            }
            ToGuest::Bin(l) => {
                self.bin = l.into_iter().filter(|b| blobs::is_name(&b.file)).take(MAX_BIN).map(|b| BinFile { name: clean_text(&b.name, 80), ..b }).collect();
                self.bin.iter().for_each(|b| self.store.label(&b.file, &b.name));
            }
            ToGuest::Names(l) => l.iter().take(MAX_NAMES).for_each(|(f, n)| self.store.label(f, &clean_text(n, 80))),
            ToGuest::Plugins { who, list } => {
                if who < 1 << 20 && (self.has.len() < 10_000 || self.has.contains_key(&who)) {
                    self.has.insert(who, list.into_iter().take(super::common::MAX_PLUGINS).collect());
                }
            }
            ToGuest::Face { who, face: f } => match face(&f) {
                Some(b) if who < 1 << 20 && (self.faces.len() < 10_000 || self.faces.contains_key(&who)) => {
                    self.faces.insert(who, Arc::new(b));
                }
                _ => {
                    self.faces.remove(&who);
                }
            },
            ToGuest::Rendered(l) => self.rendered = l.into_iter().filter(|r| blobs::is_name(&r.file)).take(200).collect(),
            ToGuest::Folders(l) => {
                self.folders = l.into_iter().take(20_000).map(|f| Folder { name: clean_name(&f.name), ..f }).collect();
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
            Ev::FromGuest(conn, m, _held) => {
                let (Some(h), Some(who)) = (&mut self.host, self.conns.get(&conn).copied()) else { return Ok(()) };
                if let Err(e) = h.hear(who, m, nostr::now()) {
                    self.net.close(conn, &format!("{e:#}"));
                    self.conns.remove(&conn);
                    h.leave(who);
                }
            }
            Ev::FromHost(m, _held) => self.hear(d, m)?,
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
                let p = self.paces.entry(file.clone()).or_insert(Pace { at: Instant::now(), done, rate: 0.0 });
                let t = p.at.elapsed().as_secs_f64();
                if t > 0.4 {
                    let r = done.saturating_sub(p.done) as f64 / t;
                    *p = Pace { at: Instant::now(), done, rate: if p.rate > 0.0 { p.rate * 0.6 + r * 0.4 } else { r } };
                }
                // (a file out of someone's folder isn't in the list, but its pace is of interest)
                if let Some(c) = self.coming.get_mut(&file) {
                    *c = Coming::Part { done, size };
                }
            }
            Ev::Big { file, size } => {
                self.coming.insert(file, Coming::Big(size));
            }
            Ev::File { file, r } => match { self.paces.remove(&file); r } {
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
                    if let Some(n) = self.asks.get(&id).and_then(|a| a.2.last()) {
                        self.store.label(&file, n);
                    }
                    self.arrived(d, &file);
                    file
                });
                if let Some(a) = self.asks.remove(&id) {
                    if let (Ok(file), Some(name), true) = (&r, a.2.last(), self.cfg.to_bin) {
                        self.into_bin(d, file, name);
                    }
                    self.fetched.insert(a, r);
                }
            }
        }
        Ok(())
    }

    fn arrived(&mut self, d: &mut DawState, file: &str) {
        self.store.arrived(file);
        if let Some(p) = self.store.file(file) {
            self.shelf.files.lock().insert(file.into(), p);
        }
        // (what looked for it before found nothing)
        d.video_cache.forget(&self.store.place(file));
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
        let mut missing: Vec<String> = self.needed.1.iter().chain(self.bin.iter().map(|b| &b.file)).chain(renders).filter(|f| self.store.file(f).is_none()).cloned().collect();
        // (small ones first: most of them are here in no time)
        let sizes: HashMap<&String, u64> = self.bin.iter().map(|b| (&b.file, b.size)).collect();
        missing.sort_by_key(|f| sizes.get(f).copied().unwrap_or(0));
        missing.dedup();
        let wanted: HashSet<&String> = missing.iter().collect();
        self.coming.retain(|f, _| wanted.contains(f));
        self.store.offer(&mut self.shelf.files.lock());
        let from: Vec<u64> = if self.is_host() { self.conns.keys().copied().collect() } else { vec![0] };
        // whoever shared it surely has it
        let of: HashMap<String, u32> = if self.is_host() { self.bin.iter().map(|b| (b.file.clone(), b.who)).collect() } else { HashMap::new() };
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
            if go && busy < 6 {
                busy += 1;
                let mut from = from.clone();
                from.sort_by_key(|c| self.conns.get(c) != of.get(&f));
                self.net.get(&f, from);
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
            let label = d.project.track(track).map_or(String::new(), |t| t.name.clone());
            match self.store.sound(&b, &label) {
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

    /// Who has which plugins, without me.
    pub fn common(&self) -> super::common::Common {
        let me = self.me();
        super::common::Common { people: self.people.iter().filter(|p| p.id != me).map(|p| (p.id, (p.name.clone(), self.has.get(&p.id).cloned()))).collect(), strict: self.cfg.common_plugins }
    }

    /// Tell the others what is installed here, once that is known and whenever it changes.
    fn tell_plugins(&mut self) {
        if self.sync.is_none() || !crate::plugins::db::is_ready() {
            return;
        }
        if let Some(rx) = &self.listing {
            match rx.try_recv() {
                Ok(l) => {
                    self.listing = None;
                    self.tell(ToHost::Plugins(l));
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => self.listing = None,
                _ => {}
            }
            return;
        }
        let known = crate::plugins::db::known();
        if self.told.as_ref().is_some_and(|t| Arc::ptr_eq(t, &known)) {
            return;
        }
        self.told = Some(known.clone());
        let ((tx, rx), wake) = (channel(), self.cfg.wake.clone());
        std::thread::spawn(move || {
            let _ = tx.send(super::common::numbers_of(&known));
            wake();
        });
        self.listing = Some(rx);
    }

    fn show_face(&mut self) {
        // (the host may have forgotten these, too)
        self.told = None;
        if !self.cfg.face.is_empty() {
            let f = self.cfg.face.clone();
            self.tell(ToHost::Face(f));
        }
    }

    /// Take over what the settings say now, as far as a running session can.
    pub fn settings(&mut self, s: &crate::settings::Settings, face: String) {
        self.cfg.to_bin = s.multiplayer.to_bin;
        self.cfg.pointer = s.multiplayer.pointer;
        self.cfg.common_plugins = s.multiplayer.common_plugins;
        if self.cfg.face != face {
            self.cfg.face.clone_from(&face);
            if self.sync.is_some() {
                self.tell(ToHost::Face(face));
            }
        }
    }

    /// Put what the others shared into the project's own bin, under names one can read.
    fn fill_bin(&mut self, d: &mut DawState) {
        if !self.cfg.to_bin {
            return;
        }
        let me = self.me();
        let new: Vec<(String, String)> = self.bin.iter().filter(|b| b.who != me && !self.binned.contains(&b.file)).map(|b| (b.file.clone(), b.name.clone())).collect();
        for (file, name) in new {
            if self.store.file(&file).is_some() {
                self.into_bin(d, &file, &name);
            }
        }
    }

    fn into_bin(&mut self, d: &mut DawState, file: &str, name: &str) {
        let Some(path) = self.store.file(file) else { return };
        self.binned.insert(file.into());
        if crate::ui::daw::bin::is_media(&path) && !d.project.bin.iter().any(|b| b.path == path) {
            let id = d.project.new_id();
            d.project.bin.push(crate::daw::project::BinItem { id, name: name.into(), path, folder: SHARED.into() });
        }
    }

    /// The user adds something to the project's bin: everyone gets it, if that is on.
    fn send_adds(&mut self, d: &DawState) {
        let Some(seen) = &mut self.adds else { return };
        let mut new = Vec::new();
        for b in &d.project.bin {
            if seen.insert(b.id) && b.folder != SHARED && blobs::is_shareable(&b.path) {
                new.push(b.path.clone());
            }
        }
        if !new.is_empty() && !self.viewer() {
            let _ = self.share(&new);
        }
    }

    fn share_files(&mut self, d: &mut DawState) {
        let who = self.me();
        let mut ready = Vec::new();
        for p in std::mem::take(&mut self.sharing) {
            match self.store.share(&p) {
                None => self.sharing.push(p),
                Some(n) => match blobs::name_of(&n).map(String::from) {
                    Some(file) => {
                        let size = crate::platform::stat(&p).map(|m| m.len()).unwrap_or(0);
                        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                        if self.bin.iter().any(|b| b.file == file) {
                            d.status = Some(format!("{name} is in the session already"));
                        } else {
                            ready.push(BinFile { file, name, size, who });
                        }
                    }
                    None => {
                        let name = p.file_name().unwrap_or_default().to_string_lossy().into_owned();
                        let why = self.store.bad.get(&name).cloned().unwrap_or_else(|| "it can't be read".into());
                        d.status = Some(format!("{name} wasn't shared: {why}"));
                    }
                },
            }
        }
        if ready.len() + self.bin.len() > MAX_BIN {
            d.status = Some(format!("A session holds {MAX_BIN} files: the rest wasn't shared"));
        }
        // (once they are on offer, so that whoever asks right away gets them)
        if !ready.is_empty() {
            self.store.offer(&mut self.shelf.files.lock());
        }
        for l in ready.chunks(MAX_BATCH) {
            self.tell(ToHost::Bin(l.to_vec()));
        }
    }

    /// Keep the arrangement, and what plays, where the followed person is.
    fn go_along(&mut self, d: &mut DawState) {
        let Some(h) = self.follow.and_then(|w| self.here.get(&w)).cloned() else { return };
        let was = self.followed.replace((h.playing, h.beat));
        if was != self.followed {
            d.show_beat = Some(h.beat);
        }
        if !self.along || d.recording.is_some() {
            return;
        }
        let playing = d.engine.shared.is_playing();
        match (h.playing, was.map(|w| w.0)) {
            // they started, or jumped to another place
            (true, p) if p != Some(true) || (playing && was != self.followed && (d.position_beats() - h.beat).abs() > 2.0) => {
                d.seek_beat(h.beat);
                if !playing {
                    d.play();
                }
            }
            (false, Some(true)) if playing => {
                d.stop();
                d.seek_beat(h.beat);
            }
            (false, _) if !playing && was != self.followed => d.seek_beat(h.beat),
            _ => {}
        }
    }

    // ---- the song ----

    /// Look at the project, and send what I changed. False: not possible now.
    fn look_at(&mut self, d: &mut DawState, dragging: bool) -> Result<bool> {
        let t = Instant::now();
        let Some(raw) = shared::describe(d, &mut self.store, &mut self.mem, !dragging)? else { return Ok(false) };
        self.tell_names();
        self.looked = Instant::now();
        self.cost = t.elapsed();
        let Some(s) = &mut self.sync else { return Ok(false) };
        if let Some(song) = self.settle.take() {
            s.caught_up(song, raw);
            return Ok(true);
        }
        if let Some(m) = s.local(raw) {
            self.send_edit(d, m);
        }
        Ok(true)
    }

    /// What new files are called goes ahead of the edit they are in.
    fn tell_names(&mut self) {
        let l = self.store.new_labels();
        if !self.viewer() {
            l.chunks(MAX_BATCH).for_each(|l| self.tell(ToHost::Names(l.to_vec())));
        }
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
        if !s.behind() && !self.again {
            return Ok(());
        }
        let (new, old) = (s.shown().clone(), s.adopted().clone());
        // (all of it again, for plugins that may have their settings now)
        shared::adopt(d, &mut self.store, &mut self.mem, &new, Some(&old).filter(|_| !self.again))?;
        self.settle = Some(new);
        // (while that can't be looked at yet, a change of mine can't be told from it: then it
        // is put in once more, so that this project never differs from the song unnoticed)
        let seen = self.look_at(d, true)?;
        self.again = !seen && !self.late;
        self.late = !seen;
        Ok(())
    }

    /// A gesture is done.
    fn commit(&mut self, d: &mut DawState) -> Result<()> {
        if self.looked.elapsed().as_millis() < 40 || self.settle.is_some() || !self.look_at(d, false)? {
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
        if self.settle.is_some() || !self.look_at(d, false)? {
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
        self.tell_names();
        self.show_face();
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
        self.tell_plugins();
        self.send_invites();
        self.get_files();
        if shared::waiting(&d.project, &self.store) > 0 {
            shared::place_sounds(d, &mut self.store);
        }
        if self.sync.is_some() {
            let rest = if dragging { Duration::from_millis(100) } else { Duration::from_millis(if self.commit_due || self.settle.is_some() { 40 } else { 250 }) };
            let behind = !dragging && (self.again || self.sync.as_ref().is_some_and(|s| s.behind()));
            if (behind && self.settle.is_none()) || self.looked.elapsed() > rest.max(self.cost * 15) {
                let seen = self.look_at(d, dragging)?;
                if seen && self.commit_due && !dragging {
                    self.commit_due = false;
                    if let Some(s) = &mut self.sync {
                        s.commit();
                    }
                }
                self.deliver(d)?;
                // (never in the middle of someone's drag)
                if seen && !dragging && self.settle.is_none() {
                    self.catch_up(d)?;
                }
            }
            self.fill_bin(d);
            self.send_adds(d);
            self.go_along(d);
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
        let slow = !self.is_host() && self.net.way(0) == Some(Way::Nostr);
        // (all of it goes to everyone: the more there are, the less often)
        let rest = 100 * (self.people.len() / 8).max(1) as u128;
        if self.here_at.elapsed().as_millis() < if slow { rest.max(1500) } else { rest } {
            return;
        }
        let playing = d.engine.shared.is_playing();
        let mut clips: Vec<u64> = d.selected_clips();
        clips.truncate(64);
        let h = Here { beat: (d.position_beats() * 16.0).round() / 16.0, playing, track: d.selected_track, clips, at: self.pointer.filter(|_| self.cfg.pointer && !slow).map(|(b, t, y)| ((b * 16.0).round() / 16.0, t, (y * 20.0).round() / 20.0)), typing: self.typing.is_some_and(|t| t.elapsed().as_secs() < 4) };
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

fn clean_line(mut l: Line) -> Line {
    l.files.retain(|f| blobs::is_name(f));
    l.files.truncate(MAX_BATCH);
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

/// The kind of the message that takes invitations back (inside a wrap).
const OVER: u16 = 24245;

/// What takes invitations back: their secrets.
#[derive(serde::Serialize, serde::Deserialize)]
struct Over {
    over: Vec<String>,
}

/// Names an invitation without saying its secret.
pub fn invite_id(secret: &str) -> String {
    use sha2::{Digest, Sha256};
    blobs::hash_hex(&Sha256::digest(format!("karvus invitation {secret}"))[..16])
}

/// The invitations (by `invite_id`) that a message takes back.
pub fn open_over(keys: &Keys, ev: &nostr::Event) -> Result<Vec<String>> {
    let (_, _, text) = crypt::unwrap(keys, ev, OVER)?;
    // (whoever knows the secret of an invitation is who sent it, or who got it)
    Ok(serde_json::from_str::<Over>(&text)?.over.iter().take(1000).map(|s| invite_id(s)).collect())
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
            if let Some(id) = self.collab.as_ref().and_then(|c| c.invited.clone()).filter(|_| [ENDED, REMOVED].contains(&why.as_str())) {
                self.multi.ended.push(id);
            }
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
        if let Some(id) = c.invited.clone().filter(|_| c.sync.is_none() && !c.up) {
            self.multi.silent.insert(id);
        }
        c.take_back(None);
        let shelf = c.shelf.clone();
        let why = if why.is_empty() && c.is_host() { ENDED } else { why };
        c.net.end(why, false);
        shelf.clear_parts();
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
            let why = if c.is_host() { ENDED } else { "" };
            let t = Instant::now();
            let (n, told) = c.take_back(None);
            c.net.end(why, true);
            // (a moment for the relays to hear it)
            for _ in 0..n {
                let _ = told.recv_timeout(Duration::from_secs(3).saturating_sub(t.elapsed()));
            }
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
        Config { name: name.into(), relays: Relays::None, nostr: vec![relay.into()], max_file: 1 << 24, room: 1 << 26, ask_above: 1 << 23, face: String::new(), common_plugins: true, plugins: HashSet::new(), to_bin: true, pointer: true, wake: Arc::new(|| {}) }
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
        h.collab = Some(Box::new(Live::host(&h, hk, config("Host", &relay), dir.join("host/s")).unwrap()));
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
            g.collab = Some(Box::new(Live::join(inv, k.clone(), config(&format!("G{}", i + 1), &relay), dir.join(format!("g{i}/s"))).unwrap()));
            until(&mut [&mut h, &mut g], "a knock", |a| !a[0].collab.as_ref().unwrap().knocks.is_empty());
            assert!(!g.in_session(), "not before the host says yes");
            h.collab.as_mut().unwrap().answer(&k.pubkey_hex(), true).unwrap();
            until(&mut [&mut h, &mut g], "being let in", |a| a[1].in_session());
            out.push(g);
        }
        (h, out)
    }

    /// What people said (the chat holds more than that).
    pub fn said(d: &DawState) -> Vec<String> {
        d.collab.as_ref().unwrap().chat.iter().filter(|l| l.what == What::Said).map(|l| format!("{}: {}", l.name, l.text)).collect()
    }

    fn same(a: &[&mut DawState]) -> bool {
        let s = song(a[0]);
        a.iter().all(|d| {
            let c = d.collab.as_ref().unwrap();
            c.settle.is_none() && !c.again && !c.sync.as_ref().unwrap().behind() && song(d) == s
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
        until(&mut all, "edits", |x| same(x) && x.iter().all(|d| d.project.tracks[0].volume == 0.31 && d.project.tracks[1].name == "By post" && said(d).len() == 1));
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

    /// Settings for a plugin that is installed here wait for a yes, and go in after it.
    #[test]
    fn a_yes_to_a_plugin() {
        use crate::plugins::{missing::Missing, Format, PluginRef};
        let dir = scratch("live_yes");
        let r = PluginRef { format: Format::Vst3, path: "/x/Secret.vst3".into(), sub_id: Some("ABCD".into()), name: "Secret".into() };
        shared::tests::HERE.set(vec![r.clone()]);
        let (mut h, mut g) = session(&dir, &[Role::Editor]);
        let mut a = g.remove(0);
        let mut p = Missing::new(r.clone(), false);
        p.state = Some(b"from the host".to_vec());
        let id = h.project.new_id();
        h.project.tracks[0].fx.push(crate::daw::project::PluginSlot { id, plugin: crate::plugins::share(Box::new(p)), r, name: "Secret".into(), enabled: true, mix: 1.0, builtin: None, sidechain: None });
        let mut all = [&mut h, &mut a];
        let name = |d: &DawState| d.project.tracks[0].fx.last().unwrap().name.clone();
        until(&mut all, "the question", |x| same(x) && name(x[1]) == "Secret (not loaded)");
        assert_eq!(all[1].collab.as_ref().unwrap().plugins_asked(), ["Secret"]);
        assert!(all[0].collab.as_ref().unwrap().plugins_asked().is_empty(), "their own");
        assert_eq!(all[1].collab.as_mut().unwrap().allow_plugins(), ["VST3:ABCD"]);
        // (it was tried: there is no such file)
        until(&mut all, "the plugin", |x| same(x) && name(x[1]) == "Secret (not installed)");
        assert!(all[1].collab.as_ref().unwrap().plugins_asked().is_empty());
        assert_eq!(name(all[0]), "Secret");
        shared::tests::HERE.take();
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
        // the file came along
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
            said(d) == ["G2: the drop needs more kick"] && c.bin.len() == 1 && c.store.file(&c.bin[0].file).is_some()
        }));
        let c = all[2].collab.as_ref().unwrap();
        assert_eq!(c.store.file(&c.bin[0].file).unwrap(), dir.join("g1/s/kick.wav"));
        // everything that came has a name, the song's own files as well
        let there: Vec<String> = std::fs::read_dir(dir.join("g1/s")).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        assert!(!there.iter().any(|n| blobs::is_name(n) || n.starts_with("Shared")), "{there:?}");
        assert_eq!((all[0].collab.as_ref().unwrap().unread, c.unread), (1, 0));

        // it is in the project bins of the others, once, and taken out it stays out
        let theirs = |d: &DawState| d.project.bin.iter().filter(|b| b.folder == SHARED).count();
        until(&mut all, "the project bins", |x| theirs(x[0]) == 1 && theirs(x[2]) == 1);
        assert_eq!((theirs(all[1]), all[0].project.bin.last().unwrap().name.as_str()), (0, "kick.wav"));
        all[0].project.bin.retain(|b| b.folder != SHARED);
        let t = Instant::now();
        until(&mut all, "a while", |_| t.elapsed().as_millis() > 300);
        assert_eq!(theirs(all[0]), 0);
        // what is added to a project bin is shared, once that is on
        let snare = dir.join("snare.wav");
        crate::audio::save_wav(&snare, &crate::daw::file::shared::tests::tone(200.0, 9000), crate::audio::WavFormat::Pcm16, &Default::default()).unwrap();
        let mut c = all[1].collab.take().unwrap();
        c.share_adds(all[1], true);
        all[1].collab = Some(c);
        let id = all[1].project.new_id();
        all[1].project.bin.push(crate::daw::project::BinItem { id, name: "snare.wav".into(), path: snare.clone(), folder: String::new() });
        until(&mut all, "an addition", |x| x[2].project.bin.iter().any(|b| b.name == "snare.wav" && b.path.exists()));
        assert!(all[1].collab.as_ref().unwrap().is_shared(&snare));

        // plugins that someone doesn't have aren't added, unless that is wanted
        all[2].collab.as_mut().unwrap().tell(ToHost::Plugins(Vec::new()));
        all[1].collab.as_mut().unwrap().tell(ToHost::Plugins(vec![1, 2]));
        until(&mut all, "lists of plugins", |x| [(0, 2), (1, 1), (2, 1)].iter().all(|(i, n)| x[*i].collab.as_ref().unwrap().has.len() == *n));
        let r = crate::plugins::PluginRef { format: crate::plugins::Format::Clap, path: "/nowhere/x.clap".into(), sub_id: Some("x".into()), name: "X".into() };
        let why = all[0].load_plugin(&r).err().unwrap();
        assert!(why.starts_with("G1 and G2 don't have it"), "{why}");
        all[0].collab.as_mut().unwrap().cfg.common_plugins = false;
        assert!(!all[0].load_plugin(&r).err().unwrap().contains("have it"));

        // the viewer follows the guest: to their place, and when they play
        let who = all[1].collab.as_ref().unwrap().me();
        all[2].collab.as_mut().unwrap().follow(Some(who), true);
        all[1].seek_beat(9.0);
        until(&mut all, "following", |x| (x[2].position_beats() - 9.0).abs() < 0.1);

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

    /// Relays keep invitations for a day: what comes after the end of a session says that they
    /// are over, to those they were for.
    #[test]
    fn invitations_are_taken_back() {
        let dir = scratch("live_over");
        let relay = local_relay();
        let [host, mika, kim] = [(); 3].map(|()| Arc::new(Keys::generate().unwrap()));
        let mut h = DawState::new();
        h.collab = Some(Box::new(Live::host(&h, host, config("Host", &relay), dir.join("s")).unwrap()));
        until(&mut [&mut h], "hosting", |a| a[0].in_session());
        let c = h.collab.as_mut().unwrap();
        // (Mika isn't on the host's relays: where they are found came with their address)
        let far = local_relay();
        c.invite_person(nostr::person::Person { key: mika.pubkey_hex(), relays: vec![far.clone()] }, Role::Editor).unwrap();
        c.invite(&kim.npub(), Role::Editor).unwrap();
        c.started -= Duration::from_secs(60);
        // what someone's relays have for them: invitations, and which are over
        let read = |relay: &String, k: &Arc<Keys>, over: usize| {
            let (inbox, t) = (relay::Inbox::start(k.clone(), std::slice::from_ref(relay)), Instant::now());
            let (mut open, mut gone) = (Vec::new(), Vec::new());
            while open.is_empty() || gone.len() < over {
                assert!(t.elapsed().as_secs() < 20, "{} and {}", open.len(), gone.len());
                let Ok(e) = inbox.rx.recv_timeout(Duration::from_millis(100)) else { continue };
                match open_invite(k, &e) {
                    Ok((_, i)) => open.push(invite_id(&i.secret)),
                    Err(_) => gone.extend(open_over(k, &e).unwrap()),
                }
            }
            (open, gone)
        };
        let t = Instant::now();
        until(&mut [&mut h], "sending", |_| t.elapsed().as_millis() > 1500);
        assert!(read(&far, &mika, 0).1.is_empty());
        // one is put off the list, then the session ends (nobody ever joined)
        let (n, told) = h.collab.as_ref().unwrap().take_back(Some(&mika.pubkey_hex()));
        assert_eq!(n, 2);
        (0..n).for_each(|_| told.recv_timeout(Duration::from_secs(10)).unwrap());
        let (open, gone) = read(&far, &mika, 1);
        assert_eq!(open, gone);
        assert!(read(&relay, &kim, 0).1.is_empty());
        h.quit_session();
        let (open, gone) = read(&relay, &kim, 1);
        assert_eq!(open, gone);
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
