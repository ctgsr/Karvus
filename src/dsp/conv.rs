//! Convolution with a short impulse without delay: the first part directly, the rest as spectra
//! of equal parts (overlap-save). The impulse is prepared off the audio thread.

use super::fft::{Fft, C32};

const PART: usize = 128;
const BINS: usize = PART + 1;

/// An impulse ready to use, one or two channels.
pub struct Impulse {
    /// Per channel: the first `PART` samples, reversed, and the spectra of the later parts.
    ch: Vec<([f32; PART], Vec<C32>)>,
}

impl Impulse {
    pub fn new(channels: &[Vec<f32>]) -> Self {
        let len = channels.iter().map(|c| c.len()).max().unwrap_or(0).max(1);
        let parts = len.div_ceil(PART);
        let mut fft = Fft::new(2 * PART);
        let ch = channels
            .iter()
            .take(2)
            .map(|x| {
                let mut first = [0.0; PART];
                for (i, v) in x.iter().take(PART).enumerate() {
                    first[PART - 1 - i] = *v;
                }
                let mut spec = vec![C32::new(0.0, 0.0); (parts - 1) * BINS];
                for (k, s) in spec.chunks_mut(BINS).enumerate() {
                    let mut t = [0.0f32; 2 * PART];
                    for (a, b) in t.iter_mut().zip(x.iter().skip((k + 1) * PART).take(PART)) {
                        *a = *b;
                    }
                    fft.forward(&t, s);
                }
                (first, spec)
            })
            .collect();
        Self { ch }
    }
    /// Nothing (what it goes through stays as it is). Doesn't allocate.
    pub fn empty() -> Self {
        Self { ch: Vec::new() }
    }
}

/// One channel of running convolution, for impulses up to a length.
pub struct Convolver {
    fft: Fft,
    /// The last two parts of input, twice over so the newest `PART` are always in a row.
    past: Vec<f32>,
    block: Vec<f32>,
    pos: usize,
    spectra: Vec<C32>,
    head: usize,
    slots: usize,
    acc: Vec<C32>,
    out: Vec<f32>,
    tail: Vec<f32>,
}

impl Convolver {
    /// Room for impulses of `most` samples.
    pub fn new(most: usize) -> Self {
        let slots = most.div_ceil(PART).max(1);
        let z = C32::new(0.0, 0.0);
        Self { fft: Fft::new(2 * PART), past: vec![0.0; 2 * PART], block: vec![0.0; 2 * PART], pos: 0, spectra: vec![z; slots * BINS], head: 0, slots, acc: vec![z; BINS], out: vec![0.0; 2 * PART], tail: vec![0.0; PART] }
    }
    /// The next sample through channel `ch` of `ir` (a mono impulse serves both).
    #[inline]
    pub fn next(&mut self, x: f32, ir: &Impulse, ch: usize) -> f32 {
        let Some((first, spec)) = ir.ch.get(ch).or(ir.ch.first()) else { return x };
        self.past[self.pos] = x;
        self.past[self.pos + PART] = x;
        self.block[PART + self.pos] = x;
        let now = &self.past[self.pos + 1..self.pos + 1 + PART - 1];
        let mut y = first[PART - 1] * x;
        for (a, b) in first[..PART - 1].iter().zip(now) {
            y += a * b;
        }
        y += self.tail[self.pos];
        self.pos += 1;
        if self.pos == PART {
            self.pos = 0;
            self.head = (self.head + 1) % self.slots;
            self.fft.forward(&self.block, &mut self.spectra[self.head * BINS..(self.head + 1) * BINS]);
            self.block.copy_within(PART.., 0);
            self.acc.fill(C32::new(0.0, 0.0));
            for (k, s) in spec.chunks(BINS).take(self.slots).enumerate() {
                let at = (self.head + self.slots - k) % self.slots * BINS;
                for ((a, x), h) in self.acc.iter_mut().zip(&self.spectra[at..at + BINS]).zip(s) {
                    a.re += x.re * h.re - x.im * h.im;
                    a.im += x.re * h.im + x.im * h.re;
                }
            }
            self.fft.inverse(&mut self.acc, &mut self.out);
            self.tail.copy_from_slice(&self.out[PART..]);
        }
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equals_the_plain_sum() {
        let mut n = crate::dsp::rt::Noise::default();
        let ir: Vec<f32> = (0..700).map(|i| n.next() * (-(i as f32) / 200.0).exp()).collect();
        let x: Vec<f32> = (0..3000).map(|_| n.next()).collect();
        let h = Impulse::new(std::slice::from_ref(&ir));
        let mut c = Convolver::new(1024);
        for i in 0..x.len() {
            let want: f32 = (0..ir.len().min(i + 1)).map(|k| ir[k] * x[i - k]).sum();
            let got = c.next(x[i], &h, 1);
            assert!((want - got).abs() < 1e-3, "{i}: {want} {got}");
        }
    }
}
