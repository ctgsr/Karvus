//! A small, lenient reader of Turtle, the text LV2 plugins describe themselves in: enough of
//! the language for what bundles ship, and never an endless loop or a crash on a broken file
//! (whatever was read before the mistake is kept).

use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Term {
    /// Files of the bundle are `file:` + their path.
    Iri(String),
    /// Text and its data type (empty: plain text).
    Lit(String, String),
    /// A nameless thing, `[ … ]`.
    Node(u32),
}

impl Term {
    pub fn iri(&self) -> Option<&str> {
        match self {
            Term::Iri(s) => Some(s),
            _ => None,
        }
    }
    pub fn text(&self) -> Option<&str> {
        match self {
            Term::Lit(s, _) => Some(s),
            _ => None,
        }
    }
    pub fn num(&self) -> Option<f32> {
        match self.text()?.trim() {
            "true" => Some(1.0),
            "false" => Some(0.0),
            t => t.parse().ok(),
        }
    }
}

/// Everything said about each thing, in order.
#[derive(Default)]
pub struct Graph {
    pub about: HashMap<Term, Vec<(String, Term)>>,
    nodes: u32,
}

const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
pub const TYPE: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
/// Nesting of `[ ]` and `( )`.
const DEEPEST: usize = 64;

impl Graph {
    pub fn all<'a>(&'a self, s: &Term, p: &'a str) -> impl Iterator<Item = &'a Term> + 'a {
        self.about.get(s).into_iter().flatten().filter(move |x| x.0 == p).map(|x| &x.1)
    }
    pub fn get(&self, s: &Term, p: &str) -> Option<&Term> {
        self.about.get(s)?.iter().find(|x| x.0 == p).map(|x| &x.1)
    }
    pub fn is(&self, s: &Term, class: &str) -> bool {
        self.all(s, TYPE).any(|t| t.iri() == Some(class))
    }
    pub fn has(&self, s: &Term, p: &str, o: &str) -> bool {
        self.about.get(s).is_some_and(|v| v.iter().any(|x| x.0 == p && x.1.iri() == Some(o)))
    }

    /// Add what `src` says. `dir` (with a `/` at its end) and `file` give relative names.
    pub fn read(&mut self, src: &str, dir: &str, file: &str) -> Result<(), String> {
        let mut p = Parser { s: src.as_bytes(), src, at: 0, prefixes: HashMap::new(), base: format!("file:{dir}"), doc: format!("file:{dir}{file}"), g: self, names: HashMap::new() };
        p.document()
    }
    fn node(&mut self) -> Term {
        self.nodes += 1;
        Term::Node(self.nodes)
    }
    fn add(&mut self, s: &Term, p: String, o: Term) {
        match self.about.get_mut(s) {
            Some(v) => v.push((p, o)),
            None => {
                self.about.insert(s.clone(), vec![(p, o)]);
            }
        }
    }
}

struct Parser<'a> {
    s: &'a [u8],
    src: &'a str,
    at: usize,
    prefixes: HashMap<String, String>,
    base: String,
    doc: String,
    g: &'a mut Graph,
    /// `_:name`
    names: HashMap<String, Term>,
}

type R<T> = Result<T, String>;

impl Parser<'_> {
    fn err<T>(&self, what: &str) -> R<T> {
        let line = self.s[..self.at.min(self.s.len())].iter().filter(|c| **c == b'\n').count() + 1;
        Err(format!("line {line}: {what}"))
    }
    fn peek(&mut self) -> u8 {
        while let Some(&c) = self.s.get(self.at) {
            if c == b'#' {
                while self.s.get(self.at).is_some_and(|c| *c != b'\n') {
                    self.at += 1;
                }
            } else if c.is_ascii_whitespace() {
                self.at += 1;
            } else {
                return c;
            }
        }
        0
    }
    fn eat(&mut self, c: u8) -> bool {
        let hit = self.peek() == c && self.at < self.s.len();
        self.at += hit as usize;
        hit
    }
    /// The characters up to a delimiter.
    fn word(&mut self) -> &str {
        let from = self.at;
        while let Some(&c) = self.s.get(self.at) {
            let dot_ends = c == b'.' && self.s.get(self.at + 1).is_none_or(|n| !(n.is_ascii_alphanumeric() || matches!(n, b'_' | b'-' | b'%' | b':') || *n >= 0x80));
            if c.is_ascii_whitespace() || matches!(c, b';' | b',' | b'[' | b']' | b'(' | b')' | b'<' | b'"' | b'\'' | b'#' | b'^' | b'@') || dot_ends {
                break;
            }
            self.at += if c == b'\\' { 2 } else { 1 };
        }
        self.at = self.at.min(self.s.len());
        while !self.src.is_char_boundary(self.at) {
            self.at += 1;
        }
        &self.src[from..self.at]
    }

    fn document(&mut self) -> R<()> {
        while self.peek() != 0 {
            if self.s[self.at] == b'@' {
                self.at += 1;
                let w = self.word().to_string();
                self.directive(&w)?;
                self.eat(b'.');
                continue;
            }
            let rest = &self.s[self.at..];
            if rest.len() > 7 && (rest[..6].eq_ignore_ascii_case(b"prefix") && rest[6].is_ascii_whitespace() || rest[..4].eq_ignore_ascii_case(b"base") && rest[4].is_ascii_whitespace()) {
                let w = self.word().to_lowercase();
                self.directive(&w)?;
                continue;
            }
            let s = self.term(0)?;
            if self.peek() != b'.' {
                self.about(&s, 0)?;
            }
            if !self.eat(b'.') {
                return self.err("a full stop is missing");
            }
        }
        Ok(())
    }

    fn directive(&mut self, w: &str) -> R<()> {
        self.peek();
        match w {
            "prefix" => {
                let name = self.word().trim_end_matches(':').to_string();
                self.peek();
                let to = self.iri()?;
                self.prefixes.insert(name, to);
                Ok(())
            }
            "base" => {
                self.base = self.iri()?;
                Ok(())
            }
            _ => self.err("an unknown directive"),
        }
    }

    /// `<…>`
    fn iri(&mut self) -> R<String> {
        if !self.eat(b'<') {
            return self.err("a <name> is missing");
        }
        let from = self.at;
        while self.s.get(self.at).is_some_and(|c| *c != b'>' && *c != b'\n') {
            self.at += 1;
        }
        let t = self.src.get(from..self.at).unwrap_or("").to_string();
        if self.s.get(self.at) != Some(&b'>') {
            return self.err("a <name> isn't closed");
        }
        self.at += 1;
        let scheme = t.find(':').is_some_and(|i| i > 0 && t[..i].bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.')));
        Ok(if let Some(p) = t.strip_prefix("file://") {
            format!("file:{}", decode(p))
        } else if scheme {
            t
        } else if t.is_empty() {
            self.doc.clone()
        } else if t.starts_with('#') {
            format!("{}{t}", self.doc)
        } else {
            format!("{}{}", self.base, decode(&t))
        })
    }

    /// predicate object, object ; predicate …
    fn about(&mut self, s: &Term, depth: usize) -> R<()> {
        loop {
            while self.eat(b';') {}
            if matches!(self.peek(), b'.' | b']' | 0) {
                return Ok(());
            }
            let p = match self.term(depth)? {
                Term::Iri(p) => p,
                _ => return self.err("a property has no name"),
            };
            loop {
                let o = self.term(depth)?;
                self.g.add(s, p.clone(), o);
                if !self.eat(b',') {
                    break;
                }
            }
            if self.peek() != b';' {
                return Ok(());
            }
        }
    }

    fn term(&mut self, depth: usize) -> R<Term> {
        if depth > DEEPEST {
            return self.err("nested too deeply");
        }
        match self.peek() {
            0 => self.err("the file ends early"),
            b'<' => Ok(Term::Iri(self.iri()?)),
            b'[' => {
                self.at += 1;
                let n = self.g.node();
                self.about(&n, depth + 1)?;
                if !self.eat(b']') {
                    return self.err("a ] is missing");
                }
                Ok(n)
            }
            b'(' => {
                self.at += 1;
                let mut items = Vec::new();
                while !self.eat(b')') {
                    items.push(self.term(depth + 1)?);
                }
                let mut next = Term::Iri(format!("{RDF}nil"));
                for i in items.into_iter().rev() {
                    let n = self.g.node();
                    self.g.add(&n, format!("{RDF}first"), i);
                    self.g.add(&n, format!("{RDF}rest"), next);
                    next = n;
                }
                Ok(next)
            }
            q @ (b'"' | b'\'') => {
                let t = self.string(q)?;
                let mut kind = String::new();
                if self.s.get(self.at) == Some(&b'@') {
                    self.at += 1;
                    self.word();
                } else if self.s[self.at..].starts_with(b"^^") {
                    self.at += 2;
                    if let Term::Iri(k) = self.term(depth + 1)? {
                        kind = k;
                    }
                }
                Ok(Term::Lit(t, kind))
            }
            _ => {
                let from = self.at;
                let w = self.word().to_string();
                if w.is_empty() {
                    self.at = from;
                    return self.err("an unexpected character");
                }
                Ok(match w.as_str() {
                    "a" => Term::Iri(TYPE.into()),
                    "true" | "false" => Term::Lit(w, "http://www.w3.org/2001/XMLSchema#boolean".into()),
                    _ if w.as_bytes()[0].is_ascii_digit() || matches!(w.as_bytes()[0], b'+' | b'-' | b'.') => {
                        let kind = if w.contains(['e', 'E']) { "double" } else if w.contains('.') { "decimal" } else { "integer" };
                        // ("1." at the end of a statement reads as 1 and a full stop)
                        Term::Lit(w, format!("http://www.w3.org/2001/XMLSchema#{kind}"))
                    }
                    _ => match w.split_once(':') {
                        Some(("_", n)) => {
                            if let Some(t) = self.names.get(n) {
                                t.clone()
                            } else {
                                let t = self.g.node();
                                self.names.insert(n.to_string(), t.clone());
                                t
                            }
                        }
                        Some((p, n)) => match self.prefixes.get(p) {
                            Some(to) => Term::Iri(format!("{to}{}", n.replace('\\', ""))),
                            None => return self.err(&format!("the prefix {p}: is unknown")),
                        },
                        None => return self.err(&format!("'{w}' makes no sense here")),
                    },
                })
            }
        }
    }

    fn string(&mut self, q: u8) -> R<String> {
        let long = self.s[self.at..].starts_with(&[q, q, q]);
        self.at += if long { 3 } else { 1 };
        let mut out: Vec<u8> = Vec::new();
        loop {
            let Some(&c) = self.s.get(self.at) else { return self.err("a text isn't closed") };
            if c == q && (!long || self.s[self.at..].starts_with(&[q, q, q])) {
                self.at += if long { 3 } else { 1 };
                return Ok(String::from_utf8_lossy(&out).into_owned());
            }
            self.at += 1;
            if c != b'\\' {
                out.push(c);
                continue;
            }
            let e = self.s.get(self.at).copied().unwrap_or(0);
            self.at += 1;
            match e {
                b'n' => out.push(b'\n'),
                b't' => out.push(b'\t'),
                b'r' => out.push(b'\r'),
                b'u' | b'U' => {
                    let n = if e == b'u' { 4 } else { 8 };
                    let hex = self.src.get(self.at..self.at + n).and_then(|h| u32::from_str_radix(h, 16).ok()).and_then(char::from_u32);
                    if let Some(c) = hex {
                        out.extend(c.to_string().bytes());
                        self.at += n;
                    }
                }
                0 => {}
                c => out.push(c),
            }
        }
    }
}

/// `%20` and the like.
fn decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match (b[i], s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())) {
            (b'%', Some(v)) => {
                out.push(v);
                i += 3;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_what_bundles_say() {
        let src = r##"@prefix lv2: <http://lv2plug.in/ns/lv2core#> . # a comment
@prefix : <http://x/> .
PREFIX doap: <http://usefulinc.com/ns/doap#>
<http://x/p#a> a lv2:Plugin , lv2:ReverbPlugin ;
  lv2:binary <my%20plug.so> ;
  doap:name "Say \"hi\" \u00e9"@en ; ;
  lv2:port [ lv2:index 0 ; lv2:default -1.5e1 ; lv2:symbol 'in' ; lv2:minimum .5 ] , [ lv2:index 1; lv2:x "3"^^lv2:int ] ;
  :list ( 1 2 ) ; :long """two
"lines" """ ; :flag true .
:b.c :d 5.
_:n :is _:n .
"##;
        let mut g = Graph::default();
        g.read(src, "/dir/", "m.ttl").unwrap();
        let p = Term::Iri("http://x/p#a".into());
        let lv2 = |s: &str| format!("http://lv2plug.in/ns/lv2core#{s}");
        assert!(g.is(&p, &lv2("ReverbPlugin")));
        assert_eq!(g.get(&p, &lv2("binary")).unwrap().iri(), Some("file:/dir/my plug.so"));
        assert_eq!(g.get(&p, "http://usefulinc.com/ns/doap#name").unwrap().text(), Some("Say \"hi\" é"));
        let ports: Vec<Term> = g.all(&p, &lv2("port")).cloned().collect();
        assert_eq!(ports.len(), 2);
        assert_eq!((g.get(&ports[0], &lv2("default")).unwrap().num(), g.get(&ports[0], &lv2("minimum")).unwrap().num()), (Some(-15.0), Some(0.5)));
        assert_eq!(g.get(&ports[1], &lv2("x")).unwrap(), &Term::Lit("3".into(), lv2("int")));
        assert_eq!(g.get(&p, "http://x/long").unwrap().text(), Some("two\n\"lines\" "));
        assert_eq!(g.get(&p, "http://x/flag").unwrap().num(), Some(1.0));
        assert_eq!(g.get(&Term::Iri("http://x/b.c".into()), "http://x/d").unwrap().num(), Some(5.0));
    }

    /// Any prefix of a file, and any mess, ends without a panic.
    #[test]
    fn broken_files_end() {
        let src = "@prefix a: <b> . <é> a:b [ a:c ( \"x\\u12\" 'y' ) ; a:d \"\"\"z\"\"\"^^a:t ] , 1. ; a:e _:q .";
        for i in 0..src.len() {
            let _ = Graph::default().read(&String::from_utf8_lossy(&src.as_bytes()[..i]), "/", "x");
        }
        assert!(Graph::default().read(&"[ a ".repeat(100_000), "/", "x").is_err());
        assert!(Graph::default().read("<a> <b> \\", "/", "x").is_err());
    }
}
