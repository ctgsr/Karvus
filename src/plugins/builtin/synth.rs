//! Pieces shared by Karvus's own instruments: the event loop that splits a block at each
//! MIDI event, an ADSR, per-key tuning (slide notes) and pitch bend.

use crate::plugins::{Expr, MidiEvent, TUNING};

/// A polyphonic device: handles one event, renders a stretch of samples (added into the
/// buffers, which start zeroed).
pub trait Voiced {
    fn event(&mut self, e: &MidiEvent);
    fn render(&mut self, l: &mut [f32], r: &mut [f32]);
}

/// Most samples rendered between events (keeps per-chunk settings fresh).
pub const CHUNK: usize = 64;

/// Zero the output, then render it chunk by chunk, applying each event at its offset.
pub fn run<T: Voiced>(t: &mut T, events: &[MidiEvent], output: [&mut [f32]; 2]) {
    let [l, r] = output;
    l.fill(0.0);
    r.fill(0.0);
    let n = l.len();
    let mut ev = 0;
    let mut pos = 0;
    while pos < n {
        while ev < events.len() && events[ev].offset as usize <= pos {
            t.event(&events[ev]);
            ev += 1;
        }
        let until = events.get(ev).map_or(n, |e| (e.offset as usize).clamp(pos + 1, n));
        let len = (until - pos).min(CHUNK);
        t.render(&mut l[pos..pos + len], &mut r[pos..pos + len]);
        pos += len;
    }
    for e in &events[ev..] {
        t.event(e);
    }
}

/// What an event means to a synth.
pub enum Ev {
    On(u8, f32),
    Off(u8),
    /// Pitch bend in semitones (±2 range).
    Bend(f32),
    /// Per-key offset in cents (slide notes).
    Tune(u8, f32),
    /// Expression of a key.
    Touch(u8, Expr, f64),
    /// All notes off / sound off.
    Panic,
    Other,
}

pub fn parse(e: &MidiEvent) -> Ev {
    if e.status == TUNING {
        return Ev::Tune(e.d1.min(127), e.tuning as f32 / 100.0);
    }
    if let Some((x, v)) = e.expr_info() {
        return Ev::Touch(e.d1.min(127), x, v);
    }
    match e.status & 0xF0 {
        0x90 if e.d2 > 0 => Ev::On(e.d1.min(127), e.d2 as f32 / 127.0),
        0x80 | 0x90 => Ev::Off(e.d1.min(127)),
        0xE0 => Ev::Bend(((((e.d2 as i32) << 7) | e.d1 as i32) - 8192) as f32 / 8192.0 * 2.0),
        0xB0 if e.d1 == 120 || e.d1 == 123 => Ev::Panic,
        _ => Ev::Other,
    }
}

pub fn key_hz(key: f32) -> f32 {
    440.0 * 2f32.powf((key - 69.0) / 12.0)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Stage {
    #[default]
    Idle,
    Attack,
    Decay,
    Release,
}

/// Linear attack, exponential decay and release (times in seconds, to about -60 dB).
#[derive(Clone, Copy, Debug, Default)]
pub struct Adsr {
    pub stage: Stage,
    pub level: f32,
}

impl Adsr {
    pub fn gate(&mut self) {
        self.stage = Stage::Attack;
    }
    pub fn release(&mut self) {
        if self.stage != Stage::Idle {
            self.stage = Stage::Release;
        }
    }
    pub fn active(&self) -> bool {
        self.stage != Stage::Idle
    }
    /// Next level. `a d s r` in seconds / 0..1.
    #[inline]
    pub fn next(&mut self, a: f32, d: f32, s: f32, r: f32, sr: f32) -> f32 {
        match self.stage {
            Stage::Idle => self.level = 0.0,
            Stage::Attack => {
                self.level += 1.0 / (a.max(0.0005) * sr);
                if self.level >= 1.0 {
                    self.level = 1.0;
                    self.stage = Stage::Decay;
                }
            }
            Stage::Decay => {
                self.level = s + (self.level - s) * coef(d, sr);
            }
            Stage::Release => {
                self.level *= coef(r, sr);
                if self.level < 1e-4 {
                    self.level = 0.0;
                    self.stage = Stage::Idle;
                }
            }
        }
        self.level
    }
}

/// One-pole coefficient that falls 60 dB in `secs`.
#[inline]
pub fn coef(secs: f32, sr: f32) -> f32 {
    (-6.9 / (secs.max(0.001) * sr)).exp()
}

/// Pick a voice for a new note: a free one, else the quietest releasing one, else the oldest.
/// `state(i)` gives (active, releasing, level, age).
pub fn pick_voice(n: usize, state: impl Fn(usize) -> (bool, bool, f32, u64)) -> usize {
    let mut best = 0;
    let mut score = f64::MAX;
    for i in 0..n {
        let (active, releasing, level, age) = state(i);
        let s = if !active {
            -1.0
        } else if releasing {
            level as f64
        } else {
            // older notes (smaller age stamp) go first
            2.0 + age as f64
        };
        if s < score {
            score = s;
            best = i;
        }
    }
    best
}
