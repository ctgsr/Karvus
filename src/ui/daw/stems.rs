//! The "Separate stems" window: pick a model (one of Ultimate Vocal Remover's on this
//! computer, or one downloaded right here), separate, and get each stem on a track.

use crate::app::App;
use crate::audio::AudioBuf;
use crate::daw::stems::StemSource;
use crate::models::{Downloads, Phase};
use crate::separate::{self, Job, StemModel};
use crate::ui::HintExt as _;
use crate::ui::theme::*;
use egui::{RichText, Ui};
use std::sync::Arc;

pub struct StemsUi {
    pub source: Option<StemSource>,
    /// The model picked, by its MD5.
    pub model: Option<String>,
    /// Stems not to keep, by name.
    pub skip: std::collections::HashSet<String>,
    pub mute: bool,
    pub job: Option<Job>,
    pub error: Option<String>,
}

impl Default for StemsUi {
    fn default() -> Self {
        Self { source: None, model: None, skip: Default::default(), mute: true, job: None, error: None }
    }
}

fn open(app: &mut App, src: Option<StemSource>) {
    let s = &mut app.daw.stems;
    // (one at a time: the running one keeps its window)
    if s.job.is_none() && src.is_some() {
        s.source = src;
        s.error = None;
    }
}

/// Open the window for an audio clip (the part it plays).
pub fn open_clip(app: &mut App, clip: u64) {
    app.daw.finish_clips();
    let src = StemSource::of_clip(&app.daw, clip);
    open(app, src);
}

/// Open the window for a whole sample (the stems land at the playhead).
pub fn open_buffer(app: &mut App, name: &str, buf: Arc<AudioBuf>) {
    let beat = crate::ui::daw::snap_beat(app.daw.position_beats(), 1.0);
    let end = buf.len();
    open(app, (end > 0).then(|| StemSource { name: name.to_string(), buf, start: 0, end, clip: None, beat }));
}

pub fn window(app: &mut App, ui: &mut Ui) {
    if app.daw.stems.source.is_none() {
        return;
    }
    let mut open = !crate::ui::back(ui.ctx());
    crate::ui::place(egui::Window::new("Separate stems").id(egui::Id::NULL.with("karvus_stems")).open(&mut open).pivot(egui::Align2::CENTER_CENTER).default_pos(ui.ctx().content_rect().center()).collapsible(false).resizable(false).default_width(460.0), ui.ctx(), true).show(ui.ctx(), |ui| body(app, ui));
    let s = &mut app.daw.stems;
    if !open {
        // (dropping the job cancels it)
        s.job = None;
        s.source = None;
    }
    if s.job.is_some() || app.daw.transcribe.downloads.any_busy() {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    }
}

fn body(app: &mut App, ui: &mut Ui) {
    let App { daw: d, .. } = app;
    let Some(src) = d.stems.source.clone() else { return };
    ui.label(RichText::new(format!("{}  ·  {:.1} s", src.name, src.secs())).strong());
    ui.add_space(4.0);
    if crate::models::helper().is_none() {
        ui.label(RichText::new("This Karvus was built without the separation engine: install CMake and a C++23 compiler and build it again (see BUILDING.md).").small().color(pal::warn()));
        return;
    }
    let busy = d.stems.job.is_some();
    let found = separate::found();
    // the one picked, else the first that runs
    let s = &mut d.stems;
    if !found.iter().any(|f| Some(&f.md5) == s.model.as_ref() && f.config.is_ok()) {
        s.model = separate::pick(&found, None).ok().map(|f| f.md5.clone());
    }
    ui.add_enabled_ui(!busy, |ui| {
        ui.label(RichText::new("Model").small().color(pal::text_dim()));
        model_rows(ui, &mut d.transcribe.downloads, Some(&mut s.model));
        let model = found.iter().find(|f| Some(&f.md5) == s.model.as_ref());
        if let Some(m) = model {
            ui.add_space(4.0);
            ui.label(RichText::new("Keep").small().color(pal::text_dim()));
            ui.horizontal_wrapped(|ui| {
                for n in m.stems() {
                    let mut on = !s.skip.contains(&n);
                    if ui.checkbox(&mut on, &n).changed() {
                        if on { s.skip.remove(&n) } else { s.skip.insert(n) };
                    }
                }
            });
        }
        if src.clip.is_some() {
            ui.checkbox(&mut s.mute, "Mute the clip").hint("The stems together sound like the clip, so both at once would be twice as loud");
        }
        ui.checkbox(&mut d.stems_gpu, "Use the GPU").hint("Vulkan, when there is one. Without a GPU this takes many times as long as the audio.");
    });
    ui.add_space(6.0);
    let s = &mut d.stems;
    if let Some(e) = &s.error {
        ui.label(RichText::new(e).color(pal::warn()));
    }
    let mut done = None;
    if let Some(j) = &s.job {
        let phase = j.phase.lock().unwrap().clone();
        ui.add(egui::ProgressBar::new(j.fraction()).text(phase).animate(true));
        if ui.button("Cancel").clicked() {
            j.cancel();
        }
        done = j.rx.try_recv().ok();
    } else {
        let model = found.iter().find(|f| Some(&f.md5) == s.model.as_ref()).cloned();
        let any = model.as_ref().is_some_and(|m| m.stems().iter().any(|n| !s.skip.contains(n)));
        if ui.add_enabled(any, egui::Button::new(RichText::new("Separate").strong())).on_disabled_hover_text("Pick a model (download one first) and a stem to keep").clicked() {
            if let Some(m) = model {
                s.error = None;
                s.job = Some(Job::start(src.audio(), m, d.stems_gpu));
            }
        }
    }
    let Some(r) = done else { return };
    s.job = None;
    match r {
        Ok(r) => {
            let (skip, mute) = (s.skip.clone(), s.mute);
            let p = d.place_stems(&src, r.stems.into_iter().filter(|x| !skip.contains(&x.0)).collect(), mute);
            let silent = if p.silent.is_empty() { String::new() } else { format!("; nothing in {}", p.silent.join(", ")) };
            if p.tracks.is_empty() {
                d.stems.error = Some(format!("No sound in what you kept{silent}"));
            } else {
                d.status = Some(format!("{} stems on new tracks (ran on {}){silent}", p.tracks.len(), r.device));
                d.stems.source = None;
            }
        }
        Err(e) => {
            let e = format!("{e:#}");
            s.error = (e != "cancelled").then_some(e);
        }
    }
}

/// The models: found ones to pick (with `pick`), and Karvus's own to download. Shared by this
/// window and Settings.
pub fn model_rows(ui: &mut Ui, downloads: &mut Downloads, mut pick: Option<&mut Option<String>>) {
    let found = separate::found();
    let dim = |s: String| RichText::new(s).small().color(pal::text_dim());
    for m in StemModel::ALL {
        let have = m.found();
        let dl = downloads.get(m);
        let mb = m.entry().bytes as f64 / 1e6;
        ui.horizontal(|ui| {
            match (&mut pick, &have) {
                (Some(p), Some(f)) => {
                    if ui.radio(p.as_ref() == Some(&f.md5), m.label()).clicked() {
                        **p = Some(f.md5.clone());
                    }
                }
                (Some(_), None) => {
                    ui.add_enabled(false, egui::RadioButton::new(false, m.label()));
                }
                (None, _) => {
                    ui.label(m.label());
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| match dl.phase() {
                Phase::Downloading | Phase::Verifying => {
                    if ui.small_button("Cancel").clicked() {
                        dl.cancel();
                    }
                    let text = if dl.phase() == Phase::Verifying { "checking".to_string() } else { format!("{:.0} / {mb:.0} MB", dl.done() as f64 / 1e6) };
                    ui.add(egui::ProgressBar::new(dl.progress()).desired_width(120.0).text(text));
                }
                _ if have.is_some() => {
                    // (one in UVR's folder is UVR's)
                    if let Some(f) = have.as_ref().filter(|f| pick.is_none() && separate::is_own(&f.path)) {
                        if ui.small_button("Delete").hint("Remove the downloaded model").clicked() {
                            let _ = std::fs::remove_file(&f.path);
                            separate::refresh();
                        }
                    }
                    ui.label(RichText::new("installed").small().color(pal::wave()));
                }
                _ if separate::looking() => {
                    ui.spinner();
                }
                p => {
                    if ui.small_button(if dl.done() > 0 { "Resume download" } else { "Download" }).hint(format!("From huggingface.co ({mb:.0} MB), checked against its SHA-256, into {}", m.path().display())).clicked() {
                        downloads.start(m);
                    }
                    ui.label(dim(format!("{mb:.0} MB")));
                    if p == Phase::Failed {
                        ui.label(RichText::new(dl.error()).small().color(pal::warn()));
                    }
                }
            });
        });
        ui.label(dim(m.help().to_string()));
    }
    let others: Vec<_> = found.iter().filter(|f| StemModel::ALL.iter().all(|m| m.found().is_none_or(|x| x.md5 != f.md5))).collect();
    if !others.is_empty() {
        let runs = others.iter().filter(|f| f.config.is_ok()).count();
        egui::CollapsingHeader::new(RichText::new(format!("Your other models ({runs} of {} run here)", others.len())).small()).id_salt("uvr_models").default_open(pick.is_some() && runs > 0).show(ui, |ui| {
            egui::ScrollArea::vertical().id_salt("uvr_mine").max_height(160.0).show(ui, |ui| {
                for f in others {
                    match (&f.config, &mut pick) {
                        (Ok(_), Some(p)) => {
                            if ui.radio(p.as_ref() == Some(&f.md5), &f.name).hint(f.path.display().to_string()).clicked() {
                                **p = Some(f.md5.clone());
                            }
                        }
                        (Ok(_), None) => {
                            ui.label(&f.name).hint(f.path.display().to_string());
                        }
                        (Err(e), _) => {
                            ui.label(dim(format!("{}: {e}", f.name)));
                        }
                    }
                }
            });
        });
    }
    uvr_list(ui, downloads);
}

/// `KARVUS_OPEN_LISTS` unfolds the long lists (screenshots, tests).
pub fn open_lists() -> bool {
    cfg!(test) || std::env::var_os("KARVUS_OPEN_LISTS").is_some()
}

/// Every model UVR offers, to search and download.
fn uvr_list(ui: &mut Ui, downloads: &mut Downloads) {
    use crate::separate::catalog;
    let dim = |s: String| RichText::new(s).small().color(pal::text_dim());
    let all = catalog::all();
    egui::CollapsingHeader::new(RichText::new(format!("All {} models of UVR", all.len())).small()).id_salt("uvr_catalog").default_open(open_lists()).show(ui, |ui| {
        let id = egui::Id::NULL.with("uvr_search");
        let (mut words, mut every): (String, bool) = ui.data(|d| d.get_temp(id)).unwrap_or_default();
        ui.horizontal_wrapped(|ui| {
            ui.add(egui::TextEdit::singleline(&mut words).hint_text("search: vocals, karaoke, dereverb, demucs…").desired_width(230.0));
            ui.checkbox(&mut every, "Also those only UVR runs").hint("Karvus runs the RoFormers. The other kinds (VR, MDX-Net, Demucs, SCNet…) can be downloaded here too, for use in UVR.");
        });
        ui.data_mut(|d| d.insert_temp(id, (words.clone(), every)));
        let have = separate::installed_uvr();
        let list: Vec<usize> = (0..all.len()).filter(|i| (every || all[*i].runs()) && all[*i].matches(&words)).collect();
        if list.is_empty() {
            ui.label(dim("No model matches.".into()));
        }
        egui::ScrollArea::vertical().id_salt("uvr_all").max_height(240.0).auto_shrink([false, true]).show(ui, |ui| {
            for i in list {
                let m = &all[i];
                let mb = m.bytes() as f64 / 1e6;
                let state = downloads.uvr(i);
                ui.horizontal(|ui| {
                    // the buttons first, so a long name is cut and not they
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if state.busy {
                            if ui.small_button("Cancel").clicked() {
                                downloads.cancel_uvr(i);
                            }
                            ui.add(egui::ProgressBar::new((state.done as f64 / state.total.max(1) as f64) as f32).desired_width(110.0).text(format!("{:.0} / {:.0} MB", state.done as f64 / 1e6, state.total as f64 / 1e6)));
                        } else if have.contains(&i) {
                            ui.label(RichText::new("installed").small().color(pal::wave()));
                        } else if ui.small_button("Download").hint(format!("{mb:.0} MB into {}", separate::dir().join(&m.files[0].dir).display())).clicked() {
                            downloads.start_uvr(i);
                        }
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            let r = ui.add(egui::Label::new(m.label()).truncate());
                            if !m.about.is_empty() {
                                r.hint(&m.about);
                            }
                        });
                    });
                });
                let mut line = vec![m.kind.clone(), m.net.clone(), format!("{mb:.0} MB")];
                line.push(if m.license.is_empty() { "no licence stated".into() } else { m.license.clone() });
                if !m.runs() {
                    line.push("only runs in UVR".into());
                }
                ui.add(egui::Label::new(dim(line.join(" · "))).truncate());
                if let Some(e) = state.error {
                    ui.label(RichText::new(e).small().color(pal::warn()));
                }
            }
        });
    });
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
    fn uvr_models_are_listed_and_searched() {
        let ctx = egui::Context::default();
        let mut dl = Downloads::default();
        let mut t = 0.0;
        let mut step = |events: Vec<Event>| {
            t += 0.1;
            texts(&ctx.run_ui(input(t, events), |ui| uvr_list(ui, &mut dl)))
        };
        step(vec![]);
        let first = step(vec![]);
        // names are cut before the buttons, which stay in the window
        let buttons: Vec<_> = first.iter().filter(|x| x.0 == "Download").collect();
        assert!(buttons.len() > 3, "{first:?}");
        assert!(buttons.iter().all(|b| b.1.right() < 460.0));
        assert!(!first.iter().any(|x| x.0.contains("only runs in UVR")));
        // the ones only UVR runs, on request
        let every = first.iter().find(|x| x.0.starts_with("Also those")).unwrap().1.center();
        for e in click(every) {
            step(e);
        }
        let field = first.iter().find(|x| x.0.starts_with("search:")).unwrap().1.center();
        for e in click(field) {
            step(e);
        }
        step(vec![Event::Text("htdemucs".into())]);
        let found = step(vec![]);
        let names: Vec<_> = found.iter().filter(|x| x.0.contains("htdemucs")).collect();
        assert!(names.len() >= 2 && found.iter().any(|x| x.0.contains("only runs in UVR")), "{found:?}");
        assert!(!found.iter().any(|x| x.0.contains("RoFormer") || x.0.contains("Roformer")));
    }
}
