//! Audio devices: which backend (ALSA, JACK, WASAPI…), output and input device, sample rate
//! and buffer size, as chosen in Settings. The DAW engine and the sample editor's player
//! open their streams through `open_output`.

use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};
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

/// The backend that talks to a sound card's own driver (Windows). Its rules differ: one
/// driver at a time for the whole program, inputs and outputs together, one sample rate.
pub const ASIO: &str = "ASIO";

/// The ASIO driver in use, in its own process (`asio_host`). The engine, the editor's player
/// and recording share it.
#[cfg(all(windows, feature = "asio"))]
static ASIO_OPEN: parking_lot::Mutex<Option<std::sync::Arc<crate::asio_host::Driver>>> = parking_lot::Mutex::new(None);

/// ASIO drivers installed, without loading them.
fn asio_drivers() -> Vec<String> {
    #[cfg(all(windows, feature = "asio"))]
    return asio_sys::Asio::new().driver_names();
    #[cfg(not(all(windows, feature = "asio")))]
    Vec::new()
}

/// Open the settings window of the ASIO driver in use.
pub fn asio_panel() -> Result<()> {
    #[cfg(all(windows, feature = "asio"))]
    return ASIO_OPEN.lock().as_ref().ok_or_else(|| anyhow!("no ASIO driver is open"))?.panel();
    #[cfg(not(all(windows, feature = "asio")))]
    Err(anyhow!("this build has no ASIO"))
}

/// The ASIO driver from `s`: the one in use, or a new helper with the one chosen.
#[cfg(all(windows, feature = "asio"))]
fn asio_driver(s: &AudioSettings, rate: Option<u32>) -> Result<std::sync::Arc<crate::asio_host::Driver>> {
    let mut open = ASIO_OPEN.lock();
    if let Some(d) = open.as_ref().filter(|d| d.alive()) {
        if s.output.is_empty() || d.name == s.output {
            return Ok(d.clone());
        }
        return Err(anyhow!("{} is in use: only one ASIO driver can be open at a time", d.name));
    }
    *open = None;
    let d = crate::asio_host::open(s, rate.or((s.sample_rate > 0).then_some(s.sample_rate)))?;
    *open = Some(d.clone());
    Ok(d)
}

/// Load the ASIO driver chosen (else the first that works) into this process, which must be
/// the helper: a driver can crash whoever loads it.
#[cfg(all(windows, feature = "asio"))]
pub fn asio_configure(s: &AudioSettings, rate: Option<u32>) -> Result<(cpal::Device, cpal::StreamConfig, cpal::SampleFormat)> {
    // cpal loads each driver it lists: list this one alone
    asio_sys::set_only((!s.output.is_empty()).then_some(s.output.as_str()));
    let d = host(ASIO).output_devices().ok().and_then(|mut ds| ds.next());
    asio_sys::set_only(None);
    let d = match d {
        Some(d) => d,
        None if s.output.is_empty() => return Err(anyhow!("no ASIO driver could be opened")),
        None => return Err(anyhow!("the ASIO driver {} could not be opened: is its device connected, and not in use by another program?", s.output)),
    };
    let (mut config, format) = configure(&d, s, rate)?;
    // the first pair: others are the sound card's other sockets
    config.channels = config.channels.min(2);
    Ok((d, config, format))
}

/// Record the first inputs of the helper's driver at the rate it plays at.
#[cfg(all(windows, feature = "asio"))]
pub fn asio_record(d: &cpal::Device, rate: u32, f: impl FnMut(&[f32], usize) + Send + 'static, err: impl FnMut(cpal::Error) + Send + 'static) -> Result<cpal::Stream> {
    let c = d.default_input_config()?;
    let cfg = cpal::SupportedStreamConfig::new(c.channels().min(2), rate, *c.buffer_size(), c.sample_format());
    record_on(d, cfg.into(), c.sample_format(), f, err)
}

/// All streams are closed: the next one may use another device.
pub fn closed() {
    #[cfg(all(windows, feature = "asio"))]
    {
        // (closing takes a moment: not under the lock)
        let d = ASIO_OPEN.lock().take();
        drop(d);
    }
}

/// Crashes of ASIO drivers: one that keeps crashing isn't opened again by itself.
#[derive(Default)]
pub struct Crashes {
    at: Vec<std::time::Instant>,
    stop: bool,
}

#[cfg_attr(not(all(windows, feature = "asio")), allow(dead_code))]
impl Crashes {
    const MOST: usize = 3;
    const WITHIN: std::time::Duration = std::time::Duration::from_secs(60);

    pub fn add(&mut self, now: std::time::Instant) {
        self.at.retain(|t| now.saturating_duration_since(*t) < Self::WITHIN);
        self.at.push(now);
        self.stop |= self.at.len() >= Self::MOST;
    }

    pub fn stop(&mut self) {
        self.stop = true;
    }

    pub fn stopped(&self) -> bool {
        self.stop
    }
}

static CRASHES: parking_lot::Mutex<Crashes> = parking_lot::Mutex::new(Crashes { at: Vec::new(), stop: false });

#[cfg(all(windows, feature = "asio"))]
pub fn crashes() -> parking_lot::MutexGuard<'static, Crashes> {
    CRASHES.lock()
}

/// The user wants the devices opened: also a driver that crashed too often.
pub fn try_again() {
    *CRASHES.lock() = Crashes::default();
}

static LOST: parking_lot::Mutex<Option<String>> = parking_lot::Mutex::new(None);
static NOTE: parking_lot::Mutex<Option<String>> = parking_lot::Mutex::new(None);
static WAKE: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();

/// What to call when there is something to take (`take_lost`, `take_note`).
pub fn set_waker(f: Box<dyn Fn() + Send + Sync>) {
    let _ = WAKE.set(f);
}

/// The streams have to be opened again, and why: the ASIO driver was given other settings in
/// its own window, or crashed. Until then they are silent.
#[cfg_attr(not(all(windows, feature = "asio")), allow(dead_code))]
pub fn lost(why: String) {
    *LOST.lock() = Some(why);
    if let Some(w) = WAKE.get() {
        w();
    }
}

/// Something to show in the status line.
#[cfg_attr(not(all(windows, feature = "asio")), allow(dead_code))]
pub fn note(text: String) {
    *NOTE.lock() = Some(text);
    if let Some(w) = WAKE.get() {
        w();
    }
}

/// Why the streams have to be opened again, if they do (once).
pub fn take_lost() -> Option<String> {
    LOST.lock().take()
}

pub fn take_note() -> Option<String> {
    NOTE.lock().take()
}

/// An open stream: it runs until this is dropped.
pub enum Stream {
    Cpal { _s: cpal::Stream },
    #[cfg(all(windows, feature = "asio"))]
    Asio { _s: crate::asio_host::Stream },
}

enum Dev {
    Cpal(cpal::Device, cpal::StreamConfig, cpal::SampleFormat),
    #[cfg(all(windows, feature = "asio"))]
    Asio(std::sync::Arc<crate::asio_host::Driver>),
}

/// Play what `f` puts into its buffer (interleaved, of that many channels; what was in it is
/// left over from before) on `d`, in whatever sample format it takes.
pub fn play_on(d: &cpal::Device, cfg: cpal::StreamConfig, format: cpal::SampleFormat, f: impl FnMut(&mut [f32], usize) + Send + 'static, err: impl FnMut(cpal::Error) + Send + 'static) -> Result<cpal::Stream> {
    fn build<T: SizedSample + FromSample<f32>>(d: &cpal::Device, cfg: cpal::StreamConfig, mut f: impl FnMut(&mut [f32], usize) + Send + 'static, err: impl FnMut(cpal::Error) + Send + 'static) -> Result<cpal::Stream> {
        let ch = (cfg.channels as usize).max(1);
        let mut buf = vec![0.0f32; 8192 * ch];
        Ok(d.build_output_stream(
            cfg,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                if buf.len() < data.len() {
                    buf.resize(data.len(), 0.0);
                }
                let b = &mut buf[..data.len()];
                f(b, ch);
                data.iter_mut().zip(b).for_each(|(o, v)| *o = T::from_sample(*v));
            },
            err,
            None,
        )?)
    }
    let s = match format {
        cpal::SampleFormat::F32 => build::<f32>(d, cfg, f, err)?,
        cpal::SampleFormat::I16 => build::<i16>(d, cfg, f, err)?,
        cpal::SampleFormat::U16 => build::<u16>(d, cfg, f, err)?,
        cpal::SampleFormat::I24 => build::<cpal::I24>(d, cfg, f, err)?,
        cpal::SampleFormat::I32 => build::<i32>(d, cfg, f, err)?,
        cpal::SampleFormat::F64 => build::<f64>(d, cfg, f, err)?,
        other => return Err(anyhow!("unsupported output sample format {other}")),
    };
    s.play()?;
    Ok(s)
}

/// Give what `d` records to `f` (interleaved, of that many channels).
pub fn record_on(d: &cpal::Device, cfg: cpal::StreamConfig, format: cpal::SampleFormat, f: impl FnMut(&[f32], usize) + Send + 'static, err: impl FnMut(cpal::Error) + Send + 'static) -> Result<cpal::Stream> {
    fn build<T: SizedSample>(d: &cpal::Device, cfg: cpal::StreamConfig, mut f: impl FnMut(&[f32], usize) + Send + 'static, err: impl FnMut(cpal::Error) + Send + 'static) -> Result<cpal::Stream>
    where
        f32: FromSample<T>,
    {
        let ch = (cfg.channels as usize).max(1);
        let mut buf = Vec::with_capacity(8192 * ch);
        Ok(d.build_input_stream(
            cfg,
            move |data: &[T], _: &cpal::InputCallbackInfo| {
                buf.clear();
                buf.extend(data.iter().map(|v| <f32 as FromSample<T>>::from_sample_(*v)));
                f(&buf, ch);
            },
            err,
            None,
        )?)
    }
    let s = match format {
        cpal::SampleFormat::F32 => build::<f32>(d, cfg, f, err)?,
        cpal::SampleFormat::I16 => build::<i16>(d, cfg, f, err)?,
        cpal::SampleFormat::I24 => build::<cpal::I24>(d, cfg, f, err)?,
        cpal::SampleFormat::I32 => build::<i32>(d, cfg, f, err)?,
        cpal::SampleFormat::F64 => build::<f64>(d, cfg, f, err)?,
        other => return Err(anyhow!("unsupported input sample format {other}")),
    };
    s.play()?;
    Ok(s)
}

/// Output device names of a backend.
pub fn outputs(host_name: &str) -> Vec<String> {
    if host_name == ASIO {
        return asio_drivers();
    }
    host(host_name).output_devices().map(|ds| ds.map(|d| device_name(&d)).collect()).unwrap_or_default()
}

/// Input device names of a backend.
pub fn inputs(host_name: &str) -> Vec<String> {
    if host_name == ASIO {
        return asio_drivers();
    }
    host(host_name).input_devices().map(|ds| ds.map(|d| device_name(&d)).collect()).unwrap_or_default()
}

/// An output device, ready to play.
pub struct Output {
    dev: Dev,
    pub rate: u32,
    /// Frames per callback when a fixed size was given (0: the device's default).
    pub buffer: u32,
    pub name: String,
    pub host: String,
}

impl Output {
    /// Play what `f` puts into its buffer: interleaved, of that many channels, all to be set.
    pub fn start(self, what: &'static str, f: impl FnMut(&mut [f32], usize) + Send + 'static) -> Result<Stream> {
        Ok(match self.dev {
            Dev::Cpal(d, cfg, format) => Stream::Cpal { _s: play_on(&d, cfg, format, f, move |e| crate::log::say!("audio", "{what} error: {e}"))? },
            #[cfg(all(windows, feature = "asio"))]
            Dev::Asio(d) => Stream::Asio { _s: d.play(Box::new(f)) },
        })
    }
}

/// `d`'s configuration for the sample rate `want` and the buffer size in `s`, or its default
/// where it doesn't have them.
fn configure(d: &cpal::Device, s: &AudioSettings, want: Option<u32>) -> Result<(cpal::StreamConfig, cpal::SampleFormat)> {
    let default = d.default_output_config()?;
    let supported = match want {
        Some(r) if r != default.sample_rate() => d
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
    Ok((config, format))
}

/// The output device from `s`. `rate` asks for a sample rate (else the setting's, else the
/// device's default); an unsupported one falls back to the default.
pub fn open_output(s: &AudioSettings, rate: Option<u32>) -> Result<Output> {
    let h = host(&s.host);
    let host = h.id().name().to_string();
    #[cfg(all(windows, feature = "asio"))]
    if host == ASIO {
        let d = asio_driver(s, rate)?;
        return Ok(Output { rate: d.rate, buffer: d.buffer, name: d.name.clone(), host, dev: Dev::Asio(d) });
    }
    let device = if s.output.is_empty() { None } else { h.output_devices().ok().and_then(|mut ds| ds.find(|d| device_name(d) == s.output)) };
    let device = device.or_else(|| h.default_output_device()).ok_or_else(|| anyhow!("no audio output device"))?;
    let (config, format) = configure(&device, s, rate.or((s.sample_rate > 0).then_some(s.sample_rate)))?;
    let buffer = match config.buffer_size {
        cpal::BufferSize::Fixed(n) => n,
        cpal::BufferSize::Default => 0,
    };
    Ok(Output { rate: config.sample_rate, buffer, name: device_name(&device), host, dev: Dev::Cpal(device, config, format) })
}

/// An input device, ready to record.
pub struct Input {
    dev: Dev,
    pub rate: u32,
}

impl Input {
    /// Give what is recorded to `f` (interleaved, of that many channels).
    pub fn start(self, f: impl FnMut(&[f32], usize) + Send + 'static) -> Result<Stream> {
        Ok(match self.dev {
            Dev::Cpal(d, cfg, format) => Stream::Cpal { _s: record_on(&d, cfg, format, f, |e| crate::log::say!("audio", "input error: {e}"))? },
            #[cfg(all(windows, feature = "asio"))]
            Dev::Asio(d) => {
                d.open_input()?;
                Stream::Asio { _s: d.record(Box::new(f)) }
            }
        })
    }
}

/// The input device from `s`.
pub fn open_input(s: &AudioSettings) -> Result<Input> {
    let h = host(&s.host);
    #[cfg(all(windows, feature = "asio"))]
    if h.id().name() == ASIO {
        // the inputs of the driver that plays, at its rate
        let d = asio_driver(s, None)?;
        return Ok(Input { rate: d.rate, dev: Dev::Asio(d) });
    }
    let device = if s.input.is_empty() { h.default_input_device() } else { h.input_devices().ok().and_then(|mut ds| ds.find(|d| device_name(d) == s.input)) };
    let device = device.ok_or_else(|| anyhow!("no audio input device"))?;
    let cfg = device.default_input_config()?;
    Ok(Input { rate: cfg.sample_rate(), dev: Dev::Cpal(device, cfg.clone().into(), cfg.sample_format()) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lost_streams_are_reported_once() {
        closed();
        lost("it crashed".into());
        assert_eq!(take_lost().as_deref(), Some("it crashed"));
        assert_eq!(take_lost(), None);
        assert!(asio_panel().is_err(), "nothing is open");
    }

    /// A driver that crashes now and then is opened again; one that crashes on and on isn't.
    #[test]
    fn crashing_drivers_are_left_closed() {
        let t = std::time::Instant::now();
        let at = |s| t + std::time::Duration::from_secs(s);
        let mut c = Crashes::default();
        for s in [0, 50, 100, 150, 200] {
            c.add(at(s));
            assert!(!c.stopped(), "{s}");
        }
        c.add(at(205));
        assert!(c.stopped());
        c.add(at(900));
        assert!(c.stopped(), "until the user asks for it");
    }
}
