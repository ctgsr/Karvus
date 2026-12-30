//! Echoes made of pieces: Grain Delay and Crystal Echo.

use super::autotune::{Held, Ladder, SCALES};
use super::each::{effect, Fx};
use super::Cx;
use crate::dsp::effects::{biquad_coeffs, choice, lin, log, toggle, ParamDesc};
use crate::dsp::rt::cloud::{pan, Cloud, Piece, MOST};
use crate::dsp::rt::{sane, saturate, sync_samples, Biquad, Lfo, Noise, SYNC_CHOICES};
use crate::plugins::MidiEvent;

fn up(st: f32) -> f32 {
    2f32.powf(st / 12.0)
}

// ---------------------------------------------------------------- grain delay

const GRAIN_P: &[ParamDesc] = &[
    choice("Sync", SYNC_CHOICES, 3.0),
    log("Time", 1.0, 2000.0, 250.0, "ms"),
    log("Spray", 0.0, 1000.0, 40.0, "ms"),
    log("Grain size", 10.0, 500.0, 90.0, "ms"),
    log("Density", 1.0, 100.0, 30.0, "/s"),
    lin("Pitch", -24.0, 24.0, 0.0, "st"),
    lin("Random pitch", 0.0, 12.0, 0.0, "st"),
    lin("Backwards", 0.0, 100.0, 0.0, "%"),
    lin("Spread", 0.0, 100.0, 60.0, "%"),
    lin("Feedback", 0.0, 95.0, 35.0, "%"),
    log("High cut", 500.0, 20_000.0, 12_000.0, "Hz"),
    lin("Mix", 0.0, 100.0, 40.0, "%"),
];
effect!(GRAIN: Grain, GRAIN_P, "karvus.graindelay", "Grain Delay", "Space", 0, "The echo is cut into small grains, each with its own place and pitch. With little Spray it is a delay that can shift, with a lot it dissolves into dust. Few, long grains stumble; many short ones shimmer.");

#[derive(Default)]
struct Grain {
    cloud: Cloud,
    noise: Noise,
    left: f32,
    cut: [[Biquad; 2]; 2],
    to: f32,
    set: [f32; 8],
    sr: f32,
}

impl Fx for Grain {
    const REST: f32 = 8.0;
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.noise = Noise(0x64A1_0001);
        self.cloud.resize((sr * 9.0) as usize);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        let sr = cx.sr;
        self.to = sync_samples(p[0] as usize, p[1], cx.transport, sr).min(sr * 6.0);
        let size = p[3] * 0.001 * sr;
        // (as many as there is room for)
        let every = (sr / p[4]).max(size / (MOST as f32 - 4.0));
        self.set = [p[2] * 0.001 * sr, size, every, p[5], p[6], p[7] / 100.0, p[8] / 100.0, p[9] / 100.0];
        for c in 0..2 {
            self.cut[c][0].c = biquad_coeffs(0, p[10].min(sr * 0.45), 0.6, 0.0, sr);
            self.cut[c][1].c = biquad_coeffs(1, 60.0, 0.6, 0.0, sr);
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [spray, size, every, st, wild, backwards, spread, fb] = self.set;
        self.left -= 1.0;
        if self.left <= 0.0 {
            let n = [0; 5].map(|_| self.noise.next());
            // (a little uneven, or it hums at the density)
            self.left += every * (1.0 + 0.35 * n[0]);
            let rate = up(st + wild * n[1]) * if 0.5 + 0.5 * n[2] < backwards { -1.0 } else { 1.0 };
            let ago = self.to + spray * (0.5 + 0.5 * n[3]) + (rate - 1.0) * size * 0.5;
            // alone each is as loud as it was; many add up like noise when they are scattered
            let over = size / every * 0.5;
            let g = if over > 1.0 { if spray > size * 0.2 || wild > 0.0 { 1.0 / over.sqrt() } else { 1.0 / over } } else { 1.0 };
            self.cloud.start(Piece { ago, rate, len: size, edge: 0.5, gain: pan(n[4] * spread).map(|v| v * g) });
        }
        let y = self.cloud.next();
        let back = [0, 1].map(|c| self.cut[c].iter_mut().fold(y[c], |v, f| f.next(v)));
        self.cloud.past.push([0, 1].map(|c| sane(saturate((x[c] + back[c] * fb) * 0.5) * 2.0)));
        y
    }
}

// ---------------------------------------------------------------- crystal echo

const CRYSTAL_P: &[ParamDesc] = &[
    choice("Cut every", SYNC_CHOICES, 4.0),
    log("Cut length", 30.0, 2000.0, 400.0, "ms"),
    toggle("Backwards", true),
    choice("Pitch from", &["One interval", "Up the scale", "Random in the scale", "Played notes"], 0.0),
    lin("Interval", -24.0, 24.0, 12.0, "st"),
    choice("Key", &crate::dsp::notes::NOTE_NAMES, 0.0),
    choice("Scale", SCALES, 10.0),
    lin("Soft edges", 1.0, 50.0, 12.0, "%"),
    log("Wait", 0.0, 1000.0, 0.0, "ms"),
    lin("Feedback", 0.0, 95.0, 45.0, "%"),
    log("High cut", 500.0, 20_000.0, 9000.0, "Hz"),
    lin("Width", 0.0, 100.0, 50.0, "%"),
    lin("Mix", 0.0, 100.0, 40.0, "%"),
];
pub const CRYSTAL_ID: &str = "karvus.crystal";
effect!(CRYSTAL: Crystal, CRYSTAL_P, "karvus.crystal", "Crystal Echo", "Space", 0, "Cuts the sound on the beat and plays every piece back turned around and shifted, so notes bloom into bells. The pieces can climb a scale or jump about in it; with Played notes the interval is how far the note you play is from middle C, and nothing sounds until you play one.");

#[derive(Default)]
struct Crystal {
    cloud: Cloud,
    clock: Lfo,
    at: i64,
    held: Held,
    noise: Noise,
    turn: u32,
    cut: [[Biquad; 2]; 2],
    len: f32,
    set: [f32; 6],
    kind: usize,
    backwards: bool,
    ladder: Option<Ladder>,
}

impl Fx for Crystal {
    const REST: f32 = 12.0;
    fn reset(&mut self, sr: f32) {
        self.at = i64::MIN;
        self.cloud.resize((sr * 22.0) as usize);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.len = sync_samples(p[0] as usize, p[1], cx.transport, cx.sr).clamp(64.0, cx.sr * 4.0);
        self.backwards = p[2] > 0.5;
        self.kind = p[3] as usize;
        self.ladder = Some(Ladder::new(p[5], p[6]));
        self.set = [p[4], p[7] / 100.0, p[8] * 0.001 * cx.sr, p[9] / 100.0, p[11] / 100.0, 1000.0 / p[1]];
        for c in 0..2 {
            self.cut[c][0].c = biquad_coeffs(0, p[10].min(cx.sr * 0.45), 0.6, 0.0, cx.sr);
            self.cut[c][1].c = biquad_coeffs(1, 80.0, 0.6, 0.0, cx.sr);
        }
    }
    fn note(&mut self, e: &MidiEvent) {
        self.held.hear(e);
    }
    fn next(&mut self, x: [f32; 2], i: usize, cx: &Cx) -> [f32; 2] {
        let [st, edge, wait, fb, wide, hz] = self.set;
        let now = self.clock.advance(hz, cx.p[0] as usize, cx.transport, i, cx.sr).floor() as i64;
        if now != self.at {
            self.at = now;
            // (the dice belong to the place in the song)
            self.noise = Noise((now as u32).wrapping_mul(0x9E37_79B9) | 1);
            self.noise.next();
            let dice = 0.5 + 0.5 * self.noise.next();
            let ladder = self.ladder.unwrap_or(Ladder::new(0.0, 0.0));
            let from = ladder.nearest(60.0 + cx.p[5]);
            let step = |k: i32| ladder.note(from + k) - ladder.note(from);
            let shift = match self.kind {
                0 => Some(st),
                1 => Some(st + step(now.rem_euclid(8) as i32)),
                2 => Some(st + step((dice * 8.0) as i32)),
                _ => self.held.nth(now.rem_euclid(self.held.count().max(1) as i64) as usize).map(|n| n - 60.0),
            };
            if let Some(shift) = shift {
                let r = up(shift.clamp(-36.0, 36.0)).min(5.0);
                let len = self.len * (1.0 + edge);
                let (rate, ago) = if self.backwards { (-r, wait) } else { (r, wait + self.len * r) };
                self.turn ^= 1;
                let side = if self.turn == 0 { -wide } else { wide };
                self.cloud.start(Piece { ago, rate, len, edge: (edge / (1.0 + edge)).max(0.02), gain: pan(side) });
            }
        }
        let y = self.cloud.next();
        let back = [0, 1].map(|c| self.cut[c].iter_mut().fold(y[c], |v, f| f.next(v)));
        self.cloud.past.push([0, 1].map(|c| sane(saturate((x[c] + back[c] * fb) * 0.5) * 2.0)));
        y
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, render_with, rms, sine, tone_level};
    use crate::audio::AudioBuf;
    use crate::plugins::MidiEvent;

    const SR: u32 = 48_000;

    #[test]
    fn grains_shift_and_scatter() {
        let y = render("karvus.graindelay", &[("Mix", 100.0), ("Feedback", 0.0), ("Pitch", 12.0), ("Spread", 0.0)], &sine(300.0, 2.0, 0.3, SR));
        let (a, b) = (tone_level(&y.channels[0], 600.0, SR), tone_level(&y.channels[0], 300.0, SR));
        assert!(a > b * 3.0, "{a} {b}");
        // a hit comes back later, spread out by the spray
        let mut x = AudioBuf::new(2, 96_000, SR);
        x.channels.iter_mut().for_each(|c| c[..960].fill(0.3));
        let wide = |spray: f32| {
            let y = render("karvus.graindelay", &[("Mix", 100.0), ("Feedback", 0.0), ("Density", 100.0), ("Spray", spray)], &x);
            y.channels[0].chunks(480).filter(|c| rms(c) > 0.01).count()
        };
        assert!(wide(800.0) > wide(0.0) * 2, "{} {}", wide(0.0), wide(800.0));
    }

    #[test]
    fn crystals_turn_around_and_shift() {
        // a rising sound falls
        let mut x = AudioBuf::new(2, 96_000, SR);
        for i in 0..24_000 {
            let v = 0.4 * (i as f32 * 0.05).sin() * i as f32 / 24_000.0;
            x.channels.iter_mut().for_each(|c| c[i] = v);
        }
        let y = render("karvus.crystal", &[("Mix", 100.0), ("Feedback", 0.0), ("Interval", 0.0), ("Width", 0.0), ("Soft edges", 5.0)], &x);
        let (first, last) = (rms(&y.channels[0][26_000..30_000]), rms(&y.channels[0][43_000..47_000]));
        assert!(first > last * 3.0, "{first} {last}");
        // played notes: nothing without, the fifth with a G
        let tone = sine(300.0, 2.0, 0.3, SR);
        let set = [("Mix", 100.0), ("Pitch from", 3.0), ("Feedback", 0.0)];
        assert!(rms(&render("karvus.crystal", &set, &tone).channels[0]) < 1e-6);
        let y = render_with("karvus.crystal", &set, &tone, &[MidiEvent::note_on(0, 67, 100)]);
        let (a, b) = (tone_level(&y.channels[0][48_000..70_000], 449.5, SR), tone_level(&y.channels[0][48_000..70_000], 300.0, SR));
        assert!(a > b * 3.0, "{a} {b}");
    }
}
