//! The "Find sounds" window: scan a long video or recording for usable sounds (drums, notes,
//! noises), tune how strict each category is, listen, and send a sound to a sampler, an audio
//! clip or the sample editor (with its video). Rows can also be dragged onto the arrangement.

use crate::ui::HintExt as _;
use crate::app::App;
use crate::archive::{Job, Out, Progress};
use crate::audio::{AudioBuf, SampleMeta, WavFormat};
use crate::daw::project::TrackKind;
use crate::daw::{DawState, VideoTarget, Win};
use crate::finder::{self, Cand, Detect, Filter, Pick, Role, Scan, ScanJob};
use crate::ui::daw::files::{sampler_menu, sampler_spots, selected_sampler, SamplerTo};
use crate::ui::theme::*;
use crate::video::hear::{self, Hear};
use crate::video::timemap::{Seg, TimeMap};
use egui::{Color32, RichText, Ui};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

const THUMB: (u32, u32) = (64, 36);
const ROW_H: f32 = 44.0;
/// On a phone held upright the buttons are under the sound.
const TALL_H: f32 = 84.0;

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
    /// Its category in the project bin.
    pub label: &'static str,
    /// Which sound track and speakers of the source.
    pub hear: Hear,
}

pub struct FinderUi {
    pub open: bool,
    /// On a phone: the settings show in place of the sounds.
    settings: bool,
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
    export: Option<Job<usize>>,
    /// Scan generation (thumbnails and picks belong to one scan).
    generation: usize,
}

impl Default for FinderUi {
    fn default() -> Self {
        Self { open: false, settings: false, path: None, scan: None, job: None, error: None, view: View::Picks, sort: Sort::Score, picks: Vec::new(), counts: Vec::new(), best: Vec::new(), picked_for: None, thumbs: HashMap::new(), thumb_wanted: HashSet::new(), thumb_tx: None, thumb_rx: None, cuts: HashMap::new(), export: None, generation: 0 }
    }
}

/// Open the window on `path` and scan it.
pub fn open_file(app: &mut App, path: PathBuf) {
    let f = &mut app.finder;
    f.open = true;
    crate::ui::hear::forget(&path);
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
    let h = hear::of(&path);
    f.job = Some(finder::start(path, detect, h));
}

fn pick_file(app: &mut App) {
    let mut exts: Vec<&str> = crate::video::VIDEO_EXT.to_vec();
    exts.extend(["wav", "mp3", "flac", "ogg", "opus", "m4a", "aac", "aiff", "aif"]);
    let mut dlg = crate::ui::dialog::FileDialog::new().add_filter("Video or sound", &exts);
    if let Some(dir) = app.finder.path.as_ref().and_then(|p| p.parent()) {
        dlg = dlg.set_directory(dir);
    }
    dlg.file_then(open_file);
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
        Found { path: scan.path.clone(), start, dur, name: format!("{what} {}", finder::clock(c.t)), root, video: scan.has_video, fade_in_ms: f.pre_ms.clamp(0.5, 4.0), fade_out_ms: f.tail_ms, normalize: f.normalize, label: role.map_or("", bin_label), hear: scan.hear }
    }

    fn key(&self) -> (u64, u64) {
        ((self.start * 1000.0).round() as u64, (self.dur * 1000.0).round() as u64)
    }

    /// The sound, cut out of the source.
    pub fn cut(&self) -> anyhow::Result<AudioBuf> {
        let mut b = crate::video::media::extract_audio_range(&self.path, self.start, self.dur, self.hear)?;
        finder::finish_cut(&mut b, self.fade_in_ms, self.fade_out_ms, self.normalize);
        Ok(b)
    }

    /// Where the cut is in the video.
    fn map(&self, len: usize, sr: u32) -> TimeMap {
        TimeMap { segs: vec![Seg { len, src: Some((self.start, self.start + len as f64 / sr.max(1) as f64)) }] }
    }
}

/// The bin's category for a kind of sound.
fn bin_label(r: Role) -> &'static str {
    match r {
        Role::Kick => "Kick",
        Role::Snare | Role::Clap => "Snare",
        Role::Hat => "Hi-hat",
        Role::Cymbal => "Crash",
        r if r.tonal() => "Pitch",
        r => r.label(),
    }
}

/// Keep the sound as a sample in the project bin, under its category.
pub fn to_bin(d: &mut DawState, s: &Found) -> anyhow::Result<u64> {
    let buf = s.cut()?;
    let (sr, len) = (buf.sample_rate, buf.len());
    let from = crate::daw::samples::Source { path: s.path.clone(), start: s.start, len: s.dur, hear: s.hear };
    let id = d.add_sample(crate::daw::samples::NewSample { label: s.label.into(), name: s.name.clone(), buf: Arc::new(buf), root: s.root, from: Some(from) });
    if s.video {
        d.set_edited_video(VideoTarget::Sample(id), s.path.clone(), s.map(len, sr), sr);
    }
    d.status = Some(format!("Added {} to the project bin", s.name));
    Ok(id)
}

/// Where downloaded sounds go.
pub enum To {
    File(PathBuf),
    /// A file for each, beside what is there.
    Folder(PathBuf),
    /// One .zip or .tar.gz.
    Archive(PathBuf),
}

impl To {
    pub fn path(&self) -> &std::path::Path {
        let (To::File(p) | To::Folder(p) | To::Archive(p)) = self;
        p
    }
}

/// A sound's name (it has a time in it) as one of a file.
fn file_name(name: &str) -> String {
    crate::collab::blobs::safe_stem(&name.replace([':', '/', '\\'], "-").replace('#', "s"), "sound")
}

/// Cut the sounds and write them as WAVs with their root notes. Says how many. `video`: beside
/// each one from a video an .mp4 of the same name, its picture and sound.
pub fn download(list: &[Found], to: &To, video: bool, p: &Progress) -> anyhow::Result<usize> {
    p.expect(list.len() as u64);
    let meta = |s: &Found| SampleMeta { root_note: s.root.map(|r| r.0), fine_cents: s.root.map(|r| r.1).unwrap_or(0.0), loop_points: None };
    let digits = list.len().to_string().len().max(3);
    let named = |i: usize, s: &Found| format!("{:0digits$} {}.wav", i + 1, file_name(&s.name));
    let mut out = match to {
        To::Archive(a) => Some(Out::create(a, p)?),
        _ => None,
    };
    let top = to.path().file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let top = crate::collab::blobs::safe_stem(top.trim_end_matches(".zip").trim_end_matches(".tgz").trim_end_matches(".tar.gz"), "Sounds");
    for (i, s) in list.iter().enumerate() {
        p.step(0)?;
        let b = s.cut()?;
        // (made first: a sound whose video can't be cut isn't half downloaded)
        let mp4 = match video && s.video {
            true => {
                let f = crate::video::TempFile::new("karvus_download", "mp4")?;
                crate::video::timemap::bake_with_sound(&s.path, &s.map(b.len(), b.sample_rate), &b, &f.0)?;
                p.step(0)?;
                Some(f)
            }
            false => None,
        };
        let wav = match (&mut out, to) {
            (Some(o), _) => {
                let name = format!("{top}/{}", named(i, s));
                o.wav(&name, &b, WavFormat::Pcm24, &meta(s), false)?;
                if let Some(f) = &mp4 {
                    o.file_uncounted(&format!("{}.mp4", name.trim_end_matches(".wav")), &f.0)?;
                }
                None
            }
            (_, To::Folder(d)) => Some(crate::archive::free(d, &named(i, s))),
            _ => Some(to.path().to_path_buf()),
        };
        if let Some(wav) = wav {
            crate::audio::save_wav(&wav, &b, WavFormat::Pcm24, &meta(s))?;
            if let Some(f) = &mp4 {
                // (nobody was asked about this name: what has it already stays)
                let stem = wav.file_stem().unwrap_or_default().to_string_lossy();
                let to = crate::archive::free(wav.parent().unwrap_or(std::path::Path::new(".")), &format!("{stem}.mp4"));
                let copied = std::fs::File::create_new(&to).and_then(|mut o| std::io::copy(&mut std::fs::File::open(&f.0)?, &mut o));
                if let Err(e) = copied {
                    if e.kind() != std::io::ErrorKind::AlreadyExists {
                        let _ = std::fs::remove_file(&to);
                    }
                    return Err(anyhow::Error::new(e).context(format!("writing {}", to.display())));
                }
            }
        }
        p.step(1)?;
    }
    if let Some(o) = out {
        o.finish()?;
    }
    Ok(list.len())
}

/// Load the sound into the sampler of `track` (an instrument track).
pub fn to_sampler(app: &mut App, s: &Found, track: u64) -> anyhow::Result<()> {
    let buf = s.cut()?;
    load_cut(&mut app.daw, s, buf, track, None, 0)
}

/// Load the sound where the Sampler menu says.
fn to_spot(d: &mut DawState, s: &Found, buf: AudioBuf, to: SamplerTo) -> anyhow::Result<()> {
    let (track, slot, sub) = match to {
        SamplerTo::NewTrack => (d.add_track(TrackKind::Instrument), None, 0),
        SamplerTo::Into(t, slot, sub) => (t, Some(slot), sub),
        SamplerTo::NewSub(t, slot) => (t, Some(slot), d.add_sub_sampler(t, slot).ok_or_else(|| anyhow::anyhow!("no room for another sub-sampler"))?),
    };
    load_cut(d, s, buf, track, slot, sub)
}

/// Into sampler `slot` of a track (None: its selected or first one, else a new one),
/// sub-sampler `sub` (0: the main sample).
fn load_cut(d: &mut DawState, s: &Found, buf: AudioBuf, track: u64, slot: Option<u64>, sub: usize) -> anyhow::Result<()> {
    let (sr, len) = (buf.sample_rate, buf.len());
    let buf = Arc::new(buf);
    let sid = match slot {
        Some(slot) => d.load_sample_into_sub(track, slot, sub, buf, &s.name, None, s.root),
        None => d.load_sample_into(track, None, buf, &s.name, None, s.root),
    }
    .ok_or_else(|| anyhow::anyhow!("no sampler"))?;
    let target = if sub == 0 { VideoTarget::Slot(track, sid) } else { VideoTarget::Sub(track, sid, sub) };
    if s.video {
        d.set_edited_video(target, s.path.clone(), s.map(len, sr), sr);
    } else {
        d.set_target_video(target, None);
    }
    // show what it went into
    if let Some(t) = d.project.track_mut(track) {
        t.sel_inst = Some(sid);
        if let Some(x) = t.instruments.iter_mut().find(|x| x.id == sid).and_then(|x| x.sampler_mut()) {
            x.sel_sub = sub;
        }
    }
    d.selected_track = Some(track);
    d.show(Win::Instrument);
    let name = d.project.track(track).map(|t| t.name.clone()).unwrap_or_default();
    d.status = Some(if sub == 0 { format!("Loaded {} into the sampler of {name}", s.name) } else { format!("Loaded {} into sub-sampler {sub} of {name}", s.name) });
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
    let buf = s.cut()?;
    let kept = app.dirty && !app.buf.is_empty();
    let map = s.map(buf.len(), buf.sample_rate);
    app.editor_open_cut(buf, s.video.then(|| s.path.clone()), map, s.root);
    app.mode = crate::app::Mode::Editor;
    app.status = format!("{} (from {})", s.name, s.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default());
    if kept {
        app.status += ". Undo brings back the sample before it";
    }
    Ok(())
}

// ---------------------------------------------------------------------------------- window

pub fn window(app: &mut App, ui: &mut Ui) {
    poll(app, ui.ctx());
    if !app.finder.open {
        return;
    }
    let mut open = !crate::ui::back(ui.ctx());
    crate::ui::place(
        egui::Window::new("Find sounds")
            .id(egui::Id::NULL.with("karvus_finder"))
            .constrain_to(crate::ui::window_bounds(ui.ctx(), egui::Id::NULL.with("karvus_finder")))
            .open(&mut open)
            .default_size([1000.0, 640.0])
            .min_size([700.0, 360.0])
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(ui.ctx().content_rect().center())
            .collapsible(false)
            .resizable(true),
        ui.ctx(),
        false,
    )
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
        if let Some(r) = rx.poll() {
            ctx.request_repaint();
            let to = rx.path.display().to_string();
            f.export = None;
            match r {
                Ok(1) => app.daw.status = Some(format!("Downloaded a sound to {to}")),
                Ok(n) => app.daw.status = Some(format!("Downloaded {n} sounds to {to}")),
                Err(e) if e.root_cause().to_string() == "cancelled" => {}
                Err(e) => f.error = Some(format!("Download failed: {e:#}")),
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
    let phone = crate::ui::phone::on();
    // header: the source and the scan
    ui.horizontal(|ui| {
        if ui.button("Open…").hint("Pick a video or a recording to look through").clicked() {
            pick_file(app);
        }
        let busy = app.finder.job.is_some();
        // (on a phone the file's name gets what the scan's button leaves)
        let room = (ui.available_width() - ts(if busy { 70.0 } else { 100.0 })).max(40.0);
        let f = &app.finder;
        match (&f.path, &f.scan) {
            (Some(p), _) => {
                let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let dur = f.scan.as_ref().filter(|s| &s.path == p).map(|s| format!("  ·  {}", finder::clock(s.duration))).unwrap_or_default();
                let text = egui::Label::new(RichText::new(format!("{name}{dur}")).strong());
                if phone {
                    ui.scope(|ui| {
                        ui.set_max_width(room);
                        ui.add(text.truncate());
                    });
                } else {
                    ui.add(text).hint(p.display().to_string());
                }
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
                if !phone {
                    ui.add(scan_bar(j, 260.0));
                }
            } else if f.path.is_some() {
                let stale = f.scan.as_ref().is_some_and(|s| s.detect != app.prefs.finder_detect || s.hear != hear::of(&s.path));
                let label = if f.scan.is_none() { "Scan" } else { "Scan again" };
                let b = egui::Button::new(RichText::new(label).strong().color(if stale { pal::primary_text() } else { ui.visuals().text_color() }));
                let b = if stale { b.fill(pal::target()) } else { b };
                if ui.add(b).hint(if stale { "The settings changed: scan again to use them" } else { "Listen through the file again" }).clicked() {
                    start_scan(app);
                }
            }
        });
    });
    // what of it to listen to, for a film with surround sound or several languages
    if let Some(p) = app.finder.path.clone() {
        let new = ui.horizontal_wrapped(|ui| crate::ui::hear::pick(ui, &p, hear::of(&p))).inner;
        if let Some(h) = new {
            hear::choose(&p, h);
            start_scan(app);
        }
    }
    if let Some(j) = app.finder.job.as_ref().filter(|_| phone) {
        ui.add(scan_bar(j, ui.available_width()));
    }
    if let Some(e) = &app.finder.error {
        ui.label(RichText::new(e).color(pal::warn()));
    }
    if phone {
        // one of the two at a time, in all of the width
        ui.horizontal(|ui| {
            ui.selectable_value(&mut app.finder.settings, false, "Sounds");
            ui.selectable_value(&mut app.finder.settings, true, "What to look for");
        });
        ui.separator();
        if app.finder.settings {
            egui::ScrollArea::vertical().id_salt("finder_side").auto_shrink([false, false]).show(ui, |ui| side(app, ui));
        } else {
            results(app, ui);
        }
        return;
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

fn scan_bar(j: &ScanJob, w: f32) -> egui::ProgressBar {
    let phase = j.phase.lock().unwrap().clone();
    egui::ProgressBar::new(j.fraction()).desired_width(w).text(phase).animate(true)
}

/// Small label + widget row.
fn row(ui: &mut Ui, label: &str, tip: &str, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.add_sized([118.0, 18.0], egui::Label::new(RichText::new(label).small().color(pal::text_dim()))).hint(tip);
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
                if ui.small_button(l).hint(tip).clicked() {
                    app.prefs.finder_filter.roles.iter_mut().for_each(|r| r.strict = v);
                }
            }
        });
        let f = &mut app.prefs.finder_filter;
        for (i, r) in Role::ALL.iter().enumerate() {
            let o = f.role_mut(*r);
            ui.horizontal(|ui| {
                ui.checkbox(&mut o.on, "");
                ui.add_sized([70.0, 18.0], egui::Label::new(RichText::new(r.label()).color(if o.on { role_color(Some(*r)) } else { pal::text_dim() }))).hint(r.hint());
                ui.add_enabled(o.on, egui::Slider::new(&mut o.strict, 0.0..=1.0).show_value(false)).hint("Left: loose. Right: strict.");
                if let Some(n) = counts.get(i) {
                    ui.label(RichText::new(n.to_string()).small().color(pal::text_dim())).hint("Sounds that fit (before the number per category)");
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
        ui.checkbox(&mut f.share, "A sound may be in several categories").hint("Off: each sound only shows in the category it fits best");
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
        ui.checkbox(&mut d.held, "Look for held notes everywhere").hint("Also find steady notes that don't start with a clear hit (inside music, singing, hums). Slower");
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
    let phone = crate::ui::phone::on();
    let Some(scan) = app.finder.scan.clone() else {
        ui.add_space(30.0);
        ui.vertical_centered(|ui| {
            ui.label(RichText::new("Look through a long video or recording for sounds to sample").strong());
            ui.add_space(4.0);
            let about = if phone {
                "Drums, pitched notes, held notes, noises and impacts are sorted into categories. Listen, then send a sound to a sampler, an audio clip or the sample editor (its video comes along)."
            } else {
                "Drums, pitched notes, held notes, noises and impacts are sorted into categories.\nTune how strict each category is on the left; listen, then send a sound to a sampler,\nan audio clip or the sample editor (its video comes along), or drag it onto a track."
            };
            ui.label(RichText::new(about).color(pal::text_dim()));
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
    let chips = |ui: &mut Ui| {
        let n_all = scan.cands.len();
        if ui.selectable_label(f.view == View::Picks, format!("Best ({})", f.picks.len())).hint("The best sounds of every category").clicked() {
            f.view = View::Picks;
        }
        for r in Role::ALL {
            let n = f.picks.iter().filter(|p| p.role == r).count();
            if n == 0 {
                continue;
            }
            if ui.selectable_label(f.view == View::Role(r), RichText::new(format!("{} {n}", r.label())).color(role_color(Some(r)))).hint(r.hint()).clicked() {
                f.view = View::Role(r);
            }
        }
        if ui.selectable_label(f.view == View::Everything, format!("Everything ({n_all})")).hint("Every sound the scan found (only the length and clean filters apply)").clicked() {
            f.view = View::Everything;
        }
    };
    if phone {
        egui::ScrollArea::horizontal().id_salt("finder_chips").show(ui, |ui| ui.horizontal(chips));
    } else {
        ui.horizontal_wrapped(chips);
    }
    let rows = rows(f, &scan, &filter);
    let (samplers, selected) = (sampler_spots(&app.daw), selected_sampler(&app.daw));
    let mut to: Option<(Found, SamplerTo)> = None;
    let has_video = scan.has_video;
    let conv0 = app.convention;
    ui.horizontal(|ui| {
        ui.label(RichText::new(format!("{} sounds", rows.len())).small().color(pal::text_dim()));
        let sorts = [(Sort::Score, "score"), (Sort::Time, "time"), (Sort::Note, "note"), (Sort::Clean, "clean"), (Sort::Length, "length")];
        if phone {
            let now = sorts.iter().find(|s| s.0 == f.sort).map_or("", |s| s.1);
            egui::ComboBox::from_id_salt("finder_sort").selected_text(format!("By {now}")).width(84.0).show_ui(ui, |ui| {
                for (s, l) in sorts {
                    ui.selectable_value(&mut f.sort, s, l);
                }
            });
        } else {
            ui.label(RichText::new("Sort").small().color(pal::text_dim()));
            for (s, l) in sorts {
                if ui.selectable_label(f.sort == s, RichText::new(l).small()).clicked() {
                    f.sort = s;
                }
            }
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if let Some(j) = &f.export {
                if ui.button("Cancel").clicked() {
                    j.progress.cancel();
                }
                ui.add(egui::ProgressBar::new(j.progress.fraction()).desired_width(120.0).show_percentage());
                return;
            }
            let all = || -> Vec<Found> { rows.iter().map(|(i, _, role)| Found::of(&scan, &scan.cands[*i], *role, &filter, conv0)).collect() };
            ui.add_enabled_ui(!rows.is_empty(), |ui| {
                let m = ui.menu_button("Download all", |ui| {
                    if ui.button("To a folder…").hint("A WAV file for each sound listed").clicked() {
                        ui.close();
                        let l = all();
                        crate::ui::dialog::FileDialog::new().set_title("Folder for the sounds").folder_then(move |app, dir| start_download(app, l, To::Folder(dir), has_video && app.prefs.finder_video));
                    }
                    if ui.button("Compressed…").hint("All the sounds listed in one .zip or .tar.gz file (Settings > General has the format)").clicked() {
                        ui.close();
                        let stem = scan.path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
                        let l = all();
                        crate::archive::ask("Download the sounds", &format!("{} sounds", crate::collab::blobs::safe_stem(&stem, "Found")), move |app, p| start_download(app, l, To::Archive(p), has_video && app.prefs.finder_video));
                    }
                });
                m.response.hint("Save the sounds listed here as WAV files (pitched ones with their root note), in a folder or as one compressed file");
            });
            if scan.has_video {
                ui.checkbox(&mut app.prefs.finder_video, "With video").hint("Downloads also save the video of each sound: an .mp4 with picture and sound beside its WAV");
            }
        });
    });
    ui.separator();
    let conv = app.convention;
    let with_video = scan.has_video && app.prefs.finder_video;
    let mut action: Option<(Found, u8)> = None; // 0 play, 1 bin, 2 clip, 3 editor, 4 download
    // (buttons beside the sound take 336)
    let tall = phone && ui.available_width() < ts(600.0);
    let row_h = if tall { TALL_H } else { ROW_H };
    let gone = app.finder.export.is_some();
    // the buttons of a row, from the last to the first when they are laid out from the right
    let mut buttons = |ui: &mut Ui, s: &Found| {
        let size = egui::vec2(0.0, if phone { 30.0 } else { 0.0 });
        let small = |t: &str| if phone { egui::Button::new(t).min_size(size) } else { egui::Button::new(t).small() };
        let mut order = [3u8, 2, 1, 5, 4, 0];
        if tall {
            order.reverse();
        }
        for what in order {
            let r = match what {
                3 => ui.add(small("Editor")).hint("Open it in the sample editor"),
                2 => ui.add(small("Clip")).hint("Put it on an audio track at the playhead"),
                1 => ui.add(small("Bin")).hint("Keep it in the project bin, under its category: what plays it from there can be changed all at once"),
                5 => {
                    let b = if phone { egui::Button::new("Sampler").min_size(size) } else { egui::Button::new(RichText::new("Sampler").small()) };
                    let m = egui::containers::menu::MenuButton::from_button(b).ui(ui, |ui| {
                        if let Some(t) = sampler_menu(ui, &samplers, selected) {
                            to = Some((s.clone(), t));
                            ui.close();
                        }
                    });
                    m.0.hint("Load it into a sampler or sub-sampler, or a new track, tuned to its note");
                    continue;
                }
                4 => ui.add_enabled(!gone, small(if tall { "Save" } else { "Download" })).hint(if with_video { "Save it as a WAV file, and its video beside it as an .mp4" } else { "Save it as a WAV file" }),
                _ => ui.add(egui::Button::new("Play").min_size(size)),
            };
            if r.clicked() {
                action = Some((s.clone(), what));
            }
        }
    };
    egui::ScrollArea::vertical().id_salt("finder_rows").auto_shrink([false, false]).show_rows(ui, row_h, rows.len(), |ui, range| {
        for &(i, pick, role) in &rows[range] {
            let c = &scan.cands[i];
            let s = Found::of(&scan, c, role, &filter, conv);
            // the picture and what it is
            let mut sound = |ui: &mut Ui| {
                ui.horizontal(|ui| {
                    let (rect, _) = ui.allocate_exact_size(egui::vec2(THUMB.0 as f32, THUMB.1 as f32), egui::Sense::hover());
                    ui.painter().rect_filled(rect, cr(3.0), pal::bg_deep());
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
                        ui.add(egui::Label::new(RichText::new(info).small().color(pal::text_dim())).truncate());
                    });
                });
            };
            if tall {
                ui.scope(|ui| {
                    ui.set_height(row_h - 4.0);
                    ui.vertical(|ui| {
                        sound(ui);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 5.0;
                            buttons(ui, &s);
                        });
                    });
                });
                continue;
            }
            ui.horizontal(|ui| {
                ui.set_height(row_h - 4.0);
                // (the buttons need their room)
                let room = (ui.available_width() - ts(336.0)).max(120.0);
                if phone {
                    // (the window is over everything there is to drag it onto)
                    ui.scope(|ui| {
                        ui.set_max_width(room);
                        sound(ui);
                    });
                } else {
                    // the thumbnail and the description can be dragged onto the arrangement
                    let id = ui.scope_id().with(("finder_row", i));
                    let r = ui.dnd_drag_source(id, s.clone(), |ui| {
                        ui.set_max_width(room);
                        sound(ui);
                    });
                    r.response.hint("Drag onto an instrument track: load it into the sampler. Onto an audio track or empty space: an audio clip there.");
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| buttons(ui, &s));
            });
        }
    });
    if let Some((s, to)) = to {
        let r = s.cut().and_then(|b| to_spot(&mut app.daw, &s, b, to));
        app.finder.error = r.err().map(|e| format!("{e:#}"));
    }
    if let Some((s, what)) = action {
        let r = match what {
            0 => preview(app, &s),
            1 => to_bin(&mut app.daw, &s).map(|_| ()),
            2 => {
                let (track, beat) = app.daw.clip_drop_spot();
                to_clip(app, &s, track, beat)
            }
            4 => {
                let name = format!("{}.wav", file_name(&s.name));
                crate::ui::dialog::FileDialog::new().set_title("Download the sound").add_filter("WAV", &["wav"]).set_file_name(name).save_then(move |app, mut p| {
                    if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("wav")) {
                        p = crate::archive::free(p.parent().unwrap_or(std::path::Path::new(".")), &format!("{}.wav", p.file_name().unwrap_or_default().to_string_lossy()));
                    }
                    start_download(app, vec![s], To::File(p), with_video);
                });
                Ok(())
            }
            _ => to_editor(app, &s).inspect(|_| {
                // (on a phone it would be behind this window)
                app.finder.open &= !phone;
            }),
        };
        app.finder.error = r.err().map(|e| format!("{e:#}"));
    }
}

fn start_download(app: &mut App, list: Vec<Found>, to: To, with_video: bool) {
    app.finder.error = None;
    let at = to.path().to_path_buf();
    app.finder.export = Some(Job::start(&at, move |p| download(&list, &to, with_video, p)));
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

#[cfg(test)]
mod tests {
    use super::*;

    /// One sound, all in a folder (beside what is there), all in an archive; a source that is
    /// gone leaves no archive.
    #[test]
    fn sounds_are_downloaded() {
        let d = std::env::temp_dir().join(format!("karvus_download_{}", std::process::id()));
        std::fs::create_dir_all(d.join("all")).unwrap();
        let src = d.join("film.wav");
        crate::audio::save_wav(&src, &AudioBuf::from_channels(vec![(0..44_100).map(|i| (i as f32 * 0.05).sin() * 0.5).collect()], 44_100), WavFormat::Float32, &Default::default()).unwrap();
        let found = |name: &str, start: f64, root| Found { path: src.clone(), start, dur: 0.2, name: name.into(), root, video: false, fade_in_ms: 1.0, fade_out_ms: 1.0, normalize: false, label: "", hear: Default::default() };
        let list = [found("kick 0:01.5", 0.1, None), found("pluck F#4 0:02", 0.5, Some((64, 10.0)))];
        let p = Progress::default();
        assert_eq!(download(&list[1..], &To::File(d.join("one.wav")), true, &p).unwrap(), 1);
        let (b, m) = crate::audio::load_file(&d.join("one.wav")).unwrap();
        assert!((b.duration_secs() - 0.2).abs() < 0.01 && m.root_note == Some(64) && p.fraction() == 1.0);
        let names = |d: &std::path::Path| {
            let mut v: Vec<_> = std::fs::read_dir(d).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
            v.sort();
            v
        };
        let both = ["001 kick 0-01.5.wav", "002 pluck Fs4 0-02.wav"];
        download(&list, &To::Folder(d.join("all")), true, &Progress::default()).unwrap();
        assert_eq!(names(&d.join("all")), both);
        download(&list, &To::Folder(d.join("all")), true, &Progress::default()).unwrap();
        assert_eq!(names(&d.join("all")).len(), 4, "nothing is written over");
        for a in ["Film sounds.zip", "Film sounds.tar.gz"] {
            download(&list, &To::Archive(d.join(a)), true, &Progress::default()).unwrap();
            let got = crate::archive::unpack(&d.join(a), &d, &Progress::default()).unwrap();
            assert!(got.ends_with("Film sounds"), "{got:?}");
            assert_eq!(names(&got), both);
            assert_eq!(crate::audio::load_file(&got.join(both[1])).unwrap().1.root_note, Some(64));
            std::fs::remove_dir_all(got).unwrap();
        }
        let gone = [found("a", 0.0, None), Found { path: d.join("none.wav"), ..found("b", 0.0, None) }];
        assert!(download(&gone, &To::Archive(d.join("bad.zip")), true, &Progress::default()).is_err());
        assert!(!names(&d).iter().any(|n| n.starts_with("bad") || n.ends_with(".part")));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The video of a sound comes along when it is asked for: its part of the picture, with the
    /// sound, under the same name; one that has the name already stays.
    #[test]
    fn videos_are_downloaded_too() {
        let d = std::env::temp_dir().join(format!("karvus_download_video_{}", std::process::id()));
        std::fs::create_dir_all(d.join("all")).unwrap();
        let src = d.join("film.mp4");
        // red for a second, then blue
        let ok = std::process::Command::new(crate::video::tool("ffmpeg"))
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=red:s=160x90:d=1:r=30", "-f", "lavfi", "-i", "color=c=blue:s=160x90:d=1:r=30", "-f", "lavfi", "-i", "sine=frequency=440:duration=2", "-filter_complex", "[0][1]concat=n=2:v=1[v]", "-map", "[v]", "-map", "2", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-c:a", "aac"])
            .arg(&src)
            .status()
            .unwrap()
            .success();
        assert!(ok);
        let found = |name: &str, start: f64| Found { path: src.clone(), start, dur: 0.4, name: name.into(), root: None, video: true, fade_in_ms: 1.0, fade_out_ms: 1.0, normalize: false, label: "", hear: Default::default() };
        let list = [found("a", 0.3), found("b", 1.3)];
        let names = |d: &std::path::Path| {
            let mut v: Vec<_> = std::fs::read_dir(d).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
            v.sort();
            v
        };
        let blue = |p: &std::path::Path| {
            let i = crate::video::media::probe(p).unwrap();
            let sound = crate::video::media::extract_audio_range(p, 0.0, 9.0, Default::default()).unwrap();
            assert!(i.has_video && (sound.duration_secs() - 0.4).abs() < 0.06, "{} s", sound.duration_secs());
            assert!(sound.channels[0].iter().any(|x| x.abs() > 0.05), "silent");
            let px = crate::video::media::grab_frame(p, 0.2, 16, 9).unwrap().px;
            px[16 * 4 * 4 + 32 + 2] > px[16 * 4 * 4 + 32]
        };
        download(&list, &To::Folder(d.join("all")), true, &Progress::default()).unwrap();
        assert_eq!(names(&d.join("all")), ["001 a.mp4", "001 a.wav", "002 b.mp4", "002 b.wav"]);
        assert!(!blue(&d.join("all/001 a.mp4")) && blue(&d.join("all/002 b.mp4")));
        // only when it is asked for
        download(&list[..1], &To::File(d.join("one.wav")), false, &Progress::default()).unwrap();
        assert!(!d.join("one.mp4").exists());
        std::fs::write(d.join("one.mp4"), "mine").unwrap();
        download(&list[..1], &To::File(d.join("one.wav")), true, &Progress::default()).unwrap();
        assert_eq!(std::fs::read(d.join("one.mp4")).unwrap(), b"mine");
        assert!(!blue(&d.join("one (2).mp4")));
        download(&list, &To::Archive(d.join("Film sounds.zip")), true, &Progress::default()).unwrap();
        let got = crate::archive::unpack(&d.join("Film sounds.zip"), &d, &Progress::default()).unwrap();
        assert_eq!(names(&got).len(), 4);
        assert!(blue(&got.join("002 b.mp4")));
        let _ = std::fs::remove_dir_all(&d);
    }

    /// The Sampler menu's choices: the selected sampler or its open sub-sampler first, a new
    /// sub-sampler, a new track; each loads there, tuned, and is then the selected one.
    #[test]
    fn sounds_go_to_the_chosen_sampler() {
        let found = |name: &str| Found { path: "x.wav".into(), start: 0.0, dur: 0.1, name: name.into(), root: Some((64, 10.0)), video: false, fade_in_ms: 0.0, fade_out_ms: 0.0, normalize: false, label: "", hear: Default::default() };
        let buf = || AudioBuf::from_channels(vec![vec![0.1; 4410]], 44100);
        let mut d = DawState::new();
        let t = d.project.tracks.iter().find(|t| t.kind == TrackKind::Instrument).unwrap().id;
        d.selected_track = Some(t);
        let (_, slot, _) = selected_sampler(&d).unwrap();
        // what the menu shows, and what a click on `label` gives
        let pick = |d: &DawState, label: &str| {
            let ctx = egui::Context::default();
            let (spots, sel) = (sampler_spots(d), selected_sampler(d));
            let mut got = None;
            let mut at = egui::Pos2::ZERO;
            for k in 0..5 {
                let press = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
                let events = match k {
                    2 => vec![egui::Event::PointerMoved(at)],
                    3 => vec![press(true)],
                    4 => vec![press(false)],
                    _ => vec![],
                };
                let out = ctx.run_ui(egui::RawInput { events, ..Default::default() }, |ui| got = got.or(sampler_menu(ui, &spots, sel)));
                let texts: Vec<_> = out.shapes.iter().filter_map(|c| if let egui::Shape::Text(t) = &c.shape { Some((t.galley.text().to_string(), t.visual_bounding_rect().center())) } else { None }).collect();
                at = texts.iter().find(|x| x.0.starts_with(label)).unwrap_or_else(|| panic!("no {label} in {texts:?}")).1;
            }
            got.unwrap()
        };
        let to = pick(&d, "Selected: ");
        assert_eq!(to, SamplerTo::Into(t, slot, 0));
        to_spot(&mut d, &found("kick"), buf(), to).unwrap();
        let to = pick(&d, "New sub-sampler in it");
        assert_eq!(to, SamplerTo::NewSub(t, slot));
        to_spot(&mut d, &found("snare"), buf(), to).unwrap();
        // the new one is open now: it is what "selected" means
        assert_eq!(selected_sampler(&d), Some((t, slot, 1)));
        let to = pick(&d, "Selected: Sub-sampler 1 (snare)");
        assert_eq!(to, SamplerTo::Into(t, slot, 1));
        d.set_target_video(VideoTarget::Sub(t, slot, 1), Some("old.mp4".into()));
        to_spot(&mut d, &found("clap"), buf(), to).unwrap();
        let s = d.project.track(t).unwrap().instruments[0].sampler().unwrap();
        assert_eq!((s.sample_name.as_str(), s.subs.len(), s.subs[0].s.sample_name.as_str()), ("kick", 1, "clap"));
        assert!((s.subs[0].s.settings.root - 64.1).abs() < 1e-6 && s.subs[0].video.is_none());
        let n = d.project.tracks.len();
        let to = pick(&d, "New sampler track");
        to_spot(&mut d, &found("hat"), buf(), to).unwrap();
        assert_eq!(d.project.tracks.len(), n + 1);
        assert_eq!(selected_sampler(&d).unwrap().0, d.project.tracks.last().unwrap().id);
        assert!(sampler_spots(&d).iter().any(|s| s.label.contains("(hat)")));
    }
}
