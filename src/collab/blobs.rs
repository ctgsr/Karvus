//! The files of a shared song: sounds, videos and pictures, named by what is in them
//! (SHA-256), so a name can never point at something else on anyone's disk. Received ones lie
//! in a folder of the session; nothing is ever written anywhere else.

use crate::audio::{AudioBuf, Budget, SampleMeta, WavFormat};
use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Weak};

/// A path in a shared song: a file of the session...
const BLOB: &str = "blob:";
/// ...or one its owner hasn't got either.
const GONE: &str = "gone:";
/// Most memory one sound may unpack to.
const MAX_SOUND: u64 = 2 << 30;

/// What can be shared, by file name ending.
pub const KINDS: [&str; 37] = [
    "wav", "mp3", "flac", "ogg", "opus", "aiff", "aif", "m4a", "mp4", "mkv", "webm", "mov", "avi", "m4v", "flv", "wmv", "mpg", "mpeg", "png", "jpg", "jpeg", "webp", "bmp", "gif", "tif", "tiff", "avif", "heic", "heif", "tga", "qoi", "ico", "cube", "obj", "glb", "sf2", "sf3",
];
/// Fonts, for texts in the video.
const FONTS: [&str; 2] = ["ttf", "otf"];

fn ending(p: &Path) -> Option<String> {
    let e = p.extension()?.to_str()?.to_ascii_lowercase();
    (KINDS.contains(&e.as_str()) || FONTS.contains(&e.as_str())).then_some(e)
}

/// May a file of this name be shared? (What is in it is looked at too, see `is_what_it_says`.)
pub fn is_shareable(p: &Path) -> bool {
    ending(p).is_some()
}

/// Do a file's first bytes fit its ending?
pub fn is_what_it_says(ext: &str, head: &[u8]) -> bool {
    let at = |i: usize, s: &[u8]| head.get(i..i + s.len()) == Some(s);
    let riff = |k: &[u8]| (at(0, b"RIFF") || at(0, b"RF64")) && at(8, k);
    match ext {
        "wav" => riff(b"WAVE") || at(0, b"wave") || at(0, b"riff"),
        "mp3" => at(0, b"ID3") || matches!(head, [0xFF, b, ..] if b & 0xE0 == 0xE0),
        "flac" => at(0, b"fLaC") || at(0, b"ID3"),
        "ogg" | "opus" => at(0, b"OggS"),
        "aiff" | "aif" => at(0, b"FORM"),
        "m4a" | "mp4" | "mov" | "m4v" => [&b"ftyp"[..], b"moov", b"mdat", b"free", b"wide", b"skip"].iter().any(|k| at(4, k)),
        "mkv" | "webm" => at(0, &[0x1A, 0x45, 0xDF, 0xA3]),
        "avi" => riff(b"AVI "),
        "flv" => at(0, b"FLV"),
        "wmv" => at(0, &[0x30, 0x26, 0xB2, 0x75]),
        "mpg" | "mpeg" => at(0, &[0, 0, 1]) || at(0, b"G"),
        "png" => at(0, b"\x89PNG"),
        "jpg" | "jpeg" => at(0, &[0xFF, 0xD8]),
        "webp" => riff(b"WEBP"),
        "bmp" => at(0, b"BM"),
        "gif" => at(0, b"GIF8"),
        "tif" | "tiff" => at(0, b"II*\0") || at(0, b"MM\0*"),
        "avif" | "heic" | "heif" => at(4, b"ftyp"),
        "qoi" => at(0, b"qoif"),
        "ico" => at(0, &[0, 0, 1, 0]),
        // (says nothing about itself at its start: do its colour map, kind and depth make sense?)
        "tga" => matches!(head, [_, 0 | 1, 1..=3 | 9..=11, ..]) && head.get(16).is_some_and(|d| matches!(d, 8 | 15 | 16 | 24 | 32)),
        "glb" => at(0, b"glTF"),
        "sf2" | "sf3" => riff(b"sfbk"),
        "ttf" | "otf" => at(0, &[0, 1, 0, 0]) || at(0, b"OTTO") || at(0, b"true") || at(0, b"ttcf"),
        // (plain text)
        "cube" | "obj" => !head.is_empty() && head.iter().all(|b| *b >= 32 || matches!(b, b'\n' | b'\r' | b'\t')),
        _ => false,
    }
}

/// `HASH.ext`, and nothing else.
pub fn is_name(n: &str) -> bool {
    n.split_once('.').is_some_and(|(h, e)| h.len() == 64 && h.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) && (KINDS.contains(&e) || FONTS.contains(&e)))
}

/// May a shared song name this path?
pub fn is_shared_path(p: &Path) -> bool {
    match p.to_str() {
        Some(s) => s.strip_prefix(BLOB).is_some_and(is_name) || s.strip_prefix(GONE).is_some_and(|n| plain(n) == n),
        None => false,
    }
}

/// The file a shared path names.
pub fn name_of(p: &Path) -> Option<&str> {
    p.to_str()?.strip_prefix(BLOB).filter(|n| is_name(n))
}

pub fn as_path(name: &str) -> PathBuf {
    PathBuf::from(format!("{BLOB}{name}"))
}

/// A file name without anything a path could use.
pub fn plain(n: &str) -> String {
    let n: String = n.chars().filter(|c| c.is_alphanumeric() || " -_.()".contains(*c)).take(80).collect();
    n.trim_matches(['.', ' ']).to_string()
}

/// `name`, or with a number if that is taken: `kick (2).wav`.
pub fn unique(name: &str, taken: impl Fn(&str) -> bool) -> String {
    let (stem, end) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() => (s, format!(".{e}")),
        _ => (name, String::new()),
    };
    let mut n = 1;
    loop {
        let t = if n == 1 { name.to_string() } else { format!("{stem} ({n}){end}") };
        if !taken(&t) {
            return t;
        }
        n += 1;
    }
}

/// A name for a file or folder that every system takes, made of what someone wrote.
pub fn safe_stem(label: &str, or: &str) -> String {
    let mut s = String::new();
    for c in plain(label).chars() {
        // (names have up to 255 bytes, and this one gets a number and an ending)
        if s.len() + c.len_utf8() > 180 {
            break;
        }
        s.push(c);
    }
    let s = s.trim_matches(['.', ' ']);
    if s.is_empty() {
        return or.into();
    }
    // Windows keeps some names for devices, with any ending
    let first = s.split('.').next().unwrap_or("").trim().to_ascii_uppercase();
    let port = |p: &str| first.strip_prefix(p).is_some_and(|n| n.chars().count() == 1);
    if matches!(first.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN" | "CONOUT") || port("COM") || port("LPT") { format!("_{s}") } else { s.into() }
}

/// In a session's folder: which file has which name.
const INDEX: &str = "files.json";

/// The files of a session's folder: names there by names in the session.
pub fn index(dir: &Path) -> HashMap<String, String> {
    let p = dir.join(INDEX);
    if !std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_file() && m.len() < 64 << 20) {
        return HashMap::new();
    }
    let l: HashMap<String, String> = std::fs::read(&p).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
    l.into_iter().filter(|(f, n)| is_name(f) && Path::new(n).file_name().is_some_and(|x| x == n.as_str())).collect()
}

/// What the files that come in are called in the session's folder.
#[derive(Default)]
struct Naming {
    dir: PathBuf,
    names: HashMap<String, String>,
    /// The other way round.
    files: HashMap<String, String>,
    /// In small letters: some disks don't tell `Kick.wav` from `kick.wav`.
    taken: HashSet<String>,
    /// What each file was called where it came from.
    labels: HashMap<String, String>,
    /// Labels the others don't know yet.
    new: Vec<(String, String)>,
    dirty: bool,
}

impl Naming {
    fn label(&mut self, file: &str, label: &str, tell: bool) {
        if label.trim().is_empty() || !is_name(file) || self.labels.contains_key(file) || self.labels.len() >= super::proto::MAX_NAMES {
            return;
        }
        self.labels.insert(file.into(), label.into());
        if tell {
            self.new.push((file.into(), label.into()));
        }
    }

    fn set(&mut self, file: &str, name: String) {
        self.taken.insert(name.to_lowercase());
        self.files.insert(name.clone(), file.into());
        self.names.insert(file.into(), name);
    }

    /// The name of `file` (`HASH.ext`) in the folder: once given, it stays.
    fn of(&mut self, file: &str) -> String {
        if let Some(n) = self.names.get(file) {
            return n.clone();
        }
        let ext = file.rsplit('.').next().unwrap_or("");
        let label = self.labels.get(file).map_or("", |l| l);
        let label = match label.rsplit_once('.') {
            Some((s, e)) if is_shareable(Path::new(&format!("x.{e}"))) => s,
            _ => label,
        };
        let name = unique(&format!("{}.{ext}", safe_stem(label, "Shared")), |n| self.taken.contains(&n.to_lowercase()) || is_name(n) || std::fs::symlink_metadata(self.dir.join(n)).is_ok());
        self.set(file, name.clone());
        self.dirty = true;
        name
    }

    fn save(&mut self) {
        if std::mem::take(&mut self.dirty) {
            let p = self.dir.join(INDEX);
            let tmp = p.with_extension("new");
            let _ = serde_json::to_vec(&self.names).map_err(std::io::Error::other).and_then(|b| std::fs::write(&tmp, b)).and_then(|()| std::fs::rename(&tmp, &p));
        }
    }
}

pub fn hash_hex(h: impl AsRef<[u8]>) -> String {
    h.as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

/// Look at a whole file: its name in a shared song, and whether it is what it says.
pub(super) fn name_file(p: &Path, max: u64) -> Result<String> {
    let ext = ending(p).ok_or_else(|| anyhow!("not a kind of file that can be shared"))?;
    let m = crate::platform::stat(p)?;
    if !m.is_file() || m.len() > max {
        bail!("{}", if m.is_file() { "too big to share" } else { "not a file" });
    }
    let mut f = std::fs::File::open(p)?;
    let mut h = Sha256::new();
    let mut b = vec![0u8; 1 << 18];
    let mut first = true;
    loop {
        let n = f.read(&mut b)?;
        if first && !is_what_it_says(&ext, &b[..n.min(512)]) {
            bail!("it isn't a .{ext} file");
        }
        first = false;
        if n == 0 {
            break;
        }
        h.update(&b[..n]);
    }
    Ok(format!("{}.{ext}", hash_hex(h.finalize())))
}

type Stamp = (Option<std::time::SystemTime>, u64);

fn stamp(p: &Path) -> Option<Stamp> {
    crate::platform::stat(p).ok().filter(|m| m.is_file()).map(|m| (m.modified().ok(), m.len()))
}

enum Done {
    Sound { key: usize, r: Result<(String, PathBuf), String> },
    File { path: PathBuf, stamp: Stamp, r: Result<String, String> },
    Read { name: String, rate: Option<u32>, r: Result<Arc<AudioBuf>, String> },
}

type Job = Box<dyn FnOnce() -> Done + Send>;

struct Known {
    stamp: Stamp,
    /// None: being looked at.
    r: Option<Result<String, String>>,
}

pub struct Store {
    pub dir: PathBuf,
    naming: Arc<parking_lot::Mutex<Naming>>,
    /// Biggest file to share.
    pub max_file: u64,
    /// Names of the sounds in the song, by buffer (None: being worked out). The weak reference
    /// keeps an address from being used again.
    sounds: HashMap<usize, (Weak<AudioBuf>, Option<String>)>,
    files: HashMap<PathBuf, Known>,
    /// Where each file is on this computer.
    have: HashMap<String, PathBuf>,
    /// Silence in the place of sounds that aren't here yet.
    silent: HashMap<(String, Option<u32>), Arc<AudioBuf>>,
    read: HashMap<(String, Option<u32>), Weak<AudioBuf>>,
    /// Sounds just read, held until the song has them.
    fresh: Vec<Arc<AudioBuf>>,
    reading: HashSet<(String, Option<u32>)>,
    /// What went wrong, by file.
    pub bad: HashMap<String, String>,
    jobs: Sender<Job>,
    done: Receiver<Done>,
}

impl Store {
    pub fn new(dir: PathBuf) -> Result<Self> {
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        }
        let dir = crate::platform::canonicalize(&dir)?;
        let mut naming = Naming { dir: dir.clone(), ..Default::default() };
        index(&dir).into_iter().for_each(|(f, n)| naming.set(&f, n));
        let naming = Arc::new(parking_lot::Mutex::new(naming));
        let (jobs, todo) = std::sync::mpsc::channel::<Job>();
        let (tx, done) = std::sync::mpsc::channel();
        let todo = Arc::new(parking_lot::Mutex::new(todo));
        for _ in 0..3 {
            let (todo, tx) = (todo.clone(), tx.clone());
            std::thread::Builder::new().name("shared files".into()).spawn(move || loop {
                let Ok(j) = todo.lock().recv() else { return };
                if tx.send(j()).is_err() {
                    return;
                }
            })?;
        }
        Ok(Self { dir, naming, max_file: 2 << 30, sounds: HashMap::new(), files: HashMap::new(), have: HashMap::new(), silent: HashMap::new(), read: HashMap::new(), fresh: Vec::new(), reading: HashSet::new(), bad: HashMap::new(), jobs, done })
    }

    /// The name of a sound of the song. None: not known yet, ask again. `label`: what it is
    /// called in the song.
    pub fn sound(&mut self, b: &Arc<AudioBuf>, label: &str) -> Option<String> {
        let key = Arc::as_ptr(b) as usize;
        if let Some((_, n)) = self.sounds.get(&key) {
            return n.clone();
        }
        self.sounds.insert(key, (Arc::downgrade(b), None));
        let (b, dir, naming, label) = (b.clone(), self.dir.clone(), self.naming.clone(), label.to_string());
        let _ = self.jobs.send(Box::new(move || {
            let go = || -> Result<(String, PathBuf)> {
                let tmp = dir.join("tmp").join(format!("{key:x}.wav"));
                std::fs::create_dir_all(dir.join("tmp"))?;
                crate::audio::save_wav(&tmp, &b, WavFormat::Float32, &SampleMeta::default())?;
                let name = name_file(&tmp, u64::MAX)?;
                let to = {
                    let mut n = naming.lock();
                    n.label(&name, &label, true);
                    dir.join(n.of(&name))
                };
                std::fs::rename(&tmp, &to)?;
                Ok((name, to))
            };
            Done::Sound { key, r: go().map_err(|e| format!("{e:#}")) }
        }));
        None
    }

    /// What a file the song uses is called in the shared song. None: not known yet.
    pub fn share(&mut self, p: &Path) -> Option<PathBuf> {
        if is_shared_path(p) {
            return Some(p.to_path_buf());
        }
        let file = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let gone = || Some(PathBuf::from(format!("{GONE}{}", plain(file))));
        if let Some(n) = self.of_mine(p) {
            return Some(as_path(&n));
        }
        let Some(st) = stamp(p) else { return gone() };
        match self.files.get(p) {
            Some(k) if k.stamp == st => match &k.r {
                Some(Ok(n)) => return Some(as_path(n)),
                Some(Err(_)) => return gone(),
                None => return None,
            },
            _ => {}
        }
        self.files.insert(p.to_path_buf(), Known { stamp: st, r: None });
        let (path, max) = (p.to_path_buf(), self.max_file);
        let _ = self.jobs.send(Box::new(move || {
            let r = name_file(&path, max).map_err(|e| format!("{e:#}"));
            Done::File { path, stamp: st, r }
        }));
        None
    }

    /// The path a shared one stands for here (a file that isn't there yet will be).
    pub fn local(&self, p: &Path) -> PathBuf {
        match name_of(p) {
            Some(n) => self.place(n),
            None => self.dir.join("gone").join(plain(p.to_str().and_then(|s| s.strip_prefix(GONE)).unwrap_or(""))),
        }
    }

    pub fn file(&self, name: &str) -> Option<PathBuf> {
        self.have.get(name).filter(|p| stamp(p).is_some()).cloned()
    }

    /// Where a file is, or will be once it has come.
    pub fn place(&self, name: &str) -> PathBuf {
        self.have.get(name).cloned().unwrap_or_else(|| self.dir.join(self.naming.lock().of(name)))
    }

    /// The session's name for a file in its folder.
    fn of_mine(&self, p: &Path) -> Option<String> {
        let n = p.file_name()?.to_str().filter(|_| p.parent() == Some(&self.dir))?;
        self.naming.lock().files.get(n).cloned().or_else(|| is_name(n).then(|| n.into()))
    }

    /// Someone says what a file is called.
    pub fn label(&self, file: &str, label: &str) {
        self.naming.lock().label(file, label, false);
    }

    /// What I know files are called, and the others don't yet.
    pub fn new_labels(&self) -> Vec<(String, String)> {
        std::mem::take(&mut self.naming.lock().new)
    }

    /// What a file here is called in the session, if that is known already.
    pub fn known(&self, p: &Path) -> Option<String> {
        if p.parent() == Some(&self.dir) {
            return self.of_mine(p);
        }
        match self.files.get(p)?.r.as_ref()? {
            Ok(n) => Some(n.clone()),
            Err(_) => None,
        }
    }

    /// Add what is here to the files others may ask for.
    pub fn offer(&self, to: &mut HashMap<String, PathBuf>) {
        for (n, p) in &self.have {
            if !to.contains_key(n) {
                to.insert(n.clone(), p.clone());
            }
        }
    }

    /// A file has arrived in the session's folder (checked, under its name there). It gets one
    /// that can be read.
    pub fn arrived(&mut self, name: &str) {
        if is_name(name) {
            self.bad.remove(name);
            let from = self.dir.join(name);
            let to = self.dir.join(self.naming.lock().of(name));
            if stamp(&from).is_some() && std::fs::rename(&from, &to).is_err() && std::fs::copy(&from, &to).is_err() {
                self.bad.insert(name.into(), "it can't be put into the session's folder".into());
                return;
            }
            self.have.insert(name.into(), to);
        }
    }

    /// Sound `name`: at `rate`, or as it is. Until it is here and read, silence.
    pub fn audio(&mut self, name: &str, rate: Option<u32>) -> Arc<AudioBuf> {
        let key = (name.to_string(), rate);
        if let Some(b) = self.read.get(&key).and_then(Weak::upgrade) {
            return b;
        }
        if let Some(p) = self.file(name).filter(|_| !self.reading.contains(&key) && !self.bad.contains_key(name)) {
            self.reading.insert(key.clone());
            let name = name.to_string();
            let _ = self.jobs.send(Box::new(move || {
                let used = AtomicU64::new(0);
                let mut budget = Budget::new(&used, MAX_SOUND);
                let r = match rate {
                    Some(sr) => crate::daw::DawState::load_audio_within(&p, sr, Some(&mut budget)).map(|(b, _)| b),
                    None => crate::audio::load_file_within(&p, Some(&mut budget)).map(|(b, _)| Arc::new(b)).map_err(|e| format!("{e:#}")),
                };
                Done::Read { name, rate, r }
            }));
        }
        let b = self.silent.entry(key).or_insert_with(|| Arc::new(AudioBuf::new(1, 1, rate.unwrap_or(48000)))).clone();
        self.sounds.insert(Arc::as_ptr(&b) as usize, (Arc::downgrade(&b), Some(name.to_string())));
        b
    }

    /// The sound `b` only stands in for, and at what rate.
    pub fn waits_for(&self, b: &Arc<AudioBuf>) -> Option<(String, Option<u32>)> {
        // (they are a single sample long: no need to look for others)
        (b.len() == 1).then(|| self.silent.iter().find(|(_, s)| Arc::ptr_eq(s, b)).map(|(k, _)| k.clone())).flatten()
    }

    /// Take in what the threads have done. True: sounds can be put in place.
    pub fn poll(&mut self) -> bool {
        let mut ready = false;
        while let Ok(d) = self.done.try_recv() {
            match d {
                Done::Sound { key, r } => match r {
                    Ok((name, path)) => {
                        self.have.insert(name.clone(), path);
                        if let Some(s) = self.sounds.get_mut(&key) {
                            s.1 = Some(name);
                        }
                    }
                    Err(e) => {
                        // (tried again when it is asked for again)
                        self.sounds.remove(&key);
                        self.bad.insert("sound".into(), e);
                    }
                },
                Done::File { path, stamp, r } => {
                    if let Ok(n) = &r {
                        self.naming.lock().label(n, &path.file_stem().unwrap_or_default().to_string_lossy(), true);
                        self.have.entry(n.clone()).or_insert_with(|| path.clone());
                    }
                    if let Err(e) = &r {
                        self.bad.insert(path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(), e.clone());
                    }
                    self.files.insert(path, Known { stamp, r: Some(r) });
                }
                Done::Read { name, rate, r } => {
                    let key = (name.clone(), rate);
                    self.reading.remove(&key);
                    match r {
                        Ok(b) => {
                            self.sounds.insert(Arc::as_ptr(&b) as usize, (Arc::downgrade(&b), Some(name)));
                            self.read.insert(key, Arc::downgrade(&b));
                            self.fresh.push(b);
                            ready = true;
                        }
                        Err(e) => {
                            self.bad.insert(name, e);
                        }
                    }
                }
            }
        }
        self.naming.lock().save();
        if self.sounds.len() > 4096 {
            self.sounds.retain(|_, (w, _)| w.strong_count() > 0);
        }
        ready
    }

    /// The song has the sounds that were read.
    pub fn placed(&mut self) {
        self.fresh.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_no_paths() {
        let h = "a".repeat(64);
        assert!(is_name(&format!("{h}.wav")));
        for bad in [format!("{h}.exe"), format!("../{h}.wav"), format!("{h}.wav/x"), format!("{}.wav", "A".repeat(64)), format!("{h}.so.wav"), h.clone(), String::new()] {
            assert!(!is_name(&bad), "{bad}");
        }
        for bad in ["/etc/passwd", "blob:../x.wav", "gone:../x", "gone:a/b", "\\\\host\\share\\a.wav", "C:\\x.wav", "stream:/etc/passwd"] {
            assert!(!is_shared_path(Path::new(bad)), "{bad}");
        }
        assert!(is_shared_path(Path::new("gone:kick 2.wav")));
        assert_eq!(plain("..\\..//a:b.wav"), "ab.wav");
    }

    #[test]
    fn files_get_names_one_can_read() {
        let dir = crate::daw::file::shared::tests::scratch("blob_names");
        let mut s = Store::new(dir.join("s")).unwrap();
        let file = |c: char| format!("{}.wav", c.to_string().repeat(64));
        let labels = [('a', "Kick.wav"), ('b', "kick"), ('c', "../../etc/kick"), ('d', "con"), ('e', ""), ('f', "é\u{4e00}"), ('1', "lpt1.x"), ('2', &"\u{4e00}".repeat(80))];
        for (c, l) in labels {
            s.label(&file(c), l);
            // (its place is known before it comes)
            let to = s.place(&file(c));
            assert_eq!(s.share(&to), Some(as_path(&file(c))));
            std::fs::write(s.dir.join(file(c)), [c as u8]).unwrap();
            s.arrived(&file(c));
            assert_eq!((s.file(&file(c)), std::fs::read(&to).unwrap()), (Some(to), vec![c as u8]));
        }
        s.poll();
        let name = |s: &Store, c| s.place(&file(c)).file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(['a', 'b', 'c', 'd', 'e', 'f', '1'].map(|c| name(&s, c)), ["Kick.wav", "kick (2).wav", "etckick.wav", "_con.wav", "Shared.wav", "é\u{4e00}.wav", "_lpt1.x.wav"]);
        assert!(name(&s, '2').len() < 255);
        // no file is left under its hash, and the names are known later
        assert!(std::fs::read_dir(&s.dir).unwrap().flatten().all(|e| !is_name(e.file_name().to_str().unwrap())));
        assert_eq!(index(&s.dir)[&file('b')], "kick (2).wav");
        assert_eq!(name(&Store::new(dir.join("s")).unwrap(), 'b'), "kick (2).wav");
        std::fs::write(s.dir.join(INDEX), format!("{{\"{}\": \"../x.wav\"}}", file('a'))).unwrap();
        assert!(index(&s.dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn files_are_what_they_say() {
        assert!(is_what_it_says("wav", b"RIFF....WAVEfmt "));
        assert!(!is_what_it_says("wav", b"\x7fELF........"));
        assert!(!is_what_it_says("cube", b"\x7fELF\0"));
        assert!(!is_what_it_says("so", b"\x7fELF"));
        assert!(!is_what_it_says("wav", b""));
        assert!(is_what_it_says("heic", b"\0\0\0\x18ftypheic") && is_what_it_says("avif", b"\0\0\0\x20ftypavif"));
        assert!(is_what_it_says("qoi", b"qoif\0\0\0\x40") && is_what_it_says("ico", &[0, 0, 1, 0, 1, 0]));
        assert!(is_what_it_says("tga", &[0, 0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 64, 0, 64, 0, 32, 8]) && !is_what_it_says("tga", b"\x7fELF\x02\x01\x01\0\0\0\0\0\0\0\0\0\x03\0"));
        assert!(crate::video::IMAGE_EXT.iter().all(|e| KINDS.contains(e)), "every picture can be shared and archived");
        assert!(KINDS.iter().chain(&FONTS).all(|k| !is_what_it_says(k, b"MZ\x90\0\x03\0\0\0\x04\0")));
    }
}
