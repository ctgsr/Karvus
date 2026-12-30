//! Signalsmith Stretch (Geraint Luff, MIT; `third_party/signalsmith-stretch`): shifts the pitch
//! of anything while it plays.

use crate::audio::AudioBuf;
use std::ffi::c_void;

unsafe extern "C" {
    fn karvus_ss_new(channels: i32, rate: f32, quick: i32) -> *mut c_void;
    fn karvus_ss_free(s: *mut c_void);
    fn karvus_ss_latency_in(s: *mut c_void) -> i32;
    fn karvus_ss_latency_out(s: *mut c_void) -> i32;
    fn karvus_ss_seek(s: *mut c_void, input: *const *const f32, frames: i32, rate: f64);
    fn karvus_ss_latency(s: *mut c_void) -> i32;
    fn karvus_ss_set(s: *mut c_void, ratio: f32, tonality: f32, formant: f32, keep: i32);
    fn karvus_ss_process(s: *mut c_void, input: *const *const f32, frames_in: i32, output: *const *mut f32, frames_out: i32);
}

/// A stereo shifter for sound that comes in blocks.
pub struct Shifter {
    s: *mut c_void,
    rate: f32,
}

// SAFETY: it holds nothing of the thread that made it
unsafe impl Send for Shifter {}

impl Shifter {
    /// `quick`: half the delay, and a rougher sound. Allocates. None when there is no memory.
    pub fn new(rate: f32, quick: bool) -> Option<Self> {
        // (its buffers go by the rate, which a file can claim to be anything; this takes NaN too)
        let rate = rate.max(8000.0).min(192_000.0);
        // SAFETY: plain values
        let s = unsafe { karvus_ss_new(2, rate, quick as i32) };
        (!s.is_null()).then_some(Self { s, rate })
    }
    pub fn latency(&self) -> usize {
        // SAFETY: `s` lives as long as this
        unsafe { karvus_ss_latency(self.s) }.max(0) as usize
    }
    /// `tonality` (Hz): above it highs move by less than the ratio, 0 for none. `formant`: a
    /// factor for them; with `keep` they don't move along with the pitch.
    pub fn set(&mut self, ratio: f32, tonality: f32, formant: f32, keep: bool) {
        // SAFETY: as above
        unsafe { karvus_ss_set(self.s, ratio.clamp(0.05, 20.0), (tonality / self.rate).clamp(0.0, 0.5), formant.clamp(0.1, 10.0), keep as i32) }
    }
    /// As many samples out as in.
    pub fn process(&mut self, input: [&[f32]; 2], output: [&mut [f32]; 2]) {
        let n = input[0].len().min(input[1].len()).min(output[0].len()).min(output[1].len());
        let i = [input[0].as_ptr(), input[1].as_ptr()];
        let [l, r] = output;
        let o = [l.as_mut_ptr(), r.as_mut_ptr()];
        // SAFETY: two channels each of at least `n` samples, not kept
        unsafe { karvus_ss_process(self.s, i.as_ptr(), n as i32, o.as_ptr(), n as i32) }
    }
}

impl Drop for Shifter {
    fn drop(&mut self) {
        // SAFETY: made by `karvus_ss_new`, freed once
        unsafe { karvus_ss_free(self.s) }
    }
}

/// How a whole sound is shifted besides its pitch.
#[derive(Clone, Copy, Debug, Default)]
pub struct Formants {
    /// They stay while the pitch moves.
    pub keep: bool,
    /// Moved by this factor (0: 1).
    pub by: f32,
}

/// Highs above this move by less, so that a sound shifted up isn't shrill (Hz).
const TONALITY: f32 = 8000.0;
/// Samples between two values of a pitch curve.
const STEP: usize = 256;

/// `stretch` times as long, at a pitch of `ratio_at` a place in it.
pub fn process(buf: &AudioBuf, stretch: f64, ratio_at: &(dyn Fn(usize) -> f64 + Sync), f: Formants) -> AudioBuf {
    let (n, c) = (buf.len(), buf.num_channels());
    let mut out = AudioBuf::new(c, if n == 0 { 0 } else { ((n as f64 * stretch).round() as usize).max(1) }, buf.sample_rate);
    let m = out.len();
    if n == 0 {
        return out;
    }
    let rate = buf.sample_rate as f32;
    let by = if f.by > 0.0 { f.by } else { 1.0 };
    // two channels at a time (a pair keeps its place in the middle)
    for k in (0..c).step_by(2) {
        let Some(mut s) = Shifter::new(rate, false) else { return out };
        // SAFETY: `s.s` lives as long as `s`
        let (ahead, behind) = unsafe { (karvus_ss_latency_in(s.s).max(0) as usize, karvus_ss_latency_out(s.s).max(0) as usize) };
        let second = (k + 1).min(c - 1);
        let mut block = [vec![0.0f32; 0], vec![0.0f32; 0]];
        let mut wet = [vec![0.0f32; STEP], vec![0.0f32; STEP]];
        // what is heard at an output place comes from `behind` later; its input reaches `ahead` further
        let total = m + behind;
        let mut fed = 0usize;
        // (the first part of the sound goes in at once, so that it is ready when the output starts)
        let mut done = 0usize;
        let place = |t: usize| (t as f64 / stretch).round() as usize + ahead;
        let read = |ch: usize, i: usize| buf.channels[ch].get(i).copied().unwrap_or(0.0);
        for (ch, b) in [k, second].into_iter().zip(&mut block) {
            b.extend((0..ahead).map(|i| read(ch, i)));
        }
        fed += ahead;
        s.set(ratio_at(0) as f32, TONALITY, by, f.keep);
        // SAFETY: two channels of `ahead` samples, not kept
        unsafe { karvus_ss_seek(s.s, [block[0].as_ptr(), block[1].as_ptr()].as_ptr(), ahead as i32, 1.0 / stretch) };
        while done < total {
            let len = STEP.min(total - done);
            let to = place(done + len);
            for (ch, b) in [k, second].into_iter().zip(&mut block) {
                b.clear();
                b.extend((fed..to).map(|i| read(ch, i)));
            }
            fed = to;
            s.set(ratio_at((((done + len / 2) as f64 / stretch) as usize).min(n - 1)) as f32, TONALITY, by, f.keep);
            let i = [block[0].as_ptr(), block[1].as_ptr()];
            let o = [wet[0].as_mut_ptr(), wet[1].as_mut_ptr()];
            // SAFETY: as long as said, not kept
            unsafe { karvus_ss_process(s.s, i.as_ptr(), block[0].len() as i32, o.as_ptr(), len as i32) };
            for (ch, w) in [k, second].into_iter().zip(&wet) {
                for (i, v) in w[..len].iter().enumerate() {
                    if let Some(at) = (done + i).checked_sub(behind) {
                        out.channels[ch][at] = if v.is_finite() { *v } else { 0.0 };
                    }
                }
            }
            done += len;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use crate::dsp::engine_tests::check;

    #[test]
    fn signalsmith_shifts_and_stretches() {
        check(&|b, s, r| super::process(b, s, r, Default::default()), 25.0);
    }
}
