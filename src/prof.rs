//! A tiny frame profiler for finding slow parts of the UI: with `KARVUS_PROFILE=1` the app
//! repaints continuously and prints, every 120 frames, the average milliseconds per frame
//! spent in each named scope (nested scopes count in their parents too). Off, a scope costs
//! one load of a flag.

use parking_lot::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("KARVUS_PROFILE").is_some_and(|v| v != "0")) || MEASURE.load(Ordering::Relaxed)
}

/// Scopes count although the UI isn't profiled (`--video-bench`).
static MEASURE: AtomicBool = AtomicBool::new(false);

/// Every thread's: work done side by side adds up to more than the frame's own time.
static TOTALS: Mutex<(u32, Vec<(&'static str, f64, u32)>)> = Mutex::new((0, Vec::new()));

/// Start counting from nothing.
pub fn measure() {
    MEASURE.store(true, Ordering::Relaxed);
    *TOTALS.lock() = (0, Vec::new());
}

/// What was counted since `measure`, for each of `n` frames, most first.
pub fn measured(n: usize) -> Vec<String> {
    let mut v = std::mem::take(&mut TOTALS.lock().1);
    v.sort_by(|a, b| b.1.total_cmp(&a.1));
    v.iter().map(|(k, ms, calls)| format!("{:9.2} ms {:7.1}×  {k}", ms / n as f64, *calls as f64 / n as f64)).collect()
}

/// Times until dropped: `let _p = prof::scope("arrange");`
pub struct Scope(Option<(&'static str, Instant)>);

pub fn scope(name: &'static str) -> Scope {
    Scope(on().then(|| (name, Instant::now())))
}

impl Drop for Scope {
    fn drop(&mut self) {
        if let Some((name, t)) = self.0 {
            let ms = t.elapsed().as_secs_f64() * 1000.0;
            let v = &mut TOTALS.lock().1;
            match v.iter_mut().find(|e| e.0 == name) {
                Some(e) => {
                    e.1 += ms;
                    e.2 += 1;
                }
                None => v.push((name, ms, 1)),
            }
        }
    }
}

/// Call once per frame: prints the averages every 120 frames.
pub fn frame_end() {
    if !on() {
        return;
    }
    let mut c = TOTALS.lock();
    c.0 += 1;
    if c.0 >= 120 {
        let n = c.0 as f64;
        let mut v = std::mem::take(&mut c.1);
        v.sort_by(|a, b| b.1.total_cmp(&a.1));
        let line: Vec<String> = v.iter().map(|(k, ms, calls)| format!("{k} {:.2} ms ({:.0}×)", ms / n, *calls as f64 / n)).collect();
        eprintln!("[profile] per frame: {}", line.join(" · "));
        c.0 = 0;
    }
}
