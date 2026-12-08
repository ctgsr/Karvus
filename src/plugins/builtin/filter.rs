//! Filter: state-variable low / high / band pass, notch and peak (12 or 24 dB/oct), with drive
//! and cutoff modulation from a tempo-syncable LFO or an envelope follower.

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{choice, lin, log, ParamDesc};
use crate::dsp::rt::{db_to_gain, EnvFollower, Lfo, Svf, LFO_SHAPES, SYNC_CHOICES};
use crate::plugins::MidiEvent;

pub const TYPES: &[&str] = &["Low pass 12", "Low pass 24", "High pass 12", "High pass 24", "Band pass", "Notch", "Peak"];

const P: &[ParamDesc] = &[
    choice("Type", TYPES, 1.0),
    log("Cutoff", 20.0, 20000.0, 2000.0, "Hz"),
    lin("Resonance", 0.0, 1.0, 0.2, ""),
    lin("Drive", 0.0, 24.0, 0.0, "dB"),
    choice("Modulation", &["Off", "LFO", "Envelope"], 0.0),
    lin("Mod amount", -6.0, 6.0, 2.0, "oct"),
    choice("LFO shape", LFO_SHAPES, 0.0),
    choice("LFO sync", SYNC_CHOICES, 4.0),
    log("LFO rate", 0.05, 30.0, 1.0, "Hz"),
    log("Env attack", 0.1, 200.0, 5.0, "ms"),
    log("Env release", 5.0, 2000.0, 150.0, "ms"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
];
pub const TYPE: usize = 0;
pub const CUTOFF: usize = 1;
pub const RES: usize = 2;
const DRIVE: usize = 3;
const MOD: usize = 4;
const AMOUNT: usize = 5;
const SHAPE: usize = 6;
const SYNC: usize = 7;
const RATE: usize = 8;
const ENV_A: usize = 9;
const ENV_R: usize = 10;
const MIX: usize = 11;

/// Meter: the cutoff actually used (Hz), for the panel.
pub const METER_CUTOFF: usize = 0;

pub static DESC: Desc = Desc {
    id: "karvus.filter",
    name: "Filter",
    category: "Mixing",
    instrument: false,
    help: "Resonant filter. Modulation moves the cutoff by up to ±6 octaves from an LFO (free or tempo-synced) or from the input's loudness.",
    params: P,
    meters: 1,
    scope: 0,
    new: || Box::new(Filter::default()),
};

/// Cutoff update interval, in samples (coefficients are cheap but not free).
const CTRL: usize = 16;

#[derive(Default)]
struct Filter {
    f: [[Svf; 2]; 2],
    lfo: Lfo,
    env: EnvFollower,
}

#[inline]
fn soft_clip(x: f32) -> f32 {
    x / (1.0 + x.abs())
}

impl Dsp for Filter {
    fn reset(&mut self, _sr: f32) {
        *self = Self::default();
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = cx.sr;
        let ty = p[TYPE].round() as usize;
        let stages = if ty == 1 || ty == 3 { 2 } else { 1 };
        // a 24 dB cascade resonates on its second stage only
        let res = p[RES];
        let drive = db_to_gain(p[DRIVE]);
        let mode = p[MOD].round() as usize;
        let (shape, sync) = (p[SHAPE].round() as usize, p[SYNC].round() as usize);
        self.env.set(sr, p[ENV_A], p[ENV_R]);
        let wet = p[MIX] / 100.0;
        let peak_gain = 1.0 + 3.0 * res;
        let [ol, or] = output;
        let mut fc = p[CUTOFF];
        for i in 0..ol.len() {
            let (l, r) = (input[0][i], input[1][i]);
            let m = match mode {
                1 => self.lfo.next(shape, p[RATE], sync, cx.transport, i, sr),
                2 => (self.env.next(l.abs().max(r.abs())) * 4.0).min(1.0),
                _ => 0.0,
            };
            if i % CTRL == 0 {
                fc = (p[CUTOFF] * 2f32.powf(m * p[AMOUNT])).clamp(20.0, sr * 0.45);
                for ch in self.f.iter_mut() {
                    ch[0].set(fc, if stages == 2 { 0.0 } else { res }, sr);
                    ch[1].set(fc, res, sr);
                }
            }
            let mut x = [l, r];
            for (c, xc) in x.iter_mut().enumerate() {
                let mut v = if drive > 1.0 { soft_clip(*xc * drive) } else { *xc };
                for s in 0..stages {
                    let o = self.f[c][s + if stages == 1 { 1 } else { 0 }].next(v);
                    v = match ty {
                        0 | 1 => o.lp,
                        2 | 3 => o.hp,
                        4 => o.bp,
                        5 => o.lp + o.hp,
                        _ => v + o.bp * (peak_gain - 1.0),
                    };
                }
                *xc = v;
            }
            ol[i] = l * (1.0 - wet) + x[0] * wet;
            or[i] = r * (1.0 - wet) + x[1] * wet;
        }
        cx.shared.set_meter(METER_CUTOFF, fc);
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine};

    fn gain(hz: f32, set: &[(&str, f32)]) -> f32 {
        let x = sine(hz, 0.5, 0.25, 48000);
        let y = render("karvus.filter", set, &x);
        20.0 * (rms(&y.channels[0][12000..]) / rms(&x.channels[0][12000..])).log10()
    }

    #[test]
    fn low_and_high_pass() {
        let lp = [("Type", 1.0), ("Cutoff", 1000.0), ("Resonance", 0.0)];
        assert!(gain(100.0, &lp).abs() < 0.5, "passband");
        assert!(gain(4000.0, &lp) < -40.0, "24 dB/oct two octaves up: {}", gain(4000.0, &lp));
        let hp = [("Type", 2.0), ("Cutoff", 1000.0), ("Resonance", 0.0)];
        assert!(gain(250.0, &hp) < -18.0, "12 dB/oct hp: {}", gain(250.0, &hp));
        assert!(gain(8000.0, &hp).abs() < 0.5);
    }
}
