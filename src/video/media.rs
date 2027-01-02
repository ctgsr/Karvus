//! ffmpeg / ffprobe I/O and the decoded-frame cache.
//!
//! A source is decoded once (in the background) into a list of JPEG frames at a capped
//! height and frame rate: long clips stay small in memory and seeking is free. Frames are
//! turned back into RGBA on demand and kept in a small per-source LRU.

use super::hear::{self, Hear, Track};
use crate::audio::AudioBuf;
use anyhow::{anyhow, Context, Result};
use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

/// Decode height of the live preview by default (Settings > Video changes it).
pub const PREVIEW_H: u32 = 360;
/// Frame-rate cap of the live preview by default.
pub const PREVIEW_FPS: f64 = 30.0;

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
    /// Its sound tracks.
    pub tracks: Vec<Track>,
    /// A picture kept as several streams (see `grouped`).
    grouped: bool,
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

impl Info {
    /// `audio_offset` of what is heard.
    pub fn offset_of(&self, h: Hear) -> f64 {
        if h.is_plain() { self.audio_offset } else { self.tracks.get(h.index(&self.tracks)).map_or(0.0, |t| t.offset) }
    }
}

/// The kinds of files ffmpeg may read. Playlists and scripts (HLS, DASH, concat, IMF, AviSynth…)
/// are left out: they name other files, also on other machines, and ffmpeg knows some of them by
/// their contents, whatever the file is called.
const FORMATS: &str = "mov,matroska,webm,avi,flv,live_flv,asf,asf_o,mpeg,mpegts,mpegvideo,m4v,h264,hevc,av1,obu,ivf,mjpeg,dv,mxf,nut,rm,wtv,yuv4mpegpipe,\
image2,png_pipe,apng,jpeg_pipe,webp_pipe,webp_anim,bmp_pipe,gif,gif_pipe,tiff_pipe,jpegxl_pipe,jpegxl_anim,qoi_pipe,ico,\
wav,w64,aiff,caf,au,flac,mp3,ogg,aac,ac3,eac3,dts,amr,ape,wv,tta,mpc,mpc8";

/// ffmpeg / ffprobe arguments that go before every `-i` of a `local_input`.
pub const LOCAL_ONLY: [&str; 4] = ["-protocol_whitelist", "file", "-format_whitelist", FORMATS];

/// An ffmpeg input for a local file. Paths come from project files, so only existing
/// regular files are accepted, and they are passed with the `file:` protocol (used together
/// with `LOCAL_ONLY`) so they can't be read as a URL or an option.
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

/// The path of a table or shape file for reading it whole: like `local_input`, and no bigger
/// than `max` bytes (a project can name any file, also a pipe or a device).
pub fn local_file(path: &Path, max: u64) -> Result<PathBuf> {
    if crate::platform::is_network_path(path) {
        return Err(anyhow!("{} is a network path", path.display()));
    }
    let p = crate::platform::canonicalize(path).with_context(|| format!("{} not found", path.display()))?;
    let m = std::fs::metadata(&p)?;
    if !m.is_file() || crate::platform::is_network_path(&p) {
        return Err(anyhow!("{} is not a local file", p.display()));
    }
    if m.len() > max {
        return Err(anyhow!("{} is too big ({} MB)", p.display(), m.len() >> 20));
    }
    Ok(p)
}

/// The bytes of a small `local_file`, never more than `max`, whatever size it claims to have
/// (files in /proc say 0).
pub fn read_local(path: &Path, max: u64) -> Result<Vec<u8>> {
    use std::io::Read;
    let p = local_file(path, max)?;
    let mut b = Vec::new();
    std::fs::File::open(&p)?.take(max.saturating_add(1)).read_to_end(&mut b)?;
    if b.len() as u64 > max {
        return Err(anyhow!("{} is too big", p.display()));
    }
    Ok(b)
}

/// The size of a HEIC / AVIF picture that is kept as several streams: a phone's photo is cut
/// into tiles, and what is see-through is a picture of its own. (None: one stream, or an
/// ffmpeg that doesn't know of such groups.)
fn grouped(path: &Path, input: &str) -> Option<(u32, u32)> {
    let e = path.extension()?.to_str()?.to_ascii_lowercase();
    if !["heic", "heif", "avif"].contains(&e.as_str()) {
        return None;
    }
    let out = Command::new(super::tool("ffprobe")).args(LOCAL_ONLY).args(["-v", "error", "-show_stream_groups", "-of", "json", "-i"]).arg(input).stdin(Stdio::null()).output().ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let g = v["stream_groups"].get(0)?;
    let size = |v: &serde_json::Value| Some((v["width"].as_u64()? as u32, v["height"].as_u64()? as u32));
    size(&g["components"][0]).or_else(|| size(&g["streams"][0]))
}

/// ffmpeg arguments for a filter on the picture of a file, `grouped` or not.
fn filter(grouped: bool, vf: &str) -> [String; 2] {
    if grouped { ["-filter_complex".into(), format!("[0:g:0]{vf}")] } else { ["-vf".into(), vf.into()] }
}

pub fn probe(path: &Path) -> Result<Info> {
    let input = local_input(path)?;
    let out = Command::new(super::tool("ffprobe"))
        .args(LOCAL_ONLY)
        .args(["-v", "error", "-show_entries", "stream=codec_type,width,height,avg_frame_rate,r_frame_rate,start_time,channels,channel_layout:stream_tags=language,title:stream_disposition=default:format=duration,start_time", "-of", "json", "-i"])
        .arg(&input)
        .stdin(Stdio::null())
        .output()
        .context("running ffprobe (is ffmpeg installed?)")?;
    if !out.status.success() {
        return Err(anyhow!("ffprobe: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    let mut info = Info { duration: v["format"]["duration"].as_str().and_then(|s| s.parse().ok()).unwrap_or(0.0), ..Default::default() };
    let secs = |v: &serde_json::Value| v["start_time"].as_str().and_then(|s| s.parse::<f64>().ok()).filter(|t| t.is_finite());
    for s in v["streams"].as_array().into_iter().flatten() {
        if s["codec_type"] == "audio" {
            let text = |v: &serde_json::Value| v.as_str().unwrap_or("").chars().filter(|c| !c.is_control()).take(60).collect::<String>();
            let (n, layout) = (s["channels"].as_u64().unwrap_or(0).min(64) as usize, text(&s["channel_layout"]));
            let language = Some(text(&s["tags"]["language"])).filter(|l| l != "und").unwrap_or_default();
            let offset = secs(s).map_or(0.0, |a| (a - secs(&v["format"]).unwrap_or(0.0)).clamp(0.0, 10.0));
            info.tracks.push(Track { channels: hear::layout(&layout, n), layout, language, title: text(&s["tags"]["title"]), default: s["disposition"]["default"] == 1, offset });
        }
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
                info.audio_offset = info.tracks.last().map_or(0.0, |t| t.offset);
            }
            // (an icon has a picture for each size, and ffmpeg takes the largest)
            Some("video") if super::is_image(path) => {
                let (w, h) = (s["width"].as_u64().unwrap_or(0) as u32, s["height"].as_u64().unwrap_or(0) as u32);
                if w as u64 * h as u64 > info.width as u64 * info.height as u64 {
                    (info.width, info.height) = (w, h);
                }
            }
            _ => {}
        }
    }
    if let Some((w, h)) = grouped(path, &input) {
        (info.width, info.height, info.grouped) = (w, h, true);
    }
    Ok(info)
}

/// The audio of a video file, at 48 kHz stereo. A file without audio gives silence of the
/// video's length, so a silent clip can still be played as a (visual-only) sample.
pub fn extract_audio(path: &Path, hear: Hear, budget: Option<&mut crate::audio::Budget>) -> Result<AudioBuf> {
    const SR: u32 = 48_000;
    let info = probe(path)?;
    let mut limit = Vec::new();
    if let Some(b) = budget {
        // no more than the length it says it has (an hour, if it doesn't): stereo, held twice
        let secs = if info.duration > 0.0 { info.duration + 1.0 } else { 3600.0 };
        b.take((secs * SR as f64 * 16.0) as u64)?;
        limit = vec!["-t".to_string(), format!("{secs:.3}")];
    }
    if !info.has_audio {
        let n = ((info.duration.max(0.1)) * SR as f64) as usize;
        return Ok(AudioBuf { channels: vec![vec![0.0; n]], sample_rate: SR });
    }
    let input = local_input(path)?;
    let out = Command::new(super::tool("ffmpeg"))
        .args(["-v", "error", "-nostdin"])
        .args(LOCAL_ONLY)
        .arg("-i")
        .arg(&input)
        .args(&limit)
        .args(hear.args(&info.tracks)?)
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
pub fn extract_audio_range(path: &Path, start: f64, dur: f64, hear: Hear) -> Result<AudioBuf> {
    const SR: u32 = 48_000;
    let input = local_input(path)?;
    let out = Command::new(super::tool("ffmpeg"))
        .args(LOCAL_ONLY)
        .args(["-v", "error", "-nostdin", "-ss", &format!("{:.6}", start.max(0.0)), "-i"])
        .arg(&input)
        .args(hear.args_for(path)?)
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
    // (some pictures can't be read from a time on, not even from 0)
    let still = super::is_image(path) && !path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gif"));
    let seek = if secs > 0.0 && !still { vec!["-ss".to_string(), format!("{secs:.3}")] } else { vec![] };
    let vf = format!("scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2");
    let out = Command::new(super::tool("ffmpeg"))
        .args(LOCAL_ONLY)
        .args(["-v", "error", "-nostdin"])
        .args(seek)
        .arg("-i")
        .arg(&input)
        .args(filter(grouped(path, &input).is_some(), &vf))
        .args(["-frames:v", "1", "-an", "-f", "rawvideo", "-pix_fmt", "rgba", "-"])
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
#[derive(Clone)]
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

/// Complete JPEGs at the start of `buf` and how many bytes they took (resyncs on SOI).
fn split_jpegs(buf: &[u8]) -> (Vec<Arc<[u8]>>, usize) {
    let mut start = 0;
    let mut out = Vec::new();
    loop {
        while start + 1 < buf.len() && !(buf[start] == 0xFF && buf[start + 1] == 0xD8) {
            start += 1;
        }
        match jpeg_len(&buf[start..]) {
            Some(len) => {
                out.push(Arc::<[u8]>::from(&buf[start..start + len]));
                start += len;
            }
            None => break,
        }
    }
    (out, start)
}

/// `split_jpegs` for PNGs, which pictures are kept as: what is see-through stays so.
fn split_pngs(buf: &[u8]) -> (Vec<Arc<[u8]>>, usize) {
    let mut start = 0;
    let mut out = Vec::new();
    while let Some(len) = png_len(&buf[start..]) {
        out.push(Arc::<[u8]>::from(&buf[start..start + len]));
        start += len;
    }
    (out, start)
}

/// Length of the complete PNG at the start of `b`, or None if it isn't one or more is needed.
fn png_len(b: &[u8]) -> Option<usize> {
    if !b.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let mut i = 8usize;
    loop {
        // length, kind, data, checksum
        let head = b.get(i..i + 8)?;
        let len = u32::from_be_bytes([head[0], head[1], head[2], head[3]]) as usize;
        i = i.checked_add(len)?.checked_add(12)?;
        if i > b.len() {
            return None;
        }
        if &head[4..] == b"IEND" {
            return Some(i);
        }
    }
}

fn decode_png(data: &[u8]) -> Option<Image> {
    let i = image::load_from_memory_with_format(data, image::ImageFormat::Png).ok()?.into_rgba8();
    let mut img = Image { w: i.width(), h: i.height(), px: i.into_raw() };
    spread_edges(&mut img);
    Some(img)
}

/// The colour of an edge goes on into the see-through pixels beside it, so that drawing the
/// picture larger or turned leaves no dark rim.
fn spread_edges(img: &mut Image) {
    if img.px.chunks_exact(4).all(|p| p[3] > 0) {
        return;
    }
    let (w, h, from) = (img.w as i32, img.h as i32, img.px.clone());
    for (i, o) in img.px.chunks_exact_mut(4).enumerate().filter(|(_, o)| o[3] == 0) {
        let (x, y) = (i as i32 % w, i as i32 / w);
        let near = [(-1, 0), (1, 0), (0, -1), (0, 1), (-1, -1), (1, 1), (-1, 1), (1, -1)].iter().find_map(|(dx, dy)| {
            let (nx, ny) = (x + dx, y + dy);
            let at = (ny * w + nx) as usize * 4;
            (nx >= 0 && ny >= 0 && nx < w && ny < h && from[at + 3] > 0).then(|| [from[at], from[at + 1], from[at + 2]])
        });
        if let Some(c) = near {
            o[..3].copy_from_slice(&c);
        }
    }
}

/// Proxies are kept for preview-size decodes only (full-size renders decode the original).
const PROXY_MAX_H: u32 = 720;

pub fn proxy_dir() -> PathBuf {
    // tests decode real videos: never into the user's cache
    if cfg!(test) {
        return std::env::temp_dir().join(format!("karvus-test-proxies-{}", std::process::id()));
    }
    crate::platform::cache_base().join("karvus").join("proxies")
}

/// Where the proxy of `path` at height `h` and `fps` lives: named by a hash of the file's
/// path, size and date and the decode settings, so an edited file gets a new one.
fn proxy_path(path: &Path, h: u32, fps: f64) -> Option<PathBuf> {
    let m = crate::platform::stat(path).ok()?;
    let mtime = m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    // FNV-1a: stable across runs and builds
    let mut x: u64 = 0xcbf2_9ce4_8422_2325;
    for b in format!("{}|{}|{}|{}|{}", path.display(), m.len(), mtime, h, (fps * 1000.0).round()).bytes() {
        x = (x ^ b as u64).wrapping_mul(0x100_0000_01b3);
    }
    Some(proxy_dir().join(format!("{x:016x}.{}", if super::is_image(path) { "pngs" } else { "mjpeg" })))
}

fn save_proxy(p: &Path, frames: &[Arc<[u8]>]) {
    let Some(dir) = p.parent() else { return };
    if frames.is_empty() || std::fs::create_dir_all(dir).is_err() {
        return;
    }
    let tmp = p.with_extension("part");
    let ok = (|| -> std::io::Result<()> {
        let mut f = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
        for fr in frames {
            std::io::Write::write_all(&mut f, fr)?;
        }
        std::io::Write::flush(&mut f)
    })();
    if ok.is_ok() {
        let _ = std::fs::rename(&tmp, p);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Size of the proxy folder in bytes.
pub fn proxy_bytes() -> u64 {
    std::fs::read_dir(proxy_dir()).map(|d| d.flatten().filter_map(|e| e.metadata().ok()).map(|m| m.len()).sum()).unwrap_or(0)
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

/// Frames taken out of their JPEGs lately, of all files together: a project with a hundred files
/// takes no more memory than one with a few.
#[derive(Default)]
struct Unpacked {
    map: HashMap<(u64, usize), (Slot, u64, usize)>,
    bytes: usize,
    tick: u64,
    /// Bytes it may take besides `UNPACKED_BYTES`.
    more: usize,
}

type Slot = Arc<OnceLock<Option<Arc<Image>>>>;

const UNPACKED_BYTES: usize = 640 << 20;

fn unpacked() -> &'static Mutex<Unpacked> {
    static U: OnceLock<Mutex<Unpacked>> = OnceLock::new();
    U.get_or_init(Default::default)
}

fn next_id() -> u64 {
    static N: AtomicU64 = AtomicU64::new(0);
    N.fetch_add(1, Ordering::Relaxed)
}

impl Unpacked {
    fn slot(&mut self, key: (u64, usize)) -> Slot {
        self.tick += 1;
        let e = self.map.entry(key).or_default();
        e.1 = self.tick;
        e.0.clone()
    }
    /// A frame is there: the ones not used for longest make room for it.
    fn filled(&mut self, key: (u64, usize), bytes: usize) {
        let Some(e) = self.map.get_mut(&key) else { return };
        self.bytes += bytes - std::mem::replace(&mut e.2, bytes);
        self.fit(Some(key));
    }
    fn fit(&mut self, but: Option<(u64, usize)>) {
        while self.bytes > UNPACKED_BYTES + self.more {
            let Some(old) = self.map.iter().filter(|(k, e)| e.2 > 0 && Some(**k) != but).min_by_key(|(_, e)| e.1).map(|(k, _)| *k) else { break };
            self.bytes -= self.map.remove(&old).map_or(0, |e| e.2);
        }
    }
    fn forget(&mut self, id: u64) {
        let bytes = &mut self.bytes;
        self.map.retain(|k, e| {
            if k.0 == id {
                *bytes -= e.2;
            }
            k.0 != id
        });
    }
}

/// While an export runs: the same frames come again and again (a note plays its clip from the
/// start), so more of them are kept, unpacked and on the card. How much depends on the memory
/// that is free.
pub struct Roomy;

impl Roomy {
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        let room = (crate::platform::free_memory().unwrap_or(0) / 4).clamp(UNPACKED_BYTES as u64, 2 << 30);
        unpacked().lock().more = room as usize - UNPACKED_BYTES;
        Self::on_card(room);
        Roomy
    }
    fn on_card(room: u64) {
        if let Some(g) = super::gpu::get().filter(|_| super::gpu_in_use()) {
            g.set_room(room);
        }
    }
}

impl Drop for Roomy {
    fn drop(&mut self) {
        let mut u = unpacked().lock();
        u.more = 0;
        u.fit(None);
        drop(u);
        Self::on_card(0);
    }
}

impl Drop for Source {
    fn drop(&mut self) {
        if self.still.is_none() {
            unpacked().lock().forget(self.id);
        }
    }
}

/// Files decoded whole at the same time: each is an ffmpeg with threads and memory of its own.
struct Turn;

static BUSY: (Mutex<usize>, parking_lot::Condvar) = (Mutex::new(0), parking_lot::Condvar::new());

impl Turn {
    /// Waits for a turn; None: cancelled meanwhile.
    fn wait(cancel: &AtomicBool) -> Option<Self> {
        let most = std::thread::available_parallelism().map_or(4, |n| n.get()).div_ceil(2).max(2);
        let mut n = BUSY.0.lock();
        while *n >= most {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            BUSY.1.wait_for(&mut n, std::time::Duration::from_millis(100));
        }
        *n += 1;
        Some(Self)
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        *BUSY.0.lock() -= 1;
        BUSY.1.notify_one();
    }
}

/// One video file decoded at one size.
pub struct Source {
    pub path: PathBuf,
    pub max_h: u32,
    pub fps_cap: f64,
    state: RwLock<State>,
    /// Names its frames in `Unpacked`.
    id: u64,
    /// The one picture of a source without a file.
    still: Option<Arc<Image>>,
    cancel: AtomicBool,
    /// Decoded in pieces (`film::stream_path`), not whole.
    stream: Option<super::stream::Stream>,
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
        Arc::new(Self {
            path,
            max_h: h,
            fps_cap: 1.0,
            state: RwLock::new(State { fps: 1.0, duration: f64::INFINITY, frames: vec![Arc::from(&[0u8][..])], done: true, error: None }),
            id: next_id(),
            still: Some(Arc::new(img)),
            cancel: AtomicBool::new(false),
            stream: None,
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

    /// Whether its frames may have see-through parts: pictures do, videos don't.
    pub fn see_through(&self) -> bool {
        self.still.is_none() && super::is_image(&self.path)
    }

    /// The frame shown at `secs` into the file (clamped to the file). While the file is
    /// still decoding, the newest decoded frame stands in for frames not there yet.
    pub fn frame_at(&self, secs: f64) -> Option<Arc<Image>> {
        if let Some(i) = &self.still {
            return Some(i.clone());
        }
        let (idx, data) = if let Some(st) = &self.stream {
            let s = self.state.read();
            let (fps, dur) = (s.fps, s.duration);
            drop(s);
            st.frame(secs, fps, dur)?
        } else {
            let s = self.state.read();
            if s.frames.is_empty() || s.fps <= 0.0 {
                return None;
            }
            let i = ((secs.max(0.0) * s.fps) + 1e-6).floor() as usize;
            let i = i.min(s.frames.len() - 1);
            (i, s.frames[i].clone())
        };
        let slot = unpacked().lock().slot((self.id, idx));
        // (whoever is first decodes, the others wait for it)
        if let Some(i) = slot.get() {
            return i.clone();
        }
        let mut fresh = false;
        let img = slot.get_or_init(|| {
            let _p = crate::prof::scope("video: jpeg");
            fresh = true;
            if self.see_through() { decode_png(&data) } else { decode_jpeg(&data) }.map(Arc::new)
        });
        if let Some(i) = img.as_ref().filter(|_| fresh) {
            unpacked().lock().filled((self.id, idx), i.px.len());
        }
        img.clone()
    }

    fn decode(self: Arc<Self>) {
        let fail = |s: &Self, e: String| {
            let mut st = s.state.write();
            st.error = Some(e);
            st.done = true;
        };
        let Some(_turn) = Turn::wait(&self.cancel) else { return fail(&self, "cancelled".into()) };
        let info = match probe(&self.path) {
            Ok(i) if i.has_video => i,
            Ok(_) => return fail(&self, "no video stream".into()),
            Err(e) => return fail(&self, format!("{e:#}")),
        };
        let h = (info.height.max(2).min(self.max_h.max(2)) / 2) * 2;
        let fps = if info.fps > 0.0 { info.fps.min(self.fps_cap) } else { self.fps_cap.min(30.0) };
        let split = if self.see_through() { split_pngs } else { split_jpegs };
        {
            let mut st = self.state.write();
            st.fps = fps;
            st.duration = info.duration;
        }
        // a proxy made earlier: the same frames, read from disk without decoding the original
        let proxy = (h <= PROXY_MAX_H && crate::settings::get().video_proxies).then(|| proxy_path(&self.path, h, fps)).flatten();
        if let Some(bytes) = proxy.as_ref().and_then(|p| std::fs::read(p).ok()) {
            let (frames, _) = split(&bytes);
            if !frames.is_empty() {
                let mut st = self.state.write();
                st.frames = frames;
                st.done = true;
                return;
            }
        }
        let input = match local_input(&self.path) {
            Ok(i) => i,
            Err(e) => return fail(&self, format!("{e:#}")),
        };
        let scale = format!("scale=-2:{h}:flags=area");
        let (vf, codec): (_, &[&str]) = if self.see_through() {
            // (scaled with its colours weighed by how solid they are: no rim of what can't be seen)
            let vf = format!("format=gbrap16le,premultiply=inplace=1,{scale},unpremultiply=inplace=1");
            if info.grouped || (info.duration <= 0.0 && info.fps > 1000.0) {
                // (one picture, which `fps` would leave out: it isn't told how long it lasts. An icon
                // has no rate either: what is given as one is how finely its time is counted)
                (vf, &["-frames:v", "1", "-c:v", "png", "-pix_fmt", "rgba"])
            } else {
                (format!("fps={fps},{vf}"), &["-c:v", "png", "-pix_fmt", "rgba"])
            }
        } else {
            (format!("fps={fps},{scale}"), &["-c:v", "mjpeg", "-q:v", "3"])
        };
        let child = Command::new(super::tool("ffmpeg"))
            .args(["-v", "error", "-nostdin"])
            .args(LOCAL_ONLY)
            .arg("-i")
            .arg(&input)
            .args(["-an", "-sn"])
            .args(filter(info.grouped, &vf))
            .args(codec)
            .args(["-f", "image2pipe", "-"])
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
            let (new, start) = split(&buf);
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
        let ok = status.as_ref().is_ok_and(|s| s.success()) && !self.cancel.load(Ordering::Relaxed);
        if let (true, Some(p)) = (ok, &proxy) {
            let frames = self.state.read().frames.clone();
            save_proxy(p, &frames);
        }
        let mut st = self.state.write();
        st.done = true;
        if st.frames.is_empty() && !self.cancel.load(Ordering::Relaxed) {
            st.error = Some(if err.trim().is_empty() { format!("ffmpeg decoded no frames ({status:?})") } else { err.trim().to_string() });
        }
    }

    /// A long file read in pieces: learn its size and rate, then decode what is asked for
    /// until the source is dropped from the cache (or `stop`).
    fn run_stream(self: Arc<Self>) {
        let info = probe(&self.path).and_then(|i| if i.has_video { Ok(i) } else { Err(anyhow!("no video stream")) }).and_then(|i| Ok((i, local_input(&self.path)?)));
        let (info, input) = match info {
            Ok(x) => x,
            Err(e) => {
                let mut st = self.state.write();
                st.error = Some(format!("{e:#}"));
                st.done = true;
                return;
            }
        };
        let h = (info.height.max(2).min(self.max_h.max(2)) / 2) * 2;
        let fps = if info.fps > 0.0 { info.fps.min(self.fps_cap) } else { self.fps_cap.min(30.0) };
        {
            let mut st = self.state.write();
            st.fps = fps;
            st.duration = info.duration;
            st.done = true;
        }
        let Some(s) = &self.stream else { return };
        s.run(&input, h, fps, &self.cancel, |bytes| split_jpegs(bytes).0);
    }

    /// End a streaming source's decoding (an export's own sources).
    pub fn stop(&self) {
        self.cancel.store(true, Ordering::Relaxed);
        if let Some(s) = &self.stream {
            s.wake();
        }
    }

    /// Whether a streaming source is still fetching what was last asked of it.
    pub fn fetching(&self) -> bool {
        self.stream.as_ref().is_some_and(|s| s.busy())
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
pub struct VideoCache {
    map: Mutex<HashMap<Key, Arc<Source>>>,
    /// Decode height and frame-rate cap of the live preview.
    preview_h: AtomicU32,
    preview_fps: AtomicU32,
}

impl Default for VideoCache {
    fn default() -> Self {
        Self { map: Default::default(), preview_h: AtomicU32::new(PREVIEW_H), preview_fps: AtomicU32::new(PREVIEW_FPS as u32) }
    }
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
        if let Some(file) = super::film::streamed(path) {
            let s = Self::open_stream(file, max_h, fps_cap, false);
            map.insert(key, s.clone());
            return s;
        }
        if let Some(t) = super::text::source_text(path) {
            let s = Source::image(super::text::render(&t, max_h.min(1080)), path.to_path_buf());
            map.insert(key, s.clone());
            return s;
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
            id: next_id(),
            still: None,
            cancel: AtomicBool::new(false),
            stream: None,
        });
        map.insert(key, s.clone());
        let t = s.clone();
        std::thread::spawn(move || t.decode());
        s
    }

    fn open_stream(file: &Path, max_h: u32, fps_cap: f64, exact: bool) -> Arc<Source> {
        let s = Arc::new(Source {
            path: file.to_path_buf(),
            max_h,
            fps_cap,
            state: RwLock::new(State::default()),
            id: next_id(),
            still: None,
            cancel: AtomicBool::new(false),
            stream: Some(super::stream::Stream::new(exact)),
        });
        let t = s.clone();
        std::thread::spawn(move || t.run_stream());
        s
    }

    /// `get` for renders: a streaming source of its own whose frames are waited for (the
    /// preview's may stand in with the nearest one it has). `Source::stop` it when done.
    pub fn get_exact(&self, path: &Path, max_h: u32, fps_cap: f64) -> Arc<Source> {
        match super::film::streamed(path) {
            Some(file) => Self::open_stream(file, max_h, fps_cap, true),
            None => self.get(path, max_h, fps_cap),
        }
    }

    /// Whether a file is better read in pieces than kept whole (as JPEGs) by a render at height
    /// `h`: an hour of footage a sampler takes a few notes from.
    pub fn is_long(path: &Path, h: u32, fps_cap: f64) -> bool {
        const MOST: f64 = (512 << 20) as f64;
        super::is_video(path) && super::film::streamed(path).is_none() && probe(path).is_ok_and(|i| {
            let h = i.height.min(h) as f64;
            let shape = i.width as f64 / i.height.max(1) as f64;
            // (about a bit and a half a pixel)
            i.has_video && i.duration * i.fps.min(fps_cap).max(1.0) * h * h * shape * 0.18 > MOST
        })
    }

    /// `get_exact`, in pieces whatever the path says.
    pub fn get_long(path: &Path, max_h: u32, fps_cap: f64) -> Arc<Source> {
        Self::open_stream(path, max_h, fps_cap, true)
    }

    /// Preview-size source.
    pub fn preview(&self, path: &Path) -> Arc<Source> {
        let (h, fps) = self.preview_size();
        self.get(path, h, fps as f64)
    }

    /// Decode height and frame-rate cap of the live preview.
    pub fn preview_size(&self) -> (u32, u32) {
        (self.preview_h.load(Ordering::Relaxed), self.preview_fps.load(Ordering::Relaxed))
    }

    /// Change the preview's decode size. Sources at the old size are forgotten (and stop
    /// decoding unless an export still holds them); the next frames decode again.
    pub fn set_preview(&self, h: u32, fps: u32) {
        let (h, fps) = (h.max(2), fps.max(1));
        let old = self.preview_size();
        if old == (h, fps) {
            return;
        }
        self.preview_h.store(h, Ordering::Relaxed);
        self.preview_fps.store(fps, Ordering::Relaxed);
        self.map.lock().retain(|k, s| {
            let stale = (k.1, k.2) == old;
            // held only by the map (and its decode thread): nobody else needs it
            if stale && Arc::strong_count(s) <= 2 {
                s.stop();
            }
            !stale
        });
    }

    /// Look at a file again: it wasn't there before.
    pub fn forget(&self, path: &Path) {
        self.map.lock().retain(|k, s| {
            let gone = k.0 == path || k.0.to_str().and_then(|p| p.strip_prefix("stream:")).is_some_and(|p| Path::new(p) == path);
            if gone {
                s.stop();
            }
            !gone
        });
    }

    /// Forget sources whose file isn't in `keep` (stops their decoding).
    pub fn retain_paths(&self, keep: &[PathBuf]) {
        self.map.lock().retain(|k, s| {
            let ok = keep.contains(&k.0);
            if !ok {
                s.stop();
            }
            ok
        });
    }

    /// Drop sources decoded at a size other than the preview's (after an export).
    pub fn drop_export_sizes(&self) {
        let (h, fps) = self.preview_size();
        self.map.lock().retain(|k, s| {
            let ok = k.1 == h && k.2 == fps;
            if !ok {
                s.stop();
            }
            ok
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn small_files_are_read_within_bounds() {
        let p = std::env::temp_dir().join(format!("karvus-bounds-{}", std::process::id()));
        std::fs::write(&p, [7; 100]).unwrap();
        assert_eq!(read_local(&p, 100).unwrap().len(), 100);
        assert!(read_local(&p, 99).is_err());
        let _ = std::fs::remove_file(p);
        // says it is empty
        #[cfg(target_os = "linux")]
        assert!(read_local(Path::new("/proc/self/status"), 10).is_err());
    }

    /// Frames of all files share one budget: the ones not used for longest go, and a closed file's.
    #[test]
    fn unpacked_frames_stay_in_bounds() {
        let mut u = Unpacked::default();
        let part = UNPACKED_BYTES / 10;
        for i in 0..30 {
            u.slot((i % 3, i as usize));
            u.filled((i % 3, i as usize), part);
            u.slot((0, 0));
            assert!(u.bytes <= UNPACKED_BYTES);
        }
        assert_eq!(u.map.len(), 10);
        // more room for a while
        u.more = part * 5;
        for i in 30..50 {
            u.slot((i % 3, i as usize));
            u.filled((i % 3, i as usize), part);
        }
        assert_eq!(u.map.len(), 15);
        u.more = 0;
        u.slot((0, 0));
        u.filled((0, 0), part);
        u.slot((2, 29));
        u.filled((2, 29), part);
        assert_eq!(u.map.len(), 10);
        u.fit(None);
        assert!(u.map.contains_key(&(0, 0)) && u.map.contains_key(&(2, 29)) && !u.map.contains_key(&(1, 1)));
        for id in 0..3 {
            u.forget(id);
        }
        assert_eq!((u.bytes, u.map.len()), (0, 0));
    }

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

    /// A playlist can't make ffmpeg open the files it names, whatever it is called.
    #[test]
    fn playlists_are_refused() {
        let tmp = crate::video::TempFile::new("karvus_playlist", "d").unwrap();
        let dir = tmp.0.with_extension("dir");
        std::fs::create_dir_all(&dir).unwrap();
        let ts = dir.join("other.ts");
        let made = Command::new(crate::video::tool("ffmpeg")).args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=s=64x64:d=1", "-c:v", "mpeg2video"]).arg(&ts).status();
        if !made.is_ok_and(|s| s.success()) {
            eprintln!("no ffmpeg: skipped");
            return;
        }
        assert!(probe(&ts).unwrap().has_video);
        let name = ts.display();
        let hls = format!("#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:1.0,\n{name}\n#EXT-X-ENDLIST\n");
        let dash = format!(r#"<?xml version="1.0"?><MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT1S" profiles="urn:mpeg:dash:profile:full:2011"><Period><AdaptationSet mimeType="video/mp4"><Representation id="1" bandwidth="1" width="64" height="64"><BaseURL>{name}</BaseURL></Representation></AdaptationSet></Period></MPD>"#);
        let concat = "ffconcat version 1.0\nfile other.ts\n".to_string();
        for (file, text) in [("a.m3u8", &hls), ("a.mp4", &dash), ("a.mpd", &dash), ("b.mp4", &concat)] {
            let p = dir.join(file);
            std::fs::write(&p, text).unwrap();
            assert!(probe(&p).is_err(), "{file} was probed");
            assert!(grab_frame(&p, 0.0, 16, 16).is_err(), "{file} was decoded");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Everything the file dialogs offer still opens.
    #[test]
    fn media_files_are_accepted() {
        let tmp = crate::video::TempFile::new("karvus_media", "d").unwrap();
        let dir = tmp.0.with_extension("dir");
        std::fs::create_dir_all(&dir).unwrap();
        let mut tried = 0;
        for ext in crate::video::picture_ext().into_iter().chain(["wav", "aif", "aiff", "flac", "mp3", "ogg", "oga", "opus", "m4a", "caf"]) {
            let p = dir.join(format!("x.{ext}"));
            let sound = !crate::video::picture_ext().contains(&ext);
            let mut c = Command::new(crate::video::tool("ffmpeg"));
            c.args(["-v", "error", "-y", "-f", "lavfi", "-i", if sound { "sine=d=1:r=48000" } else { "testsrc=s=64x64:d=1:r=25" }]);
            if crate::video::is_image(&p) {
                c.args(["-frames:v", "1"]);
            }
            // (an ffmpeg without this encoder: nothing to try)
            if !c.arg(&p).stderr(Stdio::null()).status().is_ok_and(|s| s.success()) {
                eprintln!("{ext}: not made, skipped");
                continue;
            }
            let i = probe(&p).unwrap_or_else(|e| panic!("{ext}: {e:#}"));
            assert!(if sound { i.has_audio } else { i.has_video }, "{ext}");
            tried += 1;
        }
        eprintln!("{tried} kinds of files opened");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn decoded(p: &Path, h: u32) -> Arc<Source> {
        let s = VideoCache::default().get(p, h, 30.0);
        s.wait();
        s
    }

    fn at(i: &Image, x: f32, y: f32) -> [u8; 4] {
        let (x, y) = ((x * i.w as f32) as usize, (y * i.h as f32) as usize);
        i.px[(y * i.w as usize + x) * 4..][..4].try_into().unwrap()
    }

    fn near(a: [u8; 4], b: [u8; 4]) -> bool {
        a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 12)
    }

    const RED: [u8; 4] = [255, 0, 0, 255];
    const BLUE: [u8; 4] = [0, 0, 255, 255];

    /// Pictures of every kind there is an encoder for, left half red, right half blue: decoded
    /// as the video shows them, and as a thumbnail. Those that can be see-through stay so.
    #[test]
    fn pictures_of_every_kind() {
        let tmp = crate::video::TempFile::new("karvus_pictures", "d").unwrap();
        let dir = tmp.0.with_extension("dir");
        std::fs::create_dir_all(&dir).unwrap();
        let halves = "color=red:s=64x64:d=1:r=1,format=rgba,drawbox=x=32:w=32:h=64:color=blue:t=fill";
        // (a red disc on nothing)
        let disc = "color=red:s=64x64:d=1:r=1,format=rgba,geq=r=255:g=0:b=0:a='255*lt(hypot(X-32,Y-32),20)'";
        let make = |src: &str, more: &[&str], p: &Path| Command::new(crate::video::tool("ffmpeg")).args(["-v", "error", "-y", "-f", "lavfi", "-i", src, "-frames:v", "1"]).args(more).arg(p).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
        let mut made = Vec::new();
        for ext in crate::video::IMAGE_EXT {
            // (also with an ending in capitals, as cameras write it)
            let p = dir.join(format!("halves.{}", ext.to_uppercase()));
            if !make(halves, &[], &p) {
                eprintln!("{ext}: not made, skipped");
                continue;
            }
            assert!(crate::video::is_image(&p));
            let s = decoded(&p, 32);
            assert_eq!(s.error(), None, "{ext}");
            let i = s.frame_at(0.0).unwrap_or_else(|| panic!("{ext}: no picture"));
            assert_eq!((i.w, i.h), (32, 32), "{ext}");
            assert!(near(at(&i, 0.2, 0.5), RED) && near(at(&i, 0.8, 0.5), BLUE), "{ext}: {:?} {:?}", at(&i, 0.2, 0.5), at(&i, 0.8, 0.5));
            let g = grab_frame(&p, 0.0, 32, 32).unwrap_or_else(|e| panic!("{ext}: {e:#}"));
            assert!(near(at(&g, 0.2, 0.5), RED), "{ext}: thumbnail");
            made.push(ext);
            if ["png", "webp", "tiff", "tga", "qoi", "gif", "ico"].contains(&ext) {
                let p = dir.join(format!("disc.{ext}"));
                // (a GIF needs a palette with a see-through colour)
                let src = if ext == "gif" { format!("{disc},split[a][b];[a]palettegen[p];[b][p]paletteuse") } else { disc.to_string() };
                // (by itself ffmpeg makes an animation of a WebP, which older ones can't read)
                let more: &[&str] = if ext == "webp" { &["-c:v", "libwebp"] } else { &[] };
                assert!(make(&src, more, &p), "{ext}");
                let s = decoded(&p, 32);
                assert_eq!(s.error(), None, "{ext}: see-through");
                let i = s.frame_at(0.0).unwrap_or_else(|| panic!("{ext}: no see-through picture"));
                assert_eq!(at(&i, 0.05, 0.05)[3], 0, "{ext}: the corner is see-through");
                assert!(near(at(&i, 0.5, 0.5), RED), "{ext}");
                // no dark rim where the edge was scaled
                for p in i.px.chunks_exact(4).filter(|p| p[3] > 40) {
                    assert!(p[0] > 200, "{ext}: a dark rim {p:?}");
                }
            }
        }
        eprintln!("opened: {}", made.join(" "));
        assert!(made.is_empty() || made.len() >= 8, "{made:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A phone's HEIC (in tiles), a see-through AVIF (its opacity is a second picture), a photo
    /// taken with the phone upright, a wrong ending, and files that are damaged or no pictures.
    #[test]
    fn pictures_with_quirks() {
        let tmp = crate::video::TempFile::new("karvus_quirks", "d").unwrap();
        let dir = tmp.0.with_extension("dir");
        std::fs::create_dir_all(&dir).unwrap();
        let put = |name: &str, b: &[u8]| {
            let p = dir.join(name);
            std::fs::write(&p, b).unwrap();
            p
        };
        let heic = put("photo.heic", include_bytes!("testdata/tiles.heic"));
        let avif = put("cut.avif", include_bytes!("testdata/see_through.avif"));
        // (an older ffmpeg knows no groups of streams)
        if Command::new(crate::video::tool("ffprobe")).args(["-v", "error", "-show_stream_groups"]).arg(&heic).output().is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("STREAM_GROUP")) {
            let i = probe(&heic).unwrap();
            assert_eq!((i.width, i.height), (1200, 800), "the whole picture, not a tile");
            let i = decoded(&heic, 400).frame_at(0.0).unwrap();
            assert_eq!((i.w, i.h), (600, 400));
            assert!(near(at(&i, 0.01, 0.01), RED) && near(at(&i, 0.45, 0.99), RED) && near(at(&i, 0.99, 0.99), BLUE));
            assert!(near(at(&grab_frame(&heic, 0.0, 60, 40).unwrap(), 0.9, 0.9), BLUE));
            let i = decoded(&avif, 100).frame_at(0.0).unwrap();
            assert!(at(&i, 0.02, 0.02)[3] < 5 && near(at(&i, 0.5, 0.5), RED), "{:?}", at(&i, 0.02, 0.02));
        } else {
            eprintln!("ffmpeg without stream groups: tiles skipped");
        }
        // JPEG: left red, right blue, with a note that it is to be turned a quarter
        let mut j = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_fn(64, 32, |x, _| image::Rgb(if x < 32 { [255, 0, 0] } else { [0, 0, 255] })).write_to(&mut j, image::ImageFormat::Jpeg).unwrap();
        let j = j.into_inner();
        let exif = b"\xff\xe1\x00\x22Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0";
        let turned = put("upright.jpg", &[&j[..2], exif, &j[2..]].concat());
        let i = decoded(&turned, 64).frame_at(0.0).unwrap();
        assert!(i.h > i.w && near(at(&i, 0.5, 0.1), RED) && near(at(&i, 0.5, 0.9), BLUE), "{}x{}", i.w, i.h);
        // what it is counts, not what it is called
        assert!(decoded(&put("really_a_jpeg.png", &j), 32).frame_at(0.0).is_some());
        // nothing to see, said without a crash
        for p in [put("empty.png", b""), put("words.png", b"not a picture"), put("cut_off.jpg", &j[..40]), put("half.heic", &include_bytes!("testdata/tiles.heic")[..600])] {
            let s = decoded(&p, 32);
            assert!(s.frame_at(0.0).is_none() && s.error().is_some(), "{}", p.display());
        }
        assert!(crate::video::unreadable_image(Path::new("a/logo.SVG")).is_some_and(|s| s.contains(".svg") && s.contains("PNG")));
        assert!(crate::video::IMAGE_EXT.iter().all(|e| crate::video::unreadable_image(Path::new(&format!("a.{e}"))).is_none()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn proxies_are_reused() {
        let tmp = crate::video::TempFile::new("karvus_proxy_src", "d").unwrap();
        let dir = tmp.0.with_extension("dir");
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("clip.mp4");
        let ok = std::process::Command::new(crate::video::tool("ffmpeg"))
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc2=s=320x240:r=10:d=1", "-pix_fmt", "yuv420p"])
            .arg(&src)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!("no ffmpeg: skipped");
            return;
        }
        let wait = |s: &Arc<Source>| {
            for _ in 0..500 {
                if s.done() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        };
        let a = VideoCache::default().get(&src, 120, 10.0);
        wait(&a);
        let n = a.frame_count();
        assert!(n >= 9, "{n}");
        let proxy = proxy_path(&src, 120, a.fps()).unwrap();
        assert!(proxy.exists(), "the decode left a proxy");
        // a fresh cache reads the proxy: the same frames
        let b = VideoCache::default().get(&src, 120, 10.0);
        wait(&b);
        assert_eq!(b.frame_count(), n);
        assert!(b.frame_at(0.5).is_some());
        // a full-size decode makes none
        assert!(proxy_path(&src, 1080, a.fps()).is_some_and(|p| !p.exists()));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_file(&proxy);
    }

    #[test]
    fn preview_quality_changes_the_decode_size() {
        let c = VideoCache::default();
        let p = Path::new("color:#ff0000");
        let a = c.preview(p);
        assert_eq!(c.preview_size(), (PREVIEW_H, PREVIEW_FPS as u32));
        assert!(Arc::ptr_eq(&a, &c.preview(p)), "same size: same source");
        c.set_preview(720, 60);
        assert_eq!(c.preview_size(), (720, 60));
        assert!(!Arc::ptr_eq(&a, &c.preview(p)), "a new size decodes again");
        assert_eq!(c.map.lock().len(), 1, "the old size is forgotten");
        // export sizes are dropped, the preview's kept
        let _e = c.get(p, 1080, 30.0);
        c.drop_export_sizes();
        assert_eq!(c.map.lock().keys().map(|k| k.1).collect::<Vec<_>>(), vec![720]);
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
