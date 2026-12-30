//! Bungee (third_party/bungee): quick stretching and shifting of whole sounds.

use crate::audio::AudioBuf;

unsafe extern "C" {
    #[allow(clippy::too_many_arguments)]
    fn karvus_bungee(input: *const f32, channels: i32, rate: i32, frames: i32, out: *mut f32, frames_out: i32, speed: f64, ratios: *const f32, count: i32, step: i32) -> i32;
}

/// Input samples between two values of a pitch curve.
const STEP: usize = 256;

/// `stretch` times as long, at a pitch of `ratio_at` a place in it.
pub fn process(buf: &AudioBuf, stretch: f64, ratio_at: &(dyn Fn(usize) -> f64 + Sync)) -> AudioBuf {
    let (n, c) = (buf.len(), buf.num_channels());
    let m = ((n as f64 * stretch).round() as usize).max(1);
    // (it keeps some four octaves, and counts in 32 bits)
    let fits = |v: usize| v.checked_mul(c).is_some_and(|v| v < i32::MAX as usize);
    if n == 0 || c == 0 || !fits(n) || !fits(m) {
        return AudioBuf::new(c, if n == 0 { 0 } else { m }, buf.sample_rate);
    }
    let flat: Vec<f32> = buf.channels.iter().flat_map(|c| c.iter().copied()).collect();
    let ratios: Vec<f32> = (0..n.div_ceil(STEP) + 1).map(|i| ratio_at((i * STEP).min(n - 1)).clamp(1.0 / 16.0, 16.0) as f32).collect();
    let mut out = vec![0.0f32; m * c];
    // (its tables and grains go by the rate, which a file can claim to be anything)
    let rate = buf.sample_rate.clamp(8000, 192_000);
    // SAFETY: the lengths are those of the slices; nothing is kept
    unsafe { karvus_bungee(flat.as_ptr(), c as i32, rate as i32, n as i32, out.as_mut_ptr(), m as i32, n as f64 / m as f64, ratios.as_ptr(), ratios.len() as i32, STEP as i32) };
    AudioBuf { channels: out.chunks(m).map(|c| c.iter().map(|v| if v.is_finite() { *v } else { 0.0 }).collect()).collect(), sample_rate: buf.sample_rate }
}

#[cfg(test)]
mod tests {
    use crate::dsp::engine_tests::check;

    #[test]
    fn bungee_shifts_and_stretches() {
        check(&|b, s, r| super::process(b, s, r), 15.0);
    }
}
