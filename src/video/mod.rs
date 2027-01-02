//! Video: notes and audio clips drive video cells on a grid, grid layouts (scenes) change
//! over the song with transitions, every cell has its own effect chain, and the result is
//! previewed live and exported to a video file through ffmpeg.
//!
//! - `media`: ffmpeg / ffprobe I/O and the frame cache (frames are held as JPEG).
//! - `model`: per-track video settings, scenes, cues (saved with the project).
//! - `fx`: the video effect table (the UI is generated from it).
//! - `fxlib`: the big effect library (a crate), as effects like the others.
//! - `mask`: outlines drawn on a clip.
//! - `snap`: a plain-data snapshot of everything the compositor needs (Send, cheap).
//! - `compose`: the CPU compositor (the reference), and the plan both compositors draw from.
//! - `gpu`: the GPU compositor (wgpu), used when Settings allow it and an adapter works.
//! - `hear`: which sound track and speakers of a file to take (5.1, several languages).
//! - `hwenc`: hardware H.264 / H.265 encoders (NVENC, QSV, AMF, VA-API), probed once.
//! - `film`: the Video mode's timeline (footage, text and the song's picture on tracks).
//! - `stream`: long files decoded in pieces, as they are needed.
//! - `export`: offline render to a video file.
//! - `yuv`: frames as video files keep them.
//! - `timemap`: sample-editor edits applied to the picture (cut / reverse / stretch).

pub mod compose;
pub mod export;
pub mod film;
pub mod fx;
pub mod fxgpu;
pub mod fxlib;
pub mod gpu;
pub mod hear;
pub mod hwenc;
pub mod marks;
pub mod mask;
pub mod matchmove;
pub mod media;
pub mod lut;
pub mod model;
pub mod formula;
pub mod motion;
pub mod scopes;
pub mod snap;
pub mod space;
pub mod stream;
pub mod sound;
pub mod study;
pub mod text;
pub mod textfx;
pub mod track;
pub mod captions;
pub mod timemap;
pub mod yuv;
pub mod unpack;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// The GPU compositor failed once: the CPU draws from then on (until the next start).
static GPU_FAILED: AtomicBool = AtomicBool::new(false);

/// Whether frames are drawn on the GPU now.
pub fn gpu_in_use() -> bool {
    crate::settings::get().video_gpu && !GPU_FAILED.load(Ordering::Relaxed) && gpu::get().is_some()
}

fn gpu_failed(e: &anyhow::Error) {
    if !GPU_FAILED.swap(true, Ordering::Relaxed) {
        crate::log::say!("video", "GPU video failed ({e:#}); drawing on the CPU from now on");
    }
}

/// Draw the frame at song time `t` (seconds) into `out` (any size): on the GPU when Settings
/// allow it and it works, else with the CPU compositor.
pub fn render<'a>(snap: &snap::VideoSnap, t: f64, out: &mut media::Image, frames: impl Into<compose::Frames<'a>>) {
    let frames = frames.into();
    if gpu_in_use() {
        if let Some(g) = gpu::get() {
            match g.render(snap, t, out, frames) {
                // (a part of it may have failed)
                Ok(()) if !GPU_FAILED.load(Ordering::Relaxed) => {
                    fxgpu::frame_end();
                    return;
                }
                Ok(()) => {}
                Err(e) => gpu_failed(&e),
            }
        }
    }
    compose::render(snap, t, out, frames);
    fxgpu::frame_end();
}

/// `render` for a video file, as `yuv::from_rgba` has it (both sides even).
pub fn render_yuv<'a>(snap: &snap::VideoSnap, t: f64, (w, h): (u32, u32), out: &mut Vec<u8>, frames: impl Into<compose::Frames<'a>>) {
    let frames = frames.into();
    if let Some(g) = gpu::get().filter(|g| gpu_in_use() && g.takes_yuv((w, h))) {
        match g.render_yuv(snap, t, (w, h), out, frames) {
            Ok(()) if !GPU_FAILED.load(Ordering::Relaxed) => {
                fxgpu::frame_end();
                return;
            }
            Ok(()) => {}
            Err(e) => gpu_failed(&e),
        }
    }
    let mut img = media::Image::new(w, h);
    render(snap, t, &mut img, frames);
    yuv::from_rgba(&img, out);
}

pub const VIDEO_EXT: [&str; 10] = ["mp4", "mkv", "webm", "mov", "avi", "m4v", "flv", "wmv", "mpg", "mpeg"];

pub fn is_video(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).map(|e| VIDEO_EXT.contains(&e.to_ascii_lowercase().as_str())).unwrap_or(false)
}

/// Still or animated pictures a cell can show (no sound): ffmpeg reads them like a video.
pub const IMAGE_EXT: [&str; 14] = ["png", "jpg", "jpeg", "webp", "bmp", "gif", "tif", "tiff", "avif", "heic", "heif", "tga", "qoi", "ico"];

/// Kinds of pictures people have that ffmpeg can't read (or only some builds of it).
const OTHER_IMAGES: [&str; 14] = ["svg", "svgz", "psd", "psb", "xcf", "kra", "ai", "eps", "jxl", "raw", "dng", "cr2", "nef", "arw"];

/// Why a picture of this kind can't be imported, if it is one that can't.
pub fn unreadable_image(p: &Path) -> Option<String> {
    let e = p.extension()?.to_str()?.to_ascii_lowercase();
    OTHER_IMAGES.contains(&e.as_str()).then(|| format!("Karvus can't open .{e} pictures: save {} as a PNG and import that", p.file_name().unwrap_or_default().to_string_lossy()))
}

pub fn is_image(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).map(|e| IMAGE_EXT.contains(&e.to_ascii_lowercase().as_str())).unwrap_or(false)
}

/// Every file type an instrument can send as its picture.
pub fn picture_ext() -> Vec<&'static str> {
    VIDEO_EXT.iter().chain(IMAGE_EXT.iter()).copied().collect()
}

/// A solid colour as a picture source: stored in the project like a file path.
pub fn color_source(rgb: [u8; 3]) -> std::path::PathBuf {
    format!("color:#{:02x}{:02x}{:02x}", rgb[0], rgb[1], rgb[2]).into()
}

/// The colour of a `color_source` path.
pub fn source_color(p: &Path) -> Option<[u8; 3]> {
    let hex = p.to_str()?.strip_prefix("color:#")?;
    if hex.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(hex, 16).ok()?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

/// A source made by Karvus (a colour or text), not a file.
pub fn is_generated(p: &Path) -> bool {
    source_color(p).is_some() || text::is_text(p)
}

/// Short name of a source for the UI.
pub fn source_label(p: &Path) -> String {
    if let Some(t) = text::source_text(p) {
        let first = t.text.lines().next().unwrap_or_default();
        return format!("Text: {}", if first.chars().count() > 24 { format!("{}…", first.chars().take(24).collect::<String>()) } else { first.to_string() });
    }
    match source_color(p) {
        Some(c) => format!("Colour #{:02x}{:02x}{:02x}", c[0], c[1], c[2]),
        None => p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
    }
}

/// Path of an ffmpeg tool (`ffmpeg` or `ffprobe`). The nix shell bakes its ffmpeg into the
/// binary; `KARVUS_FFMPEG_DIR` overrides it at runtime; otherwise PATH is searched.
/// An ffmpeg output: a file in an existing local folder, passed with the `file:` protocol
/// (with `-protocol_whitelist file`). Output folders come from project files, so a shared
/// project must not be able to make a render write to a URL (`rtmp://`, `http://`…).
pub fn local_output(path: &Path) -> anyhow::Result<String> {
    use anyhow::{anyhow, Context};
    let name = path.file_name().ok_or_else(|| anyhow!("{} has no file name", path.display()))?;
    if crate::platform::is_network_path(path) {
        return Err(anyhow!("{} is a network path", path.display()));
    }
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let dir = crate::platform::canonicalize(parent).with_context(|| format!("the folder {} doesn't exist", parent.display()))?;
    if !dir.is_dir() {
        return Err(anyhow!("{} is not a folder", dir.display()));
    }
    Ok(format!("file:{}", dir.join(name).display()))
}

/// A private temporary file, removed when dropped. It is created new (never an existing
/// file or a link someone else planted) and readable only by us, in `$XDG_RUNTIME_DIR`
/// when there is one.
pub struct TempFile(pub PathBuf);

impl TempFile {
    pub fn new(prefix: &str, ext: &str) -> std::io::Result<Self> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = crate::platform::runtime_dir();
        loop {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.subsec_nanos()).unwrap_or(0);
            let p = dir.join(format!("{prefix}_{}_{}_{nanos:x}.{ext}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            match crate::platform::create_private(&p) {
                Ok(_) => return Ok(Self(p)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub fn tool(name: &str) -> PathBuf {
    let dir = std::env::var("KARVUS_FFMPEG_DIR").ok().or_else(|| option_env!("KARVUS_FFMPEG_DIR").map(String::from)).filter(|d| !d.is_empty());
    if let Some(d) = dir {
        // (Android only starts programs that are packed as libraries)
        let p = Path::new(&d).join(if cfg!(target_os = "android") { format!("lib{name}.so") } else { crate::platform::exe_name(name) });
        if p.exists() {
            return p;
        }
    }
    PathBuf::from(name)
}
