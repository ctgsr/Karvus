//! Sound that follows bent time: which moment of the source is heard may speed up, stop and go
//! backwards. Either like a tape (its pitch bends too), or in grains that keep the pitch.

use crate::audio::AudioBuf;

/// Slower than this (seconds per second) counts as standing still: silence.
const STILL: f64 = 0.03;

/// `secs` of sound at `sr`, hearing the second `at(t)` of `src` at `t`.
pub fn bend(src: &AudioBuf, sr: u32, secs: f64, keep_pitch: bool, at: &dyn Fn(f64) -> f64) -> AudioBuf {
    let n = (secs * sr as f64).round().max(1.0) as usize;
    let ch = src.channels.len().max(1);
    let mut out = AudioBuf::new(ch, n, sr);
    if src.channels.is_empty() || src.sample_rate == 0 {
        return out;
    }
    // where it is, every few samples (the way between is straight)
    const STEP: usize = 32;
    let dt = STEP as f64 / sr as f64;
    let way: Vec<f64> = (0..=n / STEP + 2).map(|i| at((i as f64 * dt).min(secs))).collect();
    let place = |i: usize| {
        let (k, f) = (i / STEP, (i % STEP) as f64 / STEP as f64);
        way[k] + (way[k + 1] - way[k]) * f
    };
    let speed = |i: usize| (way[i / STEP + 1] - way[i / STEP]) / dt;
    if keep_pitch {
        grains(src, &mut out, &place, &speed);
    } else {
        tape(src, &mut out, &place, &speed);
    }
    // what stands still falls silent, in 5 ms; a jump doesn't click
    let slew = 1.0 / (0.005 * sr as f32);
    let mut g = if speed(0).abs() < STILL { 0.0 } else { 1.0f32 };
    let mut last = way[0];
    for i in 0..n {
        let want = if speed(i).abs() < STILL { 0.0 } else { 1.0 };
        if i % STEP == 0 {
            // (faster than anyone would play it: a cut)
            if (way[i / STEP] - last).abs() > 0.05 {
                g = 0.0;
            }
            last = way[i / STEP];
        }
        g += (want - g).clamp(-slew, slew);
        out.channels.iter_mut().for_each(|c| c[i] *= g);
    }
    out
}

/// The source at a fraction of a sample, without what is above `cut` (of its half rate).
fn read(x: &[f32], p: f64, cut: f64) -> f32 {
    let half = (8.0 / cut).min(64.0);
    let (a, b) = ((p - half).ceil().max(0.0) as i64, ((p + half).floor() as i64).min(x.len() as i64 - 1));
    let (mut s, mut w) = (0.0f64, 0.0f64);
    for i in a..=b {
        let d = i as f64 - p;
        let v = d * cut * std::f64::consts::PI;
        let sinc = if v.abs() < 1e-9 { 1.0 } else { v.sin() / v };
        let k = sinc * (0.5 + 0.5 * (d / half * std::f64::consts::PI).cos());
        s += x[i as usize] as f64 * k;
        w += k;
    }
    // (near its ends the window is cut off)
    if w.abs() < 0.2 / cut { 0.0 } else { (s / w) as f32 }
}

fn tape(src: &AudioBuf, out: &mut AudioBuf, place: &dyn Fn(usize) -> f64, speed: &dyn Fn(usize) -> f64) {
    let (rate, ratio) = (src.sample_rate as f64, src.sample_rate as f64 / out.sample_rate as f64);
    for i in 0..out.channels[0].len() {
        let (p, cut) = (place(i) * rate, (1.0 / (speed(i).abs() * ratio).max(1.0)).max(0.05));
        for (o, x) in out.channels.iter_mut().zip(&src.channels) {
            o[i] = read(x, p, cut);
        }
    }
}

/// Overlapping pieces of the source at its own speed, each put where it fits the one before.
fn grains(src: &AudioBuf, out: &mut AudioBuf, place: &dyn Fn(usize) -> f64, speed: &dyn Fn(usize) -> f64) {
    let (sr, rate) = (out.sample_rate as f64, src.sample_rate as f64);
    let step = rate / sr;
    let hop = (0.02 * sr) as usize;
    let len = hop * 2;
    let n = out.channels[0].len();
    let mono = |p: f64| {
        let i = p.floor();
        let (i, f) = (i as i64, (p - i) as f32);
        let s = |i: i64| if i < 0 { 0.0 } else { src.channels.iter().map(|c| c.get(i as usize).copied().unwrap_or(0.0)).sum::<f32>() };
        s(i) * (1.0 - f) + s(i + 1) * f
    };
    // where the last piece would go on, and which way it went
    let mut on: Option<(f64, f64)> = None;
    let mut at = 0i64 - hop as i64;
    while at < n as i64 {
        let mid = (at + hop as i64).clamp(0, n as i64 - 1) as usize;
        let way = if speed(mid) < 0.0 { -step } else { step };
        let want = place(mid) * rate - way * hop as f64;
        let mut from = want;
        if let Some((p, _)) = on.filter(|o| o.1 == way) {
            // close enough is best left alone: the sound itself goes on
            if (p - want).abs() < 2.0 {
                from = p;
            } else {
                let reach = 0.010 * rate;
                let tail: Vec<f32> = (0..hop).step_by(8).map(|k| mono(p + way * k as f64)).collect();
                let fits = |s: f64| -> f32 {
                    let (mut a, mut e) = (0.0, 1e-6);
                    for (k, t) in tail.iter().enumerate() {
                        let v = mono(s + way * (k * 8) as f64);
                        a += v * t;
                        e += v * v;
                    }
                    a / e.sqrt()
                };
                let best = |c: f64, r: f64, by: f64| {
                    let m = (r / by) as i64;
                    (-m..=m).map(|k| c + k as f64 * by).map(|s| (fits(s), s)).max_by(|a, b| a.0.total_cmp(&b.0)).map_or(c, |b| b.1)
                };
                from = best(best(want, reach, 12.0), 12.0, 1.0);
            }
        }
        for k in 0..len {
            let i = at + k as i64;
            if i < 0 || i >= n as i64 {
                continue;
            }
            let w = 0.5 - 0.5 * ((k as f32 + 0.5) / len as f32 * std::f32::consts::TAU).cos();
            let p = from + way * k as f64;
            for (o, x) in out.channels.iter_mut().zip(&src.channels) {
                let v = if step == 1.0 && p.fract() == 0.0 { if p < 0.0 { 0.0 } else { x.get(p as usize).copied().unwrap_or(0.0) } } else { read(x, p, (1.0 / step).min(1.0)) };
                o[i as usize] += v * w;
            }
        }
        on = Some((from + way * hop as f64, way));
        at += hop as i64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hz: f32) -> AudioBuf {
        let mut b = AudioBuf::new(1, 48_000 * 4, 48_000);
        b.channels[0].iter_mut().enumerate().for_each(|(i, v)| *v = (i as f32 * hz * std::f32::consts::TAU / 48_000.0).sin() * 0.5);
        b
    }
    /// Pitch by zero crossings between two seconds.
    fn hz(b: &AudioBuf, a: f64, e: f64) -> f32 {
        let s = b.sample_rate as f64;
        let x = &b.channels[0][(a * s) as usize..(e * s) as usize];
        x.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count() as f32 / (e - a) as f32
    }
    fn loud(b: &AudioBuf, a: f64, e: f64) -> f32 {
        let s = b.sample_rate as f64;
        let x = &b.channels[0][(a * s) as usize..(e * s) as usize];
        (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt()
    }

    #[test]
    fn plain_time_changes_nothing() {
        let t = tone(440.0);
        for keep in [true, false] {
            let b = bend(&t, 48_000, 1.0, keep, &|s| s + 0.5);
            let worst = (100..47_900).map(|i| (b.channels[0][i] - t.channels[0][i + 24_000]).abs()).fold(0.0, f32::max);
            assert!(worst < 2e-3, "{keep}: {worst}");
        }
    }

    #[test]
    fn speeds_stops_and_goes_back() {
        // one second at double speed, one second still, one second backwards
        let way = |s: f64| if s < 1.0 { s * 2.0 } else if s < 2.0 { 2.0 } else { 2.0 - (s - 2.0) };
        let t = tone(440.0);
        for (keep, fast) in [(true, 440.0), (false, 880.0)] {
            let b = bend(&t, 44_100, 3.0, keep, &way);
            assert_eq!(b.channels[0].len(), 132_300);
            assert!((hz(&b, 0.2, 0.8) - fast).abs() < 6.0, "{keep}: {}", hz(&b, 0.2, 0.8));
            assert!(loud(&b, 1.1, 1.9) < 1e-3 && (loud(&b, 2.2, 2.8) - 0.353).abs() < 0.05, "{keep}: {} {}", loud(&b, 1.1, 1.9), loud(&b, 2.2, 2.8));
            assert!((hz(&b, 2.2, 2.8) - 440.0).abs() < 6.0, "{keep}: back");
        }
        // as a tape it can't fold what is too high back down
        let b = bend(&tone(9000.0), 48_000, 1.0, false, &|s| s * 4.0);
        assert!(loud(&b, 0.2, 0.8) < 0.02, "{}", loud(&b, 0.2, 0.8));
    }
}
