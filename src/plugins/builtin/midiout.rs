//! MIDI out: an instrument without a sound of its own that sends its notes to a MIDI port, for
//! synths outside Karvus. With MPE each note has a channel, its pitch and its expression.

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{int, lin, toggle, ParamDesc};
use crate::plugins::rawmidi::RawMidi;
use crate::plugins::MidiEvent;
use parking_lot::Mutex;
use std::any::Any;
use std::sync::mpsc::{sync_channel, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

const P: &[ParamDesc] = &[
    toggle("MPE", false),
    int("Channel", 1.0, 16.0, 1.0),
    int("Bend range", 1.0, 96.0, 2.0),
    lin("Delay", 0.0, 500.0, 20.0, "ms"),
];

pub const ID: &str = "karvus.midiout";
/// Set while the port is open.
pub const METER_OPEN: usize = 0;

pub static DESC: Desc = Desc {
    id: ID,
    name: "MIDI out",
    category: "Tools",
    instrument: true,
    help: "Sends its notes to a MIDI port instead of making a sound. MPE gives each note a channel with its own bend, pressure and slide; without it all notes share the wheel, over Bend range (as set in the synth). Delay lines it up with Karvus's own sound. Record the synth on an audio track: renders don't play it.",
    params: P,
    meters: 1,
    scope: 0,
    new: || Box::new(MidiOut::default()),
};

/// A message and when it is due.
type Due = (Instant, [u8; 3], u8);
type Send3 = Box<dyn FnMut(&[u8]) + Send>;

/// An open port, shared by the devices that play it. Its thread ends with the last of them.
pub struct Port {
    name: String,
    tx: SyncSender<Due>,
}

static OPEN: Mutex<Vec<Weak<Port>>> = Mutex::new(Vec::new());

fn port(name: &str) -> Option<Arc<Port>> {
    let mut open = OPEN.lock();
    open.retain(|p| p.strong_count() > 0);
    if let Some(p) = open.iter().filter_map(|p| p.upgrade()).find(|p| p.name == name) {
        return Some(p);
    }
    let send = connect(name)?;
    let (tx, rx) = sync_channel(4096);
    std::thread::Builder::new().name("MIDI out".into()).spawn(move || run(rx, send)).ok()?;
    let p = Arc::new(Port { name: name.into(), tx });
    open.push(Arc::downgrade(&p));
    Some(p)
}

fn run(rx: Receiver<Due>, mut send: Send3) {
    let mut wait: std::collections::VecDeque<Due> = Default::default();
    loop {
        let now = Instant::now();
        while wait.front().is_some_and(|d| d.0 <= now) {
            if let Some((_, b, n)) = wait.pop_front() {
                send(&b[..n as usize]);
            }
        }
        let until = wait.front().map_or(Duration::from_secs(1), |d| d.0.saturating_duration_since(now));
        match rx.recv_timeout(until) {
            Ok(d) => {
                // (two devices may have other delays; at one moment they stay in order)
                let at = wait.partition_point(|x| x.0 <= d.0);
                wait.insert(at, d);
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    // what is still due is played: note offs too
    for (t, b, n) in wait {
        std::thread::sleep(t.saturating_duration_since(Instant::now()).min(Duration::from_secs(1)));
        send(&b[..n as usize]);
    }
    for ch in 0..16 {
        send(&[0xB0 | ch, 123, 0]);
    }
}

fn connect(name: &str) -> Option<Send3> {
    #[cfg(test)]
    if name.starts_with("test ") {
        return Some(Box::new(|b| tests::GOT.lock().push(b.to_vec())));
    }
    let m = midir::MidiOutput::new("Karvus").ok()?;
    let port = m.ports().into_iter().find(|p| m.port_name(p).ok().as_deref() == Some(name))?;
    let mut c = m.connect(&port, "Karvus output").ok()?;
    Some(Box::new(move |b| {
        let _ = c.send(b);
    }))
}

/// The MIDI outputs there are.
pub fn ports() -> Vec<String> {
    let Ok(m) = midir::MidiOutput::new("Karvus") else { return Vec::new() };
    m.ports().iter().filter_map(|p| m.port_name(p).ok()).collect()
}

/// The device's data is the name of its port.
pub fn prepare(data: &[u8]) -> Option<Box<dyn Any + Send>> {
    let name = std::str::from_utf8(data).ok()?;
    Some(Box::new(if name.is_empty() { None } else { port(name) }))
}

#[derive(Default)]
struct MidiOut {
    port: Option<Arc<Port>>,
    raw: RawMidi,
    ev: Vec<MidiEvent>,
    /// When the next block is due.
    next: Option<Instant>,
}

impl Dsp for MidiOut {
    fn reset(&mut self, _sr: f32) {
        (self.raw, self.next) = (RawMidi::default(), None);
        self.ev.reserve(1024);
    }

    fn take(&mut self, mail: &mut Option<Box<dyn Any + Send>>) {
        if let Some(p) = mail.as_mut().and_then(|m| m.downcast_mut::<Option<Arc<Port>>>()) {
            // (the old one goes back, to be closed elsewhere; the new one is told everything again)
            std::mem::swap(p, &mut self.port);
            self.raw = RawMidi::default();
        }
    }

    fn process(&mut self, cx: &Cx, _input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        let n = output[0].len();
        output.into_iter().for_each(|o| o.fill(0.0));
        cx.shared.set_meter(METER_OPEN, self.port.is_some() as u8 as f32);
        // blocks come in bursts: their notes are spread as they sound
        let now = Instant::now();
        let secs = |s: f32| Duration::from_secs_f32(s.max(0.0));
        let start = self.next.filter(|t| *t + secs(0.1) > now && *t < now + secs(0.25)).unwrap_or(now);
        self.next = Some(start + secs(n as f32 / cx.sr));
        if cx.transport.offline {
            return;
        }
        let Some(port) = &self.port else { return };
        let (mpe, ch, range) = (cx.p[0] > 0.5, cx.p[1] as u8 - 1, cx.p[2] as f64);
        self.ev.clear();
        self.ev.extend(events.iter().filter(|e| !e.is_sampler_only()));
        self.raw.convert(&mut self.ev, range, mpe);
        for e in &self.ev {
            let kind = e.status & 0xF0;
            let status = if mpe { e.status } else { kind | ch };
            let len = if matches!(kind, 0xC0 | 0xD0) { 2 } else { 3 };
            let _ = port.tx.try_send((start + secs(e.offset as f32 / cx.sr + cx.p[3] / 1000.0), [status, e.d1, e.d2], len));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub static GOT: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());

    #[test]
    fn notes_reach_the_port() {
        let mut p = super::super::create(ID, 48000.0).unwrap();
        let sh = p.builtin_shared().unwrap();
        sh.set(0, 1.0);
        sh.set(3, 0.0);
        sh.set_data(b"test synth".to_vec());
        let mut t = crate::plugins::Transport::default();
        let mut play = |p: &mut dyn crate::plugins::Plugin, offline: bool, ev: &[MidiEvent]| {
            t.offline = offline;
            p.set_transport(&t);
            let (mut l, mut r) = ([0.0; 512], [0.0; 512]);
            p.process_block([&[], &[]], [&mut l, &mut r], ev);
        };
        let notes = [MidiEvent::note_on(0, 60, 100), MidiEvent::tuning(0, 60, 0.5), MidiEvent::note_on(5, 64, 90)];
        play(&mut *p, true, &notes);
        play(&mut *p, false, &notes);
        play(&mut *p, false, &[MidiEvent::note_off(0, 60)]);
        // the port closes with the device, after what was due
        sh.set_data(Vec::new());
        play(&mut *p, false, &[]);
        sh.collect();
        let until = Instant::now() + Duration::from_secs(5);
        while GOT.lock().iter().filter(|b| b[..2] == [0xBF, 123]).count() < 2 && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
        let got = GOT.lock().clone();
        let ons: Vec<_> = got.iter().filter(|b| b[0] & 0xF0 == 0x90).collect();
        assert_eq!(ons.len(), 2, "not in a render: {got:?}");
        assert!(ons[0][0] != ons[1][0] && got.iter().any(|b| b[0] == 0xE0 | (ons[0][0] & 15)), "a channel each, with its bend");
        assert!(got.iter().any(|b| b[0] == 0x80 | (ons[0][0] & 15) && b[1] == 60), "{got:?}");
    }
}
