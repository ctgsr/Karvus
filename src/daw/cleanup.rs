//! File > Clean up project: files the saved project doesn't use (in `NAME_files/`), videos
//! cut by the sample editor that this project doesn't point at, and caches that are made
//! again when needed (video proxies, sound finder scans). Nothing goes without the user
//! ticking it in the list.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// In the project's folder and not used by it.
    Unused,
    /// A video cut by the sample editor, not used by this project (maybe by others).
    EditedVideo,
    /// A cache folder (made again when needed).
    Cache,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub path: PathBuf,
    pub bytes: u64,
    pub kind: Kind,
    pub label: String,
    pub on: bool,
}

fn size(p: &Path) -> u64 {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.is_dir() => std::fs::read_dir(p).map(|d| d.flatten().map(|e| size(&e.path())).sum()).unwrap_or(0),
        Ok(m) => m.len(),
        Err(_) => 0,
    }
}

/// Every string in a JSON document (file names, paths).
fn strings(v: &serde_json::Value, out: &mut HashSet<String>) {
    match v {
        serde_json::Value::String(s) => {
            out.insert(s.clone());
        }
        serde_json::Value::Array(a) => a.iter().for_each(|x| strings(x, out)),
        serde_json::Value::Object(o) => o.values().for_each(|x| strings(x, out)),
        _ => {}
    }
}

/// What could go, for the project saved at `project` (None: only the caches).
pub fn scan(project: Option<&Path>) -> Vec<Item> {
    let mut out = Vec::new();
    let mut used = HashSet::new();
    if let Some(p) = project {
        if let Some(v) = std::fs::read_to_string(p).ok().and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok()) {
            strings(&v, &mut used);
            let dir = super::file::files_dir(p);
            if let Ok(rd) = std::fs::read_dir(&dir) {
                let mut v: Vec<_> = rd.flatten().map(|e| e.path()).filter(|f| f.file_name().is_some_and(|n| !used.contains(&*n.to_string_lossy())) && !(f.ends_with(crate::collab::kept::BESIDE) && used.iter().any(|u| crate::collab::kept::beside(Path::new(u)).is_some()))).collect();
                v.sort();
                for f in v {
                    let label = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    out.push(Item { bytes: size(&f), path: f, kind: Kind::Unused, label, on: true });
                }
            }
        }
    }
    if let Ok(rd) = std::fs::read_dir(crate::video::timemap::edits_dir()) {
        let mut v: Vec<_> = rd.flatten().map(|e| e.path()).filter(|f| !used.contains(&*f.to_string_lossy())).collect();
        v.sort();
        for f in v {
            let label = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            out.push(Item { bytes: size(&f), path: f, kind: Kind::EditedVideo, label, on: false });
        }
    }
    let cache = crate::platform::cache_base().join("karvus");
    for (dir, label) in [(crate::video::media::proxy_dir(), "Video proxies (preview copies)"), (cache.join("finder"), "Find sounds scans"), (crate::video::study::dir(), "What effects learnt about clips")] {
        let b = size(&dir);
        if b > 0 {
            out.push(Item { path: dir, bytes: b, kind: Kind::Cache, label: label.into(), on: true });
        }
    }
    out
}

/// Delete the ticked items: (how many, bytes freed, errors).
pub fn remove(items: &[Item]) -> (usize, u64, Vec<String>) {
    let (mut n, mut bytes, mut errs) = (0, 0, Vec::new());
    for it in items.iter().filter(|i| i.on) {
        let r = if it.path.is_dir() { std::fs::remove_dir_all(&it.path) } else { std::fs::remove_file(&it.path) };
        match r {
            Ok(()) => {
                n += 1;
                bytes += it.bytes;
            }
            Err(e) => errs.push(format!("{}: {e}", it.label)),
        }
    }
    (n, bytes, errs)
}

pub fn megabytes(b: u64) -> String {
    if b >= 1 << 30 {
        format!("{:.1} GB", b as f64 / (1u64 << 30) as f64)
    } else {
        format!("{:.1} MB", b as f64 / (1u64 << 20) as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_unused_project_files() {
        let tmp = crate::video::TempFile::new("karvus_cleanup", "d").unwrap();
        let root = tmp.0.with_extension("dir");
        std::fs::create_dir_all(root.join("song_files")).unwrap();
        let proj = root.join("song.karvus");
        std::fs::write(&proj, r#"{"tracks":[{"clips":[{"kind":{"file":"001_kick.wav"}}],"fx":[{"state_file":"002_plugin.bin"}]}]}"#).unwrap();
        for f in ["001_kick.wav", "002_plugin.bin", "old_take.wav", "stray.mp4"] {
            std::fs::write(root.join("song_files").join(f), b"1234").unwrap();
        }
        let items = scan(Some(&proj));
        let unused: Vec<&str> = items.iter().filter(|i| i.kind == Kind::Unused).map(|i| i.label.as_str()).collect();
        assert_eq!(unused, vec!["old_take.wav", "stray.mp4"]);
        let (n, b, e) = remove(&items.into_iter().filter(|i| i.kind == Kind::Unused).collect::<Vec<_>>());
        assert_eq!((n, b, e.len()), (2, 8, 0));
        assert!(root.join("song_files/001_kick.wav").exists() && !root.join("song_files/old_take.wav").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
