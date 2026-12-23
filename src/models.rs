//! Downloaded models: the RoFormers that separate stems (`crate::separate`, which says where
//! they go) and the MuScriptor checkpoints, downloaded on demand from Hugging Face,
//! the way NeuralNote does it.
//!
//! - The files are pinned to one commit of `DamRsn/muscriptor-gguf`, with sizes and SHA-256
//!   digests compiled in, so a file that changed upstream fails verification instead of
//!   being trusted.
//! - A download goes to `<file>.<digest prefix>.part` and resumes from there (HTTP Range),
//!   retrying after 2, 5 and 10 s (reset whenever an attempt gets further), then is checked
//!   against its digest and moved into place.
//! - Files live in `~/.local/share/karvus/models/`. The weights are licensed CC BY-NC 4.0
//!   by their authors: they are downloaded by the user, never shipped with Karvus.

use anyhow::{anyhow, Result};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

pub const REPO: &str = "DamRsn/muscriptor-gguf";
pub const REVISION: &str = "d7045f94e8b19427f4ff9542975035e66596e51c";
/// The checkpoint format generation (folder in the repo).
pub const REPO_DIR: &str = "v1";
pub const LICENSE_NOTE: &str = "MuScriptor by Kyutai and Mirelo (C++ port by Damien Ronssin). The weights are CC BY-NC 4.0: free for non-commercial use.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum ModelSize {
    Small,
    Medium,
    Large,
}

pub struct Entry {
    pub file: &'static str,
    pub bytes: u64,
    pub sha256: &'static str,
}

impl ModelSize {
    pub const ALL: [ModelSize; 3] = [Self::Small, Self::Medium, Self::Large];
    pub fn entry(self) -> Entry {
        match self {
            Self::Small => Entry { file: "muscriptor-small-f16.gguf", bytes: 209_425_152, sha256: "925f55af65a20ebc4f8b45ceaf095a12b72493d436cb112623cd0041a1af23d4" },
            Self::Medium => Entry { file: "muscriptor-medium-f16.gguf", bytes: 618_442_496, sha256: "3850cc9e5b436b17a09bd25b8f2615cb3366ab96a71e7b50f73a793a917fdf03" },
            Self::Large => Entry { file: "muscriptor-large-f16.gguf", bytes: 2_739_142_176, sha256: "35a750fb1ab1e77195cdc2c0b9b4aeea2f4d59f11f729f02af9920c4854ef72e" },
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Small => "Small",
            Self::Medium => "Medium",
            Self::Large => "Large",
        }
    }
    pub fn help(self) -> &'static str {
        match self {
            Self::Small => "Fastest, least accurate",
            Self::Medium => "The usual choice",
            Self::Large => "Most accurate, slow without a GPU",
        }
    }
    pub fn url(self) -> String {
        format!("https://huggingface.co/{REPO}/resolve/{REVISION}/{REPO_DIR}/{}", self.entry().file)
    }
    /// The installed model file.
    pub fn path(self) -> PathBuf {
        dir().join(self.entry().file)
    }
    /// The download in progress: named for the digest, so a part from another release
    /// isn't continued.
    fn part(self) -> PathBuf {
        let e = self.entry();
        dir().join(format!("{}.{}.part", e.file, &e.sha256[..12]))
    }
    /// Installed: the file is there with the expected size (its digest was checked when it
    /// was downloaded).
    pub fn installed(self) -> bool {
        std::fs::metadata(self.path()).is_ok_and(|m| m.len() == self.entry().bytes)
    }
    pub fn remove(self) -> Result<()> {
        let _ = std::fs::remove_file(self.part());
        if self.path().exists() {
            std::fs::remove_file(self.path())?;
        }
        Ok(())
    }
}

/// A model Karvus can download: for Convert to MIDI or for separating stems.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Model {
    Notes(ModelSize),
    Stems(crate::separate::StemModel),
    /// One file of a model from UVR's list.
    Uvr(crate::separate::catalog::Part),
}

impl From<ModelSize> for Model {
    fn from(s: ModelSize) -> Self {
        Self::Notes(s)
    }
}

impl From<crate::separate::StemModel> for Model {
    fn from(s: crate::separate::StemModel) -> Self {
        Self::Stems(s)
    }
}

impl Model {
    pub fn entry(self) -> Entry {
        match self {
            Self::Notes(s) => s.entry(),
            Self::Stems(s) => s.entry(),
            Self::Uvr(p) => Entry { file: &p.file().name, bytes: p.file().bytes, sha256: &p.file().sha256 },
        }
    }
    fn url(self) -> String {
        match self {
            Self::Notes(s) => s.url(),
            Self::Stems(s) => s.url(),
            Self::Uvr(p) => p.file().url.clone(),
        }
    }
    pub fn path(self) -> PathBuf {
        match self {
            Self::Notes(s) => s.path(),
            Self::Stems(s) => s.path(),
            Self::Uvr(p) => crate::separate::dir().join(&p.file().dir).join(&p.file().name),
        }
    }
    fn part(self) -> PathBuf {
        let e = self.entry();
        self.path().with_file_name(format!("{}.{}.part", e.file, e.sha256.get(..12).map_or_else(|| e.bytes.to_string(), str::to_string)))
    }
    /// The file is where a download puts it, with the expected size.
    fn in_place(self) -> bool {
        // (a settings file that is there already is the user's: it stays)
        let config = matches!(self, Self::Uvr(p) if p.file().config);
        std::fs::metadata(self.path()).is_ok_and(|m| config || m.len() == self.entry().bytes)
    }
    pub fn installed(self) -> bool {
        match self {
            Self::Notes(s) => s.installed(),
            Self::Stems(s) => s.found().is_some(),
            Self::Uvr(_) => self.in_place(),
        }
    }
}

pub fn dir() -> PathBuf {
    crate::settings::get().models_dir.unwrap_or_else(default_dir)
}

/// Where models go unless Settings say otherwise: `~/.local/share/karvus/models`.
pub fn default_dir() -> PathBuf {
    crate::daw::file::data_dir().join("models")
}

/// Move the installed models (and partial downloads) from `from` to `to`: a rename, or a
/// copy and delete across file systems. Returns how many files moved.
pub fn move_models(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<usize> {
    std::fs::create_dir_all(to)?;
    if from.canonicalize().ok() == to.canonicalize().ok() {
        return Ok(0);
    }
    let mut n = 0;
    for size in ModelSize::ALL {
        let file = size.entry().file;
        let Ok(rd) = std::fs::read_dir(from) else { return Ok(0) };
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            // the model and its .part (not .lock files)
            if !(name == file || (name.starts_with(file) && name.ends_with(".part"))) {
                continue;
            }
            let (a, b) = (e.path(), to.join(&name));
            if std::fs::rename(&a, &b).is_err() {
                let tmp = to.join(format!("{name}.moving"));
                std::fs::copy(&a, &tmp)?;
                std::fs::rename(&tmp, &b)?;
                std::fs::remove_file(&a)?;
            }
            n += 1;
        }
    }
    Ok(n)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Idle,
    Downloading,
    Verifying,
    Failed,
}

/// A download, shared with the thread doing it.
pub struct Download {
    pub model: Model,
    phase: AtomicU8,
    done: AtomicU64,
    cancel: AtomicBool,
    error: Mutex<String>,
}

impl Download {
    pub fn phase(&self) -> Phase {
        match self.phase.load(Ordering::Relaxed) {
            1 => Phase::Downloading,
            2 => Phase::Verifying,
            3 => Phase::Failed,
            _ => Phase::Idle,
        }
    }
    pub fn busy(&self) -> bool {
        matches!(self.phase(), Phase::Downloading | Phase::Verifying)
    }
    /// Bytes downloaded so far (also of an earlier, interrupted download).
    pub fn done(&self) -> u64 {
        if self.busy() {
            self.done.load(Ordering::Relaxed)
        } else {
            std::fs::metadata(self.model.part()).map(|m| m.len()).unwrap_or(0)
        }
    }
    pub fn progress(&self) -> f32 {
        (self.done() as f64 / self.model.entry().bytes as f64).clamp(0.0, 1.0) as f32
    }
    pub fn error(&self) -> String {
        self.error.lock().unwrap().clone()
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    fn set(&self, p: Phase) {
        self.phase.store(p as u8, Ordering::Relaxed);
    }
}

fn uvr_parts(model: usize) -> impl Iterator<Item = Model> {
    let n = crate::separate::catalog::all().get(model).map_or(0, |m| m.files.len());
    (0..n).map(move |f| Model::Uvr(crate::separate::catalog::Part { model: model as u16, file: f as u16 }))
}

/// A model of several files, downloading.
#[derive(Default)]
pub struct UvrState {
    pub busy: bool,
    pub done: u64,
    pub total: u64,
    pub error: Option<String>,
}

/// One download per model for the whole app.
#[derive(Default)]
pub struct Downloads {
    jobs: Vec<Arc<Download>>,
}

impl Downloads {
    pub fn get(&mut self, model: impl Into<Model>) -> Arc<Download> {
        let model = model.into();
        if let Some(j) = self.jobs.iter().find(|j| j.model == model) {
            return j.clone();
        }
        let j = Arc::new(Download { model, phase: AtomicU8::new(0), done: AtomicU64::new(0), cancel: AtomicBool::new(false), error: Mutex::new(String::new()) });
        self.jobs.push(j.clone());
        j
    }

    /// Start (or resume) every file of a model from UVR's list.
    pub fn start_uvr(&mut self, model: usize) {
        for p in uvr_parts(model) {
            self.start(p);
        }
    }

    /// How a model from UVR's list is doing, all its files together.
    pub fn uvr(&mut self, model: usize) -> UvrState {
        let mut s = UvrState::default();
        for p in uvr_parts(model) {
            // (most were never asked for)
            let Some(j) = self.jobs.iter().find(|j| j.model == p) else { continue };
            let bytes = p.entry().bytes;
            match j.phase() {
                Phase::Downloading | Phase::Verifying => {
                    s.busy = true;
                    s.done += j.done();
                    s.total += bytes;
                }
                Phase::Failed => s.error = Some(j.error()),
                _ => {}
            }
        }
        s
    }
    /// Why a model from UVR's list failed, once: the next start is a new try.
    pub fn take_uvr_error(&mut self, model: usize) -> Option<String> {
        let e = self.uvr(model).error;
        for p in uvr_parts(model) {
            if let Some(j) = self.jobs.iter().find(|j| j.model == p && j.phase() == Phase::Failed) {
                j.set(Phase::Idle);
            }
        }
        e
    }
    pub fn cancel_uvr(&mut self, model: usize) {
        for p in uvr_parts(model) {
            if let Some(j) = self.jobs.iter().find(|j| j.model == p) {
                j.cancel();
            }
        }
    }

    /// Start (or resume) downloading `model` in the background.
    pub fn start(&mut self, model: impl Into<Model>) {
        let model = model.into();
        let j = self.get(model);
        if j.busy() || model.installed() {
            return;
        }
        j.cancel.store(false, Ordering::Relaxed);
        j.done.store(std::fs::metadata(model.part()).map(|m| m.len()).unwrap_or(0), Ordering::Relaxed);
        j.set(Phase::Downloading);
        std::thread::spawn(move || {
            let r = download(&j);
            match r {
                Err(e) if !j.cancel.load(Ordering::Relaxed) => {
                    *j.error.lock().unwrap() = format!("{e:#}");
                    j.set(Phase::Failed);
                }
                _ => j.set(Phase::Idle),
            }
        });
    }

    pub fn any_busy(&self) -> bool {
        self.jobs.iter().any(|j| j.busy())
    }
}

const RETRY_DELAYS: [u64; 3] = [2, 5, 10];
const CHUNK: usize = 1 << 20;

/// An exclusive lock on a file, so two Karvus processes don't download the same model.
/// (The lock lasts as long as the file is open.)
struct FileLock(#[allow(dead_code)] std::fs::File);

impl FileLock {
    fn try_new(path: &std::path::Path) -> Option<Self> {
        crate::platform::try_lock_file(path).map(Self)
    }
}

fn download(j: &Download) -> Result<()> {
    let model = j.model;
    let e = model.entry();
    if model.in_place() {
        return Ok(());
    }
    if model.path().exists() && matches!(model, Model::Uvr(_)) {
        return Err(anyhow!("there is another {} already", model.path().display()));
    }
    // (kept from here on: the folder may be changed in Settings meanwhile)
    let (path, part) = (model.path(), model.part());
    let dir = path.parent().ok_or_else(|| anyhow!("no models folder"))?.to_path_buf();
    std::fs::create_dir_all(&dir).map_err(|e| anyhow!("could not make {}: {e}", dir.display()))?;
    // (not next to the model: that can be UVR's folder)
    let locks = crate::platform::cache_base().join("karvus").join("locks");
    let _ = std::fs::create_dir_all(&locks);
    let _lock = FileLock::try_new(&locks.join(format!("{}.lock", e.file))).ok_or_else(|| anyhow!("another Karvus is already downloading this model"))?;
    // parts of other releases of this file
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for f in rd.flatten() {
            let n = f.file_name().to_string_lossy().to_string();
            if n.starts_with(e.file) && n.ends_with(".part") && f.path() != part {
                let _ = std::fs::remove_file(f.path());
            }
        }
    }
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_connect(Some(std::time::Duration::from_secs(30))).timeout_recv_body(Some(std::time::Duration::from_secs(60))).max_redirects(5).http_status_as_error(false).https_only(true).build().into();
    let mut failed = 0;
    loop {
        let have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        if have == e.bytes {
            break;
        }
        match attempt(j, &agent, &part, have) {
            Ok(()) => continue,
            Err((err, retry)) => {
                if j.cancel.load(Ordering::Relaxed) {
                    return Ok(());
                }
                if !retry {
                    return Err(err);
                }
                if std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0) > have {
                    failed = 0;
                }
                if failed == RETRY_DELAYS.len() {
                    return Err(err);
                }
                for _ in 0..RETRY_DELAYS[failed] * 10 {
                    if j.cancel.load(Ordering::Relaxed) {
                        return Ok(());
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                failed += 1;
            }
        }
    }
    j.set(Phase::Verifying);
    let mut h = Sha256::new();
    let mut f = std::fs::File::open(&part)?;
    let mut buf = vec![0u8; CHUNK];
    loop {
        if j.cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    let digest: String = h.finalize().iter().map(|b| format!("{b:02x}")).collect();
    // (UVR's oldest files have no published checksum: https and the exact size have to do)
    if !digest.starts_with(e.sha256) {
        let _ = std::fs::remove_file(&part);
        return Err(anyhow!("the download was corrupted: try again"));
    }
    std::fs::rename(&part, &path)?;
    if let Model::Stems(s) = model {
        s.downloaded()?;
    }
    if let Model::Uvr(_) = model {
        crate::separate::refresh();
    }
    Ok(())
}

/// One request, from where the part file ends. Err: (why, worth retrying).
fn attempt(j: &Download, agent: &ureq::Agent, part: &std::path::Path, mut offset: u64) -> std::result::Result<(), (anyhow::Error, bool)> {
    let e = j.model.entry();
    if offset > e.bytes {
        let _ = std::fs::remove_file(part);
        offset = 0;
    }
    j.done.store(offset, Ordering::Relaxed);
    let mut req = agent.get(&j.model.url());
    if offset > 0 {
        req = req.header("Range", &format!("bytes={offset}-"));
    }
    let resp = req.call().map_err(|err| (anyhow!("could not reach huggingface.co: {err}"), true))?;
    let status = resp.status().as_u16();
    match status {
        206 => {
            let cr = resp.headers().get("content-range").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
            let total_ok = cr.rsplit('/').next().and_then(|t| t.parse::<u64>().ok()) == Some(e.bytes);
            if !cr.starts_with(&format!("bytes {offset}-")) || !total_ok {
                let _ = std::fs::remove_file(part);
                return Err((anyhow!("unexpected answer from the server"), true));
            }
        }
        200 => {
            // the whole file
            offset = 0;
            j.done.store(0, Ordering::Relaxed);
            let _ = std::fs::remove_file(part);
        }
        416 => {
            let _ = std::fs::remove_file(part);
            return Err((anyhow!("the partial download could not be resumed"), true));
        }
        s => return Err((anyhow!("the server answered HTTP {s}"), s >= 500)),
    }
    let mut out = std::fs::OpenOptions::new().create(true).append(true).open(part).map_err(|err| (anyhow!("could not write {}: {err}", part.display()), false))?;
    let mut body = resp.into_body();
    let mut r = body.as_reader();
    let mut buf = vec![0u8; CHUNK];
    let mut got = offset;
    loop {
        if j.cancel.load(Ordering::Relaxed) {
            return Err((anyhow!("cancelled"), false));
        }
        let n = match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(err) => return Err((anyhow!("the connection dropped: {err}"), true)),
        };
        if got + n as u64 > e.bytes {
            return Err((anyhow!("the server sent more than the expected size"), false));
        }
        out.write_all(&buf[..n]).map_err(|err| (anyhow!("could not write {}: {err}", part.display()), false))?;
        got += n as u64;
        j.done.store(got, Ordering::Relaxed);
    }
    out.flush().map_err(|err| (anyhow!("{err}"), false))?;
    if got != e.bytes {
        return Err((anyhow!("the connection dropped"), true));
    }
    Ok(())
}

/// Where the MuScriptor helper comes from.
pub enum Helper {
    /// Linked into karvus (built by build.rs): run as `karvus --muscriptor-helper`.
    BuiltIn(PathBuf),
    /// A separate karvus-muscriptor program.
    Program(PathBuf),
}

impl Helper {
    /// The command that runs it; add the helper's own arguments.
    pub fn command(&self) -> std::process::Command {
        match self {
            Self::BuiltIn(exe) => {
                let mut c = std::process::Command::new(exe);
                c.arg(HELPER_ARG);
                c
            }
            Self::Program(p) => std::process::Command::new(p),
        }
    }
    /// The command that separates stems.
    pub fn separate_command(&self) -> std::process::Command {
        let mut c = std::process::Command::new(match self {
            Self::BuiltIn(p) | Self::Program(p) => p,
        });
        c.arg(match self {
            Self::BuiltIn(_) => SEPARATE_ARG,
            Self::Program(_) => "separate",
        });
        c
    }
    pub fn describe(&self) -> String {
        match self {
            Self::BuiltIn(_) => "built in".into(),
            Self::Program(p) => p.display().to_string(),
        }
    }
}

/// The argument that makes karvus run the built-in helper (main.rs).
pub const HELPER_ARG: &str = "--muscriptor-helper";

/// The argument that makes karvus run the stem separation helper.
pub const SEPARATE_ARG: &str = "--separate-helper";

/// The MuScriptor helper: the program set in Settings or in `$KARVUS_MUSCRIPTOR`, the one
/// built into karvus, or a `karvus-muscriptor` next to the karvus binary or on the PATH.
pub fn helper() -> Option<Helper> {
    let set = [crate::settings::get().helper, std::env::var_os("KARVUS_MUSCRIPTOR").map(PathBuf::from)];
    if let Some(p) = set.into_iter().flatten().find(|p| p.is_file()) {
        return Some(Helper::Program(p));
    }
    if cfg!(muscriptor) {
        if let Ok(exe) = crate::platform::self_exe() {
            return Some(Helper::BuiltIn(exe));
        }
    }
    let name = crate::platform::exe_name("karvus-muscriptor");
    let next_to = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join(&name)));
    let on_path = std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join(&name)).find(|p| p.is_file()));
    next_to.filter(|p| p.is_file()).or(on_path).map(Helper::Program)
}

/// Runs the built-in helper with `args` (the first one names it: `HELPER_ARG` or
/// `SEPARATE_ARG`) and returns its exit code. Without it (built without CMake), says so.
pub fn helper_main(args: &[std::ffi::OsString]) -> i32 {
    #[cfg(muscriptor)]
    {
        use std::ffi::{CString, c_char, c_int};
        unsafe extern "C" {
            fn karvus_muscriptor_main(argc: c_int, argv: *mut *mut c_char) -> c_int;
            fn karvus_separate_main(argc: c_int, argv: *mut *mut c_char) -> c_int;
        }
        #[cfg(unix)]
        let bytes = |a: &std::ffi::OsString| std::os::unix::ffi::OsStrExt::as_bytes(a.as_os_str()).to_vec();
        #[cfg(not(unix))]
        let bytes = |a: &std::ffi::OsString| a.to_string_lossy().into_owned().into_bytes();
        let owned: Vec<CString> = args.iter().map(|a| CString::new(bytes(a)).unwrap_or_default()).collect();
        let mut argv: Vec<*mut c_char> = owned.iter().map(|a| a.as_ptr() as *mut c_char).collect();
        argv.push(std::ptr::null_mut());
        // SAFETY: argv holds argc NUL-terminated strings (kept alive by `owned`) and a final null
        unsafe {
            if args.first().is_some_and(|a| a == SEPARATE_ARG) { karvus_separate_main(owned.len() as c_int, argv.as_mut_ptr()) } else { karvus_muscriptor_main(owned.len() as c_int, argv.as_mut_ptr()) }
        }
    }
    #[cfg(not(muscriptor))]
    {
        let _ = args;
        eprintln!("error this karvus was built without MuScriptor (see BUILDING.md)");
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_move() {
        let base = std::env::temp_dir().join(format!("karvus_models_move_{}", std::process::id()));
        let (a, b) = (base.join("a"), base.join("b"));
        std::fs::create_dir_all(&a).unwrap();
        let f = ModelSize::Small.entry().file;
        std::fs::write(a.join(f), b"model").unwrap();
        std::fs::write(a.join(format!("{f}.abc.part")), b"part").unwrap();
        std::fs::write(a.join(format!("{f}.lock")), b"").unwrap();
        std::fs::write(a.join("other.txt"), b"x").unwrap();
        assert_eq!(move_models(&a, &b).unwrap(), 2);
        assert_eq!(std::fs::read(b.join(f)).unwrap(), b"model");
        assert!(!a.join(f).exists() && a.join("other.txt").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn manifest() {
        for s in ModelSize::ALL {
            let e = s.entry();
            assert_eq!(e.sha256.len(), 64);
            assert!(s.url().starts_with("https://huggingface.co/DamRsn/muscriptor-gguf/resolve/") && s.url().ends_with(e.file));
            assert!(s.part().to_string_lossy().ends_with(".part"));
        }
    }
}
