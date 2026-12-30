//! Where each part of an edited sample comes from in its source video, so cuts, crops,
//! pastes, reverses and stretches made in the sample editor can be applied to the picture
//! too ("bake": ffmpeg cuts a new video that matches the edited audio).

use anyhow::{anyhow, Context, Result};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// `len` samples of the edited sample that show the source video from `src.0` to `src.1`
/// seconds (backwards when `src.1 < src.0`; a different span than `len` means a speed
/// change). `None`: no picture (inserted audio), drawn black.
#[derive(Clone, Debug, PartialEq)]
pub struct Seg {
    pub len: usize,
    pub src: Option<(f64, f64)>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TimeMap {
    pub segs: Vec<Seg>,
}

impl TimeMap {
    /// A sample of `len` samples at `sr` taken straight from the video.
    pub fn identity(len: usize, sr: u32) -> Self {
        let mut m = Self::default();
        if len > 0 {
            m.segs.push(Seg { len, src: Some((0.0, len as f64 / sr.max(1) as f64)) });
        }
        m
    }

    pub fn gap(len: usize) -> Self {
        let mut m = Self::default();
        if len > 0 {
            m.segs.push(Seg { len, src: None });
        }
        m
    }

    pub fn len(&self) -> usize {
        self.segs.iter().map(|s| s.len).sum()
    }

    /// Still the unedited video (nothing to bake).
    pub fn is_identity(&self, sr: u32) -> bool {
        match self.segs.as_slice() {
            [Seg { len, src: Some((a, b)) }] => a.abs() < 1e-6 && (b - *len as f64 / sr.max(1) as f64).abs() < 1e-4,
            [] => true,
            _ => false,
        }
    }

    /// Make a segment boundary at sample `pos`.
    fn split_at(&mut self, pos: usize) {
        let mut at = 0;
        for i in 0..self.segs.len() {
            let s = &self.segs[i];
            if pos > at && pos < at + s.len {
                let k = pos - at;
                let f = k as f64 / s.len as f64;
                let (first, second) = match s.src {
                    Some((a, b)) => {
                        let m = a + (b - a) * f;
                        (Seg { len: k, src: Some((a, m)) }, Seg { len: s.len - k, src: Some((m, b)) })
                    }
                    None => (Seg { len: k, src: None }, Seg { len: s.len - k, src: None }),
                };
                self.segs[i] = first;
                self.segs.insert(i + 1, second);
                return;
            }
            at += s.len;
        }
    }

    /// The part from sample `s` to `e`.
    pub fn slice(&self, s: usize, e: usize) -> TimeMap {
        let mut m = self.clone();
        m.split_at(s);
        m.split_at(e);
        let mut at = 0;
        let mut out = TimeMap::default();
        for seg in m.segs {
            if at >= s && at + seg.len <= e && seg.len > 0 {
                out.segs.push(seg.clone());
            }
            at += seg.len;
        }
        out
    }

    /// Replace samples `s..e` with `ins`.
    pub fn splice(&mut self, s: usize, e: usize, ins: TimeMap) {
        let len = self.len();
        let (s, e) = (s.min(len), e.min(len).max(s.min(len)));
        let mut out = self.slice(0, s);
        out.segs.extend(ins.segs);
        out.segs.extend(self.slice(e, len).segs);
        out.merge();
        *self = out;
    }

    /// The same picture spread over `new_len` samples (time stretch, sample-rate change).
    pub fn scaled(&self, new_len: usize) -> TimeMap {
        let old = self.len();
        if old == 0 {
            return TimeMap::gap(new_len);
        }
        let mut out = TimeMap::default();
        let (mut at, mut done) = (0usize, 0usize);
        for s in &self.segs {
            at += s.len;
            let end = ((at as f64 / old as f64) * new_len as f64).round() as usize;
            if end > done {
                out.segs.push(Seg { len: end - done, src: s.src });
                done = end;
            }
        }
        out
    }

    /// Played backwards.
    pub fn reversed(&self) -> TimeMap {
        TimeMap { segs: self.segs.iter().rev().map(|s| Seg { len: s.len, src: s.src.map(|(a, b)| (b, a)) }).collect() }
    }

    /// Join neighbours that continue each other at the same speed.
    fn merge(&mut self) {
        let mut out: Vec<Seg> = Vec::with_capacity(self.segs.len());
        for s in self.segs.drain(..) {
            if s.len == 0 {
                continue;
            }
            if let Some(p) = out.last_mut() {
                let joined = match (p.src, s.src) {
                    (None, None) => Some(None),
                    (Some((a, b)), Some((c, d))) => {
                        let (r1, r2) = ((b - a) / p.len as f64, (d - c) / s.len as f64);
                        ((b - c).abs() < 1e-6 && (r1 - r2).abs() < 1e-9).then_some(Some((a, d)))
                    }
                    _ => None,
                };
                if let Some(src) = joined {
                    p.len += s.len;
                    p.src = src;
                    continue;
                }
            }
            out.push(s);
        }
        self.segs = out;
    }

    /// Source time (seconds) shown at sample `pos`.
    #[cfg(test)]
    pub fn source_at(&self, pos: usize) -> Option<f64> {
        let mut at = 0;
        for s in &self.segs {
            if pos < at + s.len {
                let (a, b) = s.src?;
                return Some(a + (b - a) * (pos - at) as f64 / s.len as f64);
            }
            at += s.len;
        }
        None
    }
}

/// Folder for videos cut from the sample editor (kept: projects point at them).
pub fn edits_dir() -> PathBuf {
    crate::platform::data_base().join("karvus").join("edited-video")
}

/// The file a bake of `src` with `map` goes to (the same edit reuses it).
pub fn bake_path(src: &Path, map: &TimeMap, sr: u32) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    src.hash(&mut h);
    sr.hash(&mut h);
    for s in &map.segs {
        s.len.hash(&mut h);
        if let Some((a, b)) = s.src {
            a.to_bits().hash(&mut h);
            b.to_bits().hash(&mut h);
        }
    }
    let stem = src.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "video".into());
    edits_dir().join(format!("{stem}-edit-{:016x}.mp4", h.finish()))
}

/// Cut `src` following `map` (sample positions at `sr`) into `out`: an H.264 video with no
/// sound, as long as the edited sample.
pub fn bake(src: &Path, map: &TimeMap, sr: u32, out: &Path) -> Result<()> {
    let info = super::media::probe(src)?;
    if !info.has_video {
        return Err(anyhow!("{} has no picture", src.display()));
    }
    let fps = if info.fps > 1.0 { info.fps.min(60.0) } else { 30.0 };
    let scale = (1080.0 / info.height.max(1) as f64).min(1.0);
    let w = (((info.width as f64 * scale) as u32) & !1).max(2);
    let h = (((info.height as f64 * scale) as u32) & !1).max(2);
    let sr = sr.max(1) as f64;
    let parts: Vec<&Seg> = map.segs.iter().filter(|s| s.len > 0).collect();
    if parts.is_empty() {
        return Err(anyhow!("the edited sample is empty"));
    }
    // decode only the part of the source that's used
    let used: Vec<(f64, f64)> = parts.iter().filter_map(|s| s.src).map(|(a, b)| (a.min(b), a.max(b))).collect();
    let lo = (used.iter().map(|u| u.0).fold(f64::MAX, f64::min) - 0.5).max(0.0);
    let hi = used.iter().map(|u| u.1).fold(0.0, f64::max) + 0.5;
    let frame = 1.0 / fps;
    let norm = format!("fps={fps},scale={w}:{h},setsar=1,format=yuv420p");
    let mut fc = String::new();
    let n_src = parts.iter().filter(|s| s.src.is_some()).count();
    if n_src > 0 {
        let _ = write!(fc, "[0:v]split={n_src}");
        for i in 0..n_src {
            let _ = write!(fc, "[s{i}]");
        }
        fc.push(';');
    }
    let mut si = 0;
    for (i, s) in parts.iter().enumerate() {
        let d = s.len as f64 / sr;
        match s.src {
            Some((a, b)) => {
                let (x0, x1) = ((a.min(b) - lo).max(0.0), (a.max(b) - lo).max(0.0));
                let span = x1 - x0;
                if span < frame {
                    // a held frame
                    let _ = write!(fc, "[s{si}]trim=start={x0:.6}:duration={frame:.6},setpts=PTS-STARTPTS,tpad=stop_mode=clone:stop_duration={d:.6},{norm},trim=duration={d:.6}[p{i}];");
                } else {
                    let rev = if b < a { ",reverse" } else { "" };
                    let _ = write!(fc, "[s{si}]trim=start={x0:.6}:end={x1:.6},setpts=PTS-STARTPTS{rev},setpts=(PTS-STARTPTS)*{:.9},{norm},trim=duration={d:.6}[p{i}];", d / span);
                }
                si += 1;
            }
            None => {
                let _ = write!(fc, "color=c=black:s={w}x{h}:r={fps}:d={d:.6},{norm}[p{i}];");
            }
        }
    }
    for i in 0..parts.len() {
        let _ = write!(fc, "[p{i}]");
    }
    let _ = write!(fc, "concat=n={}:v=1:a=0[out]", parts.len());
    if let Some(dir) = out.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("making {}", dir.display()))?;
    }
    let tmp = out.with_extension("part.mp4");
    let r = Command::new(super::tool("ffmpeg"))
        .args(super::media::LOCAL_ONLY)
        .args(["-v", "error", "-y", "-nostdin", "-ss", &format!("{lo:.6}"), "-to", &format!("{hi:.6}"), "-i"])
        .arg(super::media::local_input(src)?)
        .args(["-filter_complex", &fc, "-map", "[out]", "-an", "-c:v", "libx264", "-preset", "veryfast", "-crf", "16", "-pix_fmt", "yuv420p", "-movflags", "+faststart", "-f", "mp4", "-protocol_whitelist", "file"])
        .arg(super::local_output(&tmp)?)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .context("running ffmpeg (is ffmpeg installed?)")?;
    if !r.status.success() {
        let _ = std::fs::remove_file(&tmp);
        return Err(anyhow!("ffmpeg failed: {}", String::from_utf8_lossy(&r.stderr).trim()));
    }
    std::fs::rename(&tmp, out)?;
    Ok(())
}

/// `bake` with the edited sample itself as the sound: a video of its own, written over `out`.
pub fn bake_with_sound(src: &Path, map: &TimeMap, sound: &crate::audio::AudioBuf, out: &Path) -> Result<()> {
    let picture = super::TempFile::new("karvus_cut", "mp4")?;
    let wav = super::TempFile::new("karvus_cut", "wav")?;
    bake(src, map, sound.sample_rate, &picture.0)?;
    crate::audio::save_wav(&wav.0, sound, crate::audio::WavFormat::Pcm24, &Default::default())?;
    let r = Command::new(super::tool("ffmpeg"))
        .args(["-v", "error", "-y", "-nostdin"])
        .args(super::media::LOCAL_ONLY)
        .arg("-i")
        .arg(super::media::local_input(&picture.0)?)
        .args(super::media::LOCAL_ONLY)
        .arg("-i")
        .arg(super::media::local_input(&wav.0)?)
        .args(["-map", "0:v", "-map", "1:a", "-c:v", "copy", "-c:a", "aac", "-b:a", "256k", "-movflags", "+faststart", "-f", "mp4", "-protocol_whitelist", "file"])
        .arg(super::local_output(out)?)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .output()
        .context("running ffmpeg (is ffmpeg installed?)")?;
    if !r.status.success() {
        return Err(anyhow!("ffmpeg failed: {}", String::from_utf8_lossy(&r.stderr).trim()));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SR: u32 = 1000;

    #[test]
    fn edits_follow_the_audio() {
        // 4 s of video, one sample per ms
        let mut m = TimeMap::identity(4000, SR);
        assert!(m.is_identity(SR));
        // cut 1..2 s
        m.splice(1000, 2000, TimeMap::default());
        assert_eq!(m.len(), 3000);
        assert_eq!(m.source_at(999), Some(0.999));
        assert_eq!(m.source_at(1000), Some(2.0));
        // reverse the first second
        let r = m.slice(0, 1000).reversed();
        m.splice(0, 1000, r);
        assert!((m.source_at(0).unwrap() - 1.0).abs() < 1e-9);
        assert!((m.source_at(900).unwrap() - 0.1).abs() < 1e-9);
        // stretch the last 2 s to 4 s: half speed
        let st = m.slice(1000, 3000).scaled(4000);
        m.splice(1000, 3000, st);
        assert_eq!(m.len(), 5000);
        assert!((m.source_at(3000).unwrap() - 3.0).abs() < 1e-9);
        // paste a gap
        m.splice(5000, 5000, TimeMap::gap(500));
        assert_eq!(m.source_at(5200), None);
        assert!(!m.is_identity(SR));
        // a cut and its undo-free inverse merge back into one segment
        let mut k = TimeMap::identity(4000, SR);
        let a = k.slice(1000, 2000);
        k.splice(1000, 2000, a);
        assert_eq!(k.segs.len(), 1);
    }

    /// A 2 s video, red then blue; the bake shows blue first (reversed tail), then red at
    /// half speed.
    #[test]
    fn bake_cuts_the_video() {
        let dir = std::env::temp_dir().join(format!("karvus_bake_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("rb.mp4");
        let st = Command::new(super::super::tool("ffmpeg"))
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=c=red:s=160x90:d=1:r=30", "-f", "lavfi", "-i", "color=c=blue:s=160x90:d=1:r=30", "-filter_complex", "[0][1]concat=n=2:v=1[v]", "-map", "[v]", "-c:v", "libx264", "-pix_fmt", "yuv420p"])
            .arg(&src)
            .status()
            .unwrap();
        assert!(st.success());
        let sr = 48_000;
        let mut m = TimeMap::identity(2 * sr as usize, sr);
        let tail = m.slice(sr as usize, 2 * sr as usize).reversed();
        let head = m.slice(0, sr as usize / 2).scaled(sr as usize);
        m = TimeMap::default();
        m.splice(0, 0, tail);
        let n = m.len();
        m.splice(n, n, head);
        let out = dir.join("out.mp4");
        bake(&src, &m, sr, &out).unwrap();
        let info = super::super::media::probe(&out).unwrap();
        assert!((info.duration - 2.0).abs() < 0.1, "{} s", info.duration);
        let px = |t: f64| {
            let o = Command::new(super::super::tool("ffmpeg"))
                .args(["-v", "error", "-ss", &t.to_string(), "-i"])
                .arg(&out)
                .args(["-frames:v", "1", "-vf", "scale=1:1", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"])
                .output()
                .unwrap();
            o.stdout
        };
        let (a, b) = (px(0.5), px(1.5));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(a[2] > 200 && a[0] < 60, "first half should be blue: {a:?}");
        assert!(b[0] > 200 && b[2] < 60, "second half should be red: {b:?}");
    }
}
