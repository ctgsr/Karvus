//! A tiny frame profiler for finding slow parts of the UI: with `KARVUS_PROFILE=1` the app
//! repaints continuously and prints, every 120 frames, the average milliseconds per frame
//! spent in each named scope (nested scopes count in their parents too). Off, a scope costs
//! one load of a flag.

use std::cell::RefCell;
use std::sync::OnceLock;
use std::time::Instant;

pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("KARVUS_PROFILE").is_some_and(|v| v != "0"))
}

thread_local! {
    static TOTALS: RefCell<(u32, Vec<(&'static str, f64, u32)>)> = const { RefCell::new((0, Vec::new())) };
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
            TOTALS.with(|c| {
                let v = &mut c.borrow_mut().1;
                match v.iter_mut().find(|e| e.0 == name) {
                    Some(e) => {
                        e.1 += ms;
                        e.2 += 1;
                    }
                    None => v.push((name, ms, 1)),
                }
            });
        }
    }
}

/// Call once per frame: prints the averages every 120 frames.
pub fn frame_end() {
    if !on() {
        return;
    }
    TOTALS.with(|c| {
        let mut c = c.borrow_mut();
        c.0 += 1;
        if c.0 >= 120 {
            let n = c.0 as f64;
            let mut v = std::mem::take(&mut c.1);
            v.sort_by(|a, b| b.1.total_cmp(&a.1));
            let line: Vec<String> = v.iter().map(|(k, ms, calls)| format!("{k} {:.2} ms ({:.0}×)", ms / n, *calls as f64 / n)).collect();
            eprintln!("[profile] per frame: {}", line.join(" · "));
            c.0 = 0;
        }
    });
}
