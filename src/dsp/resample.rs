//! Interpolating resampler with several kernels, from crunchy (nearest / "lo-fi") to
//! high-quality windowed sinc with anti-aliasing. Supports constant and time-varying speed.

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Interp {
    /// Sample-and-hold: aliasing, crunchy, classic YTPMV/tracker sound.
    Nearest,
    Linear,
    /// 4-point Hermite cubic.
    Cubic,
    /// Windowed sinc (Blackman-Harris), anti-aliased. Highest quality.
    Sinc,
}

impl Interp {
    pub const ALL: [Interp; 4] = [Interp::Nearest, Interp::Linear, Interp::Cubic, Interp::Sinc];
    pub fn label(self) -> &'static str {
        match self {
            Interp::Nearest => "Nearest (lo-fi / crunchy)",
            Interp::Linear => "Linear",
            Interp::Cubic => "Cubic Hermite",
            Interp::Sinc => "Windowed sinc (HQ)",
        }
    }
    pub fn from_index(i: usize) -> Interp {
        Self::ALL[i.min(3)]
    }
}

const SINC_ZC: usize = 16; // zero crossings per side
const SINC_OS: usize = 256; // table oversampling

/// Taps of the kernel at speeds up to 1.
const SINC_TAPS: usize = 2 * SINC_ZC;
/// Coefficients worked out at a time (on the stack).
const SINC_RUN: usize = 64;

struct SincTable {
    /// The kernel at every 1 / `SINC_OS` of a sample: its value, and the way to the next.
    t: Vec<[f32; 2]>,
    /// The same by place between two samples: all taps of a read in a row, for speeds up to 1.
    rows: Vec<[f32; SINC_TAPS]>,
}

impl SincTable {
    fn get() -> &'static SincTable {
        static T: std::sync::OnceLock<SincTable> = std::sync::OnceLock::new();
        T.get_or_init(|| {
            let n = SINC_ZC * SINC_OS + 2;
            let t: Vec<f32> = (0..n)
                .map(|i| {
                    let x = i as f64 / SINC_OS as f64;
                    let s = if x == 0.0 { 1.0 } else { (std::f64::consts::PI * x).sin() / (std::f64::consts::PI * x) };
                    // Blackman-Harris window over [-ZC, ZC]
                    let w = if x >= SINC_ZC as f64 {
                        0.0
                    } else {
                        let p = 0.5 + x / (2.0 * SINC_ZC as f64);
                        let a = 2.0 * std::f64::consts::PI * p;
                        0.35875 - 0.48829 * a.cos() + 0.14128 * (2.0 * a).cos() - 0.01168 * (3.0 * a).cos()
                    };
                    (s * w) as f32
                })
                .collect();
            let at = |i: usize| t.get(i).copied().unwrap_or(0.0);
            // tap j of a row reads the sample j - (ZC - 1) away
            let rows = (0..=SINC_OS).map(|p| std::array::from_fn(|j| at(((j as isize - (SINC_ZC as isize - 1)) * SINC_OS as isize - p as isize).unsigned_abs()))).collect();
            // (the last pair is all zero: where the kernel has ended)
            let t = (0..n).map(|i| [at(i), if i + 1 < n { at(i + 1) - at(i) } else { 0.0 }]).chain([[0.0; 2]]).collect();
            SincTable { t, rows }
        })
    }
}

/// The sum of `x` times `c`, in lanes the compiler makes vectors of.
#[inline(always)]
pub fn dot(x: &[f32], c: &[f32]) -> f32 {
    const L: usize = 8;
    let n = x.len().min(c.len());
    let (x, c) = (&x[..n], &c[..n]);
    let mut acc = [0.0f32; L];
    let (xs, cs) = (x.chunks_exact(L), c.chunks_exact(L));
    let rest: f32 = xs.remainder().iter().zip(cs.remainder()).map(|(a, b)| a * b).sum();
    for (a, b) in xs.zip(cs) {
        for i in 0..L {
            acc[i] += a[i] * b[i];
        }
    }
    acc.iter().sum::<f32>() + rest
}

/// Windowed sinc: every channel at the same place, so the coefficients are worked out once. (With
/// the wide vectors of newer processors where they are there; the result is the same.)
fn sinc<const N: usize>(x: [&[f32]; N], pos: f64, speed: f64) -> [f32; N] {
    #[cfg(target_arch = "x86_64")]
    {
        #[target_feature(enable = "avx2")]
        fn wide<const N: usize>(x: [&[f32]; N], pos: f64, speed: f64) -> [f32; N] {
            sinc_with(x, pos, speed)
        }
        if std::arch::is_x86_feature_detected!("avx2") {
            // SAFETY: the processor has them
            return unsafe { wide(x, pos, speed) };
        }
    }
    sinc_with(x, pos, speed)
}

#[inline(always)]
fn sinc_with<const N: usize>(x: [&[f32]; N], pos: f64, speed: f64) -> [f32; N] {
    let mut out = [0.0f32; N];
    if !pos.is_finite() {
        return out;
    }
    let tab = SincTable::get();
    let cutoff = if speed > 1.0 { 1.0 / speed } else { 1.0 };
    let half = ((SINC_ZC as f64 / cutoff).ceil() as i64).min(1 << 40);
    let floor = pos.floor();
    let (center, frac) = (floor as i64, pos - floor);
    // the taps that lie in the longest channel
    let len = x.iter().map(|c| c.len()).max().unwrap_or(0) as i64;
    let first = center.saturating_sub(half - 1);
    let (from, to) = (first.max(0), center.saturating_add(half + 1).min(len));
    if from >= to {
        return out;
    }
    let mut add = |at: usize, c: &[f32]| {
        for (o, x) in out.iter_mut().zip(x) {
            if let Some(x) = x.get(at..) {
                *o += dot(x, c);
            }
        }
    };
    if cutoff == 1.0 {
        let p = frac * SINC_OS as f64;
        let i = (p as usize).min(SINC_OS - 1);
        let f = (p - i as f64) as f32;
        let (a, b) = (&tab.rows[i], &tab.rows[i + 1]);
        let c: [f32; SINC_TAPS] = std::array::from_fn(|j| a[j] + (b[j] - a[j]) * f);
        add(from as usize, &c[(from - first) as usize..(to - first) as usize]);
        return out;
    }
    let (step, last) = ((cutoff * SINC_OS as f64) as f32, tab.t.len() - 1);
    let mut at = from;
    while at < to {
        let n = ((to - at) as usize).min(SINC_RUN);
        let start = (((at - center) as f64 - frac) * cutoff * SINC_OS as f64) as f32;
        let mut c = [0.0f32; SINC_RUN];
        let (mut p, mut i) = ([0.0f32; SINC_RUN], [0i32; SINC_RUN]);
        for j in 0..SINC_RUN {
            p[j] = (start + j as f32 * step).abs().min(last as f32);
            // SAFETY: `min` leaves a number from 0 to `last`
            i[j] = unsafe { p[j].to_int_unchecked() };
        }
        for j in 0..n {
            let [v, d] = tab.t[i[j] as usize];
            c[j] = v + d * (p[j] - i[j] as f32);
        }
        add(at as usize, &c[..n]);
        at += n as i64;
    }
    out.map(|o| o * cutoff as f32)
}

/// `read` of two channels at the same place.
#[inline]
pub fn read2(x: [&[f32]; 2], pos: f64, interp: Interp, speed: f64) -> [f32; 2] {
    match interp {
        Interp::Sinc => sinc(x, pos, speed),
        _ => x.map(|x| read(x, pos, interp, speed)),
    }
}

#[inline]
fn at(x: &[f32], i: isize) -> f32 {
    if i < 0 || i as usize >= x.len() { 0.0 } else { x[i as usize] }
}

/// Read `x` at fractional position `pos`. `speed` is the local read speed (for anti-aliasing).
#[inline]
pub fn read(x: &[f32], pos: f64, interp: Interp, speed: f64) -> f32 {
    match interp {
        Interp::Nearest => at(x, pos.floor() as isize),
        Interp::Linear => {
            let i = pos.floor();
            let f = (pos - i) as f32;
            let i = i as isize;
            let a = at(x, i);
            a + (at(x, i + 1) - a) * f
        }
        Interp::Cubic => {
            let i = pos.floor();
            let t = (pos - i) as f32;
            let i = i as isize;
            let (y0, y1, y2, y3) = (at(x, i - 1), at(x, i), at(x, i + 1), at(x, i + 2));
            let c0 = y1;
            let c1 = 0.5 * (y2 - y0);
            let c2 = y0 - 2.5 * y1 + 2.0 * y2 - 0.5 * y3;
            let c3 = 0.5 * (y3 - y0) + 1.5 * (y1 - y2);
            ((c3 * t + c2) * t + c1) * t + c0
        }
        Interp::Sinc => sinc([x], pos, speed)[0],
    }
}

/// Constant speed resample: speed 2.0 = twice as fast (octave up, half length).
pub fn resample_speed(x: &[f32], speed: f64, interp: Interp) -> Vec<f32> {
    if (speed - 1.0).abs() < 1e-12 {
        return x.to_vec();
    }
    let out_len = ((x.len() as f64) / speed).round().max(1.0) as usize;
    (0..out_len).map(|i| read(x, i as f64 * speed, interp, speed)).collect()
}

/// Resample to a fixed output length.
pub fn resample_to_len(x: &[f32], out_len: usize, interp: Interp) -> Vec<f32> {
    if out_len == 0 || x.is_empty() {
        return vec![0.0; out_len];
    }
    let speed = x.len() as f64 / out_len as f64;
    (0..out_len).map(|i| read(x, i as f64 * speed, interp, speed)).collect()
}

/// Variable-speed playback. `speed_at(input_pos_seconds_fraction)` gets the input position
/// (in samples) and returns the read speed there. Stops when input is exhausted or `max_out` hit.
pub fn resample_varispeed(
    x: &[f32],
    interp: Interp,
    max_out: usize,
    mut speed_at: impl FnMut(f64) -> f64,
) -> Vec<f32> {
    let mut out = Vec::with_capacity(x.len());
    let mut pos = 0.0f64;
    while pos < x.len() as f64 && out.len() < max_out {
        let sp = speed_at(pos).max(1e-4);
        out.push(read(x, pos, interp, sp));
        pos += sp;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sinc_identity_ish() {
        let x: Vec<f32> = (0..1000).map(|i| (i as f32 * 0.05).sin()).collect();
        let y = resample_speed(&x, 1.0001, Interp::Sinc);
        for i in 50..900 {
            assert!((y[i] - x[i]).abs() < 0.02, "{} {} {}", i, y[i], x[i]);
        }
    }
    /// The quick kernel is the plain one: every tap at its own place, also over the ends of the
    /// sample, at any speed, and for two channels at once.
    #[test]
    fn sinc_as_defined() {
        let mut seed = 7u32;
        let mut noise = |n: usize| -> Vec<f32> {
            (0..n)
                .map(|_| {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    (seed >> 8) as f32 / (1 << 23) as f32 - 1.0
                })
                .collect()
        };
        let (l, r) = (noise(700), noise(431));
        let tab = |x: f64| {
            let t = &SincTable::get().t;
            let x = x.abs() * SINC_OS as f64;
            t.get(x as usize).map_or(0.0, |[v, d]| *v as f64 + *d as f64 * x.fract())
        };
        let plain = |x: &[f32], pos: f64, speed: f64| {
            let cut = 1.0 / speed.max(1.0);
            let half = (SINC_ZC as f64 / cut).ceil() as isize;
            ((-half + 1)..=half).map(|k| at(x, pos.floor() as isize + k) as f64 * tab((k as f64 - pos.fract()) * cut)).sum::<f64>() * cut
        };
        for speed in [0.25, 1.0, 1.0001, 1.5, 2.0, 3.7, 16.0, 90.0] {
            for i in 0..400 {
                let pos = i as f64 * 1.803 + 0.017 * speed;
                let both = read2([&l, &r], pos, Interp::Sinc, speed);
                for (x, got) in [(&l, both[0]), (&r, both[1])] {
                    let want = plain(x, pos, speed);
                    assert!((got as f64 - want).abs() < 2e-5, "speed {speed} at {pos}: {got} for {want}");
                    assert!((got - read(x, pos, Interp::Sinc, speed)).abs() < 1e-6);
                }
            }
        }
        for pos in [-1e18, -40.0, -0.5, 1e18, f64::NAN, f64::INFINITY] {
            assert!(read2([&l, &r], pos, Interp::Sinc, 1.5).iter().all(|v| v.is_finite()));
        }
        assert_eq!(read2([&[], &r], 9.5, Interp::Sinc, 1.0)[0], 0.0);
    }
}
