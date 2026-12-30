//! Bad copies: Erosion, Bad MP3, Dirty Resampler and Noise Layer.

use super::each::{effect, Fx};
use super::Cx;
use crate::dsp::effects::{biquad_coeffs, choice, lin, log, toggle, ParamDesc};
use crate::dsp::fft::C32;
use crate::dsp::rt::stft::Stft;
use crate::dsp::rt::wear::Specks;
use crate::dsp::rt::{db_to_gain, Biquad, DelayLine, EnvFollower, Noise};

// ---------------------------------------------------------------- erosion

const EROSION_P: &[ParamDesc] = &[
    choice("Shaken by", &["Sine", "Noise", "Wide noise"], 1.0),
    log("Frequency", 100.0, 16_000.0, 4000.0, "Hz"),
    lin("Width", 0.0, 100.0, 40.0, "%"),
    lin("Amount", 0.0, 100.0, 30.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(EROSION: Erosion, EROSION_P, "karvus.erosion", "Erosion", "Lo-fi", 0, "Shakes the sound back and forth by a tiny bit, very fast. By a sine it gets metallic, by noise sandy and frayed. Frequency is how fast, Width how wide the band of noise is; high parts suffer more than low ones.");

#[derive(Default)]
struct Erosion {
    line: [DelayLine; 2],
    band: [Biquad; 2],
    noise: [Noise; 2],
    turn: f64,
    step: f64,
    kind: usize,
    far: f32,
    amount: crate::dsp::rt::Smoother,
    late: f32,
    loud: f32,
}

impl Fx for Erosion {
    const REST: f32 = 0.1;
    fn reset(&mut self, sr: f32) {
        self.late = (sr * 0.0006).ceil() + 2.0;
        self.line.iter_mut().for_each(|l| l.resize(self.late as usize * 2 + 4));
        self.noise = [Noise(0xE205_0001), Noise(0xE205_0777)];
        self.amount.reset(sr, 10.0);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.kind = p[0] as usize;
        self.step = p[1] as f64 / cx.sr as f64;
        let q = 12.0 * 0.03f32.powf(p[2] / 100.0);
        self.band.iter_mut().for_each(|b| b.c = biquad_coeffs(2, p[1].min(cx.sr * 0.45), q, 0.0, cx.sr));
        // (a narrow band of noise is quieter)
        self.loud = 0.8 * (cx.sr * 0.5 * q / p[1]).sqrt().max(1.0);
        self.far = (p[3] / 100.0).powi(2) * 0.0005 * cx.sr;
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        self.turn = (self.turn + self.step).fract();
        let far = self.amount.next(self.far);
        let s = if self.kind == 0 { (self.turn as f32 * std::f32::consts::TAU).sin() } else { 0.0 };
        let n = [0, 1].map(|c| (self.band[c].next(self.noise[c].next()) * self.loud).clamp(-1.0, 1.0));
        [0, 1].map(|c| {
            let by = match self.kind {
                0 => s,
                1 => n[0],
                _ => n[c],
            };
            self.line[c].write(x[c]);
            self.line[c].read(self.late + 1.0 + by * far)
        })
    }
    fn latency(&self, _p: &[f32]) -> usize {
        self.late as usize
    }
    fn most_latency(&self) -> usize {
        self.late as usize
    }
}

// ---------------------------------------------------------------- bad mp3

const MP3_P: &[ParamDesc] = &[
    log("Bitrate", 4.0, 192.0, 24.0, "kbit/s"),
    lin("Chirping", 0.0, 100.0, 40.0, "%"),
    lin("Lost pieces", 0.0, 100.0, 0.0, "%"),
    choice("When lost", &["Silence", "Repeat the last", "Smear"], 1.0),
    lin("Joint stereo", 0.0, 100.0, 50.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(MP3: Mp3, MP3_P, "karvus.badmp3", "Bad MP3", "Lo-fi", 0, "A song that was compressed far too hard: only the loudest partials survive, coarsely rounded, and the highs are gone. Chirping lets partials come and go like water, Lost pieces drops whole packets as a bad call does, Joint stereo folds the sides of the highs together.");

const LANES: usize = 26;

#[derive(Default)]
struct Mp3 {
    st: Stft,
    /// Where the bands begin (bins).
    edge: [usize; LANES + 1],
    kept: [Vec<C32>; 2],
    noise: Noise,
    lost: usize,
    count: usize,
    set: [f32; 4],
    when: usize,
    sr: f32,
}

impl Fx for Mp3 {
    const REST: f32 = 0.3;
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.st.resize(Stft::size_for(sr, 24.0));
        let bins = self.st.bins();
        self.kept = [vec![C32::default(); bins], vec![C32::default(); bins]];
        self.noise = Noise(0x0BAD_0003);
        for (k, e) in self.edge.iter_mut().enumerate() {
            // even steps of hearing: narrow below, wide above
            let t = k as f32 / LANES as f32;
            let hz = 700.0 * ((1.0 + 20_000.0 / 700.0f32).powf(t) - 1.0);
            *e = ((hz / sr * self.st.size() as f32).round() as usize).clamp(k, bins - 1);
        }
        self.edge[LANES] = bins;
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.set = [p[0], p[1] / 100.0, p[2] / 100.0, p[4] / 100.0];
        self.when = p[3] as usize;
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [rate, chirp, lost, joint] = self.set;
        let (sr, when, edge) = (self.sr, self.when, &self.edge);
        let (noise, kept, left, count) = (&mut self.noise, &mut self.kept, &mut self.lost, &mut self.count);
        let hop = self.st.size() as f32 / 4.0;
        let bin = sr / self.st.size() as f32;
        self.st.next(x, hop, false, |spec| {
            *count += 1;
            // the highs that are kept at all
            let top = (1800.0 * (rate / 4.0).powf(0.62)).min(20_000.0);
            // how far below the loudest of its band a partial may be, and how fine it is written
            let floor = 0.75 * (4.0 / rate).powf(0.75);
            for b in 0..LANES {
                let (lo, hi) = (edge[b], edge[b + 1]);
                let hz = lo as f32 * bin;
                if hz > top {
                    spec.iter_mut().for_each(|s| s[lo..hi].fill(C32::default()));
                    continue;
                }
                // the sides fold together from here on
                if hz > 1500.0 && joint > 0.0 {
                    for k in lo..hi {
                        let (l, r) = (spec[0][k], spec[1][k]);
                        let m = (l + r) * 0.5;
                        spec[0][k] = l + (m - l) * joint;
                        spec[1][k] = r + (m - r) * joint;
                    }
                }
                // (a dice for the band, thrown again every other frame)
                let dice = 0.5 + 0.5 * noise.next();
                for s in spec.iter_mut() {
                    let loud = s[lo..hi].iter().fold(0.0f32, |m, v| m.max(v.re * v.re + v.im * v.im)).sqrt();
                    let least = loud * (floor * (1.0 + 2.5 * chirp * dice)).min(0.98);
                    let step = loud * floor * 0.8;
                    for v in &mut s[lo..hi] {
                        let a = (v.re * v.re + v.im * v.im).sqrt();
                        *v = if a < least || a < 1e-12 {
                            C32::default()
                        } else {
                            *v * (((a / step).round().max(1.0) * step).min(loud) / a)
                        };
                    }
                }
            }
            // packets: four frames each
            if *count % 4 == 0 {
                *left = (0.5 + 0.5 * noise.next() < lost * lost) as usize;
            }
            for (s, k) in spec.iter_mut().zip(kept.iter_mut()) {
                if *left == 0 {
                    k.copy_from_slice(s);
                    continue;
                }
                match when {
                    0 => s.fill(C32::default()),
                    1 => s.copy_from_slice(k),
                    _ => {
                        for (a, b) in s.iter_mut().zip(k.iter_mut()) {
                            // as loud as before, with phases of its own
                            let t = noise.next() * std::f32::consts::PI;
                            let m = (b.re * b.re + b.im * b.im).sqrt();
                            *a = C32 { re: m * t.cos(), im: m * t.sin() };
                            *b = *b * 0.93;
                        }
                    }
                }
            }
        })
    }
    fn latency(&self, _p: &[f32]) -> usize {
        self.st.latency()
    }
    fn most_latency(&self) -> usize {
        self.st.latency()
    }
}

// ---------------------------------------------------------------- dirty resampler

const RATE_P: &[ParamDesc] = &[
    log("Rate", 500.0, 48_000.0, 11_025.0, "Hz"),
    lin("Bits", 2.0, 16.0, 12.0, ""),
    choice("Between samples", &["Stairs", "Lines", "Smooth"], 0.0),
    lin("Jitter", 0.0, 100.0, 0.0, "%"),
    toggle("Clean input", false),
    lin("Drive", 0.0, 24.0, 0.0, "dB"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(RATE: Resampler, RATE_P, "karvus.resampler", "Dirty Resampler", "Lo-fi", 0, "Recorded again by an old sampler. Rate is how often it measures: with stairs in between, mirrored highs ring along, lines are softer, Smooth is dull and clean. Jitter is a shaky clock. Clean input filters what the rate can't hold, which takes the harshness away.");

#[derive(Default)]
struct Resampler {
    pre: [[Biquad; 2]; 2],
    post: [[Biquad; 2]; 2],
    noise: Noise,
    phase: f64,
    step: f64,
    next: f64,
    now: [f32; 2],
    last: [f32; 2],
    kind: usize,
    clean: bool,
    set: [f32; 3],
}

impl Fx for Resampler {
    const REST: f32 = 0.2;
    fn reset(&mut self, _sr: f32) {
        self.noise = Noise(0x4E5A_0001);
        self.next = 1.0;
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        let rate = p[0].min(cx.sr);
        self.step = (rate / cx.sr) as f64;
        self.kind = p[2] as usize;
        self.clean = p[4] > 0.5;
        // (between whole bits too)
        self.set = [2f32.powf(p[1] - 1.0), p[3] / 100.0 * 0.45, db_to_gain(p[5])];
        for c in 0..2 {
            for (k, q) in [0.541, 1.307].into_iter().enumerate() {
                let co = biquad_coeffs(0, (rate * 0.42).min(cx.sr * 0.45), q, 0.0, cx.sr);
                self.pre[c][k].c = co;
                self.post[c][k].c = co;
            }
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [levels, jitter, drive] = self.set;
        let x = [0, 1].map(|c| {
            let v = if self.clean { self.pre[c].iter_mut().fold(x[c], |v, b| b.next(v)) } else { x[c] };
            v * drive
        });
        self.phase += self.step;
        if self.phase >= self.next {
            self.phase -= self.next;
            self.next = (1.0 + self.noise.next() * jitter) as f64;
            self.last = self.now;
            self.now = x.map(|v| (v.clamp(-1.0, 1.0) * levels).round() / levels);
        }
        let t = (self.phase / self.next) as f32;
        let back = 1.0 / drive.sqrt();
        [0, 1].map(|c| {
            back * match self.kind {
                0 => self.now[c],
                1 => self.last[c] + (self.now[c] - self.last[c]) * t.min(1.0),
                _ => self.post[c].iter_mut().fold(self.now[c], |v, b| b.next(v)),
            }
        })
    }
}

// ---------------------------------------------------------------- noise layer

const LAYER_P: &[ParamDesc] = &[
    choice("Noise", &["Hiss", "Hum 50 Hz", "Hum 60 Hz", "Room", "Crackle", "Rain", "Wind"], 0.0),
    lin("Level", -80.0, 0.0, -36.0, "dB"),
    lin("Follow the sound", 0.0, 100.0, 60.0, "%"),
    log("Release", 10.0, 3000.0, 250.0, "ms"),
    lin("Tone", -100.0, 100.0, 0.0, "%"),
    lin("Width", 0.0, 100.0, 70.0, "%"),
    lin("Duck under it", 0.0, 100.0, 0.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(LAYER: Layer, LAYER_P, "karvus.noiselayer", "Noise Layer", "Lo-fi", 0, "Puts a noise under the sound: hiss, mains hum, a room, crackle, rain, wind. Follow lets it come and go with the level, which glues it to drums and voices; Duck does the opposite and fills the gaps. The noise is the same each time.");

#[derive(Default)]
struct Layer {
    noise: [Noise; 3],
    specks: Option<[Specks; 3]>,
    low: [[f32; 3]; 3],
    tilt: [super::shapes::Tilt; 2],
    band: [Biquad; 3],
    env: EnvFollower,
    turn: f64,
    slow: [f64; 2],
    kind: usize,
    set: [f32; 4],
    sr: f32,
}

impl Fx for Layer {
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.noise = [Noise(0x1A7E_0001), Noise(0x1A7E_0777), Noise(0x1A7E_7331)];
        self.specks = Some([1, 2, 3].map(|k| Specks::new(sr, 0x1A7E_5000 + k * 911)));
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.kind = p[0] as usize;
        self.set = [if p[1] <= -79.9 { 0.0 } else { db_to_gain(p[1]) }, p[2] / 100.0, p[5] / 100.0, p[6] / 100.0];
        self.env.set(cx.sr, 5.0, p[3]);
        self.tilt.iter_mut().for_each(|t| t.set(p[4], 1000.0, cx.sr));
        let gust = 1.0 + 0.6 * (self.slow[0] * std::f64::consts::TAU).sin() as f32;
        for b in &mut self.band {
            b.c = match self.kind {
                0 => biquad_coeffs(1, 1200.0, 0.5, 0.0, cx.sr),
                5 => biquad_coeffs(2, 5200.0, 0.5, 0.0, cx.sr),
                6 => biquad_coeffs(2, 420.0 * gust, 1.6, 0.0, cx.sr),
                _ => b.c,
            };
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [level, follow, width, duck] = self.set;
        let loud = (self.env.next(x[0].abs().max(x[1].abs())) * 3.0).min(1.0);
        let gain = level * (1.0 - follow + follow * loud) * (1.0 - duck * loud);
        let sr = self.sr;
        self.slow[0] = (self.slow[0] + 0.13 / sr as f64).fract();
        self.slow[1] = (self.slow[1] + 0.31 / sr as f64).fract();
        let hum = if self.kind == 1 || self.kind == 2 {
            self.turn = (self.turn + if self.kind == 1 { 50.0 } else { 60.0 } / sr as f64).fract();
            let t = self.turn as f32 * std::f32::consts::TAU;
            0.5 * t.sin() + 0.35 * (2.0 * t).sin() + 0.22 * (3.0 * t + 0.4).sin() + 0.12 * (5.0 * t).sin() + 0.07 * (7.0 * t + 1.0).sin()
        } else {
            0.0
        };
        let same = (sr / 48_000.0).sqrt();
        let n = [0, 1, 2].map(|k| {
            let r = self.noise[k].next();
            let speck = &mut self.specks.as_mut().expect("made in reset")[k];
            match self.kind {
                0 => self.band[k].next(r) * 0.6,
                1 | 2 => hum + r * 0.01,
                3 => {
                    // each octave down as loud as the one above
                    let l = &mut self.low[k];
                    for (s, hz) in l.iter_mut().zip([60.0, 300.0, 1500.0]) {
                        *s += (r - *s) * (hz * std::f32::consts::TAU / sr).min(1.0);
                    }
                    (l[0] * 5.0 + l[1] * 2.0 + l[2] * 0.8) * same
                }
                4 => speck.next(22.0) * 2.0,
                5 => speck.next(420.0) * 1.1 + self.band[k].next(r) * 0.22,
                _ => self.band[k].next(r) * same * 2.6 * (0.55 + 0.45 * (self.slow[1] * std::f64::consts::TAU).sin() as f32),
            }
        });
        [0, 1].map(|c| x[c] + self.tilt[c].next(n[2] + (n[c] - n[2]) * width) * gain)
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine, tone_level};
    use crate::audio::AudioBuf;

    const SR: u32 = 48_000;

    #[test]
    fn erosion_eats_the_highs() {
        let left = |hz: f32, kind: f32| {
            let y = render("karvus.erosion", &[("Amount", 60.0), ("Shaken by", kind)], &sine(hz, 0.5, 0.3, SR));
            tone_level(&y.channels[0], hz, SR) / 0.3
        };
        for kind in [0.0, 1.0, 2.0] {
            assert!(left(100.0, kind) > 0.97 && left(6000.0, kind) < 0.8, "{kind}: {} {}", left(100.0, kind), left(6000.0, kind));
        }
        // shaken by a sine: a partial on each side
        let y = render("karvus.erosion", &[("Shaken by", 0.0), ("Frequency", 1000.0), ("Amount", 25.0)], &sine(5000.0, 0.5, 0.3, SR));
        assert!(tone_level(&y.channels[0], 6000.0, SR) > 0.03 && tone_level(&y.channels[0], 4000.0, SR) > 0.03);
    }

    #[test]
    fn fewer_bits_leave_less() {
        let mut noise = crate::dsp::rt::Noise(5);
        let mut x = AudioBuf::new(2, SR as usize, SR);
        for i in 0..x.channels[0].len() {
            (x.channels[0][i], x.channels[1][i]) = (noise.next() * 0.3, noise.next() * 0.3);
        }
        let run = |set: &[(&str, f32)]| render("karvus.badmp3", set, &x);
        let zero = |b: &AudioBuf| b.channels[0].iter().zip(&x.channels[0]).map(|(a, b)| (a - b) * (a - b)).sum::<f32>().sqrt();
        let still = [("Chirping", 0.0), ("Joint stereo", 0.0)];
        let (good, bad) = (zero(&run(&[&still[..], &[("Bitrate", 192.0)]].concat())), zero(&run(&[&still[..], &[("Bitrate", 8.0)]].concat())));
        assert!(good < bad * 0.6, "{good} {bad}");
        // a tone lives through it
        let y = render("karvus.badmp3", &[("Bitrate", 8.0)], &sine(440.0, 1.0, 0.3, SR));
        assert!((tone_level(&y.channels[0], 440.0, SR) / 0.3 - 1.0).abs() < 0.15);
        // lost pieces are holes
        let y = render("karvus.badmp3", &[("Lost pieces", 60.0), ("When lost", 0.0)], &sine(440.0, 3.0, 0.3, SR));
        let holes = y.channels[0][4800..].chunks(480).filter(|c| rms(c) < 0.01).count();
        assert!(holes > 10, "{holes}");
    }

    #[test]
    fn stairs_mirror_and_smooth_does_not() {
        let mirror = |kind: f32| {
            let y = render("karvus.resampler", &[("Rate", 8000.0), ("Bits", 16.0), ("Between samples", kind)], &sine(1000.0, 0.5, 0.5, SR));
            tone_level(&y.channels[0], 7000.0, SR)
        };
        assert!(mirror(0.0) > 0.03 && mirror(1.0) < mirror(0.0) * 0.5 && mirror(2.0) < mirror(0.0) * 0.2, "{} {} {}", mirror(0.0), mirror(1.0), mirror(2.0));
        // a tone the rate can't hold comes back low, unless it is filtered first
        let back = |clean: f32| {
            let y = render("karvus.resampler", &[("Rate", 8000.0), ("Clean input", clean)], &sine(7000.0, 0.5, 0.5, SR));
            tone_level(&y.channels[0], 1000.0, SR)
        };
        assert!(back(0.0) > 0.2 && back(1.0) < back(0.0) * 0.15, "{} {}", back(0.0), back(1.0));
    }

    #[test]
    fn noise_follows_or_stays() {
        let none = AudioBuf::new(2, SR as usize, SR);
        for k in 0..7 {
            let l = |follow: f32| rms(&render("karvus.noiselayer", &[("Noise", k as f32), ("Level", -20.0), ("Follow the sound", follow)], &none).channels[0]);
            assert!(l(100.0) < 1e-6, "{k}");
            assert!((0.002..0.06).contains(&l(0.0)), "{k}: {}", l(0.0));
        }
    }
}
