//! Sound taken apart into overlapping frames, changed as a spectrum and put together again.

use super::super::fft::{hann, Fft, C32};
use super::DelayLine;

/// Stereo frames of a fixed size. The output is `latency()` samples behind the input.
#[derive(Default)]
pub struct Stft {
    fft: Option<Fft>,
    n: usize,
    win: Vec<f32>,
    hist: [Vec<f32>; 2],
    h: usize,
    ola: [Vec<f32>; 2],
    r: usize,
    count: f32,
    frame: Vec<f32>,
    time: Vec<f32>,
    spec: [Vec<C32>; 2],
    /// The input, for the dry part of a mix.
    dry: [DelayLine; 2],
}

impl Stft {
    /// Frames of `n` samples (a power of two). Allocates: call from `reset`.
    pub fn resize(&mut self, n: usize) {
        let fft = Fft::new(n);
        let bins = fft.bins();
        *self = Self {
            fft: Some(fft),
            n,
            win: hann(n),
            hist: [vec![0.0; n], vec![0.0; n]],
            ola: [vec![0.0; 2 * n], vec![0.0; 2 * n]],
            frame: vec![0.0; n],
            time: vec![0.0; n],
            spec: [vec![C32::default(); bins], vec![C32::default(); bins]],
            ..Default::default()
        };
        for d in self.dry.iter_mut() {
            d.resize(n + 4);
        }
    }
    /// The size of a frame of about `ms` at this rate.
    pub fn size_for(sr: f32, ms: f32) -> usize {
        ((sr * ms * 0.001) as usize).next_power_of_two().max(256)
    }
    pub fn size(&self) -> usize {
        self.n
    }
    pub fn bins(&self) -> usize {
        self.n / 2 + 1
    }
    pub fn latency(&self) -> usize {
        self.n.saturating_sub(1)
    }
    /// The input as late as the output.
    #[inline]
    pub fn dry(&self) -> [f32; 2] {
        [self.dry[0].read(self.n as f32), self.dry[1].read(self.n as f32)]
    }
    /// One sample in and out. A frame comes every `hop` samples (n / 4 gives back what went in);
    /// `edit` changes its two spectra. `centred`: the frames are pulses made without a phase,
    /// which belong in the middle.
    #[inline]
    pub fn next(&mut self, x: [f32; 2], hop: f32, centred: bool, mut edit: impl FnMut(&mut [Vec<C32>; 2])) -> [f32; 2] {
        let n = self.n;
        let Some(fft) = self.fft.as_mut() else { return x };
        for c in 0..2 {
            self.hist[c][self.h] = x[c];
            self.dry[c].write(x[c]);
        }
        self.h = (self.h + 1) % n;
        self.count += 1.0;
        if self.count >= hop {
            self.count -= hop;
            for c in 0..2 {
                let (new, old) = self.hist[c].split_at(self.h);
                for ((f, x), w) in self.frame.iter_mut().zip(old.iter().chain(new)).zip(&self.win) {
                    *f = x * w;
                }
                fft.forward(&self.frame, &mut self.spec[c]);
            }
            edit(&mut self.spec);
            // Hann² frames at this hop sum to about 3n / (8 hop)
            let norm = hop / (0.375 * n as f32);
            let len = 2 * n;
            for c in 0..2 {
                fft.inverse(&mut self.spec[c], &mut self.time);
                let from = if centred { n / 2 } else { 0 };
                for k in 0..n {
                    let v = self.time[(k + from) % n] * self.win[k] * norm;
                    self.ola[c][(self.r + k) % len] += v;
                }
            }
        }
        let mut y = [0.0; 2];
        for c in 0..2 {
            y[c] = std::mem::take(&mut self.ola[c][self.r]);
        }
        self.r = (self.r + 1) % (2 * n);
        y
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn untouched_frames_give_back_the_sound() {
        let mut s = Stft::default();
        s.resize(1024);
        let mut noise = super::super::Noise(77);
        let x: Vec<f32> = (0..8192).map(|_| noise.next() * 0.5).collect();
        let y: Vec<f32> = x.iter().map(|v| s.next([*v, -*v], 256.0, false, |_| {})[0]).collect();
        let late = s.latency();
        let off = (2048..7000).map(|i| (y[i + late] - x[i]).abs()).fold(0.0, f32::max);
        assert!(off < 1e-4, "{off}");
    }
}
