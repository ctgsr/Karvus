//! Rubber Band Library (R2 "faster" and R3 "finer" engines) via its C API.

use crate::audio::AudioBuf;
use std::ffi::c_void;

type State = *mut c_void;

/// The Rubber Band C API, loaded at run time so Karvus builds without it. It is looked for
/// in `$KARVUS_RUBBERBAND` (a file), next to the karvus binary, in the nix shell's library
/// folders and on the system's library path. Without it the Rubber Band algorithms fall
/// back to Karvus's own (see `available`).
struct Api {
    _lib: libloading::Library,
    new: unsafe extern "C" fn(sr: u32, channels: u32, options: i32, time_ratio: f64, pitch_scale: f64) -> State,
    delete: unsafe extern "C" fn(s: State),
    set_expected_input_duration: unsafe extern "C" fn(s: State, n: u32),
    set_max_process_size: unsafe extern "C" fn(s: State, n: u32),
    set_formant_scale: unsafe extern "C" fn(s: State, scale: f64),
    set_pitch_scale: unsafe extern "C" fn(s: State, scale: f64),
    get_start_delay: unsafe extern "C" fn(s: State) -> u32,
    get_preferred_start_pad: unsafe extern "C" fn(s: State) -> u32,
    get_samples_required: unsafe extern "C" fn(s: State) -> u32,
    study: unsafe extern "C" fn(s: State, input: *const *const f32, n: u32, final_: i32),
    process: unsafe extern "C" fn(s: State, input: *const *const f32, n: u32, final_: i32),
    available: unsafe extern "C" fn(s: State) -> i32,
    retrieve: unsafe extern "C" fn(s: State, out: *const *mut f32, n: u32) -> u32,
}

/// File names of the library on this system, most specific first.
const LIB_NAMES: &[&str] = if cfg!(windows) {
    &["rubberband.dll", "librubberband-3.dll", "librubberband.dll", "rubberband-3.dll", "librubberband-2.dll"]
} else if cfg!(target_os = "macos") {
    &["librubberband.3.dylib", "librubberband.dylib", "librubberband.2.dylib"]
} else {
    &["librubberband.so.3", "librubberband.so.2", "librubberband.so"]
};

fn candidates() -> Vec<std::path::PathBuf> {
    use std::path::PathBuf;
    let mut v: Vec<PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("KARVUS_RUBBERBAND") {
        v.push(PathBuf::from(p));
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.to_path_buf())) {
        dirs.push(d);
    }
    dirs.extend(env!("KARVUS_LIB_DIRS").split(':').filter(|d| !d.is_empty()).map(PathBuf::from));
    if cfg!(target_os = "macos") {
        dirs.extend([PathBuf::from("/opt/homebrew/lib"), PathBuf::from("/usr/local/lib")]);
    }
    for d in dirs {
        v.extend(LIB_NAMES.iter().map(|n| d.join(n)).filter(|p| p.is_file()));
    }
    // bare names: the system's own search (ld.so cache; on Windows the exe folder, System32
    // and PATH: platform::init_thread takes the current folder out of it)
    v.extend(LIB_NAMES.iter().map(PathBuf::from));
    v
}

fn load() -> Option<Api> {
    for c in candidates() {
        let Ok(lib) = (unsafe { libloading::Library::new(&c) }) else { continue };
        macro_rules! sym {
            ($n:literal) => {
                match unsafe { lib.get(concat!("rubberband_", $n, "\0").as_bytes()) } {
                    Ok(f) => *f,
                    Err(_) => continue,
                }
            };
        }
        let api = Api {
            new: sym!("new"),
            delete: sym!("delete"),
            set_expected_input_duration: sym!("set_expected_input_duration"),
            set_max_process_size: sym!("set_max_process_size"),
            set_formant_scale: sym!("set_formant_scale"),
            set_pitch_scale: sym!("set_pitch_scale"),
            get_start_delay: sym!("get_start_delay"),
            get_preferred_start_pad: sym!("get_preferred_start_pad"),
            get_samples_required: sym!("get_samples_required"),
            study: sym!("study"),
            process: sym!("process"),
            available: sym!("available"),
            retrieve: sym!("retrieve"),
            _lib: lib,
        };
        return Some(api);
    }
    None
}

fn api() -> Option<&'static Api> {
    static API: std::sync::OnceLock<Option<Api>> = std::sync::OnceLock::new();
    API.get_or_init(load).as_ref()
}

/// Is the Rubber Band library installed? Without it the Rubber Band algorithms use
/// Karvus's own (the phase-locked vocoder for stretching, spectral shifting for pitch).
pub fn available() -> bool {
    api().is_some()
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RbOptions {
    /// R3 "finer" engine (best quality) vs R2 "faster".
    pub finer: bool,
    /// 0 crisp, 1 mixed, 2 smooth (R2).
    pub transients: usize,
    /// 0 compound, 1 percussive, 2 soft (R2).
    pub detector: usize,
    /// Independent phase per bin (R2).
    pub phase_independent: bool,
    /// 0 standard, 1 short, 2 long.
    pub window: usize,
    pub smoothing: bool,
    pub preserve_formants: bool,
    /// 0 high speed, 1 high quality, 2 high consistency.
    pub pitch_mode: usize,
    /// Process stereo channels together (better image, less mono-compatible).
    pub channels_together: bool,
    /// Formant scale override (1.0 = none).
    pub formant_scale: f64,
}

impl Default for RbOptions {
    fn default() -> Self {
        Self {
            finer: true,
            transients: 0,
            detector: 0,
            phase_independent: false,
            window: 0,
            smoothing: false,
            preserve_formants: false,
            pitch_mode: 1,
            channels_together: true,
            formant_scale: 1.0,
        }
    }
}

pub const TRANSIENTS: [&str; 3] = ["Crisp", "Mixed", "Smooth"];
pub const DETECTORS: [&str; 3] = ["Compound", "Percussive", "Soft"];
pub const WINDOWS: [&str; 3] = ["Standard", "Short", "Long"];
pub const PITCH_MODES: [&str; 3] = ["High speed", "High quality", "High consistency"];

impl RbOptions {
    fn flags(&self, realtime: bool) -> i32 {
        let mut f: i32 = if realtime { 0x1 } else { 0x0 };
        f |= [0x0, 0x100, 0x200][self.transients.min(2)];
        f |= [0x0, 0x400, 0x800][self.detector.min(2)];
        if self.phase_independent {
            f |= 0x2000;
        }
        f |= 0x10000; // threading never: we already run on a worker thread
        f |= [0x0, 0x100000, 0x200000][self.window.min(2)];
        if self.smoothing {
            f |= 0x800000;
        }
        if self.preserve_formants {
            f |= 0x01000000;
        }
        f |= [0x0, 0x02000000, 0x04000000][self.pitch_mode.min(2)];
        if self.channels_together {
            f |= 0x10000000;
        }
        if self.finer {
            f |= 0x20000000;
        }
        f
    }
}

/// Offline stretch + pitch. `time_ratio` = output/input length, `pitch_scale` = frequency ratio.
pub fn process(buf: &AudioBuf, time_ratio: f64, pitch_scale: f64, o: &RbOptions) -> AudioBuf {
    let n = buf.len();
    let nch = buf.num_channels().max(1);
    if n == 0 {
        return buf.clone();
    }
    let out_len = ((n as f64) * time_ratio).round().max(1.0) as usize;
    let Some(rb) = api() else { return fallback(buf, time_ratio, pitch_scale, o) };
    unsafe {
        let s = (rb.new)(buf.sample_rate, nch as u32, o.flags(false), time_ratio, pitch_scale);
        if s.is_null() {
            return buf.clone();
        }
        if (o.formant_scale - 1.0).abs() > 1e-6 {
            (rb.set_formant_scale)(s, o.formant_scale);
        }
        const CHUNK: usize = 4096;
        (rb.set_expected_input_duration)(s, n as u32);
        (rb.set_max_process_size)(s, CHUNK as u32);
        // study pass
        let mut pos = 0;
        while pos < n {
            let k = CHUNK.min(n - pos);
            let ptrs: Vec<*const f32> = buf.channels.iter().map(|c| c[pos..].as_ptr()).collect();
            (rb.study)(s, ptrs.as_ptr(), k as u32, (pos + k >= n) as i32);
            pos += k;
        }
        let mut out: Vec<Vec<f32>> = vec![Vec::with_capacity(out_len + CHUNK); nch];
        let mut tmp: Vec<Vec<f32>> = vec![vec![0.0; CHUNK]; nch];
        let drain = |s: State, out: &mut Vec<Vec<f32>>, tmp: &mut Vec<Vec<f32>>| loop {
            let av = (rb.available)(s);
            if av <= 0 {
                break;
            }
            let k = (av as usize).min(CHUNK);
            let ptrs: Vec<*mut f32> = tmp.iter_mut().map(|c| c.as_mut_ptr()).collect();
            let got = (rb.retrieve)(s, ptrs.as_ptr(), k as u32) as usize;
            for c in 0..nch {
                out[c].extend_from_slice(&tmp[c][..got]);
            }
            if got == 0 {
                break;
            }
        };
        pos = 0;
        while pos < n {
            let k = CHUNK.min(n - pos);
            let ptrs: Vec<*const f32> = buf.channels.iter().map(|c| c[pos..].as_ptr()).collect();
            (rb.process)(s, ptrs.as_ptr(), k as u32, (pos + k >= n) as i32);
            pos += k;
            drain(s, &mut out, &mut tmp);
        }
        drain(s, &mut out, &mut tmp);
        (rb.delete)(s);
        for c in out.iter_mut() {
            c.resize(out_len, 0.0);
        }
        AudioBuf::from_channels(out, buf.sample_rate)
    }
}

/// Time-varying pitch (keeps length) using the realtime engine, chunk by chunk.
pub fn pitch_curve(buf: &AudioBuf, ratio_at: &(dyn Fn(usize) -> f64 + Sync), o: &RbOptions) -> AudioBuf {
    let n = buf.len();
    let nch = buf.num_channels().max(1);
    if n == 0 {
        return buf.clone();
    }
    let Some(rb) = api() else { return fallback_curve(buf, ratio_at, o) };
    unsafe {
        let s = (rb.new)(buf.sample_rate, nch as u32, o.flags(true), 1.0, ratio_at(0).clamp(0.01, 100.0));
        if s.is_null() {
            return buf.clone();
        }
        if (o.formant_scale - 1.0).abs() > 1e-6 {
            (rb.set_formant_scale)(s, o.formant_scale);
        }
        const CHUNK: usize = 256;
        (rb.set_max_process_size)(s, CHUNK as u32);
        let pad = (rb.get_preferred_start_pad)(s) as usize;
        let delay = (rb.get_start_delay)(s) as usize;
        let total_in = pad + n + delay + CHUNK * 4;
        let input: Vec<Vec<f32>> = buf
            .channels
            .iter()
            .map(|c| {
                let mut v = vec![0.0; pad];
                v.extend_from_slice(c);
                v.resize(total_in, 0.0);
                v
            })
            .collect();
        let mut out: Vec<Vec<f32>> = vec![Vec::with_capacity(n + delay + CHUNK); nch];
        let mut tmp: Vec<Vec<f32>> = vec![vec![0.0; 8192]; nch];
        let mut pos = 0usize;
        while pos < total_in && out[0].len() < n + delay {
            let need = ((rb.get_samples_required)(s) as usize).clamp(1, CHUNK).min(total_in - pos);
            let src = pos.saturating_sub(pad).min(n.saturating_sub(1));
            (rb.set_pitch_scale)(s, ratio_at(src).clamp(0.01, 100.0));
            let ptrs: Vec<*const f32> = input.iter().map(|c| c[pos..].as_ptr()).collect();
            (rb.process)(s, ptrs.as_ptr(), need as u32, (pos + need >= total_in) as i32);
            pos += need;
            loop {
                let av = (rb.available)(s);
                if av <= 0 {
                    break;
                }
                let k = (av as usize).min(8192);
                let ptrs: Vec<*mut f32> = tmp.iter_mut().map(|c| c.as_mut_ptr()).collect();
                let got = (rb.retrieve)(s, ptrs.as_ptr(), k as u32) as usize;
                for c in 0..nch {
                    out[c].extend_from_slice(&tmp[c][..got]);
                }
                if got == 0 {
                    break;
                }
            }
        }
        (rb.delete)(s);
        for c in out.iter_mut() {
            c.drain(0..delay.min(c.len()));
            c.resize(n, 0.0);
        }
        AudioBuf::from_channels(out, buf.sample_rate)
    }
}

/// Without the library: the phase-locked vocoder with transient resets, then a spectral
/// pitch shift (formants kept when asked).
fn fallback(buf: &AudioBuf, time_ratio: f64, pitch_scale: f64, o: &RbOptions) -> AudioBuf {
    use crate::dsp::stretch::{stretch, StretchAlgo, StretchParams};
    let mut out = buf.clone();
    if (time_ratio - 1.0).abs() > 1e-9 {
        out = stretch(buf, time_ratio, &StretchParams { algo: StretchAlgo::PvTransient, ..Default::default() });
    }
    if (pitch_scale - 1.0).abs() > 1e-9 {
        out = fallback_curve(&out, &|_| pitch_scale, o);
    }
    out
}

fn fallback_curve(buf: &AudioBuf, ratio_at: &(dyn Fn(usize) -> f64 + Sync), o: &RbOptions) -> AudioBuf {
    use crate::dsp::pitch::{shift_curve, PitchAlgo, PitchParams};
    let formant_shift = if (o.formant_scale - 1.0).abs() > 1e-6 { (12.0 * o.formant_scale.log2()) as f32 } else { 0.0 };
    let p = PitchParams { algo: PitchAlgo::Spectral, preserve_formants: o.preserve_formants, formant_shift, ..Default::default() };
    shift_curve(buf, ratio_at, &p)
}
