//! Video: notes and audio clips drive video cells on a grid, grid layouts (scenes) change
//! over the song with transitions, every cell has its own effect chain, and the result is
//! previewed live and exported to a video file through ffmpeg.
//!
//! - `media`: ffmpeg / ffprobe I/O and the frame cache (frames are held as JPEG).
//! - `model`: per-track video settings, scenes, cues (saved with the project).
//! - `fx`: the video effect table (the UI is generated from it).
//! - `snap`: a plain-data snapshot of everything the compositor needs (Send, cheap).
//! - `compose`: the CPU compositor.
//! - `export`: offline render to a video file.
//! - `timemap`: sample-editor edits applied to the picture (cut / reverse / stretch).

pub mod compose;
pub mod export;
pub mod fx;
pub mod media;
pub mod model;
pub mod snap;
pub mod timemap;

use std::path::{Path, PathBuf};

pub const VIDEO_EXT: [&str; 10] = ["mp4", "mkv", "webm", "mov", "avi", "m4v", "flv", "wmv", "mpg", "mpeg"];

pub fn is_video(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).map(|e| VIDEO_EXT.contains(&e.to_ascii_lowercase().as_str())).unwrap_or(false)
}

/// Still or animated pictures a cell can show (no sound): ffmpeg reads them like a video.
pub const IMAGE_EXT: [&str; 8] = ["png", "jpg", "jpeg", "webp", "bmp", "gif", "tif", "tiff"];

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

/// Short name of a source for the UI.
pub fn source_label(p: &Path) -> String {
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
    let parent = path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let dir = std::fs::canonicalize(parent).with_context(|| format!("the folder {} doesn't exist", parent.display()))?;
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
        use std::os::unix::fs::OpenOptionsExt;
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.is_dir()).unwrap_or_else(std::env::temp_dir);
        loop {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.subsec_nanos()).unwrap_or(0);
            let p = dir.join(format!("{prefix}_{}_{}_{nanos:x}.{ext}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            match std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&p) {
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
        let p = Path::new(&d).join(name);
        if p.exists() {
            return p;
        }
    }
    PathBuf::from(name)
}
