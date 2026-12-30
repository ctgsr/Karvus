//! Echoes that differ by pitch range: Band Delay and Spectral Delay.

use super::each::{effect, Fx};
use super::Cx;
use crate::dsp::effects::{biquad_coeffs, choice, int, lin, log, toggle, ParamDesc};
use crate::dsp::fft::C32;
use crate::dsp::rt::cloud::pan;
use crate::dsp::rt::stft::Stft;
use crate::dsp::rt::{sane, sync_samples, Biquad, DelayLine, Noise, Smoother, SYNC_CHOICES};

// ---------------------------------------------------------------- band delay

const BANDS: usize = 16;
const COUNTS: &[&str] = &["4", "8", "16"];
const BAND_P: &[ParamDesc] = &[
    choice("Bands", COUNTS, 1.0),
    choice("Pattern", &["Rising", "Falling", "Out from the middle", "Every other", "Scattered"], 0.0),
    choice("Shortest sync", SYNC_CHOICES, 2.0),
    log("Shortest", 1.0, 2000.0, 80.0, "ms"),
    choice("Longest sync", SYNC_CHOICES, 5.0),
    log("Longest", 1.0, 4000.0, 600.0, "ms"),
    lin("Low feedback", 0.0, 95.0, 30.0, "%"),
    lin("High feedback", 0.0, 95.0, 55.0, "%"),
    lin("Spread", 0.0, 100.0, 70.0, "%"),
    log("From", 40.0, 1000.0, 90.0, "Hz"),
    log("To", 1000.0, 18_000.0, 12_000.0, "Hz"),
    int("Seed", 0.0, 99.0, 1.0),
    lin("Mix", 0.0, 100.0, 45.0, "%"),
];
effect!(BAND: Bands, BAND_P, "karvus.banddelay", "Band Delay", "Space", 0, "Splits the sound into up to 16 bands and gives each an echo of its own: a drum hit becomes a run up or down the spectrum. Pattern says which band waits how long, between Shortest and Longest; the lows and highs can repeat for different times.");

#[derive(Default)]
struct Bands {
    band: Vec<[[Biquad; 2]; 2]>,
    line: Vec<[DelayLine; 2]>,
    late: [Smoother; BANDS],
    to: [f32; BANDS],
    fb: [f32; BANDS],
    side: [[f32; 2]; BANDS],
    many: usize,
}

impl Fx for Bands {
    const REST: f32 = 9.0;
    fn reset(&mut self, sr: f32) {
        self.band = vec![Default::default(); BANDS];
        self.line = (0..BANDS)
            .map(|_| {
                let mut l: [DelayLine; 2] = Default::default();
                l.iter_mut().for_each(|l| l.resize((sr * 8.0) as usize));
                l
            })
            .collect();
        self.late.iter_mut().for_each(|s| s.reset(sr, 80.0));
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        let sr = cx.sr;
        let n = [4, 8, 16][p[0] as usize];
        if n != self.many {
            self.many = n;
            self.band.iter_mut().flatten().flatten().for_each(|b| b.clear());
        }
        let time = |s: f32, ms: f32| sync_samples(s as usize, ms, cx.transport, sr).clamp(1.0, sr * 7.9);
        let (short, long) = (time(p[2], p[3]), time(p[4], p[5]));
        let mut dice = Noise(0x0BAD_DE1A ^ (p[11] as u32 * 7919 + 1));
        let wide = (p[10] / p[9]).powf(1.0 / n as f32);
        // (neighbours meet where each is 3 dB down)
        let q = 1.0 / (wide.sqrt() - 1.0 / wide.sqrt()) * 0.8;
        for k in 0..n {
            let hz = p[9] * wide.powf(k as f32 + 0.5);
            let c = biquad_coeffs(2, hz.min(sr * 0.45), q, 0.0, sr);
            self.band[k].iter_mut().flatten().for_each(|b| b.c = c);
            let t = k as f32 / (n - 1) as f32;
            let place = match p[1] as usize {
                0 => t,
                1 => 1.0 - t,
                2 => (2.0 * t - 1.0).abs(),
                3 => (k % 2) as f32 * 0.7 + 0.3 * t,
                _ => 0.5 + 0.5 * dice.next(),
            };
            self.to[k] = short + (long - short) * place;
            self.fb[k] = (p[6] + (p[7] - p[6]) * t) / 100.0;
            self.side[k] = pan(p[8] / 100.0 * if k % 2 == 0 { -1.0 } else { 1.0 }).map(|g| g * 1.25);
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let mut y = [0.0; 2];
        for k in 0..self.many {
            let late = self.late[k].next(self.to[k]);
            for c in 0..2 {
                let [a, b] = &mut self.band[k][c];
                let v = b.next(a.next(x[c]));
                let e = self.line[k][c].read(late + 1.0);
                self.line[k][c].write(sane(v + e * self.fb[k]));
                y[c] += e * self.side[k][c];
            }
        }
        y
    }
}

// ---------------------------------------------------------------- spectral delay

const SPEC_P: &[ParamDesc] = &[
    choice("Sync", SYNC_CHOICES, 4.0),
    log("Time", 20.0, 3000.0, 400.0, "ms"),
    lin("Tilt", -100.0, 100.0, 60.0, "%"),
    lin("Scatter", 0.0, 100.0, 0.0, "%"),
    lin("Feedback", 0.0, 98.0, 50.0, "%"),
    lin("Smear", 0.0, 100.0, 20.0, "%"),
    toggle("Freeze", false),
    log("High cut", 500.0, 20_000.0, 14_000.0, "Hz"),
    lin("Mix", 0.0, 100.0, 45.0, "%"),
];
effect!(SPEC: Spec, SPEC_P, "karvus.spectraldelay", "Spectral Delay", "Spectral", 0, "Every partial has its own echo time. Tilt above 0 lets the highs come later, below 0 the lows, so sounds slide apart into a sweep; Scatter gives each a random time. Smear washes the repeats out, Freeze holds what is going round.");

const SPEC_SECS: f32 = 3.2;

#[derive(Default)]
struct Spec {
    st: Stft,
    /// The frames of the last seconds, one after another, per side.
    ring: [Vec<C32>; 2],
    frames: usize,
    w: usize,
    dice: Vec<f32>,
    noise: Noise,
    set: [f32; 6],
    freeze: bool,
    sr: f32,
}

impl Fx for Spec {
    const REST: f32 = 4.0;
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.st.resize(Stft::size_for(sr, 40.0));
        let hop = self.st.size() / 4;
        self.frames = (sr * SPEC_SECS) as usize / hop + 2;
        let n = self.frames * self.st.bins();
        self.ring = [vec![C32::default(); n], vec![C32::default(); n]];
        let mut d = Noise(0x5CA7_7E12);
        // (neighbours in a partial stay together: a value for every four bins)
        let few: Vec<f32> = (0..self.st.bins() / 4 + 1).map(|_| 0.5 + 0.5 * d.next()).collect();
        self.dice = (0..self.st.bins()).map(|k| few[k / 4]).collect();
        self.noise = Noise(0x53EA_0001);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        let hop = self.st.size() as f32 / 4.0;
        self.set = [sync_samples(p[0] as usize, p[1], cx.transport, cx.sr).min(cx.sr * SPEC_SECS) / hop, p[2] / 100.0, p[3] / 100.0, p[4] / 100.0, p[5] / 100.0, p[7]];
        self.freeze = p[6] > 0.5;
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [time, tilt, scatter, fb, smear, high] = self.set;
        let (frames, freeze) = (self.frames, self.freeze);
        let (ring, w, dice, noise) = (&mut self.ring, &mut self.w, &self.dice, &mut self.noise);
        let bin = self.sr / self.st.size() as f32;
        let hop = self.st.size() as f32 / 4.0;
        self.st.next(x, hop, false, |spec| {
            let bins = spec[0].len();
            for k in 0..bins {
                let hz = (k as f32 * bin).max(40.0);
                // 0 at 40 Hz, 1 at the top
                let t = ((hz / 40.0).log2() / 9.0).min(1.0);
                let place = if tilt >= 0.0 { 1.0 - tilt * (1.0 - t) } else { 1.0 + tilt * t };
                let place = place * (1.0 - scatter * dice[k]);
                let late = ((time * place).round() as usize).clamp(1, frames - 1);
                let from = (*w + frames - late) % frames * bins + k;
                // smearing turns the phases of what comes back
                let turn = if smear > 0.0 { noise.next() * std::f32::consts::PI * smear } else { 0.0 };
                let by = C32 { re: turn.cos(), im: turn.sin() };
                let g = if hz > high { (high / hz).powi(3) } else { 1.0 };
                for (s, ring) in spec.iter_mut().zip(ring.iter_mut()) {
                    let old = ring[from] * by;
                    ring[*w * bins + k] = if freeze { old } else { s[k] + old * (fb * g) };
                    s[k] = old * g;
                }
            }
            *w = (*w + 1) % frames;
        })
    }
    fn latency(&self, _p: &[f32]) -> usize {
        self.st.latency()
    }
    fn most_latency(&self) -> usize {
        self.st.latency()
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms};
    use crate::audio::AudioBuf;

    const SR: u32 = 48_000;

    /// When the part around `hz` comes, in seconds (its middle).
    fn comes(id: &str, set: &[(&str, f32)], hz: f32) -> f32 {
        let mut x = AudioBuf::new(2, 120_000, SR);
        x.channels.iter_mut().for_each(|c| c[0] = 1.0);
        let y = render(id, set, &x);
        let mut b = crate::dsp::rt::Biquad::new(crate::dsp::effects::biquad_coeffs(2, hz, 4.0, 0.0, SR as f32));
        let v: Vec<f32> = y.channels[0].iter().map(|v| b.next(*v)).collect();
        let sum: f64 = v.iter().map(|v| (v * v) as f64).sum::<f64>() + 1e-15;
        (v.iter().enumerate().map(|(i, v)| i as f64 * (v * v) as f64).sum::<f64>() / sum / 48_000.0) as f32
    }

    #[test]
    fn bands_come_one_by_one() {
        let set = [("Mix", 100.0), ("Low feedback", 0.0), ("High feedback", 0.0), ("Spread", 0.0)];
        let (low, high) = (comes("karvus.banddelay", &set, 150.0), comes("karvus.banddelay", &set, 8000.0));
        assert!(low < 0.3 && high > 0.8, "{low} {high}");
        let down = [&set[..], &[("Pattern", 1.0)]].concat();
        assert!(comes("karvus.banddelay", &down, 150.0) > comes("karvus.banddelay", &down, 8000.0) + 0.4);
        // all bands together are about as loud as the sound
        let mut n = crate::dsp::rt::Noise(3);
        let mut x = AudioBuf::new(2, 96_000, SR);
        for i in 0..96_000 {
            let v = n.next() * 0.3;
            x.channels.iter_mut().for_each(|c| c[i] = v);
        }
        for k in 0..3 {
            let y = render("karvus.banddelay", &[&set[..], &[("Bands", k as f32)]].concat(), &x);
            let r = rms(&y.channels[0][60_000..]) / 0.173;
            assert!((0.4..1.3).contains(&r), "{k}: {r}");
        }
    }

    #[test]
    fn partials_come_apart() {
        let set = [("Mix", 100.0), ("Feedback", 0.0), ("Smear", 0.0), ("Tilt", 100.0)];
        let (low, high) = (comes("karvus.spectraldelay", &set, 150.0), comes("karvus.spectraldelay", &set, 9000.0));
        assert!(low < 0.2 && (0.3..0.6).contains(&high), "{low} {high}");
    }
}
