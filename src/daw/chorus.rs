//! Chorus builder: sparta choruses typed as a pattern and laid out from the clips on number
//! keys (`DawState::build_chorus`; window in `ui/daw/chorus.rs`).
//!
//! The notation is the one sparta remixers use with VEGAS chorus scripts, so patterns paste
//! in unchanged. Each token is `<1-9 or _><length><~><(N%)>`:
//! - `1`..`9` plays the clip on that number key, `_` rests;
//! - length: `--` a 4th, `-` an 8th, nothing a 16th, `+` a 32nd, `++` a 64th;
//! - `~` adds vibrato, `(N%)` sets the level (volume and opacity; a bare `(N%)` is a rest).
//!
//! The sparta notation works as well, mixed in or on its own: `1*` an 8th, `1'` / `1#` a 32nd,
//! `/` a 32nd rest, `x` 32nds filling the length before it (`1x` two, `1*x` four; `1x6` six).
//!
//! On top of both: `<` plays a step backwards, `^3` / `^-5` / `^(12)` shifts its pitch, `!`
//! flips its picture; `[...]x4` repeats a group; `&` starts another part that plays from the
//! beginning together with the first.
//!
//! Spaces, line breaks and `|` are ignored. Triplets make every length 2/3; swing moves the boundary
//! inside each pair of 16ths from 50/50 (0 %) to 75/25 (100 %), keeping each 8th's length.

use serde::{Deserialize, Serialize};
use std::ops::Range;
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
    /// Plays backwards.
    pub back: bool,
    /// The picture is flipped left / right.
    pub flip: bool,
    /// Semitones up or down, at the same length.
    pub pitch: i8,
}

impl Token {
    pub fn note(clip: u8, sub: u8) -> Self {
        Self { clip, sub, vibrato: false, level: 1.0, back: false, flip: false, pitch: 0 }
    }
    pub fn is_rest(&self) -> bool {
        self.clip == 0
    }
}

/// One written step: a token, or a roll of 32nds (`1x4`).
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub tok: Token,
    /// How many 32nds it repeats (0: a plain step).
    pub roll: u8,
    /// Where it is in the text, in characters.
    pub span: Range<usize>,
    /// Its length is written the sparta way (`*`, `'`, `#`, `/`).
    pub sparta: bool,
}

impl Item {
    /// Its length in 16ths.
    pub fn slots(&self) -> f64 {
        slots(self.tok.sub) * self.roll.max(1) as f64
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Node {
    Item(usize),
    Group(Vec<Node>, u8),
}

/// A pattern as written: its steps, and the parts (`&`) that play together.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Song {
    pub items: Vec<Item>,
    parts: Vec<Vec<Node>>,
}

/// A mistake in a pattern: the character it's at (from 0) and what's wrong.
#[derive(Clone, Debug, PartialEq)]
pub struct Mistake {
    pub at: usize,
    pub msg: String,
}

impl std::fmt::Display for Mistake {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "position {}: {}", self.at + 1, self.msg)
    }
}

/// The most steps a pattern may play (repeats included), and how deep groups nest.
const MAX_STEPS: usize = 4096;
const MAX_DEPTH: usize = 8;

fn count(nodes: &[Node], items: &[Item]) -> usize {
    nodes.iter().fold(0usize, |n, x| {
        n.saturating_add(match x {
            Node::Item(i) => items[*i].roll.max(1) as usize,
            Node::Group(g, k) => count(g, items).saturating_mul(*k as usize),
        })
    })
}

impl Song {
    /// Each part's steps in playing order: the item each comes from, and what it plays.
    pub fn steps(&self) -> Vec<Vec<(usize, Token)>> {
        fn walk(nodes: &[Node], items: &[Item], out: &mut Vec<(usize, Token)>) {
            for n in nodes {
                match n {
                    Node::Item(i) => out.extend((0..items[*i].roll.max(1)).map(|_| (*i, items[*i].tok))),
                    Node::Group(g, k) => (0..*k).for_each(|_| walk(g, items, out)),
                }
            }
        }
        self.parts
            .iter()
            .map(|p| {
                let mut v = Vec::new();
                walk(p, &self.items, &mut v);
                v
            })
            .collect()
    }

    /// Each part's tokens in playing order.
    pub fn tokens(&self) -> Vec<Vec<Token>> {
        self.steps().into_iter().map(|p| p.into_iter().map(|x| x.1).collect()).collect()
    }

    /// Written the sparta way (any `*`, `'`, `#` or `/`).
    pub fn sparta(&self) -> bool {
        self.items.iter().any(|i| i.sparta)
    }
}

/// Reads a pattern.
pub fn parse_song(text: &str) -> Result<Song, Mistake> {
    let c: Vec<char> = text.chars().collect();
    let err = |at: usize, msg: String| Err(Mistake { at, msg });
    let mut song = Song::default();
    let mut part: Vec<Node> = Vec::new();
    // open groups: where each `[` is, and the nodes before it
    let mut open: Vec<(usize, Vec<Node>)> = Vec::new();
    // the number right after an `x`
    let times = |i: &mut usize| match c.get(*i) {
        Some(d @ '1'..='9') => {
            *i += 1;
            Some(*d as u8 - b'0')
        }
        _ => None,
    };
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        let start = i;
        if ch.is_whitespace() || ch == '|' {
            i += 1;
            continue;
        }
        match ch {
            '&' => {
                if let Some((at, _)) = open.last() {
                    return err(*at, "'[' is never closed".into());
                }
                song.parts.push(std::mem::take(&mut part));
                i += 1;
                continue;
            }
            '[' => {
                if open.len() >= MAX_DEPTH {
                    return err(i, format!("groups go {MAX_DEPTH} deep at most"));
                }
                open.push((i, std::mem::take(&mut part)));
                i += 1;
                continue;
            }
            ']' => {
                let Some((_, before)) = open.pop() else { return err(i, "']' without a '['".into()) };
                i += 1;
                let mut n = 1;
                if c.get(i) == Some(&'x') {
                    i += 1;
                    n = times(&mut i).unwrap_or(2);
                }
                let g = Node::Group(std::mem::replace(&mut part, before), n);
                part.push(g);
                if count(&part, &song.items) > MAX_STEPS {
                    return err(start, format!("that's more than {MAX_STEPS} steps"));
                }
                continue;
            }
            _ => {}
        }
        let mut sub = 16;
        let mut sparta = false;
        let clip = match ch {
            '_' => {
                i += 1;
                0
            }
            '/' => {
                i += 1;
                (sub, sparta) = (32, true);
                0
            }
            // a bare level is a rest with that level
            '(' => 0,
            '1'..='9' => {
                i += 1;
                if ch == '1' && c.get(i) == Some(&'0') {
                    return err(start, "clip 10 isn't there: number keys go from 1 to 9".into());
                }
                ch as u8 - b'0'
            }
            '-' | '+' | '~' | '*' | '\'' | '’' | '#' | 'x' | '<' | '^' | '!' => return err(i, format!("'{ch}' needs a clip number or _ before it")),
            _ => return err(i, format!("'{ch}' isn't part of a pattern")),
        };
        if ch != '/' {
            match (c.get(i), c.get(i + 1)) {
                (Some('-'), Some('-')) => (sub, i) = (4, i + 2),
                (Some('-'), _) => (sub, i) = (8, i + 1),
                (Some('+'), Some('+')) => (sub, i) = (64, i + 2),
                (Some('+'), _) => (sub, i) = (32, i + 1),
                (Some('*'), _) => (sub, sparta, i) = (8, true, i + 1),
                (Some('\'' | '’' | '#'), _) => (sub, sparta, i) = (32, true, i + 1),
                _ => {}
            }
        }
        let mut roll = 0;
        if c.get(i) == Some(&'x') {
            i += 1;
            // alone, it fills the length written before it
            roll = times(&mut i).unwrap_or((32 / sub).max(1));
            sub = 32;
        }
        let mut tok = Token::note(clip, sub);
        let mut level = None;
        // the marks, each once, in any order
        loop {
            match c.get(i) {
                Some('~') if !tok.vibrato => tok.vibrato = true,
                Some('<') if !tok.back => tok.back = true,
                Some('!') if !tok.flip => tok.flip = true,
                Some('^') if tok.pitch == 0 => {
                    let mark = i;
                    let bad = || Mistake { at: mark, msg: "a pitch is ^3, ^-5 or ^(12), up to 24 semitones".into() };
                    i += 1;
                    let num: String = if c.get(i) == Some(&'(') {
                        let close = c[i..].iter().position(|&x| x == ')').map(|p| p + i).ok_or_else(bad)?;
                        let s = c[i + 1..close].iter().collect();
                        i = close;
                        s
                    } else {
                        let sign = matches!(c.get(i), Some('-' | '+')) as usize;
                        let s = c[i..(i + sign + 1).min(c.len())].iter().collect();
                        i += sign;
                        s
                    };
                    tok.pitch = num.trim().parse::<i8>().ok().filter(|p| p.abs() <= 24).ok_or_else(bad)?;
                }
                Some('(') if level.is_none() => {
                    let mark = i;
                    let Some(close) = c[i..].iter().position(|&x| x == ')').map(|p| p + i) else {
                        return err(mark, "'(' is never closed".into());
                    };
                    let inner: String = c[i + 1..close].iter().collect();
                    let Some(num) = inner.trim().strip_suffix('%') else {
                        return err(mark, "a level ends with %, like (25%)".into());
                    };
                    match num.trim().parse::<f32>() {
                        Ok(v) if (0.0..=100.0).contains(&v) => level = Some(v / 100.0),
                        _ => return err(mark, "a level is 0–100 %, like (25%)".into()),
                    }
                    i = close;
                }
                _ => break,
            }
            i += 1;
        }
        tok.level = level.unwrap_or(1.0);
        part.push(Node::Item(song.items.len()));
        song.items.push(Item { tok, roll, span: start..i, sparta });
    }
    if let Some((at, _)) = open.last() {
        return err(*at, "'[' is never closed".into());
    }
    song.parts.push(part);
    song.parts.retain(|p| !p.is_empty());
    if song.parts.iter().fold(0usize, |n, p| n.saturating_add(count(p, &song.items))) > MAX_STEPS {
        return err(0, format!("that's more than {MAX_STEPS} steps"));
    }
    Ok(song)
}

/// Reads a pattern of one part.
#[cfg(test)]
pub fn parse(text: &str) -> Result<Vec<Token>, String> {
    let mut parts = parse_song(text).map_err(|e| e.to_string())?.tokens();
    if parts.len() > 1 {
        return Err("more than one part".into());
    }
    Ok(parts.pop().unwrap_or_default())
}

/// The text of a step, in either notation (a 4th and a 64th are `--` and `++` in both).
pub fn item_text(t: &Token, roll: u8, sparta: bool) -> String {
    let mut s = if t.is_rest() { "_".to_string() } else { t.clip.to_string() };
    if roll > 0 {
        s.push_str(&format!("x{roll}"));
    } else if sparta && t.is_rest() && t.sub == 32 {
        s = "/".into();
    } else {
        s.push_str(match (t.sub, sparta) {
            (4, _) => "--",
            (8, false) => "-",
            (8, true) => "*",
            (32, false) => "+",
            (32, true) => "'",
            (64, _) => "++",
            _ => "",
        });
    }
    if t.vibrato {
        s.push('~');
    }
    if t.back {
        s.push('<');
    }
    if t.flip {
        s.push('!');
    }
    if t.pitch != 0 {
        s.push_str(&if t.pitch.abs() < 10 { format!("^{}", t.pitch) } else { format!("^({})", t.pitch) });
    }
    if t.level < 1.0 {
        s.push_str(&format!("({}%)", (t.level * 1000.0).round() / 10.0));
    }
    s
}

/// `text` with some of its steps rewritten (empty: taken out). Everything else stays.
pub fn rewrite(text: &str, song: &Song, edits: &[(usize, String)]) -> String {
    let mut c: Vec<char> = text.chars().collect();
    let mut edits: Vec<_> = edits.iter().collect();
    edits.sort_by_key(|(i, _)| std::cmp::Reverse(song.items[*i].span.start));
    for (i, new) in edits {
        let r = song.items[*i].span.clone();
        let mut new: Vec<char> = new.chars().collect();
        // a rest written as a bare level must not become this step's level
        if c.get(r.end) == Some(&'(') {
            new.push(' ');
        }
        // nor may a number join the x before it
        if r.start > 0 && c[r.start - 1] == 'x' && new.first().or(c.get(r.end)).is_some_and(|x| x.is_ascii_digit()) {
            new.insert(0, ' ');
        }
        c.splice(r, new);
    }
    c.into_iter().collect()
}

/// The pattern in the other notation.
pub fn convert(text: &str, sparta: bool) -> Result<String, Mistake> {
    let song = parse_song(text)?;
    let edits: Vec<_> = song.items.iter().enumerate().filter(|(_, x)| x.roll == 0 && matches!(x.tok.sub, 8 | 32)).map(|(i, x)| (i, item_text(&x.tok, 0, sparta))).collect();
    Ok(rewrite(text, &song, &edits))
}

pub fn to_text(tokens: &[Token]) -> String {
    tokens.iter().map(|t| item_text(t, 0, false)).collect()
}

/// The pattern backwards: the order of the steps flips, each keeps its own marks (and groups
/// stay groups).
pub fn reverse(text: &str) -> Result<String, Mistake> {
    fn walk(nodes: &[Node], song: &Song, c: &[char], out: &mut String) {
        for n in nodes.iter().rev() {
            match n {
                Node::Item(i) => {
                    let x = &song.items[*i];
                    if x.roll > 0 || c[x.span.start] == '(' {
                        // these read differently after another step
                        out.push_str(&item_text(&x.tok, x.roll, x.sparta));
                    } else {
                        out.extend(&c[x.span.clone()]);
                    }
                }
                Node::Group(g, k) => {
                    out.push('[');
                    walk(g, song, c, out);
                    out.push_str(&if *k > 1 { format!("]x{k}") } else { "]".into() });
                }
            }
        }
    }
    let song = parse_song(text)?;
    let c: Vec<char> = text.chars().collect();
    let parts = song.parts.iter().map(|p| {
        let mut s = String::new();
        walk(p, &song, &c, &mut s);
        s
    });
    Ok(parts.collect::<Vec<_>>().join(" & "))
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

/// Shapes that use the rest of the notation.
pub const MORE: &[(&str, &str)] = &[
    ("Roll Chorus", "11_1 1x4 _1 [11_1]x2 | 22_2 2x4 _2 [22_2]x2"),
    ("Backspin Chorus", "1-1<1 _11_ 1-1<1 1x4 1^3 1^5 | 2-2<2 _22_ 2-2<2! 2x4 2^3 2^5"),
    ("Basic Chorus with backing", "11_11_111_1_1_11222_2_222_222_2_ & [3-_-]x7 3-33"),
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

/// The pattern with a few steps changed: another of its clips, a note split or joined, a rest
/// filled or added. Its length, first step and marked steps stay.
pub fn vary(text: &str, seed: u64) -> Result<String, Mistake> {
    let song = parse_song(text)?;
    let mut r = Rng::new(seed);
    // the clips that play as more than stutters
    let mut pool: Vec<u8> = Vec::new();
    for x in &song.items {
        if !x.tok.is_rest() && x.roll == 0 && x.tok.sub <= 16 && !pool.contains(&x.tok.clip) {
            pool.push(x.tok.clip);
        }
    }
    let plain = |i: usize| song.items.get(i).filter(|x| x.roll == 0 && x.tok == Token::note(x.tok.clip, x.tok.sub));
    let mut edits: Vec<(usize, String)> = Vec::new();
    let want = (song.items.len() / 6).max(1);
    for _ in 0..song.items.len() * 8 {
        if edits.len() >= want || pool.is_empty() {
            break;
        }
        let i = 1 + r.below(song.items.len().saturating_sub(1));
        let Some(x) = plain(i) else { continue };
        // leave the neighbours of a change alone, so changes don't pile up
        if edits.iter().any(|(j, _)| j.abs_diff(i) < 2) {
            continue;
        }
        let (clip, sub) = (x.tok.clip, x.tok.sub);
        let text = |c: u8, sub: u8| item_text(&Token::note(c, sub), 0, song.sparta());
        let others: Vec<u8> = pool.iter().copied().filter(|c| *c != clip).collect();
        let rest_near = [i - 1, i + 1].iter().any(|j| song.items.get(*j).is_none_or(|x| x.tok.is_rest()));
        let new = match (clip, sub, r.below(4)) {
            (0, 16, _) => text(pool[r.below(pool.len())], 16),
            (0, ..) => continue,
            (_, 8 | 16, 0) if !others.is_empty() => text(others[r.below(others.len())], sub),
            (_, 16, 1) => text(clip, 32).repeat(2),
            (_, 16, 2) if !rest_near => text(0, 16),
            (_, 8, 1) => text(clip, 16).repeat(2),
            (_, 8, 2 | 3) => text(clip, 16) + &text(0, 16),
            _ => continue,
        };
        edits.push((i, new));
    }
    Ok(rewrite(text, &song, &edits))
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
        assert!(parse("1y").unwrap_err().contains("position 2"));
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

    /// The parser as it was before the sparta notation came in: what it read must read the same.
    fn old_parse(text: &str) -> Result<Vec<Token>, String> {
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
            out.push(Token { vibrato, level, ..Token::note(clip, sub) });
        }
        Ok(out)
    }

    #[test]
    fn old_patterns_read_the_same() {
        for (name, p) in BUILTIN {
            assert_eq!(parse(p), old_parse(p), "{name}");
        }
        // random text out of the old symbols: whatever used to be a pattern still is the same one
        let bits = ["1", "2", "3", "9", "_", "-", "--", "+", "++", "~", "(50%)", "(33.5%)", "( 0 % )", " ", "|", "\n", "1-", "2+", "_-"];
        let mut r = Rng::new(3);
        let mut read = 0;
        for _ in 0..200_000 {
            let s: String = (0..1 + r.below(9)).map(|_| bits[r.below(bits.len())]).collect();
            if let Ok(t) = old_parse(&s) {
                read += 1;
                assert_eq!(parse(&s), Ok(t), "{s:?}");
            }
        }
        assert!(read > 10_000, "{read}");
    }

    #[test]
    fn sparta_notation() {
        let subs = |s: &str| parse(s).unwrap().iter().map(|t| (t.clip, t.sub)).collect::<Vec<_>>();
        assert_eq!(subs("1*1_1'2#/3’"), vec![(1, 8), (1, 16), (0, 16), (1, 32), (2, 32), (0, 32), (3, 32)]);
        assert_eq!(subs("1*2'/_*"), subs("1-2+_+_-"));
        // rolls: alone they fill the note, with a number they play that many
        assert_eq!(subs("1x"), vec![(1, 32); 2]);
        assert_eq!(subs("1*x"), vec![(1, 32); 4]);
        assert_eq!(subs("1--x"), vec![(1, 32); 8]);
        assert_eq!(subs("1x32"), vec![(1, 32), (1, 32), (1, 32), (2, 16)]);
        assert_eq!(subs("1x 32"), vec![(1, 32), (1, 32), (3, 16), (2, 16)]);
        // marks, in any order
        let t = parse("1*<^-5!~(50%)3^(12)2^31").unwrap();
        assert_eq!(t[0], Token { back: true, pitch: -5, flip: true, vibrato: true, level: 0.5, ..Token::note(1, 8) });
        assert_eq!((t[1].pitch, t[2].pitch, t[3].clip), (12, 3, 1));
        for bad in ["*", "x2", "1^", "1^(30)", "1^(5", "1<<", "[1", "1]", "[1&2]", "1z"] {
            assert!(parse_song(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_song("11 [1").unwrap_err().at, 3);
    }

    #[test]
    fn groups_and_parts() {
        assert_eq!(parse("[12_]x3").unwrap(), parse("12_12_12_").unwrap());
        assert_eq!(parse("[1[23]x2]x").unwrap(), parse("1232312323").unwrap());
        assert_eq!(parse("[12]").unwrap(), parse("12").unwrap());
        let s = parse_song("11\n11 & 2-2- &").unwrap();
        assert_eq!(s.tokens(), vec![parse("1111").unwrap(), parse("2-2-").unwrap()]);
        // a small text can't blow up
        assert!(parse_song("[[[[[[1]x9]x9]x9]x9]x9]x9").unwrap_err().msg.contains("4096"));
        assert!(parse_song(&"[".repeat(5000)).is_err());
        for (name, p) in MORE {
            for part in parse_song(p).unwrap().tokens() {
                let beats: f64 = layout(&part, Rhythm::Normal).iter().map(|x| x.1).sum();
                assert_eq!(beats, 8.0, "{name}");
            }
        }
    }

    #[test]
    fn converting_and_rewriting() {
        assert_eq!(convert("1-1_1+_+ 2--3++ | 1x4~", true).unwrap(), "1*1_1'/ 2--3++ | 1x4~");
        assert_eq!(convert("1*1_1'/ [2#<]x3", false).unwrap(), "1-1_1+_+ [2+<]x3");
        let same = |a: &str, b: &str| assert_eq!(parse_song(a).unwrap().tokens(), parse_song(b).unwrap().tokens(), "{a} / {b}");
        for (_, p) in BUILTIN.iter().chain(MORE) {
            let there = convert(p, true).unwrap();
            same(p, &there);
            same(p, &convert(&there, false).unwrap());
            let twice = reverse(&reverse(p).unwrap()).unwrap();
            same(p, &twice);
        }
        // backwards, nothing sticks to the step before it
        assert_eq!(parse(&reverse("(25%)1x2_").unwrap()).unwrap(), parse("_ 1x2 _(25%)").unwrap());
        assert_eq!(reverse("[1-2]x3 4x & 12").unwrap(), "4x2[21-]x3 & 21");
        // rewriting a step leaves the others as they were
        let song = parse_song("1x_2(50%)(25%)").unwrap();
        same(&rewrite("1x_2(50%)(25%)", &song, &[(1, "3".into())]), "1x2 3 2(50%) _(25%)");
        same(&rewrite("1x_2(50%)(25%)", &song, &[(1, String::new()), (2, "2".into())]), "1x2 2 _(25%)");
        same(&rewrite("1x_2(50%)(25%)", &song, &[(1, String::new())]), "1x2 2(50%) _(25%)");
    }

    #[test]
    fn variations_keep_the_shape() {
        let beats = |s: &str| parse_song(s).unwrap().tokens().iter().map(|p| layout(p, Rhythm::Normal).iter().map(|x| x.1).sum::<f64>()).collect::<Vec<_>>();
        for (name, p) in BUILTIN.iter().chain(MORE) {
            let mut changed = 0;
            for seed in 0..40 {
                let v = vary(p, seed).unwrap();
                assert_eq!(beats(&v), beats(p), "{name}: {v}");
                assert_eq!(parse_song(&v).unwrap().items[0].tok, parse_song(p).unwrap().items[0].tok);
                changed += (v != *p) as usize;
            }
            assert!(changed >= 36, "{name}: {changed} of 40 changed");
        }
        for p in ["", "1", "_", "4+4+"] {
            assert!(vary(p, 1).is_ok());
        }
    }
}
