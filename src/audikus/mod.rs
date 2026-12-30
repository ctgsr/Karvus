//! Audikus: rebuilds a sound from the waveform of another one.
//!
//! The target is taken apart into its partials (or its melody, or it is notes already), and
//! each of them is played on the chosen waveform instead of a sine. By default nothing of the
//! original's sound is in the result. The engine is the one of the Audikus web page (same
//! author, AGPL-3.0-or-later), with its settings; it knows nothing of the song or the window.

mod analyze;
mod carrier;
mod fft;
mod measure;
mod rhythm;
pub mod settings;
mod synth;
#[cfg(test)]
mod tests;

pub use analyze::Analysis;
pub use carrier::{cycle_room, find_sine_like, Osc, OscKind, Shape};
pub use measure::{compare, to_notes, Match, SH, SW};
pub use synth::Steps;

use crate::audio::{save_wav, AudioBuf, WavFormat};
use parking_lot::Mutex;
use settings::{Band, Follow, Mode, Setup};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A note of a target: seconds, and a key that may lie between two.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TNote {
    pub t0: f64,
    pub t1: f64,
    pub key: f64,
    /// 1..127.
    pub vel: f64,
    /// On MIDI's drum channel.
    pub drum: bool,
}

impl TNote {
    pub fn hz(&self) -> f64 {
        440.0 * 2f64.powf((self.key - 69.0) / 12.0)
    }
    fn amp(&self) -> f64 {
        (self.vel / 127.0).powf(1.5) * 0.3
    }
}

/// The longest target, in seconds.
pub const MAX_SECS: f64 = 1200.0;

fn next_id() -> u64 {
    static N: AtomicU64 = AtomicU64::new(1);
    N.fetch_add(1, Ordering::Relaxed)
}

/// Numbers a file could hold that no sound has.
fn sane(v: f32) -> f32 {
    if v.is_finite() { v.clamp(-64.0, 64.0) } else { 0.0 }
}

/// What is rebuilt.
pub struct Target {
    id: u64,
    pub sr: f64,
    pub mono: Vec<f32>,
    /// One or two sides (for notes: played on sines, to compare with).
    pub chans: Vec<Vec<f32>>,
    pub notes: Option<Vec<TNote>>,
    /// Its waveform, small.
    pub peaks: Vec<[f32; 2]>,
}

/// Lowest and highest value of each of 1200 pieces.
fn overview(x: &[f32]) -> Vec<[f32; 2]> {
    let n = 1200.min(x.len());
    (0..n).map(|i| x[i * x.len() / n..((i + 1) * x.len() / n)].iter().fold([0f32; 2], |[a, b], v| [a.min(*v), b.max(*v)])).collect()
}

impl Target {
    pub fn sound(b: &AudioBuf) -> Result<Self, String> {
        if b.sample_rate < 4000 {
            return Err("The target's sample rate is too low.".into());
        }
        if b.len() < 64 {
            return Err("The target is too short.".into());
        }
        if b.duration_secs() > MAX_SECS {
            return Err(format!("The target is longer than {:.0} minutes: cut it first.", MAX_SECS / 60.0));
        }
        let chans: Vec<Vec<f32>> = b.channels.iter().take(2).map(|c| c.iter().map(|v| sane(*v)).collect()).collect();
        let mono = match &chans[..] {
            [l, r] => l.iter().zip(r).map(|(a, b)| (a + b) / 2.0).collect(),
            c => c[0].clone(),
        };
        Ok(Self { id: next_id(), sr: b.sample_rate as f64, peaks: overview(&mono), mono, chans, notes: None })
    }

    /// Notes over `secs` seconds, to be rendered at `sr`.
    pub fn notes(mut notes: Vec<TNote>, secs: f64, sr: f64) -> Result<Self, String> {
        notes.retain(|n| n.t0.is_finite() && n.t1 > n.t0 && n.key.is_finite() && n.t0 < secs);
        if notes.is_empty() {
            return Err("The target has no notes.".into());
        }
        if secs > MAX_SECS {
            return Err(format!("The target is longer than {:.0} minutes.", MAX_SECS / 60.0));
        }
        let len = ((secs * sr).ceil() as usize).max(64);
        let s = Setup::default();
        let sine = carrier::build(&Shape::Sine.cycle(), 48000.0, &s)?;
        let oscs = synth::Oscs { main: Arc::new(sine), zones: vec![] };
        let pitched: Vec<TNote> = notes.iter().filter(|n| !n.drum).copied().collect();
        let layers = synth::notes(&pitched, &oscs, &s, None, None, sr, len, &Ctl::default()).ok_or("cancelled")?;
        let chans = finish(layers, None, true, None).mix;
        Ok(Self { id: next_id(), sr, peaks: overview(&chans[0]), mono: chans[0].clone(), chans, notes: Some(notes) })
    }

    pub fn len(&self) -> usize {
        self.mono.len()
    }
    pub fn secs(&self) -> f64 {
        self.len() as f64 / self.sr
    }
    /// Tempo and first beat (seconds) by its attacks.
    pub fn tempo(&self) -> (f64, f64) {
        rhythm::Onsets::of(&self.mono, self.sr).tempo()
    }
}

/// A sound to take a waveform from.
pub struct Sound {
    id: u64,
    pub name: String,
    pub x: Vec<f32>,
    pub sr: f64,
    pub peaks: Vec<[f32; 2]>,
}

impl Sound {
    pub fn new(name: &str, b: &AudioBuf) -> Result<Self, String> {
        if b.sample_rate < 4000 || b.is_empty() {
            return Err("There is no sound in it.".into());
        }
        let x: Vec<f32> = b.mono().into_iter().map(sane).collect();
        Ok(Self { id: next_id(), name: name.into(), peaks: overview(&x), x, sr: b.sample_rate as f64 })
    }
}

/// What the partials are played on.
#[derive(Clone)]
pub enum Wave {
    Shape(Shape),
    /// The built-in wavetable that goes through all the shapes.
    Morph,
    /// The target's own harmonics.
    Target,
    Sound(Arc<Sound>),
}

impl Wave {
    pub fn name(&self) -> String {
        match self {
            Wave::Shape(s) => s.label().into(),
            Wave::Morph => "Morph table".into(),
            Wave::Target => "From target".into(),
            Wave::Sound(s) => s.name.clone(),
        }
    }
    /// Its name in a settings file; sounds aren't kept there.
    pub fn tag(&self) -> Option<String> {
        match self {
            Wave::Shape(s) => Some(s.label().to_lowercase()),
            Wave::Morph => Some("morph".into()),
            _ => None,
        }
    }
    pub fn from_tag(t: &str) -> Option<Wave> {
        if t.eq_ignore_ascii_case("morph") {
            return Some(Wave::Morph);
        }
        Shape::ALL.into_iter().find(|s| s.label().eq_ignore_ascii_case(t)).map(Wave::Shape)
    }
    fn key(&self) -> String {
        match self {
            Wave::Shape(s) => format!("{s:?}"),
            Wave::Morph => "morph".into(),
            Wave::Target => "target".into(),
            Wave::Sound(s) => s.id.to_string(),
        }
    }
}

/// Another waveform for the partials from `lo` to `hi` Hz.
#[derive(Clone)]
pub struct Zone {
    pub wave: Wave,
    pub mode: Mode,
    pub lo: f64,
    pub hi: f64,
}

/// Everything a render needs.
#[derive(Clone)]
pub struct Request {
    pub target: Arc<Target>,
    pub wave: Wave,
    pub zones: Vec<Zone>,
    pub setup: Setup,
    pub band: Option<Band>,
    /// The part of the target, in samples.
    pub range: (usize, usize),
    /// The song's tempo and the beat of it the target starts on; else the settings' own tempo.
    pub song: Option<(f64, f64)>,
}

impl Request {
    /// The same for requests that sound the same.
    pub fn key(&self) -> String {
        let mut s = self.setup.clone();
        let d = settings::Knobs::default();
        let k = &mut s.knobs;
        (k.bits, k.stems, k.midi_poly) = (d.bits, d.stems, d.midi_poly);
        if self.song.is_some() || k.grid.beats() == 0.0 {
            (k.bpm, k.grid_off) = (d.bpm, d.grid_off);
        }
        // a position that is found, not set
        let used = match s.mode {
            Mode::Cycle => s.cycle_from == settings::CycleFrom::Manual,
            Mode::Scan => s.knobs.scan_by == settings::ScanBy::Manual,
            _ => true,
        };
        if !used {
            s.pos = 0.0;
        }
        let song = self.song.filter(|_| s.knobs.grid.beats() > 0.0);
        let zones: Vec<_> = self.zones.iter().map(|z| (z.wave.key(), z.mode, z.lo, z.hi)).collect();
        format!("{} {} {s:?} {zones:?} {:?} {:?} {song:?}", self.target.id, self.wave.key(), self.band, self.range)
    }
}

/// Watching and stopping a render.
#[derive(Default)]
pub struct Ctl {
    stop: AtomicBool,
    done: AtomicU32,
}

impl Ctl {
    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
    fn set(&self, v: f32) {
        self.done.fetch_max((v * 1000.0) as u32, Ordering::Relaxed);
    }
}

type Kept<T> = Mutex<Option<(String, Arc<T>)>>;

/// What the last render worked out, for the next one.
#[derive(Default)]
pub struct Cache {
    an: Kept<Analysis>,
    timbre: Kept<Sound>,
    osc: Kept<Osc>,
    onsets: Kept<rhythm::Onsets>,
}

fn kept<T>(k: &Kept<T>, key: String, make: impl FnOnce() -> Result<Option<T>, String>) -> Result<Option<Arc<T>>, String> {
    if let Some((had, v)) = &*k.lock() {
        if *had == key {
            return Ok(Some(v.clone()));
        }
    }
    let Some(v) = make()?.map(Arc::new) else { return Ok(None) };
    *k.lock() = Some((key, v.clone()));
    Ok(Some(v))
}

pub struct Rendered {
    pub target: Arc<Target>,
    pub range: (usize, usize),
    pub sr: f64,
    pub an: Arc<Analysis>,
    pub osc: Arc<Osc>,
    /// The part of the target it was made of.
    pub orig: Arc<AudioBuf>,
    pub mix: Arc<AudioBuf>,
    /// The gain that makes the result as loud as the original.
    pub level: f32,
    /// (name, sides)
    pub stems: Vec<(&'static str, Vec<Vec<f32>>)>,
    /// Went over full scale and was cut off there.
    pub clipped: bool,
    pub voices: f64,
    /// None for notes: there is no original to compare with.
    pub close: Option<Match>,
    /// What the pictures show: lowest and highest pitch, and the floor in dB.
    pub view: (f64, f64, f64),
    /// The partials, 0..1 by loudness, `SW` x `SH`.
    pub tracks: Vec<f32>,
    /// Spectrograms of the original and the result (at the same level).
    pub specs: [Vec<f32>; 2],
}

impl Rendered {
    /// Write it as a WAV of 16, 24 or 32 bits, and its layers next to it. Returns the files.
    /// The files `save` writes: the mix, then the stems.
    pub fn files(&self, path: &Path, stems: bool) -> Vec<PathBuf> {
        // (not `set_extension`: a name may have dots in it)
        let name = path.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let base = if name.to_lowercase().ends_with(".wav") { &name[..name.len() - 4] } else { &name };
        let stems = self.stems.iter().filter(|_| stems).map(|(stem, _)| path.with_file_name(format!("{base} ({stem}).wav")));
        std::iter::once(path.with_file_name(format!("{base}.wav"))).chain(stems).collect()
    }

    pub fn save(&self, path: &Path, bits: u32, stems: bool) -> Result<Vec<PathBuf>, String> {
        let f = match bits {
            16 => WavFormat::Pcm16,
            24 => WavFormat::Pcm24,
            _ => WavFormat::Float32,
        };
        let write = |p: &Path, b: &AudioBuf| save_wav(p, b, f, &Default::default()).map_err(|e| format!("{}: {e:#}", p.display()));
        let out = self.files(path, stems);
        write(&out[0], &self.mix)?;
        for (p, (_, sides)) in out[1..].iter().zip(&self.stems) {
            write(p, &AudioBuf::from_channels(sides.clone(), self.mix.sample_rate))?;
        }
        Ok(out)
    }
}

struct Finished {
    mix: Vec<Vec<f32>>,
    stems: Vec<(&'static str, Vec<Vec<f32>>)>,
    peak: f32,
}

/// The layers together: the gate, the mix, the level.
fn finish(l: synth::Layers, trans: Option<Vec<Vec<f32>>>, normalize: bool, gate: Option<(Steps, f64, f64)>) -> Finished {
    let mut stems = vec![("tonal", l.tonal)];
    stems.extend(l.noise.map(|n| ("noise", n)));
    stems.extend(trans.map(|t| ("transients", t)));
    let (sides, n) = (stems[0].1.len(), stems[0].1[0].len());
    if let Some((g, open, sr)) = gate.filter(|g| g.1 < 1.0 && g.0.len > 8.0) {
        let on = open * g.len;
        let fade = (on / 2.0).min(0.002 * sr);
        for i in 0..n {
            let t = (i as f64 - g.origin).rem_euclid(g.len);
            let e = if t >= on { 0.0 } else { (t / fade).min((on - t) / fade).min(1.0) } as f32;
            for (_, s) in stems.iter_mut().filter(|s| s.0 != "transients") {
                s.iter_mut().for_each(|c| c[i] *= e);
            }
        }
    }
    let mut mix = vec![vec![0f32; n]; sides];
    for (_, s) in &stems {
        for (m, c) in mix.iter_mut().zip(s) {
            m.iter_mut().zip(c).for_each(|(m, c)| *m += c);
        }
    }
    let peak = mix.iter().flatten().fold(0f32, |m, v| m.max(v.abs()));
    // -1 dB
    let gain = if normalize && peak > 0.0 { 0.891 / peak } else { 1.0 };
    for v in mix.iter_mut().chain(stems.iter_mut().flat_map(|s| s.1.iter_mut())).flatten() {
        *v = (*v * gain).clamp(-1.0, 1.0);
    }
    Finished { mix, stems, peak }
}

/// The waveform of a request, ready to play.
fn oscillator(w: &Wave, setup: &Setup, t: &Target, cache: &Cache, main: bool, ctl: &Ctl) -> Result<Option<Arc<Osc>>, String> {
    let k = &setup.knobs;
    let frames = if setup.mode == Mode::Scan { k.frames as usize } else { 1 };
    let mut key = format!("{} {:?} {}", w.key(), setup.mode, setup.root);
    if matches!(w, Wave::Target) {
        key += &format!(" {} {frames}", t.id);
    }
    key += &match setup.mode {
        Mode::Cycle if setup.cycle_from != settings::CycleFrom::Manual => format!(" {:?}", setup.cycle_from),
        Mode::Cycle => format!(" {}", setup.pos),
        Mode::Scan => format!(" {:?} {}", k.frame_size, k.frames),
        Mode::Loop | Mode::Oneshot => format!(" {} {} {}", setup.pos, k.loop_ms, k.xfade_ms),
    };
    let make = || {
        let build = |x: &[f32], sr: f64| carrier::build(x, sr, setup).map(Some);
        match w {
            Wave::Shape(s) => build(&s.cycle(), 48000.0),
            Wave::Morph => build(&carrier::morph(), 48000.0),
            Wave::Sound(s) => build(&s.x, s.sr),
            Wave::Target => {
                if t.notes.is_some() {
                    return Err("Notes have no timbre: pick another waveform, or a sound as the target.".into());
                }
                let Some(s) = kept(&cache.timbre, format!("{} {frames}", t.id), || {
                    let Some((x, found)) = carrier::timbre(&t.mono, t.sr, frames, ctl)? else { return Ok(None) };
                    Ok(Some(Sound { id: 0, name: format!("Timbre from {found} pitched moments. "), x, sr: 48000.0, peaks: vec![] }))
                })?
                else {
                    return Ok(None);
                };
                let mut o = carrier::build(&s.x, s.sr, setup)?;
                o.note = s.name.clone() + &o.note;
                Ok(Some(o))
            }
        }
    };
    if main { kept(&cache.osc, key, make) } else { Ok(make()?.map(Arc::new)) }
}

/// Do it. Ok(None): cancelled.
pub fn render(r: &Request, cache: &Cache, ctl: &Ctl) -> Result<Option<Rendered>, String> {
    let mut setup = r.setup.clone();
    setup.clamp();
    let (t, k, sr) = (&r.target, &setup.knobs, r.target.sr);
    let (ra, rb) = (r.range.0.min(t.len()), r.range.1.min(t.len()));
    if rb < ra + 64 {
        return Err("The selection is too short.".into());
    }
    let Some(main) = oscillator(&r.wave, &setup, t, cache, true, ctl)? else { return Ok(None) };
    let mut zones = Vec::new();
    for z in r.zones.iter().filter(|z| z.hi > z.lo) {
        let s = Setup { mode: z.mode, ..Default::default() };
        let what = |e| format!("Waveform for {:.0} to {:.0} Hz: {e}", z.lo, z.hi);
        let Some(osc) = oscillator(&z.wave, &s, t, cache, false, ctl).map_err(what)? else { return Ok(None) };
        zones.push(synth::ZoneOsc { osc, lo: z.lo, hi: z.hi });
    }
    let oscs = synth::Oscs { main: main.clone(), zones };

    let steps = (k.grid.beats() > 0.0).then(|| {
        let (bpm, origin) = match r.song {
            // the song's beat 0, before (or after) the target's start
            Some((bpm, beat)) => (bpm, -beat * 60.0 / bpm * sr),
            None => (k.bpm, k.grid_off / 1000.0 * sr),
        };
        Steps { len: k.grid.beats() * 60.0 / bpm * sr, origin: origin - ra as f64 }
    });
    let mono = &t.mono[ra..rb];
    let sides: Vec<&[f32]> = t.chans.iter().map(|c| &c[ra..rb]).collect();
    let (an, layers) = if let Some(notes) = &t.notes {
        let off = ra as f64 / sr;
        let end = (rb - ra) as f64 / sr;
        let part: Vec<TNote> = notes.iter().filter(|n| !(n.drum && k.midi_drums)).map(|n| TNote { t0: n.t0 - off, t1: n.t1 - off, ..*n }).filter(|n| n.t1 > 0.0 && n.t0 < end).collect();
        let an = Arc::new(analyze::of_notes(&part, sr, rb - ra));
        (an, synth::notes(&part, &oscs, &setup, r.band, steps, sr, rb - ra, ctl))
    } else {
        let lr = (k.stereo && sides.len() == 2).then(|| (sides[0], sides[1]));
        let key = format!("{} {ra} {rb} {:?} {} {} {} {} {:?} {} {} {} {} {} {} {}", t.id, k.amode, k.max_partials(), k.fft, k.over, k.zp, k.win, k.multires, lr.is_some(), k.floor, k.rel, k.fmin, k.fmax, k.snap);
        let an = kept(&cache.an, key, || {
            Ok(match k.amode {
                Follow::Partials => analyze::partials(mono, lr, sr, k, ctl),
                Follow::Melody => analyze::melody(mono, lr, sr, k, ctl),
            })
        })?;
        let Some(an) = an else { return Ok(None) };
        let l = synth::partials(&an, &oscs, &setup, r.band, steps, ctl);
        (an, l)
    };
    let Some(layers) = layers.filter(|_| !ctl.stopped()) else { return Ok(None) };
    ctl.set(0.9);
    let mut trans = None;
    if k.trans > 0.0 && t.notes.is_none() {
        let env = kept(&cache.onsets, t.id.to_string(), || Ok(Some(rhythm::Onsets::of(&t.mono, sr))))?;
        let at: Vec<usize> = env.iter().flat_map(|e| e.pick(&t.mono, k.trans_sens)).filter(|p| (ra..rb).contains(p)).map(|p| p - ra).collect();
        let n = layers.tonal.len();
        let src = if n == 2 && sides.len() == 2 { sides.clone() } else { vec![mono] };
        trans = Some(rhythm::layer(&src, sr, &at, &rhythm::Attack { from: k.trans_from, len: k.trans_ms / 1000.0 * sr, level: k.trans / 100.0 }, &oscs.main, &an, n));
    }
    let voices = layers.voices;
    let done = finish(layers, trans, k.norm, steps.map(|s| (s, k.gate / 100.0, sr)));
    ctl.set(0.94);
    let out = match &done.mix[..] {
        [l, r] => l.iter().zip(r).map(|(a, b)| (a + b) / 2.0).collect(),
        c => c[0].clone(),
    };
    let view = (k.fmin, analyze::highest(k, sr), k.floor);
    let close = t.notes.is_none().then(|| compare(mono, &out, sr));
    ctl.set(0.96);
    let mut specs = [mono, &out[..]].map(|x| measure::spectrogram(x, sr, view.0, view.1));
    // as loud as the original, so that the difference shows the timbre
    let power = |s: &[f32]| s.iter().map(|v| 10f64.powf(*v as f64 / 10.0)).sum::<f64>() + 1e-30;
    let off = (10.0 * (power(&specs[0]) / power(&specs[1])).log10()) as f32;
    specs[1].iter_mut().for_each(|v| *v += off);
    let tracks = measure::tracks(&an, view);
    if ctl.stopped() {
        return Ok(None);
    }
    let rate = sr.round() as u32;
    let orig = if done.mix.len() == 2 { sides.iter().map(|s| s.to_vec()).collect() } else { vec![mono.to_vec()] };
    let (orig, clipped) = (AudioBuf::from_channels(orig, rate), !k.norm && done.peak > 1.0);
    let mix = AudioBuf::from_channels(done.mix, rate);
    let (a, b) = (orig.rms(), mix.rms());
    let level = if a > 0.0 && b > 0.0 { a / b } else { 1.0 };
    Ok(Some(Rendered { target: t.clone(), range: (ra, rb), sr, an, osc: main, clipped, orig: Arc::new(orig), mix: Arc::new(mix), level, stems: done.stems, voices, close, view, tracks, specs }))
}

/// A render on its own thread; dropping it stops it.
pub struct Job {
    ctl: Arc<Ctl>,
    rx: Receiver<Result<Rendered, String>>,
}

impl Job {
    pub fn start(r: Request, cache: Arc<Cache>, wake: impl FnOnce() + Send + 'static) -> Self {
        let ctl = Arc::new(Ctl::default());
        let (tx, rx) = std::sync::mpsc::channel();
        let c = ctl.clone();
        std::thread::spawn(move || {
            if let Some(v) = render(&r, &cache, &c).transpose() {
                let _ = tx.send(v);
            }
            wake();
        });
        Self { ctl, rx }
    }
    pub fn fraction(&self) -> f32 {
        self.ctl.done.load(Ordering::Relaxed) as f32 / 1000.0
    }
    /// The result, once it is there. (One that broke off without says so.)
    pub fn take(&self) -> Option<Result<Rendered, String>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(_) => Some(Err("The render stopped.".into())),
        }
    }
    pub fn wait(&self) -> Result<Rendered, String> {
        self.rx.recv().unwrap_or_else(|_| Err("The render stopped.".into()))
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.ctl.stop.store(true, Ordering::Relaxed);
    }
}
