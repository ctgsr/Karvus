//! The Import raw / ROM window (sample editor, File menu): decode headerless sample data
//! (ROM dumps, game sound banks) with a live waveform, find the sounds in it, open one or
//! all of them in the editor, or save each as a WAV.

use crate::ui::HintExt as _;
use super::theme::*;
use super::widgets::combo;
use crate::app::App;
use crate::audio::AudioBuf;
use crate::rawimport::{self, Combine, Encoding, RawFormat};
use egui::{pos2, vec2, Color32, Rect, RichText, Sense, Stroke, Ui};
use std::path::PathBuf;
use std::sync::Arc;

pub struct RawUi {
    pub open: bool,
    a: Option<(PathBuf, Arc<Vec<u8>>)>,
    b: Option<(PathBuf, Arc<Vec<u8>>)>,
    pub fmt: RawFormat,
    /// Bumped when a file changes.
    files: u64,
    decoded: Option<(RawFormat, u64, Arc<AudioBuf>)>,
    /// Silence threshold (dB), gap and shortest sound (s) for finding the sounds.
    thresh: f32,
    gap: f32,
    min_len: f32,
    regions: Vec<(usize, usize)>,
    regions_key: Option<(f32, f32, f32, u64)>,
    status: String,
}

impl Default for RawUi {
    fn default() -> Self {
        Self { open: false, a: None, b: None, fmt: RawFormat::default(), files: 0, decoded: None, thresh: -45.0, gap: 0.02, min_len: 0.01, regions: Vec::new(), regions_key: None, status: String::new() }
    }
}

impl RawUi {
    /// Load the first (or second) file.
    pub fn load(&mut self, path: PathBuf, second: bool) {
        match rawimport::read(&path) {
            Ok(bytes) => {
                let v = Some((path, Arc::new(bytes)));
                if second {
                    self.b = v;
                    if self.fmt.combine == Combine::None {
                        self.fmt.combine = Combine::LowHigh;
                        self.fmt.encoding = Encoding::S16Le;
                    }
                } else {
                    self.a = v;
                }
                self.files += 1;
                self.status.clear();
            }
            Err(e) => self.status = format!("{e:#}"),
        }
    }

    fn bytes(&self) -> Option<Vec<u8>> {
        let a = &self.a.as_ref()?.1;
        Some(rawimport::combine(a, self.b.as_ref().map(|b| b.1.as_slice()), self.fmt.combine))
    }

    /// The decoded audio for the current settings.
    fn audio(&mut self) -> Option<Arc<AudioBuf>> {
        if let Some((f, g, b)) = &self.decoded {
            if *f == self.fmt && *g == self.files {
                return Some(b.clone());
            }
        }
        let bytes = self.bytes()?;
        let b = Arc::new(rawimport::decode(&bytes, &self.fmt));
        self.decoded = Some((self.fmt.clone(), self.files, b.clone()));
        Some(b)
    }

    fn name(&self) -> String {
        self.a.as_ref().and_then(|a| a.0.file_stem()).map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "rom".into())
    }
}

pub fn window(app: &mut App, ui: &mut Ui) {
    if !app.raw.open {
        return;
    }
    let mut open = true;
    egui::Window::new("Import raw / ROM")
        .id(egui::Id::NULL.with("karvus_raw_import"))
        .constrain_to(crate::ui::window_bounds(ui.ctx(), egui::Id::NULL.with("karvus_raw_import")))
        .open(&mut open)
        .default_size([720.0, 560.0])
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(ui.ctx().content_rect().center())
        .show(ui.ctx(), |ui| body(app, ui));
    app.raw.open &= open;
}

fn pick() -> Option<PathBuf> {
    rfd::FileDialog::new().add_filter("ROM / raw data", &["bin", "rom", "raw", "pcm", "dat", "u8", "s8", "ul", "al", "vox", "hex"]).add_filter("All files", &["*"]).pick_file()
}

fn body(app: &mut App, ui: &mut Ui) {
    let r = &mut app.raw;
    ui.label(RichText::new("Open headerless sample data: EPROM and mask-ROM dumps of drum machines, samplers and wave synths, game sound banks. Use your own dumps: Karvus ships no ROM data.").small().color(pal::text_dim()));
    egui::Grid::new("raw_files").num_columns(2).spacing([10.0, 6.0]).show(ui, |ui| {
        ui.label("File");
        ui.horizontal(|ui| {
            if ui.button("Choose…").clicked() {
                if let Some(p) = pick() {
                    r.load(p, false);
                }
            }
            if let Some((p, b)) = &r.a {
                ui.label(format!("{}  ·  {} bytes", p.file_name().unwrap_or_default().to_string_lossy(), b.len()));
            }
        });
        ui.end_row();
        ui.label("Second chip").hint("16-bit sound ROMs are often dumped as two 8-bit chips: add the other one here");
        ui.horizontal(|ui| {
            if ui.button("Choose…").clicked() {
                if let Some(p) = pick() {
                    r.load(p, true);
                }
            }
            if let Some((p, b)) = &r.b {
                ui.label(format!("{}  ·  {} bytes", p.file_name().unwrap_or_default().to_string_lossy(), b.len()));
                if ui.small_button("Remove").clicked() {
                    r.b = None;
                    r.fmt.combine = Combine::None;
                    r.files += 1;
                }
            }
        });
        ui.end_row();
        if r.b.is_some() {
            ui.label("Combine");
            let mut i = Combine::ALL.iter().position(|c| *c == r.fmt.combine).unwrap_or(0);
            let labels: Vec<&str> = Combine::ALL.iter().map(|c| c.label()).collect();
            if combo(ui, "raw_combine", &mut i, &labels) {
                r.fmt.combine = Combine::ALL[i];
            }
            ui.end_row();
        }
        ui.label("Encoding");
        ui.horizontal(|ui| {
            let mut i = Encoding::ALL.iter().position(|e| *e == r.fmt.encoding).unwrap_or(0);
            let labels: Vec<&str> = Encoding::ALL.iter().map(|e| e.label()).collect();
            if combo(ui, "raw_enc", &mut i, &labels) {
                r.fmt.encoding = Encoding::ALL[i];
            }
            if ui.add_enabled(r.a.is_some(), egui::Button::new("Guess")).hint("Try the 8- and 16-bit encodings and keep the one that sounds least like noise").clicked() {
                if let Some(b) = r.bytes() {
                    r.fmt.encoding = rawimport::guess(&b, &r.fmt);
                }
            }
            ui.checkbox(&mut r.fmt.bit_reverse, "Reverse bits").hint("For dumps read with the data lines in the other order");
            ui.checkbox(&mut r.fmt.invert, "Invert");
        });
        ui.end_row();
        ui.label("Rate");
        ui.horizontal(|ui| {
            ui.add(egui::DragValue::new(&mut r.fmt.rate).range(1000..=192000).suffix(" Hz").speed(50));
            egui::ComboBox::from_id_salt("raw_rates").selected_text("Common").show_ui(ui, |ui| {
                for rate in rawimport::RATES {
                    ui.selectable_value(&mut r.fmt.rate, rate, format!("{rate} Hz"));
                }
            });
            ui.label("Channels");
            ui.selectable_value(&mut r.fmt.channels, 1, "Mono");
            ui.selectable_value(&mut r.fmt.channels, 2, "Stereo");
        });
        ui.end_row();
        ui.label("Bytes");
        ui.horizontal(|ui| {
            ui.label("from");
            ui.add(egui::DragValue::new(&mut r.fmt.offset).speed(16).hexadecimal(6, false, true).prefix("0x"));
            ui.label("length");
            ui.add(egui::DragValue::new(&mut r.fmt.length).speed(16).hexadecimal(6, false, true).prefix("0x")).hint("0: to the end");
        });
        ui.end_row();
    });
    let Some(buf) = r.audio() else {
        if !r.status.is_empty() {
            ui.label(RichText::new(&r.status).color(pal::warn()));
        }
        return;
    };
    // the sounds in it
    ui.horizontal(|ui| {
        ui.label("Find sounds:");
        ui.add(egui::DragValue::new(&mut r.thresh).range(-90.0..=-6.0).suffix(" dB").speed(0.5)).hint("Quieter than this counts as a gap");
        ui.add(egui::DragValue::new(&mut r.gap).range(0.001..=2.0).suffix(" s gap").speed(0.002));
        ui.add(egui::DragValue::new(&mut r.min_len).range(0.0..=2.0).suffix(" s shortest").speed(0.002));
    });
    let key = (r.thresh, r.gap, r.min_len, r.files ^ (buf.len() as u64) << 20 ^ r.fmt.rate as u64);
    if r.regions_key != Some(key) || r.decoded.as_ref().is_some_and(|d| !Arc::ptr_eq(&d.2, &buf)) {
        r.regions = rawimport::split(&buf, r.thresh, r.gap, r.min_len);
        r.regions_key = Some(key);
    }
    let clicked = overview(ui, &buf, &r.regions);
    ui.label(RichText::new(format!("{:.2} s at {} Hz  ·  {} sounds", buf.duration_secs(), buf.sample_rate, r.regions.len())).small().color(pal::text_dim()));
    let mut open_range: Option<(usize, usize, String)> = clicked.map(|i| (r.regions[i].0, r.regions[i].1, format!("{} {}", r.name(), i + 1)));
    ui.horizontal(|ui| {
        if ui.button("Open all in the editor").clicked() {
            open_range = Some((0, buf.len(), r.name()));
        }
        if ui.add_enabled(!r.regions.is_empty(), egui::Button::new("Save each sound as WAV…")).clicked() {
            if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                let name = r.name();
                let mut n = 0;
                let mut err = None;
                for (i, (s, e)) in r.regions.iter().enumerate() {
                    let p = dir.join(format!("{name}_{:03}.wav", i + 1));
                    match crate::audio::save_wav(&p, &buf.slice(*s, *e), crate::audio::WavFormat::Pcm16, &Default::default()) {
                        Ok(()) => n += 1,
                        Err(e) => err = Some(format!("{e:#}")),
                    }
                }
                r.status = match err {
                    None => format!("Saved {n} sounds to {}", dir.display()),
                    Some(e) => format!("Saved {n} sounds; then: {e}"),
                };
            }
        }
    });
    if !r.regions.is_empty() {
        ui.label(RichText::new("Click a sound in the waveform to open it in the editor.").small().color(pal::text_dim()));
    }
    if !r.status.is_empty() {
        ui.label(RichText::new(&r.status).small());
    }
    if let Some((s, e, name)) = open_range {
        let part = buf.slice(s, e);
        app.open_buffer(part, Default::default(), &name);
        app.mode = crate::app::Mode::Editor;
    }
}

/// Min / max waveform with the found sounds shaded. Returns the sound clicked.
fn overview(ui: &mut Ui, buf: &AudioBuf, regions: &[(usize, usize)]) -> Option<usize> {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 160.0), Sense::click());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 4.0, pal::bg_deep());
    let len = buf.len().max(1);
    let x_of = |i: usize| rect.left() + i as f32 / len as f32 * rect.width();
    let hover = resp.hover_pos().map(|h| ((h.x - rect.left()) / rect.width() * len as f32) as usize);
    let mut hit = None;
    for (k, (s, e)) in regions.iter().enumerate() {
        let r = Rect::from_x_y_ranges(x_of(*s)..=x_of(*e).max(x_of(*s) + 1.0), rect.y_range());
        let over = hover.is_some_and(|h| h >= *s && h < *e);
        if over {
            hit = Some(k);
        }
        p.rect_filled(r, 0.0, if over { pal::accent().gamma_multiply(0.35) } else { pal::accent().gamma_multiply(0.12) });
    }
    let x = &buf.channels[0];
    let cols = rect.width().max(1.0) as usize;
    let mid = rect.center().y;
    let h = rect.height() * 0.48;
    for c in 0..cols {
        let a = c * len / cols;
        let b = ((c + 1) * len / cols).max(a + 1).min(x.len());
        if a >= b {
            continue;
        }
        let (lo, hi) = x[a..b].iter().fold((0f32, 0f32), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
        let px = rect.left() + c as f32 + 0.5;
        p.line_segment([pos2(px, mid - hi * h), pos2(px, mid - lo * h)], Stroke::new(1.0, pal::wave()));
    }
    p.line_segment([pos2(rect.left(), mid), pos2(rect.right(), mid)], Stroke::new(1.0, Color32::from_white_alpha(20)));
    if resp.clicked() { hit } else { None }
}
