//! Compressors with a character, after the classic kinds of hardware (our own designs, no
//! circuit models): Glue (a VCA bus compressor with stepped times and auto release), Opto
//! (one knob, slow programme-dependent release, a gentle knee), FET (fixed threshold you drive
//! into, very fast, ratios up to "all buttons" with some grit) and Vari-Mu (the ratio rises
//! with the level, slow and smooth, with warm even harmonics). They share the detector, the
//! smoothing and the saturation; each `Kind` maps its knobs onto them.

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{biquad_coeffs, choice, lin, log, ParamDesc};
use crate::dsp::rt::{db_to_gain, gain_to_db, ms_coef, peak, Biquad, DcBlock, Smoother};
use crate::plugins::MidiEvent;

/// Meters (as the Compressor's): gain reduction (dB, positive), input peak, output peak.
pub const METER_GR: usize = 0;
const METER_IN: usize = 1;
const METER_OUT: usize = 2;

const GLUE_P: &[ParamDesc] = &[
    lin("Threshold", -40.0, 0.0, -12.0, "dB"),
    choice("Ratio", &["2:1", "4:1", "10:1"], 0.0),
    choice("Attack", &["0.1 ms", "0.3 ms", "1 ms", "3 ms", "10 ms", "30 ms"], 3.0),
    choice("Release", &["0.1 s", "0.2 s", "0.4 s", "0.8 s", "1.2 s", "Auto"], 5.0),
    lin("Makeup", 0.0, 24.0, 0.0, "dB"),
    log("Detector HPF", 10.0, 500.0, 10.0, "Hz"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
];
const OPTO_P: &[ParamDesc] = &[
    lin("Peak reduction", 0.0, 100.0, 40.0, ""),
    lin("Gain", 0.0, 40.0, 0.0, "dB"),
    choice("Mode", &["Compress", "Limit"], 0.0),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
];
const FET_P: &[ParamDesc] = &[
    lin("Input", 0.0, 48.0, 18.0, "dB"),
    lin("Output", -36.0, 12.0, -12.0, "dB"),
    lin("Attack", 1.0, 7.0, 3.0, ""),
    lin("Release", 1.0, 7.0, 5.0, ""),
    choice("Ratio", &["4:1", "8:1", "12:1", "20:1", "All"], 0.0),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
];
const VARIMU_P: &[ParamDesc] = &[
    lin("Threshold", -40.0, 0.0, -18.0, "dB"),
    lin("Gain", 0.0, 24.0, 0.0, "dB"),
    choice("Attack", &["Slow", "Medium", "Fast"], 1.0),
    choice("Recovery", &["0.3 s", "0.6 s", "1.2 s", "2 s", "Auto"], 4.0),
    lin("Warmth", 0.0, 100.0, 30.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
];

pub static GLUE: Desc = Desc {
    id: "karvus.glue",
    name: "Glue Compressor",
    category: "Mixing",
    instrument: false,
    help: "A bus compressor: stepped attack and release (Auto follows the music), a soft knee. Pulls a mix or a drum bus together.",
    params: GLUE_P,
    meters: 3,
    scope: 0,
    new: || Box::new(CharComp::new(Kind::Glue)),
};
pub static OPTO: Desc = Desc {
    id: "karvus.opto",
    name: "Opto Compressor",
    category: "Mixing",
    instrument: false,
    help: "One knob: Peak reduction. Slow, smooth and musical, with a release that lets go fast at first and then slowly. Vocals and bass.",
    params: OPTO_P,
    meters: 3,
    scope: 0,
    new: || Box::new(CharComp::new(Kind::Opto)),
};
pub static FET: Desc = Desc {
    id: "karvus.fet",
    name: "FET Compressor",
    category: "Mixing",
    instrument: false,
    help: "Drive the Input into a fixed threshold. Very fast (Attack and Release: 7 is fastest), ratios up to All, where everything pumps and bites. Drums and aggressive vocals.",
    params: FET_P,
    meters: 3,
    scope: 0,
    new: || Box::new(CharComp::new(Kind::Fet)),
};
pub static VARIMU: Desc = Desc {
    id: "karvus.varimu",
    name: "Vari-Mu Compressor",
    category: "Mixing",
    instrument: false,
    help: "The harder it is pushed, the higher the ratio: gentle on quiet parts, firm on peaks, with warm tube-like harmonics. Mix bus and mastering.",
    params: VARIMU_P,
    meters: 3,
    scope: 0,
    new: || Box::new(CharComp::new(Kind::VariMu)),
};

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Glue,
    Opto,
    Fet,
    VariMu,
}

/// Static gain change (dB, ≤ 0) above `thr` at `ratio` with a soft `knee`.
fn curve(x: f32, thr: f32, ratio: f32, knee: f32) -> f32 {
    super::comp::curve_db(x, thr, ratio, knee)
}

/// Soft saturation: `even` adds second harmonic (tube), `odd` rounds the peaks (FET).
fn saturate(x: f32, even: f32, odd: f32) -> f32 {
    let y = x + even * 0.25 * x * x;
    if odd > 0.0 { y + odd * ((y * 1.5).tanh() / 1.5 - y) } else { y }
}

struct CharComp {
    kind: Kind,
    sr: f32,
    /// Smoothed gain change (dB, ≤ 0).
    gr: f32,
    /// Slow memory of the reduction (auto / programme-dependent release).
    slow: f32,
    ms: f32,
    hp: [Biquad; 2],
    hp_f: f32,
    dc: [DcBlock; 2],
    gain: Smoother,
}

impl CharComp {
    fn new(kind: Kind) -> Self {
        Self { kind, sr: 48000.0, gr: 0.0, slow: 0.0, ms: 0.0, hp: Default::default(), hp_f: -1.0, dc: Default::default(), gain: Smoother::default() }
    }
}

/// What a kind's knobs ask of the shared engine, per block.
struct Setup {
    /// Gain before the detector and the compressor (FET's Input).
    drive: f32,
    thr: f32,
    ratio: f32,
    knee: f32,
    attack_ms: f32,
    /// None: programme dependent (auto).
    release_ms: Option<f32>,
    /// The ratio grows with the level (Vari-Mu).
    vari: bool,
    rms: bool,
    makeup_db: f32,
    even: f32,
    odd: f32,
    mix: f32,
}

impl CharComp {
    fn setup(&self, p: &[f32]) -> Setup {
        match self.kind {
            Kind::Glue => Setup {
                drive: 1.0,
                thr: p[0],
                ratio: [2.0, 4.0, 10.0][(p[1].round() as usize).min(2)],
                knee: 4.0,
                attack_ms: [0.1, 0.3, 1.0, 3.0, 10.0, 30.0][(p[2].round() as usize).min(5)],
                release_ms: [Some(100.0), Some(200.0), Some(400.0), Some(800.0), Some(1200.0), None][(p[3].round() as usize).min(5)],
                vari: false,
                rms: true,
                makeup_db: p[4],
                even: 0.0,
                odd: 0.0,
                mix: p[6] / 100.0,
            },
            Kind::Opto => {
                let limit = p[2] > 0.5;
                Setup {
                    drive: 1.0,
                    thr: -p[0] * 0.4,
                    ratio: if limit { 10.0 } else { 3.0 },
                    knee: if limit { 6.0 } else { 12.0 },
                    attack_ms: 10.0,
                    release_ms: None,
                    vari: false,
                    rms: true,
                    makeup_db: p[1],
                    even: 0.05,
                    odd: 0.0,
                    mix: p[3] / 100.0,
                }
            }
            Kind::Fet => {
                let all = p[4] > 3.5;
                // knob 1 slowest, 7 fastest
                let a = (p[2].clamp(1.0, 7.0) - 1.0) / 6.0;
                let r = (p[3].clamp(1.0, 7.0) - 1.0) / 6.0;
                Setup {
                    drive: db_to_gain(p[0]),
                    thr: -18.0,
                    ratio: if all { 30.0 } else { [4.0, 8.0, 12.0, 20.0][(p[4].round() as usize).min(3)] },
                    knee: if all { 0.0 } else { 2.0 },
                    attack_ms: 0.8 * (0.02f32 / 0.8).powf(a),
                    release_ms: Some(1100.0 * (50.0f32 / 1100.0).powf(r)),
                    vari: false,
                    rms: false,
                    makeup_db: p[1],
                    even: 0.0,
                    odd: if all { 0.6 } else { 0.25 },
                    mix: p[5] / 100.0,
                }
            }
            Kind::VariMu => Setup {
                drive: 1.0,
                thr: p[0],
                ratio: 1.5,
                knee: 10.0,
                attack_ms: [70.0, 25.0, 8.0][(p[2].round() as usize).min(2)],
                release_ms: [Some(300.0), Some(600.0), Some(1200.0), Some(2000.0), None][(p[3].round() as usize).min(4)],
                vari: true,
                rms: true,
                makeup_db: p[1],
                even: p[4] / 100.0 * 0.6,
                odd: p[4] / 100.0 * 0.15,
                mix: p[5] / 100.0,
            },
        }
    }
}

impl Dsp for CharComp {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, ..Self::new(self.kind) };
        self.gain.reset(sr, 20.0);
        for d in self.dc.iter_mut() {
            d.reset(sr);
        }
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let s = self.setup(cx.p);
        let sr = self.sr;
        if self.kind == Kind::Glue {
            let f = cx.p[5];
            if f != self.hp_f {
                self.hp_f = f;
                let c = biquad_coeffs(1, f, 0.707, 0.0, sr);
                for h in self.hp.iter_mut() {
                    h.c = c;
                }
            }
        }
        let hpf = self.kind == Kind::Glue && self.hp_f > 10.5;
        let att = ms_coef(sr, s.attack_ms);
        let rms_c = ms_coef(sr, 5.0);
        // the slow memory: a second or so
        let slow_c = ms_coef(sr, 900.0);
        let out_gain = db_to_gain(s.makeup_db);
        let [ol, or] = output;
        let mut max_gr = 0.0f32;
        for i in 0..ol.len() {
            let (l, r) = (input[0][i] * s.drive, input[1][i] * s.drive);
            let (kl, kr) = match cx.key {
                Some(k) => (k[0][i] * s.drive, k[1][i] * s.drive),
                None => (l, r),
            };
            let (dl, dr) = if hpf { (self.hp[0].next(kl), self.hp[1].next(kr)) } else { (kl, kr) };
            let lvl = dl.abs().max(dr.abs());
            let det = if s.rms {
                self.ms = lvl * lvl + (self.ms - lvl * lvl) * rms_c;
                (self.ms * 2.0).sqrt()
            } else {
                lvl
            };
            let x = gain_to_db(det);
            let ratio = if s.vari { (s.ratio + (x - s.thr).max(0.0) / 3.0).min(20.0) } else { s.ratio };
            let target = curve(x, s.thr, ratio, s.knee);
            self.slow = self.gr + (self.slow - self.gr) * slow_c;
            let a = if target < self.gr {
                att
            } else {
                let ms = match s.release_ms {
                    Some(ms) => ms,
                    // programme dependent: quick after a short hit, slow after a long squeeze
                    None => {
                        let held = (-self.slow / 6.0).clamp(0.0, 1.0);
                        if self.kind == Kind::Opto {
                            // the cell lets go of the first part fast, then slowly
                            if self.gr < self.slow * 0.5 { 60.0 } else { 600.0 + 2400.0 * held }
                        } else {
                            100.0 + 1100.0 * held
                        }
                    }
                };
                ms_coef(sr, ms)
            };
            self.gr = target + (self.gr - target) * a;
            max_gr = max_gr.max(-self.gr);
            let g = db_to_gain(self.gr) * self.gain.next(out_gain);
            let (mut yl, mut yr) = (l * g, r * g);
            if s.even > 0.0 || s.odd > 0.0 {
                yl = self.dc[0].next(saturate(yl, s.even, s.odd));
                yr = self.dc[1].next(saturate(yr, s.even, s.odd));
            }
            // the dry side is the signal as it came in (before FET's input gain)
            ol[i] = input[0][i] * (1.0 - s.mix) + yl * s.mix;
            or[i] = input[1][i] * (1.0 - s.mix) + yr * s.mix;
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

    fn gain_db(id: &str, set: &[(&str, f32)], amp: f32) -> f32 {
        let x = sine(220.0, 3.0, amp, 48000);
        let y = render(id, set, &x);
        let n = x.channels[0].len();
        20.0 * (rms(&y.channels[0][n - 24000..]) / rms(&x.channels[0][n - 24000..])).log10()
    }

    #[test]
    fn characters_compress() {
        // each turns a loud tone down, a quiet one much less (FET: its fixed output trim)
        for (id, set) in [
            ("karvus.glue", vec![("Threshold", -24.0), ("Ratio", 1.0)]),
            ("karvus.opto", vec![("Peak reduction", 70.0)]),
            ("karvus.varimu", vec![("Threshold", -24.0)]),
        ] {
            let loud = gain_db(id, &set, 0.7);
            let quiet = gain_db(id, &set, 0.01);
            assert!(loud < -4.0, "{id}: loud {loud}");
            assert!(quiet > -1.0, "{id}: quiet {quiet}");
        }
        // FET: more Input, more reduction (output trim fixed at 0)
        let soft = gain_db("karvus.fet", &[("Input", 6.0), ("Output", 0.0)], 0.1);
        let hard = gain_db("karvus.fet", &[("Input", 36.0), ("Output", 0.0)], 0.1);
        assert!(hard - 36.0 < soft - 6.0 - 6.0, "soft {soft} hard {hard}");
        // Vari-Mu's ratio rises: 12 dB more in gives much less than 12 dB more out
        let a = gain_db("karvus.varimu", &[("Threshold", -30.0), ("Warmth", 0.0)], 0.1);
        let b = gain_db("karvus.varimu", &[("Threshold", -30.0), ("Warmth", 0.0)], 0.4);
        assert!(b < a - 6.0, "{a} {b}");
        // Mix 0 is the dry signal
        assert!(gain_db("karvus.glue", &[("Threshold", -30.0), ("Mix", 0.0)], 0.7).abs() < 0.05);
    }

    #[test]
    fn opto_lets_go_slowly() {
        // a loud burst then quiet: Opto still holds some reduction 300 ms later; Glue at 0.1 s doesn't
        let sr = 48000;
        let mut x = sine(220.0, 2.0, 0.8, sr);
        for c in x.channels.iter_mut() {
            for v in c[sr as usize..].iter_mut() {
                *v *= 0.05;
            }
        }
        let held = |id: &str, set: &[(&str, f32)]| {
            let y = render(id, set, &x);
            let at = sr as usize + 14400;
            rms(&y.channels[0][at..at + 2400]) / rms(&x.channels[0][at..at + 2400])
        };
        let opto = held("karvus.opto", &[("Peak reduction", 90.0)]);
        let glue = held("karvus.glue", &[("Threshold", -36.0), ("Release", 0.0)]);
        assert!(opto < 0.9 && glue > opto, "opto {opto} glue {glue}");
    }
}
