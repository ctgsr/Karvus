//! Quick notation: notes typed as text.
//!
//! Syllable mode (sentence mixing): each character is a step on a sixteenth grid.
//! `1`..`9` play that syllable for a sixteenth; every `*` after it doubles the length;
//! `'` (or `#`) makes it a thirty-second starting part-way into the syllable; `x` plays two
//! thirty-seconds; `_` rests a sixteenth, `/` a thirty-second; spaces, `|` and `~` are ignored.
//!
//! Chord mode: chord symbols (`C`, `Am7`, `F#m7b5`, `G7/B`, `Dsus4*`) or plain note letters
//! (`ceg`), one per beat; each `*` doubles the length.

/// One typed note: start and length in beats, the syllable (1-based) and where in it to start.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub start: f64,
    pub len: f64,
    pub syl: u8,
    pub off: f32,
}

/// The beat length of a sixteenth.
pub const SIXTEENTH: f64 = 0.25;

/// Parses syllable notation. `count` is how many syllables there are (0 = don't check),
/// `off` where `'` starts in the syllable (0..1). Returns the notes and the total length, or
/// every error (with the character position).
pub fn parse_syllables(text: &str, count: usize, off: f32) -> Result<(Vec<Step>, f64), Vec<String>> {
    let mut out: Vec<Step> = Vec::new();
    let mut errs = Vec::new();
    let mut t = 0.0;
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        i += 1;
        match c {
            '1'..='9' => {
                let syl = c as u8 - b'0';
                if count > 0 && syl as usize > count {
                    errs.push(format!("{i}: there is no syllable {syl} (the sample has {count})"));
                }
                let mut len = SIXTEENTH;
                let mut o = 0.0;
                let mut twice = false;
                while i < chars.len() {
                    match chars[i] {
                        '*' => len *= 2.0,
                        '\'' | '#' => {
                            len = SIXTEENTH / 2.0;
                            o = off;
                        }
                        'x' | 'X' => {
                            len = SIXTEENTH / 2.0;
                            o = off;
                            twice = true;
                        }
                        _ => break,
                    }
                    i += 1;
                }
                out.push(Step { start: t, len, syl, off: o });
                t += len;
                if twice {
                    out.push(Step { start: t, len, syl, off: o });
                    t += len;
                }
            }
            '_' | '-' | '.' => {
                // a rest doubles with '*' like a note
                let mut len = SIXTEENTH;
                while chars.get(i) == Some(&'*') {
                    len *= 2.0;
                    i += 1;
                }
                t += len;
            }
            '/' => t += SIXTEENTH / 2.0,
            '*' => errs.push(format!("{i}: '*' needs a syllable or a rest before it")),
            '~' | '|' | ',' => {}
            c if c.is_whitespace() => {}
            c => errs.push(format!("{i}: '{c}' isn't a syllable (1–9), a rest (_ /) or a length (* ' x)")),
        }
    }
    if errs.is_empty() { Ok((out, t)) } else { Err(errs) }
}

/// Chord qualities: (spelling, semitones above the root). Longest spelling wins.
const QUALITIES: &[(&str, &[i32])] = &[
    ("", &[0, 4, 7]),
    ("maj", &[0, 4, 7]),
    ("M", &[0, 4, 7]),
    ("min", &[0, 3, 7]),
    ("mi", &[0, 3, 7]),
    ("m", &[0, 3, 7]),
    ("-", &[0, 3, 7]),
    ("dim", &[0, 3, 6]),
    ("o", &[0, 3, 6]),
    ("aug", &[0, 4, 8]),
    ("+", &[0, 4, 8]),
    ("sus2", &[0, 2, 7]),
    ("sus4", &[0, 5, 7]),
    ("sus", &[0, 5, 7]),
    ("5", &[0, 7]),
    ("6", &[0, 4, 7, 9]),
    ("m6", &[0, 3, 7, 9]),
    ("min6", &[0, 3, 7, 9]),
    ("6/9", &[0, 4, 7, 9, 14]),
    ("69", &[0, 4, 7, 9, 14]),
    ("7", &[0, 4, 7, 10]),
    ("maj7", &[0, 4, 7, 11]),
    ("M7", &[0, 4, 7, 11]),
    ("m7", &[0, 3, 7, 10]),
    ("min7", &[0, 3, 7, 10]),
    ("-7", &[0, 3, 7, 10]),
    ("mmaj7", &[0, 3, 7, 11]),
    ("m(maj7)", &[0, 3, 7, 11]),
    ("minmaj7", &[0, 3, 7, 11]),
    ("dim7", &[0, 3, 6, 9]),
    ("o7", &[0, 3, 6, 9]),
    ("m7b5", &[0, 3, 6, 10]),
    ("ø", &[0, 3, 6, 10]),
    ("ø7", &[0, 3, 6, 10]),
    ("aug7", &[0, 4, 8, 10]),
    ("7#5", &[0, 4, 8, 10]),
    ("+7", &[0, 4, 8, 10]),
    ("7sus4", &[0, 5, 7, 10]),
    ("7sus", &[0, 5, 7, 10]),
    ("add9", &[0, 4, 7, 14]),
    ("add2", &[0, 2, 4, 7]),
    ("madd9", &[0, 3, 7, 14]),
    ("add11", &[0, 4, 7, 17]),
    ("add4", &[0, 4, 5, 7]),
    // extensions stack on the seventh chords
    ("9", &[0, 4, 7, 10, 14]),
    ("maj9", &[0, 4, 7, 11, 14]),
    ("m9", &[0, 3, 7, 10, 14]),
    ("min9", &[0, 3, 7, 10, 14]),
    ("11", &[0, 7, 10, 14, 17]),
    ("maj11", &[0, 7, 11, 14, 17]),
    ("m11", &[0, 3, 7, 10, 14, 17]),
    ("min11", &[0, 3, 7, 10, 14, 17]),
    ("13", &[0, 4, 10, 14, 21]),
    ("maj13", &[0, 4, 11, 14, 21]),
    ("m13", &[0, 3, 10, 14, 21]),
    ("min13", &[0, 3, 10, 14, 21]),
];

/// `C`, `F#`, `Bb`: the pitch class and the rest of the text.
fn root(s: &str) -> Option<(i32, &str)> {
    let mut it = s.char_indices();
    let (_, c) = it.next()?;
    let pc = match c {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => return None,
    };
    let rest = &s[c.len_utf8()..];
    if let Some(r) = rest.strip_prefix('#').or_else(|| rest.strip_prefix('♯')) {
        Some((pc + 1, r))
    } else if let Some(r) = rest.strip_prefix('b').or_else(|| rest.strip_prefix('♭')) {
        Some((pc - 1, r))
    } else {
        Some((pc, rest))
    }
}

/// One chord symbol (no length marks) as pitches, the root at `base` (a MIDI key, C).
pub fn chord(sym: &str, base: i32) -> Option<Vec<i32>> {
    let (body, bass) = match sym.rfind('/') {
        // "6/9" is a quality, not a slash chord
        Some(i) if !sym[..i].ends_with('6') || sym[i + 1..].chars().next().is_some_and(|c| c.is_ascii_uppercase()) => (&sym[..i], Some(&sym[i + 1..])),
        _ => (sym, None),
    };
    let (pc, rest) = root(body)?;
    // longest quality spelling that the rest starts with
    let (q, mut rest) = QUALITIES.iter().filter(|(name, _)| rest.starts_with(name)).max_by_key(|(name, _)| name.len()).map(|(n, iv)| (iv.to_vec(), &rest[n.len()..]))?;
    let mut iv = q;
    // alterations: b5 #5 b9 #9 #11 b13, each replaces its family or is added
    while !rest.is_empty() {
        let rest2 = rest.trim_start_matches(['(', ')', ',']);
        if rest2.is_empty() {
            break;
        }
        let alts: [(&str, i32, &[i32]); 6] = [("b5", 6, &[6, 7, 8]), ("#5", 8, &[6, 7, 8]), ("b9", 13, &[13, 14, 15]), ("#9", 15, &[13, 14, 15]), ("#11", 18, &[17, 18]), ("b13", 20, &[20, 21])];
        let Some((name, v, family)) = alts.iter().find(|(n, _, _)| rest2.starts_with(n)) else { return None };
        iv.retain(|x| !family.contains(x));
        iv.push(*v);
        rest = &rest2[name.len()..];
    }
    let mut keys: Vec<i32> = iv.iter().map(|x| base + pc.rem_euclid(12) + x).collect();
    if let Some(b) = bass {
        let (bpc, r) = root(b)?;
        if !r.is_empty() {
            return None;
        }
        let r0 = base + pc.rem_euclid(12);
        // a chord tone goes below the root; another note is added there
        let rel = (bpc - pc).rem_euclid(12);
        if let Some(i) = iv.iter().position(|x| x.rem_euclid(12) == rel) {
            keys.remove(i);
        }
        keys.push(r0 + rel - 12);
    }
    keys.sort();
    keys.dedup();
    keys.retain(|k| (0..128).contains(k));
    Some(keys)
}

/// `ceg` / `c#eg#`: plain letters as one chord, stacked upwards from `base`.
fn letters(s: &str, base: i32) -> Option<Vec<i32>> {
    let mut keys = Vec::new();
    let mut last = i32::MIN;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        let pc = match c {
            'c' => 0,
            'd' => 2,
            'e' => 4,
            'f' => 5,
            'g' => 7,
            'a' => 9,
            'b' => 11,
            _ => return None,
        } + if it.next_if_eq(&'#').is_some() { 1 } else { 0 };
        let mut k = base + pc;
        while k <= last {
            k += 12;
        }
        keys.push(k);
        last = k;
    }
    if keys.is_empty() { None } else { Some(keys) }
}

/// Parses chord notation: chords and their start / length in beats, and the total length.
pub fn parse_chords(text: &str, base: i32) -> Result<(Vec<(Vec<i32>, f64, f64)>, f64), Vec<String>> {
    let mut out = Vec::new();
    let mut errs = Vec::new();
    let mut t = 0.0;
    for tok in text.split(|c: char| c.is_whitespace() || c == ',' || c == '|').filter(|s| !s.is_empty()) {
        let stars = tok.chars().rev().take_while(|c| *c == '*').count();
        let sym = &tok[..tok.len() - stars];
        let len = 2f64.powi(stars as i32);
        if sym == "_" || sym == "-" {
            t += len;
            continue;
        }
        match chord(sym, base).or_else(|| if sym.chars().all(|c| c.is_ascii_lowercase() || c == '#') { letters(sym, base) } else { None }) {
            Some(keys) if !keys.is_empty() => out.push((keys, t, len)),
            _ => errs.push(format!("'{sym}' isn't a chord")),
        }
        t += len;
    }
    if errs.is_empty() { Ok((out, t)) } else { Err(errs) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syllable_notation() {
        assert_eq!(parse_syllables("_* 1", 1, 0.5).unwrap().0[0].start, 0.5);
        let (n, t) = parse_syllables("1 2* 3' _ 4x / 5**", 5, 0.5).unwrap();
        let got: Vec<(f64, f64, u8, f32)> = n.iter().map(|s| (s.start, s.len, s.syl, s.off)).collect();
        assert_eq!(got, vec![(0.0, 0.25, 1, 0.0), (0.25, 0.5, 2, 0.0), (0.75, 0.125, 3, 0.5), (1.125, 0.125, 4, 0.5), (1.25, 0.125, 4, 0.5), (1.5, 1.0, 5, 0.0)]);
        assert_eq!(t, 2.5);
        let e = parse_syllables("1 7 q", 3, 0.5).unwrap_err();
        assert_eq!(e.len(), 2, "{e:?}");
        // without a sample to check against, any digit goes
        assert!(parse_syllables("9", 0, 0.5).is_ok());
    }

    #[test]
    fn chord_symbols() {
        let c = |s: &str| chord(s, 60).unwrap();
        assert_eq!(c("C"), vec![60, 64, 67]);
        assert_eq!(c("Am"), vec![69, 72, 76]);
        assert_eq!(c("G7"), vec![67, 71, 74, 77]);
        assert_eq!(c("Fmaj7"), vec![65, 69, 72, 76]);
        assert_eq!(c("Bbm7b5"), vec![70, 73, 76, 80]);
        assert_eq!(c("C7#9"), vec![60, 64, 67, 70, 75]);
        assert_eq!(c("C6/9"), vec![60, 64, 67, 69, 74]);
        // slash chords: a chord tone moves below the root, another note is added there
        assert_eq!(c("C/E"), vec![52, 60, 67]);
        assert_eq!(c("C/D"), vec![50, 60, 64, 67]);
        assert_eq!(c("Dsus4"), vec![62, 67, 69]);
        assert!(chord("H", 60).is_none() && chord("Cxyz", 60).is_none());
        let (ch, t) = parse_chords("C Am* F, G7 ceg", 60).unwrap();
        assert_eq!(ch.iter().map(|c| (c.1, c.2)).collect::<Vec<_>>(), vec![(0.0, 1.0), (1.0, 2.0), (3.0, 1.0), (4.0, 1.0), (5.0, 1.0)]);
        assert_eq!(ch[4].0, vec![60, 64, 67]);
        assert_eq!(t, 6.0);
        assert_eq!(parse_chords("C Q Xm", 60).unwrap_err().len(), 2);
    }
}
