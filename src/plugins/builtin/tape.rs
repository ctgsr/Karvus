//! Machines that wear out: Tape, Cassette and Vinyl.

use super::each::{effect, Fx};
use super::Cx;
use crate::dsp::effects::{biquad_coeffs, choice, lin, toggle, ParamDesc};
use crate::dsp::rt::wear::{Drops, Specks, Wobble};
use crate::dsp::rt::{db_to_gain, DcBlock, DelayLine, EnvFollower, Biquad, Noise, Oversampler};

const PI2: f32 = std::f32::consts::TAU;

// ---------------------------------------------------------------- tape

const TAPE_P: &[ParamDesc] = &[
    lin("Drive", 0.0, 30.0, 8.0, "dB"),
    lin("Bias", -100.0, 100.0, 0.0, "%"),
    choice("Speed", &["Slow", "Normal", "Fast"], 1.0),
    lin("Head bump", 0.0, 9.0, 2.5, "dB"),
    lin("Wear", 0.0, 100.0, 10.0, "%"),
    lin("Hiss", 0.0, 100.0, 0.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(TAPE: Tape, TAPE_P, "karvus.tape", "Tape", "Lo-fi", 0, "A studio tape machine. Drive rounds hits and thickens the lows, and the louder it is, the more the highs give way. Bias to the left is gritty in quiet parts, to the right soft and dark. A slow tape has a deeper bump and fewer highs; Wear makes the motor uneven.");

/// Magnetism that lags behind: it only follows once the field has moved far enough.
#[derive(Default, Clone, Copy)]
struct Lag(f32);

impl Lag {
    #[inline]
    fn next(&mut self, x: f32, width: f32) -> f32 {
        self.0 = self.0.clamp(x - width, x + width);
        self.0
    }
}

#[derive(Default)]
struct Tape {
    over: [Oversampler; 2],
    lag: [Lag; 2],
    pre: [Biquad; 2],
    post: [Biquad; 2],
    bump: [Biquad; 2],
    top: [Biquad; 2],
    dc: [DcBlock; 2],
    line: [DelayLine; 2],
    wobble: Wobble,
    noise: Noise,
    hiss: Biquad,
    env: [EnvFollower; 2],
    drive: f32,
    width: f32,
    wear: f32,
    level: f32,
    sr: f32,
}

impl Fx for Tape {
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.wobble = Wobble::new(sr, 0x7A9E_0001);
        self.hiss.c = biquad_coeffs(1, 2500.0, 0.5, 0.0, sr);
        for c in 0..2 {
            self.over[c].reset(sr);
            self.dc[c].reset(sr);
            self.line[c].resize((sr * 0.02) as usize);
            self.env[c].set(sr, 1.0, 60.0);
        }
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        let sr = self.sr;
        let speed = p[2] as usize;
        let (corner, cut, bump) = ([2200.0, 3800.0, 7000.0][speed], [9_000.0, 16_000.0, 21_000.0][speed], [55.0, 85.0, 130.0][speed]);
        let dark = 2f32.powf(-p[1].max(0.0) / 80.0 - p[4] / 120.0);
        for c in 0..2 {
            // highs go onto the tape louder, and come back as much quieter
            self.pre[c].c = biquad_coeffs(6, corner, 0.6, 5.0, sr);
            self.post[c].c = biquad_coeffs(6, corner, 0.6, -5.0, sr);
            self.bump[c].c = biquad_coeffs(4, bump, 0.9, p[3], sr);
            self.top[c].c = biquad_coeffs(0, (cut * dark).min(sr * 0.45), 0.6, 0.0, sr);
        }
        self.drive = db_to_gain(p[0]);
        self.width = 0.003 * 2f32.powf(-p[1] / 25.0);
        self.wear = p[4] / 100.0;
        self.level = (p[5] / 100.0).powi(2) * 0.03;
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let late = 2.0 + self.wobble.next(1.6 * self.wear * self.wear, 0.12 * self.wear);
        // about as loud at any drive
        let back = 1.0 / (0.25 + 0.75 * self.drive.powf(0.8));
        let hiss = self.hiss.next(self.noise.next()) * self.level;
        [0, 1].map(|c| {
            let v = self.pre[c].next(x[c]) * self.drive;
            let loud = self.env[c].next(v.abs());
            let (lag, width) = (&mut self.lag[c], self.width * (1.0 + loud));
            let y = self.over[c].run(v, |v| {
                let m = 0.35 * v + 0.65 * lag.next(v, width);
                m / (1.0 + (0.72 * m).powi(2)).sqrt()
            });
            let y = self.top[c].next(self.bump[c].next(self.post[c].next(self.dc[c].next(y))));
            self.line[c].write(y * back + hiss);
            self.line[c].read(late)
        })
    }
}

// ---------------------------------------------------------------- cassette

const DECKS: &[&str] = &["Cassette", "Cheap player", "Video tape", "Dictaphone"];
const DECK_P: &[ParamDesc] = &[
    choice("Machine", DECKS, 0.0),
    lin("Wow", 0.0, 100.0, 25.0, "%"),
    lin("Flutter", 0.0, 100.0, 20.0, "%"),
    lin("Drop-outs", 0.0, 100.0, 15.0, "%"),
    lin("Hiss", 0.0, 100.0, 25.0, "%"),
    lin("Drive", 0.0, 24.0, 6.0, "dB"),
    lin("Age", 0.0, 100.0, 20.0, "%"),
    toggle("Hiss only under sound", false),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(DECK: Deck, DECK_P, "karvus.cassette", "Cassette", "Lo-fi", 0, "Small tape machines: a cassette deck, a cheap player, the sound track of a video tape, a dictaphone. Wow is the slow wobble of the pitch, Flutter the quick one; Drop-outs are holes where the tape is creased. Age takes the highs. The same holes come at the same places every time.");

#[derive(Default)]
struct Deck {
    band: [[Biquad; 3]; 2],
    line: [DelayLine; 2],
    wobble: Wobble,
    drops: Option<[Drops; 2]>,
    noise: [Noise; 2],
    hiss: [Biquad; 2],
    soft: [f32; 2],
    env: EnvFollower,
    kind: usize,
    drive: f32,
    under: bool,
    set: [f32; 4],
    turn: f64,
    sr: f32,
}

impl Fx for Deck {
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.wobble = Wobble::new(sr, 0x0C4A_55E7);
        self.drops = Some([Drops::new(sr, 0x0D20_0001), Drops::new(sr, 0x0D20_7777)]);
        self.noise = [Noise(0x1155_0001), Noise(0x1155_0777)];
        self.env.set(sr, 4.0, 250.0);
        self.line.iter_mut().for_each(|l| l.resize((sr * 0.05) as usize));
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        let sr = self.sr;
        self.kind = p[0] as usize;
        let (low, high, peak, gain) = [(45.0, 12_500.0, 90.0, 2.0), (130.0, 6_500.0, 1_800.0, 4.0), (70.0, 9_500.0, 3_200.0, 2.0), (280.0, 3_400.0, 1_400.0, 8.0)][self.kind];
        let high = high * 2f32.powf(-1.8 * p[6] / 100.0);
        for c in 0..2 {
            self.band[c][0].c = biquad_coeffs(1, low, 0.7, 0.0, sr);
            self.band[c][1].c = biquad_coeffs(0, high.min(sr * 0.45), 0.8, 0.0, sr);
            self.band[c][2].c = biquad_coeffs(4, peak, 0.8, gain, sr);
            self.hiss[c].c = biquad_coeffs(1, 1500.0, 0.5, 0.0, sr);
        }
        self.drive = db_to_gain(p[5]);
        self.under = p[7] > 0.5;
        let much = [1.0, 1.6, 0.8, 2.2][self.kind];
        self.set = [much * (p[1] / 100.0).powi(2) * 5.0, much * (p[2] / 100.0).powi(2) * 0.6, (p[3] / 100.0).powi(2) * 9.0, (p[4] / 100.0).powi(2) * 0.05];
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [wow, flutter, holes, hiss] = self.set;
        let late = 2.0 + self.wobble.next(wow, flutter);
        let loud = self.env.next(x[0].abs().max(x[1].abs()));
        let hiss = if self.under { hiss * (loud * 8.0).min(1.0) } else { hiss };
        let one = self.kind != 0;
        // (all but the cassette are mono)
        let x = if one { [0.5 * (x[0] + x[1]); 2] } else { x };
        let drops = self.drops.as_mut().expect("made in reset");
        let gone = [0, 1].map(|c| drops[c].next(holes));
        // the picture head of a video machine buzzes along
        self.turn = (self.turn + 50.0 / self.sr as f64).fract();
        let buzz = if self.kind == 2 { ((self.turn as f32 * PI2).sin() * 6.0).clamp(-1.0, 1.0) * hiss * 0.25 } else { 0.0 };
        [0, 1].map(|c| {
            let gone = gone[if one { 0 } else { c }];
            let v = self.band[c].iter_mut().fold(x[c], |v, b| b.next(v)) * self.drive;
            let v = v / (1.0 + v.abs().powi(3)).cbrt() / self.drive.powf(0.7);
            // a hole takes the highs first
            self.soft[c] += (v - self.soft[c]) * (1.0 - 0.93 * gone);
            let n = self.hiss[c].next(self.noise[if one { 0 } else { c }].next()) * hiss;
            self.line[c].write((self.soft[c] + n) * (1.0 - 0.85 * gone) + buzz);
            self.line[c].read(late)
        })
    }
}

// ---------------------------------------------------------------- vinyl

const DISC_P: &[ParamDesc] = &[
    choice("Speed", &["33", "45", "78"], 0.0),
    lin("Wear", 0.0, 100.0, 25.0, "%"),
    lin("Crackle", 0.0, 100.0, 30.0, "%"),
    lin("Dust", 0.0, 100.0, 20.0, "%"),
    lin("Rumble", 0.0, 100.0, 15.0, "%"),
    lin("Warp", 0.0, 100.0, 15.0, "%"),
    lin("Scratch", 0.0, 100.0, 0.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(DISC: Disc, DISC_P, "karvus.vinyl", "Vinyl", "Lo-fi", 0, "A record and its player. Wear dulls the highs and roughens loud parts, Crackle is the steady crackling, Dust the single pops. Scratch clicks once every turn, Warp bends the pitch once every turn, and how long a turn takes is Speed. A 78 is mono and narrow. The noises go on while nothing plays.");

#[derive(Default)]
struct Disc {
    line: [DelayLine; 2],
    tone: [[Biquad; 3]; 2],
    specks: Option<[Specks; 4]>,
    noise: Noise,
    low: [f32; 2],
    hum: Biquad,
    click: [Biquad; 2],
    scratch: f32,
    turn: f64,
    before: [f32; 2],
    old: bool,
    step: f64,
    set: [f32; 6],
    sr: f32,
}

impl Fx for Disc {
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.specks = Some([1, 2, 3, 4].map(|k| Specks::new(sr, 0x51EC_0000 + k * 7717)));
        self.hum.c = biquad_coeffs(1, 22.0, 0.7, 0.0, sr);
        for c in 0..2 {
            self.line[c].resize((sr * 0.05) as usize);
            self.click[c].c = biquad_coeffs(2, 3200.0, 0.4, 0.0, sr);
        }
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        let sr = self.sr;
        let speed = p[0] as usize;
        self.old = speed == 2;
        self.step = [33.333, 45.0, 78.0][speed] / 60.0 / sr as f64;
        let (low, high) = [(28.0, 17_000.0), (45.0, 14_000.0), (170.0, 5_200.0)][speed];
        let high = high * 2f32.powf(-1.6 * p[1] / 100.0);
        for c in 0..2 {
            self.tone[c][0].c = biquad_coeffs(1, low, 0.7, 0.0, sr);
            self.tone[c][1].c = biquad_coeffs(0, high.min(sr * 0.45), 0.7, 0.0, sr);
            self.tone[c][2].c = biquad_coeffs(4, if self.old { 1800.0 } else { 130.0 }, 0.7, if self.old { 5.0 } else { 1.5 }, sr);
        }
        self.set = [1, 2, 3, 4, 5, 6].map(|k| p[k] / 100.0);
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [wear, crackle, dust, rumble, warp, scratch] = self.set;
        let was = self.turn;
        self.turn = (self.turn + self.step).fract();
        // the needle meets the scratch
        if was < 0.62 && self.turn >= 0.62 || was > self.turn && self.turn > 0.62 {
            self.scratch = 1.0;
        }
        self.scratch *= 1.0 - 260.0 / self.sr;
        let bend = (1.0 + (self.turn as f32 * PI2).sin() * 0.7 + (self.turn as f32 * PI2 * 2.0).sin() * 0.3) * warp * warp * 0.006 * self.sr;
        let n = self.noise.next();
        // rumble: the lowest part of noise, swelling once a turn
        self.low[0] += (n - self.low[0]) * (45.0 * PI2 / self.sr);
        self.low[1] += (self.low[0] - self.low[1]) * (45.0 * PI2 / self.sr);
        let low = self.hum.next(self.low[1]) * rumble * rumble * (1.0 + 0.4 * (self.turn as f32 * PI2).sin()) * (self.sr / 48_000.0).sqrt() * 5.0;
        let specks = self.specks.as_mut().expect("made in reset");
        let small = [specks[0].next(70.0 * crackle * crackle), specks[1].next(70.0 * crackle * crackle)];
        let big = [specks[2].next(3.0 * dust * dust), specks[3].next(3.0 * dust * dust)];
        let x = if self.old { [0.5 * (x[0] + x[1]); 2] } else { x };
        [0, 1].map(|c| {
            let o = if self.old { 0 } else { c };
            // a worn groove: quick moves are torn
            let v = x[c];
            let slope = v - self.before[c];
            self.before[c] = v;
            let torn = v + slope * wear * 1.6 * (n * 0.6 + slope.clamp(-1.0, 1.0));
            let v = self.tone[c].iter_mut().fold(torn, |v, b| b.next(v));
            let k = self.click[c].next(small[o] * 0.9 + big[o] * 2.4 + self.scratch * scratch * n * 0.7);
            self.line[c].write(v + k * 0.5 + low);
            self.line[c].read(2.0 + bend)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine, tone_level};
    use crate::audio::AudioBuf;

    const SR: u32 = 48_000;

    #[test]
    fn tape_rounds_what_is_loud() {
        let run = |amp: f32, set: &[(&str, f32)]| {
            let y = render("karvus.tape", set, &sine(200.0, 1.0, amp, SR));
            (tone_level(&y.channels[0], 200.0, SR) / amp, tone_level(&y.channels[0], 600.0, SR) / tone_level(&y.channels[0], 200.0, SR))
        };
        let quiet = run(0.02, &[("Wear", 0.0)]);
        let loud = run(0.9, &[("Wear", 0.0)]);
        assert!(quiet.1 < 0.03 && loud.1 > quiet.1 * 2.0 && loud.1 > 0.04, "{quiet:?} {loud:?}");
        assert!(loud.0 < quiet.0, "{quiet:?} {loud:?}");
        // the louder, the more the highs give way
        let top = |amp: f32| tone_level(&render("karvus.tape", &[("Wear", 0.0), ("Drive", 15.0)], &sine(9000.0, 0.5, amp, SR)).channels[0], 9000.0, SR) / amp;
        assert!(top(0.02) > top(0.8) * 2.0);
        // a slow tape has fewer
        let at = |speed: f32| tone_level(&render("karvus.tape", &[("Wear", 0.0), ("Speed", speed)], &sine(12_000.0, 0.5, 0.1, SR)).channels[0], 12_000.0, SR);
        assert!(at(0.0) < at(1.0) && at(1.0) < at(2.0));
    }

    /// How far the pitch of a tone strays, in cents.
    fn stray(y: &[f32]) -> f32 {
        let mut last = 0.0;
        let mut lens = Vec::new();
        for i in 4801..y.len() {
            if y[i - 1] < 0.0 && y[i] >= 0.0 {
                let t = i as f32 - y[i] / (y[i] - y[i - 1]);
                if last > 0.0 {
                    lens.push(t - last);
                }
                last = t;
            }
        }
        let (a, b) = lens.iter().fold((f32::MAX, 0.0f32), |(a, b), l| (a.min(*l), b.max(*l)));
        1200.0 * (b / a).log2()
    }

    #[test]
    fn worn_machines_wobble() {
        let quiet = [("Hiss", 0.0), ("Drop-outs", 0.0), ("Flutter", 0.0)];
        let run = |wow: f32| stray(&render("karvus.cassette", &[&quiet[..], &[("Wow", wow)]].concat(), &sine(440.0, 4.0, 0.3, SR)).channels[0]);
        let (none, some, most) = (run(0.0), run(40.0), run(100.0));
        assert!(none < 1.0 && some > 3.0 && most > 30.0 && most < 200.0, "{none} {some} {most}");
        let warp = |v: f32| stray(&render("karvus.vinyl", &[("Crackle", 0.0), ("Dust", 0.0), ("Rumble", 0.0), ("Wear", 0.0), ("Warp", v)], &sine(440.0, 4.0, 0.3, SR)).channels[0]);
        assert!(warp(0.0) < 1.0 && warp(60.0) > 10.0, "{} {}", warp(0.0), warp(60.0));
    }

    #[test]
    fn noises_go_on_in_silence_only_when_asked() {
        let none = AudioBuf::new(2, SR as usize * 2, SR);
        let level = |id: &str, set: &[(&str, f32)]| rms(&render(id, set, &none).channels[0]);
        assert!(level("karvus.cassette", &[("Hiss", 60.0)]) > 1e-3);
        assert!(level("karvus.cassette", &[("Hiss", 60.0), ("Hiss only under sound", 1.0)]) < 1e-6);
        assert!(level("karvus.tape", &[]) < 1e-6 && level("karvus.tape", &[("Hiss", 100.0)]) > 1e-3);
        let off = [("Crackle", 0.0), ("Dust", 0.0), ("Rumble", 0.0)];
        assert!(level("karvus.vinyl", &off) < 1e-6);
        for k in 0..3 {
            let mut set = off;
            set[k].1 = 100.0;
            let l = level("karvus.vinyl", &set);
            assert!(l > 5e-4 && l < 0.2, "{}: {l}", off[k].0);
        }
        // a scratch comes once a turn
        let y = render("karvus.vinyl", &[&off[..], &[("Scratch", 100.0), ("Speed", 2.0)]].concat(), &AudioBuf::new(2, SR as usize * 4, SR));
        let hits = (0..400).map(|k| rms(&y.channels[0][k * 480..(k + 1) * 480])).collect::<Vec<_>>().windows(2).filter(|w| w[0] < 0.005 && w[1] >= 0.005).count();
        assert!((4..=6).contains(&hits), "{hits}");
    }
}
