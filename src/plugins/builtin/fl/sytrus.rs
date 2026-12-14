// SPDX-License-Identifier: AGPL-3.0-or-later
//! Lattice: a 6-operator FM / RM / subtractive synth compatible with FL Studio's Sytrus. Ported
//! from LYNX SHARE (src/core/SytrusEngine.cpp, src/core/FlSytrus.cpp and the patch writer of
//! src/core/SytrusBank.cpp, AGPL-3.0-or-later, © the LYNX SHARE authors), a clean-room rebuild.
//!
//! The whole patch (operators with their harmonics and shapes, the FM / RM matrix, 62
//! articulators, 3 filter units, unison, portamento and the effects) is the device's data block:
//! FL's saved state, parsed and prepared on the UI thread (`sytrus_state`, `sytrus_engine`).
//! The main page's knobs are parameters that override the patch's values. Without data it plays
//! a default patch (an electric piano: two FM pairs through the chorus).
//!
//! Not ported: FL's export quality settings (it always plays the live ones), the patch text,
//! upgrades of states older than the main layouts LYNX reads, host note slides (per-key tuning
//! and pitch bend move the voices instead) and the random seed / note level hooks.

use super::sytrus_engine::{build_patch, Engine, NoteParams, Patch};
use super::sytrus_state::{default_state, parse_state};
use crate::dsp::effects::{text, toggle, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::{MidiEvent, TUNING};
use std::sync::{Arc, OnceLock};

fn signed(v: f32) -> String {
    format!("{:+}", v.round() as i32)
}
fn plain(v: f32) -> String {
    format!("{}", v.round() as i32)
}
fn pct128(v: f32) -> String {
    format!("{}%", (v / 128.0 * 100.0).round() as i32)
}

/// The main-block index each parameter overrides (the last parameter is PORTA).
const MAIN: [i32; 18] = [0, 1, 2, 190, 191, 165, 166, 167, 168, 169, 170, 171, 172, 174, 175, 176, 178, 179];

static P: [ParamDesc; 19] = [
    text("Master level", 0.0, 160.0, 100.0, pct128),
    text("Master LFO", -128.0, 128.0, 0.0, signed),
    text("Master pitch", -24.0, 24.0, 0.0, |v| format!("{:+} st", v.round() as i32)),
    text("Mod X", 0.0, 512.0, 256.0, plain),
    text("Mod Y", 0.0, 512.0, 256.0, plain),
    text("Vol attack", 0.0, 256.0, 128.0, pct128),
    text("Vol decay", 0.0, 256.0, 128.0, pct128),
    text("Vol sustain", -128.0, 128.0, 0.0, signed),
    text("Vol release", 0.0, 256.0, 128.0, pct128),
    text("Flt attack", 0.0, 256.0, 128.0, pct128),
    text("Flt decay", 0.0, 256.0, 128.0, pct128),
    text("Flt sustain", -128.0, 128.0, 0.0, signed),
    text("Flt release", 0.0, 256.0, 128.0, pct128),
    text("Uni pan", 0.0, 128.0, 64.0, pct128),
    text("Uni volume", 16.0, 128.0, 128.0, pct128),
    text("Uni pitch", 0.0, 256.0, 24.0, plain),
    text("Uni phase", 0.0, 128.0, 64.0, pct128),
    text("Uni env var", 0.0, 192.0, 0.0, plain),
    toggle("Porta", false),
];

pub static LATTICE: Desc = Desc {
    id: "karvus.lattice",
    name: "Lattice",
    category: "Synth",
    instrument: true,
    help: "Six operators (drawn harmonics, shapes, noise, plucked strings) that frequency- and ring-modulate each other through a matrix, three filters, envelopes and LFOs on everything, unison, portamento, chorus, delays, reverb and EQ. Plays the matching instrument of imported .flp projects with their whole patch; the knobs are the patch's main page. Tuned like FL: C5 sounds at 523 Hz.",
    params: &P,
    meters: 0,
    scope: 0,
    new: || Box::new(Lattice::new()),
};

/// The default patch, prepared once.
fn default_patch() -> Arc<Patch> {
    static D: OnceLock<Arc<Patch>> = OnceLock::new();
    D.get_or_init(|| Arc::new(build_patch(default_state()))).clone()
}

struct Lattice {
    engine: Engine,
    last: [f32; 19],
    sr: f64,
}

impl Lattice {
    fn new() -> Self {
        let mut engine = Engine::new();
        engine.set_patch(default_patch());
        let mut l = Self { engine, last: [f32::NAN; 19], sr: 44100.0 };
        l.reset(44100.0);
        l
    }

    fn event(&mut self, e: &MidiEvent) {
        match e.status & 0xf0 {
            0x90 if e.d2 > 0 => self.engine.note_on(&NoteParams { key: e.d1.min(127) as f32, cents: 0.0, velocity: e.d2 as f32 / 127.0, pan: 0.0 }),
            0x80 | 0x90 => self.engine.release_key(e.d1 as i32),
            0xb0 if e.d1 == 120 => self.engine.kill_all(),
            0xb0 if e.d1 == 123 => self.engine.release_all(),
            0xe0 => {
                let v = ((e.d2 as i32) << 7) | e.d1 as i32;
                self.engine.set_bend((v - 8192) as f32 / 8192.0 * 200.0);
            }
            _ if e.status == TUNING => self.engine.set_key_tuning(e.d1 as i32, e.tuning as f32 / 100.0),
            _ => {}
        }
    }
}

impl Dsp for Lattice {
    fn reset(&mut self, sr: f32) {
        self.sr = if sr > 0.0 { sr as f64 } else { 44100.0 };
        self.engine.prepare(self.sr, super::ENGINE_BLOCK);
        self.last = [f32::NAN; 19];
    }

    fn load_data(&mut self, data: &[u8]) {
        let patch = parse_state(data).map_or_else(default_patch, |s| Arc::new(build_patch(s)));
        self.engine.set_patch(patch);
        self.last = [f32::NAN; 19];
    }

    fn process(&mut self, cx: &Cx, _input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        for (i, &v) in cx.p.iter().enumerate().take(19) {
            if v.to_bits() != self.last[i].to_bits() {
                self.last[i] = v;
                if i < MAIN.len() {
                    self.engine.set_main_value(MAIN[i], v.round() as i32);
                } else {
                    self.engine.set_porta(Some(v > 0.5));
                }
            }
        }
        self.engine.set_tempo(if cx.transport.bpm > 0.0 { cx.transport.bpm } else { 120.0 });
        let [l, r] = output;
        l.fill(0.0);
        r.fill(0.0);
        let n = l.len().min(r.len());
        let mut pos = 0;
        let mut ev = 0;
        while pos < n {
            while ev < events.len() && events[ev].offset as usize <= pos {
                self.event(&events[ev]);
                ev += 1;
            }
            let until = events.get(ev).map_or(n, |e| (e.offset as usize).clamp(pos + 1, n));
            self.engine.render(&mut l[pos..until], &mut r[pos..until], 1.0, 0.0);
            pos = until;
        }
        while ev < events.len() {
            self.event(&events[ev]);
            ev += 1;
        }
    }
}

/// The parameters (the patch's main-page values) and the data block (the state itself) for an
/// FL Sytrus state.
pub fn from_state(state: &[u8]) -> Option<(Vec<f32>, Vec<u8>)> {
    let s = parse_state(state)?;
    let mut p: Vec<f32> = MAIN.iter().zip(P.iter()).map(|(&i, d)| (s.mget(i) as f32).clamp(d.min, d.max)).collect();
    p.push(if s.b4f7at(1) != 0 { 1.0 } else { 0.0 });
    Some((p, state.to_vec()))
}

#[cfg(test)]
mod tests {
    use super::super::sytrus_state::{default_body, pack};
    use crate::plugins::{MidiEvent, Plugin, TUNING};

    fn note(offset: u32, on: bool, key: u8) -> MidiEvent {
        MidiEvent { offset, status: if on { 0x90 } else { 0x80 }, d1: key, d2: if on { 100 } else { 0 }, tuning: 0 }
    }

    fn lattice() -> Box<dyn Plugin> {
        let mut p = crate::plugins::builtin::create("karvus.lattice", 48000.0).unwrap();
        p.activate(48000.0, 512).unwrap();
        p
    }

    /// Renders `blocks` blocks of 512 with `events` (block index, event), left channel.
    fn play(p: &mut Box<dyn Plugin>, blocks: usize, events: &[(usize, MidiEvent)]) -> Vec<f32> {
        let mut out = Vec::new();
        let zero = vec![0.0f32; 512];
        for b in 0..blocks {
            let ev: Vec<MidiEvent> = events.iter().filter(|e| e.0 == b).map(|e| e.1).collect();
            let (mut l, mut r) = (vec![0.0f32; 512], vec![0.0f32; 512]);
            p.process_block([&zero, &zero], [&mut l, &mut r], &ev);
            assert!(l.iter().chain(&r).all(|x| x.is_finite()), "non-finite output");
            out.extend(l);
        }
        out
    }

    /// The fundamental by autocorrelation (the FM patch is rich in harmonics), refined by
    /// parabolic interpolation.
    fn pitch(s: &[f32], sr: f64) -> f64 {
        let lag = |k: usize| s[..s.len() - k].iter().zip(&s[k..]).map(|(a, b)| (a * b) as f64).sum::<f64>();
        let (lo, hi) = ((sr / 2000.0) as usize, (sr / 50.0) as usize);
        let c: Vec<f64> = (lo..=hi + 1).map(lag).collect();
        let best = c[..c.len() - 1].iter().cloned().fold(f64::MIN, f64::max);
        // the first peak within 90 % of the best (not a multiple of the period)
        let mut k = 1;
        while k < c.len() - 1 && !(c[k] >= c[k - 1] && c[k] >= c[k + 1] && c[k] > 0.9 * best) {
            k += 1;
        }
        let d = (c[k - 1] - c[k + 1]) / (2.0 * (c[k - 1] - 2.0 * c[k] + c[k + 1]));
        sr / ((lo + k) as f64 + d)
    }

    fn rms(s: &[f32]) -> f64 {
        (s.iter().map(|x| (x * x) as f64).sum::<f64>() / s.len() as f64).sqrt()
    }

    /// The default patch sounds at FL's pitch (key 69 at 880 Hz, key 57 at 440 Hz, C5 at
    /// 523 Hz) and its output stays finite.
    #[test]
    fn lattice_pitch() {
        for (key, hz) in [(69u8, 880.0), (57, 440.0), (60, 523.2511), (48, 261.6256), (81, 1760.0)] {
            let mut p = lattice();
            let y = play(&mut p, 30, &[(0, note(0, true, key))]);
            let s = &y[4800..4800 + 9600];
            assert!(rms(s) > 0.01, "key {key}: silent ({})", rms(s));
            let f = pitch(s, 48000.0);
            let cents = 1200.0 * (f / hz).log2();
            assert!(cents.abs() < 5.0, "key {key}: {f} Hz, expected {hz} ({cents:+.1} c)");
        }
    }

    /// A note off releases to silence (the chorus tail included); pitch bend and per-key tuning
    /// move a sounding voice.
    #[test]
    fn lattice_release_and_bend() {
        let mut p = lattice();
        let y = play(&mut p, 300, &[(0, note(0, true, 69)), (20, note(0, false, 69))]);
        assert!(rms(&y[5000..10000]) > 0.01);
        let tail = &y[250 * 512..];
        assert!(tail.iter().all(|x| x.abs() < 1e-4), "still sounding: {}", tail.iter().fold(0.0f32, |m, x| m.max(x.abs())));
        // + 2 semitones of bend (0x3fff = +200 cents)
        let bend = MidiEvent { offset: 0, status: 0xe0, d1: 0x7f, d2: 0x7f, tuning: 0 };
        let mut p = lattice();
        let y = play(&mut p, 30, &[(0, note(0, true, 57)), (0, bend)]);
        let f = pitch(&y[4800..14400], 48000.0);
        assert!((1200.0 * (f / 493.8833).log2()).abs() < 5.0, "bent to {f} Hz");
        // a tuning event of +1200 cents (in hundredths) on key 57 plays an octave up
        let tune = MidiEvent { offset: 0, status: TUNING, d1: 57, d2: 0, tuning: 120000 };
        let mut p = lattice();
        let y = play(&mut p, 30, &[(0, note(0, true, 57)), (1, tune)]);
        let f = pitch(&y[4800..14400], 48000.0);
        assert!((1200.0 * (f / 880.0).log2()).abs() < 5.0, "tuned to {f} Hz");
        // all notes off releases, all sound off ends it
        let mut p = lattice();
        let off = MidiEvent { offset: 0, status: 0xb0, d1: 120, d2: 0, tuning: 0 };
        let y = play(&mut p, 120, &[(0, note(0, true, 60)), (10, off)]);
        assert!(y[100 * 512..].iter().all(|x| x.abs() < 1e-4));
    }

    /// An FL state (zlib, version 25) maps to the device: the main values become parameters,
    /// the state is the data block, and the device plays it through the saved state.
    #[test]
    fn lattice_fl_state() {
        let st = pack(&default_body());
        let (id, params, data) = super::super::generator("Sytrus", &st, &[], None, 96).expect("a Sytrus state");
        assert_eq!(id, "karvus.lattice");
        assert_eq!(params.len(), super::P.len());
        assert_eq!(params[0], 100.0, "master level");
        assert_eq!(params[3], 256.0, "Mod X");
        assert_eq!(data, st);
        assert!(super::from_state(&st[..10]).is_none(), "a broken state is refused");

        let mut p = lattice();
        let st_json = crate::plugins::builtin::state_with_data(&p.save_state().unwrap(), &data).unwrap();
        assert!(p.load_state(&st_json));
        let y = play(&mut p, 30, &[(0, note(0, true, 69))]);
        let f = pitch(&y[4800..14400], 48000.0);
        assert!((1200.0 * (f / 880.0).log2()).abs() < 5.0, "{f} Hz");
        // a lower master level plays quieter
        let mut q = lattice();
        assert!(q.load_state(&st_json));
        q.set_param(0, 50.0 / 160.0);
        let z = play(&mut q, 30, &[(0, note(0, true, 69))]);
        assert!(rms(&z[4800..14400]) < rms(&y[4800..14400]) * 0.7);
    }
}
