//! Delay: stereo or ping-pong echoes, tempo-synced or in ms. The feedback loop has low / high
//! cut, tape saturation that grows with feedback, and diffusion (echoes smear into a wash).
//! Time changes crossfade (clean) or glide (tape pitch bend). Wow, freeze, ducking, width.

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{biquad_coeffs, choice, lin, log, toggle, ParamDesc};
use crate::dsp::rt::{sane, sync_samples, Biquad, DelayLine, Diffuser, EnvFollower, Smoother, SYNC_CHOICES};
use crate::plugins::MidiEvent;

const P: &[ParamDesc] = &[
    choice("Sync", SYNC_CHOICES, 3.0),
    log("Time", 1.0, 2000.0, 375.0, "ms"),
    lin("Feedback", 0.0, 100.0, 38.0, "%"),
    choice("Mode", &["Stereo", "Ping-pong"], 0.0),
    lin("Spread", 0.0, 50.0, 0.0, "ms"),
    log("Low cut", 20.0, 2000.0, 20.0, "Hz"),
    log("High cut", 200.0, 20000.0, 20000.0, "Hz"),
    toggle("Tape", false),
    lin("Diffusion", 0.0, 100.0, 0.0, "%"),
    log("Wow rate", 0.05, 8.0, 0.6, "Hz"),
    lin("Wow depth", 0.0, 100.0, 15.0, "%"),
    choice("Time change", &["Crossfade", "Tape glide"], 0.0),
    toggle("Freeze", false),
    lin("Ducking", 0.0, 100.0, 0.0, "%"),
    lin("Width", 0.0, 200.0, 100.0, "%"),
    lin("Mix", 0.0, 100.0, 30.0, "%"),
];
const SYNC: usize = 0;
const TIME: usize = 1;
const FEEDBACK: usize = 2;
const MODE: usize = 3;
const SPREAD: usize = 4;
const LOW: usize = 5;
const HIGH: usize = 6;
const TAPE: usize = 7;
const DIFFUSION: usize = 8;
const WOW_RATE: usize = 9;
const WOW_DEPTH: usize = 10;
const CHANGE: usize = 11;
const FREEZE: usize = 12;
const DUCK: usize = 13;
const WIDTH: usize = 14;
const MIX: usize = 15;

pub static DESC: Desc = Desc {
    id: "karvus.delay",
    name: "Delay",
    category: "Space",
    instrument: false,
    help: "Echoes locked to the tempo (or free in ms). Ping-pong bounces them left and right; low / high cut, tape and diffusion colour every repeat.",
    params: P,
    meters: 0,
    scope: 0,
    new: || Box::new(Delay::default()),
};

/// Longest delay, in seconds.
const MAX_SECS: f32 = 6.0;
/// Crossfade length when the time changes.
const FADE_MS: f32 = 30.0;

#[derive(Default)]
struct Delay {
    line: [DelayLine; 2],
    lp: [Biquad; 2],
    hp: [Biquad; 2],
    head: [Biquad; 2],
    diff: [[Diffuser; 2]; 2],
    filt: (f32, f32),
    /// Read positions: current, and the one being faded to.
    cur: [f32; 2],
    next: [f32; 2],
    fade: f32,
    fresh: bool,
    env: EnvFollower,
    wow: f32,
    width: Smoother,
    fb: Smoother,
    sr: f32,
}

impl Dsp for Delay {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, filt: (-1.0, -1.0), fresh: true, fade: 1.0, ..Default::default() };
        for l in self.line.iter_mut() {
            l.resize((MAX_SECS * sr) as usize);
        }
        // a little smear per side: different lengths keep the sides apart
        for (c, ms) in [[2.01f32, 3.43], [2.29, 3.87]].iter().enumerate() {
            for (k, m) in ms.iter().enumerate() {
                self.diff[c][k].resize((m * 0.001 * sr) as usize, 0.0);
            }
        }
        let head = biquad_coeffs(0, 8000.0, 0.707, 0.0, sr);
        for h in self.head.iter_mut() {
            h.c = head;
        }
        self.env.set(sr, 5.0, 250.0);
        self.width.reset(sr, 15.0);
        self.fb.reset(sr, 15.0);
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        if (p[LOW], p[HIGH]) != self.filt {
            self.filt = (p[LOW], p[HIGH]);
            let (h, l) = (biquad_coeffs(1, p[LOW], 0.707, 0.0, sr), biquad_coeffs(0, p[HIGH], 0.707, 0.0, sr));
            for c in 0..2 {
                self.hp[c].c = if p[LOW] > 20.5 { h } else { crate::dsp::rt::BYPASS };
                self.lp[c].c = if p[HIGH] < 19900.0 { l } else { crate::dsp::rt::BYPASS };
            }
        }
        let max = self.line[0].max_delay() - 8.0;
        let base = sync_samples(p[SYNC].round() as usize, p[TIME], cx.transport, sr);
        let target = [base.clamp(2.0, max), (base + p[SPREAD] * 0.001 * sr).clamp(2.0, max)];
        if self.fresh {
            self.cur = target;
            self.next = target;
            self.fresh = false;
        }
        let glide = p[CHANGE] > 0.5;
        let freeze = p[FREEZE] > 0.5;
        let fb_target = if freeze { 1.0 } else { (p[FEEDBACK] / 100.0).min(0.98) };
        let tape = p[TAPE] > 0.5;
        let ping = p[MODE] > 0.5;
        let dg = 0.62 * p[DIFFUSION] / 100.0;
        for side in self.diff.iter_mut() {
            for d in side.iter_mut() {
                d.g = dg;
            }
        }
        let wow_depth = p[WOW_DEPTH] / 100.0 * 0.002 * sr * if tape { 2.0 } else { 1.0 };
        let wow_rate = p[WOW_RATE] / sr;
        let duck = p[DUCK] / 100.0;
        let wet = p[MIX] / 100.0;
        let fade_step = 1.0 / (FADE_MS * 0.001 * sr);
        let [ol, or] = output;
        for i in 0..ol.len() {
            let (l, r) = (input[0][i], input[1][i]);
            // time changes: finish the running crossfade, then start the next one
            if glide {
                for c in 0..2 {
                    let d = target[c] - self.cur[c];
                    self.cur[c] += d.clamp(-0.06, 0.06) * if d.abs() > 1000.0 { 50.0 } else { 1.0 };
                    self.next[c] = self.cur[c];
                }
                self.fade = 1.0;
            } else if self.fade >= 1.0 {
                self.cur = self.next;
                if (target[0] - self.cur[0]).abs() > 0.5 || (target[1] - self.cur[1]).abs() > 0.5 {
                    self.next = target;
                    self.fade = 0.0;
                }
            }
            self.wow = (self.wow + wow_rate).fract();
            let w = (self.wow * std::f32::consts::TAU).sin() * wow_depth;
            let wows = [w, -w];
            let mut y = [0.0f32; 2];
            for c in 0..2 {
                let a = self.line[c].read(self.cur[c] + wows[c]);
                y[c] = if self.fade < 1.0 { a + (self.line[c].read(self.next[c] + wows[c]) - a) * self.fade } else { a };
            }
            if self.fade < 1.0 {
                self.fade = (self.fade + fade_step).min(1.0);
            }
            let fb = self.fb.next(fb_target);
            let mut feed = y;
            if !freeze {
                for c in 0..2 {
                    let mut v = self.lp[c].next(self.hp[c].next(y[c]));
                    if tape {
                        // drive grows with feedback; dividing by tanh(d) keeps small signals at unity
                        let d = 1.0 + 2.0 * fb;
                        v = (self.head[c].next(v) * d).tanh() / d.tanh();
                    }
                    if dg > 0.0 {
                        let d0 = self.diff[c][0].next(v);
                        v = self.diff[c][1].next(d0);
                    }
                    feed[c] = v;
                }
            }
            let (in_l, in_r) = if freeze { (0.0, 0.0) } else { (l, r) };
            if ping {
                // the input enters on the left; each repeat crosses to the other side
                self.line[0].write(sane(0.5 * (in_l + in_r) + feed[1] * fb));
                self.line[1].write(sane(feed[0] * fb));
            } else {
                self.line[0].write(sane(in_l + feed[0] * fb));
                self.line[1].write(sane(in_r + feed[1] * fb));
            }
            let width = self.width.next(p[WIDTH] / 100.0);
            let (m, s) = (0.5 * (y[0] + y[1]), 0.5 * (y[0] - y[1]) * width);
            let ducked = 1.0 - duck * (self.env.next(l.abs().max(r.abs())) * 4.0).min(1.0);
            ol[i] = l * (1.0 - wet) + (m + s) * wet * ducked;
            or[i] = r * (1.0 - wet) + (m - s) * wet * ducked;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::render;
    use crate::audio::AudioBuf;

    #[test]
    fn echo_on_the_beat() {
        // an impulse; a quarter note at the default 120 bpm is 0.5 s
        let sr = 48000;
        let mut x = AudioBuf::new(2, sr as usize * 2, sr);
        x.channels[0][100] = 1.0;
        x.channels[1][100] = 1.0;
        let y = render("karvus.delay", &[("Sync", 4.0), ("Mix", 100.0), ("Feedback", 50.0), ("Wow depth", 0.0)], &x);
        let peak_after = |from: usize| (from..from + 30000).max_by(|&a, &b| y.channels[0][a].abs().total_cmp(&y.channels[0][b].abs())).unwrap();
        let first = peak_after(1000);
        assert!((first as i64 - 24100).abs() <= 3, "first echo at {first}");
        let second = peak_after(first + 1000);
        assert!((second as i64 - 48100).abs() <= 3, "second echo at {second}");
        let (a, b) = (y.channels[0][first].abs(), y.channels[0][second].abs());
        assert!((b / a - 0.5).abs() < 0.05, "feedback 50%: {a} then {b}");
        // ping-pong: the first echo is on the left only, the second on the right
        let y = render("karvus.delay", &[("Sync", 4.0), ("Mix", 100.0), ("Feedback", 50.0), ("Mode", 1.0), ("Wow depth", 0.0)], &x);
        assert!(y.channels[0][24100].abs() > 0.1 && y.channels[1][24100].abs() < 1e-3);
        assert!(y.channels[1][48100].abs() > 0.05 && y.channels[0][48100].abs() < 1e-3);
    }
}
