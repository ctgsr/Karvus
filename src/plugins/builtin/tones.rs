//! Sounds given a vowel or a chord: Vowel filter and Chord resonator.

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{biquad_coeffs, choice, int, lin, log, ParamDesc};
use crate::dsp::rt::{db_to_gain, ms_coef, peak, sane, saturate, Allpass1, Biquad, DelayLine, EnvFollower, Lfo, Rest, Smoother, LFO_SHAPES, SYNC_CHOICES};
use crate::plugins::MidiEvent;

// ---------------------------------------------------------------- vowel filter

const PLACES: usize = 5;

/// Formants of sung vowels (Hz, dB, width in Hz) for a low and a high voice, as measured by
/// many: A E I O U.
const LOW: [[(f32, f32, f32); PLACES]; 5] = [
    [(600.0, 0.0, 60.0), (1040.0, -7.0, 70.0), (2250.0, -9.0, 110.0), (2450.0, -9.0, 120.0), (2750.0, -20.0, 130.0)],
    [(400.0, 0.0, 40.0), (1620.0, -12.0, 80.0), (2400.0, -9.0, 100.0), (2800.0, -12.0, 120.0), (3100.0, -18.0, 120.0)],
    [(250.0, 0.0, 60.0), (1750.0, -20.0, 90.0), (2600.0, -16.0, 100.0), (3050.0, -22.0, 120.0), (3340.0, -28.0, 120.0)],
    [(400.0, 0.0, 40.0), (750.0, -11.0, 80.0), (2400.0, -21.0, 100.0), (2600.0, -20.0, 120.0), (2900.0, -40.0, 120.0)],
    [(350.0, 0.0, 40.0), (600.0, -20.0, 80.0), (2400.0, -32.0, 100.0), (2675.0, -28.0, 120.0), (2950.0, -36.0, 120.0)],
];
const HIGH: [[(f32, f32, f32); PLACES]; 5] = [
    [(800.0, 0.0, 80.0), (1150.0, -6.0, 90.0), (2900.0, -20.0, 120.0), (3900.0, -30.0, 130.0), (4950.0, -46.0, 140.0)],
    [(350.0, 0.0, 60.0), (2000.0, -14.0, 100.0), (2800.0, -12.0, 120.0), (3600.0, -32.0, 150.0), (4950.0, -46.0, 200.0)],
    [(270.0, 0.0, 60.0), (2140.0, -12.0, 90.0), (2950.0, -26.0, 100.0), (3900.0, -26.0, 120.0), (4950.0, -44.0, 120.0)],
    [(450.0, 0.0, 70.0), (800.0, -11.0, 80.0), (2830.0, -22.0, 100.0), (3800.0, -22.0, 130.0), (4950.0, -40.0, 135.0)],
    [(325.0, 0.0, 50.0), (700.0, -16.0, 60.0), (2700.0, -30.0, 170.0), (3800.0, -36.0, 180.0), (4950.0, -56.0, 200.0)],
];

fn vowel_text(v: f32) -> String {
    let k = v.clamp(0.0, 4.0);
    let (a, t) = (k.floor(), k.fract());
    let name = |i: f32| ["A", "E", "I", "O", "U"][(i as usize).min(4)];
    if t < 0.02 { name(a).into() } else if t > 0.98 { name(a + 1.0).into() } else { format!("{} {:.0}% {}", name(a), t * 100.0, name(a + 1.0)) }
}

const VOWEL_P: &[ParamDesc] = &[
    crate::dsp::effects::ftext("Vowel", 0.0, 4.0, 0.0, vowel_text),
    choice("Voice", &["Low", "High"], 0.0),
    lin("Size", -12.0, 12.0, 0.0, "st"),
    lin("Sharpness", 0.0, 100.0, 50.0, "%"),
    lin("LFO depth", 0.0, 4.0, 0.0, ""),
    log("LFO rate", 0.05, 20.0, 1.0, "Hz"),
    choice("LFO sync", SYNC_CHOICES, 0.0),
    choice("LFO shape", LFO_SHAPES, 0.0),
    lin("Follow level", -4.0, 4.0, 0.0, ""),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];

pub static VOWEL: Desc = Desc {
    id: "karvus.vowel",
    name: "Vowel filter",
    category: "Voice",
    instrument: false,
    help: "Gives any sound a mouth: A, E, I, O, U and all between them. Bright sounds with many harmonics speak best (saws, organs, distorted guitars). Size is how big the throat is. An LFO or the loudness of the sound can move the vowel.",
    params: VOWEL_P,
    meters: 1,
    scope: 0,
    new: || Box::new(Vowel::default()),
};

#[derive(Default)]
struct Vowel {
    form: [[Biquad; PLACES]; 2],
    gains: [f32; PLACES],
    lfo: Lfo,
    env: EnvFollower,
    at: Smoother,
    count: usize,
    sr: f32,
}

/// Samples between two moves of the filters.
const MOVE: usize = 16;

impl Dsp for Vowel {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, ..Default::default() };
        self.env.set(sr, 8.0, 120.0);
        // (in steps of `MOVE`)
        self.at.reset(sr / MOVE as f32, 12.0);
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        let table = if p[1] > 0.5 { &HIGH } else { &LOW };
        let size = 2f32.powf(-p[2] / 12.0);
        // from twice as wide as a mouth to a third
        let sharp = 2f32.powf((p[3] / 100.0 - 0.5) * 3.2);
        let (wet, out) = (p[9] / 100.0, db_to_gain(p[10]));
        let [ol, or] = output;
        let mut at = 0.0;
        for i in 0..ol.len() {
            let x = [input[0][i], input[1][i]];
            let loud = self.env.next(x[0].abs().max(x[1].abs()));
            let lfo = self.lfo.next(p[7].round() as usize, p[5], p[6].round() as usize, cx.transport, i, sr);
            if self.count % MOVE == 0 {
                at = self.at.next((p[0] + 0.5 * p[4] * lfo + p[8] * loud.min(1.0)).clamp(0.0, 4.0));
                let (k, t) = ((at as usize).min(3), at - (at as usize).min(3) as f32);
                for f in 0..PLACES {
                    let (a, b) = (table[k][f], table[k + 1][f]);
                    let hz = (a.0 * (b.0 / a.0).powf(t) * size).min(sr * 0.45);
                    let wide = (a.2 + (b.2 - a.2) * t) * size;
                    let c = biquad_coeffs(2, hz, (hz / wide * 0.6 * sharp).max(0.5), 0.0, sr);
                    self.form[0][f].c = c;
                    self.form[1][f].c = c;
                    // narrow ones pass less of a full sound: make up for it
                    self.gains[f] = db_to_gain((a.1 + (b.1 - a.1) * t) * 0.8) * 3.2 * sharp.sqrt();
                }
            }
            self.count = (self.count + 1) % MOVE;
            for (c, o) in [&mut *ol, &mut *or].into_iter().enumerate() {
                let y: f32 = self.form[c].iter_mut().zip(&self.gains).map(|(b, g)| b.next(x[c]) * g).sum();
                o[i] = x[c] + (y * out - x[c]) * wet;
            }
        }
        cx.shared.set_meter(0, at.max(self.at.value));
    }
}

// ---------------------------------------------------------------- chord resonator

const STRINGS: usize = 8;
pub const CHORDS: &[(&str, &[i32])] = &[
    ("One note", &[0]),
    ("Octaves", &[0, 12, 24]),
    ("Fifth", &[0, 7, 12]),
    ("Major", &[0, 4, 7, 12]),
    ("Minor", &[0, 3, 7, 12]),
    ("Sus2", &[0, 2, 7, 12]),
    ("Sus4", &[0, 5, 7, 12]),
    ("Major 7", &[0, 4, 7, 11, 14]),
    ("Minor 7", &[0, 3, 7, 10, 14]),
    ("Dominant 7", &[0, 4, 7, 10]),
    ("Minor 9", &[0, 7, 10, 14, 15]),
    ("Diminished", &[0, 3, 6, 9]),
    ("Augmented", &[0, 4, 8, 12]),
    ("Harmonics", &[0, 12, 19, 24, 28, 31]),
];
pub(super) const CHORD_NAMES: &[&str] = &["One note", "Octaves", "Fifth", "Major", "Minor", "Sus2", "Sus4", "Major 7", "Minor 7", "Dominant 7", "Minor 9", "Diminished", "Augmented", "Harmonics", "The track's notes"];

const RESO_P: &[ParamDesc] = &[
    int("Note", 24.0, 84.0, 48.0),
    choice("Chord", CHORD_NAMES, 4.0),
    log("Decay", 0.05, 20.0, 1.5, "s"),
    lin("Brightness", 0.0, 100.0, 60.0, "%"),
    lin("Position", 2.0, 50.0, 22.0, "%"),
    lin("Stiffness", 0.0, 100.0, 0.0, "%"),
    lin("Detune", 0.0, 50.0, 4.0, "ct"),
    lin("Width", 0.0, 100.0, 60.0, "%"),
    lin("Mix", 0.0, 100.0, 45.0, "%"),
    lin("Output", -24.0, 12.0, 0.0, "dB"),
];

pub static RESONATOR: Desc = Desc {
    id: "karvus.resonator",
    name: "Chord resonator",
    category: "Voice",
    instrument: false,
    help: "Strings tuned to a chord ring along with whatever plays: drums become harps, a voice hums its own chord. Position is where along the string the sound strikes it, Stiffness bends it towards bells. Set Chord to the track's notes to play the strings from the piano roll.",
    params: RESO_P,
    meters: 0,
    scope: 0,
    new: || Box::new(Resonator::default()),
};

#[derive(Default)]
struct Strand {
    line: DelayLine,
    /// Where the sound comes in, a second time after `Position`.
    strike: DelayLine,
    damp: f32,
    /// What stands still in the string, taken out: only waves ring.
    still: f32,
    stiff: [Allpass1; 2],
    wave: Smoother,
    level: Smoother,
    /// The note it is tuned to (-1: none yet), and whether it is being struck.
    note: f32,
    held: bool,
    age: u64,
}

#[derive(Default)]
struct Resonator {
    strings: [Strand; STRINGS],
    cut: [Biquad; 2],
    rest: Rest,
    age: u64,
    by_hand: bool,
    sr: f32,
}

impl Dsp for Resonator {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, ..Default::default() };
        for s in self.strings.iter_mut() {
            s.line.resize((sr / 20.0) as usize);
            s.strike.resize((sr / 20.0) as usize);
            s.wave.reset(sr, 6.0);
            s.level.reset(sr, 8.0);
            s.note = -1.0;
        }
        self.cut.iter_mut().for_each(|b| b.c = biquad_coeffs(1, 30.0, 0.707, 0.0, sr));
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        let p = cx.p;
        let sr = self.sr;
        let chord = p[1].round() as usize;
        let by_hand = chord >= CHORDS.len();
        if by_hand != self.by_hand {
            self.by_hand = by_hand;
            self.strings.iter_mut().for_each(|s| s.held = false);
        }
        let mut count = CHORDS.get(chord).map_or(0, |c| c.1.len());
        if !by_hand {
            for (k, s) in self.strings.iter_mut().enumerate() {
                s.held = k < count;
                if s.held {
                    s.note = p[0].round() + CHORDS[chord].1[k] as f32;
                }
            }
        }
        let (wet, out) = (p[8] / 100.0, db_to_gain(p[9]));
        let [ol, or] = output;
        // (a string holds a twentieth of a second at most)
        if events.is_empty() && self.rest.now(input, (sr / 10.0) as usize) {
            for i in 0..ol.len() {
                ol[i] = 0.0;
                or[i] = 0.0;
            }
            return;
        }
        #[derive(Clone, Copy, Default)]
        struct Tuned {
            wave: f32,
            back: f32,
            damp: f32,
            still: f32,
            pan: [f32; 2],
        }
        let mut set = [Tuned::default(); STRINGS];
        let tune = |s: &mut Strand, k: usize| {
            if s.note < 0.0 {
                return Tuned::default();
            }
            let off = if k == 0 { 0.0 } else if k % 2 == 0 { p[6] } else { -p[6] } * (0.5 + 0.5 * k as f32 / STRINGS as f32) / 100.0;
            let hz = 440.0 * 2f32.powf((s.note + off - 69.0) / 12.0);
            let wave = sr / hz.clamp(21.0, sr * 0.2);
            // what the loop's filters add to its length at the note itself
            let w = 2.0 * std::f32::consts::PI / wave;
            // highs die sooner: the filter in the loop, from 2 to 128 times the note
            let damp = ms_coef(sr, 1000.0 * wave / (sr * 2.0 * std::f32::consts::PI * 2f32.powf(1.0 + 0.06 * p[3])));
            let still = 0.1 * w;
            let mut late = (damp * w.sin()).atan2(1.0 - damp * w.cos()) / w;
            // (y = x - s, s += still · y: what it adds, and what it leaves)
            let (hr, hi) = (1.0 - w.cos(), w.sin());
            let (dr, di) = (1.0 - (1.0 - still) * w.cos(), (1.0 - still) * w.sin());
            late -= (hi.atan2(hr) - di.atan2(dr)) / w;
            if p[5] > 0.0 {
                for a in s.stiff.iter_mut() {
                    a.set(hz * (2.0 + 30.0 * (1.0 - p[5] / 100.0)), sr);
                    let c = a.coef();
                    late += -((-w.sin()).atan2(c + w.cos()) - (-c * w.sin()).atan2(1.0 + c * w.cos())) / w;
                }
            }
            // the filters also take a little of the note, given back here
            let lost = (1.0 - damp) / (1.0 - 2.0 * damp * w.cos() + damp * damp).sqrt() * (hr.hypot(hi) / dr.hypot(di));
            let back = 0.001f32.powf(wave / (sr * p[2])) / lost;
            let side = if k == 0 { 0.0 } else if k % 2 == 0 { 1.0 } else { -1.0 } * p[7] / 100.0 * (k as f32 / 3.0).min(1.0);
            Tuned { wave: wave - late, back, damp, still, pan: [(1.0 - side).min(1.0), (1.0 + side).min(1.0)] }
        };
        for (k, s) in self.strings.iter_mut().enumerate() {
            set[k] = tune(s, k);
        }
        // a long decay stores more: about as loud at any
        let feed = 0.5 / (0.4 + p[2]).powf(0.35);
        let mut ev = events.iter().peekable();
        for i in 0..ol.len() {
            while let Some(e) = ev.next_if(|e| e.offset as usize <= i) {
                if !by_hand {
                    continue;
                }
                if e.is_note_on() {
                    // its own string again, else the one let go longest ago
                    self.age += 1;
                    let k = (0..STRINGS).find(|k| self.strings[*k].note == e.d1 as f32).or_else(|| (0..STRINGS).min_by_key(|k| (self.strings[*k].held, self.strings[*k].age))).unwrap_or(0);
                    let s = &mut self.strings[k];
                    (s.note, s.held, s.age) = (e.d1 as f32, true, self.age);
                    set[k] = tune(s, k);
                } else if matches!(e.status & 0xF0, 0x80 | 0x90) && e.status < 0xF0 {
                    for s in self.strings.iter_mut().filter(|s| s.held && s.note == e.d1 as f32) {
                        s.held = false;
                    }
                }
            }
            if by_hand {
                count = STRINGS;
            }
            let x = [input[0][i], input[1][i]];
            let m = 0.5 * (x[0] + x[1]) * feed;
            let mut y = [0.0; 2];
            for (s, Tuned { wave, back, damp, still, pan }) in self.strings.iter_mut().zip(set) {
                if wave == 0.0 {
                    continue;
                }
                let wave = s.wave.next(wave).max(3.0);
                let hit = s.level.next(if s.held { 1.0 } else { 0.0 }) * m;
                s.strike.write(hit);
                let x = hit - s.strike.read(1.0 + wave * p[4] / 100.0);
                let r = s.line.read(wave);
                s.damp = r + (s.damp - r) * damp;
                let mut v = s.damp - s.still;
                s.still += v * still;
                if p[5] > 0.0 {
                    v = s.stiff.iter_mut().fold(v, |v, a| a.next(v));
                }
                // (loud ones bend instead of running away)
                let v = v * back + x;
                s.line.write(sane(if v.abs() > 1.0 { v.signum() * (1.0 + saturate(v.abs() - 1.0)) } else { v }));
                y = [y[0] + v * pan[0], y[1] + v * pan[1]];
            }
            let g = out * 0.75 / (count.max(1) as f32).sqrt();
            ol[i] = x[0] + (self.cut[0].next(y[0]) * g - x[0]) * wet;
            or[i] = x[1] + (self.cut[1].next(y[1]) * g - x[1]) * wet;
        }
        // (a string never quite stops)
        if peak(ol).max(peak(or)) < 1e-6 && input.iter().all(|c| peak(c) == 0.0) {
            self.strings.iter_mut().for_each(|s| {
                s.line.clear();
                s.strike.clear();
                (s.damp, s.still) = (0.0, 0.0);
                s.stiff = Default::default();
            });
        }
        self.rest.heard([ol, or]);
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, render_with, rms, tone_level};
    use super::*;
    use crate::audio::AudioBuf;
    use crate::dsp::rt::Saw;

    const SR: u32 = 48_000;

    fn both(v: Vec<f32>) -> AudioBuf {
        let mut b = AudioBuf::new(2, v.len(), SR);
        b.channels = vec![v.clone(), v];
        b
    }

    #[test]
    fn vowels_have_their_formants() {
        assert_eq!(CHORD_NAMES.len(), CHORDS.len() + 1);
        assert!(CHORDS.iter().zip(CHORD_NAMES).all(|(c, n)| c.0 == *n));
        let mut s = Saw::default();
        let x = both((0..SR).map(|_| s.next(100.0, SR as f32) * 0.3).collect());
        for v in 0..5 {
            let y = render("karvus.vowel", &[("Vowel", v as f32)], &x);
            // measured against the saw's own fall: the harmonics near a formant stand out
            let at = |hz: f32| tone_level(&y.channels[0], (hz / 100.0).round() * 100.0, SR) * hz;
            let (f1, f2) = (LOW[v][0].0, LOW[v][1].0);
            let between = (f1 * f2).sqrt();
            assert!(at(f1) > at(f1 * 0.5) * 1.5 && at(f1) > at(between) * 1.3, "{v}: {} {} {}", at(f1 * 0.5), at(f1), at(between));
            let level = 20.0 * (rms(&y.channels[0]) / rms(&x.channels[0])).log10();
            assert!(level.abs() < 5.5, "{v}: {level} dB");
        }
        assert_eq!((vowel_text(0.0), vowel_text(1.5)), ("A".into(), "E 50% I".into()));
    }

    #[test]
    fn strings_ring_in_tune() {
        // one click: how long and how high each string rings
        let mut click = vec![0.0; 3 * SR as usize];
        click[..24].iter_mut().for_each(|v| *v = 0.5);
        for note in [36.0, 48.0, 72.0, 84.0] {
            for (bright, stiff) in [(60.0, 0.0), (10.0, 0.0), (100.0, 0.0), (60.0, 60.0)] {
                let y = render("karvus.resonator", &[("Note", note), ("Chord", 0.0), ("Mix", 100.0), ("Decay", 2.0), ("Brightness", bright), ("Stiffness", stiff)], &both(click.clone()));
                let hz = 440.0 * 2f32.powf((note - 69.0) / 12.0);
                let y = &y.channels[0][4800..];
                let near = |c: f32| tone_level(y, hz * 2f32.powf(c / 1200.0), SR);
                let best = (-40..=40).map(|c| c as f32).max_by(|a, b| near(*a).total_cmp(&near(*b))).unwrap();
                assert!(best.abs() <= 4.0 && near(best) > 1e-4, "note {note}, bright {bright}, stiff {stiff}: {best} cents, {}", near(best));
                // 60 dB in two seconds: 30 in one
                let part = |t: f32| tone_level(&y[(t * SR as f32) as usize..((t + 0.5) * SR as f32) as usize], hz, SR);
                let fall = 20.0 * (part(0.3) / part(1.3)).log10();
                assert!((fall - 30.0).abs() < 4.0, "note {note}, bright {bright}, stiff {stiff}: {fall} dB a second");
            }
        }
    }

    #[test]
    fn strings_follow_the_notes() {
        let mut n = crate::dsp::rt::Noise(4);
        let x = both((0..SR).map(|_| n.next() * 0.1).collect());
        let ev = [MidiEvent::note_on(9600, 64, 100), MidiEvent::note_on(9600, 67, 100), MidiEvent::note_off(24_000, 64), MidiEvent::note_off(24_000, 67)];
        let set = [("Chord", CHORDS.len() as f32), ("Mix", 100.0), ("Decay", 0.3), ("Detune", 0.0)];
        let y = render_with("karvus.resonator", &set, &x, &ev);
        let l = &y.channels[0];
        assert!(rms(&l[..9000]) < 1e-6 && rms(&l[44_000..]) < 0.02 * rms(&l[12_000..24_000]));
        let part = &l[9600..24_000];
        let hz = |k: f32| 440.0 * 2f32.powf((k - 69.0) / 12.0);
        assert!(tone_level(part, hz(64.0), SR) > 5.0 * tone_level(part, hz(65.5), SR) && tone_level(part, hz(67.0), SR) > 5.0 * tone_level(part, hz(65.5), SR));
    }
}
