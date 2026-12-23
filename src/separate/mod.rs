//! Stem separation: splits a mix into vocals, drums, bass and so on with BS-RoFormer and
//! Mel-Band RoFormer models, run by the helper (`tools/separate/separate.cpp`) in a child
//! process.
//!
//! The models live where Ultimate Vocal Remover keeps them, under the same names, so a model
//! either program has downloaded is there for both. A UVR models folder has `MDX_Net_Models`
//! with the `.ckpt` files, their settings in `MDX_Net_Models/model_data`, and UVR tells them
//! apart by the MD5 of the last 10,000 KiB of a file. UVR's own files are never changed.

pub mod catalog;
pub mod ckpt;
pub mod config;
pub mod gguf;

use crate::audio::AudioBuf;
use crate::models::Entry;
use anyhow::{Context, Result, anyhow, bail};
use config::Config;
use std::collections::HashMap;
use std::io::{BufRead, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};

/// Models Karvus put into its own folder can be deleted from here; UVR's never are.
pub fn is_own(path: &Path) -> bool {
    path.starts_with(own_dir())
}

const MODELS: &str = "MDX_Net_Models";
const SIX_MD5: &str = "e7c4f9b1bbefadff710d7865d307249f";
const SIX_YAML: &str = "BS-Roformer-SW.yaml";
const SIX_CONFIG: &str = include_str!("../../assets/separate/BS-Roformer-SW.yaml");

/// The models Karvus offers to download.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StemModel {
    Duo,
    Vocals,
    Six,
}

impl StemModel {
    pub const ALL: [StemModel; 3] = [Self::Duo, Self::Vocals, Self::Six];
    pub fn entry(self) -> Entry {
        match self {
            Self::Duo => Entry { file: "becruily_deux.ckpt", bytes: 435_006_815, sha256: "10255c02295bf3e3865d4ee50ff752d7b19b124ed5fd93b147babc4333eda3aa" },
            Self::Vocals => Entry { file: "BS-Roformer-Resurrection.ckpt", bytes: 204_510_749, sha256: "9dbfe5cb572e4ed32a15ec727d7bd06c8d7aba97509e6fda5bc008bb1e0b2dd5" },
            Self::Six => Entry { file: "BS-Roformer-SW.ckpt", bytes: 699_412_152, sha256: "24e7d35ee9c64415673d3fd33e06a67cac2c103c5df6267ba1576459c775916e" },
        }
    }
    pub fn url(self) -> String {
        let at = match self {
            Self::Duo => "becruily/mel-band-roformer-deux/resolve/aec2fffff2ee03d7c0cbde2593276b3172a64757",
            Self::Vocals => "pcunwa/BS-Roformer-Resurrection/resolve/8fc1a62f765e3e738db8394d7e87e379acc4c675",
            Self::Six => "Noshibest/BS-Roformer-SW/resolve/427a4331a8999ce255117a5e9df9ed7f9b148e42",
        };
        format!("https://huggingface.co/{at}/{}", self.entry().file)
    }
    fn md5(self) -> &'static str {
        match self {
            Self::Duo => "22441da3954e85691f3ed8127969785f",
            Self::Vocals => "46c876c0b20fda799dda71d5d4194a3b",
            Self::Six => SIX_MD5,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Duo => "Vocals + instrumental",
            Self::Vocals => "Vocals, smaller",
            Self::Six => "6 stems",
        }
    }
    pub fn help(self) -> &'static str {
        match self {
            Self::Duo => "Mel-Band RoFormer Deux by becruily, CC BY-NC 4.0 (non-commercial)",
            Self::Vocals => "BS-RoFormer Resurrection by unwa, no licence stated; the instrumental is the rest",
            Self::Six => "BS-RoFormer SW: bass, drums, guitar, piano, vocals, other; MIT says its uploader",
        }
    }
    /// The installed file, under whatever name UVR has it.
    pub fn found(self) -> Option<Found> {
        found().iter().find(|f| f.md5 == self.md5()).cloned()
    }
    pub fn path(self) -> PathBuf {
        dir().join(MODELS).join(self.entry().file)
    }
    /// After a download: tell UVR what the file is, when its own tables don't know it.
    pub fn downloaded(self) -> std::io::Result<()> {
        if self == Self::Six {
            let data = dir().join(MODELS).join("model_data");
            std::fs::create_dir_all(data.join("mdx_c_configs"))?;
            let new = |p: PathBuf, text: &str| if p.exists() { Ok(()) } else { std::fs::write(p, text) };
            new(data.join("mdx_c_configs").join(SIX_YAML), SIX_CONFIG)?;
            new(data.join(format!("{SIX_MD5}.json")), &format!("{{\n    \"config_yaml\": \"{SIX_YAML}\",\n    \"is_roformer\": true,\n    \"model_type\": \"BS-Roformer\",\n    \"is_karaoke\": false\n}}\n"))?;
        }
        refresh();
        Ok(())
    }
}

// ---------------------------------------------------------------- folders

/// Where models go without UVR: laid out as UVR does, so UVR can use it too (its
/// `UVR_MODELS_DIR` or `--models-dir`).
pub fn own_dir() -> PathBuf {
    crate::daw::file::data_dir().join("models").join("uvr")
}

/// The models folders of UVR installs on this computer.
fn uvr_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(d) = std::env::var_os("UVR_MODELS_DIR").filter(|d| !d.is_empty()) {
        v.push(PathBuf::from(d));
    }
    let mut apps = Vec::new();
    if cfg!(windows) {
        for name in ["Ultimate Vocal Remover 6", "Ultimate Vocal Remover"] {
            if let Some(d) = std::env::var_os("LOCALAPPDATA") {
                apps.push(PathBuf::from(d).join("Programs").join(name));
            }
            if let Some(d) = std::env::var_os("ProgramFiles") {
                apps.push(PathBuf::from(d).join(name));
            }
        }
    } else {
        // UVR runs from its source folder there
        let home = crate::platform::home();
        for name in ["ultimatevocalremovergui", "Ultimate Vocal Remover 6", "Ultimate Vocal Remover"] {
            apps.extend([home.join(name), home.join("Applications").join(name), crate::platform::data_base().join(name), PathBuf::from("/opt").join(name)]);
        }
    }
    // (a packaged app may keep its files in _internal)
    v.extend(apps.iter().flat_map(|a| [a.join("models"), a.join("_internal").join("models")]));
    v.retain(|d| d.join(MODELS).is_dir());
    v
}

/// Every folder models are looked for in; downloads go to the first.
pub fn dirs() -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = crate::settings::get().uvr_dir.into_iter().collect();
    v.extend(uvr_dirs());
    v.push(own_dir());
    let mut seen = std::collections::HashSet::new();
    v.retain(|d| seen.insert(d.canonicalize().unwrap_or_else(|_| d.clone())));
    v
}

/// Where downloads go.
pub fn dir() -> PathBuf {
    dirs().swap_remove(0)
}

/// A UVR models folder from whatever the user picked: the folder itself, the program's, or
/// `MDX_Net_Models` inside it.
pub fn models_folder(picked: &Path) -> PathBuf {
    if picked.file_name().is_some_and(|n| n == MODELS) {
        return picked.parent().unwrap_or(picked).to_path_buf();
    }
    [picked.join("models"), picked.join("_internal").join("models")].into_iter().find(|d| d.join(MODELS).is_dir()).unwrap_or_else(|| picked.to_path_buf())
}

// ---------------------------------------------------------------- models

/// A model file on this computer.
#[derive(Clone, Debug)]
pub struct Found {
    pub path: PathBuf,
    pub name: String,
    pub md5: String,
    /// How to run it, or why it can't.
    pub config: std::result::Result<Config, String>,
}

impl Found {
    /// The names of all it gives.
    pub fn stems(&self) -> Vec<String> {
        self.config.as_ref().map_or_else(|_| Vec::new(), |c| {
            let (mut v, rest) = c.names();
            v.extend(rest);
            v
        })
    }
}

/// UVR's name for a file: the MD5 of its last 10,000 KiB.
fn tail_md5(path: &Path) -> std::io::Result<String> {
    use md5::Digest;
    const TAIL: u64 = 10_000 * 1024;
    let mut f = std::fs::File::open(path)?;
    let len = f.metadata()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(TAIL)))?;
    let mut v = Vec::new();
    f.take(TAIL).read_to_end(&mut v)?;
    Ok(md5::Md5::digest(&v).iter().map(|b| format!("{b:02x}")).collect())
}

fn read_small(path: &Path) -> Option<String> {
    let mut s = String::new();
    std::fs::File::open(path).ok()?.take(1 << 20).read_to_string(&mut s).ok()?;
    Some(s)
}

/// The config of a model: what its folder says, then what is known of it.
fn config_of(folder: &Path, file: &Path, md5: &str) -> std::result::Result<Config, String> {
    let data = folder.join(MODELS).join("model_data");
    let named = |table: Option<&serde_json::Value>| -> Option<std::result::Result<Config, String>> {
        let t = table?;
        let y = t.get("config_yaml")?.as_str()?;
        // the networks UVR tells apart only here
        if let Some(k) = t.get("model_type").and_then(|k| k.as_str()).filter(|k| !["BS-Roformer", "MelBand-Roformer"].contains(k)) {
            return Some(Err(format!("{k} models don't run in Karvus")));
        }
        let name = Path::new(y).file_name()?.to_str()?;
        match read_small(&data.join("mdx_c_configs").join(name)) {
            Some(text) => Some(Config::parse(name, &text).map_err(|e| e.to_string())),
            None => config::known_yaml(name).map(Ok),
        }
    };
    let json = |p: PathBuf| read_small(&p).and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok());
    if let Some(c) = named(json(data.join(format!("{md5}.json"))).as_ref()) {
        return c;
    }
    if let Some(c) = config::known(md5) {
        return Ok(c);
    }
    if let Some(c) = named(json(data.join("model_data.json")).as_ref().and_then(|t| t.get(md5))) {
        return c;
    }
    // a config next to the model
    let beside = file.with_extension("yaml");
    match read_small(&beside) {
        Some(text) => Config::parse(&beside.file_name().unwrap_or_default().to_string_lossy(), &text).map_err(|e| e.to_string()),
        None => Err("not a RoFormer model Karvus knows (put its .yaml next to it)".into()),
    }
}

/// Hashes by (path, size, date): a scan only reads what changed.
type Hashes = HashMap<(PathBuf, u64, Option<std::time::SystemTime>), String>;
static HASHES: Mutex<Option<Hashes>> = Mutex::new(None);

/// Look for models now (reads up to 10 MB of each new file).
pub fn scan() -> Vec<Found> {
    scan_in(&dirs())
}

fn scan_in(dirs: &[PathBuf]) -> Vec<Found> {
    let mut out: Vec<Found> = Vec::new();
    for folder in dirs {
        let Ok(rd) = std::fs::read_dir(folder.join(MODELS)) else { continue };
        let mut files: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "ckpt")).collect();
        files.sort();
        for path in files {
            let Ok(m) = std::fs::metadata(&path) else { continue };
            let key = (path.clone(), m.len(), m.modified().ok());
            let have = HASHES.lock().unwrap().get_or_insert_default().get(&key).cloned();
            let md5 = match have {
                Some(h) => h,
                None => {
                    let Ok(h) = tail_md5(&path) else { continue };
                    HASHES.lock().unwrap().get_or_insert_default().insert(key, h.clone());
                    h
                }
            };
            if out.iter().any(|f| f.md5 == md5) {
                continue;
            }
            let name = StemModel::ALL.iter().find(|s| s.md5() == md5).map(|s| s.label().to_string()).or_else(|| catalog::all().iter().find(|m| m.md5 == md5).map(|m| m.label())).unwrap_or_else(|| path.file_stem().unwrap_or_default().to_string_lossy().into_owned());
            out.push(Found { config: config_of(folder, &path, &md5), name, md5, path });
        }
    }
    out
}

/// The last scan, when it was, and whether another is running.
#[derive(Default)]
struct Scanned {
    list: Arc<Vec<Found>>,
    /// Which models of UVR's list are here.
    uvr: Arc<std::collections::HashSet<usize>>,
    at: Option<std::time::Instant>,
    running: bool,
}
static SCANNED: Mutex<Option<Scanned>> = Mutex::new(None);

/// The models found, for drawing: never waits, looks again in the background every few
/// seconds while it is asked.
pub fn found() -> Arc<Vec<Found>> {
    let mut g = SCANNED.lock().unwrap();
    let s = g.get_or_insert_default();
    if !s.running && s.at.is_none_or(|t| t.elapsed().as_secs() >= 3) {
        s.running = true;
        std::thread::spawn(|| {
            refresh();
        });
    }
    s.list.clone()
}

/// Look again right away (a download finished, another folder).
pub fn refresh() {
    let list = Arc::new(scan());
    let uvr = Arc::new(catalog::all().iter().enumerate().filter(|(_, m)| m.installed(&list)).map(|(i, _)| i).collect());
    *SCANNED.lock().unwrap() = Some(Scanned { list, uvr, at: Some(std::time::Instant::now()), running: false });
}

/// The models of UVR's list that are here, as of the last scan (`found` keeps it going).
pub fn installed_uvr() -> Arc<std::collections::HashSet<usize>> {
    SCANNED.lock().unwrap().as_ref().map(|s| s.uvr.clone()).unwrap_or_default()
}

/// Whether the first scan is still running.
pub fn looking() -> bool {
    SCANNED.lock().unwrap().as_ref().is_none_or(|s| s.at.is_none())
}

/// The model called `name` (as listed, or duo / vocals / six), or the first that runs.
pub fn pick<'a>(all: &'a [Found], name: Option<&str>) -> Result<&'a Found> {
    let Some(n) = name.filter(|n| !n.is_empty()) else {
        let first = StemModel::ALL.iter().find_map(|m| all.iter().find(|f| f.md5 == m.md5()));
        return first.or_else(|| all.iter().find(|f| f.config.is_ok())).ok_or_else(|| anyhow!("no separation model yet: download one (Settings, Models)"));
    };
    let short = StemModel::ALL.iter().find(|m| format!("{m:?}").eq_ignore_ascii_case(n));
    match short {
        Some(m) => all.iter().find(|f| f.md5 == m.md5()).ok_or_else(|| anyhow!("{} isn't downloaded", m.label())),
        None => all.iter().find(|f| f.name.eq_ignore_ascii_case(n)).ok_or_else(|| anyhow!("there is no model called {n}; there are: {}", all.iter().map(|f| f.name.as_str()).collect::<Vec<_>>().join(", "))),
    }
}

// ---------------------------------------------------------------- separating

pub struct Stems {
    pub stems: Vec<(String, AudioBuf)>,
    /// What it ran on.
    pub device: String,
}

/// A folder of its own for the files of one separation, removed when done.
struct Work(PathBuf);

impl Work {
    fn new() -> Result<Self> {
        use std::sync::atomic::AtomicU64;
        static N: AtomicU64 = AtomicU64::new(0);
        let base = crate::platform::cache_base().join("karvus").join("separate");
        std::fs::create_dir_all(&base)?;
        // what a Karvus that crashed left behind
        for e in std::fs::read_dir(&base)?.flatten() {
            let pid = e.file_name().to_string_lossy().split('-').next().and_then(|p| p.parse::<u32>().ok());
            if pid.is_some_and(|p| p != std::process::id() && !crate::platform::karvus_running(p)) {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
        let d = base.join(format!("{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir(&d)?;
        Ok(Self(d))
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const RATE: u32 = 44100;

/// Two channels at 44.1 kHz.
fn prepare(buf: &AudioBuf) -> [Vec<f32>; 2] {
    let n = (buf.len() as f64 * RATE as f64 / buf.sample_rate.max(1) as f64).round() as usize;
    let one = |c: usize| {
        let x = &buf.channels[c.min(buf.num_channels() - 1)];
        if buf.sample_rate == RATE { x.clone() } else { crate::dsp::resample::resample_to_len(x, n, crate::dsp::resample::Interp::Sinc) }
    };
    let l = one(0);
    let r = if buf.num_channels() > 1 { one(1) } else { l.clone() };
    [l, r]
}

/// Split `buf` into stems with `model`. `progress` gets per mille, `phase` what it's doing.
pub fn separate(buf: &AudioBuf, model: &Found, gpu: bool, progress: &AtomicU32, phase: &Mutex<String>, cancel: &AtomicBool) -> Result<Stems> {
    use std::process::Stdio;
    let config = model.config.as_ref().map_err(|e| anyhow!("{}: {e}", model.name))?;
    if buf.is_empty() {
        bail!("there is no audio");
    }
    let helper = crate::models::helper().ok_or_else(|| anyhow!("this Karvus was built without the separation engine (see BUILDING.md)"))?;
    let set = |s: &str, f: f32| {
        *phase.lock().unwrap() = s.into();
        progress.store((f.clamp(0.0, 1.0) * 1000.0) as u32, Ordering::Relaxed);
    };
    let stop = || cancel.load(Ordering::Relaxed);
    let work = Work::new()?;
    set("Reading the model", 0.0);
    let net = work.0.join("model.gguf");
    gguf::convert(&model.path, config, &net, &|f| {
        progress.store((f * 50.0) as u32, Ordering::Relaxed);
        !stop()
    })?;
    set("Preparing audio", 0.05);
    let mix = prepare(buf);
    let audio = work.0.join("mix.f32");
    std::fs::write(&audio, mix[0].iter().zip(&mix[1]).flat_map(|(l, r)| [*l, *r]).flat_map(f32::to_le_bytes).collect::<Vec<u8>>()).context("writing the audio (is the disk full?)")?;
    let out = work.0.join("stem");
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    let mut cmd = helper.separate_command();
    cmd.arg("--model").arg(&net).arg("--audio").arg(&audio).arg("--out").arg(&out).arg("--device").arg(if gpu { "auto" } else { "cpu" });
    // leave a core or two for the audio
    cmd.arg("--threads").arg(cores.saturating_sub(2).max(1).to_string());
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("starting the separation")?;
    let mut stdin = child.stdin.take();
    let mut stdout = child.stdout.take().expect("piped");
    let out_thread = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    // its messages on their own thread, so a cancel doesn't wait for the next one
    let (tx, lines) = std::sync::mpsc::channel();
    let stderr = child.stderr.take().expect("piped");
    std::thread::spawn(move || {
        for l in std::io::BufReader::new(stderr).lines().map_while(|l| l.ok()) {
            if tx.send(l).is_err() {
                break;
            }
        }
    });
    let mut error = String::new();
    let mut asked = None;
    loop {
        if stop() && asked.is_none() {
            // a closed stdin cancels the helper
            stdin.take();
            asked = Some(std::time::Instant::now());
        }
        if asked.is_some_and(|t| t.elapsed().as_secs() >= 5) {
            let _ = child.kill();
        }
        let line = match lines.recv_timeout(std::time::Duration::from_millis(100)) {
            Ok(l) => l,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => break,
        };
        let mut it = line.split_whitespace();
        match (it.next(), it.next(), it.next().and_then(|v| v.parse::<f32>().ok())) {
            (Some("progress"), Some("load"), _) => set("Loading the model", 0.06),
            (Some("progress"), Some("separate"), Some(f)) => set("Separating", 0.1 + 0.8 * f),
            (Some("progress"), Some("write"), Some(f)) => set("Writing the stems", 0.9 + 0.05 * f),
            (Some("error"), ..) => error = line.trim_start_matches("error ").to_string(),
            _ => {}
        }
    }
    drop(stdin);
    let status = child.wait()?;
    let said = out_thread.join().unwrap_or_default();
    if stop() {
        bail!("cancelled");
    }
    if !status.success() {
        bail!("the separation failed: {}", if error.is_empty() { format!("{status}") } else { error });
    }
    #[derive(serde::Deserialize)]
    struct Said {
        device: String,
        stems: usize,
    }
    let said: Said = serde_json::from_str(said.trim()).context("reading the separation's output")?;
    let (names, rest) = config.names();
    if said.stems != names.len() {
        bail!("the model made {} stems, not {}", said.stems, names.len());
    }
    set("Reading the stems", 0.95);
    let back = |x: [Vec<f32>; 2]| {
        let ch = x.into_iter().map(|c| if buf.sample_rate == RATE { c } else { crate::dsp::resample::resample_to_len(&c, buf.len(), crate::dsp::resample::Interp::Sinc) }).collect();
        AudioBuf::from_channels(ch, buf.sample_rate)
    };
    let mut stems = Vec::new();
    for (i, name) in names.into_iter().enumerate() {
        let raw = std::fs::read(work.0.join(format!("stem.{i}.f32"))).context("reading a stem")?;
        let mut ch = [vec![0.0f32; mix[0].len()], vec![0.0f32; mix[0].len()]];
        for (k, s) in raw.chunks_exact(8).enumerate().take(mix[0].len()) {
            ch[0][k] = f32::from_le_bytes([s[0], s[1], s[2], s[3]]);
            ch[1][k] = f32::from_le_bytes([s[4], s[5], s[6], s[7]]);
        }
        let left = rest.clone().map(|r| {
            let sub = |c: usize| mix[c].iter().zip(&ch[c]).map(|(m, s)| m - s).collect();
            (r, back([sub(0), sub(1)]))
        });
        stems.push((name, back(ch)));
        stems.extend(left);
    }
    Ok(Stems { stems, device: said.device })
}

/// A separation running on its own thread.
pub struct Job {
    pub progress: Arc<AtomicU32>,
    pub phase: Arc<Mutex<String>>,
    cancel: Arc<AtomicBool>,
    pub rx: Receiver<Result<Stems>>,
}

impl Job {
    pub fn start(buf: AudioBuf, model: Found, gpu: bool) -> Self {
        let (progress, phase, cancel) = (Arc::new(AtomicU32::new(0)), Arc::new(Mutex::new(String::new())), Arc::new(AtomicBool::new(false)));
        let (tx, rx) = std::sync::mpsc::channel();
        let (p, ph, c) = (progress.clone(), phase.clone(), cancel.clone());
        std::thread::spawn(move || {
            let _ = tx.send(separate(&buf, &model, gpu, &p, &ph, &c));
        });
        Self { progress, phase, cancel, rx }
    }
    pub fn fraction(&self) -> f32 {
        self.progress.load(Ordering::Relaxed) as f32 / 1000.0
    }
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("karvus_sep_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join(MODELS).join("model_data").join("mdx_c_configs")).unwrap();
        d
    }

    #[test]
    fn downloads_are_known() {
        for m in StemModel::ALL {
            let e = m.entry();
            assert_eq!((e.sha256.len(), m.md5().len()), (64, 32));
            assert!(m.url().starts_with("https://huggingface.co/") && m.url().ends_with(e.file));
            assert!(config::known(m.md5()).is_some(), "{}", e.file);
        }
    }

    /// Models in a UVR folder: known by their settings there, or refused with a reason.
    #[test]
    fn a_uvr_folder() {
        let d = scratch("folder");
        let m = d.join(MODELS);
        let good = "audio:\n  chunk_size: 352800\nmodel:\n  dim: 256\n  depth: 12\n  stereo: true\n  num_bands: 60\ntraining:\n  instruments: [vocals, other]\n  target_instrument: vocals\n";
        for (f, data) in [("a.ckpt", "aaa"), ("b.ckpt", "bbb"), ("c.ckpt", "ccc"), ("d.ckpt", "ddd"), ("copy.ckpt", "aaa"), ("e.onnx", "eee")] {
            std::fs::write(m.join(f), data).unwrap();
        }
        let h = |f: &str| tail_md5(&m.join(f)).unwrap();
        assert_eq!(h("a.ckpt"), "47bce5c74f589f4867dbd57e9ca9f808");
        std::fs::write(m.join("model_data/mdx_c_configs/mine.yaml"), good).unwrap();
        std::fs::write(m.join(format!("model_data/{}.json", h("a.ckpt"))), r#"{"config_yaml": "mine.yaml", "is_roformer": true}"#).unwrap();
        // one of UVR's tables, naming a config only UVR has (and which it can't reach by path)
        std::fs::write(m.join("model_data/model_data.json"), format!(r#"{{"{}": {{"config_yaml": "../../config_deux_becruily.yaml"}}, "{}": {{"config_yaml": "mine.yaml", "model_type": "SCNet"}}}}"#, h("b.ckpt"), h("c.ckpt"))).unwrap();
        let f = scan_in(std::slice::from_ref(&d));
        let get = |n: &str| f.iter().find(|x| x.name == n);
        assert_eq!(get("a").unwrap().stems(), ["Vocals", "Instrumental"]);
        assert_eq!(get("b").unwrap().stems(), ["Vocals", "Instrumental"]);
        assert!(get("c").unwrap().config.as_ref().unwrap_err().contains("SCNet"));
        assert!(get("d").unwrap().config.is_err());
        assert!(get("copy").is_none() && f.len() == 4, "the same model once, and only .ckpt files");
        std::fs::write(m.join("d.yaml"), good).unwrap();
        assert!(scan_in(std::slice::from_ref(&d)).iter().any(|x| x.name == "d" && x.config.is_ok()));
        // whatever part of it is picked
        assert_eq!((models_folder(&m), models_folder(&d)), (d.clone(), d.clone()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn prepares_stereo_at_44100() {
        let b = AudioBuf::from_channels(vec![vec![0.5; 48000]], 48000);
        let [l, r] = prepare(&b);
        assert_eq!((l.len(), r.len()), (44100, 44100));
        assert!((l[22050] - 0.5).abs() < 1e-3 && l == r);
    }
}
