//! Fourier transforms of windowed pieces of a sound.

use super::settings::Window;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use rustfft::num_complex::Complex;
use std::f64::consts::TAU;
use std::sync::Arc;

pub type C64 = Complex<f64>;

pub fn forward(n: usize) -> Arc<dyn RealToComplex<f64>> {
    RealFftPlanner::new().plan_fft_forward(n)
}

pub fn inverse(n: usize) -> Arc<dyn ComplexToReal<f64>> {
    RealFftPlanner::new().plan_fft_inverse(n)
}

/// The real signal of a half spectrum (destroyed), scaled as an inverse transform is.
pub fn to_signal(plan: &dyn ComplexToReal<f64>, spec: &mut [C64], out: &mut [f64], scratch: &mut Vec<C64>) {
    // (both ends of a real signal's spectrum are real; realfft insists)
    if let Some(a) = spec.first_mut() {
        a.im = 0.0;
    }
    if let Some(b) = spec.last_mut() {
        b.im = 0.0;
    }
    scratch.resize(plan.get_scratch_len(), C64::default());
    let _ = plan.process_with_scratch(spec, out, scratch);
    let k = 1.0 / out.len() as f64;
    out.iter_mut().for_each(|v| *v *= k);
}

/// A window length with its transform.
pub struct Res {
    pub n: usize,
    /// The transform's length: `n` with zero padding.
    pub m: usize,
    pub win: Vec<f64>,
    pub wsq: f64,
    pub norm2: f64,
    /// Half the width of a peak, in bins.
    pub lobe: usize,
    pub bin_hz: f64,
    plan: Arc<dyn RealToComplex<f64>>,
}

/// What one thread needs to use a `Res`.
pub struct Work {
    x: Vec<f64>,
    scratch: Vec<C64>,
    /// Bins 0..=m/2.
    pub out: Vec<C64>,
}

impl Res {
    pub fn new(n: usize, zp: usize, w: Window, sr: f64) -> Self {
        let m = n * zp;
        let (lobe, f): (usize, fn(f64) -> f64) = match w {
            Window::Hann => (2, |t| 0.5 - 0.5 * t.cos()),
            Window::Blackman => (3, |t| 0.42 - 0.5 * t.cos() + 0.08 * (2.0 * t).cos()),
            Window::Bh => (4, |t| 0.35875 - 0.48829 * t.cos() + 0.14128 * (2.0 * t).cos() - 0.01168 * (3.0 * t).cos()),
        };
        let win: Vec<f64> = (0..n).map(|i| f(TAU * i as f64 / n as f64)).collect();
        let sum: f64 = win.iter().sum();
        Self { n, m, wsq: win.iter().map(|w| w * w).sum(), norm2: (2.0 / sum).powi(2), lobe: lobe * zp, bin_hz: sr / m as f64, plan: forward(m), win }
    }

    pub fn work(&self) -> Work {
        Work { x: vec![0.0; self.m], scratch: self.plan.make_scratch_vec(), out: self.plan.make_output_vec() }
    }

    /// The spectrum around `center`, which lands on index 0: a peak's phase is the one there.
    pub fn frame(&self, x: &[f32], center: i64, w: &mut Work) {
        w.x.fill(0.0);
        let half = self.n as i64 / 2;
        for (i, win) in self.win.iter().enumerate() {
            let s = center - half + i as i64;
            if s >= 0 && (s as usize) < x.len() {
                w.x[(i + self.m - self.n / 2) % self.m] = x[s as usize] as f64 * win;
            }
        }
        let _ = self.plan.process_with_scratch(&mut w.x, &mut w.out, &mut w.scratch);
    }
}
