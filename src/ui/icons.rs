//! Small icons drawn with lines (the UI font has none), and buttons made of them.

use super::theme::*;
use super::HintExt;
use egui::{pos2, vec2, Color32, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, Ui};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    Eye,
    EyeOff,
    Lock,
    Unlock,
    Solo,
    Bin,
    Copy,
    Reset,
    Prev,
    Next,
    Arrow,
    Ripple,
    Roll,
    Slip,
    Slide,
    Razor,
    Split,
    Move,
    Turn,
    Scale,
    Camera,
    World,
    Cube,
    Ball,
    Cylinder,
    Ring,
    Shape,
    Light,
    Text,
    Screen,
    Picture,
    Group,
    Grid,
    Effects,
    Focus,
    /// Thin and tall rows.
    RowsThin,
    RowsTall,
    /// Small and big mountains: more or less time in view.
    ZoomOut,
    ZoomIn,
    Play,
    Stop,
    Speaker,
}

type Line = &'static [(f32, f32)];

impl Icon {
    /// Lines and circles (middle, radius) on a 16 x 16 field.
    fn parts(self) -> (&'static [Line], &'static [(f32, f32, f32)]) {
        use Icon::*;
        const EYE: Line = &[(1.5, 8.0), (4.5, 4.8), (8.0, 3.8), (11.5, 4.8), (14.5, 8.0), (11.5, 11.2), (8.0, 12.2), (4.5, 11.2), (1.5, 8.0)];
        const BODY: Line = &[(3.5, 7.5), (12.5, 7.5), (12.5, 13.5), (3.5, 13.5), (3.5, 7.5)];
        const FRAME: Line = &[(2.0, 3.5), (14.0, 3.5), (14.0, 12.5), (2.0, 12.5), (2.0, 3.5)];
        match self {
            Eye => (&[EYE], &[(8.0, 8.0, 2.0)]),
            EyeOff => (&[EYE, &[(2.5, 13.5), (13.5, 2.5)]], &[]),
            Lock => (&[BODY, &[(5.5, 7.5), (5.5, 4.5), (7.0, 2.8), (9.0, 2.8), (10.5, 4.5), (10.5, 7.5)], &[(8.0, 9.5), (8.0, 11.5)]], &[]),
            Unlock => (&[BODY, &[(5.5, 7.5), (5.5, 4.0), (7.0, 2.3), (9.0, 2.3), (10.5, 4.0)]], &[]),
            Solo => (&[&[(11.5, 4.5), (9.8, 3.0), (6.4, 3.0), (4.8, 4.6), (4.8, 6.2), (6.2, 7.6), (9.8, 8.4), (11.4, 9.8), (11.4, 11.6), (9.8, 13.0), (6.2, 13.0), (4.4, 11.5)]], &[]),
            Bin => (&[&[(2.5, 4.5), (13.5, 4.5)], &[(6.0, 4.5), (6.0, 2.5), (10.0, 2.5), (10.0, 4.5)], &[(4.0, 4.5), (4.8, 13.5), (11.2, 13.5), (12.0, 4.5)]], &[]),
            Copy => (&[&[(5.5, 5.5), (13.5, 5.5), (13.5, 13.5), (5.5, 13.5), (5.5, 5.5)], &[(10.5, 5.5), (10.5, 2.5), (2.5, 2.5), (2.5, 10.5), (5.5, 10.5)]], &[]),
            Reset => (&[&[(4.0, 5.0), (6.0, 3.4), (8.6, 3.0), (11.2, 4.2), (12.8, 6.6), (12.6, 9.6), (10.8, 12.0), (8.0, 13.0), (5.2, 12.0), (3.6, 10.0)], &[(3.6, 2.0), (3.8, 5.4), (7.2, 5.2)]], &[]),
            Prev => (&[&[(10.0, 3.5), (5.5, 8.0), (10.0, 12.5)]], &[]),
            Next => (&[&[(6.0, 3.5), (10.5, 8.0), (6.0, 12.5)]], &[]),
            Arrow => (&[&[(4.0, 2.0), (4.0, 13.0), (7.0, 10.2), (9.0, 14.2), (10.8, 13.3), (8.8, 9.5), (12.6, 9.2), (4.0, 2.0)]], &[]),
            Ripple => (&[&[(4.0, 3.0), (4.0, 13.0)], &[(6.5, 8.0), (13.5, 8.0)], &[(10.5, 5.0), (13.5, 8.0), (10.5, 11.0)]], &[]),
            Roll => (&[&[(8.0, 2.5), (8.0, 13.5)], &[(5.5, 5.5), (2.5, 8.0), (5.5, 10.5)], &[(10.5, 5.5), (13.5, 8.0), (10.5, 10.5)]], &[]),
            Slip => (&[&[(2.0, 3.0), (2.0, 13.0)], &[(14.0, 3.0), (14.0, 13.0)], &[(4.5, 8.0), (11.5, 8.0)], &[(6.5, 6.0), (4.5, 8.0), (6.5, 10.0)], &[(9.5, 6.0), (11.5, 8.0), (9.5, 10.0)]], &[]),
            Slide => (&[&[(5.0, 4.0), (11.0, 4.0), (11.0, 12.0), (5.0, 12.0), (5.0, 4.0)], &[(3.0, 6.0), (1.2, 8.0), (3.0, 10.0)], &[(13.0, 6.0), (14.8, 8.0), (13.0, 10.0)]], &[]),
            Razor => (&[&[(3.0, 10.0), (10.0, 3.0), (13.0, 6.0), (6.0, 13.0), (3.0, 10.0)], &[(6.5, 9.5), (9.5, 6.5)]], &[]),
            Split => (&[&[(8.0, 1.5), (8.0, 14.5)], &[(6.0, 4.5), (2.0, 4.5), (2.0, 11.5), (6.0, 11.5)], &[(10.0, 4.5), (14.0, 4.5), (14.0, 11.5), (10.0, 11.5)]], &[]),
            Move => (&[&[(8.0, 1.5), (8.0, 14.5)], &[(1.5, 8.0), (14.5, 8.0)], &[(6.2, 3.3), (8.0, 1.5), (9.8, 3.3)], &[(6.2, 12.7), (8.0, 14.5), (9.8, 12.7)], &[(3.3, 6.2), (1.5, 8.0), (3.3, 9.8)], &[(12.7, 6.2), (14.5, 8.0), (12.7, 9.8)]], &[]),
            Turn => (&[&[(12.8, 5.4), (10.6, 3.4), (7.6, 2.8), (4.6, 4.2), (2.9, 7.0), (3.3, 10.2), (5.4, 12.6), (8.6, 13.3), (11.6, 12.0), (13.2, 9.2)], &[(13.4, 2.2), (13.0, 5.6), (9.6, 5.4)]], &[]),
            Scale => (&[&[(2.5, 8.5), (7.5, 8.5), (7.5, 13.5), (2.5, 13.5), (2.5, 8.5)], &[(8.5, 7.5), (13.5, 2.5)], &[(9.8, 2.5), (13.5, 2.5), (13.5, 6.2)]], &[]),
            Camera => (&[&[(1.5, 4.5), (10.0, 4.5), (10.0, 11.5), (1.5, 11.5), (1.5, 4.5)], &[(10.0, 7.2), (14.5, 4.8), (14.5, 11.2), (10.0, 8.8)]], &[]),
            World => (&[&[(1.8, 8.0), (14.2, 8.0)], &[(8.0, 1.8), (5.4, 5.0), (5.4, 11.0), (8.0, 14.2), (10.6, 11.0), (10.6, 5.0), (8.0, 1.8)]], &[(8.0, 8.0, 6.2)]),
            Cube => (&[&[(8.0, 1.8), (13.6, 4.8), (13.6, 11.2), (8.0, 14.2), (2.4, 11.2), (2.4, 4.8), (8.0, 1.8)], &[(2.4, 4.8), (8.0, 7.9), (13.6, 4.8)], &[(8.0, 7.9), (8.0, 14.2)]], &[]),
            Ball => (&[&[(2.2, 9.0), (5.0, 10.6), (8.0, 11.0), (11.0, 10.6), (13.8, 9.0)]], &[(8.0, 8.0, 6.0)]),
            Cylinder => (&[&[(3.5, 4.0), (5.5, 2.8), (10.5, 2.8), (12.5, 4.0), (10.5, 5.2), (5.5, 5.2), (3.5, 4.0), (3.5, 12.0), (5.5, 13.4), (10.5, 13.4), (12.5, 12.0), (12.5, 4.0)]], &[]),
            Ring => (&[], &[(8.0, 8.0, 6.2), (8.0, 8.0, 3.4)]),
            Shape => (&[&[(8.0, 2.0), (14.0, 6.6), (11.6, 13.6), (4.4, 13.6), (2.0, 6.6), (8.0, 2.0)]], &[(8.0, 2.0, 1.2), (14.0, 6.6, 1.2), (11.6, 13.6, 1.2), (4.4, 13.6, 1.2), (2.0, 6.6, 1.2)]),
            Light => (&[&[(6.2, 10.4), (6.2, 12.4), (9.8, 12.4), (9.8, 10.4)], &[(7.0, 14.2), (9.0, 14.2)]], &[(8.0, 6.6, 4.2)]),
            Text => (&[&[(3.5, 5.0), (3.5, 3.0), (12.5, 3.0), (12.5, 5.0)], &[(8.0, 3.0), (8.0, 13.0)], &[(6.0, 13.0), (10.0, 13.0)]], &[]),
            Screen => (&[FRAME, &[(6.5, 5.8), (6.5, 10.2), (10.2, 8.0), (6.5, 5.8)]], &[]),
            Picture => (&[FRAME, &[(2.0, 11.0), (5.6, 7.6), (8.6, 10.4), (10.6, 8.8), (14.0, 11.4)]], &[(10.8, 6.2, 1.1)]),
            Group => (&[&[(1.8, 12.8), (1.8, 3.6), (6.2, 3.6), (7.6, 5.4), (14.2, 5.4), (14.2, 12.8), (1.8, 12.8)]], &[]),
            Grid => (&[&[(2.5, 2.5), (13.5, 2.5), (13.5, 13.5), (2.5, 13.5), (2.5, 2.5)], &[(6.2, 2.5), (6.2, 13.5)], &[(9.8, 2.5), (9.8, 13.5)], &[(2.5, 6.2), (13.5, 6.2)], &[(2.5, 9.8), (13.5, 9.8)]], &[]),
            Effects => (&[&[(6.5, 2.5), (7.8, 6.2), (11.5, 7.5), (7.8, 8.8), (6.5, 12.5), (5.2, 8.8), (1.5, 7.5), (5.2, 6.2), (6.5, 2.5)], &[(12.2, 10.2), (12.2, 14.2)], &[(10.2, 12.2), (14.2, 12.2)]], &[]),
            Focus => (&[&[(2.0, 5.5), (2.0, 2.0), (5.5, 2.0)], &[(10.5, 2.0), (14.0, 2.0), (14.0, 5.5)], &[(14.0, 10.5), (14.0, 14.0), (10.5, 14.0)], &[(5.5, 14.0), (2.0, 14.0), (2.0, 10.5)]], &[(8.0, 8.0, 1.8)]),
            RowsThin => (&[&[(2.5, 5.0), (13.5, 5.0)], &[(2.5, 8.0), (13.5, 8.0)], &[(2.5, 11.0), (13.5, 11.0)]], &[]),
            RowsTall => (&[&[(2.5, 2.0), (13.5, 2.0)], &[(2.5, 8.0), (13.5, 8.0)], &[(2.5, 14.0), (13.5, 14.0)]], &[]),
            ZoomOut => (&[&[(4.5, 11.5), (8.0, 7.0), (11.5, 11.5), (4.5, 11.5)]], &[]),
            ZoomIn => (&[&[(1.0, 13.0), (6.0, 5.0), (8.6, 9.2), (10.2, 7.0), (15.0, 13.0), (1.0, 13.0)]], &[]),
            Play => (&[&[(4.5, 2.8), (13.0, 8.0), (4.5, 13.2), (4.5, 2.8)]], &[]),
            Stop => (&[&[(3.8, 3.8), (12.2, 3.8), (12.2, 12.2), (3.8, 12.2), (3.8, 3.8)]], &[]),
            Speaker => (&[&[(2.0, 6.0), (4.8, 6.0), (8.5, 2.8), (8.5, 13.2), (4.8, 10.0), (2.0, 10.0), (2.0, 6.0)], &[(10.6, 5.6), (11.6, 8.0), (10.6, 10.4)], &[(12.6, 3.6), (14.4, 8.0), (12.6, 12.4)]], &[]),
        }
    }

    /// Drawn in the middle of `r`, `size` points across.
    pub fn paint(self, p: &egui::Painter, r: Rect, size: f32, col: Color32) {
        let k = size / 16.0;
        let at = |(x, y): (f32, f32)| -> Pos2 { r.center() + vec2(x - 8.0, y - 8.0) * k };
        let pen = Stroke::new(lw(1.2), col);
        let (lines, rings) = self.parts();
        for l in lines {
            p.add(Shape::line(l.iter().map(|q| at(*q)).collect(), pen));
        }
        for (x, y, rad) in rings {
            p.circle_stroke(at((*x, *y)), rad * k, pen);
        }
    }
}

/// A square button with an icon; lit when `on`.
pub fn button(ui: &mut Ui, icon: Icon, on: bool, help: impl Into<egui::WidgetText> + Clone + ToString) -> Response {
    let s = ui.spacing().interact_size.y.max(20.0);
    let (r, resp) = ui.allocate_exact_size(vec2(s + 4.0, s), Sense::click());
    let live = ui.is_enabled();
    let fill = if on { pal::accent() } else if resp.hovered() && live { pal::bg_raised() } else { pal::bg_raised().gamma_multiply(0.55) };
    ui.painter().rect_filled(r, cr(4.0), fill);
    let col = if on { super::color::polarity_text(fill) } else { pal::text() };
    icon.paint(ui.painter(), r, 15.0, if live { col } else { col.gamma_multiply(0.35) });
    resp.hint(help.to_string())
}

/// A small switch in a list row at `r`: bright in `col` when on, faint when off.
pub fn toggle(ui: &Ui, r: Rect, id: egui::Id, icon: Icon, on: bool, col: Color32, help: &str) -> Response {
    let resp = ui.interact(r, id, Sense::click());
    if resp.hovered() {
        ui.painter().rect_filled(r.shrink(1.0), cr(3.0), pal::bg_raised());
    }
    icon.paint(ui.painter(), r, 14.0, if on { col } else { pal::text_dim().gamma_multiply(if resp.hovered() { 1.0 } else { 0.5 }) });
    resp.hint(help)
}

/// The triangle that folds something away.
pub fn fold(p: &egui::Painter, r: Rect, open: bool, col: Color32) {
    let (m, k) = (r.center(), 3.6);
    let v = if open { vec![m + vec2(-k, -k * 0.6), m + vec2(k, -k * 0.6), m + vec2(0.0, k * 0.8)] } else { vec![m + vec2(-k * 0.6, -k), m + vec2(k * 0.8, 0.0), m + vec2(-k * 0.6, k)] };
    p.add(Shape::convex_polygon(v, col, Stroke::NONE));
}

/// A part of a settings panel under a bar that folds it.
pub fn section(ui: &mut Ui, id: &str, icon: Icon, title: &str, open: bool, body: impl FnOnce(&mut Ui)) {
    let sid = ui.scope_id().with(("section", id));
    let mut st = egui::collapsing_header::CollapsingState::load_with_default_open(ui.ctx(), sid, open);
    ui.add_space(3.0);
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click());
    if resp.clicked() {
        st.toggle(ui);
    }
    let p = ui.painter();
    p.rect(r, cr(3.0), if resp.hovered() { pal::bg_raised() } else { pal::header() }, Stroke::NONE, StrokeKind::Inside);
    fold(p, Rect::from_min_size(r.min, vec2(18.0, r.height())), st.is_open(), pal::text_dim());
    icon.paint(p, Rect::from_min_size(r.min + vec2(18.0, 0.0), vec2(18.0, r.height())), 13.0, pal::accent());
    p.text(pos2(r.left() + 40.0, r.center().y), egui::Align2::LEFT_CENTER, title, fid(12.0), pal::text());
    st.show_body_unindented(ui, |ui| {
        ui.add_space(3.0);
        body(ui);
        ui.add_space(3.0);
    });
}
