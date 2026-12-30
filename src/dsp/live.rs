//! Voice engines that pitch while they play. A sample is taken apart once (`Parts`: its pitch,
//! where each wave begins, and for the filter engine the throat and the buzz without it); then
//! any number of voices (`Live`) play it at any pitch, throat size and speed, each of them
//! free to change at every sample. Nothing here allocates while playing.

use super::fft::hann;
use super::memo::{Key, Memo};
use super::resample::{read, Interp};
use crate::audio::AudioBuf;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Engine {
    /// One grain per wave, laid closer or further apart.
    Grains,
    /// The buzz read faster or slower, spoken through the throat as it was.
    Filter,
}

const MAX_ORDER: usize = 52;
/// Samples between entries of the pitch table.
const TABLE: usize = 64;

/// What the engines know about a sample.
pub struct Parts {
    engine: Engine,
    sr: f64,
    /// Samples per wave at every `TABLE`th sample (0: no pitch there).
    period: Vec<f32>,
    /// Where waves begin, in the parts that have a pitch.
    marks: Vec<f64>,
    /// Mostly pitched: what has no pitch is consonants, which keep theirs.
    voice: bool,
    /// Samples per wave of the whole, for frequency modulation.
    usual: f64,
    /// Filter engine: the buzz (per channel), and the throat's reflection coefficients, `order`
    /// every `hop` samples.
    buzz: Vec<Vec<f32>>,
    throat: Vec<f32>,
    order: usize,
    hop: usize,
}

/// Take a sample apart (kept for the next time).
pub fn parts(buf: &AudioBuf, engine: Engine) -> Arc<Parts> {
    static KEPT: Memo<Parts> = Memo::new(96 << 20);
    let key = Key::new("live").num(engine as u64).buf(buf);
    let size = |p: &Parts| p.buzz.iter().map(|b| b.len() * 4).sum::<usize>() + p.throat.len() * 4 + p.marks.len() * 8 + p.period.len() * 4;
    KEPT.get(key, size, || Parts::new(buf, engine))
}

impl Parts {
    fn new(buf: &AudioBuf, engine: Engine) -> Self {
        let sr = buf.sample_rate.max(1);
        let x = buf.mono();
        let len = x.len();
        let st = super::pitch_detect::DetectSettings { min_hz: 50.0, max_hz: 1200.0, ..Default::default() };
        let track = super::pitch_detect::analyze_kept(&x, sr, &st);
        let raw: Vec<f32> = (0..len.div_ceil(TABLE)).map(|i| track.hz_at(i * TABLE).map_or(0.0, |h| sr as f32 / h.max(20.0))).collect();
        // single wrong frames (an octave off, a gap) follow their neighbours
        let period: Vec<f32> = (0..raw.len())
            .map(|i| {
                let mut w = [0.0f32; 9];
                for (k, w) in w.iter_mut().enumerate() {
                    *w = raw[(i + k).saturating_sub(4).min(raw.len() - 1)];
                }
                w.sort_by(f32::total_cmp);
                w[4]
            })
            .collect();
        let voiced: Vec<f32> = period.iter().copied().filter(|p| *p > 0.0).collect();
        let voice = voiced.len() * 4 >= period.len().max(1);
        let usual = if voiced.is_empty() {
            sr as f64 / 261.63
        } else {
            let mut v = voiced;
            v.sort_by(f32::total_cmp);
            v[v.len() / 2] as f64
        };
        let mut p = Self { engine, sr: sr as f64, period, marks: Vec::new(), voice, usual, buzz: Vec::new(), throat: Vec::new(), order: 0, hop: 1 };
        p.marks = p.find_marks(&x);
        if engine == Engine::Filter {
            p.open_throat(buf, &x);
        }
        p
    }

    /// Samples per wave at `at` (0: no pitch).
    #[inline]
    fn period_at(&self, at: f64) -> f64 {
        self.period.get((at.max(0.0) as usize) / TABLE).copied().unwrap_or(0.0) as f64
    }

    /// The first wave of each pitched part at its loudest point, every next one where it looks
    /// most like the one before (to parts of a sample, or the marks would wander off).
    fn find_marks(&self, x: &[f32]) -> Vec<f64> {
        let mut sums = Vec::with_capacity(x.len() + 1);
        let mut sum = 0.0f64;
        sums.push(0.0);
        for v in x {
            sum += (*v as f64).powi(2);
            sums.push(sum);
        }
        // the middle of the loudest quarter of a wave between two places
        let loudest = |from: usize, to: usize, p: usize| {
            let q = (p / 4).max(2);
            let e = |i: usize| sums[(i + q).min(x.len())] - sums[i.min(x.len())];
            (from..to).step_by((p / 64).max(1)).max_by(|a, b| e(*a).total_cmp(&e(*b))).unwrap_or(from) + q / 2
        };
        let mut marks: Vec<f64> = Vec::new();
        let mut at = 0usize;
        let mut last: Option<f64> = None;
        while at < x.len() {
            let p = self.period_at(at as f64) as usize;
            if p < 8 {
                last = None;
                at += TABLE;
                continue;
            }
            let Some(m) = last else {
                let top = loudest(at, (at + p).min(x.len()), p);
                marks.push(top as f64);
                last = Some(top as f64);
                at = top + p / 2;
                continue;
            };
            let (reach, half, whole) = ((p / 6).max(2), p / 2, m.round() as usize);
            let win = |c: usize| (c >= half && c + half < x.len()).then(|| &x[c - half..c + half]);
            let next = win(whole)
                .and_then(|a| {
                    let ea: f32 = a.iter().map(|v| v * v).sum();
                    let like = |c: usize| -> Option<f32> {
                        let b = win(c)?;
                        let (mut ab, mut bb) = (0.0f32, 1e-9f32);
                        for (x, y) in a.iter().zip(b) {
                            ab += x * y;
                            bb += y * y;
                        }
                        Some(ab / (ea * bb).sqrt().max(1e-9))
                    };
                    let best = |r: &mut dyn Iterator<Item = usize>| r.filter_map(|c| Some((like(c)?, c))).max_by(|a, b| a.0.total_cmp(&b.0));
                    let step = (reach / 8).max(1);
                    let rough = best(&mut (whole + p - reach..=whole + p + reach).step_by(step))?.1;
                    let (y, c) = best(&mut (rough.saturating_sub(step)..=rough + step))?;
                    let between = match (like(c.saturating_sub(1)), like(c + 1)) {
                        (Some(l), Some(r)) if l + r < 2.0 * y => (0.5 * (l - r) / (l - 2.0 * y + r)).clamp(-0.5, 0.5) as f64,
                        _ => 0.0,
                    };
                    let next = m + (c as f64 + between - whole as f64);
                    // held gently at the loudest part of the wave
                    let from = (next as usize).saturating_sub(half + p / 8);
                    let off = loudest(from, from + p, p) as f64 - next;
                    Some(next + if off.abs() < 0.3 * p as f64 { 0.05 * off } else { 0.0 })
                })
                .unwrap_or(m + p as f64);
            if next >= x.len() as f64 {
                break;
            }
            marks.push(next);
            last = Some(next);
            at = next as usize + p / 2;
        }
        marks
    }

    /// The wave nearest to `at`, when it is no further than one wave, and how long it is.
    #[inline]
    fn wave_near(&self, at: f64, period: f64) -> (f64, f64) {
        let i = self.marks.partition_point(|m| *m < at);
        let mark = |i: usize| self.marks.get(i).copied();
        let before = i.checked_sub(1).and_then(mark);
        let (best, k) = match (before, mark(i)) {
            (Some(a), Some(b)) => if at - a <= b - at { (a, i - 1) } else { (b, i) },
            (Some(a), None) => (a, i - 1),
            (None, Some(b)) => (b, i),
            (None, None) => return (at, period),
        };
        if (best - at).abs() > period {
            return (at, period);
        }
        let long = mark(k + 1).map_or(period, |n| n - best);
        (best, if (0.7 * period..1.4 * period).contains(&long) { long } else { period })
    }

    /// Linear prediction: the throat as a filter every few milliseconds, and what is left of
    /// the sound without it.
    fn open_throat(&mut self, buf: &AudioBuf, x: &[f32]) {
        let sr = self.sr as usize;
        self.order = (sr / 1000 + 4).clamp(12, MAX_ORDER);
        self.hop = (sr / 120).max(32);
        let (order, hop, n) = (self.order, self.hop, 3 * self.hop);
        let win = hann(n);
        let mut fr = vec![0.0f64; n];
        for f in 0..=x.len().div_ceil(hop) {
            let from = (f * hop) as isize - (n / 2) as isize;
            for (i, v) in fr.iter_mut().enumerate() {
                let t = from + i as isize;
                *v = if t >= 0 && (t as usize) < x.len() { x[t as usize] as f64 * win[i] as f64 } else { 0.0 };
            }
            // (a little width on every resonance: harmonics that move through them stay even)
            let r: Vec<f64> = (0..=order)
                .map(|l| {
                    let w = (-0.5 * (std::f64::consts::TAU * 45.0 * l as f64 / sr as f64).powi(2)).exp();
                    fr[l..].iter().zip(&fr).map(|(a, b)| a * b).sum::<f64>() * w
                })
                .collect();
            self.throat.extend(reflections(r[0] * 1.0005 + 1e-9, &r[1..]));
        }
        self.buzz = buf
            .channels
            .iter()
            .take(2)
            .map(|c| {
                let mut back = [0.0f32; MAX_ORDER + 1];
                let mut k = [0.0f32; MAX_ORDER];
                c.iter()
                    .enumerate()
                    .map(|(i, v)| {
                        if i % RETUNE == 0 {
                            self.throat_at(i as f64, &mut k);
                        }
                        let (mut f, mut b) = (*v, *v);
                        for j in 0..order {
                            let old = back[j];
                            back[j] = b;
                            b = old + k[j] * f;
                            f += k[j] * old;
                        }
                        f
                    })
                    .collect()
            })
            .collect();
    }

    /// The throat between two moments.
    #[inline]
    fn throat_at(&self, at: f64, k: &mut [f32; MAX_ORDER]) {
        let n = self.throat.len() / self.order;
        let p = (at / self.hop as f64).clamp(0.0, (n - 1) as f64);
        let i = (p as usize).min(n.saturating_sub(2));
        let w = (p - i as f64) as f32;
        let a = &self.throat[i * self.order..(i + 1) * self.order];
        let b = &self.throat[((i + 1) * self.order).min((n - 1) * self.order)..][..self.order];
        for j in 0..self.order {
            k[j] = a[j] + (b[j] - a[j]) * w;
        }
    }
}

/// Samples between looks at the throat.
const RETUNE: usize = 16;

/// Reflection coefficients (all under 1, so filters made of them are always stable).
fn reflections(r0: f64, r: &[f64]) -> Vec<f32> {
    let p = r.len();
    let mut a = [0.0f64; MAX_ORDER + 1];
    a[0] = 1.0;
    let mut out = vec![0.0f32; p];
    let mut e = r0;
    for i in 1..=p {
        if e <= 1e-12 {
            break;
        }
        let acc: f64 = (0..i).map(|j| a[j] * r[i - j - 1]).sum();
        let k = (-acc / e).clamp(-0.9995, 0.9995);
        let old = a;
        for j in 1..=i {
            a[j] = old[j] + k * old[i - j];
        }
        out[i - 1] = k as f32;
        e *= 1.0 - k * k;
    }
    out
}

/// What a voice does during one output sample.
#[derive(Clone, Copy)]
pub struct Move {
    /// Where in the sample it is, in samples.
    pub at: f64,
    /// How far that moves per output sample (negative: backwards).
    pub speed: f64,
    /// Times the sample's own pitch.
    pub ratio: f64,
    /// Times the size-1 throat's resonances (above 1: a smaller throat).
    pub formant: f64,
    /// Phase modulation, in waves.
    pub bend: f64,
    /// Where each wave is read (sync and the like).
    pub taps: crate::daw::voicing::Taps,
    /// The sample's rate over the output's.
    pub step: f64,
}

#[derive(Clone, Copy, Default)]
struct Grain {
    pos: f64,
    rate: f64,
    age: f64,
    len: f64,
    gain: f32,
}

const GRAINS: usize = 16;

/// One playing voice.
#[derive(Clone)]
pub struct Live {
    started: bool,
    // grains
    grains: [Grain; GRAINS],
    /// Output samples until the next grain.
    wait: f64,
    /// The last grain was a wave of the voice.
    voiced: bool,
    seed: u32,
    // filter
    head: f64,
    /// The place the head is leaving, and how much of it is left (1..0, by `fade_by`).
    leaving: f64,
    fade: f64,
    fade_by: f64,
    ticks: u32,
    /// The last pitch ratio, and how loud the buzz is at it.
    loud: (f64, f32),
    /// Part of a tick done.
    part: f64,
    k: [f32; MAX_ORDER],
    back: [[f32; MAX_ORDER + 1]; 2],
    /// The last four samples made, for reading between them.
    made: [[f32; 4]; 2],
}

impl Live {
    pub fn new(seed: u32) -> Self {
        Self {
            started: false,
            grains: [Grain::default(); GRAINS],
            wait: 0.0,
            voiced: false,
            seed: seed.wrapping_mul(0x9E37_79B9) | 1,
            head: 0.0,
            leaving: 0.0,
            fade: 0.0,
            fade_by: 0.0,
            ticks: 0,
            loud: (1.0, 1.0),
            part: 0.0,
            k: [0.0; MAX_ORDER],
            back: [[0.0; MAX_ORDER + 1]; 2],
            made: [[0.0; 4]; 2],
        }
    }

    /// The next output sample, left and right.
    #[inline]
    pub fn next(&mut self, p: &Parts, buf: &AudioBuf, m: Move) -> [f32; 2] {
        let m = Move { ratio: m.ratio.clamp(0.05, 16.0), formant: m.formant.clamp(0.1, 8.0), ..m };
        match p.engine {
            Engine::Grains => self.grains(p, buf, m),
            Engine::Filter => self.filter(p, m),
        }
    }

    fn random(&mut self) -> f64 {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 17;
        self.seed ^= self.seed << 5;
        self.seed as f64 / u32::MAX as f64 * 2.0 - 1.0
    }

    fn grains(&mut self, p: &Parts, buf: &AudioBuf, m: Move) -> [f32; 2] {
        // (what one grain covers either side of its middle, and the space to the next)
        let plan = |at: f64| -> (f64, f64, f64, f64, bool) {
            let w = p.period_at(at);
            if w > 0.0 {
                let gap = w / m.ratio / m.step;
                (w, (w / m.formant / m.step).min(6.5 * gap), gap, m.formant, true)
            } else if p.voice {
                // breath and consonants: left at their pitch
                let w = 0.008 * p.sr;
                (w, w / m.step, w / m.step, 1.0, false)
            } else {
                // no pitch to follow (chords, drums): plain grains, read faster or slower
                let w = 0.03 * p.sr;
                (w, w / m.step, w / m.step, m.ratio, false)
            }
        };
        if !self.started {
            self.started = true;
            // the first grain starts at its middle, so the attack is all there
            self.wait = -plan(m.at).1;
        }
        self.wait -= 1.0;
        let mut guard = 0;
        while self.wait <= 0.0 && guard < GRAINS {
            guard += 1;
            let late = -self.wait;
            let half = plan(m.at).1;
            // where the voice will be when this grain is at its loudest
            // (the grain there may be longer or shorter than one here)
            let half = plan(m.at + m.speed * (half - late)).1;
            let at = m.at + m.speed * (half - late);
            let (w, _, mut gap, rate, pitched) = plan(at);
            let slow = 1.0 - (m.speed.abs() / m.step).min(1.0);
            let mid = if pitched {
                let (mark, long) = p.wave_near(at, w);
                gap *= long / w;
                // the first wave of a voiced part comes when it does in the sample
                if !std::mem::replace(&mut self.voiced, true) && m.speed > 0.2 * m.step {
                    let wait = (mark - at).rem_euclid(w) / m.speed;
                    if wait >= 1.0 {
                        self.wait += wait;
                        continue;
                    }
                }
                mark
            } else if slow > 0.01 {
                // held noise mustn't repeat itself
                at + self.random() * w * slow
            } else {
                at
            };
            self.voiced = pitched;
            let rate = rate * m.step * if m.speed < 0.0 { -1.0 } else { 1.0 };
            let gain = if pitched { (1.0 / m.ratio.sqrt()) as f32 } else { 1.0 };
            let g = Grain { pos: mid - rate * (half - late), rate, age: late, len: 2.0 * half, gain };
            if late < g.len {
                if let Some(free) = self.grains.iter_mut().find(|g| g.age >= g.len) {
                    *free = g;
                }
            }
            self.wait += gap.max(1.0);
        }
        let wave = p.usual / m.ratio;
        let off = if m.bend != 0.0 { m.bend * wave } else { 0.0 };
        let mut out = [0.0f32; 2];
        let two = buf.num_channels() > 1;
        for g in self.grains.iter_mut().filter(|g| g.age < g.len) {
            let w = (0.5 - 0.5 * (std::f64::consts::TAU * g.age / g.len).cos()) as f32 * g.gain;
            let at = g.pos + off;
            let [a, b] = m.taps.sum(|t| {
                let at = at + t * wave;
                let a = read(&buf.channels[0], at, Interp::Cubic, 1.0);
                [a, if two { read(&buf.channels[1], at, Interp::Cubic, 1.0) } else { a }]
            });
            out[0] += a * w;
            out[1] += b * w;
            g.pos += g.rate;
            g.age += 1.0;
        }
        out
    }

    fn filter(&mut self, p: &Parts, m: Move) -> [f32; 2] {
        if p.buzz.is_empty() {
            return [0.0; 2];
        }
        // The throat runs at the sample's rate times its size, and is read at the output's.
        let run = (m.formant * m.step).min(12.0);
        if !self.started {
            self.started = true;
            self.head = m.at;
            // (three samples ahead for reading between them, so the attack isn't late)
            self.part = 3.0;
        }
        self.part += run;
        while self.part >= 1.0 {
            self.part -= 1.0;
            let y = self.tick(p, m, run);
            for (made, y) in self.made.iter_mut().zip(y) {
                made.rotate_left(1);
                made[3] = y;
            }
        }
        let t = self.part as f32;
        self.made.map(|[a, b, c, d]| {
            let c1 = 0.5 * (c - a);
            let c2 = a - 2.5 * b + 2.0 * c - 0.5 * d;
            let c3 = 0.5 * (d - a) + 1.5 * (b - c);
            ((c3 * t + c2) * t + c1) * t + b
        })
    }

    /// One sample of the buzz through the throat.
    fn tick(&mut self, p: &Parts, m: Move, run: f64) -> [f32; 2] {
        let w = p.period_at(self.head);
        let dir = if m.speed < 0.0 { -1.0 } else { 1.0 };
        // samples of the buzz per tick
        let rate = if w > 0.0 || !p.voice { m.ratio * m.step / run } else { m.step / run };
        // the head runs at the pitch's speed: when it is a wave or more away from where the
        // voice is, it steps whole waves back or forth, fading over
        let off = m.at - self.head;
        let reach = if w > 0.0 { 0.75 * w } else if p.voice { 0.008 * p.sr } else { 0.03 * p.sr };
        if self.fade <= 0.0 && off.abs() > reach {
            let to = if w > 0.0 {
                let there = p.period_at(m.at);
                if there > 0.0 {
                    let phase = self.head - p.wave_near(self.head, w).0;
                    let steps = p.wave_near(m.at - phase, there).0 + phase;
                    if (steps - self.head).abs() < 0.4 * w { m.at } else { steps }
                } else {
                    m.at
                }
            } else {
                m.at + self.random() * reach * 0.3
            };
            self.leaving = self.head;
            self.head = to;
            self.fade = 1.0;
            // done before the next step is due
            let next = reach / (rate - m.speed.abs() / run).abs().max(0.05);
            self.fade_by = 1.0 / (0.6 * next).min(0.5 * reach / rate.max(0.25)).max(12.0);
        }
        if self.ticks % RETUNE as u32 == 0 {
            p.throat_at(m.at, &mut self.k);
        }
        self.ticks = self.ticks.wrapping_add(1);
        let bend = m.bend * p.usual;
        // fewer harmonics share the same buzz when it is high
        if self.loud.0 != m.ratio {
            self.loud = (m.ratio, m.ratio.powf(0.35).clamp(0.6, 1.8) as f32);
        }
        let gain = if w > 0.0 { self.loud.1 } else { 1.0 };
        let fade = if self.fade > 0.0 { (0.5 - 0.5 * (std::f64::consts::PI * self.fade).cos()) as f32 } else { 0.0 };
        let mut out = [0.0f32; 2];
        for c in 0..p.buzz.len() {
            let x = &p.buzz[c];
            let from = |at: f64| m.taps.sum(|t| [read(x, at + bend + t * p.usual, Interp::Cubic, 1.0), 0.0])[0];
            let mut e = from(self.head);
            if fade > 0.0 {
                e += (from(self.leaving) - e) * fade;
            }
            let mut f = e * gain;
            let b = &mut self.back[c];
            for j in (0..p.order).rev() {
                f -= self.k[j] * b[j];
                b[j + 1] = b[j] + self.k[j] * f;
            }
            if !(f.abs() < 8.0) {
                // (never expected: start the throat afresh rather than howl)
                *b = [0.0; MAX_ORDER + 1];
                f = 0.0;
            }
            b[0] = f;
            out[c] = f;
        }
        if p.buzz.len() < 2 {
            out[1] = out[0];
        }
        self.head += rate * dir;
        self.leaving += rate * dir;
        self.fade -= self.fade_by;
        out
    }
}

/// The same engines on a whole sound, for the sample editor.
pub fn shift(buf: &AudioBuf, engine: Engine, ratio_at: &dyn Fn(usize) -> f64, formant_semis: f32) -> AudioBuf {
    let p = parts(buf, engine);
    let mut v = Live::new(1);
    let formant = 2f64.powf(formant_semis.clamp(-24.0, 24.0) as f64 / 12.0);
    let mut out = AudioBuf::new(buf.num_channels(), buf.len(), buf.sample_rate);
    for i in 0..buf.len() {
        let y = v.next(&p, buf, Move { at: i as f64, speed: 1.0, ratio: ratio_at(i), formant, bend: 0.0, taps: Default::default(), step: 1.0 });
        for (c, y) in out.channels.iter_mut().zip(y) {
            c[i] = y;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::pitch_detect::{detect_hz, DetectSettings, Summary};

    /// "ssaaaa": noise, then a buzz through a resonance at 900 Hz.
    fn voice(sr: u32, hz: f32) -> AudioBuf {
        let mut rng = crate::dsp::stretch::Rng(5);
        let mut y = [0.0f32; 2];
        let mut ph = 0.0f32;
        let x = (0..sr as usize)
            .map(|i| {
                if i < sr as usize / 8 {
                    return rng.bi() * 0.1;
                }
                ph += hz / sr as f32;
                let e = if ph >= 1.0 { ph -= 1.0; 1.0 } else { 0.0 };
                let (r, w) = (0.985f32, std::f32::consts::TAU * 900.0 / sr as f32);
                let v = e + 2.0 * r * w.cos() * y[0] - r * r * y[1];
                y = [v, y[0]];
                v * 0.15
            })
            .collect();
        AudioBuf::from_channels(vec![x], sr)
    }
    fn hz(x: &[f32], sr: u32) -> f32 {
        detect_hz(x, sr, &DetectSettings::default(), Summary::Median).unwrap_or(0.0)
    }
    fn rms(x: &[f32]) -> f32 {
        (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
    }
    /// Where the most sound is, as a frequency.
    fn centre(x: &[f32], sr: u32) -> f32 {
        let n = 8192;
        let mut f = super::super::fft::Fft::new(n);
        let w = hann(n);
        let fr: Vec<f32> = x[x.len() / 2..][..n].iter().zip(&w).map(|(a, b)| a * b).collect();
        let mut s = vec![super::super::fft::C32::new(0.0, 0.0); f.bins()];
        f.forward(&fr, &mut s);
        let (a, b) = s.iter().enumerate().fold((0.0, 0.0), |(a, b), (i, c)| (a + i as f32 * c.norm_sqr(), b + c.norm_sqr()));
        a / b * sr as f32 / n as f32
    }

    #[test]
    fn pitch_moves_and_the_throat_stays() {
        let sr = 44100;
        let x = voice(sr, 150.0);
        for e in [Engine::Grains, Engine::Filter] {
            // at its own pitch it is the same sound
            let same = shift(&x, e, &|_| 1.0, 0.0);
            let diff: Vec<f32> = same.channels[0].iter().zip(&x.channels[0]).map(|(a, b)| a - b).collect();
            let (d, r) = (rms(&diff[8000..40000]), rms(&x.channels[0][8000..40000]));
            assert!(d < 0.2 * r, "{e:?}: differs by {d} of {r}");
            for semis in [-12.0f64, -5.0, 4.0, 7.0, 12.0, 19.0] {
                let ratio = 2f64.powf(semis / 12.0);
                let y = shift(&x, e, &|_| ratio, 0.0);
                let y = &y.channels[0];
                let cents = 1200.0 * (hz(&y[8000..], sr) as f64 / 150.0 / ratio).log2();
                assert!(cents.abs() < 6.0, "{e:?} {semis}: {cents} cents off");
                let c = centre(y, sr);
                assert!((750.0..1150.0).contains(&c), "{e:?} {semis}: the resonance is at {c}");
                let g = rms(&y[10000..40000]) / r;
                assert!((0.6..1.6).contains(&g), "{e:?} {semis}: level {g}");
            }
            // the throat alone
            let c = centre(&shift(&x, e, &|_| 1.0, 7.0).channels[0], sr);
            assert!((1150.0..1600.0).contains(&c), "{e:?}: a smaller throat, resonance at {c}");
        }
    }

    /// Any speed, still, backwards; the pitch stays, nothing blows up.
    #[test]
    fn speed_and_pitch_are_apart() {
        let sr = 44100;
        let x = voice(sr, 200.0);
        for e in [Engine::Grains, Engine::Filter] {
            let p = parts(&x, e);
            for speed in [0.0, 0.3, 0.5, 2.0, -1.0] {
                let mut v = Live::new(3);
                let mut at = if speed < 0.0 { 40000.0 } else { 9000.0 };
                let n = if speed == 2.0 { 15000 } else { 30000 };
                let y: Vec<f32> = (0..n)
                    .map(|_| {
                        let y = v.next(&p, &x, Move { at, speed, ratio: 1.5, formant: 1.0, bend: 0.0, taps: Default::default(), step: 1.0 });
                        at += speed;
                        y[0]
                    })
                    .collect();
                assert!(y.iter().all(|v| v.abs() < 2.0));
                let cents = 1200.0 * (hz(&y, sr) / 300.0).log2();
                assert!(cents.abs() < 10.0, "{e:?} at speed {speed}: {cents} cents off");
            }
            // noise, silence and a wild ride
            let mut v = Live::new(3);
            for i in 0..40000 {
                let f = i as f64;
                let y = v.next(&p, &x, Move { at: (f * 7.3) % 50000.0 - 2000.0, speed: (f * 0.01).sin() * 9.0, ratio: 2f64.powf((f * 0.003).sin() * 6.0), formant: 2f64.powf((f * 0.002).cos() * 4.0), bend: (f * 0.02).sin() * 2.0, taps: Default::default(), step: 0.9 });
                assert!(y.iter().all(|v| v.is_finite() && v.abs() < 20.0));
            }
        }
        for len in [0, 1, 50, 900] {
            for e in [Engine::Grains, Engine::Filter] {
                shift(&AudioBuf::from_channels(vec![vec![0.1; len]], sr), e, &|_| 1.3, 0.0);
            }
        }
    }
}
