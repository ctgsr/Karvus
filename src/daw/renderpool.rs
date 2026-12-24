//! The threads that render the samplers' keys: one pool for all samplers, so many keys are made
//! at once without more threads than cores. Notes being played come first, then what the
//! project needs, then keys made ahead of time. Work for a sampler that is gone is dropped.

use crate::dsp::memo;
use parking_lot::{Condvar, Mutex};
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rank {
    /// A note is waiting for it.
    Now,
    /// The project has notes for it.
    Needed,
    /// Somebody may play it.
    Ahead,
}

pub trait Work: Send + 'static {
    fn run(self);
}

struct Queue<W> {
    waiting: [VecDeque<W>; 3],
    running: usize,
}

impl<W> Default for Queue<W> {
    fn default() -> Self {
        // (room enough that the audio thread doesn't have to make any)
        Self { waiting: std::array::from_fn(|_| VecDeque::with_capacity(4096)), running: 0 }
    }
}

impl<W> Queue<W> {
    /// The next thing to do. A thread stays free for played notes, and half of them for
    /// anything but work done ahead.
    fn next(&mut self, threads: usize) -> Option<W> {
        let most = [threads, (threads - 1).max(1), (threads / 2).max(1)];
        let i = (0..3).find(|i| !self.waiting[*i].is_empty() && self.running < most[*i])?;
        self.running += 1;
        self.waiting[i].pop_front()
    }
}

pub struct Pool<W> {
    queue: Mutex<Queue<W>>,
    wake: Condvar,
    threads: usize,
}

impl<W: Work> Pool<W> {
    /// Starts the threads; they stay for as long as Karvus runs.
    pub fn start() -> &'static Self {
        // (the sound, the window and the video want some too)
        let threads = memo::cores().saturating_sub(2).clamp(1, 16);
        let p: &'static Self = Box::leak(Box::new(Pool { queue: Mutex::default(), wake: Condvar::new(), threads }));
        for _ in 0..threads {
            let _ = std::thread::Builder::new().name("sampler-render".into()).spawn(move || p.work());
        }
        p
    }

    pub fn push(&self, w: W, rank: Rank) {
        self.queue.lock().waiting[rank as usize].push_back(w);
        self.wake.notify_one();
    }

    /// From the audio thread: false (and nothing done) instead of waiting for the lock.
    pub fn try_push(&self, w: W, rank: Rank) -> bool {
        let Some(mut q) = self.queue.try_lock() else { return false };
        q.waiting[rank as usize].push_back(w);
        drop(q);
        self.wake.notify_one();
        true
    }

    fn work(&self) {
        crate::platform::low_priority();
        memo::set_rendering(true);
        loop {
            let w = {
                let mut q = self.queue.lock();
                loop {
                    if let Some(w) = q.next(self.threads) {
                        break w;
                    }
                    let quiet = self.wake.wait_for(&mut q, Duration::from_secs(20)).timed_out();
                    if quiet && q.running == 0 {
                        // what was learnt about samples takes room: forget it after a while
                        drop(q);
                        crate::dsp::voice::forget();
                        q = self.queue.lock();
                    }
                }
            };
            memo::BUSY.fetch_add(1, Ordering::Relaxed);
            // (a render that fails must not take the thread with it)
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.run()));
            memo::BUSY.fetch_sub(1, Ordering::Relaxed);
            self.queue.lock().running -= 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tag(usize, std::sync::Arc<Mutex<Vec<usize>>>);
    impl Work for Tag {
        fn run(self) {
            self.1.lock().push(self.0);
        }
    }

    #[test]
    fn played_notes_come_first() {
        let done = std::sync::Arc::new(Mutex::new(Vec::new()));
        let mut q = Queue::default();
        for (i, r) in [Rank::Ahead, Rank::Needed, Rank::Now, Rank::Needed].into_iter().enumerate() {
            q.waiting[r as usize].push_back(Tag(i, done.clone()));
        }
        while let Some(w) = q.next(8) {
            w.run();
        }
        assert_eq!(*done.lock(), [2, 1, 3, 0]);
        // one thread stays free for notes, half of them from work ahead
        let mut q = Queue::default();
        q.running = 4;
        q.waiting[2].push_back(Tag(0, done.clone()));
        assert!(q.next(8).is_none());
        q.running = 7;
        q.waiting[1].push_back(Tag(0, done.clone()));
        assert!(q.next(8).is_none());
        q.waiting[0].push_back(Tag(0, done.clone()));
        assert!(q.next(8).is_some());
        // a computer with few cores still does everything
        let mut q = Queue::default();
        q.waiting[2].push_back(Tag(0, done));
        assert!(q.next(1).is_some());
    }
}
