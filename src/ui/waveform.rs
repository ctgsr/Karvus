//! Waveform view: zoom/scroll, selection, playhead, pitch contour and markers.

use super::theme::*;
use crate::app::App;
use crate::audio::AudioBuf;
use egui::{pos2, vec2, Color32, Pos2, Rect, Sense, Stroke, Ui};

const BLOCK: usize = 256;

#[derive(Default)]
pub struct PeakCache {
    generation: u64,
    valid: bool,
    /// per channel, per block (min, max)
    blocks: Vec<Vec<(f32, f32)>>,
}

impl PeakCache {
    fn update(&mut self, buf: &AudioBuf, generation: u64) {
        if self.valid && self.generation == generation {
            return;
        }
        self.blocks = buf
            .channels
            .iter()
            .map(|c| c.chunks(BLOCK).map(|b| b.iter().fold((f32::MAX, f32::MIN), |(lo, hi), &s| (lo.min(s), hi.max(s)))).collect())
            .collect();
        self.generation = generation;
        self.valid = true;
    }

    fn minmax(&self, buf: &AudioBuf, ch: usize, a: usize, b: usize) -> Option<(f32, f32)> {
        let data = &buf.channels[ch];
        let b = b.min(data.len());
        if a >= b {
            return None;
        }
        let mut lo = f32::MAX;
        let mut hi = f32::MIN;
        if b - a < BLOCK * 2 {
            for &s in &data[a..b] {
                lo = lo.min(s);
                hi = hi.max(s);
            }
        } else {
            let ba = a.div_ceil(BLOCK);
            let bb = b / BLOCK;
            for &s in &data[a..ba * BLOCK] {
                lo = lo.min(s);
                hi = hi.max(s);
            }
            for &(l, h) in &self.blocks[ch][ba..bb] {
                lo = lo.min(l);
                hi = hi.max(h);
            }
            for &s in &data[bb * BLOCK..b] {
                lo = lo.min(s);
                hi = hi.max(s);
            }
        }
        Some((lo, hi))
    }
}

pub fn view(app: &mut App, ui: &mut Ui) {
    let full = ui.available_rect_before_wrap();
    let ruler_h = 20.0;
    let overview_h = 26.0;
    let ruler = Rect::from_min_size(full.min, vec2(full.width(), ruler_h));
    let overview = Rect::from_min_max(pos2(full.left(), full.bottom() - overview_h), full.max);
    let rect = Rect::from_min_max(pos2(full.left(), ruler.bottom()), pos2(full.right(), overview.top() - 4.0));
    ui.allocate_rect(full, Sense::hover());
    let painter = ui.painter_at(full);
    painter.rect_filled(full, 6.0, pal::bg_deep());

    let len = app.buf.len();
    if len == 0 {
        painter.text(
            rect.center(),
            egui::Align2::CENTER_CENTER,
            "Drop an audio file here  ·  Ctrl+O to open",
            egui::FontId::proportional(20.0),
            pal::text_dim(),
        );
        return;
    }
    app.peak_cache.update(&app.buf, app.generation);
    let w = rect.width().max(1.0) as f64;
    let fit_spp = len as f64 / w;
    // "fit" stays active (tracking window resizes) until the user zooms or pans
    if app.zoom_to_fit_next {
        app.spp = fit_spp.max(0.01);
        app.view_start = 0.0;
    }

    // ---------------- interaction
    let resp = ui.interact(rect, ui.scope_id().with("wave"), Sense::click_and_drag());
    let x2s = |app: &App, x: f32| -> f64 { app.view_start + (x - rect.left()) as f64 * app.spp };
    if resp.hovered() {
        let (scroll, zoom, mods) = ui.input(|i| (i.smooth_scroll_delta, i.zoom_delta(), i.modifiers));
        let mouse_x = resp.hover_pos().map(|p| p.x).unwrap_or(rect.center().x);
        let mut factor = 1.0f64;
        if zoom != 1.0 {
            factor /= zoom as f64;
        }
        if scroll.y != 0.0 && !mods.shift {
            factor *= (-scroll.y as f64 * 0.004).exp();
        }
        let pan = if mods.shift { scroll.y } else { 0.0 } + scroll.x;
        if factor != 1.0 || pan != 0.0 {
            app.zoom_to_fit_next = false;
        }
        if factor != 1.0 {
            let anchor = x2s(app, mouse_x);
            app.spp = (app.spp * factor).clamp(0.02, fit_spp.max(0.02) * 1.0);
            app.view_start = anchor - (mouse_x - rect.left()) as f64 * app.spp;
        }
        if pan != 0.0 {
            app.view_start -= pan as f64 * app.spp;
        }
    }
    if resp.dragged_by(egui::PointerButton::Secondary) || resp.dragged_by(egui::PointerButton::Middle) {
        app.zoom_to_fit_next = false;
        app.view_start -= resp.drag_delta().x as f64 * app.spp;
    }
    let max_start = (len as f64 - w * app.spp).max(0.0);
    app.view_start = app.view_start.clamp(0.0, max_start);

    let shift = ui.input(|i| i.modifiers.shift);
    if let Some(p) = resp.interact_pointer_pos() {
        let s = x2s(app, p.x).clamp(0.0, len as f64) as usize;
        if resp.drag_started_by(egui::PointerButton::Primary) {
            app.drag_anchor = Some(if shift { app.selection.map(|(a, _)| a).unwrap_or(app.cursor) } else { s });
        }
        if resp.dragged_by(egui::PointerButton::Primary) {
            if let Some(a) = app.drag_anchor {
                let (lo, hi) = (a.min(s), a.max(s));
                if ((hi - lo) as f64 / app.spp) > 2.0 {
                    app.selection = Some((lo, hi));
                }
            }
        }
    }
    if resp.drag_stopped() {
        app.drag_anchor = None;
    }
    if resp.clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            let s = x2s(app, p.x).clamp(0.0, len as f64) as usize;
            if shift {
                let a = app.selection.map(|(a, _)| a).unwrap_or(app.cursor);
                app.selection = Some((a.min(s), a.max(s)));
            } else {
                app.selection = None;
                app.cursor = s;
            }
        }
    }
    if resp.double_clicked() {
        app.selection = Some((0, len));
    }

    // follow playhead
    let playhead = app.player.as_ref().and_then(|p| p.position()).filter(|_| !app.preview_playing);
    if let Some(ph) = playhead {
        let view_end = app.view_start + w * app.spp;
        if app.follow_playhead && ((ph as f64) > view_end || (ph as f64) < app.view_start) {
            app.view_start = (ph as f64).min(max_start);
        }
    }

    let s2x = |s: f64| -> f32 { rect.left() + ((s - app.view_start) / app.spp) as f32 };

    // ---------------- ruler
    painter.rect_filled(ruler, 0.0, pal::bg());
    let sr = app.buf.sample_rate as f64;
    let secs_per_px = app.spp / sr;
    let nice = [0.0001, 0.0002, 0.0005, 0.001, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 30.0, 60.0];
    let step = nice.iter().copied().find(|s| s / secs_per_px >= 90.0).unwrap_or(120.0);
    let t0 = (app.view_start / sr / step).floor() * step;
    let mut t = t0;
    let view_end_t = (app.view_start + w * app.spp) / sr;
    while t <= view_end_t + step {
        let x = s2x(t * sr);
        if x >= rect.left() && x <= rect.right() {
            painter.line_segment([pos2(x, ruler.bottom() - 6.0), pos2(x, ruler.bottom())], Stroke::new(1.0, pal::text_dim()));
            painter.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(1.0, Color32::from_rgb(30, 32, 40)));
            let label = if step < 0.01 { format!("{:.4}s", t) } else if step < 1.0 { format!("{:.2}s", t) } else { format!("{:.0}s", t) };
            painter.text(pos2(x + 3.0, ruler.top() + 2.0), egui::Align2::LEFT_TOP, label, egui::FontId::monospace(10.0), pal::text_dim());
        }
        t += step;
    }

    // ---------------- selection & loop
    if let Some((a, b)) = app.selection {
        let r = Rect::from_min_max(pos2(s2x(a as f64).max(rect.left()), rect.top()), pos2(s2x(b as f64).min(rect.right()), rect.bottom()));
        if r.width() > 0.0 {
            painter.rect_filled(r, 0.0, pal::sel());
            painter.line_segment([r.left_top(), r.left_bottom()], Stroke::new(1.0, pal::accent()));
            painter.line_segment([r.right_top(), r.right_bottom()], Stroke::new(1.0, pal::accent()));
        }
    }
    if let Some((a, b)) = app.meta.loop_points {
        for (s, lbl) in [(a, "L"), (b, "R")] {
            let x = s2x(s as f64);
            if x >= rect.left() && x <= rect.right() {
                painter.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(1.5, pal::good()));
                painter.text(pos2(x + 2.0, rect.top() + 2.0), egui::Align2::LEFT_TOP, lbl, egui::FontId::monospace(11.0), pal::good());
            }
        }
    }

    // ---------------- waveform lanes
    let nch = app.buf.num_channels();
    let lane_h = rect.height() / nch as f32;
    for ch in 0..nch {
        let lane = Rect::from_min_size(pos2(rect.left(), rect.top() + lane_h * ch as f32), vec2(rect.width(), lane_h));
        let mid = lane.center().y;
        let amp = lane_h * 0.46;
        painter.line_segment([pos2(lane.left(), mid), pos2(lane.right(), mid)], Stroke::new(1.0, Color32::from_rgb(45, 48, 60)));
        if ch > 0 {
            painter.line_segment([lane.left_top(), lane.right_top()], Stroke::new(1.0, Color32::from_rgb(40, 42, 52)));
        }
        if app.spp > 1.5 {
            let cols = rect.width() as usize;
            let mut shapes = Vec::with_capacity(cols);
            for px in 0..cols {
                let a = (app.view_start + px as f64 * app.spp) as usize;
                let b = (app.view_start + (px + 1) as f64 * app.spp).ceil() as usize;
                if let Some((lo, hi)) = app.peak_cache.minmax(&app.buf, ch, a, b.max(a + 1)) {
                    let x = rect.left() + px as f32 + 0.5;
                    let y0 = mid - hi.clamp(-1.0, 1.0) * amp;
                    let y1 = (mid - lo.clamp(-1.0, 1.0) * amp).max(y0 + 1.0);
                    let sel = app.selection.map(|(s, e)| a >= s && a < e).unwrap_or(true);
                    shapes.push(egui::Shape::line_segment([pos2(x, y0), pos2(x, y1)], Stroke::new(1.0, if sel { pal::wave() } else { pal::wave_dim() })));
                }
            }
            painter.extend(shapes);
        } else {
            // sample-accurate line
            let data = &app.buf.channels[ch];
            let first = app.view_start.floor().max(0.0) as usize;
            let last = ((app.view_start + w * app.spp).ceil() as usize + 1).min(data.len());
            let pts: Vec<Pos2> = (first..last).map(|i| pos2(s2x(i as f64), mid - data[i].clamp(-1.0, 1.0) * amp)).collect();
            painter.add(egui::Shape::line(pts.clone(), Stroke::new(1.5, pal::wave())));
            if app.spp < 0.15 {
                for p in pts {
                    painter.circle_filled(p, 2.5, pal::wave());
                }
            }
        }
    }

    // ---------------- drum onsets
    if app.drums.onsets_gen == app.generation {
        for (i, &o) in app.drums.onsets.iter().enumerate() {
            let x = s2x(o as f64);
            if x >= rect.left() && x <= rect.right() {
                painter.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(1.0, pal::warn()));
                painter.text(pos2(x + 2.0, rect.bottom() - 14.0), egui::Align2::LEFT_TOP, format!("{}", i + 1), egui::FontId::monospace(10.0), pal::warn());
            }
        }
    }

    // ---------------- pitch contour
    if app.tune.show_contour {
        if let (Some(a), Some((range, generation))) = (&app.tune.analysis, app.tune.analysis_key) {
            if generation == app.generation {
                let off = range.map(|r| r.0).unwrap_or(0) as f64;
                let a4 = app.tune.settings.a4;
                let midis: Vec<Option<f64>> = a.track.frames.iter().map(|f| f.hz.map(|h| crate::dsp::notes::hz_to_midi(h as f64, a4))).collect();
                let voiced: Vec<f64> = midis.iter().flatten().copied().collect();
                if !voiced.is_empty() {
                    let target_m = a.target_hz.map(|h| crate::dsp::notes::hz_to_midi(h, a4));
                    let mut lo = voiced.iter().cloned().fold(f64::MAX, f64::min);
                    let mut hi = voiced.iter().cloned().fold(f64::MIN, f64::max);
                    if let Some(t) = target_m {
                        lo = lo.min(t);
                        hi = hi.max(t);
                    }
                    lo = lo.floor() - 1.0;
                    hi = hi.ceil() + 1.0;
                    let span = (hi - lo).max(3.0);
                    let my = |m: f64| rect.bottom() - 8.0 - ((m - lo) / span) as f32 * (rect.height() - 16.0);
                    // semitone grid labels
                    let step = if span > 24.0 { 12 } else if span > 10.0 { 2 } else { 1 };
                    let mut m = lo.ceil() as i32;
                    while (m as f64) <= hi {
                        if m.rem_euclid(step) == 0 {
                            let y = my(m as f64);
                            painter.line_segment([pos2(rect.left(), y), pos2(rect.left() + 6.0, y)], Stroke::new(1.0, pal::contour().gamma_multiply(0.5)));
                            painter.text(pos2(rect.left() + 8.0, y), egui::Align2::LEFT_CENTER, app.convention.midi_to_name(m), egui::FontId::monospace(10.0), pal::contour().gamma_multiply(0.7));
                        }
                        m += 1;
                    }
                    if let Some(t) = target_m {
                        let y = my(t);
                        let mut x = rect.left();
                        while x < rect.right() {
                            painter.line_segment([pos2(x, y), pos2((x + 8.0).min(rect.right()), y)], Stroke::new(1.5, pal::target()));
                            x += 14.0;
                        }
                        painter.text(pos2(rect.right() - 4.0, y - 2.0), egui::Align2::RIGHT_BOTTOM, format!("target {}", app.convention.midi_to_name(t.round() as i32)), egui::FontId::proportional(11.0), pal::target());
                    }
                    let mut seg: Vec<Pos2> = Vec::new();
                    for (f, m) in a.track.frames.iter().zip(&midis) {
                        match m {
                            Some(m) => seg.push(pos2(s2x(off + f.pos as f64), my(*m))),
                            None => {
                                if seg.len() > 1 {
                                    painter.add(egui::Shape::line(std::mem::take(&mut seg), Stroke::new(2.0, pal::contour())));
                                }
                                seg.clear();
                            }
                        }
                    }
                    if seg.len() > 1 {
                        painter.add(egui::Shape::line(seg, Stroke::new(2.0, pal::contour())));
                    }
                }
            }
        }
    }

    // ---------------- cursor & playhead
    let cx = s2x(app.cursor as f64);
    if cx >= rect.left() && cx <= rect.right() {
        painter.line_segment([pos2(cx, rect.top()), pos2(cx, rect.bottom())], Stroke::new(1.0, Color32::WHITE.gamma_multiply(0.6)));
    }
    if let Some(ph) = playhead {
        let x = s2x(ph as f64);
        if x >= rect.left() && x <= rect.right() {
            painter.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(2.0, pal::playhead()));
        }
    }

    // hover readout
    if let Some(p) = resp.hover_pos() {
        let s = x2s(app, p.x).clamp(0.0, len as f64);
        painter.text(
            pos2(rect.right() - 6.0, rect.top() + 4.0),
            egui::Align2::RIGHT_TOP,
            format!("{:.4} s  ·  sample {}", s / sr, s as usize),
            egui::FontId::monospace(11.0),
            pal::text_dim(),
        );
    }

    // ---------------- overview
    painter.rect_filled(overview, 4.0, pal::bg());
    let ow = overview.width() as usize;
    let mono_ch = 0;
    let mut shapes = Vec::new();
    for px in 0..ow {
        let a = px * len / ow.max(1);
        let b = ((px + 1) * len / ow.max(1)).max(a + 1);
        if let Some((lo, hi)) = app.peak_cache.minmax(&app.buf, mono_ch, a, b) {
            let mid = overview.center().y;
            let amp = overview.height() * 0.45;
            let x = overview.left() + px as f32 + 0.5;
            shapes.push(egui::Shape::line_segment([pos2(x, mid - hi.clamp(-1.0, 1.0) * amp), pos2(x, mid - lo.clamp(-1.0, 1.0) * amp + 1.0)], Stroke::new(1.0, pal::wave_dim())));
        }
    }
    painter.extend(shapes);
    let vx0 = overview.left() + (app.view_start / len as f64) as f32 * overview.width();
    let vx1 = overview.left() + ((app.view_start + w * app.spp) / len as f64).min(1.0) as f32 * overview.width();
    painter.rect_stroke(Rect::from_min_max(pos2(vx0, overview.top()), pos2(vx1.max(vx0 + 2.0), overview.bottom())), 2.0, Stroke::new(1.5, pal::accent()), egui::StrokeKind::Inside);
    let oresp = ui.interact(overview, ui.scope_id().with("overview"), Sense::click_and_drag());
    if let Some(p) = oresp.interact_pointer_pos() {
        if oresp.clicked() || oresp.dragged() {
            let frac = ((p.x - overview.left()) / overview.width()).clamp(0.0, 1.0) as f64;
            app.zoom_to_fit_next = false;
            app.view_start = (frac * len as f64 - w * app.spp / 2.0).clamp(0.0, max_start);
        }
    }
}
