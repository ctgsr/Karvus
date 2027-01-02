//! The browser's preview panel: the sound last clicked in the Files or Project bin tab, with
//! its waveform (click to play from there), play / stop, and whether a click plays at once.

use crate::app::{App, Mode};
use crate::audio::AudioBuf;
use crate::daw::engine::Shared;
use crate::daw::tempo::Tempo;
use crate::ui::icons::{self, Icon};
use crate::ui::theme::*;
use crate::ui::HintExt as _;
use crate::video::hear::{self, Hear};
use egui::{pos2, Rect, RichText, Stroke, Ui};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;
use std::time::SystemTime;

/// Columns the waveform is worked out in (the panel is narrower than this).
const COLUMNS: usize = 1024;

struct Sound {
    buf: Arc<AudioBuf>,
    /// Lowest and highest sample of each column, over all channels.
    peaks: Vec<(f32, f32)>,
}

enum State {
    Loading(Receiver<Result<Sound, String>>),
    Ready(Sound),
    Failed(String),
}

struct Item {
    path: PathBuf,
    /// Date and size when it was read: a file written again is read again.
    stamp: Option<(SystemTime, u64)>,
    /// What of it was loaded.
    hear: Hear,
    state: State,
    /// Play as soon as it is loaded.
    play: bool,
    /// Where Play starts (0..1).
    from: f64,
}

#[derive(Default)]
pub struct Audition {
    item: Option<Item>,
}

fn stamp(p: &Path) -> Option<(SystemTime, u64)> {
    let m = crate::platform::stat(p).ok()?;
    Some((m.modified().ok()?, m.len()))
}

fn load(p: &Path, hear: Hear) -> Result<Sound, String> {
    let (buf, _) = crate::audio::load_file_heard(p, hear).map_err(|e| format!("{e:#}"))?;
    if buf.is_empty() || buf.sample_rate == 0 {
        return Err("there is no sound in it".into());
    }
    let n = buf.len();
    let cols = COLUMNS.min(n);
    let peaks = (0..cols)
        .map(|i| {
            let (a, b) = (i * n / cols, (i + 1) * n / cols);
            buf.channels.iter().flat_map(|c| &c[a..b]).fold((0.0f32, 0.0f32), |(lo, hi), v| (lo.min(*v), hi.max(*v)))
        })
        .collect();
    Ok(Sound { buf: Arc::new(buf), peaks })
}

impl Audition {
    fn sound(&self) -> Option<&Sound> {
        match &self.item.as_ref()?.state {
            State::Ready(s) => Some(s),
            _ => None,
        }
    }

    /// Where it plays (0..1), while it does.
    fn playing(&self, sh: &Shared) -> Option<f64> {
        let s = self.sound()?;
        sh.preview_pos(&s.buf).map(|p| p / s.buf.len() as f64)
    }

    fn play_from(&mut self, sh: &Shared, at: f64) {
        let Some(i) = &mut self.item else { return };
        i.from = at.clamp(0.0, 1.0);
        if let State::Ready(s) = &i.state {
            sh.preview_from(s.buf.clone(), i.from * s.buf.len() as f64);
        }
    }

    pub fn stop(&mut self, sh: &Shared) {
        if let Some(i) = &mut self.item {
            i.play = false;
        }
        if self.playing(sh).is_some() {
            sh.stop_preview();
        }
    }

    /// Show `path`, and play it from its start if `play`.
    pub fn open(&mut self, sh: &Shared, ctx: &egui::Context, path: &Path, play: bool) {
        let (stamp, hear) = (stamp(path), hear::of(path));
        if let Some(i) = self.item.as_mut().filter(|i| i.path == path && i.stamp == stamp && i.hear == hear && !matches!(i.state, State::Failed(_))) {
            i.play = play;
            if play {
                self.play_from(sh, 0.0);
            }
            return;
        }
        // the sound before ends now, not when this one is loaded
        sh.stop_preview();
        if self.item.as_ref().is_none_or(|i| i.path != path || i.stamp != stamp) {
            crate::ui::hear::forget(path);
        }
        let (tx, rx) = channel();
        let (p, ctx) = (path.to_path_buf(), ctx.clone());
        std::thread::spawn(move || {
            let _ = tx.send(load(&p, hear));
            ctx.request_repaint();
        });
        self.item = Some(Item { path: path.to_path_buf(), stamp, hear, state: State::Loading(rx), play, from: 0.0 });
    }

    /// A click on a file in the browser: the one that plays stops, any other is opened.
    pub fn click(&mut self, sh: &Shared, ctx: &egui::Context, path: &Path, auto: bool) {
        let this = self.item.as_ref().is_some_and(|i| i.path == path);
        if this && self.playing(sh).is_some() {
            self.stop(sh);
        } else {
            self.open(sh, ctx, path, auto);
        }
    }

    /// Take a loaded sound from its thread. Returns why it couldn't be read, once.
    fn poll(&mut self, sh: &Shared) -> Option<String> {
        let i = self.item.as_mut()?;
        let State::Loading(rx) = &i.state else { return None };
        let r = match rx.try_recv() {
            Ok(r) => r,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("it can't be read".into()),
        };
        match r {
            Ok(s) => {
                i.state = State::Ready(s);
                let from = i.from;
                if std::mem::take(&mut i.play) {
                    self.play_from(sh, from);
                }
                None
            }
            Err(e) => {
                let m = format!("Could not open {}: {e}", i.path.display());
                i.state = State::Failed(e);
                Some(m)
            }
        }
    }
}

/// Every frame: take what was loaded; leaving the browser ends the preview.
pub fn tick(app: &mut App) {
    let d = &mut app.daw;
    let shown = d.browser_tab != crate::daw::BrowserTab::Plugins
        && match app.mode {
            Mode::Daw => d.inspector.browser,
            Mode::Video => d.film_ui.left == crate::ui::film::Left::Media,
            Mode::Editor => false,
        };
    if !shown {
        d.audition.stop(&d.engine.shared);
    }
    if let Some(e) = d.audition.poll(&d.engine.shared) {
        d.status = Some(e);
    }
}

/// The panel, at the bottom of the browser once a sound was clicked.
pub fn view(app: &mut App, ui: &mut Ui) {
    if app.daw.audition.item.is_none() {
        return;
    }
    let mut auto = app.prefs.browser_autoplay;
    let tempo = app.daw.project.tempo();
    egui::Panel::bottom("browser_audition").resizable(false).frame(egui::Frame::new().inner_margin(egui::Margin { top: 6, ..Default::default() })).show(ui, |ui| {
        panel(&mut app.daw.audition, &app.daw.engine.shared, &tempo, &mut auto, ui);
    });
    if auto != app.prefs.browser_autoplay {
        app.prefs.browser_autoplay = auto;
        super::files::save_prefs(app);
    }
}

/// A length as bars.beats.sixteenths at the song's start ("70.2.1").
fn bars(tempo: &Tempo, secs: f64) -> String {
    // whole sixteenths, so rounding never shows a fifth one
    let beat = ((tempo.beat(secs) * 4.0) + 1e-6).floor() / 4.0;
    let (bar, start) = tempo.bar_at(beat);
    let rest = beat - start;
    format!("{bar}.{}.{}", rest.floor() as i64, (rest.fract() * 4.0).round() as i64)
}

fn length(secs: f64) -> String {
    if secs < 10.0 { format!("{secs:.2} s") } else { format!("{secs:.1} s") }
}

fn panel(a: &mut Audition, sh: &Shared, tempo: &Tempo, auto: &mut bool, ui: &mut Ui) {
    let Some(i) = &a.item else { return };
    let name = i.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    ui.add(egui::Label::new(RichText::new(name).color(pal::wave())).truncate()).hint(i.path.display().to_string());
    let line = match &i.state {
        State::Loading(_) => "Loading…".to_string(),
        State::Failed(e) => format!("Can't be read: {e}"),
        State::Ready(s) => {
            let secs = s.buf.duration_secs();
            let ch = match s.buf.num_channels() {
                1 => "mono".to_string(),
                2 => "stereo".to_string(),
                n => format!("{n} channels"),
            };
            format!("{} · {} bars · {:.1}k {ch}", length(secs), bars(tempo, secs), s.buf.sample_rate as f64 / 1000.0)
        }
    };
    ui.add(egui::Label::new(RichText::new(line).small().color(pal::text_dim())).truncate()).hint("Length, bars.beats.sixteenths at the song's tempo, sample rate and channels");

    if let Some(i) = &a.item {
        let (path, now) = (i.path.clone(), i.hear);
        let new = ui.horizontal_wrapped(|ui| crate::ui::hear::pick(ui, &path, now)).inner;
        if let Some(h) = new {
            // (from now on, wherever the file is dropped)
            hear::choose(&path, h);
            let play = a.playing(sh).is_some() || *auto;
            a.open(sh, ui.ctx(), &path, play);
        }
    }

    let now = a.playing(sh);
    let ready = a.sound().is_some();
    ui.horizontal(|ui| {
        let gap = ui.spacing().item_spacing;
        let side = ui.spacing().interact_size.y.max(20.0);
        let size = egui::vec2((ui.available_width() - side - 4.0 - gap.x).max(20.0), side * 2.0 + gap.y);
        let (r, resp) = ui.allocate_exact_size(size, egui::Sense::click_and_drag());
        wave(a, now, r, ui);
        if ready {
            // at the press, not once it turned out to be a click
            let at = |x: f32| ((x - r.left()) / r.width()).clamp(0.0, 1.0) as f64;
            let (pressed, x) = ui.input(|i| (i.pointer.primary_pressed(), i.pointer.interact_pos().map(|p| p.x)));
            let down = resp.is_pointer_button_down_on() && pressed;
            if let Some(x) = x.filter(|_| down || resp.drag_stopped_by(egui::PointerButton::Primary)) {
                a.play_from(sh, at(x));
            } else if let (Some(x), true, Some(i)) = (x, resp.dragged_by(egui::PointerButton::Primary), &mut a.item) {
                i.from = at(x);
            }
        }
        resp.hint("Click: play from here. Drag: choose where, played on release");
        ui.vertical(|ui| {
            let (icon, help) = if now.is_some() { (Icon::Stop, "Stop the preview") } else { (Icon::Play, "Play from the line in the waveform") };
            if ui.add_enabled_ui(ready, |ui| icons::button(ui, icon, now.is_some(), help)).inner.clicked() {
                match now {
                    Some(_) => a.stop(sh),
                    None => {
                        let from = a.item.as_ref().map_or(0.0, |i| i.from);
                        a.play_from(sh, from);
                    }
                }
            }
            if icons::button(ui, Icon::Speaker, *auto, "Play a file when it is clicked (off: only show it here)").clicked() {
                *auto = !*auto;
            }
        });
    });
    if a.playing(sh).is_some() {
        ui.ctx().request_repaint();
    }
}

fn wave(a: &Audition, now: Option<f64>, r: Rect, ui: &Ui) {
    let p = ui.painter().with_clip_rect(r);
    p.rect_filled(r, cr(3.0), pal::wave_back());
    let (Some(s), Some(i)) = (a.sound(), &a.item) else { return };
    let (mid, half) = (r.center().y, r.height() * 0.5 - 2.0);
    let done = r.left() + r.width() * now.unwrap_or(0.0) as f32;
    let w = r.width().ceil() as usize;
    let n = s.peaks.len();
    for x in 0..w {
        let k0 = (x * n / w).min(n - 1);
        let k1 = ((x + 1) * n / w).clamp(k0 + 1, n);
        let (lo, hi) = s.peaks[k0..k1].iter().fold((0.0f32, 0.0f32), |(l, h), v| (l.min(v.0), h.max(v.1)));
        let px = r.left() + x as f32 + 0.5;
        let col = if px < done { pal::accent() } else { pal::wave() };
        let (top, bottom) = (mid - hi.min(1.0) * half, mid - lo.max(-1.0) * half);
        p.line_segment([pos2(px, top.min(mid - 0.5)), pos2(px, bottom.max(mid + 0.5))], Stroke::new(1.0, col));
    }
    let line = |at: f64, col| {
        let x = r.left() + (r.width() - 1.0) * at as f32 + 0.5;
        p.line_segment([pos2(x, r.top()), pos2(x, r.bottom())], Stroke::new(lw(1.0), col));
    };
    line(i.from, pal::wave_cursor());
    if let Some(at) = now {
        line(at, pal::text());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, Pos2};

    struct Bench {
        ctx: egui::Context,
        sh: Arc<Shared>,
        a: Audition,
        auto: bool,
        t: f64,
        dir: PathBuf,
    }

    impl Bench {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("karvus_audition_{name}_{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            Self { ctx: egui::Context::default(), sh: Shared::offline(48000), a: Audition::default(), auto: true, t: 0.0, dir }
        }
        fn wav(&self, name: &str, secs: f64) -> PathBuf {
            let p = self.dir.join(name);
            let buf = AudioBuf::from_channels(vec![(0..(secs * 44100.0) as usize).map(|i| (i as f32 * 0.06).sin() * 0.5).collect()], 44100);
            crate::audio::save_wav(&p, &buf, crate::audio::WavFormat::Pcm16, &Default::default()).unwrap();
            p
        }
        fn click_file(&mut self, p: &Path) {
            self.a.click(&self.sh, &self.ctx, p, self.auto);
        }
        fn wait(&mut self) -> Option<String> {
            for _ in 0..2000 {
                let e = self.a.poll(&self.sh);
                if !matches!(self.a.item.as_ref().unwrap().state, State::Loading(_)) {
                    return e;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("never loaded");
        }
        /// One frame of the panel, 240 points wide.
        fn frame(&mut self, events: Vec<Event>) {
            self.t += 0.05;
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(240.0, 200.0))), time: Some(self.t), events, ..Default::default() };
            let (a, sh, auto) = (&mut self.a, &self.sh, &mut self.auto);
            let tempo = crate::daw::project::Project::default().tempo();
            let _ = self.ctx.run_ui(input, |ui| panel(a, sh, &tempo, auto, ui));
        }
        fn press(&mut self, at: Pos2, pressed: bool) {
            self.frame(vec![Event::PointerMoved(at), Event::PointerButton { pos: at, button: PointerButton::Primary, pressed, modifiers: Default::default() }]);
        }
        fn at(&self) -> Option<f64> {
            self.a.playing(&self.sh)
        }
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn a_click_plays_and_the_next_stops() {
        let mut b = Bench::new("click");
        let (one, two) = (b.wav("one.wav", 2.0), b.wav("two.wav", 1.0));
        b.click_file(&one);
        assert_eq!(b.wait(), None);
        assert_eq!(b.at(), Some(0.0));
        b.click_file(&one);
        assert_eq!(b.at(), None, "again: stop");
        b.click_file(&one);
        assert!(b.at().is_some(), "and again: play");
        // another file: the first ends at once
        let first = b.a.sound().unwrap().buf.clone();
        b.click_file(&two);
        assert!(b.sh.preview_pos(&first).is_none());
        b.wait();
        assert!(b.at().is_some());
        // without auto-play it is only shown
        b.auto = false;
        b.click_file(&one);
        b.wait();
        assert!(b.a.sound().is_some() && b.at().is_none());
        // a file written again is read again
        b.wav("one.wav", 3.0);
        b.click_file(&one);
        b.wait();
        assert_eq!(b.a.sound().unwrap().buf.len(), 3 * 44100);
        // stopped while it loads: stays silent
        b.auto = true;
        b.click_file(&two);
        b.a.stop(&b.sh);
        b.wait();
        assert!(b.at().is_none());
        std::fs::write(b.dir.join("bad.wav"), b"nothing").unwrap();
        b.click_file(&b.dir.join("bad.wav"));
        assert!(b.wait().unwrap().contains("Could not open"));
        b.frame(vec![]);
    }

    #[test]
    fn the_waveform_picks_where() {
        let mut b = Bench::new("wave");
        let f = b.wav("one.wav", 2.0);
        b.auto = false;
        b.click_file(&f);
        b.wait();
        b.frame(vec![]);
        b.frame(vec![]);
        // the waveform takes the panel's width but for the buttons
        let y = 60.0;
        b.press(pos2(100.0, y), true);
        let one = b.at().expect("plays at the press");
        assert!((0.3..0.6).contains(&one), "{one}");
        b.press(pos2(100.0, y), false);
        assert!((b.at().unwrap() - one).abs() < 1e-6);
        // a drag moves the line; the sound goes there on release
        b.press(pos2(60.0, y), true);
        b.frame(vec![Event::PointerMoved(pos2(110.0, y))]);
        b.frame(vec![Event::PointerMoved(pos2(150.0, y))]);
        b.press(pos2(150.0, y), false);
        let two = b.at().unwrap();
        assert!(two > one + 0.1, "{one} {two}");
        // stop, then Play goes on from the line
        b.a.stop(&b.sh);
        assert!(b.at().is_none());
        b.press(pos2(228.0, 48.0), true);
        b.press(pos2(228.0, 48.0), false);
        assert!((b.at().expect("the Play button") - two).abs() < 1e-6);
    }

    #[test]
    fn lengths_in_bars() {
        let t = crate::daw::project::Project { bpm: 120.0, ..Default::default() }.tempo();
        assert_eq!(bars(&t, 2.0), "1.0.0");
        assert_eq!(bars(&t, 5.125), "2.2.1");
        assert_eq!(bars(&t, 0.0), "0.0.0");
        assert_eq!((length(1.234), length(154.04)), ("1.23 s".to_string(), "154.0 s".to_string()));
    }
}
