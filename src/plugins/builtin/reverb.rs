//! Reverb: an 8-line feedback delay network.
//!
//! - Pre-delay, then a 4-stage diffuser (8 short delays + Hadamard mix per stage) that turns
//!   the input into a dense cloud; its second stage gives the early reflections.
//! - The tank: 8 modulated lines (a rotating set of LFO taps, opposite on alternate lines,
//!   which keeps the tail wide), a Householder feedback matrix and a two-band decay per line
//!   whose gains come from the RT60 you set (corrected for the loss that modulation and
//!   interpolation add on long tails).
//! - Freeze, low / high cut on the wet, width, ducking.

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{biquad_coeffs, lin, log, toggle, ParamDesc};
use crate::dsp::rt::{hadamard8, sane, Biquad, DelayLine, EnvFollower, Rest, Smoother};
use crate::plugins::MidiEvent;

const P: &[ParamDesc] = &[
    log("Decay", 0.2, 20.0, 2.0, "s"),
    lin("Size", 0.4, 2.0, 1.0, "×"),
    log("Pre-delay", 0.0, 250.0, 20.0, "ms"),
    lin("Diffusion", 0.0, 100.0, 75.0, "%"),
    log("Damping", 500.0, 18000.0, 6000.0, "Hz"),
    lin("High decay", 10.0, 100.0, 50.0, "%"),
    lin("Early", 0.0, 100.0, 40.0, "%"),
    log("Mod rate", 0.05, 8.0, 0.5, "Hz"),
    lin("Mod depth", 0.0, 100.0, 30.0, "%"),
    log("Low cut", 20.0, 1000.0, 20.0, "Hz"),
    log("High cut", 1000.0, 20000.0, 16000.0, "Hz"),
    lin("Width", 0.0, 200.0, 100.0, "%"),
    toggle("Freeze", false),
    lin("Ducking", 0.0, 100.0, 0.0, "%"),
    lin("Mix", 0.0, 100.0, 30.0, "%"),
];
const DECAY: usize = 0;
const SIZE: usize = 1;
const PRE: usize = 2;
const DIFFUSION: usize = 3;
const DAMP: usize = 4;
const HIGH_DECAY: usize = 5;
const EARLY: usize = 6;
const MOD_RATE: usize = 7;
const MOD_DEPTH: usize = 8;
const LOW: usize = 9;
const HIGH: usize = 10;
const WIDTH: usize = 11;
const FREEZE: usize = 12;
const DUCK: usize = 13;
const MIX: usize = 14;

pub static DESC: Desc = Desc {
    id: "karvus.reverb",
    name: "Reverb",
    category: "Space",
    instrument: false,
    help: "Room / hall reverb. Decay is the real RT60 (time to fall 60 dB); High decay shortens the treble's tail. Freeze holds the tail forever.",
    params: P,
    meters: 0,
    scope: 0,
    new: || Box::new(Reverb::default()),
};

/// Tank line lengths at size 1, ms.
const LINES_MS: [f32; 8] = [43.1, 51.7, 59.3, 67.9, 73.7, 81.1, 87.3, 93.7];
/// Diffuser stage spans at size 1, ms.
const STAGES_MS: [f32; 4] = [5.3, 10.9, 21.7, 41.3];
const MAX_SIZE: f32 = 2.0;
/// (sin, cos) of k/8 turn.
const ROT8: [(f32, f32); 8] = {
    const H: f32 = std::f32::consts::FRAC_1_SQRT_2;
    [(0.0, 1.0), (H, H), (1.0, 0.0), (H, -H), (0.0, -1.0), (-H, -H), (-1.0, 0.0), (-H, H)]
};
const IN_SIGNS: [f32; 8] = [1.0, 1.0, -1.0, 1.0, -1.0, -1.0, 1.0, -1.0];
const OUT_L: [f32; 8] = [1.0, -1.0, 1.0, -1.0, 1.0, -1.0, 1.0, -1.0];
const OUT_R: [f32; 8] = [1.0, 1.0, -1.0, -1.0, 1.0, 1.0, -1.0, -1.0];

struct Stage {
    lines: [DelayLine; 8],
    /// Each line's share of the stage span (fixed pseudo-random).
    frac: [f32; 8],
    flip: [f32; 8],
}

impl Stage {
    fn new(seed: u32, max: usize) -> Self {
        let mut h = seed.wrapping_mul(2654435761);
        let mut rnd = || {
            h ^= h << 13;
            h ^= h >> 17;
            h ^= h << 5;
            (h >> 8) as f32 / (1u32 << 24) as f32
        };
        let mut frac = [0.0; 8];
        let mut flip = [1.0; 8];
        for i in 0..8 {
            frac[i] = (i as f32 + 0.15 + 0.7 * rnd()) / 8.0;
            flip[i] = if rnd() < 0.5 { -1.0 } else { 1.0 };
        }
        let mut lines: [DelayLine; 8] = Default::default();
        for l in lines.iter_mut() {
            l.resize(max);
        }
        Self { lines, frac, flip }
    }
    #[inline]
    fn run(&mut self, x: &mut [f32; 8], span: f32) {
        for i in 0..8 {
            self.lines[i].write(x[i]);
            x[i] = self.lines[i].read((self.frac[i] * span).max(1.0));
        }
        hadamard8(x);
        for i in 0..8 {
            x[i] *= self.flip[i];
        }
    }
}

#[derive(Default)]
struct Reverb {
    pre: [DelayLine; 2],
    stages: Vec<Stage>,
    tank: [DelayLine; 8],
    len: [Smoother; 8],
    split: [f32; 8],
    mod_phase: f32,
    hp: [Biquad; 2],
    lp: [Biquad; 2],
    filt: (f32, f32),
    pre_s: Smoother,
    span_s: Smoother,
    env: EnvFollower,
    rest: Rest,
    sr: f32,
}

/// Soft safety limit inside the loop: transparent below 2.
#[inline]
fn loop_limit(x: f32) -> f32 {
    if x.abs() <= 2.0 {
        x
    } else {
        x.signum() * (2.0 + (x.abs() - 2.0).tanh())
    }
}

impl Dsp for Reverb {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, filt: (-1.0, -1.0), ..Default::default() };
        for p in self.pre.iter_mut() {
            p.resize((0.26 * sr) as usize);
        }
        let stage_max = (STAGES_MS[3] * 0.001 * sr * MAX_SIZE.sqrt()) as usize + 8;
        self.stages = (0..4).map(|k| Stage::new(17 + k as u32 * 101, stage_max)).collect();
        let tank_max = ((LINES_MS[7] * MAX_SIZE + 3.0) * 0.001 * sr) as usize + 8;
        for t in self.tank.iter_mut() {
            t.resize(tank_max);
        }
        for l in self.len.iter_mut() {
            // size changes glide over ~120 ms instead of clicking
            l.reset(sr, 120.0);
        }
        self.pre_s.reset(sr, 30.0);
        self.span_s.reset(sr, 120.0);
        self.env.set(sr, 3.0, 300.0);
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        if (p[LOW], p[HIGH]) != self.filt {
            self.filt = (p[LOW], p[HIGH]);
            let (h, l) = (biquad_coeffs(1, p[LOW], 0.707, 0.0, sr), biquad_coeffs(0, p[HIGH], 0.707, 0.0, sr));
            for c in 0..2 {
                self.hp[c].c = h;
                self.lp[c].c = l;
            }
        }
        let size = p[SIZE];
        let freeze = p[FREEZE] > 0.5;
        // long tails lose energy to modulation and interpolation: stretch the target a little
        let rt = p[DECAY] * (1.0 + 0.028 * p[DECAY].min(20.0));
        let rt_high = rt * p[HIGH_DECAY] / 100.0;
        let dc = (-2.0 * std::f32::consts::PI * p[DAMP] / sr).exp();
        let diff = p[DIFFUSION] / 100.0;
        let early = p[EARLY] / 100.0 * 0.55;
        let depth = p[MOD_DEPTH] / 100.0 * 0.0011 * sr;
        let rate = p[MOD_RATE] / sr;
        let width = p[WIDTH] / 100.0;
        let duck = p[DUCK] / 100.0;
        let wet = p[MIX] / 100.0;
        let in_gain = if freeze { 0.0 } else { 0.42 };
        // per-line decay gains for this block
        let mut g_lo = [1.0f32; 8];
        let mut g_hi = [1.0f32; 8];
        if !freeze {
            for k in 0..8 {
                let secs = LINES_MS[k] * size * 0.001;
                g_lo[k] = 10f32.powf(-3.0 * secs / rt).min(0.9999);
                g_hi[k] = 10f32.powf(-3.0 * secs / rt_high.max(0.05)).min(0.9999);
            }
        }
        let [ol, or] = output;
        // (once around every line it has)
        if !freeze && self.rest.now(input, (self.sr * 0.8) as usize) {
            ol.fill(0.0);
            or.fill(0.0);
            self.mod_phase = (self.mod_phase + rate * ol.len() as f32).fract();
            (self.pre_s.value, self.span_s.value) = (p[PRE] * 0.001 * sr, size.sqrt());
            for k in 0..8 {
                self.len[k].value = LINES_MS[k] * size * 0.001 * sr;
            }
            return;
        }
        for i in 0..ol.len() {
            let (l, r) = (input[0][i], input[1][i]);
            // pre-delay
            let pd = self.pre_s.next(p[PRE] * 0.001 * sr).max(1.0);
            self.pre[0].write(l);
            self.pre[1].write(r);
            let (pl, pr) = if p[PRE] < 0.5 { (l, r) } else { (self.pre[0].read(pd), self.pre[1].read(pd)) };
            // diffuser: 8 channels, alternating sides
            let mut x = [0.0f32; 8];
            for k in 0..8 {
                x[k] = IN_SIGNS[k] * if k % 2 == 0 { pl } else { pr };
            }
            let direct = x;
            let span = self.span_s.next(size.sqrt());
            let (mut er_l, mut er_r) = (0.0, 0.0);
            for (s, st) in self.stages.iter_mut().enumerate() {
                st.run(&mut x, STAGES_MS[s] * 0.001 * sr * span);
                if s == 1 {
                    for k in 0..8 {
                        if k % 2 == 0 {
                            er_l += x[k];
                        } else {
                            er_r += x[k];
                        }
                    }
                }
            }
            // tank
            self.mod_phase = (self.mod_phase + rate).fract();
            let mut y = [0.0f32; 8];
            // the 8 taps sit 1/8 turn apart: one sin / cos, then rotate
            let (s0, c0) = (self.mod_phase * std::f32::consts::TAU).sin_cos();
            for k in 0..8 {
                let (rs, rc) = ROT8[k];
                let m = (s0 * rc + c0 * rs) * depth * if k % 2 == 0 { 1.0 } else { -1.0 };
                let len = self.len[k].next(LINES_MS[k] * size * 0.001 * sr);
                let v = self.tank[k].read(len + m + depth + 1.0);
                // two-band decay: split at the damping frequency
                self.split[k] = v + (self.split[k] - v) * dc;
                let lo = self.split[k];
                y[k] = lo * g_lo[k] + (v - lo) * g_hi[k];
            }
            // Householder feedback: y - 2/N * sum
            let sum: f32 = y.iter().sum::<f32>() * 0.25;
            for k in 0..8 {
                let feed = direct[k] + (x[k] - direct[k]) * diff;
                self.tank[k].write(sane(loop_limit(y[k] - sum + feed * in_gain)));
            }
            let (mut wl, mut wr) = (0.0f32, 0.0f32);
            for k in 0..8 {
                wl += OUT_L[k] * y[k];
                wr += OUT_R[k] * y[k];
            }
            wl = wl * 0.3 + er_l * early * 0.25;
            wr = wr * 0.3 + er_r * early * 0.25;
            if p[LOW] > 20.5 {
                wl = self.hp[0].next(wl);
                wr = self.hp[1].next(wr);
            }
            if p[HIGH] < 19900.0 {
                wl = self.lp[0].next(wl);
                wr = self.lp[1].next(wr);
            }
            let (m, s) = (0.5 * (wl + wr), 0.5 * (wl - wr) * width);
            let ducked = 1.0 - duck * (self.env.next(l.abs().max(r.abs())) * 4.0).min(1.0);
            ol[i] = l * (1.0 - wet) + (m + s) * wet * ducked;
            or[i] = r * (1.0 - wet) + (m - s) * wet * ducked;
        }
        // (frozen, or turned down, it may hold a sound that isn't heard)
        if freeze || wet * width.max(1.0) < 0.01 {
            self.rest = Rest::default();
        } else {
            self.rest.heard([&*ol, &*or]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms};
    use crate::audio::AudioBuf;

    fn level_db(x: &[f32], at: f32, sr: u32) -> f32 {
        let a = (at * sr as f32) as usize;
        20.0 * rms(&x[a - 2400..a + 2400]).max(1e-12).log10()
    }

    /// After a long silence (when they rest) effects sound as they did at first.
    #[test]
    fn effects_wake_from_silence() {
        let sr = 48000;
        let mut x = AudioBuf::new(2, sr as usize * 8, sr);
        for at in [0, sr as usize * 6] {
            for i in 0..4800 {
                let v = (i as f32 * 0.03).sin() * 0.5;
                x.channels[0][at + i] = v;
                x.channels[1][at + i] = v * 0.5;
            }
        }
        for (id, set) in [("karvus.reverb", &[("Decay", 0.4), ("Mod depth", 0.0)][..]), ("karvus.amp", &[])] {
            let y = render(id, set, &x);
            for c in &y.channels {
                let (a, b) = (&c[..sr as usize], &c[sr as usize * 6..sr as usize * 7]);
                assert!(rms(a) > 0.01);
                let off = a.iter().zip(b).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
                assert!(off < 2e-3, "{id}: {off}");
                // (up to the block the second sound starts in)
                assert!(c[sr as usize * 5..sr as usize * 6 - 512].iter().all(|v| *v == 0.0), "{id} rests");
            }
        }
    }

    #[test]
    fn decay_follows_rt60() {
        let sr = 48000;
        let mut x = AudioBuf::new(2, sr as usize * 3, sr);
        // a short noise burst
        let mut h = 1u32;
        for i in 0..480 {
            h ^= h << 13;
            h ^= h >> 17;
            h ^= h << 5;
            let v = (h as f32 / u32::MAX as f32) * 2.0 - 1.0;
            x.channels[0][1000 + i] = v;
            x.channels[1][1000 + i] = -v;
        }
        let y = render("karvus.reverb", &[("Decay", 1.0), ("Mix", 100.0), ("High decay", 100.0), ("Damping", 18000.0), ("Pre-delay", 0.0)], &x);
        let (a, b) = (level_db(&y.channels[0], 0.5, sr), level_db(&y.channels[0], 1.5, sr));
        let drop = a - b;
        assert!((drop - 60.0).abs() < 12.0, "1 s RT60 drops {drop:.1} dB in a second ({a:.1} -> {b:.1})");
        // the tail is stereo, not two copies
        let (l, r) = (&y.channels[0][24000..48000], &y.channels[1][24000..48000]);
        let corr = l.iter().zip(r).map(|(a, b)| a * b).sum::<f32>() / (rms(l) * rms(r) * l.len() as f32);
        assert!(corr.abs() < 0.7, "L/R correlation {corr}");
        // long decays stay finite and bounded
        let y = render("karvus.reverb", &[("Decay", 20.0), ("Mix", 100.0), ("Size", 2.0)], &x);
        assert!(y.channels.iter().flat_map(|c| c.iter()).all(|v| v.is_finite() && v.abs() < 4.0));
    }
}
