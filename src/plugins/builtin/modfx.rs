//! Modulation effects: Chorus, Flanger, Phaser, Tremolo and Auto-pan.
//!
//! The chorus / flanger / phaser mix is "equal at the middle": 50 % gives the deepest notches.
//! The flanger and phaser flip the wet signal's polarity with negative feedback, so their
//! combs turn hollow instead of cancelling. The phaser solves its feedback loop without a
//! sample of delay, so its response is exactly the curve the panel draws.

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{biquad_coeffs, choice, lin, log, ParamDesc};
use crate::dsp::rt::{lfo_shape, mod_mix, sane, Allpass1, Biquad, DelayLine, Lfo, Smoother, LFO_SHAPES, SYNC_CHOICES};
use crate::plugins::MidiEvent;

// ---------------------------------------------------------------- chorus

const CHORUS_P: &[ParamDesc] = &[
    choice("Mode", &["Classic", "Ensemble", "Vibrato"], 0.0),
    log("Rate", 0.02, 8.0, 0.8, "Hz"),
    choice("Sync", SYNC_CHOICES, 0.0),
    lin("Amount", 0.0, 100.0, 40.0, "%"),
    lin("Offset", 0.0, 180.0, 180.0, "°"),
    lin("Feedback", -90.0, 90.0, 0.0, "%"),
    log("Low cut", 20.0, 2000.0, 20.0, "Hz"),
    lin("Warmth", 0.0, 100.0, 0.0, "%"),
    lin("Width", 0.0, 200.0, 100.0, "%"),
    lin("Mix", 0.0, 100.0, 50.0, "%"),
];

pub static CHORUS: Desc = Desc {
    id: "karvus.chorus",
    name: "Chorus",
    category: "Modulation",
    instrument: false,
    help: "Thickens the sound with slowly moving delayed copies. Ensemble uses three voices; Vibrato is wet only (pure pitch wobble).",
    params: CHORUS_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Chorus::default()),
};

#[derive(Default)]
struct Chorus {
    line: [DelayLine; 2],
    hp: [Biquad; 2],
    hp_f: f32,
    warm: [f32; 2],
    fbk: [f32; 2],
    lfo: Lfo,
    mix: Smoother,
    sr: f32,
}

impl Dsp for Chorus {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, hp_f: -1.0, ..Default::default() };
        for l in self.line.iter_mut() {
            l.resize((0.05 * sr) as usize);
        }
        self.mix.reset(sr, 15.0);
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        if p[6] != self.hp_f {
            self.hp_f = p[6];
            let c = biquad_coeffs(1, p[6], 0.707, 0.0, sr);
            for h in self.hp.iter_mut() {
                h.c = c;
            }
        }
        let mode = p[0].round() as usize;
        let (base_ms, dep_ms) = [(8.0, 5.0), (12.0, 6.0), (3.0, 2.5)][mode.min(2)];
        let amt = p[3] / 100.0;
        let off = p[4] / 360.0;
        let fb = p[5] / 100.0;
        let warm = p[7] / 100.0;
        let lp_c = (-2.0 * std::f32::consts::PI * 20000.0 * 0.125f32.powf(warm) / sr).exp();
        let k = 1.0 + 2.5 * warm;
        let width = p[8] / 100.0;
        let ms = 0.001 * sr;
        let [ol, or] = output;
        for i in 0..ol.len() {
            let (l, r) = (input[0][i], input[1][i]);
            let ph = self.lfo.advance(p[1], p[2].round() as usize, cx.transport, i, sr) as f32;
            let tau = |o: f32| (base_ms + dep_ms * amt * lfo_shape(0, ph + o, 0.0)) * ms;
            let (yl, yr) = match mode {
                1 => {
                    // three voices 120° apart: left line, right line, and a centre voice
                    let a = self.line[0].read(tau(0.0));
                    let c = 0.5 * (self.line[0].read(tau(1.0 / 3.0)) + self.line[1].read(tau(1.0 / 3.0)));
                    let b = self.line[1].read(tau(2.0 / 3.0));
                    ((a + c * 0.707) * 0.707, (b + c * 0.707) * 0.707)
                }
                _ => (self.line[0].read(tau(0.0)), self.line[1].read(tau(off))),
            };
            self.fbk = [yl, yr];
            for (c, x) in [l, r].into_iter().enumerate() {
                let mut v = if self.hp_f > 20.5 { self.hp[c].next(x) } else { x };
                v += self.fbk[c] * fb;
                if warm > 0.0 {
                    // bucket-brigade flavour: darker and slightly saturated
                    self.warm[c] = v + (self.warm[c] - v) * lp_c;
                    let z = self.warm[c];
                    v = z + warm * ((k * z).tanh() / k - z);
                }
                self.line[c].write(sane(v));
            }
            let (m, s) = (0.5 * (yl + yr), 0.5 * (yl - yr) * width);
            let (dry, wet) = if mode == 2 { (0.0, 1.0) } else { mod_mix(self.mix.next(p[9] / 100.0)) };
            ol[i] = l * dry + (m + s) * wet;
            or[i] = r * dry + (m - s) * wet;
        }
    }
}

// ---------------------------------------------------------------- flanger

const FLANGER_P: &[ParamDesc] = &[
    log("Rate", 0.02, 8.0, 0.2, "Hz"),
    choice("Sync", SYNC_CHOICES, 0.0),
    log("Delay", 0.1, 8.0, 2.5, "ms"),
    lin("Depth", 0.0, 100.0, 80.0, "%"),
    lin("Feedback", -95.0, 95.0, 70.0, "%"),
    choice("Shape", LFO_SHAPES, 1.0),
    lin("Stereo", 0.0, 180.0, 90.0, "°"),
    lin("Mix", 0.0, 100.0, 50.0, "%"),
];

pub static FLANGER: Desc = Desc {
    id: "karvus.flanger",
    name: "Flanger",
    category: "Modulation",
    instrument: false,
    help: "A sweeping comb filter (jet plane). Negative feedback gives a hollower tone.",
    params: FLANGER_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Flanger::default()),
};

#[derive(Default)]
struct Flanger {
    line: [DelayLine; 2],
    fbk: [f32; 2],
    lfo: Lfo,
    fb: Smoother,
    pol: Smoother,
    mix: Smoother,
    sr: f32,
}

impl Dsp for Flanger {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, ..Default::default() };
        for l in self.line.iter_mut() {
            l.resize((0.02 * sr) as usize);
        }
        for s in [&mut self.fb, &mut self.pol, &mut self.mix] {
            s.reset(sr, 15.0);
        }
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        let delay = p[2] * 0.001 * sr;
        let depth = p[3] / 100.0;
        let shape = p[5].round() as usize;
        let stereo = p[6] / 360.0;
        let fb_t = p[4] / 100.0;
        let pol_t = if fb_t < 0.0 { -1.0 } else { 1.0 };
        let [ol, or] = output;
        for i in 0..ol.len() {
            let ph = self.lfo.advance(p[0], p[1].round() as usize, cx.transport, i, sr) as f32;
            let fb = self.fb.next(fb_t);
            let pol = self.pol.next(pol_t);
            let (dry, wet) = mod_mix(self.mix.next(p[7] / 100.0));
            let mut y = [0.0f32; 2];
            for c in 0..2 {
                let lfo = lfo_shape(shape, ph + if c == 1 { stereo } else { 0.0 }, self.lfo.random());
                let tau = (delay * (1.0 + 0.92 * depth * lfo)).max(2.0);
                y[c] = self.line[c].read(tau);
                let x = input[c][i];
                self.line[c].write(sane(x + fb * y[c]));
                self.fbk[c] = y[c];
            }
            ol[i] = input[0][i] * dry + y[0] * wet * pol;
            or[i] = input[1][i] * dry + y[1] * wet * pol;
        }
    }
}

// ---------------------------------------------------------------- phaser

pub const PHASER_STAGES: [usize; 5] = [2, 4, 6, 8, 12];

const PHASER_P: &[ParamDesc] = &[
    choice("Stages", &["2", "4", "6", "8", "12"], 1.0),
    log("Rate", 0.02, 8.0, 0.4, "Hz"),
    choice("Sync", SYNC_CHOICES, 0.0),
    log("Center", 50.0, 5000.0, 800.0, "Hz"),
    lin("Depth", 0.0, 100.0, 70.0, "%"),
    lin("Feedback", -95.0, 95.0, 40.0, "%"),
    choice("Shape", LFO_SHAPES, 0.0),
    lin("Stereo", 0.0, 180.0, 90.0, "°"),
    lin("Mix", 0.0, 100.0, 50.0, "%"),
];
pub const PH_STAGES: usize = 0;
pub const PH_CENTER: usize = 3;
pub const PH_FEEDBACK: usize = 5;
pub const PH_MIX: usize = 8;

/// Meters: the swept frequency of the left and right chains (Hz), for the panel.
pub const PH_METER_L: usize = 0;
pub const PH_METER_R: usize = 1;

pub static PHASER: Desc = Desc {
    id: "karvus.phaser",
    name: "Phaser",
    category: "Modulation",
    instrument: false,
    help: "Sweeping notches from a chain of allpass filters. More stages, more notches; feedback sharpens them.",
    params: PHASER_P,
    meters: 2,
    scope: 0,
    new: || Box::new(Phaser::default()),
};

/// Response of the phaser (dB) at `f` Hz with its chain at `fc` Hz: what the panel draws.
pub fn phaser_db(p: &[f32], f: f32, fc: f32, sr: f32) -> f32 {
    let n = PHASER_STAGES[(p[PH_STAGES].round() as usize).min(4)] as i32;
    let fb = p[PH_FEEDBACK] / 100.0;
    let pol = if fb < 0.0 { -1.0 } else { 1.0 };
    let (dry, wet) = mod_mix(p[PH_MIX] / 100.0);
    // first-order allpass phase: -2 atan(f / fc) in the bilinear (prewarped) domain
    let w = (std::f32::consts::PI * f / sr).tan() / (std::f32::consts::PI * fc / sr).tan();
    let phi = -2.0 * w.atan() * n as f32;
    let (ar, ai) = (phi.cos(), phi.sin());
    // H = A / (1 - fb A)
    let (dr, di) = (1.0 - fb * ar, -fb * ai);
    let d2 = dr * dr + di * di;
    let (hr, hi) = ((ar * dr + ai * di) / d2, (ai * dr - ar * di) / d2);
    let (yr, yi) = (dry + wet * pol * hr, wet * pol * hi);
    10.0 * (yr * yr + yi * yi).max(1e-12).log10()
}

#[derive(Default)]
struct Phaser {
    ap: [[Allpass1; 12]; 2],
    lfo: Lfo,
    fb: Smoother,
    pol: Smoother,
    mix: Smoother,
    fade: f32,
    stages: usize,
    sr: f32,
}

impl Dsp for Phaser {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, fade: 1.0, stages: 4, ..Default::default() };
        for s in [&mut self.fb, &mut self.pol, &mut self.mix] {
            s.reset(sr, 15.0);
        }
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        let want = PHASER_STAGES[(p[PH_STAGES].round() as usize).min(4)];
        let depth = p[4] / 100.0 * 3.0;
        let shape = p[6].round() as usize;
        let stereo = p[7] / 360.0;
        let fb_t = p[PH_FEEDBACK] / 100.0;
        let pol_t = if fb_t < 0.0 { -1.0 } else { 1.0 };
        let fade_step = 1.0 / (0.003 * sr);
        let [ol, or] = output;
        let mut fcs = [0.0f32; 2];
        for i in 0..ol.len() {
            // a stage-count change fades the wet out, switches, and fades back in
            if want != self.stages {
                self.fade -= fade_step;
                if self.fade <= 0.0 {
                    self.stages = want;
                    for ch in self.ap.iter_mut() {
                        *ch = Default::default();
                    }
                }
            } else if self.fade < 1.0 {
                self.fade = (self.fade + fade_step).min(1.0);
            }
            let ph = self.lfo.advance(p[1], p[2].round() as usize, cx.transport, i, sr) as f32;
            let fb = self.fb.next(fb_t);
            let pol = self.pol.next(pol_t);
            let (dry, wet) = mod_mix(self.mix.next(p[PH_MIX] / 100.0));
            let n = self.stages;
            for c in 0..2 {
                if i % 4 == 0 {
                    let lfo = lfo_shape(shape, ph + if c == 1 { stereo } else { 0.0 }, self.lfo.random());
                    let fc = p[PH_CENTER] * 2f32.powf(depth * lfo);
                    fcs[c] = fc;
                    for a in self.ap[c].iter_mut().take(n) {
                        a.set(fc, sr);
                    }
                }
                // y = g w + S for the whole chain (all stages share one coefficient), then
                // w = x + fb y solves to y = (g x + S) / (1 - fb g)
                let a = self.ap[c][0].coef();
                let mut g = 1.0f32;
                let mut s = 0.0f32;
                for st in self.ap[c].iter().take(n) {
                    s = a * s + st.state();
                    g *= a;
                }
                let x = input[c][i];
                let y = (g * x + s) / (1.0 - fb * g);
                let mut v = sane(x + fb * y);
                for st in self.ap[c].iter_mut().take(n) {
                    v = st.next(v);
                }
                let out = x * dry + v * wet * pol * self.fade + x * wet * (1.0 - self.fade);
                if c == 0 {
                    ol[i] = out;
                } else {
                    or[i] = out;
                }
            }
        }
        cx.shared.set_meter(PH_METER_L, fcs[0]);
        cx.shared.set_meter(PH_METER_R, fcs[1]);
    }
}

// ---------------------------------------------------------------- tremolo / auto-pan

macro_rules! orbit_params {
    ($phase:expr, $sync:expr) => {
        &[
            log("Rate", 0.01, 40.0, 4.0, "Hz"),
            choice("Sync", SYNC_CHOICES, $sync),
            choice("Shape", LFO_SHAPES, 0.0),
            lin("Sharpen", 0.0, 100.0, 0.0, "%"),
            lin("Amount", 0.0, 100.0, 70.0, "%"),
            lin("Phase", 0.0, 180.0, $phase, "°"),
        ]
    };
}

pub static TREMOLO: Desc = Desc {
    id: "karvus.tremolo",
    name: "Tremolo",
    category: "Modulation",
    instrument: false,
    help: "Pulses the volume. Square + a synced rate gives a trance gate; Phase 180° turns it into auto-pan.",
    params: orbit_params!(0.0, 3.0),
    meters: 1,
    scope: 0,
    new: || Box::new(Orbit::default()),
};

pub static AUTOPAN: Desc = Desc {
    id: "karvus.autopan",
    name: "Auto-pan",
    category: "Modulation",
    instrument: false,
    help: "Moves the sound between left and right. Phase 0° turns it into a tremolo.",
    params: orbit_params!(180.0, 4.0),
    meters: 1,
    scope: 0,
    new: || Box::new(Orbit::default()),
};

/// Meter: the LFO's current value (-1..1), for the panel.
pub const ORBIT_METER: usize = 0;

#[derive(Default)]
struct Orbit {
    lfo: Lfo,
    g: [Smoother; 2],
    sr: f32,
}

impl Dsp for Orbit {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, ..Default::default() };
        for g in self.g.iter_mut() {
            g.reset(sr, 1.0);
        }
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let shape = p[2].round() as usize;
        let sharp = p[3] / 100.0;
        let k = 1.0 + 12.0 * sharp;
        let amt = p[4] / 100.0;
        let phase = p[5] / 360.0;
        let [ol, or] = output;
        let mut last = 0.0;
        for i in 0..ol.len() {
            let ph = self.lfo.advance(p[0], p[1].round() as usize, cx.transport, i, self.sr) as f32;
            for c in 0..2 {
                let mut v = lfo_shape(shape, ph + if c == 1 { phase } else { 0.0 }, self.lfo.random());
                if sharp > 0.0 && shape != 5 {
                    v += ((k * v).tanh() / k.tanh() - v) * sharp;
                }
                if c == 0 {
                    last = v;
                }
                // each side swings between 1 and 1 - amount
                let g = self.g[c].next(1.0 - amt * 0.5 * (1.0 - v));
                if c == 0 {
                    ol[i] = input[0][i] * g;
                } else {
                    or[i] = input[1][i] * g;
                }
            }
        }
        cx.shared.set_meter(ORBIT_METER, last);
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine};

    #[test]
    fn phaser_notch_and_curve() {
        // two stages give a notch at the centre when dry and wet are equal
        let set = [("Stages", 0.0), ("Center", 1000.0), ("Depth", 0.0), ("Feedback", 0.0), ("Mix", 50.0)];
        let x = sine(1000.0, 0.5, 0.25, 48000);
        let y = render("karvus.phaser", &set, &x);
        let g = 20.0 * (rms(&y.channels[0][12000..]) / rms(&x.channels[0][12000..])).log10();
        assert!(g < -30.0, "notch {g}");
        // the drawn curve agrees, also with feedback
        let mut p: Vec<f32> = super::PHASER_P.iter().map(|d| d.default).collect();
        p[super::PH_STAGES] = 1.0;
        p[super::PH_FEEDBACK] = 60.0;
        p[4] = 0.0;
        for f in [300.0f32, 2500.0] {
            let x = sine(f, 0.5, 0.25, 48000);
            let y = render("karvus.phaser", &[("Stages", 1.0), ("Center", 800.0), ("Depth", 0.0), ("Feedback", 60.0)], &x);
            let heard = 20.0 * (rms(&y.channels[0][12000..]) / rms(&x.channels[0][12000..])).log10();
            let drawn = super::phaser_db(&p, f, 800.0, 48000.0);
            assert!((heard - drawn).abs() < 0.5, "{f} Hz: heard {heard:.2} drawn {drawn:.2}");
        }
    }

    #[test]
    fn tremolo_gates_on_the_beat() {
        // square, a quarter note at 120 bpm = 24000 samples: loud first half, quiet second
        let x = sine(440.0, 1.0, 0.5, 48000);
        let y = render("karvus.tremolo", &[("Shape", 4.0), ("Sync", 4.0), ("Amount", 100.0)], &x);
        let (a, b) = (rms(&y.channels[0][2000..10000]), rms(&y.channels[0][14000..22000]));
        assert!(a > 0.3 && b < 0.01, "on {a} off {b}");
        // auto-pan: the sides alternate
        let y = render("karvus.autopan", &[("Shape", 4.0), ("Sync", 4.0), ("Amount", 100.0)], &x);
        assert!(rms(&y.channels[0][2000..10000]) > 0.3 && rms(&y.channels[1][2000..10000]) < 0.01);
    }

    #[test]
    fn chorus_and_flanger_stay_sane() {
        let x = sine(330.0, 1.0, 0.5, 48000);
        for (id, set) in [("karvus.chorus", vec![("Mode", 1.0), ("Feedback", 80.0)]), ("karvus.flanger", vec![("Feedback", -95.0)]), ("karvus.chorus", vec![("Mix", 0.0)])] {
            let y = render(id, &set, &x);
            let r = rms(&y.channels[0][4800..]) / rms(&x.channels[0][4800..]);
            assert!(y.channels.iter().flat_map(|c| c.iter()).all(|v| v.is_finite()), "{id} finite");
            assert!(r > 0.2 && r < 4.0, "{id} {set:?} level {r}");
        }
        // mix 0 passes the input through untouched
        let y = render("karvus.chorus", &[("Mix", 0.0)], &x);
        assert!(y.channels[0].iter().zip(&x.channels[0]).all(|(a, b)| (a - b).abs() < 1e-5));
    }
}
