//! The "Find sounds" window: scan a long video or recording for usable sounds (drums, notes,
//! noises), tune how strict each category is, listen, and send a sound to a sampler, an audio
//! clip or the sample editor (with its video). Rows can also be dragged onto the arrangement.

use crate::app::App;
use crate::audio::AudioBuf;
use crate::daw::project::TrackKind;
use crate::daw::{VideoTarget, Win};
use crate::finder::{self, Cand, Detect, Filter, Pick, Role, Scan, ScanJob};
use crate::ui::theme::*;
use crate::video::timemap::{Seg, TimeMap};
use egui::{Color32, RichText, Ui};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

const THUMB: (u32, u32) = (64, 36);
const ROW_H: f32 = 44.0;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum View {
    /// The picks of every category.
    Picks,
    Role(Role),
    /// Every sound the scan found (that passes the global filters).
    Everything,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Sort {
    Score,
    Time,
    Note,
    Clean,
    Length,
}

/// A found sound, ready to cut (also the drag payload).
#[derive(Clone, Debug)]
pub struct Found {
    pub path: PathBuf,
    /// Cut start and length, seconds into the source.
    pub start: f64,
    pub dur: f64,
    pub name: String,
    /// Root note and cents, for pitched sounds.
    pub root: Option<(u8, f32)>,
    pub video: bool,
    pub fade_in_ms: f32,
    pub fade_out_ms: f32,
    pub normalize: bool,
}

pub struct FinderUi {
    pub open: bool,
    pub path: Option<PathBuf>,
    pub scan: Option<Arc<Scan>>,
    pub job: Option<ScanJob>,
    pub error: Option<String>,
    view: View,
    sort: Sort,
    /// The picks / counts / best categories for `picked_for`.
    picks: Vec<Pick>,
    counts: Vec<usize>,
    best: Vec<Option<Role>>,
    picked_for: Option<(usize, Filter)>,
    thumbs: HashMap<u64, egui::TextureHandle>,
    thumb_wanted: HashSet<u64>,
    thumb_tx: Option<Sender<(u64, PathBuf, f64)>>,
    thumb_rx: Option<Receiver<(u64, Option<crate::video::media::Image>)>>,
    /// Cut sounds (by start and length in ms), for previews.
    cuts: HashMap<(u64, u64), Arc<AudioBuf>>,
    export: Option<Receiver<Result<usize, String>>>,
    /// Scan generation (thumbnails and picks belong to one scan).
    generation: usize,
}

impl Default for FinderUi {
    fn default() -> Self {
        Self { open: false, path: None, scan: None, job: None, error: None, view: View::Picks, sort: Sort::Score, picks: Vec::new(), counts: Vec::new(), best: Vec::new(), picked_for: None, thumbs: HashMap::new(), thumb_wanted: HashSet::new(), thumb_tx: None, thumb_rx: None, cuts: HashMap::new(), export: None, generation: 0 }
    }
}

/// Open the window on `path` and scan it.
pub fn open_file(app: &mut App, path: PathBuf) {
    let f = &mut app.finder;
    f.open = true;
    f.path = Some(path);
    start_scan(app);
}

fn start_scan(app: &mut App) {
    let detect = app.prefs.finder_detect.clone();
    let f = &mut app.finder;
    let Some(path) = f.path.clone() else { return };
    if let Some(j) = f.job.take() {
        j.cancel();
    }
    f.error = None;
    f.job = Some(finder::start(path, detect));
}

fn pick_file(app: &mut App) {
    let mut exts: Vec<&str> = crate::video::VIDEO_EXT.to_vec();
    exts.extend(["wav", "mp3", "flac", "ogg", "opus", "m4a", "aac", "aiff", "aif"]);
    let mut dlg = rfd::FileDialog::new().add_filter("Video or sound", &exts);
    if let Some(dir) = app.finder.path.as_ref().and_then(|p| p.parent()) {
        dlg = dlg.set_directory(dir);
    }
    if let Some(p) = dlg.pick_file() {
        open_file(app, p);
    }
}

// ---------------------------------------------------------------------------------- actions

impl Found {
    fn of(scan: &Scan, c: &Cand, role: Option<Role>, f: &Filter, conv: crate::dsp::notes::OctaveConvention) -> Found {
        let (start, dur) = finder::region(c, f);
        let tonal = role.is_none_or(|r| r.tonal());
        let root = c.pitch.filter(|_| tonal).map(|p| {
            let k = p.midi.round().clamp(0.0, 127.0);
            (k as u8, (p.midi - k) * 100.0)
        });
        let what = match (role, root) {
            (Some(r), Some((k, _))) => format!("{} {}", r.label().to_lowercase(), conv.midi_to_name(k as i32)),
            (Some(r), None) => r.label().to_lowercase(),
            (None, Some((k, _))) => conv.midi_to_name(k as i32),
            (None, None) => "sound".into(),
        };
        Found { path: scan.path.clone(), start, dur, name: format!("{what} {}", finder::clock(c.t)), root, video: scan.has_video, fade_in_ms: f.pre_ms.clamp(0.5, 4.0), fade_out_ms: f.tail_ms, normalize: f.normalize }
    }

    fn key(&self) -> (u64, u64) {
        ((self.start * 1000.0).round() as u64, (self.dur * 1000.0).round() as u64)
    }

    /// The sound, cut out of the source.
    pub fn cut(&self) -> anyhow::Result<AudioBuf> {
        let mut b = crate::video::media::extract_audio_range(&self.path, self.start, self.dur)?;
        finder::finish_cut(&mut b, self.fade_in_ms, self.fade_out_ms, self.normalize);
        Ok(b)
    }

    /// Where the cut is in the video.
    fn map(&self, len: usize, sr: u32) -> TimeMap {
        TimeMap { segs: vec![Seg { len, src: Some((self.start, self.start + len as f64 / sr.max(1) as f64)) }] }
    }
}

/// Load the sound into a sampler: on `track` (an instrument track), else on a new track.
pub fn to_sampler(app: &mut App, s: &Found, track: Option<u64>) -> anyhow::Result<()> {
    let buf = s.cut()?;
    let (sr, len) = (buf.sample_rate, buf.len());
    let d = &mut app.daw;
    let tid = match track.filter(|t| d.project.track(*t).is_some_and(|t| t.kind == TrackKind::Instrument)) {
        Some(t) => t,
        None => d.add_track(TrackKind::Instrument),
    };
    let sid = d.load_sample_into(tid, None, Arc::new(buf), &s.name, None, s.root).ok_or_else(|| anyhow::anyhow!("no sampler"))?;
    if s.video {
        d.set_edited_video(VideoTarget::Slot(tid, sid), s.path.clone(), s.map(len, sr), sr);
    } else {
        d.set_slot_video(tid, sid, None);
    }
    d.selected_track = Some(tid);
    d.show(Win::Instrument);
    d.status = Some(format!("Loaded {} into a sampler", s.name));
    Ok(())
}

/// Put the sound on an audio track (`track`, else the selected or a new one) at `beat`.
pub fn to_clip(app: &mut App, s: &Found, track: Option<u64>, beat: f64) -> anyhow::Result<()> {
    let buf = s.cut()?;
    let (sr, len) = (buf.sample_rate, buf.len());
    let d = &mut app.daw;
    let cid = d.add_audio_clip(track, beat, Arc::new(buf), &s.name, None);
    if s.video {
        d.set_edited_video(VideoTarget::Clip(cid), s.path.clone(), s.map(len, sr), sr);
    }
    d.status = Some(format!("Added {} as a clip", s.name));
    Ok(())
}

/// Open the sound in the sample editor.
fn to_editor(app: &mut App, s: &Found) -> anyhow::Result<()> {
    if app.dirty {
        anyhow::bail!("The sample editor has unsaved changes: save them first (or send the sound to a sampler or a clip)");
    }
    let buf = s.cut()?;
    let map = s.map(buf.len(), buf.sample_rate);
    app.editor_open_cut(buf, s.video.then(|| s.path.clone()), map, s.root);
    app.mode = crate::app::Mode::Editor;
    app.status = format!("{} (from {})", s.name, s.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
    Ok(())
}

// ---------------------------------------------------------------------------------- window

pub fn window(app: &mut App, ui: &mut Ui) {
    poll(app, ui.ctx());
    if !app.finder.open {
        return;
    }
    let mut open = true;
    egui::Window::new("Find sounds")
        .id(egui::Id::NULL.with("karvus_finder"))
        .open(&mut open)
        .default_size([1000.0, 640.0])
        .min_size([700.0, 360.0])
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(ui.ctx().content_rect().center())
        .collapsible(false)
        .resizable(true)
        .show(ui.ctx(), |ui| body(app, ui));
    if !open {
        app.finder.open = false;
        if let Some(j) = app.finder.job.take() {
            j.cancel();
        }
    }
    // remember the settings (when the pointer is up, like the Settings window)
    if app.prefs != crate::settings::get() && !ui.input(|i| i.pointer.any_down()) {
        if let Err(e) = crate::settings::save(&app.prefs) {
            app.finder.error = Some(format!("Could not save the settings: {e:#}"));
        }
    }
    let f = &app.finder;
    if f.job.is_some() || f.export.is_some() || !f.thumb_wanted.is_empty() {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    }
}

/// Finished scans, thumbnails and exports.
fn poll(app: &mut App, ctx: &egui::Context) {
    let f = &mut app.finder;
    if let Some(j) = &f.job {
        if let Ok(r) = j.rx.try_recv() {
            f.job = None;
            match r {
                Ok(s) => {
                    f.scan = Some(Arc::new(s));
                    f.generation += 1;
                    f.picked_for = None;
                    f.thumbs.clear();
                    f.thumb_wanted.clear();
                    f.cuts.clear();
                }
                Err(e) if e.to_string() == "cancelled" => {}
                Err(e) => f.error = Some(format!("{e:#}")),
            }
        }
    }
    if let Some(rx) = &f.thumb_rx {
        while let Ok((k, img)) = rx.try_recv() {
            f.thumb_wanted.remove(&k);
            if let Some(img) = img {
                let ci = egui::ColorImage::from_rgba_unmultiplied([img.w as usize, img.h as usize], &img.px);
                f.thumbs.insert(k, ctx.load_texture(format!("finder_thumb_{k}"), ci, egui::TextureOptions::LINEAR));
            }
        }
    }
    if let Some(rx) = &f.export {
        if let Ok(r) = rx.try_recv() {
            f.export = None;
            match r {
                Ok(n) => app.daw.status = Some(format!("Exported {n} sounds")),
                Err(e) => f.error = Some(e),
            }
        }
    }
}

fn thumb(f: &mut FinderUi, path: &std::path::Path, t: f64) -> Option<egui::TextureHandle> {
    let k = (t * 1000.0).round() as u64;
    if let Some(h) = f.thumbs.get(&k) {
        return Some(h.clone());
    }
    if f.thumb_wanted.insert(k) {
        if f.thumb_tx.is_none() {
            let (tx, rx) = channel::<(u64, PathBuf, f64)>();
            let (otx, orx) = channel();
            std::thread::spawn(move || {
                while let Ok((k, p, t)) = rx.recv() {
                    let img = crate::video::media::grab_frame(&p, t, THUMB.0, THUMB.1).ok();
                    if otx.send((k, img)).is_err() {
                        break;
                    }
                }
            });
            f.thumb_tx = Some(tx);
            f.thumb_rx = Some(orx);
        }
        // a frame a little into the sound (the very first one is often a cut)
        let _ = f.thumb_tx.as_ref().map(|tx| tx.send((k, path.to_path_buf(), t + 0.05)));
    }
    None
}

fn role_color(r: Option<Role>) -> Color32 {
    match r {
        Some(r) if r == Role::Held => pal::wave(),
        Some(r) if r.tonal() => pal::accent(),
        Some(Role::Noise | Role::Impact) => pal::warn(),
        Some(_) => pal::target(),
        None => pal::text_dim(),
    }
}

fn body(app: &mut App, ui: &mut Ui) {
    // header: the source and the scan
    ui.horizontal(|ui| {
        if ui.button("Open…").on_hover_text("Pick a video or a recording to look through").clicked() {
            pick_file(app);
        }
        let f = &app.finder;
        match (&f.path, &f.scan) {
            (Some(p), _) => {
                let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let dur = f.scan.as_ref().filter(|s| &s.path == p).map(|s| format!("  ·  {}", finder::clock(s.duration))).unwrap_or_default();
                ui.label(RichText::new(format!("{name}{dur}")).strong()).on_hover_text(p.display().to_string());
            }
            _ => {
                ui.label(RichText::new("No file yet").color(pal::text_dim()));
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let f = &app.finder;
            if let Some(j) = &f.job {
                if ui.button("Cancel").clicked() {
                    j.cancel();
                }
                let phase = j.phase.lock().unwrap().clone();
                ui.add(egui::ProgressBar::new(j.fraction()).desired_width(260.0).text(phase).animate(true));
            } else if f.path.is_some() {
                let stale = f.scan.as_ref().is_some_and(|s| s.detect != app.prefs.finder_detect);
                let label = if f.scan.is_none() { "Scan" } else { "Scan again" };
                let b = egui::Button::new(RichText::new(label).strong().color(if stale { Color32::BLACK } else { ui.visuals().text_color() }));
                let b = if stale { b.fill(pal::target()) } else { b };
                if ui.add(b).on_hover_text(if stale { "The detection settings changed: scan again to use them" } else { "Listen through the file again" }).clicked() {
                    start_scan(app);
                }
            }
        });
    });
    if let Some(e) = &app.finder.error {
        ui.label(RichText::new(e).color(pal::warn()));
    }
    ui.separator();
    let avail = ui.available_size();
    ui.horizontal_top(|ui| {
        ui.allocate_ui_with_layout(egui::vec2(300.0, avail.y), egui::Layout::top_down(egui::Align::Min), |ui| {
            egui::ScrollArea::vertical().id_salt("finder_side").auto_shrink([false, false]).show(ui, |ui| side(app, ui));
        });
        ui.separator();
        ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), avail.y), egui::Layout::top_down(egui::Align::Min), |ui| results(app, ui));
    });
}

/// Small label + widget row.
fn row(ui: &mut Ui, label: &str, tip: &str, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.add_sized([118.0, 18.0], egui::Label::new(RichText::new(label).small().color(pal::text_dim()))).on_hover_text(tip);
        add(ui);
    });
}

fn side(app: &mut App, ui: &mut Ui) {
    let conv = app.convention;
    let counts = app.finder.counts.clone();
    // ---- categories
    egui::CollapsingHeader::new(RichText::new("Categories").strong()).default_open(true).show(ui, |ui| {
        ui.label(RichText::new("Strictness: how well a sound must fit. The middle meets every threshold.").small().color(pal::text_dim()));
        ui.horizontal(|ui| {
            ui.label(RichText::new("All:").small().color(pal::text_dim()));
            for (l, v, tip) in [("Loose", 0.2, "Find more (and less certain) sounds"), ("Default", 0.5, "Every threshold met"), ("Strict", 0.8, "Only the clearest examples")] {
                if ui.small_button(l).on_hover_text(tip).clicked() {
                    app.prefs.finder_filter.roles.iter_mut().for_each(|r| r.strict = v);
                }
            }
        });
        let f = &mut app.prefs.finder_filter;
        for (i, r) in Role::ALL.iter().enumerate() {
            let o = f.role_mut(*r);
            ui.horizontal(|ui| {
                ui.checkbox(&mut o.on, "");
                ui.add_sized([70.0, 18.0], egui::Label::new(RichText::new(r.label()).color(if o.on { role_color(Some(*r)) } else { pal::text_dim() }))).on_hover_text(r.hint());
                ui.add_enabled(o.on, egui::Slider::new(&mut o.strict, 0.0..=1.0).show_value(false)).on_hover_text("Left: loose. Right: strict.");
                if let Some(n) = counts.get(i) {
                    ui.label(RichText::new(n.to_string()).small().color(pal::text_dim())).on_hover_text("Sounds that fit (before the number per category)");
                }
            });
        }
    });
    // ---- filters
    egui::CollapsingHeader::new(RichText::new("Filters").strong()).default_open(true).show(ui, |ui| {
        let f = &mut app.prefs.finder_filter;
        row(ui, "Results per category", "How many sounds each category shows", |ui| {
            ui.add(egui::DragValue::new(&mut f.per_role).range(1..=500));
        });
        row(ui, "Clean (above bg)", "How much louder than the sound just before it: higher finds isolated sounds, without other noise under them", |ui| {
            ui.add(egui::Slider::new(&mut f.min_clean_db, -10.0..=40.0).suffix(" dB"));
        });
        row(ui, "Length", "Shortest and longest sound", |ui| {
            ui.add(egui::DragValue::new(&mut f.min_len).range(0.0..=20.0).speed(0.01).suffix(" s"));
            ui.label("–");
            ui.add(egui::DragValue::new(&mut f.max_len).range(0.05..=30.0).speed(0.01).suffix(" s"));
        });
        row(ui, "Pitched: voiced", "How much of a pitched sound must have a clear pitch", |ui| {
            ui.add(egui::Slider::new(&mut f.min_voiced, 0.0..=1.0));
        });
        row(ui, "Pitched: wobble", "How much a pitched sound's pitch may move (10th to 90th percentile). Lower: steadier notes, easier to tune", |ui| {
            ui.add(egui::Slider::new(&mut f.max_spread, 5.0..=400.0).suffix(" c").logarithmic(true));
        });
        row(ui, "Pitched: notes", "The note range of pitched sounds", |ui| {
            let mut lo = f.key_lo as i32;
            let mut hi = f.key_hi as i32;
            ui.add(egui::DragValue::new(&mut lo).range(0..=127).custom_formatter(|v, _| conv.midi_to_name(v as i32)));
            ui.label("–");
            ui.add(egui::DragValue::new(&mut hi).range(0..=127).custom_formatter(|v, _| conv.midi_to_name(v as i32)));
            f.key_lo = lo.clamp(0, 127) as u8;
            f.key_hi = hi.clamp(lo.clamp(0, 127), 127) as u8;
        });
        row(ui, "Spacing", "No two picks from closer together than this (so the results spread over the whole file)", |ui| {
            ui.add(egui::DragValue::new(&mut f.spacing).range(0.0..=60.0).speed(0.05).suffix(" s"));
        });
        ui.checkbox(&mut f.share, "A sound may be in several categories").on_hover_text("Off: each sound only shows in the category it fits best");
        if ui.small_button("Reset filters").clicked() {
            let roles = f.roles.clone();
            *f = Filter { roles, ..Default::default() };
        }
    });
    // ---- cut
    egui::CollapsingHeader::new(RichText::new("Cut").strong()).default_open(false).show(ui, |ui| {
        let f = &mut app.prefs.finder_filter;
        row(ui, "Before the start", "Keep a little before the onset (it fades in)", |ui| {
            ui.add(egui::DragValue::new(&mut f.pre_ms).range(0.0..=500.0).suffix(" ms"));
        });
        row(ui, "After the end", "Keep this much after the sound ends (it fades out)", |ui| {
            ui.add(egui::DragValue::new(&mut f.tail_ms).range(0.0..=2000.0).suffix(" ms"));
        });
        ui.checkbox(&mut f.normalize, "Normalise (peak -1 dB)");
    });
    // ---- detection
    egui::CollapsingHeader::new(RichText::new("Detection").strong()).default_open(false).show(ui, |ui| {
        ui.label(RichText::new("These need a new scan.").small().color(pal::text_dim()));
        let d = &mut app.prefs.finder_detect;
        row(ui, "Sensitivity", "How easily a change in the sound counts as a new hit. Higher: quieter and denser hits", |ui| {
            ui.add(egui::Slider::new(&mut d.sensitivity, 0.0..=1.0));
        });
        row(ui, "Quietest", "Ignore anything quieter than this", |ui| {
            ui.add(egui::Slider::new(&mut d.floor_db, -90.0..=-10.0).suffix(" dB"));
        });
        row(ui, "Hit gap", "Shortest time between two hits", |ui| {
            ui.add(egui::DragValue::new(&mut d.min_gap_ms).range(5.0..=2000.0).suffix(" ms"));
        });
        row(ui, "Hit ends at", "A hit ends when it falls this far under its peak. More: longer tails", |ui| {
            ui.add(egui::Slider::new(&mut d.tail_db, 6.0..=80.0).suffix(" dB"));
        });
        row(ui, "Longest hit", "Hits are cut off after this", |ui| {
            ui.add(egui::DragValue::new(&mut d.max_len).range(0.1..=20.0).speed(0.05).suffix(" s"));
        });
        row(ui, "Pitch range", "Lowest and highest pitch to look for", |ui| {
            ui.add(egui::DragValue::new(&mut d.min_hz).range(20.0..=1000.0).suffix(" Hz"));
            ui.label("–");
            ui.add(egui::DragValue::new(&mut d.max_hz).range(100.0..=5000.0).suffix(" Hz"));
        });
        row(ui, "Pitch tracker", "The pitch detection algorithm", |ui| {
            egui::ComboBox::from_id_salt("finder_algo").width(150.0).selected_text(d.algo.label()).show_ui(ui, |ui| {
                for a in crate::dsp::pitch_detect::DetectAlgo::ALL {
                    ui.selectable_value(&mut d.algo, a, a.label());
                }
            });
        });
        row(ui, "Pitch certainty", "How sure the tracker must be that there's a pitch (lower: stricter)", |ui| {
            ui.add(egui::Slider::new(&mut d.voicing, 0.01..=0.6));
        });
        ui.checkbox(&mut d.held, "Look for held notes everywhere").on_hover_text("Also find steady notes that don't start with a clear hit (inside music, singing, hums). Slower");
        ui.add_enabled_ui(d.held, |ui| {
            row(ui, "Held: steadiness", "How far a held note may wander from its pitch", |ui| {
                ui.add(egui::Slider::new(&mut d.held_cents, 5.0..=150.0).suffix(" c"));
            });
            row(ui, "Held: shortest", "Shortest held note", |ui| {
                ui.add(egui::DragValue::new(&mut d.held_min).range(0.05..=10.0).speed(0.01).suffix(" s"));
            });
        });
        if ui.small_button("Reset detection").clicked() {
            *d = Detect::default();
        }
    });
    app.prefs.finder_filter.sanitize();
    app.prefs.finder_detect.sanitize();
}

/// The rows to show: (candidate, its pick or best category).
fn rows(f: &FinderUi, scan: &Scan, filter: &Filter) -> Vec<(usize, Option<Pick>, Option<Role>)> {
    let mut v: Vec<(usize, Option<Pick>, Option<Role>)> = match f.view {
        View::Picks => f.picks.iter().map(|p| (p.cand, Some(*p), Some(p.role))).collect(),
        View::Role(r) => f.picks.iter().filter(|p| p.role == r).map(|p| (p.cand, Some(*p), Some(p.role))).collect(),
        View::Everything => scan
            .cands
            .iter()
            .enumerate()
            .filter(|(_, c)| c.clean >= filter.min_clean_db && c.dur >= filter.min_len && c.dur <= filter.max_len)
            .map(|(i, _)| (i, f.picks.iter().find(|p| p.cand == i).copied(), f.best.get(i).copied().flatten()))
            .collect(),
    };
    let c = |i: usize| &scan.cands[i];
    let note = |i: usize| c(i).pitch.map(|p| p.midi).unwrap_or(f32::MAX);
    match f.sort {
        Sort::Score if f.view == View::Everything => v.sort_by(|a, b| b.1.map(|p| p.score).unwrap_or(-1.0).total_cmp(&a.1.map(|p| p.score).unwrap_or(-1.0)).then(c(b.0).clean.total_cmp(&c(a.0).clean))),
        Sort::Score => {}
        Sort::Time => v.sort_by(|a, b| c(a.0).t.total_cmp(&c(b.0).t)),
        Sort::Note => v.sort_by(|a, b| note(a.0).total_cmp(&note(b.0))),
        Sort::Clean => v.sort_by(|a, b| c(b.0).clean.total_cmp(&c(a.0).clean)),
        Sort::Length => v.sort_by(|a, b| c(b.0).dur.total_cmp(&c(a.0).dur)),
    }
    v
}

fn results(app: &mut App, ui: &mut Ui) {
    let Some(scan) = app.finder.scan.clone() else {
        ui.add_space(30.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("Look through a long video or recording for sounds to sample").strong());
            ui.add_space(4.0);
            ui.label(RichText::new("Drums, pitched notes, held notes, noises and impacts are sorted into categories.\nTune how strict each category is on the left; listen, then send a sound to a sampler,\nan audio clip or the sample editor (its video comes along), or drag it onto a track.").color(pal::text_dim()));
            ui.add_space(8.0);
            if app.finder.job.is_none() && ui.button(RichText::new("Open a video or recording…").strong()).clicked() {
                pick_file(app);
            }
        });
        return;
    };
    // picks for the current filter
    let filter = app.prefs.finder_filter.clone();
    let f = &mut app.finder;
    if f.picked_for.as_ref() != Some(&(f.generation, filter.clone())) {
        f.picks = finder::select(&scan.cands, &filter);
        f.counts = finder::counts(&scan.cands, &filter);
        f.best = finder::best_roles(&scan.cands, &filter);
        f.picked_for = Some((f.generation, filter.clone()));
    }
    // view chips
    ui.horizontal_wrapped(|ui| {
        let n_all = scan.cands.len();
        if ui.selectable_label(f.view == View::Picks, format!("Best ({})", f.picks.len())).on_hover_text("The best sounds of every category").clicked() {
            f.view = View::Picks;
        }
        for r in Role::ALL {
            let n = f.picks.iter().filter(|p| p.role == r).count();
            if n == 0 {
                continue;
            }
            if ui.selectable_label(f.view == View::Role(r), RichText::new(format!("{} {n}", r.label())).color(role_color(Some(r)))).on_hover_text(r.hint()).clicked() {
                f.view = View::Role(r);
            }
        }
        if ui.selectable_label(f.view == View::Everything, format!("Everything ({n_all})")).on_hover_text("Every sound the scan found (only the length and clean filters apply)").clicked() {
            f.view = View::Everything;
        }
    });
    let rows = rows(f, &scan, &filter);
    let mut export = None;
    let conv0 = app.convention;
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("{} sounds", rows.len())).small().color(pal::text_dim()));
        ui.label(RichText::new("Sort").small().color(pal::text_dim()));
        for (s, l) in [(Sort::Score, "score"), (Sort::Time, "time"), (Sort::Note, "note"), (Sort::Clean, "clean"), (Sort::Length, "length")] {
            if ui.selectable_label(f.sort == s, RichText::new(l).small()).clicked() {
                f.sort = s;
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if f.export.is_some() {
                ui.spinner();
            } else if ui.add_enabled(!rows.is_empty(), egui::Button::new("Export…")).on_hover_text("Save these sounds as WAV files in a folder (pitched ones with their root note)").clicked() {
                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                    let list: Vec<(String, Found)> = rows
                        .iter()
                        .enumerate()
                        .map(|(n, (i, _, role))| {
                            let s = Found::of(&scan, &scan.cands[*i], *role, &filter, conv0);
                            let file = format!("{:03} {}.wav", n + 1, s.name.replace([':', '/', '\\'], "-"));
                            (file, s)
                        })
                        .collect();
                    let (tx, rx) = channel();
                    std::thread::spawn(move || {
                        let mut n = 0;
                        let r = (|| {
                            for (file, s) in list {
                                let b = s.cut().map_err(|e| format!("{e:#}"))?;
                                let meta = crate::audio::SampleMeta { root_note: s.root.map(|r| r.0), fine_cents: s.root.map(|r| r.1).unwrap_or(0.0), loop_points: None };
                                crate::audio::save_wav(&dir.join(file), &b, crate::audio::WavFormat::Pcm24, &meta).map_err(|e| format!("{e:#}"))?;
                                n += 1;
                            }
                            Ok(n)
                        })();
                        let _ = tx.send(r);
                    });
                    export = Some(rx);
                }
            }
        });
    });
    if export.is_some() {
        f.export = export;
    }
    ui.separator();
    let conv = app.convention;
    let mut action: Option<(Found, u8)> = None; // 0 play, 1 sampler, 2 clip, 3 editor
    egui::ScrollArea::vertical().id_salt("finder_rows").auto_shrink([false, false]).show_rows(ui, ROW_H, rows.len(), |ui, range| {
        for &(i, pick, role) in &rows[range] {
            let c = &scan.cands[i];
            let s = Found::of(&scan, c, role, &filter, conv);
            ui.horizontal(|ui| {
                ui.set_height(ROW_H - 4.0);
                // the thumbnail and the description can be dragged onto the arrangement
                let id = ui.scope_id().with(("finder_row", i));
                let r = ui
                    .dnd_drag_source(id, s.clone(), |ui| {
                        ui.horizontal(|ui| {
                            let (rect, _) = ui.allocate_exact_size(egui::vec2(THUMB.0 as f32, THUMB.1 as f32), egui::Sense::hover());
                            ui.painter().rect_filled(rect, 3.0, pal::bg_deep());
                            if scan.has_video {
                                if let Some(t) = thumb(&mut app.finder, &scan.path, c.t) {
                                    ui.painter().image(t.id(), rect, egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0)), Color32::WHITE);
                                }
                            }
                            ui.painter().rect_filled(egui::Rect::from_min_size(rect.min, egui::vec2(3.0, rect.height())), 0.0, role_color(role));
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 1.0;
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(role.map(|r| r.label()).unwrap_or("–")).strong().color(role_color(role)));
                                    ui.label(RichText::new(finder::clock(c.t)).monospace());
                                    if let (Some(p), true) = (c.pitch, role.is_none_or(|r| r.tonal())) {
                                        let k = p.midi.round();
                                        ui.label(RichText::new(format!("{} {:+.0}c", conv.midi_to_name(k as i32), (p.midi - k) * 100.0)).strong().color(pal::accent()));
                                    }
                                });
                                let mut info = format!("{:.2} s  ·  clean {:.0} dB  ·  peak {:.0} dB", c.dur, c.clean, c.peak_db);
                                if let (Some(p), true) = (c.pitch, role.is_none_or(|r| r.tonal())) {
                                    info += &format!("  ·  wobble {:.0} c  ·  voiced {:.0}%", p.spread, p.voiced * 100.0);
                                }
                                if let Some(p) = pick {
                                    info += &format!("  ·  score {:.2}", p.score);
                                }
                                ui.label(RichText::new(info).small().color(pal::text_dim()));
                            });
                        });
                    })
                    .response;
                r.on_hover_text("Drag onto an instrument track: load it into the sampler. Onto an audio track or empty space: an audio clip there.");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.small_button("Editor").on_hover_text("Open it in the sample editor").clicked() {
                        action = Some((s.clone(), 3));
                    }
                    if ui.small_button("Clip").on_hover_text("Put it on an audio track at the playhead").clicked() {
                        action = Some((s.clone(), 2));
                    }
                    if ui.small_button("Sampler").on_hover_text("A new instrument track with a sampler playing it (tuned to its note)").clicked() {
                        action = Some((s.clone(), 1));
                    }
                    if ui.button("Play").clicked() {
                        action = Some((s.clone(), 0));
                    }
                });
            });
        }
    });
    if let Some((s, what)) = action {
        let r = match what {
            0 => preview(app, &s),
            1 => to_sampler(app, &s, None),
            2 => {
                let beat = crate::ui::daw::snap_beat(app.daw.position_beats(), 1.0);
                let track = app.daw.selected_track.filter(|t| app.daw.project.track(*t).is_some_and(|t| t.kind == TrackKind::Audio));
                to_clip(app, &s, track, beat)
            }
            _ => to_editor(app, &s),
        };
        app.finder.error = r.err().map(|e| format!("{e:#}"));
    }
}

fn preview(app: &mut App, s: &Found) -> anyhow::Result<()> {
    let k = s.key();
    let b = match app.finder.cuts.get(&k) {
        Some(b) => b.clone(),
        None => {
            let b = Arc::new(s.cut()?);
            if app.finder.cuts.len() > 200 {
                app.finder.cuts.clear();
            }
            app.finder.cuts.insert(k, b.clone());
            b
        }
    };
    app.daw.engine.shared.preview(b);
    Ok(())
}
