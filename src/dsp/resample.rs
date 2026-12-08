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

struct SincTable {
    t: Vec<f32>,
}

impl SincTable {
    fn get() -> &'static SincTable {
        static T: std::sync::OnceLock<SincTable> = std::sync::OnceLock::new();
        T.get_or_init(|| {
            let n = SINC_ZC * SINC_OS + 2;
            let t = (0..n)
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
            SincTable { t }
        })
    }
    #[inline]
    fn eval(&self, x: f64) -> f32 {
        let x = x.abs() * SINC_OS as f64;
        let i = x as usize;
        if i + 1 >= self.t.len() {
            return 0.0;
        }
        let f = (x - i as f64) as f32;
        self.t[i] + (self.t[i + 1] - self.t[i]) * f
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
        Interp::Sinc => {
            let tab = SincTable::get();
            let cutoff = if speed > 1.0 { 1.0 / speed } else { 1.0 };
            let half = (SINC_ZC as f64 / cutoff).ceil() as isize;
            let center = pos.floor() as isize;
            let frac = pos - center as f64;
            let mut acc = 0.0f32;
            for k in (-half + 1)..=half {
                let s = at(x, center + k);
                if s != 0.0 {
                    acc += s * tab.eval((k as f64 - frac) * cutoff);
                }
            }
            acc * cutoff as f32
        }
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
}
