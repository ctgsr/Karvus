//! Patterns window: every MIDI pattern in the song with a preview. Click to edit it in the
//! piano roll, drag it onto a track to place a copy, or copy / paste / insert / clone it.
//! Copies of a pattern stay linked: editing one edits all of them.

use crate::ui::HintExt as _;
use super::track_color;
use crate::app::App;
use crate::daw::{PatternDrag, PatternInfo, Win};
use crate::ui::theme::*;
use egui::{pos2, vec2, Align2, Color32, FontId, Rect, RichText, Sense, Stroke, Ui};

/// Notes of a pattern drawn small.
fn preview(ui: &Ui, r: Rect, p: &PatternInfo, col: Color32) {
    let painter = ui.painter_at(r);
    painter.rect_filled(r, 3.0, pal::bg_deep());
    if p.notes.is_empty() || p.len <= 0.0 {
        return;
    }
    let lo = p.notes.iter().map(|n| n.key).min().unwrap_or(60) as f32;
    let hi = p.notes.iter().map(|n| n.key).max().unwrap_or(60) as f32;
    let span = (hi - lo + 1.0).max(8.0);
    let kh = ((r.height() - 4.0) / span).clamp(1.5, 5.0);
    for n in &p.notes {
        if n.start >= p.len {
            continue;
        }
        let x0 = r.left() + (n.start / p.len) as f32 * r.width();
        let x1 = r.left() + (((n.start + n.len).min(p.len)) / p.len) as f32 * r.width();
        let y = r.bottom() - 2.0 - ((n.key as f32 - lo) / span) * (r.height() - 4.0) - kh;
        painter.rect_filled(Rect::from_min_max(pos2(x0, y), pos2(x1.max(x0 + 1.5), y + kh)), 1.0, col);
    }
}

pub fn view(app: &mut App, ui: &mut Ui) {
    let d = &mut app.daw;
    let pats = d.patterns();
    let cur = d.selected_clip.and_then(|c| d.project.clip(c)).map(|(_, c)| c.pattern).filter(|p| *p != 0);
    let pos = d.position_beats();
    let snap = if d.snap > 0.0 { d.snap } else { 1.0 };
    let at = super::snap_floor(pos, snap);
    let sel_track = d.selected_track;

    ui.horizontal_wrapped(|ui| {
        let has = cur.is_some();
        if ui.add_enabled(has, egui::Button::new("Insert")).hint("Place a copy of the selected pattern at the playhead (linked)").clicked() {
            if let Some(p) = cur {
                d.insert_pattern(p, sel_track, at);
            }
        }
        if ui.add_enabled(has, egui::Button::new("Copy")).hint("Copy the selected pattern").clicked() {
            d.pattern_clipboard = cur;
        }
        if ui.add_enabled(d.pattern_clipboard.is_some(), egui::Button::new("Paste")).hint("Paste the copied pattern at the playhead, on the selected track (linked)").clicked() {
            if let Some(p) = d.pattern_clipboard {
                d.insert_pattern(p, sel_track, at);
            }
        }
        if ui.add_enabled(has, egui::Button::new("Clone")).hint("A new pattern with the same notes, at the playhead").clicked() {
            if let Some(p) = cur {
                d.clone_pattern(p, sel_track, at);
            }
        }
        if ui.add_enabled(d.selected_clip.is_some() && has, egui::Button::new("Make unique")).hint("Unlink the selected clip from the other copies").clicked() {
            if let Some(c) = d.selected_clip {
                d.make_unique(c);
            }
        }
        if ui.add_enabled(has, egui::Button::new("Delete")).hint("Delete the pattern and every copy of it").clicked() {
            if let Some(p) = cur {
                d.delete_pattern(p);
            }
        }
    });
    ui.add(egui::TextEdit::singleline(&mut d.pattern_filter).hint_text("filter…").desired_width(f32::INFINITY));
    ui.separator();
    if pats.is_empty() {
        ui.label(RichText::new("No patterns yet. Double-click an instrument track in the arrangement to make one.").color(pal::text_dim()));
        return;
    }
    let f = d.pattern_filter.to_lowercase();
    let mut select: Option<PatternInfo> = None;
    let mut open_roll = false;
    let mut rename_done: Option<(u64, String)> = None;
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        for p in pats.iter().filter(|p| f.is_empty() || p.name.to_lowercase().contains(&f)) {
            let col = track_color(p.color);
            let track_name = d.project.track(p.track).map(|t| t.name.clone()).unwrap_or_default();
            let id = ui.scope_id().with(("pattern", p.id));
            let selected = cur == Some(p.id);
            let w = ui.available_width();
            // the row is a drag source (drop it on a track); its own click selects
            let resp = ui
                .dnd_drag_source(id, PatternDrag(p.id), |ui| {
                    let (r, _) = ui.allocate_exact_size(vec2(w, 40.0), Sense::hover());
                    let painter = ui.painter_at(r);
                    painter.rect_filled(r, 4.0, if selected { pal::bg_raised() } else { pal::dk(28, 29, 37) });
                    if selected {
                        painter.rect_stroke(r, 4.0, Stroke::new(1.0, col), egui::StrokeKind::Inside);
                    }
                    painter.rect_filled(Rect::from_min_size(r.min, vec2(4.0, r.height())), 2.0, col);
                    preview(ui, Rect::from_min_size(r.min + vec2(10.0, 5.0), vec2(64.0, 30.0)), p, col);
                    let tx = r.left() + 82.0;
                    if d.pattern_rename.as_ref().is_some_and(|(id, _)| *id == p.id) {
                        // rename box drawn below
                    } else {
                        painter.text(pos2(tx, r.top() + 5.0), Align2::LEFT_TOP, &p.name, FontId::proportional(13.0), Color32::WHITE);
                    }
                    let copies = if p.count == 1 { "1 copy".to_string() } else { format!("{} copies", p.count) };
                    painter.text(pos2(tx, r.bottom() - 5.0), Align2::LEFT_BOTTOM, format!("{track_name} · {copies} · {:.0} beats", p.len), FontId::proportional(10.5), pal::text_dim());
                })
                .response;
            if let Some((rid, name)) = d.pattern_rename.as_mut().filter(|(rid, _)| *rid == p.id) {
                let r = ui.add(egui::TextEdit::singleline(name).desired_width(w - 90.0));
                r.request_focus();
                if r.lost_focus() {
                    rename_done = Some((*rid, name.clone()));
                }
            }
            if resp.clicked() {
                select = Some(p.clone());
            }
            if resp.double_clicked() {
                select = Some(p.clone());
                open_roll = true;
            }
            resp.context_menu(|ui| {
                if ui.button("Rename").clicked() {
                    d.pattern_rename = Some((p.id, p.name.clone()));
                    ui.close();
                }
                if ui.button("Open in piano roll").clicked() {
                    select = Some(p.clone());
                    open_roll = true;
                    ui.close();
                }
                if ui.button("Insert at playhead").clicked() {
                    d.insert_pattern(p.id, sel_track, at);
                    ui.close();
                }
                if ui.button("Clone").clicked() {
                    d.clone_pattern(p.id, sel_track, at);
                    ui.close();
                }
                if ui.button("Delete with every copy").clicked() {
                    d.delete_pattern(p.id);
                    ui.close();
                }
            });
            ui.add_space(2.0);
        }
    });
    if let Some((id, name)) = rename_done {
        if !name.trim().is_empty() {
            d.rename_pattern(id, name.trim());
        }
        d.pattern_rename = None;
    }
    if let Some(p) = select {
        d.selected_clip = Some(p.first_clip);
        d.selected_track = Some(p.track);
        d.pattern_clipboard.get_or_insert(p.id);
        if open_roll {
            d.show(Win::PianoRoll);
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::daw::project::{ClipData, Note};
    use crate::daw::DawState;

    /// Copies of a pattern stay linked through edits; Make unique and Clone split them off.
    #[test]
    fn linked_copies() {
        let mut d = DawState::new();
        let tid = d.project.tracks[0].id;
        let a = d.add_midi_clip(tid, 0.0, 4.0).unwrap();
        d.selected_notes_mut().unwrap().push(Note { start: 0.0, len: 1.0, key: 60, vel: 100, selected: true, slide: false, ..Default::default() });
        let pat = d.project.clip(a).unwrap().1.pattern;
        let b = d.insert_pattern(pat, None, 8.0).unwrap();
        let c = d.insert_pattern(pat, None, 16.0).unwrap();
        assert_eq!(d.patterns().len(), 1);
        assert_eq!(d.patterns()[0].count, 3);
        // edit copy b: a and c follow
        d.selected_clip = Some(b);
        d.selected_notes_mut().unwrap().push(Note { start: 2.0, len: 1.0, key: 67, vel: 100, selected: false, slide: false, ..Default::default() });
        d.sync_patterns();
        for id in [a, c] {
            let ClipData::Midi(n) = &d.project.clip(id).unwrap().1.data else { panic!() };
            assert_eq!(n.len(), 2, "clip {id} not synced");
        }
        // a change to a note's sub-sampler alone reaches the copies too
        d.selected_notes_mut().unwrap()[1].sub = 3;
        d.sync_patterns();
        for id in [a, c] {
            let ClipData::Midi(n) = &d.project.clip(id).unwrap().1.data else { panic!() };
            assert_eq!(n[1].sub, 3, "clip {id}: the sub didn't follow");
        }
        // c unlinked: further edits don't reach it
        d.make_unique(c);
        d.selected_clip = Some(a);
        d.selected_notes_mut().unwrap().clear();
        d.sync_patterns();
        let n = |d: &DawState, id| if let ClipData::Midi(n) = &d.project.clip(id).unwrap().1.data { n.len() } else { 99 };
        assert_eq!((n(&d, a), n(&d, b), n(&d, c)), (0, 0, 2));
        assert_eq!(d.patterns().len(), 2);
        // clone: a new pattern
        let e = d.clone_pattern(pat, None, 24.0).unwrap();
        assert_ne!(d.project.clip(e).unwrap().1.pattern, pat);
        assert_eq!(d.patterns().len(), 3);
        // paste in the arrangement keeps the link
        d.selected_clip = Some(c);
        d.copy_clips();
        d.paste_clips(None);
        let pasted = d.selected_clip.unwrap();
        assert_ne!(pasted, c);
        assert_eq!(d.project.clip(pasted).unwrap().1.pattern, d.project.clip(c).unwrap().1.pattern);
        // delete a pattern with all its copies
        let pc = d.project.clip(c).unwrap().1.pattern;
        d.delete_pattern(pc);
        assert!(d.project.clip(c).is_none() && d.project.clip(pasted).is_none());
    }
}
