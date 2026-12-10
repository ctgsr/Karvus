//! Transcription models: the MuScriptor checkpoints, downloaded on demand from Hugging Face,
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
    pub size: ModelSize,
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
            std::fs::metadata(self.size.part()).map(|m| m.len()).unwrap_or(0)
        }
    }
    pub fn progress(&self) -> f32 {
        (self.done() as f64 / self.size.entry().bytes as f64).clamp(0.0, 1.0) as f32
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

/// One download per size for the whole app.
#[derive(Default)]
pub struct Downloads {
    jobs: Vec<Arc<Download>>,
}

impl Downloads {
    pub fn get(&mut self, size: ModelSize) -> Arc<Download> {
        if let Some(j) = self.jobs.iter().find(|j| j.size == size) {
            return j.clone();
        }
        let j = Arc::new(Download { size, phase: AtomicU8::new(0), done: AtomicU64::new(0), cancel: AtomicBool::new(false), error: Mutex::new(String::new()) });
        self.jobs.push(j.clone());
        j
    }

    /// Start (or resume) downloading `size` in the background.
    pub fn start(&mut self, size: ModelSize) {
        let j = self.get(size);
        if j.busy() || size.installed() {
            return;
        }
        j.cancel.store(false, Ordering::Relaxed);
        j.done.store(std::fs::metadata(size.part()).map(|m| m.len()).unwrap_or(0), Ordering::Relaxed);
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
    let size = j.size;
    let e = size.entry();
    if size.installed() {
        return Ok(());
    }
    std::fs::create_dir_all(dir())?;
    let _lock = FileLock::try_new(&dir().join(format!("{}.lock", e.file))).ok_or_else(|| anyhow!("another Karvus is already downloading this model"))?;
    // parts of other releases of this file
    if let Ok(rd) = std::fs::read_dir(dir()) {
        for f in rd.flatten() {
            let n = f.file_name().to_string_lossy().to_string();
            if n.starts_with(e.file) && n.ends_with(".part") && f.path() != size.part() {
                let _ = std::fs::remove_file(f.path());
            }
        }
    }
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_connect(Some(std::time::Duration::from_secs(30))).timeout_recv_body(Some(std::time::Duration::from_secs(60))).max_redirects(5).http_status_as_error(false).https_only(true).build().into();
    let part = size.part();
    let mut failed = 0;
    loop {
        let have = std::fs::metadata(&part).map(|m| m.len()).unwrap_or(0);
        if have == e.bytes {
            break;
        }
        match attempt(j, &agent, have) {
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
    if digest != e.sha256 {
        let _ = std::fs::remove_file(&part);
        return Err(anyhow!("the download was corrupted: try again"));
    }
    std::fs::rename(&part, size.path())?;
    Ok(())
}

/// One request, from where the part file ends. Err: (why, worth retrying).
fn attempt(j: &Download, agent: &ureq::Agent, mut offset: u64) -> std::result::Result<(), (anyhow::Error, bool)> {
    let e = j.size.entry();
    let part = j.size.part();
    if offset > e.bytes {
        let _ = std::fs::remove_file(&part);
        offset = 0;
    }
    j.done.store(offset, Ordering::Relaxed);
    let mut req = agent.get(&j.size.url());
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
                let _ = std::fs::remove_file(&part);
                return Err((anyhow!("unexpected answer from huggingface.co"), true));
            }
        }
        200 => {
            // the whole file
            offset = 0;
            j.done.store(0, Ordering::Relaxed);
            let _ = std::fs::remove_file(&part);
        }
        416 => {
            let _ = std::fs::remove_file(&part);
            return Err((anyhow!("the partial download could not be resumed"), true));
        }
        s => return Err((anyhow!("huggingface.co answered HTTP {s}"), s >= 500)),
    }
    let mut out = std::fs::OpenOptions::new().create(true).append(true).open(&part).map_err(|err| (anyhow!("could not write {}: {err}", part.display()), false))?;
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
            return Err((anyhow!("huggingface.co sent more than the expected size"), false));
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
    pub fn describe(&self) -> String {
        match self {
            Self::BuiltIn(_) => "built in".into(),
            Self::Program(p) => p.display().to_string(),
        }
    }
}

/// The argument that makes karvus run the built-in helper (main.rs).
pub const HELPER_ARG: &str = "--muscriptor-helper";

/// The MuScriptor helper: the program set in Settings or in `$KARVUS_MUSCRIPTOR`, the one
/// built into karvus, or a `karvus-muscriptor` next to the karvus binary or on the PATH.
pub fn helper() -> Option<Helper> {
    let set = [crate::settings::get().helper, std::env::var_os("KARVUS_MUSCRIPTOR").map(PathBuf::from)];
    if let Some(p) = set.into_iter().flatten().find(|p| p.is_file()) {
        return Some(Helper::Program(p));
    }
    if cfg!(muscriptor) {
        if let Ok(exe) = std::env::current_exe() {
            return Some(Helper::BuiltIn(exe));
        }
    }
    let name = crate::platform::exe_name("karvus-muscriptor");
    let next_to = std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join(&name)));
    let on_path = std::env::var_os("PATH").and_then(|p| std::env::split_paths(&p).map(|d| d.join(&name)).find(|p| p.is_file()));
    next_to.filter(|p| p.is_file()).or(on_path).map(Helper::Program)
}

/// Runs the built-in helper with `args` (the first one stands for the program name) and
/// returns its exit code. Without it (built without CMake), says so.
pub fn helper_main(args: &[std::ffi::OsString]) -> i32 {
    #[cfg(muscriptor)]
    {
        use std::ffi::{CString, c_char, c_int};
        unsafe extern "C" {
            fn karvus_muscriptor_main(argc: c_int, argv: *mut *mut c_char) -> c_int;
        }
        #[cfg(unix)]
        let bytes = |a: &std::ffi::OsString| std::os::unix::ffi::OsStrExt::as_bytes(a.as_os_str()).to_vec();
        #[cfg(not(unix))]
        let bytes = |a: &std::ffi::OsString| a.to_string_lossy().into_owned().into_bytes();
        let owned: Vec<CString> = args.iter().map(|a| CString::new(bytes(a)).unwrap_or_default()).collect();
        let mut argv: Vec<*mut c_char> = owned.iter().map(|a| a.as_ptr() as *mut c_char).collect();
        argv.push(std::ptr::null_mut());
        // SAFETY: argv holds argc NUL-terminated strings (kept alive by `owned`) and a final null
        unsafe { karvus_muscriptor_main(owned.len() as c_int, argv.as_mut_ptr()) }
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
