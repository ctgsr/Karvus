//! Gate: closes below the threshold, with hysteresis, attack / hold / release and a range
//! (how far it closes).

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{lin, log, ParamDesc};
use crate::dsp::rt::{db_to_gain, gain_to_db, ms_coef, peak};
use crate::plugins::MidiEvent;

const P: &[ParamDesc] = &[
    lin("Threshold", -80.0, 0.0, -40.0, "dB"),
    lin("Hysteresis", 0.0, 12.0, 4.0, "dB"),
    log("Attack", 0.05, 50.0, 0.5, "ms"),
    lin("Hold", 0.0, 500.0, 30.0, "ms"),
    log("Release", 5.0, 2000.0, 100.0, "ms"),
    lin("Range", -80.0, 0.0, -80.0, "dB"),
];
const THRESHOLD: usize = 0;
const HYST: usize = 1;
const ATTACK: usize = 2;
const HOLD: usize = 3;
const RELEASE: usize = 4;
const RANGE: usize = 5;

/// Meters: gate gain (0..1), input peak.
pub const METER_GAIN: usize = 0;
pub const METER_IN: usize = 1;

pub static DESC: Desc = Desc {
    id: "karvus.gate",
    name: "Gate",
    category: "Mixing",
    instrument: false,
    help: "Silences the signal between notes: opens above the threshold, closes once it falls below threshold minus hysteresis.",
    params: P,
    meters: 2,
    scope: 0,
    new: || Box::new(Gate::default()),
};

#[derive(Default)]
struct Gate {
    open: bool,
    hold_left: usize,
    g: f32,
    sr: f32,
}

impl Dsp for Gate {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, ..Default::default() };
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let (open_db, close_db) = (p[THRESHOLD], p[THRESHOLD] - p[HYST]);
        let (att, rel) = (ms_coef(self.sr, p[ATTACK]), ms_coef(self.sr, p[RELEASE]));
        let hold = (p[HOLD] * 0.001 * self.sr) as usize;
        let floor = db_to_gain(p[RANGE]);
        let [ol, or] = output;
        for i in 0..ol.len() {
            let (l, r) = (input[0][i], input[1][i]);
            let lvl = match cx.key {
                Some(k) => gain_to_db(k[0][i].abs().max(k[1][i].abs())),
                None => gain_to_db(l.abs().max(r.abs())),
            };
            if lvl >= open_db {
                self.open = true;
                self.hold_left = hold;
            } else if lvl < close_db {
                if self.hold_left > 0 {
                    self.hold_left -= 1;
                } else {
                    self.open = false;
                }
            }
            let target = if self.open { 1.0 } else { 0.0 };
            let a = if target > self.g { att } else { rel };
            self.g = target + (self.g - target) * a;
            let g = floor + (1.0 - floor) * self.g;
            ol[i] = l * g;
            or[i] = r * g;
        }
        cx.shared.set_meter(METER_GAIN, self.g);
        cx.shared.peak_meter(METER_IN, peak(input[0]).max(peak(input[1])));
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine};

    #[test]
    fn closes_on_quiet_parts() {
        // loud half second, then a quiet one
        let mut x = sine(440.0, 1.0, 0.5, 48000);
        for v in x.channels.iter_mut().flat_map(|c| c[24000..].iter_mut()) {
            *v *= 0.001; // -66 dB
        }
        let y = render("karvus.gate", &[("Threshold", -30.0), ("Release", 10.0), ("Hold", 5.0)], &x);
        assert!((rms(&y.channels[0][4000..20000]) / rms(&x.channels[0][4000..20000]) - 1.0).abs() < 0.01, "open on the loud part");
        assert!(rms(&y.channels[0][36000..]) < rms(&x.channels[0][36000..]) * 0.01, "closed on the quiet part");
    }
}
