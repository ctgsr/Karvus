//! Audio to MIDI ("Convert to MIDI"). Two engines:
//! - **Melody** (built in, always there): a pitch tracker for one voice. Pitch every 10 ms,
//!   a median of 5 frames, a new note at each change of pitch or a sudden rise in level,
//!   notes of at least 60 ms.
//! - **MuScriptor** (many instruments and drums), run by the `karvus-muscriptor` helper
//!   in its own process (a crash or a GPU failure can't take Karvus down) with a model
//!   downloaded by `crate::models`.
//! - **Pitch line** (`daw::trace`): one voice again, as notes that carry its pitch curves.
//! They run on a background thread; the result is notes in seconds from the source start.

use crate::audio::AudioBuf;
use crate::models::ModelSize;
use anyhow::{anyhow, Context, Result};
use std::io::{BufRead, Read};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::{Arc, Mutex};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Engine {
    Melody,
    Trace(super::trace::TraceOptions),
    MuScriptor(ModelSize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Device {
    Auto,
    Cpu,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub engine: Engine,
    pub device: Device,
    /// MuScriptor instrument groups to look for (empty: any).
    pub instruments: Vec<i32>,
    /// Melody: shortest note, in ms.
    pub min_ms: f64,
    /// Melody: quieter than this (dBFS) is silence.
    pub gate_db: f32,
}

impl Default for Options {
    fn default() -> Self {
        Self { engine: Engine::Melody, device: Device::Auto, instruments: Vec::new(), min_ms: 60.0, gate_db: -40.0 }
    }
}

/// A transcribed note, in seconds from the start of the source.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TNote {
    pub start: f64,
    pub end: f64,
    pub key: u8,
    pub vel: u8,
    /// General MIDI program (-1: the melody engine).
    pub program: i32,
    pub drum: bool,
}

pub struct Transcript {
    pub notes: Vec<TNote>,
    /// Where MuScriptor ran ("CPU", a GPU's name).
    pub device: String,
    /// What the pitch line engine found (it leaves `notes` empty).
    pub trace: Option<super::trace::Trace>,
}

/// A transcription running in the background.
pub struct Job {
    /// 0..1000
    pub progress: Arc<AtomicU32>,
    pub phase: Arc<Mutex<String>>,
    cancel: Arc<AtomicBool>,
    pub rx: Receiver<Result<Transcript>>,
}

impl Job {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
    pub fn fraction(&self) -> f32 {
        self.progress.load(Ordering::Relaxed) as f32 / 1000.0
    }
}

/// Mono mixdown of `buf[start..end]`.
fn mono(buf: &AudioBuf, start: usize, end: usize) -> Vec<f32> {
    let end = end.min(buf.len());
    let start = start.min(end);
    let k = buf.num_channels().max(1) as f32;
    (start..end).map(|i| buf.channels.iter().map(|c| c[i]).sum::<f32>() / k).collect()
}

/// Start transcribing `buf[start..end]`.
pub fn start(buf: Arc<AudioBuf>, start: usize, end: usize, opts: Options) -> Job {
    let (tx, rx) = channel();
    let progress = Arc::new(AtomicU32::new(0));
    let phase = Arc::new(Mutex::new("Starting".to_string()));
    let cancel = Arc::new(AtomicBool::new(false));
    let job = Job { progress: progress.clone(), phase: phase.clone(), cancel: cancel.clone(), rx };
    std::thread::spawn(move || {
        let x = mono(&buf, start, end);
        let sr = buf.sample_rate;
        let r = match opts.engine {
            Engine::Melody => {
                *phase.lock().unwrap() = "Tracking pitch".into();
                Ok(Transcript { notes: melody(&x, sr, &opts), device: "built in".into(), trace: None })
            }
            Engine::Trace(o) => {
                *phase.lock().unwrap() = "Tracing the pitch".into();
                super::trace::trace(&x, sr, &o, &progress, &cancel).map(|t| Transcript { notes: Vec::new(), device: "built in".into(), trace: Some(t) }).ok_or_else(|| anyhow!("cancelled"))
            }
            Engine::MuScriptor(size) => muscriptor(&x, sr, size, &opts, &progress, &phase, &cancel),
        };
        let r = r.map(|mut t| {
            velocities(&mut t.notes, &x, sr);
            t
        });
        progress.store(1000, Ordering::Relaxed);
        let _ = tx.send(if cancel.load(Ordering::Relaxed) { Err(anyhow!("cancelled")) } else { r });
    });
    job
}

/// Where a sound is hit again: its level every `hop` samples (the pitch frames are too long
/// to see a quick re-attack).
pub(super) struct Onsets {
    env: Vec<f32>,
    gate: f32,
}

impl Onsets {
    pub fn new(x: &[f32], hop: usize, frames: usize, gate_db: f32) -> Self {
        let env = (0..frames)
            .map(|i| {
                let a = (i * hop).saturating_sub(hop / 2).min(x.len());
                let b = (i * hop + hop / 2).min(x.len());
                if b > a { (x[a..b].iter().map(|s| s * s).sum::<f32>() / (b - a) as f32).sqrt() } else { 0.0 }
            })
            .collect();
        Self { env, gate: 10f32.powf(gate_db / 20.0) }
    }
    /// The level jumps from a recent low.
    fn jump(&self, j: usize) -> bool {
        let low = self.env[j.saturating_sub(4)..j].iter().copied().fold(f32::MAX, f32::min);
        self.env[j] > self.gate && self.env[j] > 2.0 * low.max(1e-6)
    }
    pub fn hit(&self, j: usize) -> bool {
        j > 0 && self.jump(j) && !self.jump(j - 1)
    }
}

/// The melody engine.
pub fn melody(x: &[f32], sr: u32, o: &Options) -> Vec<TNote> {
    use crate::dsp::pitch_detect::{analyze, DetectSettings};
    let hop = (sr as usize / 100).max(16);
    let st = DetectSettings { hop, gate_db: o.gate_db, min_hz: 40.0, max_hz: 2500.0, ..Default::default() };
    let track = analyze(x, sr, &st);
    let fr = &track.frames;
    // MIDI key per frame (None: unvoiced), then a median of 5 over the voiced frames
    let raw: Vec<Option<f32>> = fr.iter().map(|f| f.hz.map(|h| 69.0 + 12.0 * (h / 440.0).log2())).collect();
    let mut key: Vec<Option<i32>> = vec![None; raw.len()];
    for i in 0..raw.len() {
        if raw[i].is_none() {
            continue;
        }
        let mut w: Vec<f32> = (i.saturating_sub(2)..(i + 3).min(raw.len())).filter_map(|j| raw[j]).collect();
        w.sort_by(f32::total_cmp);
        key[i] = Some(w[w.len() / 2].round() as i32);
    }
    let secs = |i: usize| fr[i].pos as f64 / sr as f64;
    let onsets = Onsets::new(x, hop, fr.len(), o.gate_db);
    let min_frames = ((o.min_ms / 1000.0) * sr as f64 / hop as f64).ceil().max(1.0) as usize;
    let mut out = Vec::new();
    let mut i = 0;
    while i < key.len() {
        let Some(k) = key[i] else {
            i += 1;
            continue;
        };
        // a note: the same key, until it changes, goes silent, or the level jumps (a new hit)
        let mut j = i + 1;
        while j < key.len() && key[j] == Some(k) {
            // (an onset right after the note began is the same attack)
            if j - i >= min_frames && onsets.hit(j) {
                break;
            }
            j += 1;
        }
        if j - i >= min_frames && (0..128).contains(&k) {
            let end = if j < fr.len() { secs(j) } else { x.len() as f64 / sr as f64 };
            out.push(TNote { start: secs(i), end, key: k as u8, vel: 100, program: -1, drum: false });
        }
        i = j;
    }
    out
}

/// Velocities from the source's loudness at each note's start (MuScriptor has none, the
/// melody engine's are a guess): the loudest note gets 127.
pub(super) fn velocities(notes: &mut [TNote], x: &[f32], sr: u32) {
    let w = (sr as f64 * 0.03) as usize;
    let level = |t: f64| {
        let a = ((t * sr as f64) as usize).min(x.len());
        let b = (a + w).min(x.len());
        x[a..b].iter().fold(0.0f32, |m, s| m.max(s.abs()))
    };
    let lv: Vec<f32> = notes.iter().map(|n| level(n.start)).collect();
    let max = lv.iter().copied().fold(1e-6, f32::max);
    for (n, l) in notes.iter_mut().zip(lv) {
        // loudness in dB below the loudest, 30 dB of range over 40..127
        let db = 20.0 * (l / max).max(1e-4).log10();
        n.vel = (127.0 + db * (87.0 / 30.0)).clamp(40.0, 127.0) as u8;
    }
}

fn muscriptor(x: &[f32], sr: u32, size: ModelSize, o: &Options, progress: &AtomicU32, phase: &Mutex<String>, cancel: &AtomicBool) -> Result<Transcript> {
    use std::process::Stdio;
    let helper = crate::models::helper().ok_or_else(|| anyhow!("the MuScriptor helper (karvus-muscriptor) isn't installed"))?;
    if !size.installed() {
        return Err(anyhow!("the {} model isn't downloaded", size.label()));
    }
    *phase.lock().unwrap() = "Preparing audio".into();
    // 16 kHz mono float32
    let n = (x.len() as f64 * 16000.0 / sr as f64).round() as usize;
    let y = if sr == 16000 { x.to_vec() } else { crate::dsp::resample::resample_to_len(x, n, crate::dsp::resample::Interp::Sinc) };
    let tmp = crate::video::TempFile::new("karvus_transcribe", "f32")?;
    let bytes: Vec<u8> = y.iter().flat_map(|s| s.to_le_bytes()).collect();
    std::fs::write(&tmp.0, bytes)?;
    let mut cmd = helper.command();
    cmd.arg("--model").arg(size.path()).arg("--audio").arg(&tmp.0).arg("--device").arg(match o.device {
        Device::Auto => "auto",
        Device::Cpu => "cpu",
    });
    if !o.instruments.is_empty() {
        cmd.arg("--instruments").arg(o.instruments.iter().map(|i| i.to_string()).collect::<Vec<_>>().join(","));
    }
    // leave a core or two for the audio
    let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4);
    cmd.arg("--threads").arg(cores.saturating_sub(2).max(1).to_string());
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().context("starting karvus-muscriptor")?;
    let stdin = child.stdin.take();
    let mut stdout = child.stdout.take().expect("piped");
    let stderr = child.stderr.take().expect("piped");
    let out_thread = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout.read_to_string(&mut s);
        s
    });
    let mut error = String::new();
    let mut stdin = stdin;
    for line in std::io::BufReader::new(stderr).lines().map_while(|l| l.ok()) {
        if cancel.load(Ordering::Relaxed) {
            // a closed stdin cancels the helper
            stdin.take();
        }
        let mut it = line.split_whitespace();
        match (it.next(), it.next(), it.next().and_then(|v| v.parse::<f32>().ok())) {
            (Some("progress"), Some(p), Some(f)) => {
                let (label, base, span) = if p == "load" { ("Loading the model", 0.0, 0.1) } else { ("Transcribing", 0.1, 0.9) };
                *phase.lock().unwrap() = label.into();
                if f >= 0.0 {
                    progress.store(((base + span * f.clamp(0.0, 1.0)) * 1000.0) as u32, Ordering::Relaxed);
                }
            }
            (Some("error"), ..) => error = line.trim_start_matches("error ").to_string(),
            _ => {}
        }
    }
    drop(stdin);
    let status = child.wait()?;
    let out = out_thread.join().unwrap_or_default();
    if cancel.load(Ordering::Relaxed) {
        return Err(anyhow!("cancelled"));
    }
    if !status.success() {
        return Err(anyhow!("MuScriptor failed: {}", if error.is_empty() { format!("{status}") } else { error }));
    }
    parse_helper_output(&out)
}

/// The helper's JSON: {"device": "...", "notes": [[onset, offset, pitch, program, drum], ...]}.
pub fn parse_helper_output(s: &str) -> Result<Transcript> {
    #[derive(serde::Deserialize)]
    struct Out {
        device: String,
        notes: Vec<(f64, f64, i32, i32, bool)>,
    }
    let o: Out = serde_json::from_str(s.trim()).context("reading MuScriptor's output")?;
    let notes = o
        .notes
        .into_iter()
        .filter(|n| (0..128).contains(&n.2))
        .map(|(a, b, k, p, d)| TNote { start: a, end: b.max(a + 0.01), key: k as u8, vel: 100, program: p, drum: d })
        .collect();
    Ok(Transcript { notes, device: o.device, trace: None })
}

/// General MIDI families, for naming the tracks of a transcription.
pub fn program_name(p: i32, drum: bool) -> String {
    const F: [&str; 16] = ["Piano", "Chromatic percussion", "Organ", "Guitar", "Bass", "Strings", "Ensemble", "Brass", "Reed", "Pipe", "Synth lead", "Synth pad", "Synth FX", "Ethnic", "Percussive", "Sound FX"];
    if drum {
        "Drums".into()
    } else if p < 0 {
        "Melody".into()
    } else {
        F[(p as usize / 8) % 16].into()
    }
}

/// Notes grouped into parts (one per instrument; drums together), in beats at `bpm`,
/// as `(name, notes)`. Drum hits get a 16th note.
/// Group the notes by instrument. `beats(secs)`: beats after the source's start at `secs`
/// into it (`at_bpm` for a constant tempo).
pub fn to_parts(t: &Transcript, beats: &dyn Fn(f64) -> f64) -> Vec<(String, Vec<super::project::Note>)> {
    use std::collections::BTreeMap;
    let mut groups: BTreeMap<(bool, i32), Vec<super::project::Note>> = BTreeMap::new();
    for n in &t.notes {
        let start = beats(n.start);
        let len = if n.drum { 0.25 } else { (beats(n.end) - start).max(1.0 / 32.0) };
        let key = (n.drum, if n.drum { 128 } else { n.program });
        groups.entry(key).or_default().push(super::project::Note { start, len, key: n.key, vel: n.vel, selected: false, slide: false, ..Default::default() });
    }
    let mut out: Vec<(String, Vec<super::project::Note>)> = Vec::new();
    for ((drum, p), mut notes) in groups {
        notes.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.key.cmp(&b.key)));
        let mut name = program_name(p, drum);
        let same = out.iter().filter(|o| o.0 == name || o.0.starts_with(&format!("{name} "))).count();
        if same > 0 {
            name = format!("{name} {}", same + 1);
        }
        out.push((name, notes));
    }
    out
}

/// Seconds -> beats at a constant tempo.
pub fn at_bpm(bpm: f64) -> impl Fn(f64) -> f64 {
    move |s| s * bpm / 60.0
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sung-like line: A4, C5, a gap, then A4 twice (re-attacked): the melody engine
    /// finds those notes at their pitch and times.
    #[test]
    fn melody_tracks_notes() {
        let sr = 48_000u32;
        let mut x = Vec::new();
        let tone = |x: &mut Vec<f32>, hz: f32, secs: f32, amp: f32| {
            let n = (secs * sr as f32) as usize;
            let mut ph = 0.0f32;
            for i in 0..n {
                let env = (i as f32 / 480.0).min(1.0) * ((n - i) as f32 / 480.0).min(1.0);
                x.push(amp * env * (ph.sin() + 0.3 * (2.0 * ph).sin()));
                ph += std::f32::consts::TAU * hz / sr as f32;
            }
        };
        tone(&mut x, 440.0, 0.5, 0.5);
        tone(&mut x, 523.25, 0.5, 0.5);
        x.extend(std::iter::repeat_n(0.0, sr as usize / 4));
        tone(&mut x, 440.0, 0.3, 0.2);
        tone(&mut x, 440.0, 0.3, 0.6);
        let n = melody(&x, sr, &Options::default());
        let keys: Vec<u8> = n.iter().map(|n| n.key).collect();
        assert_eq!(keys, vec![69, 72, 69, 69], "{n:?}");
        assert!((n[0].start - 0.0).abs() < 0.05 && (n[1].start - 0.5).abs() < 0.05, "{n:?}");
        assert!((n[2].start - 1.25).abs() < 0.05 && (n[3].start - 1.55).abs() < 0.05, "{n:?}");
        let mut v = n.clone();
        velocities(&mut v, &x, sr);
        assert!(v[3].vel > v[2].vel, "the louder hit is louder");
    }

    #[test]
    fn helper_output_to_parts() {
        let t = parse_helper_output(r#"{"device": "CPU", "notes": [[0.5, 1.0, 60, 0, false], [0.0, 0.01, 36, 128, true], [1.0, 1.5, 40, 33, false], [1.0, 2.0, 64, 0, false]]}"#).unwrap();
        assert_eq!(t.device, "CPU");
        let parts = to_parts(&t, &at_bpm(120.0));
        let names: Vec<&str> = parts.iter().map(|p| p.0.as_str()).collect();
        assert_eq!(names, vec!["Piano", "Bass", "Drums"]);
        assert_eq!(parts[0].1.iter().map(|n| (n.start, n.key)).collect::<Vec<_>>(), vec![(1.0, 60), (2.0, 64)]);
        assert_eq!(parts[2].1[0].len, 0.25);
        assert!(parse_helper_output("oops").is_err());
    }
}
