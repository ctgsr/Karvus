//! Recently opened and saved projects, newest first, in `~/.config/karvus/recent.json`.
//!
//! Kept apart from `settings.json`: the Settings window edits a copy of the settings and
//! writes it back, which would undo a project opened meanwhile.

use std::path::{Path, PathBuf};

/// How many projects the list keeps.
pub const MAX: usize = 20;

fn path() -> PathBuf {
    crate::settings::config_dir().join("recent.json")
}

/// The recent projects, newest first.
pub fn list() -> Vec<PathBuf> {
    read(&path())
}

/// Put `p` at the top of the list.
pub fn add(p: &Path) {
    let p = crate::platform::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    add_to(&path(), &p);
}

fn add_to(f: &Path, p: &Path) {
    let mut l = read(f);
    l.retain(|q| q != p);
    l.insert(0, p.to_path_buf());
    l.truncate(MAX);
    write(f, &l);
}

/// Take `p` off the list (it was moved or deleted).
pub fn remove(p: &Path) {
    let f = path();
    let mut l = read(&f);
    l.retain(|q| q != p);
    write(&f, &l);
}

pub fn clear() {
    write(&path(), &[]);
}

fn read(f: &Path) -> Vec<PathBuf> {
    std::fs::read(f).ok().and_then(|b| serde_json::from_slice::<Vec<PathBuf>>(&b).ok()).unwrap_or_default()
}

fn write(f: &Path, l: &[PathBuf]) {
    if let Some(d) = f.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = f.with_extension("json.tmp");
    if let Ok(b) = serde_json::to_vec_pretty(l) {
        if std::fs::write(&tmp, b).is_ok() {
            let _ = std::fs::rename(&tmp, f);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recent_projects() {
        let dir = std::env::temp_dir().join(format!("karvus_recent_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let f = dir.join("recent.json");
        assert!(read(&f).is_empty());
        let (a, b) = (dir.join("a.karvus"), dir.join("b.karvus"));
        add_to(&f, &a);
        add_to(&f, &b);
        add_to(&f, &a);
        assert_eq!(read(&f), vec![a.clone(), b.clone()]);
        for i in 0..MAX + 5 {
            add_to(&f, &dir.join(format!("{i}.karvus")));
        }
        let l = read(&f);
        assert_eq!(l.len(), MAX);
        assert_eq!(l[0], dir.join(format!("{}.karvus", MAX + 4)));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
