//! The "Convert to MIDI" window: pick an engine (the built-in melody tracker, or MuScriptor
//! with a model downloaded right here), convert, and get the notes as new tracks or a clip.

use crate::ui::HintExt as _;
use crate::app::App;
use crate::audio::AudioBuf;
use crate::daw::project::{ClipData, TrackKind};
use crate::daw::transcribe::{self, Device, Engine, Job, Options};
use crate::models::{Downloads, ModelSize, Phase};
use crate::ui::theme::*;
use egui::{RichText, Ui};
use std::sync::{Arc, Mutex};

/// What is being converted.
pub struct Source {
    pub name: String,
    pub buf: Arc<AudioBuf>,
    pub start: usize,
    pub end: usize,
    /// Where the notes go in the song.
    pub beat: f64,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Target {
    /// One instrument track per instrument found.
    NewTracks,
    /// Every note as one clip on this track.
    Track(u64),
}

pub struct TranscribeUi {
    pub source: Option<Source>,
    pub opts: Options,
    pub muscriptor: bool,
    pub size: ModelSize,
    pub target: Target,
    pub job: Option<Job>,
    pub downloads: Downloads,
    /// The helper's instrument list, read once in the background.
    instruments: Arc<Mutex<Option<Vec<(i32, String)>>>>,
    listing: bool,
    pub error: Option<String>,
}

impl Default for TranscribeUi {
    fn default() -> Self {
        Self { source: None, opts: Options::default(), muscriptor: false, size: ModelSize::Medium, target: Target::NewTracks, job: None, downloads: Downloads::default(), instruments: Default::default(), listing: false, error: None }
    }
}

/// Open the window for an audio clip (the part of its audio the clip plays).
pub fn open_clip(app: &mut App, clip: u64) {
    let d = &mut app.daw;
    let tempo = d.project.tempo();
    let Some((_, c)) = d.project.clip(clip) else { return };
    let ClipData::Audio(a) = &c.data else { return };
    let end = a.offset + (tempo.dur(c.start, c.end()) * a.buf.sample_rate as f64) as usize;
    d.transcribe.source = Some(Source { name: c.name.clone(), buf: a.buf.clone(), start: a.offset, end: end.min(a.buf.len()), beat: c.start });
    d.transcribe.target = Target::NewTracks;
    d.transcribe.error = None;
    d.transcribe.opts.device = if crate::settings::get().transcribe_gpu { Device::Auto } else { Device::Cpu };
}

/// Open the window for a whole sample (it lands at the playhead).
pub fn open_buffer(app: &mut App, name: &str, buf: Arc<AudioBuf>) {
    let d = &mut app.daw;
    let beat = crate::ui::daw::snap_beat(d.position_beats(), 1.0);
    let end = buf.len();
    d.transcribe.source = Some(Source { name: name.to_string(), buf, start: 0, end, beat });
    d.transcribe.target = Target::NewTracks;
    d.transcribe.error = None;
    d.transcribe.opts.device = if crate::settings::get().transcribe_gpu { Device::Auto } else { Device::Cpu };
}

pub fn window(app: &mut App, ui: &mut Ui) {
    if app.daw.transcribe.source.is_none() {
        return;
    }
    let mut open = true;
    egui::Window::new("Convert to MIDI").id(egui::Id::NULL.with("karvus_transcribe")).open(&mut open).pivot(egui::Align2::CENTER_CENTER).default_pos(ui.ctx().content_rect().center()).collapsible(false).resizable(false).default_width(430.0).show(ui.ctx(), |ui| body(app, ui));
    let t = &mut app.daw.transcribe;
    if !open {
        if let Some(j) = t.job.take() {
            j.cancel();
        }
        t.source = None;
    }
    if t.job.is_some() || t.downloads.any_busy() {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    }
}

fn body(app: &mut App, ui: &mut Ui) {
    let tracks: Vec<(u64, String)> = app.daw.project.tracks.iter().filter(|t| t.kind == TrackKind::Instrument).map(|t| (t.id, t.name.clone())).collect();
    let bar = app.daw.project.tempo().bar_at(app.daw.transcribe.source.as_ref().map(|s| s.beat).unwrap_or(0.0)).0 + 1;
    let t = &mut app.daw.transcribe;
    let Some(src) = &t.source else { return };
    let secs = (src.end - src.start) as f64 / src.buf.sample_rate.max(1) as f64;
    let (buf, range) = (src.buf.clone(), (src.start, src.end));
    ui.label(RichText::new(format!("{}  ·  {secs:.1} s  ·  to bar {bar}", src.name)).strong());
    ui.add_space(4.0);
    let busy = t.job.is_some();
    ui.add_enabled_ui(!busy, |ui| {
        ui.radio_value(&mut t.muscriptor, false, "Melody: one voice (built in)").hint("Follows the pitch of a single voice or instrument: vocals, a lead, a bass line. Fast, and always there.");
        ui.radio_value(&mut t.muscriptor, true, "MuScriptor: many instruments and drums").hint("A neural network that writes out a whole mix, instrument by instrument, drums included. Needs a model download, and takes a while.");
        ui.add_space(4.0);
        if t.muscriptor {
            muscriptor_options(t, ui);
        } else {
            ui.horizontal(|ui| {
                ui.label(RichText::new("Shortest note").small().color(pal::text_dim()));
                ui.add(egui::DragValue::new(&mut t.opts.min_ms).range(20.0..=500.0).suffix(" ms"));
                ui.label(RichText::new("Silence below").small().color(pal::text_dim()));
                ui.add(egui::DragValue::new(&mut t.opts.gate_db).range(-80.0..=-10.0).suffix(" dB"));
            });
        }
        ui.add_space(4.0);
        ui.horizontal(|ui| {
            ui.label(RichText::new("Put the notes").small().color(pal::text_dim()));
            let label = match t.target {
                Target::NewTracks => "on new tracks (one per instrument)".to_string(),
                Target::Track(id) => format!("on {}", tracks.iter().find(|x| x.0 == id).map(|x| x.1.as_str()).unwrap_or("?")),
            };
            egui::ComboBox::from_id_salt("tr_target").width(230.0).selected_text(label).show_ui(ui, |ui| {
                ui.selectable_value(&mut t.target, Target::NewTracks, "on new tracks (one per instrument)");
                for (id, n) in &tracks {
                    ui.selectable_value(&mut t.target, Target::Track(*id), format!("on {n} (one clip)"));
                }
            });
        });
    });
    ui.add_space(6.0);
    if let Some(e) = &t.error {
        ui.label(RichText::new(e).color(pal::warn()));
    }
    // the job
    let mut finished = None;
    if let Some(j) = &t.job {
        let phase = j.phase.lock().unwrap().clone();
        ui.add(egui::ProgressBar::new(j.fraction()).text(phase).animate(true));
        if ui.button("Cancel").clicked() {
            j.cancel();
        }
        if let Ok(r) = j.rx.try_recv() {
            finished = Some(r);
        }
    } else {
        let ready = !t.muscriptor || (t.size.installed() && crate::models::helper().is_some());
        if ui.add_enabled(ready, egui::Button::new(RichText::new("Convert").strong())).on_disabled_hover_text("Download the model first").clicked() {
            t.opts.engine = if t.muscriptor { Engine::MuScriptor(t.size) } else { Engine::Melody };
            t.error = None;
            t.job = Some(transcribe::start(buf.clone(), range.0, range.1, t.opts.clone()));
        }
    }
    if let Some(r) = finished {
        t.job = None;
        match r {
            Ok(tr) => place(app, tr),
            Err(e) => app.daw.transcribe.error = Some(format!("{e:#}")),
        }
    }
}

fn muscriptor_options(t: &mut TranscribeUi, ui: &mut Ui) {
    let Some(_) = crate::models::helper() else {
        ui.label(RichText::new("This Karvus was built without MuScriptor: install CMake and a C++23 compiler and build it again (see BUILDING.md), or choose a karvus-muscriptor program in Settings.").small().color(pal::warn()));
        return;
    };
    ui.label(RichText::new("Model").small().color(pal::text_dim()));
    model_rows(ui, &mut t.downloads, Some(&mut t.size));
    ui.label(RichText::new(crate::models::LICENSE_NOTE).small().color(pal::text_dim()));
    ui.horizontal(|ui| {
        ui.label(RichText::new("Run on").small().color(pal::text_dim()));
        ui.radio_value(&mut t.opts.device, Device::Auto, "GPU if there is one").hint("Vulkan; falls back to the CPU");
        ui.radio_value(&mut t.opts.device, Device::Cpu, "CPU");
    });
    instrument_picker(t, ui);
}

/// One row per model: pick it (with `pick`), download / resume / cancel with progress, or
/// delete. Shared by this window and Settings.
pub fn model_rows(ui: &mut Ui, downloads: &mut crate::models::Downloads, mut pick: Option<&mut ModelSize>) {
    for size in ModelSize::ALL {
        let dl = downloads.get(size);
        let mb = size.entry().bytes as f64 / 1e6;
        ui.horizontal(|ui| {
            match pick.as_deref_mut() {
                Some(cur) => {
                    if ui.add_enabled(size.installed(), egui::RadioButton::new(*cur == size, size.label())).hint(size.help()).clicked() {
                        *cur = size;
                    }
                }
                None => {
                    ui.label(size.label());
                }
            }
            ui.label(RichText::new(format!("{mb:.0} MB · {}", size.help())).small().color(pal::text_dim()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| match dl.phase() {
                Phase::Downloading | Phase::Verifying => {
                    if ui.small_button("Cancel").clicked() {
                        dl.cancel();
                    }
                    let text = if dl.phase() == Phase::Verifying { "checking".to_string() } else { format!("{:.0} / {mb:.0} MB", dl.done() as f64 / 1e6) };
                    ui.add(egui::ProgressBar::new(dl.progress()).desired_width(120.0).text(text));
                }
                _ if size.installed() => {
                    if ui.small_button("Delete").hint("Remove the downloaded model").clicked() {
                        let _ = size.remove();
                    }
                    ui.label(RichText::new("installed").small().color(pal::wave()));
                }
                p => {
                    let resume = dl.done() > 0;
                    if ui.small_button(if resume { "Resume download" } else { "Download" }).hint(format!("From huggingface.co ({mb:.0} MB), checked against its SHA-256")).clicked() {
                        downloads.start(size);
                        if let Some(cur) = pick.as_deref_mut() {
                            if !cur.installed() {
                                *cur = size;
                            }
                        }
                    }
                    if p == Phase::Failed {
                        ui.label(RichText::new(dl.error()).small().color(pal::warn()));
                    }
                }
            });
        });
    }
}

fn instrument_picker(t: &mut TranscribeUi, ui: &mut Ui) {
    // the instrument list comes from the helper (once)
    if !t.listing {
        t.listing = true;
        let slot = t.instruments.clone();
        std::thread::spawn(move || {
            let list = crate::models::helper().and_then(|h| h.command().arg("--devices").stdin(std::process::Stdio::null()).output().ok()).and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok()).and_then(|v| {
                v.get("instruments")?.as_array().map(|a| a.iter().filter_map(|x| Some((x.get(0)?.as_i64()? as i32, x.get(1)?.as_str()?.to_string()))).collect::<Vec<_>>())
            });
            *slot.lock().unwrap() = Some(list.unwrap_or_default());
        });
    }
    let list = t.instruments.lock().unwrap().clone();
    let picked = if t.opts.instruments.is_empty() { "Any instrument".to_string() } else { format!("{} instruments", t.opts.instruments.len()) };
    egui::CollapsingHeader::new(RichText::new(format!("Look for: {picked}")).small()).id_salt("tr_instruments").default_open(super::stems::open_lists()).show(ui, |ui| {
        let Some(list) = list else {
            ui.spinner();
            return;
        };
        if list.is_empty() {
            ui.label(RichText::new("The instrument list could not be read from the MuScriptor helper.").small().color(pal::warn()));
            if ui.small_button("Try again").clicked() {
                *t.instruments.lock().unwrap() = None;
                t.listing = false;
            }
            return;
        }
        if ui.small_button("Any instrument").clicked() {
            t.opts.instruments.clear();
        }
        egui::ScrollArea::vertical().max_height(140.0).show(ui, |ui| {
            egui::Grid::new("tr_inst_grid").num_columns(3).show(ui, |ui| {
                for (k, (id, name)) in list.iter().enumerate() {
                    let mut on = t.opts.instruments.contains(id);
                    let mut label = name.replace('_', " ");
                    if let Some(c) = label.get(..1) {
                        label = c.to_uppercase() + &label[1..];
                    }
                    if ui.checkbox(&mut on, RichText::new(label).small()).changed() {
                        if on {
                            t.opts.instruments.push(*id);
                        } else {
                            t.opts.instruments.retain(|x| x != id);
                        }
                    }
                    if k % 3 == 2 {
                        ui.end_row();
                    }
                }
            });
        });
        ui.label(RichText::new("Only the ticked instruments are written out: the model listens for them and nothing else.").small().color(pal::text_dim()));
    });
}

/// Put a finished transcription into the project.
fn place(app: &mut App, tr: transcribe::Transcript) {
    let d = &mut app.daw;
    let t = &mut d.transcribe;
    let Some(src) = t.source.take() else { return };
    let target = t.target;
    // through the tempo map, from where the audio starts
    let tempo = d.project.tempo();
    let s0 = tempo.secs(src.beat);
    let parts = transcribe::to_parts(&tr, &|s| tempo.beat(s0 + s) - src.beat);
    let total: usize = parts.iter().map(|p| p.1.len()).sum();
    if total == 0 {
        d.transcribe.error = Some("No notes found".into());
        d.transcribe.source = Some(src);
        return;
    }
    let f = crate::daw::midi_import::MidiFile {
        parts: parts.into_iter().map(|(name, notes)| crate::daw::midi_import::Part { name: format!("{} – {name}", src.name), notes, ..Default::default() }).collect(),
        ..Default::default()
    };
    match target {
        Target::NewTracks => {
            let ids = crate::daw::midi_import::import_tracks(d, &f, &src.name, src.beat);
            d.status = Some(format!("{total} notes on {} new tracks (ran on {})", ids.len(), tr.device));
        }
        Target::Track(id) => {
            crate::daw::midi_import::import_clip(d, &f, &format!("{} (MIDI)", src.name), id, src.beat);
            d.status = Some(format!("{total} notes (ran on {})", tr.device));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use egui::{Event, Pos2, RawInput};

    /// Text drawn in the frame, with where it is.
    fn texts(out: &egui::FullOutput) -> Vec<(String, egui::Rect)> {
        fn walk(s: &egui::Shape, v: &mut Vec<(String, egui::Rect)>) {
            match s {
                egui::Shape::Text(t) => v.push((t.galley.text().to_string(), egui::Rect::from_min_size(t.pos, t.galley.size()))),
                egui::Shape::Vec(l) => l.iter().for_each(|s| walk(s, v)),
                _ => {}
            }
        }
        let mut v = Vec::new();
        out.shapes.iter().for_each(|s| walk(&s.shape, &mut v));
        v
    }
    fn click(p: Pos2) -> [Vec<Event>; 2] {
        let b = |pressed| Event::PointerButton { pos: p, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        [vec![Event::PointerMoved(p), b(true)], vec![b(false)]]
    }
    fn input(t: f64, events: Vec<Event>) -> RawInput {
        RawInput { screen_rect: Some(egui::Rect::from_min_size(Pos2::ZERO, egui::vec2(460.0, 900.0))), time: Some(t), events, ..Default::default() }
    }

    #[test]
    fn instruments_are_listed_or_the_reason_is() {
        let ctx = egui::Context::default();
        let mut tr = TranscribeUi { listing: true, ..Default::default() };
        let mut t = 0.0;
        let mut step = |tr: &mut TranscribeUi, events: Vec<Event>| {
            t += 0.1;
            texts(&ctx.run_ui(input(t, events), |ui| instrument_picker(tr, ui)))
        };
        // the helper couldn't be asked: said so, and asked again
        *tr.instruments.lock().unwrap() = Some(vec![]);
        step(&mut tr, vec![]);
        let v = step(&mut tr, vec![]);
        let again = v.iter().find(|x| x.0 == "Try again").unwrap_or_else(|| panic!("{v:?}")).1.center();
        let [down, up] = click(again);
        step(&mut tr, down);
        // (the test's own program isn't the helper: put the answer in by hand)
        step(&mut tr, up);
        assert!(!tr.listing);
        tr.listing = true;
        *tr.instruments.lock().unwrap() = Some(vec![(0, "acoustic_piano".into()), (5, "electric_bass".into())]);
        step(&mut tr, vec![]);
        let v = step(&mut tr, vec![]);
        let bass = v.iter().find(|x| x.0 == "Electric bass").unwrap_or_else(|| panic!("{v:?}")).1.center();
        for e in click(bass) {
            step(&mut tr, e);
        }
        assert_eq!(tr.opts.instruments, [5]);
    }
}
