//! Things that turn, sweep and breathe: Rotary Speaker, Ensemble, Vibe, Endless Phaser,
//! Flange-Phaser, Wah, Pluck Gate, Trance Gate and Random Gate.

use super::each::{effect, Fx};
use super::Cx;
use crate::dsp::effects::{biquad_coeffs, choice, int, lin, log, toggle, ParamDesc};
use crate::dsp::rt::split::Split;
use crate::dsp::rt::{db_to_gain, gain_to_db, ms_coef, saturate, Allpass1, Biquad, DelayLine, EnvFollower, Hilbert, Lfo, Noise, Smoother, Svf, SYNC_CHOICES};
use crate::plugins::MidiEvent;
use std::f32::consts::TAU;

// ---------------------------------------------------------------- rotary speaker

const ROTARY_P: &[ParamDesc] = &[
    choice("Speed", &["Slow", "Fast", "Stopped"], 0.0),
    log("Slow", 0.1, 3.0, 0.8, "Hz"),
    log("Fast", 3.0, 12.0, 6.6, "Hz"),
    log("Inertia", 0.05, 6.0, 1.0, "s"),
    lin("Drive", 0.0, 100.0, 20.0, "%"),
    lin("Balance", -100.0, 100.0, 0.0, "%"),
    lin("Close", 0.0, 100.0, 50.0, "%"),
    lin("Mics apart", 0.0, 180.0, 110.0, "deg"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(ROTARY: Rotary, ROTARY_P, "karvus.rotary", "Rotary Speaker", "Modulation", 2, "The turning speaker of an organ: a horn for the highs and a drum for the lows, each with its own weight. Automate Speed: the way up and down is the best part. Balance goes from drum to horn, Close is how near the microphones stand.");

#[derive(Default)]
struct Rotary {
    split: Split,
    line: [DelayLine; 2],
    at: [f32; 2],
    speed: [f32; 2],
    to: f32,
    follow: [f32; 2],
    dull: [f32; 2],
    set: [f32; 5],
    started: bool,
    sr: f32,
}

impl Fx for Rotary {
    const REST: f32 = 0.5;
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.split.set(&[800.0], sr);
        self.line.iter_mut().for_each(|l| l.resize((sr * 0.01) as usize));
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.to = [p[1], p[2], 0.0][(p[0] as usize).min(2)];
        // (the drum is heavy and turns a little slower)
        self.follow = [1.0, 2.6].map(|w| 1.0 - (-1.0 / (p[3] * 0.4 * w * self.sr)).exp());
        if !self.started {
            self.started = true;
            self.speed = [self.to; 2];
        }
        self.set = [p[4] / 100.0, p[5] / 100.0, p[6] / 100.0, p[7] / 360.0 * 0.5, 1.0];
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [drive, balance, close, apart, _] = self.set;
        let d = 1.0 + 9.0 * drive * drive;
        let v = saturate(0.5 * (x[0] + x[1]) * d) / d.powf(0.6);
        let [low, high, ..] = self.split.next(v);
        self.line[0].write(high);
        self.line[1].write(low);
        for k in 0..2 {
            self.speed[k] += (self.to * [1.0, 0.86][k] - self.speed[k]) * self.follow[k];
            self.at[k] = (self.at[k] + self.speed[k] / self.sr).fract();
        }
        let ms = self.sr * 0.001;
        [0, 1].map(|c| {
            let side = if c == 0 { -apart } else { apart };
            // the horn towards this microphone: nearer, louder and brighter
            let horn = ((self.at[0] + side) * TAU).cos();
            let drum = ((-self.at[1] + side) * TAU).cos();
            let h = self.line[0].read((1.2 - 0.42 * horn) * ms + 2.0);
            let l = self.line[1].read((1.2 - 0.12 * drum) * ms + 2.0);
            let k = 0.25 + 0.7 * (0.5 + 0.5 * horn);
            self.dull[c] += (h - self.dull[c]) * k;
            let h = self.dull[c] * (1.0 - (0.25 + 0.45 * close) * (0.5 - 0.5 * horn));
            let l = l * (1.0 - (0.08 + 0.3 * close) * (0.5 - 0.5 * drum));
            h * (1.0 + balance.min(0.0)) + l * (1.0 - balance.max(0.0))
        })
    }
    fn end(&mut self, cx: &Cx) {
        cx.shared.set_meter(0, self.at[0]);
        cx.shared.set_meter(1, self.at[1]);
    }
}

// ---------------------------------------------------------------- ensemble

const ENSEMBLE_P: &[ParamDesc] = &[
    lin("Depth", 0.0, 100.0, 60.0, "%"),
    log("Slow rate", 0.05, 3.0, 0.6, "Hz"),
    log("Fast rate", 2.0, 12.0, 6.0, "Hz"),
    lin("Fast share", 0.0, 100.0, 25.0, "%"),
    lin("Old chips", 0.0, 100.0, 40.0, "%"),
    lin("Width", 0.0, 100.0, 80.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(ENSEMBLE: Ensemble, ENSEMBLE_P, "karvus.ensemble", "Ensemble", "Modulation", 0, "Three delays that drift around each other, slowly and quickly at once: the lush swim of old string machines. Makes one plain wave sound like a section. Old chips is the dull, soft sound of the delay chips.");

#[derive(Default)]
struct Ensemble {
    line: DelayLine,
    lfo: [Lfo; 2],
    tone: [Biquad; 3],
    pre: Biquad,
    set: [f32; 4],
    sr: f32,
}

impl Fx for Ensemble {
    const REST: f32 = 0.2;
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.line.resize((sr * 0.03) as usize);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.set = [p[0] / 100.0, p[3] / 100.0, p[4] / 100.0, p[5] / 100.0];
        let hz = 18_000.0 * (4500.0f32 / 18_000.0).powf(p[4] / 100.0);
        self.tone.iter_mut().for_each(|b| b.c = biquad_coeffs(0, hz.min(cx.sr * 0.45), 0.7, 0.0, cx.sr));
        self.pre.c = biquad_coeffs(0, (hz * 1.3).min(cx.sr * 0.45), 0.7, 0.0, cx.sr);
    }
    fn next(&mut self, x: [f32; 2], i: usize, cx: &Cx) -> [f32; 2] {
        let [depth, fast, chips, width] = self.set;
        let v = self.pre.next(0.5 * (x[0] + x[1]));
        let v = v + (saturate(v * 1.8) / 1.5 - v) * chips;
        self.line.write(v);
        let a = self.lfo[0].advance(cx.p[1], 0, cx.transport, i, self.sr);
        let b = self.lfo[1].advance(cx.p[2], 0, cx.transport, i, self.sr);
        let ms = self.sr * 0.001;
        let v = [0, 1, 2].map(|k| {
            let third = k as f64 / 3.0;
            let s = |ph: f64| ((ph + third).fract() as f32 * TAU).sin();
            // (the fast one moves less far for as much wobble)
            let at = 7.0 + depth * (3.2 * (1.0 - fast) * s(a) + 0.9 * fast * s(b));
            let v = self.line.read(at * ms);
            self.tone[k].next(v)
        });
        let g = 0.5;
        let side = width * 0.8;
        [v[0] * (1.0 + side) + v[1] + v[2] * (1.0 - side), v[0] * (1.0 - side) + v[1] + v[2] * (1.0 + side)].map(|v| v * g)
    }
}

// ---------------------------------------------------------------- vibe

const VIBE_P: &[ParamDesc] = &[
    choice("Kind", &["Chorus", "Vibrato"], 0.0),
    choice("Sync", SYNC_CHOICES, 0.0),
    log("Rate", 0.1, 12.0, 1.4, "Hz"),
    lin("Depth", 0.0, 100.0, 70.0, "%"),
    lin("Lamp", 0.0, 100.0, 50.0, "%"),
    lin("Drive", 0.0, 100.0, 15.0, "%"),
    lin("Stereo", 0.0, 100.0, 30.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(VIBE: Vibe, VIBE_P, "karvus.vibe", "Vibe", "Modulation", 1, "Four uneven phase stages driven by a pulsing lamp: a throb rather than a sweep, for guitars and voices. The lamp warms up faster than it cools down, which gives the lopsided beat. Vibrato leaves out the plain sound.");

#[derive(Default)]
struct Vibe {
    lfo: Lfo,
    lamp: [f32; 2],
    stage: [[Allpass1; 4]; 2],
    set: [f32; 5],
    tick: usize,
}

impl Fx for Vibe {
    const REST: f32 = 0.5;
    fn reset(&mut self, _sr: f32) {}
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.set = [p[3] / 100.0, p[4] / 100.0, p[5] / 100.0, p[6] / 100.0, p[0]];
    }
    fn next(&mut self, x: [f32; 2], i: usize, cx: &Cx) -> [f32; 2] {
        let [depth, warm, drive, stereo, kind] = self.set;
        let ph = self.lfo.advance(cx.p[2], cx.p[1] as usize, cx.transport, i, cx.sr);
        for c in 0..2 {
            let s = 0.5 + 0.5 * (((ph + 0.25 * (c as f32 * stereo) as f64).fract()) as f32 * TAU).sin();
            // brighter than the current through it, and slow to cool
            let want = s.powf(1.0 + 1.5 * warm);
            let ms = if want > self.lamp[c] { 8.0 + 20.0 * warm } else { 15.0 + 90.0 * warm };
            self.lamp[c] += (want - self.lamp[c]) * (1.0 / (ms * 0.001 * cx.sr)).min(1.0);
            if self.tick % 8 == 0 {
                let hz = 90.0 * 2f32.powf(1.2 + 4.0 * (self.lamp[c] - 0.4) * depth);
                for (a, by) in self.stage[c].iter_mut().zip([1.0, 0.45, 9.5, 4.2]) {
                    a.set(hz * by, cx.sr);
                }
            }
        }
        self.tick = (self.tick + 1) % 8;
        let d = 1.0 + 6.0 * drive * drive;
        [0, 1].map(|c| {
            let v = saturate(x[c] * d) / d.powf(0.6);
            let v = if drive > 0.0 { v } else { x[c] };
            let w = self.stage[c].iter_mut().fold(v, |v, a| a.next(v));
            // (the lamp dims the sound a little, too)
            let g = 1.0 - 0.15 * depth * self.lamp[c];
            if kind < 0.5 { 0.62 * (v + w) * g } else { w * g }
        })
    }
    fn end(&mut self, cx: &Cx) {
        cx.shared.set_meter(0, self.lamp[0]);
    }
}

// ---------------------------------------------------------------- endless phaser

const MOST_STAGES: usize = 16;
const ENDLESS_P: &[ParamDesc] = &[
    choice("Way", &["Up", "Down", "Up left, down right"], 0.0),
    choice("Sync", SYNC_CHOICES, 0.0),
    log("Rate", 0.01, 8.0, 0.25, "Hz"),
    int("Notches", 1.0, 8.0, 4.0),
    lin("Feedback", 0.0, 95.0, 45.0, "%"),
    log("From", 40.0, 2000.0, 180.0, "Hz"),
    log("To", 500.0, 16_000.0, 6000.0, "Hz"),
    lin("Stereo", 0.0, 100.0, 25.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(ENDLESS: Endless, ENDLESS_P, "karvus.endlessphaser", "Endless Phaser", "Modulation", 0, "A phaser that only rises, or only falls, and never arrives: as one notch leaves at the top the next one is already coming up from below. Synced to several bars it carries a build-up.");

#[derive(Default)]
struct Endless {
    lfo: Lfo,
    stage: [[Allpass1; MOST_STAGES]; 2],
    turn: [[Hilbert; 2]; 2],
    back: [f32; 2],
    set: [f32; 3],
    many: usize,
}

impl Fx for Endless {
    const REST: f32 = 1.0;
    fn reset(&mut self, _sr: f32) {}
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.many = (p[3] as usize * 2).clamp(2, MOST_STAGES);
        let (a, z) = (p[5].min(p[6]), p[6].max(p[5] * 1.01));
        for s in &mut self.stage {
            for (k, s) in s.iter_mut().enumerate() {
                s.set(a * (z / a).powf(k as f32 / (self.many - 1) as f32), cx.sr);
            }
        }
        self.set = [p[0], p[4] / 100.0 * 0.95, p[7] / 100.0 * 0.5];
    }
    fn next(&mut self, x: [f32; 2], i: usize, cx: &Cx) -> [f32; 2] {
        let [way, fb, stereo] = self.set;
        let ph = self.lfo.advance(cx.p[2], cx.p[1] as usize, cx.transport, i, cx.sr);
        [0, 1].map(|c| {
            let way = if way < 0.5 || (way > 1.5 && c == 0) { 1.0 } else { -1.0 };
            let v = self.stage[c][..self.many].iter_mut().fold(x[c] + self.back[c] * fb, |v, a| a.next(v));
            // all of its phase turned on and on: the notches move, one way only
            let (re, im) = self.turn[c][0].next(v);
            let (sin, cos) = ((((ph + (stereo * c as f32) as f64).fract()) as f32) * TAU).sin_cos();
            let w = re * cos + way * im * sin;
            self.back[c] = crate::dsp::rt::sane(saturate(w));
            let (dry, _) = self.turn[c][1].next(x[c]);
            0.5 * (dry + w) * (1.0 + 0.3 * fb)
        })
    }
}

// ---------------------------------------------------------------- flange-phaser

const BOTH_P: &[ParamDesc] = &[
    choice("Sync", SYNC_CHOICES, 0.0),
    log("Rate", 0.02, 10.0, 0.3, "Hz"),
    lin("Depth", 0.0, 100.0, 75.0, "%"),
    lin("Flange", 0.0, 100.0, 70.0, "%"),
    lin("Phase", 0.0, 100.0, 70.0, "%"),
    lin("Together", 0.0, 100.0, 0.0, "%"),
    lin("Flange feedback", -95.0, 95.0, 50.0, "%"),
    lin("Phase feedback", 0.0, 95.0, 50.0, "%"),
    lin("Even out", 0.0, 100.0, 70.0, "%"),
    lin("Stereo", 0.0, 100.0, 40.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(BOTH: Both, BOTH_P, "karvus.flangephaser", "Flange-Phaser", "Modulation", 0, "A flanger and a phaser side by side on one sweep. Together 0 % makes them cross each other, 100 % makes them move as one. Even out holds the level where their peaks meet, so the feedbacks can go up.");

#[derive(Default)]
struct Both {
    lfo: Lfo,
    line: [DelayLine; 2],
    stage: [[Allpass1; 6]; 2],
    back: [[f32; 2]; 2],
    loud: [EnvFollower; 2],
    set: [f32; 8],
    tick: usize,
}

impl Fx for Both {
    const REST: f32 = 1.0;
    fn reset(&mut self, sr: f32) {
        self.line.iter_mut().for_each(|l| l.resize((sr * 0.02) as usize));
        self.loud.iter_mut().for_each(|e| e.set(sr, 5.0, 60.0));
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.set = [p[2], p[3], p[4], p[5], p[6], p[7], p[8], p[9]].map(|v| v / 100.0);
    }
    fn next(&mut self, x: [f32; 2], i: usize, cx: &Cx) -> [f32; 2] {
        let [depth, flange, phase, together, fb, pb, even, stereo] = self.set;
        let ph = self.lfo.advance(cx.p[1], cx.p[0] as usize, cx.transport, i, cx.sr);
        let tick = self.tick;
        self.tick = (self.tick + 1) % 8;
        let y = [0, 1].map(|c| {
            let at = |off: f32| 0.5 - 0.5 * (((ph + (off + 0.25 * stereo * c as f32) as f64).fract()) as f32 * TAU).cos();
            let (a, b) = (at(0.0), at(0.5 * (1.0 - together)));
            let late = (0.4 + 5.5 * depth * a * a + 0.8 * (1.0 - depth)) * 0.001 * cx.sr;
            self.line[c].write(x[c] + self.back[c][0] * fb);
            let f = self.line[c].read(late + 1.0);
            self.back[c][0] = crate::dsp::rt::sane(saturate(f));
            if tick == 0 {
                let hz = 250.0 * 2f32.powf(4.2 * (1.0 - depth + depth * 2.0 * (1.0 - b)) * 0.5 + 0.4);
                self.stage[c].iter_mut().enumerate().for_each(|(k, s)| s.set(hz * (1.0 + 0.35 * k as f32), cx.sr));
            }
            let w = self.stage[c].iter_mut().fold(x[c] + self.back[c][1] * pb, |v, s| s.next(v));
            self.back[c][1] = crate::dsp::rt::sane(saturate(w));
            (x[c] + f * flange + w * phase) / (1.0 + 0.5 * (flange + phase))
        });
        let was = self.loud[0].next(x[0].abs().max(x[1].abs()));
        let is = self.loud[1].next(y[0].abs().max(y[1].abs()));
        let g = 1.0 + (((was + 1e-4) / (is + 1e-4)).clamp(0.25, 2.0) - 1.0) * even;
        y.map(|v| v * g)
    }
}

// ---------------------------------------------------------------- wah

const WAH_P: &[ParamDesc] = &[
    choice("Moved by", &["Pedal", "Level", "LFO"], 1.0),
    choice("Kind", &["Wah", "Low-pass", "Two peaks"], 0.0),
    lin("Pedal", 0.0, 100.0, 40.0, "%"),
    lin("Sensitivity", -100.0, 100.0, 60.0, "%"),
    log("Attack", 1.0, 200.0, 8.0, "ms"),
    log("Release", 10.0, 2000.0, 160.0, "ms"),
    choice("Sync", SYNC_CHOICES, 3.0),
    log("Rate", 0.05, 20.0, 2.0, "Hz"),
    lin("Resonance", 0.0, 100.0, 60.0, "%"),
    log("Lowest", 80.0, 2000.0, 350.0, "Hz"),
    log("Highest", 500.0, 10_000.0, 2400.0, "Hz"),
    lin("Drive", 0.0, 100.0, 10.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(WAH: Wah, WAH_P, "karvus.wah", "Wah", "Modulation", 1, "A peak that moves through the middle of the sound: by the Pedal knob (automate it), by how loud you play, or by an LFO. Pedal is where it starts, Sensitivity how far it goes from there; below 0 it goes the other way.");

#[derive(Default)]
struct Wah {
    env: EnvFollower,
    lfo: Lfo,
    at: Smoother,
    f: [[Svf; 2]; 2],
    set: [f32; 8],
    tick: usize,
    hz: f32,
}

impl Fx for Wah {
    const REST: f32 = 0.5;
    fn reset(&mut self, sr: f32) {
        self.at.reset(sr, 6.0);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.env.set(cx.sr, p[4], p[5]);
        self.set = [p[0], p[1], p[2] / 100.0, p[3] / 100.0, p[8] / 100.0, p[9], p[10].max(p[9] * 1.05), p[11] / 100.0];
    }
    fn next(&mut self, x: [f32; 2], i: usize, cx: &Cx) -> [f32; 2] {
        let [by, kind, pedal, far, res, low, high, drive] = self.set;
        let loud = self.env.next(x[0].abs().max(x[1].abs()));
        let to = match by as usize {
            0 => pedal,
            // (-45 dB to -5 dB: all the way)
            1 => pedal * 0.5 + far * ((gain_to_db(loud) + 45.0) / 40.0).clamp(0.0, 1.0),
            _ => {
                let ph = self.lfo.advance(cx.p[7], cx.p[6] as usize, cx.transport, i, cx.sr);
                pedal + far * 0.5 * (ph.fract() as f32 * TAU).sin()
            }
        };
        let at = self.at.next(to.clamp(0.0, 1.0));
        if self.tick % 8 == 0 {
            self.hz = low * (high / low).powf(at);
            for f in &mut self.f {
                f[0].set(self.hz, 0.35 + 0.6 * res, cx.sr);
                f[1].set(self.hz * 2.6, 0.35 + 0.55 * res, cx.sr);
            }
        }
        self.tick = (self.tick + 1) % 8;
        let d = 1.0 + 12.0 * drive * drive;
        [0, 1].map(|c| {
            let v = if drive > 0.0 { saturate(x[c] * d) / d.powf(0.6) } else { x[c] };
            let k = self.f[c][0].k();
            let o = self.f[c][0].next(v);
            // a peak as loud for any resonance
            let peak = o.bp * k * 1.3;
            match kind as usize {
                0 => peak * 1.7 + o.lp * 0.12,
                1 => o.lp * (0.6 + 0.4 * k),
                _ => {
                    let k = self.f[c][1].k();
                    peak * 1.4 + self.f[c][1].next(v).bp * k * 1.6
                }
            }
        })
    }
    fn end(&mut self, cx: &Cx) {
        cx.shared.set_meter(0, self.hz);
    }
}

// ---------------------------------------------------------------- pluck gate

pub const PLUCK_ID: &str = "karvus.pluckgate";
const PLUCK_P: &[ParamDesc] = &[
    choice("Opens on", &["Hits", "Notes", "Every step"], 0.0),
    choice("Sync", SYNC_CHOICES, 3.0),
    log("Rate", 0.1, 20.0, 4.0, "Hz"),
    lin("Threshold", -60.0, 0.0, -30.0, "dB"),
    log("Length", 20.0, 4000.0, 350.0, "ms"),
    lin("Colour", 0.0, 100.0, 70.0, "%"),
    lin("Brightness", 0.0, 100.0, 80.0, "%"),
    lin("Closed", -80.0, 0.0, -80.0, "dB"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(PLUCK: Pluck, PLUCK_P, "karvus.pluckgate", "Pluck Gate", "Modulation", 1, "Turns held sounds into plucked ones: a gate that opens on a hit, a note or a step of the beat and falls shut the way wood does, the highs first and a long soft tail after. Colour goes from a plain level to all filter.");

#[derive(Default)]
struct Pluck {
    lfo: Lfo,
    step: i64,
    fast: EnvFollower,
    slow: EnvFollower,
    armed: bool,
    strike: f32,
    v: f32,
    f: [[Svf; 2]; 2],
    set: [f32; 7],
    tick: usize,
}

impl Fx for Pluck {
    fn reset(&mut self, sr: f32) {
        self.fast.set(sr, 0.3, 40.0);
        self.slow.set(sr, 25.0, 60.0);
        self.armed = true;
        self.step = i64::MIN;
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.set = [p[0], db_to_gain(p[3]), p[4] * 0.001 * cx.sr, p[5] / 100.0, p[6] / 100.0, if p[7] <= -79.9 { 0.0 } else { db_to_gain(p[7]) }, 0.0];
    }
    fn note(&mut self, e: &MidiEvent) {
        if self.set[0] == 1.0 && e.is_note_on() {
            self.strike = 0.3 + 0.7 * e.d2 as f32 / 127.0;
        }
    }
    fn next(&mut self, x: [f32; 2], i: usize, cx: &Cx) -> [f32; 2] {
        let [by, on, len, colour, bright, closed, _] = self.set;
        let loud = x[0].abs().max(x[1].abs());
        let (fast, slow) = (self.fast.next(loud), self.slow.next(loud));
        if by == 0.0 {
            if self.armed && fast > on && fast > slow * 1.5 {
                self.armed = false;
                self.strike = 1.0;
            } else if fast < slow * 1.15 {
                self.armed = true;
            }
        } else if by == 2.0 {
            let ph = self.lfo.advance(cx.p[2], cx.p[1] as usize, cx.transport, i, cx.sr);
            let step = ph.floor() as i64;
            if step != self.step {
                self.step = step;
                self.strike = 1.0;
            }
        }
        // up in a few ms, then down: fast at first, slower and slower
        if self.strike > 0.0 {
            self.v += (self.strike * 1.05 - self.v) * (1.0 / (0.0012 * cx.sr)).min(1.0);
            if self.v >= self.strike {
                self.strike = 0.0;
            }
        } else {
            self.v -= self.v * (0.6 + 5.5 * self.v) / len;
        }
        let v = self.v.min(1.0);
        if self.tick % 8 == 0 {
            let hz = 60.0 * (18_000.0f32 / 60.0).powf((v * (0.45 + 0.6 * bright)).min(1.0));
            self.f.iter_mut().for_each(|f| f[0].set(hz, 0.3, cx.sr));
        }
        self.tick = (self.tick + 1) % 8;
        let level = v.powf(1.6 - 0.9 * colour);
        [0, 1].map(|c| {
            let low = self.f[c][0].next(x[c]).lp;
            let y = x[c] + (low - x[c]) * colour;
            y * level + x[c] * closed * (1.0 - level)
        })
    }
    fn end(&mut self, cx: &Cx) {
        cx.shared.set_meter(0, self.v);
    }
}

// ---------------------------------------------------------------- trance gate

pub const STEPS: usize = 32;
/// Where the steps begin in the table.
pub const STEPS_FROM: usize = 11;
macro_rules! steps {
    ($($n:literal, $v:literal;)*) => {
        &[
            choice("Steps", &["8", "16", "32"], 1.0),
            choice("Step sync", SYNC_CHOICES, 2.0),
            log("Rate", 0.5, 40.0, 8.0, "Hz"),
            lin("Length", 1.0, 100.0, 70.0, "%"),
            toggle("Join neighbours", false),
            lin("Swing", 0.0, 75.0, 0.0, "%"),
            log("Attack", 0.2, 200.0, 2.0, "ms"),
            log("Release", 0.5, 500.0, 15.0, "ms"),
            lin("Side to side", 0.0, 100.0, 0.0, "%"),
            lin("Mix", 0.0, 100.0, 100.0, "%"),
            lin("Output", -24.0, 24.0, 0.0, "dB"),
            $(lin(concat!("Step ", $n), 0.0, 100.0, $v, "%"),)*
        ]
    };
}
const TRANCE_P: &[ParamDesc] = steps!["1", 100.0; "2", 0.0; "3", 70.0; "4", 100.0; "5", 0.0; "6", 100.0; "7", 0.0; "8", 70.0; "9", 100.0; "10", 0.0; "11", 70.0; "12", 100.0; "13", 0.0; "14", 100.0; "15", 100.0; "16", 0.0;
    "17", 100.0; "18", 0.0; "19", 70.0; "20", 100.0; "21", 0.0; "22", 100.0; "23", 0.0; "24", 70.0; "25", 100.0; "26", 0.0; "27", 70.0; "28", 100.0; "29", 0.0; "30", 100.0; "31", 100.0; "32", 100.0;];
effect!(TRANCE: Trance, TRANCE_P, "karvus.trancegate", "Trance Gate", "Modulation", 1, "Chops a held sound into a rhythm: draw how loud each step is. Join neighbours holds steps next to each other together, for longer notes. Side to side sends every other step the other way.");

#[derive(Default)]
struct Trance {
    lfo: Lfo,
    level: [f32; STEPS],
    g: [f32; 2],
    set: [f32; 7],
    many: usize,
    now: usize,
}

impl Fx for Trance {
    const REST: f32 = 0.2;
    fn reset(&mut self, _sr: f32) {}
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.many = [8, 16, 32][(p[0] as usize).min(2)];
        self.set = [p[3] / 100.0, p[4], p[5] / 100.0 * 0.5, 1.0 - ms_coef(cx.sr, p[6] * 0.5), 1.0 - ms_coef(cx.sr, p[7] * 0.5), p[8] / 100.0, 0.0];
        for (a, b) in self.level.iter_mut().zip(&p[STEPS_FROM..]) {
            *a = b / 100.0;
        }
    }
    fn next(&mut self, x: [f32; 2], i: usize, cx: &Cx) -> [f32; 2] {
        let [length, join, swing, up, down, sides, _] = self.set;
        let ph = self.lfo.advance(cx.p[2], cx.p[1] as usize, cx.transport, i, cx.sr);
        // in pairs, the second one late by the swing
        let pair = (ph * 0.5).floor();
        let t = (ph - pair * 2.0) as f32;
        let (second, t) = if t < 1.0 + swing { (0, t / (1.0 + swing)) } else { (1, (t - 1.0 - swing) / (1.0 - swing)) };
        let k = ((pair as i64 * 2 + second).rem_euclid(self.many as i64)) as usize;
        self.now = k;
        let held = join > 0.5 && self.level[(k + 1) % self.many] > 0.0;
        let to = if t < length || held { self.level[k] } else { 0.0 };
        let way = if k % 2 == 0 { sides } else { -sides };
        [0, 1].map(|c| {
            let to = to * (1.0 - if c == 0 { way } else { -way }.max(0.0));
            self.g[c] += (to - self.g[c]) * if to > self.g[c] { up } else { down };
            x[c] * self.g[c]
        })
    }
    fn end(&mut self, cx: &Cx) {
        cx.shared.set_meter(0, self.now as f32);
    }
}

// ---------------------------------------------------------------- random gate

const RANDOM_P: &[ParamDesc] = &[
    choice("Sync", SYNC_CHOICES, 2.0),
    log("Rate", 0.2, 200.0, 8.0, "Hz"),
    lin("Uneven", 0.0, 100.0, 50.0, "%"),
    lin("Width", 1.0, 99.0, 50.0, "%"),
    lin("Width varies", 0.0, 100.0, 50.0, "%"),
    lin("Skip", 0.0, 100.0, 0.0, "%"),
    lin("Level varies", 0.0, 100.0, 0.0, "%"),
    lin("Places", 0.0, 100.0, 0.0, "%"),
    log("Soft", 0.1, 100.0, 1.5, "ms"),
    lin("Closed", -80.0, 0.0, -80.0, "dB"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(RANDOM: RandomGate, RANDOM_P, "karvus.randomgate", "Random Gate", "Glitch", 0, "Cuts holes at random: every slice has its own length, width, level and place, as far as you let them vary. Synced, the slices still fall on the grid. Past 30 Hz it becomes a rough buzz.");

#[derive(Default)]
struct RandomGate {
    noise: Noise,
    left: f32,
    open: f32,
    level: [f32; 2],
    g: [f32; 2],
    set: [f32; 7],
    base: f32,
    synced: bool,
    soft: f32,
}

impl Fx for RandomGate {
    const REST: f32 = 0.2;
    fn reset(&mut self, _sr: f32) {
        self.noise = Noise(0x6A7E_0001);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.synced = p[0] > 0.5;
        self.base = crate::dsp::rt::sync_samples(p[0] as usize, 1000.0 / p[1], cx.transport, cx.sr);
        self.set = [p[2] / 100.0, p[3] / 100.0, p[4] / 100.0, p[5] / 100.0, p[6] / 100.0, p[7] / 100.0, if p[9] <= -79.9 { 0.0 } else { db_to_gain(p[9]) }];
        self.soft = 1.0 - ms_coef(cx.sr, p[8]);
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [uneven, width, varies, skip, levels, places, closed] = self.set;
        self.left -= 1.0;
        if self.left <= 0.0 {
            let n = [0; 5].map(|_| self.noise.next());
            let by = 2.0 * uneven * n[0];
            // (on the grid: twice, half or as long)
            let len = self.base * 2f32.powf(if self.synced { by.round() } else { by });
            self.left += len.max(8.0);
            self.open = len * (1.0 - (width + varies * 0.5 * n[1]).clamp(0.02, 0.98));
            let g = if 0.5 + 0.5 * n[2] < skip { 0.0 } else { 1.0 - levels * (0.5 + 0.5 * n[3]) };
            let p = crate::dsp::rt::cloud::pan(n[4] * places);
            self.level = p.map(|v| v * g);
        }
        let on = self.left > self.open;
        [0, 1].map(|c| {
            let to = if on { self.level[c].max(closed) } else { closed };
            self.g[c] += (to - self.g[c]) * self.soft;
            x[c] * self.g[c]
        })
    }
}


#[cfg(test)]
mod tests {
    use super::super::tests::{render, render_with, rms, sine, tone_level};
    use crate::audio::AudioBuf;
    use crate::plugins::MidiEvent;

    const SR: u32 = 48_000;

    fn part(y: &AudioBuf, c: usize, a: usize, n: usize) -> f32 {
        rms(&y.channels[c][a..a + n])
    }
    /// How far the level goes up and down in pieces of `n` samples.
    fn swing(y: &AudioBuf, n: usize) -> f32 {
        let v: Vec<f32> = y.channels[0][9600..].chunks_exact(n).map(rms).collect();
        v.iter().fold(0.0f32, |m, v| m.max(*v)) / v.iter().fold(9.0f32, |m, v| m.min(*v)).max(1e-9)
    }

    #[test]
    fn the_horn_turns() {
        let x = sine(2000.0, 4.0, 0.3, SR);
        let y = render("karvus.rotary", &[("Speed", 1.0)], &x);
        assert!(swing(&y, 480) > 1.3, "{}", swing(&y, 480));
        let still = render("karvus.rotary", &[("Speed", 2.0)], &x);
        assert!(swing(&still, 480) < 1.05);
        let lows = render("karvus.rotary", &[("Balance", 100.0)], &sine(80.0, 1.0, 0.3, SR));
        assert!(part(&lows, 0, 24_000, 9600) < 0.02, "only the horn is left");
    }

    #[test]
    fn three_that_drift() {
        let x = sine(440.0, 3.0, 0.3, SR);
        let y = render("karvus.ensemble", &[], &x);
        let (still, all) = (tone_level(&y.channels[0], 440.0, SR) * 0.707, part(&y, 0, 0, 144_000));
        assert!(still < all * 0.8 && all > 0.1, "{still} {all}");
        assert!(y.channels[0].iter().zip(&y.channels[1]).any(|(a, b)| (a - b).abs() > 0.05));
    }

    #[test]
    fn the_lamp_throbs() {
        let x = sine(700.0, 3.0, 0.3, SR);
        assert!(swing(&render("karvus.vibe", &[], &x), 960) > 1.3);
        assert!(swing(&render("karvus.vibe", &[("Kind", 1.0), ("Drive", 0.0)], &x), 960) < 1.3, "vibrato moves the pitch, not the level");
    }

    #[test]
    fn it_never_turns_back() {
        // where the notch is as time goes on: tones an even step apart, quietest one after the other
        let at = |way: f32| -> Vec<f32> {
            [600.0, 750.0, 940.0, 1175.0].iter().map(|hz| {
                let y = render("karvus.endlessphaser", &[("Way", way), ("Rate", 0.5), ("Feedback", 0.0), ("Notches", 2.0), ("Stereo", 0.0)], &sine(*hz, 4.0, 0.3, SR));
                // (one round is 2 s: the quietest moment of the second)
                let v: Vec<f32> = y.channels[0][96_000..].chunks_exact(960).map(rms).collect();
                (0..v.len()).min_by(|a, b| v[*a].total_cmp(&v[*b])).unwrap() as f32 / v.len() as f32
            }).collect()
        };
        let steps = |v: &[f32]| v.windows(2).map(|w| (w[1] - w[0]).rem_euclid(1.0)).collect::<Vec<_>>();
        let (up, down) = (steps(&at(0.0)), steps(&at(1.0)));
        assert!(up.iter().all(|d| (0.01..0.4).contains(d)), "{up:?}");
        assert!(down.iter().all(|d| (0.6..0.99).contains(d)), "{down:?}");
    }

    #[test]
    fn both_and_level() {
        let mut n = crate::dsp::rt::Noise(3);
        let mut x = AudioBuf::new(2, 144_000, SR);
        for i in 0..144_000 {
            let v = n.next() * 0.2;
            x.channels.iter_mut().for_each(|c| c[i] = v);
        }
        let set = [("Flange feedback", 90.0), ("Phase feedback", 90.0), ("Even out", 100.0)];
        let y = render("karvus.flangephaser", &set, &x);
        let l = 20.0 * (part(&y, 0, 24_000, 96_000) / part(&x, 0, 24_000, 96_000)).log10();
        assert!(l.abs() < 3.0, "{l}");
    }

    #[test]
    fn the_peak_goes_where_it_is_sent() {
        let g = |pedal: f32, hz: f32| tone_level(&render("karvus.wah", &[("Moved by", 0.0), ("Pedal", pedal), ("Drive", 0.0)], &sine(hz, 1.0, 0.1, SR)).channels[0], hz, SR);
        assert!(g(0.0, 350.0) > g(0.0, 2400.0) * 3.0 && g(100.0, 2400.0) > g(100.0, 350.0) * 3.0);
        // louder: higher
        let loud = |a: f32| {
            let y = render("karvus.wah", &[("Pedal", 0.0), ("Sensitivity", 100.0), ("Drive", 0.0)], &sine(350.0, 1.0, a, SR));
            tone_level(&y.channels[0], 350.0, SR) / a
        };
        assert!(loud(0.005) > loud(0.5) * 2.0, "{} {}", loud(0.005), loud(0.5));
    }

    #[test]
    fn held_sounds_are_plucked() {
        let x = sine(300.0, 2.0, 0.4, SR);
        let y = render_with("karvus.pluckgate", &[("Opens on", 1.0), ("Length", 200.0)], &x, &[MidiEvent::note_on(24_000, 60, 127)]);
        assert!(part(&y, 0, 10_000, 9600) < 1e-3 && part(&y, 0, 24_200, 960) > 0.15 && part(&y, 0, 80_000, 9600) < 0.01, "{} {} {}", part(&y, 0, 10_000, 9600), part(&y, 0, 24_200, 960), part(&y, 0, 80_000, 9600));
        let hits = render("karvus.pluckgate", &[], &x);
        assert!(part(&hits, 0, 300, 960) > 0.1 && part(&hits, 0, 80_000, 960) < 0.05);
    }

    #[test]
    fn steps_are_as_drawn() {
        let x = sine(1000.0, 4.0, 0.4, SR);
        // (a sixteenth at 120 bpm is 6000 samples)
        let y = render("karvus.trancegate", &[], &x);
        let at = |y: &AudioBuf, k: usize| part(y, 0, 96_000 + k * 6000 + 1000, 2000) / 0.2828;
        for (k, want) in [(0, 1.0), (1, 0.0), (2, 0.7), (3, 1.0), (4, 0.0)] {
            assert!((at(&y, k) - want).abs() < 0.03, "{k}: {}", at(&y, k));
        }
        let gap = |y: &AudioBuf| part(y, 0, 96_000 + 3 * 6000 - 600, 500);
        let joined = render("karvus.trancegate", &[("Join neighbours", 1.0)], &x);
        assert!(gap(&y) < 0.02 && gap(&joined) > 0.15);
    }

    #[test]
    fn holes_of_any_size() {
        let y = render("karvus.randomgate", &[("Closed", -80.0)], &sine(1000.0, 4.0, 0.4, SR));
        let open = y.channels[0].chunks_exact(240).filter(|c| rms(c) > 0.2).count() as f32 / 800.0;
        assert!((0.3..0.7).contains(&open), "{open}");
        let none = render("karvus.randomgate", &[("Skip", 100.0)], &sine(1000.0, 1.0, 0.4, SR));
        assert!(rms(&none.channels[0][4800..]) < 1e-4);
    }
}
