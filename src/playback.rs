//! Realtime playback through cpal: plays a buffer region at any rate (for keyboard
//! auditioning), with loop support and an optional reference tone for tuning by ear.

use crate::audio::AudioBuf;
use crate::dsp::resample::{read, Interp};
use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};
use parking_lot::Mutex;
use std::sync::Arc;

pub struct PlayState {
    pub buf: Option<Arc<AudioBuf>>,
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
            buf: None, pos: 0.0, start: 0, end: 0, looping: false, playing: false, rate: 1.0, volume: 0.9,
            interp: Interp::Cubic, tone: None, tone_phase: 0.0, tone_volume: 0.15, meter: [0.0; 2],
        }
    }
}

pub struct Player {
    _stream: cpal::Stream,
    pub state: Arc<Mutex<PlayState>>,
    pub device_rate: u32,
    pub device_name: String,
}

impl Player {
    pub fn new() -> Result<Self> {
        let host = cpal::default_host();
        let device = host.default_output_device().ok_or_else(|| anyhow!("no audio output device"))?;
        let device_name = device.description().map(|d| d.name().to_string()).or_else(|_| device.id().map(|d| d.to_string())).unwrap_or_else(|_| "default".into());
        let config = device.default_output_config()?;
        let state = Arc::new(Mutex::new(PlayState::default()));
        let fmt = config.sample_format();
        let cfg: cpal::StreamConfig = config.into();
        let device_rate = cfg.sample_rate as u32;
        let stream = match fmt {
            cpal::SampleFormat::F32 => build::<f32>(&device, cfg, state.clone())?,
            cpal::SampleFormat::I16 => build::<i16>(&device, cfg, state.clone())?,
            cpal::SampleFormat::I32 => build::<i32>(&device, cfg, state.clone())?,
            cpal::SampleFormat::U16 => build::<u16>(&device, cfg, state.clone())?,
            cpal::SampleFormat::F64 => build::<f64>(&device, cfg, state.clone())?,
            other => return Err(anyhow!("unsupported output sample format {other}")),
        };
        stream.play()?;
        Ok(Self { _stream: stream, state, device_rate, device_name })
    }

    pub fn play(&self, buf: Arc<AudioBuf>, start: usize, end: usize, rate: f64, looping: bool) {
        let mut s = self.state.lock();
        let end = end.min(buf.len());
        s.start = start.min(end);
        s.end = end;
        s.pos = s.start as f64;
        s.buf = Some(buf);
        s.rate = rate;
        s.looping = looping;
        s.playing = end > start;
    }

    pub fn stop(&self) {
        self.state.lock().playing = false;
    }

    pub fn position(&self) -> Option<usize> {
        let s = self.state.lock();
        if s.playing { Some(s.pos as usize) } else { None }
    }
}

fn build<T>(device: &cpal::Device, cfg: cpal::StreamConfig, state: Arc<Mutex<PlayState>>) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = cfg.channels as usize;
    let dev_sr = cfg.sample_rate as f64;
    let stream = device.build_output_stream(
        cfg,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            let mut s = state.lock();
            let mut peak = [0.0f32; 2];
            for frame in data.chunks_mut(channels) {
                let mut lr = [0.0f32; 2];
                if s.playing {
                    if let Some(buf) = s.buf.clone() {
                        let step = s.rate * buf.sample_rate as f64 / dev_sr;
                        for (c, out) in lr.iter_mut().enumerate() {
                            let ch = &buf.channels[c.min(buf.num_channels() - 1)];
                            *out = read(ch, s.pos, s.interp, step) * s.volume;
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
                    *o = T::from_sample(lr[c.min(1)].clamp(-1.0, 1.0));
                }
            }
            s.meter[0] = s.meter[0].max(peak[0]);
            s.meter[1] = s.meter[1].max(peak[1]);
        },
        |e| eprintln!("audio stream error: {e}"),
        None,
    )?;
    Ok(stream)
}
