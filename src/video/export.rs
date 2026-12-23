//! Offline render of the song's picture to a video file: frames from the compositor and
//! the audio mixdown, encoded by ffmpeg with the codec arguments `daw::render` picks.

use super::media::{Image, Source, VideoCache};
use super::snap::VideoSnap;
use crate::audio::{save_wav, AudioBuf, SampleMeta, WavFormat};
use anyhow::{anyhow, Context, Result};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Decode height for each file: enough for the biggest cell it is drawn in.
fn source_heights(snap: &VideoSnap) -> HashMap<PathBuf, u32> {
    let mut m: HashMap<PathBuf, u32> = HashMap::new();
    let (w, h) = (snap.width as f32, snap.height as f32);
    for sc in &snap.scenes {
        for c in sc.cells(w, h) {
            let Some(s) = c.slot else { continue };
            let Some(l) = snap.layer(s.track) else { continue };
            let r = c.rect;
            let zoom = s.lens.zoom.max(1.0) / { let c = s.roam.crop_rect(); (c[2] - c[0]).min(c[3] - c[1]) } * l.fx.iter().filter(|f| f.enabled && f.kind == super::fx::VideoFxType::Transform).map(|f| f.p(0)).fold(1.0f32, |a, z| a * z.max(1.0));
            let need = ((r[3] - r[1]).max(r[2] - r[0]) * zoom * 1.25).ceil() as u32;
            for p in &l.sources {
                let e = m.entry(p.clone()).or_insert(0);
                *e = (*e).max(need.clamp(120, snap.height.max(120) * 2));
            }
        }
    }
    // film clips: the frame's size, times their own scale and crop
    let mut film = |i: &super::film::FilmItem, inside: bool| {
        use super::film::Pic;
        use super::motion::Prop;
        // whole, wherever a camera or the clip they are in may bring them
        let mut whole = |l: &super::snap::Layer| {
            for p in &l.sources {
                let e = m.entry(p.clone()).or_insert(0);
                *e = (*e).max(snap.height);
            }
        };
        let l = match &i.pic {
            Pic::Song | Pic::Text(..) | Pic::Comp(..) | Pic::Adjust(_) => return,
            Pic::Space(l, s) => {
                s.space.tracks().iter().filter_map(|t| snap.layer(*t)).chain([l]).for_each(whole);
                return;
            }
            Pic::Own(l) => l,
            Pic::Notes { track, .. } => match snap.layer(*track) {
                Some(l) => l,
                None => return,
            },
        };
        if inside {
            whole(l);
        }
        let c = i.roam.crop_rect();
        let at = i.moments(&snap.tempo, snap.end_secs);
        let size = i.motion.most(Prop::Scale, &at) * i.motion.most(Prop::Zoom, &at).max(1.0);
        // (Transform's size is its first parameter)
        let worked = |n: usize| i.formulas.iter().any(|f| (f.0, f.1) == (n, 0)).then(|| at.iter().map(|(t, b)| i.effects(*t, *b)[n].p(0)).fold(1.0, f32::max));
        let bigger = |f: &super::fx::VideoFx| f.keys.get(&0).map_or(f.p(0), |k| k.iter().map(|k| k.v).fold(1.0, f32::max));
        let zoom = size.max(0.1) / (c[2] - c[0]).min(c[3] - c[1]) * l.fx.iter().map(|f| (f, None)).chain(i.fx.iter().enumerate().map(|(n, f)| (f, worked(n)))).filter(|(f, _)| f.enabled && f.kind == super::fx::VideoFxType::Transform).map(|(f, w)| w.unwrap_or_else(|| bigger(f))).fold(1.0f32, |a, z| a * z.max(1.0));
        // (a tall picture filling a wide box needs more lines than the box has)
        let (bw, bh) = (w * i.motion.most(Prop::W, &at), h * i.motion.most(Prop::H, &at));
        let need = if i.fit == super::model::Fit::Cover { bh.max(bw) } else { bh };
        for p in &l.sources {
            let e = m.entry(p.clone()).or_insert(0);
            *e = (*e).max(((need * zoom).ceil() as u32).clamp(120, snap.height.max(120) * 2));
        }
    };
    if let Some(f) = &snap.film {
        f.each(false, &mut film);
    }
    m
}

/// Ends the export's own streaming sources, however it ends.
struct Streams(Vec<Arc<Source>>);

impl Drop for Streams {
    fn drop(&mut self) {
        for s in &self.0 {
            s.stop();
        }
    }
}

/// Render `snap` from `t0` seconds for `secs` seconds with `audio` into `out`, encoded
/// with `codec` (ffmpeg arguments). `progress` gets 0..1.
#[allow(clippy::too_many_arguments)]
pub fn render_to_file(snap: &VideoSnap, audio: &AudioBuf, out: &Path, cache: &VideoCache, cancel: &AtomicBool, t0: f64, secs: f64, codec: &[String], progress: &dyn Fn(f32, &str)) -> Result<()> {
    let fps = snap.fps as f64;
    let secs = secs.max(0.1);
    let frames_total = (secs * fps).ceil() as u64;
    super::study::all(snap, progress, cancel)?;
    // 1. decode every file at the size it's needed
    progress(0.0, "Decoding video");
    let heights = source_heights(snap);
    let mut sources: HashMap<PathBuf, Arc<Source>> = HashMap::new();
    let mut streams = Streams(Vec::new());
    for (p, h) in &heights {
        // streamed footage comes at the frame rate of the video
        let streamed = super::film::streamed(p).is_some();
        let s = cache.get_exact(p, *h, if streamed { fps } else { fps.max(30.0) });
        if streamed {
            streams.0.push(s.clone());
        }
        sources.insert(p.clone(), s);
    }
    for (p, s) in &sources {
        if cancel.load(Ordering::Relaxed) {
            return Err(anyhow!("cancelled"));
        }
        if let Some(e) = s.wait() {
            return Err(anyhow!("{}: {e}", p.display()));
        }
    }
    // 2. audio to a temporary WAV
    // padded to the video's length, so both streams end together
    let output = super::local_output(out)?;
    let tmp = super::TempFile::new("karvus_export", "wav")?;
    let mut padded = audio.clone();
    let n = (frames_total as f64 / fps * audio.sample_rate as f64).ceil() as usize;
    for c in padded.channels.iter_mut() {
        c.resize(n, 0.0);
    }
    save_wav(&tmp.0, &padded, WavFormat::Float32, &SampleMeta::default())?;
    let (w, h) = (snap.width & !1, snap.height & !1);
    let mut cmd = Command::new(super::tool("ffmpeg"));
    // frames come through stdin (pipe), the audio and the output are local files only
    cmd.args(["-v", "error", "-y", "-protocol_whitelist", "pipe", "-f", "rawvideo", "-pix_fmt", "rgba", "-s", &format!("{w}x{h}"), "-r", &snap.fps.to_string(), "-i", "pipe:0", "-protocol_whitelist", "file", "-i"]).arg(format!("file:{}", tmp.0.display()));
    cmd.args(codec).args(["-protocol_whitelist", "file"]).arg(output);
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped()).spawn().context("running ffmpeg (is ffmpeg installed?)")?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let get = |p: &Path| sources.get(p).cloned();
    let mut img = Image::new(w, h);
    let mut result = Ok(());
    for n in 0..frames_total {
        if cancel.load(Ordering::Relaxed) {
            result = Err(anyhow!("cancelled"));
            break;
        }
        super::render(snap, t0 + n as f64 / fps, &mut img, &get);
        if let Err(e) = stdin.write_all(&img.px) {
            result = Err(anyhow!("ffmpeg stopped taking frames: {e}"));
            break;
        }
        if n % 8 == 0 {
            progress(n as f32 / frames_total as f32, "Rendering video");
        }
    }
    drop(stdin);
    let mut err = String::new();
    if let Some(mut e) = child.stderr.take() {
        use std::io::Read;
        let _ = e.read_to_string(&mut err);
    }
    let status = child.wait()?;
    drop(tmp);
    result?;
    if !status.success() {
        return Err(anyhow!("ffmpeg failed: {}", err.trim()));
    }
    Ok(())
}

