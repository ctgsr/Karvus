//! Long footage: a file decoded in two-second pieces around the times that are asked for,
//! instead of whole. The preview shows the nearest frame it has while a piece comes in; a
//! render waits for the right one.

use parking_lot::{Condvar, Mutex};
use std::collections::HashMap;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Seconds per piece.
const PIECE: f64 = 2.0;
/// JPEG bytes kept per file, and of all files of a render together (when that is more).
const KEEP: usize = 192 << 20;
const KEEP_ALL: usize = 1536 << 20;
/// How long a render waits for a piece.
const PATIENCE: Duration = Duration::from_secs(60);

type Jpegs = Vec<Arc<[u8]>>;

#[derive(Default)]
struct Pieces {
    map: HashMap<usize, Jpegs>,
    bytes: usize,
    /// When each was asked for last.
    used: HashMap<usize, u64>,
    tick: u64,
    /// To decode, most wanted last.
    want: Vec<usize>,
    /// Being decoded.
    now: Option<usize>,
    /// The piece asked for last.
    at: usize,
    ended: bool,
}

pub struct Stream {
    exact: bool,
    p: Mutex<Pieces>,
    /// The worker has something to do; a piece arrived.
    asked: Condvar,
    came: Condvar,
}

fn per_piece(fps: f64) -> usize {
    ((PIECE * fps).round() as usize).max(1)
}

impl Stream {
    pub fn new(exact: bool) -> Self {
        Self { exact, p: Mutex::new(Pieces::default()), asked: Condvar::new(), came: Condvar::new() }
    }

    pub fn wake(&self) {
        // under the lock, so a worker about to sleep can't miss it
        let _p = self.p.lock();
        self.asked.notify_all();
        self.came.notify_all();
    }

    pub fn busy(&self) -> bool {
        let p = self.p.lock();
        !p.ended && (p.now.is_some() || !p.want.is_empty())
    }

    /// The frame at `secs`: its number and JPEG.
    pub fn frame(&self, secs: f64, fps: f64, dur: f64) -> Option<(usize, Arc<[u8]>)> {
        if fps <= 0.0 {
            return None;
        }
        let n = per_piece(fps);
        let last = ((dur * fps).round() as usize).max(1) - 1;
        let mut idx = ((secs.max(0.0) * fps + 1e-6) as usize).min(last);
        let give_up = Instant::now() + PATIENCE;
        let mut p = self.p.lock();
        loop {
            let c = idx / n;
            p.tick += 1;
            let tick = p.tick;
            p.used.insert(c, tick);
            if let Some(v) = p.map.get(&c) {
                if let Some(j) = v.get((idx - c * n).min(v.len().saturating_sub(1))) {
                    let r = (c * n + (idx - c * n).min(v.len() - 1), j.clone());
                    // the next piece in the direction things are going
                    let next = if c >= p.at { c + 1 } else { c.saturating_sub(1) };
                    p.at = c;
                    if next * n <= last {
                        self.ask(&mut p, &[next]);
                    }
                    return Some(r);
                }
                // nothing there (the file is a little shorter than it says): the end before it
                if c == 0 {
                    return None;
                }
                idx = c * n - 1;
                continue;
            }
            let next = if c >= p.at { c + 1 } else { c.saturating_sub(1) };
            p.at = c;
            if next * n <= last {
                self.ask(&mut p, &[next, c]);
            } else {
                self.ask(&mut p, &[c]);
            }
            if !self.exact {
                // the nearest frame there is stands in
                let near = p.map.iter().filter(|(_, v)| !v.is_empty()).min_by_key(|(k, _)| k.abs_diff(c))?;
                let i = if *near.0 > c { 0 } else { near.1.len() - 1 };
                return Some((near.0 * n + i, near.1[i].clone()));
            }
            if p.ended || self.came.wait_until(&mut p, give_up).timed_out() {
                return None;
            }
        }
    }

    /// Put pieces at the front of the queue (the last one first).
    fn ask(&self, p: &mut Pieces, list: &[usize]) {
        for &c in list {
            if p.map.contains_key(&c) || p.now == Some(c) {
                continue;
            }
            p.want.retain(|x| *x != c);
            p.want.push(c);
            // scrubbing leaves pieces behind that nobody waits for any more
            // (a render's frames, drawn side by side, wait for all of theirs)
            if p.want.len() > if self.exact { 16 } else { 3 } {
                p.want.remove(0);
            }
        }
        self.asked.notify_one();
    }

    /// Decode what is asked for until `cancel` (on the source's own thread).
    pub fn run(&self, input: &str, h: u32, fps: f64, cancel: &AtomicBool, split: impl Fn(&[u8]) -> Jpegs) {
        let n = per_piece(fps);
        static OPEN: AtomicUsize = AtomicUsize::new(0);
        struct Open;
        impl Drop for Open {
            fn drop(&mut self) {
                OPEN.fetch_sub(1, Ordering::Relaxed);
            }
        }
        let _open = self.exact.then(|| {
            OPEN.fetch_add(1, Ordering::Relaxed);
            Open
        });
        loop {
            let c = {
                let mut p = self.p.lock();
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        p.ended = true;
                        self.came.notify_all();
                        return;
                    }
                    if let Some(c) = p.want.pop() {
                        p.now = Some(c);
                        break c;
                    }
                    self.asked.wait(&mut p);
                }
            };
            let mut cmd = Command::new(super::tool("ffmpeg"));
            cmd.args(["-v", "error", "-nostdin"]).args(super::media::LOCAL_ONLY);
            if c > 0 {
                // a little early, so rounding can't skip the piece's first frame
                cmd.args(["-ss", &format!("{:.6}", ((c * n) as f64 - 0.25) / fps)]);
            }
            let out = cmd
                .arg("-i")
                .arg(input)
                .args(["-an", "-sn", "-vf", &format!("fps={fps},scale=-2:{h}:flags=area"), "-frames:v", &n.to_string(), "-c:v", "mjpeg", "-q:v", "3", "-f", "image2pipe", "-"])
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .output();
            let v = out.map(|o| split(&o.stdout)).unwrap_or_default();
            let mut p = self.p.lock();
            p.now = None;
            p.bytes += v.iter().map(|j| j.len()).sum::<usize>();
            p.map.insert(c, v);
            // the pieces furthest from here go first; in a render, whose notes jump about in
            // the file, those not used for longest
            let keep = if self.exact { (KEEP_ALL / OPEN.load(Ordering::Relaxed).max(1)).max(KEEP) } else { KEEP };
            while p.bytes > keep && p.map.len() > 3 {
                let at = p.at;
                let old = |k: &usize| if *k == c { 0 } else { u64::MAX - p.used.get(k).copied().unwrap_or(0) };
                let Some(far) = p.map.keys().copied().max_by_key(|k| if self.exact { old(k) } else { k.abs_diff(at) as u64 }) else { break };
                if let Some(v) = p.map.remove(&far) {
                    p.bytes -= v.iter().map(|j| j.len()).sum::<usize>();
                }
            }
            self.came.notify_all();
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::video::media::VideoCache;
    use std::time::{Duration, Instant};

    /// Any frame of a streamed file is the one a whole decode gives, in any order, and the
    /// preview's source gets there too without ever blocking.
    #[test]
    fn frames_match_a_whole_decode() {
        let tmp = crate::video::TempFile::new("karvus_stream", "mp4").unwrap();
        // every frame has its own grey
        let ok = std::process::Command::new(crate::video::tool("ffmpeg"))
            .args(["-v", "error", "-y", "-f", "lavfi", "-i", "color=black:s=64x64:r=20:d=7,format=gray,geq=lum='16+N*1.5'", "-pix_fmt", "yuv420p", "-g", "50"])
            .arg(&tmp.0)
            .status()
            .is_ok_and(|s| s.success());
        if !ok {
            eprintln!("no ffmpeg: skipped");
            return;
        }
        let cache = VideoCache::default();
        let whole = cache.get(&tmp.0, 64, 20.0);
        assert_eq!(whole.wait(), None);
        let path = crate::video::film::stream_path(&tmp.0);
        let s = cache.get_exact(&path, 64, 20.0);
        assert_eq!(s.wait(), None);
        for t in [0.0, 0.05, 1.96, 2.0, 2.04, 6.9, 3.99, 4.0, 1.0, 9.0] {
            let (a, b) = (whole.frame_at(t).unwrap(), s.frame_at(t).unwrap());
            let d = (a.px[4 * 2080] as i32 - b.px[4 * 2080] as i32).abs();
            assert!(d <= 1, "at {t}: {d} apart");
        }
        s.stop();
        let p = cache.get(&path, 64, 20.0);
        assert_eq!(p.wait(), None);
        let want = whole.frame_at(5.0).unwrap().px[4 * 2080] as i32;
        let end = Instant::now() + Duration::from_secs(20);
        while !p.frame_at(5.0).is_some_and(|f| (f.px[4 * 2080] as i32 - want).abs() <= 1) {
            assert!(Instant::now() < end, "the preview never got the frame");
            std::thread::sleep(Duration::from_millis(5));
        }
        cache.retain_paths(&[]);
    }
}
