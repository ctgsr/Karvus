//! Lows, highs and the balance between: Air, Sub Maker, Bass Enhancer, DJ Isolator, Tilt EQ,
//! Graphic EQ and Band Imager.

use super::each::{effect, Fx};
use super::Cx;
use crate::dsp::effects::{biquad_coeffs, choice, lin, log, toggle, ParamDesc};
use crate::dsp::rt::split::Split;
use crate::dsp::rt::{db_to_gain, saturate, Biquad, DcBlock, EnvFollower, Oversampler, Smoother, Svf, BYPASS};

// ---------------------------------------------------------------- air

const AIR_P: &[ParamDesc] = &[
    choice("Kind", &["Clear", "Sparkle"], 0.0),
    lin("Air", 0.0, 100.0, 40.0, "%"),
    log("From", 2000.0, 16_000.0, 8000.0, "Hz"),
    lin("Tame esses", 0.0, 100.0, 40.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(AIR: Air, AIR_P, "karvus.air", "Air", "Mixing", 0, "Opens the top. Clear lifts what is there with a very wide curve, Sparkle makes new highs out of the ones below, for dull recordings that have none. Tame esses holds back when the top gets loud by itself.");

#[derive(Default)]
struct Air {
    high: [[Biquad; 2]; 2],
    new: [Biquad; 2],
    over: [Oversampler; 2],
    env: EnvFollower,
    all: EnvFollower,
    set: [f32; 3],
}

impl Fx for Air {
    const REST: f32 = 0.5;
    fn reset(&mut self, sr: f32) {
        self.env.set(sr, 0.5, 40.0);
        self.all.set(sr, 5.0, 200.0);
        self.over.iter_mut().for_each(|o| o.reset(sr));
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.set = [p[0], p[1] / 100.0, p[3] / 100.0];
        for c in 0..2 {
            // (one gentle slope for the lift, two for the part that is worked on)
            self.high[c][0].c = biquad_coeffs(1, p[2].min(cx.sr * 0.4), 0.5, 0.0, cx.sr);
            self.high[c][1].c = biquad_coeffs(1, (p[2] * 0.5).min(cx.sr * 0.4), 0.7, 0.0, cx.sr);
            self.new[c].c = biquad_coeffs(1, p[2].min(cx.sr * 0.4), 0.7, 0.0, cx.sr);
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [kind, much, tame] = self.set;
        let up = [0, 1].map(|c| {
            if kind < 0.5 {
                self.high[c][0].next(x[c]) * 2.6
            } else {
                let h = self.high[c][1].next(x[c]);
                // each wave folded once: an octave up, as loud as it was
                let v = self.over[c].run(h * 4.0, |v| v.abs() - 0.35 * saturate(v * v)) * 0.6;
                self.new[c].next(v)
            }
        });
        let loud = self.env.next(up[0].abs().max(up[1].abs()));
        let usual = self.all.next(x[0].abs().max(x[1].abs())) + 1e-5;
        let g = 1.0 / (1.0 + tame * 4.0 * (loud / usual - 0.5).max(0.0));
        [0, 1].map(|c| x[c] + up[c] * much * much * 1.3 * g)
    }
}

// ---------------------------------------------------------------- sub maker

const SUB_P: &[ParamDesc] = &[
    lin("Octave down", -48.0, 12.0, -6.0, "dB"),
    log("Listen below", 50.0, 400.0, 140.0, "Hz"),
    lin("Thump", -48.0, 12.0, -48.0, "dB"),
    log("Thump tune", 25.0, 120.0, 45.0, "Hz"),
    log("Thump length", 40.0, 1500.0, 260.0, "ms"),
    lin("Thump drop", 0.0, 24.0, 12.0, "st"),
    lin("Thump on", -48.0, 0.0, -20.0, "dB"),
    lin("Sound itself", -48.0, 6.0, 0.0, "dB"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(SUB: Sub, SUB_P, "karvus.submaker", "Sub Maker", "Mixing", 1, "Puts lows under a sound that has none. Octave down follows the bass and plays an octave below it; Thump sets off a falling sine with every hit that is louder than Thump on, like a second kick. The levels start at off.");

#[derive(Default)]
struct Sub {
    ear: [Biquad; 2],
    env: EnvFollower,
    low: Smoother,
    flip: f32,
    above: bool,
    smooth: [Biquad; 2],
    hit: EnvFollower,
    slow: EnvFollower,
    armed: bool,
    turn: f32,
    ring: f32,
    set: [f32; 7],
    lit: f32,
    sr: f32,
}

impl Fx for Sub {
    const REST: f32 = 3.0;
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.flip = 1.0;
        self.armed = true;
        self.env.set(sr, 6.0, 90.0);
        self.hit.set(sr, 0.5, 50.0);
        self.slow.set(sr, 40.0, 60.0);
        self.low.reset(sr, 1.5);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        let level = |db: f32| if db <= -47.9 { 0.0 } else { db_to_gain(db) };
        for k in 0..2 {
            self.ear[k].c = biquad_coeffs(0, p[1], [0.541, 1.307][k], 0.0, cx.sr);
            self.smooth[k].c = biquad_coeffs(0, p[1] * 0.6, [0.541, 1.307][k], 0.0, cx.sr);
        }
        self.set = [level(p[0]) * 1.5, level(p[2]), p[3], (-6.9 / (p[4] * 0.001 * cx.sr)).exp(), p[5], db_to_gain(p[6]), level(p[7])];
        self.lit = 0.0;
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [down, thump, tune, fall, drop, on, itself] = self.set;
        let mono = 0.5 * (x[0] + x[1]);
        let low = self.ear.iter_mut().fold(mono, |v, b| b.next(v));
        let loud = self.env.next(low.abs());
        // every second time the wave comes up through the middle, the other way round
        let gate = loud * 0.25 + 1e-6;
        if !self.above && low > gate {
            self.above = true;
            self.flip = -self.flip;
        } else if self.above && low < -gate {
            self.above = false;
        }
        let square = self.low.next(self.flip) * loud;
        let sub = self.smooth.iter_mut().fold(square, |v, b| b.next(v));
        // a hit: well above what was just heard
        let (hit, usual) = (self.hit.next(mono.abs()), self.slow.next(mono.abs()));
        if self.armed && hit > on && hit > usual * 1.6 {
            self.armed = false;
            (self.ring, self.turn) = (1.0, 0.0);
            self.lit = 1.0;
        } else if hit < usual * 1.2 {
            self.armed = true;
        }
        self.ring *= fall;
        // (falls in pitch as a drum does)
        let hz = tune * 2f32.powf(drop / 12.0 * self.ring.powi(4));
        self.turn = (self.turn + hz / self.sr).fract();
        let boom = if self.ring > 1e-5 { (self.turn * std::f32::consts::TAU).sin() * self.ring.sqrt().min(1.0) * thump } else { 0.0 };
        x.map(|v| v * itself + sub * down + boom)
    }
    fn end(&mut self, cx: &Cx) {
        cx.shared.peak_meter(0, self.lit);
    }
}

// ---------------------------------------------------------------- bass enhancer

const BASS_P: &[ParamDesc] = &[
    log("Lows up to", 40.0, 300.0, 110.0, "Hz"),
    lin("Harmonics", 0.0, 100.0, 45.0, "%"),
    lin("Odd or even", 0.0, 100.0, 50.0, "%"),
    lin("Keep the lows", 0.0, 200.0, 100.0, "%"),
    toggle("Only what is new", false),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(BASS: Bass, BASS_P, "karvus.bassenhancer", "Bass Enhancer", "Mixing", 0, "Makes the bass heard on small speakers: it adds the harmonics of the lows, and the ear fills in the note below them. Turn Keep the lows down to save room in a full mix while the bass still seems to be there.");

#[derive(Default)]
struct Bass {
    split: [Split; 2],
    dry: [Split; 2],
    env: [EnvFollower; 2],
    band: [[Biquad; 2]; 2],
    dc: [DcBlock; 2],
    over: [Oversampler; 2],
    set: [f32; 3],
    only: bool,
}

impl Fx for Bass {
    const REST: f32 = 0.5;
    fn reset(&mut self, sr: f32) {
        for c in 0..2 {
            self.env[c].set(sr, 3.0, 80.0);
            self.dc[c].reset(sr);
            self.over[c].reset(sr);
        }
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.set = [p[1] / 100.0, p[2] / 100.0, p[3] / 100.0];
        self.only = p[4] > 0.5;
        for c in 0..2 {
            self.split[c].set(&[p[0]], cx.sr);
            self.dry[c].set(&[p[0]], cx.sr);
            self.band[c][0].c = biquad_coeffs(1, p[0] * 0.9, 0.7, 0.0, cx.sr);
            self.band[c][1].c = biquad_coeffs(0, p[0] * 7.0, 0.7, 0.0, cx.sr);
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let [much, even, keep] = self.set;
        [0, 1].map(|c| {
            let [low, high, ..] = self.split[c].next(x[c]);
            let loud = self.env[c].next(low.abs()) + 1e-5;
            // as rich when quiet as when loud
            let v = self.over[c].run(low / loud, |v| {
                let v = v.clamp(-1.6, 1.6);
                (v.abs() * 1.6 - 1.0) * even + saturate(v * 3.0) * (1.0 - even)
            });
            let v = self.dc[c].next(v) * loud;
            let new = self.band[c].iter_mut().fold(v, |v, b| b.next(v)) * much * 1.8;
            if self.only { new } else { low * keep + high + new }
        })
    }
    fn dry(&mut self, x: [f32; 2]) -> [f32; 2] {
        [0, 1].map(|c| self.dry[c].next(x[c]).iter().sum())
    }
}

// ---------------------------------------------------------------- isolator

const ISO_P: &[ParamDesc] = &[
    lin("Low", -60.0, 9.0, 0.0, "dB"),
    lin("Mid", -60.0, 9.0, 0.0, "dB"),
    lin("High", -60.0, 9.0, 0.0, "dB"),
    lin("Sweep", -100.0, 100.0, 0.0, "%"),
    lin("Resonance", 0.0, 100.0, 35.0, "%"),
    log("Low split", 80.0, 600.0, 240.0, "Hz"),
    log("High split", 1000.0, 8000.0, 2700.0, "Hz"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
];
effect!(ISO: Iso, ISO_P, "karvus.isolator", "DJ Isolator", "Mixing", 0, "The equaliser of a DJ mixer: all the way down each band is really gone. Sweep is the one knob for a build-up: to the left the highs close down to a rumble, to the right the lows thin out to a hiss.");

#[derive(Default)]
struct Iso {
    split: [Split; 2],
    dry: [Split; 2],
    g: [Smoother; 3],
    to: [f32; 3],
    filter: [[Svf; 2]; 2],
    sweep: Smoother,
    aim: f32,
    res: f32,
    tick: usize,
    sr: f32,
}

impl Fx for Iso {
    const REST: f32 = 0.5;
    fn reset(&mut self, sr: f32) {
        self.sr = sr;
        self.g.iter_mut().for_each(|g| g.reset(sr, 8.0));
        self.sweep.reset(sr, 15.0);
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        self.to = [p[0], p[1], p[2]].map(|v| if v <= -59.9 { 0.0 } else { db_to_gain(v) });
        self.aim = p[3] / 100.0;
        self.res = p[4] / 100.0 * 0.85;
        for c in 0..2 {
            self.split[c].set(&[p[5], p[6]], cx.sr);
            self.dry[c].set(&[p[5], p[6]], cx.sr);
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let g = [0, 1, 2].map(|k| self.g[k].next(self.to[k]));
        let s = self.sweep.next(self.aim);
        if self.tick % 8 == 0 {
            let far = ((s.abs() - 0.02) / 0.98).max(0.0);
            let hz = if s < 0.0 { 20_000.0 * (80.0f32 / 20_000.0).powf(far) } else { 20.0 * (9000.0f32 / 20.0).powf(far) };
            for f in &mut self.filter {
                f[0].set(hz, 0.3, self.sr);
                f[1].set(hz, 0.3 + 0.65 * self.res, self.sr);
            }
        }
        self.tick = (self.tick + 1) % 8;
        // (fades in over the first few percent: no jump at the middle)
        let on = ((s.abs() - 0.02) / 0.03).clamp(0.0, 1.0);
        [0, 1].map(|c| {
            let b = self.split[c].next(x[c]);
            let v = b[0] * g[0] + b[1] * g[1] + b[2] * g[2];
            let [f1, f2] = &mut self.filter[c];
            let a = f1.next(v);
            let y = if s < 0.0 { f2.next(a.lp).lp } else { f2.next(a.hp).hp };
            v + (y - v) * on
        })
    }
    fn dry(&mut self, x: [f32; 2]) -> [f32; 2] {
        [0, 1].map(|c| self.dry[c].next(x[c]).iter().sum())
    }
}

// ---------------------------------------------------------------- tilt

const TILT_P: &[ParamDesc] = &[
    lin("Tilt", -12.0, 12.0, 0.0, "dB"),
    log("Turns at", 200.0, 5000.0, 900.0, "Hz"),
    choice("Slope", &["Gentle", "Firm"], 0.0),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(TILT: TiltEq, TILT_P, "karvus.tilt", "Tilt EQ", "Mixing", 0, "One knob between dark and bright: the whole spectrum turns around one frequency like a seesaw. Right is brighter and thinner, left darker and fuller.");

#[derive(Default)]
struct TiltEq {
    shelf: [[Biquad; 2]; 2],
}

impl Fx for TiltEq {
    const REST: f32 = 0.5;
    fn reset(&mut self, _sr: f32) {}
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        // half of it on each side
        let (q, apart) = if p[2] < 0.5 { (0.35, 1.0) } else { (0.7, 1.4) };
        for s in &mut self.shelf {
            s[0].c = if p[0] == 0.0 { BYPASS } else { biquad_coeffs(5, p[1] / apart, q, -p[0] * 0.5, cx.sr) };
            s[1].c = if p[0] == 0.0 { BYPASS } else { biquad_coeffs(6, p[1] * apart, q, p[0] * 0.5, cx.sr) };
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        [0, 1].map(|c| self.shelf[c].iter_mut().fold(x[c], |v, b| b.next(v)))
    }
}

// ---------------------------------------------------------------- graphic eq

pub const SLIDERS: usize = 31;
/// Where the sliders begin in the table.
pub const SLIDERS_FROM: usize = 4;
macro_rules! sliders {
    ($($n:literal)*) => {
        &[
            choice("Bands", &["10", "31"], 0.0),
            lin("Reach", 0.0, 100.0, 100.0, "%"),
            lin("Mix", 0.0, 100.0, 100.0, "%"),
            lin("Output", -24.0, 24.0, 0.0, "dB"),
            $(lin(concat!($n, " Hz"), -12.0, 12.0, 0.0, "dB"),)*
        ]
    };
}
const GRAPHIC_P: &[ParamDesc] = sliders!("20" "25" "31.5" "40" "50" "63" "80" "100" "125" "160" "200" "250" "315" "400" "500" "630" "800" "1000" "1250" "1600" "2000" "2500" "3150" "4000" "5000" "6300" "8000" "10000" "12500" "16000" "20000");
/// The centre of a slider, Hz.
pub fn slider_hz(k: usize) -> f32 {
    1000.0 * 10f32.powf((k as f32 - 17.0) / 10.0)
}
/// Whether a slider counts with ten bands: every third, from 31.5 Hz.
pub fn of_ten(k: usize) -> bool {
    k % 3 == 2 && k < 30
}
effect!(GRAPHIC: Graphic, GRAPHIC_P, "karvus.graphiceq", "Graphic EQ", "Mixing", 0, "A row of sliders with fixed frequencies: draw the curve you want with one stroke. Ten bands an octave wide, or 31 a third of an octave wide. Reach makes the whole curve flatter.");

struct Graphic {
    f: [Vec<Biquad>; 2],
    made: Vec<f32>,
    on: Vec<usize>,
}

impl Default for Graphic {
    fn default() -> Self {
        Self { f: [vec![Biquad::default(); SLIDERS], vec![Biquad::default(); SLIDERS]], made: Vec::new(), on: Vec::with_capacity(SLIDERS) }
    }
}

impl Fx for Graphic {
    const REST: f32 = 0.5;
    fn reset(&mut self, _sr: f32) {
        self.made = vec![f32::NAN; GRAPHIC_P.len()];
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        if self.made == p {
            return;
        }
        self.made.copy_from_slice(p);
        self.on.clear();
        let ten = p[0] < 0.5;
        for k in 0..SLIDERS {
            let db = p[SLIDERS_FROM + k] * p[1] / 100.0;
            if db == 0.0 || (ten && !of_ten(k)) || slider_hz(k) > cx.sr * 0.45 {
                self.f.iter_mut().for_each(|f| f[k].clear());
                continue;
            }
            let c = biquad_coeffs(4, slider_hz(k), if ten { 1.41 } else { 4.32 }, db, cx.sr);
            self.f.iter_mut().for_each(|f| f[k].c = c);
            self.on.push(k);
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        [0, 1].map(|c| self.on.iter().fold(x[c], |v, k| self.f[c][*k].next(v)))
    }
}

// ---------------------------------------------------------------- band imager

const IMAGE_P: &[ParamDesc] = &[
    log("Split 1", 40.0, 1000.0, 150.0, "Hz"),
    log("Split 2", 200.0, 4000.0, 900.0, "Hz"),
    log("Split 3", 1000.0, 16_000.0, 5000.0, "Hz"),
    toggle("Hear it in mono", false),
    lin("Low width", 0.0, 200.0, 0.0, "%"),
    lin("Low pan", -100.0, 100.0, 0.0, "%"),
    lin("Low mid width", 0.0, 200.0, 100.0, "%"),
    lin("Low mid pan", -100.0, 100.0, 0.0, "%"),
    lin("High mid width", 0.0, 200.0, 120.0, "%"),
    lin("High mid pan", -100.0, 100.0, 0.0, "%"),
    lin("High width", 0.0, 200.0, 140.0, "%"),
    lin("High pan", -100.0, 100.0, 0.0, "%"),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
effect!(IMAGE: Image, IMAGE_P, "karvus.bandimager", "Band Imager", "Mixing", 0, "Four bands, each as wide as you want it and where you want it: lows in the middle, highs all around. Only widens what is already different between the sides. Hear it in mono is for checking: whatever gets quiet there would be gone on a phone.");

#[derive(Default)]
struct Image {
    split: [Split; 2],
    dry: [Split; 2],
    set: [(f32, f32, f32); 4],
    g: [[Smoother; 3]; 4],
    mono: bool,
}

impl Fx for Image {
    const REST: f32 = 0.5;
    fn reset(&mut self, sr: f32) {
        self.g.iter_mut().flatten().for_each(|g| g.reset(sr, 10.0));
    }
    fn prep(&mut self, cx: &Cx) {
        let p = cx.p;
        let a = p[0];
        let b = p[1].max(a * 1.2);
        let cuts = [a, b, p[2].max(b * 1.2)];
        for c in 0..2 {
            self.split[c].set(&cuts, cx.sr);
            self.dry[c].set(&cuts, cx.sr);
        }
        self.mono = p[3] > 0.5;
        for k in 0..4 {
            let pan = p[5 + k * 2] / 100.0;
            self.set[k] = (p[4 + k * 2] / 100.0, 1.0 - pan.max(0.0), 1.0 + pan.min(0.0));
        }
    }
    fn next(&mut self, x: [f32; 2], _i: usize, _cx: &Cx) -> [f32; 2] {
        let b = [self.split[0].next(x[0]), self.split[1].next(x[1])];
        let mut y = [0.0; 2];
        for k in 0..4 {
            let (w, l, r) = self.set[k];
            let [gw, gl, gr] = &mut self.g[k];
            let (w, l, r) = (gw.next(w), gl.next(l), gr.next(r));
            let (m, s) = (0.5 * (b[0][k] + b[1][k]), 0.5 * (b[0][k] - b[1][k]) * w);
            y[0] += (m + s) * l;
            y[1] += (m - s) * r;
        }
        if self.mono { [0.5 * (y[0] + y[1]); 2] } else { y }
    }
    fn dry(&mut self, x: [f32; 2]) -> [f32; 2] {
        [0, 1].map(|c| self.dry[c].next(x[c]).iter().sum())
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine, tone_level};
    use crate::audio::AudioBuf;

    const SR: u32 = 48_000;

    fn db(id: &str, set: &[(&str, f32)], hz: f32) -> f32 {
        20.0 * (tone_level(&render(id, set, &sine(hz, 1.0, 0.1, SR)).channels[0], hz, SR) / 0.1).log10()
    }

    #[test]
    fn air_is_up_there() {
        let set = [("Air", 100.0), ("Tame esses", 0.0)];
        assert!(db("karvus.air", &set, 14_000.0) > 6.0 && db("karvus.air", &set, 300.0).abs() < 0.5);
        // new highs out of a tone below them
        let y = render("karvus.air", &[("Kind", 1.0), ("Air", 100.0), ("Tame esses", 0.0)], &sine(6000.0, 0.5, 0.2, SR));
        assert!(tone_level(&y.channels[0], 12_000.0, SR) > 0.01);
    }

    #[test]
    fn an_octave_below() {
        let y = render("karvus.submaker", &[("Octave down", 0.0)], &sine(100.0, 1.0, 0.3, SR));
        let low = tone_level(&y.channels[0], 50.0, SR);
        assert!((0.1..0.6).contains(&low), "{low}");
        let y = render("karvus.submaker", &[("Octave down", -48.0)], &sine(100.0, 1.0, 0.3, SR));
        assert!(tone_level(&y.channels[0], 50.0, SR) < 1e-3);
        // one thump for one hit
        let mut x = AudioBuf::new(2, 48_000, SR);
        x.channels.iter_mut().for_each(|c| c[4800..5000].fill(0.6));
        let y = render("karvus.submaker", &[("Octave down", -48.0), ("Thump", 0.0), ("Sound itself", -48.0)], &x);
        assert!(rms(&y.channels[0][..4700]) < 1e-6 && rms(&y.channels[0][5200..9000]) > 0.2 && rms(&y.channels[0][40_000..]) < 0.01);
    }

    #[test]
    fn small_speakers_hear_the_bass() {
        let set = [("Keep the lows", 0.0)];
        let y = render("karvus.bassenhancer", &set, &sine(55.0, 1.0, 0.3, SR));
        let part = |hz: f32| tone_level(&y.channels[0], hz, SR);
        assert!(part(110.0) + part(165.0) > 0.03 && part(55.0) < 0.1, "{} {} {}", part(55.0), part(110.0), part(165.0));
        assert!(db("karvus.bassenhancer", &[], 2000.0).abs() < 0.5);
    }

    #[test]
    fn bands_go_away() {
        for (hz, name) in [(60.0, "Low"), (900.0, "Mid"), (9000.0, "High")] {
            assert!(db("karvus.isolator", &[(name, -60.0)], hz) < -30.0, "{name}");
            assert!(db("karvus.isolator", &[], hz).abs() < 0.3, "{name}");
        }
        assert!(db("karvus.isolator", &[("Sweep", -90.0)], 5000.0) < -40.0 && db("karvus.isolator", &[("Sweep", 90.0)], 100.0) < -40.0);
    }

    #[test]
    fn a_seesaw() {
        for slope in [0.0, 1.0] {
            let at = |hz: f32| db("karvus.tilt", &[("Tilt", 12.0), ("Slope", slope)], hz);
            assert!(at(40.0) < -4.5 && at(16_000.0) > 4.5 && at(900.0).abs() < 1.0, "{} {} {}", at(40.0), at(900.0), at(16_000.0));
        }
    }

    #[test]
    fn sliders_do_what_they_show() {
        assert!((db("karvus.graphiceq", &[("1000 Hz", 9.0)], 1000.0) - 9.0).abs() < 0.3);
        assert!((db("karvus.graphiceq", &[("Bands", 1.0), ("1250 Hz", -9.0)], 1259.0) + 9.0).abs() < 0.3);
        assert!(db("karvus.graphiceq", &[("1250 Hz", -9.0)], 1259.0).abs() < 0.1, "not one of the ten");
        assert!((db("karvus.graphiceq", &[("1000 Hz", 8.0), ("Reach", 50.0)], 1000.0) - 4.0).abs() < 0.3);
    }

    #[test]
    fn bands_have_their_width() {
        let mut x = sine(5500.0, 0.5, 0.3, SR);
        let low = sine(60.0, 0.5, 0.3, SR);
        for i in 0..x.len() {
            (x.channels[0][i], x.channels[1][i]) = (x.channels[0][i] + low.channels[0][i], -low.channels[0][i]);
        }
        let y = render("karvus.bandimager", &[("High width", 100.0), ("High mid width", 100.0)], &x);
        assert!(tone_level(&y.channels[0], 60.0, SR) < 0.01, "lows in the middle: nothing of a difference is left");
        assert!(tone_level(&y.channels[0], 5500.0, SR) > tone_level(&y.channels[1], 5500.0, SR) * 5.0);
        let y = render("karvus.bandimager", &[("Hear it in mono", 1.0)], &x);
        assert!(y.channels[0].iter().zip(&y.channels[1]).all(|(a, b)| (a - b).abs() < 1e-5));
    }
}
