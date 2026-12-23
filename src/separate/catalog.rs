//! Every model Ultimate Vocal Remover offers, to download from here into the folders it
//! keeps them in (`assets/separate/catalog.json`, made from UVR's own lists: addresses pinned
//! to a commit where the site has them, sizes, and SHA-256s where one is published). Karvus
//! runs the RoFormers among them; the others are for UVR.

use super::{Found, config, dirs};
use serde::Deserialize;
use std::path::PathBuf;
use std::sync::OnceLock;

#[derive(Deserialize)]
pub struct Uvr {
    pub name: String,
    /// The kind of network (VR, MDX-Net, BS-Roformer…).
    pub net: String,
    /// What it is for (Vocals, Multi-Stem, Dereverb…).
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub license: String,
    #[serde(default)]
    pub about: String,
    /// `tail_md5` of a RoFormer.
    #[serde(default)]
    pub md5: String,
    pub files: Vec<File>,
}

#[derive(Deserialize)]
pub struct File {
    pub name: String,
    pub url: String,
    /// The folder inside the models folder.
    pub dir: String,
    /// Settings that go with a model: one that is there already is left as it is.
    #[serde(default)]
    pub config: bool,
    pub bytes: u64,
    /// Empty when none is published; Demucs names only give its first 8 digits.
    #[serde(default)]
    pub sha256: String,
}

/// One file of one model, by their places in the list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Part {
    pub model: u16,
    pub file: u16,
}

pub fn all() -> &'static [Uvr] {
    static ALL: OnceLock<Vec<Uvr>> = OnceLock::new();
    ALL.get_or_init(|| serde_json::from_str(include_str!("../../assets/separate/catalog.json")).unwrap_or_default())
}

impl Part {
    pub fn file(self) -> &'static File {
        &all()[self.model as usize].files[self.file as usize]
    }
}

impl Uvr {
    /// The name without what the kind says already ("Roformer Model: X | (by Y)").
    pub fn label(&self) -> String {
        self.name.split_once(": ").map_or(self.name.as_str(), |n| n.1).replace(" | ", " ")
    }
    /// Karvus can separate with it.
    pub fn runs(&self) -> bool {
        !self.md5.is_empty() && config::known(&self.md5).is_some()
    }
    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|f| f.bytes).sum()
    }
    /// Its files, if every one is there (in one of the models folders).
    fn paths(&self) -> Option<Vec<PathBuf>> {
        let dirs = dirs();
        self.files.iter().map(|f| dirs.iter().map(|d| d.join(&f.dir).join(&f.name)).find(|p| std::fs::metadata(p).is_ok_and(|m| m.is_file() && (f.config || m.len() == f.bytes)))).collect()
    }
    /// It is here, under its own name or another (`found`: the models scanned).
    pub fn installed(&self, found: &[Found]) -> bool {
        !self.md5.is_empty() && found.iter().any(|f| f.md5 == self.md5) || self.paths().is_some()
    }
    pub fn matches(&self, words: &str) -> bool {
        let t = format!("{} {} {} {} {}", self.name, self.net, self.kind, self.author, self.about).to_lowercase();
        words.to_lowercase().split_whitespace().all(|w| t.contains(w))
    }
}

/// The model called `name`: as UVR names it, or its label.
pub fn find(name: &str) -> Option<usize> {
    let n = name.trim();
    all().iter().position(|m| m.name.eq_ignore_ascii_case(n) || m.label().eq_ignore_ascii_case(n))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Names from the list become paths and addresses: nothing may leave the models folder,
    /// and only UVR's own hosts over https are asked.
    #[test]
    fn the_list_is_sound() {
        let hosts = ["huggingface.co", "github.com", "raw.githubusercontent.com", "dl.fbaipublicfiles.com", "drive.usercontent.google.com"];
        assert!(all().len() > 150, "{}", all().len());
        let mut seen = std::collections::HashSet::new();
        for m in all() {
            assert!(seen.insert(&m.name) && !m.files.is_empty() && !m.label().is_empty(), "{}", m.name);
            for f in &m.files {
                let host = f.url.strip_prefix("https://").and_then(|u| u.split('/').next()).unwrap_or("");
                assert!(hosts.contains(&host), "{}", f.url);
                assert!(!f.name.contains(['/', '\\', ':']) && !f.name.starts_with('.') && !f.dir.contains("..") && !f.dir.starts_with('/'), "{} {}", f.dir, f.name);
                assert!(f.bytes > 0 && f.sha256.chars().all(|c| c.is_ascii_hexdigit()) && [0, 8, 64].contains(&f.sha256.len()), "{}", f.name);
                assert!(!f.config || f.bytes < 1 << 20);
            }
        }
        assert!(all().iter().filter(|m| m.runs()).count() >= 25);
        // both of Karvus's suggestions that UVR has are the same files
        for s in [super::super::StemModel::Duo, super::super::StemModel::Vocals] {
            let m = all().iter().find(|m| m.md5 == s.md5()).unwrap_or_else(|| panic!("{s:?}"));
            assert!(m.files.iter().any(|f| f.sha256 == s.entry().sha256 && f.bytes == s.entry().bytes), "{s:?}");
        }
        assert_eq!(find(&all()[3].label()), Some(3));
        assert!(all().iter().filter(|m| m.matches("htdemucs")).count() >= 2);
    }
}
