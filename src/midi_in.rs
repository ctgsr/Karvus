//! Hardware MIDI input (midir: the ALSA sequencer on Linux, WinMM on Windows).
//!
//! Every enabled port feeds one `Router`: messages are parsed, the sustain pedal is applied
//! (so it works for every instrument, the sampler too), and the result goes straight from
//! midir's thread to the engine's live queue for the target tracks (no UI frame in between)
//! and to the UI over a channel (recording, MIDI learn, sampler key renders).

use crate::daw::engine::Shared;
use crate::plugins::MidiEvent;
use crate::settings::MidiSettings;
use parking_lot::Mutex;
use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The messages Karvus uses (channels kept for controllers; notes are omni).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MidiMsg {
    NoteOn { key: u8, vel: u8 },
    NoteOff { key: u8 },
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
        0x90 if d(2)? > 0 => MidiMsg::NoteOn { key: d(1)?, vel: d(2)? },
        0x90 | 0x80 => {
            d(2)?;
            MidiMsg::NoteOff { key: d(1)? }
        }
        0xB0 => MidiMsg::Cc { ch, cc: d(1)?, value: d(2)? },
        0xE0 => MidiMsg::Bend { ch, value: d(1)? as u16 | (d(2)? as u16) << 7 },
        0xD0 => MidiMsg::Pressure { ch, value: d(1)? },
        _ => return None,
    })
}

impl MidiMsg {
    pub fn to_event(self) -> MidiEvent {
        let ev = |status: u8, d1: u8, d2: u8| MidiEvent { offset: 0, status, d1, d2, tuning: 0 };
        match self {
            MidiMsg::NoteOn { key, vel } => MidiEvent::note_on(0, key, vel),
            MidiMsg::NoteOff { key } => MidiEvent::note_off(0, key),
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
    held: Vec<u8>,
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
                if let Some(i) = self.held.iter().position(|k| *k == key) {
                    self.held.remove(i);
                    out.push(MidiMsg::NoteOff { key });
                }
                out.push(m);
            }
            MidiMsg::NoteOff { key } if self.down => {
                if !self.held.contains(&key) {
                    self.held.push(key);
                }
            }
            _ => out.push(m),
        }
    }
    pub fn release_all(&mut self, out: &mut Vec<MidiMsg>) {
        out.extend(self.held.drain(..).map(|key| MidiMsg::NoteOff { key }));
    }
}

/// Shared by every port's callback.
pub struct Router {
    shared: Arc<Shared>,
    sustain: Mutex<Sustain>,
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
        let Some(m) = parse(bytes) else { return };
        let now = Instant::now();
        if let Some(p) = port {
            self.activity.lock().insert(p.to_string(), now);
        }
        let learned = match m {
            MidiMsg::Cc { ch, cc, .. } => self.learned.lock().contains(&(ch, cc)),
            MidiMsg::Bend { ch, .. } => self.learned.lock().contains(&(ch, BEND_CC)),
            _ => false,
        };
        let mut out = Vec::with_capacity(2);
        if learned {
            out.push(m);
        } else {
            self.sustain.lock().feed(m, &mut out);
        }
        let targets = if learned { Vec::new() } else { self.shared.midi_targets.lock().clone() };
        let sub = self.shared.midi_sub.load(Ordering::Relaxed);
        for o in out {
            for &t in &targets {
                if let (MidiMsg::NoteOn { key, .. }, true) = (o, sub > 0) {
                    self.shared.send_live(t, MidiEvent::sub(0, key, sub));
                }
                self.shared.send_live(t, o.to_event());
            }
            let _ = self.tx.lock().send((now, o));
        }
        if let Some(w) = &*self.waker.lock() {
            w();
        }
    }

    /// A port went away (or the targets change): release everything that sounds.
    fn release(&self) {
        let mut out = Vec::new();
        self.sustain.lock().release_all(&mut out);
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
        let router = Arc::new(Router { shared, sustain: Mutex::default(), learned: Arc::default(), tx: Mutex::new(tx), activity: Mutex::default(), waker: Mutex::new(None) });
        Self { router, rx, conns: Vec::new(), lister, connector, settings: MidiSettings::default(), failed: HashSet::new(), last_refresh: Instant::now() }
    }

    /// Use these settings: connect the chosen ports, close the others.
    pub fn apply(&mut self, s: &MidiSettings) {
        self.settings = s.clone();
        self.failed.clear();
        self.refresh();
    }

    /// Match the open ports to the ports there are now and the settings.
    pub fn refresh(&mut self) {
        self.last_refresh = Instant::now();
        let now = (self.lister)();
        self.failed.retain(|p| now.contains(p));
        let s = &self.settings;
        let wanted: Vec<String> = now.into_iter().filter(|p| s.all || s.inputs.contains(p)).collect();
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

    /// Release held notes (the targets are about to change).
    pub fn release(&self) {
        self.router.release();
    }
}

/// The MIDI input ports there are.
pub fn ports() -> Vec<String> {
    let Ok(m) = midir::MidiInput::new("Karvus") else { return Vec::new() };
    m.ports().iter().filter_map(|p| m.port_name(p).ok()).collect()
}

fn connect(name: &str, router: Arc<Router>) -> Option<Box<dyn Any + Send>> {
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
        assert_eq!(parse(&[0x90, 60, 100]), Some(MidiMsg::NoteOn { key: 60, vel: 100 }));
        assert_eq!(parse(&[0x93, 60, 0]), Some(MidiMsg::NoteOff { key: 60 }), "velocity 0 is a note off");
        assert_eq!(parse(&[0x80, 61, 40]), Some(MidiMsg::NoteOff { key: 61 }));
        assert_eq!(parse(&[0xB2, 21, 64]), Some(MidiMsg::Cc { ch: 2, cc: 21, value: 64 }));
        assert_eq!(parse(&[0xE0, 0, 64]), Some(MidiMsg::Bend { ch: 0, value: 8192 }));
        assert_eq!(parse(&[0xD1, 90]), Some(MidiMsg::Pressure { ch: 1, value: 90 }));
        assert_eq!(parse(&[0xF8]), None);
        assert_eq!(parse(&[0x90, 60]), None);
    }

    fn offs(out: &[MidiMsg]) -> Vec<u8> {
        out.iter().filter_map(|m| if let MidiMsg::NoteOff { key } = m { Some(*key) } else { None }).collect()
    }

    #[test]
    fn sustain_holds_notes() {
        let mut s = Sustain::default();
        let mut out = Vec::new();
        let cc = |v| MidiMsg::Cc { ch: 0, cc: 64, value: v };
        s.feed(MidiMsg::NoteOn { key: 60, vel: 100 }, &mut out);
        s.feed(cc(127), &mut out);
        assert!(out.iter().all(|m| !matches!(m, MidiMsg::Cc { .. })), "the pedal itself isn't passed on");
        s.feed(MidiMsg::NoteOff { key: 60 }, &mut out);
        s.feed(MidiMsg::NoteOn { key: 62, vel: 100 }, &mut out);
        s.feed(MidiMsg::NoteOff { key: 62 }, &mut out);
        assert!(offs(&out).is_empty(), "held by the pedal");
        out.clear();
        s.feed(cc(0), &mut out);
        let mut o = offs(&out);
        o.sort();
        assert_eq!(o, vec![60, 62]);
        // pressed again while held: one note off, at the release after the pedal
        out.clear();
        s.feed(MidiMsg::NoteOn { key: 60, vel: 90 }, &mut out);
        s.feed(cc(127), &mut out);
        s.feed(MidiMsg::NoteOff { key: 60 }, &mut out);
        s.feed(MidiMsg::NoteOn { key: 60, vel: 90 }, &mut out);
        assert_eq!(offs(&out), vec![60], "a retrigger ends the held note first");
        out.clear();
        s.feed(MidiMsg::NoteOff { key: 60 }, &mut out);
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
        m.apply(&crate::settings::MidiSettings { all: true, inputs: vec![] });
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
        m.apply(&crate::settings::MidiSettings { all: false, inputs: vec!["New".into()] });
        assert_eq!(m.connected(), vec!["New".to_string()]);
    }
}
