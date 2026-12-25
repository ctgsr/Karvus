//! Hardware MIDI input (midir: the ALSA sequencer on Linux, WinMM on Windows).
//!
//! Every enabled port feeds one `Router`: messages are parsed, the sustain pedal is applied
//! (so it works for every instrument, the sampler too), and the result goes straight from
//! midir's thread to the engine's live queue for the target tracks (no UI frame in between)
//! and to the UI over a channel (recording, MIDI learn, sampler key renders).

use crate::daw::engine::Shared;
use crate::plugins::{Expr, MidiEvent};
use crate::settings::MidiSettings;
use parking_lot::Mutex;
use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// What a `MidiMsg::Note` changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum What {
    /// Semitones from the note's key.
    Pitch,
    Expr(Expr),
}

/// The messages Karvus uses (channels matter to controllers and with MPE; else notes are omni).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum MidiMsg {
    NoteOn { ch: u8, key: u8, vel: u8 },
    NoteOff { ch: u8, key: u8, vel: u8 },
    /// Pitch or expression of one note that sounds.
    Note { ch: u8, key: u8, what: What, value: f32 },
    Cc { ch: u8, cc: u8, value: u8 },
    /// 0..16383, 8192 = centre.
    Bend { ch: u8, value: u16 },
    Pressure { ch: u8, value: u8 },
}

/// The controller number MIDI learn uses for pitch bend.
pub const BEND_CC: u8 = 255;

pub fn parse(b: &[u8]) -> Option<MidiMsg> {
    let st = *b.first()?;
    let ch = st & 0x0F;
    let d = |i: usize| b.get(i).map(|x| x & 0x7F);
    Some(match st & 0xF0 {
        0x90 if d(2)? > 0 => MidiMsg::NoteOn { ch, key: d(1)?, vel: d(2)? },
        0x90 | 0x80 => {
            let vel = if st & 0xF0 == 0x80 { d(2)? } else { 64 };
            MidiMsg::NoteOff { ch, key: d(1)?, vel }
        }
        0xB0 => MidiMsg::Cc { ch, cc: d(1)?, value: d(2)? },
        0xE0 => MidiMsg::Bend { ch, value: d(1)? as u16 | (d(2)? as u16) << 7 },
        0xA0 => MidiMsg::Note { ch, key: d(1)?, what: What::Expr(Expr::Pressure), value: d(2)? as f32 / 127.0 },
        0xD0 => MidiMsg::Pressure { ch, value: d(1)? },
        _ => return None,
    })
}

impl MidiMsg {
    pub fn to_event(self) -> MidiEvent {
        let ev = |status: u8, d1: u8, d2: u8| MidiEvent { offset: 0, status, d1, d2, tuning: 0 };
        match self {
            MidiMsg::NoteOn { key, vel, .. } => MidiEvent::note_on(0, key, vel),
            MidiMsg::NoteOff { key, vel, .. } => MidiEvent { d2: vel, ..MidiEvent::note_off(0, key) },
            MidiMsg::Note { key, what: What::Pitch, value, .. } => MidiEvent::tuning(0, key, value as f64),
            MidiMsg::Note { key, what: What::Expr(e), value, .. } => MidiEvent::expr(0, key, e, value as f64),
            MidiMsg::Cc { ch, cc, value } => ev(0xB0 | ch, cc, value),
            MidiMsg::Bend { ch, value } => ev(0xE0 | ch, (value & 0x7F) as u8, (value >> 7) as u8),
            MidiMsg::Pressure { ch, value } => ev(0xD0 | ch, value, 0),
        }
    }
}

/// The sustain pedal (CC 64): note offs while it's down wait for it to come up.
#[derive(Default)]
pub struct Sustain {
    down: bool,
    /// Keys released while the pedal was down (still sounding).
    held: Vec<(u8, u8)>,
}

impl Sustain {
    pub fn feed(&mut self, m: MidiMsg, out: &mut Vec<MidiMsg>) {
        match m {
            MidiMsg::Cc { cc: 64, value, .. } => {
                self.down = value >= 64;
                if !self.down {
                    self.release_all(out);
                }
            }
            MidiMsg::NoteOn { key, .. } => {
                // pressed again while held: end the held note first
                if let Some(i) = self.held.iter().position(|k| k.1 == key) {
                    let (ch, key) = self.held.remove(i);
                    out.push(MidiMsg::NoteOff { ch, key, vel: 64 });
                }
                out.push(m);
            }
            MidiMsg::NoteOff { ch, key, .. } if self.down => {
                if !self.held.contains(&(ch, key)) {
                    self.held.push((ch, key));
                }
            }
            _ => out.push(m),
        }
    }
    pub fn release_all(&mut self, out: &mut Vec<MidiMsg>) {
        out.extend(self.held.drain(..).map(|(ch, key)| MidiMsg::NoteOff { ch, key, vel: 64 }));
    }
}

/// MPE: every note has a channel of its own, whose controllers are the note's.
#[derive(Default)]
struct Mpe {
    /// The keyboard said so (its zone message); the setting turns it on too.
    said: bool,
    chans: [MpeChan; 16],
}

#[derive(Clone, Default)]
struct MpeChan {
    keys: Vec<u8>,
    /// Registered parameter being set (its high and low number).
    rpn: (u8, u8),
    /// Bend range in semitones; 0: the setting's.
    range: f32,
    bend: f32,
    pressure: Option<f32>,
    slide: Option<f32>,
}

impl Mpe {
    /// The messages that `m` means for single notes, or itself.
    fn feed(&mut self, m: MidiMsg, on: bool, range: f32, out: &mut Vec<MidiMsg>) {
        if let MidiMsg::Cc { ch, cc, value } = m {
            let c = &mut self.chans[ch as usize & 15];
            match (cc, c.rpn) {
                (101, _) => c.rpn.0 = value,
                (100, _) => c.rpn.1 = value,
                (6, (0, 6)) if ch == 0 || ch == 15 => self.said = value > 0,
                (6, (0, 0)) => c.range = value as f32,
                _ => {}
            }
        }
        let on = on || self.said;
        let ch = match m {
            MidiMsg::NoteOn { ch, .. } | MidiMsg::NoteOff { ch, .. } | MidiMsg::Cc { ch, .. } | MidiMsg::Bend { ch, .. } | MidiMsg::Pressure { ch, .. } | MidiMsg::Note { ch, .. } => ch & 15,
        };
        let c = &mut self.chans[ch as usize];
        // (the first channel is for all notes)
        if !on || ch == 0 {
            // pressure of single keys is left out: without MPE it would only make notes softer
            if on || !matches!(m, MidiMsg::Note { .. }) {
                out.push(m);
            }
            return;
        }
        let range = if c.range > 0.0 { c.range } else { range };
        let all = |out: &mut Vec<MidiMsg>, keys: &[u8], what, value| out.extend(keys.iter().map(|&key| MidiMsg::Note { ch, key, what, value }));
        match m {
            MidiMsg::NoteOn { key, .. } => {
                c.keys.retain(|k| *k != key);
                c.keys.push(key);
                out.push(m);
                if c.bend != 0.0 {
                    all(out, &[key], What::Pitch, c.bend * range);
                }
                if let Some(v) = c.pressure {
                    all(out, &[key], What::Expr(Expr::Pressure), v);
                }
                if let Some(v) = c.slide {
                    all(out, &[key], What::Expr(Expr::Slide), v);
                }
            }
            MidiMsg::NoteOff { key, .. } => {
                c.keys.retain(|k| *k != key);
                out.push(m);
            }
            MidiMsg::Bend { value, .. } => {
                c.bend = (value as f32 - 8192.0) / 8192.0;
                all(out, &c.keys, What::Pitch, c.bend * range);
            }
            MidiMsg::Pressure { value, .. } => {
                c.pressure = Some(value as f32 / 127.0);
                all(out, &c.keys, What::Expr(Expr::Pressure), value as f32 / 127.0);
            }
            MidiMsg::Cc { cc: 74, value, .. } => {
                c.slide = Some(value as f32 / 127.0);
                all(out, &c.keys, What::Expr(Expr::Slide), value as f32 / 127.0);
            }
            MidiMsg::Cc { cc: 6 | 38 | 100 | 101, .. } => {}
            _ => out.push(m),
        }
    }
}

/// A key held.
struct Held {
    ch: u8,
    key: u8,
    /// The pitch it sounds at, the key it plays on and how far that is bent.
    pitch: f64,
    on: u8,
    by: f64,
}

/// Shared by every port's callback.
pub struct Router {
    shared: Arc<Shared>,
    sustain: Mutex<Sustain>,
    held: Mutex<Vec<Held>>,
    mpe: Mutex<Mpe>,
    /// The settings: MPE is on, and its bend range.
    want_mpe: Mutex<(bool, f32)>,
    /// Keys played since the UI last asked (it has the samplers render them).
    played: Mutex<Vec<u8>>,
    /// (channel, controller) pairs mapped by MIDI learn: they go to the UI only.
    learned: Arc<Mutex<HashSet<(u8, u8)>>>,
    tx: Mutex<Sender<(Instant, MidiMsg)>>,
    activity: Mutex<HashMap<String, Instant>>,
    /// Wakes the UI (an idle window doesn't redraw by itself).
    waker: Mutex<Option<Box<dyn Fn() + Send>>>,
}

impl Router {
    #[cfg(test)]
    pub fn handle(&self, bytes: &[u8]) {
        self.handle_from(None, bytes);
    }

    fn handle_from(&self, port: Option<&str>, bytes: &[u8]) {
        if let Some(m) = parse(bytes) {
            self.route(port, m, true);
        }
    }

    /// A message that says itself what it means for single notes (MIDI 2.0, the voice).
    pub fn feed(&self, port: Option<&str>, m: MidiMsg) {
        self.route(port, m, false);
    }

    /// `plain`: MIDI 1.0, where MPE has to be made out.
    fn route(&self, port: Option<&str>, m: MidiMsg, plain: bool) {
        let now = Instant::now();
        if let Some(p) = port {
            self.activity.lock().insert(p.to_string(), now);
        }
        let learned = match m {
            MidiMsg::Cc { ch, cc, .. } => self.learned.lock().contains(&(ch, cc)),
            MidiMsg::Bend { ch, .. } => self.learned.lock().contains(&(ch, BEND_CC)),
            _ => false,
        };
        let mut out = Vec::with_capacity(4);
        if learned || !plain {
            out.push(m);
        } else {
            let (on, range) = *self.want_mpe.lock();
            self.mpe.lock().feed(m, on, range, &mut out);
        }
        if !learned {
            let mut s = self.sustain.lock();
            for m in std::mem::take(&mut out) {
                s.feed(m, &mut out);
            }
        }
        let targets = if learned { Vec::new() } else { self.shared.midi_targets.lock().clone() };
        let sub = self.shared.midi_sub.load(Ordering::Relaxed);
        for o in out {
            if let Some((e, by)) = self.tuned(o) {
                for &t in &targets {
                    if let (true, true) = (e.is_note_on(), sub > 0) {
                        self.shared.send_live(t, MidiEvent::sub(0, e.d1, sub));
                    }
                    self.shared.send_live(t, e);
                    if by != 0.0 {
                        self.shared.send_live(t, MidiEvent::tuning(0, e.d1, by));
                    }
                }
            }
            let _ = self.tx.lock().send((now, o));
        }
        if let Some(w) = &*self.waker.lock() {
            w();
        }
    }

    /// The message as the song's tuning plays it: on which key, bent by how many semitones.
    /// None: it is for a note that doesn't sound.
    fn tuned(&self, m: MidiMsg) -> Option<(MidiEvent, f64)> {
        use crate::daw::tuning::{free_key, live_pitch};
        let mut held = self.held.lock();
        Some(match m {
            MidiMsg::NoteOn { ch, key, vel } => {
                held.retain(|h| (h.ch, h.key) != (ch, key));
                let tuning = self.shared.midi_tuning.lock();
                let (t, written) = (&tuning.0, live_pitch(key, &tuning.0));
                // (over what else is held, in just intonation)
                let pitch = t.retune.live(written, held.iter().map(|h| live_pitch(h.key, t)), &t.scale);
                let (on, by) = free_key(pitch, |k| held.iter().find(|h| h.on == k).map(|h| h.pitch), &tuning.1);
                held.push(Held { ch, key, pitch, on, by });
                let mut played = self.played.lock();
                if played.len() < 128 {
                    played.push(on);
                }
                (MidiEvent::note_on(0, on, vel), by)
            }
            MidiMsg::NoteOff { ch, key, vel } => {
                // (keyboards may let go on another channel)
                let i = held.iter().position(|h| (h.ch, h.key) == (ch, key)).or_else(|| held.iter().position(|h| h.key == key));
                let on = i.map_or(key, |i| held.remove(i).on);
                (MidiEvent { d2: vel, ..MidiEvent::note_off(0, on) }, 0.0)
            }
            MidiMsg::Note { ch, key, what, value } => {
                let h = held.iter().find(|h| (h.ch, h.key) == (ch, key))?;
                match what {
                    What::Pitch => (MidiEvent::tuning(0, h.on, h.by + value as f64), 0.0),
                    What::Expr(e) => (MidiEvent::expr(0, h.on, e, value as f64), 0.0),
                }
            }
            _ => (m.to_event(), 0.0),
        })
    }

    /// A port went away (or the targets change): release everything that sounds.
    fn release(&self) {
        let mut out = Vec::new();
        self.sustain.lock().release_all(&mut out);
        self.held.lock().clear();
        self.mpe.lock().chans.iter_mut().for_each(|c| c.keys.clear());
        for &t in self.shared.midi_targets.lock().iter() {
            self.shared.send_live(t, MidiEvent::all_notes_off(0));
        }
        let now = Instant::now();
        for o in out {
            let _ = self.tx.lock().send((now, o));
        }
    }
}

/// Lists the input ports by name.
pub type Lister = Box<dyn Fn() -> Vec<String> + Send>;
/// Opens a port and feeds it to the router; the returned value keeps it open (drop closes).
pub type Connector = Box<dyn Fn(&str, Arc<Router>) -> Option<Box<dyn Any + Send>> + Send>;

pub struct MidiIn {
    pub router: Arc<Router>,
    rx: Receiver<(Instant, MidiMsg)>,
    conns: Vec<(String, Box<dyn Any + Send>)>,
    lister: Lister,
    connector: Connector,
    settings: MidiSettings,
    /// Ports that failed to open (not retried until they come back).
    failed: HashSet<String>,
    last_refresh: Instant,
}

impl MidiIn {
    pub fn new(shared: Arc<Shared>) -> Self {
        Self::with(shared, Box::new(ports), Box::new(connect))
    }

    pub fn with(shared: Arc<Shared>, lister: Lister, connector: Connector) -> Self {
        let (tx, rx) = channel();
        let router = Arc::new(Router { shared, sustain: Mutex::default(), held: Mutex::default(), mpe: Mutex::default(), want_mpe: Mutex::new((false, 48.0)), played: Mutex::default(), learned: Arc::default(), tx: Mutex::new(tx), activity: Mutex::default(), waker: Mutex::new(None) });
        Self { router, rx, conns: Vec::new(), lister, connector, settings: MidiSettings::default(), failed: HashSet::new(), last_refresh: Instant::now() }
    }

    /// Use these settings: connect the chosen ports, close the others.
    pub fn apply(&mut self, s: &MidiSettings) {
        self.settings = s.clone();
        *self.router.want_mpe.lock() = (s.mpe, s.mpe_range.clamp(1.0, 96.0));
        self.failed.clear();
        self.refresh();
    }

    /// Match the open ports to the ports there are now and the settings.
    pub fn refresh(&mut self) {
        self.last_refresh = Instant::now();
        let now = (self.lister)();
        self.failed.retain(|p| now.contains(p));
        let s = &self.settings;
        let wanted: Vec<String> = now.into_iter().filter(|p| s.all && !crate::midi2::is_port(p) || s.inputs.contains(p)).collect();
        let before = self.conns.len();
        self.conns.retain(|(n, _)| wanted.contains(n));
        if self.conns.len() < before {
            self.router.release();
        }
        for p in wanted {
            if self.conns.iter().any(|(n, _)| *n == p) || self.failed.contains(&p) {
                continue;
            }
            match (self.connector)(&p, self.router.clone()) {
                Some(c) => self.conns.push((p, c)),
                None => {
                    self.failed.insert(p);
                }
            }
        }
    }

    /// `refresh` every couple of seconds (from the UI loop).
    pub fn tick(&mut self) {
        if self.last_refresh.elapsed() > Duration::from_secs(2) {
            self.refresh();
        }
    }

    pub fn connected(&self) -> Vec<String> {
        self.conns.iter().map(|(n, _)| n.clone()).collect()
    }

    /// The messages since the last call (after the sustain pedal), with their arrival time.
    pub fn poll(&self) -> Vec<(Instant, MidiMsg)> {
        self.rx.try_iter().collect()
    }

    /// The keys played since the last call.
    pub fn played(&self) -> Vec<u8> {
        std::mem::take(&mut *self.router.played.lock())
    }

    /// The controllers MIDI learn has mapped.
    pub fn learned(&self) -> &Arc<Mutex<HashSet<(u8, u8)>>> {
        &self.router.learned
    }

    /// A message came from this port in the last 150 ms.
    pub fn active(&self, port: &str) -> bool {
        self.router.activity.lock().get(port).is_some_and(|t| t.elapsed() < Duration::from_millis(150))
    }

    /// Called after each message (the app asks for a redraw).
    pub fn set_waker(&self, w: Box<dyn Fn() + Send>) {
        *self.router.waker.lock() = Some(w);
    }

    /// Plays notes that say what they mean (for the voice).
    pub fn player(&self) -> impl FnMut(MidiMsg) + Send + 'static {
        let r = self.router.clone();
        move |m| r.feed(None, m)
    }

    /// Release held notes (the targets are about to change).
    pub fn release(&self) {
        self.router.release();
    }
}

/// The MIDI input ports there are.
pub fn ports() -> Vec<String> {
    let Ok(m) = midir::MidiInput::new("Karvus") else { return Vec::new() };
    #[allow(unused_mut)]
    let mut v: Vec<String> = m.ports().iter().filter_map(|p| m.port_name(p).ok()).collect();
    #[cfg(target_os = "linux")]
    v.extend(crate::midi2::ports());
    v
}

fn connect(name: &str, router: Arc<Router>) -> Option<Box<dyn Any + Send>> {
    #[cfg(target_os = "linux")]
    if crate::midi2::is_port(name) {
        let n = name.to_string();
        return Some(Box::new(crate::midi2::open(name, move |m| router.feed(Some(&n), m))?));
    }
    let mut m = midir::MidiInput::new("Karvus").ok()?;
    m.ignore(midir::Ignore::All);
    let port = m.ports().into_iter().find(|p| m.port_name(p).ok().as_deref() == Some(name))?;
    let n = name.to_string();
    let c = m.connect(&port, "Karvus input", move |_, bytes, _| router.handle_from(Some(&n), bytes), ()).ok()?;
    Some(Box::new(c))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daw::engine::Shared;
    use crate::plugins::MidiEvent;
    use std::sync::Arc;

    #[test]
    fn parse_messages() {
        assert_eq!(parse(&[0x90, 60, 100]), Some(MidiMsg::NoteOn { ch: 0, key: 60, vel: 100 }));
        assert_eq!(parse(&[0x93, 60, 0]), Some(MidiMsg::NoteOff { ch: 3, key: 60, vel: 64 }), "velocity 0 is a note off");
        assert_eq!(parse(&[0x80, 61, 40]), Some(MidiMsg::NoteOff { ch: 0, key: 61, vel: 40 }));
        assert_eq!(parse(&[0xB2, 21, 64]), Some(MidiMsg::Cc { ch: 2, cc: 21, value: 64 }));
        assert_eq!(parse(&[0xE0, 0, 64]), Some(MidiMsg::Bend { ch: 0, value: 8192 }));
        assert_eq!(parse(&[0xD1, 90]), Some(MidiMsg::Pressure { ch: 1, value: 90 }));
        assert_eq!(parse(&[0xF8]), None);
        assert_eq!(parse(&[0x90, 60]), None);
    }

    fn offs(out: &[MidiMsg]) -> Vec<u8> {
        out.iter().filter_map(|m| if let MidiMsg::NoteOff { key, .. } = m { Some(*key) } else { None }).collect()
    }

    #[test]
    fn sustain_holds_notes() {
        let mut s = Sustain::default();
        let mut out = Vec::new();
        let cc = |v| MidiMsg::Cc { ch: 0, cc: 64, value: v };
        s.feed(MidiMsg::NoteOn { ch: 0, key: 60, vel: 100 }, &mut out);
        s.feed(cc(127), &mut out);
        assert!(out.iter().all(|m| !matches!(m, MidiMsg::Cc { .. })), "the pedal itself isn't passed on");
        s.feed(MidiMsg::NoteOff { ch: 0, key: 60, vel: 64 }, &mut out);
        s.feed(MidiMsg::NoteOn { ch: 0, key: 62, vel: 100 }, &mut out);
        s.feed(MidiMsg::NoteOff { ch: 0, key: 62, vel: 64 }, &mut out);
        assert!(offs(&out).is_empty(), "held by the pedal");
        out.clear();
        s.feed(cc(0), &mut out);
        let mut o = offs(&out);
        o.sort();
        assert_eq!(o, vec![60, 62]);
        // pressed again while held: one note off, at the release after the pedal
        out.clear();
        s.feed(MidiMsg::NoteOn { ch: 0, key: 60, vel: 90 }, &mut out);
        s.feed(cc(127), &mut out);
        s.feed(MidiMsg::NoteOff { ch: 0, key: 60, vel: 64 }, &mut out);
        s.feed(MidiMsg::NoteOn { ch: 0, key: 60, vel: 90 }, &mut out);
        assert_eq!(offs(&out), vec![60], "a retrigger ends the held note first");
        out.clear();
        s.feed(MidiMsg::NoteOff { ch: 0, key: 60, vel: 64 }, &mut out);
        s.feed(cc(0), &mut out);
        assert_eq!(offs(&out), vec![60]);
        // other CCs pass
        out.clear();
        s.feed(MidiMsg::Cc { ch: 0, cc: 1, value: 5 }, &mut out);
        assert_eq!(out, vec![MidiMsg::Cc { ch: 0, cc: 1, value: 5 }]);
    }

    fn live(sh: &Shared) -> Vec<(u64, MidiEvent)> {
        std::mem::take(&mut *sh.live.lock())
    }

    #[test]
    fn routes_to_targets() {
        let sh = Shared::offline(48000);
        let m = MidiIn::with(sh.clone(), Box::new(Vec::new), Box::new(|_, _| None));
        *sh.midi_targets.lock() = vec![3, 4];
        m.router.handle(&[0x90, 60, 100]);
        let l = live(&sh);
        assert_eq!(l.len(), 2);
        assert!(l.iter().all(|(_, e)| e.is_note_on() && e.d1 == 60 && e.d2 == 100));
        assert_eq!(m.poll().len(), 1, "the UI gets a copy");
        // a sub-sampler choice goes just before each note on
        sh.midi_sub.store(2, std::sync::atomic::Ordering::Relaxed);
        *sh.midi_targets.lock() = vec![3];
        m.router.handle(&[0x90, 61, 100]);
        let l = live(&sh);
        assert_eq!(l.len(), 2);
        assert!(!l[0].1.is_note_on() && l[1].1.is_note_on());
        // learned controllers reach only the UI
        m.learned().lock().insert((0, 21));
        m.router.handle(&[0xB0, 21, 30]);
        assert!(live(&sh).is_empty());
        assert!(m.poll().iter().any(|(_, x)| *x == MidiMsg::Cc { ch: 0, cc: 21, value: 30 }));
    }

    /// In 31 EDO with a step for each key: neighbours sound on keys of their own, bent to
    /// their pitch, and each note off finds its note.
    #[test]
    fn plays_the_songs_tuning() {
        let sh = Shared::offline(48000);
        let m = MidiIn::with(sh.clone(), Box::new(Vec::new), Box::new(|_, _| None));
        *sh.midi_targets.lock() = vec![3];
        *sh.midi_tuning.lock() = (crate::daw::tuning::LiveTuning { scale: crate::daw::project::KeyScale { edo: 31, step_keys: true, ..Default::default() }, ..Default::default() }, Vec::new());
        for k in 61..=64 {
            m.router.handle(&[0x90, k, 100]);
        }
        let l = live(&sh);
        let on: Vec<u8> = l.iter().filter(|e| e.1.is_note_on()).map(|e| e.1.d1).collect();
        for (i, k) in on.iter().enumerate() {
            let by = l.iter().find(|e| e.1.is_tuning() && e.1.d1 == *k).map_or(0.0, |e| e.1.semitones());
            assert!((*k as f64 + by - 60.0 - (i + 1) as f64 * 12.0 / 31.0).abs() < 1e-3, "{on:?}");
        }
        assert_eq!(m.played(), on);
        for k in 61..=64 {
            m.router.handle(&[0x80, k, 0]);
        }
        assert_eq!(live(&sh).iter().map(|e| e.1.d1).collect::<Vec<_>>(), on);
    }

    /// With MPE a channel's bend, pressure and slide are its note's; without, they go to all.
    #[test]
    fn mpe_is_heard_by_note() {
        let sh = Shared::offline(48000);
        let mut m = MidiIn::with(sh.clone(), Box::new(Vec::new), Box::new(|_, _| None));
        *sh.midi_targets.lock() = vec![3];
        m.router.handle(&[0xE1, 0, 96]);
        assert!(live(&sh)[0].1.status == 0xE1, "as it is, without MPE");
        m.apply(&crate::settings::MidiSettings { mpe: true, ..Default::default() });
        m.router.handle(&[0xE1, 0, 64]);
        for b in [[0x91, 60, 100], [0x92, 60, 90], [0xE1, 0, 80], [0xB2, 74, 127]] {
            m.router.handle(&b);
        }
        m.router.handle(&[0xD2, 127]);
        let l: Vec<MidiEvent> = live(&sh).into_iter().map(|e| e.1).collect();
        let on: Vec<u8> = l.iter().filter(|e| e.is_note_on()).map(|e| e.d1).collect();
        assert!(on.len() == 2 && l.iter().any(|e| e.is_tuning() && e.d1 == on[0] && (e.semitones() - 12.0).abs() < 1e-3), "{l:?}");
        let x: Vec<_> = l.iter().filter_map(|e| e.expr_info().map(|x| (e.d1, x.0, x.1))).collect();
        assert_eq!(x, [(on[1], Expr::Slide, 1.0), (on[1], Expr::Pressure, 1.0)]);
        assert!(m.poll().iter().any(|x| matches!(x.1, MidiMsg::Note { ch: 1, key: 60, what: What::Pitch, value } if value == 12.0)));
        // the keyboard's own bend range, and its word that it speaks MPE
        m.apply(&Default::default());
        for b in [[0xB0, 101, 0], [0xB0, 100, 6], [0xB0, 6, 15], [0xB1, 101, 0], [0xB1, 100, 0], [0xB1, 6, 24], [0xE1, 0, 80]] {
            m.router.handle(&b);
        }
        assert!(live(&sh).iter().any(|e| e.1.is_tuning() && (e.1.semitones() - 6.0).abs() < 1e-3));
    }

    /// Every message wakes the UI (it may be idle, not redrawing).
    #[test]
    fn messages_wake_the_ui() {
        let sh = Shared::offline(48000);
        let m = MidiIn::with(sh.clone(), Box::new(Vec::new), Box::new(|_, _| None));
        let woken = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let w = woken.clone();
        m.set_waker(Box::new(move || {
            w.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }));
        m.router.handle(&[0x90, 60, 100]);
        m.router.handle(&[0xB0, 1, 3]);
        assert_eq!(woken.load(std::sync::atomic::Ordering::Relaxed), 2);
    }

    #[test]
    fn refresh_drops_missing_ports() {
        let sh = Shared::offline(48000);
        let ports = Arc::new(parking_lot::Mutex::new(vec!["Keys".to_string(), "Pads".to_string()]));
        let p2 = ports.clone();
        let mut m = MidiIn::with(sh.clone(), Box::new(move || p2.lock().clone()), Box::new(|_, _| Some(Box::new(()))));
        m.apply(&crate::settings::MidiSettings { all: true, inputs: vec![], ..Default::default() });
        assert_eq!(m.connected(), vec!["Keys".to_string(), "Pads".to_string()]);
        *sh.midi_targets.lock() = vec![7];
        ports.lock().retain(|p| p != "Pads");
        m.refresh();
        assert_eq!(m.connected(), vec!["Keys".to_string()]);
        let l = live(&sh);
        assert!(l.iter().any(|(t, e)| *t == 7 && e.status & 0xF0 == 0xB0 && e.d1 == 123), "notes released: {l:?}");
        // a new port is picked up with "all inputs"; only the chosen ones otherwise
        ports.lock().push("New".into());
        m.refresh();
        assert_eq!(m.connected().len(), 2);
        m.apply(&crate::settings::MidiSettings { all: false, inputs: vec!["New".into()], ..Default::default() });
        assert_eq!(m.connected(), vec!["New".to_string()]);
    }
}
