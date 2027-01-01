//! Tune tab, part 4: pitch-synced loop points, quick export next to the source, and rendering
//! the tuned sample at a range of notes with an SFZ map.

use crate::ui::HintExt as _;
use super::theme::*;
use super::widgets::{card, section};
use crate::app::App;
use crate::audio::save_wav;
use crate::multisample::{self, free_path, safe_name, LoopSettings};
use egui::{RichText, Ui};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

pub struct ExportUi {
    /// Loop finder: periods matched, shortest loop, crossfade (all in periods of the pitch).
    pub template: f32,
    pub min_loop: f32,
    pub xfade: f32,
    pub low: i32,
    pub high: i32,
    pub step: i32,
    pub find_loops: bool,
    pub run_chain: bool,
    pub start_trim_ms: f32,
    /// The range was set around this source note.
    range_for: Option<i32>,
    running: Option<Running>,
}

impl Default for ExportUi {
    fn default() -> Self {
        Self { template: 6.0, min_loop: 10.0, xfade: 2.0, low: 48, high: 72, step: 3, find_loops: true, run_chain: false, start_trim_ms: 0.0, range_for: None, running: None }
    }
}

enum Msg {
    Progress(usize, usize),
    Done(Result<PathBuf, String>),
}

struct Running {
    rx: Receiver<Msg>,
    cancel: Arc<AtomicBool>,
    done: usize,
    total: usize,
}

/// The notes a multisample renders: low to high in steps, always ending on the high note.
pub fn notes(low: i32, high: i32, step: i32) -> Vec<u8> {
    let (lo, hi) = (low.clamp(0, 127), high.clamp(0, 127));
    let (lo, hi) = (lo.min(hi), lo.max(hi));
    let mut v: Vec<u8> = (lo..=hi).step_by(step.max(1) as usize).map(|n| n as u8).collect();
    if v.last() != Some(&(hi as u8)) {
        v.push(hi as u8);
    }
    v
}

fn note_drag(ui: &mut Ui, v: &mut i32, conv: crate::dsp::notes::OctaveConvention) {
    ui.add(egui::DragValue::new(v).range(0..=127).speed(0.2).custom_formatter(move |n, _| conv.midi_to_name(n.round() as i32)));
}

pub fn panel(app: &mut App, ui: &mut Ui) {
    poll(app, ui);
    let conv = app.convention;
    section(ui, "5 · Loop & export");
    card(ui, |ui| {
        ui.label(RichText::new("Loop points a whole number of periods apart, crossfaded so the jump is seamless").small().color(pal::text_dim()));
        let e = &mut app.tune.export;
        ui.horizontal(|ui| {
            ui.label("Match");
            ui.add(egui::DragValue::new(&mut e.template).range(2.0..=16.0).speed(0.05).suffix(" periods"));
            ui.label("Shortest loop");
            ui.add(egui::DragValue::new(&mut e.min_loop).range(2.0..=32.0).speed(0.1).suffix(" periods"));
            ui.label("Crossfade");
            ui.add(egui::DragValue::new(&mut e.xfade).range(1.0..=8.0).speed(0.05).suffix(" periods"));
        });
        ui.horizontal(|ui| {
            if ui.button("Find loop").hint("Sets the sample's loop (saved in the WAV's smpl chunk)").clicked() {
                find_loop(app);
            }
            if let Some((s, e)) = app.meta.loop_points {
                let sr = app.buf.sample_rate.max(1) as f64;
                ui.label(RichText::new(format!("Loop {:.3} – {:.3} s", s as f64 / sr, e as f64 / sr)).color(pal::text_dim()));
                if ui.small_button("Clear loop").clicked() {
                    app.push_undo("Clear loop");
                    app.meta.loop_points = None;
                    app.dirty = true;
                }
            }
        });
        ui.separator();
        let name = quick_name(app);
        let can = app.path.is_some() && !app.buf.is_empty();
        if ui
            .add_enabled(can, egui::Button::new("Quick export"))
            .hint(format!("Save next to the source as {name}.wav (never overwrites)"))
            .clicked()
        {
            quick_export(app, &name);
        }
    });

    section(ui, "6 · Multisample");
    card(ui, |ui| {
        ui.label(RichText::new("Renders the tuned sample at every note of a range, with a root note in each WAV and an SFZ map").small().color(pal::text_dim()));
        // the range starts two octaves either side of the sound's own note
        let src = app.tune.analysis.as_ref().and_then(|a| a.source_hz).map(|h| crate::dsp::notes::hz_to_midi(h, app.tune.settings.a4).round() as i32);
        let e = &mut app.tune.export;
        if let Some(n) = src {
            if e.range_for.is_none() {
                e.range_for = Some(n);
                e.low = (n - 24).clamp(0, 127);
                e.high = (n + 24).clamp(0, 127);
            }
        }
        ui.horizontal(|ui| {
            ui.label("From");
            note_drag(ui, &mut e.low, conv);
            ui.label("to");
            note_drag(ui, &mut e.high, conv);
            ui.label("every");
            ui.add(egui::DragValue::new(&mut e.step).range(1..=12).suffix(" st"));
            ui.label(RichText::new(format!("{} notes", notes(e.low, e.high, e.step).len())).color(pal::text_dim()));
        });
        ui.horizontal(|ui| {
            ui.label("Trim start");
            ui.add(egui::DragValue::new(&mut e.start_trim_ms).range(0.0..=500.0).speed(0.5).suffix(" ms"));
        });
        ui.checkbox(&mut e.find_loops, "Find a loop in each note");
        ui.checkbox(&mut e.run_chain, "Run the effects chain on each note (built-in effects)");
        if let Some(r) = &e.running {
            let f = if r.total == 0 { 0.0 } else { r.done as f32 / r.total as f32 };
            ui.horizontal(|ui| {
                ui.add(egui::ProgressBar::new(f).desired_width(240.0).text(format!("{} / {}", r.done, r.total)));
                if ui.button("Cancel").clicked() {
                    r.cancel.store(true, Ordering::Relaxed);
                }
            });
        } else if ui.add_enabled(!app.buf.is_empty(), egui::Button::new("Render multisample…")).clicked() {
            start(app);
        }
    });
}

fn quick_name(app: &App) -> String {
    let stem = app.path.as_ref().and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "sample".into());
    let note = app
        .meta
        .root_note
        .map(|n| n as f64)
        .or_else(|| app.tune.analysis.as_ref().and_then(|a| a.target_hz).map(|h| crate::dsp::notes::hz_to_midi(h, app.tune.settings.a4).round()));
    match note {
        Some(n) => format!("{stem}_{}_tuned", safe_name(&app.convention.midi_to_name(n as i32))),
        None => format!("{stem}_tuned"),
    }
}

/// Ctrl+Shift+E: quick export when the sample has a file.
pub fn quick_export_now(app: &mut App) {
    if app.path.is_some() && !app.buf.is_empty() {
        let name = quick_name(app);
        quick_export(app, &name);
    }
}

/// Ctrl+M: render the multisample with the current settings.
pub fn start_multisample(app: &mut App) {
    if app.tune.export.running.is_none() && !app.buf.is_empty() {
        start(app);
    }
}

fn quick_export(app: &mut App, name: &str) {
    let Some(dir) = app.path.as_ref().and_then(|p| p.parent()).map(|p| p.to_path_buf()) else { return };
    let path = free_path(&dir, name, "wav");
    let mut meta = app.meta.clone();
    if !app.tune.write_root {
        meta.root_note = None;
    }
    app.status = match save_wav(&path, &app.buf, app.export_format, &meta) {
        Ok(()) => format!("Saved {}", path.display()),
        Err(e) => format!("Quick export failed: {e}"),
    };
}

fn find_loop(app: &mut App) {
    if app.buf.is_empty() {
        return;
    }
    let f0 = if app.selection.is_none() { app.fresh_tune_analysis().and_then(|a| a.source_hz).map(|h| h as f32) } else { None };
    let e = &app.tune.export;
    match crate::dsp::shape::find_loop(&app.buf, f0, e.template, e.min_loop, e.xfade) {
        Some(l) => {
            app.push_undo("Find loop");
            app.set_buffer(l.buf);
            app.meta.loop_points = Some((l.start, l.end));
            if app.meta.root_note.is_none() {
                let m = crate::dsp::notes::hz_to_midi(l.f0 as f64, app.tune.settings.a4);
                app.meta.root_note = Some(m.round().clamp(0.0, 127.0) as u8);
                app.meta.fine_cents = ((m - m.round()) * 100.0).clamp(0.0, 99.0) as f32;
            }
            app.loop_play = true;
            app.selection = Some((l.start, l.end));
            app.status = format!("Loop of {:.1} periods at {:.1} Hz", (l.end - l.start) as f32 * l.f0 / app.buf.sample_rate as f32, l.f0);
        }
        None => app.status = "No loop found: the sound is too short or has no steady pitch.".into(),
    }
}

fn start(app: &mut App) {
    let Some(analysis) = app.fresh_tune_analysis() else { return };
    let chain = if app.tune.export.run_chain {
        match crate::chain::builtin_snapshot(&app.chain) {
            Some(c) => Some(c),
            None => {
                app.status = "The effects chain has plugins: only built-in effects can run per note.".into();
                return;
            }
        }
    } else {
        None
    };
    crate::ui::dialog::FileDialog::new().set_title("Folder for the multisample").folder_then(move |app, dir| render_into(app, dir, analysis, chain));
}

/// Render the multisample into `dir` on a thread.
fn render_into(app: &mut App, dir: PathBuf, analysis: crate::dsp::tune::TuneAnalysis, chain: Option<crate::chain::BuiltinChain>) {
    let e = &app.tune.export;
    let stem = safe_name(&app.path.as_ref().and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "sample".into()));
    let job = multisample::Job {
        buf: app.work_buf(),
        settings: app.tune.settings.clone(),
        analysis,
        chain,
        notes: notes(e.low, e.high, e.step),
        looping: e.find_loops.then(|| LoopSettings { template: e.template, min_loop: e.min_loop, xfade: e.xfade }),
        start_trim_ms: e.start_trim_ms,
        dir,
        stem,
        format: app.export_format,
        convention: app.convention,
    };
    let (tx, rx) = channel();
    let cancel = Arc::new(AtomicBool::new(false));
    let c2 = cancel.clone();
    let total = job.notes.len();
    std::thread::spawn(move || {
        let t2 = tx.clone();
        let r = multisample::render(&job, &c2, &move |d, n| {
            let _ = t2.send(Msg::Progress(d, n));
        });
        let _ = tx.send(Msg::Done(r.map_err(|e| e.to_string())));
    });
    app.tune.export.running = Some(Running { rx, cancel, done: 0, total });
    app.status = "Rendering multisample…".into();
}

fn poll(app: &mut App, ui: &Ui) {
    let Some(r) = &mut app.tune.export.running else { return };
    ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
    let mut finished = None;
    while let Ok(m) = r.rx.try_recv() {
        match m {
            Msg::Progress(d, n) => {
                r.done = d;
                r.total = n;
            }
            Msg::Done(res) => finished = Some(res),
        }
    }
    if let Some(res) = finished {
        app.tune.export.running = None;
        app.status = match res {
            Ok(p) => format!("Multisample written: {}", p.display()),
            Err(e) => format!("Multisample: {e}"),
        };
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn note_steps_end_on_the_top_note() {
        assert_eq!(super::notes(48, 60, 5), vec![48, 53, 58, 60]);
        assert_eq!(super::notes(60, 48, 12), vec![48, 60]);
        assert_eq!(super::notes(60, 60, 3), vec![60]);
    }
}
