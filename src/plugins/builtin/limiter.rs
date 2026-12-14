//! Limiter: lookahead brickwall. The gain needed for each sample is held over the lookahead
//! window and smoothed by a running mean of the same length, so the gain is already down
//! when a peak reaches the output and nothing passes the ceiling.

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{lin, log, ParamDesc};
use crate::dsp::rt::{db_to_gain, ms_coef, peak, BoxMean, Delay, SlidingMin};
use crate::plugins::MidiEvent;

const P: &[ParamDesc] = &[lin("Input", 0.0, 24.0, 0.0, "dB"), lin("Ceiling", -24.0, 0.0, -0.3, "dB"), log("Release", 1.0, 1000.0, 60.0, "ms")];
const INPUT: usize = 0;
const CEILING: usize = 1;
const RELEASE: usize = 2;

pub const METER_GR: usize = 0;
pub const METER_OUT: usize = 1;

/// Lookahead, in ms (fixed: it is the device's latency).
const LOOKAHEAD_MS: f32 = 3.0;

pub static DESC: Desc = Desc {
    id: "karvus.limiter",
    name: "Limiter",
    category: "Mixing",
    instrument: false,
    help: "Keeps peaks under the ceiling (3 ms lookahead). Push Input to make things louder.",
    params: P,
    meters: 2,
    scope: 0,
    new: || Box::new(Limiter::default()),
};

#[derive(Default)]
struct Limiter {
    la: usize,
    delay: [Delay; 2],
    hold: SlidingMin,
    mean: BoxMean,
    g: f32,
    sr: f32,
}

impl Dsp for Limiter {
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.la = ((LOOKAHEAD_MS * 0.001 * sr) as usize).max(1);
        for d in self.delay.iter_mut() {
            d.resize(self.la);
        }
        self.hold.resize(self.la + 1);
        self.mean.resize(self.la + 1, 1.0);
        self.g = 1.0;
    }

    fn latency(&self, _p: &[f32]) -> usize {
        self.la
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let (ing, ceil) = (db_to_gain(p[INPUT]), db_to_gain(p[CEILING]));
        let rel = ms_coef(self.sr, p[RELEASE]);
        let [ol, or] = output;
        let mut min_g = 1.0f32;
        for i in 0..ol.len() {
            let (l, r) = (input[0][i] * ing, input[1][i] * ing);
            let pk = l.abs().max(r.abs());
            let need = if pk > ceil { ceil / pk } else { 1.0 };
            let held = self.hold.push(need);
            let smooth = self.mean.push(held);
            // release slowly upwards, but never above what the mean allows
            self.g = if smooth < self.g { smooth } else { smooth + (self.g - smooth) * rel };
            min_g = min_g.min(self.g);
            ol[i] = self.delay[0].push(l) * self.g;
            or[i] = self.delay[1].push(r) * self.g;
        }
        cx.shared.peak_meter(METER_GR, -crate::dsp::rt::gain_to_db(min_g));
        cx.shared.peak_meter(METER_OUT, peak(ol).max(peak(or)));
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, sine};
    use crate::audio::AudioBuf;

    #[test]
    fn ceiling_holds() {
        // a loud sine with sudden spikes, pushed 12 dB
        let mut x = sine(220.0, 1.0, 0.5, 48000);
        for k in 0..20 {
            let i = 2000 + k * 2300;
            x.channels[0][i] = 1.0;
            x.channels[1][i] = -1.0;
        }
        let y: AudioBuf = render("karvus.limiter", &[("Input", 12.0), ("Ceiling", -1.0)], &x);
        let ceil = 10f32.powf(-1.0 / 20.0);
        let pk = y.channels.iter().flat_map(|c| c.iter()).fold(0.0f32, |m, v| m.max(v.abs()));
        assert!(pk <= ceil * 1.0001, "peak {pk} over ceiling {ceil}");
        assert!(pk > ceil * 0.9, "still loud: {pk}");
    }
}
