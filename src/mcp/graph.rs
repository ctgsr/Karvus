//! MCP: the wires inside an Effect Graph (`plugins::builtin::graph`).

use super::tools::*;
use crate::dsp::rt::{LFO_SHAPES, SYNC_CHOICES};
use crate::plugins::builtin::graph::{self, Graph, Kind, ModKind, Port, Source, MACROS};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Map, Value};
use std::collections::HashMap;

pub const HELP: &str = "The wires inside an Effect Graph (add one with add_effect plugin builtin:karvus.graph): effects as nodes from an input to an output, split and mixed as you like, with 8 macros (parameters Macro 1..8 of the device: set_param, automation) and modulators that move the nodes' parameters. ops are done in order, all or none; without ops it shows the graph. Nodes and modulators are named by id, or by the \"as\" given to them in the same call; \"in\" and \"out\" are the ends. ops: {op: add, plugin (as in add_effect) or split: bands | mid_side | left_right, as, between: [from, to] (put it on that wire), x, y}; {op: remove, node, join (default true: what it was wired to is joined up)}; {op: connect, from, to, level (default 1; also changes a wire's level), from_port (splits: Low / Mid / High, Mid / Side, Left / Right), to_port (Key: a compressor's sidechain)}; {op: disconnect, from, to, from_port, to_port}; {op: set, node, on, mix, low, high (Hz, bands), x, y, params: {name: 0..1}}; {op: name_macro, macro: 1..8, name}; {op: modulator, as (new) or modulator (existing), kind: lfo | envelope | follower, and lfo: shape, hz, sync (\"1/8\"), phase; envelope: notes (opened by the track's notes, else by loudness over threshold dB), threshold, attack, decay, sustain, release (ms); follower: attack, release (ms), gain (dB)}; {op: remove_modulator, modulator}; {op: link, macro: 1..8 or modulator, node, param, amount: -1..1 of the parameter's range (0 unlinks)}.";

/// What was named in this call.
type Names = HashMap<String, u32>;

fn node(g: &Graph, names: &Names, v: &Value) -> Result<u32> {
    let id = match (v.as_u64(), v.as_str()) {
        (Some(i), _) => i as u32,
        (_, Some(s)) => match names.get(s) {
            Some(i) => *i,
            None => {
                let mut hits = g.nodes.iter().filter(|n| match n.kind {
                    Kind::In => s.eq_ignore_ascii_case("in"),
                    Kind::Out => s.eq_ignore_ascii_case("out"),
                    _ => n.kind.name().eq_ignore_ascii_case(s),
                });
                match (hits.next(), hits.next()) {
                    (Some(n), None) => n.id,
                    (None, _) => bail!("no node {s}"),
                    _ => bail!("there is more than one {s}: use its id"),
                }
            }
        },
        _ => bail!("which node? (an id, \"in\", \"out\", or a name given with \"as\")"),
    };
    g.node(id).map(|n| n.id).ok_or_else(|| anyhow!("no node {id}"))
}

fn modulator(g: &Graph, names: &Names, v: &Value) -> Result<u32> {
    let id = v.as_u64().map(|i| i as u32).or_else(|| v.as_str().and_then(|s| names.get(s).copied()));
    id.filter(|i| g.mods.iter().any(|m| m.id == *i)).ok_or_else(|| anyhow!("no modulator {v}"))
}

fn macro_at(v: &Value) -> Result<u8> {
    v.as_u64().filter(|m| (1..=MACROS as u64).contains(m)).map(|m| m as u8 - 1).ok_or_else(|| anyhow!("macro is 1 to {MACROS}"))
}

fn port(all: &[&str], v: Option<&Value>, what: &str) -> Result<u8> {
    match v {
        None | Some(Value::Null) => Ok(0),
        Some(v) => v
            .as_u64()
            .map(|i| i as usize)
            .or_else(|| v.as_str().and_then(|s| all.iter().position(|p| p.eq_ignore_ascii_case(s))))
            .filter(|i| *i < all.len())
            .map(|i| i as u8)
            .ok_or_else(|| anyhow!("{what} is one of {all:?}")),
    }
}

fn ends(g: &Graph, names: &Names, o: &Value) -> Result<(Port, Port)> {
    let get = |k: &str| node(g, names, o.get(k).unwrap_or(&Value::Null));
    let (a, b) = (get("from")?, get("to")?);
    let kind = |id| &g.node(id).unwrap().kind;
    Ok(((a, port(kind(a).outs(), o.get("from_port"), "from_port")?), (b, port(kind(b).ins(), o.get("to_port"), "to_port")?)))
}

/// A parameter of an effect node, by index or name.
fn param(f: &graph::Fx, v: &Value) -> Result<u32> {
    let same = |n: &str| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case(n));
    let names: Vec<String> = match &f.builtin {
        Some(sh) => sh.desc.params.iter().map(|p| p.name.to_string()).collect(),
        None => {
            let mut p = f.plugin.lock();
            (0..p.param_count()).map(|i| p.param_info(i).map(|x| x.name).unwrap_or_default()).collect()
        }
    };
    v.as_u64().filter(|i| (*i as usize) < names.len()).map(|i| i as u32).or_else(|| names.iter().position(|n| same(n)).map(|i| i as u32)).ok_or_else(|| anyhow!("{} has no parameter {v}", f.name))
}

fn effect(g: &Graph, id: u32) -> Result<&graph::Fx> {
    match g.node(id).map(|n| &n.kind) {
        Some(Kind::Fx(f)) => Ok(f),
        _ => bail!("only effects have parameters"),
    }
}

/// `k`'s settings with the ones named in `o` changed.
fn mod_kind(k: ModKind, o: &Map<String, Value>) -> Result<ModKind> {
    let mut v = serde_json::to_value(k)?;
    let known = v.as_object_mut().unwrap();
    for (key, x) in o.iter().filter(|(k, _)| !["op", "as", "modulator", "kind"].contains(&k.as_str())) {
        let pick = |all: &[&str]| all.iter().position(|s| x.as_str().is_some_and(|x| s.eq_ignore_ascii_case(x))).map(|i| json!(i)).ok_or_else(|| anyhow!("{key} is one of {all:?}"));
        if !known.contains_key(key) {
            bail!("no setting {key}; there are: {}", known.keys().filter(|k| *k != "kind").cloned().collect::<Vec<_>>().join(", "));
        }
        let x = match key.as_str() {
            "shape" => pick(LFO_SHAPES)?,
            "sync" => pick(SYNC_CHOICES)?,
            _ => x.clone(),
        };
        known.insert(key.clone(), x);
    }
    serde_json::from_value(v).map_err(|e| anyhow!("wrong setting: {e}"))
}

pub fn effect_graph(c: &mut Ctx, a: &Value) -> Result<Value> {
    let id = id_arg(a, "effect")?;
    let slot = device(c.daw, id).ok_or_else(|| anyhow!("no effect {id}"))?;
    let sh = slot.builtin.clone().filter(|s| s.graph().is_some()).ok_or_else(|| anyhow!("{} is no Effect Graph", slot.name))?;
    let mut g = sh.graph().unwrap_or_default();
    let Some(ops) = a.get("ops").filter(|v| !v.is_null()) else { return Ok(show(&g, &sh)) };
    let ops = ops.as_array().ok_or_else(|| anyhow!("ops must be a list"))?;
    let mut names = Names::new();
    // (values of effects that play already: set once everything else is known to be right)
    let mut turn: Vec<(u32, u32, f64)> = Vec::new();
    for (i, o) in ops.iter().enumerate() {
        one(c, &mut g, &sh, &mut names, &mut turn, o).map_err(|e| anyhow!("op {} ({}): {e}; nothing was changed", i + 1, str_arg(o, "op").unwrap_or("?")))?;
    }
    for (n, p, v) in turn {
        g.set_param(n, p, v);
    }
    sh.set_graph(g)?;
    c.daw.snap_dirty = true;
    Ok(show(&sh.graph().unwrap_or_default(), &sh))
}

fn one(c: &mut Ctx, g: &mut Graph, sh: &crate::plugins::builtin::Shared, names: &mut Names, turn: &mut Vec<(u32, u32, f64)>, o: &Value) -> Result<()> {
    let e = |s: String| anyhow!(s);
    let none = Value::Null;
    let get = |k: &str| o.get(k).unwrap_or(&none);
    let num = |k: &str| match o.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_f64().map(|v| Some(v as f32)).ok_or_else(|| anyhow!("{k} is a number")),
    };
    let known = |list: &[&str]| match o.as_object().and_then(|m| m.keys().find(|k| *k != "op" && !list.contains(&k.as_str()))) {
        Some(k) => bail!("there is no {k} here"),
        None => Ok(()),
    };
    match str_arg(o, "op").unwrap_or("") {
        "add" => {
            known(&["plugin", "split", "as", "between", "x", "y"])?;
            let between = match o.get("between").and_then(|v| v.as_array()).map(|v| v.as_slice()) {
                Some([a, b]) => {
                    let (a, b) = (node(g, names, a)?, node(g, names, b)?);
                    let i = g.wires.iter().position(|w| w.from.0 == a && w.to.0 == b).ok_or_else(|| anyhow!("no wire there"))?;
                    Some((i, a, b))
                }
                Some(_) => bail!("between is [from, to]"),
                None => None,
            };
            let kind = match (str_arg(o, "split"), str_arg(o, "plugin")) {
                (Some("bands"), _) => Kind::Bands { low: 200.0, high: 2500.0 },
                (Some("mid_side"), _) => Kind::MidSide,
                (Some("left_right"), _) => Kind::LeftRight,
                (Some(_), _) => bail!("split is bands, mid_side or left_right"),
                (_, Some(p)) => {
                    let r = plugin_of(c.db, p)?;
                    Kind::Fx(graph::load_fx(&r, sh.sample_rate() as f64).map_err(e)?)
                }
                _ => bail!("plugin or split is missing"),
            };
            // between its neighbours, else after what is there
            let place = between.and_then(|(_, a, b)| Some((g.node(a)?.pos, g.node(b)?.pos)));
            let last = g.nodes.iter().filter(|n| !matches!(n.kind, Kind::Out)).map(|n| n.pos.0).fold(0.0, f32::max);
            let pos = place.map_or((last + 40.0, 220.0), |(a, b)| (0.5 * (a.0 + b.0), 0.5 * (a.1 + b.1)));
            let id = g.add(kind, (num("x")?.unwrap_or(pos.0), num("y")?.unwrap_or(pos.1)), between.map(|b| b.0)).map_err(e)?;
            if let Some(n) = str_arg(o, "as") {
                names.insert(n.into(), id);
            }
        }
        "remove" => {
            known(&["node", "join"])?;
            let n = node(g, names, get("node"))?;
            turn.retain(|t| t.0 != n);
            g.remove(n, get("join").as_bool().unwrap_or(true)).map_err(e)?;
        }
        "connect" => {
            known(&["from", "to", "from_port", "to_port", "level"])?;
            let (a, b) = ends(g, names, o)?;
            g.connect(a, b, num("level")?.unwrap_or(1.0)).map_err(e)?;
        }
        "disconnect" => {
            known(&["from", "to", "from_port", "to_port"])?;
            let (a, b) = ends(g, names, o)?;
            let i = g.wires.iter().position(|w| (w.from, w.to) == (a, b)).ok_or_else(|| anyhow!("no wire there"))?;
            g.wires.remove(i);
        }
        "set" => {
            known(&["node", "on", "mix", "low", "high", "x", "y", "params"])?;
            let id = node(g, names, get("node"))?;
            if let Some(p) = o.get("params") {
                let f = effect(g, id)?;
                for (k, v) in p.as_object().ok_or_else(|| anyhow!("params is an object: {{name: 0..1}}"))? {
                    let v = v.as_f64().filter(|v| (0.0..=1.0).contains(v)).ok_or_else(|| anyhow!("{k} is a number from 0 to 1"))?;
                    turn.push((id, param(f, &json!(k))?, v));
                }
            }
            let (on, mix, low, high, x, y) = (get("on").as_bool(), num("mix")?, num("low")?, num("high")?, num("x")?, num("y")?);
            let n = g.node_mut(id).unwrap();
            n.on = on.unwrap_or(n.on);
            n.mix = mix.unwrap_or(n.mix);
            n.pos = (x.unwrap_or(n.pos.0), y.unwrap_or(n.pos.1));
            match &mut n.kind {
                Kind::Bands { low: l, high: h } => (*l, *h) = (low.unwrap_or(*l), high.unwrap_or(*h)),
                _ if low.is_some() || high.is_some() => bail!("low and high are for a split into bands"),
                _ => {}
            }
        }
        "name_macro" => {
            known(&["macro", "name"])?;
            g.names[macro_at(get("macro"))? as usize] = str_arg(o, "name").unwrap_or("").chars().take(24).collect();
        }
        "modulator" => {
            let kind = str_arg(o, "kind");
            let fresh = |k: &str| match k {
                "lfo" => Ok(ModKind::lfo()),
                "envelope" => Ok(ModKind::envelope()),
                "follower" => Ok(ModKind::follower()),
                _ => bail!("kind is lfo, envelope or follower"),
            };
            let m = o.as_object().ok_or_else(|| anyhow!("an op is an object"))?;
            if o.get("modulator").is_some() {
                let id = modulator(g, names, get("modulator"))?;
                let at = g.mods.iter_mut().find(|m| m.id == id).unwrap();
                let from = match kind {
                    Some(k) => fresh(k)?,
                    None => at.kind.clone(),
                };
                // (another kind starts from its own settings, the same kind from what is set)
                let from = if std::mem::discriminant(&from) == std::mem::discriminant(&at.kind) { at.kind.clone() } else { from };
                at.kind = mod_kind(from, m)?;
            } else {
                let id = g.add_mod(mod_kind(fresh(kind.unwrap_or(""))?, m)?).map_err(e)?;
                if let Some(n) = str_arg(o, "as") {
                    names.insert(n.into(), id);
                }
            }
        }
        "remove_modulator" => {
            known(&["modulator"])?;
            let id = modulator(g, names, get("modulator"))?;
            g.remove_mod(id);
        }
        "link" => {
            known(&["macro", "modulator", "node", "param", "amount"])?;
            let source = match (o.get("macro"), o.get("modulator")) {
                (Some(m), None) => Source::Macro(macro_at(m)?),
                (None, Some(m)) => Source::Mod(modulator(g, names, m)?),
                _ => bail!("either macro or modulator"),
            };
            let id = node(g, names, get("node"))?;
            let p = param(effect(g, id)?, get("param"))?;
            let amount = num("amount")?.filter(|a| (-1.0..=1.0).contains(a)).ok_or_else(|| anyhow!("amount is a number from -1 to 1"))?;
            g.link(source, id, p, amount).map_err(e)?;
        }
        _ => bail!("no such op"),
    }
    g.check();
    Ok(())
}

fn show(g: &Graph, sh: &crate::plugins::builtin::Shared) -> Value {
    let nodes: Vec<Value> = g
        .nodes
        .iter()
        .map(|n| {
            let mut v = json!({ "id": n.id, "name": match n.kind { Kind::In => "in", Kind::Out => "out", _ => n.kind.name() }, "x": n.pos.0, "y": n.pos.1 });
            match &n.kind {
                Kind::In | Kind::Out => {}
                Kind::Bands { low, high } => (v["low"], v["high"]) = (json!(low), json!(high)),
                Kind::Fx(f) => {
                    (v["on"], v["mix"]) = (json!(n.on), json!(n.mix));
                    match &f.builtin {
                        Some(s) => v["params"] = s.desc.params.iter().enumerate().map(|(i, p)| (p.name.to_string(), json!({ "value": g.base(n.id, i as u32).unwrap_or(s.norm(i) as f32), "text": s.text(i) }))).collect::<Map<_, _>>().into(),
                        None => v["param_count"] = json!(f.plugin.lock().param_count()),
                    }
                }
                _ => {}
            }
            v
        })
        .collect();
    let kind = |id: u32| g.node(id).map(|n| &n.kind);
    let wires: Vec<Value> = g
        .wires
        .iter()
        .map(|w| {
            let mut v = json!({ "from": w.from.0, "to": w.to.0, "level": w.gain });
            if let Some(p) = kind(w.from.0).and_then(|k| k.outs().get(w.from.1 as usize)).filter(|p| !p.is_empty()) {
                v["from_port"] = json!(p);
            }
            if let Some(p) = kind(w.to.0).and_then(|k| k.ins().get(w.to.1 as usize)).filter(|_| w.to.1 > 0) {
                v["to_port"] = json!(p);
            }
            v
        })
        .collect();
    let mods: Vec<Value> = g
        .mods
        .iter()
        .map(|m| {
            let mut v = serde_json::to_value(m).unwrap_or_default();
            if let ModKind::Lfo { shape, sync, .. } = m.kind {
                (v["shape"], v["sync"]) = (json!(LFO_SHAPES[shape as usize]), json!(SYNC_CHOICES[sync as usize]));
            }
            v
        })
        .collect();
    let links: Vec<Value> = g
        .links
        .iter()
        .map(|l| {
            let name = match kind(l.node) {
                Some(Kind::Fx(f)) => match &f.builtin {
                    Some(s) => s.desc.params.get(l.param as usize).map(|p| p.name.to_string()),
                    None => f.plugin.lock().param_info(l.param as usize).map(|p| p.name),
                },
                _ => None,
            };
            let mut v = json!({ "node": l.node, "param": name, "amount": l.amount });
            match l.source {
                Source::Macro(m) => v["macro"] = json!(m + 1),
                Source::Mod(m) => v["modulator"] = json!(m),
            }
            v
        })
        .collect();
    let macros: Vec<Value> = (0..MACROS).map(|i| json!({ "macro": i + 1, "name": g.names[i], "value": sh.norm(i) })).collect();
    json!({ "nodes": nodes, "wires": wires, "modulators": mods, "links": links, "macros": macros })
}
