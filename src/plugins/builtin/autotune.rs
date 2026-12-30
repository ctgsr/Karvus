//! Voices put on other notes while they sing: Autotune, Harmonizer and Voice crack.

use std::collections::VecDeque;
use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{choice, int, lin, log, toggle, ParamDesc};
use crate::dsp::notes::NOTE_NAMES;
use crate::dsp::rt::shift::{Grains, Past};
use crate::dsp::rt::track::{lowest, Track, RANGES};
use crate::dsp::rt::{db_to_gain, ms_coef, Noise, Smoother};
use crate::plugins::MidiEvent;

/// The scales offered here, as bits from the key up. Append only: saved by place.
pub const SCALES: &[&str] = &[
    "All notes", "Major", "Minor", "Harmonic minor", "Melodic minor", "Dorian", "Phrygian", "Lydian", "Mixolydian", "Locrian", "Major pentatonic", "Minor pentatonic", "Blues", "Whole tone", "Diminished", "Hijaz", "Only the key",
    "Key and fifth",
];
const STEPS: &[&[u8]] = &[
    &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
    &[0, 2, 4, 5, 7, 9, 11],
    &[0, 2, 3, 5, 7, 8, 10],
    &[0, 2, 3, 5, 7, 8, 11],
    &[0, 2, 3, 5, 7, 9, 11],
    &[0, 2, 3, 5, 7, 9, 10],
    &[0, 1, 3, 5, 7, 8, 10],
    &[0, 2, 4, 6, 7, 9, 11],
    &[0, 2, 4, 5, 7, 9, 10],
    &[0, 1, 3, 5, 6, 8, 10],
    &[0, 2, 4, 7, 9],
    &[0, 3, 5, 7, 10],
    &[0, 3, 5, 6, 7, 10],
    &[0, 2, 4, 6, 8, 10],
    &[0, 2, 3, 5, 6, 8, 9, 11],
    &[0, 1, 4, 5, 7, 8, 10],
    &[0],
    &[0, 7],
];

/// A scale in a key: places on it are counted from the key upwards.
#[derive(Clone, Copy)]
pub(super) struct Ladder {
    key: i32,
    steps: &'static [u8],
}

impl Ladder {
    pub fn new(key: f32, scale: f32) -> Self {
        Self { key: key.round() as i32, steps: STEPS[(scale.round().max(0.0) as usize).min(STEPS.len() - 1)] }
    }
    pub fn note(&self, place: i32) -> f32 {
        let n = self.steps.len() as i32;
        (self.key + 12 * place.div_euclid(n) + self.steps[place.rem_euclid(n) as usize] as i32) as f32
    }
    /// The place nearest to `midi`.
    pub fn nearest(&self, midi: f32) -> i32 {
        let n = self.steps.len() as i32;
        let from = ((midi - self.key as f32) / 12.0).floor() as i32 * n;
        (from..=from + n).min_by(|a, b| (self.note(*a) - midi).abs().total_cmp(&(self.note(*b) - midi).abs())).unwrap_or(from)
    }
}

fn midi_of(hz: f32) -> f32 {
    69.0 + 12.0 * (hz / 440.0).log2()
}
fn ratio_of(st: f32) -> f32 {
    2f32.powf(st / 12.0)
}

/// The notes the track holds, with their tuning.
pub(super) struct Held {
    keys: Vec<(u8, f32)>,
    /// The last note let go: it stays until another comes.
    last: Option<f32>,
    /// Notes on their way: they wait as long as the sound does (when they are due, by `now`).
    coming: VecDeque<(u64, MidiEvent)>,
    now: u64,
}

impl Default for Held {
    fn default() -> Self {
        Self { keys: Vec::with_capacity(128), last: None, coming: VecDeque::with_capacity(COMING), now: 0 }
    }
}

const COMING: usize = 1024;

impl Held {
    /// A note to be heard `late` samples from now.
    pub fn wait(&mut self, e: &MidiEvent, late: f32) {
        if self.coming.len() == COMING && let Some((_, e)) = self.coming.pop_front() {
            self.hear(&e);
        }
        self.coming.push_back((self.now + late as u64, *e));
    }
    /// One sample on.
    #[inline]
    pub fn step(&mut self) {
        while self.coming.front().is_some_and(|c| c.0 <= self.now) {
            if let Some((_, e)) = self.coming.pop_front() {
                self.hear(&e);
            }
        }
        self.now += 1;
    }
    pub fn hear(&mut self, e: &MidiEvent) {
        let off = |s: &mut Self, key: u8| {
            if let Some(i) = s.keys.iter().position(|k| k.0 == key) {
                let (k, t) = s.keys.remove(i);
                s.last = Some(k as f32 + t);
            }
        };
        if e.is_note_on() {
            off(self, e.d1);
            if self.keys.len() < 128 {
                self.keys.push((e.d1, 0.0));
            }
        } else if e.status & 0xF0 == 0x80 || e.status & 0xF0 == 0x90 {
            off(self, e.d1);
        } else if e.is_tuning() {
            if let Some(k) = self.keys.iter_mut().find(|k| k.0 == e.d1) {
                k.1 = e.semitones() as f32;
            }
        } else if e.status & 0xF0 == 0xB0 && (e.d1 == 120 || e.d1 == 123) {
            self.keys.clear();
        }
    }
    /// The held note nearest to `midi`.
    pub fn nearest(&self, midi: f32) -> Option<f32> {
        self.keys.iter().map(|k| k.0 as f32 + k.1).min_by(|a, b| (a - midi).abs().total_cmp(&(b - midi).abs())).or(self.last)
    }
    pub fn count(&self) -> usize {
        self.keys.len()
    }
    /// The `k`th held note, in the order they were played.
    pub fn nth(&self, k: usize) -> Option<f32> {
        self.keys.get(k).map(|k| k.0 as f32 + k.1)
    }
}

/// A voice, its pitch, and the delay that both need.
#[derive(Default)]
struct Voice {
    past: Past,
    track: Track,
    late: f32,
    /// Its pitch as a note, and whether it has one now.
    midi: f32,
    hz: f32,
    sr: f32,
}

/// The longest extra delay of a copy.
const COPY_MS: f32 = 120.0;

impl Voice {
    fn reset(&mut self, sr: f32) {
        self.past.resize((Grains::late(lowest(2.0), sr) + (COPY_MS * 0.001 + 0.05) * sr) as usize);
        self.track.resize(sr);
        (self.late, self.midi, self.hz, self.sr) = (0.0, 60.0, 0.0, sr);
    }
    fn set(&mut self, range: f32, sr: f32) {
        let low = lowest(range);
        self.track.set_lowest(low);
        self.late = Grains::late(low, sr);
    }
    #[inline]
    fn push(&mut self, x: [f32; 2]) {
        self.past.push(x);
        self.track.push(0.5 * (x[0] + x[1]));
        // (a grain begins about a wave before the place it is for)
        let ahead = if self.hz > 0.0 { self.sr / self.hz } else { 0.0 };
        let hz = self.track.at(self.late - ahead);
        if hz != self.hz {
            self.hz = hz;
            if hz > 0.0 {
                self.midi = midi_of(hz);
            }
        }
    }
    fn dry(&self) -> [f32; 2] {
        self.past.sample(self.past.now() - self.late as i64)
    }
}

// ---------------------------------------------------------------- autotune

const TUNE_P: &[ParamDesc] = &[
    choice("Follow", &["Scale", "Notes"], 0.0),
    choice("Key", &NOTE_NAMES, 0.0),
    choice("Scale", SCALES, 0.0),
    lin("Speed", 0.0, 400.0, 20.0, "ms"),
    lin("Amount", 0.0, 100.0, 100.0, "%"),
    lin("Humanize", 0.0, 100.0, 0.0, "%"),
    lin("Keep vibrato", 0.0, 100.0, 0.0, "%"),
    lin("Transpose", -24.0, 24.0, 0.0, "st"),
    lin("Formant", -12.0, 12.0, 0.0, "st"),
    choice("Range", RANGES, 1.0),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
];
pub const TUNE_SUNG: usize = 0;
pub const TUNE_NOTE: usize = 1;
pub const TUNE_BY: usize = 2;

pub static AUTOTUNE: Desc = Desc {
    id: "karvus.autotune",
    name: "Autotune",
    category: "Voice",
    instrument: false,
    help: "Pulls a voice or any single line onto the notes of a scale, or onto the notes of a track (this one, or the one chosen under Notes from). Speed 0 is the hard, robotic snap; 100 ms and more is a gentle fix. Humanize lets long notes breathe, Keep vibrato corrects the note and leaves its wobble. Set Range to the voice: a high voice is heard with less delay.",
    params: TUNE_P,
    meters: 3,
    scope: 0,
    new: || Box::new(Autotune::default()),
};

#[derive(Default)]
struct Autotune {
    voice: Voice,
    grains: Grains,
    held: Held,
    /// The note aimed at, for how many samples, and the correction now.
    note: f32,
    on: f32,
    by: f32,
    /// The pitch without its vibrato.
    calm: f32,
    calm_by: f32,
    quiet: f32,
    sr: f32,
}

impl Dsp for Autotune {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, calm_by: ms_coef(sr, 120.0), quiet: f32::MAX, note: -1.0, ..Default::default() };
        self.voice.reset(sr);
        self.grains.resize(sr);
    }

    fn latency(&self, p: &[f32]) -> usize {
        Grains::late(lowest(p[9]), self.sr) as usize
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        self.voice.set(p[9], sr);
        let scale = Ladder::new(p[1], p[2]);
        let (fast, slow) = (ms_coef(sr, p[3]), ms_coef(sr, p[3] + 3.0 * p[5]));
        let (amount, keep, wet) = (p[4] / 100.0, p[6] / 100.0, p[10] / 100.0);
        let formant = ratio_of(p[8]);
        let mut ev = events.iter().peekable();
        let [ol, or] = output;
        for i in 0..ol.len() {
            while let Some(e) = ev.next_if(|e| e.offset as usize <= i) {
                self.held.wait(e, self.voice.late);
            }
            self.held.step();
            self.voice.push([input[0][i], input[1][i]]);
            let hz = self.voice.hz;
            if hz > 0.0 {
                let m = self.voice.midi;
                // (a new sound, or a jump to another note)
                if self.quiet > 0.03 * sr {
                    (self.note, self.by, self.calm) = (-1.0, 0.0, m);
                }
                self.quiet = 0.0;
                self.calm = if (m - self.calm).abs() > 0.8 { m } else { m + (self.calm - m) * self.calm_by };
                let sung = m + (self.calm - m) * keep;
                let to = if p[0] > 0.5 {
                    self.held.nearest(sung).unwrap_or(sung)
                } else {
                    let near = scale.note(scale.nearest(sung));
                    // between two notes it stays on the one it was on
                    let own = self.note >= 0.0 && scale.note(scale.nearest(self.note)) == self.note;
                    if own && (self.note - sung).abs() < (near - sung).abs() + 0.2 { self.note } else { near }
                };
                self.on = if to == self.note { self.on + 1.0 } else { 0.0 };
                self.note = to;
                let k = if self.on > 0.15 * sr { slow } else { fast };
                let want = to - sung;
                self.by = want + (self.by - want) * k;
            } else {
                self.quiet += 1.0;
            }
            let y = self.grains.next(&self.voice.past, self.voice.late, hz, sr, ratio_of(self.by * amount + p[7]), formant);
            let x = self.voice.dry();
            ol[i] = x[0] + (y[0] - x[0]) * wet;
            or[i] = x[1] + (y[1] - x[1]) * wet;
        }
        let on = self.quiet < 0.1 * sr;
        cx.shared.set_meter(TUNE_SUNG, if on { self.voice.midi } else { 0.0 });
        cx.shared.set_meter(TUNE_NOTE, if on { self.note.max(0.0) } else { 0.0 });
        cx.shared.set_meter(TUNE_BY, if on { self.by * amount } else { 0.0 });
    }
}

// ---------------------------------------------------------------- harmonizer

const VOICES: usize = 4;
const OFF: f32 = -48.0;

const HARMONY_P: &[ParamDesc] = &[
    choice("Follow", &["Semitones", "Scale steps", "Notes"], 1.0),
    choice("Key", &NOTE_NAMES, 0.0),
    choice("Scale", SCALES, 1.0),
    lin("Lead", OFF, 6.0, 0.0, "dB"),
    lin("Loosen", 0.0, 100.0, 20.0, "%"),
    choice("Range", RANGES, 1.0),
    int("Voice 1 interval", -24.0, 24.0, 2.0),
    lin("Voice 1 level", OFF, 6.0, -3.0, "dB"),
    lin("Voice 1 pan", -100.0, 100.0, -50.0, "%"),
    lin("Voice 1 delay", 0.0, 100.0, 8.0, "ms"),
    lin("Voice 1 formant", -12.0, 12.0, 0.0, "st"),
    int("Voice 2 interval", -24.0, 24.0, 4.0),
    lin("Voice 2 level", OFF, 6.0, -3.0, "dB"),
    lin("Voice 2 pan", -100.0, 100.0, 50.0, "%"),
    lin("Voice 2 delay", 0.0, 100.0, 14.0, "ms"),
    lin("Voice 2 formant", -12.0, 12.0, 0.0, "st"),
    int("Voice 3 interval", -24.0, 24.0, -3.0),
    lin("Voice 3 level", OFF, 6.0, OFF, "dB"),
    lin("Voice 3 pan", -100.0, 100.0, -80.0, "%"),
    lin("Voice 3 delay", 0.0, 100.0, 19.0, "ms"),
    lin("Voice 3 formant", -12.0, 12.0, 0.0, "st"),
    int("Voice 4 interval", -24.0, 24.0, -7.0),
    lin("Voice 4 level", OFF, 6.0, OFF, "dB"),
    lin("Voice 4 pan", -100.0, 100.0, 80.0, "%"),
    lin("Voice 4 delay", 0.0, 100.0, 25.0, "ms"),
    lin("Voice 4 formant", -12.0, 12.0, 0.0, "st"),
];

pub static HARMONIZER: Desc = Desc {
    id: "karvus.harmonizer",
    name: "Harmonizer",
    category: "Voice",
    instrument: false,
    help: "Up to four more singers made from one. Each sings an interval above or below: in steps of the scale (2 is a third, 4 a fifth), in plain semitones, or the notes of a track, one voice for each held note. Loosen lets them stray from each other a little. A level all the way down turns a voice off.",
    params: HARMONY_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Harmonizer::default()),
};

#[derive(Default)]
struct Harmonizer {
    voice: Voice,
    held: Held,
    grains: [Grains; VOICES],
    by: [Smoother; VOICES],
    level: [[Smoother; 2]; VOICES],
    lead: Smoother,
    /// How far each strays, and where it is going.
    stray: [(f32, f32); VOICES],
    random: Noise,
    next: f32,
    sr: f32,
}

impl Dsp for Harmonizer {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, random: Noise(0x5EED_4A11), ..Default::default() };
        self.voice.reset(sr);
        self.lead.reset(sr, 20.0);
        for k in 0..VOICES {
            self.grains[k].resize(sr);
            self.by[k].reset(sr, 12.0);
            self.level[k].iter_mut().for_each(|l| l.reset(sr, 20.0));
        }
    }

    fn latency(&self, p: &[f32]) -> usize {
        Grains::late(lowest(p[5]), self.sr) as usize
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        self.voice.set(p[5], sr);
        let scale = Ladder::new(p[1], p[2]);
        let loose = p[4] / 100.0;
        let gain = |db: f32| if db <= OFF { 0.0 } else { db_to_gain(db) };
        let lead = gain(p[3]);
        let mut ev = events.iter().peekable();
        let [ol, or] = output;
        for i in 0..ol.len() {
            while let Some(e) = ev.next_if(|e| e.offset as usize <= i) {
                self.held.wait(e, self.voice.late);
            }
            self.held.step();
            self.voice.push([input[0][i], input[1][i]]);
            self.next -= 1.0;
            if self.next <= 0.0 {
                self.next = 0.12 * sr;
                self.stray.iter_mut().for_each(|s| s.1 = self.random.next());
            }
            let m = self.voice.midi;
            let g = self.lead.next(lead);
            let x = self.voice.dry();
            let mut y = [x[0] * g, x[1] * g];
            for k in 0..VOICES {
                let v = &p[6 + 5 * k..11 + 5 * k];
                let (to, on) = match p[0].round() as i32 {
                    0 => (v[0], true),
                    1 => {
                        let at = scale.nearest(m);
                        (scale.note(at + v[0].round() as i32) - scale.note(at), true)
                    }
                    _ => match self.held.nth(k) {
                        Some(n) => (n - m, true),
                        None => (self.by[k].value, false),
                    },
                };
                let level = if on { gain(v[1]) } else { 0.0 };
                let pan = v[2] / 100.0;
                let (l, r) = (self.level[k][0].next(level * (1.0 - pan).min(1.0)), self.level[k][1].next(level * (1.0 + pan).min(1.0)));
                let s = &mut self.stray[k];
                s.0 += (s.1 - s.0) * 12.0 / sr;
                let by = self.by[k].next(to) + s.0 * loose * 0.4;
                if l + r < 1e-5 && level == 0.0 {
                    continue;
                }
                let late = (self.voice.late + (v[3] + (1.0 + s.0) * loose * 8.0).min(COPY_MS) * 0.001 * sr).round();
                let c = self.grains[k].next(&self.voice.past, late, self.voice.track.at(late), sr, ratio_of(by), ratio_of(v[4]));
                y[0] += c[0] * l;
                y[1] += c[1] * r;
            }
            ol[i] = y[0];
            or[i] = y[1];
        }
    }
}

// ---------------------------------------------------------------- voice crack

const CRACK_P: &[ParamDesc] = &[
    choice("When", &["At random", "On loud notes", "When a note starts"], 0.0),
    lin("Chance", 0.0, 100.0, 50.0, "%"),
    log("Rate", 0.2, 12.0, 2.0, "Hz"),
    log("Length", 20.0, 600.0, 110.0, "ms"),
    lin("Threshold", -40.0, 0.0, -16.0, "dB"),
    lin("Jump", 1.0, 24.0, 12.0, "st"),
    choice("Direction", &["Up", "Down", "Either"], 0.0),
    lin("Glide", 0.0, 80.0, 8.0, "ms"),
    choice("Range", RANGES, 1.0),
    toggle("Whole throat", false),
];

pub static CRACK: Desc = Desc {
    id: "karvus.crack",
    name: "Voice crack",
    category: "Voice",
    instrument: false,
    help: "The voice breaks: for a moment it jumps an octave and falls back. At random, on loud notes, or as each note starts. Whole throat moves the vowel too, for a squeak instead of a yodel. The same song cracks in the same places every time.",
    params: CRACK_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Crack::default()),
};

#[derive(Default)]
struct Crack {
    voice: Voice,
    grains: Grains,
    random: Noise,
    /// Samples until the next try, left of the crack under way, and its interval.
    wait: f32,
    left: f32,
    jump: f32,
    by: f32,
    level: f32,
    loud: bool,
    quiet: f32,
    sr: f32,
}

impl Dsp for Crack {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, random: Noise(0xC4AC_4ED1), quiet: f32::MAX, ..Default::default() };
        self.voice.reset(sr);
        self.grains.resize(sr);
    }

    fn latency(&self, p: &[f32]) -> usize {
        Grains::late(lowest(p[8]), self.sr) as usize
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        self.voice.set(p[8], sr);
        let (glide, fall) = (ms_coef(sr, p[7]), ms_coef(sr, 60.0));
        let over = db_to_gain(p[4]);
        let [ol, or] = output;
        for i in 0..ol.len() {
            self.voice.push([input[0][i], input[1][i]]);
            let x = self.voice.dry();
            let hz = self.voice.hz;
            self.level = (self.level * fall).max(0.5 * (x[0] + x[1]).abs());
            let began = hz > 0.0 && self.quiet > 0.03 * sr;
            self.quiet = if hz > 0.0 { 0.0 } else { self.quiet + 1.0 };
            let loud = self.level > over;
            self.wait -= 1.0;
            let mut chance = |now: bool| now && 0.5 + 0.5 * self.random.next() < p[1] / 100.0;
            let go = match p[0].round() as i32 {
                1 => chance(loud && !self.loud),
                2 => chance(began),
                _ if self.wait <= 0.0 => {
                    let go = chance(true);
                    self.wait = sr / p[2].max(0.05) * (1.0 + 0.6 * self.random.next());
                    go
                }
                _ => false,
            };
            // (loud until it has clearly fallen)
            self.loud = loud || (self.loud && self.level > over * 0.6);
            if go {
                let up = match p[6].round() as i32 {
                    0 => true,
                    1 => false,
                    _ => self.random.next() > 0.0,
                };
                self.jump = if up { p[5] } else { -p[5] };
                self.left = p[3] * 0.001 * sr * (1.0 + 0.4 * self.random.next());
            }
            self.left -= 1.0;
            let to = if self.left > 0.0 { self.jump } else { 0.0 };
            self.by = to + (self.by - to) * glide;
            let r = ratio_of(self.by);
            let y = self.grains.next(&self.voice.past, self.voice.late, hz, sr, r, if p[9] > 0.5 { r.sqrt() } else { 1.0 });
            ol[i] = y[0];
            or[i] = y[1];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, render_with, rms};
    use super::*;
    use crate::audio::AudioBuf;
    use crate::dsp::rt::track::tests::voice;

    const SR: f32 = 48_000.0;

    fn sung(secs: f32, midi: impl Fn(f32) -> f32) -> AudioBuf {
        let v = voice(SR, (secs * SR) as usize, |i| 440.0 * 2f32.powf((midi(i as f32 / SR) - 69.0) / 12.0));
        let mut b = AudioBuf::new(2, v.len(), SR as u32);
        b.channels = vec![v.clone(), v];
        b
    }
    /// The notes heard over time, every 10 ms.
    fn notes(b: &AudioBuf) -> Vec<f32> {
        let mut t = Track::default();
        t.resize(SR);
        let mut out = Vec::new();
        for (i, x) in b.channels[0].iter().enumerate() {
            t.push(*x);
            if i % 480 == 0 {
                out.push(if t.at(0.0) > 0.0 { midi_of(t.at(0.0)) } else { 0.0 });
            }
        }
        out
    }
    fn near(all: &[f32], to: f32, by: f32) -> bool {
        all.iter().all(|n| (n - to).abs() < by)
    }

    #[test]
    fn autotune_snaps_to_the_scale() {
        // 40 cents sharp of A, and a B flat that C major doesn't have
        for (from, to) in [(57.4, 57.0), (57.0, 57.0), (58.2, 59.0), (64.3, 64.0)] {
            let y = render("karvus.autotune", &[("Scale", 1.0), ("Speed", 0.0)], &sung(1.0, |_| from));
            let n = notes(&y);
            assert!(near(&n[30..95], to, 0.06), "{from}: {:?}", &n[30..40]);
        }
    }

    #[test]
    fn autotune_leaves_what_is_asked() {
        let wobble = |t: f32| 57.3 + 0.35 * (2.0 * std::f32::consts::PI * 5.5 * t).sin();
        let spread = |n: &[f32]| n.iter().fold(0.0f32, |m, v| m.max(*v)) - n.iter().fold(99.0f32, |m, v| m.min(*v));
        let x = sung(2.0, wobble);
        let flat = notes(&render("karvus.autotune", &[("Scale", 1.0), ("Speed", 0.0)], &x));
        let kept = notes(&render("karvus.autotune", &[("Scale", 1.0), ("Speed", 0.0), ("Keep vibrato", 100.0)], &x));
        let (a, b) = (spread(&flat[60..190]), spread(&kept[60..190]));
        let mean = kept[60..190].iter().sum::<f32>() / 130.0;
        assert!(a < 0.25 && b > 0.5 && (mean - 57.0).abs() < 0.1, "{a} {b} {mean}");
        let none = notes(&render("karvus.autotune", &[("Amount", 0.0)], &sung(1.0, |_| 57.4)));
        assert!(near(&none[30..95], 57.4, 0.06));
        // slower than half a second of singing
        let slow = notes(&render("karvus.autotune", &[("Speed", 400.0)], &sung(1.0, |_| 57.4)));
        assert!(slow[20] > 57.15 && slow[95] < 57.12, "{} {}", slow[20], slow[95]);
    }

    #[test]
    fn autotune_sings_the_tracks_notes() {
        let ev = [MidiEvent::note_on(0, 60, 100), MidiEvent::note_off(24_000, 60), MidiEvent::note_on(24_000, 55, 100)];
        let y = render_with("karvus.autotune", &[("Follow", 1.0), ("Speed", 0.0)], &sung(1.0, |_| 57.4), &ev);
        let n = notes(&y);
        assert!(near(&n[20..48], 60.0, 0.08) && near(&n[60..95], 55.0, 0.08), "{n:?}");
    }

    #[test]
    fn harmonies_follow_the_scale() {
        // in C major a third above A is C, above B is D: three semitones; above C it's four
        for (from, to) in [(57.0, 60.0), (59.0, 62.0), (60.0, 64.0)] {
            let y = render("karvus.harmonizer", &[("Lead", OFF), ("Voice 2 level", OFF), ("Loosen", 0.0)], &sung(1.0, |_| from));
            let n = notes(&y);
            assert!(near(&n[30..95], to, 0.08), "{from}: {:?}", &n[30..40]);
        }
        let y = render("karvus.harmonizer", &[("Follow", 0.0), ("Lead", OFF), ("Voice 1 interval", -5.0), ("Voice 2 level", OFF), ("Loosen", 0.0)], &sung(1.0, |_| 57.0));
        assert!(near(&notes(&y)[30..95], 52.0, 0.08));
        // held notes: one voice each, silence without any
        let ev = [MidiEvent::note_on(12_000, 62, 100), MidiEvent::note_off(30_000, 62)];
        let y = render_with("karvus.harmonizer", &[("Follow", 2.0), ("Lead", OFF), ("Loosen", 0.0)], &sung(1.0, |_| 57.0), &ev);
        let l = &y.channels[0];
        assert!(rms(&l[4000..11_900]) < 1e-4 && rms(&l[40_000..]) < 1e-4, "{} {}", rms(&l[4000..11_000]), rms(&l[40_000..]));
        assert!(near(&notes(&y)[36..60], 62.0, 0.1));
    }

    #[test]
    fn voices_crack_and_come_back() {
        let x = sung(4.0, |_| 57.0);
        let set = [("Rate", 3.0), ("Chance", 100.0)];
        let n = notes(&render("karvus.crack", &set, &x));
        let up = n[20..].iter().filter(|v| (**v - 69.0).abs() < 0.3).count();
        let home = n[20..].iter().filter(|v| (**v - 57.0).abs() < 0.3).count();
        assert!(up > 30 && home > 120, "{up} up, {home} home of {}", n.len());
        assert_eq!(n, notes(&render("karvus.crack", &set, &x)), "the same every time");
        assert!(near(&notes(&render("karvus.crack", &[("Chance", 0.0)], &x))[30..], 57.0, 0.05));
    }
}
