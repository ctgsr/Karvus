//! Loudness: Clipper, Loudness War, Multiband Maximizer, Master Chain and Auto Gain.

use super::each::{effect, Fx};
use super::Cx;
use crate::dsp::effects::{biquad_coeffs, choice, lin, log, toggle, ParamDesc};
use crate::dsp::loudness::Weigh;
use crate::dsp::rt::limit::{squeeze, Peak};
use crate::dsp::rt::split::Split;
use crate::dsp::rt::{db_to_gain, gain_to_db, saturate, Biquad, EnvFollower, Oversampler, Smoother};
use std::sync::atomic::{AtomicU32, Ordering};

// ---------------------------------------------------------------- clipper

const CLIP_P: &[ParamDesc] = &[
    lin("Drive", 0.0, 36.0, 6.0, "dB"),
    lin("Ceiling", -24.0, 0.0, -0.3, "dB"),
    lin("Softness", 0.0, 100.0, 20.0, "%"),
    toggle("Oversampling", true),
    toggle("Only what is cut", false),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
];
effect!(CLIP: Clip, CLIP_P, "karvus.clipper", "Clipper", "Mixing", 1, "Cuts peaks off flat, which makes drums and whole mixes louder than a limiter can before you hear it. Softness bends the corner. Only what is cut lets you hear what you lose. The ceiling always holds.");

#[derive(Default)]
struct Clip {
    over: [Oversampler; 2],
    set: [f32; 3],
    many: bool,
    only: bool,
    cut: f32,
}

#[inline]
fn clip(x: f32, soft: f32) -> f32 {
    // straight up to the knee, then a bend that ends at 1
    let knee = 1.0 - soft;
    let a = x.abs();
    if a <= knee {
        x
    } else {
        let t = ((a - knee) / (2.0 * soft).max(1e-6)).min(1.0);
        (knee + soft * (2.0 * t - t * t)).copysign(x)
    }
}

impl Fx for Clip {
    const REST: f32 = 0.2;
    fn reset(&mut self, sr: f32) {
        self.over.iter_mut().for_each(|o| o.reset(sr));
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.set = [db_to_gain(p[0]), db_to_gain(p[1]), p[2] / 100.0];
        (self.many, self.only) = (p[3] > 0.5, p[4] > 0.5);
        self.cut = 0.0;
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [drive, top, soft] = self.set;
        [0, 1].map(|c| {
            let v = x[c] * drive / top;
            self.cut = self.cut.max(v.abs());
            // (the filters that keep it clean overshoot a little: what is left is cut plainly)
            let y = if self.many { self.over[c].run(v, |v| clip(v, soft)).clamp(-1.0, 1.0) } else { clip(v, soft) };
            if self.only { (v - y) * top } else { y * top }
        })
    }
    fn end(&mut self, cx: &Cx) {
        cx.shared.peak_meter(0, gain_to_db(self.cut).max(0.0));
    }
}

// ---------------------------------------------------------------- loudness war

const WAR_P: &[ParamDesc] = &[
    lin("Victory", 0.0, 100.0, 60.0, "%"),
    log("Aim at", 100.0, 8000.0, 1800.0, "Hz"),
    lin("Focus", 0.0, 100.0, 20.0, "%"),
    lin("Gate", -90.0, -20.0, -60.0, "dB"),
    lin("Ceiling", -24.0, 0.0, -1.0, "dB"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
];
effect!(WAR: War, WAR_P, "karvus.loudnesswar", "Loudness War", "Drive", 0, "As loud as it gets, on purpose: every level is pulled up to the top and what sticks out is cut off, until at 100 % only the direction of the wave is left. Focus narrows it to the pitch range the ear hears loudest. Mind your ears.");

#[derive(Default)]
struct War {
    band: [Biquad; 2],
    env: EnvFollower,
    open: EnvFollower,
    over: [Oversampler; 2],
    set: [f32; 4],
}

impl Fx for War {
    const REST: f32 = 0.5;
    fn reset(&mut self, sr: f32) {
        self.env.set(sr, 0.5, 60.0);
        self.open.set(sr, 1.0, 20.0);
        self.over.iter_mut().for_each(|o| o.reset(sr));
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.set = [p[0] / 100.0, p[2] / 100.0, db_to_gain(p[3]), db_to_gain(p[4])];
        self.band.iter_mut().for_each(|b| b.c = biquad_coeffs(2, p[1], 0.3 + 1.5 * p[2] / 100.0, 0.0, cx.sr));
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [win, focus, gate, top] = self.set;
        let x = [0, 1].map(|c| {
            let b = self.band[c].next(x[c]) * 1.5;
            x[c] + (b - x[c]) * focus
        });
        let loud = self.env.next(x[0].abs().max(x[1].abs()));
        let open = self.open.next(if loud > gate { 1.0 } else { 0.0 });
        // up to the top (all of it when winning), then through it
        let up = (1.0 / loud.max(gate * 0.5).max(1e-5)).powf(win.sqrt());
        let push = 1.0 + 60.0 * win.powi(4);
        [0, 1].map(|c| self.over[c].run(x[c] * up * push, |v| v.clamp(-1.0, 1.0)).clamp(-1.0, 1.0) * open * top)
    }
}

// ---------------------------------------------------------------- multiband maximizer

macro_rules! curves {
    ($($n:literal;)*) => {
        &[
            lin("Input", -12.0, 24.0, 0.0, "dB"),
            log("Low split", 40.0, 1000.0, 150.0, "Hz"),
            log("High split", 1000.0, 12_000.0, 3500.0, "Hz"),
            log("Attack", 0.1, 100.0, 6.0, "ms"),
            log("Release", 10.0, 1000.0, 90.0, "ms"),
            lin("Ceiling", -24.0, 0.0, -0.5, "dB"),
            lin("Mix", 0.0, 100.0, 100.0, "%"),
            $(
                lin(concat!($n, " at -48"), -60.0, 0.0, -44.0, "dB"),
                lin(concat!($n, " at -36"), -60.0, 0.0, -31.0, "dB"),
                lin(concat!($n, " at -24"), -60.0, 0.0, -19.0, "dB"),
                lin(concat!($n, " at -12"), -60.0, 0.0, -10.0, "dB"),
                lin(concat!($n, " at 0"), -60.0, 0.0, -5.0, "dB"),
            )*
        ]
    };
}
/// The levels a curve has points at, dB, and where the curves begin in the table.
pub const LEVELS: [f32; 5] = [-48.0, -36.0, -24.0, -12.0, 0.0];
pub const CURVES_FROM: usize = 7;
const MAX_P: &[ParamDesc] = curves!["Low"; "Mid"; "High";];
effect!(MAXI: Maxi, MAX_P, "karvus.maximizer", "Multiband Maximizer", "Mixing", 4, "For lows, mids and highs you draw how loud each level should become: raise the left of a curve and quiet parts come up, lower the right and loud ones are held. A limiter behind them keeps the sum under the ceiling.");

/// What a curve makes of a level.
pub fn follow(curve: &[f32], db: f32) -> f32 {
    let at = ((db + 48.0) / 12.0).clamp(0.0, 4.0);
    let k = (at as usize).min(3);
    let y = curve[k] + (curve[k + 1] - curve[k]) * (at - k as f32);
    // past the ends: as much louder or quieter as at the end
    y + (db + 48.0).min(0.0) + db.max(0.0) * 0.3
}

#[derive(Default)]
struct Maxi {
    split: [Split; 2],
    dry: [Split; 2],
    env: [EnvFollower; 3],
    curve: [[f32; 5]; 3],
    now: [f32; 3],
    limit: Peak,
    set: [f32; 2],
    low: f32,
}

impl Fx for Maxi {
    const REST: f32 = 1.0;
    fn reset(&mut self, sr: f32) {
        self.limit.resize(2.0, 60.0, sr);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.set = [db_to_gain(p[0]), db_to_gain(p[5])];
        for c in 0..2 {
            self.split[c].set(&[p[1], p[2]], cx.sr);
            self.dry[c].set(&[p[1], p[2]], cx.sr);
        }
        for k in 0..3 {
            self.curve[k].copy_from_slice(&p[CURVES_FROM + k * 5..][..5]);
            let slow = [1.6, 1.0, 0.6][k];
            self.env[k].set(cx.sr, p[3] * slow, p[4] * slow);
        }
        self.low = 1.0;
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [input, top] = self.set;
        let b = [self.split[0].next(x[0] * input), self.split[1].next(x[1] * input)];
        let mut y = [0.0; 2];
        for k in 0..3 {
            let db = gain_to_db(self.env[k].next(b[0][k].abs().max(b[1][k].abs())));
            self.now[k] = db;
            // (what is hardly there stays there)
            let up = (follow(&self.curve[k], db) - db).clamp(-48.0, 24.0) * ((db + 90.0) / 30.0).clamp(0.0, 1.0);
            let g = db_to_gain(up);
            y[0] += b[0][k] * g;
            y[1] += b[1][k] * g;
        }
        let y = self.limit.next(y, top);
        self.low = self.low.min(self.limit.gain());
        y
    }
    fn dry(&mut self, x: [f32; 2]) -> [f32; 2] {
        [0, 1].map(|c| self.dry[c].next(x[c]).iter().sum())
    }
    fn latency(&self, _p: &[f32]) -> usize {
        self.limit.latency()
    }
    fn most_latency(&self) -> usize {
        self.limit.latency()
    }
    fn end(&mut self, cx: &Cx) {
        for k in 0..3 {
            cx.shared.set_meter(k, self.now[k]);
        }
        cx.shared.peak_meter(3, -gain_to_db(self.low));
    }
}

// ---------------------------------------------------------------- a slow hand on the level

/// Loudness over the last seconds, as the ear weighs it, that waits in pauses.
#[derive(Default)]
struct Slow {
    weigh: Weigh,
    quick: f32,
    mean: f32,
    full: f32,
    k: [f32; 2],
}

impl Slow {
    fn new(secs: f32, sr: f32) -> Self {
        Self { weigh: Weigh::new(sr), k: [1.0 / (0.4 * sr), 1.0 / (secs * sr)], ..Default::default() }
    }
    fn set(&mut self, secs: f32, sr: f32) {
        self.k[1] = 1.0 / (secs * sr);
    }
    #[inline]
    fn next(&mut self, x: [f32; 2]) {
        self.quick += (self.weigh.next(x) - self.quick) * self.k[0];
        // (quieter than -60 LUFS, or 20 below the rest: a pause)
        if self.quick > 1.2e-6 && self.quick > self.mean * 0.01 {
            self.full = (self.full + self.k[1]).min(1.0);
            // (at first the mean of what there is)
            self.mean += (self.quick - self.mean) * (self.k[1] / self.full.max(self.k[1]));
        }
    }
    fn heard(&self) -> bool {
        self.full > 0.0
    }
    fn lufs(&self) -> f32 {
        Weigh::lufs(self.mean)
    }
}

// ---------------------------------------------------------------- master chain

const MASTER_P: &[ParamDesc] = &[
    lin("Clean", 0.0, 100.0, 30.0, "%"),
    lin("Tone", -100.0, 100.0, 0.0, "%"),
    lin("Lows", -6.0, 6.0, 0.0, "dB"),
    lin("Highs", -6.0, 6.0, 0.0, "dB"),
    lin("Glue", 0.0, 100.0, 30.0, "%"),
    lin("Warmth", 0.0, 100.0, 15.0, "%"),
    lin("Width", 0.0, 200.0, 100.0, "%"),
    log("Mono below", 20.0, 400.0, 90.0, "Hz"),
    toggle("Set the loudness", true),
    lin("Loudness", -24.0, -6.0, -14.0, "LUFS"),
    lin("Ceiling", -6.0, 0.0, -1.0, "dB"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
];
effect!(MASTER: Master, MASTER_P, "karvus.masterchain", "Master Chain", "Mixing", 3, "A finished master in one device, for when you don't want to build one: cleaning, tone, glue, warmth, width, then the loudness you ask for, under a ceiling. It listens for a few seconds before the loudness settles, so let the loud part play once.");

#[derive(Default)]
struct Master {
    cut: [[Biquad; 5]; 2],
    split: [Split; 2],
    glue: EnvFollower,
    slow: Slow,
    gain: Smoother,
    limit: Peak,
    set: [f32; 7],
    auto: bool,
    least: [f32; 2],
}

impl Fx for Master {
    fn reset(&mut self, sr: f32) {
        self.glue.set(sr, 25.0, 220.0);
        self.slow = Slow::new(8.0, sr);
        self.gain.reset(sr, 400.0);
        self.limit.resize(3.0, 120.0, sr);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        let clean = p[0] / 100.0;
        for c in 0..2 {
            self.cut[c][0].c = biquad_coeffs(1, 10.0 + 25.0 * clean, 0.7, 0.0, cx.sr);
            self.cut[c][1].c = biquad_coeffs(4, 280.0, 0.7, -3.0 * clean, cx.sr);
            self.cut[c][2].c = biquad_coeffs(5, 110.0, 0.6, p[2] - p[1] * 0.03, cx.sr);
            self.cut[c][3].c = biquad_coeffs(6, 7000.0, 0.6, p[3] + p[1] * 0.03, cx.sr);
            self.cut[c][4].c = biquad_coeffs(4, 3400.0, 1.2, -1.5 * clean, cx.sr);
            self.split[c].set(&[p[7]], cx.sr);
        }
        self.auto = p[8] > 0.5;
        self.set = [p[4] / 100.0, p[5] / 100.0, p[6] / 100.0, p[9], db_to_gain(p[10]), 0.0, 0.0];
        self.least = [0.0, 1.0];
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [glue, warm, width, target, top, ..] = self.set;
        let y = [0, 1].map(|c| self.cut[c].iter_mut().fold(x[c], |v, b| b.next(v)));
        let loud = gain_to_db(self.glue.next(y[0].abs().max(y[1].abs())));
        let down = squeeze(loud, -20.0, 1.0 + 2.0 * glue, 12.0);
        self.least[0] = self.least[0].min(down);
        let g = db_to_gain(down + 3.0 * glue);
        let y = y.map(|v| {
            let v = v * g;
            v + (saturate(v * 1.6 + 0.12 * warm) - saturate(0.12 * warm) - v) * warm * 0.7
        });
        let b = [self.split[0].next(y[0]), self.split[1].next(y[1])];
        let low = 0.5 * (b[0][0] + b[1][0]);
        let (m, s) = (0.5 * (b[0][1] + b[1][1]), 0.5 * (b[0][1] - b[1][1]) * width);
        let y = [low + m + s, low + m - s];
        self.slow.next(y);
        let up = if self.auto && self.slow.heard() { (target - self.slow.lufs()).clamp(-24.0, 24.0) } else { 0.0 };
        let g = self.gain.next(db_to_gain(up));
        let y = self.limit.next(y.map(|v| v * g), top);
        self.least[1] = self.least[1].min(self.limit.gain());
        y
    }
    fn latency(&self, _p: &[f32]) -> usize {
        self.limit.latency()
    }
    fn most_latency(&self) -> usize {
        self.limit.latency()
    }
    fn end(&mut self, cx: &Cx) {
        cx.shared.peak_meter(0, -self.least[0]);
        cx.shared.peak_meter(1, -gain_to_db(self.least[1]));
        cx.shared.set_meter(2, gain_to_db(self.gain.value));
    }
}

// ---------------------------------------------------------------- auto gain

/// The loudness each mark measured last (LUFS, as bits).
static MARKS: [AtomicU32; 16] = [const { AtomicU32::new(0) }; 16];

const AUTO_P: &[ParamDesc] = &[
    choice("Does", &["Reach a loudness", "Mark the loudness here", "Match the mark"], 0.0),
    lin("Loudness", -40.0, -6.0, -18.0, "LUFS"),
    crate::dsp::effects::int("Mark", 1.0, 16.0, 1.0),
    log("Listens for", 0.5, 30.0, 4.0, "s"),
    lin("Most", 0.0, 30.0, 18.0, "dB"),
    lin("Output", -12.0, 12.0, 0.0, "dB"),
];
effect!(AUTO: Auto, AUTO_P, "karvus.autogain", "Auto Gain", "Mixing", 2, "Brings a track to a loudness and holds it there, slowly enough not to pump. Or put two of them around a chain, the first set to Mark and the last to Match: then the chain changes the sound but not the loudness, and you hear what it really does. Each pair needs a mark of its own.");

#[derive(Default)]
struct Auto {
    slow: Slow,
    gain: Smoother,
    set: [f32; 2],
    does: usize,
    mark: usize,
    to: f32,
}

impl Fx for Auto {
    fn reset(&mut self, sr: f32) {
        self.slow = Slow::new(4.0, sr);
        self.gain.reset(sr, 300.0);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.does = p[0] as usize;
        self.mark = (p[2] as usize).clamp(1, 16) - 1;
        self.set = [p[1], p[4]];
        self.slow.set(p[3], cx.sr);
        self.to = if self.does == 2 { f32::from_bits(MARKS[self.mark].load(Ordering::Relaxed)) } else { p[1] };
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        self.slow.next(x);
        let most = self.set[1];
        let up = if self.does != 1 && self.slow.heard() && self.to < 0.0 { (self.to - self.slow.lufs()).clamp(-most, most) } else { 0.0 };
        let g = self.gain.next(db_to_gain(up));
        x.map(|v| v * g)
    }
    fn end(&mut self, cx: &Cx) {
        let l = if self.slow.heard() { self.slow.lufs() } else { 0.0 };
        if self.does == 1 {
            MARKS[self.mark].store(l.to_bits(), Ordering::Relaxed);
        }
        cx.shared.set_meter(0, l);
        cx.shared.set_meter(1, gain_to_db(self.gain.value));
    }
}


#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine, tone_level};
    use crate::audio::AudioBuf;

    const SR: u32 = 48_000;

    fn top(y: &AudioBuf) -> f32 {
        y.channels.iter().flatten().fold(0.0f32, |m, v| m.max(v.abs()))
    }

    #[test]
    fn ceilings_hold() {
        let x = sine(330.0, 1.0, 0.9, SR);
        for (id, set) in [
            ("karvus.clipper", &[("Drive", 24.0), ("Ceiling", -3.0)][..]),
            ("karvus.clipper", &[("Drive", 24.0), ("Ceiling", -3.0), ("Oversampling", 0.0), ("Softness", 100.0)]),
            ("karvus.loudnesswar", &[("Victory", 100.0), ("Ceiling", -3.0)]),
            ("karvus.maximizer", &[("Input", 24.0), ("Ceiling", -3.0)]),
            ("karvus.masterchain", &[("Loudness", -6.0), ("Ceiling", -3.0)]),
        ] {
            let y = render(id, set, &x);
            assert!(top(&y) <= 0.7081 && top(&y) > 0.6, "{id}: {}", top(&y));
        }
        // quiet sounds aren't touched by a clipper
        let q = sine(330.0, 0.5, 0.1, SR);
        let y = render("karvus.clipper", &[("Drive", 0.0)], &q);
        assert!((rms(&y.channels[0][4800..]) / rms(&q.channels[0][4800..]) - 1.0).abs() < 0.01);
        let only = render("karvus.clipper", &[("Drive", 0.0), ("Only what is cut", 1.0), ("Oversampling", 0.0)], &q);
        assert!(top(&only) < 1e-6);
    }

    #[test]
    fn winning_makes_all_levels_one() {
        let l = |amp: f32| rms(&render("karvus.loudnesswar", &[("Victory", 100.0)], &sine(400.0, 1.0, amp, SR)).channels[0][9600..]);
        assert!((l(0.01) / l(0.5) - 1.0).abs() < 0.1 && l(0.01) > 0.7, "{} {}", l(0.01), l(0.5));
        assert!(l(0.0005) < 1e-3, "gated");
    }

    #[test]
    fn levels_follow_the_drawn_curve() {
        let flat: Vec<(String, f32)> = ["Low", "Mid", "High"].iter().flat_map(|b| super::LEVELS.map(|l| (format!("{b} at {l}"), l))).collect();
        let run = |over: &[(&str, f32)], amp: f32| {
            let set: Vec<(&str, f32)> = flat.iter().map(|(n, v)| (n.as_str(), *v)).chain(over.iter().copied()).collect();
            let y = render("karvus.maximizer", &set, &sine(800.0, 1.0, amp, SR));
            20.0 * (tone_level(&y.channels[0], 800.0, SR) / amp).log10()
        };
        assert!(run(&[], 0.063).abs() < 0.5, "{}", run(&[], 0.063));
        let up = run(&[("Mid at -24", -14.0)], 0.063);
        assert!((up - 10.0).abs() < 1.5, "{up}");
    }

    #[test]
    fn it_gets_as_loud_as_asked() {
        // (a sine of 1 kHz on both sides at -20 dBFS is about -20 LUFS)
        for (id, set, want) in [("karvus.autogain", &[("Loudness", -14.0)][..], -14.0), ("karvus.masterchain", &[("Loudness", -16.0), ("Glue", 0.0), ("Warmth", 0.0), ("Clean", 0.0)], -16.0)] {
            let y = render(id, set, &sine(997.0, 8.0, 0.1, SR));
            let (l, ..) = crate::dsp::loudness::measure(&y.channels.iter().map(|c| c[240_000..].to_vec()).collect::<Vec<_>>(), SR);
            assert!((l - want).abs() < 1.0, "{id}: {l}");
        }
    }

    #[test]
    fn a_mark_is_matched() {
        let x = sine(997.0, 4.0, 0.2, SR);
        render("karvus.autogain", &[("Does", 1.0), ("Mark", 16.0)], &x);
        let quiet = sine(997.0, 6.0, 0.05, SR);
        let y = render("karvus.autogain", &[("Does", 2.0), ("Mark", 16.0)], &quiet);
        let l = rms(&y.channels[0][240_000..]) / rms(&x.channels[0]);
        assert!((l - 1.0).abs() < 0.08, "{l}");
    }
}
