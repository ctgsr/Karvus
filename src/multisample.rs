//! Rendering one tuned sample at many notes (a multisample) and writing SFZ maps, plus the
//! "save next to the source" file names used by quick exports.

use crate::audio::{save_wav, AudioBuf, SampleMeta, WavFormat};
use crate::chain::{render_builtin, BuiltinChain};
use crate::dsp::notes::OctaveConvention;
use crate::dsp::shape::find_loop;
use crate::dsp::tune::{Correction, OctaveMode, Target, TuneAnalysis, TuneSettings};
use anyhow::{bail, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// One `<region>` of a multisample's SFZ map.
pub struct Region {
    /// File name, relative to the SFZ file.
    pub sample: String,
    pub lokey: u8,
    pub hikey: u8,
    pub center: u8,
    /// Sustain loop (start, end exclusive) in samples.
    pub looped: Option<(usize, usize)>,
}

/// A multisample map: one group over every velocity, sustain looping when every zone loops.
pub fn sfz_text(regions: &[Region]) -> String {
    let mut s = String::from("// written by Karvus\n<group>\nlovel=0 hivel=127\n");
    if !regions.is_empty() && regions.iter().all(|r| r.looped.is_some()) {
        s += "loop_mode=loop_sustain\n";
    }
    s += "\n";
    for r in regions {
        s += &format!("<region> trigger=attack sample={} pitch_keycenter={} lokey={} hikey={}", r.sample, r.center, r.lokey, r.hikey);
        if let Some((a, b)) = r.looped {
            s += &format!(" loop_start={} loop_end={}", a, b.saturating_sub(1));
        }
        s += "\n";
    }
    s
}

/// A drum kit map: one-shot regions, one key each, with the pad's name as a comment.
pub fn kit_sfz_text(pads: &[(String, String, u8)]) -> String {
    let mut s = String::from("// written by Karvus\n\n<global>\nampeg_release=0.5\n\n<group>\nloop_mode=one_shot\n");
    for (label, file, key) in pads {
        // a label is free text: a line break in it would inject opcodes
        s += &format!("\n// {}\n<region>\nsample={file}\nkey={key}\n", label.replace(['\r', '\n'], " "));
    }
    s
}

/// A note name for file names: '#' starts a comment in SFZ, so sharps are written 's' (Cs5).
pub fn note_file_name(conv: OctaveConvention, note: u8) -> String {
    conv.midi_to_name(note as i32).replace('#', "s")
}

/// Key ranges for samples at `notes` (sorted): each sample covers the keys nearest to it,
/// the lowest reaching down to 0 and the highest up to 127.
pub fn key_ranges(notes: &[u8]) -> Vec<(u8, u8)> {
    (0..notes.len())
        .map(|i| {
            let lo = if i == 0 { 0 } else { (notes[i - 1] as u16 + notes[i] as u16) / 2 + 1 };
            let hi = if i + 1 == notes.len() { 127 } else { (notes[i] as u16 + notes[i + 1] as u16) / 2 };
            (lo.min(127) as u8, hi.min(127) as u8)
        })
        .collect()
}

/// A file name that's safe on every OS.
pub fn safe_name(s: &str) -> String {
    let t: String = s.replace('#', "s").chars().map(|c| if c.is_alphanumeric() || "-_+. ()".contains(c) { c } else { '_' }).collect();
    let t = t.trim().trim_matches('.').to_string();
    if t.is_empty() { "sample".into() } else { t }
}

/// `dir/stem.ext`, or `dir/stem_2.ext`, `_3`… if that exists already.
pub fn free_path(dir: &Path, stem: &str, ext: &str) -> PathBuf {
    let p = dir.join(format!("{stem}.{ext}"));
    if !p.exists() {
        return p;
    }
    (2..).map(|i| dir.join(format!("{stem}_{i}.{ext}"))).find(|p| !p.exists()).unwrap()
}

#[derive(Clone)]
pub struct LoopSettings {
    pub template: f32,
    pub min_loop: f32,
    pub xfade: f32,
}

pub struct Job {
    pub buf: AudioBuf,
    pub settings: TuneSettings,
    pub analysis: TuneAnalysis,
    /// Effect chain run on every note after tuning.
    pub chain: Option<BuiltinChain>,
    pub notes: Vec<u8>,
    pub looping: Option<LoopSettings>,
    /// Cut from the start of the source before rendering (ms).
    pub start_trim_ms: f32,
    pub dir: PathBuf,
    pub stem: String,
    pub format: WavFormat,
    pub convention: OctaveConvention,
}

fn render_note(job: &Job, buf: &AudioBuf, src: f64, note: u8) -> Result<(String, Option<(usize, usize)>)> {
    let mut s = job.settings.clone();
    s.target = Target::Note(note as i32);
    s.octave_mode = OctaveMode::Exact;
    if s.correction == Correction::RootNoteOnly {
        s.correction = Correction::Static;
    }
    let mut a = job.analysis.clone();
    let t = s.target_for(src);
    a.target_hz = Some(t);
    a.ratio = t / src;
    let (mut out, root) = s.apply(buf, &a);
    if let Some(c) = &job.chain {
        out = render_builtin(c, &out);
    }
    let mut meta = SampleMeta { root_note: Some(note), ..Default::default() };
    if let Some((n, cents)) = root {
        meta.root_note = Some(n);
        meta.fine_cents = cents.clamp(0.0, 99.0);
    }
    if let Some(l) = &job.looping {
        if let Some(f) = find_loop(&out, Some(t as f32), l.template, l.min_loop, l.xfade) {
            out = f.buf;
            meta.loop_points = Some((f.start, f.end));
        }
    }
    let name = format!("{}_{}.wav", job.stem, note_file_name(job.convention, note));
    save_wav(&job.dir.join(&name), &out, job.format, &meta)?;
    Ok((name, meta.loop_points))
}

/// Renders every note on all cores, writes `stem_NOTE.wav` (root note and loop in the smpl
/// chunk) and `stem.sfz`. Returns the SFZ path.
pub fn render(job: &Job, cancel: &AtomicBool, progress: &(dyn Fn(usize, usize) + Sync)) -> Result<PathBuf> {
    let Some(src) = job.analysis.source_hz else { bail!("no pitch detected") };
    let mut notes = job.notes.clone();
    notes.sort();
    notes.dedup();
    if notes.is_empty() {
        bail!("no notes to render");
    }
    let trim = ((job.start_trim_ms.max(0.0) / 1000.0) * job.buf.sample_rate as f32) as usize;
    let buf = if trim > 0 && trim < job.buf.len() { job.buf.slice(trim, job.buf.len()) } else { job.buf.clone() };
    let ranges = key_ranges(&notes);
    let results: Vec<parking_lot::Mutex<Option<Result<(String, Option<(usize, usize)>)>>>> = notes.iter().map(|_| parking_lot::Mutex::new(None)).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::atomic::AtomicUsize::new(0);
    let workers = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2).min(notes.len()).max(1);
    progress(0, notes.len());
    std::thread::scope(|sc| {
        for _ in 0..workers {
            sc.spawn(|| loop {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= notes.len() {
                    break;
                }
                *results[i].lock() = Some(render_note(job, &buf, src, notes[i]));
                progress(done.fetch_add(1, Ordering::Relaxed) + 1, notes.len());
            });
        }
    });
    if cancel.load(Ordering::Relaxed) {
        bail!("cancelled");
    }
    let mut regions = Vec::new();
    for (i, r) in results.into_iter().enumerate() {
        let (sample, looped) = r.into_inner().unwrap_or_else(|| Err(anyhow::anyhow!("not rendered")))?;
        regions.push(Region { sample, lokey: ranges[i].0, hikey: ranges[i].1, center: notes[i], looped });
    }
    let sfz = job.dir.join(format!("{}.sfz", job.stem));
    std::fs::write(&sfz, sfz_text(&regions))?;
    Ok(sfz)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_cover_the_keyboard() {
        assert_eq!(key_ranges(&[60]), vec![(0, 127)]);
        assert_eq!(key_ranges(&[48, 60, 72]), vec![(0, 54), (55, 66), (67, 127)]);
        assert_eq!(key_ranges(&[60, 61]), vec![(0, 60), (61, 127)]);
    }

    #[test]
    fn sfz_lines() {
        let r = [Region { sample: "a_C5.wav".into(), lokey: 0, hikey: 127, center: 60, looped: Some((100, 200)) }];
        let t = sfz_text(&r);
        assert!(t.contains("<group>\nlovel=0 hivel=127\nloop_mode=loop_sustain\n"));
        assert!(t.contains("<region> trigger=attack sample=a_C5.wav pitch_keycenter=60 lokey=0 hikey=127 loop_start=100 loop_end=199"));
        assert_eq!(safe_name("a/b:c#"), "a_b_cs");
        assert_eq!(note_file_name(OctaveConvention::FlStudio, 61), "Cs5");
        let k = kit_sfz_text(&[("Kick\nkey=9".into(), "kick.wav".into(), 48)]);
        assert!(k.contains("// Kick key=9\n<region>\nsample=kick.wav\nkey=48\n"));
        assert!(k.contains("loop_mode=one_shot"));
    }

    #[test]
    fn renders_notes_and_a_map() {
        let sr = 44100;
        let x: Vec<f32> = (0..sr as usize).map(|i| (2.0 * std::f32::consts::PI * 220.0 * i as f32 / sr as f32).sin() * 0.5).collect();
        let buf = AudioBuf::from_channels(vec![x], sr);
        let settings = TuneSettings::default();
        let analysis = settings.analyze(&buf);
        let dir = std::env::temp_dir().join(format!("karvus_ms_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let job = Job {
            buf,
            settings,
            analysis,
            chain: None,
            notes: vec![57, 61, 64],
            looping: Some(LoopSettings { template: 6.0, min_loop: 10.0, xfade: 2.0 }),
            start_trim_ms: 10.0,
            dir: dir.clone(),
            stem: "tone".into(),
            format: WavFormat::Pcm16,
            convention: OctaveConvention::FlStudio,
        };
        let sfz = render(&job, &AtomicBool::new(false), &|_, _| {}).unwrap();
        let text = std::fs::read_to_string(&sfz).unwrap();
        assert_eq!(text.matches("<region>").count(), 3);
        assert!(text.contains("sample=tone_Cs5.wav") && dir.join("tone_Cs5.wav").exists());
        assert!(text.contains("loop_mode=loop_sustain"));
        // the rendered note is at its pitch and carries its root note
        let (b, meta) = crate::audio::load_file(&dir.join("tone_E5.wav")).unwrap();
        assert_eq!(meta.root_note, Some(64));
        assert!(meta.loop_points.is_some());
        let hz = crate::dsp::pitch_detect::detect_hz(&b.mono(), sr, &Default::default(), crate::dsp::pitch_detect::Summary::Median).unwrap();
        assert!((hz - 329.63).abs() < 2.0, "{hz}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
