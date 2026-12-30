//! The waveform that every partial is played on: band-limited tables, or a pitched sample.

use super::analyze::{detect_pitch, loudest_rms, Found, Yin};
use super::fft::{forward, inverse, to_signal, Res, C64};
use super::settings::{CycleFrom, FrameSize, Mode, Setup, Window};
use super::Ctl;
use std::f64::consts::{FRAC_1_SQRT_2, FRAC_PI_2, TAU};

/// Length of one cycle.
pub const TABLE: usize = 2048;
/// The highest harmonic a cycle can hold.
const MAX_H: usize = TABLE / 2;
/// Every oscillator is as loud as a sine of 1.
const TARGET_RMS: f64 = FRAC_1_SQRT_2;

pub struct Mip {
    /// Harmonics it keeps.
    pub lim: usize,
    pub table: Vec<f32>,
}

pub struct Frame {
    pub mips: Vec<Mip>,
    harmonics: usize,
    /// The phase its fundamental starts at.
    delta: f64,
    /// Harmonic levels; their squares add up to 1.
    c: Vec<f64>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OscKind {
    Table,
    Loop,
    Oneshot,
}

/// Where in its sound a waveform was taken: the position setting, and the place and length as
/// parts of the whole.
#[derive(Clone, Copy, Debug, Default)]
pub struct Taken {
    pub pos: f64,
    pub at: f64,
    pub span: f64,
}

pub struct Osc {
    pub kind: OscKind,
    /// Tables only.
    pub frames: Vec<Frame>,
    pub psi: f64,
    /// Levels of the harmonics it brings along (index 1: the fundamental).
    pub tmpl: Vec<f64>,
    pub sine_index: usize,
    pub from: Option<Taken>,
    /// Samplers: the start and length of the sound without the silence around it.
    pub trim: (usize, usize),
    /// Samplers only.
    pub data: Vec<f32>,
    pub root: f64,
    pub sr: f64,
    pub start: usize,
    pub loop_start: usize,
    pub loop_end: usize,
    /// What it is, for people.
    pub note: String,
}

/// Levels of the cosine and sine part of each harmonic of a cycle.
fn harmonics_of(cycle: &[f32]) -> (Vec<f64>, Vec<f64>) {
    let n = cycle.len();
    let h = (n / 2).min(MAX_H);
    let mut x: Vec<f64> = cycle.iter().map(|v| *v as f64).collect();
    let plan = forward(n);
    let mut out = plan.make_output_vec();
    let _ = plan.process(&mut x, &mut out);
    let k = 2.0 / n as f64;
    let part = |f: fn(&C64) -> f64| (0..=h).map(|i| if i == 0 { 0.0 } else { f(&out[i]) * k }).collect();
    (part(|c| c.re), part(|c| -c.im))
}

/// One cycle of any length as tables for every pitch. `align`: turned so that the fundamental
/// starts at 0. None: silent.
fn wavetable(cycle: &[f32], align: bool) -> Option<Frame> {
    let (mut a, mut b) = harmonics_of(cycle);
    let h = a.len() - 1;
    let power: f64 = a.iter().zip(&b).map(|(a, b)| (a * a + b * b) / 2.0).sum();
    if h == 0 || power.is_nan() || power < 1e-12 {
        return None;
    }
    let gain = TARGET_RMS / power.sqrt();
    if align {
        let d1 = b[1].atan2(a[1]);
        for i in 1..=h {
            let (r, d) = (a[i].hypot(b[i]), b[i].atan2(a[i]) - i as f64 * d1);
            (a[i], b[i]) = (r * d.cos(), r * d.sin());
        }
    }
    let plan = inverse(TABLE);
    let (mut x, mut scratch) = (vec![0.0; TABLE], vec![]);
    let mips = (0..)
        .map(|l| MAX_H >> l)
        .take_while(|l| *l >= 1)
        .map(|lim| {
            let mut s = vec![C64::default(); MAX_H + 1];
            for i in 1..=h.min(lim) {
                s[i] = C64::new(a[i], -b[i]) * (TABLE as f64 / 2.0);
            }
            to_signal(&*plan, &mut s, &mut x, &mut scratch);
            Mip { lim, table: x.iter().map(|v| (v * gain) as f32).collect() }
        })
        .collect();
    Some(Frame { mips, harmonics: h, delta: b[1].atan2(a[1]), c: a.iter().zip(&b).map(|(a, b)| a.hypot(*b) * gain).collect() })
}

/// The harmonics that hold 99.9 % of the energy, at most 64: enough for the fit.
fn trim_template(c: &[f64]) -> Vec<f64> {
    let tot: f64 = c.iter().skip(1).map(|v| v * v).sum();
    if tot.is_nan() || tot <= 0.0 {
        return vec![0.0, 1.0];
    }
    let mut out = vec![0.0];
    let mut acc = 0.0;
    for v in c.iter().skip(1).take(64) {
        out.push(v / tot.sqrt());
        acc += v * v;
        if acc >= 0.999 * tot {
            break;
        }
    }
    out
}

fn energy(x: &[f32]) -> f64 {
    x.iter().map(|v| *v as f64 * *v as f64).sum()
}

fn loudest_start(x: &[f32], w: usize) -> usize {
    let mut best = (0, -1.0);
    let mut s = 0;
    while s + w <= x.len() {
        let e = energy(&x[s..s + w]);
        if e > best.1 {
            best = (s, e);
        }
        s += w / 2;
    }
    best.0
}

fn sample_at(x: &[f32], p: f64) -> f64 {
    let i = p.floor();
    if i < 0.0 || i as usize + 1 >= x.len() {
        return 0.0;
    }
    let (k, f) = (i as usize, p - i);
    x[k] as f64 + (x[k + 1] as f64 - x[k] as f64) * f
}

/// Without the silence (50 dB under the peak) around it.
fn trim_bounds(x: &[f32]) -> (usize, usize) {
    let thr = x.iter().fold(0f32, |m, v| m.max(v.abs())) * 0.003;
    let s = x.iter().position(|v| v.abs() >= thr).unwrap_or(x.len());
    let e = x.iter().rposition(|v| v.abs() >= thr).map_or(s, |i| i + 1);
    (s, e)
}

/// One cycle of `p` samples from `s` on, averaged over `reps` of them, 1024 points long.
fn grab_cycle(x: &[f32], s: usize, p: f64, reps: usize) -> Vec<f32> {
    let m = 1024;
    let fit = (x.len().saturating_sub(1 + s) as f64 / p).floor() as usize;
    let reps = reps.min(fit).max(1);
    (0..m).map(|j| ((0..reps).map(|r| sample_at(x, s as f64 + (r as f64 + j as f64 / m as f64) * p)).sum::<f64>() / reps as f64) as f32).collect()
}

pub struct SineLike {
    pub start: usize,
    pub pitch: Found,
    /// Share of the energy in the fundamental.
    pub sineness: f64,
}

/// The part of a sound whose cycle is closest to a sine, among clearly pitched parts no more
/// than 30 dB under the loudest.
pub fn find_sine_like(x: &[f32], sr: f64) -> Option<SineLike> {
    const W: usize = 1024;
    let room = x.len().checked_sub(W + (sr / 50.0).floor() as usize + 2).filter(|r| *r > 0)?;
    let step = (room / 400).max(256);
    let e: Vec<f64> = (0..=room).step_by(step).map(|s| energy(&x[s..s + W])).collect();
    let max = e.iter().copied().fold(0.0, f64::max);
    let mut best: Option<(f64, SineLike)> = None;
    for (e, start) in e.iter().zip((0..).step_by(step)) {
        if *e < max * 1e-3 || max <= 0.0 {
            continue;
        }
        let Some(p) = detect_pitch(x, sr, start, 50.0, 2000.0, W).filter(|p| p.clarity >= 0.7) else { continue };
        let (a, b) = harmonics_of(&grab_cycle(x, start, p.period, 2));
        let tot: f64 = a.iter().zip(&b).map(|(a, b)| a * a + b * b).sum();
        if tot <= 0.0 {
            continue;
        }
        let sineness = (a[1] * a[1] + b[1] * b[1]) / tot;
        let score = sineness * (0.85 + 0.15 * p.clarity) * (0.9 + 0.1 * (e / max).sqrt());
        if best.as_ref().is_none_or(|b| score > b.0) {
            best = Some((score, SineLike { start, pitch: p, sineness }));
        }
    }
    let mut b = best?.1;
    if let Some(p) = detect_pitch(x, sr, b.start, 40.0, 2000.0, 2048) {
        b.pitch = p;
    }
    Some(b)
}

/// How far into a sound a cycle can start, in samples.
pub fn cycle_room(len: usize, sr: f64) -> usize {
    len.saturating_sub(2048 + (sr / 40.0).floor() as usize + 2)
}

/// The oscillator that takes the sine's place.
pub fn build(x: &[f32], sr: f64, s: &Setup) -> Result<Osc, String> {
    if x.is_empty() {
        return Err("The waveform is empty.".into());
    }
    if s.mode.sampler() { sampler(x, sr, s) } else { table(x, sr, s) }
}

/// Files of single cycles are this small.
const SHORT: usize = 4096;

fn table(x: &[f32], sr: f64, s: &Setup) -> Result<Osc, String> {
    let short = x.len() <= SHORT;
    let pitch = |x: &[f32], at: usize| detect_pitch(x, sr, at, 40.0, 2000.0, 2048);
    // what a cycle needs after its start
    let need = 2048 + (sr / 40.0).floor() as usize + 2;
    enum Cut {
        Whole,
        One,
        Pitch,
        Blocks(usize),
    }
    let cut = match (s.mode, s.knobs.frame_size) {
        (Mode::Cycle, _) => if short { Cut::Whole } else { Cut::One },
        (_, FrameSize::Auto) if x.len().is_multiple_of(2048) && (2..=256).contains(&(x.len() / 2048)) => Cut::Blocks(2048),
        (_, FrameSize::Auto) if short => Cut::Whole,
        (_, FrameSize::Auto | FrameSize::Pitch) => Cut::Pitch,
        (_, FrameSize::Size(n)) => Cut::Blocks(n as usize),
    };
    let (mut align, mut from) = (false, None);
    let (cycles, note): (Vec<Vec<f32>>, String) = match cut {
        Cut::Whole => (vec![x.to_vec()], format!("Whole sound used as one cycle ({} samples){}.", x.len(), if s.mode == Mode::Scan { ", too short to scan through" } else { "" })),
        Cut::One => {
            let room = x.len().saturating_sub(need);
            let (start, p, place) = match s.cycle_from {
                CycleFrom::Sine => {
                    let b = find_sine_like(x, sr).ok_or("No pitched part found to search. Try a sampler mode instead.")?;
                    (b.start, b.pitch, format!("the most sine-like part ({:.0}% of its energy in the fundamental)", b.sineness * 100.0))
                }
                CycleFrom::Manual => {
                    let at = (s.pos * room as f64).round() as usize;
                    let p = pitch(x, at).ok_or_else(|| format!("No clear pitch at {:.2} s. Move the position a little.", at as f64 / sr))?;
                    (at, p, "the chosen position".into())
                }
                CycleFrom::Loudest => {
                    let at = loudest_start(x, 4096);
                    (at, pitch(x, at).ok_or("No repeating cycle found in that sound. Try a sampler mode instead.")?, "the loudest part".into())
                }
            };
            let end = (start + p.period.ceil() as usize).min(x.len() - 1);
            let at = (start..end).find(|&i| x[i] <= 0.0 && x[i + 1] > 0.0).unwrap_or(start);
            from = Some(Taken { pos: if room > 0 { (start as f64 / room as f64).min(1.0) } else { 0.0 }, at: at as f64 / x.len() as f64, span: p.period * 2.0 / x.len() as f64 });
            let reps = if s.cycle_from == CycleFrom::Loudest { 4 } else { 2 };
            (vec![grab_cycle(x, at, p.period, reps)], format!("Cycle pulled from {place} at {:.2} s: {:.1} Hz.", at as f64 / sr, p.freq))
        }
        Cut::Pitch => {
            let (a, b) = trim_bounds(x);
            let d = &x[a..b];
            let mut last = pitch(d, loudest_start(d, 4096));
            let n = s.knobs.frames.max(2) as usize;
            let span = d.len().saturating_sub(need);
            let (mut cycles, mut found) = (Vec::new(), 0);
            for i in 0..n {
                let at = (span as f64 * i as f64 / (n - 1) as f64).round() as usize;
                if let Some(p) = pitch(d, at) {
                    last = Some(p);
                    found += 1;
                }
                if let Some(p) = last {
                    cycles.push(grab_cycle(d, at, p.period, 2));
                }
            }
            if cycles.is_empty() {
                return Err("No repeating cycles found in that sound. Try a sampler mode, or a fixed frame size.".into());
            }
            align = true;
            let note = format!("{} frames pitch-tracked across {:.2} s ({found} with a clear pitch).", cycles.len(), d.len() as f64 / sr);
            (cycles, note)
        }
        Cut::Blocks(size) => {
            let total = x.len() / size;
            if total < 1 {
                return Err(format!("The sound is shorter than one {size}-sample frame."));
            }
            let n = total.min(256);
            let cycles = (0..n).map(|i| i * total / n).map(|k| x[k * size..(k + 1) * size].to_vec()).collect();
            (cycles, format!("{n} frames of {size} samples{}.", if total > n { format!(" (picked from {total})") } else { String::new() }))
        }
    };
    // a silent frame in the middle is left out
    let frames: Vec<Frame> = cycles.iter().filter_map(|c| wavetable(c, align)).collect();
    let Some(first) = frames.first() else { return Err("That waveform is silent (or pure DC).".into()) };
    let most = frames.iter().map(|f| f.c.len()).max().unwrap_or(2);
    let avg: Vec<f64> = (0..most).map(|h| (frames.iter().filter_map(|f| f.c.get(h)).map(|c| c * c).sum::<f64>() / frames.len() as f64).sqrt()).collect();
    let mut sine_index = 0;
    for (i, f) in frames.iter().enumerate() {
        if f.c[1] > frames[sine_index].c[1] {
            sine_index = i;
        }
    }
    let how = if frames.len() > 1 { format!("most sine-like frame: {}", sine_index + 1) } else { format!("{:.0}% sine", first.c[1].powi(2) * 100.0) };
    let note = format!("{note} {} harmonics, {how}.", first.harmonics);
    Ok(Osc { kind: OscKind::Table, psi: first.delta, tmpl: trim_template(&avg), sine_index, from, trim: (0, x.len()), data: vec![], root: 0.0, sr, start: 0, loop_start: 0, loop_end: 0, note, frames })
}

fn sampler(x: &[f32], sr: f64, s: &Setup) -> Result<Osc, String> {
    let short = x.len() <= SHORT;
    let (a, b) = if short { (0, x.len()) } else { trim_bounds(x) };
    let mut data = x[a..b].to_vec();
    let len = data.len();
    if len < 4 {
        return Err("That sound is silent.".into());
    }
    let looped = s.mode == Mode::Loop;
    let start = if short { 0 } else { ((s.pos * (len - 2) as f64).round() as usize).min(len - 2) };
    let (mut loop_start, mut loop_end) = (start, len);
    if looped && s.knobs.loop_ms > 0.0 {
        loop_end = len.min(start + ((s.knobs.loop_ms / 1000.0 * sr).round() as usize).max(64));
    }
    let (root, note) = if s.root > 0.0 {
        (s.root, format!("Root set to {:.1} Hz", s.root))
    } else if short {
        (sr / len as f64, "Single cycle: root = one loop of the sound".into())
    } else {
        let at = |i| detect_pitch(&data, sr, i, 40.0, 2000.0, 2048);
        match at(start.min(len.saturating_sub(6000))).or_else(|| at(loudest_start(&data, 4096))) {
            Some(p) => (p.freq, format!("Detected root {:.1} Hz", p.freq)),
            None => (261.63, "No clear pitch found, assuming 261.6 Hz".into()),
        }
    };
    let played = &data[start..if looped { loop_end } else { len }];
    let rms = (energy(played) / played.len().max(1) as f64).sqrt();
    if rms.is_nan() || rms < 1e-6 {
        return Err("That part of the sound is silent.".into());
    }
    data.iter_mut().for_each(|v| *v = (*v as f64 * TARGET_RMS / rms) as f32);
    let mut xf = 0;
    if looped && s.knobs.xfade_ms > 0.0 && !short {
        // the loop's end fades into what comes before its start, so the jump back is smooth
        xf = ((s.knobs.xfade_ms / 1000.0 * sr).round() as usize).min((loop_end - loop_start) / 2);
        if loop_start < xf {
            loop_start = xf.min(loop_end - 2 * xf);
            xf = xf.min(loop_start);
        }
        for i in 0..xf {
            let (sin, cos) = (FRAC_PI_2 * (i + 1) as f64 / xf as f64).sin_cos();
            let k = loop_end - xf + i;
            data[k] = (data[k] as f64 * cos + data[loop_start - xf + i] as f64 * sin) as f32;
        }
    }
    let tmpl = if short {
        let (a, b) = harmonics_of(&data);
        trim_template(&a.iter().zip(&b).map(|(a, b)| a.hypot(*b)).collect::<Vec<_>>())
    } else {
        sample_template(&data, sr, root, start)
    };
    let end = if looped { loop_end } else { len };
    let mut note = format!("{note}. Starts at {:.2} s", start as f64 / sr);
    if looped {
        note += &format!(", loops {:.2} s", (loop_end - loop_start) as f64 / sr);
        if xf > 0 {
            note += &format!(" with a {:.0} ms crossfade", xf as f64 / sr * 1000.0);
        }
    }
    let from = Some(Taken { pos: start as f64 / (len - 2) as f64, at: (a + start) as f64 / x.len() as f64, span: (end - start) as f64 / x.len() as f64 });
    Ok(Osc { kind: if looped { OscKind::Loop } else { OscKind::Oneshot }, frames: vec![], psi: 0.0, tmpl, sine_index: 0, from, trim: (a, len), data, root, sr, start, loop_start, loop_end, note: note + "." })
}

/// The harmonics of a sample at its own pitch, where it starts playing.
fn sample_template(d: &[f32], sr: f64, root: f64, start: usize) -> Vec<f64> {
    let w = d.len().min(4096);
    let part = &d[start.min(d.len() - w)..][..w];
    let most = ((sr / 2.0 / root).floor() as usize).min(64);
    let c: Vec<f64> = (0..=most)
        .map(|h| {
            if h == 0 {
                return 0.0;
            }
            let step = TAU * h as f64 * root / sr;
            let (mut a, mut b) = (0.0, 0.0);
            for (i, v) in part.iter().enumerate() {
                let v = *v as f64 * (0.5 - 0.5 * (TAU * i as f64 / w as f64).cos());
                let (s, c) = (step * i as f64).sin_cos();
                a += v * c;
                b += v * s;
            }
            a.hypot(b)
        })
        .collect();
    trim_template(&c)
}

/// The target's own timbre: the levels and phases of its harmonics where it is clearly pitched,
/// as one cycle, or as `frames` over its time. With how many places were measured.
/// Ok(None): cancelled.
pub fn timbre(x: &[f32], sr: f64, frames: usize, ctl: &Ctl) -> Result<Option<(Vec<f32>, usize)>, String> {
    const H: usize = 64;
    #[derive(Clone)]
    struct Bin {
        pw: Vec<f64>,
        c: Vec<C64>,
        n: usize,
    }
    let res = Res::new(8192, 1, Window::Blackman, sr);
    let mut work = res.work();
    let yin = Yin::new(sr, 50.0, 1500f64.min(sr / 4.0));
    let mut yw = yin.work();
    let gate = loudest_rms(x, yin.w) * 0.03;
    let pts = (x.len() / 2048).clamp(1, 800);
    let mut bins = vec![Bin { pw: vec![0.0; H + 1], c: vec![C64::default(); H + 1], n: 0 }; frames];
    let half = res.m / 2;
    for i in 0..pts {
        if ctl.stopped() {
            return Ok(None);
        }
        let center = ((i as f64 + 0.5) / pts as f64 * x.len() as f64).round() as i64;
        let p = yin.run(x, center, gate, &mut yw);
        if p.freq <= 0.0 || p.clarity <= 0.8 {
            continue;
        }
        res.frame(x, center, &mut work);
        // the strongest bin near each harmonic, the energy of all, and the loudest one
        let measure = |f0: f64| {
            let mut got = vec![C64::default(); H + 1];
            let (mut tot, mut top) = (0.0, 1);
            for h in 1..=H {
                let fb = (h as f64 * f0 / res.bin_hz).round() as usize;
                let wd = ((h as f64 * f0 / res.bin_hz * 0.02).round() as usize).max(2);
                if fb + wd + 1 >= half {
                    break;
                }
                let Some(best) = work.out[fb.saturating_sub(wd)..=fb + wd].iter().max_by(|a, b| a.norm_sqr().total_cmp(&b.norm_sqr())) else { break };
                got[h] = *best;
                tot += best.norm_sqr();
                if best.norm_sqr() > got[top].norm_sqr() {
                    top = h;
                }
            }
            (got, tot, top)
        };
        let (mut got, mut tot, mut top) = measure(p.freq);
        // chords are heard at a pitch far under all their notes: start from the strongest harmonic
        if top > 1 && got[1].norm() < 0.3 * got[top].norm() {
            (got, tot, top) = measure(p.freq * top as f64);
            if got[1].norm() < 0.3 * got[top].norm() {
                tot = 0.0;
            }
        }
        if tot > 0.0 {
            let b = &mut bins[(i * frames / pts).min(frames - 1)];
            for h in 1..=H {
                let a = got[h].norm() / tot.sqrt();
                b.pw[h] += a * a;
                b.c[h] += C64::from_polar(a, got[h].arg() - h as f64 * got[1].arg());
            }
            b.n += 1;
        }
    }
    let filled: Vec<usize> = (0..frames).filter(|i| bins[*i].n > 0).collect();
    if filled.is_empty() {
        return Err("No clearly pitched parts found in the target to take a timbre from.".into());
    }
    let plan = inverse(TABLE);
    let (mut out, mut sig, mut scratch) = (Vec::with_capacity(frames * TABLE), vec![0.0; TABLE], vec![]);
    for f in 0..frames {
        let b = &bins[filled.iter().copied().min_by_key(|i| i.abs_diff(f)).unwrap_or(0)];
        let mut s = vec![C64::default(); MAX_H + 1];
        for h in 1..=H {
            s[h] = C64::from_polar((b.pw[h] / b.n as f64).sqrt() * TABLE as f64 / 2.0, b.c[h].arg());
        }
        to_signal(&*plan, &mut s, &mut sig, &mut scratch);
        out.extend(sig.iter().map(|v| *v as f32));
    }
    Ok(Some((out, bins.iter().map(|b| b.n).sum())))
}

/// The built-in shapes.
#[derive(Clone, Copy, PartialEq, Eq, Debug, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Shape {
    Sine,
    Square,
    Saw,
    Triangle,
    Pulse,
}

impl Shape {
    pub const ALL: [Shape; 5] = [Shape::Sine, Shape::Square, Shape::Saw, Shape::Triangle, Shape::Pulse];
    pub fn label(self) -> &'static str {
        ["Sine", "Square", "Saw", "Triangle", "Pulse"][self as usize]
    }
    pub fn cycle(self) -> Vec<f32> {
        (0..TABLE)
            .map(|i| {
                let p = i as f64 / TABLE as f64;
                (match self {
                    Shape::Sine => (TAU * p).sin(),
                    Shape::Square => if p < 0.5 { 1.0 } else { -1.0 },
                    Shape::Saw => 1.0 - 2.0 * p,
                    Shape::Triangle => if p < 0.25 { 4.0 * p } else if p < 0.75 { 2.0 - 4.0 * p } else { 4.0 * p - 4.0 },
                    Shape::Pulse => if p < 0.125 { 1.0 } else { -1.0 },
                }) as f32
            })
            .collect()
    }
}

/// A wavetable of 64 frames: sine, triangle, saw, square, thin pulse.
pub fn morph() -> Vec<f32> {
    let w = [Shape::Sine, Shape::Triangle, Shape::Saw, Shape::Square, Shape::Pulse].map(|s| s.cycle());
    let mut out = Vec::with_capacity(64 * TABLE);
    for f in 0..64 {
        let q = f as f32 / 63.0 * 4.0;
        let j = (q as usize).min(3);
        let m = q - j as f32;
        out.extend(w[j].iter().zip(&w[j + 1]).map(|(a, b)| a * (1.0 - m) + b * m));
    }
    out
}

/// One value of a sample or table for a transient.
pub(super) fn read(o: &Osc, i: usize, hz: f64, sr: f64) -> f64 {
    match o.kind {
        OscKind::Table => {
            let t = &o.frames[0].mips[0].table;
            let p = (i as f64 * hz / sr).fract() * TABLE as f64;
            let j = p as usize;
            let (a, b) = (t[j % TABLE] as f64, t[(j + 1) % TABLE] as f64);
            a + (b - a) * (p - j as f64)
        }
        _ => sample_at(&o.data, o.start as f64 + i as f64 * o.sr / sr),
    }
}
