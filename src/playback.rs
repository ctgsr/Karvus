//! Realtime playback through cpal: plays a buffer region at any rate (for keyboard
//! auditioning), with loop support and an optional reference tone for tuning by ear.

use crate::audio::AudioBuf;
use crate::dsp::resample::{read, Interp};
use anyhow::Result;
use parking_lot::Mutex;
use std::sync::Arc;

pub struct PlayState {
    pub buf: Option<Arc<AudioBuf>>,
    /// A second sound played along with it, to compare the two (`Player::play_pair`).
    pub other: Option<Arc<AudioBuf>>,
    /// How loud each of the two is, and is right now (it glides there).
    pub gains: [f32; 2],
    gains_now: [f32; 2],
    pub pos: f64,
    pub start: usize,
    pub end: usize,
    pub looping: bool,
    pub playing: bool,
    /// Pitch/speed ratio (1.0 = original).
    pub rate: f64,
    pub volume: f32,
    pub interp: Interp,
    /// Reference sine tone in Hz (None = off).
    pub tone: Option<f64>,
    tone_phase: f64,
    pub tone_volume: f32,
    /// Peak meter, decays in the UI.
    pub meter: [f32; 2],
}

impl Default for PlayState {
    fn default() -> Self {
        Self {
            buf: None, other: None, gains: [1.0, 0.0], gains_now: [1.0, 0.0], pos: 0.0, start: 0, end: 0, looping: false, playing: false, rate: 1.0, volume: 0.9,
            interp: Interp::Cubic, tone: None, tone_phase: 0.0, tone_volume: 0.15, meter: [0.0; 2],
        }
    }
}

pub struct Player {
    _stream: crate::audio_dev::Stream,
    pub state: Arc<Mutex<PlayState>>,
    pub device_rate: u32,
    pub device_name: String,
}

impl Player {
    pub fn new() -> Result<Self> {
        let out = crate::audio_dev::open_output(&crate::settings::get().audio, None)?;
        let (device_name, device_rate) = (out.name.clone(), out.rate);
        let state = Arc::new(Mutex::new(PlayState::default()));
        let stream = out.start("audio stream", callback(state.clone(), device_rate))?;
        Ok(Self { _stream: stream, state, device_rate, device_name })
    }

    pub fn play(&self, buf: Arc<AudioBuf>, start: usize, end: usize, rate: f64, looping: bool) {
        let mut s = self.state.lock();
        let end = end.min(buf.len());
        s.start = start.min(end);
        s.end = end;
        s.pos = s.start as f64;
        s.buf = Some(buf);
        s.other = None;
        (s.gains, s.gains_now) = ([1.0, 0.0], [1.0, 0.0]);
        s.rate = rate;
        s.looping = looping;
        s.playing = end > start;
    }

    /// Play two sounds of one length together, from `pos`, each at its gain (`PlayState::gains`
    /// changes them while they play).
    pub fn play_pair(&self, a: Arc<AudioBuf>, b: Arc<AudioBuf>, gains: [f32; 2], pos: f64, looping: bool) {
        let len = a.len().min(b.len());
        self.play(a, 0, len, 1.0, looping);
        let mut s = self.state.lock();
        s.other = Some(b);
        s.pos = if pos < len as f64 { pos.max(0.0) } else { 0.0 };
        (s.gains, s.gains_now) = (gains, gains);
    }

    pub fn stop(&self) {
        self.state.lock().playing = false;
    }

    pub fn position(&self) -> Option<usize> {
        let s = self.state.lock();
        if s.playing { Some(s.pos as usize) } else { None }
    }
}

fn callback(state: Arc<Mutex<PlayState>>, rate: u32) -> impl FnMut(&mut [f32], usize) + Send + 'static {
    let dev_sr = rate as f64;
    move |data: &mut [f32], channels: usize| {
        let mut s = state.lock();
        let mut peak = [0.0f32; 2];
        // 12 ms to get two thirds of the way to a new gain
        let glide = 1.0 - (-1.0 / (0.012 * dev_sr)).exp() as f32;
        for frame in data.chunks_mut(channels) {
            let mut lr = [0.0f32; 2];
            if s.playing {
                if let Some(buf) = s.buf.clone() {
                    let step = s.rate * buf.sample_rate as f64 / dev_sr;
                    for (c, out) in lr.iter_mut().enumerate() {
                        let ch = &buf.channels[c.min(buf.num_channels() - 1)];
                        *out = read(ch, s.pos, s.interp, step) * s.volume;
                    }
                    if let Some(b) = s.other.clone().filter(|b| b.num_channels() > 0) {
                        for i in 0..2 {
                            s.gains_now[i] += (s.gains[i] - s.gains_now[i]) * glide;
                        }
                        for (c, out) in lr.iter_mut().enumerate() {
                            let v = read(&b.channels[c.min(b.num_channels() - 1)], s.pos, s.interp, step) * s.volume;
                            *out = *out * s.gains_now[0] + v * s.gains_now[1];
                        }
                    }
                    s.pos += step;
                    if s.pos >= s.end as f64 {
                        if s.looping && s.end > s.start {
                            s.pos = s.start as f64 + (s.pos - s.end as f64) % (s.end - s.start) as f64;
                        } else {
                            s.playing = false;
                        }
                    }
                }
            }
            if let Some(f) = s.tone {
                let v = (s.tone_phase * std::f64::consts::TAU).sin() as f32 * s.tone_volume;
                s.tone_phase = (s.tone_phase + f / dev_sr).fract();
                lr[0] += v;
                lr[1] += v;
            }
            peak[0] = peak[0].max(lr[0].abs());
            peak[1] = peak[1].max(lr[1].abs());
            for (c, o) in frame.iter_mut().enumerate() {
                *o = lr[c.min(1)].clamp(-1.0, 1.0);
            }
        }
        s.meter[0] = s.meter[0].max(peak[0]);
        s.meter[1] = s.meter[1].max(peak[1]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two sounds at once, one fading into the other without a jump.
    #[test]
    fn a_pair_crossfades() {
        let flat = |v: f32| Arc::new(AudioBuf::from_channels(vec![vec![v; 48000]], 48000));
        let state = Arc::new(Mutex::new(PlayState { buf: Some(flat(0.5)), other: Some(flat(-0.5)), end: 48000, playing: true, volume: 1.0, ..Default::default() }));
        let mut cb = callback(state.clone(), 48000);
        let mut out = vec![0f32; 4800];
        cb(&mut out, 2);
        assert!((out[4000] - 0.5).abs() < 1e-3, "{}", out[4000]);
        state.lock().gains = [0.0, 1.0];
        let mut later = vec![0f32; 9600];
        cb(&mut later, 2);
        assert!((later[0] - 0.5).abs() < 0.01 && (later[9000] + 0.5).abs() < 0.01, "{} {}", later[0], later[9000]);
        assert!(later.chunks(2).zip(later.chunks(2).skip(1)).all(|(a, b)| (a[0] - b[0]).abs() < 0.01));
    }
}
