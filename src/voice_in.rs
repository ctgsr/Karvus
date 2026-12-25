//! Playing by voice: the audio input as notes with bends and expression, while it sounds. They
//! go the way of a MIDI keyboard's (`midi_in::Router`), so they play, record and are pulled
//! into the key like those.

use crate::dsp::pitch_detect::{analyze, frame_len, DetectSettings};
use crate::midi_in::{MidiMsg, What};
use crate::plugins::Expr;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

/// Where something heard in the voice goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum Route {
    #[default]
    None,
    Pressure,
    Slide,
    Pan,
}

impl Route {
    pub const ALL: [Route; 4] = [Route::None, Route::Pressure, Route::Slide, Route::Pan];
    pub fn name(self) -> &'static str {
        self.expr().map_or("nothing", Expr::name)
    }
    fn expr(self) -> Option<Expr> {
        match self {
            Route::None => None,
            Route::Pressure => Some(Expr::Pressure),
            Route::Slide => Some(Expr::Slide),
            Route::Pan => Some(Expr::Pan),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VoiceSettings {
    /// Quieter than this (dB) is no note.
    pub gate: f32,
    /// How loud the loudest is (dB).
    pub top: f32,
    /// The lowest and highest key it may be.
    pub low: u8,
    pub high: u8,
    /// How far (semitones) a held note bends before it is a new one.
    pub hold: f32,
    /// The notes follow the voice's pitch; off: they stay on their keys.
    pub bend: bool,
    pub octave: i8,
    pub loudness: Route,
    pub brightness: Route,
}

impl Default for VoiceSettings {
    fn default() -> Self {
        Self { gate: -40.0, top: -10.0, low: 36, high: 84, hold: 0.8, bend: true, octave: 0, loudness: Route::Pressure, brightness: Route::None }
    }
}

/// Starting points: name and what they change.
pub const PRESETS: [(&str, fn(&mut VoiceSettings)); 5] = [
    ("Singing", |s| (s.low, s.high, s.hold, s.bend, s.octave) = (40, 84, 0.8, true, 0)),
    ("Steady notes", |s| (s.low, s.high, s.hold, s.bend, s.octave) = (40, 84, 0.65, false, 0)),
    ("Long slides", |s| (s.low, s.high, s.hold, s.bend, s.octave) = (40, 84, 12.0, true, 0)),
    ("Whistling", |s| (s.low, s.high, s.hold, s.bend, s.octave) = (72, 108, 0.8, true, -2)),
    ("Bass from a low voice", |s| (s.low, s.high, s.hold, s.bend, s.octave) = (33, 67, 0.8, true, -1)),
];

struct Now {
    key: u8,
    /// The key it is heard at, before `octave`.
    heard: f32,
}

/// Finds notes in sound that comes in pieces.
pub struct Listener {
    pub set: VoiceSettings,
    sr: u32,
    buf: Vec<f32>,
    /// Samples since the last look.
    fresh: usize,
    note: Option<Now>,
    /// How many looks in a row found no pitch, or another note.
    gone: u32,
    other: Option<(i32, u32)>,
    pub level: f32,
    pub pitch: Option<f32>,
}

impl Listener {
    pub fn new(sr: u32, set: VoiceSettings) -> Self {
        Self { set, sr, buf: Vec::new(), fresh: 0, note: None, gone: 0, other: None, level: -120.0, pitch: None }
    }

    /// Sound that came in; what it plays.
    pub fn push(&mut self, x: &[f32], out: &mut Vec<MidiMsg>) {
        let hop = (self.sr as usize / 100).max(16);
        for part in x.chunks(hop) {
            self.buf.extend_from_slice(part);
            self.fresh += part.len();
            if self.fresh >= hop {
                self.fresh -= hop;
                self.look(out);
            }
        }
    }

    fn look(&mut self, out: &mut Vec<MidiMsg>) {
        let s = self.set.clone();
        let hz = |k: f32| 440.0 * 2f32.powf((k - 69.0) / 12.0);
        let st = DetectSettings { min_hz: hz(s.low.min(s.high) as f32 - 0.5).max(30.0), max_hz: hz(s.high.max(s.low) as f32 + 0.5), gate_db: -120.0, frame_size: 1024, hop: 1 << 20, ..Default::default() };
        let n = frame_len(self.sr, &st);
        if self.buf.len() > n {
            self.buf.drain(..self.buf.len() - n);
        }
        if self.buf.len() < n {
            return;
        }
        let new = &self.buf[n - self.sr as usize / 50..];
        self.level = 10.0 * (new.iter().map(|x| x * x).sum::<f32>() / new.len() as f32).max(1e-12).log10();
        let f = analyze_one(&self.buf, self.sr, &st);
        let heard = f.filter(|_| self.level >= s.gate).map(|h| 69.0 + 12.0 * (h / 440.0).log2()).filter(|k| *k > s.low as f32 - 0.5 && *k < s.high as f32 + 0.5);
        self.pitch = heard;
        let Some(k) = heard else {
            self.gone += 1;
            self.other = None;
            // (consonants are short)
            if self.gone >= 4 || self.level < s.gate - 6.0 {
                self.stop(out);
            }
            return;
        };
        self.gone = 0;
        let near = k.round() as i32;
        if self.note.as_ref().is_none_or(|n| (k - n.heard).abs() > s.hold.max(0.5)) {
            // heard three times before it counts: attacks are unclear
            let times = self.other.filter(|o| o.0 == near).map_or(1, |o| o.1 + 1);
            self.other = Some((near, times));
            if times >= 3 {
                self.stop(out);
                let key = (near + s.octave as i32 * 12).clamp(0, 127) as u8;
                out.push(MidiMsg::NoteOn { ch: 0, key, vel: (30.0 + 97.0 * self.loud()).round() as u8 });
                self.note = Some(Now { key, heard: near as f32 });
            }
        } else {
            self.other = None;
        }
        if let Some(n) = &self.note {
            let mut say = |what, value| out.push(MidiMsg::Note { ch: 0, key: n.key, what, value });
            if self.set.bend {
                say(What::Pitch, k - n.heard);
            }
            for (r, v) in [(self.set.loudness, self.loud()), (self.set.brightness, bright(&self.buf, self.sr))] {
                if let Some(e) = r.expr() {
                    say(What::Expr(e), if e == Expr::Pan { v * 2.0 - 1.0 } else { v });
                }
            }
        }
    }

    /// 0 at the gate, 1 at the loudest.
    fn loud(&self) -> f32 {
        ((self.level - self.set.gate) / (self.set.top - self.set.gate).max(1.0)).clamp(0.0, 1.0)
    }

    /// End what sounds.
    pub fn stop(&mut self, out: &mut Vec<MidiMsg>) {
        if let Some(n) = self.note.take() {
            out.push(MidiMsg::NoteOff { ch: 0, key: n.key, vel: 64 });
        }
    }
}

fn analyze_one(x: &[f32], sr: u32, st: &DetectSettings) -> Option<f32> {
    // (`analyze` puts the middle of its first frame on the first sample: the second one is it)
    let t = analyze(x, sr, &DetectSettings { hop: x.len() / 2, ..st.clone() });
    t.frames.get(1).filter(|f| f.confidence >= 0.7).and_then(|f| f.hz)
}

/// 0..1: how much of the sound is high (the share that changes from sample to sample).
fn bright(x: &[f32], sr: u32) -> f32 {
    let (d, e) = x.windows(2).fold((0.0, 1e-9), |(d, e), w| (d + (w[1] - w[0]).powi(2), e + w[1] * w[1]));
    // the frequency a sine of this steepness would have
    let hz = (d / e).sqrt() * sr as f32 / std::f32::consts::TAU;
    ((hz / 200.0).log2() / 4.0).clamp(0.0, 1.0)
}

/// Quiet and loud sound as settings: `noise` from silence, `voice` while singing (levels in dB).
pub fn calibrated(noise: &[f32], voice: &[f32]) -> Option<(f32, f32)> {
    let part = |v: &[f32], p: f32| {
        let mut v = v.to_vec();
        v.sort_by(f32::total_cmp);
        v.get(((v.len() as f32 - 1.0) * p) as usize).copied()
    };
    let (floor, top) = (part(noise, 0.95)?, part(voice, 0.95)?);
    if top < floor + 12.0 {
        return None;
    }
    Some(((floor + 8.0).min(top - 10.0).clamp(-70.0, -10.0), top.clamp(-50.0, 0.0)))
}

/// The input, listened to on a thread until this is dropped.
pub struct Voice {
    _input: crate::audio_dev::Stream,
    stop: Arc<AtomicBool>,
    set: Arc<parking_lot::Mutex<VoiceSettings>>,
    level: Arc<AtomicU32>,
    pitch: Arc<AtomicU32>,
}

impl Drop for Voice {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Voice {
    pub fn open(set: VoiceSettings, mut play: impl FnMut(MidiMsg) + Send + 'static) -> anyhow::Result<Voice> {
        let input = crate::audio_dev::open_input(&crate::settings::get().audio)?;
        let sr = input.rate;
        let (tx, rx) = mpsc::channel::<Vec<f32>>();
        let stream = input.start(move |data, channels| {
            let _ = tx.send(data.chunks(channels.max(1)).map(|f| f.iter().sum::<f32>() / f.len() as f32).collect());
        })?;
        let v = Voice { _input: stream, stop: Default::default(), set: Arc::new(parking_lot::Mutex::new(set.clone())), level: Arc::new(AtomicU32::new((-120f32).to_bits())), pitch: Arc::new(AtomicU32::new(f32::NAN.to_bits())) };
        let (stop, now, level, pitch) = (v.stop.clone(), v.set.clone(), v.level.clone(), v.pitch.clone());
        std::thread::Builder::new().name("voice".into()).spawn(move || {
            let mut l = Listener::new(sr, set);
            let mut out = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                match rx.recv_timeout(Duration::from_millis(100)) {
                    Ok(x) => {
                        let s = now.lock().clone();
                        if s != l.set {
                            l.stop(&mut out);
                            l.set = s;
                        }
                        l.push(&x, &mut out);
                        level.store(l.level.to_bits(), Ordering::Relaxed);
                        pitch.store(l.pitch.unwrap_or(f32::NAN).to_bits(), Ordering::Relaxed);
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(_) => break,
                }
                out.drain(..).for_each(&mut play);
            }
            l.stop(&mut out);
            out.drain(..).for_each(&mut play);
        })?;
        Ok(v)
    }

    pub fn set(&self, s: &VoiceSettings) {
        let mut now = self.set.lock();
        if *now != *s {
            *now = s.clone();
        }
    }
    /// dB, and the key it hears.
    pub fn now(&self) -> (f32, Option<f32>) {
        let get = |a: &AtomicU32| f32::from_bits(a.load(Ordering::Relaxed));
        (get(&self.level), Some(get(&self.pitch)).filter(|p| p.is_finite()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A held A that slides up a quarter tone, a breath, then C a little under pitch.
    #[test]
    fn a_voice_plays_notes() {
        let sr = 48000;
        let mut ph = 0.0f64;
        let mut x = Vec::new();
        let mut sing = |secs: f32, key: &dyn Fn(f32) -> f32, amp: f32| {
            for i in 0..(secs * sr as f32) as usize {
                let hz = 440.0 * 2f32.powf((key(i as f32 / sr as f32 / secs) - 69.0) / 12.0);
                ph = (ph + hz as f64 / sr as f64).fract();
                x.push(amp * (1..6).map(|h| (ph as f32 * h as f32 * std::f32::consts::TAU).sin() / h as f32).sum::<f32>());
            }
        };
        sing(0.3, &|_| 57.0, 0.0);
        sing(1.0, &|t| 57.0 + 0.5 * t, 0.2);
        sing(0.3, &|_| 57.0, 0.0);
        sing(0.6, &|_| 59.8, 0.05);
        sing(0.3, &|_| 57.0, 0.0);
        let mut l = Listener::new(sr, VoiceSettings::default());
        let mut out = Vec::new();
        x.chunks(333).for_each(|c| l.push(c, &mut out));
        let on: Vec<(u8, u8)> = out.iter().filter_map(|m| if let MidiMsg::NoteOn { key, vel, .. } = m { Some((*key, *vel)) } else { None }).collect();
        assert_eq!(on.iter().map(|n| n.0).collect::<Vec<_>>(), [57, 60]);
        assert!(on[0].1 > on[1].1, "louder: {on:?}");
        assert_eq!(out.iter().filter(|m| matches!(m, MidiMsg::NoteOff { .. })).count(), 2);
        let bends = |k: u8| out.iter().filter_map(move |m| if let MidiMsg::Note { key, what: What::Pitch, value, .. } = m { (*key == k).then_some(*value) } else { None }).collect::<Vec<f32>>();
        let (a, c) = (bends(57), bends(60));
        assert!((a[a.len() - 8] - 0.45).abs() < 0.08 && a[2] < 0.1, "{a:?}");
        assert!((c[c.len() / 2] + 0.2).abs() < 0.03, "{c:?}");
        // steady notes don't bend; a hiss is nothing
        l.set.bend = false;
        out.clear();
        let mut r = 1u32;
        let hiss: Vec<f32> = (0..sr).map(|_| { r = r.wrapping_mul(1664525).wrapping_add(1013904223); (r >> 16) as f32 / 65536.0 * 0.4 - 0.2 }).collect();
        l.push(&hiss, &mut out);
        assert!(out.is_empty(), "{out:?}");
    }

    #[test]
    fn calibration() {
        let (gate, top) = calibrated(&[-62.0, -60.0, -61.0], &[-30.0, -15.0, -14.0]).unwrap();
        assert!(gate > -58.0 && gate < -45.0 && (-16.0..=-13.0).contains(&top));
        assert!(calibrated(&[-30.0; 5], &[-25.0; 5]).is_none(), "no difference");
    }
}
