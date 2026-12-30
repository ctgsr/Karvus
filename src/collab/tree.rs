//! The song as several people share it: a tree of fields, with lists whose items are known by
//! id. `diff` says what changed as `Op`s, `apply` does them and says how to take them back.
//!
//! Nodes are shared (`Arc`), so a copy of the whole song costs nothing and comparing two
//! copies skips what they have in common.

use anyhow::{bail, Result};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

/// Ids stay below this, so counters made from them can't overflow.
pub const MAX_ID: u64 = 1 << 60;
/// Most values in a song.
const MAX_NODES: usize = 4_000_000;
/// How deep it goes.
const MAX_DEPTH: usize = 60;
/// How deep its JSON goes: what reads it stops at 128, with the message around it.
const MAX_LEVELS: usize = 116;
/// Marks a list in the JSON form.
const LIST: &str = "#";

#[derive(Clone, Debug, PartialEq)]
pub enum Node {
    /// A value nobody looks into: numbers, texts, lists of things without ids.
    Leaf(Value),
    Map(BTreeMap<String, Arc<Node>>),
    /// Things with ids.
    List(BTreeMap<u64, Item>),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// Its place: items are sorted by this, then by id.
    pub at: f64,
    pub node: Arc<Node>,
}

/// One step of a path: a field's name or an item's id.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Key {
    Id(u64),
    Field(String),
}

pub type Path = Vec<Key>;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Op {
    /// Set a field, or add an item (then with its place).
    Put {
        p: Path,
        v: Arc<Node>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<f64>,
    },
    Del { p: Path },
    Move { p: Path, at: f64 },
}

impl Op {
    pub fn path(&self) -> &Path {
        match self {
            Op::Put { p, .. } | Op::Del { p } | Op::Move { p, .. } => p,
        }
    }
}

/// How to take back one op, and what must still be there for that.
#[derive(Clone, Debug)]
pub struct Undo {
    pub op: Op,
    /// The value (None: nothing) and the place my op left.
    left: Option<(Arc<Node>, Option<f64>)>,
}

impl Serialize for Node {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.wire().serialize(s)
    }
}

impl<'de> Deserialize<'de> for Node {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let v = Value::deserialize(d)?;
        Node::from_wire(v, 0, &mut 0).map_err(serde::de::Error::custom)
    }
}

fn is_place(at: f64) -> bool {
    at.is_finite() && at.abs() < 1e15
}

impl Node {
    fn wire(&self) -> Value {
        match self {
            Node::Leaf(v) => v.clone(),
            Node::Map(m) => Value::Object(m.iter().map(|(k, n)| (k.clone(), n.wire())).collect()),
            Node::List(l) => {
                let items = l.iter().map(|(id, i)| Value::Array(vec![(*id).into(), i.at.into(), i.node.wire()])).collect();
                Value::Object(Map::from_iter([(LIST.to_string(), Value::Array(items))]))
            }
        }
    }

    fn from_wire(v: Value, depth: usize, n: &mut usize) -> Result<Node> {
        *n += 1;
        if *n > MAX_NODES || depth > MAX_DEPTH {
            bail!("too big");
        }
        Ok(match v {
            Value::Object(mut m) => match m.remove(LIST) {
                Some(Value::Array(items)) if m.is_empty() => {
                    let mut l = BTreeMap::new();
                    for i in items {
                        let Value::Array(i) = i else { bail!("a bad list") };
                        let Ok([id, at, node]) = <[Value; 3]>::try_from(i) else { bail!("a bad list") };
                        let (Some(id), Some(at)) = (id.as_u64().filter(|i| *i < MAX_ID), at.as_f64().filter(|a| is_place(*a))) else { bail!("a bad place in a list") };
                        if l.insert(id, Item { at, node: Arc::new(Node::from_wire(node, depth + 1, n)?) }).is_some() {
                            bail!("the same id twice");
                        }
                    }
                    Node::List(l)
                }
                Some(_) => bail!("a bad list"),
                None => Node::Map(m.into_iter().map(|(k, v)| Ok((k, Arc::new(Node::from_wire(v, depth + 1, n)?)))).collect::<Result<_>>()?),
            },
            v => {
                *n += count(&v);
                Node::Leaf(v)
            }
        })
    }

    /// From plain JSON: lists of things with different ids become lists by id.
    pub fn from_json(v: Value) -> Node {
        match v {
            Value::Object(m) => Node::Map(m.into_iter().map(|(k, v)| (k, Arc::new(Node::from_json(v)))).collect()),
            Value::Array(a) => {
                let id = |v: &Value| v.as_object().and_then(|o| o.get("id")).and_then(Value::as_u64).filter(|i| *i < MAX_ID);
                let ids: HashSet<u64> = a.iter().filter_map(id).collect();
                if ids.len() != a.len() {
                    return Node::Leaf(Value::Array(a));
                }
                Node::List(
                    a.into_iter()
                        .enumerate()
                        .filter_map(|(i, mut v)| {
                            let k = id(&v)?;
                            v.as_object_mut()?.remove("id");
                            Some((k, Item { at: (i + 1) as f64, node: Arc::new(Node::from_json(v)) }))
                        })
                        .collect(),
                )
            }
            v => Node::Leaf(v),
        }
    }

    pub fn to_json(&self) -> Value {
        match self {
            Node::Leaf(v) => v.clone(),
            Node::Map(m) => Value::Object(m.iter().map(|(k, n)| (k.clone(), n.to_json())).collect()),
            Node::List(l) => Value::Array(
                in_order(l)
                    .into_iter()
                    .map(|(id, i)| {
                        let mut v = i.node.to_json();
                        if let Some(o) = v.as_object_mut() {
                            o.insert("id".into(), id.into());
                        }
                        v
                    })
                    .collect(),
            ),
        }
    }

    pub fn get(&self, k: &Key) -> Option<&Arc<Node>> {
        match (self, k) {
            (Node::Map(m), Key::Field(f)) => m.get(f),
            (Node::List(l), Key::Id(i)) => l.get(i).map(|i| &i.node),
            _ => None,
        }
    }

    pub fn field(&self, f: &str) -> Option<&Arc<Node>> {
        match self {
            Node::Map(m) => m.get(f),
            _ => None,
        }
    }

    /// The list in field `f`.
    pub fn list(&self, f: &str) -> Option<&BTreeMap<u64, Item>> {
        match self.field(f)?.as_ref() {
            Node::List(l) => Some(l),
            _ => None,
        }
    }

    pub fn at(&self, p: &[Key]) -> Option<&Arc<Node>> {
        let (first, rest) = p.split_first()?;
        rest.iter().try_fold(self.get(first)?, |n, k| n.get(k))
    }

    fn place(&self, p: &[Key]) -> Option<f64> {
        let (last, up) = p.split_last()?;
        let up = if up.is_empty() { self } else { self.at(up)? };
        match (up, last) {
            (Node::List(l), Key::Id(i)) => l.get(i).map(|i| i.at),
            _ => None,
        }
    }
}

/// How deep a node goes.
fn depth(n: &Node) -> usize {
    match n {
        Node::Leaf(_) => 0,
        Node::Map(m) => m.values().map(|n| 1 + depth(n)).max().unwrap_or(0),
        Node::List(l) => l.values().map(|i| 1 + depth(&i.node)).max().unwrap_or(0),
    }
}

/// How deep a node's JSON goes (a list is an object around a list of lists).
fn levels(n: &Node) -> usize {
    fn json(v: &Value) -> usize {
        match v {
            Value::Array(a) => 1 + a.iter().map(json).max().unwrap_or(0),
            Value::Object(o) => 1 + o.values().map(json).max().unwrap_or(0),
            _ => 0,
        }
    }
    match n {
        Node::Leaf(v) => json(v),
        Node::Map(m) => 1 + m.values().map(|n| levels(n)).max().unwrap_or(0),
        Node::List(l) => 3 + l.values().map(|i| levels(&i.node)).max().unwrap_or(0),
    }
}

/// Does the song stay as shallow as `Node::from_wire` wants it, with this from someone else?
/// (Many small edits could dig deeper than any one of them may, until nobody could read the
/// song any more.)
pub fn fits(op: &Op) -> bool {
    let above = |p: &Path| p.iter().map(|k| if matches!(k, Key::Id(_)) { 3 } else { 1 }).sum::<usize>();
    op.path().len() <= MAX_DEPTH
        && match op {
            Op::Put { p, v, .. } => p.len() + depth(v) <= MAX_DEPTH && above(p) + levels(v) <= MAX_LEVELS,
            _ => true,
        }
}

fn count(v: &Value) -> usize {
    match v {
        Value::Array(a) => a.iter().map(|v| 1 + count(v)).sum(),
        Value::Object(o) => o.values().map(|v| 1 + count(v)).sum(),
        Value::String(s) => s.len() / 64,
        _ => 0,
    }
}

/// A list's items as they are shown.
pub fn in_order(l: &BTreeMap<u64, Item>) -> Vec<(u64, &Item)> {
    let mut v: Vec<(u64, &Item)> = l.iter().map(|(k, i)| (*k, i)).collect();
    v.sort_by(|a, b| a.1.at.total_cmp(&b.1.at).then(a.0.cmp(&b.0)));
    v
}

/// Same content (a shared node needs no look inside).
pub fn same(a: &Arc<Node>, b: &Arc<Node>) -> bool {
    Arc::ptr_eq(a, b)
        || match (a.as_ref(), b.as_ref()) {
            (Node::Leaf(a), Node::Leaf(b)) => a == b,
            (Node::Map(a), Node::Map(b)) => a.len() == b.len() && a.iter().zip(b).all(|((k, x), (l, y))| k == l && same(x, y)),
            (Node::List(a), Node::List(b)) => a.len() == b.len() && a.iter().zip(b).all(|((k, x), (l, y))| k == l && x.at == y.at && same(&x.node, &y.node)),
            _ => false,
        }
}

/// Give the items of `new` the places they have in `old`, and those that are new or were moved
/// places between them. Nodes that didn't change become those of `old`.
pub fn align(old: &Arc<Node>, new: Arc<Node>) -> Arc<Node> {
    let new = match (old.as_ref(), Arc::unwrap_or_clone(new)) {
        (Node::Map(o), Node::Map(n)) => Node::Map(
            n.into_iter()
                .map(|(k, v)| {
                    let v = match o.get(&k) {
                        Some(x) => align(x, v),
                        None => v,
                    };
                    (k, v)
                })
                .collect(),
        ),
        (Node::List(o), Node::List(n)) => {
            let order: Vec<u64> = in_order(&n).into_iter().map(|(id, _)| id).collect();
            let places = places(&order, &|id| o.get(&id).map(|i| i.at));
            let mut n = n;
            for (id, at) in order.into_iter().zip(places) {
                if let Some(i) = n.get_mut(&id) {
                    i.at = at;
                    if let Some(x) = o.get(&id) {
                        i.node = align(&x.node, i.node.clone());
                    }
                }
            }
            Node::List(n)
        }
        (_, n) => n,
    };
    let new = Arc::new(new);
    if same(old, &new) { old.clone() } else { new }
}

/// Places for `order`: the longest run already in order keeps its places.
fn places(order: &[u64], had: &dyn Fn(u64) -> Option<f64>) -> Vec<f64> {
    let known: Vec<(usize, (f64, u64))> = order.iter().enumerate().filter_map(|(i, id)| Some((i, (had(*id)?, *id)))).collect();
    let less = |a: (f64, u64), b: (f64, u64)| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)).is_lt();
    // longest increasing run: `tails[n]` ends the best one of length n + 1
    let mut tails: Vec<usize> = Vec::new();
    let mut before: Vec<Option<usize>> = vec![None; known.len()];
    for i in 0..known.len() {
        let n = tails.partition_point(|&t| less(known[t].1, known[i].1));
        before[i] = n.checked_sub(1).map(|n| tails[n]);
        if n == tails.len() { tails.push(i) } else { tails[n] = i }
    }
    let mut out: Vec<Option<f64>> = vec![None; order.len()];
    let mut k = tails.last().copied();
    while let Some(i) = k {
        out[known[i].0] = Some(known[i].1.0);
        k = before[i];
    }
    let mut i = 0;
    while i < out.len() {
        if out[i].is_some() {
            i += 1;
            continue;
        }
        let end = (i..out.len()).find(|&j| out[j].is_some()).unwrap_or(out.len());
        let lo = i.checked_sub(1).and_then(|j| out[j]);
        let hi = out.get(end).copied().flatten();
        let n = (end - i + 1) as f64;
        for j in i..end {
            let step = (j - i + 1) as f64;
            out[j] = Some(match (lo, hi) {
                (Some(a), Some(b)) => a + (b - a) * step / n,
                (Some(a), None) => a + step,
                (None, Some(b)) => b - (n - step),
                (None, None) => step,
            });
        }
        i = end;
    }
    let out: Vec<f64> = out.into_iter().flatten().collect();
    let sorted = out.iter().zip(order).zip(out.iter().zip(order).skip(1)).all(|((a, i), (b, j))| less((*a, *i), (*b, *j)));
    if sorted && out.iter().all(|a| is_place(*a)) { out } else { (1..=order.len()).map(|i| i as f64).collect() }
}

/// What makes `new` out of `old` (`new` must have been `align`ed to it).
pub fn diff(old: &Arc<Node>, new: &Arc<Node>) -> Vec<Op> {
    fn go(old: &Arc<Node>, new: &Arc<Node>, p: &mut Path, out: &mut Vec<Op>) {
        if Arc::ptr_eq(old, new) {
            return;
        }
        match (old.as_ref(), new.as_ref()) {
            (Node::Map(o), Node::Map(n)) => {
                for k in o.keys().filter(|k| !n.contains_key(*k)) {
                    out.push(Op::Del { p: with(p, Key::Field(k.clone())) });
                }
                for (k, v) in n {
                    p.push(Key::Field(k.clone()));
                    match o.get(k) {
                        Some(x) => go(x, v, p, out),
                        None => out.push(Op::Put { p: p.clone(), v: v.clone(), at: None }),
                    }
                    p.pop();
                }
            }
            (Node::List(o), Node::List(n)) => {
                for k in o.keys().filter(|k| !n.contains_key(*k)) {
                    out.push(Op::Del { p: with(p, Key::Id(*k)) });
                }
                for (k, i) in n {
                    p.push(Key::Id(*k));
                    match o.get(k) {
                        Some(x) => {
                            if x.at != i.at {
                                out.push(Op::Move { p: p.clone(), at: i.at });
                            }
                            go(&x.node, &i.node, p, out);
                        }
                        None => out.push(Op::Put { p: p.clone(), v: i.node.clone(), at: Some(i.at) }),
                    }
                    p.pop();
                }
            }
            (a, b) => {
                if a != b {
                    out.push(Op::Put { p: p.clone(), v: new.clone(), at: None });
                }
            }
        }
    }
    fn with(p: &Path, k: Key) -> Path {
        p.iter().cloned().chain([k]).collect()
    }
    let mut out = Vec::new();
    go(old, new, &mut Vec::new(), &mut out);
    out
}

/// Do `op`. None: what it is about is gone (someone else deleted it), so nothing happened.
pub fn apply(root: &mut Arc<Node>, op: &Op) -> Option<Undo> {
    let p = op.path();
    let (last, up) = p.split_last()?;
    // look first: a copy is only made of what will change
    let parent = if up.is_empty() { &*root } else { root.at(up)? };
    match (parent.as_ref(), last, op) {
        (Node::Map(_), Key::Field(f), Op::Put { at: None, .. }) if f != LIST => {}
        (Node::Map(m), Key::Field(f), Op::Del { .. }) if m.contains_key(f) => {}
        (Node::List(l), Key::Id(i), Op::Put { at, .. }) if *i < MAX_ID && (l.contains_key(i) || at.is_some()) && at.is_none_or(is_place) => {}
        (Node::List(l), Key::Id(i), Op::Del { .. }) if l.contains_key(i) => {}
        (Node::List(l), Key::Id(i), Op::Move { at, .. }) if l.contains_key(i) && is_place(*at) => {}
        _ => return None,
    }
    let old = root.at(p).cloned();
    let old_at = root.place(p);
    let mut n = Arc::make_mut(root);
    for k in up {
        n = Arc::make_mut(match (n, k) {
            (Node::Map(m), Key::Field(f)) => m.get_mut(f)?,
            (Node::List(l), Key::Id(i)) => &mut l.get_mut(i)?.node,
            _ => return None,
        });
    }
    match (n, last, op) {
        (Node::Map(m), Key::Field(f), Op::Put { v, .. }) => {
            m.insert(f.clone(), v.clone());
        }
        (Node::Map(m), Key::Field(f), Op::Del { .. }) => {
            m.remove(f);
        }
        (Node::List(l), Key::Id(i), Op::Put { v, at, .. }) => {
            l.insert(*i, Item { at: at.or(old_at)?, node: v.clone() });
        }
        (Node::List(l), Key::Id(i), Op::Del { .. }) => {
            l.remove(i);
        }
        (Node::List(l), Key::Id(i), Op::Move { at, .. }) => l.get_mut(i)?.at = *at,
        _ => return None,
    }
    let back = match (op, old) {
        (Op::Move { .. }, _) => Op::Move { p: p.clone(), at: old_at? },
        (_, Some(v)) => Op::Put { p: p.clone(), v, at: old_at },
        (_, None) => Op::Del { p: p.clone() },
    };
    Some(Undo { op: back, left: root.at(p).cloned().map(|n| (n, root.place(p))) })
}

/// The ops that take `steps` back, without those whose place someone else has changed since.
pub fn undo(root: &Arc<Node>, steps: &[Undo]) -> Vec<Op> {
    let mut now = root.clone();
    let mut out = Vec::new();
    for u in steps.iter().rev() {
        let p = u.op.path();
        let here = now.at(p);
        let mine = match (&u.left, here) {
            (None, None) => true,
            // (a move is undone even if the thing itself has changed)
            (Some((_, at)), Some(_)) if matches!(u.op, Op::Move { .. }) => now.place(p) == *at,
            (Some((v, _)), Some(h)) => same(v, h),
            _ => false,
        };
        if mine && apply(&mut now, &u.op).is_some() {
            out.push(u.op.clone());
        }
    }
    out
}

/// The same for everyone who has the same song.
pub fn hash(root: &Node) -> [u8; 32] {
    use sha2::Digest;
    sha2::Sha256::digest(serde_json::to_vec(root).unwrap_or_default()).into()
}

/// Things without ids in `new`, given ids from the most similar ones in `old` (both in order),
/// else from `fresh`. `near` says how far apart two are.
pub fn match_ids(old: &[(u64, Value)], new: &[Value], near: &dyn Fn(&Value, &Value) -> f64, fresh: &mut dyn FnMut() -> u64) -> Vec<u64> {
    let mut out: Vec<Option<u64>> = vec![None; new.len()];
    let mut used = vec![false; old.len()];
    // what is the same and where it was, then what is just the same
    for (i, v) in new.iter().enumerate() {
        if old.get(i).is_some_and(|(_, o)| o == v) {
            out[i] = Some(old[i].0);
            used[i] = true;
        }
    }
    let mut by: HashMap<String, Vec<usize>> = HashMap::new();
    for (j, (_, v)) in old.iter().enumerate().rev().filter(|(j, _)| !used[*j]) {
        by.entry(v.to_string()).or_default().push(j);
    }
    if !by.is_empty() {
        for (i, v) in new.iter().enumerate() {
            if out[i].is_none() {
                if let Some(j) = by.get_mut(&v.to_string()).and_then(Vec::pop) {
                    out[i] = Some(old[j].0);
                    used[j] = true;
                }
            }
        }
    }
    let left: Vec<usize> = (0..new.len()).filter(|i| out[*i].is_none()).collect();
    let gone: Vec<usize> = (0..old.len()).filter(|j| !used[*j]).collect();
    if left.len() == gone.len() {
        // as many as before: changed, in the same order
        left.iter().zip(&gone).for_each(|(i, j)| out[*i] = Some(old[*j].0));
    } else if left.len().saturating_mul(gone.len()) <= 250_000 {
        let mut pairs: Vec<(f64, usize, usize)> = left.iter().flat_map(|i| gone.iter().map(move |j| (*i, *j))).map(|(i, j)| (near(&old[j].1, &new[i]), i, j)).filter(|p| p.0.is_finite()).collect();
        pairs.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, i, j) in pairs {
            if out[i].is_none() && !used[j] {
                out[i] = Some(old[j].0);
                used[j] = true;
            }
        }
    }
    out.into_iter().map(|o| o.unwrap_or_else(&mut *fresh)).collect()
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use serde_json::json;

    pub fn tree(v: Value) -> Arc<Node> {
        Arc::new(Node::from_json(v))
    }

    /// Small, repeatable random numbers.
    pub struct Rng(pub u64);
    impl Rng {
        pub fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n.max(1) as u64) as usize
        }
    }

    #[test]
    fn json_and_back() {
        let v = json!({"bpm": 128.0, "none": null, "tracks": [{"id": 3, "clips": []}, {"id": 1, "clips": [{"id": 9, "gain": 0.1f32}]}], "points": [[1, 2.5]], "same": [{"id": 0}, {"id": 0}]});
        let t = tree(v.clone());
        assert_eq!(t.to_json(), v);
        let wire = serde_json::to_string(&t).unwrap();
        let back: Node = serde_json::from_str(&wire).unwrap();
        assert_eq!(back, *t);
        assert_eq!(hash(&back), hash(&t));
    }

    #[test]
    fn only_what_changed() {
        let a = tree(json!({"x": 1, "l": [{"id": 1, "v": 1}, {"id": 2, "v": 2}, {"id": 3, "v": 3}]}));
        let b = align(&a, tree(json!({"x": 1, "l": [{"id": 3, "v": 3}, {"id": 1, "v": 5}, {"id": 4, "v": 4}, {"id": 2, "v": 2}]})));
        let ops = diff(&a, &b);
        assert_eq!(ops.len(), 3, "{ops:?}");
        let mut c = a.clone();
        ops.iter().for_each(|o| assert!(apply(&mut c, o).is_some()));
        assert!(same(&b, &c));
        assert!(Arc::ptr_eq(&a, &align(&a, tree(a.to_json()))));
    }

    #[test]
    fn places_never_run_out() {
        let mut a = tree(json!({"l": [{"id": 1}, {"id": 2}]}));
        for i in 3..400u64 {
            let mut v = a.to_json();
            v["l"].as_array_mut().unwrap().insert(1, json!({"id": i}));
            let b = align(&a, tree(v.clone()));
            assert_eq!(b.to_json(), v);
            diff(&a, &b).iter().for_each(|o| assert!(apply(&mut a, o).is_some()));
            assert_eq!(a.to_json(), v);
        }
    }

    #[test]
    fn undo_leaves_what_others_did() {
        let mut t = tree(json!({"a": 1, "b": 1, "l": [{"id": 1, "v": 1}]}));
        let put = |f: &str, v: i32| Op::Put { p: vec![Key::Field(f.into())], v: Arc::new(Node::Leaf(v.into())), at: None };
        let mine: Vec<Undo> = [put("a", 2), put("b", 2), Op::Del { p: vec![Key::Field("l".into()), Key::Id(1)] }].iter().filter_map(|o| apply(&mut t, o)).collect();
        apply(&mut t, &put("b", 3));
        for o in undo(&t, &mine) {
            apply(&mut t, &o);
        }
        assert_eq!(t.to_json(), json!({"a": 1, "b": 3, "l": [{"id": 1, "v": 1}]}));
    }

    #[test]
    fn bad_trees_are_refused() {
        for s in [r##"{"#": 1}"##, r##"{"#": [], "x": 1}"##, r##"{"#": [[1, 1.0, 0], [1, 2.0, 0]]}"##, r##"{"#": [[1, null, 0]]}"##, r##"{"#": [[9999999999999999999, 1.0, 0]]}"##] {
            assert!(serde_json::from_str::<Node>(s).is_err(), "{s}");
        }
        let deep = "{\"a\":".repeat(100) + "1" + &"}".repeat(100);
        assert!(serde_json::from_str::<Node>(&deep).is_err());
        let mut t = tree(json!({"l": [{"id": 1}]}));
        let l = |k: Key| vec![Key::Field("l".into()), k];
        for op in [Op::Move { p: l(Key::Id(1)), at: f64::NAN }, Op::Put { p: l(Key::Id(2)), v: tree(json!(1)), at: None }, Op::Put { p: l(Key::Field("x".into())), v: tree(json!(1)), at: None }, Op::Del { p: vec![] }] {
            assert!(apply(&mut t, &op).is_none(), "{op:?}");
        }
    }

    /// Many edits, each of them fine, can't make a song that nobody can read any more.
    #[test]
    fn what_fits_can_be_read() {
        let mut t = tree(json!({}));
        let mut p = Path::new();
        for i in 0..200u64 {
            let k = if i % 2 == 0 { Key::Field("a".into()) } else { Key::Id(1) };
            let v = if i % 2 == 0 { Node::List(BTreeMap::new()) } else { Node::Map(BTreeMap::new()) };
            p.push(k);
            let at = (i % 2 == 1).then_some(1.0);
            for v in [v, Node::Leaf((0..40).fold(json!(1), |v, _| json!([v])))] {
                let op = Op::Put { p: p.clone(), v: Arc::new(v), at };
                if !fits(&op) {
                    continue;
                }
                let mut with = t.clone();
                if apply(&mut with, &op).is_none() {
                    continue;
                }
                let m = super::super::proto::ToGuest::Welcome { you: 1, range: 1, title: String::new(), seq: 1, song: with.clone(), chat: Vec::new(), max_file: 1, last: 0 };
                let r = serde_json::from_slice::<super::super::proto::ToGuest>(&serde_json::to_vec(&m).unwrap());
                assert!(r.is_ok(), "{} steps down: {:?}", p.len(), r.err());
                if !matches!(op, Op::Put { ref v, .. } if matches!(**v, Node::Leaf(_))) {
                    t = with;
                }
            }
        }
    }

    #[test]
    fn notes_keep_their_ids() {
        let n = |s: f64, k: u32| json!({"start": s, "key": k});
        let old = vec![(1, n(0.0, 60)), (2, n(1.0, 62)), (3, n(2.0, 64))];
        let near = |a: &Value, b: &Value| (a["start"].as_f64().unwrap() - b["start"].as_f64().unwrap()).abs() + (a["key"].as_f64().unwrap() - b["key"].as_f64().unwrap()).abs();
        let mut next = 100;
        let mut fresh = || { next += 1; next };
        assert_eq!(match_ids(&old, &[n(0.0, 60), n(1.0, 63), n(2.0, 64)], &near, &mut fresh), [1, 2, 3]);
        assert_eq!(match_ids(&old, &[n(1.0, 62), n(2.0, 64)], &near, &mut fresh), [2, 3]);
        assert_eq!(match_ids(&old, &[n(0.0, 60), n(9.0, 30), n(1.0, 62), n(2.0, 65)], &near, &mut fresh), [1, 101, 2, 3]);
    }
}
