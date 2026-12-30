//! What ten clicks on the logo in About open. It only ever reads the project.

use super::theme::*;
use crate::app::App;
use crate::audio::AudioBuf;
use crate::daw::project::{ClipData, Project};
use egui::{pos2, vec2, Rect, RichText, Sense, Ui};
use std::sync::Arc;

const CLICKS: u32 = 10;
/// Our own drawing. `r` shell, `d` its shade, `w` eye, `k` pupil.
const CRAB: [&str; 12] = [
    ".rr.r...........r.rr.",
    ".rrrr..www.www..rrrr.",
    ".rrrr..wkw.wkw..rrrr.",
    "..rr.....r.r.....rr..",
    "..r...rrrrrrrrr...r..",
    "..rr.rrrrrrrrrrr.rr..",
    "...rrrrrrrrrrrrrrr...",
    ".....rrrdrrrdrrr.....",
    "...dd.rrrdddrrr.dd...",
    "..d..drrrrrrrrrd..d..",
    ".d..d..ddddddd..d..d.",
    "...d...d.....d...d...",
];
/// Its tune, in semitones from the sample as it is.
const RIFF: [i32; 16] = [0, 0, 7, 3, 5, 5, 3, -2, 0, 3, 7, 10, 12, 10, 7, 5];
/// The longest a note sounds.
const NOTE_SECS: f64 = 0.7;
const SHAKE_SECS: f64 = 0.45;

const FORTUNES: [&str; 20] = [
    "It compiles, so the mix must be fine.",
    "Some(bass) or None.",
    "No garbage collector. The garbage is in the arrangement.",
    ".unwrap() your presents, not your plugins.",
    "Built with far too many crates and one crab.",
    "Fearless concurrency. Fearful mastering.",
    "Have you tried .clone()?",
    "The borrow checker wants its snare back.",
    "impl Drop for Bass {}",
    "Everything is Send. Not everything is in Sync.",
    "Zero-cost abstractions, at the usual cost in sleep.",
    "match pitch { C5 => \"nice\", _ => unreachable!() }",
    "'static: how long this render feels.",
    "This is not madness. This is a type error.",
    "Tonight we compile in release mode.",
    "Flip it horizontally. Now it is a new clip.",
    "One more layer of the same sample won't hurt.",
    "Every source is a snare if you are brave enough.",
    "todo!(\"finish the remix\")",
    "Crabs also walk sideways through the piano roll.",
];

#[derive(Default)]
pub struct CrabUi {
    clicks: u32,
    pub open: bool,
    pub reckless: bool,
    /// How many notes the crab has played.
    step: usize,
    /// When the shaking began.
    shook: Option<f64>,
    /// The message shown and which one it is.
    message: Option<(usize, String)>,
    fortune: usize,
    seed: u64,
    blip: Option<Arc<AudioBuf>>,
    /// What it played last, to know its own sound from others.
    played: Option<Arc<AudioBuf>>,
}

/// A note for the player: a part of a sound at a speed.
struct Sound {
    buf: Arc<AudioBuf>,
    start: usize,
    end: usize,
    rate: f64,
}

impl CrabUi {
    /// One click on the logo; what the status line says about it.
    pub fn click(&mut self) -> Option<String> {
        self.clicks += 1;
        match CLICKS.saturating_sub(self.clicks) {
            0 => {
                self.clicks = 0;
                self.show();
                Some("You are a Rustacean now.".into())
            }
            1 => Some("1 more click to become a Rustacean.".into()),
            n @ 2..=3 => Some(format!("{n} more clicks to become a Rustacean.")),
            _ => None,
        }
    }

    pub fn forget_clicks(&mut self) {
        self.clicks = 0;
    }

    pub fn show(&mut self) {
        if self.open {
            return;
        }
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        self.seed ^= now.map_or(1, |d| d.as_nanos() as u64) | 1;
        let last = self.fortune;
        while self.fortune == last {
            self.fortune = self.below(FORTUNES.len());
        }
        (self.open, self.reckless, self.message, self.shook) = (true, false, None, None);
    }

    fn below(&mut self, n: usize) -> usize {
        // splitmix64
        self.seed = self.seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.seed;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) % n.max(1) as u64) as usize
    }

    /// Another message about the song, never the same kind twice in a row.
    fn compile(&mut self, p: &Project) {
        let roll = self.below(usize::MAX);
        let mut all = messages(p, roll);
        if let Some((last, _)) = &self.message {
            all.retain(|m| m.0 != *last);
        }
        let i = self.below(all.len());
        let (kind, mut text) = all.swap_remove(i);
        if self.reckless {
            const SHRUGS: [&str; 4] = [
                "error ignored. Good luck.",
                "undefined behaviour is a genre.",
                "SAFETY: trust me.",
                "the borrow checker has left the session.",
            ];
            text += &format!("\n\nunsafe: {}", SHRUGS[self.below(SHRUGS.len())]);
        }
        self.message = Some((kind, text));
    }

    /// The next note of its tune, on the selected track's sample if it has one.
    fn note(&mut self, p: &Project, track: Option<u64>) -> Sound {
        let rate = 2f64.powf(RIFF[self.step % RIFF.len()] as f64 / 12.0);
        self.step += 1;
        let (buf, from, to) = sample_of(p, track).unwrap_or_else(|| (self.blip.get_or_insert_with(|| Arc::new(blip())).clone(), 0.0, 1.0));
        let start = (from.clamp(0.0, 1.0) * buf.len() as f64) as usize;
        let most = (NOTE_SECS * rate * buf.sample_rate as f64) as usize;
        let end = ((to.clamp(0.0, 1.0) * buf.len() as f64) as usize).min(start + most);
        Sound { buf, start, end, rate }
    }

    /// The window's inside. Returns true when the crab was clicked.
    fn body(&mut self, ui: &mut Ui, p: &Project, beat: f64) -> bool {
        if self.message.is_none() {
            self.compile(p);
        }
        let now = ui.input(|i| i.time);
        ui.horizontal(|ui| {
            ui.label(RichText::new("fn main()").monospace().color(pal::text_dim()));
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.checkbox(&mut self.reckless, RichText::new("unsafe").monospace().color(pal::error())).changed() {
                    self.shook = self.reckless.then_some(now);
                    self.compile(p);
                }
            });
        });
        let shake = self.shook.map_or(0.0, |t| (1.0 - (now - t) / SHAKE_SECS).clamp(0.0, 1.0)) as f32;
        let sway = shake * 6.0 * (now * 70.0).sin() as f32;

        let (area, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 150.0), Sense::click());
        let beat = if self.reckless { beat * 2.0 } else { beat };
        let hop = (beat * std::f64::consts::PI).sin().abs() as f32 * 12.0;
        draw(ui, area.translate(vec2(sway, 6.0 - hop)), self.step % 2 == 1, self.reckless);

        let text = self.message.as_ref().map_or("", |m| m.1.as_str());
        egui::Frame::new().fill(pal::bg_deep()).corner_radius(cr(4.0)).inner_margin(8.0).show(ui, |ui| {
            ui.set_width(ui.available_width());
            // room for the longest one, so that the button stays where it is
            ui.set_min_height(120.0);
            let col = if text.starts_with("warning") { pal::warn() } else { pal::error() };
            let (first, rest) = text.split_once('\n').unwrap_or((text, ""));
            ui.label(RichText::new(first).monospace().size(ts(12.0)).color(col));
            ui.label(RichText::new(rest).monospace().size(ts(12.0)));
        });
        if ui.button("Compile again").clicked() {
            self.compile(p);
        }
        ui.separator();
        ui.label(RichText::new(FORTUNES[self.fortune % FORTUNES.len()]).italics().color(pal::text_dim()));
        ui.ctx().request_repaint_after(std::time::Duration::from_millis(if shake > 0.0 { 16 } else { 33 }));
        resp.clicked()
    }
}

pub fn window(app: &mut App, ui: &mut Ui) {
    if !app.crab.open {
        return;
    }
    let mut crab = std::mem::take(&mut app.crab);
    let playing = app.daw.engine.shared.is_playing();
    let beat = if playing { app.daw.position_beats() } else { ui.input(|i| i.time) * app.daw.project.bpm.clamp(40.0, 220.0) / 60.0 };
    let id = egui::Id::NULL.with("karvus_crab");
    let mut open = true;
    let clicked = egui::Window::new("crab.rs")
        .id(id)
        .constrain_to(super::window_bounds(ui.ctx(), id))
        .open(&mut open)
        .collapsible(false)
        .resizable(false)
        .default_width(440.0)
        .pivot(egui::Align2::CENTER_CENTER)
        .default_pos(ui.ctx().content_rect().center())
        .show(ui.ctx(), |ui| crab.body(ui, &app.daw.project, beat))
        .and_then(|r| r.inner)
        .unwrap_or(false);
    crab.open = open;
    if clicked {
        let sound = crab.note(&app.daw.project, app.daw.selected_track);
        if let Some(player) = app.player.as_ref().filter(|_| !playing && app.daw.recording.is_none()) {
            // not over a sound that is something else's
            let free = {
                let s = player.state.lock();
                !s.playing || matches!((&s.buf, &crab.played), (Some(a), Some(b)) if Arc::ptr_eq(a, b))
            };
            if free {
                player.play(sound.buf.clone(), sound.start, sound.end, sound.rate, false);
                crab.played = Some(sound.buf);
            }
        }
    }
    if !open {
        crab.played = None;
    }
    app.crab = crab;
}

/// The sound of a track's sampler and the part of it that plays.
fn sample_of(p: &Project, track: Option<u64>) -> Option<(Arc<AudioBuf>, f64, f64)> {
    let t = p.tracks.iter().find(|t| Some(t.id) == track)?;
    let shown = t.instruments.iter().filter(|s| Some(s.id) == t.sel_inst);
    let s = shown.chain(&t.instruments).filter_map(|s| s.sampler()).find(|s| s.sample.as_ref().is_some_and(|b| b.len() > 0))?;
    Some((s.sample.clone()?, s.settings.start, s.settings.end))
}

/// A short square-ish "K", for songs without a sampler.
fn blip() -> AudioBuf {
    let sr = 44_100;
    let wave = (0..sr / 4).map(|i| {
        let t = i as f64 / sr as f64;
        let ph = t * 440.0 * std::f64::consts::TAU;
        let body = ph.sin() + (3.0 * ph).sin() / 3.0 + (5.0 * ph).sin() / 5.0;
        (body * 0.3 * (t / 0.002).min(1.0) * (-t * 16.0).exp()) as f32
    });
    AudioBuf::from_channels(vec![wave.collect()], sr as u32)
}

fn draw(ui: &Ui, area: Rect, flip: bool, glasses: bool) {
    let (w, h) = (CRAB[0].len(), CRAB.len());
    let px = (area.width() / w as f32).min((area.height() - 16.0) / h as f32).floor().max(1.0);
    let at = area.center() - vec2(w as f32, h as f32) * px / 2.0;
    let cell = |x: usize, y: usize, n: usize| {
        let x = if flip { w - x - n } else { x };
        Rect::from_min_size(pos2(at.x + x as f32 * px, at.y + y as f32 * px), vec2(n as f32 * px, px))
    };
    let shell = pal::error();
    for (y, row) in CRAB.iter().enumerate() {
        for (x, c) in row.chars().enumerate() {
            let col = match c {
                'r' => shell,
                'd' => super::color::blend(shell, pal::bg_deep(), 0.35),
                'w' => pal::key_white(),
                'k' => pal::key_black(),
                _ => continue,
            };
            ui.painter().rect_filled(cell(x, y, 1), 0.0, col);
        }
    }
    if glasses {
        for (x, y, n) in [(7, 1, 7), (7, 2, 3), (11, 2, 3)] {
            ui.painter().rect_filled(cell(x, y, n), 0.0, pal::dk(105, 105, 120));
        }
        for x in [8, 12] {
            ui.painter().rect_filled(cell(x, 1, 1), 0.0, pal::key_white());
        }
    }
}

/// A name as it fits into a message.
fn short(name: &str) -> String {
    let clean: String = name.chars().filter(|c| !c.is_control()).collect();
    let clean = clean.trim();
    if clean.is_empty() {
        return "_".into();
    }
    if clean.chars().count() <= 24 { clean.into() } else { clean.chars().take(23).chain(['…']).collect() }
}

/// Everything there is to complain about, each with a number for its kind. Never empty.
fn messages(p: &Project, roll: usize) -> Vec<(usize, String)> {
    let clips: Vec<_> = p.tracks.iter().flat_map(|t| t.clips.iter().map(move |c| (t, c))).collect();
    if clips.is_empty() {
        return ["consider adding a snare", "`#[allow(silence)]` is on by default", "a song needs at least one clip to be moved out of"]
            .into_iter()
            .enumerate()
            .map(|(i, help)| (100 + i, format!("warning: unused DAW\n  --> {}\n   = help: {help}", short(&p.name))))
            .collect();
    }
    let (track, clip) = clips[roll % clips.len()];
    let bar = p.tempo().bar_at(clip.start).0 + 1;
    let (t, c) = (short(&track.name), short(&clip.name));
    let at = format!("  --> {t}, bar {bar}");
    let mut out = vec![
        (0, format!("error[E0382]: use of moved sample: `{c}`\n{at}\n   | this clip was moved here\n   = help: consider cloning it, like everyone else does")),
        (1, format!("error[E0499]: cannot borrow `{c}` as mutable more than once at a time\n{at}\n   = note: the first borrow is still ringing")),
        (2, format!("error[E0597]: the tail of `{c}` does not live long enough\n{at}\n   = help: consider adding more reverb")),
        (3, format!("error[E0308]: mismatched types\n{at}\n   | expected `Banger`, found `{c}`")),
        (4, format!("error[E0425]: cannot find value `drop` after `{c}`\n{at}\n   = help: a build-up with a similar name exists")),
        (5, format!("error[E0277]: the trait `Danceable` is not implemented for `{t}`\n{at}\n   = help: try `#[derive(Cowbell)]`")),
        (6, format!("error[E0004]: non-exhaustive patterns: `{c}` not covered\n{at}\n   = help: add a wildcard, or a fill")),
        (7, format!("error[E0106]: missing lifetime specifier\n{at}\n   | `{c}` has been here since the first draft")),
        (8, format!("error[E0603]: track `{t}` is private\n{at}\n   = note: your neighbours disagree")),
        (9, format!("warning: `{c}` is never flipped\n{at}\n   = note: `#[warn(static_picture)]` on by default")),
        (10, format!("warning: this clip will panic at bar {bar}\n{at}\n   = help: so will the audience")),
        (11, format!("error[E0133]: `{c}` is unsafe and requires an unsafe block\n{at}\n   = help: there is a switch for that up there")),
    ];
    if let Some(t) = p.tracks.iter().find(|t| t.clips.is_empty()) {
        out.push((12, format!("warning: unused track: `{}`\n   = help: prefix it with an underscore: `_{0}`", short(&t.name))));
    }
    if let Some(t) = p.tracks.iter().find(|t| t.mute) {
        out.push((13, format!("warning: unreachable track: `{}`\n   = note: any sound in it is muted", short(&t.name))));
    }
    if let ClipData::Midi(notes) = &clip.data {
        out.push((14, format!("warning: `{c}` has {} notes and not one of them is documented\n{at}", notes.len())));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daw::project::{Clip, InstKind, TrackKind};
    use egui::{Event, PointerButton, RawInput};

    fn song() -> (Project, u64) {
        let mut p = Project::default();
        let id = p.add_track(TrackKind::Instrument, "Lead\n\u{7}");
        let t = p.tracks.iter_mut().find(|t| t.id == id).unwrap();
        t.clips = vec![
            Clip { name: String::new(), start: 1e12, ..Default::default() },
            Clip { name: "ß漢字🦀".repeat(50), start: -3.0, ..Default::default() },
        ];
        (p, id)
    }

    #[test]
    fn ten_clicks_open_it() {
        let mut c = CrabUi::default();
        let said: Vec<_> = (0..9).map(|_| c.click().is_some()).collect();
        assert_eq!(said, [false, false, false, false, false, false, true, true, true]);
        assert!(!c.open);
        c.click();
        assert!(c.open);
        let mut c = CrabUi::default();
        (0..9).for_each(|_| drop(c.click()));
        c.forget_clicks();
        c.click();
        assert!(!c.open);
    }

    #[test]
    fn messages_fit_any_song() {
        let mut empty = Project::default();
        empty.tracks.clear();
        for p in [empty, song().0] {
            let mut c = CrabUi::default();
            let mut last = None;
            for i in 0..300 {
                c.reckless = i % 2 == 0;
                c.compile(&p);
                let (kind, text) = c.message.clone().unwrap();
                assert_ne!(Some(kind), last);
                last = Some(kind);
                assert!(text.lines().all(|l| l.chars().count() < 100) && !text.contains('\u{7}'), "{text}");
            }
        }
    }

    #[test]
    fn it_sings_with_the_selected_sample() {
        let (mut p, id) = song();
        let mut c = CrabUi::default();
        let s = c.note(&p, None);
        assert!(s.end > s.start && s.end <= s.buf.len());
        let buf = Arc::new(AudioBuf::new(1, 200_000, 44_100));
        let t = p.tracks.iter_mut().find(|t| t.id == id).unwrap();
        let slot = t.instruments.iter_mut().find(|s| matches!(s.kind, InstKind::Sampler(_))).expect("a sampler");
        let sampler = slot.sampler_mut().unwrap();
        (sampler.sample, sampler.settings.start) = (Some(buf.clone()), 0.5);
        for _ in 0..40 {
            let s = c.note(&p, Some(id));
            assert!(Arc::ptr_eq(&s.buf, &buf) && s.start == 100_000 && s.end > s.start && s.end <= buf.len());
        }
    }

    #[test]
    fn the_drawing_is_whole() {
        assert!(CRAB.iter().all(|r| r.len() == CRAB[0].len()));
    }

    #[test]
    fn clicking_the_crab() {
        let (p, _) = song();
        let mut c = CrabUi::default();
        c.show();
        let ctx = egui::Context::default();
        let mut hits = 0;
        let mut frame = |events: Vec<Event>| {
            let input = RawInput { screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(440.0, 500.0))), events, ..Default::default() };
            let _ = ctx.run_ui(input, |ui| hits += c.body(ui, &p, 0.3) as u32);
        };
        let pos = pos2(220.0, 100.0);
        frame(vec![]);
        frame(vec![Event::PointerMoved(pos)]);
        for pressed in [true, false] {
            frame(vec![Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() }]);
        }
        assert_eq!(hits, 1);
    }
}
