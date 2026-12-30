//! Shifting the pitch of what plays: grains cut in step with a voice's own waves, and a read
//! head that jumps where the sound looks the same.

use std::f32::consts::PI;
use std::sync::OnceLock;

const TAPS: usize = 16;
const STEPS: usize = 512;
type Table = Vec<[f32; TAPS]>;

/// Windowed sinc for reading between samples.
fn table() -> &'static Table {
    static T: OnceLock<Table> = OnceLock::new();
    T.get_or_init(|| {
        (0..=STEPS)
            .map(|s| {
                let t = s as f32 / STEPS as f32;
                let mut row: [f32; TAPS] = std::array::from_fn(|k| {
                    let x = k as f32 - (TAPS / 2 - 1) as f32 - t;
                    let w = 0.5 + 0.5 * (PI * x / (TAPS / 2) as f32).clamp(-PI, PI).cos();
                    let s = if x.abs() < 1e-6 { 1.0 } else { (PI * x).sin() / (PI * x) };
                    s * w
                });
                let sum: f32 = row.iter().sum();
                row.iter_mut().for_each(|v| *v /= sum);
                row
            })
            .collect()
    })
}

/// What was heard lately, read at any point in time. Times count samples from the start.
#[derive(Default)]
pub struct Past {
    buf: [Vec<f32>; 2],
    now: i64,
    table: Option<&'static Table>,
}

impl Past {
    /// How close to the newest sample it can be read.
    pub const EDGE: f32 = TAPS as f32 / 2.0 + 1.0;
    /// Room for `n` samples. Allocates: call from `reset`.
    pub fn resize(&mut self, n: usize) {
        let n = (n + 2 * TAPS).next_power_of_two();
        *self = Self { buf: [vec![0.0; n], vec![0.0; n]], now: -1, table: Some(table()) };
    }
    #[inline]
    pub fn push(&mut self, x: [f32; 2]) {
        self.now += 1;
        let k = self.now as usize & (self.buf[0].len() - 1);
        self.buf[0][k] = x[0];
        self.buf[1][k] = x[1];
    }
    /// The time of the newest sample.
    pub fn now(&self) -> i64 {
        self.now
    }
    #[inline]
    pub fn sample(&self, at: i64) -> [f32; 2] {
        let k = at as usize & (self.buf[0].len() - 1);
        [self.buf[0][k], self.buf[1][k]]
    }
    #[inline]
    pub fn read(&self, at: f64) -> [f32; 2] {
        let i = at.floor();
        let t = (at - i) as f32;
        let i = i as i64;
        let Some(table) = self.table.filter(|_| t > 1e-4) else { return self.sample(i) };
        let row = &table[(t * STEPS as f32 + 0.5) as usize];
        let mask = self.buf[0].len() - 1;
        let from = (i - (TAPS as i64 / 2 - 1)) as usize & mask;
        let mut y = [0.0; 2];
        for (y, buf) in y.iter_mut().zip(&self.buf) {
            *y = match buf.get(from..from + TAPS) {
                Some(b) => b.iter().zip(row).map(|(a, b)| a * b).sum(),
                None => (0..TAPS).map(|k| buf[(from + k) & mask] * row[k]).sum(),
            };
        }
        y
    }
}

/// One shifted copy of a voice, made of grains two of its waves long. The throat stays as it is
/// unless `formant` moves it. Where there is no pitch the sound passes as it was.
#[derive(Default)]
pub struct Grains {
    out: [Vec<f32>; 2],
    /// Where the next grain goes, and where the last one was taken.
    to: f64,
    from: f64,
    left: f32,
    voiced: bool,
    plain: f32,
}

impl Grains {
    /// Delay (samples) needed for voices down to `lowest` Hz.
    pub fn late(lowest: f32, sr: f32) -> f32 {
        (2.5 * sr / lowest + 2.0 * Past::EDGE).ceil()
    }
    /// Allocates: call from `reset`.
    pub fn resize(&mut self, sr: f32) {
        let n = ((sr / 8.0) as usize).next_power_of_two();
        let plain = (sr * 0.006).round();
        *self = Self { out: [vec![0.0; n], vec![0.0; n]], left: plain, plain, ..Default::default() };
    }
    /// The next sample, `late` (whole) samples behind the newest of `past`. `hz`: the pitch
    /// there, 0 for none. Call once for each sample pushed.
    #[inline]
    pub fn next(&mut self, past: &Past, late: f32, hz: f32, sr: f32, ratio: f32, formant: f32) -> [f32; 2] {
        let now = past.now();
        let formant = formant.clamp(0.4, 2.5);
        while self.to - (self.left / formant) as f64 - 1.0 <= now as f64 {
            self.place(past, late, hz, sr, ratio.clamp(0.2, 5.0), formant);
        }
        let k = now as usize & (self.out[0].len() - 1);
        [std::mem::take(&mut self.out[0][k]), std::mem::take(&mut self.out[1][k])]
    }
    fn place(&mut self, past: &Past, late: f32, hz: f32, sr: f32, ratio: f32, formant: f32) {
        let now = past.now() as f64;
        let voiced = hz > 20.0;
        let (wave, ratio) = if voiced { (sr / hz, ratio) } else { (self.plain, 1.0) };
        if self.to < now - 1.0 {
            // (after a jump in time)
            self.to = now;
        }
        if !voiced {
            self.to = self.to.round();
        }
        let want = self.to - late as f64;
        self.from = if voiced && self.voiced { self.from + wave as f64 * ((want - self.from) / wave as f64).round() } else { want };
        self.voiced = voiced;
        // no further than what has been heard, and than there is room for
        let room = ((now - Past::EDGE as f64 - self.from) as f32).max(8.0);
        let (l, r) = (self.left.min(room), wave.min(room));
        let g = (formant / ratio).sqrt();
        let (a, b) = ((self.to - (l / formant) as f64).ceil().max(now), (self.to + (r / formant) as f64).floor());
        let mask = self.out[0].len() - 1;
        let b = b.min(now + mask as f64);
        let mut k = a;
        while k <= b {
            let d = (k - self.to) * formant as f64;
            let half = if d < 0.0 { l } else { r };
            let w = 0.5 + 0.5 * (PI * d as f32 / half).clamp(-PI, PI).cos();
            let y = past.read(self.from + d);
            let i = k as usize & mask;
            self.out[0][i] += y[0] * w * g;
            self.out[1][i] += y[1] * w * g;
            k += 1.0;
        }
        self.left = wave;
        self.to += (wave / ratio) as f64;
    }
}

/// A head that reads faster or slower than time, for any sound. When it runs out of room it
/// jumps to where the waves look the same, so a small detune is steady instead of wobbling.
#[derive(Clone, Copy, Default)]
pub struct Splice {
    /// How far behind the newest sample the head is (0: not begun).
    at: f64,
    old: f64,
    fade: f32,
    step: f32,
}

impl Splice {
    /// Room `past` must have for heads that stay within `range` samples.
    pub fn room(range: f32, sr: f32) -> usize {
        (range + 0.1 * sr) as usize
    }
    /// The next sample of a head that stays between `near` and `near + range` samples back.
    #[inline]
    pub fn next(&mut self, past: &Past, ratio: f32, near: f32, range: f32, sr: f32) -> [f32; 2] {
        let away = 1.0 - ratio as f64;
        if self.at == 0.0 {
            self.at = (near + range * 0.5).max(Past::EDGE) as f64;
            self.step = 1.0 / (0.007 * sr);
        }
        self.at += away;
        // (it reads on through the fade)
        let lo = near.max(0.0) + Past::EDGE + ((-away) as f32 / self.step).max(0.0);
        let hi = lo + range;
        if self.fade <= 0.0 && ((self.at as f32) < lo && away <= 0.0 || self.at as f32 > hi || (self.at as f32) < Past::EDGE + 1.0) {
            self.old = self.at;
            self.at = self.jump(past, lo, hi, sr);
            self.fade = 1.0;
        }
        let now = past.now() as f64;
        let mut y = past.read(now - self.at);
        if self.fade > 0.0 {
            self.old = (self.old + away).max(Past::EDGE as f64);
            let o = past.read(now - self.old);
            let g = 0.5 - 0.5 * (PI * self.fade).cos();
            y = [y[0] + (o[0] - y[0]) * g, y[1] + (o[1] - y[1]) * g];
            self.fade -= self.step;
        }
        y
    }
    /// The place most like the one the head is at, on the other side of its room.
    fn jump(&self, past: &Past, lo: f32, hi: f32, sr: f32) -> f64 {
        let now = past.now();
        let here = self.at.round() as i64;
        let frac = self.at - here as f64;
        let mono = |back: i64| {
            let [l, r] = past.sample(now - back);
            l + r
        };
        let mid = 0.5 * (lo + hi);
        let (a, b) = if self.at as f32 > mid { (lo, mid) } else { (mid, hi) };
        let (a, b) = (a.ceil() as i64, b.floor() as i64);
        let far = if self.at as f32 > mid { a } else { b };
        let long = (0.010 * sr) as i64;
        let like = |c: i64, every: i64| {
            let (mut xy, mut yy, mut k) = (0.0f32, 1e-9f32, 0);
            while k < long {
                let (x, y) = (mono(here + k), mono(c + k));
                xy += x * y;
                yy += y * y;
                k += every;
            }
            xy / yy.sqrt() * (1.0 - 0.1 * (c - far).abs() as f32 / (b - a).max(1) as f32)
        };
        let every = ((sr / 12_000.0) as i64).max(1);
        let best = |from: i64, to: i64, step: i64, every: i64| {
            let (mut top, mut at) = (f32::MIN, far);
            let mut c = from;
            while c <= to {
                let v = like(c, every);
                if v > top {
                    (top, at) = (v, c);
                }
                c += step;
            }
            at
        };
        let rough = best(a, b, (every / 2).max(1), every);
        best((rough - every).max(a), (rough + every).min(b), 1, 2) as f64 + frac
    }
}

#[cfg(test)]
mod tests {
    use super::super::track::{lowest, tests::voice, Track};
    use super::*;

    const SR: f32 = 48_000.0;

    fn pitch(x: &[f32]) -> f32 {
        let mut t = Track::default();
        t.resize(SR);
        t.set_lowest(lowest(2.0));
        x.iter().for_each(|x| t.push(*x));
        t.at(0.0)
    }
    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
    }
    fn grains(x: &[f32], hz: f32, ratio: f32, formant: f32) -> Vec<f32> {
        let (mut p, mut g) = (Past::default(), Grains::default());
        p.resize(16_384);
        g.resize(SR);
        let late = Grains::late(75.0, SR);
        x.iter().map(|v| {
            p.push([*v, *v]);
            g.next(&p, late, hz, SR, ratio, formant)[0]
        }).collect()
    }

    #[test]
    fn grains_shift_a_voice() {
        for hz in [110.0, 220.0, 440.0] {
            let x = voice(SR, 36_000, |_| hz);
            for st in [-12.0f32, -5.0, 0.0, 4.0, 12.0] {
                let r = 2f32.powf(st / 12.0);
                let y = grains(&x, hz, r, 1.0);
                let cents = 1200.0 * (pitch(&y) / (hz * r)).log2();
                let level = 20.0 * (rms(&y[12_000..]) / rms(&x[12_000..])).log10();
                assert!(cents.abs() < 6.0 && level.abs() < 4.0, "{hz} Hz {st:+}: {cents} cents, {level} dB");
            }
        }
    }

    #[test]
    fn unshifted_grains_are_the_sound() {
        let late = Grains::late(75.0, SR) as usize;
        let mut n = super::super::Noise(9);
        let x: Vec<f32> = (0..24_000).map(|_| n.next()).collect();
        // (no pitch: to the bit nearly; with one: the same but for where it begins)
        let y = grains(&x, 0.0, 1.5, 1.0);
        let off = (4000..20_000).map(|i| (y[i + late] - x[i]).abs()).fold(0.0, f32::max);
        assert!(off < 1e-5, "{off}");
        let x = voice(SR, 24_000, |_| 200.0);
        let y = grains(&x, 200.0, 1.0, 1.0);
        let off = (4000..20_000).map(|i| (y[i + late] - x[i]).abs()).fold(0.0, f32::max);
        assert!(off < 0.02, "{off}");
    }

    #[test]
    fn a_head_detunes_without_wobble() {
        let range = 0.03 * SR;
        for (hz, ratio) in [(220.0, 1.006f32), (220.0, 0.994), (150.0, 2.0), (330.0, 0.5), (110.0, 1.5)] {
            let x = voice(SR, 96_000, |_| hz);
            let (mut p, mut h) = (Past::default(), Splice::default());
            p.resize(Splice::room(range, SR));
            let y: Vec<f32> = x.iter().map(|v| {
                p.push([*v, *v]);
                h.next(&p, ratio, 0.0, range, SR)[0]
            }).collect();
            let cents = 1200.0 * (pitch(&y) / (hz * ratio)).log2();
            assert!(cents.abs() < 8.0, "{hz} x {ratio}: {cents} cents");
            // the loudness of each 50 ms stays put
            let e: Vec<f32> = y[24_000..].chunks_exact(2400).map(rms).collect();
            let (lo, hi) = e.iter().fold((f32::MAX, 0.0f32), |(a, b), v| (a.min(*v), b.max(*v)));
            assert!(20.0 * (hi / lo).log10() < 2.0, "{hz} x {ratio}: {lo} to {hi}");
        }
    }
}
