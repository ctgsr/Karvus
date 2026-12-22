//! What the song sounds like, for effects that draw it (spectrum, waveform, radio waves).

use crate::audio::AudioBuf;
use std::collections::HashMap;
use std::sync::Arc;

/// Finished sound from the song's start.
#[derive(Clone, Debug, Default)]
pub struct SongSound {
    pub song: Option<Arc<AudioBuf>>,
    /// Tracks of the song by themselves.
    pub tracks: HashMap<u64, Arc<AudioBuf>>,
}

impl SongSound {
    /// `frames` stereo samples from `start` seconds of what `id` names (`fxlib::SONG`).
    pub fn part(&self, id: u64, start: f64, frames: usize, rate: u32) -> Option<Vec<f32>> {
        let n = id.checked_sub(super::fxlib::SONG)?;
        let buf = if n == 1 { self.song.as_ref()? } else { self.tracks.get(&(n - 1))? };
        let (l, r) = (buf.channels.first()?, buf.channels.last()?);
        let step = buf.sample_rate as f64 / rate.max(1) as f64;
        let mut out = Vec::with_capacity(frames * 2);
        for i in 0..frames {
            let at = start * buf.sample_rate as f64 + i as f64 * step;
            let k = at.floor();
            let a = (at - k) as f32;
            let v = |c: &[f32]| {
                let p = |x: f64| if x >= 0.0 { c.get(x as usize).copied().unwrap_or(0.0) } else { 0.0 };
                p(k) + (p(k + 1.0) - p(k)) * a
            };
            out.extend([v(l), v(r)]);
        }
        Some(out)
    }
}
