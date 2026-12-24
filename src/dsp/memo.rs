//! Work kept for the next time it is asked for: a sampler renders many keys from one sample,
//! and what an engine learns about the sample first (pitch, envelopes, filters) is the same for
//! all of them. Also which threads are busy, so stereo channels are only worked on side by side
//! when there is room.

use crate::audio::AudioBuf;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};

const M: u64 = 0x9E37_79B9_7F4A_7C15;

/// A fast 128-bit hash of sound and settings (not one against attackers).
#[derive(Clone, Copy)]
pub struct Key(u64, u64);

impl Key {
    pub fn new(what: &str) -> Self {
        Key(0x243F_6A88_85A3_08D3, 0x1319_8A2E_0370_7344).text(what)
    }
    pub fn num(self, v: u64) -> Self {
        let fold = |a: u64, b: u64| {
            let p = a as u128 * b as u128;
            p as u64 ^ (p >> 64) as u64
        };
        let a = fold(self.0 ^ v, M);
        Key(a.rotate_left(23) ^ self.1, fold(self.1 ^ v.rotate_left(32), M ^ 0x5851_F42D_4C95_7F2D).wrapping_add(self.0))
    }
    pub fn text(self, s: &str) -> Self {
        s.as_bytes().chunks(8).fold(self.num(s.len() as u64), |k, c| {
            let mut b = [0u8; 8];
            b[..c.len()].copy_from_slice(c);
            k.num(u64::from_le_bytes(b))
        })
    }
    pub fn sound(self, x: &[f32]) -> Self {
        let mut k = self.num(x.len() as u64);
        let mut pairs = x.chunks_exact(2);
        for p in &mut pairs {
            k = k.num((p[0].to_bits() as u64) << 32 | p[1].to_bits() as u64);
        }
        pairs.remainder().iter().fold(k, |k, v| k.num(v.to_bits() as u64))
    }
    pub fn buf(self, b: &AudioBuf) -> Self {
        b.channels.iter().fold(self.num(b.sample_rate as u64), |k, c| k.sound(c))
    }
    fn id(self) -> (u64, u64) {
        let k = self.num(1);
        (k.0, k.1)
    }
}

struct Entry<T> {
    id: (u64, u64),
    value: Arc<OnceLock<Arc<T>>>,
    bytes: usize,
}

/// The last results of something slow, `most` bytes of them.
pub struct Memo<T> {
    /// Used longest ago first.
    list: Mutex<Vec<Entry<T>>>,
    most: usize,
}

impl<T> Memo<T> {
    pub const fn new(most: usize) -> Self {
        Self { list: Mutex::new(Vec::new()), most }
    }

    /// The result for `key`, worked out by `make` if it isn't kept. Others who ask for the same
    /// meanwhile wait for it instead of doing it too.
    pub fn get(&self, key: Key, bytes: impl FnOnce(&T) -> usize, make: impl FnOnce() -> T) -> Arc<T> {
        let id = key.id();
        let slot = {
            let mut l = self.list.lock();
            let e = match l.iter().position(|e| e.id == id) {
                Some(i) => l.remove(i),
                None => Entry { id, value: Arc::default(), bytes: 0 },
            };
            let v = e.value.clone();
            l.push(e);
            v
        };
        let mut made = false;
        let out = slot
            .get_or_init(|| {
                made = true;
                Arc::new(make())
            })
            .clone();
        if made {
            let size = bytes(&out);
            let mut l = self.list.lock();
            if let Some(e) = l.iter_mut().find(|e| e.id == id) {
                e.bytes = size;
            }
            let mut total: usize = l.iter().map(|e| e.bytes).sum();
            // (one that is being worked on counts nothing yet, and stays; so does the newest)
            let mut gone = Vec::new();
            while total > self.most {
                let Some(i) = l.iter().position(|e| e.bytes > 0 && e.id != id) else { break };
                let e = l.remove(i);
                total -= e.bytes;
                gone.push(e);
            }
            drop(l);
        }
        out
    }

    /// `get` for things too big to keep unless keys are being rendered (`set_rendering`).
    pub fn get_rendering(&self, key: Key, bytes: impl FnOnce(&T) -> usize, make: impl FnOnce() -> T) -> Arc<T> {
        if RENDERING.get() { self.get(key, bytes, make) } else { Arc::new(make()) }
    }

    /// Like `get`, for something that may be there or not.
    #[cfg(test)]
    pub fn find(&self, key: Key) -> Option<Arc<T>> {
        let id = key.id();
        let mut l = self.list.lock();
        let i = l.iter().position(|e| e.id == id)?;
        let e = l.remove(i);
        let v = e.value.get().cloned();
        l.push(e);
        v
    }

    pub fn clear(&self) {
        let gone: Vec<Entry<T>> = {
            let mut l = self.list.lock();
            let (keep, gone) = std::mem::take(&mut *l).into_iter().partition(|e| e.bytes == 0 && e.value.get().is_none());
            *l = keep;
            gone
        };
        drop(gone);
    }
}

pub fn buf_bytes(b: &AudioBuf) -> usize {
    b.len() * b.num_channels() * 4 + 64
}

/// Threads rendering in the background now.
pub static BUSY: AtomicUsize = AtomicUsize::new(0);

pub fn cores() -> usize {
    static N: OnceLock<usize> = OnceLock::new();
    *N.get_or_init(|| std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2))
}

thread_local! {
    static RENDERING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Says that this thread renders keys, so big analyses are worth keeping.
pub fn set_rendering(on: bool) {
    RENDERING.set(on);
}

/// `f(0)`, `f(1)`…, side by side while there are cores to spare (`len`: samples each has).
pub fn each<T: Send>(n: usize, len: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    if n < 2 || len < 4096 || BUSY.load(Ordering::Relaxed) * 2 > cores() {
        return (0..n).map(f).collect();
    }
    let rendering = RENDERING.get();
    std::thread::scope(|s| {
        let f = &f;
        let rest: Vec<_> = (1..n)
            .map(|i| {
                s.spawn(move || {
                    set_rendering(rendering);
                    f(i)
                })
            })
            .collect();
        let mut out = vec![f(0)];
        for r in rest {
            match r.join() {
                Ok(v) => out.push(v),
                Err(e) => std::panic::resume_unwind(e),
            }
        }
        out
    })
}

/// `each` for the channels of a sound.
pub fn channels<T: Send>(chans: &[Vec<f32>], f: impl Fn(&[f32]) -> T + Sync) -> Vec<T> {
    each(chans.len(), chans.first().map_or(0, |c| c.len()), |i| f(&chans[i]))
}

/// `channels` from sound to sound.
pub fn map(buf: &AudioBuf, f: impl Fn(&[f32]) -> Vec<f32> + Sync) -> AudioBuf {
    AudioBuf { channels: channels(&buf.channels, f), sample_rate: buf.sample_rate }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_shares_and_forgets() {
        let m: Memo<Vec<u8>> = Memo::new(1000);
        let made = AtomicUsize::new(0);
        let get = |k: u64, n: usize| {
            m.get(Key::new("t").num(k), |v| v.len(), || {
                made.fetch_add(1, Ordering::Relaxed);
                std::thread::sleep(std::time::Duration::from_millis(20));
                vec![k as u8; n]
            })
        };
        // asked for at the same time: made once
        std::thread::scope(|s| {
            for _ in 0..6 {
                s.spawn(|| assert_eq!(get(1, 400).len(), 400));
            }
        });
        assert_eq!(made.load(Ordering::Relaxed), 1);
        get(2, 400);
        get(1, 400);
        // room for two: the one used longest ago goes
        get(3, 400);
        get(1, 400);
        assert_eq!(made.load(Ordering::Relaxed), 3);
        assert!(m.find(Key::new("t").num(2)).is_none() && m.find(Key::new("t").num(3)).is_some());
        // one that is too big still comes out
        assert_eq!(get(4, 5000).len(), 5000);
        m.clear();
        assert!(m.find(Key::new("t").num(1)).is_none());
    }

    #[test]
    fn keys_tell_things_apart() {
        let mut seen = std::collections::HashSet::new();
        let x: Vec<f32> = (0..64).map(|i| i as f32 * 0.01).collect();
        for i in 0..64 {
            let mut y = x.clone();
            y[i] += 1e-6;
            assert!(seen.insert(Key::new("a").sound(&y).id()));
            assert!(seen.insert(Key::new("a").sound(&x[..i]).id()));
        }
        assert!(seen.insert(Key::new("b").sound(&x).id()));
        // the same samples in one channel or two
        let one = AudioBuf { channels: vec![vec![0.0; 8]], sample_rate: 44100 };
        let two = AudioBuf { channels: vec![vec![0.0; 4]; 2], sample_rate: 44100 };
        assert_ne!(Key::new("").buf(&one).id(), Key::new("").buf(&two).id());
        assert_eq!(Key::new("").buf(&one).id(), Key::new("").buf(&one.clone()).id());
    }
}
