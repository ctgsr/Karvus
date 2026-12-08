//! Time glitches: Beat repeat (stutter) and Tape stop.
//!
//! Both keep a long recording of their input and play from it. Beat repeat loops a slice
//! that starts where it was triggered, each repeat optionally lower and quieter; it triggers
//! from its Repeat switch (automate it, or hold it live) or by itself on a grid with a chance.
//! Tape stop slows the sound down to a halt like a turntable losing power, and spins it back up.

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{choice, lin, log, toggle, ParamDesc};
use crate::dsp::rt::{beat_at, db_to_gain};
use crate::plugins::MidiEvent;

/// A long stereo recording with interpolated reads at absolute sample indices.
#[derive(Default)]
struct Tape {
    buf: [Vec<f32>; 2],
    /// Samples written so far (the next write's absolute index).
    w: u64,
}

impl Tape {
    fn resize(&mut self, len: usize) {
        for b in self.buf.iter_mut() {
            *b = vec![0.0; len.max(4)];
        }
        self.w = 0;
    }
    #[inline]
    fn write(&mut self, l: f32, r: f32) {
        let n = self.buf[0].len();
        let i = (self.w % n as u64) as usize;
        self.buf[0][i] = l;
        self.buf[1][i] = r;
        self.w += 1;
    }
    /// Linear read at absolute position `pos` (clamped to what has been written).
    #[inline]
    fn read(&self, c: usize, pos: f64) -> f32 {
        let n = self.buf[0].len() as u64;
        let newest = self.w.saturating_sub(1) as f64;
        let oldest = self.w.saturating_sub(n - 2) as f64;
        let pos = pos.clamp(oldest, newest);
        let k = pos.floor() as u64;
        let f = (pos - k as f64) as f32;
        let a = self.buf[c][(k % n) as usize];
        let b = self.buf[c][((k + 1).min(self.w.saturating_sub(1)) % n) as usize];
        a + (b - a) * f
    }
}

// ---------------------------------------------------------------- beat repeat

const SLICE_NAMES: &[&str] = &["1/64", "1/32", "1/16 T", "1/16", "1/8 T", "1/8", "1/4", "1/2", "1 bar"];
const SLICE_BEATS: &[f64] = &[1.0 / 16.0, 0.125, 1.0 / 6.0, 0.25, 1.0 / 3.0, 0.5, 1.0, 2.0, 4.0];
const INTERVAL_NAMES: &[&str] = &["Off", "1/4", "1/2", "1 bar", "2 bars", "4 bars"];
const INTERVAL_BEATS: &[f64] = &[0.0, 1.0, 2.0, 4.0, 8.0, 16.0];
const GATE_NAMES: &[&str] = &["1/8", "1/4", "1/2", "1 bar", "2 bars"];
const GATE_BEATS: &[f64] = &[0.5, 1.0, 2.0, 4.0, 8.0];

const REPEAT_P: &[ParamDesc] = &[
    toggle("Repeat", false),
    choice("Slice", SLICE_NAMES, 3.0),
    choice("Interval", INTERVAL_NAMES, 0.0),
    lin("Offset", 0.0, 100.0, 75.0, "%"),
    lin("Chance", 0.0, 100.0, 100.0, "%"),
    choice("Gate", GATE_NAMES, 1.0),
    lin("Pitch", -12.0, 0.0, 0.0, "st"),
    lin("Decay", 0.0, 12.0, 0.0, "dB"),
    choice("Mode", &["Replace", "Add"], 0.0),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
];
const R_ON: usize = 0;
const R_SLICE: usize = 1;
const R_INTERVAL: usize = 2;
const R_OFFSET: usize = 3;
const R_CHANCE: usize = 4;
const R_GATE: usize = 5;
const R_PITCH: usize = 6;
const R_DECAY: usize = 7;
const R_MODE: usize = 8;
const R_MIX: usize = 9;

pub static REPEAT: Desc = Desc {
    id: "karvus.repeat",
    name: "Beat repeat",
    category: "Glitch",
    instrument: false,
    help: "Stutters: loops a slice from where it was triggered. Automate Repeat (or set an Interval and Chance to let it fire by itself on the grid); Pitch and Decay make each repeat lower and quieter.",
    params: REPEAT_P,
    meters: 1,
    scope: 0,
    new: || Box::new(Repeat::default()),
};

/// Meter: 1 while repeating.
pub const REPEAT_METER: usize = 0;

#[derive(Default)]
struct Repeat {
    tape: Tape,
    active: bool,
    /// The switch started this repeat (it stops when the switch goes off).
    manual: bool,
    was_on: bool,
    start: u64,
    pos: f64,
    rate: f64,
    gain: f32,
    pass: u32,
    end_at: Option<u64>,
    /// 0..1 crossfade between the input and the repeats.
    amt: f32,
    last_k: Option<i64>,
    sr: f32,
}

/// Same chance roll for the same grid step on every play.
fn roll(k: i64) -> f32 {
    let mut x = (k as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x5851_F42D_4C95_7F2D;
    x ^= x >> 29;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 32;
    (x >> 40) as f32 / (1u64 << 24) as f32
}

impl Repeat {
    fn trigger(&mut self, at: u64, end_at: Option<u64>, manual: bool) {
        self.active = true;
        self.manual = manual;
        self.start = at;
        self.pos = 0.0;
        self.rate = 1.0;
        self.gain = 1.0;
        self.pass = 0;
        self.end_at = end_at;
    }
}

impl Dsp for Repeat {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, ..Default::default() };
        // the longest slice and gate at 40 bpm, with room
        self.tape.resize((sr * 30.0) as usize);
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let t = cx.transport;
        let sr = self.sr;
        let spb = sr as f64 * 60.0 / t.bpm.max(1.0);
        let slice = (SLICE_BEATS[(p[R_SLICE].round() as usize).min(SLICE_BEATS.len() - 1)] * spb).max(16.0);
        let interval = INTERVAL_BEATS[(p[R_INTERVAL].round() as usize).min(INTERVAL_BEATS.len() - 1)];
        let gate = GATE_BEATS[(p[R_GATE].round() as usize).min(GATE_BEATS.len() - 1)] * spb;
        let step = 2f64.powf(p[R_PITCH] as f64 / 12.0);
        let decay = db_to_gain(-p[R_DECAY]);
        let add = p[R_MODE] > 0.5;
        let mix = p[R_MIX] / 100.0;
        let on = p[R_ON] > 0.5;
        let fade_in = 1.0 / (0.002 * sr);
        let edge = (0.0015 * sr as f64).min(slice * 0.25);
        let [ol, or] = output;
        for i in 0..ol.len() {
            let (l, r) = (input[0][i], input[1][i]);
            let now = self.tape.w;
            self.tape.write(l, r);
            // triggers: the switch (rising edge) or the grid
            if on && !self.was_on {
                self.trigger(now, None, true);
            }
            if !on && self.was_on && self.manual {
                self.active = false;
            }
            self.was_on = on;
            if interval > 0.0 && t.playing && !(on && self.manual) {
                let beat = beat_at(t, i, sr) - p[R_OFFSET] as f64 / 100.0 * interval;
                let k = (beat / interval).floor() as i64;
                if beat >= 0.0 && self.last_k.is_some_and(|lk| lk != k) && roll(k) < p[R_CHANCE] / 100.0 {
                    self.trigger(now, Some(now + gate as u64), false);
                }
                self.last_k = Some(k);
            }
            if self.end_at.is_some_and(|e| now >= e) {
                self.active = false;
                self.end_at = None;
            }
            let target = if self.active { 1.0 } else { 0.0 };
            self.amt = if target > self.amt { (self.amt + fade_in).min(1.0) } else if target < self.amt { (self.amt - fade_in).max(0.0) } else { self.amt };
            let (mut yl, mut yr) = (0.0, 0.0);
            if self.amt > 0.0 {
                if self.pos >= slice {
                    self.pos -= slice;
                    self.pass += 1;
                    self.rate *= step;
                    self.gain *= decay;
                }
                // soft edges at the loop points (not at the very start: that is the live sound)
                let mut env = ((slice - self.pos) / edge).min(1.0) as f32;
                if self.pass > 0 {
                    env = env.min((self.pos / edge).min(1.0) as f32);
                }
                let at = self.start as f64 + self.pos;
                let g = self.gain * env;
                yl = self.tape.read(0, at) * g;
                yr = self.tape.read(1, at) * g;
                self.pos += self.rate;
            }
            let a = self.amt * mix;
            if add {
                ol[i] = l + yl * a;
                or[i] = r + yr * a;
            } else {
                ol[i] = l * (1.0 - a) + yl * a;
                or[i] = r * (1.0 - a) + yr * a;
            }
        }
        cx.shared.set_meter(REPEAT_METER, if self.active { 1.0 } else { 0.0 });
    }
}

// ---------------------------------------------------------------- tape stop

const STOP_P: &[ParamDesc] = &[
    toggle("Stop", false),
    log("Stop time", 20.0, 5000.0, 600.0, "ms"),
    log("Start time", 20.0, 5000.0, 300.0, "ms"),
    lin("Curve", 0.0, 100.0, 50.0, "%"),
];

pub static TAPESTOP: Desc = Desc {
    id: "karvus.tapestop",
    name: "Tape stop",
    category: "Glitch",
    instrument: false,
    help: "Turn Stop on (automate it) and the sound slows down to a halt; turn it off and it spins back up. Curve bends the slow-down from linear to a sudden brake.",
    params: STOP_P,
    meters: 1,
    scope: 0,
    new: || Box::new(TapeStop::default()),
};

/// Meter: the tape speed 0..1.
pub const STOP_METER: usize = 0;

#[derive(Default, PartialEq, Clone, Copy)]
enum Phase {
    #[default]
    Running,
    Stopping,
    Stopped,
    Starting,
    /// Back at full speed but behind: crossfading to the live input.
    CatchUp,
}

#[derive(Default)]
struct TapeStop {
    tape: Tape,
    phase: Phase,
    /// 0..1 through the current ramp.
    t: f32,
    speed: f32,
    pos: f64,
    xfade: f32,
    sr: f32,
}

impl Dsp for TapeStop {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, speed: 1.0, ..Default::default() };
        self.tape.resize((sr * 12.0) as usize);
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        let stop = p[0] > 0.5;
        let (ts, tr) = (1.0 / (p[1] * 0.001 * sr), 1.0 / (p[2] * 0.001 * sr));
        // speed curve: linear at 0, a late brake at 100 %
        let k = 1.0 + 3.0 * p[3] / 100.0;
        let xf = 1.0 / (0.02 * sr);
        let [ol, or] = output;
        for i in 0..ol.len() {
            let (l, r) = (input[0][i], input[1][i]);
            let now = self.tape.w as f64;
            self.tape.write(l, r);
            match self.phase {
                Phase::Running | Phase::CatchUp if stop => {
                    // slow down from wherever we are playing (behind the input while catching up)
                    if self.phase == Phase::Running {
                        self.pos = now;
                    }
                    self.phase = Phase::Stopping;
                    self.t = 0.0;
                }
                Phase::Stopping if !stop => {
                    // spin back up from the current speed
                    self.phase = Phase::Starting;
                    self.t = self.speed.powf(1.0 / k);
                }
                Phase::Stopping => {
                    self.t += ts;
                    if self.t >= 1.0 {
                        self.phase = Phase::Stopped;
                    }
                }
                Phase::Stopped if !stop => {
                    self.phase = Phase::Starting;
                    self.t = 0.0;
                    self.pos = now;
                }
                Phase::Starting if stop => {
                    self.phase = Phase::Stopping;
                    self.t = 1.0 - self.speed.powf(1.0 / k);
                }
                Phase::Starting => {
                    self.t += tr;
                    if self.t >= 1.0 {
                        self.phase = Phase::CatchUp;
                        self.xfade = 0.0;
                    }
                }
                Phase::CatchUp => {
                    self.xfade += xf;
                    if self.xfade >= 1.0 {
                        self.phase = Phase::Running;
                    }
                }
                _ => {}
            }
            self.speed = match self.phase {
                Phase::Running | Phase::CatchUp => 1.0,
                Phase::Stopping => (1.0 - self.t.min(1.0)).powf(k),
                Phase::Stopped => 0.0,
                Phase::Starting => self.t.min(1.0).powf(k),
            };
            if self.phase == Phase::Running {
                ol[i] = l;
                or[i] = r;
                continue;
            }
            // fade the last bit of the slow-down (no frozen DC) and the first bit of the start
            let g = (self.speed * 12.0).min(1.0);
            let (mut yl, mut yr) = (self.tape.read(0, self.pos) * g, self.tape.read(1, self.pos) * g);
            if self.phase == Phase::CatchUp {
                yl += (l - yl) * self.xfade;
                yr += (r - yr) * self.xfade;
            }
            self.pos += self.speed as f64;
            ol[i] = yl;
            or[i] = yr;
        }
        cx.shared.set_meter(STOP_METER, self.speed);
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, render_playing, rms, sine};
    use crate::audio::AudioBuf;

    /// A ramp: every sample tells where it came from.
    fn ramp(secs: f32, sr: u32) -> AudioBuf {
        let n = (secs * sr as f32) as usize;
        let mut b = AudioBuf::new(2, n, sr);
        for i in 0..n {
            b.channels[0][i] = i as f32 / n as f32;
            b.channels[1][i] = i as f32 / n as f32;
        }
        b
    }

    #[test]
    fn repeat_loops_the_slice() {
        // 1/16 at 120 bpm = 6000 samples at 48 kHz
        let sr = 48000;
        let x = ramp(1.0, sr);
        let src = |i: usize| x.channels[0][i];
        let y = render("karvus.repeat", &[("Repeat", 1.0), ("Slice", 3.0)], &x);
        for i in [100usize, 3000, 5000] {
            assert!((y.channels[0][6000 + i] - src(i)).abs() < 1e-3, "second pass at {i}");
            assert!((y.channels[0][24000 + i] - src(i)).abs() < 1e-3, "fifth pass at {i}");
        }
        // an octave down per repeat: the second pass plays at half speed
        let y = render("karvus.repeat", &[("Repeat", 1.0), ("Slice", 3.0), ("Pitch", -12.0)], &x);
        assert!((y.channels[0][6000 + 2000] - src(1000)).abs() < 1e-3);
        // Add mode keeps the input
        let y = render("karvus.repeat", &[("Repeat", 1.0), ("Slice", 3.0), ("Mode", 1.0)], &x);
        assert!((y.channels[0][6000 + 100] - (src(6100) + src(100))).abs() < 1e-3);
    }

    #[test]
    fn repeat_fires_on_the_grid() {
        // every bar (2 s at 120 bpm), at 50 %: repeats from beat 2 for a quarter note
        let sr = 48000;
        let x = ramp(5.0, sr);
        let set = [("Interval", 3.0), ("Offset", 50.0), ("Gate", 1.0), ("Slice", 3.0)];
        let y = render_playing("karvus.repeat", &set, &x, 120.0);
        let at = |s: f32| (s * sr as f32) as usize;
        // before the first trigger (beat 2 = 1 s): untouched
        assert!((y.channels[0][at(0.5)] - x.channels[0][at(0.5)]).abs() < 1e-6);
        // 1/16 into the repeat (1 s + 0.125 s + 0.01 s) plays from 1 s + 0.01 s again
        assert!((y.channels[0][at(1.135)] - x.channels[0][at(1.01)]).abs() < 1e-3, "repeating");
        // after the gate (1 s + 0.5 s): live again
        assert!((y.channels[0][at(1.6)] - x.channels[0][at(1.6)]).abs() < 1e-5, "released");
        // and again a bar later
        assert!((y.channels[0][at(3.135)] - x.channels[0][at(3.01)]).abs() < 1e-3, "next bar");
        // chance 0: never
        let y = render_playing("karvus.repeat", &[("Interval", 3.0), ("Chance", 0.0)], &x, 120.0);
        assert!(y.channels[0].iter().zip(&x.channels[0]).all(|(a, b)| (a - b).abs() < 1e-6));
    }

    #[test]
    fn tape_stop_slows_to_silence() {
        let sr = 48000;
        let x = sine(1000.0, 1.5, 0.5, sr);
        let y = render("karvus.tapestop", &[("Stop", 1.0), ("Stop time", 500.0), ("Curve", 0.0)], &x);
        // zero crossings: fewer per 50 ms as it slows; silent after the stop time
        let zc = |a: f32, b: f32| {
            let s = &y.channels[0][(a * sr as f32) as usize..(b * sr as f32) as usize];
            s.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count()
        };
        let (early, late) = (zc(0.0, 0.05), zc(0.3, 0.35));
        assert!(early >= 45 && late < early * 3 / 4 && late > 5, "crossings {early} -> {late}");
        assert!(rms(&y.channels[0][(0.55 * sr as f32) as usize..]) < 1e-4, "stopped");
        // Stop off: passes through exactly
        let y = render("karvus.tapestop", &[], &x);
        assert!(y.channels[0].iter().zip(&x.channels[0]).all(|(a, b)| a == b));
    }
}
