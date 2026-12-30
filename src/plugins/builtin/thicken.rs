//! More of the same voice: Octaver, Unison and Doubler.

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{biquad_coeffs, choice, int, lin, log, ParamDesc};
use crate::dsp::rt::shift::{Grains, Past, Splice};
use crate::dsp::rt::track::{lowest, Track, RANGES};
use crate::dsp::rt::{db_to_gain, Biquad, DcBlock, Noise, Smoother};
use crate::plugins::MidiEvent;

fn cents(c: f32) -> f32 {
    2f32.powf(c / 1200.0)
}
const OFF: f32 = -48.0;
fn gain(db: f32) -> f32 {
    if db <= OFF { 0.0 } else { db_to_gain(db) }
}

// ---------------------------------------------------------------- octaver

const OCTAVER_P: &[ParamDesc] = &[
    choice("Mode", &["Voice", "Chords", "Divider"], 0.0),
    lin("Two down", OFF, 6.0, OFF, "dB"),
    lin("One down", OFF, 6.0, -6.0, "dB"),
    lin("Dry", OFF, 6.0, 0.0, "dB"),
    lin("One up", OFF, 6.0, OFF, "dB"),
    log("Tone", 100.0, 18_000.0, 6000.0, "Hz"),
    choice("Range", RANGES, 1.0),
];

pub static OCTAVER: Desc = Desc {
    id: "karvus.octaver",
    name: "Octaver",
    category: "Voice",
    instrument: false,
    help: "The same line one and two octaves down and one up. Voice keeps the throat, so a low copy sounds like a deeper singer. Chords takes any sound. Divider is the old pedal: it halves the waves themselves, buzzy and fast, one note at a time. Tone darkens the copies.",
    params: OCTAVER_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Octaver::default()),
};

#[derive(Default)]
struct Octaver {
    past: Past,
    track: Track,
    grains: [Grains; 3],
    heads: [Splice; 3],
    /// Divider: the lowest part of the sound, which side it was on, and the two halved squares.
    low: [Biquad; 2],
    above: bool,
    flip: [f32; 2],
    even: DcBlock,
    level: [Smoother; 4],
    tone: [[Biquad; 2]; 2],
    made: f32,
    sr: f32,
}

impl Dsp for Octaver {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, flip: [1.0; 2], ..Default::default() };
        self.past.resize(Grains::late(lowest(2.0), sr) as usize + Splice::room(0.04 * sr, sr));
        self.track.resize(sr);
        self.even.reset(sr);
        self.grains.iter_mut().for_each(|g| g.resize(sr));
        self.level.iter_mut().for_each(|l| l.reset(sr, 15.0));
        for b in self.low.iter_mut() {
            b.c = biquad_coeffs(0, 220.0, 0.707, 0.0, sr);
        }
    }

    fn latency(&self, p: &[f32]) -> usize {
        if p[0] < 0.5 { Grains::late(lowest(p[6]), self.sr) as usize } else { 0 }
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        let mode = p[0].round() as i32;
        let low = lowest(p[6]);
        self.track.set_lowest(low);
        let late = if mode == 0 { Grains::late(low, sr) } else { 0.0 };
        if p[5] != self.made {
            self.made = p[5];
            let c = biquad_coeffs(0, p[5].min(sr * 0.45), 0.707, 0.0, sr);
            self.tone.iter_mut().flatten().for_each(|b| b.c = c);
        }
        let want = [gain(p[1]), gain(p[2]), gain(p[4]), gain(p[3])];
        let range = 1.3 * sr / low;
        let [ol, or] = output;
        for i in 0..ol.len() {
            let x = [input[0][i], input[1][i]];
            self.past.push(x);
            let mut y = [0.0; 2];
            if mode == 0 {
                self.track.push(0.5 * (x[0] + x[1]));
            }
            if mode == 2 {
                let m = self.low.iter_mut().fold(0.5 * (x[0] + x[1]), |v, b| b.next(v));
                // (it must cross clearly, or hiss would count as waves)
                let was = self.above;
                self.above = if was { m > -0.001 } else { m > 0.001 };
                if self.above && !was {
                    self.flip[0] = -self.flip[0];
                    if self.flip[0] > 0.0 {
                        self.flip[1] = -self.flip[1];
                    }
                }
                let (g2, g1, up) = (self.level[0].next(want[0]), self.level[1].next(want[1]), self.level[2].next(want[2]));
                // (a wave folded over is an octave up)
                let v = m * self.flip[0] * g1 + m * self.flip[0] * self.flip[1] * g2 + self.even.next(m.abs()) * 1.5 * up;
                y = [v * 1.4; 2];
            } else {
                let hz = self.track.at(late);
                for (k, ratio) in [0.25, 0.5, 2.0].into_iter().enumerate() {
                    let g = self.level[k].next(want[k]);
                    if g < 1e-5 {
                        continue;
                    }
                    let c = if mode == 0 { self.grains[k].next(&self.past, late, hz, sr, ratio, 1.0) } else { self.heads[k].next(&self.past, ratio, 0.0, range, sr) };
                    y = [y[0] + c[0] * g, y[1] + c[1] * g];
                }
            }
            let dry = self.level[3].next(want[3]);
            let x = self.past.sample(self.past.now() - late as i64);
            let [a, b] = &mut self.tone;
            ol[i] = x[0] * dry + a.iter_mut().fold(y[0], |v, b| b.next(v));
            or[i] = x[1] * dry + b.iter_mut().fold(y[1], |v, b| b.next(v));
        }
    }
}

// ---------------------------------------------------------------- unison

const MOST: usize = 8;

const UNISON_P: &[ParamDesc] = &[
    int("Copies", 2.0, MOST as f32, 5.0),
    lin("Detune", 0.0, 100.0, 18.0, "ct"),
    lin("Spread", 0.0, 100.0, 80.0, "%"),
    lin("Blend", 0.0, 100.0, 60.0, "%"),
    choice("Octaves", &["None", "One copy up", "One copy down", "Up and down"], 0.0),
    lin("Loosen", 0.0, 30.0, 8.0, "ms"),
    lin("Output", -24.0, 12.0, 0.0, "dB"),
];

pub static UNISON: Desc = Desc {
    id: "karvus.unison",
    name: "Unison",
    category: "Voice",
    instrument: false,
    help: "Two to eight copies of any sound, each a steady few cents away, like the unison of a synth. Nothing swings back and forth as in a chorus. Spread sets them apart in stereo, Loosen in time.",
    params: UNISON_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Unison::default()),
};

#[derive(Default)]
struct Unison {
    past: Past,
    heads: [Splice; MOST],
    level: [Smoother; 2],
    sr: f32,
}

impl Dsp for Unison {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, ..Default::default() };
        self.past.resize(Splice::room(0.07 * sr, sr));
        self.level.iter_mut().for_each(|l| l.reset(sr, 20.0));
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        let n = (p[0].round() as usize).clamp(2, MOST);
        let (blend, out) = (p[3] / 100.0, db_to_gain(p[6]));
        // apart from each other their loudness adds up as noise does
        let wet = (blend * std::f32::consts::FRAC_PI_2).sin() / (n as f32).sqrt() * out;
        let dry = (blend * std::f32::consts::FRAC_PI_2).cos() * out;
        let octave = p[4].round() as i32;
        let copies: [(f32, f32, f32); MOST] = std::array::from_fn(|k| {
            // -1..1, denser in the middle; neighbours in pitch are far apart in stereo
            let at = 2.0 * k as f32 / (n - 1) as f32 - 1.0;
            let mut r = cents(p[1] * at * (0.6 + 0.4 * at.abs()));
            if k == 1 && octave & 1 == 1 {
                r *= 2.0;
            }
            if k == n - 2 && octave & 2 == 2 || n == 2 && k == 0 && octave == 2 {
                r *= 0.5;
            }
            let place = k * [1, 1, 1, 1, 3, 2, 5, 3, 3][n] % n;
            let side = (2.0 * place as f32 / (n - 1) as f32 - 1.0) * p[2] / 100.0;
            (r, side, p[5] * 0.001 * sr * ((k * 5) % n) as f32 / n as f32)
        });
        let [ol, or] = output;
        for i in 0..ol.len() {
            let x = [input[0][i], input[1][i]];
            self.past.push(x);
            let mut y = [0.0; 2];
            for (h, (ratio, side, near)) in self.heads.iter_mut().zip(copies).take(n) {
                let c = h.next(&self.past, ratio, near, 0.028 * sr, sr);
                // (towards one side the other channel moves over, so nothing is lost)
                let (l, r) = if side < 0.0 { (c[0] - c[1] * side, c[1] * (1.0 + side)) } else { (c[0] * (1.0 - side), c[1] + c[0] * side) };
                y = [y[0] + l, y[1] + r];
            }
            let (d, w) = (self.level[0].next(dry), self.level[1].next(wet));
            ol[i] = x[0] * d + y[0] * w;
            or[i] = x[1] * d + y[1] * w;
        }
    }
}

// ---------------------------------------------------------------- doubler

const DOUBLER_P: &[ParamDesc] = &[
    lin("Detune", 0.0, 50.0, 9.0, "ct"),
    lin("Delay", 1.0, 60.0, 18.0, "ms"),
    lin("Drift", 0.0, 100.0, 40.0, "%"),
    lin("Width", 0.0, 100.0, 100.0, "%"),
    log("Low cut", 20.0, 1000.0, 120.0, "Hz"),
    lin("Dry", OFF, 6.0, 0.0, "dB"),
    lin("Takes", OFF, 6.0, -5.0, "dB"),
];

pub static DOUBLER: Desc = Desc {
    id: "karvus.doubler",
    name: "Doubler",
    category: "Voice",
    instrument: false,
    help: "Two more takes of the same voice, one on each side: a little higher and a little lower, a little late, and never quite as late or as much as a moment ago. Drift is how much a singer strays between takes.",
    params: DOUBLER_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Doubler::default()),
};

#[derive(Default)]
struct Doubler {
    past: Past,
    heads: [Splice; 2],
    /// Where each take strays to in time and pitch, and where it is now.
    to: [[f32; 2]; 2],
    now: [[f32; 2]; 2],
    random: Noise,
    next: f32,
    cut: [Biquad; 2],
    made: f32,
    level: [Smoother; 2],
    sr: f32,
}

impl Dsp for Doubler {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, random: Noise(0x0D0B_1E57), ..Default::default() };
        self.past.resize(Splice::room(0.13 * sr, sr));
        self.level.iter_mut().for_each(|l| l.reset(sr, 20.0));
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        let drift = p[2] / 100.0;
        if p[4] != self.made {
            self.made = p[4];
            let c = biquad_coeffs(1, p[4], 0.707, 0.0, sr);
            self.cut.iter_mut().for_each(|b| b.c = c);
        }
        let (dry, wet) = (gain(p[5]), gain(p[6]));
        let side = p[3] / 100.0;
        let [ol, or] = output;
        let slow = 3.0 / sr;
        for i in 0..ol.len() {
            let x = [input[0][i], input[1][i]];
            self.past.push(x);
            self.next -= 1.0;
            if self.next <= 0.0 {
                self.next = 0.3 * sr * (1.3 + self.random.next());
                self.to.iter_mut().flatten().for_each(|v| *v = self.random.next());
            }
            let mut takes = [0.0; 2];
            for k in 0..2 {
                for v in 0..2 {
                    self.now[k][v] += (self.to[k][v] - self.now[k][v]) * slow;
                }
                let [t, c] = self.now[k];
                let way = if k == 0 { -1.0 } else { 1.0 };
                let ratio = cents(way * p[0] + c * drift * 14.0);
                // (its room is short, so it stays about as late as asked)
                let near = (p[1] * (if k == 0 { 1.0 } else { 0.72 }) * (1.0 + 0.5 * t * drift) * 0.001 * sr).max(0.0);
                let y = self.heads[k].next(&self.past, ratio, near, 0.018 * sr, sr);
                takes[k] = self.cut[k].next(0.5 * (y[0] + y[1]));
            }
            let (d, w) = (self.level[0].next(dry), self.level[1].next(wet));
            let mid = 0.5 * (1.0 - side);
            ol[i] = x[0] * d + (takes[0] * (1.0 - mid) + takes[1] * mid) * w;
            or[i] = x[1] * d + (takes[1] * (1.0 - mid) + takes[0] * mid) * w;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine, tone_level};
    use super::*;
    use crate::audio::AudioBuf;
    use crate::dsp::rt::track::tests::voice;

    const SR: u32 = 48_000;

    fn sung(hz: f32) -> AudioBuf {
        let v = voice(SR as f32, SR as usize, |_| hz);
        let mut b = AudioBuf::new(2, v.len(), SR);
        b.channels = vec![v.clone(), v];
        b
    }
    fn pitch(b: &AudioBuf) -> f32 {
        let mut t = Track::default();
        t.resize(SR as f32);
        t.set_lowest(lowest(2.0));
        b.channels[0].iter().for_each(|x| t.push(*x));
        t.at(0.0)
    }

    #[test]
    fn octaves_are_octaves() {
        for mode in 0..3 {
            for (name, ratio) in [("One down", 0.5), ("One up", 2.0), ("Two down", 0.25)] {
                let hz = 220.0;
                // (a tone for the divider, which halves what it is given)
                let x = if mode == 2 { sine(hz, 1.0, 0.4, SR) } else { sung(hz) };
                let y = render("karvus.octaver", &[("Mode", mode as f32), ("Dry", OFF), ("One down", OFF), (name, 0.0)], &x);
                let off = 1200.0 * (pitch(&y) / (hz * ratio)).log2();
                let level = 20.0 * (rms(&y.channels[0][9600..]) / rms(&x.channels[0][9600..])).log10();
                assert!(off.abs() < 12.0 && level.abs() < 9.0, "mode {mode}, {name}: {off} cents, {level} dB");
            }
        }
    }

    #[test]
    fn unison_is_steady() {
        // two copies of a tone sit where they should, and nowhere else
        let x = sine(440.0, 3.0, 0.4, SR);
        let y = render("karvus.unison", &[("Copies", 2.0), ("Detune", 20.0), ("Blend", 100.0), ("Spread", 100.0)], &x);
        let (up, down) = (440.0 * cents(20.0), 440.0 * cents(-20.0));
        for (c, own, other) in [(0, down, up), (1, up, down)] {
            let (a, b, mid) = (tone_level(&y.channels[c], own, SR), tone_level(&y.channels[c], other, SR), tone_level(&y.channels[c], 440.0, SR));
            assert!(a > 0.2 && a > 4.0 * b && a > 4.0 * mid, "channel {c}: {a} {b} {mid}");
        }
        // every number of copies is about as loud
        for n in 2..=8 {
            let y = render("karvus.unison", &[("Copies", n as f32), ("Blend", 100.0)], &sung(200.0));
            let db = 20.0 * (rms(&y.channels[0][9600..]) / rms(&sung(200.0).channels[0][9600..])).log10();
            assert!(db.abs() < 5.0, "{n}: {db} dB");
        }
    }

    #[test]
    fn takes_differ_left_and_right() {
        let x = sung(200.0);
        let y = render("karvus.doubler", &[("Dry", OFF), ("Takes", 0.0), ("Drift", 0.0), ("Detune", 20.0)], &x);
        let one = |c: usize| {
            let mut b = y.clone();
            b.channels.swap(0, c);
            1200.0 * (pitch(&b) / 200.0).log2()
        };
        assert!((one(0) + 20.0).abs() < 4.0 && (one(1) - 20.0).abs() < 4.0, "{} {}", one(0), one(1));
        // alone, the voice is untouched
        let y = render("karvus.doubler", &[("Takes", OFF)], &x);
        assert!(y.channels[0].iter().zip(&x.channels[0]).all(|(a, b)| (a - b).abs() < 1e-6));
    }
}
