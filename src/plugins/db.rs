//! Plugin database: every plugin (incl. sub-plugins in VST3/CLAP bundles) with vendor,
//! category and instrument/effect flag. Files are described in a child process (a crashing
//! plugin can't take Karvus down) in the background, and cached by file mtime.

use super::{Format, PluginRef};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub r: PluginRef,
    pub vendor: String,
    /// Free-form tags (VST3 sub-categories, CLAP features).
    pub category: String,
    /// None = not described yet / failed to load.
    pub instrument: Option<bool>,
}

pub fn key_of(r: &PluginRef) -> String {
    format!("{}|{}|{}", r.format.label(), r.path.display(), r.sub_id.as_deref().unwrap_or(""))
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct CachedFile {
    mtime: u64,
    entries: Vec<Entry>,
    error: Option<String>,
}

#[derive(Default, Serialize, Deserialize)]
struct CacheFile {
    files: HashMap<String, CachedFile>,
    favorites: Vec<String>,
    recent: Vec<String>,
}

#[derive(Default)]
struct Shared {
    files: HashMap<String, CachedFile>,
    /// Files found by the last scan, in order.
    found: Vec<PluginRef>,
    done: usize,
    total: usize,
    running: bool,
    generation: u64,
}

pub struct PluginDb {
    shared: Arc<Mutex<Shared>>,
    pub favorites: HashSet<String>,
    pub recent: Vec<String>,
    entries: Vec<Entry>,
    seen_generation: u64,
}

fn cache_path() -> PathBuf {
    let base = crate::platform::cache_base();
    base.join("karvus").join("plugins.json")
}

/// Plugin files (or bundles) the database has described without errors, from its cache.
pub fn scanned_paths() -> Vec<PathBuf> {
    let cache: CacheFile = std::fs::read_to_string(cache_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
    cache.files.into_iter().filter(|(_, c)| c.error.is_none() && !c.entries.is_empty()).map(|(k, _)| PathBuf::from(k)).collect()
}

fn mtime(p: &Path) -> u64 {
    let meta = std::fs::metadata(p).ok();
    // bundles: use the newest of dir + binary
    let t = meta.and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map(|d| d.as_secs()).unwrap_or(0);
    t
}

impl PluginDb {
    pub fn new() -> Self {
        let cache: CacheFile = std::fs::read_to_string(cache_path()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default();
        let shared = Arc::new(Mutex::new(Shared { files: cache.files, ..Default::default() }));
        Self { shared, favorites: cache.favorites.into_iter().collect(), recent: cache.recent, entries: Vec::new(), seen_generation: u64::MAX }
    }

    /// Find plugin files and describe new/changed ones in the background.
    pub fn rescan(&mut self, extra_dirs: Vec<PathBuf>, force: bool) {
        {
            let mut s = self.shared.lock();
            if s.running {
                return;
            }
            s.running = true;
            if force {
                s.files.clear();
            }
        }
        let shared = self.shared.clone();
        let favs: Vec<String> = self.favorites.iter().cloned().collect();
        let recent = self.recent.clone();
        std::thread::Builder::new()
            .name("plugin-scan".into())
            .spawn(move || {
                let found = super::scan(&extra_dirs);
                let todo: Vec<PluginRef> = {
                    let mut s = shared.lock();
                    s.found = found.clone();
                    s.generation += 1;
                    let todo: Vec<PluginRef> = found
                        .iter()
                        .filter(|r| s.files.get(&r.path.display().to_string()).map(|c| c.mtime != mtime(&r.path)).unwrap_or(true))
                        .cloned()
                        .collect();
                    s.total = todo.len();
                    s.done = 0;
                    todo
                };
                let queue = Arc::new(Mutex::new(todo));
                let workers: Vec<_> = (0..4)
                    .map(|_| {
                        let queue = queue.clone();
                        let shared = shared.clone();
                        std::thread::spawn(move || loop {
                            let Some(r) = queue.lock().pop() else { break };
                            let res = describe_in_child(&r);
                            let cf = match res {
                                Ok(entries) => CachedFile { mtime: mtime(&r.path), entries, error: None },
                                Err(e) => CachedFile { mtime: mtime(&r.path), entries: Vec::new(), error: Some(e) },
                            };
                            let mut s = shared.lock();
                            s.files.insert(r.path.display().to_string(), cf);
                            s.done += 1;
                            s.generation += 1;
                        })
                    })
                    .collect();
                for w in workers {
                    let _ = w.join();
                }
                let mut s = shared.lock();
                s.running = false;
                s.generation += 1;
                let cache = CacheFile { files: s.files.clone(), favorites: favs, recent };
                drop(s);
                save_cache(&cache);
            })
            .ok();
    }

    /// (done, total, running)
    pub fn progress(&self) -> (usize, usize, bool) {
        let s = self.shared.lock();
        (s.done, s.total, s.running)
    }

    /// Current list of plugins (rebuilt when the scan produced something new).
    pub fn entries(&mut self) -> &[Entry] {
        let s = self.shared.lock();
        if s.generation != self.seen_generation || self.entries.is_empty() {
            self.seen_generation = s.generation;
            let mut v = Vec::new();
            for r in &s.found {
                match s.files.get(&r.path.display().to_string()) {
                    Some(c) if !c.entries.is_empty() => v.extend(c.entries.iter().cloned()),
                    Some(c) if c.error.is_some() => {} // not loadable: hide
                    _ => v.push(Entry { r: r.clone(), vendor: String::new(), category: String::new(), instrument: None }),
                }
            }
            v.sort_by(|a, b| a.r.name.to_lowercase().cmp(&b.r.name.to_lowercase()));
            // Karvus's own devices: always there, never scanned
            let mut all: Vec<Entry> = super::builtin::ALL
                .iter()
                .map(|d| Entry { r: super::builtin::plugin_ref(d), vendor: "Karvus".into(), category: format!("built-in {}", d.category), instrument: Some(d.instrument) })
                .collect();
            all.extend(v);
            self.entries = all;
        }
        &self.entries
    }

    pub fn failed(&self) -> Vec<(String, String)> {
        let s = self.shared.lock();
        s.files.iter().filter_map(|(p, c)| c.error.clone().map(|e| (p.clone(), e))).collect()
    }

    pub fn toggle_favorite(&mut self, key: &str) {
        if !self.favorites.remove(key) {
            self.favorites.insert(key.to_string());
        }
        self.save();
    }

    pub fn mark_used(&mut self, r: &PluginRef) {
        let k = key_of(r);
        self.recent.retain(|x| *x != k);
        self.recent.insert(0, k);
        self.recent.truncate(12);
        self.save();
    }

    fn save(&self) {
        let s = self.shared.lock();
        let cache = CacheFile { files: s.files.clone(), favorites: self.favorites.iter().cloned().collect(), recent: self.recent.clone() };
        drop(s);
        save_cache(&cache);
    }
}

fn save_cache(c: &CacheFile) {
    let p = cache_path();
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    if let Ok(s) = serde_json::to_string(c) {
        let _ = std::fs::write(p, s);
    }
}

const MARK: &str = "KARVUS_DESCRIBE:";

/// Run `karvus --describe-plugin FORMAT PATH` and parse its answer (20 s timeout).
fn describe_in_child(r: &PluginRef) -> Result<Vec<Entry>, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut child = std::process::Command::new(exe)
        .arg("--describe-plugin")
        .arg(r.format.label())
        .arg(&r.path)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .stdin(std::process::Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut out = child.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(o) = out.as_mut() {
            use std::io::Read;
            let _ = o.read_to_string(&mut s);
        }
        s
    });
    let t0 = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if t0.elapsed() > Duration::from_secs(20) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("timed out while loading".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(e.to_string()),
        }
    }
    let text = reader.join().unwrap_or_default();
    let line = text.lines().find_map(|l| l.strip_prefix(MARK)).ok_or_else(|| "crashed or not a plugin".to_string())?;
    let v: Result<Vec<Entry>, String> = serde_json::from_str(line).map_err(|e| e.to_string())?;
    v
}

/// Entry point of the child process.
pub fn describe_main(format: &str, path: &Path) -> i32 {
    let res: Result<Vec<Entry>, String> = match format {
        "CLAP" => super::clap::describe(path),
        "VST3" => super::vst3::describe(path),
        _ => super::vst2::describe(path),
    }
    .map_err(|e| format!("{e:#}"));
    println!("{MARK}{}", serde_json::to_string(&res).unwrap_or_default());
    use std::io::Write;
    let _ = std::io::stdout().flush();
    // skip plugin library destructors (some crash on unload)
    crate::platform::quick_exit(0)
}

/// Fuzzy score of `query` against an entry (None = no match). Every word of the query must
/// match name, vendor, category or format; name prefix / word starts score highest.
pub fn score(e: &Entry, query: &str) -> Option<i32> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Some(0);
    }
    let name = e.r.name.to_lowercase();
    let hay = format!("{} {} {} {}", name, e.vendor.to_lowercase(), e.category.to_lowercase(), e.r.format.label().to_lowercase());
    let mut total = 0;
    for w in q.split_whitespace() {
        let s = if name.starts_with(w) {
            100
        } else if name.split(|c: char| !c.is_alphanumeric()).any(|p| p.starts_with(w)) {
            70
        } else if name.contains(w) {
            50
        } else if hay.contains(w) {
            30
        } else if subsequence(&name, w) {
            10
        } else {
            return None;
        };
        total += s;
    }
    Some(total)
}

fn subsequence(hay: &str, needle: &str) -> bool {
    let mut it = hay.chars();
    needle.chars().all(|c| it.any(|h| h == c))
}

pub fn format_rank(f: Format) -> u8 {
    match f {
        Format::Builtin => 0,
        Format::Clap => 1,
        Format::Vst3 => 2,
        Format::Vst2 => 3,
    }
}
