//! Point editors drawn on a graph (envelopes, pitch curves, EQ bands, sensitivity curves),
//! frequency-response and spectrum plots, and a reduction heatmap.
//! Drag a point to move it, double-click empty space to add one, double-click or right-click a
//! point to remove it.

use crate::ui::HintExt as _;
use super::theme::*;
use crate::audio::AudioBuf;
use crate::dsp::shaper::{Band, EnvPoint, PitchPoint};
use egui::{pos2, vec2, Color32, Painter, Pos2, Rect, Sense, Stroke, Ui};

#[derive(Clone, Copy)]
pub struct Axes {
    pub x0: f64,
    pub x1: f64,
    pub y0: f64,
    pub y1: f64,
    pub log_x: bool,
}

impl Axes {
    fn fx(&self, x: f64) -> f64 {
        if self.log_x {
            (x.max(1e-9).ln() - self.x0.ln()) / (self.x1.ln() - self.x0.ln())
        } else {
            (x - self.x0) / (self.x1 - self.x0).max(1e-12)
        }
    }
    pub fn pos(&self, r: Rect, x: f64, y: f64) -> Pos2 {
        let fy = (y - self.y0) / (self.y1 - self.y0);
        pos2(r.left() + self.fx(x) as f32 * r.width(), r.bottom() - fy.clamp(-0.05, 1.05) as f32 * r.height())
    }
    pub fn value(&self, r: Rect, p: Pos2) -> (f64, f64) {
        let fx = ((p.x - r.left()) / r.width()).clamp(0.0, 1.0) as f64;
        let x = if self.log_x { (self.x0.ln() + fx * (self.x1.ln() - self.x0.ln())).exp() } else { self.x0 + fx * (self.x1 - self.x0) };
        let fy = ((r.bottom() - p.y) / r.height()).clamp(0.0, 1.0) as f64;
        (x, self.y0 + fy * (self.y1 - self.y0))
    }
}

pub trait CurvePoint: Clone {
    fn xy(&self) -> (f64, f64);
    fn set_xy(&mut self, x: f64, y: f64);
    fn new_at(x: f64, y: f64) -> Self;
}

impl CurvePoint for EnvPoint {
    fn xy(&self) -> (f64, f64) {
        (self.t, self.db)
    }
    fn set_xy(&mut self, x: f64, y: f64) {
        self.t = x;
        self.db = y;
    }
    fn new_at(x: f64, y: f64) -> Self {
        EnvPoint { t: x, db: y, tension: 0.0 }
    }
}

impl CurvePoint for PitchPoint {
    fn xy(&self) -> (f64, f64) {
        (self.t, self.cents)
    }
    fn set_xy(&mut self, x: f64, y: f64) {
        self.t = x;
        self.cents = y;
    }
    fn new_at(x: f64, y: f64) -> Self {
        PitchPoint { t: x, cents: y, tension: 0.0 }
    }
}

impl CurvePoint for Band {
    fn xy(&self) -> (f64, f64) {
        (self.freq, self.gain_db)
    }
    fn set_xy(&mut self, x: f64, y: f64) {
        self.freq = x;
        if self.kind.has_gain() {
            self.gain_db = y;
        }
    }
    fn new_at(x: f64, y: f64) -> Self {
        Band { gain_db: y, ..Band::new(x) }
    }
}

impl CurvePoint for (f32, f32) {
    fn xy(&self) -> (f64, f64) {
        (self.0 as f64, self.1 as f64)
    }
    fn set_xy(&mut self, x: f64, y: f64) {
        *self = (x as f32, y as f32);
    }
    fn new_at(x: f64, y: f64) -> Self {
        (x as f32, y as f32)
    }
}

impl CurvePoint for (f64, f64) {
    fn xy(&self) -> (f64, f64) {
        *self
    }
    fn set_xy(&mut self, x: f64, y: f64) {
        *self = (x, y);
    }
    fn new_at(x: f64, y: f64) -> Self {
        (x, y)
    }
}

pub struct Editor<'a> {
    pub size: egui::Vec2,
    pub axes: Axes,
    pub min_points: usize,
    pub max_points: usize,
    /// Points stay in x order (curves); EQ bands don't need to.
    pub sorted: bool,
    /// y snaps to multiples of this while dragging.
    pub snap_y: Option<f64>,
    /// The line drawn through the points: y at x.
    pub curve: Option<&'a dyn Fn(f64) -> f64>,
    /// Horizontal grid values and their labels.
    pub grid_y: &'a [(f64, &'a str)],
    pub grid_x: &'a [(f64, &'a str)],
}

/// Draws the graph and edits `pts`; `sel` is the selected point. Returns true on any change.
pub fn edit<P: CurvePoint>(ui: &mut Ui, e: &Editor, pts: &mut Vec<P>, sel: &mut Option<usize>, background: impl FnOnce(&Painter, Rect)) -> bool {
    let (rect, resp) = ui.allocate_exact_size(e.size, Sense::click_and_drag());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 4.0, pal::bg());
    let grid = Stroke::new(1.0, pal::text_dim().gamma_multiply(0.18));
    for (y, l) in e.grid_y {
        let a = e.axes.pos(rect, e.axes.x0, *y);
        p.line_segment([pos2(rect.left(), a.y), pos2(rect.right(), a.y)], grid);
        p.text(pos2(rect.left() + 3.0, a.y - 1.0), egui::Align2::LEFT_BOTTOM, *l, egui::FontId::proportional(9.0), pal::text_dim());
    }
    for (x, l) in e.grid_x {
        let a = e.axes.pos(rect, *x, e.axes.y0);
        p.line_segment([pos2(a.x, rect.top()), pos2(a.x, rect.bottom())], grid);
        p.text(pos2(a.x + 2.0, rect.bottom() - 2.0), egui::Align2::LEFT_BOTTOM, *l, egui::FontId::proportional(9.0), pal::text_dim());
    }
    background(&p, rect);
    let mut changed = false;
    let hit = |pts: &Vec<P>, at: Pos2| -> Option<usize> {
        (0..pts.len())
            .map(|i| (i, e.axes.pos(rect, pts[i].xy().0, pts[i].xy().1).distance(at)))
            .filter(|(_, d)| *d < 9.0)
            .min_by(|a, b| a.1.total_cmp(&b.1))
            .map(|(i, _)| i)
    };
    let press = ui.input(|i| i.pointer.press_origin());
    if resp.drag_started() || resp.clicked() {
        if let Some(at) = press {
            *sel = hit(pts, at);
        }
    }
    let remove = |pts: &mut Vec<P>, sel: &mut Option<usize>, i: usize| -> bool {
        if pts.len() > e.min_points {
            pts.remove(i);
            *sel = None;
            true
        } else {
            false
        }
    };
    if resp.secondary_clicked() {
        if let Some(i) = resp.interact_pointer_pos().and_then(|at| hit(pts, at)) {
            changed |= remove(pts, sel, i);
        }
    }
    if resp.double_clicked() {
        if let Some(at) = resp.interact_pointer_pos() {
            match hit(pts, at) {
                Some(i) => changed |= remove(pts, sel, i),
                None if pts.len() < e.max_points => {
                    let (x, y) = e.axes.value(rect, at);
                    let y = e.snap_y.map(|s| (y / s).round() * s).unwrap_or(y);
                    let i = if e.sorted { pts.partition_point(|q| q.xy().0 <= x) } else { pts.len() };
                    pts.insert(i, P::new_at(x, y));
                    *sel = Some(i);
                    changed = true;
                }
                None => {}
            }
        }
    } else if resp.dragged() {
        if let (Some(i), Some(at)) = (*sel, resp.interact_pointer_pos()) {
            if i < pts.len() {
                let (mut x, y) = e.axes.value(rect, at);
                let y = e.snap_y.map(|s| (y / s).round() * s).unwrap_or(y);
                if e.sorted {
                    // a point can't pass its neighbours
                    if i > 0 {
                        x = x.max(pts[i - 1].xy().0);
                    }
                    if i + 1 < pts.len() {
                        x = x.min(pts[i + 1].xy().0);
                    }
                }
                pts[i].set_xy(x, y);
                changed = true;
            }
        }
    }
    if let Some(f) = e.curve {
        let n = (rect.width() as usize).clamp(32, 600);
        let line: Vec<Pos2> = (0..=n)
            .map(|k| {
                let (x, _) = e.axes.value(rect, pos2(rect.left() + rect.width() * k as f32 / n as f32, rect.top()));
                e.axes.pos(rect, x, f(x))
            })
            .collect();
        p.add(egui::Shape::line(line, Stroke::new(2.0, pal::accent())));
    }
    for (i, q) in pts.iter().enumerate() {
        let (x, y) = q.xy();
        let c = e.axes.pos(rect, x, y);
        let on = *sel == Some(i);
        p.circle_filled(c, if on { 6.0 } else { 4.5 }, if on { pal::target() } else { pal::text() });
    }
    if resp.hovered() {
        resp.hint("Drag a point · double-click to add · double-click or right-click a point to remove");
    }
    changed
}

/// A plot of `(x, y)` lines on the axes (spectra, responses).
pub fn plot(p: &Painter, r: Rect, a: &Axes, pts: &[(f64, f64)], color: Color32, width: f32) {
    let line: Vec<Pos2> = pts.iter().filter(|(x, _)| *x >= a.x0 && *x <= a.x1).map(|(x, y)| a.pos(r, *x, *y)).collect();
    if line.len() > 1 {
        p.add(egui::Shape::line(line, Stroke::new(width, color)));
    }
}

/// The waveform of `buf` drawn faintly across `r` (envelope and pitch backgrounds).
pub fn wave_behind(p: &Painter, r: Rect, buf: &AudioBuf) {
    let x = buf.mono();
    if x.is_empty() {
        return;
    }
    let cols = r.width().max(1.0) as usize;
    let mid = r.center().y;
    for c in 0..cols {
        let (a, b) = (c * x.len() / cols, ((c + 1) * x.len() / cols).max(c * x.len() / cols + 1).min(x.len()));
        let pk = x[a..b].iter().fold(0.0f32, |m, s| m.max(s.abs())).min(1.0);
        let xx = r.left() + c as f32;
        p.line_segment([pos2(xx, mid - pk * r.height() * 0.45), pos2(xx, mid + pk * r.height() * 0.45)], Stroke::new(1.0, pal::wave().gamma_multiply(0.25)));
    }
}

pub const FREQ_GRID: &[(f64, &str)] = &[(100.0, "100"), (1000.0, "1k"), (10000.0, "10k")];

/// Reduction per time and frequency between a node's input and output: frames × 48 bands, dB.
pub fn reduction_map(input: &AudioBuf, output: &AudioBuf) -> Vec<Vec<f32>> {
    let (n, hop) = (2048usize, 512usize);
    let a = crate::dsp::shape::stft(&input.mono(), n, hop);
    let b = crate::dsp::shape::stft(&output.mono(), n, hop);
    let sr = input.sample_rate as f64;
    let edges: Vec<usize> = (0..=48).map(|k| ((20.0 * 1000f64.powf(k as f64 / 48.0)) * n as f64 / sr).round() as usize).map(|v| v.clamp(1, n / 2)).collect();
    a.iter()
        .zip(&b)
        .map(|(fa, fb)| {
            (0..48)
                .map(|k| {
                    let (lo, hi) = (edges[k], edges[k + 1].max(edges[k] + 1));
                    let ea: f32 = fa[lo..hi].iter().map(|c| c.norm_sqr()).sum();
                    let eb: f32 = fb[lo..hi].iter().map(|c| c.norm_sqr()).sum();
                    if ea < 1e-12 { 0.0 } else { (10.0 * (eb.max(1e-20) / ea).log10()).min(0.0) }
                })
                .collect()
        })
        .collect()
}

pub fn heatmap(ui: &mut Ui, map: &[Vec<f32>], size: egui::Vec2) {
    let (rect, resp) = ui.allocate_exact_size(size, Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 4.0, pal::bg());
    if map.is_empty() {
        return;
    }
    let (cols, rows) = (map.len(), map[0].len());
    let cw = rect.width() / cols as f32;
    let rh = rect.height() / rows as f32;
    let step = (cols as f32 / rect.width()).ceil().max(1.0) as usize;
    for c in (0..cols).step_by(step) {
        for r in 0..rows {
            let v = (-map[c][r] / 24.0).clamp(0.0, 1.0);
            if v < 0.02 {
                continue;
            }
            let x = rect.left() + c as f32 * cw;
            let y = rect.bottom() - (r + 1) as f32 * rh;
            p.rect_filled(Rect::from_min_size(pos2(x, y), vec2((cw * step as f32).max(1.0), rh + 0.5)), 0.0, pal::accent().gamma_multiply(v));
        }
    }
    resp.hint("Where and how much was cut: brighter = more (up to 24 dB); low frequencies at the bottom");
}
