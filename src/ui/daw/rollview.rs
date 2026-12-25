//! How the piano roll shows its notes (colours, names, folding), and the menus for
//! articulations and save points.

use super::super::theme::*;
use super::pianoroll::len_label;
use super::pitchlines::Axes;
use crate::daw::bend;
use crate::daw::tuning::pitch_row;
use crate::daw::pattern::{self, Articulation, SAVES};
use crate::daw::project::{ClipData, KeyScale, Note};
use crate::daw::DawState;
use crate::plugins::Expr;
use crate::ui::{color, HintExt};
use egui::{pos2, Color32, Painter, Pos2, Rect, RichText, Stroke, Ui};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Colours {
    /// The track's colour.
    #[default]
    Track,
    /// By the step of the octave, from the key's root.
    Degree,
    /// By the interval from the lowest note sounding with it.
    Interval,
    Expr(Expr),
}

impl Colours {
    pub const ALL: [Colours; 6] = [Colours::Track, Colours::Degree, Colours::Interval, Colours::Expr(Expr::Pressure), Colours::Expr(Expr::Slide), Colours::Expr(Expr::Pan)];
    pub fn name(self) -> &'static str {
        match self {
            Colours::Track => "Track",
            Colours::Degree => "Place in the key",
            Colours::Interval => "Interval over the bass",
            Colours::Expr(e) => e.name(),
        }
    }
    /// The colour of a note, when it isn't the track's.
    pub fn of(self, n: &Note, bass: Option<f64>, ks: &KeyScale) -> Option<Color32> {
        let from = match self {
            Colours::Degree => crate::daw::tuning::row_pitch(ks.root as i32, ks.edo),
            Colours::Interval => bass?,
            _ => return None,
        };
        Some(interval_colour(n.pitch() - from))
    }
}

/// Intervals round a circle of fifths, so that close harmonies have close colours.
pub fn interval_colour(semis: f64) -> Color32 {
    let fifths = (semis * 7.0).rem_euclid(12.0);
    color::track_hue_color(30.0 + fifths * 30.0, color::is_dark(pal::bg_deep()))
}

/// The pitch of the lowest note that sounds when each one starts.
pub fn basses(notes: &[Note]) -> Vec<f64> {
    let mut order: Vec<usize> = (0..notes.len()).filter(|&i| !notes[i].slide && !notes[i].mute).collect();
    order.sort_by(|&a, &b| notes[a].start.total_cmp(&notes[b].start));
    let mut out: Vec<f64> = notes.iter().map(|n| n.pitch()).collect();
    let mut on: Vec<usize> = Vec::new();
    for (k, &i) in order.iter().enumerate() {
        let at = notes[i].start + 0.02;
        on.retain(|&j| notes[j].start + notes[j].len > at);
        // (with the ones that start together with it)
        let with = order[k..].iter().take_while(|&&j| notes[j].start <= at);
        out[i] = on.iter().chain(with).map(|&j| notes[j].pitch()).fold(f64::MAX, f64::min);
        on.push(i);
    }
    out
}

/// The way of a note's expression over its body, bright where there is much.
pub fn expression(p: &Painter, n: &Note, r: Rect, ax: &Axes, e: Expr, widths: bool) {
    let Some(c) = n.bend.as_ref().map(|b| b.curve(e)).filter(|c| !c.is_empty()) else { return };
    let (lo, hi) = e.range();
    let steps = (r.width() / 3.0).ceil().clamp(1.0, 1500.0) as usize;
    let w = r.width() / steps as f32;
    for i in 0..steps {
        let x = r.left() + w * i as f32;
        let v = (bend::value(c, ax.beat(x + w * 0.5) - n.start).unwrap_or(lo) - lo) / (hi - lo);
        let part = Rect::from_min_max(pos2(x, r.top()), pos2(x + w, r.bottom()));
        if widths {
            // (the room it leaves is cleared to the grid)
            let gap = part.height() * (1.0 - v.max(0.12)) * 0.5;
            for y in [part.top()..=part.top() + gap, part.bottom() - gap..=part.bottom()] {
                p.rect_filled(Rect::from_x_y_ranges(part.x_range(), y), 0.0, pal::bg_deep());
            }
        } else {
            p.rect_filled(part, 0.0, color::oklch(0.4 + 0.45 * v as f64, 0.15, 260.0 - 220.0 * v as f64));
        }
    }
}

/// How the roll moves with the song.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Camera {
    /// A page further when the playhead leaves the view.
    #[default]
    Pages,
    /// The playhead stays put and the notes run.
    Runs,
    /// The same, and up and down with the notes that sound.
    Notes,
}

impl Camera {
    pub const ALL: [Camera; 3] = [Camera::Pages, Camera::Runs, Camera::Notes];
    fn name(self) -> &'static str {
        match self {
            Camera::Pages => "By pages",
            Camera::Runs => "Notes run past",
            Camera::Notes => "Follow the notes",
        }
    }
    /// Moves the view to the playhead (beats in the pattern).
    pub fn go(self, d: &mut DawState, ui: &Ui, ax: &Axes, notes: &[Note], ph: f64) {
        let wide = (ax.grid.width() / ax.ppb) as f64;
        if self == Camera::Pages {
            let at = ph - d.pr.view_beat;
            if at < 0.0 || at > wide - 30.0 / ax.ppb as f64 {
                d.pr.view_beat = (ph - 0.5).max(0.0);
            }
            return;
        }
        d.pr.view_beat = (ph - wide * 0.3).max(0.0);
        if self == Camera::Notes {
            // what sounds now and a little ahead
            let near = notes.iter().filter(|n| !n.slide && !n.mute && n.start < ph + 1.0 && n.start + n.len > ph);
            let (lo, hi) = near.fold((f64::MAX, f64::MIN), |(l, h), n| (l.min(ax.fold.line(pitch_row(n.pitch(), ax.edo))), h.max(ax.fold.line(pitch_row(n.pitch(), ax.edo)))));
            if lo <= hi {
                let rows = ax.grid.height() / ax.key_h;
                let to = ((lo + hi) * 0.5) as f32 + rows * 0.5;
                let dt = ui.input(|i| i.stable_dt).min(0.1);
                d.pr.top_key += (to - d.pr.top_key) * (1.0 - (-3.0 * dt).exp());
            }
        }
    }
}

/// Where the notes really go on an instrument with one pitch wheel: all follow the newest bend.
/// (note, its line as beats and pitches) for the notes that others pull along.
pub fn shadows(notes: &[Note], bps: f64, from: f64, to: f64) -> Vec<(usize, Vec<(f64, f64)>)> {
    let own = |n: &Note, t: f64| n.pitch() - n.key as f64 + n.bend.as_ref().map_or(0.0, |b| b.at(t - n.start, (t - n.start) / bps.max(1e-6)));
    let sound: Vec<usize> = (0..notes.len()).filter(|&i| !notes[i].slide && !notes[i].mute && notes[i].start < to && notes[i].start + notes[i].len > from).collect();
    let mut out = Vec::new();
    for &i in &sound {
        let n = &notes[i];
        // the ones that begin while it sounds, or sounded already
        let with: Vec<usize> = sound.iter().copied().filter(|&j| j != i && notes[j].start < n.start + n.len && notes[j].start + notes[j].len > n.start).collect();
        if with.is_empty() {
            continue;
        }
        let (a, b) = (n.start.max(from), (n.start + n.len).min(to));
        let steps = ((b - a) * 24.0).ceil().clamp(1.0, 600.0) as usize;
        let mut line = Vec::with_capacity(steps + 1);
        let mut off = false;
        for k in 0..=steps {
            let t = a + (b - a) * k as f64 / steps as f64;
            let at = t.min(b - 1e-6);
            let newest = with.iter().copied().chain([i]).filter(|&j| notes[j].start <= at && notes[j].start + notes[j].len > at).max_by(|x, y| notes[*x].start.total_cmp(&notes[*y].start).then(x.cmp(y))).unwrap_or(i);
            let wheel = own(&notes[newest], at);
            off |= (wheel - own(n, at)).abs() > 0.03;
            line.push((t, n.key as f64 + wheel));
        }
        if off {
            out.push((i, line));
        }
    }
    out
}

/// Notes light up as they play, and rings run out from where they begin.
pub fn lights(p: &Painter, notes: &[Note], ax: &Axes, ph: f64, bps: f64, col: Color32) {
    for n in notes.iter().filter(|n| !n.slide && !n.mute) {
        let past = (ph - n.start) / bps.max(1e-6);
        let t = (ph - n.start).min(n.len);
        let at = |t: f64| ax.at(n.start + t, n.pitch() + n.bend.as_ref().map_or(0.0, |b| b.at(t, t / bps.max(1e-6))));
        if ph >= n.start && ph < n.start + n.len {
            let c = at(t);
            for (r, a) in [(16.0, 0.12), (10.0, 0.25), (5.0, 0.9)] {
                p.circle_filled(c, r * (0.6 + 0.4 * n.vel as f32 / 127.0), col.gamma_multiply(a));
            }
            // the way it came
            let steps = 24;
            let line: Vec<Pos2> = (0..=steps).map(|i| at((t - 1.0).max(0.0) + (t - (t - 1.0).max(0.0)) * i as f64 / steps as f64)).collect();
            p.add(egui::Shape::line(line, Stroke::new(lw(2.5), Color32::WHITE.gamma_multiply(0.8))));
        }
        if (0.0..0.5).contains(&past) {
            let f = past as f32 / 0.5;
            p.circle_stroke(at(0.0), 6.0 + 34.0 * f, Stroke::new(lw(2.0), col.gamma_multiply(1.0 - f)));
        }
    }
}

fn stay() -> egui::containers::menu::MenuConfig {
    egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
}

pub fn menu(d: &mut DawState, ui: &mut Ui, cid: u64) {
    egui::containers::menu::MenuButton::new("View")
        .config(stay())
        .ui(ui, |ui| {
            ui.checkbox(&mut d.pr.ghosts, "Other tracks' notes").hint("Show them faintly behind these");
            ui.add_enabled(d.project.key_scale.active(), egui::Checkbox::new(&mut d.pr.fold, "Only the scale's rows")).hint("Fold the roll to the rows of the scale");
            ui.checkbox(&mut d.pr.degrees, "Number the rows").hint("Name rows by their place in the scale: 1 is the root");
            if d.pr.traced.contains_key(&cid) {
                ui.checkbox(&mut d.pr.show_traced, "Traced line").hint("The pitch line of the sound these notes were traced from");
            }
            ui.checkbox(&mut d.pr.chord_names, "Chord names").hint("A strip over the notes with the name of each chord");
            ui.checkbox(&mut d.pr.shadows, "Bend shadows").hint("On an instrument with one pitch wheel for all notes: where the others are pulled when one bends");
            if ui.checkbox(&mut d.pr.show, "Player view").hint("Only the notes, lit as they play. Esc ends it").clicked() {
                ui.close();
            }
            ui.horizontal(|ui| {
                ui.label("While playing");
                for c in Camera::ALL {
                    ui.selectable_value(&mut d.pr.camera, c, c.name());
                }
            });
            super::behind::menu(d, ui, cid);
            ui.separator();
            ui.label(RichText::new("Colour notes by").small().color(pal::text_dim()));
            for c in Colours::ALL {
                ui.radio_value(&mut d.pr.colours, c, c.name());
            }
            ui.add_enabled(matches!(d.pr.colours, Colours::Expr(_)), egui::Checkbox::new(&mut d.pr.widths, "As thickness")).hint("Draw notes thick where there is much of it, instead of in colours");
        })
        .0
        .shown_open("View")
        .hint("What the piano roll shows, and how notes are coloured");
}

/// The track's articulations: choosing one for the selected (and new) notes, and their list.
pub fn articulations(d: &mut DawState, ui: &mut Ui, cid: u64) {
    let Some((tid, mut arts)) = d.project.clip(cid).map(|(t, _)| (t.id, t.arts.clone())) else { return };
    let was = arts.clone();
    let name = |i: u8| arts.get((i as usize).wrapping_sub(1)).map_or("Articulation".to_string(), |a| a.name.clone());
    let conv = crate::settings::get().note_names;
    let mut give = None;
    let mut gone = None;
    egui::containers::menu::MenuButton::new(name(d.pr.art))
        .config(stay())
        .ui(ui, |ui| {
            ui.label(RichText::new("The way notes are played: a key switch goes out before a note that asks for another one").small().color(pal::text_dim()));
            if ui.selectable_label(d.pr.art == 0, "As the note before").clicked() {
                give = Some(0);
            }
            for (i, a) in arts.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    if ui.selectable_label(d.pr.art as usize == i + 1, format!("{}", i + 1)).hint("Give it to the selected notes and new ones").clicked() {
                        give = Some(i as u8 + 1);
                    }
                    ui.add(egui::TextEdit::singleline(&mut a.name).desired_width(110.0));
                    let mut by_cc = a.cc.is_some();
                    if ui.checkbox(&mut by_cc, "CC").hint("Switch by a controller instead of a key").changed() {
                        a.cc = by_cc.then_some((32, i as u8));
                    }
                    match &mut a.cc {
                        Some((c, v)) => {
                            ui.add(egui::DragValue::new(c).range(0..=127).prefix("CC "));
                            ui.add(egui::DragValue::new(v).range(0..=127).prefix("= "));
                        }
                        None => {
                            ui.add(egui::DragValue::new(&mut a.key).range(0..=127).custom_formatter(|v, _| conv.midi_to_name(v as i32)).custom_parser(|s| s.trim().parse().ok().or_else(|| (0..128).find(|k| conv.midi_to_name(*k).eq_ignore_ascii_case(s.trim())).map(|k| k as f64)))).hint("The key that switches to it");
                        }
                    }
                    if ui.button("×").hint("Remove").clicked() {
                        gone = Some(i);
                    }
                });
            }
            if ui.add_enabled(arts.len() < pattern::MAX_ARTS, egui::Button::new("+ Add")).clicked() {
                let key = arts.iter().map(|a| a.key).max().map_or(24, |k| (k + 1).min(127));
                arts.push(Articulation { name: format!("Way {}", arts.len() + 1), key, cc: None });
            }
        })
        .0
        .hint("Articulations: key switches for orchestral and other instruments");
    if let Some(i) = gone {
        arts.remove(i);
    }
    if arts != was {
        if gone.is_some() || arts.len() != was.len() {
            d.push_undo();
        }
        if let Some(t) = d.project.track_mut(tid) {
            t.arts = arts;
            if let Some(i) = gone.map(|i| i as u8 + 1) {
                // the notes keep theirs
                let of = |n: &mut Note| n.art = if n.art == i { 0 } else { n.art - (n.art > i) as u8 };
                for c in t.clips.iter_mut().chain(t.slots.iter_mut().flatten().map(|s| &mut s.clip)) {
                    if let ClipData::Midi(ns) = &mut c.data {
                        ns.iter_mut().for_each(of);
                    }
                }
            }
        }
        d.snap_dirty = true;
    }
    if let Some(a) = give {
        d.pr.art = a;
        if d.selected_notes_mut().is_some_and(|ns| ns.iter().any(|n| n.selected)) {
            d.push_undo();
            if let Some(ns) = d.selected_notes_mut() {
                ns.iter_mut().filter(|n| n.selected).for_each(|n| n.art = a);
            }
            d.snap_dirty = true;
        }
    }
}

pub fn letter(i: usize) -> char {
    (b'A' + i as u8) as char
}

/// Save points A to H of the pattern.
/// The stretches of the pattern that keys play, and how the track takes them.
pub fn triggers(d: &mut DawState, ui: &mut Ui, cid: u64) {
    use crate::daw::trigger::Trigger;
    let Some((t, c)) = d.project.clip(cid) else { return };
    let (tid, mut mode) = (t.id, t.trigger);
    let ClipData::Midi(notes) = &c.data else { return };
    let mut list = c.extra.as_ref().map_or(Vec::new(), |x| x.triggers.clone());
    // the selected notes from the grid line before them, or a bar
    let sel = notes.iter().filter(|n| n.selected).fold((f64::MAX, 0.0f64), |a, n| (a.0.min(n.start), a.1.max(n.start + n.len)));
    let bar = d.project.tempo().bar_len(c.start);
    let grid = if d.pr.snap > 0.0 { d.pr.snap } else { 1.0 };
    let (from, len) = if sel.0 < sel.1 { ((sel.0 / grid + 1e-6).floor() * grid, 0.0) } else { (list.last().map_or(0.0, |t| t.from + t.len), bar) };
    let len = if len > 0.0 { len } else { (((sel.1 - from) / grid - 1e-6).ceil() * grid).max(grid) };
    let (was, had) = (mode, list.clone());
    let conv = crate::settings::get().note_names;
    let title = RichText::new("Triggers");
    egui::containers::menu::MenuButton::new(if mode.on { title.color(pal::accent()) } else { title })
        .config(stay())
        .ui(ui, |ui| {
            ui.horizontal(|ui| {
                ui.checkbox(&mut mode.on, "Trigger mode").hint("Keys played by hand on this track start the stretches below instead of sounding themselves; other keys play as always. A recording writes the notes you heard. Mute the clip if it shouldn't play in the song too");
                ui.checkbox(&mut mode.mono, "one at a time");
                ui.label("start on");
                egui::ComboBox::from_id_salt("trig_sync").selected_text(if mode.sync > 0.0 { len_label(mode.sync) } else { "at once".into() }).width(70.0).show_ui(ui, |ui| {
                    ui.selectable_value(&mut mode.sync, 0.0, "at once");
                    for b in [0.25, 0.5, 1.0, 2.0, 4.0] {
                        ui.selectable_value(&mut mode.sync, b, len_label(b));
                    }
                });
            });
            let mut gone = None;
            egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                for (i, t) in list.iter_mut().enumerate() {
                    ui.horizontal(|ui| {
                        ui.add(egui::DragValue::new(&mut t.key).range(0..=127).custom_formatter(|v, _| conv.midi_to_name(v as i32))).hint("The key that plays it");
                        ui.add(egui::DragValue::new(&mut t.from).speed(0.05).range(0.0..=1e5).max_decimals(3).prefix("from ")).hint("Where it starts in the pattern (beats)");
                        ui.add(egui::DragValue::new(&mut t.len).speed(0.05).range(1.0 / 64.0..=1e4).max_decimals(3).prefix("long "));
                        ui.checkbox(&mut t.hold, "while held").hint("Off: once through");
                        ui.checkbox(&mut t.looped, "round and round").hint("Without \"while held\": until the key is pressed again");
                        if ui.button("×").clicked() {
                            gone = Some(i);
                        }
                    });
                }
            });
            if let Some(i) = gone {
                list.remove(i);
            }
            if ui.button(if sel.0 < sel.1 { "Add the selected notes" } else { "Add a bar" }).clicked() {
                let key = (36..128).find(|k| !list.iter().any(|t| t.key == *k)).unwrap_or(36);
                list.push(Trigger { key, from, len, ..Default::default() });
                mode.on = true;
            }
        })
        .0
        .shown_open("Triggers")
        .hint("Keys that play stretches of this pattern");
    if list != had || mode != was {
        if let Some(c) = d.project.clip_mut(cid) {
            crate::daw::pattern::edit(c, |x| x.triggers = list);
        }
        if let Some(t) = d.project.track_mut(tid) {
            t.trigger = mode;
        }
        d.snap_dirty = true;
    }
}

/// Where the triggers' stretches are, along the top of the roll.
pub fn trigger_marks(d: &DawState, p: &egui::Painter, cid: u64, ax: &super::pitchlines::Axes) {
    let Some((t, c)) = d.project.clip(cid) else { return };
    let Some(x) = c.extra.as_ref().filter(|_| t.trigger.on) else { return };
    let conv = crate::settings::get().note_names;
    for (i, t) in x.triggers.iter().enumerate() {
        let y = ax.grid.top() + 2.0 + (i % 3) as f32 * 11.0;
        let r = Rect::from_min_max(egui::pos2(ax.at(t.from, 0.0).x, y), egui::pos2(ax.at(t.from + t.len, 0.0).x - 1.0, y + 10.0));
        if r.intersects(ax.grid) {
            let fill = pal::accent().gamma_multiply(0.55);
            p.rect_filled(r, cr(2.0), fill);
            p.with_clip_rect(r.intersect(ax.grid)).text(r.left_center() + egui::vec2(3.0, 0.0), egui::Align2::LEFT_CENTER, conv.midi_to_name(t.key as i32), fid(8.5), pal::text());
        }
    }
}

pub fn save_points(d: &mut DawState, ui: &mut Ui, cid: u64) {
    let Some((_, c)) = d.project.clip(cid) else { return };
    let have: Vec<Option<usize>> = (0..SAVES).map(|i| c.extra.as_ref().and_then(|x| x.saves.get(i)?.as_ref().map(|s| s.notes.len()))).collect();
    let plays = c.plays;
    let title = if plays > 0 { format!("Plays {}", letter(plays as usize - 1)) } else { "Saves".to_string() };
    egui::containers::menu::MenuButton::new(title)
        .config(stay())
        .ui(ui, |ui| {
            ui.label(RichText::new("Versions of this pattern").small().color(pal::text_dim()));
            for (i, n) in have.iter().enumerate() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(letter(i)).strong());
                    if ui.button("Save").hint("Keep the notes and lanes as they are now").clicked() {
                        d.push_undo();
                        d.save_point(cid, i);
                    }
                    if ui.add_enabled(n.is_some(), egui::Button::new("Load")).hint("Put this version back into the pattern").clicked() {
                        d.push_undo();
                        d.load_point(cid, i);
                    }
                    if ui.add_enabled(n.is_some(), egui::Button::new("×")).hint("Forget it").clicked() {
                        d.push_undo();
                        d.clear_point(cid, i);
                        d.snap_dirty = true;
                    }
                    ui.label(RichText::new(n.map_or("empty".into(), |n| format!("{n} notes"))).small().color(pal::text_dim()));
                });
            }
            ui.separator();
            ui.label(RichText::new("This copy of the pattern plays").small().color(pal::text_dim()));
            ui.horizontal(|ui| {
                let mut to = plays;
                ui.selectable_value(&mut to, 0, "The pattern").hint("What the piano roll shows");
                for i in (0..SAVES).filter(|i| have[*i].is_some()) {
                    ui.selectable_value(&mut to, i as u8 + 1, letter(i).to_string());
                }
                if to != plays {
                    d.push_undo();
                    if let Some(c) = d.project.clip_mut(cid) {
                        c.plays = to;
                    }
                    d.snap_dirty = true;
                }
            });
        })
        .0
        .shown_open("Saves")
        .hint("Save points A to H of this pattern; each copy in the arrangement can play another one");
}
