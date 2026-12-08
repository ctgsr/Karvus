//! Core audio buffer type plus file loading (symphonia) and WAV export.

use anyhow::{anyhow, Context, Result};
use std::io::Write;
use std::path::Path;

/// Non-interleaved multichannel float buffer.
#[derive(Clone, Debug, Default)]
pub struct AudioBuf {
    pub channels: Vec<Vec<f32>>,
    pub sample_rate: u32,
}

impl AudioBuf {
    pub fn new(num_channels: usize, len: usize, sample_rate: u32) -> Self {
        Self { channels: vec![vec![0.0; len]; num_channels.max(1)], sample_rate }
    }
    pub fn from_channels(channels: Vec<Vec<f32>>, sample_rate: u32) -> Self {
        Self { channels, sample_rate }
    }
    pub fn len(&self) -> usize {
        self.channels.first().map(|c| c.len()).unwrap_or(0)
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn num_channels(&self) -> usize {
        self.channels.len()
    }
    pub fn duration_secs(&self) -> f64 {
        self.len() as f64 / self.sample_rate.max(1) as f64
    }
    pub fn slice(&self, start: usize, end: usize) -> AudioBuf {
        let end = end.min(self.len());
        let start = start.min(end);
        AudioBuf {
            channels: self.channels.iter().map(|c| c[start..end].to_vec()).collect(),
            sample_rate: self.sample_rate,
        }
    }
    /// Replace range [start, end) with `other` (lengths may differ).
    pub fn splice(&mut self, start: usize, end: usize, other: &AudioBuf) {
        let end = end.min(self.len());
        let start = start.min(end);
        let other = other.with_channels(self.num_channels());
        for (c, o) in self.channels.iter_mut().zip(other.channels.iter()) {
            c.splice(start..end, o.iter().copied());
        }
    }
    /// Returns a copy with exactly `n` channels (mixes down or duplicates).
    pub fn with_channels(&self, n: usize) -> AudioBuf {
        let n = n.max(1);
        if n == self.num_channels() {
            return self.clone();
        }
        let len = self.len();
        let mut out = AudioBuf::new(n, len, self.sample_rate);
        if n == 1 {
            let k = 1.0 / self.num_channels().max(1) as f32;
            for c in &self.channels {
                for (o, s) in out.channels[0].iter_mut().zip(c) {
                    *o += s * k;
                }
            }
        } else {
            for (i, o) in out.channels.iter_mut().enumerate() {
                let src = &self.channels[i.min(self.num_channels() - 1)];
                o.copy_from_slice(src);
            }
        }
        out
    }
    /// Mono mixdown as a vector.
    pub fn mono(&self) -> Vec<f32> {
        self.with_channels(1).channels.remove(0)
    }
    pub fn peak(&self) -> f32 {
        self.channels.iter().flat_map(|c| c.iter()).fold(0.0f32, |m, s| m.max(s.abs()))
    }
    pub fn rms(&self) -> f32 {
        let n = (self.len() * self.num_channels()).max(1) as f64;
        let sum: f64 = self.channels.iter().flat_map(|c| c.iter()).map(|s| (*s as f64).powi(2)).sum();
        (sum / n).sqrt() as f32
    }
    pub fn map_channels(&self, mut f: impl FnMut(usize, &[f32]) -> Vec<f32>) -> AudioBuf {
        AudioBuf {
            channels: self.channels.iter().enumerate().map(|(i, c)| f(i, c)).collect(),
            sample_rate: self.sample_rate,
        }
    }
    /// Pad (or truncate) all channels to `len`.
    pub fn resize(&mut self, len: usize) {
        for c in &mut self.channels {
            c.resize(len, 0.0);
        }
    }
}

// ---------------------------------------------------------------------------
// Loading
// ---------------------------------------------------------------------------

/// Root note / loop info read from or written to a WAV `smpl` chunk.
#[derive(Clone, Debug, Default)]
pub struct SampleMeta {
    /// MIDI unity note (60 = middle C).
    pub root_note: Option<u8>,
    /// Fine tune in cents (-50..50).
    pub fine_cents: f32,
    pub loop_points: Option<(usize, usize)>,
}

pub fn load_file(path: &Path) -> Result<(AudioBuf, SampleMeta)> {
    if crate::video::is_video(path) {
        return Ok((crate::video::media::extract_audio(path)?, SampleMeta::default()));
    }
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::codecs::CodecParameters;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;

    let file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        hint.with_extension(ext);
    }
    let mut format = symphonia::default::get_probe()
        .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
        .map_err(|e| anyhow!("unsupported/unknown format: {e}"))?;
    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| anyhow!("no audio track"))?
        .clone();
    let params = match &track.codec_params {
        Some(CodecParameters::Audio(p)) => p.clone(),
        _ => return Err(anyhow!("track has no audio codec parameters")),
    };
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .map_err(|e| anyhow!("no decoder: {e}"))?;

    let mut sample_rate = params.sample_rate.unwrap_or(44100);
    let mut nch = 0usize;
    let mut channels: Vec<Vec<f32>> = Vec::new();
    let mut interleaved: Vec<f32> = Vec::new();
    loop {
        let packet = match format.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => break,
            Err(symphonia::core::errors::Error::ResetRequired) => break,
            Err(symphonia::core::errors::Error::IoError(_)) => break,
            Err(e) => return Err(anyhow!("demux error: {e}")),
        };
        if packet.track_id != track.id {
            continue;
        }
        let decoded = match decoder.decode(&packet) {
            Ok(d) => d,
            Err(symphonia::core::errors::Error::DecodeError(_)) => continue,
            Err(e) => return Err(anyhow!("decode error: {e}")),
        };
        let spec = decoded.spec().clone();
        sample_rate = spec.rate();
        let ch = spec.channels().count().max(1);
        if nch == 0 {
            nch = ch;
            channels = vec![Vec::new(); nch];
        }
        interleaved.clear();
        decoded.copy_to_vec_interleaved(&mut interleaved);
        for frame in interleaved.chunks(ch) {
            for (c, s) in frame.iter().enumerate().take(nch) {
                channels[c].push(*s);
            }
        }
    }
    if channels.is_empty() {
        return Err(anyhow!("file contains no audio"));
    }
    let meta = if path.extension().map(|e| e.eq_ignore_ascii_case("wav")).unwrap_or(false) {
        read_wav_smpl(path).unwrap_or_default()
    } else {
        SampleMeta::default()
    };
    Ok((AudioBuf { channels, sample_rate }, meta))
}

fn read_wav_smpl(path: &Path) -> Option<SampleMeta> {
    let data = std::fs::read(path).ok()?;
    if data.len() < 12 || &data[0..4] != b"RIFF" || &data[8..12] != b"WAVE" {
        return None;
    }
    let mut pos = 12;
    while pos + 8 <= data.len() {
        let id = &data[pos..pos + 4];
        let size = u32::from_le_bytes(data[pos + 4..pos + 8].try_into().ok()?) as usize;
        let body = pos + 8;
        if id == b"smpl" && body + 36 <= data.len() {
            let rd = |o: usize| u32::from_le_bytes(data[body + o..body + o + 4].try_into().unwrap());
            let note = rd(12);
            let frac = rd(16);
            let nloops = rd(28);
            let mut meta = SampleMeta {
                root_note: Some(note.min(127) as u8),
                fine_cents: (frac as f64 / 4294967296.0 * 100.0) as f32,
                loop_points: None,
            };
            if nloops > 0 && body + 36 + 24 <= data.len() {
                let s = rd(36 + 8) as usize;
                let e = rd(36 + 12) as usize;
                meta.loop_points = Some((s, e + 1));
            }
            return Some(meta);
        }
        pos = body + size + (size & 1);
    }
    None
}

// ---------------------------------------------------------------------------
// Saving
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WavFormat {
    Pcm16,
    Pcm24,
    Float32,
}

impl WavFormat {
    pub const ALL: [WavFormat; 3] = [WavFormat::Pcm16, WavFormat::Pcm24, WavFormat::Float32];
    pub fn label(self) -> &'static str {
        match self {
            WavFormat::Pcm16 => "16-bit PCM",
            WavFormat::Pcm24 => "24-bit PCM",
            WavFormat::Float32 => "32-bit float",
        }
    }
}

/// Write a WAV file. If `meta.root_note` is set, a `smpl` chunk is embedded so samplers
/// (FL Studio, Kontakt, DecentSampler, ...) pick up the root note / loop automatically.
pub fn save_wav(path: &Path, buf: &AudioBuf, fmt: WavFormat, meta: &SampleMeta) -> Result<()> {
    let nch = buf.num_channels() as u16;
    let (bits, tag): (u16, u16) = match fmt {
        WavFormat::Pcm16 => (16, 1),
        WavFormat::Pcm24 => (24, 1),
        WavFormat::Float32 => (32, 3),
    };
    let block_align = nch * bits / 8;
    let len = buf.len();
    let mut data = Vec::with_capacity(len * block_align as usize);
    for i in 0..len {
        for c in &buf.channels {
            let s = c[i];
            match fmt {
                WavFormat::Pcm16 => {
                    let v = (s.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                    data.extend_from_slice(&v.to_le_bytes());
                }
                WavFormat::Pcm24 => {
                    let v = (s.clamp(-1.0, 1.0) * 8388607.0).round() as i32;
                    data.extend_from_slice(&v.to_le_bytes()[0..3]);
                }
                WavFormat::Float32 => data.extend_from_slice(&s.to_le_bytes()),
            }
        }
    }

    let mut fmt_chunk = Vec::new();
    fmt_chunk.extend_from_slice(&tag.to_le_bytes());
    fmt_chunk.extend_from_slice(&nch.to_le_bytes());
    fmt_chunk.extend_from_slice(&buf.sample_rate.to_le_bytes());
    fmt_chunk.extend_from_slice(&(buf.sample_rate * block_align as u32).to_le_bytes());
    fmt_chunk.extend_from_slice(&block_align.to_le_bytes());
    fmt_chunk.extend_from_slice(&bits.to_le_bytes());

    let mut smpl = Vec::new();
    if let Some(note) = meta.root_note {
        let period_ns = (1e9 / buf.sample_rate as f64) as u32;
        let frac = ((meta.fine_cents.clamp(0.0, 99.99) as f64 / 100.0) * 4294967296.0) as u32;
        let nloops: u32 = if meta.loop_points.is_some() { 1 } else { 0 };
        for v in [0u32, 0, period_ns, note as u32, frac, 0, 0, nloops, 0] {
            smpl.extend_from_slice(&v.to_le_bytes());
        }
        if let Some((s, e)) = meta.loop_points {
            for v in [0u32, 0, s as u32, e.saturating_sub(1) as u32, 0, 0] {
                smpl.extend_from_slice(&v.to_le_bytes());
            }
        }
    }

    let mut out = Vec::new();
    let riff_size = 4 + 8 + fmt_chunk.len() + 8 + data.len() + (data.len() & 1)
        + if smpl.is_empty() { 0 } else { 8 + smpl.len() };
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(riff_size as u32).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&(fmt_chunk.len() as u32).to_le_bytes());
    out.extend_from_slice(&fmt_chunk);
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&data);
    if data.len() & 1 == 1 {
        out.push(0);
    }
    if !smpl.is_empty() {
        out.extend_from_slice(b"smpl");
        out.extend_from_slice(&(smpl.len() as u32).to_le_bytes());
        out.extend_from_slice(&smpl);
    }
    let mut f = std::fs::File::create(path).with_context(|| format!("creating {}", path.display()))?;
    f.write_all(&out)?;
    Ok(())
}
