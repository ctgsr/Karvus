//! Utility: gain, pan, stereo width, mono, phase invert, channel swap, DC filter.

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{lin, toggle, ParamDesc};
use crate::dsp::rt::{db_to_gain, peak, DcBlock, Smoother};
use crate::plugins::MidiEvent;

const P: &[ParamDesc] = &[
    lin("Gain", -60.0, 24.0, 0.0, "dB"),
    lin("Pan", -1.0, 1.0, 0.0, ""),
    lin("Width", 0.0, 2.0, 1.0, ""),
    toggle("Mono", false),
    toggle("Invert L", false),
    toggle("Invert R", false),
    toggle("Swap L/R", false),
    toggle("DC filter", false),
];
const GAIN: usize = 0;
const PAN: usize = 1;
const WIDTH: usize = 2;
const MONO: usize = 3;
const INV_L: usize = 4;
const INV_R: usize = 5;
const SWAP: usize = 6;
const DC: usize = 7;

/// Output peak meters (left, right).
pub const METER_L: usize = 0;
pub const METER_R: usize = 1;

pub static DESC: Desc = Desc {
    id: "karvus.utility",
    name: "Utility",
    category: "Mixing",
    instrument: false,
    help: "Gain, pan, stereo width, mono, phase invert and channel swap.",
    params: P,
    meters: 2,
    scope: 0,
    new: || Box::new(Utility::default()),
};

#[derive(Default)]
struct Utility {
    gl: Smoother,
    gr: Smoother,
    width: Smoother,
    dc: [DcBlock; 2],
}

impl Dsp for Utility {
    fn reset(&mut self, sr: f32) {
        self.gl.reset(sr, 20.0);
        self.gr.reset(sr, 20.0);
        self.width.reset(sr, 20.0);
        for d in self.dc.iter_mut() {
            d.reset(sr);
        }
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let g = db_to_gain(p[GAIN]);
        // constant-power pan law, normalised so centre is unity
        let a = (p[PAN] + 1.0) * std::f32::consts::FRAC_PI_4;
        let (pl, pr) = (a.cos() * std::f32::consts::SQRT_2, a.sin() * std::f32::consts::SQRT_2);
        let (tl, tr) = (g * pl.min(1.0) * if p[INV_L] > 0.5 { -1.0 } else { 1.0 }, g * pr.min(1.0) * if p[INV_R] > 0.5 { -1.0 } else { 1.0 });
        let width = if p[MONO] > 0.5 { 0.0 } else { p[WIDTH] };
        let (swap, dc) = (p[SWAP] > 0.5, p[DC] > 0.5);
        let [ol, or] = output;
        for i in 0..ol.len() {
            let (mut l, mut r) = (input[0][i], input[1][i]);
            if swap {
                std::mem::swap(&mut l, &mut r);
            }
            if dc {
                l = self.dc[0].next(l);
                r = self.dc[1].next(r);
            }
            let w = self.width.next(width);
            let (m, s) = ((l + r) * 0.5, (l - r) * 0.5 * w);
            ol[i] = (m + s) * self.gl.next(tl);
            or[i] = (m - s) * self.gr.next(tr);
        }
        cx.shared.peak_meter(METER_L, peak(ol));
        cx.shared.peak_meter(METER_R, peak(or));
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine};

    #[test]
    fn gain_pan_mono() {
        let x = sine(440.0, 0.5, 0.5, 48000);
        let y = render("karvus.utility", &[("Gain", -6.0)], &x);
        let r = rms(&y.channels[0][4800..]) / rms(&x.channels[0][4800..]);
        assert!((r - 0.501).abs() < 0.01, "-6 dB gives {r}");
        let y = render("karvus.utility", &[("Pan", 1.0)], &x);
        assert!(rms(&y.channels[0][4800..]) < 1e-4, "hard right leaves the left silent");
        assert!((rms(&y.channels[1][4800..]) / rms(&x.channels[1][4800..]) - 1.0).abs() < 0.01, "right stays at unity");
        // a side-only signal vanishes in mono
        let mut s = x.clone();
        for v in s.channels[1].iter_mut() {
            *v = -*v;
        }
        let y = render("karvus.utility", &[("Mono", 1.0)], &s);
        assert!(rms(&y.channels[0][4800..]) < 1e-4);
    }
}
