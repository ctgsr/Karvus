//! Formulas for the values of film clips and their effects: `value + hit("Kick") * 0.2`.
//! The text is read into a tree once and worked out for each moment. There are no loops, and
//! length and depth have limits, since projects can come from strangers.

use super::motion::{Motion, Onsets, Prop};
use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// The longest formula (characters), and how deep brackets can go.
pub const MAX_LEN: usize = 500;
const MAX_DEEP: usize = 40;
/// Seconds that stand for "no note there".
const NEVER: f64 = 1e6;

/// Tracks of the song and clips of the film by id and name, for the names in a formula.
#[derive(Clone, Debug, Default)]
pub struct Names {
    pub tracks: Vec<(u64, String)>,
    pub clips: Vec<(u64, String)>,
}

/// What a formula listens to and looks at.
pub trait Find {
    fn onsets(&mut self, track: u64) -> Option<Onsets>;
    /// How another clip moves.
    fn motion(&mut self, clip: u64) -> Option<Arc<Motion>>;
}

impl<F: FnMut(u64) -> Option<Onsets>> Find for F {
    fn onsets(&mut self, track: u64) -> Option<Onsets> {
        self(track)
    }
    fn motion(&mut self, _: u64) -> Option<Arc<Motion>> {
        None
    }
}

/// The most steps a formula takes, with those of the clips it looks at.
const MAX_STEPS: usize = 20_000;

/// A formula as it is saved. It holds on to the tracks themselves: `text` has `#0`, `#1`… where
/// a track is named, so a renamed track keeps working.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Formula {
    text: String,
    /// None: the track is gone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    tracks: Vec<Option<u64>>,
    /// The clips it looks at: `@0`, `@1`…
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    clips: Vec<u64>,
}

/// The one of `all` with this name; one of `was` before others.
fn named(all: &[(u64, String)], n: &str, was: &dyn Fn(u64) -> bool) -> Option<u64> {
    let of: Vec<u64> = all.iter().filter(|x| x.1 == n).map(|x| x.0).collect();
    let of = if of.is_empty() { all.iter().filter(|x| x.1.trim().eq_ignore_ascii_case(n.trim())).map(|x| x.0).collect() } else { of };
    of.iter().copied().find(|id| was(*id)).or(of.first().copied())
}

impl Formula {
    /// Read what someone typed. When several tracks have a name, one that `was` used wins.
    pub fn new(typed: &str, names: &Names, was: Option<&Formula>) -> Result<Self> {
        let typed = typed.trim();
        if typed.chars().count() > MAX_LEN {
            bail!("a formula has at most {MAX_LEN} characters");
        }
        let (mut text, mut tracks, mut clips) = (String::new(), Vec::new(), Vec::new());
        let all = tokens(typed)?;
        for (i, t) in all.iter().enumerate() {
            let of_clip = i > 1 && all[i - 1].tok == Tok::Op("(") && all[i - 2].tok == Tok::Name("clip".into());
            match &t.tok {
                Tok::Str(n) if of_clip => {
                    let id = named(&names.clips, n, &|id| was.is_some_and(|w| w.clips.contains(&id))).ok_or_else(|| anyhow!("the film has no clip \"{n}\""))?;
                    let i = clips.iter().position(|x| *x == id).unwrap_or_else(|| {
                        clips.push(id);
                        clips.len() - 1
                    });
                    text.push_str(&format!("@{i}"));
                }
                Tok::Str(n) => {
                    let id = named(&names.tracks, n, &|id| was.is_some_and(|w| w.tracks.contains(&Some(id))));
                    let id = Some(id.ok_or_else(|| anyhow!("the song has no track \"{n}\""))?);
                    let i = tracks.iter().position(|x| *x == id).unwrap_or_else(|| {
                        tracks.push(id);
                        tracks.len() - 1
                    });
                    text.push_str(&format!("#{i}"));
                }
                Tok::Track(_) | Tok::Clip(_) => bail!("tracks and clips go by their names: \"Kick\""),
                _ => text.push_str(&typed[t.from..t.to]),
            }
            // (spaces stay as they were typed)
            let rest = &typed[t.to..];
            text.push_str(&rest[..rest.len() - rest.trim_start().len()]);
        }
        let f = Self { text, tracks, clips };
        f.read()?;
        Ok(f)
    }

    /// As it is typed, with the names the tracks have now.
    pub fn show(&self, names: &Names) -> String {
        let Ok(ts) = tokens(&self.text) else { return self.text.clone() };
        let (mut out, mut at) = (String::new(), 0);
        for t in ts {
            let of = match t.tok {
                Tok::Track(i) => Some((self.tracks.get(i).copied().flatten(), &names.tracks)),
                Tok::Clip(i) => Some((self.clips.get(i).copied(), &names.clips)),
                _ => None,
            };
            if let Some((id, all)) = of {
                let n = id.and_then(|id| all.iter().find(|x| x.0 == id)).map_or("(gone)", |x| x.1.as_str());
                out.push_str(&self.text[at..t.from]);
                out.push_str(&format!("\"{}\"", n.replace('\\', "\\\\").replace('"', "\\\"")));
                at = t.to;
            }
        }
        out + &self.text[at..]
    }

    /// A track it names isn't in the song any more.
    pub fn is_lost(&self) -> bool {
        self.tracks.iter().any(|t| t.is_none())
    }
    /// The clips it looks at.
    pub fn clips(&self) -> &[u64] {
        &self.clips
    }
    /// Whether a formula from a file can be used.
    pub fn is_sane(&self) -> bool {
        self.text.len() <= MAX_LEN * 4 && self.tracks.len() <= MAX_LEN && self.clips.len() <= MAX_LEN && self.read().is_ok()
    }
    /// Change the tracks it names; `None`: gone.
    pub fn map_tracks(&mut self, f: &impl Fn(u64) -> Option<u64>) {
        self.tracks.iter_mut().for_each(|t| *t = t.and_then(f));
    }

    fn read(&self) -> Result<Node> {
        if self.text.chars().count() > MAX_LEN {
            bail!("a formula has at most {MAX_LEN} characters");
        }
        let toks = tokens(&self.text)?;
        if toks.is_empty() {
            bail!("the formula is empty");
        }
        let mut p = Parser { toks, at: 0, deep: 0, tracks: self.tracks.len(), clips: self.clips.len() };
        let n = p.binary(0)?;
        match p.toks.get(p.at) {
            Some(t) => bail!("{} doesn't fit there", t.tok.name()),
            None => Ok(n),
        }
    }

    /// Ready to be worked out for the moments of a clip. None: a track is gone.
    pub fn bind(&self, clip: Span, seed: u32, find: &mut dyn Find) -> Option<Bound> {
        let on = self.tracks.iter().map(|t| find.onsets((*t)?)).collect::<Option<Vec<_>>>()?;
        let clips = self.clips.iter().map(|c| find.motion(*c)).collect::<Option<Vec<_>>>()?;
        let root = self.read().ok()?;
        let steps = root.steps(&clips);
        (steps <= MAX_STEPS).then_some(Bound { root, on, clips, clip, seed, steps })
    }
}

/// When a clip is, for `b`, `t`, `len` and `p`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Span {
    /// Its start and length (beats).
    pub start: f64,
    pub len: f64,
    /// Where it first started, before cuts and trims (beats and seconds of the song).
    pub from: f64,
    pub from_secs: f64,
}

/// A formula with the notes it listens to.
#[derive(Clone, Debug)]
pub struct Bound {
    root: Node,
    on: Vec<Onsets>,
    clips: Vec<Arc<Motion>>,
    clip: Span,
    /// So two values with the same `wiggle` don't move alike.
    seed: u32,
    pub steps: usize,
}

impl Bound {
    /// What becomes of `value` at a moment (seconds and beat of the song).
    pub fn at(&self, value: f32, t: f64, beat: f64) -> f32 {
        let v = self.root.work_out(&Now { b: self, value: value as f64, t, beat }) as f32;
        if v.is_finite() { v } else { value }
    }
    /// When its notes are: where its value may be at its largest.
    pub fn notes(&self) -> Box<dyn Iterator<Item = f64> + '_> {
        Box::new(
        self.on.iter().flat_map(|o| o.iter().map(|n| n.0)).chain(self.clips.iter().flat_map(|c| c.moments())))
    }
}

struct Now<'a> {
    b: &'a Bound,
    value: f64,
    t: f64,
    beat: f64,
}

// ---------------------------------------------------------------- reading

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64),
    Name(String),
    Str(String),
    Track(usize),
    Clip(usize),
    Op(&'static str),
}

impl Tok {
    fn name(&self) -> String {
        match self {
            Tok::Num(v) => v.to_string(),
            Tok::Name(n) => n.clone(),
            Tok::Str(s) => format!("\"{s}\""),
            Tok::Track(_) => "a track".into(),
            Tok::Clip(_) => "a clip".into(),
            Tok::Op(o) => format!("\"{o}\""),
        }
    }
}

struct Token {
    tok: Tok,
    from: usize,
    to: usize,
}

const OPS: [&str; 18] = ["&&", "||", "<=", ">=", "==", "!=", "<", ">", "+", "-", "*", "/", "%", "^", "!", "(", ")", ","];

fn tokens(s: &str) -> Result<Vec<Token>> {
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(c) = s[at..].chars().next() {
        let rest = &s[at..];
        let run = |f: &dyn Fn(char) -> bool| rest.find(|c| !f(c)).unwrap_or(rest.len());
        let (tok, n) = if c.is_whitespace() {
            at += c.len_utf8();
            continue;
        } else if c.is_ascii_digit() || c == '.' {
            let n = run(&|c| c.is_ascii_digit() || c == '.');
            (Tok::Num(rest[..n].parse().map_err(|_| anyhow!("{} is not a number", &rest[..n]))?), n)
        } else if c.is_alphabetic() || c == '_' {
            let n = run(&|c| c.is_alphanumeric() || c == '_');
            (Tok::Name(rest[..n].to_string()), n)
        } else if c == '"' || c == '\'' {
            let (mut t, mut end, mut skip) = (String::new(), None, false);
            for (i, x) in rest.char_indices().skip(1) {
                if skip || (x != '\\' && x != c) {
                    t.push(x);
                    skip = false;
                } else if x == '\\' {
                    skip = true;
                } else {
                    end = Some(i + 1);
                    break;
                }
            }
            (Tok::Str(t), end.ok_or_else(|| anyhow!("the name has no closing {c}"))?)
        } else if c == '#' || c == '@' {
            let n = 1 + rest[1..].find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len() - 1);
            let i = rest[1..n].parse().map_err(|_| anyhow!("\"{c}\" doesn't fit there"))?;
            (if c == '#' { Tok::Track(i) } else { Tok::Clip(i) }, n)
        } else {
            let op = OPS.iter().find(|o| rest.starts_with(**o)).ok_or_else(|| anyhow!("\"{c}\" doesn't fit there"))?;
            (Tok::Op(op), op.len())
        };
        out.push(Token { tok, from: at, to: at + n });
        at += n;
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Var {
    Value,
    Beat,
    Time,
    B,
    T,
    Len,
    P,
}

/// What a function takes: how many numbers (at least, at most) after a track, if it wants one.
struct Def {
    name: &'static str,
    track: bool,
    args: (usize, usize),
    f: Fun,
}

macro_rules! funs {
    ($($id:ident $name:literal $track:literal $lo:literal $hi:literal;)*) => {
        #[derive(Clone, Copy, Debug, PartialEq)]
        enum Fun { $($id),* }
        const FUNS: &[Def] = &[$(Def { name: $name, track: $track, args: ($lo, $hi), f: Fun::$id }),*];
    };
}

funs! {
    Hit "hit" true 0 1;
    Count "count" true 0 0;
    Since "since" true 0 0;
    Next "next" true 0 0;
    If "if" false 3 3;
    Sin "sin" false 1 1;
    Cos "cos" false 1 1;
    Tan "tan" false 1 1;
    Abs "abs" false 1 1;
    Floor "floor" false 1 1;
    Ceil "ceil" false 1 1;
    Round "round" false 1 1;
    Fract "fract" false 1 1;
    Sqrt "sqrt" false 1 1;
    Exp "exp" false 1 1;
    Log "log" false 1 1;
    Pow "pow" false 2 2;
    Min "min" false 2 8;
    Max "max" false 2 8;
    Clamp "clamp" false 3 3;
    Mix "mix" false 3 3;
    Step "step" false 2 2;
    Smooth "smooth" false 3 3;
    Tri "tri" false 1 1;
    Saw "saw" false 1 1;
    Square "square" false 1 1;
    Random "random" false 1 1;
    Noise "noise" false 1 1;
    Wiggle "wiggle" false 2 3;
}

#[derive(Clone, Debug)]
enum Node {
    Num(f64),
    Var(Var),
    Not(Box<Node>),
    Neg(Box<Node>),
    /// Left to right, each worked out only if needed.
    Two(&'static str, Box<Node>, Box<Node>),
    Call(Fun, usize, Vec<Node>),
    /// A value of another clip.
    Clip(usize, Prop),
}

struct Parser {
    toks: Vec<Token>,
    at: usize,
    deep: usize,
    tracks: usize,
    clips: usize,
}

/// Operators from loose to tight.
const LEVELS: [&[&str]; 6] = [&["||"], &["&&"], &["==", "!="], &["<", "<=", ">", ">="], &["+", "-"], &["*", "/", "%"]];

impl Parser {
    fn op(&self) -> Option<&'static str> {
        if let Some(Token { tok: Tok::Op(o), .. }) = self.toks.get(self.at) { Some(o) } else { None }
    }
    fn take(&mut self, op: &str) -> bool {
        let is = self.op() == Some(op);
        self.at += is as usize;
        is
    }
    fn need(&mut self, op: &str) -> Result<()> {
        if self.take(op) {
            return Ok(());
        }
        match self.toks.get(self.at) {
            Some(t) => bail!("\"{op}\" is missing before {}", t.tok.name()),
            None => bail!("\"{op}\" is missing at the end"),
        }
    }

    fn binary(&mut self, level: usize) -> Result<Node> {
        let Some(ops) = LEVELS.get(level) else { return self.unary() };
        let mut a = self.binary(level + 1)?;
        while let Some(o) = self.op().filter(|o| ops.contains(o)) {
            self.at += 1;
            a = Node::Two(o, Box::new(a), Box::new(self.binary(level + 1)?));
        }
        Ok(a)
    }

    fn unary(&mut self) -> Result<Node> {
        // (all nesting comes through here)
        self.deep += 1;
        if self.deep > MAX_DEEP {
            bail!("the formula is too deep: at most {MAX_DEEP} brackets inside each other");
        }
        let n = if self.take("-") {
            Node::Neg(Box::new(self.unary()?))
        } else if self.take("!") {
            Node::Not(Box::new(self.unary()?))
        } else {
            let a = self.single()?;
            if self.take("^") { Node::Two("^", Box::new(a), Box::new(self.unary()?)) } else { a }
        };
        self.deep -= 1;
        Ok(n)
    }

    fn single(&mut self) -> Result<Node> {
        let Some(t) = self.toks.get(self.at) else { bail!("something is missing at the end") };
        let tok = t.tok.clone();
        self.at += 1;
        match tok {
            Tok::Num(v) => Ok(Node::Num(v)),
            Tok::Op("(") => {
                let n = self.binary(0)?;
                self.need(")")?;
                Ok(n)
            }
            Tok::Name(n) => self.named(&n),
            t => bail!("{} doesn't fit there", t.name()),
        }
    }

    /// `clip("Name", x)`, after its name.
    fn clip(&mut self) -> Result<Node> {
        self.need("(")?;
        let i = match self.toks.get(self.at).map(|t| &t.tok) {
            Some(Tok::Clip(i)) if *i < self.clips => *i,
            _ => bail!("clip takes the name of a clip and one of its values: clip(\"Title\", x)"),
        };
        self.at += 1;
        self.need(",")?;
        let what = match self.toks.get(self.at).map(|t| &t.tok) {
            Some(Tok::Name(n)) => n.clone(),
            _ => String::new(),
        };
        let id = |p: &Prop| serde_json::to_value(p).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
        let p = Prop::ALL.into_iter().filter(|p| *p != Prop::Time).find(|p| id(p) == what);
        let p = p.ok_or_else(|| anyhow!("clip takes one of {}", Prop::ALL.iter().filter(|p| **p != Prop::Time).map(id).collect::<Vec<_>>().join(", ")))?;
        self.at += 1;
        self.need(")")?;
        Ok(Node::Clip(i, p))
    }

    fn named(&mut self, n: &str) -> Result<Node> {
        if n == "clip" {
            return self.clip();
        }
        let Some(d) = FUNS.iter().find(|d| d.name == n) else {
            return Ok(match n {
                "value" => Node::Var(Var::Value),
                "beat" => Node::Var(Var::Beat),
                "time" => Node::Var(Var::Time),
                "b" => Node::Var(Var::B),
                "t" => Node::Var(Var::T),
                "len" => Node::Var(Var::Len),
                "p" => Node::Var(Var::P),
                "pi" => Node::Num(std::f64::consts::PI),
                _ if self.op() == Some("(") => bail!("there is no function {n}"),
                _ => bail!("there is no value {n}"),
            });
        };
        self.need("(")?;
        let mut track = 0;
        if d.track {
            match self.toks.get(self.at).map(|t| &t.tok) {
                Some(Tok::Track(i)) if *i < self.tracks => track = *i,
                _ => bail!("{n} takes the name of a track: {n}(\"Kick\")"),
            }
            self.at += 1;
        }
        let mut args = Vec::new();
        if d.track && self.op() == Some(")") {
        } else if !d.track || self.take(",") {
            loop {
                args.push(self.binary(0)?);
                if !self.take(",") {
                    break;
                }
            }
        }
        self.need(")")?;
        let (lo, hi) = d.args;
        if args.len() < lo || args.len() > hi {
            let s = if hi == 1 { "" } else { "s" };
            let after = if d.track { " after the track" } else { "" };
            match lo == hi {
                true if hi == 0 => bail!("{n} takes only a track"),
                true => bail!("{n} takes {lo} number{s}"),
                false => bail!("{n} takes {lo} to {hi} number{s}{after}"),
            }
        }
        Ok(Node::Call(d.f, track, args))
    }
}

// ---------------------------------------------------------------- working it out

/// 0..1, the same for the same number.
fn random(n: f64, seed: u32) -> f64 {
    let mut x = (n.floor() as i64 as u64) ^ ((seed as u64) << 40) ^ 0x9e37_79b9_7f4a_7c15;
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    ((x ^ (x >> 31)) >> 11) as f64 / (1u64 << 53) as f64
}

/// Smooth, -1..1, a new way to go at every whole number.
fn noise(x: f64, seed: u32) -> f64 {
    let (i, f) = (x.floor(), x - x.floor());
    let s = f * f * (3.0 - 2.0 * f);
    (random(i, seed) * (1.0 - s) + random(i + 1.0, seed) * s) * 2.0 - 1.0
}

fn yes(b: bool) -> f64 {
    b as u8 as f64
}

impl Node {
    /// How much work it is.
    fn steps(&self, clips: &[Arc<Motion>]) -> usize {
        1 + match self {
            Node::Num(_) | Node::Var(_) => 0,
            Node::Neg(a) | Node::Not(a) => a.steps(clips),
            Node::Two(_, a, b) => a.steps(clips).saturating_add(b.steps(clips)),
            Node::Call(_, _, v) => v.iter().fold(0, |n: usize, a| n.saturating_add(a.steps(clips))),
            Node::Clip(i, p) => clips.get(*i).map_or(0, |c| c.steps(*p)),
        }
    }
    fn work_out(&self, n: &Now) -> f64 {
        match self {
            Node::Num(v) => *v,
            Node::Var(v) => {
                let c = &n.b.clip;
                match v {
                    Var::Value => n.value,
                    Var::Beat => n.beat,
                    Var::Time => n.t,
                    Var::B => n.beat - c.from,
                    Var::T => n.t - c.from_secs,
                    Var::Len => c.len,
                    Var::P => ((n.beat - c.start) / c.len.max(1e-9)).clamp(0.0, 1.0),
                }
            }
            Node::Clip(i, p) => n.b.clips.get(*i).map_or(0.0, |c| c.at(*p, n.t, n.beat) as f64),
            Node::Neg(a) => -a.work_out(n),
            Node::Not(a) => yes(a.work_out(n) == 0.0),
            Node::Two(op, a, b) => {
                let a = a.work_out(n);
                match *op {
                    "&&" => return yes(a != 0.0 && b.work_out(n) != 0.0),
                    "||" => return yes(a != 0.0 || b.work_out(n) != 0.0),
                    _ => {}
                }
                let b = b.work_out(n);
                match *op {
                    "+" => a + b,
                    "-" => a - b,
                    "*" => a * b,
                    "/" => a / b,
                    "%" => a.rem_euclid(b),
                    "^" => a.powf(b),
                    "<" => yes(a < b),
                    "<=" => yes(a <= b),
                    ">" => yes(a > b),
                    ">=" => yes(a >= b),
                    "==" => yes(a == b),
                    _ => yes(a != b),
                }
            }
            Node::Call(f, track, args) => {
                if *f == Fun::If {
                    return args[if args[0].work_out(n) != 0.0 { 1 } else { 2 }].work_out(n);
                }
                let v: Vec<f64> = args.iter().map(|a| a.work_out(n)).collect();
                let on = n.b.on.get(*track);
                // notes that have started
                let so_far = || on.map_or(0, |o| o.partition_point(|o| o.0 <= n.t + 1e-6));
                let last = || on.and_then(|o| o.get(so_far().checked_sub(1)?));
                match f {
                    Fun::If => 0.0,
                    Fun::Hit => {
                        let secs = v.first().copied().unwrap_or(0.25);
                        last().map_or(0.0, |o| {
                            let left = (1.0 - (n.t - o.0).max(0.0) / secs.max(1e-6)).clamp(0.0, 1.0);
                            o.1 as f64 * left * left
                        })
                    }
                    Fun::Count => so_far() as f64,
                    Fun::Since => last().map_or(NEVER, |o| (n.t - o.0).max(0.0)),
                    Fun::Next => on.and_then(|o| o.get(so_far())).map_or(NEVER, |o| o.0 - n.t),
                    Fun::Sin => v[0].sin(),
                    Fun::Cos => v[0].cos(),
                    Fun::Tan => v[0].tan(),
                    Fun::Abs => v[0].abs(),
                    Fun::Floor => v[0].floor(),
                    Fun::Ceil => v[0].ceil(),
                    Fun::Round => v[0].round(),
                    Fun::Fract => v[0] - v[0].floor(),
                    Fun::Sqrt => v[0].sqrt(),
                    Fun::Exp => v[0].exp(),
                    Fun::Log => v[0].ln(),
                    Fun::Pow => v[0].powf(v[1]),
                    Fun::Min => v.iter().copied().fold(f64::INFINITY, f64::min),
                    Fun::Max => v.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                    Fun::Clamp => v[0].max(v[1]).min(v[2]),
                    Fun::Mix => v[0] + (v[1] - v[0]) * v[2],
                    Fun::Step => yes(v[1] >= v[0]),
                    Fun::Smooth => {
                        let x = ((v[2] - v[0]) / (v[1] - v[0])).clamp(0.0, 1.0);
                        x * x * (3.0 - 2.0 * x)
                    }
                    // waves from -1 to 1, one for each 1
                    Fun::Tri => 1.0 - 4.0 * ((v[0] + 0.25).rem_euclid(1.0) - 0.5).abs(),
                    Fun::Saw => v[0].rem_euclid(1.0) * 2.0 - 1.0,
                    Fun::Square => if v[0].rem_euclid(1.0) < 0.5 { 1.0 } else { -1.0 },
                    Fun::Random => random(v[0], 0),
                    Fun::Noise => noise(v[0], 0),
                    Fun::Wiggle => noise(n.beat * v[0], v.get(2).map_or(n.b.seed + 1, |s| 1000 + s.abs() as u32 % 1_000_000)) * v[1],
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Names {
        Names { tracks: vec![(7, "Kick".into()), (9, "Snare \"big\"".into()), (11, "Kick".into())], clips: vec![(3, "Kick".into()), (4, "Title".into())] }
    }

    /// Kick at 1 s (full) and 2 s (half); a clip from beat 4 to 12, first from beat 2, at 120 BPM.
    fn at(f: &str, value: f32, t: f64) -> f32 {
        let f = Formula::new(f, &names(), None).unwrap_or_else(|e| panic!("{f}: {e}"));
        let on: Onsets = Arc::new(vec![(1.0, 1.0), (2.0, 0.5)]);
        f.bind(Span { start: 4.0, len: 8.0, from: 2.0, from_secs: 1.0 }, 0, &mut |_: u64| Some(on.clone())).unwrap().at(value, t, t * 2.0)
    }

    #[test]
    fn maths() {
        for (f, want) in [
            ("1 + 2 * 3", 7.0), ("(1 + 2) * 3", 9.0), ("-2 ^ 2", -4.0), ("2 ^ 3 ^ 2", 512.0), ("2 ^ -1", 0.5), ("-1 % 4", 3.0), ("7 - 2 - 1", 4.0), ("8 / 2 / 2", 2.0),
            ("1 < 2 && 2 <= 2", 1.0), ("1 > 2 || 1 != 1", 0.0), ("!0 + !3", 1.0), ("3 == 3", 1.0), ("2 >= 3", 0.0), ("if(0, 1, 2)", 2.0), (".5", 0.5),
            ("sin(pi / 2)", 1.0), ("cos(0)", 1.0), ("tan(0)", 0.0), ("abs(-3)", 3.0), ("floor(-1.5)", -2.0), ("ceil(1.2)", 2.0), ("round(1.6)", 2.0), ("fract(-0.25)", 0.75),
            ("sqrt(9)", 3.0), ("exp(0)", 1.0), ("log(exp(2))", 2.0), ("pow(2, 5)", 32.0), ("min(3, 1, 2)", 1.0), ("max(3, 1)", 3.0), ("clamp(5, 0, 1)", 1.0), ("clamp(5, 3, 1)", 1.0),
            ("mix(2, 4, 0.5)", 3.0), ("step(1, 0.5)", 0.0), ("step(1, 1)", 1.0), ("smooth(0, 2, 1)", 0.5), ("tri(0)", 0.0), ("tri(0.25)", 1.0), ("tri(0.75)", -1.0), ("saw(0.75)", 0.5),
            ("square(0.2)", 1.0), ("square(0.7)", -1.0), ("random(3) == random(3.5)", 1.0), ("abs(noise(1.3)) <= 1", 1.0), ("abs(wiggle(2, 0.1)) <= 0.1", 1.0), ("wiggle(2, 1, 4) == wiggle(2, 1, 4)", 1.0),
        ] {
            assert!((at(f, 0.0, 3.0) - want).abs() < 1e-5, "{f}: {}", at(f, 0.0, 3.0));
        }
        assert_ne!(at("random(1)", 0.0, 0.0), at("random(2)", 0.0, 0.0));
        // no number: as without it
        for f in ["1 / 0", "0 / 0", "sqrt(-1)", "log(0)", "value % 0", "exp(9999)"] {
            assert_eq!(at(f, 0.25, 3.0), 0.25, "{f}");
        }
    }

    #[test]
    fn notes_and_time() {
        for (f, t, want) in [
            ("value * 2", 0.0, 1.0), ("beat", 3.0, 6.0), ("time", 3.0, 3.0), ("b", 3.0, 4.0), ("t", 3.0, 2.0), ("len", 3.0, 8.0), ("p", 4.0, 0.5), ("p", 99.0, 1.0),
            ("hit(\"Kick\")", 0.9, 0.0), ("hit(\"kick\")", 1.0, 1.0), ("hit('Kick', 0.5)", 1.25, 0.25), ("hit(\"Kick\")", 2.0, 0.5), ("hit(\"Kick\", 0)", 2.1, 0.0),
            ("count(\"Kick\")", 0.5, 0.0), ("count(\"Kick\")", 2.0, 2.0), ("since(\"Kick\")", 1.5, 0.5), ("next(\"Kick\")", 1.5, 0.5), ("next(\"Kick\") > 1000 && since(\"Kick\") < 2", 3.0, 1.0), ("since(\"Kick\") > 1000", 0.0, 1.0),
        ] {
            assert!((at(f, 0.5, t) - want).abs() < 1e-5, "{f} at {t}: {}", at(f, 0.5, t));
        }
    }

    #[test]
    fn mistakes_say_what() {
        for (f, says) in [
            ("", "empty"), ("1 +", "missing at the end"), ("(1", "\")\" is missing"), ("1 2", "2 doesn't fit"), ("vlaue", "no value vlaue"), ("foo(1)", "no function foo"), ("sin()", "doesn't fit"), ("sin(1, 2)", "takes 1 number"),
            ("hit(1)", "name of a track"), ("hit(\"Tom\")", "no track \"Tom\""), ("hit(\"Kick", "no closing"), ("count(\"Kick\", 1)", "only a track"), ("hit(\"Kick\" 1)", "missing before 1"), ("1 $ 2", "\"$\""), ("1.2.3", "not a number"), ("#0", "by their names"), ("clip(\"Tom\", x)", "no clip \"Tom\""), ("clip(\"Title\", wide)", "one of x"), ("clip(\"Title\")", "missing before"), ("\"Kick\"", "doesn't fit"),
        ] {
            let e = Formula::new(f, &names(), None).unwrap_err().to_string();
            assert!(e.contains(says), "{f}: {e}");
        }
        assert!(Formula::new(&"1+".repeat(400), &Names::default(), None).is_err());
        assert!(Formula::new(&format!("{}1{}", "(".repeat(41), ")".repeat(41)), &Names::default(), None).unwrap_err().to_string().contains("deep"));
        assert!(Formula::new(&"-".repeat(400), &Names::default(), None).is_err());
        assert!(Formula::new(&format!("{}1", "1+".repeat(249)), &Names::default(), None).is_ok(), "long isn't deep");
        // from a file: longer, deeper, or naming a track that isn't there
        for text in ["1+".repeat(9000) + "1", "(".repeat(9000), "hit(#3)".into(), "\u{e9}#".into()] {
            assert!(!Formula { text, tracks: vec![], clips: vec![] }.is_sane());
        }
    }

    #[test]
    fn tracks_keep_their_names() {
        let mut n = names();
        let mut f = Formula::new("value  + hit( \"Snare \\\"big\\\"\", 1 ) - count('Kick')", &n, None).unwrap();
        assert_eq!(f.show(&n), "value  + hit( \"Snare \\\"big\\\"\", 1 ) - count(\"Kick\")");
        assert_eq!(Formula::new(&f.show(&n), &n, None).unwrap(), f);
        n.tracks[1].1 = "Clap".into();
        assert_eq!(f.show(&n), "value  + hit( \"Clap\", 1 ) - count(\"Kick\")");
        // two tracks of one name: the one it had
        f.map_tracks(&|t| Some(if t == 7 { 11 } else { t }));
        assert_eq!(Formula::new(&f.show(&n), &n, Some(&f)).unwrap(), f);
        f.map_tracks(&|t| (t != 9).then_some(t));
        assert!(f.is_lost() && f.is_sane() && f.show(&n).contains("(gone)"));
        assert!(f.bind(Span::default(), 0, &mut |_: u64| Some(Onsets::default())).is_none());
    }
}
