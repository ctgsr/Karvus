//! Keys and pads to play the selected track with, by as many fingers as there are (the phone
//! layout's Keys page). While recording, what is played is taken like a MIDI keyboard's notes.

use super::theme::*;
use super::touch;
use super::HintExt as _;
use crate::app::App;
use crate::midi_in::MidiMsg;
use egui::{pos2, vec2, Align2, Button, Rect, RichText, Sense, Stroke, Ui};
use std::cell::{Cell, RefCell};

thread_local! {
    /// The keys down: track, key, pitch.
    static HELD: RefCell<Vec<(u64, u8, f64)>> = const { RefCell::new(Vec::new()) };
    static PADS: Cell<bool> = const { Cell::new(false) };
    /// The lowest key shown.
    static LOW: Cell<i32> = const { Cell::new(60) };
}

/// Play exactly these keys: start the new ones, end the others.
fn play(app: &mut App, want: Option<(u64, Vec<u8>)>) {
    let (track, keys) = want.unwrap_or_default();
    let held = HELD.with(|h| h.borrow().clone());
    if held.is_empty() && keys.is_empty() {
        return;
    }
    let now = std::time::Instant::now();
    let d = &mut app.daw;
    for h in held.iter().filter(|h| h.0 != track || !keys.contains(&h.1)) {
        d.live_pitch(h.0, h.2, false);
        d.midi_in(&[(now, MidiMsg::NoteOff { ch: 0, key: h.1, vel: 0 })]);
    }
    let mut next: Vec<_> = held.into_iter().filter(|h| h.0 == track && keys.contains(&h.1)).collect();
    for k in keys {
        if !next.iter().any(|h| h.1 == k) {
            let pitch = crate::daw::tuning::live_pitch(k, &d.live_tuning());
            d.live_pitch(track, pitch, true);
            d.midi_in(&[(now, MidiMsg::NoteOn { ch: 0, key: k, vel: 100 })]);
            next.push((track, k, pitch));
        }
    }
    HELD.with(|h| *h.borrow_mut() = next);
}

/// The page is gone: nothing keeps sounding.
pub fn silence(app: &mut App) {
    play(app, None);
}

fn black(k: i32) -> bool {
    matches!(k.rem_euclid(12), 1 | 3 | 6 | 8 | 10)
}

/// The keys in `area` from `low` up: (key, where), the black ones last, as they lie on top.
fn piano(area: Rect, low: i32) -> Vec<(i32, Rect)> {
    let low = if black(low) { low - 1 } else { low };
    let n = (area.width() / 44.0).round().max(5.0);
    let w = area.width() / n;
    let (mut white, mut dark) = (Vec::new(), Vec::new());
    let mut k = low;
    while white.len() < n as usize && k < 128 {
        let x = area.left() + white.len() as f32 * w;
        if black(k) {
            dark.push((k, Rect::from_min_size(pos2(x - w * 0.32, area.top()), vec2(w * 0.64, area.height() * 0.58))));
        } else {
            white.push((k, Rect::from_min_size(pos2(x, area.top()), vec2(w - 1.0, area.height()))));
        }
        k += 1;
    }
    white.extend(dark);
    white
}

/// Sixteen pads, the lowest at the bottom left.
fn pads(area: Rect, low: i32) -> Vec<(i32, Rect)> {
    let (cols, rows) = if area.width() > area.height() * 2.0 { (8, 2) } else { (4, 4) };
    let s = vec2(area.width() / cols as f32, area.height() / rows as f32);
    let at = |i: i32| pos2(area.left() + (i % cols) as f32 * s.x, area.bottom() - (i / cols + 1) as f32 * s.y);
    (0..16).filter(|i| low + i < 128).map(|i| (low + i, Rect::from_min_size(at(i), s).shrink(3.0))).collect()
}

pub fn view(app: &mut App, ui: &mut Ui) {
    let track = app.daw.selected_track.and_then(|t| app.daw.project.track(t)).filter(|t| t.kind == crate::daw::project::TrackKind::Instrument).map(|t| (t.id, t.name.clone()));
    let Some((tid, name)) = track else {
        silence(app);
        ui.label(RichText::new("Tap an instrument track to play it here.").color(pal::text_dim()));
        return;
    };
    let (mut low, mut pad) = (LOW.get(), PADS.get());
    ui.horizontal(|ui| {
        for (p, l) in [(false, "Keys"), (true, "Pads")] {
            if ui.add(Button::new(l).selected(pad == p)).clicked() {
                pad = p;
            }
        }
        ui.separator();
        if ui.button("Oct -").hint("An octave down").clicked() {
            low -= 12;
        }
        ui.label(app.convention.midi_to_name(low));
        if ui.button("Oct +").hint("An octave up").clicked() {
            low += 12;
        }
        ui.add(egui::Label::new(RichText::new(name).color(pal::text_dim())).truncate());
    });
    low = low.clamp(0, 108);
    LOW.set(low);
    PADS.set(pad);
    let area = ui.available_rect_before_wrap();
    let area = if pad { area } else { area.with_max_y(area.bottom().min(area.top() + 260.0)) };
    let resp = ui.allocate_rect(area, Sense::click_and_drag());
    touch::instant(area);
    let keys = if pad { pads(area, low) } else { piano(area, low) };
    let mut at = touch::fingers(area);
    if at.is_empty() {
        // (a mouse)
        at.extend(resp.interact_pointer_pos().filter(|_| resp.is_pointer_button_down_on()));
    }
    let mut want: Vec<u8> = at.iter().filter_map(|p| keys.iter().rev().find(|k| k.1.contains(*p)).map(|k| k.0 as u8)).collect();
    want.sort_unstable();
    want.dedup();
    let p = ui.painter_at(area);
    for (k, r) in &keys {
        let down = want.contains(&(*k as u8));
        let dark = !pad && black(*k);
        let fill = if down { pal::key_down() } else if pad { pal::bg_raised() } else if dark { pal::key_black() } else { pal::key_white() };
        p.rect_filled(*r, cr(3.0), fill);
        p.rect_stroke(*r, cr(3.0), Stroke::new(lw(1.0), pal::bg_deep()), egui::StrokeKind::Inside);
        if pad {
            p.text(r.center(), Align2::CENTER_CENTER, app.convention.midi_to_name(*k), fid(13.0), super::color::polarity_text(fill));
        } else if k % 12 == 0 {
            p.text(r.center_bottom() - vec2(0.0, 6.0), Align2::CENTER_BOTTOM, app.convention.midi_to_name(*k), fid(11.0), pal::key_text());
        }
    }
    play(app, Some((tid, want)));
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every key is there once, the black ones on top of the white ones they lie between.
    #[test]
    fn keys_and_pads_lie_right() {
        let area = Rect::from_min_size(pos2(10.0, 20.0), vec2(400.0, 200.0));
        let k = piano(area, 60);
        let mut all: Vec<i32> = k.iter().map(|k| k.0).collect();
        all.sort();
        assert_eq!(all, (60..60 + all.len() as i32).collect::<Vec<_>>());
        let hit = |x: f32, y: f32| k.iter().rev().find(|k| k.1.contains(pos2(x, y))).map(|k| k.0);
        let w = 400.0 / 9.0;
        assert_eq!((hit(12.0, 200.0), hit(10.0 + w, 40.0), hit(10.0 + w * 1.5, 200.0)), (Some(60), Some(61), Some(62)));
        for a in [area, Rect::from_min_size(pos2(0.0, 0.0), vec2(700.0, 100.0))] {
            let p = pads(a, 36);
            assert_eq!(p.len(), 16);
            assert!(p.iter().all(|x| a.contains_rect(x.1)));
            assert!(p[0].1.top() > p[15].1.top(), "the lowest is at the bottom");
        }
        assert!(piano(area, 120).iter().chain(&pads(area, 120)).all(|k| k.0 < 128));
    }
}
