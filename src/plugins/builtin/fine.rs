//! Mixing in fine lines of the spectrum: Resonance Tamer and Spectral Compressor.

use super::each::{effect, Fx};
use super::Cx;
use crate::dsp::effects::{choice, lin, log, toggle, ParamDesc};
use crate::dsp::fft::C32;
use crate::dsp::rt::stft::Stft;
use crate::dsp::rt::{db_to_gain, limit::squeeze};

#[inline]
fn power(v: C32) -> f32 {
    v.re * v.re + v.im * v.im
}
/// The power of a partial as dB below full scale (`n`: the size of the frame).
#[inline]
fn level(p: f32, n: f32) -> f32 {
    10.0 * (p * 16.0 / (n * n)).max(1e-14).log10()
}
/// Smoothing per frame for a time in ms.
fn per_frame(ms: f32, hop: f32, sr: f32) -> f32 {
    (-hop / (ms.max(0.1) * 0.001 * sr)).exp()
}

// ---------------------------------------------------------------- resonance tamer

const TAMER_P: &[ParamDesc] = &[
    lin("Depth", 0.0, 100.0, 50.0, "%"),
    lin("Sensitivity", 0.0, 100.0, 50.0, "%"),
    lin("Sharpness", 0.0, 100.0, 50.0, "%"),
    log("Quickness", 5.0, 500.0, 60.0, "ms"),
    log("From", 20.0, 10_000.0, 150.0, "Hz"),
    log("To", 500.0, 20_000.0, 16_000.0, "Hz"),
    toggle("Only what is taken", false),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(TAMER: Tamer, TAMER_P, "karvus.tamer", "Resonance Tamer", "Mixing", 1, "Listens for partials that stick out of their surroundings (whistling, ringing, harshness, boxy rooms) and turns down just those, only while they do. Sharpness is how narrow a peak has to be. Listen to what is taken: it should sound ugly, not like the voice.");

#[derive(Default)]
struct Tamer {
    st: Stft,
    db: Vec<f32>,
    sum: Vec<f64>,
    cut: Vec<f32>,
    set: [f32; 5],
    only: bool,
    most: f32,
    sr: f32,
}

impl Fx for Tamer {
    const REST: f32 = 0.5;
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.st.resize(Stft::size_for(sr, 40.0));
        let bins = self.st.bins();
        (self.db, self.sum, self.cut) = (vec![0.0; bins], vec![0.0; bins + 1], vec![0.0; bins]);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.set = [p[0] / 100.0, 12.0 - 11.0 * p[1] / 100.0, 1.2 * 0.2f32.powf(p[2] / 100.0), p[3], p[4]];
        self.only = p[6] > 0.5;
        self.most = 0.0;
    }
    fn next(&mut self, x: [f32; 2], _i: usize, cx: &Cx) -> [f32; 2] {
        let [depth, over, wide, ms, from] = self.set;
        let to = cx.p[5];
        let n = self.st.size() as f32;
        let (hop, bin) = (n / 4.0, self.sr / n);
        let (down, up) = (per_frame(ms * 0.25, hop, self.sr), per_frame(ms, hop, self.sr));
        let (db, sum, cut, only, most) = (&mut self.db, &mut self.sum, &mut self.cut, self.only, &mut self.most);
        self.st.next(x, hop, false, |spec| {
            let bins = db.len();
            for k in 0..bins {
                let p = power(spec[0][k]).max(power(spec[1][k])) + 1e-9;
                db[k] = level(p, n);
                sum[k + 1] = sum[k] + p as f64;
            }
            let side = 2f32.powf(wide * 0.5);
            // (wide enough for the next partials of a voice: they are company, not surroundings to stick out of)
            let reach = ((320.0 / bin) as usize).max(8);
            for k in 0..bins {
                let hz = k as f32 * bin;
                // the surroundings, without the partial itself and its skirts
                let a = ((k as f32 / side) as usize).min(k.saturating_sub(reach));
                let b = ((k as f32 * side) as usize + 1).max(k + reach).min(bins);
                let (c, d) = (k.saturating_sub(3).max(a), (k + 4).min(b));
                let rest = (sum[b] - sum[a] - (sum[d] - sum[c])).max(0.0) / (b - a - (d - c)).max(1) as f64;
                let out = (db[k] - level(rest as f32, n) - 4.0 - over).max(0.0);
                let inside = hz >= from && hz <= to && db[k] > -90.0;
                let want = if inside { (out * 1.4 * depth).min(30.0 * depth) } else { 0.0 };
                let s = if want > cut[k] { down } else { up };
                cut[k] = want + (cut[k] - want) * s;
                *most = most.max(cut[k]);
            }
            for k in 0..bins {
                // (neighbours share: a cut one line wide would ring)
                let c = 0.25 * cut[k.saturating_sub(1)] + 0.5 * cut[k] + 0.25 * cut[(k + 1).min(bins - 1)];
                let g = db_to_gain(-c);
                let g = if only { 1.0 - g } else { g };
                spec[0][k] = spec[0][k] * g;
                spec[1][k] = spec[1][k] * g;
            }
        })
    }
    fn latency(&self, _p: &[f32]) -> usize {
        self.st.latency()
    }
    fn most_latency(&self) -> usize {
        self.st.latency()
    }
    fn end(&mut self, cx: &Cx) {
        cx.shared.peak_meter(0, self.most);
    }
}

// ---------------------------------------------------------------- spectral compressor

const COMP_P: &[ParamDesc] = &[
    choice("Towards", &["A slope", "The sidechain"], 0.0),
    lin("Threshold", -90.0, 0.0, -42.0, "dB"),
    lin("Slope", -12.0, 6.0, -4.5, "dB/oct"),
    lin("Down", 1.0, 20.0, 4.0, ":1"),
    lin("Up", 1.0, 20.0, 1.0, ":1"),
    lin("Most up", 0.0, 36.0, 12.0, "dB"),
    log("Attack", 1.0, 500.0, 30.0, "ms"),
    log("Release", 5.0, 2000.0, 150.0, "ms"),
    lin("Sidechain offset", -30.0, 30.0, 0.0, "dB"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(COMP: Comp, COMP_P, "karvus.spectralcomp", "Spectral Compressor", "Spectral", 1, "A compressor for every partial. Down flattens what is above the slope, Up lifts what is below it: gently it evens a mix out, hard it turns everything into a dense, glassy wall. Towards the sidechain it gives a sound the spectrum of another track.");

#[derive(Default)]
struct Comp {
    st: Stft,
    key: Stft,
    other: Vec<f32>,
    env: Vec<f32>,
    g: Vec<f32>,
    set: [f32; 9],
    most: f32,
    sr: f32,
}

impl Fx for Comp {
    const REST: f32 = 0.5;
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        let n = Stft::size_for(sr, 40.0);
        self.st.resize(n);
        self.key.resize(n);
        let bins = self.st.bins();
        (self.other, self.env, self.g) = (vec![0.0; bins], vec![0.0; bins], vec![0.0; bins]);
    }
    fn prep(&mut self, cx: &Cx) {
        self.set.copy_from_slice(&cx.p[..9]);
        self.most = 0.0;
    }
    fn next(&mut self, x: [f32; 2], i: usize, cx: &Cx) -> [f32; 2] {
        let [towards, threshold, slope, down, up, most_up, attack, release, offset] = self.set;
        let n = self.st.size() as f32;
        let (hop, bin) = (n / 4.0, self.sr / n);
        let (a, r) = (per_frame(attack, hop, self.sr), per_frame(release, hop, self.sr));
        let other = &mut self.other;
        // (both analyses run in step)
        let k = cx.key.map_or([0.0; 2], |k| [k[0][i], k[1][i]]);
        self.key.next(k, hop, false, |spec| {
            for (o, (l, r)) in other.iter_mut().zip(spec[0].iter().zip(&spec[1])) {
                let p = power(*l).max(power(*r));
                *o = p + (*o - p) * if p > *o { 0.3 } else { 0.8 };
            }
        });
        let follow = towards > 0.5 && cx.key.is_some();
        let (env, gains, most) = (&mut self.env, &mut self.g, &mut self.most);
        self.st.next(x, hop, false, |spec| {
            let bins = env.len();
            for k in 0..bins {
                let p = power(spec[0][k]).max(power(spec[1][k]));
                env[k] = p + (env[k] - p) * if p > env[k] { a } else { r };
                let db = level(env[k], n);
                let to = if follow { level(other[k], n) + offset } else { threshold + slope * ((k as f32 * bin).max(20.0) / 1000.0).log2() };
                let press = squeeze(db, to, down, 6.0);
                let lift = if up > 1.0 { ((to - db).max(0.0) * (1.0 - 1.0 / up)).min(most_up) * ((db + 105.0) / 20.0).clamp(0.0, 1.0) } else { 0.0 };
                gains[k] = (press + lift).max(-60.0);
                *most = most.max(-gains[k]);
            }
            for k in 0..bins {
                // (a lift is shared with the neighbours; what is pressed goes all the way)
                let c = 0.25 * gains[k.saturating_sub(1)] + 0.5 * gains[k] + 0.25 * gains[(k + 1).min(bins - 1)];
                let g = db_to_gain(c.min(gains[k]));
                spec[0][k] = spec[0][k] * g;
                spec[1][k] = spec[1][k] * g;
            }
        })
    }
    fn latency(&self, _p: &[f32]) -> usize {
        self.st.latency()
    }
    fn most_latency(&self) -> usize {
        self.st.latency()
    }
    fn end(&mut self, cx: &Cx) {
        cx.shared.peak_meter(0, self.most);
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, tone_level};
    use crate::audio::AudioBuf;

    const SR: u32 = 48_000;

    /// Noise with a whistle in it.
    fn whistle() -> AudioBuf {
        let mut n = crate::dsp::rt::Noise(9);
        let mut x = AudioBuf::new(2, 96_000, SR);
        for i in 0..96_000 {
            let v = n.next() * 0.1 + 0.2 * (i as f32 * 2500.0 * std::f32::consts::TAU / 48_000.0).sin();
            x.channels.iter_mut().for_each(|c| c[i] = v);
        }
        x
    }

    #[test]
    fn a_whistle_is_taken_out() {
        let x = whistle();
        let y = render("karvus.tamer", &[("Depth", 100.0), ("Sensitivity", 70.0)], &x);
        let part = |b: &AudioBuf, hz: f32| tone_level(&b.channels[0][24_000..], hz, SR);
        assert!(part(&y, 2500.0) < part(&x, 2500.0) * 0.25, "{} {}", part(&x, 2500.0), part(&y, 2500.0));
        let mut plain = whistle();
        let mut n = crate::dsp::rt::Noise(9);
        plain.channels.iter_mut().for_each(|c| c.fill(0.0));
        for i in 0..96_000 {
            let v = n.next() * 0.1;
            plain.channels.iter_mut().for_each(|c| c[i] = v);
        }
        let z = render("karvus.tamer", &[], &plain);
        let kept = rms(&z.channels[0][24_000..]) / rms(&plain.channels[0][24_000..]);
        assert!(kept > 0.85, "noise is left alone: {kept}");
    }

    #[test]
    fn partials_go_to_the_slope() {
        let x = whistle();
        let part = |b: &AudioBuf| tone_level(&b.channels[0][48_000..], 2500.0, SR);
        // (at -14 dB, against -40 at 2.5 kHz without a slope)
        let y = render("karvus.spectralcomp", &[("Slope", 0.0), ("Threshold", -40.0), ("Down", 20.0)], &x);
        let db = 20.0 * part(&y).log10();
        assert!((-41.0..-34.0).contains(&db), "{db}");
        let up = render("karvus.spectralcomp", &[("Slope", 0.0), ("Threshold", -20.0), ("Down", 1.0), ("Up", 4.0)], &x);
        assert!(rms(&up.channels[0][48_000..]) > rms(&x.channels[0][48_000..]) * 1.1);
    }
}
