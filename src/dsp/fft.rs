//! FFT helpers and window functions.

use realfft::num_complex::Complex32;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use std::sync::Arc;

pub use realfft::num_complex::Complex32 as C32;

pub fn hann(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| 0.5 - 0.5 * (2.0 * std::f32::consts::PI * i as f32 / n as f32).cos())
        .collect()
}

/// A forward + inverse real FFT pair of a fixed size with scratch buffers.
pub struct Fft {
    pub n: usize,
    fwd: Arc<dyn RealToComplex<f32>>,
    inv: Arc<dyn ComplexToReal<f32>>,
    time: Vec<f32>,
    scratch_f: Vec<Complex32>,
    scratch_i: Vec<Complex32>,
}

impl Fft {
    pub fn new(n: usize) -> Self {
        // (a plan takes longer to make than to use: they are kept)
        static PLANS: std::sync::OnceLock<parking_lot::Mutex<RealFftPlanner<f32>>> = std::sync::OnceLock::new();
        let mut p = PLANS.get_or_init(|| parking_lot::Mutex::new(RealFftPlanner::new())).lock();
        let fwd = p.plan_fft_forward(n);
        let inv = p.plan_fft_inverse(n);
        drop(p);
        let scratch_f = fwd.make_scratch_vec();
        let scratch_i = inv.make_scratch_vec();
        Self { n, fwd, inv, time: vec![0.0; n], scratch_f, scratch_i }
    }
    pub fn bins(&self) -> usize {
        self.n / 2 + 1
    }
    /// Forward transform of `input` (length n); writes n/2+1 bins.
    pub fn forward(&mut self, input: &[f32], out: &mut [Complex32]) {
        self.time.copy_from_slice(&input[..self.n]);
        let _ = self.fwd.process_with_scratch(&mut self.time, out, &mut self.scratch_f);
    }
    /// Inverse transform; output is scaled by 1/n.
    pub fn inverse(&mut self, spec: &mut [Complex32], out: &mut [f32]) {
        // DC and Nyquist bins must be purely real for realfft.
        spec[0].im = 0.0;
        let last = spec.len() - 1;
        spec[last].im = 0.0;
        let _ = self.inv.process_with_scratch(spec, out, &mut self.scratch_i);
        let k = 1.0 / self.n as f32;
        for s in out.iter_mut() {
            *s *= k;
        }
    }
}

/// The size of a bin (`norm` guards against overflow, which costs a lot here).
pub fn size(c: &Complex32) -> f32 {
    (c.re * c.re + c.im * c.im).sqrt()
}

pub fn princarg(p: f32) -> f32 {
    let tau = 2.0 * std::f32::consts::PI;
    p - tau * ((p + std::f32::consts::PI) / tau).floor()
}
