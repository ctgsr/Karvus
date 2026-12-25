//! The chord stamp's bar over the piano roll, the strip with the names of chords, and what
//! sounds now.

use super::super::theme::*;
use crate::daw::chords::{self, Arp, Pick, Saved, FAMILIES, KINDS};
use crate::daw::project::{ClipData, KeyScale, Note};
use crate::daw::tuning::{key_row, pitch_row};
use crate::daw::DawState;
use crate::ui::HintExt;
use egui::{pos2, Align2, Rect, RichText, Sense, Stroke, Ui};

pub const STRIP_H: f32 = 16.0;

/// The chord bar's state (`d.pr.chords`).
#[derive(Default)]
pub struct ChordBar {
    /// Clicks in the roll put chords.
    pub on: bool,
    pub stamp: chords::Stamp,
    sevenths: bool,
    /// The user's own, read when the bar opens.
    own: Option<Vec<Saved>>,
    filter: String,
    name: String,
    tags: String,
    error: Option<String>,
}

fn pick_name(p: &Pick) -> String {
    match p {
        Pick::InKey(3) => "Triad of the key".into(),
        Pick::InKey(4) => "Seventh of the key".into(),
        Pick::InKey(n) => format!("{n} notes of the key"),
        Pick::Kind(k) => if KINDS[*k].1.is_empty() { "Major".into() } else { KINDS[*k].1.into() },
        Pick::Own(s) => s.name.clone(),
    }
}

/// Puts the stamp on each of the selected notes, in place of them.
pub fn build_on_notes(d: &mut DawState) {
    let (ks, stamp) = (d.project.key_scale, d.pr.chords.stamp.clone());
    d.push_undo();
    if let Some(ns) = d.selected_notes_mut() {
        let mut out = Vec::with_capacity(ns.len());
        for n in std::mem::take(ns) {
            if !n.selected || n.slide {
                out.push(n);
                continue;
            }
            let row = pitch_row(n.pitch(), ks.edo).round() as i32;
            out.extend(stamp.notes(row, n.start, &Note { bend: None, ..n.clone() }, &ks));
        }
        super::pianoroll::sort_notes(&mut out);
        *ns = out;
    }
    d.snap_dirty = true;
}

/// Puts a chord after the last note; returns where.
pub fn append(d: &mut DawState, cid: u64, root: i32, kind: usize) -> Option<f64> {
    let ks = d.project.key_scale;
    let ClipData::Midi(ns) = &d.project.clip(cid)?.1.data else { return None };
    let at = ns.iter().map(|n| n.start + n.len).fold(0.0, f64::max);
    // near the chord before
    let last: Vec<f64> = ns.iter().filter(|n| n.start + n.len > at - 0.02 && !n.slide).map(|n| n.pitch()).collect();
    let mid = if last.is_empty() { 64.0 } else { last.iter().sum::<f64>() / last.len() as f64 };
    let base = root + 12 * ((mid - 3.5 - root as f64) / 12.0).round() as i32;
    let like = Note { len: d.pr.last_len.max(0.25), vel: d.pr.last_vel, selected: true, ..Default::default() };
    let new = chords::Stamp { pick: Pick::Kind(kind), ..d.pr.chords.stamp.clone() }.notes(key_row(base, ks.edo), at, &like, &ks);
    d.push_undo();
    if let Some(ClipData::Midi(ns)) = d.project.clip_mut(cid).map(|c| &mut c.data) {
        ns.iter_mut().for_each(|n| n.selected = false);
        ns.extend(new);
        super::pianoroll::sort_notes(ns);
    }
    super::pianoroll::grow_clip(d, cid);
    d.snap_dirty = true;
    Some(at)
}

fn stay() -> egui::containers::menu::MenuConfig {
    egui::containers::menu::MenuConfig::new().close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
}

pub fn bar(d: &mut DawState, ui: &mut Ui, cid: u64) {
    if !d.pr.chords.on {
        return;
    }
    let notes = match d.project.clip(cid).map(|c| &c.1.data) {
        Some(ClipData::Midi(n)) => n.clone(),
        _ => return,
    };
    let ks = d.project.key_scale;
    let any = notes.iter().any(|n| n.selected && !n.slide);
    let mut build = false;
    let mut next = None;
    egui::Frame::new().fill(pal::bg_raised()).corner_radius(cr(4.0)).inner_margin(egui::Margin::symmetric(8, 4)).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            let b = &mut d.pr.chords;
            ui.label(RichText::new("CHORDS").strong().color(pal::accent()));
            ui.menu_button(pick_name(&b.stamp.pick), |ui| {
                ui.horizontal_top(|ui| {
                    ui.vertical(|ui| {
                        ui.label(RichText::new("In the key").small().color(pal::text_dim()));
                        for (n, name) in [(3, "Triad"), (4, "Seventh"), (5, "Ninth"), (2, "Third")] {
                            if ui.selectable_label(b.stamp.pick == Pick::InKey(n), name).clicked() {
                                b.stamp.pick = Pick::InKey(n);
                                ui.close();
                            }
                        }
                    });
                    for f in FAMILIES {
                        ui.vertical(|ui| {
                            ui.label(RichText::new(f).small().color(pal::text_dim()));
                            for (i, k) in KINDS.iter().enumerate().filter(|(_, k)| k.0 == f) {
                                if ui.selectable_label(b.stamp.pick == Pick::Kind(i), if k.1.is_empty() { "Major" } else { k.1 }).clicked() {
                                    b.stamp.pick = Pick::Kind(i);
                                    ui.close();
                                }
                            }
                        });
                    }
                });
            })
            .response
            .hint("The chord a click in the roll puts; the row clicked is its root");
            own_menu(b, ui, &notes);
            let own = matches!(b.stamp.pick, Pick::Own(_));
            ui.add_enabled_ui(!own, |ui| {
                ui.add(egui::DragValue::new(&mut b.stamp.inversion).range(-6..=6).speed(0.05).prefix("Inversion ")).hint("How many notes go from the bottom to the top (below 0: from the top to the bottom)");
                ui.checkbox(&mut b.stamp.bass, "Bass").hint("The root an octave lower as well");
                ui.checkbox(&mut b.stamp.open, "Open").hint("Every other note an octave up");
                egui::ComboBox::from_id_salt("chord_arp").width(110.0).selected_text(b.stamp.arp.name()).show_ui(ui, |ui| {
                    for a in Arp::ALL {
                        ui.selectable_value(&mut b.stamp.arp, a, a.name());
                    }
                });
                if b.stamp.arp == Arp::Off {
                    ui.add(egui::DragValue::new(&mut b.stamp.strum).range(0.0..=1.0).speed(0.005).max_decimals(3).prefix("Strum ").suffix(" beats")).hint("Time from one note to the next");
                } else {
                    egui::ComboBox::from_id_salt("chord_rate").width(56.0).selected_text(rate_name(b.stamp.rate)).show_ui(ui, |ui| {
                        for r in RATES {
                            ui.selectable_value(&mut b.stamp.rate, r.0, r.1);
                        }
                    });
                }
            });
            build = ui.add_enabled(any, egui::Button::new("Build on notes")).hint("Put the chord on each selected note").clicked();
            if ui.button("Close").clicked() {
                b.on = false;
            }
        });
        ui.horizontal_wrapped(|ui| {
            let end = notes.iter().map(|n| n.start + n.len).fold(0.0, f64::max);
            let last: Vec<f64> = notes.iter().filter(|n| !n.slide && n.start + n.len > end - 0.02).map(|n| n.pitch()).collect();
            let last = chords::find(&last).map(|c| (c.0, c.1));
            ui.label(RichText::new(if last.is_some() { "Next" } else { "Start with" }).small().color(pal::text_dim()));
            for s in chords::suggest(last, &ks, d.pr.chords.sevenths).into_iter().take(12) {
                if ui.button(&s.name).hint(format!("{}: put it after the last note", s.why)).clicked() {
                    next = Some((s.root, s.kind));
                }
            }
            ui.checkbox(&mut d.pr.chords.sevenths, "Sevenths");
        });
        if let Some(e) = &d.pr.chords.error {
            ui.label(RichText::new(e).small().color(pal::warn()));
        }
    });
    if build {
        build_on_notes(d);
    }
    if let Some((root, kind)) = next {
        append(d, cid, root, kind);
    }
}

const RATES: [(f64, &str); 6] = [(1.0, "1/4"), (0.5, "1/8"), (1.0 / 3.0, "1/8T"), (0.25, "1/16"), (1.0 / 6.0, "1/16T"), (0.125, "1/32")];
fn rate_name(r: f64) -> &'static str {
    RATES.iter().find(|x| (x.0 - r).abs() < 1e-6).map_or("own", |x| x.1)
}

fn own_menu(b: &mut ChordBar, ui: &mut Ui, notes: &[Note]) {
    egui::containers::menu::MenuButton::new("My chords")
        .config(stay())
        .ui(ui, |ui| {
            if b.own.is_none() {
                b.own = chords::load_saved();
                if b.own.is_none() {
                    ui.label(RichText::new("The file with your chords can't be read (chords.json in Karvus's data folder)").color(pal::warn()));
                    return;
                }
            }
            let Some(own) = &mut b.own else { return };
            let mut write = false;
            ui.add(egui::TextEdit::singleline(&mut b.filter).hint_text("Find by name or tag").desired_width(220.0));
            let want = b.filter.to_lowercase();
            let mut gone = None;
            egui::ScrollArea::vertical().max_height(220.0).show(ui, |ui| {
                for (i, s) in own.iter().enumerate().filter(|(_, s)| s.name.to_lowercase().contains(&want) || s.tags.to_lowercase().contains(&want)) {
                    ui.horizontal(|ui| {
                        if ui.selectable_label(b.stamp.pick == Pick::Own(s.clone()), &s.name).hint(format!("{} notes", s.notes.len())).clicked() {
                            b.stamp.pick = Pick::Own(s.clone());
                        }
                        ui.label(RichText::new(&s.tags).small().color(pal::text_dim()));
                        if ui.small_button("×").hint("Delete").clicked() {
                            gone = Some(i);
                        }
                    });
                }
            });
            if let Some(i) = gone {
                own.remove(i);
                write = true;
            }
            ui.separator();
            let picked: Vec<&Note> = notes.iter().filter(|n| n.selected && !n.slide).collect();
            ui.label(RichText::new(format!("Keep the selected notes ({})", picked.len())).small().color(pal::text_dim()));
            ui.horizontal(|ui| {
                ui.add(egui::TextEdit::singleline(&mut b.name).hint_text("Name").desired_width(110.0));
                ui.add(egui::TextEdit::singleline(&mut b.tags).hint_text("Tags").desired_width(90.0));
                if ui.add_enabled(!picked.is_empty() && !b.name.trim().is_empty(), egui::Button::new("Save")).clicked() {
                    if let Some(s) = chords::keep(&b.name, &b.tags, &picked) {
                        own.retain(|x| x.name != s.name);
                        own.push(s);
                        (b.name, write) = (String::new(), true);
                    }
                }
            });
            if write {
                b.error = chords::save_saved(own).err();
            }
        })
        .0
        .hint("Chords and patterns you saved");
}

/// What sounds: keys held, the song at the playhead, or else the selected notes.
pub fn sounding(d: &DawState, notes: &[Note], clip_start: f64) -> Vec<f64> {
    let held: Vec<f64> = d.held_live.iter().map(|h| h.2).chain(d.midi_held.iter().map(|k| crate::daw::tuning::live_pitch(*k, &d.live_tuning()))).collect();
    if !held.is_empty() {
        return held;
    }
    if d.engine.shared.is_playing() {
        let t = d.position_beats() - clip_start;
        return notes.iter().filter(|n| !n.slide && !n.mute && n.start <= t && n.start + n.len > t).map(|n| n.pitch()).collect();
    }
    notes.iter().filter(|n| n.selected && !n.slide).map(|n| n.pitch()).collect()
}

/// The chord that sounds, or the interval of two notes.
pub fn readout(p: &[f64]) -> Option<String> {
    if p.len() > 64 {
        return None;
    }
    let (lo, hi) = (p.iter().copied().reduce(f64::min)?, p.iter().copied().reduce(f64::max)?);
    if let Some(n) = chords::name(p) {
        return Some(n);
    }
    let cents = (hi - lo) * 100.0;
    (p.len() == 2 && cents > 0.5).then(|| format!("{cents:.0} cents"))
}

/// The intervals over the lowest note, as they sound: cents, the pure ratio nearby, beating.
pub fn intervals(p: &[f64], d: &DawState) -> String {
    let mut s = "The chord you hold, the one at the playhead, or that of the selected notes".to_string();
    if p.len() > 16 || p.len() < 2 {
        return s;
    }
    let (r, ks) = (&d.project.retune, d.project.key_scale);
    let mut v: Vec<f64> = p.iter().map(|x| r.live(*x, p.iter().copied(), &ks)).collect();
    v.sort_by(f64::total_cmp);
    for hi in &v[1..] {
        s += &format!("\n{:.1} cents", (hi - v[0]) * 100.0);
        if let Some(([a, b], off, beat)) = crate::daw::retune::near_ratio(v[0], *hi, 440.0) {
            s += &format!(": {a}/{b} {off:+.1}, ");
            s += &if beat < 0.05 { "no beating".into() } else { format!("beats {beat:.1} times a second") };
        }
    }
    s
}

/// Guesses of the key, to choose from in the scale menu.
pub fn guesses(ks: &mut KeyScale, notes: &[Note], ui: &mut Ui) {
    let g = chords::guess_key(notes);
    if g.is_empty() {
        return;
    }
    ui.label(RichText::new("These notes fit").small().color(pal::text_dim()));
    for (root, scale, _) in g.into_iter().take(3) {
        if ui.button(format!("{} {}", chords::pc_name(root), scale.label())).hint("Set it as the song's key").clicked() {
            ks.root = key_row(root, ks.edo).rem_euclid(ks.edo as i32) as u8;
            (ks.scale, ks.own) = (scale, Default::default());
            ui.close();
        }
    }
    ui.separator();
}

/// The names of the chords over the roll; a click selects a chord's notes.
pub fn strip(d: &mut DawState, ui: &mut Ui, r: Rect, notes: &[Note], x_of: impl Fn(f64) -> f32, beat_of: impl Fn(f32) -> f64) {
    let p = ui.painter_at(r);
    p.rect_filled(r, 0.0, pal::bg());
    let list = chords::track(notes, beat_of(r.left()), beat_of(r.right()));
    let resp = ui.interact(r, ui.scope_id().with("pr_chord_strip"), Sense::click()).hint("Chords in this pattern: click one to select its notes");
    let at = resp.interact_pointer_pos().filter(|_| resp.clicked()).map(|p| beat_of(p.x));
    for (a, b, name) in &list {
        let c = Rect::from_min_max(pos2(x_of(*a), r.top() + 1.0), pos2(x_of(*b) - 1.0, r.bottom() - 1.0)).intersect(r);
        if c.width() < 2.0 {
            continue;
        }
        p.rect_filled(c, cr(2.0), pal::bg_raised());
        p.line_segment([c.left_top(), c.left_bottom()], Stroke::new(lw(1.0), pal::accent()));
        let g = p.layout_no_wrap(name.clone(), fid(10.0), pal::text());
        if g.size().x + 6.0 < c.width() {
            p.text(c.left_center() + egui::vec2(4.0, 0.0), Align2::LEFT_CENTER, name, fid(10.0), pal::text());
        }
    }
    if let Some((a, b, _)) = at.and_then(|t| list.iter().find(|c| c.0 <= t && c.1 > t)) {
        let add = ui.input(|i| i.modifiers.shift);
        if let Some(ns) = d.selected_notes_mut() {
            for n in ns.iter_mut() {
                let hit = !n.slide && n.start < b - 0.03 && n.start + n.len > a + 0.03;
                n.selected = hit || add && n.selected;
            }
        }
    }
}
