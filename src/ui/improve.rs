//! The Improve tab: the sound measured, every step set from that, and all of it open to change.
//! What is drawn and heard is a render in the background; Apply puts it into the sample.

use super::theme::*;
use super::widgets::{card, label_leaving, reset_button_to};
use super::HintExt as _;
use crate::app::App;
use crate::audio::AudioBuf;
use crate::dsp::effects::PK;
use crate::improve::measure::band_hz;
use crate::improve::studio::{Range, Studio};
use crate::improve::{Kind, Plan, Step, BANDS_SHOWN, COUNT, END, PARAMS, START, TRIM};
use crate::ui::curves::{plot, Axes, FREQ_GRID};
use egui::{pos2, vec2, RichText, Sense, Stroke, Ui};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Act {
    Play,
    PlayOriginal,
    Apply,
}

pub fn panel(app: &mut App, ui: &mut Ui) {
    let (buf, generation, range) = (app.buf.clone(), app.generation, app.selection);
    let act = show(ui, &mut app.improve, &buf, generation, range);
    if app.improve.is_current() {
        // the A key switches between this and the original
        if let Some(o) = &app.improve.output {
            if app.preview.as_ref().is_none_or(|p| !Arc::ptr_eq(p, &o.buf)) {
                app.preview = Some(o.buf.clone());
                app.preview_label = "Improve".into();
            }
        }
    }
    match act {
        Some(Act::Play) => app.play_preview(),
        Some(Act::PlayOriginal) => {
            app.preview_playing = false;
            if let Some(i) = &app.improve.input {
                let b = i.buf.clone();
                let n = b.len();
                app.play_buffer(b, 0, n, 1.0, app.loop_play);
            }
        }
        Some(Act::Apply) => app.apply_improved(),
        None => {}
    }
}

/// The tab, without the app around it.
pub fn show(ui: &mut Ui, st: &mut Studio, buf: &Arc<AudioBuf>, generation: u64, range: Range) -> Option<Act> {
    let held = ui.input(|i| i.pointer.any_down());
    if let Some(Some(p)) = super::dialog::take(&mut st.picking, ui.ctx()) {
        st.load_reference(p);
    }
    let mut act = None;
    st.tick(buf, generation, range, held);
    if st.play_next && !held && st.is_current() && !st.busy() {
        st.play_next = false;
        act = st.hear.then_some(Act::Play);
    }
    if st.busy() || st.search.is_some() || (st.play_next && held) {
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(30));
    }
    if buf.is_empty() {
        ui.label("Open a sound: it is measured, cleaned and made to hit harder by itself, and every setting can be changed.");
        return act;
    }
    if st.applied == Some(generation) {
        ui.add_space(4.0);
        card(ui, |ui| {
            ui.label("Applied. Undo brings the sound from before back.");
            if ui.button("Improve it again").hint("Measure the sound as it is now and start over from it").clicked() {
                st.again();
            }
        });
        return act;
    }
    let before = st.settings.clone();
    top(ui, st);
    let plan = st.plan();
    if let Some(p) = &plan {
        pictures(ui, st, p);
        ui.horizontal_wrapped(|ui| {
            let ready = st.is_current();
            if ui.add_enabled(ready, egui::Button::new(RichText::new("Play").size(ts(15.0))).min_size(vec2(64.0, 28.0))).hint("Hear the improved sound").clicked() {
                act = Some(Act::Play);
            }
            if ui.add(egui::Button::new("Original").min_size(vec2(64.0, 28.0))).hint("Hear the sound as it was. The A key switches between the two").clicked() {
                act = Some(Act::PlayOriginal);
            }
            let text = RichText::new("Apply").size(ts(15.0)).color(super::color::polarity_text(pal::apply()));
            if ui.add_enabled(ready, egui::Button::new(text).fill(pal::apply()).min_size(vec2(84.0, 28.0))).hint("Put it into the sample (Undo brings the old one back)").clicked() {
                act = Some(Act::Apply);
            }
            ui.checkbox(&mut st.hear, "Play changes").hint("Play the result after every change");
            if st.busy() {
                ui.spinner();
            }
        });
    }
    if let Some(n) = &st.note {
        ui.label(RichText::new(n).small().color(pal::text_dim()));
    }
    if let Some(p) = &plan {
        ui.add_space(4.0);
        for (k, s) in Step::ALL.into_iter().enumerate() {
            step(ui, st, p, k, s);
        }
    } else if st.busy() {
        ui.spinner();
    }
    if st.settings != before {
        st.play_next = true;
        st.search = None;
        ui.ctx().request_repaint();
    }
    act
}

/// Type, amount, presets, reference and the search.
fn top(ui: &mut Ui, st: &mut Studio) {
    let guess = st.input.as_ref().map(|i| Kind::guess(&i.report));
    ui.horizontal(|ui| {
        ui.label("Type");
        let auto = guess.map_or("Auto".to_string(), |k| format!("Auto ({})", k.label()));
        let now = st.settings.kind.map_or(auto.clone(), |k| k.label().to_string());
        egui::ComboBox::from_id_salt("improve_kind").selected_text(now).width(150.0).show_ui(ui, |ui| {
            ui.selectable_value(&mut st.settings.kind, None, auto);
            for k in Kind::ALL {
                ui.selectable_value(&mut st.settings.kind, Some(k), k.label());
            }
        });
        ui.spacing_mut().slider_width = (ui.available_width() - 110.0).clamp(40.0, 220.0);
        ui.add(egui::Slider::new(&mut st.settings.amount, 0.0..=100.0).fixed_decimals(0).suffix(" %"))
            .hint("How far the automatic settings go: low only cleans, 70 % is clean and punchy, 100 % pushes toward a finished sound. Values you set yourself stay as they are");
    });
    ui.horizontal_wrapped(|ui| {
        ui.menu_button("Presets", |ui| presets(ui, st)).response.hint("Built-in and your own settings, for any sound");
        if ui.add_enabled(!st.settings.own.is_empty(), egui::Button::new("Reset to auto")).hint("Let go of every value set by hand").clicked() {
            st.settings.own.clear();
        }
        let name = st.reference.as_ref().map(|r| r.name.clone());
        let can = st.picking.is_none() && st.loading.is_none();
        let short: String = name.as_deref().unwrap_or("Reference…").chars().take(22).collect();
        if ui.add_enabled(can, egui::Button::new(short).selected(name.is_some())).hint("Pick a sound to go toward instead of what is usual for the type. Only its balance and its envelope are used, never its audio").clicked() {
            st.picking = Some(super::dialog::pick_file(super::dialog::new().add_filter("Audio / video", &["wav", "wave", "aif", "aiff", "flac", "mp3", "ogg", "oga", "m4a", "mp4", "caf", "mkv", "webm"])));
        }
        if name.is_some() && ui.small_button("×").hint("Go toward what is usual for the type again").clicked() {
            st.reference = None;
            st.play_next = true;
        }
        if let Some(s) = &st.search {
            ui.add(egui::ProgressBar::new(s.fraction()).desired_width(80.0));
            if ui.button("Stop").clicked() {
                st.search = None;
            }
        } else {
            let ok = st.can_search() && st.input.is_some();
            let tip = if ok { "Try a few hundred small changes of Harshness, Tone, Shape, Punch, Warmth and Push, and keep the ones that come closest to the reference (or to what is usual for the type). The result lands in the controls below" } else { "Voices and effects have no usual shape: pick a reference first" };
            if ui.add_enabled(ok, egui::Button::new("Find best match")).hint(tip).clicked() {
                st.note = None;
                st.start_search();
            }
        }
    });
}

fn presets(ui: &mut Ui, st: &mut Studio) {
    use crate::presets as pr;
    let all = pr::improvers();
    for p in &all {
        ui.horizontal(|ui| {
            if ui.button(&p.name).clicked() {
                st.settings = pr::apply_improver(&st.settings, p);
                st.play_next = true;
                ui.close();
            }
            if p.user && ui.small_button("×").hint("Delete this preset").clicked() {
                if let Err(e) = pr::delete_improver(&p.name) {
                    st.note = Some(format!("Couldn't delete it: {e:#}"));
                }
            }
        });
    }
    ui.separator();
    ui.horizontal(|ui| {
        ui.add(egui::TextEdit::singleline(&mut st.preset_name).hint_text("Name").desired_width(120.0));
        if ui.add_enabled(!st.preset_name.trim().is_empty(), egui::Button::new("Save")).hint("Keep the type, the amount and the values set by hand").clicked() {
            st.note = Some(match pr::save_improver(&st.preset_name, &st.settings) {
                Ok(()) => format!("Saved \"{}\"", st.preset_name.trim()),
                Err(e) => format!("Couldn't save it: {e:#}"),
            });
            st.preset_name.clear();
            ui.close();
        }
    });
}

/// The loudest sample behind each of `w` columns, kept until the sound or the width changes.
fn peaks(ui: &Ui, id: &str, buf: &Arc<AudioBuf>, w: usize) -> Arc<Vec<f32>> {
    type Kept = (usize, usize, Arc<Vec<f32>>);
    let id = egui::Id::NULL.with(("improve_peaks", id));
    let key = Arc::as_ptr(buf) as usize;
    if let Some((k, n, v)) = ui.data(|d| d.get_temp::<Kept>(id)) {
        if k == key && n == w {
            return v;
        }
    }
    let n = buf.len();
    let v: Vec<f32> = (0..w).map(|c| (c * n / w, ((c + 1) * n / w).max(c * n / w + 1).min(n))).map(|(a, b)| buf.channels.iter().flat_map(|c| &c[a.min(b)..b]).fold(0.0f32, |m, s| m.max(s.abs()))).collect();
    let v = Arc::new(v);
    ui.data_mut(|d| d.insert_temp::<Kept>(id, (key, w, v.clone())));
    v
}

/// Before and after: the waveform (with the ends to drag) and the balance.
fn pictures(ui: &mut Ui, st: &mut Studio, p: &Plan) {
    let Some(i) = &st.input else { return };
    let (n, sr) = (i.buf.len().max(1), i.buf.sample_rate);
    let w = ui.available_width();
    let (r, resp) = ui.allocate_exact_size(vec2(w, 78.0), Sense::click_and_drag());
    let paint = ui.painter_at(r);
    paint.rect_filled(r, cr(4.0), pal::wave_back());
    let mid = r.center().y;
    let bar = |x: f32, v: f32, col| {
        let h = (v.min(1.0) * r.height() * 0.48).max(0.5);
        paint.line_segment([pos2(x, mid - h), pos2(x, mid + h)], Stroke::new(1.0, col));
    };
    let old = peaks(ui, "in", &i.buf, w.max(1.0) as usize);
    for (c, v) in old.iter().enumerate() {
        bar(r.left() + c as f32, *v, pal::text_dim().gamma_multiply(0.45));
    }
    let x_of = |s: usize| r.left() + s as f32 / n as f32 * r.width();
    if let Some(o) = &st.output {
        let (a, b) = (x_of(o.cut.0), x_of(o.cut.1));
        let new = peaks(ui, "out", &o.buf, (b - a).max(1.0) as usize);
        for (c, v) in new.iter().enumerate() {
            bar(a + c as f32, *v, pal::accent().gamma_multiply(0.75));
        }
    }
    let ends = crate::improve::cut(p, n, sr);
    let xs = [x_of(ends.0), x_of(ends.1)];
    let id = resp.id.with("end");
    if resp.drag_started() {
        let at = ui.input(|i| i.pointer.press_origin()).map_or(r.left(), |p| p.x);
        let near = if (at - xs[0]).abs() <= (at - xs[1]).abs() { 0usize } else { 1 };
        ui.data_mut(|d| d.insert_temp(id, near));
    }
    if resp.dragged() {
        if let (Some(k), Some(at)) = (ui.data(|d| d.get_temp::<usize>(id)), resp.interact_pointer_pos()) {
            let ms = ((at.x - r.left()) / r.width()).clamp(0.0, 1.0) * n as f32 * 1000.0 / sr as f32;
            let (s, e) = (ends.0 as f32 * 1000.0 / sr as f32, ends.1 as f32 * 1000.0 / sr as f32);
            // (switching the step on keeps the other end where it shows)
            let (s, e) = if k == 0 { (ms.min(e - 2.0).max(0.0), e) } else { (s, ms.max(s + 2.0)) };
            st.settings.set(if k == 0 { START } else { END }, if k == 0 { s } else { e });
            if !p.on(TRIM) {
                st.settings.set(if k == 0 { END } else { START }, if k == 0 { e } else { s });
                st.settings.set(TRIM, 1.0);
            }
        }
    }
    for (x, side) in [(xs[0].max(r.left() + 1.0), 1.0f32), (xs[1].min(r.right() - 1.0), -1.0)] {
        paint.line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(lw(1.5), pal::target()));
        paint.add(egui::Shape::convex_polygon(vec![pos2(x, r.top()), pos2(x + 7.0 * side, r.top()), pos2(x, r.top() + 8.0)], pal::target(), Stroke::NONE));
    }
    if resp.hovered() {
        ui.set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
    }
    resp.hint("Gray: the sound as it was, coloured: improved. Drag to move the start or the end");
    ui.add_space(3.0);
    let (r, resp) = ui.allocate_exact_size(vec2(w, 78.0), Sense::hover());
    let paint = ui.painter_at(r);
    paint.rect_filled(r, cr(4.0), pal::graph());
    let ax = Axes { x0: 30.0, x1: 16_000.0, y0: -60.0, y1: 0.0, log_x: true };
    for (f, l) in FREQ_GRID {
        let x = ax.pos(r, *f, 0.0).x;
        paint.line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(lw(1.0), pal::text_dim().gamma_multiply(0.18)));
        paint.text(pos2(x + 2.0, r.bottom() - 1.0), egui::Align2::LEFT_BOTTOM, *l, fid(9.0), pal::text_dim());
    }
    let line = |c: &[f32; BANDS_SHOWN]| -> Vec<(f64, f64)> { c.iter().enumerate().map(|(i, v)| (band_hz(i) as f64, *v as f64)).collect() };
    let to = st.reference.as_ref().map_or(p.kind.usual(), |r| &r.shape);
    plot(&paint, r, &ax, &line(&to.curve), pal::target().gamma_multiply(0.55), lw(1.0));
    plot(&paint, r, &ax, &line(&i.report.shape.curve), pal::text_dim(), lw(1.2));
    if let Some(o) = &st.output {
        plot(&paint, r, &ax, &line(&o.shape.curve), pal::accent(), lw(2.0));
    }
    let aim = if st.reference.is_some() { "reference" } else { "usual" };
    let mut x = r.left() + 5.0;
    for (t, c) in [("before", pal::text_dim()), ("after", pal::accent()), (aim, pal::target())] {
        x = paint.text(pos2(x, r.top() + 3.0), egui::Align2::LEFT_TOP, t, fid(10.0), c).right() + 8.0;
    }
    resp.hint("Lows on the left, highs on the right: the sound before and after, and what it goes toward");
    ui.add_space(3.0);
}

fn step(ui: &mut Ui, st: &mut Studio, p: &Plan, k: usize, s: Step) {
    let (sw, main, more) = s.params();
    let max = |i: usize| if i == START || i == END { st.input.as_ref().map_or(PARAMS[i].1.max, |x| x.report.len as f32 * 1000.0 / x.report.sr as f32) } else { PARAMS[i].1.max };
    let limits: [f32; COUNT] = std::array::from_fn(max);
    card(ui, |ui| {
        ui.spacing_mut().item_spacing.y = 3.0;
        ui.horizontal(|ui| {
            let mut on = p.on(sw);
            let own = st.settings.is_own(sw);
            let name = RichText::new(s.name()).strong();
            let r = ui.scope(|ui| {
                ui.set_min_width(ts(104.0));
                ui.checkbox(&mut on, name.color(if own { pal::accent() } else { ui.visuals().text_color() }))
            });
            if r.inner.hint(s.hint()).changed() {
                st.settings.set(sw, on as u8 as f32);
                // a step switched on with nothing to do would seem broken
                if on && p.values[main] == 0.0 && PARAMS[main].1.min <= 0.0 && !st.settings.is_own(main) {
                    st.settings.set(main, start_at(main));
                }
            }
            ui.add_enabled_ui(on, |ui| value(ui, st, p, main, limits[main], 26.0));
            ui.add_space((ui.available_width() - 14.0).max(0.0));
            let (r, resp) = ui.allocate_exact_size(vec2(14.0, 16.0), Sense::click());
            super::icons::fold(ui.painter(), r, st.open[k], if resp.hovered() { pal::accent() } else { pal::text_dim() });
            if resp.hint("Finer settings").clicked() {
                st.open[k] = !st.open[k];
            }
        });
        label_leaving(ui, 0.0, egui::Label::new(RichText::new(&p.why[k]).small().color(pal::text_dim()))).hint(&p.why[k]);
        if st.open[k] {
            for i in more {
                ui.horizontal(|ui| {
                    ui.add_sized([ts(104.0), 18.0], egui::Label::new(RichText::new(PARAMS[*i].1.name).color(if st.settings.is_own(*i) { pal::accent() } else { pal::text_dim() })).truncate());
                    value(ui, st, p, *i, limits[*i], 26.0);
                });
            }
            if more.is_empty() {
                ui.label(RichText::new("Nothing more to set here.").small().color(pal::text_dim()));
            }
        }
    });
    ui.add_space(2.0);
}

/// A value to begin with when a step is switched on that had none.
fn start_at(i: usize) -> f32 {
    match PARAMS[i].1.kind {
        PK::Lin("dB") => 4.0,
        _ => 30.0,
    }
}

/// One slider, and the arrow back to the automatic value; `room` is left free on the right.
fn value(ui: &mut Ui, st: &mut Studio, p: &Plan, i: usize, max: f32, room: f32) {
    let d = &PARAMS[i].1;
    let (PK::Lin(unit) | PK::Log(unit)) = d.kind else { return };
    // (the slider rounds what it is given and calls that a change)
    let digits = if unit == "dB" { 10.0 } else { 1.0 };
    let shown = ((p.values[i] * digits).round() / digits).clamp(d.min.min(max), max);
    let mut v = shown;
    ui.spacing_mut().slider_width = (ui.available_width() - ts(74.0) - 24.0 - room).clamp(40.0, 420.0);
    let s = egui::Slider::new(&mut v, d.min.min(max)..=max).logarithmic(matches!(d.kind, PK::Log(_))).smallest_positive(0.5).suffix(format!(" {unit}")).max_decimals(if unit == "dB" { 1 } else { 0 });
    ui.add(s);
    if (v - shown).abs() > 0.01 {
        st.settings.set(i, v);
    }
    if reset_button_to(ui, st.settings.is_own(i), "Back to the automatic value").clicked() {
        st.settings.own.remove(PARAMS[i].0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::improve::tests::raw_hit;

    fn run(ctx: &egui::Context, st: &mut Studio, buf: &Arc<AudioBuf>, size: egui::Vec2, events: Vec<egui::Event>) -> (Option<Act>, egui::FullOutput) {
        let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, size)), events, ..Default::default() };
        let mut act = None;
        let out = ctx.run_ui(input, |ui| {
            egui::CentralPanel::default().show(ui, |ui| {
                act = show(ui, st, buf, 1, None);
                assert!(ui.min_rect().width() <= size.x + 1.0, "too wide: {}", ui.min_rect().width());
            });
        });
        (act, out)
    }

    fn settle(ctx: &egui::Context, st: &mut Studio, buf: &Arc<AudioBuf>, size: egui::Vec2) -> (Vec<Act>, egui::FullOutput) {
        let mut acts = Vec::new();
        for _ in 0..2000 {
            let (a, out) = run(ctx, st, buf, size, vec![]);
            acts.extend(a);
            if st.is_current() && !st.busy() && st.search.is_none() && !st.play_next {
                return (acts, out);
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        panic!("never done: {:?}", st.note);
    }

    fn text_at(out: &egui::FullOutput, t: &str) -> egui::Pos2 {
        fn find(s: &egui::Shape, t: &str) -> Option<egui::Pos2> {
            match s {
                egui::Shape::Text(x) if x.galley.text() == t => Some(x.visual_bounding_rect().center()),
                egui::Shape::Vec(v) => v.iter().find_map(|s| find(s, t)),
                _ => None,
            }
        }
        out.shapes.iter().find_map(|s| find(&s.shape, t)).unwrap_or_else(|| panic!("no {t}"))
    }

    fn click(at: egui::Pos2) -> [Vec<egui::Event>; 3] {
        let b = |pressed| egui::Event::PointerButton { pos: at, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        [vec![egui::Event::PointerMoved(at)], vec![b(true)], vec![b(false)]]
    }

    #[test]
    fn clicking_through() {
        for width in [330.0, 430.0, 760.0] {
            let ctx = egui::Context::default();
            let size = vec2(width, 900.0);
            let mut st = Studio::default();
            let buf = Arc::new(raw_hit());
            st.open = [true; 9];
            settle(&ctx, &mut st, &buf, size);
            st.open = [false; 9];
            let (_, out) = settle(&ctx, &mut st, &buf, size);
            // a step's switch: the value is one's own, and the new sound is played
            let on = st.plan().unwrap().on(crate::improve::RUMBLE);
            assert!(on, "the test hit has rumble");
            for e in click(text_at(&out, "Rumble cut")) {
                run(&ctx, &mut st, &buf, size, e);
            }
            assert!(st.settings.is_own(crate::improve::RUMBLE) && !st.plan().unwrap().on(crate::improve::RUMBLE));
            let (acts, out) = settle(&ctx, &mut st, &buf, size);
            assert_eq!(acts, [Act::Play], "one result, played once");
            let mut got = None;
            for e in click(text_at(&out, "Reset to auto")) {
                run(&ctx, &mut st, &buf, size, e);
            }
            assert!(st.settings.own.is_empty(), "{width}: {:?} at {:?}", st.settings.own, text_at(&out, "Reset to auto"));
            let (_, out) = settle(&ctx, &mut st, &buf, size);
            for e in click(text_at(&out, "Apply")) {
                got = got.or(run(&ctx, &mut st, &buf, size, e).0);
            }
            assert_eq!(got, Some(Act::Apply));
        }
    }

    #[test]
    fn drag_the_end() {
        let ctx = egui::Context::default();
        let size = vec2(430.0, 900.0);
        let mut st = Studio::default();
        let buf = Arc::new(raw_hit());
        let (_, out) = settle(&ctx, &mut st, &buf, size);
        // the waveform is the row above the balance, whose legend says "before"
        let y = text_at(&out, "before").y - 50.0;
        let end = crate::improve::cut(&st.plan().unwrap(), buf.len(), buf.sample_rate).1;
        let from = pos2(8.0 + end as f32 / buf.len() as f32 * 414.0, y);
        let b = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
        run(&ctx, &mut st, &buf, size, vec![egui::Event::PointerMoved(from)]);
        run(&ctx, &mut st, &buf, size, vec![b(from, true)]);
        for k in 1..=5 {
            run(&ctx, &mut st, &buf, size, vec![egui::Event::PointerMoved(from - vec2(k as f32 * 10.0, 0.0))]);
        }
        run(&ctx, &mut st, &buf, size, vec![b(from - vec2(50.0, 0.0), false)]);
        settle(&ctx, &mut st, &buf, size);
        let o = st.output.as_ref().unwrap();
        assert!(st.settings.is_own(END) && !st.settings.is_own(START));
        assert!(o.cut.1 < end && o.buf.len() == o.cut.1 - o.cut.0, "{end} -> {:?}", o.cut);
    }
}
