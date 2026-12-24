//! More ways to stretch: hardware-sampler cycles, slices cut at the hits, hits and tone
//! stretched apart, and a phase vocoder with a frame size per band.

use super::fft::{Fft, C32};
use super::shape::{istft, stft};
use super::stretch::{phase_vocoder, PvMode};
use crate::audio::AudioBuf;

fn get(x: &[f32], i: isize) -> f32 {
    if i < 0 || i as usize >= x.len() { 0.0 } else { x[i as usize] }
}

/// The stretch of the first samplers with one: the sound cut into cycles of `cycle` samples,
/// repeated or skipped with a short crossfade and no search for a good joint.
pub fn cyclic(buf: &AudioBuf, factor: f64, cycle: usize, out_len: usize) -> AudioBuf {
    let cycle = cycle.max(16);
    let xf = (cycle / 4).min((buf.sample_rate as f32 * 0.005) as usize).max(1);
    buf.map_channels(|_, x| {
        let mut out = vec![0.0f32; out_len];
        let mut k = 0usize;
        while k * cycle < out_len {
            let at = k * cycle;
            let src = (at as f64 / factor).round() as isize;
            // fades in over what the last cycle fades out over
            for i in 0..cycle + xf {
                let Some(o) = out.get_mut(at + i) else { break };
                let up = if k == 0 { 1.0 } else { ((i as f32 + 0.5) / xf as f32).min(1.0) };
                let down = if i >= cycle { 1.0 - (i - cycle) as f32 / xf as f32 - 0.5 / xf as f32 } else { 1.0 };
                *o += get(x, src + i as isize) * up * down;
            }
            k += 1;
        }
        out
    })
}

/// Where hits start (samples, the first always 0): sharp rises of the level. `sens` 0..1.
pub fn onsets(x: &[f32], sr: u32, sens: f32) -> Vec<usize> {
    let hop = (sr as usize / 500).max(1); // 2 ms
    let env: Vec<f32> = x.chunks(hop).map(|c| (c.iter().map(|v| v * v).sum::<f32>() / c.len() as f32).sqrt()).collect();
    let peak = env.iter().cloned().fold(0.0f32, f32::max);
    let mut out = vec![0];
    if peak < 1e-6 {
        return out;
    }
    let ratio = 1.4 + (1.0 - sens.clamp(0.0, 1.0)) * 3.0;
    let gap = 20; // 40 ms
    let mut last = 0usize;
    let mut slow = env[0];
    for i in 1..env.len() {
        if env[i] > slow * ratio && env[i] > peak * 0.05 && i - last >= gap {
            // the attack itself: where the wave first gets near its new level
            let (a, b) = ((i - 1) * hop, ((i + 2) * hop).min(x.len()));
            let top = x[a..b].iter().fold(0.0f32, |m, v| m.max(v.abs()));
            out.push(a + x[a..b].iter().position(|v| v.abs() > top * 0.3).unwrap_or(0));
            last = i;
            slow = env[i];
        }
        slow = slow.max(env[i] * 0.3) * 0.9 + env[i] * 0.1;
    }
    out
}

/// Each piece between two hits keeps its own speed and moves to its new place; a gap after
/// it is filled by playing its tail back and forth.
pub fn slices(buf: &AudioBuf, factor: f64, cuts: &[usize], out_len: usize) -> AudioBuf {
    let n = buf.len();
    let xf = (buf.sample_rate as usize / 500).max(4); // 2 ms
    buf.map_channels(|_, x| {
        let mut out = vec![0.0f32; out_len];
        for (k, &a) in cuts.iter().enumerate() {
            let b = cuts.get(k + 1).copied().unwrap_or(n).max(a + 1);
            let d0 = (a as f64 * factor).round() as usize;
            let d1 = cuts.get(k + 1).map(|c| (*c as f64 * factor).round() as usize).unwrap_or(out_len).min(out_len);
            let len = b - a;
            let tail = (len / 2).clamp(1, (buf.sample_rate as usize / 8).max(1));
            let lead = if k == 0 { 0 } else { xf.min(d0) };
            for d in d0 - lead..d1 {
                let i = d as isize - d0 as isize;
                let src = if i < len as isize {
                    a as isize + i
                } else {
                    let p = (i as usize - len) % (2 * tail);
                    (b - 1) as isize - if p < tail { p } else { 2 * tail - 1 - p } as isize
                };
                let up = if d < d0 { (d + lead - d0) as f32 / lead as f32 } else { 1.0 };
                let down = if k + 1 < cuts.len() && d + xf >= d1 { (d1 - d) as f32 / xf as f32 } else { 1.0 };
                out[d] += get(x, src) * up * down;
            }
        }
        out
    })
}

/// The hits and the held tone of `x`: medians over time keep what lasts, medians over
/// frequency what is short (Fitzgerald's separation), as soft masks that add up to `x`.
pub fn hits_and_tone(x: &[f32]) -> (Vec<f32>, Vec<f32>) {
    let (n, hop) = (2048usize, 512usize);
    let fr = stft(x, n, hop);
    if fr.is_empty() {
        return (x.to_vec(), vec![0.0; x.len()]);
    }
    let mags: Vec<Vec<f32>> = fr.iter().map(|f| f.iter().map(|c| c.norm()).collect()).collect();
    let (nf, bins) = (mags.len(), mags[0].len());
    const W: usize = 8;
    let mid = |v: &mut Vec<f32>| -> f32 {
        let m = v.len() / 2;
        *v.select_nth_unstable_by(m, |a, b| a.total_cmp(b)).1
    };
    let mut hits = Vec::with_capacity(nf);
    let mut tone = Vec::with_capacity(nf);
    let mut v = Vec::with_capacity(2 * W + 1);
    for t in 0..nf {
        let mut h = vec![C32::new(0.0, 0.0); bins];
        let mut s = h.clone();
        for b in 0..bins {
            v.clear();
            v.extend((t.saturating_sub(W)..(t + W + 1).min(nf)).map(|i| mags[i][b]));
            let long = mid(&mut v);
            v.clear();
            v.extend_from_slice(&mags[t][b.saturating_sub(W)..(b + W + 1).min(bins)]);
            let short = mid(&mut v);
            let (l2, s2) = (long * long, short * short);
            let m = if l2 + s2 > 1e-20 { l2 / (l2 + s2) } else { 0.5 };
            s[b] = fr[t][b] * m;
            h[b] = fr[t][b] * (1.0 - m);
        }
        hits.push(h);
        tone.push(s);
    }
    (istft(&mut hits, n, hop, x.len()), istft(&mut tone, n, hop, x.len()))
}

/// Hits keep their length and move; the tone between them is stretched smoothly.
pub fn hits_tone(buf: &AudioBuf, factor: f64, fft_size: usize, sens: f32, out_len: usize) -> AudioBuf {
    let parts: Vec<(Vec<f32>, Vec<f32>)> = buf.channels.iter().map(|c| hits_and_tone(c)).collect();
    let (hits, tone): (Vec<_>, Vec<_>) = parts.into_iter().unzip();
    let hits = AudioBuf { channels: hits, sample_rate: buf.sample_rate };
    let cuts = onsets(&hits.mono(), buf.sample_rate, sens);
    let mut out = slices(&hits, factor, &cuts, out_len);
    for (o, t) in out.channels.iter_mut().zip(&tone) {
        for (a, b) in o.iter_mut().zip(phase_vocoder(t, factor, fft_size, 4, PvMode::Locked, out_len)) {
            *a += b;
        }
    }
    out
}

/// `x` in bands with smooth edges at `edges` (Hz) that add up to it.
fn bands(x: &[f32], sr: u32, edges: &[f32]) -> Vec<Vec<f32>> {
    let n = (x.len() + 2048).next_power_of_two();
    let mut fft = Fft::new(n);
    let mut time = x.to_vec();
    time.resize(n, 0.0);
    let mut spec = vec![C32::new(0.0, 0.0); fft.bins()];
    fft.forward(&time, &mut spec);
    // the share of a frequency above an edge: a third of an octave wide on each side
    let above = |hz: f32, e: f32| -> f32 {
        let t = ((hz.max(1e-3) / e).log2() * 1.5 + 0.5).clamp(0.0, 1.0);
        t * t * (3.0 - 2.0 * t)
    };
    (0..=edges.len())
        .map(|b| {
            let mut s: Vec<C32> = spec
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let hz = i as f32 * sr as f32 / n as f32;
                    let lo = if b == 0 { 1.0 } else { above(hz, edges[b - 1]) };
                    let hi = if b == edges.len() { 0.0 } else { above(hz, edges[b]) };
                    *c * (lo - hi)
                })
                .collect();
            let mut o = vec![0.0f32; n];
            fft.inverse(&mut s, &mut o);
            o.truncate(x.len());
            o
        })
        .collect()
}

/// A phase vocoder with long frames for the lows and short ones for the highs.
pub fn multi_resolution(buf: &AudioBuf, factor: f64, fft_size: usize, sens: f32, out_len: usize) -> AudioBuf {
    let n = fft_size.clamp(1024, 16384);
    buf.map_channels(|_, x| {
        let mut out = vec![0.0f32; out_len];
        for (b, size) in bands(x, buf.sample_rate, &[400.0, 3200.0]).iter().zip([n * 2, n / 2, n / 8]) {
            let y = phase_vocoder(b, factor, size, 4, PvMode::Transient(sens), out_len);
            for (o, v) in out.iter_mut().zip(y) {
                *o += v;
            }
        }
        out
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parts_add_up() {
        let x: Vec<f32> = (0..30000).map(|i| (i as f32 * 0.05).sin() * 0.4 + if i % 9000 < 40 { 0.5 } else { 0.0 }).collect();
        let sum = |p: &[Vec<f32>]| (0..x.len()).map(|i| p.iter().map(|v| v[i]).sum::<f32>()).collect::<Vec<_>>();
        let err = |y: Vec<f32>| y.iter().zip(&x).skip(500).take(29000).fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
        let (h, t) = hits_and_tone(&x);
        assert!(err(sum(&[h, t])) < 1e-3);
        assert!(err(sum(&bands(&x, 44100, &[400.0, 3200.0]))) < 1e-3);
    }

    /// Clicks twice as far apart, each as sharp as it was.
    #[test]
    fn hits_move_and_stay_sharp() {
        let sr = 44100;
        let hit = |i: usize| (-(i as f32) / 200.0).exp() * if i % 2 == 0 { 0.8 } else { -0.8 };
        let x: Vec<f32> = (0..sr).map(|i| hit(i % 11025)).collect();
        let b = AudioBuf::from_channels(vec![x], sr as u32);
        let cuts = onsets(&b.mono(), sr as u32, 0.5);
        assert_eq!(cuts.len(), 4, "{cuts:?}");
        let o = slices(&b, 2.0, &cuts, 2 * sr);
        for k in 0..4 {
            let at = k * 22050;
            let pk = |a: usize, b: usize| o.channels[0][a..b].iter().fold(0.0f32, |m, v| m.max(v.abs()));
            assert!(pk(at, at + 400) > 0.7, "hit {k}");
            assert!(pk(at + 6000, at + 15000) < 0.01, "silence after {k}");
        }
    }
}
