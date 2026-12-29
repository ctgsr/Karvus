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

/// What the last scan found, for lists that have no database at hand.
static KNOWN: std::sync::LazyLock<parking_lot::Mutex<std::sync::Arc<Vec<Entry>>>> = std::sync::LazyLock::new(|| parking_lot::Mutex::new(std::sync::Arc::new(own())));

fn own() -> Vec<Entry> {
    super::builtin::all().map(|d| Entry { r: super::builtin::plugin_ref(&d), vendor: "Karvus".into(), category: format!("built-in {}", d.category), instrument: Some(d.instrument) }).collect()
}

static READY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Is `known` all there is? (Not before the first scan is through.)
pub fn is_ready() -> bool {
    READY.load(std::sync::atomic::Ordering::Relaxed)
}

/// Every plugin found, Karvus's own first (only those before the first scan).
pub fn known() -> std::sync::Arc<Vec<Entry>> {
    KNOWN.lock().clone()
}

pub fn key_of(r: &PluginRef) -> String {
    format!("{}|{}|{}", r.format.label(), r.path.display(), r.sub_id.as_deref().unwrap_or(""))
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct CachedFile {
    mtime: u64,
    entries: Vec<Entry>,
    error: Option<String>,
    /// Karvus went down while loading the plugin or opening its editor: kept out of the
    /// browser until Retry (or until the file changes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    quarantine: Option<String>,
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
        let mut files = cache.files;
        let caught = take_crash_markers(&mut files);
        let shared = Arc::new(Mutex::new(Shared { files, ..Default::default() }));
        let db = Self { shared, favorites: cache.favorites.into_iter().collect(), recent: cache.recent, entries: Vec::new(), seen_generation: u64::MAX };
        if caught {
            db.save();
        }
        db
    }

    /// Describe one file again (a quarantined or failed plugin), in the background.
    pub fn retry(&mut self, path: &str) {
        let shared = self.shared.clone();
        let Some(r) = shared.lock().found.iter().find(|r| r.path.display().to_string() == path).cloned() else {
            // not found by the last scan: forget it, the next scan describes it
            let mut s = self.shared.lock();
            s.files.remove(path);
            s.generation += 1;
            drop(s);
            self.save();
            return;
        };
        let favs: Vec<String> = self.favorites.iter().cloned().collect();
        let recent = self.recent.clone();
        std::thread::spawn(move || {
            let cf = match describe(&r) {
                Ok(entries) => CachedFile { mtime: mtime(&r.path), entries, error: None, quarantine: None },
                Err(e) => CachedFile { mtime: mtime(&r.path), entries: Vec::new(), error: Some(e), quarantine: None },
            };
            let mut s = shared.lock();
            s.files.insert(r.path.display().to_string(), cf);
            s.generation += 1;
            let cache = CacheFile { files: s.files.clone(), favorites: favs, recent };
            drop(s);
            save_cache(&cache);
        });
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
                            let res = describe(&r);
                            let cf = match res {
                                Ok(entries) => CachedFile { mtime: mtime(&r.path), entries, error: None, quarantine: None },
                                Err(e) => CachedFile { mtime: mtime(&r.path), entries: Vec::new(), error: Some(e), quarantine: None },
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
                    Some(c) if c.quarantine.is_some() => {} // crashed Karvus: hide until Retry
                    Some(c) if !c.entries.is_empty() => v.extend(c.entries.iter().cloned()),
                    Some(c) if c.error.is_some() => {} // not loadable: hide
                    _ => v.push(Entry { r: r.clone(), vendor: String::new(), category: String::new(), instrument: None }),
                }
            }
            v.sort_by(|a, b| a.r.name.to_lowercase().cmp(&b.r.name.to_lowercase()));
            // Karvus's own devices: always there, never scanned
            let mut all = own();
            all.extend(v);
            *KNOWN.lock() = std::sync::Arc::new(all.clone());
            self.entries = all;
        }
        READY.store(!s.running && s.generation > 0, std::sync::atomic::Ordering::Relaxed);
        &self.entries
    }

    /// Plugin files that can't be used: (path, why), quarantined ones first.
    pub fn failed(&self) -> Vec<(String, String)> {
        let s = self.shared.lock();
        let mut v: Vec<(bool, String, String)> = s.files.iter().filter_map(|(p, c)| c.quarantine.clone().map(|q| (false, p.clone(), q)).or_else(|| c.error.clone().map(|e| (true, p.clone(), e)))).collect();
        v.sort();
        v.into_iter().map(|(_, p, e)| (p, e)).collect()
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

// ------------------------------------------------------------ crash guard

fn marker_dir() -> PathBuf {
    if cfg!(test) {
        return std::env::temp_dir().join(format!("karvus-test-inflight-{}", std::process::id()));
    }
    crate::platform::cache_base().join("karvus").join("inflight")
}

#[derive(Serialize, Deserialize)]
struct Marker {
    pid: u32,
    path: String,
    what: String,
}

/// While alive, says on disk that this process is `what` ("loading", "opening the editor
/// of") the plugin in `path`. If Karvus crashes or hangs and gets killed meanwhile, the next
/// start quarantines the plugin.
pub struct Guard(Option<PathBuf>);

impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(p) = &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

pub fn guard(what: &str, plugin: &Path) -> Guard {
    use std::sync::atomic::{AtomicU64, Ordering};
    static N: AtomicU64 = AtomicU64::new(0);
    let dir = marker_dir();
    if std::fs::create_dir_all(&dir).is_err() {
        return Guard(None);
    }
    let pid = std::process::id();
    let f = dir.join(format!("{pid}-{}.json", N.fetch_add(1, Ordering::Relaxed)));
    let m = Marker { pid, path: plugin.display().to_string(), what: what.to_string() };
    match serde_json::to_string(&m).ok().map(|s| std::fs::write(&f, s)) {
        Some(Ok(())) => Guard(Some(f)),
        _ => Guard(None),
    }
}

/// Markers left by Karvus processes that are gone: quarantine their plugins. True if any.
fn take_crash_markers(files: &mut HashMap<String, CachedFile>) -> bool {
    let Ok(rd) = std::fs::read_dir(marker_dir()) else { return false };
    let mut any = false;
    for e in rd.flatten() {
        let Some(m) = std::fs::read_to_string(e.path()).ok().and_then(|s| serde_json::from_str::<Marker>(&s).ok()) else {
            let _ = std::fs::remove_file(e.path());
            continue;
        };
        if m.pid == std::process::id() || crate::platform::karvus_running(m.pid) {
            continue;
        }
        let path = PathBuf::from(&m.path);
        let c = files.entry(m.path.clone()).or_insert_with(|| CachedFile { mtime: mtime(&path), ..Default::default() });
        c.quarantine = Some(format!("Karvus closed unexpectedly while {} it", m.what));
        let _ = std::fs::remove_file(e.path());
        any = true;
    }
    any
}

const MARK: &str = "KARVUS_DESCRIBE:";

/// Describe a plugin file: LV2 bundles and scripts by reading them, the others in a child.
fn describe(r: &PluginRef) -> Result<Vec<Entry>, String> {
    match r.format {
        Format::Lv2 => super::lv2::describe(&r.path).map_err(|e| format!("{e:#}")),
        Format::Jsfx => super::jsfx::describe(&r.path).map_err(|e| format!("{e:#}")),
        _ => describe_in_child(r),
    }
}

/// Run `karvus --describe-plugin FORMAT PATH` and parse its answer (20 s timeout).
fn describe_in_child(r: &PluginRef) -> Result<Vec<Entry>, String> {
    let exe = crate::platform::self_exe().map_err(|e| e.to_string())?;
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
        "LV2" => super::lv2::describe(path),
        "LADSPA" => super::ladspa::describe(path),
        "JSFX" => super::jsfx::describe(path),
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
        Format::Lv2 => 4,
        Format::Jsfx => 5,
        Format::Ladspa => 6,
    }
}

#[cfg(test)]
mod guard_tests {
    use super::*;

    #[test]
    fn crash_guard_quarantines() {
        let dir = marker_dir();
        {
            let _g = guard("loading", Path::new("/plugins/alive.so"));
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "a marker while loading");
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "gone after");
        // a marker of a process that's gone: its plugin is quarantined, the marker removed
        let m = Marker { pid: u32::MAX - 7, path: "/plugins/crashy.so".into(), what: "opening the editor of".into() };
        std::fs::write(dir.join("dead.json"), serde_json::to_string(&m).unwrap()).unwrap();
        // our own live marker stays
        let _live = guard("loading", Path::new("/plugins/alive.so"));
        let mut files = HashMap::new();
        assert!(take_crash_markers(&mut files));
        assert_eq!(files.len(), 1);
        assert!(files["/plugins/crashy.so"].quarantine.as_deref().unwrap().contains("editor"));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        drop(_live);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
