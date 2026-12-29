//! The rules of a session, without a network: `Host` puts everyone's edits in order and says
//! who may do what; `Sync` is one person's side: what the host has confirmed, their own edits
//! on the way, and what they can undo.

use super::proto::*;
use super::tree::{self, Node, Op, Undo};
use anyhow::{bail, Result};
use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::Instant;

/// Says whether a song can be opened by everyone (new, and the one before that could).
pub type Check = fn(&Arc<Node>, Option<&Arc<Node>>) -> Result<()>;

const MAX_UNDO: usize = 100;
/// Most a shared song may hold, as it is sent.
const MAX_SONG: usize = 100 << 20;

/// So many at once, and so many a second after that.
#[derive(Clone, Debug)]
pub struct Limit {
    left: f64,
    most: f64,
    per_sec: f64,
    at: Instant,
}

impl Limit {
    pub fn new(most: f64, per_sec: f64) -> Self {
        Self { left: most, most, per_sec, at: Instant::now() }
    }
    pub fn take(&mut self) -> bool {
        self.take_at(Instant::now())
    }
    fn take_at(&mut self, now: Instant) -> bool {
        self.left = (self.left + now.saturating_duration_since(self.at).as_secs_f64() * self.per_sec).min(self.most);
        self.at = now;
        let ok = self.left >= 1.0;
        if ok {
            self.left -= 1.0;
        }
        ok
    }
}

pub struct Guest {
    pub person: Person,
    pub here: Here,
    edits: Limit,
    chat: Limit,
    moves: Limit,
    other: Limit,
    /// The last of their edits that was looked at.
    last: u64,
}

/// Someone who was here before: they keep their number, so their files and colour stay theirs.
struct Past {
    id: u32,
    last: u64,
}

/// To whom an answer goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum To {
    All,
    But(u32),
    One(u32),
}

pub struct Host {
    pub title: String,
    pub song: Arc<Node>,
    pub seq: u64,
    pub me: Person,
    pub guests: BTreeMap<u32, Guest>,
    /// Where the host is.
    pub here: Here,
    pub chat: VecDeque<Line>,
    lines: u64,
    /// Pictures of people (base64, checked).
    faces: BTreeMap<u32, String>,
    /// The plugins each has.
    plugins: BTreeMap<u32, Vec<u64>>,
    past: BTreeMap<String, Past>,
    pub bin: Vec<BinFile>,
    /// What files are called, for those who get them.
    names: BTreeMap<String, String>,
    pub folders: Vec<Folder>,
    pub rendered: Vec<Rendered>,
    pub max_file: u64,
    check: Check,
    next_person: u32,
    next_range: u64,
    size: usize,
    /// What is to be sent.
    pub out: Vec<(To, ToGuest)>,
    /// Which edit the hash last sent was of.
    hashed: u64,
}

impl Host {
    pub fn new(title: String, song: Arc<Node>, me: Person, first_range: u64, max_file: u64, check: Check) -> Result<Self> {
        check(&song, None)?;
        let size = serde_json::to_vec(&song)?.len();
        if size > MAX_SONG {
            bail!("the song is too large to share");
        }
        Ok(Self { title, song, seq: 0, me, guests: BTreeMap::new(), here: Here::default(), chat: VecDeque::new(), lines: 0, faces: BTreeMap::new(), plugins: BTreeMap::new(), past: BTreeMap::new(), bin: Vec::new(), names: BTreeMap::new(), folders: Vec::new(), rendered: Vec::new(), max_file, check, next_person: 1, next_range: first_range + 1, size, out: Vec::new(), hashed: 0 })
    }

    pub fn people(&self) -> Vec<Person> {
        std::iter::once(&self.me).chain(self.guests.values().map(|g| &g.person)).cloned().collect()
    }

    fn name(&self, who: u32) -> String {
        if who == 0 { self.me.name.clone() } else { self.guests.get(&who).map(|g| g.person.name.clone()).unwrap_or_default() }
    }

    /// Someone the host has said yes to. Returns their number.
    pub fn join(&mut self, name: &str, npub: &str, role: Role) -> Result<u32> {
        let (id, last) = match self.past.get(npub) {
            Some(p) if !self.guests.contains_key(&p.id) => (p.id, p.last),
            _ => {
                self.next_person += 1;
                (self.next_person - 1, 0)
            }
        };
        self.past.insert(npub.into(), Past { id, last });
        let person = Person { id, name: clean_name(name), npub: npub.into(), role };
        self.guests.insert(id, Guest { person, here: Here::default(), edits: Limit::new(200.0, 40.0), chat: Limit::new(10.0, 0.5), moves: Limit::new(60.0, 30.0), other: Limit::new(100.0, 5.0), last });
        let range = self.next_range;
        self.next_range += 1;
        // (first, as the song's files get their places here when it is opened)
        let names: Vec<_> = self.names.iter().map(|(f, n)| (f.clone(), n.clone())).collect();
        self.out.push((To::One(id), ToGuest::Names(names)));
        self.out.push((To::One(id), ToGuest::Welcome { you: id, range, title: self.title.clone(), seq: self.seq, song: self.song.clone(), chat: self.chat.iter().cloned().collect(), max_file: self.max_file, last }));
        self.out.push((To::One(id), ToGuest::Bin(self.bin.clone())));
        self.out.push((To::One(id), ToGuest::Folders(self.folders.clone())));
        self.out.push((To::One(id), ToGuest::Rendered(self.rendered.clone())));
        self.out.push((To::All, ToGuest::People(self.people())));
        // where everyone is, and what they look like
        self.out.push((To::One(id), ToGuest::Here { who: 0, here: self.here.clone() }));
        for (w, g) in self.guests.iter().filter(|(w, _)| **w != id) {
            self.out.push((To::One(id), ToGuest::Here { who: *w, here: g.here.clone() }));
        }
        let there: Vec<u32> = self.people().iter().map(|p| p.id).collect();
        for (w, f) in self.faces.iter().filter(|(w, _)| there.contains(w)) {
            self.out.push((To::One(id), ToGuest::Face { who: *w, face: f.clone() }));
        }
        for (w, l) in &self.plugins {
            self.out.push((To::One(id), ToGuest::Plugins { who: *w, list: l.clone() }));
        }
        self.note(id, What::Came, Vec::new());
        Ok(id)
    }

    /// Someone is gone, by themselves or put out (then with what they shared).
    pub fn leave(&mut self, who: u32) {
        // (while their name is still known)
        if self.guests.contains_key(&who) {
            self.note(who, What::Went, Vec::new());
        }
        if let Some(g) = self.guests.remove(&who) {
            if let Some(p) = self.past.get_mut(&g.person.npub) {
                p.last = g.last;
            }
            self.folders.retain(|f| f.who != who);
            self.plugins.remove(&who);
            self.out.push((To::All, ToGuest::People(self.people())));
            self.out.push((To::All, ToGuest::Folders(self.folders.clone())));
        }
    }

    pub fn set_role(&mut self, who: u32, role: Role) {
        if let Some(g) = self.guests.get_mut(&who) {
            g.person.role = role;
            self.out.push((To::All, ToGuest::People(self.people())));
        }
    }

    /// An edit's turn. What comes of it goes to everyone, its maker too.
    pub fn edit(&mut self, by: u32, n: u64, ops: Vec<Op>) -> Result<()> {
        if ops.len() > MAX_OPS {
            bail!("too much at once");
        }
        if !ops.iter().all(tree::fits) {
            bail!("it goes too deep");
        }
        let mut new = self.song.clone();
        let done: Vec<Op> = ops.into_iter().filter(|o| tree::apply(&mut new, o).is_some()).collect();
        if !done.is_empty() {
            (self.check)(&new, Some(&self.song))?;
            self.size += serde_json::to_vec(&done)?.len();
            if self.size > MAX_SONG {
                self.size = serde_json::to_vec(&new)?.len();
                if self.size > MAX_SONG {
                    self.size = serde_json::to_vec(&self.song)?.len();
                    bail!("the song is too large to share");
                }
            }
            self.song = new;
        }
        self.seq += 1;
        self.out.push((To::All, ToGuest::Edits { seq: self.seq, by, n, ops: done }));
        Ok(())
    }

    pub fn say(&mut self, who: u32, text: &str, now: u64) -> bool {
        let text = clean_text(text, MAX_CHAT);
        if text.is_empty() {
            return false;
        }
        self.line(Line { n: 0, what: What::Said, files: Vec::new(), who, name: self.name(who), at: now, text });
        true
    }

    fn line(&mut self, mut l: Line) {
        if l.n == 0 {
            self.lines += 1;
            l.n = self.lines;
            self.chat.push_back(l.clone());
            if self.chat.len() > KEEP_CHAT {
                self.chat.pop_front();
            }
        } else if let Some(x) = self.chat.back_mut() {
            *x = l.clone();
        }
        self.out.push((To::All, ToGuest::Chat(l)));
    }

    /// Something that happened, into the chat. What belongs to the last line goes there, so a
    /// hundred files, or a connection that comes and goes, don't push the words out.
    fn note(&mut self, who: u32, what: What, mut files: Vec<String>) {
        let now = crate::nostr::now();
        let mut n = 0;
        if let Some(b) = self.chat.back().filter(|b| b.who == who && b.what != What::Said && now.saturating_sub(b.at) < 120) {
            let both = [b.what, what];
            if both == [What::Files; 2] && b.files.len() + files.len() <= MAX_BATCH {
                files.splice(0..0, b.files.iter().cloned());
                n = b.n;
            } else if !both.contains(&What::Files) {
                n = b.n;
            }
        }
        self.line(Line { n, what, files, who, name: self.name(who), at: now, text: String::new() });
    }

    pub fn set_face(&mut self, who: u32, f: String) {
        let f = if face(&f).is_some() { f } else { String::new() };
        if self.faces.get(&who).map_or("", |f| f) == f {
            return;
        }
        self.faces.insert(who, f.clone());
        self.out.push((To::All, ToGuest::Face { who, face: f }));
    }

    pub fn set_plugins(&mut self, who: u32, mut list: Vec<u64>) {
        list.truncate(super::common::MAX_PLUGINS);
        self.out.push((To::But(who), ToGuest::Plugins { who, list: list.clone() }));
        self.plugins.insert(who, list);
    }

    pub fn add_files(&mut self, who: u32, list: Vec<BinFile>) {
        let mut new = Vec::new();
        for f in list.into_iter().take(MAX_BATCH) {
            if !super::blobs::is_name(&f.file) || f.size > self.max_file || self.bin.len() >= MAX_BIN || self.bin.iter().any(|b| b.file == f.file) {
                continue;
            }
            new.push(f.file.clone());
            // (two different files of one name can be told apart)
            let name = clean_text(&super::blobs::plain(&f.name), 80);
            let name = super::blobs::unique(&name, |n| self.bin.iter().any(|b| b.name.to_lowercase() == n.to_lowercase()));
            self.bin.push(BinFile { name, who, ..f });
        }
        if !new.is_empty() {
            self.out.push((To::All, ToGuest::Bin(self.bin.clone())));
            self.note(who, What::Files, new);
        }
    }

    /// The first name of each file counts.
    pub fn add_names(&mut self, who: u32, list: Vec<(String, String)>) {
        let mut new = Vec::new();
        for (f, n) in list.into_iter().take(MAX_BATCH) {
            let n = clean_text(&super::blobs::plain(&n), 80);
            if super::blobs::is_name(&f) && !n.is_empty() && self.names.len() < MAX_NAMES && !self.names.contains_key(&f) {
                self.names.insert(f.clone(), n.clone());
                new.push((f, n));
            }
        }
        if !new.is_empty() {
            self.out.push((To::But(who), ToGuest::Names(new)));
        }
    }

    /// Take a file off the bin: whoever put it there, or the host.
    pub fn remove_file(&mut self, who: u32, file: &str) {
        let n = self.bin.len();
        self.bin.retain(|b| b.file != file || (who != 0 && b.who != who));
        if self.bin.len() != n {
            self.out.push((To::All, ToGuest::Bin(self.bin.clone())));
        }
    }

    /// The newest of each track counts.
    pub fn add_rendered(&mut self, who: u32, r: Rendered) {
        self.rendered.retain(|x| x.track != r.track);
        if super::blobs::is_name(&r.file) && self.rendered.len() < 200 {
            self.rendered.push(Rendered { who, ..r });
            self.out.push((To::All, ToGuest::Rendered(self.rendered.clone())));
        }
    }

    pub fn set_folders(&mut self, who: u32, list: Vec<Folder>) {
        self.folders.retain(|f| f.who != who);
        self.folders.extend(list.into_iter().take(20).map(|f| Folder { who, id: f.id, name: clean_name(&f.name) }));
        self.out.push((To::All, ToGuest::Folders(self.folders.clone())));
    }

    /// Something a guest said. Err: they broke the rules, and the connection ends.
    pub fn hear(&mut self, who: u32, m: ToHost, now: u64) -> Result<()> {
        let g = match self.guests.get_mut(&who) {
            Some(g) => g,
            None => bail!("not in the session"),
        };
        match m {
            ToHost::Hello { .. } => bail!("said hello twice"),
            ToHost::Edit { n, ops } => {
                if !g.edits.take() {
                    bail!("too many edits");
                }
                // (sent again after a dropout, though it did arrive)
                if n <= g.last {
                    return Ok(());
                }
                g.last = n;
                let r = if g.person.role == Role::Viewer { Err(anyhow::anyhow!("you are here as a viewer")) } else { self.edit(who, n, ops) };
                if let Err(e) = r {
                    self.out.push((To::One(who), ToGuest::Refused { n, why: format!("{e:#}").chars().take(200).collect() }));
                }
            }
            ToHost::Here(h) => {
                if g.moves.take() {
                    g.here = h.clean();
                    let here = g.here.clone();
                    self.out.push((To::But(who), ToGuest::Here { who, here }));
                }
            }
            ToHost::Say(t) => {
                if g.chat.take() {
                    self.say(who, &t, now);
                }
            }
            ToHost::Again => {
                if !g.other.take() {
                    bail!("asked for the song too often");
                }
                self.out.push((To::One(who), ToGuest::Song { seq: self.seq, song: self.song.clone() }));
            }
            ToHost::Bin(f) => {
                if !g.other.take() {
                    bail!("too many files at once");
                }
                if g.person.role == Role::Editor {
                    self.add_files(who, f);
                }
            }
            ToHost::Unbin(f) => self.remove_file(who, &f),
            ToHost::Names(l) => {
                if !g.other.take() {
                    bail!("too many names at once");
                }
                if g.person.role == Role::Editor {
                    self.add_names(who, l);
                }
            }
            ToHost::Plugins(l) => {
                if !g.other.take() {
                    bail!("too many lists of plugins");
                }
                self.set_plugins(who, l);
            }
            ToHost::Face(f) => {
                if !g.other.take() {
                    bail!("too many pictures");
                }
                self.set_face(who, f);
            }
            ToHost::Rendered(r) => {
                if !g.other.take() {
                    bail!("too many files at once");
                }
                if g.person.role == Role::Editor {
                    self.add_rendered(who, r);
                }
            }
            ToHost::Folders(l) => {
                if !g.other.take() {
                    bail!("too many changes");
                }
                // (a viewer can still take theirs back)
                let l = if g.person.role == Role::Editor { l } else { Vec::new() };
                self.set_folders(who, l);
            }
        }
        Ok(())
    }

    /// Now and then: let everyone compare their song with this one.
    pub fn compare(&mut self) {
        if self.hashed != self.seq && !self.guests.is_empty() {
            self.hashed = self.seq;
            self.out.push((To::All, ToGuest::Hash { seq: self.seq, hash: super::blobs::hash_hex(tree::hash(&self.song)) }));
        }
    }
}

/// One person's side.
pub struct Sync {
    pub me: u32,
    pub role: Role,
    /// The song as the host has it.
    confirmed: Arc<Node>,
    pub seq: u64,
    /// My edits it hasn't confirmed.
    pending: VecDeque<(u64, Vec<Op>)>,
    /// The song with them: what the project should be.
    shown: Arc<Node>,
    /// What the project was made from, and changed by me since.
    adopted: Arc<Node>,
    /// What the project looked like the last time (None: look before anything else).
    base: Option<Arc<Node>>,
    n: u64,
    /// The step being made, and those that can be undone and redone.
    step: Vec<Undo>,
    undo: Vec<Vec<Undo>>,
    redo: Vec<Vec<Undo>>,
}

impl Sync {
    /// `song` is what the project will be made from (a guest), or was described as (the host).
    pub fn new(me: u32, role: Role, seq: u64, song: Arc<Node>, base: Option<Arc<Node>>) -> Self {
        Self { me, role, confirmed: song.clone(), seq, pending: VecDeque::new(), shown: song.clone(), adopted: song, base, n: 0, step: Vec::new(), undo: Vec::new(), redo: Vec::new() }
    }

    pub fn shown(&self) -> &Arc<Node> {
        &self.shown
    }
    pub fn adopted(&self) -> &Arc<Node> {
        &self.adopted
    }

    /// The project has to change to be the song again.
    pub fn behind(&self) -> bool {
        !tree::same(&self.adopted, &self.shown)
    }

    /// The project was made what `song` says (what `shown` was then: more may have come in
    /// since), and looks like `raw` now.
    pub fn caught_up(&mut self, song: Arc<Node>, raw: Node) {
        self.base = Some(tree::align(&song, Arc::new(raw)));
        self.adopted = song;
    }

    /// The project looks like `raw`: what I changed since the last time, to be sent.
    pub fn local(&mut self, raw: Node) -> Option<ToHost> {
        let Some(base) = &self.base else {
            self.base = Some(tree::align(&self.shown, Arc::new(raw)));
            return None;
        };
        let now = tree::align(base, Arc::new(raw));
        let ops = tree::diff(base, &now);
        self.base = Some(now);
        if ops.is_empty() {
            return None;
        }
        ops.iter().for_each(|o| {
            tree::apply(&mut self.adopted, o);
        });
        if self.role == Role::Viewer {
            // (the project goes back to what the song says)
            return None;
        }
        self.redo.clear();
        self.send(ops, true)
    }

    fn send(&mut self, ops: Vec<Op>, step: bool) -> Option<ToHost> {
        let mut done = Vec::new();
        for o in ops {
            if let Some(u) = tree::apply(&mut self.shown, &o) {
                done.push(o);
                if step {
                    self.step.push(u);
                }
            }
        }
        if done.is_empty() {
            return None;
        }
        self.n += 1;
        self.pending.push_back((self.n, done.clone()));
        Some(ToHost::Edit { n: self.n, ops: done })
    }

    /// A gesture is done: what it changed is one step to undo.
    pub fn commit(&mut self) {
        if !self.step.is_empty() {
            self.undo.push(std::mem::take(&mut self.step));
            if self.undo.len() > MAX_UNDO {
                self.undo.remove(0);
            }
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty() || !self.step.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// Take back my last step (`redo`: do it again), as far as nobody has changed it since.
    pub fn undo(&mut self, redo: bool) -> Option<ToHost> {
        self.commit();
        while let Some(s) = if redo { self.redo.pop() } else { self.undo.pop() } {
            let ops = tree::undo(&self.shown, &s);
            if ops.is_empty() {
                continue;
            }
            let m = self.send(ops, true);
            let back = std::mem::take(&mut self.step);
            if redo { &mut self.undo } else { &mut self.redo }.push(back);
            return m;
        }
        None
    }

    fn replay(&mut self) {
        self.shown = self.confirmed.clone();
        for (_, ops) in &self.pending {
            for o in ops {
                tree::apply(&mut self.shown, o);
            }
        }
    }

    pub fn edits(&mut self, seq: u64, by: u32, n: u64, ops: &[Op]) -> Result<()> {
        if seq != self.seq + 1 {
            bail!("an edit is missing");
        }
        if !ops.iter().all(tree::fits) {
            bail!("it goes too deep");
        }
        self.seq = seq;
        for o in ops {
            tree::apply(&mut self.confirmed, o);
        }
        if by == self.me {
            self.pending.retain(|p| p.0 != n);
        }
        self.replay();
        Ok(())
    }

    pub fn refused(&mut self, n: u64) {
        self.pending.retain(|p| p.0 != n);
        self.replay();
    }

    /// The whole song again. My edits on the way are kept (and sent again after a new start).
    pub fn restart(&mut self, seq: u64, song: Arc<Node>) {
        self.seq = seq;
        self.confirmed = song;
        self.replay();
    }

    /// The host has looked at my edits up to number `last`: they needn't be sent again.
    pub fn seen(&mut self, last: u64) {
        self.pending.retain(|p| p.0 > last);
        self.n = self.n.max(last);
    }

    pub fn unsent(&self) -> Vec<ToHost> {
        self.pending.iter().map(|(n, ops)| ToHost::Edit { n: *n, ops: ops.clone() }).collect()
    }

    /// Is my song the host's? (None: can't be compared now.)
    pub fn matches(&self, seq: u64, hash: &str) -> Option<bool> {
        (seq == self.seq).then(|| super::blobs::hash_hex(tree::hash(&self.confirmed)) == hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::tree::tests::{tree as t, Rng};
    use serde_json::{json, Value};

    fn any(_: &Arc<Node>, _: Option<&Arc<Node>>) -> Result<()> {
        Ok(())
    }
    fn small(n: &Arc<Node>, _: Option<&Arc<Node>>) -> Result<()> {
        if n.to_json()["x"].as_i64().is_some_and(|x| x > 100) { bail!("too big") } else { Ok(()) }
    }

    fn host(v: Value, check: Check) -> Host {
        Host::new("s".into(), t(v), Person { id: 0, name: "Host".into(), npub: "h".into(), role: Role::Editor }, 5, 1 << 30, check).unwrap()
    }

    /// A person with a "project": plain JSON.
    struct P {
        s: Sync,
        doc: Value,
        next: u64,
        inbox: VecDeque<ToGuest>,
        up: VecDeque<ToHost>,
    }

    impl P {
        fn look(&mut self) {
            let m = self.s.local(Node::from_json(self.doc.clone()));
            self.up.extend(m);
        }
        fn adopt(&mut self) {
            if self.s.behind() {
                let song = self.s.shown().clone();
                self.doc = song.to_json();
                self.s.caught_up(song, Node::from_json(self.doc.clone()));
            }
        }
        fn hear(&mut self) {
            match self.inbox.pop_front() {
                Some(ToGuest::Edits { seq, by, n, ops }) => self.s.edits(seq, by, n, &ops).unwrap(),
                Some(ToGuest::Refused { n, .. }) => self.s.refused(n),
                Some(ToGuest::Hash { seq, hash }) => assert_ne!(self.s.matches(seq, &hash), Some(false)),
                _ => {}
            }
        }
    }

    fn join(h: &mut Host, role: Role) -> P {
        let id = h.join("x", "npub", role).unwrap();
        let ToGuest::Welcome { you, range, seq, song, .. } = h.out.iter().find(|(to, m)| *to == To::One(id) && matches!(m, ToGuest::Welcome { .. })).unwrap().1.clone() else { panic!() };
        let doc = song.to_json();
        h.out.clear();
        P { s: Sync::new(you, role, seq, song.clone(), Some(song)), doc, next: range << 40, inbox: VecDeque::new(), up: VecDeque::new() }
    }

    fn deliver(h: &mut Host, ps: &mut [P]) {
        for (to, m) in std::mem::take(&mut h.out) {
            for p in ps.iter_mut() {
                if match to { To::All => true, To::One(i) => i == p.s.me, To::But(i) => i != p.s.me } {
                    p.inbox.push_back(m.clone());
                }
            }
        }
    }

    #[test]
    fn everyone_ends_with_the_same_song() {
        for seed in 1..60u64 {
            let mut r = Rng(seed * 7919);
            let mut h = host(json!({"x": 0, "l": [{"id": 1, "v": 1, "c": []}, {"id": 2, "v": 2, "c": [{"id": 3, "v": 0}]}]}), any);
            let mut ps: Vec<P> = (0..3).map(|_| join(&mut h, Role::Editor)).collect();
            for step in 0..300 {
                let i = r.below(3);
                let p = &mut ps[i];
                match r.below(12) {
                    0 => p.doc["x"] = json!(r.below(50)),
                    k @ 1..=5 => {
                        let l = p.doc["l"].as_array_mut().unwrap();
                        let at = r.below(l.len() + 1);
                        match k {
                            1 => {
                                p.next += 1;
                                l.insert(at, json!({"id": p.next, "v": 0, "c": []}));
                            }
                            2 if at < l.len() => {
                                l.remove(at);
                            }
                            3 if at < l.len() => {
                                let x = l.remove(at);
                                let to = r.below(l.len() + 1);
                                l.insert(to, x);
                            }
                            4 if at < l.len() => l[at]["v"] = json!(step),
                            5 if at < l.len() => {
                                p.next += 1;
                                l[at]["c"].as_array_mut().unwrap().push(json!({"id": p.next, "v": 1}));
                            }
                            _ => {}
                        }
                    }
                    6 => {
                        p.s.commit();
                        let m = p.s.undo(r.below(3) == 0);
                        p.up.extend(m);
                        p.adopt();
                    }
                    7 | 8 => p.hear(),
                    9 => {
                        p.look();
                        p.adopt();
                    }
                    _ => {
                        if let Some(m) = p.up.pop_front() {
                            h.guests.get_mut(&(i as u32 + 1)).unwrap().edits = Limit::new(10.0, 1.0);
                            h.hear(i as u32 + 1, m, 0).unwrap();
                            deliver(&mut h, &mut ps);
                        }
                    }
                }
                ps[i].look();
            }
            for _ in 0..3 {
                for i in 0..3 {
                    ps[i].look();
                    while let Some(m) = ps[i].up.pop_front() {
                        h.guests.get_mut(&(i as u32 + 1)).unwrap().edits = Limit::new(10.0, 1.0);
                        h.hear(i as u32 + 1, m, 0).unwrap();
                    }
                }
                h.compare();
                deliver(&mut h, &mut ps);
                for p in &mut ps {
                    while !p.inbox.is_empty() {
                        p.hear();
                    }
                    p.adopt();
                }
            }
            for p in &ps {
                assert_eq!(p.doc, h.song.to_json(), "seed {seed}");
                assert!(p.s.pending.is_empty());
            }
        }
    }

    #[test]
    fn viewers_and_bad_edits_go_back() {
        let mut h = host(json!({"x": 1}), small);
        let mut ps = vec![join(&mut h, Role::Viewer), join(&mut h, Role::Editor)];
        ps[0].doc["x"] = json!(5);
        ps[0].look();
        assert!(ps[0].up.is_empty() && ps[0].s.behind());
        ps[0].adopt();
        assert_eq!(ps[0].doc["x"], 1);
        // a viewer who sends one anyway
        let op = Op::Put { p: vec![tree::Key::Field("x".into())], v: t(json!(7)), at: None };
        h.hear(1, ToHost::Edit { n: 1, ops: vec![op] }, 0).unwrap();
        assert!(matches!(h.out.last(), Some((To::One(1), ToGuest::Refused { .. }))));
        // nor files, folders or renders
        let file = format!("{}.wav", "a".repeat(64));
        for who in [1, 2] {
            h.hear(who, ToHost::Bin(vec![BinFile { file: file.clone(), name: "x.wav".into(), size: 1, who }]), 0).unwrap();
            h.hear(who, ToHost::Folders(vec![Folder { who, id: 1, name: "x".into() }]), 0).unwrap();
            h.hear(who, ToHost::Rendered(Rendered { track: 1, file: file.clone(), who }), 0).unwrap();
            assert_eq!([h.bin.len(), h.folders.len(), h.rendered.len()], [who as usize - 1; 3]);
        }
        ps[1].doc["x"] = json!(500);
        ps[1].look();
        let m = ps[1].up.pop_front().unwrap();
        h.hear(2, m, 0).unwrap();
        deliver(&mut h, &mut ps);
        while !ps[1].inbox.is_empty() {
            ps[1].hear();
        }
        ps[1].adopt();
        assert_eq!((ps[1].doc["x"].clone(), h.song.to_json()["x"].clone()), (json!(1), json!(1)));
    }

    #[test]
    fn limits_hold() {
        let mut h = host(json!({}), any);
        h.join("a", "n", Role::Editor).unwrap();
        for _ in 0..200 {
            h.hear(1, ToHost::Say("hi".into()), 0).unwrap();
        }
        assert!(h.chat.len() <= 11, "{}", h.chat.len());
        let e = (0..2000).find_map(|n| h.hear(1, ToHost::Edit { n, ops: vec![] }, 0).err());
        assert!(e.is_some());
        assert!(h.hear(9, ToHost::Again, 0).is_err(), "someone who isn't there");
        // as many people as like to come
        for i in 0..150 {
            h.join("b", &format!("n{i}"), Role::Editor).unwrap();
        }
        assert_eq!(h.people().len(), 152);
        for i in 0..KEEP_CHAT * 2 {
            h.say(0, &format!("{i}"), 0);
        }
        assert_eq!(h.chat.len(), KEEP_CHAT);
        h.add_files(1, vec![BinFile { file: "../x.wav".into(), name: "x".into(), size: 1, who: 0 }]);
        assert!(h.bin.is_empty());
        // different files of one name
        let file = |c: &str| format!("{}.wav", c.repeat(64));
        h.add_files(1, ["a", "b", "c"].map(|c| BinFile { file: file(c), name: if c == "b" { "Kick.wav" } else { "kick.wav" }.into(), size: 1, who: 0 }).to_vec());
        assert_eq!(h.bin.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(), ["kick.wav", "Kick (2).wav", "kick (3).wav"]);
        h.out.clear();
        h.add_names(1, vec![(file("a"), "../snare".into()), (file("a"), "again".into()), ("../x.wav".into(), "x".into())]);
        assert!(matches!(&h.out[..], [(To::But(1), ToGuest::Names(l))] if *l == [(file("a"), "snare".to_string())]), "{:?}", h.out);
    }

    #[test]
    fn chat_is_plain_text_by_who_sent_it() {
        let mut h = host(json!({}), any);
        h.join("Mika\u{202E}\n", "n", Role::Viewer).unwrap();
        h.hear(1, ToHost::Say(format!("  a\u{202E}b\u{0}\u{1b}[31mc\nd{}", "x".repeat(5000))), 7).unwrap();
        let l = h.chat.iter().find(|l| l.what == What::Said).unwrap();
        assert_eq!((l.who, l.name.as_str(), l.at, l.text.chars().count()), (1, "Mika", 7, MAX_CHAT));
        assert!(l.text.starts_with("ab[31mc\nd"));
        assert!(!h.say(1, " \n\u{200B} ", 0), "nothing to say");
    }

    /// Many files are one line, and so is a connection that comes and goes.
    #[test]
    fn what_happens_is_in_the_chat() {
        let mut h = host(json!({}), any);
        let f = |i: usize| BinFile { file: format!("{i:064x}.wav"), name: "../k.wav".into(), size: 1, who: 9 };
        h.set_face(0, "nonsense".into());
        let id = h.join("key", "Mika", Role::Editor).unwrap();
        h.hear(id, ToHost::Bin((0..200).map(f).collect()), 0).unwrap();
        h.hear(id, ToHost::Bin((150..260).map(f).collect()), 0).unwrap();
        let l: Vec<_> = h.chat.iter().map(|l| (l.what, l.files.len())).collect();
        assert_eq!(l, [(What::Came, 0), (What::Files, 260)]);
        assert!(h.bin.len() == 260 && h.bin.iter().all(|b| b.who == id && !b.name.contains('/')));
        // back again: the same number, so the files are still theirs
        for _ in 0..5 {
            h.leave(id);
            assert_eq!(h.join("key", "Mika", Role::Editor).unwrap(), id);
        }
        assert_eq!(h.chat.len(), 3);
        assert_ne!(h.join("other", "Kim", Role::Editor).unwrap(), id);
        h.hear(id, ToHost::Unbin(f(3).file), 0).unwrap();
        assert_eq!(h.bin.len(), 259);
    }

    /// What comes in while the project is being made what the song says isn't forgotten.
    #[test]
    fn changes_while_catching_up() {
        let mut h = host(json!({"x": 1}), any);
        let mut s = Sync::new(1, Role::Editor, 0, h.song.clone(), Some(h.song.clone()));
        let put = |v: i32| vec![Op::Put { p: vec![tree::Key::Field("x".into())], v: t(json!(v)), at: None }];
        h.edit(0, 1, put(2)).unwrap();
        s.restart(h.seq, h.song.clone());
        let taken = s.shown().clone();
        h.edit(0, 2, put(3)).unwrap();
        s.restart(h.seq, h.song.clone());
        s.caught_up(taken, (*t(json!({"x": 2}))).clone());
        assert!(s.behind(), "3 is still to be put in");
        assert!(s.local((*t(json!({"x": 2}))).clone()).is_none(), "and is no edit of mine");
        let taken = s.shown().clone();
        s.caught_up(taken, (*t(json!({"x": 3}))).clone());
        assert!(!s.behind());
    }

    /// An edit whose answer was lost is sent again, and counted once.
    #[test]
    fn edits_count_once() {
        let mut h = host(json!({"x": 1}), any);
        let id = h.join("key", "Mika", Role::Editor).unwrap();
        let e = |n, v: i32| ToHost::Edit { n, ops: vec![Op::Put { p: vec![tree::Key::Field("x".into())], v: t(json!(v)), at: None }] };
        h.hear(id, e(1, 2), 0).unwrap();
        h.edit(0, 1, vec![Op::Put { p: vec![tree::Key::Field("x".into())], v: t(json!(3)), at: None }]).unwrap();
        h.leave(id);
        h.join("key", "Mika", Role::Editor).unwrap();
        assert!(h.out.iter().any(|(_, m)| matches!(m, ToGuest::Welcome { last: 1, .. })));
        h.hear(id, e(1, 2), 0).unwrap();
        assert_eq!(h.song.to_json()["x"], 3);
        h.hear(id, e(2, 4), 0).unwrap();
        assert_eq!(h.song.to_json()["x"], 4);
    }

    #[test]
    fn back_after_a_dropout() {
        let mut h = host(json!({"x": 1, "y": 1}), any);
        let mut p = join(&mut h, Role::Editor);
        p.doc["x"] = json!(2);
        p.look();
        p.up.clear(); // lost
        h.edit(0, 1, vec![Op::Put { p: vec![tree::Key::Field("y".into())], v: t(json!(9)), at: None }]).unwrap();
        p.s.restart(h.seq, h.song.clone());
        for m in p.s.unsent() {
            h.hear(1, m, 0).unwrap();
        }
        p.adopt();
        assert_eq!(p.doc, json!({"x": 2, "y": 9}));
        assert_eq!(h.song.to_json(), p.doc);
    }
}
