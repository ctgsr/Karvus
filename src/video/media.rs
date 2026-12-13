//! ffmpeg / ffprobe I/O and the decoded-frame cache.
//!
//! A source is decoded once (in the background) into a list of JPEG frames at a capped
//! height and frame rate: long clips stay small in memory and seeking is free. Frames are
//! turned back into RGBA on demand and kept in a small per-source LRU.

use crate::audio::AudioBuf;
use anyhow::{anyhow, Context, Result};
use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Decode height of the live preview.
pub const PREVIEW_H: u32 = 360;
/// Frame-rate cap of the live preview.
pub const PREVIEW_FPS: f64 = 30.0;
/// Decoded RGBA frames kept per source.
const LRU_FRAMES: usize = 48;

#[derive(Clone, Debug, Default)]
pub struct Info {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub duration: f64,
    pub has_video: bool,
    pub has_audio: bool,
    /// Seconds from the start of the file to its first sound (a decoded sound track starts
    /// there).
    pub audio_offset: f64,
}

fn parse_rate(s: &str) -> f64 {
    match s.split_once('/') {
        Some((a, b)) => {
            let (a, b) = (a.parse::<f64>().unwrap_or(0.0), b.parse::<f64>().unwrap_or(0.0));
            if b > 0.0 { a / b } else { 0.0 }
        }
        None => s.parse().unwrap_or(0.0),
    }
}

/// An ffmpeg input for a local file. Paths come from project files, so only existing
/// regular files are accepted, and they are passed with the `file:` protocol (used together
/// with `-protocol_whitelist file`) so they can't be read as a URL or an option.
pub fn local_input(path: &Path) -> Result<String> {
    if crate::platform::is_network_path(path) {
        return Err(anyhow!("{} is a network path", path.display()));
    }
    let p = crate::platform::canonicalize(path).with_context(|| format!("{} not found", path.display()))?;
    if !p.is_file() {
        return Err(anyhow!("{} is not a file", p.display()));
    }
    Ok(format!("file:{}", p.display()))
}

pub fn probe(path: &Path) -> Result<Info> {
    let input = local_input(path)?;
    let out = Command::new(super::tool("ffprobe"))
        .args(["-v", "error", "-protocol_whitelist", "file", "-show_entries", "stream=codec_type,width,height,avg_frame_rate,r_frame_rate,start_time:format=duration,start_time", "-of", "json", "-i"])
        .arg(&input)
        .stdin(Stdio::null())
        .output()
        .context("running ffprobe (is ffmpeg installed?)")?;
    if !out.status.success() {
        return Err(anyhow!("ffprobe: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    let mut info = Info { duration: v["format"]["duration"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0.0), ..Default::default() };
    for s in v["streams"].as_array().into_iter().flatten() {
        match s["codec_type"].as_str() {
            Some("video") if !info.has_video => {
                info.has_video = true;
                info.width = s["width"].as_u64().unwrap_or(0) as u32;
                info.height = s["height"].as_u64().unwrap_or(0) as u32;
                let avg = parse_rate(s["avg_frame_rate"].as_str().unwrap_or(""));
                info.fps = if avg > 0.0 { avg } else { parse_rate(s["r_frame_rate"].as_str().unwrap_or("")) };
            }
            Some("audio") if !info.has_audio => {
                info.has_audio = true;
                let start = |v: &serde_json::Value| v["start_time"].as_str().and_then(|s| s.parse::<f64>().ok()).filter(|t| t.is_finite());
                if let (Some(a), f) = (start(s), start(&v["format"]).unwrap_or(0.0)) {
                    info.audio_offset = (a - f).clamp(0.0, 10.0);
                }
            }
            _ => {}
        }
    }
    Ok(info)
}

/// The audio of a video file, at 48 kHz stereo. A file without audio gives silence of the
/// video's length, so a silent clip can still be played as a (visual-only) sample.
pub fn extract_audio(path: &Path) -> Result<AudioBuf> {
    const SR: u32 = 48_000;
    let info = probe(path)?;
    if !info.has_audio {
        let n = ((info.duration.max(0.1)) * SR as f64) as usize;
        return Ok(AudioBuf { channels: vec![vec![0.0; n]], sample_rate: SR });
    }
    let input = local_input(path)?;
    let out = Command::new(super::tool("ffmpeg"))
        .args(["-v", "error", "-nostdin", "-protocol_whitelist", "file", "-i"])
        .arg(&input)
        .args(["-vn", "-ac", "2", "-ar", &SR.to_string(), "-f", "f32le", "-"])
        .stdin(Stdio::null())
        .output()
        .context("running ffmpeg (is ffmpeg installed?)")?;
    if !out.status.success() {
        return Err(anyhow!("ffmpeg: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let mut l = Vec::with_capacity(out.stdout.len() / 8);
    let mut r = Vec::with_capacity(out.stdout.len() / 8);
    for f in out.stdout.chunks_exact(8) {
        l.push(f32::from_le_bytes([f[0], f[1], f[2], f[3]]));
        r.push(f32::from_le_bytes([f[4], f[5], f[6], f[7]]));
    }
    Ok(AudioBuf { channels: vec![l, r], sample_rate: SR })
}

/// `dur` seconds of sound from `start` seconds into a file (video or audio), at 48 kHz stereo.
pub fn extract_audio_range(path: &Path, start: f64, dur: f64) -> Result<AudioBuf> {
    const SR: u32 = 48_000;
    let input = local_input(path)?;
    let out = Command::new(super::tool("ffmpeg"))
        .args(["-v", "error", "-nostdin", "-protocol_whitelist", "file", "-ss", &format!("{:.6}", start.max(0.0)), "-i"])
        .arg(&input)
        .args(["-t", &format!("{:.6}", dur.max(0.001)), "-vn", "-ac", "2", "-ar", &SR.to_string(), "-f", "f32le", "-"])
        .stdin(Stdio::null())
        .output()
        .context("running ffmpeg (is ffmpeg installed?)")?;
    if !out.status.success() {
        return Err(anyhow!("ffmpeg: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let mut l = Vec::with_capacity(out.stdout.len() / 8);
    let mut r = Vec::with_capacity(out.stdout.len() / 8);
    for f in out.stdout.chunks_exact(8) {
        l.push(f32::from_le_bytes([f[0], f[1], f[2], f[3]]));
        r.push(f32::from_le_bytes([f[4], f[5], f[6], f[7]]));
    }
    if l.is_empty() {
        return Err(anyhow!("no sound at {start:.2} s"));
    }
    Ok(AudioBuf { channels: vec![l, r], sample_rate: SR })
}

/// One frame of a video at `secs`, scaled into `w`×`h` (letterboxed).
pub fn grab_frame(path: &Path, secs: f64, w: u32, h: u32) -> Result<Image> {
    let input = local_input(path)?;
    let vf = format!("scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2");
    let out = Command::new(super::tool("ffmpeg"))
        .args(["-v", "error", "-nostdin", "-protocol_whitelist", "file", "-ss", &format!("{:.3}", secs.max(0.0)), "-i"])
        .arg(&input)
        .args(["-frames:v", "1", "-an", "-vf", &vf, "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
        .stdin(Stdio::null())
        .output()
        .context("running ffmpeg (is ffmpeg installed?)")?;
    let n = (w * h * 4) as usize;
    if !out.status.success() || out.stdout.len() < n {
        return Err(anyhow!("no frame at {secs:.2} s"));
    }
    Ok(Image { w, h, px: out.stdout[..n].to_vec() })
}

/// An RGBA image.
pub struct Image {
    pub w: u32,
    pub h: u32,
    pub px: Vec<u8>,
}

impl Image {
    pub fn new(w: u32, h: u32) -> Self {
        Self { w, h, px: vec![0; (w * h * 4) as usize] }
    }
}

fn decode_jpeg(data: &[u8]) -> Option<Image> {
    use zune_core::bytestream::ZCursor;
    use zune_core::colorspace::ColorSpace;
    use zune_core::options::DecoderOptions;
    let opts = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::RGBA);
    let mut d = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(data), opts);
    let px = d.decode().ok()?;
    let (w, h) = d.dimensions()?;
    (px.len() == w * h * 4).then(|| Image { w: w as u32, h: h as u32, px })
}

/// Length of the complete JPEG at the start of `b` (which starts with SOI), or None if
/// more data is needed. Walks the marker segments so table data can't fake an EOI.
fn jpeg_len(b: &[u8]) -> Option<usize> {
    if b.len() < 4 || b[0] != 0xFF || b[1] != 0xD8 {
        return None;
    }
    let mut i = 2;
    loop {
        while i < b.len() && b[i] != 0xFF {
            i += 1;
        }
        while i < b.len() && b[i] == 0xFF {
            i += 1;
        }
        if i >= b.len() {
            return None;
        }
        let m = b[i];
        i += 1;
        match m {
            0xD9 => return Some(i),
            0xD0..=0xD7 | 0x01 => continue,
            _ => {
                if i + 2 > b.len() {
                    return None;
                }
                i += ((b[i] as usize) << 8) | b[i + 1] as usize;
                if i > b.len() {
                    return None;
                }
                if m == 0xDA {
                    // entropy-coded data runs until a real marker
                    loop {
                        if i + 1 >= b.len() {
                            return None;
                        }
                        if b[i] == 0xFF {
                            let n = b[i + 1];
                            if n == 0x00 || (0xD0..=0xD7).contains(&n) {
                                i += 2;
                                continue;
                            }
                            if n == 0xFF {
                                i += 1;
                                continue;
                            }
                            break;
                        }
                        i += 1;
                    }
                }
            }
        }
    }
}

#[derive(Default)]
struct State {
    fps: f64,
    duration: f64,
    frames: Vec<Arc<[u8]>>,
    done: bool,
    error: Option<String>,
}

/// One video file decoded at one size.
pub struct Source {
    pub path: PathBuf,
    pub max_h: u32,
    pub fps_cap: f64,
    state: RwLock<State>,
    lru: Mutex<(HashMap<usize, (Arc<Image>, u64)>, u64)>,
    cancel: AtomicBool,
}

impl Source {
    /// A one-frame source showing a solid colour (compositor tests).
    #[cfg(test)]
    pub fn still(w: u32, h: u32, rgb: [u8; 3]) -> Arc<Self> {
        let mut img = Image::new(w, h);
        for px in img.px.chunks_exact_mut(4) {
            px.copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
        Self::image(img, PathBuf::new())
    }

    /// A one-frame source showing `img` (colour sources, tests).
    pub fn image(img: Image, path: PathBuf) -> Arc<Self> {
        let h = img.h;
        let mut lru = HashMap::new();
        lru.insert(0, (Arc::new(img), 0));
        Arc::new(Self {
            path,
            max_h: h,
            fps_cap: 1.0,
            state: RwLock::new(State { fps: 1.0, duration: f64::INFINITY, frames: vec![Arc::from(&[0u8][..])], done: true, error: None }),
            lru: Mutex::new((lru, 0)),
            cancel: AtomicBool::new(false),
        })
    }

    pub fn fps(&self) -> f64 {
        self.state.read().fps
    }
    /// Length in seconds (known from the probe before decoding finishes).
    pub fn duration(&self) -> f64 {
        let s = self.state.read();
        if s.done && s.fps > 0.0 && !s.frames.is_empty() { s.frames.len() as f64 / s.fps } else { s.duration }
    }
    pub fn frame_count(&self) -> usize {
        self.state.read().frames.len()
    }
    pub fn done(&self) -> bool {
        self.state.read().done
    }
    pub fn error(&self) -> Option<String> {
        self.state.read().error.clone()
    }

    /// The frame shown at `secs` into the file (clamped to the file). While the file is
    /// still decoding, the newest decoded frame stands in for frames not there yet.
    pub fn frame_at(&self, secs: f64) -> Option<Arc<Image>> {
        let (idx, data) = {
            let s = self.state.read();
            if s.frames.is_empty() || s.fps <= 0.0 {
                return None;
            }
            let i = ((secs.max(0.0) * s.fps) + 1e-6).floor() as usize;
            let i = i.min(s.frames.len() - 1);
            (i, s.frames[i].clone())
        };
        let mut lru = self.lru.lock();
        lru.1 += 1;
        let tick = lru.1;
        if let Some(e) = lru.0.get_mut(&idx) {
            e.1 = tick;
            return Some(e.0.clone());
        }
        drop(lru);
        let img = Arc::new(decode_jpeg(&data)?);
        let mut lru = self.lru.lock();
        if lru.0.len() >= LRU_FRAMES {
            if let Some(old) = lru.0.iter().min_by_key(|(_, (_, t))| *t).map(|(k, _)| *k) {
                lru.0.remove(&old);
            }
        }
        lru.0.insert(idx, (img.clone(), tick));
        Some(img)
    }

    fn decode(self: Arc<Self>) {
        let fail = |s: &Self, e: String| {
            let mut st = s.state.write();
            st.error = Some(e);
            st.done = true;
        };
        let info = match probe(&self.path) {
            Ok(i) if i.has_video => i,
            Ok(_) => return fail(&self, "no video stream".into()),
            Err(e) => return fail(&self, format!("{e:#}")),
        };
        let h = (info.height.max(2).min(self.max_h.max(2)) / 2) * 2;
        let fps = if info.fps > 0.0 { info.fps.min(self.fps_cap) } else { self.fps_cap.min(30.0) };
        {
            let mut st = self.state.write();
            st.fps = fps;
            st.duration = info.duration;
        }
        let input = match local_input(&self.path) {
            Ok(i) => i,
            Err(e) => return fail(&self, format!("{e:#}")),
        };
        let child = Command::new(super::tool("ffmpeg"))
            .args(["-v", "error", "-nostdin", "-protocol_whitelist", "file", "-i"])
            .arg(&input)
            .args(["-an", "-sn", "-vf", &format!("fps={fps},scale=-2:{h}:flags=area"), "-c:v", "mjpeg", "-q:v", "3", "-f", "image2pipe", "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn();
        let mut child = match child {
            Ok(c) => c,
            Err(e) => return fail(&self, format!("running ffmpeg: {e}")),
        };
        let mut out = child.stdout.take().expect("piped stdout");
        let mut buf: Vec<u8> = Vec::new();
        let mut chunk = vec![0u8; 1 << 16];
        loop {
            if self.cancel.load(Ordering::Relaxed) {
                let _ = child.kill();
                break;
            }
            let n = match out.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => n,
            };
            buf.extend_from_slice(&chunk[..n]);
            let mut start = 0;
            let mut new = Vec::new();
            loop {
                // resync on the next SOI
                while start + 1 < buf.len() && !(buf[start] == 0xFF && buf[start + 1] == 0xD8) {
                    start += 1;
                }
                match jpeg_len(&buf[start..]) {
                    Some(len) => {
                        new.push(Arc::<[u8]>::from(&buf[start..start + len]));
                        start += len;
                    }
                    None => break,
                }
            }
            buf.drain(..start);
            if !new.is_empty() {
                self.state.write().frames.extend(new);
            }
        }
        let mut err = String::new();
        if let Some(mut e) = child.stderr.take() {
            let _ = e.read_to_string(&mut err);
        }
        let status = child.wait();
        let mut st = self.state.write();
        st.done = true;
        if st.frames.is_empty() && !self.cancel.load(Ordering::Relaxed) {
            st.error = Some(if err.trim().is_empty() { format!("ffmpeg decoded no frames ({status:?})") } else { err.trim().to_string() });
        }
    }

    /// Block until decoding finished (export). Returns the error, if any.
    pub fn wait(&self) -> Option<String> {
        while !self.done() {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        self.error()
    }
}

type Key = (PathBuf, u32, u32);

/// Every decoded source, shared by the preview and the export thread.
#[derive(Default)]
pub struct VideoCache {
    map: Mutex<HashMap<Key, Arc<Source>>>,
}

impl VideoCache {
    /// The source for `path` decoded at most `max_h` pixels high and `fps_cap` frames per
    /// second. Starts decoding in the background the first time.
    pub fn get(&self, path: &Path, max_h: u32, fps_cap: f64) -> Arc<Source> {
        let key = (path.to_path_buf(), max_h, fps_cap.round() as u32);
        let mut map = self.map.lock();
        if let Some(s) = map.get(&key) {
            return s.clone();
        }
        if let Some(c) = super::source_color(path) {
            let mut img = Image::new(16, 16);
            for px in img.px.chunks_exact_mut(4) {
                px.copy_from_slice(&[c[0], c[1], c[2], 255]);
            }
            let s = Source::image(img, path.to_path_buf());
            map.insert(key, s.clone());
            return s;
        }
        let s = Arc::new(Source {
            path: path.to_path_buf(),
            max_h,
            fps_cap,
            state: RwLock::new(State::default()),
            lru: Mutex::new((HashMap::new(), 0)),
            cancel: AtomicBool::new(false),
        });
        map.insert(key, s.clone());
        let t = s.clone();
        std::thread::spawn(move || t.decode());
        s
    }

    /// Preview-size source.
    pub fn preview(&self, path: &Path) -> Arc<Source> {
        self.get(path, PREVIEW_H, PREVIEW_FPS)
    }

    /// Forget sources whose file isn't in `keep` (stops their decoding).
    pub fn retain_paths(&self, keep: &[PathBuf]) {
        self.map.lock().retain(|k, s| {
            let ok = keep.contains(&k.0);
            if !ok {
                s.cancel.store(true, Ordering::Relaxed);
            }
            ok
        });
    }

    /// Drop sources decoded at a size other than the preview's (after an export).
    pub fn drop_export_sizes(&self) {
        self.map.lock().retain(|k, s| {
            let ok = k.1 == PREVIEW_H && k.2 == PREVIEW_FPS as u32;
            if !ok {
                s.cancel.store(true, Ordering::Relaxed);
            }
            ok
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_local_files_reach_ffmpeg() {
        assert!(local_input(Path::new("http://example.com/a.mp4")).is_err());
        assert!(local_input(Path::new("concat:/etc/passwd|/etc/hosts")).is_err());
        assert!(local_input(Path::new("/")).is_err(), "directories are refused");
        let f = std::env::temp_dir().join(format!("karvus_li_{}.mp4", std::process::id()));
        std::fs::write(&f, b"x").unwrap();
        let i = local_input(&f).unwrap();
        let _ = std::fs::remove_file(&f);
        assert!(i.starts_with("file:") && std::path::Path::new(&i[5..]).is_absolute(), "{i}");
    }

    #[test]
    fn jpeg_split_ignores_fake_markers() {
        // SOI, a DQT segment whose table contains FF D9, SOS + data with stuffed FF 00 and a
        // restart marker, then EOI
        let mut j = vec![0xFF, 0xD8, 0xFF, 0xDB, 0x00, 0x06, 0xFF, 0xD9, 0x01, 0x02];
        j.extend_from_slice(&[0xFF, 0xDA, 0x00, 0x03, 0x00, 0x12, 0xFF, 0x00, 0x34, 0xFF, 0xD3, 0x56, 0xFF, 0xD9]);
        assert_eq!(jpeg_len(&j), Some(j.len()));
        assert_eq!(jpeg_len(&j[..j.len() - 1]), None);
        let mut two = j.clone();
        two.extend_from_slice(&j);
        assert_eq!(jpeg_len(&two), Some(j.len()));
    }

    /// A still picture and a colour source show their picture at any time.
    #[test]
    fn pictures_and_colours() {
        let dir = std::env::temp_dir().join(format!("karvus_pic_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let png = dir.join("red.png");
        let ok = Command::new(super::super::tool("ffmpeg"))
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=red:s=32x32", "-frames:v", "1"])
            .arg(&png)
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        let cache = VideoCache::default();
        if ok {
            let s = cache.preview(&png);
            assert_eq!(s.wait(), None);
            for t in [0.0, 3.0, 100.0] {
                let f = s.frame_at(t).expect("a frame at any time");
                assert!(f.px[0] > 200 && f.px[2] < 60, "red at {t}");
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        let c = super::super::color_source([0, 128, 255]);
        assert_eq!(super::super::source_color(&c), Some([0, 128, 255]));
        let f = cache.preview(&c).frame_at(42.0).unwrap();
        assert_eq!(&f.px[..3], &[0, 128, 255]);
        assert!(super::super::source_color(Path::new("color:#12")).is_none());
    }
}
