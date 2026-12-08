//! Rubber Band Library (R2 "faster" and R3 "finer" engines) via its C API.

use crate::audio::AudioBuf;
use std::ffi::c_void;

type State = *mut c_void;

unsafe extern "C" {
    fn rubberband_new(sr: u32, channels: u32, options: i32, time_ratio: f64, pitch_scale: f64) -> State;
    fn rubberband_delete(s: State);
    fn rubberband_set_expected_input_duration(s: State, n: u32);
    fn rubberband_set_max_process_size(s: State, n: u32);
    fn rubberband_set_formant_scale(s: State, scale: f64);
    fn rubberband_set_pitch_scale(s: State, scale: f64);
    fn rubberband_get_start_delay(s: State) -> u32;
    fn rubberband_get_preferred_start_pad(s: State) -> u32;
    fn rubberband_get_samples_required(s: State) -> u32;
    fn rubberband_study(s: State, input: *const *const f32, n: u32, final_: i32);
    fn rubberband_process(s: State, input: *const *const f32, n: u32, final_: i32);
    fn rubberband_available(s: State) -> i32;
    fn rubberband_retrieve(s: State, out: *const *mut f32, n: u32) -> u32;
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
    unsafe {
        let s = rubberband_new(buf.sample_rate, nch as u32, o.flags(false), time_ratio, pitch_scale);
        if s.is_null() {
            return buf.clone();
        }
        if (o.formant_scale - 1.0).abs() > 1e-6 {
            rubberband_set_formant_scale(s, o.formant_scale);
        }
        const CHUNK: usize = 4096;
        rubberband_set_expected_input_duration(s, n as u32);
        rubberband_set_max_process_size(s, CHUNK as u32);
        // study pass
        let mut pos = 0;
        while pos < n {
            let k = CHUNK.min(n - pos);
            let ptrs: Vec<*const f32> = buf.channels.iter().map(|c| c[pos..].as_ptr()).collect();
            rubberband_study(s, ptrs.as_ptr(), k as u32, (pos + k >= n) as i32);
            pos += k;
        }
        let mut out: Vec<Vec<f32>> = vec![Vec::with_capacity(out_len + CHUNK); nch];
        let mut tmp: Vec<Vec<f32>> = vec![vec![0.0; CHUNK]; nch];
        let drain = |s: State, out: &mut Vec<Vec<f32>>, tmp: &mut Vec<Vec<f32>>| loop {
            let av = rubberband_available(s);
            if av <= 0 {
                break;
            }
            let k = (av as usize).min(CHUNK);
            let ptrs: Vec<*mut f32> = tmp.iter_mut().map(|c| c.as_mut_ptr()).collect();
            let got = rubberband_retrieve(s, ptrs.as_ptr(), k as u32) as usize;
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
            rubberband_process(s, ptrs.as_ptr(), k as u32, (pos + k >= n) as i32);
            pos += k;
            drain(s, &mut out, &mut tmp);
        }
        drain(s, &mut out, &mut tmp);
        rubberband_delete(s);
        for c in out.iter_mut() {
            c.resize(out_len, 0.0);
        }
        AudioBuf::from_channels(out, buf.sample_rate)
    }
}

/// Time-varying pitch (keeps length) using the realtime engine, chunk by chunk.
pub fn pitch_curve(buf: &AudioBuf, ratio_at: &dyn Fn(usize) -> f64, o: &RbOptions) -> AudioBuf {
    let n = buf.len();
    let nch = buf.num_channels().max(1);
    if n == 0 {
        return buf.clone();
    }
    unsafe {
        let s = rubberband_new(buf.sample_rate, nch as u32, o.flags(true), 1.0, ratio_at(0).clamp(0.01, 100.0));
        if s.is_null() {
            return buf.clone();
        }
        if (o.formant_scale - 1.0).abs() > 1e-6 {
            rubberband_set_formant_scale(s, o.formant_scale);
        }
        const CHUNK: usize = 256;
        rubberband_set_max_process_size(s, CHUNK as u32);
        let pad = rubberband_get_preferred_start_pad(s) as usize;
        let delay = rubberband_get_start_delay(s) as usize;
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
            let need = (rubberband_get_samples_required(s) as usize).clamp(1, CHUNK).min(total_in - pos);
            let src = pos.saturating_sub(pad).min(n.saturating_sub(1));
            rubberband_set_pitch_scale(s, ratio_at(src).clamp(0.01, 100.0));
            let ptrs: Vec<*const f32> = input.iter().map(|c| c[pos..].as_ptr()).collect();
            rubberband_process(s, ptrs.as_ptr(), need as u32, (pos + need >= total_in) as i32);
            pos += need;
            loop {
                let av = rubberband_available(s);
                if av <= 0 {
                    break;
                }
                let k = (av as usize).min(8192);
                let ptrs: Vec<*mut f32> = tmp.iter_mut().map(|c| c.as_mut_ptr()).collect();
                let got = rubberband_retrieve(s, ptrs.as_ptr(), k as u32) as usize;
                for c in 0..nch {
                    out[c].extend_from_slice(&tmp[c][..got]);
                }
                if got == 0 {
                    break;
                }
            }
        }
        rubberband_delete(s);
        for c in out.iter_mut() {
            c.drain(0..delay.min(c.len()));
            c.resize(n, 0.0);
        }
        AudioBuf::from_channels(out, buf.sample_rate)
    }
}
