//! The Audikus window: a target and a waveform on top, the display and the player, and every
//! control. A change renders by itself (`poll`); the result plays against the original through
//! the sample editor's player (`tick`). The engine is `crate::audikus`, the song's side
//! `crate::daw::audikus`.

use crate::app::App;
use crate::audikus::settings::*;
use crate::audikus::{cycle_room, find_sine_like, Cache, Job, OscKind, Rendered, Request, Shape, Sound, Target, Wave, Zone, SH, SW};
use crate::audio::AudioBuf;
use crate::daw::audikus::{sounds, Raw, Source};
use crate::daw::DawState;
use crate::ui::dialog::{self, Pending};
use crate::ui::shortcuts::{self, Cmd};
use crate::ui::theme::*;
use crate::ui::{color, HintExt as _};
use egui::{pos2, vec2, Color32, Rect, RichText, Sense, Stroke, Ui};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

/// What a thread found out.
enum Found {
    Target(u64, Result<(Source, Target), String>),
    Wave(u64, Result<Sound, String>),
    Zone(u64, Result<Sound, String>),
    /// The purest part: its sample, share of the energy in the fundamental, pitch.
    Sine(Option<(usize, f64, f64)>),
    Tempo(f64, f64),
    Said(Result<String, String>),
}

/// What a file dialog is open for.
enum Ask {
    Target,
    Wave,
    Zone(u64),
    Save,
    SaveSettings,
    LoadSettings,
}

struct ZoneUi {
    id: u64,
    wave: Wave,
    mode: Mode,
    lo: f64,
    hi: f64,
}

/// Something dragged in the window.
#[derive(Clone, Copy)]
enum Drag {
    /// From this sample of the target.
    Region(usize),
    /// From this pitch.
    Band(f64),
}

pub struct AudikusUi {
    pub open: bool,
    setup: Setup,
    wave: Wave,
    zones: Vec<ZoneUi>,
    source: Option<(Source, Arc<Target>)>,
    /// The part of the target, in samples.
    region: Option<(usize, usize)>,
    cursor: usize,
    /// The picked band, and whether it is soloed (true) or muted.
    band: Option<(f64, f64)>,
    band_on: Option<bool>,
    drag: Option<Drag>,
    /// The grid keeps to the song's beats.
    follow: bool,
    level: bool,
    looped: bool,
    /// Only 6 s from the cursor.
    quick: bool,
    mute: bool,
    /// 0: the original, 1: the result.
    mix: f32,
    view: View,
    cache: Arc<Cache>,
    job: Option<Job>,
    /// What was rendered last, or is being rendered.
    asked: String,
    /// What it should be, and since when.
    want: (String, f64),
    res: Option<Arc<Rendered>>,
    play: bool,
    /// The result that is playing.
    playing: Option<Arc<AudioBuf>>,
    /// Seconds into the result.
    pos: f64,
    seek: bool,
    msg: Option<(bool, String)>,
    found: (Sender<Found>, Receiver<Found>),
    /// Threads at work, and the newest target and waveform asked for.
    busy: usize,
    newest: [u64; 2],
    ids: u64,
    dialog: Option<(Ask, Pending<Option<PathBuf>>)>,
    presets: BTreeMap<String, Value>,
    preset_name: String,
    /// Waiting for a second click: this preset, or "" for the reset.
    sure: Option<String>,
    /// The file the presets and last settings are kept in, and what it holds.
    store: Option<(PathBuf, Value)>,
    tex: Option<(String, egui::TextureHandle)>,
    /// Height of the player and the buttons under it.
    foot: f32,
}

impl Default for AudikusUi {
    fn default() -> Self {
        Self {
            open: false,
            setup: Default::default(),
            wave: Wave::Shape(Shape::Square),
            zones: vec![],
            source: None,
            region: None,
            cursor: 0,
            band: None,
            band_on: None,
            drag: None,
            follow: true,
            level: true,
            looped: false,
            quick: false,
            mute: true,
            mix: 1.0,
            view: View::Partials,
            cache: Default::default(),
            job: None,
            asked: String::new(),
            want: (String::new(), 0.0),
            res: None,
            play: false,
            playing: None,
            pos: 0.0,
            seek: false,
            msg: None,
            found: channel(),
            busy: 0,
            newest: [0; 2],
            ids: 0,
            dialog: None,
            presets: Default::default(),
            preset_name: String::new(),
            sure: None,
            store: None,
            tex: None,
            foot: 66.0,
        }
    }
}

/// Seconds that Quick preview renders.
const QUICK: f64 = 6.0;

impl AudikusUi {
    /// Work on a thread; its answer comes in `poll`.
    fn spawn(&mut self, f: impl FnOnce() -> Found + Send + 'static) {
        self.busy += 1;
        let tx = self.found.0.clone();
        std::thread::spawn(move || tx.send(f()));
    }
    fn next(&mut self) -> u64 {
        self.ids += 1;
        self.ids
    }
    fn set_target(&mut self, (source, raw): (Source, Raw)) {
        let n = self.next();
        self.newest[0] = n;
        self.spawn(move || Found::Target(n, raw.target().map(|t| (source, t))));
    }
    /// A sound as the waveform, or that of a zone.
    fn set_sound(&mut self, zone: Option<u64>, name: String, raw: Raw) {
        let n = self.next();
        if zone.is_none() {
            self.newest[1] = n;
        }
        self.spawn(move || {
            let s = raw.sound(&name);
            match zone {
                Some(z) => Found::Zone(z, s),
                None => Found::Wave(n, s),
            }
        });
    }
    fn set_wave(&mut self, w: Wave) {
        self.newest[1] = self.next();
        match w {
            Wave::Morph => self.setup.mode = Mode::Scan,
            Wave::Target if self.setup.mode.sampler() => self.setup.mode = Mode::Cycle,
            _ => {}
        }
        self.wave = w;
    }
    fn range(&self, t: &Target) -> (usize, usize) {
        let (a, b) = self.region.unwrap_or((0, t.len()));
        if !self.quick {
            return (a, b);
        }
        let span = (QUICK * t.sr) as usize;
        let mut c = self.cursor.clamp(a, b);
        if b - c < span {
            c = b.saturating_sub(span).max(a);
        }
        (c, (c + span).min(b))
    }
    /// The result is of what the controls say.
    fn fresh(&self) -> Option<&Arc<Rendered>> {
        self.res.as_ref().filter(|_| self.job.is_none() && self.asked == self.want.0)
    }
    fn gains(&self) -> [f32; 2] {
        [1.0 - self.mix, self.mix * if self.level { self.res.as_ref().map_or(1.0, |r| r.level) } else { 1.0 }]
    }
    fn say(&mut self, r: Result<String, String>) {
        self.msg = Some(match r {
            Ok(m) => (true, m),
            Err(m) => (false, m),
        });
    }

    // ---- settings files

    /// Everything but the target, as the web page writes it (sounds aren't in it).
    fn to_value(&self) -> Value {
        let mut v = self.setup.to_file();
        let zones: Vec<Value> = self.zones.iter().map(|z| json!({ "wave": z.wave.tag(), "mode": z.mode, "lo": z.lo, "hi": z.hi })).collect();
        for (k, x) in [("view", json!(self.view)), ("match", json!(self.level)), ("loop", json!(self.looped)), ("preview", json!(self.quick)), ("mix", json!((self.mix * 100.0).round())), ("carrier", json!(self.wave.tag())), ("zones", json!(zones)), ("followSong", json!(self.follow))] {
            v[k] = x;
        }
        v
    }
    fn apply(&mut self, v: &Value) -> Result<(), String> {
        let setup = Setup::from_file(v)?;
        let on = |k: &str, d: bool| v[k].as_bool().unwrap_or(d);
        (self.level, self.looped, self.quick, self.follow) = (on("match", true), on("loop", false), on("preview", false), on("followSong", true));
        self.view = serde_json::from_value(v["view"].clone()).unwrap_or_default();
        self.mix = v["mix"].as_f64().map_or(1.0, |m| (m / 100.0).clamp(0.0, 1.0)) as f32;
        if let Some(w) = v["carrier"].as_str().and_then(Wave::from_tag) {
            self.set_wave(w);
        }
        self.setup = setup;
        self.no_morph_cycles();
        self.zones.clear();
        // (more than anyone needs: a file could hold millions)
        for z in v["zones"].as_array().into_iter().flatten().take(32) {
            let Some(wave) = z["wave"].as_str().and_then(Wave::from_tag) else { continue };
            let hz = |k: &str, d: f64| z[k].as_f64().filter(|v| v.is_finite()).unwrap_or(d).clamp(1.0, 24000.0);
            let id = self.next();
            self.zones.push(ZoneUi { id, wave, mode: serde_json::from_value(z["mode"].clone()).unwrap_or_default(), lo: hz("lo", 20.0), hi: hz("hi", 200.0) });
        }
        Ok(())
    }
    /// The morph table only makes sense as a table.
    fn no_morph_cycles(&mut self) {
        if matches!(self.wave, Wave::Morph) {
            self.setup.mode = Mode::Scan;
        }
    }
    fn keep(&mut self) {
        let v = json!({ "last": self.to_value(), "presets": self.presets });
        let Some((path, had)) = &mut self.store else { return };
        if *had == v {
            return;
        }
        let write = || {
            path.parent().map_or(Ok(()), std::fs::create_dir_all)?;
            std::fs::write(&*path, serde_json::to_vec_pretty(&v)?)
        };
        match write() {
            Ok(()) => *had = v,
            Err(e) => {
                self.store = None;
                self.say(Err(format!("Could not keep the settings: {e}")));
            }
        }
    }
}

/// Open the window, on the selected clip if there is one.
pub fn open(d: &mut DawState) {
    let a = &mut d.audikus;
    if a.store.is_none() {
        let path = crate::daw::file::data_dir().join("audikus.json");
        let v: Value = std::fs::read(&path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        let _ = a.apply(&v["last"]);
        a.presets = v["presets"].as_object().into_iter().flatten().map(|(k, v)| (k.clone(), v.clone())).collect();
        a.store = Some((path, v));
    }
    a.open = true;
    if let Some(id) = d.selected_clip {
        if d.audikus.source.as_ref().and_then(|s| s.0.clip()) != Some(id) {
            take_clip(d, id);
        }
    }
}

pub fn open_clip(d: &mut DawState, id: u64) {
    d.selected_clip = Some(id);
    open(d);
    // (it may have been edited since it was the target)
    take_clip(d, id);
}

fn take_clip(d: &mut DawState, id: u64) {
    d.finish_clips();
    match d.audikus_clip(id) {
        Ok(x) => d.audikus.set_target(x),
        Err(e) => d.audikus.say(Err(e)),
    }
}

/// For screenshots: a waveform by name and a view, e.g. `morph,diff`, or `clip` for the target's own sound.
pub fn show(d: &mut DawState, what: &str) {
    for w in what.split(',').map(str::trim) {
        if let Some(w) = Wave::from_tag(w) {
            d.audikus.set_wave(w);
        } else if let Ok(v) = serde_json::from_value(json!(w)) {
            d.audikus.view = v;
        } else if w == "clip" {
            if let Some((n, b, from, to)) = sounds(&d.project).into_iter().next() {
                d.audikus.setup.mode = Mode::Loop;
                d.audikus.set_sound(None, n, Raw::Audio(b, from, to));
            }
        }
    }
}

// ---------------------------------------------------------------- every frame

/// Runs the renders, and the player. Before the frame is drawn, so that its keys are taken
/// before the song's.
pub fn tick(app: &mut App, ctx: &egui::Context) {
    let on = app.mode == crate::app::Mode::Daw;
    if !app.daw.audikus.open && app.daw.audikus.playing.is_none() && app.daw.audikus.job.is_none() {
        return;
    }
    if on && app.daw.audikus.open {
        keys(&mut app.daw.audikus, ctx);
    }
    poll(&mut app.daw, ctx, ctx.input(|i| i.time));
    let a = &mut app.daw.audikus;
    if !a.open {
        a.job = None;
        a.asked.clear();
        a.keep();
    }
    a.play &= a.open && on && a.res.is_some();
    let Some(p) = &app.player else {
        if std::mem::take(&mut a.play) {
            a.say(Err("No sound card to play through".into()));
        }
        return;
    };
    if let Some(b) = &a.playing {
        let s = p.state.lock();
        if !s.other.as_ref().is_some_and(|o| Arc::ptr_eq(o, b)) {
            // something else took the player over
            (a.playing, a.play) = (None, false);
        } else if !s.playing {
            (a.playing, a.play, a.pos) = (None, false, 0.0);
        } else {
            if !a.seek {
                a.pos = s.pos / b.sample_rate.max(1) as f64;
            }
            // the song was started
            a.play &= !app.daw.engine.shared.is_playing();
        }
    }
    if !a.play {
        if a.playing.take().is_some() {
            p.stop();
        }
        a.seek = false;
        return;
    }
    let Some(r) = a.res.clone() else { return };
    if a.playing.is_none() {
        app.daw.engine.shared.stop();
    }
    let new = a.playing.as_ref().is_none_or(|b| !Arc::ptr_eq(b, &r.mix));
    if std::mem::take(&mut a.seek) || new {
        p.play_pair(r.orig.clone(), r.mix.clone(), a.gains(), a.pos * r.sr, a.looped);
        a.playing = Some(r.mix.clone());
    } else {
        let mut s = p.state.lock();
        (s.gains, s.looping) = (a.gains(), a.looped);
    }
    ctx.request_repaint_after(std::time::Duration::from_millis(16));
}

/// Play / pause, A and B, while the pointer is over the window.
fn keys(a: &mut AudikusUi, ctx: &egui::Context) {
    let over = ctx.input(|i| i.pointer.latest_pos()).and_then(|p| ctx.layer_id_at(p)).is_some_and(|l| l.id == window_id());
    if !over || ctx.memory(|m| m.focused().is_some()) {
        return;
    }
    if ctx.input_mut(|i| shortcuts::pressed(i, Cmd::Play)) {
        a.play = !a.play && a.res.is_some();
    }
    for (k, mix) in [(egui::Key::A, 0.0), (egui::Key::B, 1.0)] {
        if ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, k)) {
            a.mix = mix;
        }
    }
}

/// Take what the threads found, and render what the controls say once they rest.
fn poll(d: &mut DawState, ctx: &egui::Context, now: f64) {
    if let Some((ask, mut p)) = d.audikus.dialog.take() {
        match p.poll(ctx) {
            None => d.audikus.dialog = Some((ask, p)),
            Some(None) => {}
            Some(Some(path)) => answered(d, ask, path),
        }
    }
    while let Ok(f) = d.audikus.found.1.try_recv() {
        d.audikus.busy -= 1;
        take(&mut d.audikus, f);
    }
    let song = d.audikus.source.as_ref().filter(|_| d.audikus.follow).map(|s| d.audikus_song(&s.0));
    let a = &mut d.audikus;
    if a.busy > 0 || a.job.is_some() {
        ctx.request_repaint_after(std::time::Duration::from_millis(40));
    }
    if let Some(done) = a.job.as_ref().and_then(|j| j.take()) {
        a.job = None;
        match done {
            Ok(r) => {
                if let Some(t) = r.osc.from.filter(|_| a.setup.mode == Mode::Cycle && a.setup.cycle_from != CycleFrom::Manual) {
                    a.setup.pos = t.pos;
                }
                a.pos = if a.pos < r.mix.duration_secs() { a.pos } else { 0.0 };
                a.res = Some(Arc::new(r));
                a.msg = None;
                a.keep();
            }
            Err(e) => a.say(Err(e)),
        }
    }
    let Some((_, target)) = a.source.clone().filter(|_| a.open) else { return };
    let band = a.band.zip(a.band_on).map(|((lo, hi), solo)| Band { lo, hi, solo });
    let zones = a.zones.iter().map(|z| Zone { wave: z.wave.clone(), mode: z.mode, lo: z.lo, hi: z.hi }).collect();
    let r = Request { range: a.range(&target), target, wave: a.wave.clone(), zones, setup: a.setup.clone(), band, song };
    let key = r.key();
    if key != a.want.0 {
        a.want = (key, now);
    }
    if a.want.0 == a.asked {
        return;
    }
    // while something is dragged or typed, wait for it to rest
    let moving = ctx.input(|i| i.pointer.any_down()) || ctx.memory(|m| m.focused().is_some());
    let rest = if moving { 0.35 } else { 0.05 };
    if now - a.want.1 < rest || a.drag.is_some() {
        ctx.request_repaint_after(std::time::Duration::from_millis(50));
        return;
    }
    a.asked = a.want.0.clone();
    // (the one before stops)
    let c = ctx.clone();
    a.job = Some(Job::start(r, a.cache.clone(), move || c.request_repaint()));
}

fn take(a: &mut AudikusUi, f: Found) {
    match f {
        Found::Target(n, r) if n == a.newest[0] => match r {
            Ok((s, t)) => {
                a.source = Some((s, Arc::new(t)));
                (a.region, a.cursor, a.res, a.play, a.pos, a.msg) = (None, 0, None, false, 0.0, None);
                // (with its analysis and all)
                a.cache = Default::default();
                a.asked.clear();
            }
            Err(e) => a.say(Err(format!("Could not take that as the target: {e}"))),
        },
        Found::Wave(n, r) if n == a.newest[1] => match r {
            Ok(s) => {
                if a.setup.mode == Mode::Cycle {
                    a.setup.cycle_from = CycleFrom::Loudest;
                }
                (a.wave, a.setup.pos, a.setup.root) = (Wave::Sound(Arc::new(s)), 0.0, 0.0);
            }
            Err(e) => a.say(Err(format!("Could not take that as the waveform: {e}"))),
        },
        Found::Zone(id, Ok(s)) => {
            if let Some(z) = a.zones.iter_mut().find(|z| z.id == id) {
                z.wave = Wave::Sound(Arc::new(s));
            }
        }
        Found::Zone(_, Err(e)) => a.say(Err(e)),
        Found::Sine(None) => a.say(Err("No clearly pitched part found in this sound.".into())),
        Found::Sine(Some((at, part, hz))) => {
            if let Wave::Sound(s) = &a.wave {
                let (off, len) = trim(a, s);
                let secs = at as f64 / s.sr;
                a.setup.pos = (at.saturating_sub(off) as f64 / len.saturating_sub(2).max(1) as f64).min(1.0);
                a.say(Ok(format!("Most sine-like part: {secs:.2} s, {:.0}% in the fundamental, {hz:.1} Hz", part * 100.0)));
            }
        }
        Found::Tempo(bpm, beat) => {
            let k = &mut a.setup.knobs;
            (k.bpm, k.grid_off, a.follow) = (bpm, (beat * 1000.0 % (60000.0 / bpm)).round(), false);
            a.say(Ok(format!("Tempo {bpm} BPM, first beat at {:.0} ms", a.setup.knobs.grid_off)));
        }
        Found::Said(r) => a.say(r),
        Found::Target(..) | Found::Wave(..) => {}
    }
}

/// The part of the waveform's sound a sampler plays: where it starts, and its length.
fn trim(a: &AudikusUi, s: &Sound) -> (usize, usize) {
    a.res.as_ref().filter(|r| r.osc.kind != OscKind::Table).map_or((0, s.x.len()), |r| r.osc.trim)
}

fn answered(d: &mut DawState, ask: Ask, path: PathBuf) {
    match ask {
        Ask::Target => {
            let x = d.audikus_file(&path);
            d.audikus.set_target(x);
        }
        Ask::Wave | Ask::Zone(_) => {
            let (s, raw) = d.audikus_file(&path);
            d.audikus.set_sound(if let Ask::Zone(z) = ask { Some(z) } else { None }, s.name, raw);
        }
        Ask::Save => {
            let a = &mut d.audikus;
            let Some(r) = a.res.clone() else { return };
            let (bits, stems) = (a.setup.knobs.bits, a.setup.knobs.stems);
            a.spawn(move || Found::Said(r.save(&path, bits, stems).map(|f| format!("Saved {}{}", f[0].display(), if f.len() > 1 { format!(" and {} layers", f.len() - 1) } else { String::new() }))));
        }
        Ask::SaveSettings => {
            let r = serde_json::to_vec_pretty(&d.audikus.to_value()).map_err(|e| e.to_string()).and_then(|b| std::fs::write(&path, b).map_err(|e| e.to_string()));
            d.audikus.say(r.map(|_| format!("Saved {}", path.display())));
        }
        Ask::LoadSettings => {
            let read = || -> Result<Value, String> {
                if std::fs::metadata(&path).map_err(|e| e.to_string())?.len() > 1 << 20 {
                    return Err("too big for a settings file".into());
                }
                serde_json::from_slice(&std::fs::read(&path).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
            };
            let r = read().and_then(|v| d.audikus.apply(&v));
            d.audikus.say(r.map(|_| "Settings loaded".into()).map_err(|e| format!("Could not load {}: {e}", path.display())));
        }
    }
}

// ---------------------------------------------------------------- the window

fn window_id() -> egui::Id {
    egui::Id::NULL.with("karvus_audikus")
}

pub fn window(app: &mut App, ui: &mut Ui) {
    if !app.daw.audikus.open {
        return;
    }
    let mut open = !crate::ui::back(ui.ctx());
    let screen = ui.ctx().content_rect();
    crate::ui::place(
        egui::Window::new("Audikus")
            .id(window_id())
            .constrain_to(crate::ui::window_bounds(ui.ctx(), window_id()))
            .open(&mut open)
            .default_size(vec2(1440.0, 900.0).min(screen.size() - vec2(40.0, 80.0)))
            .min_size([380.0, 260.0])
            .pivot(egui::Align2::CENTER_CENTER)
            .default_pos(screen.center()),
        ui.ctx(),
        false,
    )
    .show(ui.ctx(), |ui| body(&mut app.daw, ui));
    app.daw.audikus.open = open;
}

/// From this width on the controls have a side of their own.
const WIDE: f32 = 940.0;

fn body(d: &mut DawState, ui: &mut Ui) {
    // the player and what to do with the result are always in reach
    // (as high as they were in the frame before: they wrap)
    let foot = d.audikus.foot;
    let full = ui.available_rect_before_wrap();
    let top = Rect::from_min_max(full.min, pos2(full.right(), (full.bottom() - foot).max(full.top() + 60.0)));
    let area = |ui: &mut Ui, r: Rect, id: &str, add: &mut dyn FnMut(&mut Ui)| {
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(r).id_salt(id));
        c.set_clip_rect(r.intersect(ui.clip_rect()));
        egui::ScrollArea::vertical().id_salt(id).auto_shrink([false, false]).show(&mut c, |ui| {
            ui.set_width(ui.available_width() - 8.0);
            add(ui);
        });
    };
    if full.width() >= WIDE {
        let x = full.left() + (full.width() * 0.52).round();
        area(ui, Rect::from_min_max(top.min, pos2(x - 4.0, top.bottom())), "audikus_left", &mut |ui| {
            inputs(d, ui);
            // the display takes what is left
            let used = ui.cursor().top() - ui.min_rect().top();
            screen(&mut d.audikus, ui, (top.height() - used - ts(58.0)).max(200.0));
        });
        area(ui, Rect::from_min_max(pos2(x + 4.0, top.top()), top.max), "audikus_right", &mut |ui| controls(d, ui));
    } else {
        area(ui, top, "audikus_all", &mut |ui| {
            inputs(d, ui);
            screen(&mut d.audikus, ui, 240.0);
            controls(d, ui);
        });
    }
    let mut c = ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_min_max(pos2(full.left(), top.bottom() + 4.0), full.max)).id_salt("audikus_foot"));
    footer(d, &mut c);
    let foot = c.min_rect().height() + 6.0;
    if (foot - d.audikus.foot).abs() > 0.5 {
        d.audikus.foot = foot;
        ui.ctx().request_repaint();
    }
    ui.allocate_rect(full, Sense::hover());
}

fn dim(t: impl Into<String>) -> RichText {
    RichText::new(t).small().color(pal::text_dim())
}

fn time(t: f64) -> String {
    format!("{}:{:04.1}", (t / 60.0) as u32, t % 60.0)
}

/// A box with a title, all of the width.
fn group<R>(ui: &mut Ui, title: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let r = egui::Frame::new().fill(pal::bg()).stroke(Stroke::new(lw(1.0), pal::bg_raised())).corner_radius(cr(6.0)).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(title).strong().color(pal::section()));
        ui.add_space(2.0);
        add(ui)
    });
    ui.add_space(6.0);
    r.inner
}

// ---- target and waveform

fn inputs(d: &mut DawState, ui: &mut Ui) {
    if ui.available_width() >= 520.0 {
        ui.columns(2, |c| {
            target_box(d, &mut c[0]);
            wave_box(d, &mut c[1]);
        });
    } else {
        target_box(d, ui);
        wave_box(d, ui);
    }
}

/// A file dropped on `r`, from outside or from the Files tab.
fn dropped(ui: &Ui, r: Rect) -> Option<PathBuf> {
    let inside = super::dropped_on(ui, r).into_iter().next();
    let over = ui.input(|i| i.pointer.latest_pos()).is_some_and(|p| r.contains(p)) && egui::DragAndDrop::has_payload_of_type::<PathBuf>(ui.ctx());
    if over {
        ui.painter().rect_stroke(r, cr(6.0), Stroke::new(lw(2.0), pal::accent()), egui::StrokeKind::Inside);
    }
    let own = (over && ui.input(|i| i.pointer.any_released())).then(|| egui::DragAndDrop::take_payload::<PathBuf>(ui.ctx())).flatten();
    inside.or(own.map(|p| (*p).clone()))
}

/// Lowest and highest values as a waveform over `r`.
fn wave_shape(p: &egui::Painter, r: Rect, peaks: &[[f32; 2]], c: Color32) {
    let top = peaks.iter().flatten().fold(1e-6f32, |m, v| m.max(v.abs()));
    let w = r.width().max(1.0) as usize;
    for x in 0..w.min(4000) {
        let (a, b) = (x * peaks.len() / w, ((x + 1) * peaks.len()).div_ceil(w).min(peaks.len()));
        let [lo, hi] = peaks.get(a..b).into_iter().flatten().fold([0f32; 2], |m, v| [m[0].min(v[0]), m[1].max(v[1])]);
        let y = |v: f32| r.center().y - v / top * r.height() * 0.45;
        p.vline(r.left() + x as f32 + 0.5, y(hi)..=y(lo).max(y(hi) + 1.0), Stroke::new(1.0, c));
    }
}

/// The menu with every sound of the song (and its MIDI clips, for a target).
enum FromSong {
    Clip(u64),
    Sound(String, Raw),
}
fn song_menu(d: &DawState, ui: &mut Ui, midi: bool) -> Option<FromSong> {
    let mut out = None;
    ui.menu_button("From the song", |ui| {
        egui::ScrollArea::vertical().max_height(320.0).show(ui, |ui| {
            let mut none = true;
            if midi {
                for (t, c) in d.project.tracks.iter().flat_map(|t| t.clips.iter().map(move |c| (t, c))) {
                    none = false;
                    if ui.selectable_label(d.selected_clip == Some(c.id), format!("{} · {}", t.name, c.name)).clicked() {
                        out = Some(FromSong::Clip(c.id));
                        ui.close();
                    }
                }
            } else {
                for (name, b, from, to) in sounds(&d.project) {
                    none = false;
                    let secs = (to - from) as f64 / b.sample_rate.max(1) as f64;
                    if ui.button(format!("{name} · {}", time(secs))).clicked() {
                        out = Some(FromSong::Sound(name, Raw::Audio(b, from, to)));
                        ui.close();
                    }
                }
            }
            if none {
                ui.label(dim("The song has no sounds yet"));
            }
        });
    })
    .response
    .hint(if midi { "Any clip of the song" } else { "Clips, and the samples of samplers" });
    out
}

fn ask(a: &mut AudikusUi, what: Ask, title: &str) {
    let f = dialog::new().set_title(title);
    let p = match what {
        Ask::Save => dialog::save_file(f.add_filter("WAV", &["wav"]).set_file_name(format!("{}.wav", a.source.as_ref().map_or("audikus", |s| &s.0.name)))),
        Ask::SaveSettings => dialog::save_file(f.add_filter("Settings", &["json"]).set_file_name("audikus-settings.json")),
        Ask::LoadSettings => dialog::pick_file(f.add_filter("Settings", &["json"])),
        _ => dialog::pick_file(f),
    };
    a.dialog = Some((what, p));
}

fn target_box(d: &mut DawState, ui: &mut Ui) {
    let r = ui.scope(|ui| {
        group(ui, "Target", |ui| {
            let name = match &d.audikus.source {
                Some((s, t)) => format!("{} · {}{}", s.name, time(t.secs()), if t.notes.is_some() { " · notes" } else { "" }),
                None => "No target".into(),
            };
            ui.add(egui::Label::new(name).truncate());
            ui.horizontal_wrapped(|ui| {
                match song_menu(d, ui, true) {
                    Some(FromSong::Clip(id)) => take_clip(d, id),
                    _ => {
                        if let Some(id) = d.selected_clip {
                            if ui.button("Selected clip").hint("Take the clip selected in the arrangement as it is now").clicked() {
                                take_clip(d, id);
                            }
                        }
                    }
                }
                if ui.button("File…").hint("A sound, a video or a MIDI file. The result goes to the playhead").clicked() {
                    ask(&mut d.audikus, Ask::Target, "Target");
                }
                let a = &mut d.audikus;
                if a.region.is_some() && ui.button("Clear selection").clicked() {
                    a.region = None;
                }
            });
            target_wave(&mut d.audikus, ui);
            let a = &d.audikus;
            let note = match (&a.source, a.region) {
                (None, _) => "A clip, a sound, a video or MIDI: drop a file here".to_string(),
                (Some((_, t)), Some((x, y))) => format!("Only {} to {} ({:.2} s). Double-click for all of it", time(x as f64 / t.sr), time(y as f64 / t.sr), (y - x) as f64 / t.sr),
                _ => "Drag over it to use only a part".into(),
            };
            ui.add(egui::Label::new(dim(note)).truncate());
        });
    });
    if let Some(p) = dropped(ui, r.response.rect) {
        answered(d, Ask::Target, p);
    }
}

/// The target's waveform: drag for a part, click for the place to listen from.
fn target_wave(a: &mut AudikusUi, ui: &mut Ui) {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), ts(84.0)), Sense::click_and_drag());
    let p = ui.painter_at(r);
    p.rect_filled(r, cr(3.0), pal::wave_back());
    let Some((_, t)) = a.source.clone() else { return };
    let n = t.len();
    let at = |q: egui::Pos2| (((q.x - r.left()) / r.width()).clamp(0.0, 1.0) as f64 * n as f64) as usize;
    let x = |s: usize| r.left() + (s as f64 / n as f64) as f32 * r.width();
    if resp.drag_started() {
        a.drag = ui.input(|i| i.pointer.press_origin()).map(|q| Drag::Region(at(q)));
    }
    if let (Some(Drag::Region(from)), Some(q)) = (a.drag, resp.interact_pointer_pos()) {
        let to = at(q);
        a.region = Some((from.min(to), from.max(to)));
    }
    if resp.drag_stopped() {
        a.drag = None;
        // too short to be meant
        a.region = a.region.filter(|g| (g.1 - g.0) as f64 > 0.05 * t.sr);
        a.cursor = a.region.map_or(a.cursor, |g| g.0);
    }
    if resp.double_clicked() {
        a.region = None;
    } else if resp.clicked() {
        if let Some(q) = resp.interact_pointer_pos() {
            a.cursor = at(q);
            if let Some(res) = a.res.as_ref().filter(|res| !a.quick && (res.range.0..res.range.1).contains(&a.cursor)) {
                (a.pos, a.seek) = ((a.cursor - res.range.0) as f64 / res.sr, true);
            }
        }
    }
    wave_shape(&p, r, &t.peaks, pal::wave());
    if let Some((s, e)) = a.region {
        let g = Rect::from_x_y_ranges(x(s)..=x(e), r.y_range());
        p.rect_filled(g, 0.0, pal::sel());
        for e in [g.left(), g.right()] {
            p.vline(e, r.y_range(), Stroke::new(lw(1.0), pal::accent()));
        }
    }
    if a.quick {
        let (s, e) = a.range(&t);
        p.rect_filled(Rect::from_min_max(pos2(x(s), r.bottom() - 4.0), pos2(x(e), r.bottom())), 0.0, pal::accent());
    }
    p.vline(x(a.cursor), r.top()..=r.top() + 9.0, Stroke::new(lw(1.5), pal::accent()));
    if let Some(res) = a.res.as_ref().filter(|res| Arc::ptr_eq(&res.target, &t)) {
        backdrop::playhead(&p, x(res.range.0 + (a.pos * res.sr) as usize), r.y_range(), Stroke::new(lw(1.5), pal::playhead()));
    }
    resp.hint("Drag for a part of it, double-click for all. A click sets where to listen from (and where Quick preview starts)");
}

fn wave_box(d: &mut DawState, ui: &mut Ui) {
    let r = ui.scope(|ui| {
        group(ui, "Waveform to build with", |ui| {
            ui.horizontal_wrapped(|ui| {
                let a = &mut d.audikus;
                let all = Shape::ALL.into_iter().map(Wave::Shape).chain([Wave::Morph, Wave::Target]);
                for w in all {
                    let on = match (&w, &a.wave) {
                        (Wave::Target, Wave::Target) => true,
                        (w, now) => w.tag().is_some() && w.tag() == now.tag(),
                    };
                    let tip = match w {
                        Wave::Morph => "A wavetable that goes from a sine through a triangle, a saw and a square to a pulse",
                        Wave::Target => "A waveform made of the target's own harmonics: its own timbre",
                        _ => "A built-in waveform",
                    };
                    if ui.selectable_label(on, w.name()).hint(tip).clicked() {
                        a.set_wave(w);
                    }
                }
            });
            ui.horizontal_wrapped(|ui| {
                if let Some(FromSong::Sound(n, raw)) = song_menu(d, ui, false) {
                    d.audikus.set_sound(None, n, raw);
                }
                if ui.button("File…").hint("Any sound or video, or a wavetable (Serum, Vital)").clicked() {
                    ask(&mut d.audikus, Ask::Wave, "Waveform");
                }
                if let Wave::Sound(s) = &d.audikus.wave {
                    ui.add(egui::Label::new(RichText::new(&s.name).strong()).truncate());
                }
            });
            waveform(&mut d.audikus, ui);
        });
    });
    if let Some(p) = dropped(ui, r.response.rect) {
        answered(d, Ask::Wave, p);
    }
}

/// How the waveform is used, from where in its sound, and what it looks like.
fn waveform(a: &mut AudikusUi, ui: &mut Ui) {
    ui.horizontal_wrapped(|ui| {
        let morph = matches!(a.wave, Wave::Morph);
        ui.add_enabled_ui(!morph, |ui| pick(ui, "mode", &mut a.setup.mode, Mode::ALL, |m| m.label().into(), 230.0));
        if a.setup.mode.sampler() {
            ui.add(egui::DragValue::new(&mut a.setup.root).range(0.0..=10000.0).speed(0.5).custom_formatter(|v, _| if v < 10.0 { "Root: auto".into() } else { format!("Root: {v:.1} Hz") }).custom_parser(|t| t.trim_start_matches("Root:").trim_end_matches("Hz").trim().parse().ok().or(Some(0.0))))
                .hint("The sound's own pitch in Hz (0: found by itself)");
        }
        if a.setup.mode == Mode::Cycle && matches!(a.wave, Wave::Sound(_)) {
            pick(ui, "cycle_from", &mut a.setup.cycle_from, CycleFrom::ALL, |c| c.label().into(), 230.0);
        }
    });
    let osc = a.res.as_ref().map(|r| r.osc.clone());
    let table = osc.as_ref().filter(|o| o.kind == OscKind::Table && !a.setup.mode.sampler());
    // the whole sound, with the place it is taken from
    let long = match &a.wave {
        Wave::Sound(s) if s.x.len() > 4096 && a.setup.mode != Mode::Scan => Some(s.clone()),
        _ => None,
    };
    let height = ts(84.0) - if long.is_some() { ts(38.0) } else { 0.0 };
    if !a.setup.mode.sampler() || long.is_none() {
        let (r, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
        let p = ui.painter_at(r);
        p.rect_filled(r, cr(3.0), pal::wave_back());
        if let Some(o) = table {
            cycles(a, &p, r, &o.frames.iter().map(|f| &f.mips[0].table[..]).collect::<Vec<_>>());
        } else if let Wave::Sound(s) = &a.wave {
            wave_shape(&p, r, &s.peaks, pal::wave());
        } else if let Some(o) = osc.as_ref().filter(|o| !o.data.is_empty()) {
            // a built-in shape, looped like a sample
            cycles(a, &p, r, &[&o.data]);
        }
    }
    if let Some(s) = long {
        let h = if a.setup.mode.sampler() { ts(84.0) } else { ts(34.0) };
        let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), h), Sense::click_and_drag());
        let p = ui.painter_at(r);
        p.rect_filled(r, cr(3.0), pal::wave_back());
        wave_shape(&p, r, &s.peaks, pal::wave());
        if let Some(q) = resp.interact_pointer_pos().filter(|_| resp.dragged() || resp.clicked()) {
            let at = ((q.x - r.left()) / r.width()).clamp(0.0, 1.0) as f64 * s.x.len() as f64;
            let (off, room) = if a.setup.mode.sampler() {
                let (off, len) = trim(a, &s);
                (off as f64, len.saturating_sub(2))
            } else {
                a.setup.cycle_from = CycleFrom::Manual;
                (0.0, cycle_room(s.x.len(), s.sr))
            };
            a.setup.pos = ((at - off) / room.max(1) as f64).clamp(0.0, 1.0);
        }
        if let Some(t) = osc.as_ref().and_then(|o| o.from) {
            let x = r.left() + t.at as f32 * r.width();
            p.rect_filled(Rect::from_min_size(pos2(x, r.top()), vec2((t.span as f32 * r.width()).max(2.0), r.height())), 0.0, pal::sel());
            p.vline(x, r.y_range(), Stroke::new(lw(1.5), pal::accent()));
        }
        resp.hint("Click or drag: where the waveform is taken from");
    }
    let frames = table.map_or(1, |o| o.frames.len());
    let scan = a.setup.mode == Mode::Scan;
    if matches!(a.wave, Wave::Sound(ref s) if s.x.len() > 4096 && !scan) || scan && frames > 1 {
        ui.horizontal(|ui| {
            ui.label(RichText::new(if scan { "Frame" } else if a.setup.mode.sampler() { "Start" } else { "Position" }).color(pal::text_dim()));
            ui.spacing_mut().slider_width = (ui.available_width() - ts(190.0)).max(60.0);
            let mut v = a.setup.pos * 100.0;
            if ui.add(egui::Slider::new(&mut v, 0.0..=100.0).suffix(" %").fixed_decimals(1)).hint("Where the waveform is taken from").changed() {
                a.setup.pos = v / 100.0;
                match a.setup.mode {
                    Mode::Cycle => a.setup.cycle_from = CycleFrom::Manual,
                    Mode::Scan => a.setup.knobs.scan_by = ScanBy::Manual,
                    _ => {}
                }
            }
            if ui.button("Most sine-like").hint("Find the purest tone in it: the cleanest result").clicked() {
                match (&a.wave, a.setup.mode) {
                    (_, Mode::Scan) => {
                        let at = table.map_or(0.0, |o| o.sine_index as f64 / (frames - 1) as f64);
                        a.setup.pos = if a.setup.knobs.flip { 1.0 - at } else { at };
                        a.setup.knobs.scan_by = ScanBy::Manual;
                    }
                    (_, Mode::Cycle) => a.setup.cycle_from = CycleFrom::Sine,
                    (Wave::Sound(s), _) => {
                        let s = s.clone();
                        a.spawn(move || Found::Sine(find_sine_like(&s.x, s.sr).map(|b| (b.start, b.sineness, b.pitch.freq))));
                    }
                    _ => {}
                }
            }
        });
    }
    if let Some(o) = &osc {
        ui.add(egui::Label::new(dim(&o.note)).truncate()).hint(&o.note);
    }
}

/// One cycle twice, or the frames of a wavetable behind each other.
fn cycles(a: &AudikusUi, p: &egui::Painter, r: Rect, frames: &[&[f32]]) {
    let line = |t: &[f32], times: usize, area: Rect, s: Stroke| {
        let top = t.iter().fold(1e-6f32, |m, v| m.max(v.abs()));
        let n = 200;
        let pts = (0..=n).map(|i| pos2(area.left() + area.width() * i as f32 / n as f32, area.center().y - t[(i * times * t.len() / n) % t.len()] / top * area.height() * 0.45)).collect();
        p.line(pts, s);
    };
    let k = frames.len();
    if k == 1 {
        line(frames[0], 2, r.shrink2(vec2(4.0, 2.0)), Stroke::new(lw(1.5), pal::wave()));
        return;
    }
    let shown = k.min(24);
    let place = |q: f32| {
        let size = vec2(r.width() * 0.7, r.height() * 0.6);
        Rect::from_min_size(pos2(r.left() + 6.0 + q * (r.width() * 0.3 - 12.0), r.bottom() - size.y - 2.0 - q * (r.height() * 0.4 - 4.0)), size)
    };
    for i in (0..shown).rev() {
        let q = i as f32 / (shown - 1) as f32;
        line(frames[(q * (k - 1) as f32).round() as usize], 1, place(q), Stroke::new(lw(1.0), pal::wave().gamma_multiply(0.75 - 0.5 * q)));
    }
    if a.setup.knobs.scan_by == ScanBy::Manual {
        let q = if a.setup.knobs.flip { 1.0 - a.setup.pos } else { a.setup.pos } as f32;
        line(frames[(q * (k - 1) as f32).round() as usize], 1, place(q), Stroke::new(lw(2.0), pal::accent()));
    }
}

// ---- the display and the player

fn screen(a: &mut AudikusUi, ui: &mut Ui, height: f32) {
    egui::Frame::new().fill(pal::bg()).stroke(Stroke::new(lw(1.0), pal::bg_raised())).corner_radius(cr(6.0)).inner_margin(egui::Margin::symmetric(10, 8)).show(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            pick(ui, "view", &mut a.view, View::ALL, |v| v.label().into(), 190.0);
            match a.band {
                None => {
                    ui.label(dim("Drag up or down for a band, click a partial for its pitch"));
                }
                Some((lo, hi)) => {
                    ui.label(format!("{lo:.0} to {hi:.0} Hz"));
                    for (on, l, tip) in [(true, "Solo", "Only this band"), (false, "Mute", "All but this band")] {
                        if ui.selectable_label(a.band_on == Some(on), l).hint(tip).clicked() {
                            a.band_on = if a.band_on == Some(on) { None } else { Some(on) };
                        }
                    }
                    if ui.button("Clear").clicked() {
                        (a.band, a.band_on) = (None, None);
                    }
                }
            }
        });
        display(a, ui, height);
    });
    ui.add_space(6.0);
}

fn display(a: &mut AudikusUi, ui: &mut Ui, height: f32) {
    let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click_and_drag());
    let p = ui.painter_at(r);
    p.rect_filled(r, cr(3.0), pal::wave_back());
    let Some(res) = a.res.clone() else {
        let t = if a.source.is_none() { "Select a clip, or drop a sound on Target" } else if a.msg.as_ref().is_some_and(|m| !m.0) { "" } else { "Rendering…" };
        p.text(r.center(), egui::Align2::CENTER_CENTER, t, fid(13.0), pal::text_dim());
        return;
    };
    let key = format!("{:p} {:?} {:?}", Arc::as_ptr(&res), a.view, (pal::wave_back(), pal::wave(), pal::error(), pal::accent()));
    if a.tex.as_ref().is_none_or(|t| t.0 != key) {
        let t = ui.ctx().load_texture("audikus", picture(&res, a.view), egui::TextureOptions::LINEAR);
        a.tex = Some((key, t));
    }
    if let Some((_, t)) = &a.tex {
        p.image(t.id(), r, Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
    }
    let split = a.view == View::Split;
    let halves = if split { vec![Rect::from_min_max(r.min, pos2(r.right(), r.center().y)), Rect::from_min_max(pos2(r.left(), r.center().y), r.max)] } else { vec![r] };
    let (lo, hi) = (res.view.0.log2(), res.view.1.log2());
    let hz_at = |y: f32| {
        let h = halves.iter().find(|h| y < h.bottom()).unwrap_or(&halves[halves.len() - 1]);
        2f64.powf(hi - (hi - lo) * ((y - h.top()) / h.height()).clamp(0.0, 1.0) as f64)
    };
    let y_of = |h: &Rect, hz: f64| h.top() + ((hi - hz.log2()) / (hi - lo)) as f32 * h.height();
    let secs = res.mix.duration_secs();

    if resp.drag_started() {
        a.drag = ui.input(|i| i.pointer.press_origin()).map(|q| Drag::Band(hz_at(q.y)));
    }
    if let (Some(Drag::Band(from)), Some(q)) = (a.drag, resp.interact_pointer_pos()) {
        let to = hz_at(q.y);
        if (from / to).log2().abs() > 0.02 {
            a.band = Some((from.min(to), from.max(to)));
        }
    }
    if resp.drag_stopped() {
        a.drag = None;
    }
    if let Some(q) = resp.interact_pointer_pos().filter(|_| resp.clicked()) {
        let fx = ((q.x - r.left()) / r.width()).clamp(0.0, 1.0) as f64;
        match near(&res, fx, hz_at(q.y)).filter(|_| a.view == View::Partials) {
            Some(f) => a.band = Some((f * 2f64.powf(-1.0 / 24.0), f * 2f64.powf(1.0 / 24.0))),
            None => (a.pos, a.seek) = (fx * secs, true),
        }
    }

    for (i, h) in halves.iter().enumerate() {
        for hz in [50.0, 100.0, 200.0, 500.0, 1000.0, 2000.0, 5000.0, 10000.0] {
            if hz > res.view.0 && hz < res.view.1 {
                let y = y_of(h, hz);
                p.hline(h.left()..=h.left() + 5.0, y, Stroke::new(lw(1.0), pal::text_dim()));
                p.text(pos2(h.left() + 8.0, y), egui::Align2::LEFT_CENTER, if hz >= 1000.0 { format!("{}k", hz / 1000.0) } else { hz.to_string() }, fid(10.0), pal::text_dim());
            }
        }
        if let Some((b0, b1)) = a.band {
            let c = if a.band_on.is_some() { pal::accent() } else { pal::text_dim() };
            let b = Rect::from_x_y_ranges(h.x_range(), y_of(h, b1).max(h.top())..=y_of(h, b0).min(h.bottom()));
            p.rect_filled(b, 0.0, c.gamma_multiply(0.2));
            p.rect_stroke(b, 0.0, Stroke::new(lw(1.0), c), egui::StrokeKind::Inside);
        }
        if split {
            p.text(h.right_top() + vec2(-6.0, 4.0), egui::Align2::RIGHT_TOP, ["Original", "Result"][i], fid(11.0), pal::text());
        }
    }
    if split {
        p.hline(r.x_range(), r.center().y, Stroke::new(lw(1.5), pal::accent()));
    }
    if a.view == View::Diff {
        let mut at = r.right_top() + vec2(-10.0, 6.0);
        for (t, c) in [("missing", pal::accent()), ("extra", pal::error())] {
            let g = p.layout_no_wrap(t.into(), fid(11.0), c);
            let b = Rect::from_min_size(at - vec2(g.size().x, 0.0), g.size());
            p.rect_filled(b.expand2(vec2(5.0, 2.0)), cr(3.0), pal::wave_back());
            at.x = b.left() - 14.0;
            p.galley(b.min, g, c);
        }
    }
    backdrop::playhead(&p, r.left() + (a.pos / secs.max(1e-9)) as f32 * r.width(), r.y_range(), Stroke::new(lw(1.5), pal::playhead()));
    if let Some(q) = resp.hover_pos() {
        // (in the hint bar only: a tooltip would cover the picture)
        crate::ui::set_hint(ui.ctx(), &format!("{:.0} Hz · {:.2} s", hz_at(q.y), ((q.x - r.left()) / r.width()) as f64 * secs));
    }
}

/// The partial nearest to a click, within an eighth of an octave.
fn near(r: &Rendered, x: f64, hz: f64) -> Option<f64> {
    let n = r.an.frames();
    let f = (x * n as f64) as usize;
    let all = (f.saturating_sub(2)..(f + 3).min(n)).flat_map(|f| r.an.off[f]..r.an.off[f + 1]).map(|p| r.an.freqs[p] as f64);
    all.map(|f| ((f / hz).log2().abs(), f)).filter(|d| d.0 < 0.12).min_by(|a, b| a.0.total_cmp(&b.0)).map(|d| d.1)
}

fn picture(r: &Rendered, view: View) -> egui::ColorImage {
    let (back, ink) = (pal::wave_back(), pal::wave());
    let shades: Vec<Color32> = (0..=255).map(|i| color::blend(back, ink, i as f32 / 255.0)).collect();
    let level = |v: &f32| shades[(((v + 100.0) / 100.0).clamp(0.0, 1.0).powf(1.7) * 255.0) as usize];
    let [orig, res] = &r.specs;
    let (h, px): (usize, Vec<Color32>) = match view {
        View::Partials => (SH, r.tracks.iter().map(|v| shades[(v.clamp(0.0, 1.0) * 255.0) as usize]).collect()),
        View::Orig => (SH, orig.iter().map(level).collect()),
        View::Res => (SH, res.iter().map(level).collect()),
        View::Split => (SH * 2, orig.iter().chain(res).map(level).collect()),
        View::Diff => {
            let (more, less) = (pal::error(), pal::accent());
            let one = |(a, b): (&f32, &f32)| {
                let (a, b) = (a.max(-100.0), b.max(-100.0));
                let m = a.max(b);
                let base = shades[(((m + 100.0) / 100.0).clamp(0.0, 1.0) * 60.0) as usize];
                color::blend(base, if b > a { more } else { less }, ((b - a).abs() / 18.0).min(1.0) * ((m + 85.0) / 45.0).clamp(0.0, 1.0))
            };
            (SH, orig.iter().zip(res).map(one).collect())
        }
    };
    egui::ColorImage::new([SW, h], px)
}

fn player(a: &mut AudikusUi, ui: &mut Ui) {
    let secs = a.res.as_ref().map_or(0.0, |r| r.mix.duration_secs());
    ui.horizontal_wrapped(|ui| {
        let play = egui::Button::new(RichText::new(if a.play { "Pause" } else { "Play" }).strong().color(pal::primary_text())).fill(pal::primary()).min_size(vec2(64.0, 24.0));
        if ui.add_enabled(a.res.is_some(), play).hint(format!("{} with the pointer over this window", shortcuts::label(Cmd::Play))).clicked() {
            a.play = !a.play;
        }
        ui.label(RichText::new(format!("{} / {}", time(a.pos), time(secs))).monospace());
        ui.separator();
        if ui.selectable_label(a.mix == 0.0, "A · Original").hint("Hear the original (A)").clicked() {
            a.mix = 0.0;
        }
        ui.spacing_mut().slider_width = 110.0;
        ui.add(egui::Slider::new(&mut a.mix, 0.0..=1.0).show_value(false)).hint("Mix between the original and the result");
        if ui.selectable_label(a.mix == 1.0, "B · Result").hint("Hear the result (B)").clicked() {
            a.mix = 1.0;
        }
        ui.separator();
        ui.checkbox(&mut a.level, "Match levels").hint("Play the result as loud as the original, and place it that loud");
        ui.checkbox(&mut a.looped, "Loop");
        ui.checkbox(&mut a.quick, "Quick preview").hint("Render only 6 s, from where you last clicked on the target: changes are heard sooner");
    });
}

// ---- the controls

fn pick<T: Copy + PartialEq>(ui: &mut Ui, id: &str, v: &mut T, all: &[T], label: impl Fn(T) -> String, width: f32) {
    egui::ComboBox::from_id_salt(("audikus", id)).selected_text(label(*v)).width(width.min(ui.available_width())).truncate().show_ui(ui, |ui| {
        for x in all {
            ui.selectable_value(v, *x, label(*x));
        }
    });
}

/// A control with its name on the left.
fn row(ui: &mut Ui, name: &str, help: &str, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        let (r, _) = ui.allocate_exact_size(vec2(ts(96.0), ts(18.0)), Sense::hover());
        let mut c = ui.new_child(egui::UiBuilder::new().max_rect(r).layout(egui::Layout::left_to_right(egui::Align::Center)));
        let l = c.add(egui::Label::new(RichText::new(name).color(pal::label())).truncate());
        if !help.is_empty() {
            l.hint(help);
        }
        ui.spacing_mut().slider_width = (ui.available_width() - ts(76.0)).max(50.0);
        add(ui);
    });
}

fn slide(ui: &mut Ui, name: &str, help: &str, v: &mut f64, range: std::ops::RangeInclusive<f64>, step: f64, unit: &str) {
    row(ui, name, help, |ui| {
        let r = ui.add(egui::Slider::new(v, range).step_by(step).max_decimals(if step >= 1.0 { 0 } else { 2 }).suffix(unit));
        if !help.is_empty() {
            r.hint(help);
        }
    });
}

type Card = fn(&mut AudikusUi, &mut Ui, bool);

fn controls(d: &mut DawState, ui: &mut Ui) {
    presets(&mut d.audikus, ui);
    let song = d.audikus.source.is_some() && d.audikus.follow;
    let a = &mut d.audikus;
    // (with about how many rows each has)
    let mut cards: Vec<(usize, Card)> = vec![(14, analysis), (10, building)];
    match a.setup.mode {
        Mode::Loop => cards.push((4, sampler)),
        Mode::Oneshot => cards.push((3, sampler)),
        Mode::Scan => cards.push((7, scanning)),
        _ => {}
    }
    cards.extend([(9, rhythm as Card), (6, transients), (7, output)]);
    let n = ((ui.available_width() / ts(270.0)) as usize).clamp(1, 4);
    // each on the shortest column so far
    let mut cols: Vec<(usize, Vec<Card>)> = vec![(0, vec![]); n];
    for (rows, c) in cards {
        if let Some(col) = cols.iter_mut().min_by_key(|c| c.0) {
            col.0 += rows;
            col.1.push(c);
        }
    }
    ui.columns(n, |ui| {
        for (ui, (_, cards)) in ui.iter_mut().zip(&cols) {
            cards.iter().for_each(|c| c(a, ui, song));
        }
    });
    zones(d, ui);
}

fn presets(a: &mut AudikusUi, ui: &mut Ui) {
    group(ui, "Presets", |ui| {
        ui.horizontal_wrapped(|ui| {
            for (i, name) in PRESETS.iter().enumerate() {
                let k = a.setup.knobs.with_preset(i);
                if ui.selectable_label(k == a.setup.knobs, *name).clicked() {
                    a.setup.knobs = k;
                }
            }
            let mut gone = None;
            for (name, v) in &a.presets {
                let mut k = a.setup.knobs.clone();
                k.read(v);
                if ui.selectable_label(k == a.setup.knobs, name).hint("A preset of yours").clicked() {
                    a.setup.knobs = k;
                }
                let sure = a.sure.as_ref() == Some(name);
                if ui.small_button(if sure { "Delete?" } else { "×" }).hint(format!("Delete the preset {name} (click twice)")).clicked() {
                    if sure {
                        gone = Some(name.clone());
                    } else {
                        a.sure = Some(name.clone());
                    }
                }
            }
            if let Some(n) = gone {
                a.presets.remove(&n);
                a.sure = None;
                a.keep();
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.add(egui::TextEdit::singleline(&mut a.preset_name).hint_text("name").desired_width(110.0));
            let name = a.preset_name.trim().to_string();
            let taken = PRESETS.contains(&name.as_str());
            if ui.add_enabled(!name.is_empty() && !taken, egui::Button::new("Save preset")).hint(if taken { "That's a built-in preset's name" } else { "Keep all the controls below under this name" }).clicked() {
                let mut v = json!(a.setup.knobs);
                // how it is written out is not part of a sound
                if let Some(o) = v.as_object_mut() {
                    ["bits", "stems", "midiPoly", "midiDrums"].iter().for_each(|k| drop(o.remove(*k)));
                }
                a.presets.insert(name, v);
                a.preset_name.clear();
                a.keep();
            }
            ui.separator();
            if ui.button("Save settings…").hint("A file for Audikus here or on its web page").clicked() {
                ask(a, Ask::SaveSettings, "Save Audikus settings");
            }
            if ui.button("Load settings…").clicked() {
                ask(a, Ask::LoadSettings, "Load Audikus settings");
            }
            let sure = a.sure.as_deref() == Some("");
            if ui.button(if sure { "Really reset?" } else { "Reset all" }).hint("Every control back to its default (click twice). Your presets stay").clicked() {
                if sure {
                    let b = AudikusUi::default();
                    (a.setup, a.wave, a.band, a.band_on, a.region, a.view, a.mix) = (b.setup, b.wave, None, None, None, b.view, b.mix);
                    (a.level, a.looped, a.quick, a.follow, a.sure) = (true, false, false, true, None);
                    a.zones.clear();
                } else {
                    a.sure = Some(String::new());
                }
            }
        });
    });
}

fn analysis(a: &mut AudikusUi, ui: &mut Ui, _: bool) {
    let notes = a.source.as_ref().is_some_and(|s| s.1.notes.is_some());
    let k = &mut a.setup.knobs;
    group(ui, "Analysis", |ui| {
        if notes {
            ui.label(dim("The target is notes: they are played as they are"));
        }
        ui.add_enabled_ui(!notes, |ui| {
            row(ui, "Follow", "Melody follows just the main voice: clean leads out of busy mixes", |ui| pick(ui, "amode", &mut k.amode, Follow::ALL, |v| v.label().into(), 400.0));
            row(ui, "Partials", "Peaks kept in each window, 1 to 1000", |ui| {
                let show = |v: f64| 10f64.powf(v / 100.0).round();
                ui.add(egui::Slider::new(&mut k.partials, 0.0..=300.0).step_by(1.0).custom_formatter(move |v, _| show(v).to_string()).custom_parser(|t| t.trim().parse::<f64>().ok().map(|v| v.max(1.0).log10() * 100.0)));
            });
            row(ui, "Window", "Short: tight timing. Long: exact pitch, better bass", |ui| pick(ui, "fft", &mut k.fft, &FFTS, |v| format!("{v} samples"), 400.0));
            row(ui, "Overlap", "More: smoother tracks and attacks, slower", |ui| pick(ui, "over", &mut k.over, &OVERS, |v| format!("{v}×"), 400.0));
            row(ui, "Zero padding", "Finer estimates of pitch and level", |ui| pick(ui, "zp", &mut k.zp, &ZPS, |v| format!("{v}×"), 400.0));
            row(ui, "Window shape", "Cleaner shapes find fewer false peaks, but blur close ones", |ui| pick(ui, "win", &mut k.win, Window::ALL, |v| v.label().into(), 400.0));
            slide(ui, "Floor", "Leaves out peaks quieter than this", &mut k.floor, -120.0..=-20.0, 1.0, " dB");
            slide(ui, "Relative floor", "Leaves out peaks this far under the loudest one in the window", &mut k.rel, -120.0..=-10.0, 1.0, " dB");
            slide(ui, "Lowest pitch", "", &mut k.fmin, 20.0..=1000.0, 1.0, " Hz");
            slide(ui, "Highest pitch", "", &mut k.fmax, 500.0..=22000.0, 100.0, " Hz");
            ui.checkbox(&mut k.multires, "Multi-resolution").hint("A window twice as long below 300 Hz, half as long above 2.5 kHz: sharp bass and sharp hats");
            ui.checkbox(&mut k.stereo, "Stereo").hint("Keep where each partial sits between left and right");
        });
        ui.checkbox(&mut k.midi_drums, "Skip MIDI drum channel").hint("MIDI files as the target: leave out channel 10");
    });
}

fn building(a: &mut AudikusUi, ui: &mut Ui, _: bool) {
    let sampler = a.setup.mode.sampler();
    let k = &mut a.setup.knobs;
    group(ui, "Resynthesis", |ui| {
        ui.checkbox(&mut k.lock, "Phase lock").hint("Follow the measured phases: much closer to the original in the wavetable modes");
        ui.checkbox(&mut k.fit, "Fit to waveform").hint("Count the harmonics the waveform brings along, so they aren't there twice");
        ui.checkbox(&mut k.snap, "Snap to semitones").hint("Every partial becomes a note");
        ui.add_enabled_ui(!sampler, |ui| ui.checkbox(&mut k.aa, "Anti-alias").hint("Wavetable modes. Off: raw fold-over"));
        ui.add_enabled_ui(sampler, |ui| ui.checkbox(&mut k.formant, "Keep formants").hint("Sampler modes: pitch with grains, so that voices keep their character"));
        ui.checkbox(&mut k.norm, "Normalize output").hint("The loudest peak at -1 dB");
        slide(ui, "Noise layer", "Adds the unpitched part back as filtered noise", &mut k.noise, 0.0..=200.0, 5.0, " %");
        slide(ui, "Glide", "How far a partial may bend and stay the same oscillator, in semitones", &mut k.glide, 0.25..=3.0, 0.25, " st");
    });
}

fn sampler(a: &mut AudikusUi, ui: &mut Ui, _: bool) {
    let looped = a.setup.mode == Mode::Loop;
    let k = &mut a.setup.knobs;
    group(ui, "Sampler", |ui| {
        if looped {
            slide(ui, "Loop length", "Loop a short stretch from the start on. 0: the rest of the sound", &mut k.loop_ms, 0.0..=2000.0, 5.0, " ms");
            slide(ui, "Loop crossfade", "Smooths the jump back to the loop's start", &mut k.xfade_ms, 0.0..=200.0, 1.0, " ms");
        } else {
            ui.label(dim("Each note plays the sound once, from Start on"));
        }
    });
}

fn scanning(a: &mut AudikusUi, ui: &mut Ui, _: bool) {
    let k = &mut a.setup.knobs;
    group(ui, "Wavetable scan", |ui| {
        row(ui, "Scan by", "What moves through the frames", |ui| pick(ui, "scan_by", &mut k.scan_by, ScanBy::ALL, |v| v.label().into(), 400.0));
        slide(ui, "LFO rate", "Scan by LFO", &mut k.scan_rate, 0.05..=20.0, 0.05, " Hz");
        slide(ui, "Sweep time", "Scan by note age: the time to the last frame", &mut k.scan_time, 0.05..=10.0, 0.05, " s");
        ui.checkbox(&mut k.flip, "Reverse scan");
        row(ui, "Frames from", "Auto: wavetable files are read as frames of 2048 samples, other sounds by their pitch", |ui| pick(ui, "frame_size", &mut k.frame_size, &FrameSize::ALL, |v| v.label(), 400.0));
        row(ui, "Frames to pull", "For pitch-tracked frames and From target", |ui| pick(ui, "frames", &mut k.frames, &FRAMES, |v| v.to_string(), 400.0));
    });
}

fn rhythm(a: &mut AudikusUi, ui: &mut Ui, song: bool) {
    group(ui, "Rhythm", |ui| {
        let k = &mut a.setup.knobs;
        row(ui, "Grid", "Every step can start the waveform again, and be cut short", |ui| pick(ui, "grid", &mut k.grid, Grid::ALL, |v| v.label().into(), 400.0));
        ui.add_enabled_ui(k.grid != Grid::Off, |ui| {
            slide(ui, "Retrigger", "The chance that a step starts the sample or cycle again", &mut k.retrig, 0.0..=100.0, 1.0, " %");
            slide(ui, "Gate", "Under 100 %: every step is cut short, for stutters", &mut k.gate, 5.0..=100.0, 1.0, " %");
        });
        ui.checkbox(&mut a.follow, "Follow the song").hint("The grid keeps to the song's tempo and beats");
        if !song {
            let k = &mut a.setup.knobs;
            slide(ui, "Tempo", "", &mut k.bpm, 40.0..=300.0, 0.5, " BPM");
            slide(ui, "Beat offset", "Where the first beat is", &mut k.grid_off, 0.0..=2000.0, 1.0, " ms");
        }
        let t = a.source.as_ref().map(|s| s.1.clone()).filter(|t| t.notes.is_none());
        if ui.add_enabled(t.is_some(), egui::Button::new("Detect tempo")).hint("From the target's attacks, with its first beat").clicked() {
            if let Some(t) = t {
                a.spawn(move || {
                    let (bpm, beat) = t.tempo();
                    Found::Tempo(bpm, beat)
                });
            }
        }
    });
}

fn transients(a: &mut AudikusUi, ui: &mut Ui, _: bool) {
    let k = &mut a.setup.knobs;
    group(ui, "Transients", |ui| {
        slide(ui, "Amount", "Puts the attacks back on top", &mut k.trans, 0.0..=200.0, 5.0, " %");
        ui.add_enabled_ui(k.trans > 0.0, |ui| {
            row(ui, "Attacks from", "", |ui| pick(ui, "trans_from", &mut k.trans_from, TransFrom::ALL, |v| v.label().into(), 400.0));
            slide(ui, "Length", "", &mut k.trans_ms, 5.0..=200.0, 1.0, " ms");
            slide(ui, "Sensitivity", "Higher: softer attacks too", &mut k.trans_sens, 0.25..=4.0, 0.05, "×");
        });
    });
}

fn output(a: &mut AudikusUi, ui: &mut Ui, _: bool) {
    let k = &mut a.setup.knobs;
    group(ui, "Saving", |ui| {
        row(ui, "WAV", "", |ui| pick(ui, "bits", &mut k.bits, &BITS, |v| if v == 32 { "32-bit float".into() } else { format!("{v}-bit") }, 400.0));
        ui.checkbox(&mut k.stems, "Layers too").hint("Save WAV also writes the tones, the noise and the attacks as files of their own");
        let mut v = k.midi_poly as f64;
        slide(ui, "MIDI voices", "To MIDI: how many of the loudest partials become notes at each moment", &mut v, 1.0..=16.0, 1.0, "");
        k.midi_poly = v as u32;
        ui.checkbox(&mut a.mute, "Mute the original").hint("Place in song: mute what the result was made of, and take its picture along");
    });
}

fn zones(d: &mut DawState, ui: &mut Ui) {
    group(ui, "Extra waveforms by pitch", |ui| {
        ui.label(dim("Partials in a zone play its waveform, a bass clip below 200 Hz for example. All others play the main one."));
        let (mut gone, mut sound) = (None, None);
        for i in 0..d.audikus.zones.len() {
            ui.horizontal_wrapped(|ui| {
                let z = &mut d.audikus.zones[i];
                let id = z.id;
                egui::ComboBox::from_id_salt(("audikus_zone", id)).selected_text(z.wave.name()).truncate().show_ui(ui, |ui| {
                    for s in Shape::ALL {
                        if ui.selectable_label(z.wave.tag() == Wave::Shape(s).tag(), s.label()).clicked() {
                            z.wave = Wave::Shape(s);
                        }
                    }
                });
                pick(ui, &format!("zone_mode{id}"), &mut z.mode, &[Mode::Cycle, Mode::Loop, Mode::Oneshot], |m| m.label().into(), 170.0);
                ui.add(egui::DragValue::new(&mut z.lo).range(1.0..=24000.0).speed(2.0).suffix(" Hz"));
                ui.label("to");
                ui.add(egui::DragValue::new(&mut z.hi).range(1.0..=24000.0).speed(2.0).suffix(" Hz"));
                if let Some(FromSong::Sound(n, raw)) = song_menu(d, ui, false) {
                    sound = Some((id, n, raw));
                }
                if ui.button("File…").clicked() {
                    ask(&mut d.audikus, Ask::Zone(id), "Waveform of the zone");
                }
                if ui.button("Remove").clicked() {
                    gone = Some(i);
                }
            });
        }
        if let Some((id, n, raw)) = sound {
            d.audikus.set_sound(Some(id), n, raw);
        }
        let a = &mut d.audikus;
        if let Some(i) = gone {
            a.zones.remove(i);
        }
        if ui.button("Add zone").clicked() {
            let lo = a.zones.last().map_or(20.0, |z| z.hi);
            let id = a.next();
            a.zones.push(ZoneUi { id, wave: Wave::Shape(Shape::Saw), mode: Mode::Cycle, lo, hi: if lo > 20.0 { (lo * 4.0).min(24000.0) } else { 200.0 } });
        }
    });
}

/// What it is doing, and what to do with the result.
fn footer(d: &mut DawState, ui: &mut Ui) {
    player(&mut d.audikus, ui);
    ui.add_space(2.0);
    ui.horizontal_wrapped(|ui| {
        actions(d, ui);
        ui.separator();
        status(&mut d.audikus, ui);
    });
}

fn status(a: &mut AudikusUi, ui: &mut Ui) {
    ui.horizontal(|ui| {
        if let Some(j) = &a.job {
            ui.add(egui::ProgressBar::new(j.fraction()).desired_width(160.0).desired_height(8.0));
            if ui.small_button("Stop").clicked() {
                // (dropping it stops it; the next change starts a new one)
                a.job = None;
                a.say(Ok("Stopped".into()));
            }
            return;
        }
        let line = |ui: &mut Ui, t: String, c: Color32| drop(ui.add(egui::Label::new(RichText::new(t).color(c)).truncate()));
        if let Some((good, m)) = &a.msg {
            line(ui, m.clone(), if *good { pal::text() } else { pal::warn() });
        } else if let Some(r) = &a.res {
            let mut s = r.close.map_or("Notes: there is no recording to compare with".to_string(), |m| {
                let k = &a.setup.knobs;
                let snr = if k.lock && !k.snap && k.amode == Follow::Partials { format!(" · waveform {:.1} dB", m.snr) } else { String::new() };
                format!("Match {:.1} %{snr}", m.spectral)
            });
            s += &format!(" · about {:.0} voices", r.voices);
            if r.clipped {
                s += " · clipped: turn on Normalize output";
            }
            line(ui, s, pal::text_dim());
        } else if a.busy > 0 {
            line(ui, "Reading…".into(), pal::text_dim());
        }
    });
}

fn actions(d: &mut DawState, ui: &mut Ui) {
    let a = &mut d.audikus;
    let stopped = a.job.is_none() && a.source.is_some() && a.msg.as_ref().is_some_and(|m| m.0 && m.1 == "Stopped");
    let fresh = a.fresh().cloned();
    ui.horizontal(|ui| {
        let part = fresh.as_ref().is_some_and(|r| r.range != (0, r.target.len()));
        let place = egui::Button::new(RichText::new(if part { "Place this part in the song" } else { "Place in song" }).strong().color(pal::primary_text())).fill(pal::primary()).min_size(vec2(0.0, 26.0));
        let place = ui.add_enabled(fresh.is_some(), place).hint("On a new track under the original, at the same place. Undo takes it back").clicked();
        let save = ui.add_enabled(fresh.is_some(), egui::Button::new("Save WAV…")).clicked();
        let midi = ui.add_enabled(fresh.is_some(), egui::Button::new("To MIDI")).hint("The loudest partials as notes on a new track").clicked();
        if stopped && ui.button("Render").clicked() {
            d.audikus.asked.clear();
            d.audikus.msg = None;
        }
        let (Some(r), Some((src, _))) = (fresh, d.audikus.source.clone()) else { return };
        if place {
            let a = &d.audikus;
            let (wave, level, mute) = (a.wave.name(), a.level, a.mute);
            let (_, say) = d.place_audikus(&src, &r, &wave, level, mute);
            d.audikus.play = false;
            d.audikus.say(Ok(say));
        }
        if save {
            ask(&mut d.audikus, Ask::Save, "Save the result");
        }
        if midi {
            let a = &d.audikus;
            let band = a.band.zip(a.band_on).map(|((lo, hi), solo)| Band { lo, hi, solo });
            let voices = a.setup.knobs.midi_poly as usize;
            let n = d.audikus_notes(&src, &r, voices, band);
            d.audikus.say(n.map(|(_, n)| format!("{n} notes on a new track")).ok_or_else(|| "No notes found".into()));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daw::project::{AudioClip, Clip, ClipData, TrackKind};
    use egui::{Event, PointerButton, Pos2, RawInput};

    struct Page {
        ctx: egui::Context,
        d: DawState,
        t: f64,
        size: egui::Vec2,
    }

    impl Page {
        /// A song with a second of a tone in it, open in Audikus.
        fn new(size: egui::Vec2) -> Self {
            let mut d = DawState::new();
            d.project.tracks.clear();
            let t = d.add_track(TrackKind::Audio);
            let x = (0..44100).map(|i| (i as f32 * 0.0627).sin() * 0.3).collect();
            let id = d.project.new_id();
            let data = AudioClip { buf: Arc::new(AudioBuf::from_channels(vec![x], 44100)), offset: 0, gain: 1.0, path: None, video: None, moves: Default::default(), shift: Default::default(), video_at: Default::default(), fade_in: Default::default(), fade_out: Default::default() };
            d.project.track_mut(t).unwrap().clips.push(Clip { id, name: "Tone".into(), start: 0.0, len: 2.0, data: ClipData::Audio(data), ..Default::default() });
            // (not the user's own presets)
            d.audikus.open = true;
            take_clip(&mut d, id);
            let mut p = Self { ctx: egui::Context::default(), d, t: 0.0, size };
            p.settle();
            p
        }
        fn frame(&mut self, events: Vec<Event>) -> Vec<(String, Rect)> {
            self.t += 0.02;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, self.size)), time: Some(self.t), events, ..Default::default() };
            let d = &mut self.d;
            let out = self.ctx.run_ui(input, |ui| {
                poll(d, ui.ctx(), ui.input(|i| i.time));
                body(d, ui);
            });
            out.shapes.iter().filter_map(|s| if let egui::Shape::Text(x) = &s.shape { Some((x.galley.text().to_string(), x.visual_bounding_rect())) } else { None }).collect()
        }
        /// Until everything asked for is rendered.
        fn settle(&mut self) {
            for _ in 0..3000 {
                self.frame(vec![]);
                let a = &self.d.audikus;
                if a.busy == 0 && a.job.is_none() && a.source.is_some() && a.want.0 == a.asked {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("never done");
        }
        fn find(&mut self, label: &str) -> Pos2 {
            let l = self.frame(vec![]);
            l.iter().find(|x| x.0 == label).unwrap_or_else(|| panic!("no '{label}' in {:?}", l.iter().map(|x| &x.0).collect::<Vec<_>>())).1.center()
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
        fn click(&mut self, label: &str) {
            let p = self.find(label);
            self.drag(p, p);
        }
    }

    /// Picking a waveform and a preset renders by itself; the result goes into the song.
    #[test]
    fn from_a_clip_into_the_song() {
        let mut p = Page::new(vec2(1500.0, 1000.0));
        assert!(p.d.audikus.fresh().is_some(), "the target renders by itself");
        let first = p.d.audikus.asked.clone();
        p.click("Saw");
        p.settle();
        assert!(p.d.audikus.asked != first && p.d.audikus.fresh().is_some());
        p.click("Melody only");
        assert_eq!(p.d.audikus.setup.knobs.amode, Follow::Melody);
        p.click("Phase lock");
        assert!(p.d.audikus.setup.knobs.lock);
        p.settle();
        p.click("Place in song");
        assert_eq!(p.d.project.tracks.len(), 2);
        assert!(p.d.project.tracks[0].clips[0].muted && p.d.project.tracks[1].name == "Tone – Saw");
        p.click("To MIDI");
        assert_eq!(p.d.project.tracks[2].clips[0].played_notes().len(), 1, "one tone, one note");
        p.d.undo();
        p.d.undo();
        assert_eq!(p.d.project.tracks.len(), 1);
    }

    /// Parts of the target, bands on the display, the player's switches.
    #[test]
    fn regions_bands_and_ab() {
        let mut p = Page::new(vec2(1500.0, 1000.0));
        // the waveform is above its note
        let note = p.find("Drag over it to use only a part");
        let y = note.y - 50.0;
        p.drag(Pos2::new(100.0, y), Pos2::new(200.0, y));
        let (a, b) = p.d.audikus.region.unwrap();
        assert!(b > a + 5000, "{a} {b}");
        p.settle();
        assert_eq!(p.d.audikus.fresh().unwrap().range, (a, b));
        p.find("Place this part in the song");
        p.click("Clear selection");
        assert!(p.d.audikus.region.is_none());
        p.settle();
        // the tone is at 440 Hz: the display is over the player
        let play = p.find("Play");
        p.drag(Pos2::new(300.0, play.y - 250.0), Pos2::new(300.0, play.y - 60.0));
        assert!(p.d.audikus.band.is_some_and(|b| b.1 > b.0 * 1.5) && p.d.audikus.band_on.is_none(), "{:?}", p.d.audikus.band);
        p.click("Mute");
        p.settle();
        assert_eq!(p.d.audikus.band_on, Some(false));
        p.click("Clear");
        assert!(p.d.audikus.band.is_none() && p.d.audikus.band_on.is_none());
        p.click("A · Original");
        assert_eq!(p.d.audikus.gains(), [1.0, 0.0]);
        p.click("B · Result");
        let l = p.d.audikus.res.as_ref().unwrap().level;
        assert_eq!(p.d.audikus.gains(), [0.0, l]);
    }

    /// Every way to use a waveform draws, at any size; zones; a sound without a pitch says so.
    #[test]
    fn everything_draws() {
        for size in [vec2(380.0, 260.0), vec2(700.0, 500.0), vec2(1180.0, 740.0), vec2(1900.0, 1000.0)] {
            let mut p = Page::new(size);
            let l = p.frame(vec![]);
            assert!(l.iter().any(|x| x.0 == "Place in song" && x.1.bottom() < size.y && x.1.right() < size.x), "{size:?}: always in reach");
            let clip = sounds(&p.d.project).remove(0);
            for mode in Mode::ALL {
                p.d.audikus.setup.mode = *mode;
                p.d.audikus.set_sound(None, clip.0.clone(), Raw::Audio(clip.1.clone(), clip.2, clip.3));
                for v in View::ALL {
                    p.d.audikus.view = *v;
                    p.settle();
                }
                assert!(p.d.audikus.msg.is_none(), "{:?}", p.d.audikus.msg);
            }
            p.d.audikus.set_wave(Wave::Morph);
            p.settle();
            assert_eq!(p.d.audikus.setup.mode, Mode::Scan);
        }
        // maximised, nothing used all the time is out of view
        let mut p = Page::new(vec2(1900.0, 1000.0));
        for l in ["Target", "Waveform to build with", "Presets", "Analysis", "Resynthesis", "Rhythm", "Transients", "Saving", "Add zone"] {
            assert!(p.find(l).y < 1000.0, "{l}");
        }
        p.click("Add zone");
        assert_eq!(p.d.audikus.zones.len(), 1);
        p.settle();
        p.d.audikus.setup.mode = Mode::Cycle;
        p.d.audikus.set_sound(None, "Silence".into(), Raw::Audio(Arc::new(AudioBuf::from_channels(vec![vec![0.0; 9000]], 44100)), 0, 9000));
        p.settle();
        assert!(p.d.audikus.msg.as_ref().is_some_and(|m| !m.0) && p.d.audikus.busy == 0, "{:?}", p.d.audikus.msg);
    }

    /// Settings files: there and back, the web page's, and nonsense.
    #[test]
    fn settings_come_back() {
        let mut a = AudikusUi::default();
        a.set_wave(Wave::Morph);
        (a.quick, a.mix, a.view, a.follow, a.setup.knobs.noise) = (true, 0.5, View::Diff, false, 40.0);
        a.zones.push(ZoneUi { id: 1, wave: Wave::Shape(Shape::Sine), mode: Mode::Loop, lo: 20.0, hi: 90.0 });
        let v = a.to_value();
        let mut b = AudikusUi::default();
        b.apply(&v).unwrap();
        assert_eq!(b.to_value(), v);
        // the page has no followSong, and writes a format that isn't one of ours
        let page = json!({ "app": "Audikus", "version": 3, "knobs": { "fmt": "mp3", "partials": 78 }, "mode": "cycle", "root": "", "cycleFrom": "loudest", "pos": 0, "view": "split", "match": false, "carrier": "saw", "zones": [{ "wave": null }, { "wave": "pulse", "mode": "cycle", "lo": -5, "hi": "x" }] });
        b.apply(&page).unwrap();
        assert!(b.follow && !b.level && b.view == View::Split && b.wave.tag().as_deref() == Some("saw") && b.setup.knobs.partials == 78.0);
        assert_eq!((b.zones.len(), b.zones[0].lo, b.zones[0].hi), (1, 1.0, 200.0));
        assert!(b.apply(&json!({ "app": "Else" })).is_err() && b.apply(&Value::Null).is_err());
        b.apply(&json!({ "app": "Audikus", "carrier": "morph", "mode": "cycle", "mix": 1e300, "zones": 5 })).unwrap();
        assert_eq!((b.setup.mode, b.mix), (Mode::Scan, 1.0));
    }
}
