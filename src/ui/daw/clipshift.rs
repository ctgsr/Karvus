//! Pitch and stretch of the selected audio clips: a section of the inspector.

use crate::daw::clipshift::{Engine, MOST_CENTS, STRETCH};
use crate::daw::project::{Clip, ClipData};
use crate::daw::tempo::Tempo;
use crate::daw::DawState;
use crate::video::model::FlipMode;
use crate::ui::theme::*;
use crate::ui::HintExt;
use egui::{RichText, Ui};

/// The clips a change goes to: the selected audio clips if `cid` is one of them.
fn targets(d: &DawState, cid: u64) -> Vec<u64> {
    let ids: Vec<u64> = d.selected_clips().into_iter().filter(|c| d.project.clip(*c).is_some_and(|(_, c)| !c.is_midi())).collect();
    if ids.contains(&cid) { ids } else { vec![cid] }
}

/// Make each clip a whole number of beats long (at least one).
pub fn fit_to_beats(d: &mut DawState, ids: &[u64]) {
    for id in ids {
        let Some((start, len)) = d.project.clip(*id).map(|(_, c)| (c.start, c.len)) else { continue };
        to_length(d, *id, start, len, len.round().max(1.0));
    }
}

fn to_length(d: &mut DawState, id: u64, start: f64, was: f64, len: f64) {
    let t = d.project.tempo();
    let by = t.dur(start, start + len) / t.dur(start, start + was).max(1e-9);
    d.shift_clips(&[id], |s| s.with_stretch(s.stretch * by));
}

pub fn section(d: &mut DawState, ui: &mut Ui, cid: u64) {
    let Some((start, len, now)) = d.project.clip(cid).and_then(|(_, c)| Some((c.start, c.len, c.shift()?))) else { return };
    let film = d.project.is_film_sound(cid);
    let ids = targets(d, cid);
    let dim = |t: &str| RichText::new(t).small().color(pal::text_dim());
    egui::Grid::new(("clip_shift", cid)).num_columns(2).spacing(egui::vec2(6.0, 4.0)).show(ui, |ui| {
        ui.label(dim("Pitch"));
        ui.horizontal(|ui| {
            let whole = (now.cents / 100.0).round();
            let (mut st, mut fine) = (whole, now.cents - whole * 100.0);
            let up = crate::ui::shortcuts::with_key("Semitones", crate::ui::shortcuts::Cmd::ClipUp);
            let a = ui.add(egui::DragValue::new(&mut st).speed(0.05).range(-MOST_CENTS / 100.0..=MOST_CENTS / 100.0).fixed_decimals(0).suffix(" st")).hint(up).changed();
            let b = ui.add(egui::DragValue::new(&mut fine).speed(0.5).range(-99.0..=99.0).max_decimals(1).suffix(" ct")).hint("Cents: hundredths of a semitone").changed();
            if a || b {
                d.shift_clips(&ids, |s| s.with_cents(st.round() * 100.0 + fine));
            }
        });
        ui.end_row();
        if !film {
            ui.label(dim("Length"));
            ui.horizontal(|ui| {
                let mut pc = now.stretch * 100.0;
                if ui.add(egui::DragValue::new(&mut pc).speed(0.5).range(STRETCH.start() * 100.0..=STRETCH.end() * 100.0).max_decimals(2).suffix(" %")).hint("How long the sound is, of its own length. Or drag an edge of the clip with Ctrl held.").changed() {
                    d.shift_clips(&ids, |s| s.with_stretch(pc / 100.0));
                }
                let mut beats = len;
                if ui.add(egui::DragValue::new(&mut beats).speed(0.05).range(0.01..=100_000.0).max_decimals(3).suffix(" beats")).hint("Stretch this clip to a number of beats").changed() {
                    to_length(d, cid, start, len, beats);
                }
            });
            ui.end_row();
        }
        ui.label(dim("Engine"));
        let mut e = now.engine;
        egui::ComboBox::from_id_salt(("clip_shift_engine", cid)).selected_text(e.label()).width((ui.available_width() - 8.0).clamp(80.0, 200.0)).truncate().show_ui(ui, |ui| {
            for x in Engine::ALL.into_iter().filter(|x| !film || *x != Engine::Tape) {
                ui.selectable_value(&mut e, x, x.label());
            }
        });
        if e != now.engine {
            d.shift_clips(&ids, |s| s.with_engine(e));
        }
        ui.end_row();
    });
    if now.engine.formants() {
        let mut keep = now.formants;
        if ui.checkbox(&mut keep, "Keep formants").hint("A pitched voice keeps the size of its throat, so it doesn't turn into a chipmunk").changed() {
            d.shift_clips(&ids, |s| crate::daw::clipshift::Shift { formants: keep, ..s });
        }
    }
    ui.horizontal_wrapped(|ui| {
        if !film && ui.button("Fit to beats").hint("Stretch to the nearest whole number of beats").clicked() {
            fit_to_beats(d, &ids);
        }
        if ui.selectable_label(now.back, "Reverse").hint(crate::ui::shortcuts::with_key("Play the same part backwards, with its picture", crate::ui::shortcuts::Cmd::ClipReverse)).clicked() {
            d.reverse_clips(&ids);
        }
        if ui.add_enabled(!now.in_tune(), egui::Button::new("Reset")).hint("The sound's own pitch and length").clicked() {
            reset(d, &ids);
        }
    });
    if film {
        ui.label(dim("This sound belongs to a clip of the Video mode: its speed is set there."));
    }
}

/// The ways a clip can flip, "As the track" first (None: it has no picture).
fn flips(d: &DawState, cid: u64) -> Option<(Option<FlipMode>, Vec<(Option<FlipMode>, String)>)> {
    let (t, c) = d.project.clip(cid)?;
    if matches!(&c.data, ClipData::Audio(a) if a.video.is_none()) {
        return None;
    }
    let own = FlipMode::for_clip(c.is_midi()).iter().map(|f| (Some(*f), if *f == FlipMode::Off { "Not flipped".to_string() } else { f.label().to_string() }));
    Some((c.flip, std::iter::once((None, format!("As the track ({})", t.video.flip.label()))).chain(own).collect()))
}

/// A clip's flip in its right-click menu, for all of `ids`.
pub fn flip_menu(d: &mut DawState, ids: &[u64], cid: u64, ui: &mut Ui) {
    let Some((now, all)) = flips(d, cid) else { return };
    ui.menu_button("Flip picture", |ui| {
        for (f, name) in all {
            if ui.selectable_label(now == f, name).clicked() {
                d.set_clip_flip(ids, f);
                ui.close();
            }
        }
    });
}

/// The same in the inspector.
pub fn flip_row(d: &mut DawState, ui: &mut Ui, cid: u64) {
    let Some((now, all)) = flips(d, cid) else { return };
    let name = all.iter().find(|x| x.0 == now).map_or("", |x| x.1.as_str());
    let mut to = now;
    ui.horizontal(|ui| {
        ui.label(RichText::new("Flip").small().color(pal::text_dim())).hint("How this clip's picture is flipped. The track's own setting is in the Video panel");
        egui::ComboBox::from_id_salt(("clip_flip", cid)).selected_text(name).width((ui.available_width() - 8.0).clamp(80.0, 220.0)).truncate().show_ui(ui, |ui| {
            for (f, name) in &all {
                ui.selectable_value(&mut to, *f, name);
            }
        });
    });
    if to != now {
        let ids = d.selected_clips();
        d.set_clip_flip(if ids.contains(&cid) { &ids } else { std::slice::from_ref(&cid) }, to);
    }
}

/// Unlink the selected clips from the other places that play their sample or pattern.
pub fn make_unique(d: &mut DawState) {
    let ids = d.selected_clips();
    match d.selected_clip.or(ids.first().copied()) {
        Some(main) => drop(d.make_clips_unique(&ids, main)),
        None => d.status = Some("Select a clip to make unique".into()),
    }
}

/// For a clip's menu: reverse it (audio), and make it unique. True once one was chosen.
pub fn menu(d: &mut DawState, ids: &[u64], cid: u64, ui: &mut Ui) -> bool {
    use crate::ui::shortcuts::{with_key, Cmd};
    let Some(c) = d.project.clip(cid).map(|c| c.1) else { return false };
    let (midi, back) = (c.is_midi(), c.shift().is_some_and(|s| s.back));
    if !midi && ui.button(with_key(if back { "Play forwards" } else { "Reverse" }, Cmd::ClipReverse)).hint("Play the same part of the sound backwards, with its picture. The sample itself stays as it is.").clicked() {
        d.reverse_clips(ids);
        return true;
    }
    let n = d.linked_places(cid);
    let what = if midi { "Unlink it from the other copies of its pattern: changes stay with it" } else { "Give it a sample of its own in the bin: changes no longer reach it from the other places, nor the other way" };
    if n > 0 && ui.button(with_key(&format!("Make unique (unlink from {n} place{})", if n == 1 { "" } else { "s" }), Cmd::ClipUnique)).hint(what).clicked() {
        d.make_clips_unique(ids, cid);
        return true;
    }
    false
}

pub fn reset(d: &mut DawState, ids: &[u64]) {
    d.shift_clips(ids, |s| crate::daw::clipshift::Shift { cents: 0.0, stretch: 1.0, ..s });
}

/// An edge of `o`, the clip as it was grabbed, dragged by `delta` beats: `c` is it, stretched.
pub fn drag_edge(c: &mut Clip, o: &Clip, left: bool, delta: f64, snap: f64, min_len: f64, tempo: &Tempo) {
    let (a, b) = if left {
        (super::snap_beat(o.start + delta, snap).max(0.0).min(o.end() - min_len), o.end())
    } else {
        (o.start, super::snap_beat(o.end() + delta, snap).max(o.start + min_len))
    };
    let mut n = o.clone();
    n.stretch_between(a, b, tempo);
    // (a sound that was finished during the drag stays, if it is still the right one)
    if let (ClipData::Audio(na), ClipData::Audio(ca)) = (&mut n.data, &c.data) {
        na.keep_sound(ca);
    }
    *c = n;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daw::project::{AudioClip, TrackKind};
    use egui::{pos2, vec2, Event, PointerButton, Pos2, RawInput, Rect};

    fn song() -> (DawState, u64) {
        let mut d = DawState::new();
        d.project.bpm = 60.0;
        let sr = d.engine.sample_rate();
        let x = (0..sr as usize * 4).map(|i| (i as f32 * 0.03).sin() * 0.4).collect();
        let t = d.project.add_track(TrackKind::Audio, "A");
        let id = d.project.new_id();
        let a = AudioClip { buf: std::sync::Arc::new(crate::audio::AudioBuf::from_channels(vec![x], sr)), offset: 0, gain: 1.0, path: None, video: None, video_at: Default::default(), moves: Default::default(), shift: Default::default(), fade_in: Default::default(), fade_out: Default::default() };
        d.project.track_mut(t).unwrap().clips.push(Clip { id, name: "c".into(), start: 2.0, len: 3.6, data: ClipData::Audio(a), ..Default::default() });
        d.select_clips(vec![id]);
        (d, id)
    }

    /// Either edge can be pulled: the other stays, the grid holds, and the limits too.
    #[test]
    fn edges_stretch() {
        let (d, id) = song();
        let o = d.project.clip(id).unwrap().1.clone();
        let tempo = d.project.tempo();
        let drag = |left: bool, by: f64, snap: f64| {
            let mut c = o.clone();
            drag_edge(&mut c, &o, left, by, snap, 0.25, &tempo);
            (c.start, c.end(), c.shift().unwrap().stretch)
        };
        let near = |a: (f64, f64, f64), b: (f64, f64, f64)| assert!((a.0 - b.0).abs() < 1e-9 && (a.1 - b.1).abs() < 1e-9 && (a.2 - b.2).abs() < 1e-9, "{a:?} {b:?}");
        near(drag(false, 1.6, 1.0), (2.0, 7.0, 5.0 / 3.6));
        near(drag(false, 1.55, 0.0), (2.0, 7.15, 5.15 / 3.6));
        near(drag(true, -1.0, 1.0), (1.0, 5.6, 4.6 / 3.6));
        near(drag(true, -50.0, 1.0), (0.0, 5.6, 5.6 / 3.6));
        near(drag(false, 900.0, 0.0), (2.0, 74.0, 20.0));
        near(drag(false, -90.0, 0.0), (2.0, 2.36, 0.1));
    }

    fn frame(ctx: &egui::Context, d: &mut DawState, id: u64, width: f32, events: Vec<Event>) -> (Vec<(String, Pos2)>, f32) {
        let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(900.0, 400.0))), events, ..Default::default() };
        let mut used = 0.0;
        let out = ctx.run_ui(input, |ui| {
            egui::Area::new(egui::Id::NULL.with("panel")).fixed_pos(pos2(0.0, 0.0)).show(ui.ctx(), |ui| {
                ui.set_max_width(width);
                section(d, ui, id);
                used = ui.min_rect().width();
            });
        });
        fn walk(s: &egui::Shape, v: &mut Vec<(String, Pos2)>) {
            match s {
                egui::Shape::Text(t) => v.push((t.galley.text().to_string(), t.visual_bounding_rect().center())),
                egui::Shape::Vec(x) => x.iter().for_each(|s| walk(s, v)),
                _ => {}
            }
        }
        let mut v = Vec::new();
        out.shapes.iter().for_each(|s| walk(&s.shape, &mut v));
        (v, used)
    }

    /// The panel in the inspector: fits it, and its buttons do what they say.
    #[test]
    fn the_panel_works() {
        let (mut d, id) = song();
        let ctx = egui::Context::default();
        let click = |d: &mut DawState, what: &str| {
            frame(&ctx, d, id, 220.0, vec![]);
            let (t, used) = frame(&ctx, d, id, 220.0, vec![]);
            assert!(used <= 232.0, "{used} wide");
            let p = t.iter().find(|x| x.0 == what).unwrap_or_else(|| panic!("no {what} in {t:?}")).1;
            let press = |pressed| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Default::default() };
            frame(&ctx, d, id, 220.0, vec![Event::PointerMoved(p)]);
            frame(&ctx, d, id, 220.0, vec![press(true)]);
            frame(&ctx, d, id, 220.0, vec![press(false)]);
        };
        click(&mut d, "Fit to beats");
        let c = d.project.clip(id).unwrap().1;
        assert!((c.len - 4.0).abs() < 1e-9 && (c.shift().unwrap().stretch - 4.0 / 3.6).abs() < 1e-9);
        click(&mut d, "Keep formants");
        assert!(d.project.clip(id).unwrap().1.shift().unwrap().formants);
        click(&mut d, "Reverse");
        assert!(d.project.clip(id).unwrap().1.shift().unwrap().back);
        click(&mut d, "Reverse");
        click(&mut d, "Reset");
        let c = d.project.clip(id).unwrap().1;
        assert!((c.len - 3.6).abs() < 1e-9 && c.shift().unwrap().is_plain());
    }
}
