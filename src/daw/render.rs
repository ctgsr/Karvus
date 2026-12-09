//! Rendering the song to a file: audio only (WAV, FLAC, MP3, Ogg Vorbis, Opus) or the
//! video with its audio (MP4, WebM, MOV). Settings are saved with the project; the work
//! runs on a background thread and reports progress through a `Job`.

use crate::audio::{save_wav, AudioBuf, SampleMeta, WavFormat};
use crate::video::media::VideoCache;
use crate::video::snap::VideoSnap;
use anyhow::{anyhow, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum What {
    #[default]
    Video,
    Audio,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoFormat {
    #[default]
    Mp4H264,
    Mp4H265,
    WebmVp9,
    MovProRes,
}

impl VideoFormat {
    pub const ALL: [VideoFormat; 4] = [VideoFormat::Mp4H264, VideoFormat::Mp4H265, VideoFormat::WebmVp9, VideoFormat::MovProRes];
    pub fn label(self) -> &'static str {
        match self {
            VideoFormat::Mp4H264 => "MP4 (H.264 + AAC)",
            VideoFormat::Mp4H265 => "MP4 (H.265 + AAC)",
            VideoFormat::WebmVp9 => "WebM (VP9 + Opus)",
            VideoFormat::MovProRes => "MOV (ProRes + PCM, for editing)",
        }
    }
    pub fn ext(self) -> &'static str {
        match self {
            VideoFormat::Mp4H264 | VideoFormat::Mp4H265 => "mp4",
            VideoFormat::WebmVp9 => "webm",
            VideoFormat::MovProRes => "mov",
        }
    }
    /// Whether the audio bitrate applies (ProRes carries uncompressed audio).
    pub fn lossy_audio(self) -> bool {
        self != VideoFormat::MovProRes
    }
    /// ffmpeg codec arguments for the video and its audio.
    pub fn args(self, q: Quality, kbps: u32) -> Vec<String> {
        let qi = q as usize;
        let b = format!("{kbps}k");
        // Opus: 48 kHz, at most 256 kbps
        let ob = format!("{}k", kbps.min(256));
        let v: Vec<&str> = match self {
            VideoFormat::Mp4H264 => vec!["-c:v", "libx264", "-preset", "medium", "-crf", ["14", "18", "23", "28"][qi], "-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", &b, "-movflags", "+faststart"],
            VideoFormat::Mp4H265 => vec!["-c:v", "libx265", "-preset", "medium", "-crf", ["18", "22", "26", "30"][qi], "-pix_fmt", "yuv420p", "-tag:v", "hvc1", "-c:a", "aac", "-b:a", &b, "-movflags", "+faststart"],
            VideoFormat::WebmVp9 => vec!["-c:v", "libvpx-vp9", "-crf", ["20", "28", "34", "40"][qi], "-b:v", "0", "-row-mt", "1", "-pix_fmt", "yuv420p", "-c:a", "libopus", "-b:a", &ob, "-ar", "48000"],
            VideoFormat::MovProRes => vec!["-c:v", "prores_ks", "-profile:v", ["3", "3", "2", "1"][qi], "-pix_fmt", "yuv422p10le", "-c:a", "pcm_s24le"],
        };
        v.into_iter().map(String::from).collect()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Quality {
    Best,
    #[default]
    High,
    Medium,
    Small,
}

impl Quality {
    pub const ALL: [Quality; 4] = [Quality::Best, Quality::High, Quality::Medium, Quality::Small];
    pub fn label(self) -> &'static str {
        match self {
            Quality::Best => "Best (large file)",
            Quality::High => "High",
            Quality::Medium => "Medium",
            Quality::Small => "Small file",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AudioFormat {
    Wav16,
    #[default]
    Wav24,
    Wav32,
    Flac,
    Mp3,
    Ogg,
    Opus,
}

impl AudioFormat {
    pub const ALL: [AudioFormat; 7] = [AudioFormat::Wav16, AudioFormat::Wav24, AudioFormat::Wav32, AudioFormat::Flac, AudioFormat::Mp3, AudioFormat::Ogg, AudioFormat::Opus];
    pub fn label(self) -> &'static str {
        match self {
            AudioFormat::Wav16 => "WAV 16-bit",
            AudioFormat::Wav24 => "WAV 24-bit",
            AudioFormat::Wav32 => "WAV 32-bit float",
            AudioFormat::Flac => "FLAC (lossless)",
            AudioFormat::Mp3 => "MP3",
            AudioFormat::Ogg => "Ogg Vorbis",
            AudioFormat::Opus => "Opus",
        }
    }
    pub fn ext(self) -> &'static str {
        match self {
            AudioFormat::Wav16 | AudioFormat::Wav24 | AudioFormat::Wav32 => "wav",
            AudioFormat::Flac => "flac",
            AudioFormat::Mp3 => "mp3",
            AudioFormat::Ogg => "ogg",
            AudioFormat::Opus => "opus",
        }
    }
    pub fn lossy(self) -> bool {
        matches!(self, AudioFormat::Mp3 | AudioFormat::Ogg | AudioFormat::Opus)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Range {
    #[default]
    Song,
    Loop,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct RenderSettings {
    pub what: What,
    pub video: VideoFormat,
    pub quality: Quality,
    pub audio: AudioFormat,
    /// Bitrate of lossy audio (MP3, Ogg, Opus, and the audio of MP4 / WebM).
    pub kbps: u32,
    pub range: Range,
    /// Output folder (None: the project's folder, else the home folder).
    pub folder: Option<PathBuf>,
    /// File name without extension (empty: the project's name).
    pub name: String,
}

impl Default for RenderSettings {
    fn default() -> Self {
        Self { what: What::Video, video: VideoFormat::Mp4H264, quality: Quality::High, audio: AudioFormat::Wav24, kbps: 320, range: Range::Song, folder: None, name: String::new() }
    }
}

pub const BITRATES: [u32; 6] = [96, 128, 160, 192, 256, 320];

impl RenderSettings {
    pub fn ext(&self) -> &'static str {
        match self.what {
            What::Video => self.video.ext(),
            What::Audio => self.audio.ext(),
        }
    }
    /// The folder used when none is set.
    pub fn default_folder(project_path: Option<&Path>) -> PathBuf {
        project_path
            .and_then(|p| p.parent())
            .map(Path::to_path_buf)
            .or_else(|| Some(crate::platform::home()).filter(|h| !h.as_os_str().is_empty()))
            .unwrap_or_else(|| PathBuf::from("."))
    }
    pub fn out_path(&self, project_name: &str, project_path: Option<&Path>) -> PathBuf {
        let folder = self.folder.clone().unwrap_or_else(|| Self::default_folder(project_path));
        let name = if self.name.trim().is_empty() { project_name } else { self.name.trim() };
        // (Windows also refuses \ : * ? " < > | and control characters in file names)
        let bad = |c: char| c == '/' || c == '\0' || (cfg!(windows) && (c.is_control() || r#"\:*?"<>|"#.contains(c)));
        let name: String = name.chars().map(|c| if bad(c) { '_' } else { c }).collect();
        folder.join(format!("{name}.{}", self.ext()))
    }
}

/// Write the mixdown in `fmt` (WAV directly, the others through ffmpeg).
pub fn write_audio(buf: &AudioBuf, fmt: AudioFormat, kbps: u32, out: &Path) -> Result<()> {
    let wav = |f| save_wav(out, buf, f, &SampleMeta::default());
    let codec = match fmt {
        AudioFormat::Wav16 => return wav(WavFormat::Pcm16),
        AudioFormat::Wav24 => return wav(WavFormat::Pcm24),
        AudioFormat::Wav32 => return wav(WavFormat::Float32),
        AudioFormat::Flac => "flac",
        AudioFormat::Mp3 => "libmp3lame",
        AudioFormat::Ogg => "libvorbis",
        AudioFormat::Opus => "libopus",
    };
    let output = crate::video::local_output(out)?;
    let tmp = crate::video::TempFile::new("karvus_render", "wav")?;
    save_wav(&tmp.0, buf, WavFormat::Float32, &SampleMeta::default())?;
    let mut cmd = Command::new(crate::video::tool("ffmpeg"));
    cmd.args(["-v", "error", "-y", "-nostdin", "-protocol_whitelist", "file", "-i"]).arg(format!("file:{}", tmp.0.display())).args(["-c:a", codec]);
    if fmt == AudioFormat::Opus {
        cmd.args(["-b:a", &format!("{}k", kbps.min(256)), "-ar", "48000"]);
    } else if fmt.lossy() {
        cmd.args(["-b:a", &format!("{kbps}k")]);
    }
    let r = cmd.args(["-protocol_whitelist", "file"]).arg(output).stdout(Stdio::null()).stderr(Stdio::piped()).output().context("running ffmpeg (is ffmpeg installed?)");
    drop(tmp);
    let r = r?;
    if !r.status.success() {
        return Err(anyhow!("ffmpeg failed: {}", String::from_utf8_lossy(&r.stderr).trim()));
    }
    Ok(())
}

/// A render running in the background.
pub struct Job {
    /// 0..1000
    pub progress: Arc<AtomicU32>,
    pub stage: Arc<parking_lot::Mutex<String>>,
    pub cancel: Arc<AtomicBool>,
    pub rx: Receiver<Result<PathBuf, String>>,
    pub out: PathBuf,
}

/// What a render needs besides its settings.
pub struct Input<A> {
    /// Renders the mixdown (reporting 0..1).
    pub audio: A,
    /// The picture, for video renders, and where it starts in the song (seconds).
    pub video: Option<(VideoSnap, Arc<VideoCache>, f64)>,
    /// Length of the video when the picture runs past the audio (whole-song renders).
    pub min_secs: f64,
}

pub fn start<A: FnOnce(&dyn Fn(f32)) -> AudioBuf + Send + 'static>(s: &RenderSettings, input: Input<A>, out: PathBuf) -> Job {
    let progress = Arc::new(AtomicU32::new(0));
    let stage = Arc::new(parking_lot::Mutex::new("Rendering audio".to_string()));
    let cancel = Arc::new(AtomicBool::new(false));
    let (tx, rx) = channel();
    let (p, st, c) = (progress.clone(), stage.clone(), cancel.clone());
    let s = s.clone();
    let o = out.clone();
    std::thread::spawn(move || {
        let audio_part = if input.video.is_some() { 250.0 } else { 900.0 };
        let buf = (input.audio)(&|f| p.store((f * audio_part) as u32, Ordering::Relaxed));
        let r = if c.load(Ordering::Relaxed) {
            Err(anyhow!("cancelled"))
        } else {
            match input.video {
                Some((snap, cache, t0)) => {
                    let secs = buf.duration_secs().max(input.min_secs).max(0.1);
                    let r = crate::video::export::render_to_file(&snap, &buf, &o, &cache, &c, t0, secs, &s.video.args(s.quality, s.kbps), &|f, stg| {
                        p.store(250 + (f * 750.0) as u32, Ordering::Relaxed);
                        *st.lock() = stg.to_string();
                    });
                    cache.drop_export_sizes();
                    r
                }
                None => {
                    *st.lock() = format!("Writing {}", s.audio.label());
                    write_audio(&buf, s.audio, s.kbps, &o)
                }
            }
        };
        if r.is_err() {
            // don't leave a broken file behind
            let _ = std::fs::remove_file(&o);
        }
        p.store(1000, Ordering::Relaxed);
        let _ = tx.send(r.map(|_| o).map_err(|e| format!("{e:#}")));
    });
    Job { progress, stage, cancel, rx, out }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A project can't send a render to a URL: the output must be a file in an existing
    /// local folder, and temporary files are new private files.
    #[test]
    fn output_is_local() {
        use crate::video::{local_output, TempFile};
        for bad in ["rtmp://example.com/live/x.flac", "http://example.com/x.mp4", "/no/such/folder/x.wav"] {
            assert!(local_output(std::path::Path::new(bad)).is_err(), "{bad}");
        }
        let dir = std::env::temp_dir();
        // (a colon can't be in a Windows file name)
        let odd = if cfg!(windows) { "x;y.mp3" } else { "x:y.mp3" };
        let ok = local_output(&dir.join(odd)).unwrap();
        assert!(ok.starts_with("file:") && std::path::Path::new(&ok[5..]).is_absolute() && ok.ends_with(odd), "{ok}");
        let buf = AudioBuf::from_channels(vec![vec![0.0; 4800]; 2], 48000);
        let s = RenderSettings { folder: Some("rtmp://example.com/live".into()), ..Default::default() };
        assert!(write_audio(&buf, AudioFormat::Flac, 320, &s.out_path("x", None)).is_err());
        let (a, b) = (TempFile::new("karvus_t", "wav").unwrap(), TempFile::new("karvus_t", "wav").unwrap());
        assert_ne!(a.0, b.0);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&a.0).unwrap().permissions().mode() & 0o777, 0o600);
        }
        let p = a.0.clone();
        drop(a);
        assert!(!p.exists());
    }

    #[test]
    fn output_names() {
        let mut s = RenderSettings::default();
        assert_eq!(s.out_path("Song", Some(Path::new("/a/b/song.karvus"))), PathBuf::from("/a/b/Song.mp4"));
        s.what = What::Audio;
        s.audio = AudioFormat::Flac;
        s.name = "mix/1".into();
        s.folder = Some("/out".into());
        assert_eq!(s.out_path("Song", None), PathBuf::from("/out/mix_1.flac"));
        assert!(VideoFormat::WebmVp9.args(Quality::Small, 128).contains(&"128k".to_string()));
    }

    /// Every audio format ffmpeg writes comes back with the right length.
    #[test]
    fn audio_formats_encode() {
        let sr = 48_000;
        let ch: Vec<f32> = (0..sr).map(|i| (i as f32 * 0.05).sin() * 0.3).collect();
        let buf = AudioBuf { channels: vec![ch.clone(), ch], sample_rate: sr as u32 };
        let dir = std::env::temp_dir().join(format!("karvus_af_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for f in AudioFormat::ALL {
            let p = dir.join(format!("t.{}", f.ext()));
            write_audio(&buf, f, 320, &p).unwrap_or_else(|e| panic!("{f:?}: {e:#}"));
            let info = crate::video::media::probe(&p).unwrap_or_else(|e| panic!("{f:?} probe: {e:#}"));
            assert!(info.has_audio && (info.duration - 1.0).abs() < 0.1, "{f:?}: {} s", info.duration);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
