//! What sessions left on this computer: a folder for each, with the files that came in. They
//! are kept until the user clears them (Settings > Sharing).

use super::blobs;
use anyhow::{bail, Context, Result};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Held while a session uses its folder.
const LOCK: &str = "in use";

/// The folder all of them are in.
pub fn sessions_dir() -> PathBuf {
    crate::daw::file::data_dir().join("multiplayer")
}

/// A new folder for the files of a session, called after its song.
pub fn new_dir(title: &str) -> Result<PathBuf> {
    new_dir_in(&sessions_dir(), title)
}

fn new_dir_in(all: &Path, title: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(all).with_context(|| format!("creating {}", all.display()))?;
    let name = format!("{} {}", blobs::safe_stem(title, "Session"), crate::daw::edit::now_label());
    for n in 1..1000 {
        let p = all.join(if n == 1 { name.clone() } else { format!("{name} ({n})") });
        match std::fs::create_dir(&p) {
            Ok(()) => return Ok(p),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e).with_context(|| format!("creating {}", p.display())),
        }
    }
    bail!("too many sessions with this name")
}

/// Say that a session's folder is in use, as long as the file is held.
pub fn hold(dir: &Path) -> Option<std::fs::File> {
    crate::platform::try_lock_file(&dir.join(LOCK))
}

/// A session's folder.
#[derive(Clone, Debug, PartialEq)]
pub struct Kept {
    pub path: PathBuf,
    pub name: String,
    pub bytes: u64,
    pub files: usize,
    /// Why it can't be cleared now.
    pub busy: Option<&'static str>,
}

fn walk(p: &Path, out: &mut (u64, usize)) {
    for e in std::fs::read_dir(p).into_iter().flatten().flatten() {
        // (links aren't followed)
        match e.metadata() {
            Ok(m) if m.is_dir() => walk(&e.path(), out),
            Ok(m) if m.is_file() => {
                out.0 += m.len();
                let n = e.file_name();
                out.1 += usize::from(blobs::is_shareable(Path::new(&n)));
            }
            _ => {}
        }
    }
}

/// A folder that sessions are kept in may be reached by another path (a link in the home folder).
fn both(p: &Path) -> [PathBuf; 2] {
    [p.to_path_buf(), crate::platform::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())]
}

/// All of them, the largest first. `used`: files the open song plays.
pub fn list(all: &Path, used: &HashSet<PathBuf>, autosaves: &Path) -> Vec<Kept> {
    // (work that can still be recovered needs its files, too)
    let mut saved = String::new();
    for e in std::fs::read_dir(autosaves).into_iter().flatten().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "karvus")) {
        saved += &std::fs::read_to_string(e.path()).unwrap_or_default();
    }
    let mut out: Vec<Kept> = std::fs::read_dir(all).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| {
        let path = e.path();
        let mut n = (0, 0);
        walk(&path, &mut n);
        let named = |p: &PathBuf| serde_json::to_string(p).is_ok_and(|s| saved.contains(s.trim_end_matches('"')));
        let busy = if path.join(LOCK).exists() && hold(&path).is_none() {
            Some("A session is using it")
        } else if both(&path).iter().any(|p| used.iter().any(|u| u.starts_with(p))) {
            Some("The open song uses it")
        } else if both(&path).iter().any(named) {
            Some("An autosave uses it")
        } else {
            None
        };
        Kept { name: e.file_name().to_string_lossy().into_owned(), path, bytes: n.0, files: n.1, busy }
    }).collect();
    out.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.name.cmp(&b.name)));
    out
}

/// Delete a session's folder.
pub fn clear(all: &Path, k: &Kept) -> Result<()> {
    if k.busy.is_some() || k.path.parent() != Some(all) || k.path.file_name().is_none() || !std::fs::symlink_metadata(&k.path)?.is_dir() {
        bail!("{} can't be cleared", k.name);
    }
    // (one may have started meanwhile)
    if k.path.join(LOCK).exists() && hold(&k.path).is_none() {
        bail!("{} is in use", k.name);
    }
    std::fs::remove_dir_all(&k.path).with_context(|| k.name.clone())
}

/// Where a saved song has the files that came from sessions, in its own folder.
pub const BESIDE: &str = "shared";

/// Where in a song's folder a file is that was brought along (`shared/SESSION/NAME`).
pub fn beside(p: &Path) -> Option<PathBuf> {
    let c: Vec<_> = p.components().collect();
    let i = c.windows(2).rposition(|w| w[0].as_os_str().to_string_lossy().ends_with("_files") && w[1].as_os_str() == BESIDE)?;
    let rest = &c[i + 1..];
    rest.iter().all(|c| matches!(c, std::path::Component::Normal(_))).then(|| rest.iter().collect())
}

/// `p`, if it is in a session's folder, copied to `dir` (a song's own) without taking up more
/// room where that is possible. None: leave it as it is.
pub fn bring_along(all: &Path, p: &Path, dir: &Path) -> Option<PathBuf> {
    let rest = both(all).iter().find_map(|a| p.strip_prefix(a).ok().map(Path::to_path_buf))?;
    if rest.components().any(|c| !matches!(c, std::path::Component::Normal(_))) {
        return None;
    }
    let from = std::fs::symlink_metadata(p).ok().filter(|m| m.is_file())?;
    // (each session has a folder there as well, so names can't meet)
    let to = dir.join(BESIDE).join(rest);
    if std::fs::symlink_metadata(&to).is_ok_and(|m| m.is_file() && m.len() == from.len()) {
        return Some(to);
    }
    std::fs::create_dir_all(to.parent()?).ok()?;
    let _ = std::fs::remove_file(&to);
    if std::fs::hard_link(p, &to).is_err() {
        let tmp = to.with_extension("new");
        if std::fs::copy(p, &tmp).and_then(|_| std::fs::rename(&tmp, &to)).is_err() {
            let _ = std::fs::remove_file(&tmp);
            return None;
        }
    }
    Some(to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folders_are_named_listed_and_cleared() {
        let root = crate::daw::file::shared::tests::scratch("kept");
        let all = root.join("multiplayer");
        let a = new_dir_in(&all, "../Summer / collab").unwrap();
        let b = new_dir_in(&all, "../Summer / collab").unwrap();
        let c = new_dir_in(&all, "\n").unwrap();
        let name = |p: &Path| p.file_name().unwrap().to_str().unwrap().to_string();
        assert!(name(&a).starts_with("Summer  collab 20") && a.parent() == Some(&all), "{a:?}");
        assert!(name(&b) == format!("{} (2)", name(&a)) || name(&b).starts_with("Summer  collab 20") && a != b);
        assert!(name(&c).starts_with("Session 20"));
        std::fs::write(a.join("kick.wav"), [1; 300]).unwrap();
        std::fs::write(b.join("clip.mp4"), [1; 200]).unwrap();
        std::fs::write(root.join("outside.wav"), [1; 9]).unwrap();
        let held = hold(&c).unwrap();
        let autosaves = root.join("autosave");
        std::fs::create_dir_all(&autosaves).unwrap();
        let none = HashSet::new();
        let l = list(&all, &none, &autosaves);
        assert_eq!(l.iter().map(|k| (k.path.clone(), k.bytes, k.files, k.busy.is_some())).collect::<Vec<_>>(), [(a.clone(), 300, 1, false), (b.clone(), 200, 1, false), (c.clone(), 0, 0, true)]);
        assert!(clear(&all, &l[2]).is_err());
        // what the open song or an autosave plays stays
        assert!(list(&all, &HashSet::from([a.join("kick.wav")]), &autosaves)[0].busy.is_some());
        std::fs::write(autosaves.join("1.karvus"), serde_json::json!({ "video": b.join("clip.mp4") }).to_string()).unwrap();
        assert!(list(&all, &none, &autosaves)[1].busy.is_some());
        // nothing but such a folder
        for p in [root.clone(), all.clone(), all.join(".."), a.join("kick.wav")] {
            assert!(clear(&all, &Kept { path: p, name: "x".into(), bytes: 0, files: 0, busy: None }).is_err());
        }

        // a song that is saved takes them along
        let song = root.join("song_files");
        let to = bring_along(&all, &a.join("kick.wav"), &song).unwrap();
        assert_eq!(bring_along(&all, &a.join("kick.wav"), &song), Some(to.clone()));
        assert_eq!(bring_along(&all, &root.join("outside.wav"), &song), None);
        assert_eq!(bring_along(&all, &all.join("../outside.wav"), &song), None);
        clear(&all, &l[0]).unwrap();
        assert!(!a.exists() && b.exists() && std::fs::read(&to).unwrap().len() == 300);
        drop(held);
        assert!(list(&all, &none, &autosaves).iter().find(|k| k.path == c).unwrap().busy.is_none());
        let _ = std::fs::remove_dir_all(&root);
    }
}
