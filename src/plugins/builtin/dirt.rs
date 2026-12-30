//! Saturation: Tube, Console, Saturator, Three-Stage Drive and Multiband Drive.

use super::each::{effect, Fx};
use super::shapes::{curve, makeup, Tilt, CURVES};
use super::Cx;
use crate::dsp::effects::{biquad_coeffs, choice, lin, log, toggle, ParamDesc};
use crate::dsp::rt::split::Split;
use crate::dsp::rt::{db_to_gain, ms_coef, saturate, Biquad, DcBlock, EnvFollower, Oversampler};

// ---------------------------------------------------------------- tube

const TUBE_P: &[ParamDesc] = &[
    lin("Drive", 0.0, 40.0, 12.0, "dB"),
    choice("Stages", &["One", "Two"], 0.0),
    lin("Bias", -100.0, 100.0, 20.0, "%"),
    lin("Sag", 0.0, 100.0, 20.0, "%"),
    lin("Tone", -100.0, 100.0, 0.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(TUBE: Tube, TUBE_P, "karvus.tube", "Tube", "Drive", 0, "A preamp tube, or two in a row. Bias moves the point it works at: away from the middle it adds the warm even harmonics, far away it chokes one half of the wave. Sag lets the supply give in, so loud notes bloom after the hit.");

/// A triode: gives in early where the grid draws current, later where it shuts off.
#[inline]
fn triode(x: f32) -> f32 {
    if x > 0.0 { x / (1.0 + x) * 1.1 } else { saturate(x * 0.8) * 1.25 }
}

#[derive(Default)]
struct Tube {
    over: [Oversampler; 2],
    dc: [DcBlock; 2],
    tilt: [Tilt; 2],
    sag: [EnvFollower; 2],
    between: [f32; 2],
    set: [f32; 4],
    two: bool,
    k: f32,
}

impl Fx for Tube {
    const REST: f32 = 0.5;
    fn reset(&mut self, sr: f32) {
        self.k = 1.0 - (-std::f32::consts::TAU * 25.0 / (sr * 4.0)).exp();
        for c in 0..2 {
            self.over[c].reset(sr);
            self.dc[c].reset(sr);
            self.sag[c].set(sr, 8.0, 180.0);
        }
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        let drive = db_to_gain(p[0]);
        self.two = p[1] > 0.5;
        self.set = [drive, p[2] / 100.0 * 0.9, p[3] / 100.0, makeup(drive)];
        self.tilt.iter_mut().for_each(|t| t.set(p[4], 900.0, cx.sr));
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [drive, bias, sag, back] = self.set;
        [0, 1].map(|c| {
            let tired = self.sag[c].next((x[c] * drive).abs().min(4.0));
            let supply = 1.0 / (1.0 + sag * tired * 0.5);
            let (two, k, rest, between) = (self.two, self.k, triode(bias), &mut self.between[c]);
            let y = self.over[c].run(x[c] * drive * supply, |v| {
                let a = triode(v + bias) - rest;
                if !two {
                    return a;
                }
                // the second one gets it upside down, without its lowest lows
                *between += (a - *between) * k;
                -(triode(-(a - *between) * 2.2 + bias) - rest) * 0.75
            });
            self.tilt[c].next(self.dc[c].next(y)) * back
        })
    }
}

// ---------------------------------------------------------------- console

const DESKS: &[&str] = &["Clear", "Punchy", "Warm", "Worn"];
const DESK_P: &[ParamDesc] = &[
    choice("Desk", DESKS, 1.0),
    lin("Drive", 0.0, 24.0, 6.0, "dB"),
    lin("Crosstalk", 0.0, 100.0, 25.0, "%"),
    lin("Uneven", 0.0, 100.0, 20.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(DESK: Desk, DESK_P, "karvus.console", "Console", "Drive", 0, "One channel of a mixing desk: subtle, meant for many tracks at once. Clear only rounds the peaks, Punchy has transformers that thicken the lows, Warm is softer on top, Worn has a bit of everything. Crosstalk leaks a little of each side into the other, Uneven makes the two sides slightly different.");

#[derive(Default)]
struct Desk {
    over: [Oversampler; 2],
    iron: [f32; 2],
    shelf: [[Biquad; 2]; 2],
    dc: [DcBlock; 2],
    leak: [f32; 2],
    kind: usize,
    set: [f32; 3],
    k: [f32; 2],
}

impl Fx for Desk {
    const REST: f32 = 0.5;
    fn reset(&mut self, sr: f32) {
        self.k = [120.0, 1500.0].map(|f| 1.0 - (-std::f32::consts::TAU * f / sr).exp());
        for c in 0..2 {
            self.over[c].reset(sr);
            self.dc[c].reset(sr);
        }
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.kind = p[0] as usize;
        self.set = [db_to_gain(p[1]), p[2] / 100.0 * 0.06, p[3] / 100.0];
        let (low, high) = [(0.0, 0.3), (1.2, 0.0), (0.6, -1.8), (1.8, -3.0)][self.kind];
        for c in 0..2 {
            // (parts are never quite alike)
            let off = self.set[2] * if c == 0 { 0.8 } else { -0.8 };
            self.shelf[c][0].c = biquad_coeffs(5, 90.0, 0.7, low + off * 0.5, cx.sr);
            self.shelf[c][1].c = biquad_coeffs(6, 9000.0, 0.6, high + off, cx.sr);
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [drive, cross, uneven] = self.set;
        let back = 1.0 / drive.powf(0.85);
        let (iron, even) = [(0.0, 0.0), (0.9, 0.05), (0.4, 0.14), (0.8, 0.22)][self.kind];
        let y = [0, 1].map(|c| {
            let v = x[c] * drive * (1.0 + uneven * if c == 0 { 0.03 } else { -0.03 });
            // transformer iron fills up with lows
            self.iron[c] += (v - self.iron[c]) * self.k[0];
            let low = self.iron[c];
            let v = v + (saturate(low * 1.8) / 1.5 - low) * iron;
            let y = self.over[c].run(v, |v| {
                // straight for longer than a pedal: only the top bends
                let v = v / (1.0 + (0.8 * v).powi(4)).sqrt().sqrt();
                v + even * v * v * (1.0 - 0.3 * v.abs())
            });
            let y = self.dc[c].next(y);
            self.shelf[c].iter_mut().fold(y, |v, b| b.next(v)) * back
        });
        // leaks are mostly highs
        [0, 1].map(|c| {
            let o = y[1 - c];
            self.leak[c] += (o - self.leak[c]) * self.k[1];
            y[c] + (o - 0.6 * self.leak[c]) * cross
        })
    }
}

// ---------------------------------------------------------------- saturator

const SAT_P: &[ParamDesc] = &[
    choice("Curve", &["Round", "Dense", "Spiral", "Soft highs", "Diode", "Warm even", "Gap"], 1.0),
    lin("Drive", 0.0, 36.0, 9.0, "dB"),
    log("Low cut", 20.0, 1000.0, 20.0, "Hz"),
    lin("Tone", -100.0, 100.0, 0.0, "%"),
    toggle("Auto level", true),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(SAT: Sat, SAT_P, "karvus.saturator", "Saturator", "Drive", 0, "One knob of drive with seven curves. Dense is full and loud, Spiral turns back on itself when pushed, Soft highs only holds back quick movements, Warm even adds an octave above. Low cut keeps lows below it clean. Auto level makes what comes out about as loud as what went in.");

#[derive(Default)]
struct Sat {
    over: [Oversampler; 2],
    split: [Split; 2],
    dc: [DcBlock; 2],
    tilt: [Tilt; 2],
    held: [f32; 2],
    level: [f32; 2],
    kind: usize,
    auto: bool,
    cut: bool,
    drive: f32,
    slow: f32,
    step: f32,
}

impl Fx for Sat {
    const REST: f32 = 1.0;
    fn reset(&mut self, sr: f32) {
        self.slow = 1.0 - ms_coef(sr, 200.0);
        self.step = 48_000.0 / sr / 4.0;
        for c in 0..2 {
            self.over[c].reset(sr);
            self.dc[c].reset(sr);
        }
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.kind = p[0] as usize;
        self.drive = db_to_gain(p[1]);
        self.cut = p[2] > 20.5;
        self.auto = p[4] > 0.5;
        for c in 0..2 {
            self.split[c].set(&[p[2].max(20.0)], cx.sr);
            self.tilt[c].set(p[3], 1200.0, cx.sr);
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let (kind, drive, step) = (self.kind, self.drive, self.step);
        let y = [0, 1].map(|c| {
            let [low, high, ..] = if self.cut { self.split[c].next(x[c]) } else { [0.0, x[c], 0.0, 0.0, 0.0] };
            let held = &mut self.held[c];
            let y = self.over[c].run(high * drive, |v| match kind {
                0 => saturate(v),
                1 => v.clamp(-std::f32::consts::FRAC_PI_2, std::f32::consts::FRAC_PI_2).sin(),
                2 => {
                    let a = v.abs().min(2.6);
                    if a > 1e-4 { (a * a).sin() / a * v.signum() } else { v }
                }
                3 => {
                    // the farther it has to go, the more it lags
                    let d = v.clamp(-6.0, 6.0) - *held;
                    *held += d / (1.0 + d.abs() / (0.22 * step)).max(1.0);
                    *held * 0.8
                }
                4 => curve(3, v),
                5 => {
                    let s = saturate(v);
                    s + 0.35 * s * s
                }
                _ => curve(6, v),
            });
            self.tilt[c].next(self.dc[c].next(y) + low * drive.min(1.0))
        });
        let square = |v: [f32; 2]| v[0] * v[0] + v[1] * v[1];
        self.level[0] += (square(x) - self.level[0]) * self.slow;
        self.level[1] += (square(y) - self.level[1]) * self.slow;
        let g = if self.auto { ((self.level[0] + 1e-9) / (self.level[1] + 1e-9)).sqrt().clamp(0.02, 4.0) } else { makeup(drive) };
        y.map(|v| v * g)
    }
}

// ---------------------------------------------------------------- three-stage drive

const STAGE_KINDS: &[&str] = &["Off", "Soft", "Hard", "Fold", "Diode", "Rectify", "Steps", "Gap"];
const THREE_P: &[ParamDesc] = &[
    choice("Route", &["In a row", "Side by side", "By band"], 0.0),
    choice("Stage 1 type", STAGE_KINDS, 1.0),
    lin("Stage 1 drive", 0.0, 40.0, 9.0, "dB"),
    lin("Stage 1 bias", -100.0, 100.0, 0.0, "%"),
    lin("Stage 1 tone", -100.0, 100.0, 0.0, "%"),
    lin("Stage 1 feedback", 0.0, 100.0, 0.0, "%"),
    choice("Stage 2 type", STAGE_KINDS, 4.0),
    lin("Stage 2 drive", 0.0, 40.0, 6.0, "dB"),
    lin("Stage 2 bias", -100.0, 100.0, 0.0, "%"),
    lin("Stage 2 tone", -100.0, 100.0, 0.0, "%"),
    lin("Stage 2 feedback", 0.0, 100.0, 0.0, "%"),
    choice("Stage 3 type", STAGE_KINDS, 0.0),
    lin("Stage 3 drive", 0.0, 40.0, 6.0, "dB"),
    lin("Stage 3 bias", -100.0, 100.0, 0.0, "%"),
    lin("Stage 3 tone", -100.0, 100.0, 0.0, "%"),
    lin("Stage 3 feedback", 0.0, 100.0, 0.0, "%"),
    log("Low split", 40.0, 1000.0, 200.0, "Hz"),
    log("High split", 1000.0, 12_000.0, 3000.0, "Hz"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(THREE: Three, THREE_P, "karvus.threestage", "Three-Stage Drive", "Drive", 0, "Three shapers that can follow one another, work side by side, or take the lows, mids and highs each. Every stage has its curve, bias, tone and a feedback of its own that makes it whine and squelch. The splits only matter for By band.");

#[derive(Default, Clone, Copy)]
struct Stage {
    kind: usize,
    drive: f32,
    bias: f32,
    back: f32,
    gain: f32,
    last: f32,
    tilt: Tilt,
    dc: DcBlock,
}

#[derive(Default)]
struct Three {
    over: [[Oversampler; 3]; 2],
    st: [[Stage; 3]; 2],
    split: [Split; 2],
    dry: [Split; 2],
    route: usize,
}

impl Three {
    #[inline]
    fn stage(&mut self, c: usize, k: usize, x: f32) -> f32 {
        let s = &mut self.st[c][k];
        if s.kind == 0 {
            return x;
        }
        let (kind, bias, back, drive) = (s.kind - 1, s.bias, s.back, s.drive);
        let rest = curve(kind, bias);
        let mut last = s.last;
        let y = self.over[c][k].run(x, |v| {
            // (a curve never gives more than about 1, so the loop can't run away)
            last = curve(kind, v * drive + bias + last * back) - rest;
            last
        });
        s.last = last;
        s.tilt.next(s.dc.next(y)) * s.gain
    }
}

impl Fx for Three {
    const REST: f32 = 0.5;
    fn reset(&mut self, sr: f32) {
        for c in 0..2 {
            for k in 0..3 {
                self.over[c][k].reset(sr);
                self.st[c][k].dc.reset(sr);
            }
        }
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.route = p[0] as usize;
        for c in 0..2 {
            for k in 0..3 {
                let q = &p[1 + k * 5..6 + k * 5];
                let s = &mut self.st[c][k];
                (s.kind, s.drive, s.bias, s.back) = (q[0] as usize, db_to_gain(q[1]), q[2] / 100.0 * 0.8, q[4] / 100.0 * 1.6);
                s.gain = makeup(s.drive) * 0.75;
                s.tilt.set(q[3], 1000.0, cx.sr);
            }
            self.split[c].set(&[p[16], p[17]], cx.sr);
            self.dry[c].set(&[p[16], p[17]], cx.sr);
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        [0, 1].map(|c| match self.route {
            0 => (0..3).fold(x[c], |v, k| self.stage(c, k, v)),
            1 => {
                let on = self.st[c].iter().filter(|s| s.kind > 0).count();
                if on == 0 {
                    return x[c];
                }
                (0..3).map(|k| if self.st[c][k].kind > 0 { self.stage(c, k, x[c]) } else { 0.0 }).sum::<f32>() / on as f32
            }
            _ => {
                let b = self.split[c].next(x[c]);
                (0..3).map(|k| self.stage(c, k, b[k])).sum()
            }
        })
    }
    fn dry(&mut self, x: [f32; 2]) -> [f32; 2] {
        if self.route == 2 { [0, 1].map(|c| self.dry[c].next(x[c]).iter().sum()) } else { x }
    }
}

// ---------------------------------------------------------------- multiband drive

const BANDS_P: &[ParamDesc] = &[
    log("Low split", 40.0, 1000.0, 180.0, "Hz"),
    log("High split", 1000.0, 12_000.0, 3000.0, "Hz"),
    choice("Low type", CURVES, 0.0),
    lin("Low drive", 0.0, 40.0, 6.0, "dB"),
    lin("Low level", -48.0, 12.0, 0.0, "dB"),
    choice("Mid type", CURVES, 0.0),
    lin("Mid drive", 0.0, 40.0, 10.0, "dB"),
    lin("Mid level", -48.0, 12.0, 0.0, "dB"),
    choice("High type", CURVES, 0.0),
    lin("High drive", 0.0, 40.0, 4.0, "dB"),
    lin("High level", -48.0, 12.0, 0.0, "dB"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(BANDS: Bands, BANDS_P, "karvus.multidrive", "Multiband Drive", "Drive", 0, "Lows, mids and highs driven apart, so that a loud bass doesn't smear the voice above it. Each band has its curve, drive and level; a level all the way down takes the band out.");

#[derive(Default)]
struct Bands {
    over: [[Oversampler; 3]; 2],
    dc: [[DcBlock; 3]; 2],
    split: [Split; 2],
    dry: [Split; 2],
    set: [(usize, f32, f32); 3],
}

impl Fx for Bands {
    const REST: f32 = 0.5;
    fn reset(&mut self, sr: f32) {
        for c in 0..2 {
            for k in 0..3 {
                self.over[c][k].reset(sr);
                self.dc[c][k].reset(sr);
            }
        }
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        for c in 0..2 {
            self.split[c].set(&[p[0], p[1]], cx.sr);
            self.dry[c].set(&[p[0], p[1]], cx.sr);
        }
        self.set = [0, 1, 2].map(|k| {
            let q = &p[2 + k * 3..5 + k * 3];
            let drive = db_to_gain(q[1]);
            (q[0] as usize, drive, if q[2] <= -47.9 { 0.0 } else { db_to_gain(q[2]) * makeup(drive) })
        });
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        [0, 1].map(|c| {
            let b = self.split[c].next(x[c]);
            let mut sum = 0.0;
            for (k, (kind, drive, level)) in self.set.into_iter().enumerate() {
                let y = self.over[c][k].run(b[k] * drive, |v| curve(kind, v));
                sum += self.dc[c][k].next(y) * level;
            }
            sum
        })
    }
    fn dry(&mut self, x: [f32; 2]) -> [f32; 2] {
        [0, 1].map(|c| self.dry[c].next(x[c]).iter().sum())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine, tone_level};
    use crate::audio::AudioBuf;

    const SR: u32 = 48_000;

    fn harmonics(id: &str, set: &[(&str, f32)], amp: f32) -> [f32; 3] {
        let y = render(id, set, &sine(200.0, 1.0, amp, SR));
        let one = tone_level(&y.channels[0], 200.0, SR);
        [one / amp, tone_level(&y.channels[0], 400.0, SR) / one, tone_level(&y.channels[0], 600.0, SR) / one]
    }

    #[test]
    fn a_tube_adds_even_harmonics_with_bias() {
        let far = harmonics("karvus.tube", &[("Bias", 70.0), ("Sag", 0.0)], 0.2);
        let quiet = harmonics("karvus.tube", &[("Bias", 0.0), ("Drive", 0.0), ("Sag", 0.0)], 0.01);
        assert!(far[1] > 0.05, "{far:?}");
        assert!(quiet[1] < 0.02 && quiet[2] < 0.01, "{quiet:?}");
        // it gives in after the hit
        let y = render("karvus.tube", &[("Sag", 100.0), ("Drive", 20.0)], &sine(200.0, 0.5, 0.5, SR));
        let part = |a: usize| rms(&y.channels[0][a..a + 480]);
        assert!(part(240) > part(12_000) * 1.05, "{} {}", part(240), part(12_000));
    }

    #[test]
    fn a_desk_is_subtle_and_leaks() {
        for k in 0..4 {
            let h = harmonics("karvus.console", &[("Desk", k as f32), ("Drive", 0.0)], 0.1);
            assert!((h[0] - 1.0).abs() < 0.2 && h[1] < 0.05 && h[2] < 0.03, "{k}: {h:?}");
        }
        let mut x = sine(1000.0, 0.5, 0.3, SR);
        x.channels[1].fill(0.0);
        let leak = |v: f32| rms(&render("karvus.console", &[("Crosstalk", v), ("Uneven", 0.0)], &x).channels[1]);
        assert!(leak(0.0) < 1e-6 && leak(100.0) > 0.004 && leak(100.0) < 0.03, "{}", leak(100.0));
    }

    #[test]
    fn auto_level_keeps_the_loudness() {
        for curve in 0..7 {
            for drive in [0.0, 18.0, 36.0] {
                let x = sine(200.0, 2.0, 0.25, SR);
                let y = render("karvus.saturator", &[("Curve", curve as f32), ("Drive", drive)], &x);
                let r = rms(&y.channels[0][48_000..]) / rms(&x.channels[0]);
                assert!((0.8..1.25).contains(&r), "{curve} at {drive}: {r}");
            }
        }
        // what is under the cut stays clean
        let h = harmonics("karvus.saturator", &[("Low cut", 1000.0), ("Drive", 20.0)], 0.3);
        assert!(h[2] < 0.01, "{h:?}");
    }

    #[test]
    fn stages_off_do_nothing() {
        let x = sine(300.0, 0.3, 0.4, SR);
        let off = [("Stage 1 type", 0.0), ("Stage 2 type", 0.0), ("Stage 3 type", 0.0)];
        for route in 0..2 {
            let y = render("karvus.threestage", &[&off[..], &[("Route", route as f32)]].concat(), &x);
            assert!(x.channels[0].iter().zip(&y.channels[0]).all(|(a, b)| (a - b).abs() < 1e-6));
        }
        // by band: only the band of the tone is driven
        let kinds = |k: usize| {
            let name = ["Stage 1 type", "Stage 2 type", "Stage 3 type"][k];
            let set: Vec<_> = off.iter().map(|(n, v)| (*n, if *n == name { 2.0 } else { *v })).chain([("Route", 2.0), ("Stage 1 drive", 30.0), ("Stage 2 drive", 30.0), ("Stage 3 drive", 30.0)]).collect();
            let y = render("karvus.threestage", &set, &sine(700.0, 0.5, 0.4, SR));
            tone_level(&y.channels[0], 2100.0, SR)
        };
        assert!(kinds(1) > 0.01 && kinds(0) < kinds(1) * 0.2 && kinds(2) < kinds(1) * 0.2, "{} {} {}", kinds(0), kinds(1), kinds(2));
    }

    #[test]
    fn bands_are_apart() {
        let mut x: AudioBuf = sine(60.0, 1.0, 0.3, SR);
        let high = sine(1000.0, 1.0, 0.1, SR);
        x.channels.iter_mut().zip(&high.channels).for_each(|(a, b)| a.iter_mut().zip(b).for_each(|(a, b)| *a += b));
        // (a hard drive on the lows leaves the tone above without sidebands)
        let set = [("Low type", 1.0), ("Low drive", 30.0), ("Mid drive", 0.0), ("High drive", 0.0)];
        let y = render("karvus.multidrive", &set, &x);
        let side = tone_level(&y.channels[0], 1120.0, SR) / tone_level(&y.channels[0], 1000.0, SR);
        assert!(side < 0.02, "{side}");
        let gone = render("karvus.multidrive", &[("Mid level", -48.0)], &high);
        assert!(rms(&gone.channels[0][9600..]) < 0.01);
    }
}
