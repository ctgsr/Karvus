//! Mark samples: a recording or video from the project bin with its waveform. Mark a part (drag, or
//! In and Out), say what it is (Kick, Pitch, Quote…) and add it to the bin's samples. Silence is
//! shown, skipped over and cut off. A sample marked before can be marked again: whatever plays it
//! changes with it.

use super::shortcuts::{self, Cmd};
use super::theme::*;
use super::HintExt as _;
use crate::app::App;
use crate::audio::AudioBuf;
use crate::daw::samples::{self, NewSample, Source, LABELS, SILENCE};
use crate::daw::{DawState, VideoTarget};
use crate::finder::clock;
use crate::video::hear::{self, Hear};
use crate::video::media::Image;
use crate::video::timemap::{Seg, TimeMap};
use egui::{pos2, vec2, Align2, Key, Rect, RichText, Sense, Stroke, Ui};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};

/// Waveform columns per second.
const COLS: usize = 400;
/// Silence shorter than this belongs to the sound.
const GAP: f64 = 0.15;
/// The longest sample, seconds.
const LONGEST: f64 = 120.0;
const PICTURE: (u32, u32) = (320, 180);

struct Info {
    dur: f64,
    video: bool,
}

/// The waveform being read.
struct Load {
    peaks: Arc<Mutex<Vec<f32>>>,
    /// What the file is, then how reading it ended.
    rx: Receiver<Result<Option<Info>, String>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Load {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

type Shot = (f64, Option<Image>);

#[derive(Default)]
pub struct Picker {
    pub open: bool,
    pub path: Option<PathBuf>,
    /// What of it to hear.
    hear: Hear,
    load: Option<Load>,
    done: bool,
    peaks: Vec<f32>,
    dur: f64,
    video: bool,
    /// Parts with sound.
    parts: Vec<(f64, f64)>,
    /// The marked part, in seconds.
    sel: Option<(f64, f64)>,
    cursor: f64,
    /// Seconds in view.
    view: (f64, f64),
    drag: Option<Drag>,
    label: String,
    name: String,
    new_label: String,
    /// The sample whose part is marked again.
    editing: Option<u64>,
    keep_silence: bool,
    error: Option<String>,
    /// The part on its way to be played, and the one that plays with where it starts.
    fetch: Option<Receiver<Result<(AudioBuf, f64), String>>>,
    playing: Option<(Arc<AudioBuf>, f64)>,
    shots: Option<(Sender<(PathBuf, f64)>, Receiver<Shot>)>,
    asked: Option<f64>,
    waiting: bool,
    shot: Option<egui::TextureHandle>,
    /// The last click was in this window: keys are for it.
    keys: bool,
    dialog: Option<super::dialog::Pending<Option<PathBuf>>>,
}

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    /// A new part from here.
    New(f64),
    In,
    Out,
}

/// The colour of a category.
pub fn label_color(label: &str) -> egui::Color32 {
    let hue = match LABELS.iter().position(|l| *l == label) {
        Some(i) => [25.0, 60.0, 100.0, 200.0, 290.0, 150.0][i],
        None if label.is_empty() => return pal::text_dim(),
        None => label.bytes().fold(7u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32)) as f64 % 360.0,
    };
    super::color::track_hue_color(hue, !pal::is_light())
}

/// The categories in the order they are offered: the usual ones, one's own, others in the song.
pub fn labels(d: &DawState, own: &[String]) -> Vec<String> {
    let mut v: Vec<String> = LABELS.iter().map(|s| s.to_string()).chain(own.iter().cloned()).collect();
    for s in &d.project.samples {
        if !s.label.is_empty() && !v.contains(&s.label) {
            v.push(s.label.clone());
        }
    }
    v
}

/// The parts of a waveform with sound in them: short gaps don't count.
fn parts(peaks: &[f32]) -> Vec<(f64, f64)> {
    let c = COLS as f64;
    let mut out: Vec<(f64, f64)> = Vec::new();
    for (i, _) in peaks.iter().enumerate().filter(|(_, p)| **p > SILENCE) {
        let (a, b) = (i as f64 / c, (i + 1) as f64 / c);
        match out.last_mut() {
            Some(l) if a - l.1 < GAP => l.1 = b,
            _ => out.push((a, b)),
        }
    }
    out
}

fn read(path: &Path, hear: Hear, peaks: &Mutex<Vec<f32>>, tx: &Sender<Result<Option<Info>, String>>, stop: &AtomicBool) -> anyhow::Result<()> {
    use crate::video::media;
    use std::io::Read;
    use std::process::{Command, Stdio};
    let info = media::probe(path)?;
    anyhow::ensure!(info.has_audio, "there is no sound in it");
    let _ = tx.send(Ok(Some(Info { dur: info.duration, video: info.has_video })));
    let mut child = Command::new(crate::video::tool("ffmpeg"))
        .args(["-v", "error", "-nostdin"])
        .args(media::LOCAL_ONLY)
        .arg("-i")
        .arg(media::local_input(path)?)
        .args(hear.args(&info.tracks)?)
        .args(["-vn", "-ac", "1", "-ar", "16000", "-f", "f32le", "-"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut out = child.stdout.take().ok_or_else(|| anyhow::anyhow!("no output"))?;
    // (times are from the start of the file, not of its first sound)
    peaks.lock().unwrap().resize((info.offset_of(hear).clamp(0.0, 3600.0) * COLS as f64) as usize, 0.0);
    let col = 16000 / COLS * 4;
    let mut buf = vec![0u8; col * COLS];
    loop {
        let mut n = 0;
        while n < buf.len() {
            match out.read(&mut buf[n..])? {
                0 => break,
                k => n += k,
            }
        }
        if n == 0 || stop.load(Ordering::Relaxed) {
            break;
        }
        let new = buf[..n].chunks(col).map(|c| c.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]).abs()).fold(0.0, f32::max));
        peaks.lock().unwrap().extend(new);
    }
    let _ = child.kill();
    let _ = child.wait();
    Ok(())
}

impl Picker {
    /// Show a file, with the part of a sample to mark again.
    pub fn show(&mut self, path: PathBuf, sample: Option<(u64, &samples::Sample)>) {
        let hear = sample.and_then(|s| s.1.from.as_ref()).map_or_else(|| hear::of(&path), |f| f.hear);
        let same = self.path.as_ref() == Some(&path);
        if !same {
            super::hear::forget(&path);
        }
        if !same || self.hear != hear {
            let (tx, rx) = channel();
            let (peaks, stop) = (Arc::new(Mutex::new(Vec::new())), Arc::new(AtomicBool::new(false)));
            let view = if same { self.view } else { (0.0, 0.0) };
            let (p, k, s) = (path.clone(), peaks.clone(), stop.clone());
            std::thread::spawn(move || {
                let r = read(&p, hear, &k, &tx, &s).map(|_| None).map_err(|e| format!("{e:#}"));
                let _ = tx.send(r);
            });
            *self = Self { path: Some(path), hear, view, load: Some(Load { peaks, rx, stop }), label: std::mem::take(&mut self.label), keep_silence: self.keep_silence, ..Default::default() };
        }
        if self.label.is_empty() {
            self.label = LABELS[0].into();
        }
        self.error = None;
        (self.open, self.keys, self.editing) = (true, true, None);
        self.name.clear();
        if let Some((id, s)) = sample {
            self.edit(id, s);
        }
    }

    fn edit(&mut self, id: u64, s: &samples::Sample) {
        let Some(f) = &s.from else { return };
        if f.hear != self.hear {
            return self.show(f.path.clone(), Some((id, s)));
        }
        self.sel = Some((f.start, f.start + f.len));
        self.cursor = f.start;
        (self.label, self.name, self.editing) = (s.label.clone(), s.name.clone(), Some(id));
        let w = (f.len * 4.0).max(1.0);
        self.view = ((f.start - w * 0.4).max(0.0), (f.start - w * 0.4).max(0.0) + w);
    }

    /// Hear something else of the file; what is marked stays.
    fn listen_to(&mut self, d: &DawState, h: Hear) {
        let Some(path) = self.path.clone() else { return };
        if self.position(d).is_some() {
            d.engine.shared.stop_preview();
        }
        hear::choose(&path, h);
        let kept = (self.sel, self.cursor, std::mem::take(&mut self.name), self.editing);
        self.show(path, None);
        (self.sel, self.cursor, self.name, self.editing) = kept;
    }

    fn poll(&mut self, d: &mut DawState, ctx: &egui::Context) {
        if let Some(l) = &self.load {
            let now = l.peaks.lock().unwrap();
            let grew = now.len() > self.peaks.len();
            let from = self.peaks.len();
            self.peaks.extend_from_slice(&now[from..]);
            drop(now);
            let mut end = false;
            loop {
                match l.rx.try_recv() {
                    Ok(Ok(Some(i))) => {
                        (self.dur, self.video) = (i.dur, i.video);
                        if self.view.1 <= self.view.0 {
                            self.view = (0.0, i.dur.max(0.1));
                        }
                    }
                    Ok(Ok(None)) => (end, self.done) = (true, true),
                    Ok(Err(e)) => (end, self.error) = (true, Some(format!("Can't read it: {e}"))),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        end = true;
                        break;
                    }
                }
            }
            if end {
                // (what came between the look and the end)
                let now = l.peaks.lock().unwrap().clone();
                self.peaks = now;
                self.load = None;
                self.parts = parts(&self.peaks);
                self.dur = self.dur.max(self.peaks.len() as f64 / COLS as f64);
                if self.view.1 <= self.view.0 {
                    self.view = (0.0, self.dur.max(0.1));
                }
            } else if grew {
                ctx.request_repaint_after(std::time::Duration::from_millis(50));
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
            }
        }
        if let Some(rx) = &self.fetch {
            match rx.try_recv() {
                Ok(Ok((b, at))) => {
                    let b = Arc::new(b);
                    d.engine.shared.preview(b.clone());
                    (self.playing, self.fetch) = (Some((b, at)), None);
                }
                Ok(Err(e)) => (self.error, self.fetch) = (Some(e), None),
                Err(TryRecvError::Empty) => ctx.request_repaint_after(std::time::Duration::from_millis(20)),
                Err(TryRecvError::Disconnected) => self.fetch = None,
            }
        }
        if self.playing.is_some() {
            if self.position(d).is_some() {
                ctx.request_repaint();
            } else {
                self.playing = None;
            }
        }
        self.picture(d, ctx);
    }

    /// Where it plays, in seconds.
    fn position(&self, d: &DawState) -> Option<f64> {
        let (b, at) = self.playing.as_ref()?;
        Some(at + d.engine.shared.preview_pos(b)? / b.sample_rate.max(1) as f64)
    }

    /// The picture where it plays, else at the start of the marked part. One at a time.
    fn picture(&mut self, d: &DawState, ctx: &egui::Context) {
        let Some(path) = self.path.clone().filter(|_| self.video) else { return };
        let (tx, rx) = self.shots.get_or_insert_with(|| {
            let (tx, job) = channel::<(PathBuf, f64)>();
            let (out, rx) = channel();
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                while let Ok((p, t)) = job.recv() {
                    if out.send((t, crate::video::media::grab_frame(&p, t, PICTURE.0, PICTURE.1).ok())).is_err() {
                        break;
                    }
                    ctx.request_repaint();
                }
            });
            (tx, rx)
        });
        while let Ok((_, img)) = rx.try_recv() {
            self.waiting = false;
            if let Some(i) = img {
                self.shot = Some(ctx.load_texture("picker_shot", egui::ColorImage::from_rgba_unmultiplied([i.w as usize, i.h as usize], &i.px), egui::TextureOptions::LINEAR));
            }
        }
        let tx = tx.clone();
        let at = self.position(d).unwrap_or(self.sel.map_or(self.cursor, |s| s.0));
        if !self.waiting && self.asked.is_none_or(|t| (t - at).abs() > 0.02) && tx.send((path, at)).is_ok() {
            (self.asked, self.waiting) = (Some(at), true);
        }
    }

    fn play(&mut self, d: &mut DawState) {
        if self.position(d).is_some() {
            d.engine.shared.stop_preview();
            self.playing = None;
            return;
        }
        let Some(path) = self.path.clone().filter(|_| self.fetch.is_none()) else { return };
        let (at, len) = match self.sel {
            Some((a, b)) => (a, (b - a).min(LONGEST)),
            None => (self.cursor, 30.0),
        };
        let hear = self.hear;
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let _ = tx.send(crate::video::media::extract_audio_range(&path, at, len, hear).map(|b| (b, at)).map_err(|e| format!("Can't play it: {e:#}")));
        });
        self.fetch = Some(rx);
    }

    fn set_in(&mut self, t: f64) {
        let b = self.sel.map(|s| s.1).filter(|b| *b > t + 0.005);
        // (without an Out: to the end of the sound it is in)
        let b = b.or_else(|| self.parts.iter().map(|p| p.1).find(|e| *e > t + 0.005)).unwrap_or(t + 0.5);
        self.sel = Some((t, b.min(self.dur.max(t + 0.005))));
    }

    fn set_out(&mut self, t: f64) {
        let a = self.sel.map(|s| s.0).filter(|a| *a < t - 0.005);
        let a = a.or_else(|| self.parts.iter().rev().map(|p| p.0).find(|s| *s < t - 0.005)).unwrap_or((t - 0.5).max(0.0));
        if t > a {
            self.sel = Some((a, t));
        }
    }

    /// Mark the next (or the last) part with sound in it.
    fn jump(&mut self, next: bool) {
        let at = self.sel.map_or(self.cursor, |s| s.0);
        let p = if next { self.parts.iter().find(|p| p.0 > at + 0.01) } else { self.parts.iter().rev().find(|p| p.0 < at - 0.01) };
        let first = self.parts.first().filter(|_| next && self.sel.is_none() && self.cursor == 0.0);
        if let Some(&(a, b)) = first.or(p) {
            self.sel = Some((a, b.min(a + LONGEST)));
            self.cursor = a;
            self.editing = None;
            let w = self.view.1 - self.view.0;
            if a < self.view.0 || b > self.view.1 {
                let from = (a - w * 0.1).clamp(0.0, (self.dur - w).max(0.0));
                self.view = (from, from + w);
            }
        }
    }

    /// The marked part as a sample; `again`: in the place of the one being edited.
    fn add(&mut self, d: &mut DawState, again: bool) -> anyhow::Result<u64> {
        let path = self.path.clone().ok_or_else(|| anyhow::anyhow!("open a file first"))?;
        let (a, b) = self.sel.ok_or_else(|| anyhow::anyhow!("mark a part first: drag over the waveform"))?;
        let from = Source { path, start: a, len: b - a, hear: self.hear };
        let id = put(d, from, self.editing.filter(|_| again), &self.label, &self.name, !self.keep_silence)?;
        let s = d.project.sample(id);
        d.status = s.map(|s| format!("{} is in the project bin", s.name));
        if again {
            self.name = s.map(|s| s.name.clone()).unwrap_or_default();
        } else {
            self.editing = None;
            self.name.clear();
        }
        Ok(id)
    }
}

/// Cut a part of a file into the bin's samples, or (`again`) give that sample this sound,
/// everywhere it plays.
pub fn put(d: &mut DawState, mut from: Source, again: Option<u64>, label: &str, name: &str, trim: bool) -> anyhow::Result<u64> {
    anyhow::ensure!(from.len > 0.0 && from.len <= LONGEST && from.start >= 0.0, "a sample is up to {LONGEST:.0} seconds long");
    let mut b = crate::video::media::extract_audio_range(&from.path, from.start, from.len, from.hear)?;
    let (s, e) = samples::sounding(&b).ok_or_else(|| anyhow::anyhow!("that part is silent"))?;
    if trim {
        let sr = b.sample_rate as f64;
        b = b.slice(s, e);
        (from.start, from.len) = (from.start + s as f64 / sr, (e - s) as f64 / sr);
    }
    crate::finder::finish_cut(&mut b, 1.0, 3.0, false);
    let root = if label == "Pitch" { samples::note_of(&b) } else { None };
    let (len, sr) = (b.len(), b.sample_rate);
    let video = crate::video::is_video(&from.path).then(|| from.path.clone());
    let map = TimeMap { segs: vec![Seg { len, src: Some((from.start, from.start + from.len)) }] };
    let id = match again.filter(|id| d.project.sample(*id).is_some()) {
        Some(id) => {
            d.change_sample(id, Arc::new(b), root);
            if let Some(s) = d.project.sample_mut(id) {
                (s.label, s.from) = (label.into(), Some(from));
                if !name.trim().is_empty() {
                    s.name = name.trim().into();
                }
            }
            id
        }
        None => d.add_sample(NewSample { label: label.into(), name: name.into(), buf: Arc::new(b), root, from: Some(from) }),
    };
    if let Some(v) = video {
        d.set_edited_video(VideoTarget::Sample(id), v, map, sr);
    }
    Ok(id)
}

pub fn window(app: &mut App, ui: &mut Ui) {
    if !app.picker.open {
        return;
    }
    let mut p = std::mem::take(&mut app.picker);
    let mut own = std::mem::take(&mut app.prefs.sample_labels);
    let n = own.len();
    let mut open = !crate::ui::back(ui.ctx());
    let r = crate::ui::place(
        egui::Window::new("Mark samples")
            .id(egui::Id::NULL.with("karvus_picker"))
            .constrain_to(super::window_bounds(ui.ctx(), egui::Id::NULL.with("karvus_picker")))
            .open(&mut open)
            .default_size([980.0, 560.0])
            .min_size([620.0, 380.0])
            .pivot(Align2::CENTER_CENTER)
            .default_pos(ui.ctx().content_rect().center())
            .collapsible(false),
        ui.ctx(),
        false,
    )
    .show(ui.ctx(), |ui| body(&mut p, &mut app.daw, &mut own, ui));
    if let (Some(r), true) = (r, ui.input(|i| i.pointer.any_pressed())) {
        p.keys = ui.input(|i| i.pointer.interact_pos()).is_some_and(|q| r.response.rect.contains(q) && ui.ctx().layer_id_at(q) == Some(r.response.layer_id));
    }
    let grew = own.len() != n;
    app.prefs.sample_labels = own;
    if grew {
        if let Err(e) = crate::settings::save(&app.prefs) {
            p.error = Some(format!("Could not save the settings: {e:#}"));
        }
    }
    if !open {
        if p.position(&app.daw).is_some() {
            app.daw.engine.shared.stop_preview();
        }
        p = Picker::default();
    }
    app.picker = p;
}

pub fn body(p: &mut Picker, d: &mut DawState, own: &mut Vec<String>, ui: &mut Ui) {
    p.poll(d, ui.ctx());
    if let Some(f) = super::dialog::take(&mut p.dialog, ui.ctx()).flatten() {
        p.show(f, None);
    }
    if p.editing.is_some_and(|id| d.project.sample(id).is_none()) {
        p.editing = None;
    }
    let all = labels(d, own);
    let (mut play, mut add, mut again) = (false, false, false);

    // ---- keys, while the window has them (nobody behind it gets any)
    if p.keys && ui.memory(|m| m.focused().is_none()) {
        play |= shortcuts::on(ui, Cmd::Play);
        if shortcuts::on(ui, Cmd::PickIn) {
            p.set_in(p.position(d).unwrap_or(p.cursor));
        }
        if shortcuts::on(ui, Cmd::PickOut) {
            p.set_out(p.position(d).unwrap_or(p.cursor));
        }
        if shortcuts::on(ui, Cmd::PickNext) {
            p.jump(true);
        }
        if shortcuts::on(ui, Cmd::PickPrev) {
            p.jump(false);
        }
        add |= shortcuts::on(ui, Cmd::PickAdd);
        const DIGITS: [Key; 9] = [Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6, Key::Num7, Key::Num8, Key::Num9];
        for (k, l) in DIGITS.iter().zip(&all) {
            if ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, *k)) {
                p.label = l.clone();
            }
        }
        ui.input_mut(|i| i.events.retain(|e| !matches!(e, egui::Event::Key { pressed: true, modifiers, .. } if !modifiers.command && !modifiers.alt)));
    }

    // ---- the file
    ui.horizontal(|ui| {
        if ui.add_enabled(p.dialog.is_none(), egui::Button::new("Open…")).hint("A video or recording to take samples from").clicked() {
            p.dialog = Some(super::dialog::pick_file(super::dialog::new().add_filter("Video or sound", &super::daw::MEDIA_EXT).add_filter("All files", &["*"])));
        }
        match &p.path {
            Some(f) => {
                let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                ui.add(egui::Label::new(RichText::new(name).strong()).truncate()).hint(f.display().to_string());
            }
            None => {
                ui.label(RichText::new("No file yet").color(pal::text_dim()));
            }
        }
        if p.load.is_some() && p.dur > 0.0 {
            ui.add(egui::ProgressBar::new((p.peaks.len() as f64 / COLS as f64 / p.dur) as f32).desired_width(140.0).text("Reading"));
        }
    });
    if let Some(f) = p.path.clone() {
        let new = ui.horizontal_wrapped(|ui| super::hear::pick(ui, &f, p.hear)).inner;
        if let Some(h) = new {
            p.listen_to(d, h);
        }
    }
    if let Some(e) = &p.error {
        ui.label(RichText::new(e).color(pal::warn()));
    }

    // ---- picture and waveform
    let list = 110.0;
    let h = (ui.available_height() - list - ts(130.0)).clamp(90.0, 420.0);
    ui.horizontal(|ui| {
        if p.video {
            let w = (h * PICTURE.0 as f32 / PICTURE.1 as f32).min(ui.available_width() * 0.34);
            let (r, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
            ui.painter().rect_filled(r, cr(4.0), pal::bg_deep());
            if let Some(t) = &p.shot {
                let k = (r.width() / PICTURE.0 as f32).min(r.height() / PICTURE.1 as f32);
                let at = Rect::from_center_size(r.center(), vec2(PICTURE.0 as f32 * k, PICTURE.1 as f32 * k));
                ui.painter().image(t.id(), at, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), egui::Color32::WHITE);
            }
        }
        wave(p, d, vec2(ui.available_width(), h), ui);
    });

    // (as text: a tooltip here would cover the buttons)
    ui.label(RichText::new("Drag: mark a part, or move its ends. Click: the cursor. Wheel: zoom, Shift+wheel: along. Dark: silence").small().color(pal::text_dim()));

    // ---- the marked part
    ui.horizontal_wrapped(|ui| {
        let playing = p.position(d).is_some();
        play |= ui.button(if playing { "Stop" } else { "Play" }).hint(shortcuts::with_key("The marked part, or from the cursor on", Cmd::Play)).clicked();
        if ui.button("In").hint(shortcuts::with_key("Start of the sample: where it plays, or the cursor", Cmd::PickIn)).clicked() {
            p.set_in(p.position(d).unwrap_or(p.cursor));
        }
        if ui.button("Out").hint(shortcuts::with_key("End of the sample: where it plays, or the cursor", Cmd::PickOut)).clicked() {
            p.set_out(p.position(d).unwrap_or(p.cursor));
        }
        ui.add_enabled_ui(!p.parts.is_empty(), |ui| {
            if ui.button("Previous sound").hint(shortcuts::with_key("Mark the sound before, past any silence", Cmd::PickPrev)).clicked() {
                p.jump(false);
            }
            if ui.button("Next sound").hint(shortcuts::with_key("Mark the next sound, past any silence", Cmd::PickNext)).clicked() {
                p.jump(true);
            }
        });
        let mut trim = !p.keep_silence;
        if ui.checkbox(&mut trim, "Cut off silence").hint("Leave out silence at both ends of the marked part").changed() {
            p.keep_silence = !trim;
        }
        if let Some((a, b)) = p.sel {
            ui.label(RichText::new(format!("{} – {}  ·  {:.2} s", clock(a), clock(b), b - a)).monospace());
        }
    });

    // ---- what it is
    ui.horizontal_wrapped(|ui| {
        for (i, l) in all.iter().enumerate() {
            let text = if i < 9 { format!("{} {l}", i + 1) } else { l.clone() };
            if ui.selectable_label(p.label == *l, RichText::new(text).color(label_color(l))).hint("What the sample is: its group in the project bin").clicked() {
                p.label = l.clone();
            }
        }
        let r = ui.add(egui::TextEdit::singleline(&mut p.new_label).hint_text("own category").desired_width(100.0));
        if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
            let l: String = p.new_label.trim().chars().take(40).collect();
            if !l.is_empty() {
                if !all.contains(&l) {
                    own.push(l.clone());
                }
                p.label = l;
            }
            p.new_label.clear();
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.label("Name");
        let next = d.project.next_sample_name(&p.label);
        let r = ui.add(egui::TextEdit::singleline(&mut p.name).hint_text(next).desired_width(180.0));
        let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        let uses = p.editing.and_then(|id| d.project.sample(id)).map(|s| d.project.uses_of(&s.buf));
        ui.add_enabled_ui(p.sel.is_some(), |ui| {
            let main = |t: String| egui::Button::new(RichText::new(t).strong().color(pal::primary_text())).fill(pal::target());
            if let Some(n) = uses {
                let what = if n == 0 { "Change sample".to_string() } else { format!("Change sample ({n} place{})", if n == 1 { "" } else { "s" }) };
                if ui.add(main(what)).hint("Give the sample this part instead: every clip and sampler that plays it changes").clicked() || enter {
                    again = true;
                }
                add |= ui.button("Add as a new one").hint(shortcuts::with_key("Keep the sample as it is", Cmd::PickAdd)).clicked();
            } else {
                add |= ui.add(main("Add sample".into())).hint(shortcuts::with_key("Put the marked part in the project bin", Cmd::PickAdd)).clicked() || enter;
            }
        });
    });
    if play {
        p.play(d);
    }
    if add || again {
        p.error = p.add(d, again).err().map(|e| format!("{e:#}"));
    }

    // ---- the samples of this file
    ui.separator();
    let mine: Vec<_> = d.project.samples.iter().filter(|s| s.from.as_ref().is_some_and(|f| Some(&f.path) == p.path.as_ref())).cloned().collect();
    egui::ScrollArea::vertical().id_salt("picker_list").auto_shrink([false, false]).show(ui, |ui| {
        if mine.is_empty() {
            ui.label(RichText::new("No samples of this file yet. Drag over the waveform, choose what it is, and add it.").small().color(pal::text_dim()));
        }
        ui.horizontal_wrapped(|ui| {
            for s in &mine {
                let r = ui.selectable_label(p.editing == Some(s.id), RichText::new(&s.name).color(label_color(&s.label)));
                if r.hint("Mark its part again, to change it").clicked() {
                    p.edit(s.id, s);
                }
            }
        });
    });
}

fn wave(p: &mut Picker, d: &DawState, size: egui::Vec2, ui: &mut Ui) {
    let (full, resp) = ui.allocate_exact_size(size, Sense::click_and_drag());
    let r = Rect::from_min_max(full.min, pos2(full.right(), full.bottom() - 12.0));
    let bar = Rect::from_min_max(pos2(full.left(), full.bottom() - 9.0), full.max);
    let q = ui.painter_at(full);
    q.rect_filled(r, cr(4.0), pal::wave_back());
    if p.dur <= 0.0 {
        q.text(r.center(), Align2::CENTER_CENTER, if p.path.is_some() { "Reading…" } else { "Open a video or recording" }, fid(14.0), pal::text_dim());
        return;
    }
    // ---- zoom at the pointer, or along
    if let Some(at) = resp.hover_pos() {
        let (zoom, scroll, shift) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta, i.modifiers.shift));
        let w = p.view.1 - p.view.0;
        let t = p.view.0 + ((at.x - r.left()) / r.width()) as f64 * w;
        let along = if shift && scroll.x == 0.0 { scroll.y } else { scroll.x };
        let k = if zoom != 1.0 { zoom as f64 } else if shift { 1.0 } else { (scroll.y as f64 * 0.005).exp() };
        let nw = (w / k).clamp(0.2, p.dur.max(0.2));
        let a = t - (t - p.view.0) * nw / w - (along / r.width()) as f64 * nw;
        let a = a.clamp(0.0, (p.dur - nw).max(0.0));
        p.view = (a, a + nw);
    }
    let (v0, w) = (p.view.0, (p.view.1 - p.view.0).max(1e-6));
    let x_of = |t: f64| r.left() + ((t - v0) / w) as f32 * r.width();
    let t_of = |x: f32| (v0 + ((x - r.left()) / r.width()) as f64 * w).clamp(0.0, p.dur);

    // ---- marking (at the press, not where the drag was noticed)
    let (pressed, origin, now) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.press_origin(), i.pointer.interact_pos()));
    if let (true, true, Some(o)) = (resp.is_pointer_button_down_on(), pressed, origin) {
        let near = |t: f64| (x_of(t) - o.x).abs() < 6.0;
        p.drag = if bar.expand(2.0).contains(o) {
            None
        } else {
            Some(match p.sel {
                Some((a, _)) if near(a) => Drag::In,
                Some((_, b)) if near(b) => Drag::Out,
                _ => Drag::New(t_of(o.x)),
            })
        };
    }
    if resp.dragged_by(egui::PointerButton::Primary) {
        if let Some(x) = now.map(|n| n.x) {
            let t = t_of(x);
            match p.drag {
                Some(Drag::New(o)) if (t - o).abs() > 0.002 => {
                    p.sel = Some((o.min(t), o.max(t).min(o.min(t) + LONGEST)));
                    p.editing = None;
                }
                Some(Drag::In) => p.sel = p.sel.map(|(_, b)| (t.min(b - 0.005).max(0.0), b)),
                Some(Drag::Out) => p.sel = p.sel.map(|(a, _)| (a, t.max(a + 0.005))),
                Some(_) => {}
                None => {
                    let a = (((x - bar.left()) / bar.width()) as f64 * p.dur - w / 2.0).clamp(0.0, (p.dur - w).max(0.0));
                    p.view = (a, a + w);
                }
            }
        }
    }
    if resp.clicked() {
        if let Some(Drag::New(t)) = p.drag {
            (p.cursor, p.sel, p.editing) = (t, None, None);
        }
    }
    if resp.drag_stopped() {
        if let (Some(Drag::New(_)), Some(s)) = (p.drag, p.sel) {
            p.cursor = s.0;
        }
    }

    // ---- drawing
    let mid = r.center().y;
    let half = r.height() * 0.5 - 4.0;
    if p.done {
        // (silence: between the parts with sound)
        let mut from = 0.0;
        for &(a, b) in p.parts.iter().chain(&[(p.dur, p.dur)]) {
            if a > from && a > v0 && from < v0 + w {
                q.rect_filled(Rect::from_min_max(pos2(x_of(from).max(r.left()), r.top()), pos2(x_of(a).min(r.right()), r.bottom())), 0.0, pal::bg_deep().gamma_multiply(0.7));
            }
            from = b;
        }
    }
    for s in d.project.samples.iter().filter(|s| p.editing != Some(s.id)) {
        let Some(f) = s.from.as_ref().filter(|f| Some(&f.path) == p.path.as_ref() && f.start < v0 + w && f.start + f.len > v0) else { continue };
        let c = label_color(&s.label);
        let b = Rect::from_min_max(pos2(x_of(f.start).max(r.left()), r.top()), pos2(x_of(f.start + f.len).min(r.right()), r.bottom()));
        q.rect_filled(b, 0.0, c.gamma_multiply(0.16));
        q.with_clip_rect(b).text(b.left_top() + vec2(3.0, 2.0), Align2::LEFT_TOP, &s.name, fid(10.0), c);
    }
    if let Some((a, b)) = p.sel {
        q.rect_filled(Rect::from_min_max(pos2(x_of(a), r.top()), pos2(x_of(b), r.bottom())), 0.0, label_color(&p.label).gamma_multiply(0.3));
    }
    let cols = r.width().ceil() as usize;
    for x in 0..cols {
        let i0 = ((v0 + x as f64 / r.width() as f64 * w) * COLS as f64) as usize;
        let i1 = (((v0 + (x + 1) as f64 / r.width() as f64 * w) * COLS as f64) as usize).max(i0 + 1).min(p.peaks.len());
        if i0 >= i1 {
            break;
        }
        // (a long film: a look at some of them is enough)
        let step = ((i1 - i0) / 64).max(1);
        let v = p.peaks[i0..i1].iter().step_by(step).fold(0.0f32, |a, b| a.max(*b)).min(1.0);
        let (px, y) = (r.left() + x as f32 + 0.5, (v * half).max(0.5));
        q.line_segment([pos2(px, mid - y), pos2(px, mid + y)], Stroke::new(1.0, pal::wave()));
    }
    if let Some((a, b)) = p.sel {
        for t in [a, b] {
            q.line_segment([pos2(x_of(t), r.top()), pos2(x_of(t), r.bottom())], Stroke::new(lw(2.0), label_color(&p.label)));
        }
    }
    let line = |t: f64, c| {
        if (v0..=v0 + w).contains(&t) {
            q.line_segment([pos2(x_of(t), r.top()), pos2(x_of(t), r.bottom())], Stroke::new(lw(1.0), c));
        }
    };
    line(p.cursor, pal::wave_cursor());
    if let Some(t) = p.position(d) {
        line(t, pal::text());
    }
    q.rect_filled(bar, cr(3.0), pal::bg_deep());
    let k = |t: f64| bar.left() + (t / p.dur) as f32 * bar.width();
    q.rect_filled(Rect::from_min_max(pos2(k(v0), bar.top()), pos2(k(v0 + w).max(k(v0) + 4.0), bar.bottom())), cr(3.0), pal::wave().gamma_multiply(0.5));
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, Pos2};

    /// A film with surround sound: its centre by a click, with what is marked kept.
    #[test]
    fn the_centre_of_a_film() {
        use crate::video::hear::{tests::level, Part};
        let f = crate::video::TempFile::new("karvus_picker_hear", "mkv").unwrap();
        if !crate::video::hear::tests::film(&f.0, true) {
            return;
        }
        let mut b = Bench { ctx: egui::Context::default(), p: Picker::default(), d: DawState::new(), own: Vec::new(), t: 0.0, texts: Vec::new() };
        b.p.show(f.0.clone(), None);
        let read = |b: &mut Bench| {
            for _ in 0..1000 {
                b.frame(vec![]);
                if b.p.done && b.texts.iter().any(|t| t.0.starts_with("2: 5.1")) {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            panic!("not read: {:?} {:?}", b.p.error, b.texts);
        };
        read(&mut b);
        b.p.sel = Some((0.2, 1.2));
        b.click("Everything");
        b.click("Centre (dialogue)");
        assert!(b.p.hear.part == Part::Centre && b.p.sel == Some((0.2, 1.2)));
        read(&mut b);
        b.click("Add sample");
        let s = b.d.project.samples.first().unwrap_or_else(|| panic!("{:?}", b.p.error)).clone();
        let at = |hz| level(&s.buf.channels[0][4800..43_200], s.buf.sample_rate, hz);
        assert!(at(500.0) > 0.2 && at(300.0) < 0.02, "{} {}", at(500.0), at(300.0));
        // opened again, also by its sample: still the centre
        b.p.show(f.0.clone(), None);
        assert_eq!(b.p.hear.part, Part::Centre);
        b.p.show(f.0.clone(), Some((s.id, &s)));
        assert!(b.p.hear.part == Part::Centre && b.p.editing == Some(s.id));
    }

    #[test]
    fn silence_parts() {
        let mut v = vec![0.0f32; COLS * 4];
        v[COLS..COLS + 40].fill(0.5);
        v[COLS + 60..COLS + 100].fill(0.5); // (a gap too short to count)
        v[COLS * 3..COLS * 3 + 40].fill(0.5);
        assert_eq!(parts(&v), [(1.0, 1.25), (3.0, 3.1)]);
        assert!(parts(&[0.0; 100]).is_empty());
    }

    struct Bench {
        ctx: egui::Context,
        p: Picker,
        d: DawState,
        own: Vec<String>,
        t: f64,
        texts: Vec<(String, Rect)>,
    }

    impl Bench {
        fn frame(&mut self, events: Vec<Event>) {
            self.t += 1.0 / 60.0;
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 560.0))), time: Some(self.t), events, ..Default::default() };
            let out = self.ctx.run_ui(input, |ui| body(&mut self.p, &mut self.d, &mut self.own, ui));
            self.texts = out.shapes.iter().filter_map(|c| if let egui::Shape::Text(t) = &c.shape { Some((t.galley.text().to_string(), t.visual_bounding_rect())) } else { None }).collect();
        }
        fn press(&mut self, at: Pos2, pressed: bool) {
            self.frame(vec![Event::PointerMoved(at), Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Default::default() }]);
        }
        fn click(&mut self, text: &str) {
            self.frame(vec![]);
            let at = self.texts.iter().find(|t| t.0.starts_with(text)).unwrap_or_else(|| panic!("no {text} in {:?}", self.texts)).1.center();
            self.press(at, true);
            self.press(at, false);
            self.frame(vec![]);
        }
        fn key(&mut self, key: Key) {
            self.frame(vec![Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers: Default::default() }]);
            self.frame(vec![Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers: Default::default() }]);
        }
    }

    /// Mark two sounds by keys past the silence between them, one by hand; change one: its
    /// clips follow.
    #[test]
    fn marking_samples() {
        let dir = std::env::temp_dir().join(format!("karvus_picker_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut x = vec![0.0f32; 48000 * 4];
        for (from, to, hz) in [(48000, 60000, 220.0f32), (120000, 144000, 440.0)] {
            for (i, v) in x.iter_mut().enumerate().take(to).skip(from) {
                *v = (i as f32 * hz * std::f32::consts::TAU / 48000.0).sin() * 0.5;
            }
        }
        let wav = dir.join("take.wav");
        crate::audio::save_wav(&wav, &AudioBuf::from_channels(vec![x], 48000), crate::audio::WavFormat::Pcm16, &Default::default()).unwrap();
        let mut b = Bench { ctx: egui::Context::default(), p: Picker::default(), d: DawState::new(), own: Vec::new(), t: 0.0, texts: Vec::new() };
        b.p.show(wav.clone(), None);
        for _ in 0..500 {
            b.frame(vec![]);
            if b.p.done {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(b.p.parts.len(), 2, "{:?}", b.p.error);
        b.key(Key::N);
        assert!((b.p.sel.unwrap().0 - 1.0).abs() < 0.01, "{:?}", b.p.sel);
        b.key(Key::Num2);
        b.key(Key::Enter);
        b.key(Key::N);
        b.click("5 Pitch");
        b.click("Add sample");
        let s = b.d.project.samples.clone();
        assert_eq!(s.iter().map(|s| (s.name.as_str(), s.label.as_str())).collect::<Vec<_>>(), [("Snare 1", "Snare"), ("Pitch 1", "Pitch")], "{:?}", b.p.error);
        assert_eq!(s[1].root.unwrap().0, 69);
        assert!((s[1].buf.duration_secs() - 0.5).abs() < 0.05);
        // a part by hand with silence around it: cut off; silence alone: refused
        let r = b.texts.iter().find(|t| t.0 == "Snare 1").unwrap().1;
        let y = r.center().y + 40.0;
        let (l, w) = (8.0, 900.0 - 16.0);
        let at = |t: f32| pos2(l + t / 4.0 * w, y);
        for (from, to) in [(0.5, 1.4), (0.1, 0.8)] {
            b.press(at(from), true);
            b.frame(vec![Event::PointerMoved(at((from + to) / 2.0))]);
            b.frame(vec![Event::PointerMoved(at(to))]);
            b.press(at(to), false);
            let sel = b.p.sel.unwrap();
            assert!((sel.0 - from as f64).abs() < 0.05 && (sel.1 - to as f64).abs() < 0.05, "{sel:?}");
            b.click("1 Kick");
            b.click("Add sample");
        }
        assert_eq!(b.d.project.samples.len(), 3);
        assert!(b.p.error.as_ref().unwrap().contains("silent"));
        let f = b.d.project.samples[2].from.clone().unwrap();
        assert!((f.start - 1.0).abs() < 0.02 && (f.len - 0.25).abs() < 0.05, "{f:?}");
        // a sample marked again: what plays it changes
        let id = s[0].id;
        b.d.use_sample(id, None, 0.0);
        b.p.edit(id, &s[0]);
        b.p.sel = Some((2.5, 3.0));
        b.click("Change sample (1 place)");
        assert_eq!(b.d.project.samples.len(), 3);
        let new = b.d.project.sample(id).unwrap();
        assert!((new.buf.duration_secs() - 0.5).abs() < 0.05);
        assert_eq!(b.d.project.uses_of(&new.buf), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
