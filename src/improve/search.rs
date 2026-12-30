//! "Find best match": from the automatic values on, many small changes are tried and the ones that
//! come closer to the target kept, a round at a time. A price on moving away from where it began
//! keeps the sound itself. The same input always gives the same result.

use super::measure::{shape_of, Report, Shape};
use super::*;
use crate::dsp::stretch::Rng;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// What may change, and the step it is changed by.
const TRIED: [(usize, f32); 9] = [(HARSH_AMT, 12.0), (TONE_AMT, 18.0), (TONE_BOOST, 3.0), (SHAPE_AMT, 15.0), (SHAPE_LEN, 30.0), (PUNCH_DB, 2.0), (PUNCH_MS, 8.0), (WARMTH_AMT, 10.0), (PUSH, 1.5)];
const ROUNDS: usize = 24;
const EACH: usize = 12;
pub const TRIES: usize = ROUNDS * EACH;

#[derive(Clone, Debug)]
pub struct Found {
    /// The values that changed, with the switches they need.
    pub values: Vec<(usize, f32)>,
    /// Distance to the target before and after (0 = the same).
    pub before: f32,
    pub after: f32,
}

pub fn find(input: &AudioBuf, r: &Report, start: &Plan, reference: Option<&Shape>, done: &AtomicUsize, stop: &AtomicBool) -> Option<Found> {
    let to = reference.unwrap_or(start.kind.usual());
    let base = clean_up(input, start);
    let on = onset(r, start).min(base.len().saturating_sub(64));
    let point = |p: &Plan| TRIED.map(|(i, _)| p.values[i]);
    // a step that is off counts as its value at nothing
    let mut from = start.clone();
    for (sw, i) in [(HARSH, HARSH_AMT), (TONE, TONE_AMT), (SHAPE, SHAPE_AMT), (PUNCH, PUNCH_DB), (WARMTH, WARMTH_AMT)] {
        if !from.on(sw) {
            from.values[i] = 0.0;
        }
        from.values[sw] = 1.0;
    }
    from.values[LEVEL] = 1.0;
    let home = point(&from);
    let score = |x: &[f32; 9]| {
        let mut p = from.clone();
        TRIED.iter().zip(x).for_each(|((i, _), v)| p.values[*i] = *v);
        let out = form(&base, &p, on, reference).mono();
        let d = distance(&shape_of(&out[on..], input.sample_rate), to);
        let moved: f32 = TRIED.iter().zip(x).zip(&home).map(|(((_, s), a), b)| ((a - b) / (s * 4.0)).powi(2)).sum();
        (d, d + 0.35 * moved)
    };
    if base.len() < 64 {
        return None;
    }
    let (before, cost) = score(&home);
    let mut best = (cost, home, before);
    let mut rng = Rng(0x5eed_cafe);
    let mut wide = 1.0f32;
    for _ in 0..ROUNDS {
        let tries: Vec<[f32; 9]> = (0..EACH)
            .map(|_| {
                let mut x = best.1;
                for (j, (i, s)) in TRIED.iter().enumerate() {
                    if rng.next_f32() < 0.45 {
                        let d = &PARAMS[*i].1;
                        x[j] = (x[j] + (rng.next_f32() + rng.next_f32() - 1.0) * 2.0 * s * wide).clamp(d.min.max(0.0), d.max);
                    }
                }
                x
            })
            .collect();
        let out: Mutex<Vec<Option<(f32, f32)>>> = Mutex::new(vec![None; EACH]);
        let next = AtomicUsize::new(0);
        std::thread::scope(|s| {
            for _ in 0..std::thread::available_parallelism().map_or(2, |n| n.get().saturating_sub(1).clamp(1, EACH)) {
                s.spawn(|| loop {
                    let k = next.fetch_add(1, Ordering::Relaxed);
                    if k >= EACH || stop.load(Ordering::Relaxed) {
                        break;
                    }
                    let v = score(&tries[k]);
                    out.lock().unwrap_or_else(|e| e.into_inner())[k] = Some(v);
                    done.fetch_add(1, Ordering::Relaxed);
                });
            }
        });
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        let mut better = false;
        for (x, v) in tries.iter().zip(out.into_inner().unwrap_or_else(|e| e.into_inner())) {
            if let Some((d, c)) = v.filter(|v| v.1 < best.0) {
                best = (c, *x, d);
                better = true;
            }
        }
        wide = if better { (wide * 1.15).min(1.5) } else { (wide * 0.75).max(0.12) };
    }
    let mut values = Vec::new();
    let mut put = |i: usize, v: f32| {
        if (v - start.values[i]).abs() > 1e-3 {
            values.push((i, v));
        }
    };
    for ((i, _), v) in TRIED.iter().zip(&best.1) {
        put(*i, (*v * 10.0).round() / 10.0);
    }
    for (sw, i) in [(HARSH, 0), (TONE, 1), (SHAPE, 3), (PUNCH, 5), (WARMTH, 7)] {
        put(sw, (best.1[i] >= 0.5) as u8 as f32);
    }
    put(LEVEL, 1.0);
    Some(Found { values, before, after: best.2 })
}

/// A search running in the background.
pub struct Search {
    done: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    rx: std::sync::mpsc::Receiver<Option<Found>>,
}

impl Search {
    pub fn start(input: Arc<AudioBuf>, r: Arc<Report>, p: Plan, reference: Option<Shape>) -> Self {
        let (done, stop) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        let (tx, rx) = std::sync::mpsc::channel();
        let (d, s) = (done.clone(), stop.clone());
        std::thread::spawn(move || {
            let _ = tx.send(find(&input, &r, &p, reference.as_ref(), &d, &s));
        });
        Self { done, stop, rx }
    }
    pub fn fraction(&self) -> f32 {
        self.done.load(Ordering::Relaxed) as f32 / TRIES as f32
    }
    /// `Some(None)`: it ended without a result.
    pub fn poll(&self) -> Option<Option<Found>> {
        match self.rx.try_recv() {
            Ok(f) => Some(f),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(_) => Some(None),
        }
    }
}

impl Drop for Search {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}
