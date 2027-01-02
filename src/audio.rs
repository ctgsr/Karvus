//! Core audio buffer type plus file loading (symphonia) and WAV export.

use anyhow::{anyhow, Context, Result};
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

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

/// Memory that decoding may use, shared by all that use it: files that say they are small can
/// unpack to anything. What was taken is given back when this is dropped.
pub struct Budget<'a> {
    used: &'a AtomicU64,
    max: u64,
    held: u64,
}

impl<'a> Budget<'a> {
    pub fn new(used: &'a AtomicU64, max: u64) -> Self {
        Self { used, max, held: 0 }
    }
    /// Count `n` bytes before they are used.
    pub fn take(&mut self, n: u64) -> Result<()> {
        let add = |u: u64| u.checked_add(n).filter(|u| *u <= self.max);
        self.used.try_update(Ordering::Relaxed, Ordering::Relaxed, add).map_err(|_| anyhow!("too much audio to hold in memory"))?;
        self.held += n;
        Ok(())
    }
    /// Leave `n` bytes counted for good, and give back the rest.
    pub fn keep(mut self, n: u64) {
        let n = n.min(self.held);
        self.held -= n;
    }
}

impl Drop for Budget<'_> {
    fn drop(&mut self) {
        self.used.fetch_sub(self.held, Ordering::Relaxed);
    }
}

pub fn load_file(path: &Path) -> Result<(AudioBuf, SampleMeta)> {
    load_file_within(path, None)
}

/// `load_file`, of a file with surround sound or several sound tracks only what is asked for.
pub fn load_file_heard(path: &Path, hear: crate::video::hear::Hear) -> Result<(AudioBuf, SampleMeta)> {
    if hear.is_plain() {
        return load_file(path);
    }
    // (it may have another rate than the file: loop points wouldn't fit)
    let wav = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("wav"));
    let meta = SampleMeta { loop_points: None, ..if wav { read_wav_smpl(path).unwrap_or_default() } else { Default::default() } };
    Ok((crate::video::media::extract_audio(path, hear, None)?, meta))
}

/// `load_file`, stopping when `budget` is used up.
pub fn load_file_within(path: &Path, mut budget: Option<&mut Budget>) -> Result<(AudioBuf, SampleMeta)> {
    if crate::video::is_video(path) {
        return Ok((crate::video::media::extract_audio(path, Default::default(), budget)?, SampleMeta::default()));
    }
    let file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let buf = match decode(Box::new(file), path.extension().and_then(|e| e.to_str()), budget.as_deref_mut()) {
        Ok(b) => b,
        // (surround AAC, for one, is only known to ffmpeg)
        Err(e) => match crate::video::media::probe(path) {
            Ok(i) if i.has_audio => crate::video::media::extract_audio(path, Default::default(), budget).map_err(|_| e)?,
            _ => return Err(e),
        },
    };
    let meta = if path.extension().map(|e| e.eq_ignore_ascii_case("wav")).unwrap_or(false) {
        read_wav_smpl(path).unwrap_or_default()
    } else {
        SampleMeta::default()
    };
    Ok((buf, meta))
}

/// A sound file in memory; `ext` is the ending such files have.
pub fn decode_bytes(b: Vec<u8>, ext: &str, budget: Option<&mut Budget>) -> Result<AudioBuf> {
    decode(Box::new(std::io::Cursor::new(b)), Some(ext), budget)
}

fn decode(file: Box<dyn symphonia::core::io::MediaSource>, ext: Option<&str>, mut budget: Option<&mut Budget>) -> Result<AudioBuf> {
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::codecs::CodecParameters;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;

    let mss = MediaSourceStream::new(file, Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = ext {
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
    let mut speakers = Vec::new();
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
            speakers = speakers_of(spec.channels());
            channels = vec![Vec::new(); nch];
        }
        interleaved.clear();
        decoded.copy_to_vec_interleaved(&mut interleaved);
        if let Some(b) = budget.as_deref_mut() {
            b.take(interleaved.len() as u64 * 4)?;
        }
        for frame in interleaved.chunks(ch) {
            for (c, s) in frame.iter().enumerate().take(nch) {
                channels[c].push(*s);
            }
        }
    }
    if channels.is_empty() {
        return Err(anyhow!("file contains no audio"));
    }
    // (everything plays two channels: the others have to be in them)
    Ok(AudioBuf { channels: crate::video::hear::fold(channels, &speakers), sample_rate })
}

/// Where the channels of a decoded file are.
fn speakers_of(c: &symphonia::core::audio::Channels) -> Vec<crate::video::hear::Ch> {
    use crate::video::hear::{usual, Ch};
    use symphonia::core::audio::{Channels, Position as P};
    let Channels::Positioned(p) = c else { return usual(c.count()) };
    p.iter()
        .map(|p| match p {
            P::FRONT_LEFT => Ch::Left,
            P::FRONT_RIGHT => Ch::Right,
            P::FRONT_CENTER => Ch::Centre,
            P::LFE1 | P::LFE2 => Ch::Lfe,
            P::REAR_LEFT | P::SIDE_LEFT | P::TOP_FRONT_LEFT | P::TOP_REAR_LEFT | P::TOP_SIDE_LEFT => Ch::BackLeft,
            P::REAR_RIGHT | P::SIDE_RIGHT | P::TOP_FRONT_RIGHT | P::TOP_REAR_RIGHT | P::TOP_SIDE_RIGHT => Ch::BackRight,
            P::REAR_CENTER | P::TOP_CENTER | P::TOP_FRONT_CENTER | P::TOP_REAR_CENTER => Ch::BackCentre,
            P::FRONT_LEFT_CENTER | P::FRONT_LEFT_WIDE => Ch::WideLeft,
            P::FRONT_RIGHT_CENTER | P::FRONT_RIGHT_WIDE => Ch::WideRight,
            _ => Ch::Other,
        })
        .collect()
}

fn read_wav_smpl(path: &Path) -> Option<SampleMeta> {
    use std::io::{Read, Seek, SeekFrom};
    // (from chunk to chunk: the sound itself isn't read)
    let mut f = std::io::BufReader::new(std::fs::File::open(path).ok()?);
    let mut head = [0u8; 12];
    f.read_exact(&mut head).ok()?;
    if &head[0..4] != b"RIFF" || &head[8..12] != b"WAVE" {
        return None;
    }
    loop {
        let mut c = [0u8; 8];
        f.read_exact(&mut c).ok()?;
        let size = u32::from_le_bytes([c[4], c[5], c[6], c[7]]) as u64;
        if &c[0..4] != b"smpl" {
            f.seek(SeekFrom::Current((size + (size & 1)) as i64)).ok()?;
            continue;
        }
        let mut b = Vec::new();
        f.take(36 + 24).read_to_end(&mut b).ok()?;
        if b.len() < 36 {
            return None;
        }
        let rd = |o: usize| u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]]);
        let loops = rd(28) > 0 && b.len() >= 36 + 24;
        return Some(SampleMeta {
            root_note: Some(rd(12).min(127) as u8),
            fine_cents: (rd(16) as f64 / 4294967296.0 * 100.0) as f32,
            loop_points: loops.then(|| (rd(36 + 8) as usize, rd(36 + 12) as usize + 1)),
        });
    }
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
