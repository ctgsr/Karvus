//! Audio devices: which backend (ALSA, JACK, WASAPI…), output and input device, sample rate
//! and buffer size, as chosen in Settings. The DAW engine and the sample editor's player
//! open their streams through `open_output`.

use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait};
use serde::{Deserialize, Serialize};

/// The Settings' audio choices. Empty names and zeros mean "the system default".
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioSettings {
    /// Backend name as `cpal::HostId::name` gives it ("ALSA", "JACK", "WASAPI"…).
    pub host: String,
    pub output: String,
    pub input: String,
    /// Hz (0: the device's default).
    pub sample_rate: u32,
    /// Frames per callback (0: the device's default).
    pub buffer: u32,
}

/// Sample rates offered in Settings.
pub const RATES: [u32; 6] = [44100, 48000, 88200, 96000, 176400, 192000];
/// Buffer sizes offered in Settings.
pub const BUFFERS: [u32; 8] = [64, 128, 256, 512, 1024, 2048, 4096, 8192];

/// The backends this build can use.
pub fn hosts() -> Vec<String> {
    cpal::available_hosts().iter().map(|h| h.name().to_string()).collect()
}

fn host(name: &str) -> cpal::Host {
    cpal::available_hosts().into_iter().find(|h| h.name() == name).and_then(|h| cpal::host_from_id(h).ok()).unwrap_or_else(cpal::default_host)
}

pub fn device_name(d: &cpal::Device) -> String {
    d.description().map(|d| d.name().to_string()).or_else(|_| d.id().map(|d| d.to_string())).unwrap_or_else(|_| "default".into())
}

/// Output device names of a backend.
pub fn outputs(host_name: &str) -> Vec<String> {
    host(host_name).output_devices().map(|ds| ds.map(|d| device_name(&d)).collect()).unwrap_or_default()
}

/// Input device names of a backend.
pub fn inputs(host_name: &str) -> Vec<String> {
    host(host_name).input_devices().map(|ds| ds.map(|d| device_name(&d)).collect()).unwrap_or_default()
}

/// An output stream's device and configuration.
pub struct Output {
    pub device: cpal::Device,
    pub config: cpal::StreamConfig,
    pub format: cpal::SampleFormat,
    pub name: String,
    pub host: String,
}

/// The output device and configuration from `s`. `rate` asks for a sample rate (else the
/// setting's, else the device's default); an unsupported one falls back to the default.
pub fn open_output(s: &AudioSettings, rate: Option<u32>) -> Result<Output> {
    let h = host(&s.host);
    let device = if s.output.is_empty() { None } else { h.output_devices().ok().and_then(|mut ds| ds.find(|d| device_name(d) == s.output)) };
    let device = device.or_else(|| h.default_output_device()).ok_or_else(|| anyhow!("no audio output device"))?;
    let default = device.default_output_config()?;
    let want = rate.or((s.sample_rate > 0).then_some(s.sample_rate));
    let supported = match want {
        Some(r) if r != default.sample_rate() => device
            .supported_output_configs()
            .ok()
            .and_then(|mut cs| cs.find(|c| c.sample_format() == default.sample_format() && c.channels() >= 2 && c.min_sample_rate() <= r && c.max_sample_rate() >= r))
            .map(|c| c.with_sample_rate(r))
            .unwrap_or(default),
        _ => default,
    };
    let format = supported.sample_format();
    let range = *supported.buffer_size();
    let mut config: cpal::StreamConfig = supported.into();
    if s.buffer > 0 {
        let ok = match range {
            cpal::SupportedBufferSize::Range { min, max } => s.buffer >= min && s.buffer <= max,
            cpal::SupportedBufferSize::Unknown => true,
        };
        if ok {
            config.buffer_size = cpal::BufferSize::Fixed(s.buffer);
        }
    }
    Ok(Output { name: device_name(&device), host: h.id().name().to_string(), device, config, format })
}

/// The input device from `s` (None: no input).
pub fn open_input(s: &AudioSettings) -> Option<(cpal::Device, cpal::SupportedStreamConfig)> {
    let h = host(&s.host);
    let device = if s.input.is_empty() { h.default_input_device() } else { h.input_devices().ok().and_then(|mut ds| ds.find(|d| device_name(d) == s.input)) }?;
    let cfg = device.default_input_config().ok()?;
    Some((device, cfg))
}
