//! Notes from formulas and small scripts. A script only has numbers and lists: it can't reach
//! files, the network or the rest of Karvus, and its work, memory and depth are limited, so any
//! script is safe to run.
//!
//! ```text
//! steps = slider("Steps", 1, 32, 16)
//! for i in 0..steps {
//!     if i % 3 != 2 { note(i / 4, scale(i), 1 / 4, 90) }
//! }
//! ```

use super::bend::{self, Point};
use super::noteshape::MAX_NOTES;
use super::project::{KeyScale, Note};
use super::tuning::{pitch_row, row_pitch};
use crate::plugins::Expr as Ex;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::rc::Rc;

pub const MAX_LEN: usize = 20_000;
const MAX_DEEP: usize = 40;
const MAX_CALLS: usize = 24;
/// Steps a script may take, and numbers its lists may hold in all it makes.
const MAX_STEPS: usize = 1_000_000;
const MAX_ITEMS: usize = 1_000_000;
const MAX_SLIDERS: usize = 32;

/// What the script sees.
pub struct World<'a> {
    pub notes: &'a [Note],
    /// The clip's length, a bar and the grid (beats).
    pub len: f64,
    pub bar: f64,
    pub grid: f64,
    pub bpm: f64,
    pub ks: KeyScale,
    pub sliders: &'a HashMap<String, f64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Slider {
    pub name: String,
    pub lo: f64,
    pub hi: f64,
    pub value: f64,
}

#[derive(Debug, Default)]
pub struct Made {
    pub notes: Vec<Note>,
    pub sliders: Vec<Slider>,
    /// What `print` said.
    pub said: Vec<String>,
}

type Res<T> = Result<T, String>;

#[derive(Clone, Debug)]
enum Val {
    Num(f64),
    List(Rc<List>),
    /// No note.
    None,
}

/// A list knows how deep it is: working through (and freeing) one goes down level by level.
#[derive(Debug, Default)]
struct List {
    v: Vec<Val>,
    deep: usize,
}

impl std::ops::Deref for List {
    type Target = Vec<Val>;
    fn deref(&self) -> &Vec<Val> {
        &self.v
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Num(f64),
    Name(String),
    Str(String),
    Op(&'static str),
    End,
}

const OPS: [&str; 27] = ["..", "&&", "||", "<=", ">=", "==", "!=", "<", ">", "+", "-", "*", "/", "%", "^", "!", "(", ")", "[", "]", "{", "}", ",", "=", "?", ":", ";"];

fn tokens(s: &str) -> Res<Vec<(Tok, usize)>> {
    if s.len() > MAX_LEN {
        return Err(format!("a script has at most {MAX_LEN} characters"));
    }
    let mut out = Vec::new();
    let mut line = 1;
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        let run = |f: &dyn Fn(char) -> bool| rest.find(|c| !f(c)).unwrap_or(rest.len());
        let n = if c == '\n' {
            out.push((Tok::End, line));
            line += 1;
            1
        } else if c.is_whitespace() {
            c.len_utf8()
        } else if c == '#' {
            run(&|c| c != '\n')
        } else if c.is_ascii_digit() || (c == '.' && rest[1..].starts_with(|c: char| c.is_ascii_digit())) {
            let mut n = run(&|c| c.is_ascii_digit());
            // (0..4 is a range, not a number with a point)
            if rest[n..].starts_with('.') && !rest[n..].starts_with("..") {
                n += 1 + rest[n + 1..].find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len() - n - 1);
            }
            out.push((Tok::Num(rest[..n].parse().map_err(|_| format!("line {line}: {} is not a number", &rest[..n]))?), line));
            n
        } else if c.is_alphabetic() || c == '_' {
            let n = run(&|c| c.is_alphanumeric() || c == '_');
            out.push((Tok::Name(rest[..n].to_string()), line));
            n
        } else if c == '"' {
            let end = rest[1..].find(['"', '\n']).filter(|e| rest[1 + e..].starts_with('"')).ok_or_else(|| format!("line {line}: the text has no closing \""))?;
            out.push((Tok::Str(rest[1..=end].to_string()), line));
            end + 2
        } else {
            let op = OPS.iter().find(|o| rest.starts_with(**o)).ok_or_else(|| format!("line {line}: \"{c}\" doesn't fit there"))?;
            out.push((if *op == ";" { Tok::End } else { Tok::Op(op) }, line));
            op.len()
        };
        rest = &rest[n..];
    }
    Ok(out)
}

#[derive(Debug)]
enum Ast {
    Num(f64),
    Name(String),
    Str(String),
    List(Vec<Node>),
    Neg(Box<Node>),
    Not(Box<Node>),
    Two(&'static str, Box<Node>, Box<Node>),
    If(Box<Node>, Box<Node>, Box<Node>),
    At(Box<Node>, Box<Node>),
    Call(String, Vec<Node>),
}

#[derive(Debug)]
struct Node(Ast, usize);

#[derive(Debug)]
enum Do {
    Set(String, Node),
    Tell(Node),
    If(Node, Vec<Do>, Vec<Do>),
    For(String, Node, Vec<Do>),
    While(Node, Vec<Do>),
    Return(Option<Node>),
    Break,
}

#[derive(Debug)]
struct Fun {
    args: Vec<String>,
    body: Vec<Do>,
}

struct Parser {
    toks: Vec<(Tok, usize)>,
    at: usize,
    deep: usize,
    funs: HashMap<String, Rc<Fun>>,
}

const LEVELS: [&[&str]; 6] = [&["||"], &["&&"], &["==", "!="], &["<", "<=", ">", ">="], &["+", "-"], &["*", "/", "%"]];

impl Parser {
    fn new(s: &str) -> Res<Self> {
        Ok(Self { toks: tokens(s)?, at: 0, deep: 0, funs: HashMap::new() })
    }
    fn line(&self) -> usize {
        self.toks.get(self.at).or(self.toks.last()).map_or(1, |t| t.1)
    }
    fn err<T>(&self, what: impl std::fmt::Display) -> Res<T> {
        Err(format!("line {}: {what}", self.line()))
    }
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at).map(|t| &t.0)
    }
    fn is(&self, op: &str) -> bool {
        matches!(self.peek(), Some(Tok::Op(o)) if *o == op)
    }
    fn take(&mut self, op: &str) -> bool {
        let is = self.is(op);
        self.at += is as usize;
        is
    }
    fn word(&mut self, w: &str) -> bool {
        let is = matches!(self.peek(), Some(Tok::Name(n)) if n == w);
        self.at += is as usize;
        is
    }
    fn need(&mut self, op: &str) -> Res<()> {
        if self.take(op) { Ok(()) } else { self.err(format!("\"{op}\" is missing")) }
    }
    fn name(&mut self) -> Res<String> {
        match self.peek() {
            Some(Tok::Name(n)) => {
                let n = n.clone();
                self.at += 1;
                Ok(n)
            }
            _ => self.err("a name is missing"),
        }
    }
    fn blank(&mut self) {
        while self.peek() == Some(&Tok::End) {
            self.at += 1;
        }
    }
    fn deeper(&mut self) -> Res<()> {
        self.deep += 1;
        if self.deep > MAX_DEEP { self.err("too many brackets inside each other") } else { Ok(()) }
    }

    fn block(&mut self) -> Res<Vec<Do>> {
        self.deeper()?;
        self.blank();
        self.need("{")?;
        let mut v = Vec::new();
        loop {
            self.blank();
            if self.take("}") {
                self.deep -= 1;
                return Ok(v);
            }
            if self.peek().is_none() {
                return self.err("\"}\" is missing at the end");
            }
            self.one(&mut v)?;
        }
    }

    fn all(&mut self) -> Res<Vec<Do>> {
        let mut v = Vec::new();
        loop {
            self.blank();
            if self.peek().is_none() {
                return Ok(v);
            }
            self.one(&mut v)?;
        }
    }

    fn one(&mut self, out: &mut Vec<Do>) -> Res<()> {
        let d = if self.word("fn") {
            let name = self.name()?;
            self.need("(")?;
            let mut args = Vec::new();
            while !self.take(")") {
                args.push(self.name()?);
                if !self.take(",") && !self.is(")") {
                    return self.err("\")\" is missing");
                }
            }
            let body = self.block()?;
            self.funs.insert(name, Rc::new(Fun { args, body }));
            return Ok(());
        } else if self.word("if") {
            return self.condition(out);
        } else if self.word("for") {
            let n = self.name()?;
            if !self.word("in") {
                return self.err("for goes: for i in 0..8 { }");
            }
            let l = self.expr()?;
            Do::For(n, l, self.block()?)
        } else if self.word("while") {
            let c = self.expr()?;
            Do::While(c, self.block()?)
        } else if self.word("break") {
            Do::Break
        } else if self.word("return") {
            let v = if matches!(self.peek(), None | Some(Tok::End)) || self.is("}") { None } else { Some(self.expr()?) };
            Do::Return(v)
        } else if matches!((self.peek(), self.toks.get(self.at + 1)), (Some(Tok::Name(_)), Some((Tok::Op("="), _)))) {
            let n = self.name()?;
            self.at += 1;
            Do::Set(n, self.expr()?)
        } else {
            Do::Tell(self.expr()?)
        };
        out.push(d);
        match self.peek() {
            None | Some(Tok::End) => Ok(()),
            _ if self.is("}") => Ok(()),
            _ => self.err("this doesn't go on like that"),
        }
    }

    fn condition(&mut self, out: &mut Vec<Do>) -> Res<()> {
        self.deeper()?;
        let c = self.expr()?;
        let yes = self.block()?;
        let mut no = Vec::new();
        let back = self.at;
        self.blank();
        if self.word("else") {
            if self.word("if") {
                self.condition(&mut no)?;
            } else {
                no = self.block()?;
            }
        } else {
            self.at = back;
        }
        self.deep -= 1;
        out.push(Do::If(c, yes, no));
        Ok(())
    }

    fn expr(&mut self) -> Res<Node> {
        self.deeper()?;
        let line = self.line();
        let a = self.binary(0)?;
        let n = if self.take("?") {
            let yes = self.expr()?;
            self.need(":")?;
            Node(Ast::If(Box::new(a), Box::new(yes), Box::new(self.expr()?)), line)
        } else if self.take("..") {
            Node(Ast::Call("range".into(), vec![a, self.binary(0)?]), line)
        } else {
            a
        };
        self.deep -= 1;
        Ok(n)
    }

    fn binary(&mut self, level: usize) -> Res<Node> {
        let Some(ops) = LEVELS.get(level) else { return self.unary() };
        let mut a = self.binary(level + 1)?;
        while let Some(Tok::Op(o)) = self.peek().cloned().filter(|t| matches!(t, Tok::Op(o) if ops.contains(o))) {
            let line = self.line();
            self.at += 1;
            a = Node(Ast::Two(o, Box::new(a), Box::new(self.binary(level + 1)?)), line);
            // (a chain leans to one side: it is as deep as it is long)
            self.chain()?;
        }
        Ok(a)
    }

    /// Long chains are fine for reading but every link is a level when they are worked out.
    fn chain(&self) -> Res<()> {
        if self.toks.len() > 8000 { self.err("the script is too long") } else { Ok(()) }
    }

    fn unary(&mut self) -> Res<Node> {
        self.deeper()?;
        let line = self.line();
        let n = if self.take("-") {
            Node(Ast::Neg(Box::new(self.unary()?)), line)
        } else if self.take("!") {
            Node(Ast::Not(Box::new(self.unary()?)), line)
        } else {
            let mut a = self.single()?;
            while self.take("[") {
                let i = self.expr()?;
                self.need("]")?;
                a = Node(Ast::At(Box::new(a), Box::new(i)), line);
            }
            if self.take("^") { Node(Ast::Two("^", Box::new(a), Box::new(self.unary()?)), line) } else { a }
        };
        self.deep -= 1;
        Ok(n)
    }

    fn list(&mut self, end: &str) -> Res<Vec<Node>> {
        let mut v = Vec::new();
        loop {
            self.blank();
            if self.take(end) {
                return Ok(v);
            }
            v.push(self.expr()?);
            self.blank();
            if !self.take(",") && !self.is(end) {
                return self.err(format!("\"{end}\" is missing"));
            }
        }
    }

    fn single(&mut self) -> Res<Node> {
        let line = self.line();
        let Some(t) = self.peek().cloned() else { return self.err("something is missing at the end") };
        self.at += 1;
        Ok(Node(
            match t {
                Tok::Num(v) => Ast::Num(v),
                Tok::Str(s) => Ast::Str(s),
                Tok::Op("(") => {
                    let n = self.expr()?;
                    self.need(")")?;
                    return Ok(n);
                }
                Tok::Op("[") => Ast::List(self.list("]")?),
                Tok::Name(n) if self.take("(") => Ast::Call(n, self.list(")")?),
                Tok::Name(n) => Ast::Name(n),
                _ => {
                    self.at -= 1;
                    return self.err("something is missing here");
                }
            },
            line,
        ))
    }
}

/// How a block ended.
enum Flow {
    On,
    Break,
    Return(Val),
}

struct Run<'a> {
    w: &'a World<'a>,
    vars: Vec<HashMap<String, Val>>,
    funs: HashMap<String, Rc<Fun>>,
    steps: usize,
    items: usize,
    seed: u64,
    made: Made,
    /// Points of the newest note: pitch, pressure, slide, pan.
    lines: [Vec<Point>; 4],
}

const HELP: &str = "note, bend, press, slide, pan, scale, snap, slider, rand, choose, size, range, count, start, pitch, length, vel, print and mathematics";

impl Run<'_> {
    fn step(&mut self, line: usize) -> Res<()> {
        self.steps += 1;
        if self.steps > MAX_STEPS { Err(format!("line {line}: this takes too long (does a loop never end?)")) } else { Ok(()) }
    }

    fn block(&mut self, b: &[Do]) -> Res<Flow> {
        for d in b {
            self.step(0)?;
            match d {
                Do::Set(n, e) => {
                    let v = self.eval(e)?;
                    self.set(n, v);
                }
                Do::Tell(e) => {
                    self.eval(e)?;
                }
                Do::If(c, yes, no) => {
                    let c = self.num(c)? != 0.0;
                    match self.block(if c { yes } else { no })? {
                        Flow::On => {}
                        f => return Ok(f),
                    }
                }
                Do::For(n, l, body) => {
                    let l = match self.eval(l)? {
                        Val::List(l) => l,
                        Val::Num(v) => self.range(0.0, v, l.1)?,
                        Val::None => continue,
                    };
                    for v in l.iter() {
                        self.step(0)?;
                        self.set(n, v.clone());
                        match self.block(body)? {
                            Flow::On => {}
                            Flow::Break => break,
                            f => return Ok(f),
                        }
                    }
                }
                Do::While(c, body) => {
                    while self.num(c)? != 0.0 {
                        self.step(c.1)?;
                        match self.block(body)? {
                            Flow::On => {}
                            Flow::Break => break,
                            f => return Ok(f),
                        }
                    }
                }
                Do::Break => return Ok(Flow::Break),
                Do::Return(e) => return Ok(Flow::Return(e.as_ref().map_or(Ok(Val::None), |e| self.eval(e))?)),
            }
        }
        Ok(Flow::On)
    }

    fn set(&mut self, n: &str, v: Val) {
        if let Some(s) = self.vars.last_mut() {
            s.insert(n.to_string(), v);
        }
    }

    fn list(&mut self, v: Vec<Val>, line: usize) -> Res<Val> {
        self.items += v.len();
        if self.items > MAX_ITEMS {
            return Err(format!("line {line}: the lists are too long"));
        }
        let deep = 1 + v.iter().map(|v| if let Val::List(l) = v { l.deep } else { 0 }).max().unwrap_or(0);
        if deep > MAX_DEEP {
            return Err(format!("line {line}: too many lists inside each other"));
        }
        Ok(Val::List(Rc::new(List { v, deep })))
    }

    fn range(&mut self, a: f64, b: f64, line: usize) -> Res<Rc<List>> {
        let n = (b - a).ceil().max(0.0);
        if !(n < MAX_ITEMS as f64) {
            return Err(format!("line {line}: the range is too long"));
        }
        match self.list((0..n as usize).map(|i| Val::Num(a + i as f64)).collect(), line)? {
            Val::List(l) => Ok(l),
            _ => Ok(Default::default()),
        }
    }

    fn num(&mut self, e: &Node) -> Res<f64> {
        match self.eval(e)? {
            Val::Num(v) => Ok(v),
            Val::List(_) => Err(format!("line {}: a number is wanted, not a list", e.1)),
            Val::None => Err(format!("line {}: a number is wanted, not nothing", e.1)),
        }
    }

    fn eval(&mut self, e: &Node) -> Res<Val> {
        self.step(e.1)?;
        let line = e.1;
        Ok(match &e.0 {
            Ast::Num(v) => Val::Num(*v),
            Ast::Str(_) => return Err(format!("line {line}: text only goes into slider and print")),
            Ast::Name(n) => return self.name(n, line),
            Ast::List(v) => {
                let v = v.iter().map(|x| self.eval(x)).collect::<Res<Vec<_>>>()?;
                return self.list(v, line);
            }
            Ast::Neg(a) => {
                let v = self.eval(a)?;
                return self.each(v, Val::Num(-1.0), line, &|a, b| a * b);
            }
            Ast::Not(a) => Val::Num((self.num(a)? == 0.0) as u8 as f64),
            Ast::If(c, a, b) => return if self.num(c)? != 0.0 { self.eval(a) } else { self.eval(b) },
            Ast::At(l, i) => {
                let l = self.eval(l)?;
                let i = self.num(i)?;
                match l {
                    // (round and round: patterns repeat)
                    Val::List(l) if !l.is_empty() => l[(i.floor() as i64).rem_euclid(l.len() as i64) as usize].clone(),
                    Val::List(_) => Val::None,
                    _ => return Err(format!("line {line}: only a list has places [ ]")),
                }
            }
            Ast::Two("&&", a, b) => Val::Num((self.num(a)? != 0.0 && self.num(b)? != 0.0) as u8 as f64),
            Ast::Two("||", a, b) => Val::Num((self.num(a)? != 0.0 || self.num(b)? != 0.0) as u8 as f64),
            Ast::Two(op, a, b) => {
                let (a, b) = (self.eval(a)?, self.eval(b)?);
                let yes = |b: bool| b as u8 as f64;
                let f: &dyn Fn(f64, f64) -> f64 = match *op {
                    "+" => &|a, b| a + b,
                    "-" => &|a, b| a - b,
                    "*" => &|a, b| a * b,
                    "/" => &|a, b| a / b,
                    "%" => &|a, b| a.rem_euclid(b),
                    "^" => &|a, b| a.powf(b),
                    "<" => &|a, b| yes(a < b),
                    "<=" => &|a, b| yes(a <= b),
                    ">" => &|a, b| yes(a > b),
                    ">=" => &|a, b| yes(a >= b),
                    "==" => &|a, b| yes(a == b),
                    _ => &|a, b| yes(a != b),
                };
                return self.each(a, b, line, f);
            }
            Ast::Call(n, args) => return self.call(n, args, line),
        })
    }

    /// Mathematics goes into lists: `[0, 4, 7] + 60`.
    fn each(&mut self, a: Val, b: Val, line: usize, f: &dyn Fn(f64, f64) -> f64) -> Res<Val> {
        self.step(line)?;
        Ok(match (a, b) {
            (Val::None, _) | (_, Val::None) => Val::None,
            (Val::Num(a), Val::Num(b)) => Val::Num(f(a, b)),
            (Val::List(l), b) => {
                let one = |i: usize| match &b {
                    Val::List(m) => m.get(i).cloned().unwrap_or(Val::None),
                    b => b.clone(),
                };
                let v = l.iter().enumerate().map(|(i, x)| self.each(x.clone(), one(i), line, f)).collect::<Res<Vec<_>>>()?;
                return self.list(v, line);
            }
            (a, Val::List(l)) => {
                let v = l.iter().map(|x| self.each(a.clone(), x.clone(), line, f)).collect::<Res<Vec<_>>>()?;
                return self.list(v, line);
            }
        })
    }

    fn name(&mut self, n: &str, line: usize) -> Res<Val> {
        if let Some(v) = self.vars.last().and_then(|s| s.get(n)).or_else(|| self.vars.first().and_then(|s| s.get(n))) {
            return Ok(v.clone());
        }
        let w = self.w;
        Ok(Val::Num(match n {
            "none" => return Ok(Val::None),
            "pi" => std::f64::consts::PI,
            "clip" => w.len,
            "bar" => w.bar,
            "grid" => w.grid,
            "bpm" => w.bpm,
            "edo" => w.ks.edo as f64,
            "root" => row_pitch(w.ks.root as i32 + 5 * w.ks.edo as i32, w.ks.edo),
            "count" => w.notes.len() as f64,
            _ => return Err(format!("line {line}: there is no {n} (there are {HELP})")),
        }))
    }

    /// 0..1, the same each time a script runs.
    fn random(&mut self) -> f64 {
        self.seed = self.seed.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut x = self.seed;
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((x ^ (x >> 31)) >> 11) as f64 / (1u64 << 53) as f64
    }

    /// The pitch of a step of the scale, 0 being the root in the middle octave.
    fn degree(&self, i: f64) -> f64 {
        let ks = &self.w.ks;
        let steps: Vec<i32> = ks.steps().iter().map(|s| s as i32).collect();
        let n = steps.len().max(1) as i64;
        let k = i.floor() as i64;
        let row = |k: i64| (ks.root as i64 + (5 + k.div_euclid(n)) * ks.edo as i64 + steps.get(k.rem_euclid(n) as usize).copied().unwrap_or(0) as i64) as f64;
        // (between two steps: between their pitches)
        let (a, b) = (row(k), row(k + 1));
        (a + (b - a) * (i - i.floor())) * 12.0 / ks.edo as f64
    }

    fn snap(&self, p: f64) -> f64 {
        let ks = &self.w.ks;
        let row = pitch_row(p, ks.edo).round() as i32;
        row_pitch(if ks.active() { ks.nearest(row) } else { row }, ks.edo)
    }

    /// The newest note is done.
    fn close(&mut self) {
        let lines = std::mem::take(&mut self.lines);
        let Some(n) = self.made.notes.last_mut() else { return };
        for (i, mut l) in lines.into_iter().enumerate().filter(|l| !l.1.is_empty()) {
            l.sort_by(|a, b| a.t.total_cmp(&b.t));
            n.bend = match i {
                0 => bend::with_line(n, l),
                _ => bend::with_curve(n, Ex::ALL[i - 1], l),
            };
        }
    }

    fn call(&mut self, f: &str, args: &[Node], line: usize) -> Res<Val> {
        let bad = |what: &str| Err(format!("line {line}: {what}"));
        if let Some(own) = self.funs.get(f).cloned() {
            if own.args.len() != args.len() {
                return bad(&format!("{f} takes {} values", own.args.len()));
            }
            let vals = args.iter().map(|a| self.eval(a)).collect::<Res<Vec<_>>>()?;
            if self.vars.len() > MAX_CALLS {
                return bad(&format!("{f} calls itself too often"));
            }
            self.vars.push(own.args.iter().cloned().zip(vals).collect());
            let r = self.block(&own.body);
            self.vars.pop();
            return Ok(if let Flow::Return(v) = r? { v } else { Val::None });
        }
        // the ones that take text
        if f == "print" {
            let mut s = String::new();
            for a in args {
                match &a.0 {
                    Ast::Str(t) => s.push_str(t),
                    _ => s.push_str(&show(&self.eval(a)?, 0)),
                }
                s.push(' ');
            }
            if self.made.said.len() < 20 {
                self.made.said.push(s.chars().take(200).collect());
            }
            return Ok(Val::None);
        }
        if f == "slider" {
            let (Some(Node(Ast::Str(name), _)), 4) = (args.first(), args.len()) else { return bad("slider goes: slider(\"Name\", lowest, highest, usual)") };
            let (lo, hi, or) = (self.num(&args[1])?, self.num(&args[2])?, self.num(&args[3])?);
            if !(lo.is_finite() && hi.is_finite() && lo < hi) {
                return bad("the slider's lowest has to be under its highest");
            }
            let v = self.w.sliders.get(name).copied().unwrap_or(or);
            let v = if v.is_finite() { v.clamp(lo, hi) } else { lo };
            if !self.made.sliders.iter().any(|s| s.name == *name) {
                if self.made.sliders.len() >= MAX_SLIDERS {
                    return bad("too many sliders");
                }
                self.made.sliders.push(Slider { name: name.clone(), lo, hi, value: v });
            }
            return Ok(Val::Num(v));
        }
        let vals = args.iter().map(|a| self.eval(a)).collect::<Res<Vec<_>>>()?;
        // of lists and nothing
        match (f, &vals[..]) {
            ("size", [Val::List(l)]) => return Ok(Val::Num(l.len() as f64)),
            ("size", _) => return bad("size takes a list"),
            ("choose", [Val::List(l)]) if !l.is_empty() => {
                let i = (self.random() * l.len() as f64) as usize;
                return Ok(l[i.min(l.len() - 1)].clone());
            }
            ("choose", _) => return bad("choose takes a list"),
            ("join", v) => {
                // (counted before anything is copied)
                let n = v.iter().fold(0usize, |n, v| n.saturating_add(if let Val::List(l) = v { l.len() } else { 1 }));
                if self.items.saturating_add(n) > MAX_ITEMS {
                    return bad("the lists are too long");
                }
                let v = v.iter().flat_map(|v| if let Val::List(l) = v { l.to_vec() } else { vec![v.clone()] }).collect();
                return self.list(v, line);
            }
            ("reverse", [Val::List(l)]) => {
                let v = l.iter().rev().cloned().collect();
                return self.list(v, line);
            }
            ("is", [v]) => return Ok(Val::Num(!matches!(v, Val::None) as u8 as f64)),
            // a chord; and no note
            ("note", [s, Val::List(l), rest @ ..]) => {
                for p in l.iter() {
                    let one: Vec<Val> = [s.clone(), p.clone()].into_iter().chain(rest.iter().cloned()).collect();
                    self.note(&one, line)?;
                }
                return Ok(Val::None);
            }
            ("note", v) => {
                self.note(v, line)?;
                return Ok(Val::None);
            }
            // functions of one number go into lists
            (_, [Val::List(l)]) => {
                let v = l.iter().map(|x| if let Val::Num(x) = x { self.math(f, &[*x], line).map(Val::Num) } else { Ok(x.clone()) }).collect::<Res<Vec<_>>>()?;
                return self.list(v, line);
            }
            ("range", [Val::Num(a), Val::Num(b)]) => return Ok(Val::List(self.range(*a, *b, line)?)),
            _ => {}
        }
        if vals.iter().any(|v| matches!(v, Val::None)) {
            return Ok(Val::None);
        }
        let v = vals.iter().map(|v| if let Val::Num(v) = v { Ok(*v) } else { Err(format!("line {line}: {f} takes numbers")) }).collect::<Res<Vec<f64>>>()?;
        let which = ["bend", "press", "slide", "pan"].iter().position(|x| *x == f);
        if let Some(i) = which {
            let [t, x] = v[..] else { return bad(&format!("{f} takes a time (beats from the note's start) and how much")) };
            let Some(n) = self.made.notes.last() else { return bad(&format!("{f} goes after a note")) };
            if !t.is_finite() || !x.is_finite() || self.lines[i].len() >= bend::MAX_POINTS {
                return bad("that is no place for a point");
            }
            let (lo, hi) = if i == 0 { (-bend::MAX_SEMIS, bend::MAX_SEMIS) } else { Ex::ALL[i - 1].range() };
            let t = t.clamp(0.0, n.len);
            self.lines[i].push(Point { t, semis: (x as f32).clamp(lo, hi), curve: 0.0 });
            return Ok(Val::None);
        }
        self.math(f, &v, line).map(Val::Num)
    }

    fn note(&mut self, v: &[Val], line: usize) -> Res<()> {
        let mut n = [0.0, 60.0, self.w.grid, 100.0];
        if v.len() < 2 || v.len() > 4 {
            return Err(format!("line {line}: note goes: note(start, pitch, length, velocity)"));
        }
        for (to, v) in n.iter_mut().zip(v) {
            match v {
                Val::Num(v) if v.is_finite() => *to = *v,
                Val::None => return Ok(()),
                _ => return Err(format!("line {line}: a note's start, pitch, length and velocity are numbers")),
            }
        }
        let [start, pitch, len, vel] = n;
        // (outside of what there is: no note)
        if !(0.0..=1e5).contains(&start) || !(0.0..=127.5).contains(&pitch) || len <= 0.0 || vel < 0.5 {
            return Ok(());
        }
        if self.made.notes.len() >= MAX_NOTES {
            return Err(format!("line {line}: too many notes"));
        }
        self.close();
        let mut n = Note { start, len: len.clamp(1.0 / 64.0, 1e4), vel: vel.round().clamp(1.0, 127.0) as u8, selected: true, ..Default::default() };
        n.set_pitch(pitch);
        self.made.notes.push(n);
        Ok(())
    }

    fn math(&mut self, f: &str, v: &[f64], line: usize) -> Res<f64> {
        let of = |v: &[f64]| (v[0] as i64 >= 0).then(|| self.w.notes.get(v[0] as usize)).flatten();
        Ok(match (f, v.len()) {
            ("scale", 1) => self.degree(v[0]),
            ("snap", 1) => self.snap(v[0]),
            ("start" | "pitch" | "length" | "vel", 1) => {
                let n = of(v).ok_or_else(|| format!("line {line}: there is no note {} (count says how many there are, the first is 0)", v[0]))?;
                match f {
                    "start" => n.start,
                    "pitch" => n.pitch(),
                    "length" => n.len,
                    _ => n.vel as f64,
                }
            }
            ("rand", 0) => self.random(),
            ("rand", 2) => v[0] + (v[1] - v[0]) * self.random(),
            ("seed", 1) => {
                self.seed = v[0].to_bits();
                0.0
            }
            ("sin", 1) => v[0].sin(),
            ("cos", 1) => v[0].cos(),
            ("tan", 1) => v[0].tan(),
            ("abs", 1) => v[0].abs(),
            ("floor", 1) => v[0].floor(),
            ("ceil", 1) => v[0].ceil(),
            ("round", 1) => v[0].round(),
            ("fract", 1) => v[0] - v[0].floor(),
            ("sqrt", 1) => v[0].sqrt(),
            ("exp", 1) => v[0].exp(),
            ("log", 1) => v[0].ln(),
            ("tri", 1) => 1.0 - 4.0 * ((v[0] + 0.25).rem_euclid(1.0) - 0.5).abs(),
            ("saw", 1) => v[0].rem_euclid(1.0) * 2.0 - 1.0,
            ("square", 1) => if v[0].rem_euclid(1.0) < 0.5 { 1.0 } else { -1.0 },
            ("min", 2..) => v.iter().copied().fold(f64::INFINITY, f64::min),
            ("max", 2..) => v.iter().copied().fold(f64::NEG_INFINITY, f64::max),
            ("clamp", 3) => v[0].max(v[1]).min(v[2]),
            ("mix", 3) => v[0] + (v[1] - v[0]) * v[2],
            // hits spread evenly: euclid(step, hits, steps)
            ("euclid", 3) => ((v[0].floor() * v[1].floor()).rem_euclid(v[2].floor().max(1.0)) < v[1].floor()) as u8 as f64,
            _ => return Err(format!("line {line}: there is no {f} with {} values (there are {HELP})", v.len())),
        })
    }
}

fn show(v: &Val, deep: usize) -> String {
    match v {
        Val::Num(v) => format!("{}", (v * 1000.0).round() / 1000.0),
        Val::None => "none".into(),
        Val::List(_) if deep > 3 => "[…]".into(),
        Val::List(l) => format!("[{}]", l.iter().take(16).map(|v| show(v, deep + 1)).collect::<Vec<_>>().join(", ")),
    }
}

/// Runs with enough stack for the deepest script.
fn apart<T: Send>(f: impl FnOnce() -> T + Send) -> Result<T, String> {
    std::thread::scope(|s| std::thread::Builder::new().stack_size(64 << 20).spawn_scoped(s, f).map_err(|e| e.to_string())?.join().map_err(|_| "the script broke".to_string()))
}

fn run<'a>(w: &'a World, funs: HashMap<String, Rc<Fun>>) -> Run<'a> {
    Run { w, vars: vec![HashMap::new()], funs, steps: 0, items: 0, seed: 1, made: Made::default(), lines: Default::default() }
}

/// The notes a script makes.
pub fn script(text: &str, w: &World) -> Result<Made, String> {
    apart(|| {
        let mut p = Parser::new(text)?;
        let all = p.all()?;
        let mut r = run(w, p.funs);
        r.block(&all)?;
        r.close();
        Ok(r.made)
    })?
}

/// How a formula becomes notes.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Way {
    /// One gliding note for each stretch it goes on; off: a note for each grid step.
    pub glide: bool,
    /// Its values are steps of the scale; off: semitones.
    pub degrees: bool,
}

impl Default for Way {
    fn default() -> Self {
        Self { glide: false, degrees: true }
    }
}

/// The notes of a formula of `x` (beats), `n` (grid steps) and `p` (0..1 over the clip). Its
/// value is a pitch from the root, a list is a chord, `none` is a rest.
pub fn formula(text: &str, way: Way, w: &World) -> Result<Made, String> {
    apart(|| {
        let mut p = Parser::new(text)?;
        // (sliders and lists may be named in lines before it)
        let mut all = p.all()?;
        let Some(Do::Tell(f)) = all.pop() else { return Err("the last line has to be the formula".into()) };
        let mut r = run(w, p.funs);
        r.block(&all)?;
        let root = |w: &World| row_pitch(w.ks.root as i32 + 5 * w.ks.edo as i32, w.ks.edo);
        let len = w.len.clamp(1.0 / 64.0, 4096.0);
        let grid = if w.grid > 0.0 { w.grid } else { 0.25 };
        let dt = if way.glide { 1.0 / 32.0 } else { grid };
        let steps = ((len / dt).ceil() as usize).min(MAX_NOTES);
        // one line for each voice of a chord
        let mut lines: Vec<Vec<(f64, f64)>> = Vec::new();
        let mut done: Vec<Vec<(f64, f64)>> = Vec::new();
        for i in 0..steps + way.glide as usize {
            let x = (i as f64 * dt).min(len);
            for (n, v) in [("x", x), ("n", (x / grid + 1e-9).floor()), ("p", x / len)] {
                r.set(n, Val::Num(v));
            }
            let v = match r.eval(&f)? {
                Val::Num(v) => vec![Some(v)],
                Val::None => vec![],
                Val::List(l) => l.iter().take(32).map(|v| if let Val::Num(v) = v { Some(*v) } else { None }).collect(),
            };
            let pitch = |v: f64| if !way.degrees { root(w) + v } else if way.glide { r.degree(v) } else { r.degree(v.round()) };
            let v: Vec<Option<f64>> = v.into_iter().map(|v| v.map(pitch).filter(|p| (0.0..=127.0).contains(p))).collect();
            if way.glide {
                lines.resize_with(lines.len().max(v.len()), Vec::new);
                for (k, l) in lines.iter_mut().enumerate() {
                    match v.get(k).copied().flatten() {
                        // (a jump is a new note)
                        Some(p) if l.last().is_none_or(|q| (q.1 - p).abs() < 2.5) => l.push((x, p)),
                        now => {
                            let mut old = std::mem::take(l);
                            if let Some(q) = old.last().copied() {
                                old.push((x, q.1));
                                done.push(old);
                            }
                            l.extend(now.map(|p| (x, p)));
                        }
                    }
                }
            } else {
                for p in v.into_iter().flatten() {
                    if r.made.notes.len() >= MAX_NOTES {
                        return Err("too many notes".into());
                    }
                    let mut n = Note { start: x, len: dt.min(len - x).max(1.0 / 64.0), vel: 100, selected: true, ..Default::default() };
                    n.set_pitch(p);
                    // the same pitch goes on
                    match r.made.notes.iter_mut().rev().take(64).find(|o| (o.start + o.len - x).abs() < 1e-6 && (o.pitch() - p).abs() < 1e-6) {
                        Some(o) if !text.contains("repeat") => o.len += n.len,
                        _ => r.made.notes.push(n),
                    }
                }
            }
        }
        for l in done.into_iter().chain(lines).filter(|l| l.len() > 1) {
            let (from, to) = (l[0].0, l[l.len() - 1].0);
            let mut ps: Vec<f64> = l.iter().map(|q| q.1).collect();
            ps.sort_by(f64::total_cmp);
            // written at the row it is around
            let at = row_pitch(pitch_row(ps[ps.len() / 2], w.ks.edo).round() as i32, w.ks.edo);
            let mut n = Note { start: from, len: (to - from).max(1.0 / 64.0), vel: 100, selected: true, ..Default::default() };
            n.set_pitch(at);
            let line: Vec<Point> = l.iter().map(|q| Point { t: q.0 - from, semis: (q.1 - n.pitch()) as f32, curve: 0.0 }).collect();
            if line.iter().any(|q| q.semis.abs() > 0.005) {
                n.bend = bend::with_line(&n, bend::simplify(&line, 2.0));
            }
            r.made.notes.push(n);
        }
        r.made.notes.sort_by(|a, b| a.start.total_cmp(&b.start));
        Ok(r.made)
    })?
}

/// Formulas to start from: name, how it becomes notes (glide, degrees), text.
pub const FORMULAS: [(&str, bool, bool, &str); 10] = [
    ("Wave", false, true, "high = slider(\"Height\", 1, 14, 5)\nhigh * sin(x * pi / 2)"),
    ("Gliding wave", true, false, "high = slider(\"Height\", 0, 12, 4)\nhigh * sin(x * pi / 2)"),
    ("Up and down the scale", false, true, "7 * abs(tri(x / 8))"),
    ("Riff", false, true, "riff = [0, 0, 7, 4, 5, 4, 2, none]\nriff[n]"),
    ("Riff that climbs", false, true, "riff = [0, 2, 4, 2]\nriff[n] + floor(n / 4)"),
    ("Chords", false, true, "roots = [0, 5, 3, 4]\nroots[x / bar] + [0, 2, 4]"),
    ("Rests by a condition", false, true, "euclid(n, slider(\"Hits\", 1, 16, 5), 16) ? n % 5 : none"),
    ("Siren", true, false, "4 * tri(x * slider(\"Speed\", 0.1, 4, 0.5))"),
    ("Falling", true, false, "p < 0.9 ? 12 - 24 * p ^ 2 : none"),
    ("Two voices apart", true, false, "[7 * p, 0 - 5 * p]"),
];

/// Scripts to start from.
pub const SCRIPTS: [(&str, &str); 6] = [
    ("Rhythm in even hits", "# hits spread evenly over the steps\nhits = slider(\"Hits\", 1, 16, 5)\nsteps = slider(\"Steps\", 2, 32, 16)\nfor i in 0..clip / grid {\n    if euclid(i, hits, steps) { note(i * grid, root, grid, i % 4 ? 80 : 110) }\n}"),
    ("Arpeggio of a chord row", "chords = [[0, 2, 4], [5, 7, 9], [3, 5, 7], [4, 6, 8]]\norder = [0, 1, 2, 1]\nfor i in 0..clip / grid {\n    c = chords[i * grid / bar]\n    note(i * grid, scale(c[order[i]]), grid * 0.9)\n}"),
    ("Echoes of the notes", "times = slider(\"Times\", 1, 8, 3)\nlater = slider(\"Later\", 0.125, 2, 0.5)\nfor i in 0..count {\n    for k in 0..times + 1 {\n        note(start(i) + k * later, pitch(i), length(i), vel(i) * 0.7 ^ k)\n    }\n}"),
    ("Walk at random", "seed(slider(\"Seed\", 1, 100, 1))\nat = 0\nfor i in 0..clip / grid {\n    at = clamp(at + choose([-2, -1, -1, 1, 1, 2]), -5, 9)\n    if rand() < 0.8 { note(i * grid, scale(at), grid, rand(70, 110)) }\n}"),
    ("Slide into each note", "from = slider(\"From\", -12, 12, -3)\nfor i in 0..count {\n    note(start(i), pitch(i), length(i), vel(i))\n    bend(0, from)\n    bend(min(0.25, length(i) / 2), 0)\n}"),
    ("Harmony in the scale", "for i in 0..count {\n    note(start(i), pitch(i), length(i), vel(i))\n    note(start(i), snap(pitch(i) + 4), length(i), vel(i) * 0.8)\n}"),
];

/// A formula or script kept by the user.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Saved {
    pub name: String,
    pub text: String,
    /// None: a script.
    #[serde(default)]
    pub way: Option<Way>,
}

fn saved_path() -> std::path::PathBuf {
    super::file::data_dir().join("note_scripts.json")
}

/// The user's own; None when the file is there but can't be read (it must not be written over).
pub fn load_saved() -> Option<Vec<Saved>> {
    match std::fs::read(saved_path()) {
        Ok(b) => serde_json::from_slice(&b).ok(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Some(Vec::new()),
        Err(_) => None,
    }
}

pub fn save_saved(v: &[Saved]) -> Result<(), String> {
    let path = saved_path();
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    std::fs::write(&path, serde_json::to_vec_pretty(v).map_err(|e| e.to_string())?).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::notes::Scale;

    fn with<T>(notes: &[Note], sliders: &[(&str, f64)], f: impl FnOnce(&World) -> T) -> T {
        let s = sliders.iter().map(|s| (s.0.to_string(), s.1)).collect();
        f(&World { notes, len: 4.0, bar: 4.0, grid: 0.25, bpm: 120.0, ks: KeyScale { scale: Scale::Major, ..Default::default() }, sliders: &s })
    }
    fn keys(m: &Made) -> Vec<u8> {
        m.notes.iter().map(|n| n.key).collect()
    }

    #[test]
    fn formulas() {
        let f = |t: &str, glide, degrees| with(&[], &[], |w| formula(t, Way { glide, degrees }, w)).unwrap_or_else(|e| panic!("{t}: {e}"));
        let m = f("[0, 2, 4, none][n]", false, true);
        assert_eq!((keys(&m)[..4].to_vec(), m.notes.len()), (vec![60, 64, 67, 60], 12));
        // a note that goes on is one note; chords
        let m = f("[[0, 4, 7], [5, 9, 12]][x / 2]", false, false);
        assert_eq!(keys(&m), [60, 64, 67, 65, 69, 72]);
        assert_eq!(m.notes[0].len, 2.0);
        // one gliding note
        let m = f("12 * p", true, false);
        assert_eq!(m.notes.len(), 1);
        let at = |t: f64| m.notes[0].pitch() + m.notes[0].bend.as_ref().unwrap().at(t, 0.0);
        assert!((at(1.0) - 63.0).abs() < 0.05 && (at(4.0) - 72.0).abs() < 0.05);
        // broken by a rest and by a jump
        assert_eq!(f("x < 1 || x > 2 ? 0 : none", true, false).notes.len(), 2);
        assert_eq!(f("x < 2 ? 0 : 7", true, false).notes.len(), 2);
        // sliders keep what they were set to
        let m = with(&[], &[("H", 3.0), ("gone", 1.0)], |w| formula("h = slider(\"H\", 0, 12, 7)\nh", Way { glide: false, degrees: false }, w)).unwrap();
        assert_eq!((keys(&m), m.sliders.len(), m.sliders[0].value), (vec![63], 1, 3.0));
    }

    #[test]
    fn scripts() {
        let s = |t: &str| with(&[Note { start: 1.0, len: 0.5, key: 64, vel: 90, ..Default::default() }], &[], |w| script(t, w));
        let m = s("fn up(a, by) { return a + by }\nk = 60\nwhile k < 64 { note(k - 60, up(k, 1), 1)\n k = k + 2 }").unwrap();
        assert_eq!(keys(&m), [61, 63]);
        let m = s("for i in 0..count { note(start(i) + 1, pitch(i) - [0, 12], length(i), vel(i)); bend(0, -2); bend(0.25, 0) }").unwrap();
        assert!(keys(&m) == [64, 52] && m.notes[0].bend.is_none() && m.notes[1].bend.as_ref().unwrap().at(0.0, 0.0) == -2.0);
        assert_eq!(s("print(\"it is\", [1, [2, none]])").unwrap().said, ["it is [1, [2, none]] "]);
        assert_eq!(keys(&s("for i in 0..9 { if i == 2 { break } else if i { note(i, 70) } }").unwrap()), [70]);
        assert_eq!(s("note(0, snap(61.8)); note(1, scale(7)); note(2, scale(-1))").unwrap().notes.iter().map(|n| n.key).collect::<Vec<_>>(), [62, 72, 59]);
        // the same each time
        let r = "for i in 0..8 { note(i, rand(40, 80)) }";
        assert_eq!(s(r).unwrap().notes, s(r).unwrap().notes);
    }

    #[test]
    fn bad_scripts_end() {
        let s = |t: &str| with(&[], &[], |w| script(t, w)).err();
        for (t, why) in [
            ("while 1 { }", "too long"), ("fn f(a) { return f(a) }\nf(1)", "itself"), ("x = 1 +", "missing"), ("\n\nfoo(1)", "line 3"), ("note(1)", "note goes"),
            ("a = [0]\nwhile 1 { a = join(a, a) }", "too long"),
            (&format!("a = 0..400000\nb = join(a{})", ", a".repeat(6000)), "too long"), ("for i in 0..1e9 { }", "\"{\" is missing"), ("for i in 0..1000000000 { }", "too long"), ("if 1 { note(0, 60)", "missing at the end"),
            ("for i in 0..200000 { note(0, 60) }", "too many notes"), ("bend(0, 1)", "after a note"), ("print(pitch(3))", "no note 3"), ("x = \"a", "closing"), ("a = [1, 2] ? 1 : 2", "not a list"),
        ] {
            let e = s(t).unwrap_or_else(|| panic!("{t} went through"));
            assert!(e.contains(why), "{t}: {e}");
        }
        assert!(s(&"(".repeat(5000)).is_some() && s(&"-".repeat(5000)).is_some() && s(&"if 1 { ".repeat(2000)).is_some());
        // long chains don't run out of stack
        let _ = s(&format!("x = 0{}", "+1".repeat(3500)));
        let _ = s(&format!("x = [0]{}", "[0]".repeat(2000)));
        // deep lists: made level by level
        assert!(s("a = [1]\nfor i in 0..100000 { a = [a] }").unwrap().contains("inside each other"));
        assert!(s("a = [1]\nfor i in 0..38 { a = [a, a, a] }\nb = a + 1").unwrap().contains("too"));
        // numbers that are none
        assert!(s("note(0 / 0, 1 / 0, 0 / 0)").is_some() || s("note(0, 0 / 0)").is_some());
        assert!(s("slider(\"a\", 1, 0, 0 / 0)").is_some());
    }

    #[test]
    fn starting_points_work() {
        let old = [Note { start: 0.0, len: 1.0, key: 60, vel: 100, ..Default::default() }];
        for (name, glide, degrees, t) in FORMULAS {
            let m = with(&old, &[], |w| formula(t, Way { glide, degrees }, w)).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(!m.notes.is_empty(), "{name}");
        }
        for (name, t) in SCRIPTS {
            let m = with(&old, &[], |w| script(t, w)).unwrap_or_else(|e| panic!("{name}: {e}"));
            assert!(!m.notes.is_empty(), "{name}");
        }
    }
}
