//! Files a project names that aren't where it says: what is missing (`file::missing`), looking
//! for them in a folder, and what was found in their place (`Found`, read by `file::load_with`).
//! The window is in `ui/daw/relink.rs`. The project is opened only once the user is done with
//! it, so nothing that belongs to a missing file is lost on the way.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;

/// How a project names a file.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Named {
    /// Audio in the project's own `NAME_files/`.
    Audio(String),
    /// A plugin's settings, there too.
    State(String),
    /// Anywhere on the disk: videos, pictures, models, SoundFonts…
    Path(PathBuf),
}

/// Files to read in place of the ones a project names.
#[derive(Clone, Debug, Default)]
pub struct Found {
    pub own: HashMap<String, PathBuf>,
    pub paths: HashMap<PathBuf, PathBuf>,
}

impl Found {
    pub fn is_empty(&self) -> bool {
        self.own.is_empty() && self.paths.is_empty()
    }
}

/// A file that isn't there.
#[derive(Clone, Debug)]
pub struct Missing {
    pub named: Named,
    /// What uses it ("Drums: Kick").
    pub used: Vec<String>,
    pub new: Option<PathBuf>,
}

impl Missing {
    /// Its file name, also of a path from another system.
    pub fn name(&self) -> String {
        match &self.named {
            Named::Audio(n) | Named::State(n) => n.clone(),
            Named::Path(p) => p.to_string_lossy().rsplit(['/', '\\']).next().unwrap_or_default().to_string(),
        }
    }
}

pub fn list(m: BTreeMap<Named, Vec<String>>) -> Vec<Missing> {
    m.into_iter().map(|(named, used)| Missing { named, used, new: None }).collect()
}

pub fn found(items: &[Missing]) -> Found {
    let mut f = Found::default();
    for m in items {
        let Some(new) = m.new.clone() else { continue };
        match &m.named {
            Named::Audio(n) | Named::State(n) => drop(f.own.insert(n.clone(), new)),
            Named::Path(p) => drop(f.paths.insert(p.clone(), new)),
        }
    }
    f
}

/// The parts of a path from any system, last first, in lower case.
fn parts(p: &Path) -> Vec<String> {
    p.to_string_lossy().rsplit(['/', '\\']).map(str::to_lowercase).collect()
}

/// Take from `files` what fits the items that have nothing yet; `own` is the name of the
/// project's files folder. Returns how many were found.
///
/// Files are known by name. Of several with the same name, the one whose folders are most like
/// the old ones is taken. The project's own files have names that every project has
/// ("002_plugin.bin"), so they all come from one folder: the one with the right name, else the
/// one with the most of them, as long as it has some of the audio.
pub fn assign(items: &mut [Missing], files: &[PathBuf], own: &str) -> usize {
    let mut by_name: HashMap<String, Vec<&PathBuf>> = HashMap::new();
    for f in files {
        if let Some(n) = f.file_name() {
            by_name.entry(n.to_string_lossy().to_lowercase()).or_default().push(f);
        }
    }
    let mut folders: BTreeMap<&Path, Vec<(usize, &PathBuf)>> = BTreeMap::new();
    let mut n = 0;
    for (i, m) in items.iter_mut().enumerate().filter(|(_, m)| m.new.is_none()) {
        let Some(hits) = by_name.get(&m.name().to_lowercase()) else { continue };
        match &m.named {
            Named::Path(old) => {
                let old = parts(old);
                let best = hits.iter().max_by_key(|f| {
                    let new = parts(f);
                    (old.iter().zip(&new).take_while(|(a, b)| a == b).count(), std::cmp::Reverse(new.len()))
                });
                m.new = best.map(|f| (*f).clone());
                n += 1;
            }
            _ => {
                for f in hits {
                    folders.entry(f.parent().unwrap_or(Path::new(""))).or_default().push((i, f));
                }
            }
        }
    }
    let right = |d: &Path| d.file_name().is_some_and(|x| x.to_string_lossy().eq_ignore_ascii_case(own));
    let best = folders
        .iter()
        .filter(|(d, v)| right(d) || v.iter().any(|(i, _)| matches!(items[*i].named, Named::Audio(_))))
        .max_by_key(|(d, v)| (right(d), v.len()));
    if let Some((_, v)) = best {
        for (i, f) in v.clone() {
            if items[i].new.is_none() {
                items[i].new = Some(f.clone());
                n += 1;
            }
        }
    }
    n
}

/// The files right in `dir` (not in its folders).
pub fn beside(dir: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(dir).map(|d| d.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect()).unwrap_or_default()
}

/// More hits than this aren't kept: a folder full of files with the same name.
const MOST: usize = 20_000;

/// Looking through a folder and all folders in it, on a thread. Dropping it ends it.
pub struct Search {
    pub root: PathBuf,
    /// Files looked at.
    pub seen: Arc<AtomicU64>,
    stop: Arc<AtomicBool>,
    rx: Receiver<Vec<PathBuf>>,
}

impl Search {
    pub fn start(root: &Path, items: &[Missing]) -> Self {
        let names: HashSet<String> = items.iter().filter(|m| m.new.is_none()).map(|m| m.name().to_lowercase()).collect();
        let (seen, stop) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicBool::new(false)));
        let (tx, rx) = std::sync::mpsc::channel();
        let (r, s, e) = (root.to_path_buf(), seen.clone(), stop.clone());
        std::thread::spawn(move || {
            let _ = tx.send(walk(r, &names, &s, &e));
        });
        Self { root: root.to_path_buf(), seen, stop, rx }
    }
    /// The files with the right names, once it is through.
    pub fn poll(&self) -> Option<Vec<PathBuf>> {
        match self.rx.try_recv() {
            Ok(v) => Some(v),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Vec::new()),
        }
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn walk(root: PathBuf, names: &HashSet<String>, seen: &AtomicU64, stop: &AtomicBool) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut next = vec![root];
    while let Some(dir) = next.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            if stop.load(Ordering::Relaxed) || out.len() >= MOST {
                return out;
            }
            let Ok(t) = e.file_type() else { continue };
            // (links to folders aren't followed: they can go in circles)
            if t.is_dir() {
                next.push(e.path());
                continue;
            }
            seen.fetch_add(1, Ordering::Relaxed);
            if names.contains(&e.file_name().to_string_lossy().to_lowercase()) && crate::platform::is_project_file(&e.path()) {
                out.push(e.path());
            }
        }
    }
    out
}

/// What is to be opened.
#[derive(Clone, Debug)]
pub enum Source {
    Project(PathBuf),
    Autosave(super::file::AutosaveInfo),
    /// Another program's project, which names files all over a disk.
    Import(PathBuf),
}

impl Source {
    pub fn file(&self) -> &Path {
        match self {
            Source::Project(p) | Source::Import(p) => p,
            Source::Autosave(a) => &a.file,
        }
    }
    /// The project as the user knows it (an autosave's own file is out of the way).
    pub fn project(&self) -> Option<&Path> {
        match self {
            Source::Project(p) | Source::Import(p) => Some(p),
            Source::Autosave(a) => a.original.as_deref(),
        }
    }
}

/// The question about a project's missing files.
pub struct Relink {
    pub source: Source,
    pub items: Vec<Missing>,
    pub search: Option<Search>,
    /// What the last search or choice came to.
    pub note: String,
}

impl Relink {
    pub fn new(source: Source, items: Vec<Missing>) -> Self {
        Self { source, items, search: None, note: String::new() }
    }
    /// The name of the folder the project's own files were in.
    fn own(&self) -> String {
        self.source.project().unwrap_or(self.source.file()).with_extension("").file_name().map(|s| format!("{}_files", s.to_string_lossy())).unwrap_or_default()
    }
    /// Whether what was found names more files that are missing (they are in the list now).
    pub fn ask_more(&mut self) -> bool {
        if matches!(self.source, Source::Import(_)) {
            return false;
        }
        let more = super::file::missing_with(self.source.file(), &found(&self.items)).unwrap_or_default();
        let n = self.items.len();
        for m in more {
            if !self.items.iter().any(|x| x.named == m.named) {
                self.items.push(m);
            }
        }
        self.items.len() > n
    }
    pub fn left(&self) -> usize {
        self.items.iter().filter(|m| m.new.is_none()).count()
    }
    /// The user chose the file for item `i`: others that were lost with it are often beside it.
    pub fn locate(&mut self, i: usize, file: PathBuf) {
        if crate::platform::is_network_path(&file) {
            self.note = "Projects can't use files on network paths: copy it to a drive first.".into();
            return;
        }
        let Some(m) = self.items.get_mut(i) else { return };
        let near = file.parent().map(beside).unwrap_or_default();
        m.new = Some(file);
        let own = self.own();
        let n = assign(&mut self.items, &near, &own);
        self.note = if n > 0 { format!("Found {n} more in the same folder.") } else { String::new() };
    }
    pub fn look_in(&mut self, dir: &Path) {
        if crate::platform::is_network_path(dir) {
            self.note = "Projects can't use files on network paths: copy them to a drive first.".into();
            return;
        }
        self.note.clear();
        self.search = Some(Search::start(dir, &self.items));
    }
    /// Take what a search found, once it is through.
    pub fn poll(&mut self) {
        let Some(files) = self.search.as_ref().and_then(Search::poll) else { return };
        let Some(s) = self.search.take() else { return };
        let own = self.own();
        let n = assign(&mut self.items, &files, &own);
        let dir = s.root.file_name().map_or(s.root.display().to_string(), |x| x.to_string_lossy().into_owned());
        self.note = match n {
            0 => format!("None of them are in {dir}."),
            n => format!("Found {n} in {dir}."),
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lost(named: Named) -> Missing {
        Missing { named, used: vec![], new: None }
    }

    /// Same names: the folders decide, also for paths from another system.
    #[test]
    fn the_most_similar_path_wins() {
        let mut m = [lost(Named::Path("C:\\Videos\\cats\\a.MP4".into())), lost(Named::Path("/old/b.png".into()))];
        let files: Vec<PathBuf> = ["/new/a.mp4", "/new/deep/cats/a.mp4", "/new/dogs/a.mp4", "/new/x/y/b.png", "/new/b.png"].iter().map(PathBuf::from).collect();
        assert_eq!(assign(&mut m, &files, "song_files"), 2);
        assert_eq!(m[0].new.as_deref(), Some(Path::new("/new/deep/cats/a.mp4")));
        assert_eq!(m[1].new.as_deref(), Some(Path::new("/new/b.png")));
    }

    /// Another project's "002_plugin.bin" is not this one's.
    #[test]
    fn own_files_come_from_one_folder() {
        let all = || [lost(Named::Audio("001_kick.wav".into())), lost(Named::State("002_plugin.bin".into())), lost(Named::Audio("003_hat.wav".into()))];
        let paths = |v: &[&str]| v.iter().map(PathBuf::from).collect::<Vec<_>>();
        let mut m = all();
        assert_eq!(assign(&mut m, &paths(&["/other_files/002_plugin.bin"]), "song_files"), 0);
        assert_eq!(assign(&mut m, &paths(&["/other_files/002_plugin.bin", "/kept/001_kick.wav", "/kept/002_plugin.bin"]), "song_files"), 2);
        assert_eq!(m[1].new.as_deref(), Some(Path::new("/kept/002_plugin.bin")));
        assert!(m[2].new.is_none());
        // the right name beats more files
        let mut m = all();
        assert_eq!(assign(&mut m, &paths(&["/a/001_kick.wav", "/a/002_plugin.bin", "/b/song_files/002_plugin.bin"]), "song_files"), 1);
        assert_eq!(m[1].new.as_deref(), Some(Path::new("/b/song_files/002_plugin.bin")));
    }
}
