//! Reverse Echo (each slice of the input comes back played backwards), Tonal Balancer (pulls
//! the spectrum towards a smooth target with four slow EQ bands) and Widener (mid / side
//! width, a mono-safe spread for mono sources, mono bass).

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{biquad_coeffs, choice, lin, log, ParamDesc};
use crate::dsp::rt::{db_to_gain, ms_coef, sane, sync_samples, Biquad, DelayLine, Smoother, SYNC_CHOICES};
use crate::plugins::MidiEvent;

// ---------------------------------------------------------------- Reverse Echo

const REV_P: &[ParamDesc] = &[
    choice("Sync", SYNC_CHOICES, 4.0),
    log("Time", 50.0, 4000.0, 500.0, "ms"),
    lin("Feedback", 0.0, 95.0, 30.0, "%"),
    log("Tone", 500.0, 20000.0, 12000.0, "Hz"),
    lin("Mix", 0.0, 100.0, 50.0, "%"),
];
/// Longest slice, in seconds (the line holds two).
const REV_MAX_SECS: f32 = 4.0;

pub static REVERSE: Desc = Desc {
    id: "karvus.reverse_echo",
    name: "Reverse Echo",
    category: "Space",
    instrument: false,
    help: "Cuts the input into slices (Sync / Time) and plays each one back backwards over the next: swells into every hit. Feedback repeats the reversed echoes.",
    params: REV_P,
    meters: 0,
    scope: 0,
    new: || Box::new(ReverseEcho::default()),
};

#[derive(Default)]
struct ReverseEcho {
    sr: f32,
    line: [DelayLine; 2],
    lp: [Biquad; 2],
    lp_f: f32,
    /// Samples since the start, for the slice phase.
    n: u64,
    fb: [f32; 2],
    mix: Smoother,
}

impl Dsp for ReverseEcho {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, lp_f: -1.0, ..Default::default() };
        for l in self.line.iter_mut() {
            l.resize((2.0 * REV_MAX_SECS * sr) as usize + 8);
        }
        self.mix.reset(sr, 20.0);
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        if p[3] != self.lp_f {
            self.lp_f = p[3];
            let c = biquad_coeffs(0, p[3].min(sr * 0.45), 0.707, 0.0, sr);
            for f in self.lp.iter_mut() {
                f.c = c;
            }
        }
        let len = sync_samples(p[0].round() as usize, p[1], cx.transport, sr).clamp(64.0, REV_MAX_SECS * sr);
        let fb = p[2] / 100.0;
        let [ol, or] = output;
        for i in 0..ol.len() {
            let x = [input[0][i], input[1][i]];
            let mut wet = [0.0f32; 2];
            // two grains half a slice apart, Hann windows that add up to one
            for g in 0..2 {
                let k = ((self.n as f64 + g as f64 * len as f64 * 0.5) % len as f64) as f32;
                let w = (std::f32::consts::PI * k / len).sin().powi(2);
                for c in 0..2 {
                    wet[c] += w * self.line[c].read(2.0 * k + 1.0);
                }
            }
            for c in 0..2 {
                let y = self.lp[c].next(wet[c]);
                self.fb[c] = sane(y);
                self.line[c].write(x[c] + self.fb[c] * fb);
            }
            let m = self.mix.next(p[4] / 100.0);
            ol[i] = x[0] * (1.0 - m) + self.fb[0] * m;
            or[i] = x[1] * (1.0 - m) + self.fb[1] * m;
            self.n += 1;
        }
    }
}

// ---------------------------------------------------------------- Tonal Balancer

const BAL_P: &[ParamDesc] = &[
    lin("Amount", 0.0, 100.0, 50.0, "%"),
    lin("Range", 1.0, 12.0, 6.0, "dB"),
    lin("Tilt", -3.0, 3.0, 0.0, "dB/oct"),
    log("Speed", 0.2, 10.0, 2.0, "s"),
    lin("Output", -12.0, 12.0, 0.0, "dB"),
];
/// Band centres (Hz) and how far apart they are in octaves from the first.
const BANDS: [f32; 4] = [100.0, 500.0, 2500.0, 10000.0];

pub static BALANCER: Desc = Desc {
    id: "karvus.tonal_balancer",
    name: "Tonal Balancer",
    category: "Mixing",
    instrument: false,
    help: "Listens to how much low, low-mid, high-mid and high there is and slowly evens it out towards a smooth curve (Tilt: positive brighter). Range limits each band's change. The meters show what each band is doing.",
    params: BAL_P,
    meters: 4,
    scope: 0,
    new: || Box::new(Balancer::default()),
};

#[derive(Default)]
struct Balancer {
    sr: f32,
    /// Band-pass detectors (mono).
    det: [Biquad; 4],
    /// Mean square per band.
    ms: [f32; 4],
    /// Gain per band (dB), smoothed.
    gain: [f32; 4],
    eq: [[Biquad; 4]; 2],
    out: Smoother,
}

impl Dsp for Balancer {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, ..Default::default() };
        for (b, d) in self.det.iter_mut().enumerate() {
            d.c = biquad_coeffs(2, BANDS[b].min(sr * 0.4), 0.7, 0.0, sr);
        }
        self.out.reset(sr, 20.0);
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        let n = output[0].len();
        // measure this block
        let c = ms_coef(sr, p[3] * 1000.0);
        let cb = c.powi(n as i32);
        let mut acc = [0.0f32; 4];
        for i in 0..n {
            let m = 0.5 * (input[0][i] + input[1][i]);
            for b in 0..4 {
                let y = self.det[b].next(m);
                acc[b] += y * y;
            }
        }
        for b in 0..4 {
            let blk = acc[b] / n.max(1) as f32;
            self.ms[b] = sane(blk + (self.ms[b] - blk) * cb);
        }
        // level per band against the target slope (pink noise is flat here, the bands being
        // a constant Q apart), only when there's something to balance
        let lv: [f32; 4] = std::array::from_fn(|b| 10.0 * self.ms[b].max(1e-12).log10() - p[2] * (BANDS[b] / BANDS[0]).log2());
        let loud = self.ms.iter().sum::<f32>() > 1e-7;
        let mean = lv.iter().sum::<f32>() / 4.0;
        let amt = p[0] / 100.0;
        let range = p[1];
        for b in 0..4 {
            let target = if loud { ((mean - lv[b]) * amt).clamp(-range, range) } else { self.gain[b] };
            self.gain[b] = target + (self.gain[b] - target) * cb;
            cx.shared.set_meter(b, self.gain[b]);
        }
        for ch in 0..2 {
            self.eq[ch][0].c = biquad_coeffs(5, 160.0, 0.707, self.gain[0], sr);
            self.eq[ch][1].c = biquad_coeffs(4, 500.0, 0.8, self.gain[1], sr);
            self.eq[ch][2].c = biquad_coeffs(4, 2500.0, 0.8, self.gain[2], sr);
            self.eq[ch][3].c = biquad_coeffs(6, 7000.0f32.min(sr * 0.4), 0.707, self.gain[3], sr);
        }
        let og = db_to_gain(p[4]);
        let [ol, or] = output;
        for i in 0..n {
            let g = self.out.next(og);
            let (mut l, mut r) = (input[0][i], input[1][i]);
            for f in 0..4 {
                l = self.eq[0][f].next(l);
                r = self.eq[1][f].next(r);
            }
            ol[i] = l * g;
            or[i] = r * g;
        }
    }
}

// ---------------------------------------------------------------- Widener

const WIDE_P: &[ParamDesc] = &[
    lin("Width", 0.0, 200.0, 130.0, "%"),
    lin("Spread", 0.0, 100.0, 0.0, "%"),
    log("Spread time", 1.0, 30.0, 12.0, "ms"),
    log("Bass mono", 20.0, 500.0, 120.0, "Hz"),
    lin("Output", -12.0, 12.0, 0.0, "dB"),
];

pub static WIDENER: Desc = Desc {
    id: "karvus.widener",
    name: "Widener",
    category: "Mixing",
    instrument: false,
    help: "Width turns the sides up or down (0: mono). Spread makes a mono sound wide and still sums back to the same mono. Below Bass mono everything stays centred (20 Hz: off).",
    params: WIDE_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Widener::default()),
};

#[derive(Default)]
struct Widener {
    sr: f32,
    line: DelayLine,
    side_hp: Biquad,
    spread_hp: Biquad,
    hp_f: f32,
    width: Smoother,
    spread: Smoother,
    out: Smoother,
}

impl Dsp for Widener {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, hp_f: -1.0, ..Default::default() };
        self.line.resize((0.032 * sr) as usize + 8);
        self.spread_hp.c = biquad_coeffs(1, 200.0, 0.707, 0.0, sr);
        for s in [&mut self.width, &mut self.spread, &mut self.out] {
            s.reset(sr, 20.0);
        }
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        if p[3] != self.hp_f {
            self.hp_f = p[3];
            self.side_hp.c = biquad_coeffs(1, p[3], 0.707, 0.0, sr);
        }
        let bass = self.hp_f > 20.5;
        let d = p[2] * 0.001 * sr;
        let og = db_to_gain(p[4]);
        let [ol, or] = output;
        for i in 0..ol.len() {
            let (l, r) = (input[0][i], input[1][i]);
            let m = 0.5 * (l + r);
            let mut s = 0.5 * (l - r) * self.width.next(p[0] / 100.0);
            // a delayed copy of the middle as side: comb filters that cancel in the mono sum
            self.line.write(m);
            s += self.spread_hp.next(self.line.read(d)) * self.spread.next(p[1] / 100.0) * 0.7;
            if bass {
                s = self.side_hp.next(s);
            }
            let g = self.out.next(og);
            ol[i] = (m + s) * g;
            or[i] = (m - s) * g;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine};
    use crate::audio::AudioBuf;

    fn noise(secs: f32, sr: u32, seed: u32) -> AudioBuf {
        let n = (secs * sr as f32) as usize;
        let mut b = AudioBuf::new(2, n, sr);
        let mut x = seed.max(1);
        for i in 0..n {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            let v = (x as f32 / u32::MAX as f32) * 2.0 - 1.0;
            b.channels[0][i] = v * 0.3;
            b.channels[1][i] = v * 0.3;
        }
        b
    }

    #[test]
    fn reverse_echo_swells() {
        let sr = 48000;
        // a pluck: a sine that dies away over the first half second
        let mut x = sine(440.0, 2.0, 0.8, sr);
        for c in x.channels.iter_mut() {
            for (i, v) in c.iter_mut().enumerate() {
                *v *= if i < 24000 { (-(i as f32) / 3000.0).exp() } else { 0.0 };
            }
        }
        let y = render("karvus.reverse_echo", &[("Sync", 0.0), ("Time", 500.0), ("Feedback", 0.0), ("Mix", 100.0)], &x);
        let seg = |a: usize| rms(&y.channels[0][a..a + 2400]);
        // the reversed pluck rises towards the end of the next slice (around 1 s)
        assert!(seg(40000) > 4.0 * seg(28000), "{} {}", seg(28000), seg(40000));
        // dry at Mix 0
        let d = render("karvus.reverse_echo", &[("Mix", 0.0)], &x);
        assert!((d.channels[0][1000] - x.channels[0][1000]).abs() < 1e-4);
    }

    #[test]
    fn balancer_evens_out() {
        let sr = 48000;
        // dark noise: one-pole low-passed
        let mut x = noise(6.0, sr, 7);
        for c in x.channels.iter_mut() {
            let mut z = 0.0;
            for v in c.iter_mut() {
                z += (*v - z) * 0.05;
                *v = z * 4.0;
            }
        }
        let y = render("karvus.tonal_balancer", &[("Amount", 100.0), ("Range", 12.0), ("Speed", 0.5)], &x);
        let hp = |b: &AudioBuf| {
            let c = &b.channels[0][sr as usize * 4..];
            let d: Vec<f32> = c.windows(2).map(|w| w[1] - w[0]).collect();
            rms(&d) / rms(c)
        };
        assert!(hp(&y) > 1.5 * hp(&x), "brighter: {} vs {}", hp(&y), hp(&x));
    }

    #[test]
    fn widener_stays_mono_compatible() {
        let sr = 48000;
        let x = noise(1.0, sr, 3);
        let y = render("karvus.widener", &[("Spread", 100.0), ("Bass mono", 20.0)], &x);
        let (l, r) = (&y.channels[0][4800..], &y.channels[1][4800..]);
        let diff: Vec<f32> = l.iter().zip(r).map(|(a, b)| a - b).collect();
        assert!(rms(&diff) > 0.05, "spread makes a mono source wide");
        // the mono sum is the input
        for i in 4800..sr as usize {
            assert!(((l[i - 4800] + r[i - 4800]) * 0.5 - x.channels[0][i]).abs() < 1e-4);
        }
        // width 0: mono
        let mut st = noise(0.5, sr, 3);
        st.channels[1] = noise(0.5, sr, 9).channels[0].clone();
        let m = render("karvus.widener", &[("Width", 0.0)], &st);
        assert!(m.channels[0].iter().zip(&m.channels[1]).all(|(a, b)| (a - b).abs() < 1e-5));
        // bass mono: a 50 Hz tone on one side only comes out nearly centred
        let mut b = sine(50.0, 1.0, 0.5, sr);
        b.channels[1].iter_mut().for_each(|v| *v = 0.0);
        let o = render("karvus.widener", &[("Width", 100.0), ("Bass mono", 300.0)], &b);
        let d: Vec<f32> = o.channels[0][24000..].iter().zip(&o.channels[1][24000..]).map(|(a, b)| a - b).collect();
        assert!(rms(&d) < 0.2 * rms(&o.channels[0][24000..]), "bass centred");
    }
}
