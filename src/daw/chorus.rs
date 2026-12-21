//! Chorus builder: sparta choruses typed as a pattern and laid out from the clips on number
//! keys (`DawState::build_chorus`; window in `ui/daw/chorus.rs`).
//!
//! The notation is the one sparta remixers use with VEGAS chorus scripts, so patterns paste
//! in unchanged. Each token is `<1-9 or _><length><~><(N%)>`:
//! - `1`..`9` plays the clip on that number key, `_` rests;
//! - length: `--` a 4th, `-` an 8th, nothing a 16th, `+` a 32nd, `++` a 64th;
//! - `~` adds vibrato, `(N%)` sets the level (volume and opacity; a bare `(N%)` is a rest).
//!
//! Spaces and `|` are ignored. Triplets make every length 2/3; swing moves the boundary
//! inside each pair of 16ths from 50/50 (0 %) to 75/25 (100 %), keeping each 8th's length.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// One step of a pattern.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Token {
    /// The number key (1..9); 0 rests.
    pub clip: u8,
    /// Notes of this length per whole note: 4, 8, 16, 32 or 64.
    pub sub: u8,
    pub vibrato: bool,
    /// 0..1 (1 = full).
    pub level: f32,
}

impl Token {
    pub fn note(clip: u8, sub: u8) -> Self {
        Self { clip, sub, vibrato: false, level: 1.0 }
    }
    pub fn is_rest(&self) -> bool {
        self.clip == 0
    }
}

/// Reads a pattern. Errors name the character position (from 1).
pub fn parse(text: &str) -> Result<Vec<Token>, String> {
    let c: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        if ch.is_whitespace() || ch == '|' {
            i += 1;
            continue;
        }
        let clip = match ch {
            '_' => {
                i += 1;
                0
            }
            // a bare level is a rest with that level
            '(' => 0,
            '1'..='9' => {
                i += 1;
                if ch == '1' && c.get(i) == Some(&'0') {
                    return Err(format!("position {}: clip 10 isn't there: number keys go from 1 to 9", i));
                }
                ch as u8 - b'0'
            }
            '-' | '+' | '~' => return Err(format!("position {}: '{ch}' needs a clip number or _ before it", i + 1)),
            _ => return Err(format!("position {}: '{ch}' isn't part of a pattern (1–9, _, - -- + ++, ~, (N%))", i + 1)),
        };
        let mut sub = 16;
        match (c.get(i), c.get(i + 1)) {
            (Some('-'), Some('-')) => (sub, i) = (4, i + 2),
            (Some('-'), _) => (sub, i) = (8, i + 1),
            (Some('+'), Some('+')) => (sub, i) = (64, i + 2),
            (Some('+'), _) => (sub, i) = (32, i + 1),
            _ => {}
        }
        let mut vibrato = false;
        if c.get(i) == Some(&'~') {
            vibrato = true;
            i += 1;
        }
        let mut level = 1.0;
        if c.get(i) == Some(&'(') {
            let start = i;
            let Some(close) = c[i..].iter().position(|&x| x == ')').map(|p| p + i) else {
                return Err(format!("position {}: '(' is never closed", start + 1));
            };
            let inner: String = c[i + 1..close].iter().collect();
            let inner = inner.trim();
            let Some(num) = inner.strip_suffix('%') else {
                return Err(format!("position {}: a level ends with %, like (25%)", start + 1));
            };
            match num.trim().parse::<f32>() {
                Ok(v) if (0.0..=100.0).contains(&v) => level = v / 100.0,
                _ => return Err(format!("position {}: a level is 0–100 %, like (25%)", start + 1)),
            }
            i = close + 1;
        }
        out.push(Token { clip, sub, vibrato, level });
    }
    Ok(out)
}

/// The pattern text of one token.
pub fn token_text(t: &Token) -> String {
    let mut s = if t.is_rest() { "_".to_string() } else { t.clip.to_string() };
    s.push_str(match t.sub {
        4 => "--",
        8 => "-",
        32 => "+",
        64 => "++",
        _ => "",
    });
    if t.vibrato {
        s.push('~');
    }
    if t.level < 1.0 {
        s.push_str(&format!("({:.0}%)", t.level * 100.0));
    }
    s
}

pub fn to_text(tokens: &[Token]) -> String {
    tokens.iter().map(token_text).collect()
}

/// The pattern backwards: the order of the steps flips, each keeps its own marks.
pub fn reverse(text: &str) -> Result<String, String> {
    let mut t = parse(text)?;
    t.reverse();
    Ok(to_text(&t))
}

/// The keys a pattern plays, in order, each once.
pub fn keys(tokens: &[Token]) -> Vec<u8> {
    let mut k: Vec<u8> = Vec::new();
    for t in tokens {
        if !t.is_rest() && !k.contains(&t.clip) {
            k.push(t.clip);
        }
    }
    k
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Default)]
pub enum Rhythm {
    #[default]
    Normal,
    Triplets,
    /// 0..1.
    Swing(f32),
}

/// Each token's start and length in beats (from 0).
pub fn layout(tokens: &[Token], rhythm: Rhythm) -> Vec<(f64, f64)> {
    let triplets = rhythm == Rhythm::Triplets;
    let swing = match rhythm {
        Rhythm::Swing(s) => s.clamp(0.0, 1.0) as f64,
        _ => 0.0,
    };
    let eighth = if triplets { 0.5 * 2.0 / 3.0 } else { 0.5 };
    let (first, second) = (eighth * (0.5 + swing * 0.25), eighth * (0.5 - swing * 0.25));
    let slot = |pos: i64| if pos % 2 == 0 { first } else { second };
    let mut out = Vec::with_capacity(tokens.len());
    let (mut at, mut pos, mut frac) = (0.0f64, 0i64, 0.0f64);
    for t in tokens {
        // in 16ths of the (triplet) grid
        let slots = 16.0 / t.sub as f64;
        let len = if swing <= 0.0 {
            4.0 / t.sub as f64 * if triplets { 2.0 / 3.0 } else { 1.0 }
        } else if slots >= 1.0 {
            (0..slots.round() as i64).map(|s| slot(pos + s)).sum()
        } else {
            // shorter than a 16th: its share of whichever swung slots it crosses
            let (mut left, mut f, mut p, mut len) = (slots, frac, pos, 0.0);
            while left > 1e-12 {
                let take = left.min(1.0 - f);
                len += slot(p) * take;
                left -= take;
                f += take;
                if f >= 1.0 - 1e-12 {
                    p += 1;
                    f = 0.0;
                }
            }
            len
        };
        out.push((at, len));
        at += len;
        frac += slots;
        let whole = (frac + 1e-12).floor();
        pos += whole as i64;
        frac = (frac - whole).max(0.0);
    }
    out
}

/// The patterns that come with the builder (the classic chorus shapes).
pub const BUILTIN: &[(&str, &str)] = &[
    ("Basic Intro Chorus", "1--_--3--_--2--2--2-2-1111"),
    ("Basic Chorus", "11_11_111_1_1_11222_2_222_222_2_"),
    ("Reversed Basic Chorus", "111_1_111_111_1_22_22_222_2_2_22"),
    ("Basic Triplet Chorus", "1-1-1-1--1-1--1-1-1-1-2-2-2-2--2-2--2-2--2-"),
    ("Buildup Chorus", "1--3--2--22221--3--2--2222"),
    ("Epicness Chorus", "1+4+4+4+_-1+4+4+4+332+5+5+5+1_1+4+4+4+11_-1_1+4+4+4+113_3_22221+4+4+4+331+4+4+4+332+5+5+5+1_1+4+4+4+11_1(25%)1(50%)1(75%)111111111111"),
    ("Epicness Chorus Accompaniment", "_--_--_--_--_--_--_--_--_--_--_--2-2_2-_-2-_2-2222_22"),
    ("Freestyle 1", "1-_-1-_-11111-_-1-_-1_1-1-111-_-1111333322223333111111113_3_2222"),
    ("Freestyle 2", "1-3-2--1-3-2--1-1-11111-3-2--1-3-2--1-3-2--1-11-1111-3+3+3-222"),
    ("Freestyle 3", "1-1-1-11+1+4+_+4+_+4+_+4+_+4+_+4+_+4+_+4+_+2-2-2-22+2+5+_+5+_+5+_+5+_+5+_+5+_+5+_+5+_+"),
    ("Freestyle 4", "1-111-11333-22221-31-3132-2-2222111133332+_+2+_+5+5+5+5+3-331-1-1111333-2-22"),
    ("Freestyle 5", "1-4+_+4+_+1-113_3_22-21-11-111-3332+_+5+_+5+5+5+5+11-13+_+3+_+3-23-23-23111-333-2-223333"),
    ("Freestyle 6", "1-_1-_111-1_1-1_11113332-22233331+_+4+_+1_11_13-3-22221-32-3-1-3132-22"),
    ("Freestyle 7", "1+_+4+_+1+4+4+4+1-113-3-2-22111-1+_+4+_+1+4+4+4+334+_+5+_+222-1-11323-1+_+4+_+1+_+4+_+33221-1131-3-13-2-22"),
    ("Freestyle 8", "1-31-31-31-31-312-32-32-32-32-32131-3-331_112-22111+_+4+_+2233222+_+5+_+3-22"),
];

/// A saved pattern with its rhythm.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Preset {
    pub name: String,
    pub pattern: String,
    #[serde(default)]
    pub rhythm: Rhythm,
}

fn presets_path() -> PathBuf {
    super::file::data_dir().join("chorus_presets.json")
}

/// The user's own presets (none when the file is missing or broken).
pub fn load_presets() -> Vec<Preset> {
    std::fs::read(presets_path()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn save_presets(p: &[Preset]) -> Result<(), String> {
    let path = presets_path();
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, serde_json::to_vec_pretty(p).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- random patterns

/// Settings of the random generator.
#[derive(Clone, Debug, PartialEq)]
pub struct GenOpts {
    /// 4-beat phrases.
    pub phrases: usize,
    /// The keys it may use. 4 and 5 only ever play as 32nd stutters after a 1 / 2.
    pub pool: Vec<u8>,
    /// 0: mostly 16ths, 1: mostly 8ths.
    pub bias: f64,
    /// Chance of a rest (0..0.5).
    pub rest: f64,
    /// Chance of a run of the same clip.
    pub repeat: f64,
    /// Chances of vibrato and of a lower level on a note (0..0.2).
    pub vibrato: f64,
    pub level: f64,
}

impl Default for GenOpts {
    fn default() -> Self {
        Self { phrases: 4, pool: vec![1, 2, 3], bias: 0.2, rest: 0.25, repeat: 0.35, vibrato: 0.0, level: 0.0 }
    }
}

/// xorshift64*: small, seedable, the same everywhere.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    /// 0..1.
    fn f(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 53) as f64
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

/// A seed from the system (for the Generate button).
pub fn random_seed() -> u64 {
    let mut b = [0u8; 8];
    if getrandom::fill(&mut b).is_err() {
        return std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1);
    }
    u64::from_le_bytes(b)
}

/// The length of a token in 16ths.
fn slots(sub: u8) -> f64 {
    16.0 / sub as f64
}

/// Same clip as last time 65 % of the time, so stretches stay on one clip.
fn sticky(r: &mut Rng, pool: &[u8], last: Option<u8>) -> u8 {
    match last {
        Some(l) if pool.contains(&l) && r.f() < 0.65 => l,
        _ => pool[r.below(pool.len())],
    }
}

fn embellish(r: &mut Rng, cell: &mut [Token], o: &GenOpts) {
    for t in cell.iter_mut().filter(|t| !t.is_rest()) {
        if o.vibrato > 0.0 && r.f() < o.vibrato {
            t.vibrato = true;
        }
        if o.level > 0.0 && r.f() < o.level {
            t.level = [0.5, 0.75][r.below(2)];
        }
    }
}

/// The trailing run of one clip as 16ths, after `added`.
fn run_after(added: &[Token], run: &mut (u8, usize)) {
    for t in added {
        if !t.is_rest() && t.sub == 16 {
            *run = if t.clip == run.0 { (run.0, run.1 + 1) } else { (t.clip, 1) };
        } else {
            *run = (0, 0);
        }
    }
}

const MAX_RUN: usize = 4;

fn phrase(r: &mut Rng, pool: &[u8], bursts: &[u8], o: &GenOpts) -> Vec<Token> {
    let mut p: Vec<Token> = Vec::new();
    let mut left = 16.0f64;
    // rest just before here, in 16ths (at most one 16th in a row)
    let mut rested = 0.0f64;
    let max_rest = 1.0;
    let mut last: Option<u8> = None;
    let mut last_sub = 0u8;
    let mut run = (0u8, 0usize);
    let eps = 1e-4;
    while left > eps {
        // a stutter: 1+4+4+4+ or 2+5+5+5+
        if !bursts.is_empty() && r.f() < 0.10 && left >= 2.0 - eps {
            let b = bursts[r.below(bursts.len())];
            let mut cell = vec![Token::note(if b == 5 { 2 } else { 1 }, 32)];
            cell.extend([Token::note(b, 32); 3]);
            embellish(r, &mut cell[1..], o);
            run_after(&cell, &mut run);
            p.extend(cell);
            left -= 2.0;
            rested = max_rest;
            last = Some(b);
            last_sub = 32;
            continue;
        }
        // X+_+X+_+ (an 8th) or twice that (a quarter)
        if r.f() < 0.10 && left >= 2.0 - eps {
            let c = sticky(r, pool, last);
            let full = left >= 4.0 - eps && r.f() < 0.4;
            let mut cell = Vec::new();
            for _ in 0..if full { 4 } else { 2 } {
                cell.push(Token::note(c, 32));
                cell.push(Token::note(0, 32));
            }
            embellish(r, &mut cell, o);
            run_after(&cell, &mut run);
            p.extend(cell);
            left -= if full { 4.0 } else { 2.0 };
            rested = 0.5;
            last = Some(c);
            last_sub = 32;
            continue;
        }
        // a run of the last clip as 16ths
        let headroom = match last {
            Some(l) if l == run.0 => MAX_RUN.saturating_sub(run.1),
            _ => MAX_RUN,
        };
        if let Some(l) = last.filter(|l| *l != 4 && *l != 5) {
            if headroom >= 2 && r.f() < o.repeat && left >= 2.0 - eps {
                let most = headroom.min(4).min((left + eps).floor() as usize);
                if most >= 2 {
                    let n = 2 + r.below(most - 1);
                    let mut cell = vec![Token::note(l, 16); n];
                    embellish(r, &mut cell, o);
                    run_after(&cell, &mut run);
                    p.extend(cell);
                    left -= n as f64;
                    rested = 0.0;
                    last_sub = 16;
                    continue;
                }
            }
        }
        // one note or a rest
        let note_sub = |r: &mut Rng| {
            let w8 = 0.10 + o.bias * 0.80;
            let w16 = (0.90 - o.bias * 0.80).max(0.10);
            if r.f() * (w8 + w16) < w8 { 8 } else { 16 }
        };
        let mut rest = rested < max_rest - eps && r.f() < o.rest;
        let mut clip = if rest { 0 } else { sticky(r, pool, last) };
        let mut sub: u8 = if rest { if r.f() < 0.65 { 16 } else { 32 } } else { note_sub(r) };
        let long_before = last_sub == 8 || last_sub == 16;
        let short_before = last_sub == 32;
        if rest {
            // no 32nd rest after a long note, no long rest after a 32nd
            if sub == 32 && long_before {
                sub = 16;
            } else if sub != 32 && short_before {
                sub = 32;
            }
            let room = max_rest - rested;
            if slots(sub) > room {
                if short_before {
                    sub = 32;
                    if slots(sub) > room {
                        rest = false;
                    }
                } else if room >= 1.0 - eps {
                    sub = 16;
                } else if !long_before {
                    sub = 32;
                } else {
                    rest = false;
                }
                if !rest {
                    clip = sticky(r, pool, last);
                    sub = note_sub(r);
                }
            }
        }
        if slots(sub) > left {
            if left >= 2.0 - eps {
                sub = 8;
            } else if left >= 1.0 - eps {
                sub = 16;
            } else {
                // a 32nd left over at the end
                sub = 32;
                if long_before {
                    rest = false;
                    clip = sticky(r, pool, last);
                } else {
                    rest = true;
                    clip = 0;
                }
            }
        }
        if !rest && sub == 16 && clip == run.0 && run.1 >= MAX_RUN && pool.len() > 1 {
            let was = clip;
            for _ in 0..10 {
                clip = pool[r.below(pool.len())];
                if clip != was {
                    break;
                }
            }
        }
        let mut t = [Token::note(clip, sub)];
        if !rest {
            embellish(r, &mut t, o);
        }
        run_after(&t, &mut run);
        p.push(t[0]);
        left -= slots(sub);
        if rest {
            rested += slots(sub);
        } else {
            rested = 0.0;
            last = Some(clip);
            last_sub = sub;
        }
    }
    p
}

/// Never more than four of one clip as 16ths in a row (across phrases too).
fn limit_runs(r: &mut Rng, p: &mut [Token], pool: &[u8]) {
    let mut run = (0u8, 0usize);
    for t in p.iter_mut() {
        if t.is_rest() || t.sub != 16 {
            run = (0, 0);
            continue;
        }
        if t.clip == run.0 {
            run.1 += 1;
            if run.1 > MAX_RUN && pool.len() > 1 {
                let was = t.clip;
                for _ in 0..10 {
                    t.clip = pool[r.below(pool.len())];
                    if t.clip != was {
                        break;
                    }
                }
                run = (t.clip, 1);
            }
        } else {
            run = (t.clip, 1);
        }
    }
}

/// A random pattern of `o.phrases` 4-beat phrases.
pub fn generate(o: &GenOpts, seed: u64) -> Result<Vec<Token>, String> {
    let (bursts, pool): (Vec<u8>, Vec<u8>) = o.pool.iter().copied().filter(|k| (1..=9).contains(k)).partition(|k| *k == 4 || *k == 5);
    if pool.is_empty() && bursts.is_empty() {
        return Err("Pick at least one clip number".into());
    }
    if pool.is_empty() {
        return Err("4 and 5 only play as 32nd stutters after a 1 or a 2: pick another clip number too".into());
    }
    let mut r = Rng::new(seed);
    let mut out = Vec::new();
    for _ in 0..o.phrases.max(1) {
        out.extend(phrase(&mut r, &pool, &bursts, o));
    }
    limit_runs(&mut r, &mut out, &pool);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notation_round_trip() {
        for (name, p) in BUILTIN {
            let t = parse(p).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert_eq!(&to_text(&t), p, "{name}");
        }
        let t = parse("1-- 2- 3 | 4+ 5++ _~ 6~(50%)").unwrap();
        assert_eq!(t.iter().map(|t| t.sub).collect::<Vec<_>>(), vec![4, 8, 16, 32, 64, 16, 16]);
        assert!(t[5].is_rest() && t[5].vibrato);
        assert_eq!((t[6].clip, t[6].vibrato, t[6].level), (6, true, 0.5));
        // a bare level is a rest
        let t = parse("(25%)").unwrap();
        assert_eq!((t[0].clip, t[0].level), (0, 0.25));
        assert!(parse("110").unwrap_err().contains("10"));
        assert!(parse("1x").unwrap_err().contains("position 2"));
        assert!(parse("1(50)").is_err());
        assert!(parse("1(150%)").is_err());
        assert!(parse("1(50%").is_err());
        assert!(parse("-1").is_err());
        assert!(parse("").unwrap().is_empty());
    }

    #[test]
    fn reverse_keeps_marks() {
        assert_eq!(reverse("1-2~(50%)_+").unwrap(), "_+2~(50%)1-");
        assert_eq!(reverse("11_2-").unwrap(), "2-_11");
    }

    #[test]
    fn timing() {
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
        let l = layout(&parse("1-- 1- 1 1+ 1++").unwrap(), Rhythm::Normal);
        let lens: Vec<f64> = l.iter().map(|x| x.1).collect();
        assert_eq!(lens, vec![1.0, 0.5, 0.25, 0.125, 0.0625]);
        assert!(close(l[4].0, 1.875));
        let l = layout(&parse("11").unwrap(), Rhythm::Triplets);
        assert!(close(l[0].1, 1.0 / 6.0) && close(l[1].0, 1.0 / 6.0));
        // full swing: a dotted 16th and a 32nd per 8th
        let l = layout(&parse("1111").unwrap(), Rhythm::Swing(1.0));
        let lens: Vec<f64> = l.iter().map(|x| x.1).collect();
        assert!(close(lens[0], 0.375) && close(lens[1], 0.125) && close(lens[2], 0.375) && close(l[2].0, 0.5), "{lens:?}");
        // 32nds share the swung slots out
        let l = layout(&parse("1+1+1+1+").unwrap(), Rhythm::Swing(1.0));
        assert!(close(l[0].1 + l[1].1, 0.375) && close(l[2].1 + l[3].1, 0.125));
        // an 8th always lasts an 8th
        let l = layout(&parse("1-1-").unwrap(), Rhythm::Swing(0.6));
        assert!(close(l[0].1, 0.5) && close(l[1].1, 0.5));
        assert_eq!(keys(&parse("2_12+3").unwrap()), vec![2, 1, 3]);
    }

    #[test]
    fn generator_rules() {
        let o = GenOpts { phrases: 3, pool: vec![1, 2, 3, 4, 5], bias: 0.4, rest: 0.4, repeat: 0.5, vibrato: 0.2, level: 0.2 };
        for seed in 0..500 {
            let t = generate(&o, seed).unwrap();
            let total: f64 = layout(&t, Rhythm::Normal).iter().map(|x| x.1).sum();
            assert!((total - 12.0).abs() < 1e-9, "seed {seed}: {total} beats");
            let mut run = (0u8, 0usize);
            for (i, x) in t.iter().enumerate() {
                assert!(x.sub == 8 || x.sub == 16 || x.sub == 32, "seed {seed}: {}", to_text(&t));
                if x.clip == 4 || x.clip == 5 {
                    assert_eq!(x.sub, 32, "seed {seed}");
                    // part of a burst: back to its lead-in
                    let lead = t[..i].iter().rev().find(|y| y.clip != x.clip).unwrap();
                    assert_eq!((lead.clip, lead.sub), (if x.clip == 5 { 2 } else { 1 }, 32), "seed {seed}: {}", to_text(&t));
                }
                run_after(&[*x], &mut run);
                assert!(run.1 <= MAX_RUN, "seed {seed}: {}", to_text(&t));
            }
            // the text reads back the same
            assert_eq!(parse(&to_text(&t)).unwrap(), t);
        }
        assert!(generate(&GenOpts { pool: vec![4], ..Default::default() }, 1).is_err());
        assert!(generate(&GenOpts { pool: vec![], ..Default::default() }, 1).is_err());
        assert_eq!(generate(&o, 7).unwrap(), generate(&o, 7).unwrap());
    }
}
