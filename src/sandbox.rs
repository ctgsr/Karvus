//! Sample sandbox: a stack of operations over a sample (pitch, stretch, autotune to a scale,
//! formant, reverse, slice) that never touches the original until Apply. Each step's output is
//! cached under a hash of the input and the steps up to it, so changing step 3 re-renders from
//! step 2's cached output. Rendering and the analysis shown under it (a spectrogram and a pitch
//! track) run on a worker thread.

use crate::audio::AudioBuf;
use crate::dsp::notes::Scale;
use crate::dsp::pitch::{shift_constant, shift_curve, PitchAlgo, PitchParams};
use crate::dsp::stretch::{stretch, StretchAlgo, StretchParams};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Op {
    Pitch { semis: f32, algo: PitchAlgo, formants: bool },
    Stretch { factor: f32, algo: StretchAlgo },
    /// Pull the pitch onto a scale: `amount` 0..1, `speed_ms` how fast it glides there.
    Autotune { scale: Scale, root: i32, amount: f32, speed_ms: f32 },
    /// Move the formants (the timbre) without the pitch.
    Formant { semis: f32 },
    Reverse,
    /// Keep a part: fractions of the step's input.
    Slice { start: f32, end: f32 },
}

impl Op {
    pub const NEW: [(&'static str, fn() -> Op); 6] = [
        ("Pitch", || Op::Pitch { semis: 0.0, algo: PitchAlgo::Spectral, formants: true }),
        ("Stretch", || Op::Stretch { factor: 1.0, algo: StretchAlgo::PhaseLocked }),
        ("Autotune", || Op::Autotune { scale: Scale::Chromatic, root: 0, amount: 1.0, speed_ms: 40.0 }),
        ("Formant", || Op::Formant { semis: 0.0 }),
        ("Reverse", || Op::Reverse),
        ("Slice", || Op::Slice { start: 0.0, end: 1.0 }),
    ];
    pub fn name(&self) -> &'static str {
        match self {
            Op::Pitch { .. } => "Pitch",
            Op::Stretch { .. } => "Stretch",
            Op::Autotune { .. } => "Autotune",
            Op::Formant { .. } => "Formant",
            Op::Reverse => "Reverse",
            Op::Slice { .. } => "Slice",
        }
    }
    /// One line for the stack.
    pub fn summary(&self) -> String {
        match self {
            Op::Pitch { semis, .. } => format!("{semis:+.2} st"),
            Op::Stretch { factor, .. } => format!("× {factor:.2}"),
            Op::Autotune { scale, amount, .. } => format!("{} {:.0}%", scale.label(), amount * 100.0),
            Op::Formant { semis } => format!("{semis:+.1} st"),
            Op::Reverse => String::new(),
            Op::Slice { start, end } => format!("{:.0}–{:.0}%", start * 100.0, end * 100.0),
        }
    }

    /// The step applied to `b`.
    pub fn apply(&self, b: &AudioBuf) -> AudioBuf {
        match *self {
            Op::Pitch { semis, algo, formants } => {
                let p = PitchParams { algo, preserve_formants: formants, ..Default::default() };
                shift_constant(b, 2f64.powf(semis as f64 / 12.0), &p)
            }
            Op::Stretch { factor, algo } => stretch(b, factor as f64, &StretchParams { algo, ..Default::default() }),
            Op::Autotune { scale, root, amount, speed_ms } => autotune(b, scale, root, amount, speed_ms),
            Op::Formant { semis } => {
                let p = PitchParams { algo: PitchAlgo::Spectral, preserve_formants: true, formant_shift: semis, ..Default::default() };
                shift_constant(b, 1.0, &p)
            }
            Op::Reverse => b.map_channels(|_, c| c.iter().rev().copied().collect()),
            Op::Slice { start, end } => {
                let n = b.len();
                let s = ((start.clamp(0.0, 1.0) * n as f32) as usize).min(n);
                let e = ((end.clamp(0.0, 1.0) * n as f32) as usize).clamp(s, n);
                b.map_channels(|_, c| c[s..e].to_vec())
            }
        }
    }

    /// What the step does to the sample's picture (the video time map).
    pub fn map(&self, m: &crate::video::timemap::TimeMap, out_len: usize) -> crate::video::timemap::TimeMap {
        match *self {
            Op::Reverse => m.reversed(),
            Op::Slice { start, end } => {
                let n = m.len();
                let s = ((start.clamp(0.0, 1.0) * n as f32) as usize).min(n);
                let e = ((end.clamp(0.0, 1.0) * n as f32) as usize).clamp(s, n);
                m.slice(s, e).scaled(out_len)
            }
            _ => m.scaled(out_len),
        }
    }
}

fn autotune(b: &AudioBuf, scale: Scale, root: i32, amount: f32, speed_ms: f32) -> AudioBuf {
    use crate::dsp::pitch_detect::{analyze, DetectSettings};
    let mono = b.mono();
    let track = analyze(&mono, b.sample_rate, &DetectSettings::default());
    if track.frames.is_empty() {
        return b.clone();
    }
    // the correction per frame (in semitones), glided at `speed_ms`
    let hop_ms = track.hop.max(1) as f32 * 1000.0 / b.sample_rate as f32;
    let k = if speed_ms <= 0.0 { 1.0 } else { (hop_ms / speed_ms).min(1.0) };
    let mut cur = 0.0f32;
    let corr: Vec<(usize, f32)> = track
        .frames
        .iter()
        .map(|f| {
            let want = match f.hz {
                Some(hz) if hz > 0.0 => {
                    let m = crate::dsp::notes::hz_to_midi(hz as f64, 440.0);
                    ((scale.snap(m, root.rem_euclid(12)) - m) as f32) * amount
                }
                _ => cur,
            };
            cur += (want - cur) * k;
            (f.pos, cur)
        })
        .collect();
    let at = |pos: usize| -> f64 {
        let i = corr.partition_point(|(p, _)| *p <= pos);
        let st = match (i.checked_sub(1).map(|j| corr[j]), corr.get(i)) {
            (Some((p0, a)), Some(&(p1, c))) => a + (c - a) * (pos - p0) as f32 / (p1 - p0).max(1) as f32,
            (Some((_, a)), None) => a,
            (None, Some(&(_, c))) => c,
            (None, None) => 0.0,
        };
        2f64.powf(st as f64 / 12.0)
    };
    let p = PitchParams { algo: PitchAlgo::Psola, preserve_formants: true, ..Default::default() };
    let mut out = shift_curve(b, &at, &p);
    out.resize(b.len());
    out
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub op: Op,
    pub on: bool,
}

/// What the display shows for a rendered step.
pub struct View {
    pub audio: Arc<AudioBuf>,
    /// Spectrogram: `w` columns of `h` log-spaced bands, 0..1, row 0 the lowest.
    pub spec: Vec<f32>,
    pub w: usize,
    pub h: usize,
    /// Pitch track: (fraction of the length, MIDI note) of voiced frames.
    pub pitch: Vec<(f32, f32)>,
}

const SPEC_H: usize = 96;
const SPEC_W: usize = 600;
pub const LO_HZ: f32 = 40.0;

pub fn analyse(b: &Arc<AudioBuf>) -> View {
    use crate::dsp::fft::{hann, Fft};
    let mono = b.mono();
    let n = 1024;
    let sr = b.sample_rate as f32;
    let len = mono.len();
    let w = SPEC_W.min(len / 64).max(1);
    let mut fft = Fft::new(n);
    let win = hann(n);
    let mut frame = vec![0.0f32; n];
    let mut spec_c = vec![crate::dsp::fft::C32::new(0.0, 0.0); fft.bins()];
    let hi = sr * 0.5;
    let mut spec = vec![0.0f32; w * SPEC_H];
    for x in 0..w {
        let c = x * len / w;
        for (i, f) in frame.iter_mut().enumerate() {
            let j = (c + i).wrapping_sub(n / 2);
            *f = if j < len { mono[j] * win[i] } else { 0.0 };
        }
        fft.forward(&frame, &mut spec_c);
        for y in 0..SPEC_H {
            // log-spaced band edges
            let f0 = LO_HZ * (hi / LO_HZ).powf(y as f32 / SPEC_H as f32);
            let f1 = LO_HZ * (hi / LO_HZ).powf((y + 1) as f32 / SPEC_H as f32);
            let (b0, b1) = ((f0 / sr * n as f32) as usize, ((f1 / sr * n as f32) as usize).max((f0 / sr * n as f32) as usize + 1));
            let e = (b0..b1.min(spec_c.len())).map(|k| spec_c[k].norm_sqr()).fold(0.0f32, f32::max);
            let db = 10.0 * (e.max(1e-12)).log10();
            spec[y * w + x] = ((db + 20.0) / 70.0).clamp(0.0, 1.0);
        }
    }
    let track = crate::dsp::pitch_detect::analyze(&mono, b.sample_rate, &Default::default());
    let pitch = track
        .frames
        .iter()
        .filter_map(|f| f.hz.filter(|h| *h > 0.0).map(|hz| (f.pos as f32 / len.max(1) as f32, crate::dsp::notes::hz_to_midi(hz as f64, 440.0) as f32)))
        .collect();
    View { audio: b.clone(), spec, w, h: SPEC_H, pitch }
}

/// Step outputs by the hash of (input, steps so far), least recently used dropped.
#[derive(Default)]
struct Cache {
    map: HashMap<u64, (Arc<AudioBuf>, u64)>,
    tick: u64,
}

impl Cache {
    fn get(&mut self, k: u64) -> Option<Arc<AudioBuf>> {
        self.tick += 1;
        let t = self.tick;
        self.map.get_mut(&k).map(|e| {
            e.1 = t;
            e.0.clone()
        })
    }
    fn put(&mut self, k: u64, b: Arc<AudioBuf>) {
        self.tick += 1;
        if self.map.len() >= 24 {
            if let Some(old) = self.map.iter().min_by_key(|e| e.1 .1).map(|e| *e.0) {
                self.map.remove(&old);
            }
        }
        self.map.insert(k, (b, self.tick));
    }
}

/// Keys of the prefixes: `keys[i]` names the output after the steps `..=i` that are on.
fn prefix_keys(input: &Arc<AudioBuf>, steps: &[Step]) -> Vec<u64> {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (Arc::as_ptr(input) as usize).hash(&mut h);
    input.len().hash(&mut h);
    steps
        .iter()
        .map(|s| {
            if s.on {
                serde_json::to_string(&s.op).unwrap_or_default().hash(&mut h);
            }
            h.finish()
        })
        .collect()
}

/// Render `input` through `steps[..upto]` (all of them for `steps.len()`), reusing the cache.
fn render(cache: &Mutex<Cache>, input: &Arc<AudioBuf>, steps: &[Step], upto: usize) -> Arc<AudioBuf> {
    let steps = &steps[..upto.min(steps.len())];
    let keys = prefix_keys(input, steps);
    // the longest prefix already rendered
    let mut start = 0;
    let mut cur = input.clone();
    for i in (0..steps.len()).rev() {
        if let Some(b) = cache.lock().get(keys[i]) {
            start = i + 1;
            cur = b;
            break;
        }
    }
    for i in start..steps.len() {
        if steps[i].on {
            cur = Arc::new(steps[i].op.apply(&cur));
        }
        cache.lock().put(keys[i], cur.clone());
    }
    cur
}

pub struct Sandbox {
    pub input: Option<Arc<AudioBuf>>,
    /// The editor's video map when the input was taken (so Apply keeps the picture in step).
    pub input_map: Option<crate::video::timemap::TimeMap>,
    pub steps: Vec<Step>,
    /// Show / play the output after this many steps (`steps.len()`: all).
    pub upto: usize,
    pub view: Option<View>,
    /// (what's being rendered, its result)
    job: Option<(u64, Receiver<View>)>,
    /// What the view shows.
    shown: u64,
    cache: Arc<Mutex<Cache>>,
}

impl Default for Sandbox {
    fn default() -> Self {
        Self { input: None, input_map: None, steps: Vec::new(), upto: 0, view: None, job: None, shown: 0, cache: Default::default() }
    }
}

impl Sandbox {
    pub fn set_input(&mut self, b: Arc<AudioBuf>, map: crate::video::timemap::TimeMap) {
        self.input = Some(b);
        self.input_map = Some(map);
        self.upto = self.steps.len();
    }

    fn want(&self) -> Option<u64> {
        let input = self.input.as_ref()?;
        let upto = self.upto.min(self.steps.len());
        let k = prefix_keys(input, &self.steps[..upto]).last().copied();
        Some(k.unwrap_or(Arc::as_ptr(input) as usize as u64 ^ 0x5bd1_e995))
    }

    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    /// Start rendering what's asked for, take finished results. Call every frame.
    pub fn tick(&mut self) -> bool {
        let mut changed = false;
        if let Some((k, rx)) = &self.job {
            if let Ok(v) = rx.try_recv() {
                self.shown = *k;
                self.view = Some(v);
                self.job = None;
                changed = true;
            }
        }
        let Some(want) = self.want() else {
            self.view = None;
            return changed;
        };
        let running = self.job.as_ref().map(|j| j.0);
        if want != self.shown && running != Some(want) && running.is_none() {
            let (tx, rx) = channel();
            let (cache, input, steps, upto) = (self.cache.clone(), self.input.clone().expect("input"), self.steps.clone(), self.upto);
            std::thread::spawn(move || {
                let out = render(&cache, &input, &steps, upto);
                let _ = tx.send(analyse(&out));
            });
            self.job = Some((want, rx));
        }
        changed
    }

    /// The output of every step (for Apply), rendered now.
    pub fn output(&self) -> Option<Arc<AudioBuf>> {
        let input = self.input.as_ref()?;
        Some(render(&self.cache, input, &self.steps, self.steps.len()))
    }

    /// The video map after every step that's on.
    pub fn output_map(&self, out_len: usize) -> Option<crate::video::timemap::TimeMap> {
        let input = self.input.as_ref()?;
        let mut m = self.input_map.clone()?;
        for (i, s) in self.steps.iter().enumerate().filter(|(_, s)| s.on) {
            let next = render(&self.cache, input, &self.steps, i + 1);
            m = s.op.map(&m, next.len());
        }
        Some(if m.len() == out_len { m } else { m.scaled(out_len) })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32, secs: f32) -> Arc<AudioBuf> {
        let sr = 44100;
        let n = (secs * sr as f32) as usize;
        let mut b = AudioBuf::new(1, n, sr);
        for i in 0..n {
            b.channels[0][i] = 0.5 * (2.0 * std::f32::consts::PI * hz * i as f32 / sr as f32).sin();
        }
        Arc::new(b)
    }

    fn hz(b: &AudioBuf) -> f32 {
        crate::dsp::pitch_detect::detect_hz(&b.mono(), b.sample_rate, &Default::default(), crate::dsp::pitch_detect::Summary::Median).unwrap_or(0.0)
    }

    #[test]
    fn stack_renders_and_caches() {
        let input = tone(220.0, 1.0);
        let steps = vec![
            Step { op: Op::Pitch { semis: 12.0, algo: PitchAlgo::Resample, formants: false }, on: true },
            Step { op: Op::Reverse, on: true },
            Step { op: Op::Slice { start: 0.0, end: 0.5 }, on: true },
        ];
        let cache = Mutex::new(Cache::default());
        let out = render(&cache, &input, &steps, 3);
        // resample up an octave halves the length, the slice halves it again
        assert!((out.len() as i64 - input.len() as i64 / 4).abs() < 4, "{}", out.len());
        assert!((hz(&out) - 440.0).abs() < 5.0, "{}", hz(&out));
        assert_eq!(cache.lock().map.len(), 3, "each step's output cached");
        // changing the last step reuses the first two
        let mut s2 = steps.clone();
        s2[2].op = Op::Slice { start: 0.5, end: 1.0 };
        let before = cache.lock().map.len();
        let _ = render(&cache, &input, &s2, 3);
        assert_eq!(cache.lock().map.len(), before + 1);
        // a step turned off passes its input through
        let mut s3 = steps.clone();
        s3[0].on = false;
        let o3 = render(&cache, &input, &s3, 1);
        assert!(Arc::ptr_eq(&o3, &input) || o3.len() == input.len());
    }

    #[test]
    fn autotune_pulls_to_the_scale() {
        // 230 Hz sits between A#3 (233) and A3 (220): C major has neither A#; it goes to A (220)
        let input = tone(230.0, 1.0);
        let out = Op::Autotune { scale: Scale::Major, root: 0, amount: 1.0, speed_ms: 0.0 }.apply(&input);
        assert_eq!(out.len(), input.len());
        assert!((hz(&out) - 220.0).abs() < 4.0, "{}", hz(&out));
        let v = analyse(&Arc::new(out));
        assert!(v.w > 0 && v.spec.len() == v.w * v.h && !v.pitch.is_empty());
        // the pitch track sits near A3 (MIDI 57)
        let mid = v.pitch[v.pitch.len() / 2].1;
        assert!((mid - 57.0).abs() < 0.3, "{mid}");
    }
}
