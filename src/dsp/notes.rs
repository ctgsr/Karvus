//! Note / frequency math and octave naming conventions.

pub const NOTE_NAMES: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];

/// Which octave number middle C (MIDI 60) gets. YTPMV folks mostly use FL Studio where
/// middle C is "C5"; scientific pitch notation calls it C4; Ableton/Yamaha calls it C3.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum OctaveConvention {
    FlStudio,
    Scientific,
    Ableton,
}

impl OctaveConvention {
    pub const ALL: [OctaveConvention; 3] =
        [OctaveConvention::FlStudio, OctaveConvention::Scientific, OctaveConvention::Ableton];
    pub fn label(self) -> &'static str {
        match self {
            OctaveConvention::FlStudio => "FL Studio (middle C = C5, 261.63 Hz)",
            OctaveConvention::Scientific => "Scientific (middle C = C4; C5 = 523.25 Hz)",
            OctaveConvention::Ableton => "Ableton/Yamaha (middle C = C3)",
        }
    }
    /// Octave number of MIDI note 0's octave.
    fn offset(self) -> i32 {
        match self {
            OctaveConvention::FlStudio => 0,
            OctaveConvention::Scientific => -1,
            OctaveConvention::Ableton => -2,
        }
    }
    pub fn midi_to_name(self, midi: i32) -> String {
        let pc = midi.rem_euclid(12) as usize;
        let oct = midi.div_euclid(12) + self.offset();
        format!("{}{}", NOTE_NAMES[pc], oct)
    }
    pub fn note_to_midi(self, pitch_class: usize, octave: i32) -> i32 {
        (octave - self.offset()) * 12 + pitch_class as i32
    }
    /// A typed note as a MIDI number with cents: "C#5", "bb4", "A4 -20", "a" (in `octave`),
    /// "440 Hz".
    pub fn parse(self, text: &str, octave: i32) -> Option<f64> {
        let t: String = text.trim().to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
        if let Some(hz) = t.strip_suffix("hz") {
            let hz: f64 = hz.parse().ok()?;
            return (hz.is_finite() && hz > 0.0).then(|| hz_to_midi(hz, 440.0));
        }
        let mut rest = t.chars();
        let letter = rest.next()?;
        let mut pc = match letter {
            'c' => 0,
            'd' => 2,
            'e' => 4,
            'f' => 5,
            'g' => 7,
            'a' => 9,
            'b' | 'h' => 11,
            _ => return None,
        };
        let mut rest = rest.as_str();
        while let Some(c) = rest.chars().next().filter(|c| matches!(c, '#' | '♯' | 'b' | '♭')) {
            pc += if matches!(c, '#' | '♯') { 1 } else { -1 };
            rest = &rest[c.len_utf8()..];
        }
        // the octave (it may be negative), then cents with their sign
        let digits = |s: &str| s.chars().take_while(|c| c.is_ascii_digit()).count();
        let sign = rest.starts_with('-') as usize;
        let n = digits(&rest[sign..]);
        let (octave, cents) = if n == 0 { (octave, rest) } else { (rest[..sign + n].parse().ok()?, &rest[sign + n..]) };
        let cents: f64 = match cents.trim_end_matches("cents").trim_end_matches("ct").trim_end_matches('c') {
            "" => 0.0,
            c if c.starts_with(['+', '-']) => c.parse().ok()?,
            _ => return None,
        };
        if !(-20..=20).contains(&octave) || !(-100.0..=100.0).contains(&cents) {
            return None;
        }
        Some(self.note_to_midi(0, octave) as f64 + pc as f64 + cents / 100.0)
    }
    pub fn midi_octave(self, midi: i32) -> i32 {
        midi.div_euclid(12) + self.offset()
    }
}

pub fn midi_to_hz(midi: f64, a4: f64) -> f64 {
    a4 * 2f64.powf((midi - 69.0) / 12.0)
}

pub fn hz_to_midi(hz: f64, a4: f64) -> f64 {
    69.0 + 12.0 * (hz / a4).log2()
}

pub fn semitones_to_ratio(st: f64) -> f64 {
    2f64.powf(st / 12.0)
}

pub fn ratio_to_semitones(r: f64) -> f64 {
    12.0 * r.log2()
}

/// "A#4 +12c" style description.
pub fn describe_hz(hz: f64, a4: f64, conv: OctaveConvention) -> String {
    if !(hz > 0.0) {
        return "—".into();
    }
    let m = hz_to_midi(hz, a4);
    let n = m.round();
    let cents = (m - n) * 100.0;
    format!("{} {:+.0}c", conv.midi_to_name(n as i32), cents)
}

/// Musical scales for snapping.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Scale {
    Chromatic,
    Major,
    Minor,
    HarmonicMinor,
    PentatonicMajor,
    PentatonicMinor,
    Blues,
    Dorian,
    Phrygian,
    Lydian,
    Mixolydian,
    WholeTone,
}

impl Scale {
    pub const ALL: [Scale; 12] = [
        Scale::Chromatic, Scale::Major, Scale::Minor, Scale::HarmonicMinor, Scale::PentatonicMajor,
        Scale::PentatonicMinor, Scale::Blues, Scale::Dorian, Scale::Phrygian, Scale::Lydian,
        Scale::Mixolydian, Scale::WholeTone,
    ];
    pub fn label(self) -> &'static str {
        match self {
            Scale::Chromatic => "Chromatic",
            Scale::Major => "Major",
            Scale::Minor => "Natural minor",
            Scale::HarmonicMinor => "Harmonic minor",
            Scale::PentatonicMajor => "Pentatonic major",
            Scale::PentatonicMinor => "Pentatonic minor",
            Scale::Blues => "Blues",
            Scale::Dorian => "Dorian",
            Scale::Phrygian => "Phrygian",
            Scale::Lydian => "Lydian",
            Scale::Mixolydian => "Mixolydian",
            Scale::WholeTone => "Whole tone",
        }
    }
    pub fn intervals(self) -> &'static [i32] {
        match self {
            Scale::Chromatic => &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11],
            Scale::Major => &[0, 2, 4, 5, 7, 9, 11],
            Scale::Minor => &[0, 2, 3, 5, 7, 8, 10],
            Scale::HarmonicMinor => &[0, 2, 3, 5, 7, 8, 11],
            Scale::PentatonicMajor => &[0, 2, 4, 7, 9],
            Scale::PentatonicMinor => &[0, 3, 5, 7, 10],
            Scale::Blues => &[0, 3, 5, 6, 7, 10],
            Scale::Dorian => &[0, 2, 3, 5, 7, 9, 10],
            Scale::Phrygian => &[0, 1, 3, 5, 7, 8, 10],
            Scale::Lydian => &[0, 2, 4, 6, 7, 9, 11],
            Scale::Mixolydian => &[0, 2, 4, 5, 7, 9, 10],
            Scale::WholeTone => &[0, 2, 4, 6, 8, 10],
        }
    }
    /// Nearest scale note (fractional MIDI in, integer MIDI out).
    pub fn snap(self, midi: f64, root_pc: i32) -> f64 {
        let base = midi.floor() as i32;
        let mut best = base as f64;
        let mut best_d = f64::MAX;
        for cand in (base - 12)..=(base + 12) {
            if self.intervals().contains(&(cand - root_pc).rem_euclid(12)) {
                let d = (cand as f64 - midi).abs();
                if d < best_d {
                    best_d = d;
                    best = cand as f64;
                }
            }
        }
        best
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn conventions() {
        assert_eq!(OctaveConvention::FlStudio.midi_to_name(60), "C5");
        assert_eq!(OctaveConvention::Scientific.midi_to_name(60), "C4");
        assert_eq!(OctaveConvention::Scientific.note_to_midi(0, 5), 72);
        assert_eq!(OctaveConvention::FlStudio.note_to_midi(0, 5), 60);
        assert!((midi_to_hz(69.0, 440.0) - 440.0).abs() < 1e-9);
        assert_eq!(Scale::Major.snap(60.4, 0), 60.0);
        assert_eq!(Scale::Major.snap(61.6, 0), 62.0);
    }
}

#[cfg(test)]
mod parse_tests {
    use super::*;

    #[test]
    fn typed_notes() {
        let c = OctaveConvention::FlStudio;
        for (t, want) in [("C5", 60.0), (" c#5 ", 61.0), ("Db5", 61.0), ("bb4", 58.0), ("B4", 59.0), ("Cb5", 59.0), ("a", 69.0), ("C5 +12", 60.12), ("c5-50c", 59.5), ("A5", 69.0), ("440 Hz", 69.0), ("f#", 66.0)] {
            let got = c.parse(t, 5).unwrap_or_else(|| panic!("{t}"));
            assert!((got - want).abs() < 1e-6, "{t}: {got}");
        }
        for t in ["", "x", "C5x", "5", "hz", "-3 hz", "C99999999999", "é", "C5 +9999", "nanhz"] {
            assert_eq!(c.parse(t, 5), None, "{t}");
        }
        for k in 0..128 {
            assert_eq!(c.parse(&c.midi_to_name(k), 5), Some(k as f64));
        }
    }
}
