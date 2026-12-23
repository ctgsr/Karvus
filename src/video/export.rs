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

type Opened = HashMap<PathBuf, Arc<Source>>;

/// Every file `snap` shows, decoded at the size it's needed (streamed ones: ready to).
fn open_sources(snap: &VideoSnap, cache: &VideoCache, cancel: &AtomicBool) -> Result<(Opened, Streams)> {
    let fps = snap.fps as f64;
    let mut sources = Opened::new();
    let mut streams = Streams(Vec::new());
    let heights: Vec<(PathBuf, u32)> = source_heights(snap).into_iter().collect();
    let long: Vec<bool> = {
        use rayon::prelude::*;
        heights.par_iter().map(|(p, h)| VideoCache::is_long(p, *h, fps.max(30.0))).collect()
    };
    for ((p, h), long) in heights.iter().zip(long) {
        // streamed footage comes at the frame rate of the video
        let streamed = super::film::streamed(p).is_some();
        let s = if long { VideoCache::get_long(p, *h, fps.max(30.0)) } else { cache.get_exact(p, *h, if streamed { fps } else { fps.max(30.0) }) };
        if streamed || long {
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
    Ok((sources, streams))
}

/// Frames drawn side by side. The card takes turns with what the processor does for each (files,
/// masks, texts), fewer of big frames so they fit its memory; without a card every frame uses the
/// whole processor already.
fn at_once((w, h): (u32, u32)) -> usize {
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let fit = (6 * 1920 * 1080) / (w as usize * h as usize).max(1);
    if super::gpu_in_use() { (cores / 2).min(fit).clamp(1, 6) } else { 1 }
}

/// Frames on their way from those who draw them to the one who takes them in order.
#[derive(Default)]
struct Belt {
    /// The next one to draw, and to take.
    draw: u64,
    take: u64,
    done: HashMap<u64, Image>,
    spare: Vec<Image>,
    stop: bool,
}

/// Draws `total` frames, several at once, and gives them to `take` in order. It returns false to
/// stop. (A few are always drawn ahead, also while one is written.)
fn in_order(total: u64, size: (u32, u32), workers: usize, draw: impl Fn(u64, &mut Image) + Sync, mut take: impl FnMut(u64, &Image) -> bool) {
    use parking_lot::{Condvar, Mutex};
    let ahead = workers as u64 + 2;
    let (belt, moved) = (Mutex::new(Belt::default()), Condvar::new());
    // however a thread ends, nobody waits for it
    struct Stop<'a>(&'a Mutex<Belt>, &'a Condvar, bool);
    impl Drop for Stop<'_> {
        fn drop(&mut self) {
            if self.2 || std::thread::panicking() {
                self.0.lock().stop = true;
                self.1.notify_all();
            }
        }
    }
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| {
                let _stop = Stop(&belt, &moved, false);
                loop {
                    let (n, mut img) = {
                        let mut b = belt.lock();
                        while !b.stop && b.draw < total && b.draw >= b.take + ahead {
                            moved.wait(&mut b);
                        }
                        if b.stop || b.draw >= total {
                            return;
                        }
                        b.draw += 1;
                        (b.draw - 1, b.spare.pop().unwrap_or_else(|| Image::new(size.0, size.1)))
                    };
                    draw(n, &mut img);
                    belt.lock().done.insert(n, img);
                    moved.notify_all();
                }
            });
        }
        let _stop = Stop(&belt, &moved, true);
        for n in 0..total {
            let img = {
                let mut b = belt.lock();
                loop {
                    if let Some(i) = b.done.remove(&n) {
                        break i;
                    }
                    if b.stop {
                        return;
                    }
                    moved.wait(&mut b);
                }
            };
            if !take(n, &img) {
                return;
            }
            let mut b = belt.lock();
            b.take = n + 1;
            b.spare.push(img);
            drop(b);
            moved.notify_all();
        }
    });
}

/// Times the picture of a project (`--video-bench`): `parts` places all through the song, `run`
/// frames in a row at each, at `size`; the first of each goes to `keep` as well.
pub fn bench(snap: &VideoSnap, cache: &VideoCache, (w, h): (u32, u32), parts: usize, run: usize, mut keep: impl FnMut(f64, &Image) -> Result<()>) -> Result<()> {
    let cancel = AtomicBool::new(false);
    let began = std::time::Instant::now();
    super::study::all(snap, &|_, _| {}, &cancel)?;
    let (sources, _streams) = open_sources(snap, cache, &cancel)?;
    println!("{} files ready in {:.1} s", sources.len(), began.elapsed().as_secs_f64());
    let get = |p: &Path| sources.get(p).cloned();
    let mut img = Image::new(w, h);
    let mut slow = Vec::new();
    crate::prof::measure();
    for i in 0..parts {
        let t0 = snap.end_secs * (i as f64 + 0.5) / parts as f64;
        let mut ms = Vec::new();
        for n in 0..run {
            let at = std::time::Instant::now();
            super::render(snap, t0 + n as f64 / snap.fps.max(1) as f64, &mut img, &get);
            ms.push(at.elapsed().as_secs_f64() * 1e3);
            if n == 0 {
                keep(t0, &img)?;
            }
        }
        slow.push((ms[1..].iter().sum::<f64>() / (run - 1).max(1) as f64, ms[0], t0));
    }
    let lines = crate::prof::measured(parts * run);
    // as a render does it: side by side, places as long as before one after the other
    let began = std::time::Instant::now();
    let at = |n: u64| snap.end_secs * ((n / run as u64) as f64 + 0.5) / parts as f64 + (n % run as u64) as f64 / snap.fps.max(1) as f64;
    in_order((parts * run) as u64, (w, h), at_once((w, h)), |n, img| super::render(snap, at(n), img, &get), |_, _| true);
    println!("{:.1} ms a frame, {} at once", began.elapsed().as_secs_f64() * 1e3 / (parts * run) as f64, at_once((w, h)));
    println!("{:.1} ms a frame (the first of a place: {:.1})", slow.iter().map(|s| s.0).sum::<f64>() / parts as f64, slow.iter().map(|s| s.1).sum::<f64>() / parts as f64);
    slow.iter().for_each(|(ms, first, t)| println!("  at {t:7.2} s: {ms:7.1} ms, first {first:7.1}"));
    lines.iter().for_each(|l| println!("{l}"));
    Ok(())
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
    let (sources, _streams) = open_sources(snap, cache, cancel)?;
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
    crate::platform::widen_pipe(&stdin);
    let mut result = Ok(());
    in_order(frames_total, (w, h), at_once((w, h)), |n, img| super::render(snap, t0 + n as f64 / fps, img, &get), |n, img| {
        if cancel.load(Ordering::Relaxed) {
            result = Err(anyhow!("cancelled"));
        } else if let Err(e) = stdin.write_all(&img.px) {
            result = Err(anyhow!("ffmpeg stopped taking frames: {e}"));
        } else if n % 8 == 0 {
            progress(n as f32 / frames_total as f32, "Rendering video");
        }
        result.is_ok()
    });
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

#[cfg(test)]
mod tests {
    use super::*;

    /// Frames drawn side by side arrive in order, never many ahead; stopping early or a thread
    /// that falls over leaves nobody waiting.
    #[test]
    fn frames_arrive_in_order() {
        use std::sync::atomic::AtomicU64;
        let taken = AtomicU64::new(0);
        let draw = |n: u64, img: &mut Image| {
            assert!(n < taken.load(Ordering::SeqCst) + 7, "{n} is far ahead");
            // the first ones take longest
            std::thread::sleep(std::time::Duration::from_millis(7 - n % 7));
            img.px[..8].copy_from_slice(&n.to_le_bytes());
        };
        let next = |n: u64, img: &Image| {
            assert_eq!(img.px[..8], n.to_le_bytes());
            assert_eq!(taken.fetch_add(1, Ordering::SeqCst), n);
            n < 60
        };
        in_order(50, (2, 1), 4, draw, next);
        assert_eq!(taken.swap(0, Ordering::SeqCst), 50);
        in_order(1000, (2, 1), 4, draw, next);
        assert_eq!(taken.load(Ordering::SeqCst), 61);
        in_order(0, (2, 1), 4, draw, next);
        let fell = std::panic::catch_unwind(|| in_order(50, (2, 1), 4, |n, _| assert!(n != 5, "on purpose"), |_, _| true));
        assert!(fell.is_err());
    }
}
