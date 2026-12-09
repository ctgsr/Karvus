//! Compressor: feed-forward, stereo-linked, soft knee, peak or RMS detection, a high-pass on
//! the detector (so bass doesn't pump everything), auto makeup and dry/wet.

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{biquad_coeffs, choice, lin, log, toggle, ParamDesc};
use crate::dsp::rt::{db_to_gain, gain_to_db, ms_coef, peak, Biquad, Smoother};
use crate::plugins::MidiEvent;

const P: &[ParamDesc] = &[
    lin("Threshold", -60.0, 0.0, -18.0, "dB"),
    log("Ratio", 1.0, 20.0, 4.0, ":1"),
    lin("Knee", 0.0, 24.0, 6.0, "dB"),
    log("Attack", 0.1, 200.0, 10.0, "ms"),
    log("Release", 5.0, 2000.0, 120.0, "ms"),
    lin("Makeup", 0.0, 24.0, 0.0, "dB"),
    toggle("Auto makeup", false),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    choice("Detector", &["Peak", "RMS"], 0.0),
    log("Detector HPF", 10.0, 500.0, 10.0, "Hz"),
];
pub const THRESHOLD: usize = 0;
pub const RATIO: usize = 1;
pub const KNEE: usize = 2;
const ATTACK: usize = 3;
const RELEASE: usize = 4;
const MAKEUP: usize = 5;
const AUTO: usize = 6;
const MIX: usize = 7;
const DETECTOR: usize = 8;
const HPF: usize = 9;

/// Meters: gain reduction (dB, positive), input peak, output peak.
pub const METER_GR: usize = 0;
pub const METER_IN: usize = 1;
pub const METER_OUT: usize = 2;

pub static DESC: Desc = Desc {
    id: "karvus.compressor",
    name: "Compressor",
    category: "Mixing",
    instrument: false,
    help: "Turns down what goes over the threshold. The graph shows the curve and where the signal sits; the orange meter is gain reduction.",
    params: P,
    meters: 3,
    scope: 0,
    new: || Box::new(Comp::default()),
};

/// Gain change (dB, <= 0) for an input level `x` dB: the static curve.
pub fn curve_db(x: f32, thr: f32, ratio: f32, knee: f32) -> f32 {
    let over = x - thr;
    let slope = 1.0 / ratio.max(1.0) - 1.0;
    if knee > 0.0 && 2.0 * over.abs() <= knee {
        slope * (over + knee / 2.0).powi(2) / (2.0 * knee)
    } else if over > 0.0 {
        slope * over
    } else {
        0.0
    }
}

/// Makeup that puts a 0 dB input back at about half its reduction.
pub fn auto_makeup(thr: f32, ratio: f32, knee: f32) -> f32 {
    -curve_db(0.0, thr, ratio, knee) * 0.5
}

#[derive(Default)]
struct Comp {
    hp: [Biquad; 2],
    hp_f: f32,
    gr_db: f32,
    ms: f32,
    makeup: Smoother,
    sr: f32,
}

impl Dsp for Comp {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, hp_f: -1.0, ..Default::default() };
        self.makeup.reset(sr, 20.0);
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        if p[HPF] != self.hp_f {
            self.hp_f = p[HPF];
            let c = biquad_coeffs(1, p[HPF], 0.707, 0.0, self.sr);
            for h in self.hp.iter_mut() {
                h.c = c;
            }
        }
        let (thr, ratio, knee) = (p[THRESHOLD], p[RATIO], p[KNEE]);
        let (att, rel) = (ms_coef(self.sr, p[ATTACK]), ms_coef(self.sr, p[RELEASE]));
        let rms_c = ms_coef(self.sr, 10.0);
        let rms = p[DETECTOR] > 0.5;
        let hpf_on = p[HPF] > 10.5;
        let mk = db_to_gain(p[MAKEUP] + if p[AUTO] > 0.5 { auto_makeup(thr, ratio, knee) } else { 0.0 });
        let wet = p[MIX] / 100.0;
        let [ol, or] = output;
        let mut max_gr = 0.0f32;
        for i in 0..ol.len() {
            let (l, r) = (input[0][i], input[1][i]);
            // the detector hears the sidechain when one is routed
            let (kl, kr) = match cx.key {
                Some(k) => (k[0][i], k[1][i]),
                None => (l, r),
            };
            let (dl, dr) = if hpf_on { (self.hp[0].next(kl), self.hp[1].next(kr)) } else { (kl, kr) };
            let lvl = dl.abs().max(dr.abs());
            let det = if rms {
                self.ms = lvl * lvl + (self.ms - lvl * lvl) * rms_c;
                self.ms.sqrt()
            } else {
                lvl
            };
            let target = curve_db(gain_to_db(det), thr, ratio, knee);
            // attack when reducing more, release when letting go
            let a = if target < self.gr_db { att } else { rel };
            self.gr_db = target + (self.gr_db - target) * a;
            max_gr = max_gr.max(-self.gr_db);
            let g = db_to_gain(self.gr_db) * self.makeup.next(mk);
            ol[i] = l * (1.0 - wet) + l * g * wet;
            or[i] = r * (1.0 - wet) + r * g * wet;
        }
        let sh = cx.shared;
        sh.peak_meter(METER_GR, max_gr);
        sh.peak_meter(METER_IN, peak(input[0]).max(peak(input[1])));
        sh.peak_meter(METER_OUT, peak(ol).max(peak(or)));
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine};

    #[test]
    fn static_reduction() {
        // a steady sine 12 dB over the threshold at 4:1 comes out 9 dB down
        let x = sine(1000.0, 1.0, 0.5, 48000); // peak -6 dBFS
        let y = render("karvus.compressor", &[("Threshold", -18.0), ("Ratio", 4.0), ("Knee", 0.0), ("Attack", 1.0), ("Release", 50.0)], &x);
        let g = 20.0 * (rms(&y.channels[0][24000..]) / rms(&x.channels[0][24000..])).log10();
        assert!((g + 9.0).abs() < 0.6, "gain reduction {g}");
        // below the threshold nothing happens
        let x = sine(1000.0, 0.5, 0.05, 48000); // -26 dBFS
        let y = render("karvus.compressor", &[("Threshold", -18.0), ("Knee", 0.0)], &x);
        assert!((rms(&y.channels[0][12000..]) / rms(&x.channels[0][12000..]) - 1.0).abs() < 1e-3);
        assert!((super::curve_db(-6.0, -18.0, 4.0, 0.0) + 9.0).abs() < 1e-4);
    }
}
