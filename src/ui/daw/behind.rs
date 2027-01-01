//! Drawing what lies behind the notes (`daw::behind`), its menu, and lines that follow the
//! sound under them.

use super::super::theme::*;
use super::pitchlines::Axes;
use crate::audio::AudioBuf;
use crate::daw::behind::{Behind, Look, Picture, SoundLayer, Spectra, Spectrum, LOW, MAX_LAYERS, PER, ROWS};
use crate::daw::project::{AudioClip, Clip, ClipData, TrackKind};
use crate::daw::DawState;
use crate::ui::HintExt;
use egui::{pos2, Color32, ColorImage, Mesh, Painter, Rect, RichText, Shape, TextureHandle, TextureOptions, Ui};
use std::path::PathBuf;
use std::sync::Arc;

/// Columns of a spectrum in one texture.
const TILE: usize = 1024;

#[derive(Clone, PartialEq)]
struct TileKey {
    buf: usize,
    tile: usize,
    look: Look,
    depth: i32,
    hue: i32,
}

type Loading = Arc<parking_lot::Mutex<Option<Option<ColorImage>>>>;

#[derive(Default)]
pub struct BehindUi {
    pub spectra: Spectra,
    tiles: Vec<(TileKey, TextureHandle, u64)>,
    frame: u64,
    picture: Option<(PathBuf, Result<Option<TextureHandle>, Loading>)>,
    /// Lines drawn over the sound land on its ridges.
    pub follow: bool,
}

/// Where in its sound (samples) an audio clip is at a song beat.
struct Through<'a> {
    c: &'a Clip,
    a: &'a AudioClip,
    way: Option<crate::daw::clipmove::Path>,
    shift: f64,
}

impl<'a> Through<'a> {
    fn new(c: &'a Clip, l: &SoundLayer, tempo: &crate::daw::tempo::Tempo) -> Option<Self> {
        let ClipData::Audio(a) = &c.data else { return None };
        Some(Self { c, a, way: a.way(c.start, c.end(), tempo), shift: l.shift_ms as f64 / 1000.0 })
    }
    fn sample(&self, beat: f64, tempo: &crate::daw::tempo::Tempo) -> f64 {
        let sr = self.a.buf.sample_rate.max(1) as f64;
        let t = tempo.secs(beat) - tempo.secs(self.c.start) - self.shift;
        match &self.way {
            Some(w) => w.held(t.max(0.0)) * sr,
            None => self.a.offset as f64 + t * sr,
        }
    }
}

fn clips<'a>(d: &'a DawState, l: &SoundLayer) -> impl Iterator<Item = &'a Clip> {
    d.project.track(l.track).into_iter().flat_map(|t| &t.clips).filter(|c| !c.muted && !c.is_midi())
}

pub fn draw(d: &mut DawState, p: &Painter, ax: &Axes, clip_start: f64) {
    if d.project.behind.is_empty() {
        return;
    }
    let mut ui = std::mem::take(&mut d.pr.behind);
    ui.frame += 1;
    if let Some(pic) = &d.project.behind.picture {
        picture(&mut ui, p, ax, clip_start, pic);
    }
    let tempo = d.project.tempo();
    let (from, to) = (clip_start + ax.beat(ax.grid.left()), clip_start + ax.beat(ax.grid.right()));
    let used: Vec<Arc<AudioBuf>> = d.project.behind.layers.iter().flat_map(|l| clips(d, l)).filter_map(|c| if let ClipData::Audio(a) = &c.data { Some(a.buf.clone()) } else { None }).collect();
    if ui.spectra.len() > 0 {
        ui.spectra.keep(|b| used.iter().any(|u| Arc::ptr_eq(u, b)));
    }
    for l in d.project.behind.layers.iter().filter(|l| l.on) {
        for c in clips(d, l).filter(|c| c.start < to && c.end() > from) {
            let Some(t) = Through::new(c, l, &tempo) else { continue };
            let ctx = p.ctx().clone();
            let Some(s) = ui.spectra.get(&t.a.buf, move || ctx.request_repaint()) else { continue };
            let (x0, x1) = (ax.at(c.start.max(from) - clip_start, 0.0).x, ax.at(c.end().min(to) - clip_start, 0.0).x);
            let steps = ((x1 - x0) / 6.0).ceil().clamp(1.0, 800.0) as usize;
            let xs: Vec<f32> = (0..=steps).map(|i| x0 + (x1 - x0) * i as f32 / steps as f32).collect();
            let cols: Vec<f64> = xs.iter().map(|x| t.sample(clip_start + ax.beat(*x), &tempo) / s.hop).collect();
            let mut meshes: Vec<(usize, Mesh)> = Vec::new();
            for (x, c) in xs.windows(2).zip(cols.windows(2)) {
                let mid = (c[0] + c[1]) * 0.5;
                if mid < 0.0 || mid >= s.cols as f64 {
                    continue;
                }
                let tile = mid as usize / TILE;
                let i = match meshes.iter().position(|m| m.0 == tile) {
                    Some(i) => i,
                    None => {
                        meshes.push((tile, Mesh::with_texture(ui.tile(p, &t.a.buf, &s, tile, l))));
                        meshes.len() - 1
                    }
                };
                let wide = (s.cols - tile * TILE).min(TILE) as f64;
                let u = |c: f64| ((c - (tile * TILE) as f64) / wide).clamp(0.0, 1.0) as f32;
                rows(ax, |y0, y1, a, b| {
                    let v = |pitch: f32| 1.0 - (pitch - l.cents / 100.0 - LOW + 0.5 / PER as f32) * PER as f32 / ROWS as f32;
                    // (a corner each: scratches run backwards)
                    let m = &mut meshes[i].1;
                    let n = m.vertices.len() as u32;
                    let col = Color32::from_white_alpha((l.strength * 255.0) as u8);
                    for (x, y, u, v) in [(x[0], y0, u(c[0]), v(b)), (x[1], y0, u(c[1]), v(b)), (x[1], y1, u(c[1]), v(a)), (x[0], y1, u(c[0]), v(a))] {
                        m.vertices.push(egui::epaint::Vertex { pos: pos2(x, y), uv: pos2(u, v), color: col });
                    }
                    m.indices.extend([n, n + 1, n + 2, n, n + 2, n + 3]);
                });
            }
            for (_, m) in meshes {
                p.add(Shape::mesh(m));
            }
        }
    }
    let now = ui.frame;
    ui.tiles.retain(|t| now - t.2 < 120);
    d.pr.behind = ui;
}

/// The pieces the view's height falls into: (top, bottom, lowest pitch, highest).
fn rows(ax: &Axes, mut f: impl FnMut(f32, f32, f32, f32)) {
    let g = ax.grid;
    let clamp = |lo: f32, hi: f32, y0: f32, y1: f32| {
        // (outside the spectrum there is nothing)
        let (a, b) = (lo.max(LOW), hi.min(LOW + (ROWS / PER) as f32));
        (a < b).then(|| (y1 - (b - lo) / (hi - lo) * (y1 - y0), y1 - (a - lo) / (hi - lo) * (y1 - y0), a, b))
    };
    let mut give = |lo: f32, hi: f32, y0: f32, y1: f32| {
        if let Some((y0, y1, a, b)) = clamp(lo, hi, y0, y1) {
            f(y0, y1, a, b);
        }
    };
    if ax.fold.steps.is_empty() {
        return give(ax.pitch(g.bottom()) as f32, ax.pitch(g.top()) as f32, g.top(), g.bottom());
    }
    // folded: rows aren't evenly apart
    let n = (g.height() / ax.key_h).ceil() as i32 + 1;
    let first = g.top() - (ax.top_key.ceil() - ax.top_key) * ax.key_h;
    for i in 0..n {
        let (y0, y1) = (first + i as f32 * ax.key_h, first + (i + 1) as f32 * ax.key_h);
        let mid = ax.pitch((y0 + y1) * 0.5) as f32;
        let half = 6.0 / ax.edo as f32;
        give(mid - half, mid + half, y0, y1);
    }
}

impl BehindUi {
    fn tile(&mut self, p: &Painter, buf: &Arc<AudioBuf>, s: &Spectrum, tile: usize, l: &SoundLayer) -> egui::TextureId {
        let key = TileKey { buf: Arc::as_ptr(buf) as usize, tile, look: l.look, depth: l.depth as i32, hue: l.hue as i32 };
        if let Some(t) = self.tiles.iter_mut().find(|t| t.0 == key) {
            t.2 = self.frame;
            return t.1.id();
        }
        let from = tile * TILE;
        let w = (s.cols - from).min(TILE);
        // (256 shades, so that the colours are worked out once)
        let shades: Vec<Color32> = (0..256).map(|i| {
            let v = i as f64 / 255.0;
            let c = crate::ui::color::oklch(0.25 + 0.65 * v, 0.16 * (1.0 - v * 0.5), l.hue as f64);
            Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), (v.sqrt() * 255.0) as u8)
        }).collect();
        let mut px = vec![Color32::TRANSPARENT; w * ROWS];
        for r in 0..ROWS {
            for c in 0..w {
                let v = s.shade(from + c, r, l.look, l.depth);
                if v > 0.0 {
                    px[(ROWS - 1 - r) * w + c] = shades[(v * 255.0) as usize];
                }
            }
        }
        let t = p.ctx().load_texture("roll_spectrum", ColorImage::new([w, ROWS], px), TextureOptions::LINEAR);
        let id = t.id();
        self.tiles.push((key, t, self.frame));
        id
    }
}

fn load(path: &std::path::Path) -> Option<ColorImage> {
    let p = crate::video::media::local_file(path, 200 << 20).ok()?;
    let mut r = image::ImageReader::open(p).ok()?.with_guessed_format().ok()?;
    let mut lim = image::Limits::default();
    (lim.max_image_width, lim.max_image_height) = (Some(20_000), Some(20_000));
    r.limits(lim);
    let img = r.decode().ok()?;
    let img = if img.width().max(img.height()) > 2048 { img.resize(2048, 2048, image::imageops::FilterType::Triangle) } else { img };
    let px = img.to_rgba8();
    Some(ColorImage::from_rgba_unmultiplied([px.width() as usize, px.height() as usize], px.as_raw()))
}

fn picture(ui: &mut BehindUi, p: &Painter, ax: &Axes, clip_start: f64, pic: &Picture) {
    if ui.picture.as_ref().is_none_or(|x| x.0 != pic.path) {
        let slot = Loading::default();
        let (out, path, ctx) = (slot.clone(), pic.path.clone(), p.ctx().clone());
        std::thread::spawn(move || {
            let img = load(&path);
            *out.lock() = Some(img);
            ctx.request_repaint();
        });
        ui.picture = Some((pic.path.clone(), Err(slot)));
    }
    let Some((_, state)) = &mut ui.picture else { return };
    if let Err(slot) = state {
        let Some(img) = slot.lock().take() else { return };
        *state = Ok(img.map(|i| p.ctx().load_texture("roll_picture", i, TextureOptions::LINEAR)));
    }
    let Ok(Some(tex)) = state else { return };
    let r = if pic.with_notes {
        Rect::from_two_pos(ax.at(pic.start - clip_start, pic.high as f64), ax.at(pic.start + pic.beats - clip_start, pic.low as f64))
    } else {
        // whole, in the middle
        let size = tex.resolution_vec2();
        Rect::from_center_size(ax.grid.center(), size * (ax.grid.width() / size.x).min(ax.grid.height() / size.y))
    };
    p.image(tex.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::from_white_alpha((pic.opacity * 255.0) as u8));
}

/// The pitch of the strongest sound near `pitch` at a song beat, in the layers shown.
pub fn ridge(d: &DawState, beat: f64, pitch: f64) -> Option<f64> {
    let tempo = d.project.tempo();
    d.project.behind.layers.iter().filter(|l| l.on).find_map(|l| {
        clips(d, l).filter(|c| c.start <= beat && c.end() > beat).find_map(|c| {
            let t = Through::new(c, l, &tempo)?;
            let up = l.cents as f64 / 100.0;
            let s = d.pr.behind.spectra.ready(&t.a.buf)?;
            Some(s.ridge(t.sample(beat, &tempo), (pitch - up) as f32, 1.5)? as f64 + up)
        })
    })
}

/// The part of the View menu about it.
pub fn menu(d: &mut DawState, ui: &mut Ui, cid: u64) {
    let was = d.project.behind.clone();
    let mut b: Behind = was.clone();
    let tracks: Vec<(u64, String)> = d.project.tracks.iter().filter(|t| t.kind == TrackKind::Audio).map(|t| (t.id, t.name.clone())).collect();
    ui.separator();
    ui.label(RichText::new("Behind the notes").small().color(pal::text_dim()));
    let mut gone = None;
    for (i, l) in b.layers.iter_mut().enumerate() {
        ui.push_id(i, |ui| {
            ui.horizontal(|ui| {
                ui.checkbox(&mut l.on, tracks.iter().find(|t| t.0 == l.track).map_or("(no track)", |t| &t.1));
                for k in Look::ALL {
                    ui.selectable_value(&mut l.look, k, k.name());
                }
                if ui.button("×").hint("Remove").clicked() {
                    gone = Some(i);
                }
            });
            ui.horizontal(|ui| {
                let mut v = |v: &mut f32, r: std::ops::RangeInclusive<f32>, speed: f32, pre: &str, suf: &str, hint: &str| {
                    ui.add(egui::DragValue::new(v).range(r).speed(speed).max_decimals(0).prefix(pre).suffix(suf)).hint(hint);
                };
                let mut pc = l.strength * 100.0;
                v(&mut pc, 0.0..=100.0, 1.0, "", " %", "How strong it is drawn");
                l.strength = pc / 100.0;
                v(&mut l.depth, 12.0..=96.0, 0.5, "down to −", " dB", "What is quieter than this isn't drawn");
                v(&mut l.hue, 0.0..=360.0, 1.0, "colour ", "°", "Its colour");
                v(&mut l.shift_ms, -5000.0..=5000.0, 1.0, "later ", " ms", "Lines it up with the notes");
                v(&mut l.cents, -2400.0..=2400.0, 1.0, "up ", " c", "Lines up its pitch with the rows, for a recording that isn't at 440 Hz");
            });
        });
    }
    if let Some(i) = gone {
        b.layers.remove(i);
    }
    ui.add_enabled_ui(b.layers.len() < MAX_LAYERS && !tracks.is_empty(), |ui| {
        ui.menu_button("+ Sound of a track", |ui| {
            for (id, name) in &tracks {
                if ui.button(name).clicked() {
                    b.layers.push(SoundLayer { track: *id, hue: (210.0 + 75.0 * b.layers.len() as f32) % 360.0, ..Default::default() });
                    ui.close();
                }
            }
        })
        .response
        .hint("The spectrum of an audio track, at its place in the song, to draw notes and pitch lines over");
    });
    match &mut b.picture {
        Some(p) => {
            ui.horizontal(|ui| {
                ui.label(p.path.file_name().unwrap_or_default().to_string_lossy());
                let mut o = p.opacity * 100.0;
                ui.add(egui::DragValue::new(&mut o).range(0.0..=100.0).max_decimals(0).suffix(" %")).hint("How strong the picture is");
                p.opacity = o / 100.0;
                ui.checkbox(&mut p.with_notes, "moves with the notes").hint("It lies over beats and pitches; off: it stays in the middle of the view");
            });
            if p.with_notes {
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut p.start).speed(0.1).max_decimals(2).prefix("from beat "));
                    ui.add(egui::DragValue::new(&mut p.beats).speed(0.1).range(0.25..=1e5).max_decimals(2).prefix("for ").suffix(" beats"));
                    ui.add(egui::DragValue::new(&mut p.low).speed(0.1).range(0.0..=126.0).max_decimals(1).prefix("keys "));
                    ui.add(egui::DragValue::new(&mut p.high).speed(0.1).range(1.0..=127.0).max_decimals(1).prefix("to "));
                });
            }
            if ui.button("Remove the picture").clicked() {
                b.picture = None;
            }
        }
        None => {
            if ui.button("+ Picture…").hint("A picture behind the notes, to draw over or to look at").clicked() {
                let start = d.project.clip(cid).map_or(0.0, |(_, c)| c.start);
                crate::ui::dialog::FileDialog::new().add_filter("Pictures", &["png", "jpg", "jpeg", "webp"]).file_then(move |app, f| {
                    let mut b = app.daw.project.behind.clone();
                    b.picture = Some(Picture { path: f, start, ..Default::default() });
                    app.daw.project.behind = b.clean();
                });
                ui.close();
            }
        }
    }
    if b != was {
        d.project.behind = b.clean();
    }
}
