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

/// Path of an ffmpeg tool (`ffmpeg` or `ffprobe`). The nix shell bakes its ffmpeg into the
/// binary; `KARVUS_FFMPEG_DIR` overrides it at runtime; otherwise PATH is searched.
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
