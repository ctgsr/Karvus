//! The Chorus builder window: type, pick or generate a sparta chorus pattern and lay it out
//! from the clips on number keys (`daw::chorus`, `DawState::build_chorus`).

use crate::app::App;
use crate::audio::AudioBuf;
use crate::daw::chorus::{self, GenOpts, Mistake, Preset, Rhythm, Song, Token};
use crate::daw::DawState;
use crate::ui::theme::*;
use crate::ui::{color, HintExt as _};
use egui::{pos2, vec2, Color32, Rect, RichText, Sense, Stroke, Ui};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

#[derive(Default)]
pub struct ChorusUi {
    pub open: bool,
    /// 0: pattern, 1: random.
    tab: u8,
    pub text: String,
    rhythm: Rhythm,
    /// The swing slider's value, kept while another rhythm is picked (0..1).
    swing: f32,
    /// The user's presets (read when the window opens).
    presets: Option<Vec<Preset>>,
    preset: Option<String>,
    save_name: String,
    /// Waiting for a second click: replace / delete this preset.
    confirm_replace: bool,
    confirm_delete: bool,
    gen_opts: Option<GenOpts>,
    generated: String,
    msg: Option<(bool, String)>,
    /// The step picked in the blocks (its index in the text).
    sel: Option<usize>,
    /// A block's right edge being dragged: its step, the beat it was grabbed at and the
    /// step's length then (in 16ths).
    drag: Option<(usize, f64, f64)>,
    /// Earlier texts, for Undo.
    history: Vec<String>,
    replace: bool,
    /// The Listen button is on.
    listening: bool,
    heard: Option<Listen>,
}

/// The pattern being listened to.
struct Listen {
    /// What it plays, and when that last changed.
    text: String,
    rhythm: Rhythm,
    changed: f64,
    /// Where the chorus would go (for the tempo there).
    at: f64,
    rx: Option<Receiver<AudioBuf>>,
    playing: Option<Arc<AudioBuf>>,
    beats: f64,
    /// The beat being heard.
    now: Option<f64>,
}

impl ChorusUi {
    /// Change the text from a button or a block (Undo brings the old one back).
    fn put(&mut self, text: String) {
        if text != self.text {
            self.history.push(std::mem::replace(&mut self.text, text));
            if self.history.len() > 200 {
                self.history.remove(0);
            }
            self.preset = None;
            self.msg = None;
        }
    }
}

pub fn open(c: &mut ChorusUi) {
    c.open = true;
    if c.text.is_empty() {
        c.text = chorus::BUILTIN[1].1.to_string();
        c.preset = Some(chorus::BUILTIN[1].0.to_string());
    }
}

pub fn window(app: &mut App, ui: &mut Ui) {
    if !app.daw.chorus.open {
        return;
    }
    let mut open = !crate::ui::back(ui.ctx());
    crate::ui::place(
        egui::Window::new("Chorus builder")
            .id(egui::Id::NULL.with("karvus_chorus"))
            .open(&mut open)
            .default_pos(ui.ctx().content_rect().center() - egui::vec2(260.0, 200.0))
            .collapsible(false)
            .resizable([true, false])
            .default_width(crate::ui::fit(ui, 680.0))
            .min_width(crate::ui::fit(ui, 520.0)),
        ui.ctx(),
        true,
    )
    .show(ui.ctx(), |ui| body(app, ui));
    app.daw.chorus.open = open;
}

fn body(app: &mut App, ui: &mut Ui) {
    let c = &mut app.daw.chorus;
    if c.presets.is_none() {
        c.presets = Some(chorus::load_presets());
    }
    ui.horizontal(|ui| {
        ui.selectable_value(&mut c.tab, 0, "Pattern");
        ui.selectable_value(&mut c.tab, 1, "Random");
    });
    ui.separator();
    if c.tab == 1 {
        random(app, ui);
    } else {
        pattern(&mut app.daw, ui);
    }
}

/// Every frame: runs the Listen loop, and stops it with the window or when the song plays.
pub fn tick(app: &mut App, ctx: &egui::Context) {
    let c = &app.daw.chorus;
    if !c.listening && c.heard.is_none() {
        return;
    }
    if c.listening && c.heard.is_none() {
        // the button was just clicked: the song makes room
        app.daw.engine.shared.stop();
    }
    // something else took the player over, or it was stopped
    let taken = c.heard.as_ref().and_then(|h| h.playing.as_ref()).is_some_and(|b| {
        app.player.as_ref().is_none_or(|p| {
            let s = p.state.lock();
            !s.playing || s.buf.as_ref().is_none_or(|x| !Arc::ptr_eq(x, b))
        })
    });
    let off = !c.listening || !c.open || app.mode != crate::app::Mode::Daw || app.player.is_none();
    if off || taken || app.daw.engine.shared.is_playing() {
        if !taken && app.daw.chorus.heard.as_ref().is_some_and(|h| h.playing.is_some()) {
            app.stop();
        }
        if app.player.is_none() {
            app.daw.chorus.msg = Some((false, "No sound card to play through".into()));
        }
        app.daw.chorus.listening = false;
        app.daw.chorus.heard = None;
        return;
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(33));
    let now = ctx.input(|i| i.time);
    let at = build_at(&app.daw);
    let d = &mut app.daw;
    let first = d.chorus.heard.is_none();
    let (text, rhythm) = (d.chorus.text.clone(), d.chorus.rhythm);
    let h = d.chorus.heard.get_or_insert_with(|| Listen { text: String::new(), rhythm, changed: f64::MIN, at, rx: None, playing: None, beats: 0.0, now: None });
    if h.text != text || h.rhythm != rhythm {
        h.text = text.clone();
        h.rhythm = rhythm;
        // wait for the typing to pause (the first one starts at once)
        h.changed = if first { now - 1.0 } else { now };
    }
    let at = h.at;
    if h.changed.is_finite() && h.changed > f64::MIN && now - h.changed > 0.3 && h.rx.is_none() {
        h.changed = f64::MIN;
        // while the text has a mistake in it, the last good loop goes on
        if let Ok(song) = chorus::parse_song(&text) {
            match d.chorus_loop(&song.tokens(), rhythm, at) {
                Ok(l) => {
                    let (tx, rx) = channel();
                    let c2 = ctx.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send((l.render)());
                        c2.request_repaint();
                    });
                    if let Some(h) = &mut d.chorus.heard {
                        h.rx = Some(rx);
                        h.beats = l.beats;
                    }
                    d.chorus.msg = None;
                }
                Err(e) => {
                    d.chorus.msg = Some((false, e));
                    if first {
                        d.chorus.listening = false;
                    }
                }
            }
        }
    }
    let (from, sr) = (app.daw.beat_to_sample(at), app.daw.sr());
    let Some(h) = &mut app.daw.chorus.heard else { return };
    let Some(p) = &app.player else { return };
    if let Some(Ok(b)) = h.rx.as_ref().map(|r| r.try_recv()) {
        h.rx = None;
        let b = Arc::new(b);
        // an edit comes in where the loop is, not from the top
        let pos = h.playing.as_ref().and_then(|_| p.position()).unwrap_or(0);
        p.play(b.clone(), 0, b.len(), 1.0, true);
        p.state.lock().pos = (pos % b.len().max(1)) as f64;
        h.playing = Some(b);
    }
    let pos = h.playing.as_ref().and_then(|b| p.position().map(|pos| pos as f64 * sr / b.sample_rate.max(1) as f64));
    let now = pos.map(|pos| app.daw.sample_to_beat(from + pos) - at);
    if let Some(h) = &mut app.daw.chorus.heard {
        h.now = now;
    }
}

/// Where Build puts the chorus: the playhead, on the grid.
fn build_at(d: &DawState) -> f64 {
    crate::ui::daw::snap_beat(d.position_beats().max(0.0), d.snap.max(0.0))
}

/// The colour a clip number has here.
fn clip_color(k: u8) -> Color32 {
    crate::ui::daw::track_color(k.wrapping_sub(1) as usize)
}

/// The pattern text: steps in their clip's colour, a mistake underlined and marked.
fn highlight(ui: &Ui, text: &str, song: &Result<Song, Mistake>, wrap: f32) -> Arc<egui::Galley> {
    use egui::text::{LayoutJob, TextFormat};
    let font = egui::TextStyle::Monospace.resolve(ui.style());
    let mut job = LayoutJob::default();
    job.wrap.max_width = wrap;
    let plain = TextFormat { font_id: font, color: pal::text(), ..Default::default() };
    let format = |i: usize| match song {
        Ok(s) => match s.items.iter().find(|x| x.span.contains(&i)) {
            Some(x) if x.tok.is_rest() => TextFormat { color: pal::text_dim(), ..plain.clone() },
            Some(x) => TextFormat { color: color::blend(pal::text(), clip_color(x.tok.clip), 0.75), ..plain.clone() },
            None => plain.clone(),
        },
        Err(m) if m.at == i => TextFormat { color: pal::warn(), background: pal::warn().gamma_multiply(0.25), underline: Stroke::new(lw(1.5), pal::warn()), ..plain.clone() },
        Err(_) => plain.clone(),
    };
    let mut buf = [0u8; 4];
    for (i, ch) in text.chars().enumerate() {
        job.append(ch.encode_utf8(&mut buf), 0.0, format(i));
    }
    ui.fonts_mut(|f| f.layout_job(job))
}

/// Something done to the blocks.
#[derive(Debug, PartialEq)]
enum Touch {
    Pick(usize),
    Grab(usize, f64, f64),
    /// The grabbed step's new length in 16ths.
    Length(usize, f64),
    Drop,
}

/// The pattern as blocks: rows of whole bars, the parts under each other.
fn blocks(ui: &mut Ui, song: &Song, c: &ChorusUi, bpb: f64, names: &[Option<String>]) -> Option<Touch> {
    let steps = song.steps();
    let lays: Vec<Vec<(f64, f64)>> = steps.iter().map(|p| chorus::layout(&p.iter().map(|x| x.1).collect::<Vec<Token>>(), c.rhythm)).collect();
    let total = lays.iter().filter_map(|l| l.last()).map(|(s, l)| s + l).fold(0.0, f64::max);
    if total <= 0.0 {
        return None;
    }
    let bars = (total / bpb - 1e-6).ceil().max(1.0);
    let width = ui.available_width() - 14.0;
    let per_row = (width as f64 / (62.0 * bpb)).floor().clamp(1.0, bars.min(4.0)) * bpb;
    let rows = (total / per_row - 1e-6).ceil().max(1.0) as usize;
    let (lane, gap) = (ts(26.0), 8.0);
    let row_h = lane * steps.len() as f32 + gap;
    let mut touch = None;
    egui::ScrollArea::vertical().id_salt("chorus_blocks").max_height(240.0).auto_shrink([false, true]).show(ui, |ui| {
        let (area, resp) = ui.allocate_exact_size(vec2(width, row_h * rows as f32), Sense::click_and_drag());
        let resp = resp.hint("Click a step to change it; drag its right edge for its length");
        let px = width / per_row as f32;
        let p = ui.painter_at(area.expand(1.0));
        let row_top = |r: usize| area.top() + r as f32 * row_h;
        for r in 0..rows {
            let o = pos2(area.left(), row_top(r));
            p.rect_filled(Rect::from_min_size(o, vec2(width, row_h - gap)), cr(3.0), pal::bg_deep());
            for b in 0..=per_row.round() as usize {
                let x = (o.x + b as f32 * px).min(area.right() - 0.5);
                let bar = (b as f64 % bpb).abs() < 1e-6;
                p.vline(x, o.y..=o.y + row_h - gap, Stroke::new(lw(1.0), if bar { pal::bar_line() } else { pal::beat_line() }));
            }
        }
        // where each block is: (item, its rect, whether its end is in this row)
        let mut rects: Vec<(usize, Rect, bool)> = Vec::new();
        for (pi, part) in steps.iter().enumerate() {
            for ((item, t), (s, l)) in part.iter().zip(&lays[pi]) {
                let (first, last) = ((s / per_row + 1e-6) as usize, ((s + l) / per_row - 1e-6).max(0.0) as usize);
                let playing = c.heard.as_ref().and_then(|h| h.now).is_some_and(|n| n >= *s && n < s + l);
                for r in first..=last {
                    let (a, b) = ((s - r as f64 * per_row).max(0.0), (s + l - r as f64 * per_row).min(per_row));
                    let rect = Rect::from_min_max(
                        pos2(area.left() + a as f32 * px, row_top(r) + pi as f32 * lane + 1.0),
                        pos2(area.left() + b as f32 * px - 1.0, row_top(r) + (pi + 1) as f32 * lane - 1.0),
                    );
                    rects.push((*item, rect, r == last));
                    let mut edge = Stroke::NONE;
                    if t.is_rest() {
                        edge = Stroke::new(lw(1.0), pal::text_dim().gamma_multiply(0.25));
                    } else {
                        let fill = color::blend(pal::bg_deep(), clip_color(t.clip), 0.25 + 0.75 * t.level);
                        let fill = if playing { color::hovered(fill) } else { fill };
                        p.rect_filled(rect, cr(3.0), fill);
                        let mut s = t.clip.to_string();
                        if t.back {
                            s.push('<');
                        }
                        if t.flip {
                            s.push('!');
                        }
                        if t.vibrato {
                            s.push('~');
                        }
                        if t.pitch != 0 {
                            s += &format!("{:+}", t.pitch);
                        }
                        if rect.width() > 60.0 {
                            if let Some(n) = names.get(t.clip as usize).and_then(|n| n.as_ref()) {
                                s += &format!(" {n}");
                            }
                        }
                        p.with_clip_rect(rect.intersect(p.clip_rect())).text(rect.left_center() + vec2(3.0, 0.0), egui::Align2::LEFT_CENTER, s, fid(10.5), color::polarity_text(fill));
                    }
                    if playing && !t.is_rest() || c.sel == Some(*item) {
                        edge = Stroke::new(lw(1.5), pal::text());
                    }
                    p.rect_stroke(rect, cr(3.0), edge, egui::StrokeKind::Inside);
                }
            }
        }
        if let Some((x, r)) = c.heard.as_ref().and_then(|h| h.now).map(|n| ((n % per_row) as f32 * px, (n / per_row) as usize)) {
            if r < rows {
                backdrop::playhead(&p, area.left() + x, egui::Rangef::new(row_top(r), row_top(r) + row_h - gap), Stroke::new(lw(1.5), pal::playhead()));
            }
        }
        // the edge zone is narrow on short blocks, so they can still be clicked
        let find = |q: egui::Pos2| {
            let near = |r: &Rect| (r.width() * 0.3).min(6.0);
            let edge = rects.iter().find(|(_, r, end)| *end && r.y_range().contains(q.y) && (q.x - r.right()).abs() <= near(r)).map(|x| (x.0, true));
            edge.or(rects.iter().find(|(_, r, _)| r.contains(q)).map(|x| (x.0, false)))
        };
        let beat = |q: egui::Pos2| {
            let r = ((q.y - area.top()) / row_h).floor().clamp(0.0, rows as f32 - 1.0) as f64;
            r * per_row + ((q.x - area.left()) / px) as f64
        };
        if c.drag.is_some() || resp.hover_pos().and_then(find).is_some_and(|x| x.1) {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeHorizontal);
        }
        let origin = ui.input(|i| i.pointer.press_origin());
        if let Some((i, from, len)) = c.drag {
            if let Some(q) = resp.interact_pointer_pos() {
                let scale = if c.rhythm == Rhythm::Triplets { 1.5 } else { 1.0 };
                touch = Some(Touch::Length(i, len + (beat(q) - from) * 4.0 * scale));
            }
            if resp.drag_stopped() || !ui.input(|i| i.pointer.any_down()) {
                touch = Some(Touch::Drop);
            }
        } else if resp.drag_started() {
            if let Some((q, (i, true))) = origin.and_then(|q| Some((q, find(q)?))) {
                touch = Some(Touch::Grab(i, beat(q), song.items[i].slots()));
            }
        } else if resp.clicked() {
            touch = resp.interact_pointer_pos().and_then(find).map(|x| Touch::Pick(x.0));
        }
    });
    touch
}

/// The written length nearest to `slots` 16ths.
fn nearest_sub(slots: f64) -> u8 {
    let s = slots.max(0.1);
    [4u8, 8, 16, 32, 64].into_iter().min_by(|a, b| (16.0 / *a as f64 / s).ln().abs().total_cmp(&(16.0 / *b as f64 / s).ln().abs())).unwrap_or(16)
}

/// The picked step's clip, length and marks. Returns the new text if something changed.
fn step_row(ui: &mut Ui, text: &str, song: &Song, i: usize, sel: &mut Option<usize>) -> Option<String> {
    let x = &song.items[i];
    let (mut t, mut roll) = (x.tok, x.roll);
    let sparta = song.sparta();
    let mut new = None;
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("Step").strong());
        for k in 0..=9u8 {
            let label = if k == 0 { "Rest".to_string() } else { k.to_string() };
            ui.selectable_value(&mut t.clip, k, label);
        }
        ui.separator();
        if roll > 0 {
            ui.add(egui::DragValue::new(&mut roll).range(1..=9).speed(0.05).suffix(" × 32nd")).hint("How many 32nds it plays");
        } else {
            for (sub, label) in [(4, "4th"), (8, "8th"), (16, "16th"), (32, "32nd"), (64, "64th")] {
                ui.selectable_value(&mut t.sub, sub, label);
            }
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.checkbox(&mut t.back, "Backwards").hint("Plays the step backwards, with its picture (<). MIDI clips: their notes in reverse order");
        ui.checkbox(&mut t.flip, "Flip picture").hint("Turns the picture left to right (!)");
        ui.checkbox(&mut t.vibrato, "Vibrato").hint("A wobble in pitch (~), on audio clips");
        let mut p = t.pitch as i32;
        if ui.add(egui::DragValue::new(&mut p).range(-24..=24).speed(0.1).prefix("Pitch ").suffix(" st")).hint("Semitones up or down; the length stays (^3, ^-5)").changed() {
            t.pitch = p as i8;
        }
        let mut l = (t.level * 100.0).round();
        if ui.add(egui::DragValue::new(&mut l).range(0.0..=100.0).speed(0.5).prefix("Level ").suffix(" %")).hint("Volume and opacity").changed() {
            t.level = l / 100.0;
        }
        ui.separator();
        if ui.button("Add after").hint("Another 16th of this clip after this step").clicked() {
            let next = Token::note(x.tok.clip, 16);
            new = Some(chorus::rewrite(text, song, &[(i, chorus::item_text(&x.tok, x.roll, sparta) + &chorus::item_text(&next, 0, sparta))]));
            *sel = Some(i + 1);
        }
        if ui.button("Delete").hint("Take this step out").clicked() {
            new = Some(chorus::rewrite(text, song, &[(i, String::new())]));
            *sel = None;
        }
    });
    if new.is_none() && (t, roll) != (x.tok, x.roll) {
        new = Some(chorus::rewrite(text, song, &[(i, chorus::item_text(&t, roll, sparta))]));
    }
    new
}

/// What the symbols mean, in both notations.
fn legend(ui: &mut Ui) {
    egui::CollapsingHeader::new("Symbols").id_salt("chorus_legend").show(ui, |ui| {
        egui::Grid::new("chorus_symbols").num_columns(4).spacing([14.0, 3.0]).show(ui, |ui| {
            let rows: [(&str, &str, &str, &str); 8] = [
                ("1-9", "the clip on that number key", "~", "vibrato"),
                ("_", "16th rest", "(50%)", "volume and opacity"),
                ("1", "16th", "<", "backwards"),
                ("1- or 1*", "8th", "!", "picture flipped"),
                ("1+ or 1' 1#", "32nd", "^3  ^-5  ^(12)", "pitch in semitones"),
                ("_+ or /", "32nd rest", "[11_1]x4", "repeat a group"),
                ("1--  1++", "4th, 64th", "&", "another part, played together"),
                ("1x  1x6", "32nds: fills the note, or that many", "space  |", "ignored, for reading"),
            ];
            for (a, b, c, d) in rows {
                ui.label(RichText::new(a).monospace());
                ui.label(RichText::new(b).small().color(pal::text_dim()));
                ui.label(RichText::new(c).monospace());
                ui.label(RichText::new(d).small().color(pal::text_dim()));
                ui.end_row();
            }
        });
    });
}

fn rhythm_label(r: Rhythm) -> String {
    match r {
        Rhythm::Normal => "Normal".into(),
        Rhythm::Triplets => "Triplets".into(),
        Rhythm::Swing(s) => format!("Swing {:.0}%", s * 100.0),
    }
}

fn pattern(d: &mut DawState, ui: &mut Ui) {
    // the clip on each number key
    let names: Vec<Option<String>> = (0..=9u8).map(|k| d.clip_on_key(k).map(|(_, c)| c.name.clone())).collect();
    let bpb = d.project.beats_per_bar.max(1) as f64;
    let c = &mut d.chorus;
    let user = c.presets.clone().unwrap_or_default();
    // presets
    ui.horizontal(|ui| {
        ui.label("Preset");
        let shown = c.preset.clone().unwrap_or_else(|| "(typed)".into());
        egui::ComboBox::from_id_salt(egui::Id::NULL.with("chorus_preset")).selected_text(shown).width(250.0).show_ui(ui, |ui| {
            for (name, p) in chorus::BUILTIN.iter().chain(chorus::MORE) {
                if ui.selectable_label(c.preset.as_deref() == Some(name), *name).clicked() {
                    c.put(p.to_string());
                    c.preset = Some(name.to_string());
                    c.sel = None;
                    c.rhythm = if name.contains("Triplet") { Rhythm::Triplets } else { Rhythm::Normal };
                    c.confirm_delete = false;
                }
            }
            if !user.is_empty() {
                ui.separator();
                ui.label(RichText::new("Saved presets").small().color(pal::text_dim()));
                for p in &user {
                    if ui.selectable_label(c.preset.as_deref() == Some(&p.name), &p.name).clicked() {
                        c.put(p.pattern.clone());
                        c.preset = Some(p.name.clone());
                        c.sel = None;
                        c.rhythm = p.rhythm;
                        if let Rhythm::Swing(s) = p.rhythm {
                            c.swing = s;
                        }
                        c.confirm_delete = false;
                    }
                }
            }
        });
        let own = c.preset.as_ref().is_some_and(|n| user.iter().any(|p| &p.name == n));
        if own {
            let label = if c.confirm_delete { "Really delete?" } else { "Delete" };
            if ui.button(label).hint("Remove this saved preset for good (click twice)").clicked() {
                if c.confirm_delete {
                    let name = c.preset.take().unwrap_or_default();
                    let list: Vec<Preset> = user.iter().filter(|p| p.name != name).cloned().collect();
                    c.msg = Some(match chorus::save_presets(&list) {
                        Ok(()) => (true, format!("Deleted \"{name}\"")),
                        Err(e) => (false, format!("Could not save the presets: {e}")),
                    });
                    c.presets = Some(list);
                    c.confirm_delete = false;
                } else {
                    c.confirm_delete = true;
                }
            }
        }
    });

    // the pattern
    ui.add_space(4.0);
    let mut lay = |ui: &Ui, t: &dyn egui::TextBuffer, wrap: f32| highlight(ui, t.as_str(), &chorus::parse_song(t.as_str()), wrap);
    let r = ui.add(egui::TextEdit::multiline(&mut c.text).font(egui::TextStyle::Monospace).desired_rows(3).desired_width(f32::INFINITY).hint_text("11_11_111_1_1_11222_2_222_222_2_").layouter(&mut lay));
    if r.hint("Type or paste a pattern: 1–9 play the clips on the number keys, _ rests. All the symbols are listed below").changed() {
        c.preset = None;
        c.confirm_delete = false;
        c.sel = None;
        c.drag = None;
    }
    legend(ui);

    // what it says
    let parsed = chorus::parse_song(&c.text);
    let mut ok = false;
    match &parsed {
        Err(e) => {
            ui.label(RichText::new(e.to_string()).color(pal::warn()));
        }
        Ok(song) => {
            let parts = song.tokens();
            let keys = chorus::keys(&parts.concat());
            let beats: f64 = parts.iter().filter_map(|t| chorus::layout(t, c.rhythm).last().map(|(s, l)| s + l)).fold(0.0, f64::max);
            let missing: Vec<String> = keys.iter().filter(|k| names[**k as usize].is_none()).map(|k| k.to_string()).collect();
            let bars = beats / bpb;
            let used: Vec<String> = keys.iter().map(|k| match &names[*k as usize] {
                Some(n) => format!("{k}: {n}"),
                None => format!("{k}: –"),
            }).collect();
            let several = if parts.len() > 1 { format!("{} parts  ·  ", parts.len()) } else { String::new() };
            ui.add(egui::Label::new(RichText::new(format!("{several}{} steps  ·  {beats:.2} beats ({bars:.2} bars)  ·  {}", parts.iter().map(|p| p.len()).sum::<usize>(), used.join("  "))).small()).truncate());
            if keys.is_empty() {
                ui.label(RichText::new("The pattern plays no clips").color(pal::warn()));
            } else if !missing.is_empty() {
                ui.label(RichText::new(format!("No clip on number key {}: right-click a clip > Number key, or select it and press Alt+number", missing.join(", "))).color(pal::warn()));
            } else {
                ok = true;
            }
            // the blocks, and the step picked in them
            c.sel = c.sel.filter(|i| *i < song.items.len());
            c.drag = c.drag.filter(|d| d.0 < song.items.len());
            match blocks(ui, song, c, bpb, &names) {
                Some(Touch::Pick(i)) => c.sel = if c.sel == Some(i) { None } else { Some(i) },
                Some(Touch::Grab(i, beat, len)) => {
                    c.drag = Some((i, beat, len));
                    c.sel = Some(i);
                    // one Undo for the whole drag
                    c.history.push(c.text.clone());
                }
                Some(Touch::Length(i, len)) => {
                    let x = &song.items[i];
                    let (mut t, mut roll) = (x.tok, x.roll);
                    if roll > 0 {
                        roll = (len * 2.0).round().clamp(1.0, 9.0) as u8;
                    } else {
                        t.sub = nearest_sub(len);
                    }
                    if (t.sub, roll) != (x.tok.sub, x.roll) {
                        c.text = chorus::rewrite(&c.text, song, &[(i, chorus::item_text(&t, roll, song.sparta()))]);
                        c.preset = None;
                    }
                }
                Some(Touch::Drop) => {
                    c.drag = None;
                    if c.history.last() == Some(&c.text) {
                        c.history.pop();
                    }
                }
                None => {
                    if let Some(i) = c.sel {
                        let mut sel = c.sel;
                        let new = step_row(ui, &c.text, song, i, &mut sel);
                        c.sel = sel;
                        if let Some(t) = new {
                            c.put(t);
                        }
                    }
                }
            }
        }
    }

    // rhythm and the tools
    ui.add_space(4.0);
    crate::ui::wrapped(ui, |ui| {
        if ui.add_enabled(!c.history.is_empty(), egui::Button::new("Undo")).hint("Back to the pattern before the last button, block or preset").clicked() {
            if let Some(t) = c.history.pop() {
                c.text = t;
                c.preset = None;
                c.sel = None;
            }
        }
        if ui.add_enabled(parsed.is_ok(), egui::Button::new("Variation")).hint("Change a few steps and keep the feel and the length. Click again for more").clicked() {
            // now and then nothing fits: try again
            if let Some(t) = (0..8).filter_map(|_| chorus::vary(&c.text, chorus::random_seed()).ok()).find(|t| *t != c.text) {
                c.put(t);
                c.sel = None;
            }
        }
        if ui.add_enabled(parsed.is_ok(), egui::Button::new("Reverse")).hint("Flip the order of the steps (each keeps its own length and marks)").clicked() {
            if let Ok(t) = chorus::reverse(&c.text) {
                c.put(t);
                c.sel = None;
            }
        }
        let sparta = parsed.as_ref().is_ok_and(|s| s.sparta());
        let r = ui.add_enabled(parsed.is_ok(), egui::Button::new(if sparta { "To - + style" } else { "To * ' style" }));
        if r.hint("Write the same pattern in the other notation: 1- 1+ _+ or 1* 1' /").clicked() {
            if let Ok(t) = chorus::convert(&c.text, !sparta) {
                c.put(t);
            }
        }
        ui.separator();
        ui.label("Rhythm");
        egui::ComboBox::from_id_salt(egui::Id::NULL.with("chorus_rhythm")).selected_text(match c.rhythm {
            Rhythm::Normal => "Normal",
            Rhythm::Triplets => "Triplets",
            Rhythm::Swing(_) => "Swing",
        }).show_ui(ui, |ui| {
            ui.selectable_value(&mut c.rhythm, Rhythm::Normal, "Normal");
            ui.selectable_value(&mut c.rhythm, Rhythm::Triplets, "Triplets").hint("Every length ×2/3: three notes in the space of two");
            if ui.selectable_label(matches!(c.rhythm, Rhythm::Swing(_)), "Swing").hint("Every second 16th comes later; each 8th keeps its length").clicked() {
                c.rhythm = Rhythm::Swing(c.swing);
            }
        });
        if let Rhythm::Swing(s) = c.rhythm {
            let mut pct = s * 100.0;
            if ui.add(egui::Slider::new(&mut pct, 0.0..=100.0).suffix(" %").fixed_decimals(0)).hint("0 %: straight 16ths; 100 %: a dotted 16th and a 32nd").changed() {
                c.swing = pct / 100.0;
                c.rhythm = Rhythm::Swing(c.swing);
            }
        }
    });

    // save
    crate::ui::wrapped(ui, |ui| {
        ui.label("Save as");
        if ui.add(egui::TextEdit::singleline(&mut c.save_name).desired_width(200.0).hint_text("name")).changed() {
            c.confirm_replace = false;
        }
        let name = c.save_name.trim().to_string();
        let exists = user.iter().any(|p| p.name == name);
        let builtin = chorus::BUILTIN.iter().chain(chorus::MORE).any(|(n, _)| *n == name);
        let label = if exists && c.confirm_replace { format!("Replace \"{name}\"?") } else { "Save".into() };
        let can = !name.is_empty() && !builtin && parsed.is_ok();
        let r = ui.add_enabled(can, egui::Button::new(label)).hint(if builtin { "That's a built-in preset's name" } else { "Keep this pattern and its rhythm as a preset" });
        if r.clicked() {
            if exists && !c.confirm_replace {
                c.confirm_replace = true;
            } else {
                let mut list: Vec<Preset> = user.iter().filter(|p| p.name != name).cloned().collect();
                list.push(Preset { name: name.clone(), pattern: c.text.trim().to_string(), rhythm: c.rhythm });
                c.msg = Some(match chorus::save_presets(&list) {
                    Ok(()) => (true, format!("Saved \"{name}\"")),
                    Err(e) => (false, format!("Could not save the presets: {e}")),
                });
                c.presets = Some(list);
                c.preset = Some(name);
                c.confirm_replace = false;
                c.save_name.clear();
            }
        }
    });

    // build
    ui.add_space(6.0);
    let at = build_at(d);
    let (bar, beat) = d.project.tempo().bar_at(at);
    crate::ui::wrapped(ui, |ui| {
        let on = d.chorus.listening;
        let r = ui.add_enabled(ok || on, egui::Button::new(RichText::new(if on { "Stop" } else { "Listen" }).strong()).selected(on).min_size(vec2(80.0, 26.0)));
        if r.hint("Loop the pattern with your clips, without changing the project. Edits are heard as you make them").clicked() {
            d.chorus.listening = !on;
        }
        let b = ui.add_enabled(ok, egui::Button::new(RichText::new("Build at the playhead").strong()).min_size(vec2(170.0, 26.0)));
        if b.hint("Copies of the numbered clips go on their tracks, one per step, trimmed to it; the playhead moves to the end").clicked() {
            if let Ok(song) = &parsed {
                let (rhythm, replace) = (d.chorus.rhythm, d.chorus.replace);
                d.chorus.listening = false;
                d.chorus.msg = Some(match d.build_chorus(&song.tokens(), rhythm, at, replace) {
                    Ok((n, _)) => (true, format!("Placed {n} clips ({})", rhythm_label(rhythm))),
                    Err(e) => (false, e),
                });
            }
        }
        ui.label(RichText::new(format!("bar {}, beat {:.2}", bar + 1, beat + 1.0)).small().color(pal::text_dim()));
        ui.checkbox(&mut d.chorus.replace, "Replace the old chorus").hint("First removes the copies of these clips (same name and track, no number key) that start where the new chorus goes. Undo brings them back");
    });
    if let Some((good, m)) = &d.chorus.msg {
        ui.label(RichText::new(m).small().color(if *good { pal::text_dim() } else { pal::warn() }));
    }
}

fn random(app: &mut App, ui: &mut Ui) {
    let c = &mut app.daw.chorus;
    let o = c.gen_opts.get_or_insert_with(GenOpts::default);
    ui.label(RichText::new("Builds 4-beat phrases out of chorus habits: runs of one clip, X+_+ bursts, 1+4+4+4+ / 2+5+5+5+ stutters (4 and 5 only play like that), and short rests. Never more than four of one clip as 16ths in a row.").small().color(pal::text_dim()));
    ui.add_space(4.0);
    crate::ui::wrapped(ui, |ui| {
        ui.label("Clips");
        for k in 1..=9u8 {
            let mut on = o.pool.contains(&k);
            if ui.checkbox(&mut on, k.to_string()).changed() {
                if on {
                    o.pool.push(k);
                    o.pool.sort();
                } else {
                    o.pool.retain(|x| *x != k);
                }
            }
        }
    });
    egui::Grid::new(egui::Id::NULL.with("chorus_gen")).num_columns(2).show(ui, |ui| {
        ui.label("Phrases");
        ui.add(egui::Slider::new(&mut o.phrases, 1..=16)).hint("How many 4-beat phrases");
        ui.end_row();
        let pct = |ui: &mut Ui, label: &str, v: &mut f64, max: f64, hint: &str| {
            ui.label(label);
            let mut p = *v * 100.0;
            if ui.add(egui::Slider::new(&mut p, 0.0..=max).suffix(" %").fixed_decimals(0)).hint(hint).changed() {
                *v = p / 100.0;
            }
            ui.end_row();
        };
        pct(ui, "Note length", &mut o.bias, 100.0, "0 %: mostly 16ths (the classic sound); 100 %: mostly 8ths");
        pct(ui, "Rests", &mut o.rest, 50.0, "Chance of a short rest (never longer than a 16th in a row)");
        pct(ui, "Repeats", &mut o.repeat, 100.0, "Chance of a run of the same clip (2–4 16ths)");
        pct(ui, "Vibrato", &mut o.vibrato, 20.0, "Now and then a note with vibrato (~)");
        pct(ui, "Level dips", &mut o.level, 20.0, "Now and then a note at 50 % or 75 %");
    });
    ui.add_space(4.0);
    let mut take = false;
    crate::ui::wrapped(ui, |ui| {
        if ui.button(RichText::new("Generate").strong()).clicked() {
            match chorus::generate(o, chorus::random_seed()) {
                Ok(t) => {
                    c.generated = chorus::to_text(&t);
                    c.msg = None;
                }
                Err(e) => c.msg = Some((false, e)),
            }
        }
        if ui.add_enabled(!c.generated.is_empty(), egui::Button::new("Use this pattern")).hint("Send it to the Pattern tab").clicked() {
            take = true;
        }
    });
    if take {
        c.put(c.generated.clone());
        c.sel = None;
        c.tab = 0;
    }
    if !c.generated.is_empty() {
        ui.add(egui::TextEdit::multiline(&mut c.generated).font(egui::TextStyle::Monospace).desired_rows(3).desired_width(f32::INFINITY));
    }
    if let Some((false, m)) = &c.msg {
        ui.label(RichText::new(m).small().color(pal::warn()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, Pos2, RawInput};

    struct Page {
        ctx: egui::Context,
        d: DawState,
        t: f64,
    }

    impl Page {
        fn new(text: &str) -> Self {
            let mut d = DawState::new();
            d.chorus.presets = Some(Vec::new());
            d.chorus.text = text.into();
            let mut p = Self { ctx: egui::Context::default(), d, t: 0.0 };
            p.frame(vec![]);
            p.frame(vec![]);
            p
        }
        /// One frame; the painted texts and where they are.
        fn frame(&mut self, events: Vec<Event>) -> Vec<(String, Pos2)> {
            self.t += 1.0 / 60.0;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(700.0, 900.0))), time: Some(self.t), events, ..Default::default() };
            let d = &mut self.d;
            let out = self.ctx.run_ui(input, |ui| pattern(d, ui));
            out.shapes.iter().filter_map(|s| if let egui::Shape::Text(x) = &s.shape { Some((x.galley.text().to_string(), x.visual_bounding_rect().center())) } else { None }).collect()
        }
        fn find(&mut self, label: &str, nth: usize) -> Pos2 {
            let l = self.frame(vec![]);
            l.iter().filter(|x| x.0 == label).nth(nth).unwrap_or_else(|| panic!("no '{label}' in {l:?}")).1
        }
        fn drag(&mut self, from: Pos2, to: Pos2) {
            let button = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() };
            self.frame(vec![Event::PointerMoved(from)]);
            self.frame(vec![button(from, true)]);
            for i in 1..=4 {
                self.frame(vec![Event::PointerMoved(from + (to - from) * (i as f32 / 4.0))]);
            }
            self.frame(vec![button(to, false)]);
            self.frame(vec![]);
        }
        fn click(&mut self, label: &str, nth: usize) {
            let p = self.find(label, nth);
            self.drag(p, p);
        }
    }

    #[test]
    fn blocks_edit_the_text() {
        let mut p = Page::new("1-2- 3-_- | 1--2--");
        // a block opens its step's row, which changes the text
        p.click("2", 0);
        assert_eq!(p.d.chorus.sel, Some(1));
        p.click("Backwards", 0);
        assert_eq!(p.d.chorus.text, "1-2-< 3-_- | 1--2--");
        p.click("32nd", 0);
        assert_eq!(p.d.chorus.text, "1-2+< 3-_- | 1--2--");
        p.click("Undo", 0);
        p.click("Undo", 0);
        assert_eq!(p.d.chorus.text, "1-2- 3-_- | 1--2--");
        // the right edge of the last block (a 4th): half as long
        p.d.chorus.sel = None;
        let song = chorus::parse_song(&p.d.chorus.text).unwrap();
        assert_eq!(song.items.len(), 6);
        let (a, b) = (p.find("1", 0), p.find("1", 1));
        // 1 and 1-- start two beats apart
        let beat = (b.x - a.x) / 2.0;
        // texts start 3 points into their block: the first block's left edge is the row's
        let left = a.x - 3.0 - 3.0;
        let end = Pos2::new(left + beat * 4.0, a.y);
        p.drag(end + vec2(-4.0, 0.0), end + vec2(-4.0 - beat * 0.5, 0.0));
        assert_eq!(p.d.chorus.text, "1-2- 3-_- | 1--2-");
        assert_eq!(p.d.chorus.history.len(), 1, "a drag is one undo");
        // buttons
        p.click("To * ' style", 0);
        assert_eq!(p.d.chorus.text, "1*2* 3*_* | 1--2*");
        p.click("Reverse", 0);
        assert_eq!(p.d.chorus.text, "2*1--_*3*2*1*");
    }

    #[test]
    fn mistakes_and_odd_patterns_draw() {
        for t in ["", "&", "11 [1", "(0%)", "1^(99)", "1x9", "[1_]x9 & 2++ & [[3]x9]x9"] {
            let mut p = Page::new(t);
            p.d.chorus.rhythm = Rhythm::Swing(0.5);
            p.frame(vec![]);
            assert_eq!(p.d.chorus.text, t);
        }
    }
}
