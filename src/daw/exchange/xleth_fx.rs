//! The effects of an XLETH project: its own ones as Karvus devices that do the same job, others'
//! plugins with their state.

use super::xleth::{int, list, num, word, yes, Song};
use super::*;
use serde_json::Value;

const MAX_NODES: usize = 256;

/// An effect as Karvus's devices, one after another.
#[derive(Default)]
struct Dev {
    chain: Vec<(&'static str, Vec<(String, f32)>)>,
    /// Settings that matter and have no counterpart.
    without: Vec<&'static str>,
    /// Another design: it comes near, no more.
    rough: bool,
    /// It listens to a sidechain if one is sent.
    keyed: bool,
}

/// The settings of one of its effects.
struct Set(HashMap<String, f64>);

impl Set {
    fn get(&self, id: &str, or: f64) -> f64 {
        self.0.get(id).copied().unwrap_or(or)
    }
    fn on(&self, id: &str, or: bool) -> bool {
        self.get(id, or as u8 as f64) > 0.5
    }
    fn at(&self, id: &str, or: usize) -> usize {
        self.get(id, or as f64).round().clamp(0.0, 1000.0) as usize
    }
}

pub(super) fn build(b: &mut Builder, s: &Song) {
    let mut rough = std::collections::BTreeSet::new();
    let mut by_instance: HashMap<String, (u64, u64)> = HashMap::new();
    if let Some(all) = s.j.get("effectChains").and_then(Value::as_object) {
        for (k, c) in all {
            let Some(&t) = k.parse::<i64>().ok().and_then(|k| s.ids.get(&k)) else { continue };
            let (fx, names) = chain(b, c, &mut rough);
            by_instance.extend(names.into_iter().map(|(n, f)| (n, (t, f))));
            if let Some(tr) = b.d.project.track_mut(t) {
                tr.fx = fx;
            }
        }
    }
    if let Some(c) = s.j.get("masterEffectChain") {
        b.d.project.master_fx = chain(b, c, &mut rough).0;
    }
    for t in &s.tracks {
        let Some(&id) = int(t, "id").and_then(|i| s.ids.get(&i)) else { continue };
        // the width of a track comes after its effects
        let width = num(t, "stereoSpread", 1.0).clamp(0.0, 2.0);
        if (width - 1.0).abs() > 1e-3 {
            if let Some(f) = b.device("karvus.utility", &[("Width".into(), width as f32)]) {
                if let Some(tr) = b.d.project.track_mut(id) {
                    tr.fx.push(f);
                }
            }
        }
    }
    for t in &s.tracks {
        let Some(&me) = int(t, "id").and_then(|i| s.ids.get(&i)) else { continue };
        for r in list(t, "sidechainRoutes").iter().take(64).filter(|r| yes(r, "enabled")) {
            sidechain(b, s, me, r, &by_instance);
        }
    }
    // (the marks of the ones that listen to nothing but themselves)
    let p = &mut b.d.project;
    for f in p.tracks.iter_mut().flat_map(|t| &mut t.fx).chain(&mut p.master_fx) {
        if f.sidechain == Some(f.id) {
            f.sidechain = None;
        }
    }
    if !rough.is_empty() {
        let l: Vec<&str> = rough.into_iter().collect();
        b.warn(format!("these effects only come near the original: {}", l.join(", ")));
    }
}

/// Let `from` drive the effects a route names (all that listen, if it names none).
fn sidechain(b: &mut Builder, s: &Song, from: u64, r: &Value, by: &HashMap<String, (u64, u64)>) {
    let Some(&to) = int(r, "targetTrackId").and_then(|i| s.ids.get(&i)).filter(|t| **t != from) else { return };
    let one = word(r, "targetEffectInstanceId");
    let one = if one.is_empty() { None } else { by.get(one).filter(|x| x.0 == to).map(|x| x.1) };
    let mut any = false;
    if let Some(t) = b.d.project.track_mut(to) {
        for f in t.fx.iter_mut().filter(|f| one.is_none_or(|o| o == f.id)) {
            // (the ones that are told to listen to themselves were marked while reading)
            let deaf = f.sidechain == Some(f.id);
            if !deaf && f.plugin.lock().takes_sidechain() {
                f.sidechain = Some(from);
                any = true;
            }
        }
    }
    if !any {
        b.lost("a sidechain");
    }
    if yes(r, "preFader") || (num(r, "gain", 1.0) - 1.0).abs() > 0.01 {
        b.lost("the level of a sidechain");
    }
}

/// The nodes of a chain from its input to its output.
fn order<'a>(b: &mut Builder, c: &'a Value) -> Vec<&'a Value> {
    let nodes: HashMap<i64, &Value> = list(c, "nodes").iter().take(MAX_NODES).filter_map(|n| Some((int(n, "nodeId")?, n))).collect();
    let wires: Vec<(i64, i64)> = list(c, "connections").iter().take(4 * MAX_NODES).filter(|w| !yes(w, "muted")).filter_map(|w| Some((int(w, "source")?, int(w, "dest")?))).collect();
    let (mut out, mut todo, mut seen) = (Vec::new(), std::collections::VecDeque::from([1i64]), std::collections::HashSet::new());
    let mut forks = false;
    // a node comes once all that lead into it have (or nothing else is left)
    while let Some(at) = todo.iter().position(|n| wires.iter().all(|w| w.1 != *n || seen.contains(&w.0))).or((!todo.is_empty()).then_some(0)) {
        let Some(n) = todo.remove(at) else { break };
        if !seen.insert(n) {
            continue;
        }
        if let Some(x) = nodes.get(&n) {
            out.push(*x);
        }
        let next: Vec<i64> = wires.iter().filter(|w| w.0 == n).map(|w| w.1).collect();
        forks |= next.len() > 1;
        todo.extend(next.into_iter().filter(|x| !seen.contains(x)));
    }
    if forks {
        b.lost("side by side effects (they are one after another now)");
    }
    out
}

/// Read a chain: its effects, and which of them each original one became.
fn chain(b: &mut Builder, c: &Value, rough: &mut std::collections::BTreeSet<&'static str>) -> (Vec<PluginSlot>, Vec<(String, u64)>) {
    let (mut out, mut names) = (Vec::new(), Vec::new());
    for n in order(b, c) {
        let kind = word(n, "pluginId");
        let off = yes(n, "bypassed");
        let xml = state_xml(word(n, "state"));
        let doc = xml.as_deref().and_then(|x| parse(x).ok());
        let first = out.len();
        let about = word(n, "pluginDescription");
        if about.is_empty() {
            let set = Set(doc.as_ref().map(params).unwrap_or_default());
            let Some((label, dev)) = device(kind, &set, doc.as_ref()) else {
                b.lost(format!("the effect {}", kind.chars().filter(|c| !c.is_control()).take(40).collect::<String>()));
                continue;
            };
            if dev.rough {
                rough.insert(label);
            }
            for w in &dev.without {
                b.lost(format!("{w} of {label}"));
            }
            for (id, set) in &dev.chain {
                let set: Vec<(String, f32)> = set.iter().map(|(k, v)| (k.clone(), clamped(id, k, *v))).collect();
                if let Some(mut f) = b.device(id, &set) {
                    if !dev.keyed {
                        f.sidechain = Some(f.id);
                    }
                    out.push(f);
                }
            }
        } else {
            let name = parse(about).ok().and_then(|d| d.root_element().attribute("name").map(str::to_string)).unwrap_or_default();
            let state = doc.as_ref().and_then(vst3_state);
            if let Some(f) = b.plugin(&Want { format: Format::Vst3, id: String::new(), name }, state.as_ref()) {
                out.push(f);
            }
        }
        for f in &mut out[first..] {
            f.enabled = !off;
        }
        if let Some(f) = out.get(first) {
            names.push((word(n, "effectInstanceId").to_string(), f.id));
        }
    }
    (out, names)
}

fn clamped(id: &str, param: &str, v: f32) -> f32 {
    match builtin::find(id).and_then(|d| d.params.iter().find(|p| p.name == param)) {
        Some(p) if v.is_finite() => v.clamp(p.min.min(p.max), p.max.max(p.min)),
        Some(p) => p.default,
        None => v,
    }
}

/// The XML in a saved state: base64 of a tag, its length and the text.
fn state_xml(s: &str) -> Option<String> {
    use base64::Engine;
    if s.is_empty() || s.len() as u64 > 2 * MAX_STATE {
        return None;
    }
    let d = base64::engine::general_purpose::STANDARD.decode(s.trim()).ok()?;
    let len = u32::from_le_bytes(d.get(4..8)?.try_into().ok()?) as usize;
    (d.starts_with(b"VC2!")).then_some(())?;
    let t = &d[8..];
    let t = &t[..len.min(t.len())];
    Some(String::from_utf8_lossy(t).trim_end_matches('\0').to_string())
}

fn params(d: &roxmltree::Document) -> HashMap<String, f64> {
    let one = |n: roxmltree::Node| Some((n.attribute("id")?.to_string(), n.attribute("value")?.parse::<f64>().ok().filter(|v| v.is_finite())?));
    d.descendants().filter(|n| n.has_tag_name("PARAM")).take(4096).filter_map(one).collect()
}

/// A VST3 plugin's state as its host saved it.
fn vst3_state(d: &roxmltree::Document) -> Option<State> {
    let part = |tag: &str| d.descendants().find(|n| n.has_tag_name(tag)).and_then(|n| n.text()).and_then(blob);
    Some(State::Vst3(part("IComponent")?, part("IEditController").unwrap_or_default()))
}

/// JUCE's own base64: the size in bytes, a dot, then six bits a letter, the lowest first.
fn blob(s: &str) -> Option<Vec<u8>> {
    let (n, body) = s.trim().split_once('.')?;
    let n: usize = n.parse().ok()?;
    if n as u64 > MAX_STATE || n > body.len() {
        return None;
    }
    let mut out = vec![0u8; n];
    let mut bit = 0usize;
    for c in body.bytes().filter(|c| !c.is_ascii_whitespace()) {
        let v = match c {
            b'.' => 0,
            b'A'..=b'Z' => c - b'A' + 1,
            b'a'..=b'z' => c - b'a' + 27,
            b'0'..=b'9' => c - b'0' + 53,
            b'+' => 63,
            _ => return None,
        };
        for k in 0..6 {
            if let Some(o) = out.get_mut((bit + k) / 8) {
                *o |= (v >> k & 1) << ((bit + k) % 8);
            }
        }
        bit += 6;
    }
    Some(out)
}

/// Beats of its synced delay times, as Karvus's choice of them.
fn division(i: usize) -> (f32, bool) {
    // 1/1, 1/2, 1/2 dotted, 1/4, 1/4 dotted, 1/4 triplet, 1/8, 1/8 dotted, 1/8 triplet, 1/16, 1/16 dotted, 1/16 triplet
    match i {
        0 => (6.0, true),
        1 => (5.0, true),
        3 => (4.0, true),
        6 => (3.0, true),
        7 => (10.0, true),
        8 => (12.0, true),
        9 => (2.0, true),
        10 => (9.0, true),
        11 => (11.0, true),
        2 | 4 | 5 => (0.0, false),
        _ => (4.0, true),
    }
}
/// Beats of the times that aren't in Karvus's list.
fn other_beats(i: usize) -> f64 {
    match i {
        2 => 3.0,
        4 => 1.5,
        _ => 2.0 / 3.0,
    }
}

fn to(name: &str, v: f64) -> (String, f32) {
    (name.to_string(), v as f32)
}

/// One of its own effects: what it is called, and what does its job here.
fn device(kind: &str, s: &Set, doc: Option<&roxmltree::Document>) -> Option<(&'static str, Dev)> {
    let mut d = Dev::default();
    let mix = s.get("mix", 100.0);
    let near = |d: &mut Dev| d.rough = true;
    let label = match kind {
        "xletheq" => {
            let bands = doc.and_then(|x| x.descendants().find_map(|n| n.attribute("bandCount")?.parse::<usize>().ok())).unwrap_or(8).min(64);
            eq(&mut d, bands, s);
            "the EQ"
        }
        "xlethfilter" => {
            filter(&mut d, s);
            "the filter"
        }
        "compressor" => {
            let gain = s.get("makeup", 0.0);
            let wet = if s.on("mix_linked", true) { mix } else { s.get("wet", 100.0) };
            d.keyed = s.on("sc_external", false);
            d.chain.push(("karvus.compressor", vec![to("Threshold", s.get("threshold", -18.0)), to("Ratio", s.get("ratio", 4.0)), to("Knee", s.get("knee", 6.0)), to("Attack", s.get("attack", 10.0)), to("Release", s.get("release", 100.0)), to("Makeup", gain), to("Mix", wet), to("Detector", if s.at("detect_mode", 0) == 1 { 1.0 } else { 0.0 })]));
            "the compressor"
        }
        "limiter" => {
            d.chain.push(("karvus.limiter", vec![to("Input", s.get("gain", 0.0)), to("Ceiling", s.get("ceiling", 0.0)), to("Release", s.get("release", 100.0))]));
            "the limiter"
        }
        "glue" => {
            d.chain.push(("karvus.glue", vec![to("Threshold", s.get("threshold", -12.0)), to("Makeup", s.get("makeup", 0.0)), to("Ratio", s.get("ratio", 0.0)), to("Attack", s.get("attack", 3.0)), to("Release", [0.0, 1.0, 3.0, 4.0, 5.0][s.at("release", 4).min(4)])]));
            d.keyed = true;
            "the glue compressor"
        }
        "opto" => {
            d.chain.push(("karvus.opto", vec![to("Peak reduction", s.get("peak_reduction", 16.0) * 2.5), to("Gain", s.get("gain", 0.0)), to("Mode", s.get("mode", 0.0))]));
            (d.keyed, d.rough) = (true, true);
            "the opto compressor"
        }
        "fet" => {
            d.chain.push(("karvus.fet", vec![to("Input", s.get("input", 18.0)), to("Output", s.get("output", -12.0)), to("Attack", s.get("attack", 3.0)), to("Release", s.get("release", 5.0)), to("Ratio", s.get("ratio", 0.0))]));
            (d.keyed, d.rough) = (true, true);
            "the FET compressor"
        }
        "varimu" => {
            d.chain.push(("karvus.varimu", vec![to("Gain", s.get("output", 0.0))]));
            (d.keyed, d.rough) = (true, true);
            "the variable-mu compressor"
        }
        "overdone" => {
            let v = |k: &str, or| s.get(k, or);
            d.chain.push(("karvus.ott", vec![to("Depth", v("depth", 100.0)), to("Time", v("time", 100.0)), to("Low split", v("xover_low", 90.0)), to("High split", v("xover_high", 2500.0)), to("Low gain", v("gain_low", 0.0)), to("Mid gain", v("gain_mid", 0.0)), to("High gain", v("gain_high", 0.0)), to("Input", v("inputGain", 0.0)), to("Output", v("outputGain", 0.0))]));
            "the upward and downward compressor"
        }
        "gloss" | "apex" => {
            // a maximiser in three bands: their gains, then a limiter
            let share = s.get("bandmix", 100.0) / 100.0;
            let band = |k: &str| {
                // on, without its dynamics, silent, left alone
                let own = match s.at(&format!("{k}_state"), 0) {
                    2 => -24.0,
                    3 => 0.0,
                    _ => s.get(&format!("{k}_pre"), 0.0) + s.get(&format!("{k}_post"), 0.0),
                };
                (own + s.get("ms_pre", 0.0) + s.get("ms_post", 0.0)) * share
            };
            d.chain.push(("karvus.ott", vec![to("Depth", 0.0), to("Low split", s.get("split_lo", 200.0)), to("High split", s.get("split_hi", 3000.0)), to("Low gain", band("lo")), to("Mid gain", band("md")), to("High gain", band("hi"))]));
            d.chain.push(("karvus.limiter", vec![to("Ceiling", 0.0), to("Release", s.get("md_rel", 80.0))]));
            near(&mut d);
            "the multiband maximiser"
        }
        "transientproc" => {
            // -100..100 % around the middle
            let half = |k: &str| 80.0 + s.get(k, 0.0) * 0.8 * mix / 100.0;
            d.chain.push(("karvus.strike", vec![to("Attack", half("attack")), to("Release", half("sustain"))]));
            near(&mut d);
            "the transient shaper"
        }
        "distortion" => {
            let mode = s.at("mode", 0);
            if mode == 4 {
                let down = s.get("downsample", 1.0).max(1.0);
                d.chain.push(("karvus.crush", vec![to("Bits", s.get("bits", 16.0)), to("Rate", 48_000.0 / down), to("Drive", s.get("drive", 0.0)), to("Mix", mix)]));
            } else {
                // (curve, dB into it, dB out of it, off centre): its curves have trims of their own
                let (kind, into, out, bias) = match mode {
                    0 => (0.0, -6.5, 0.8, 0.0),
                    1 => (0.0, 0.7, 0.7, 0.0),
                    2 => (1.0, 5.5, -1.1, 0.0),
                    3 => (0.0, -0.7, 0.3, 1.0),
                    5 => (1.0, 1.9, -1.7, 0.0),
                    _ => (2.0, -1.4, -1.3, 0.0),
                };
                d.chain.push(("karvus.distortion", vec![to("Type", kind), to("Drive", s.get("drive", 0.0) + into), to("Bias", bias), to("Tone", s.get("tone", 20_000.0)), to("Output", out), to("Mix", mix)]));
            }
            near(&mut d);
            "the distortion"
        }
        "waveshaper" => {
            d.chain.push(("karvus.distortion", vec![to("Type", 0.0), to("Drive", s.get("pregain", 0.0)), to("Tone", 20_000.0), to("Output", s.get("postgain", 0.0)), to("Mix", mix)]));
            d.without.push("the drawn curve");
            "the waveshaper"
        }
        "amp" => {
            let ten = |k: &str, or: f64| s.get(k, or).clamp(0.0, 100.0) / if s.get(k, or) > 10.0 { 10.0 } else { 1.0 };
            d.chain.push(("karvus.amp", vec![to("Gain", ten("drive", 5.0)), to("Bass", ten("bass", 5.0)), to("Middle", ten("mid", 5.0)), to("Treble", ten("treble", 5.0)), to("Presence", ten("presence", 5.0))]));
            near(&mut d);
            "the amp"
        }
        "uniflange" => {
            let p = |k: &str, or: f64, max: f64| s.get(k, or) / 100.0 * max;
            d.chain.push(("karvus.swarm", vec![to("Order", s.get("order", 4.0)), to("Depth", p("depth", 50.0, 1024.0)), to("Speed", p("speed", 50.0, 1024.0)), to("Delay", p("delay", 6.0, 128.0)), to("Spread", p("spread", 100.0, 128.0)), to("Cross", p("cross", 0.0, 128.0)), to("Dry", p("dry", 100.0, 128.0)), to("Wet", p("wet", 50.0, 128.0))]));
            "the stacked flanger"
        }
        "chorus" => {
            d.chain.push(("karvus.chorus", vec![to("Mode", if s.get("voices", 1.0) > 2.0 { 1.0 } else { 0.0 }), to("Rate", s.get("rate", 0.8)), to("Amount", s.get("depth", 40.0)), to("Feedback", s.get("feedback", 0.0)), to("Width", s.get("width", 100.0)), to("Mix", mix)]));
            near(&mut d);
            "the chorus"
        }
        "flanger" => {
            d.chain.push(("karvus.flanger", vec![to("Rate", s.get("rate", 0.2)), to("Delay", s.get("delay", 2.5)), to("Depth", s.get("depth", 50.0)), to("Feedback", s.get("feedback", 0.0)), to("Stereo", s.get("width", 50.0) * 1.8), to("Mix", mix)]));
            near(&mut d);
            "the flanger"
        }
        "phaser" => {
            let (lo, hi) = (s.get("freq_low", 200.0).max(20.0), s.get("freq_high", 4000.0).max(20.0));
            let stages = [0.0, 0.0, 1.0, 2.0, 3.0, 3.0, 4.0][s.at("stages", 2).min(6)];
            d.chain.push(("karvus.phaser", vec![to("Stages", stages), to("Rate", s.get("rate", 0.4)), to("Center", (lo * hi).sqrt()), to("Depth", s.get("depth", 70.0)), to("Feedback", s.get("feedback", 0.0)), to("Stereo", s.get("width", 50.0) * 1.8), to("Mix", mix * 0.5)]));
            near(&mut d);
            "the phaser"
        }
        "phanjer" => {
            let all = s.get("global_mix", 100.0) / 100.0;
            let (lo, hi) = (s.get("p_freq_min", 200.0).max(20.0), s.get("p_freq_max", 4000.0).max(20.0));
            if s.get("f_mix", 0.0) > 0.0 {
                d.chain.push(("karvus.flanger", vec![to("Rate", s.get("f_rate", 0.2)), to("Delay", s.get("f_delay_min", 1.0)), to("Depth", s.get("f_depth", 50.0)), to("Feedback", s.get("f_feedback", 0.0)), to("Mix", s.get("f_mix", 50.0) * all)]));
            }
            if s.get("p_mix", 0.0) > 0.0 {
                d.chain.push(("karvus.phaser", vec![to("Rate", s.get("p_rate", 0.4)), to("Center", (lo * hi).sqrt()), to("Depth", s.get("p_depth", 50.0)), to("Feedback", s.get("p_feedback", 0.0)), to("Mix", s.get("p_mix", 50.0) * all)]));
            }
            near(&mut d);
            "the phaser and flanger"
        }
        "delay" => {
            let mode = s.at("stereo_mode", 0);
            let mut set = vec![to("Feedback", s.get("feedback", 30.0)), to("Mode", if mode == 2 { 1.0 } else { 0.0 }), to("Low cut", s.get("filter_lo", 20.0)), to("High cut", s.get("filter_hi", 20_000.0)), to("Ducking", s.get("duck_amount", 0.0)), to("Width", s.get("stereo_width", 100.0)), to("Mix", mix)];
            if s.get("mod_depth", 0.0) > 0.0 {
                set.extend([to("Tape", 1.0), to("Wow rate", s.get("mod_rate", 0.5)), to("Wow depth", s.get("mod_depth", 0.0))]);
            }
            let (l, r) = (s.at("sync_div_l", 3), s.at("sync_div_r", 3));
            let sync = s.on("sync", false);
            let (choice, listed) = division(l);
            // (a time without a name here is in ms, at the tempo it has now: `Time` is filled in by `beats`)
            set.extend(if sync && listed { [to("Sync", choice as f64), to("Time", 500.0)] } else { [to("Sync", 0.0), to("Time", if sync { -other_beats(l) } else { s.get("time_l", 375.0) })] });
            if mode == 1 && if sync { l != r } else { (s.get("time_l", 0.0) - s.get("time_r", 0.0)).abs() > 1.0 } {
                d.without.push("the time of the right side");
            }
            d.chain.push(("karvus.delay", set));
            "the delay"
        }
        "reverb" => {
            d.chain.push(("karvus.reverb", vec![to("Decay", s.get("decay", 2.0)), to("Pre-delay", s.get("predelay", 20.0)), to("Size", 0.4 + s.get("size", 50.0) * 0.012), to("Damping", 18_000.0 * (500.0f64 / 18_000.0).powf(s.get("damping", 50.0) / 100.0)), to("Mod rate", s.get("mod_rate", 0.5)), to("Mod depth", s.get("mod_depth", 30.0)), to("Early", s.get("er_level", 40.0)), to("Low cut", s.get("locut", 20.0)), to("High cut", s.get("hicut", 16_000.0)), to("Mix", mix)]));
            near(&mut d);
            "the reverb"
        }
        "smartbalance" => {
            let much = s.get("amount", 60.0) * (1.0 - s.get("preserve", 50.0) / 100.0) * mix / 100.0;
            d.chain.push(("karvus.tonal_balancer", vec![to("Amount", much), to("Speed", s.get("response", 150.0) / 100.0), to("Output", s.get("output", 0.0))]));
            near(&mut d);
            "the tonal balancer"
        }
        "fedda" => {
            d.chain.push(("karvus.widener", vec![to("Width", 100.0), to("Spread", s.get("width", 50.0) * 0.5), to("Spread time", s.get("size", 8.0)), to("Bass mono", s.get("low_bypass", 150.0))]));
            near(&mut d);
            "the stereo maker"
        }
        "szkrezh" => {
            d.chain.push(("karvus.reverse_echo", vec![to("Mix", mix)]));
            near(&mut d);
            "the reverse echo"
        }
        "pitchshifter" => {
            d.chain.push(("karvus.pitch", vec![to("Semitones", s.get("semitones", 0.0)), to("Fine", s.get("cents", 0.0)), to("Mix", mix)]));
            "the pitch shifter"
        }
        _ => return None,
    };
    Some((label, d))
}

/// Eight bands are one of our EQs; more of them another.
fn eq(d: &mut Dev, bands: usize, s: &Set) {
    let mut sets: Vec<Vec<(String, f32)>> = Vec::new();
    let mut n = 0;
    for i in 0..bands {
        let v = |k: &str, or: f64| s.get(&format!("b{i}_{k}"), or);
        if !s.0.contains_key(&format!("b{i}_freq")) || v("enabled", 1.0) < 0.5 {
            continue;
        }
        let kind = match v("type", 0.0).round() as i64 {
            0 => 0.0,
            1 => 1.0,
            2 => 2.0,
            3 => 4.0,
            4 => 3.0,
            5 => 5.0,
            _ => {
                d.without.push("a tilt band");
                continue;
            }
        };
        if v("channel", 0.0) != 0.0 {
            d.without.push("a band for one side only");
        }
        if v("mode", 0.0) != 0.0 {
            d.without.push("the movement of a dynamic band");
        }
        let slope = [0.0, 0.0, 1.0, 1.0, 2.0, 3.0][(v("slope", 1.0).clamp(0.0, 5.0)) as usize];
        band(&mut sets, &mut n, kind, v("freq", 1000.0), v("gain", 0.0), v("q", 0.707), slope);
    }
    d.chain.extend(sets.into_iter().map(|x| ("karvus.eq", x)));
}

fn band(sets: &mut Vec<Vec<(String, f32)>>, n: &mut usize, kind: f64, freq: f64, gain: f64, q: f64, slope: f64) {
    let k = *n % 8 + 1;
    if k == 1 {
        sets.push(Vec::new());
    }
    *n += 1;
    if let Some(l) = sets.last_mut() {
        l.extend([to(&format!("{k} On"), 1.0), to(&format!("{k} Type"), kind), to(&format!("{k} Freq"), freq), to(&format!("{k} Gain"), gain), to(&format!("{k} Q"), q), to(&format!("{k} Slope"), slope)]);
    }
}

/// Filters in a row, as bands of an EQ.
fn filter(d: &mut Dev, s: &Set) {
    let (mut sets, mut n) = (Vec::new(), 0);
    for i in 0..8 {
        let v = |k: &str, or: f64| s.get(&format!("s{i}_{k}"), or);
        if !s.0.contains_key(&format!("s{i}_cutoff")) || v("enabled", 0.0) < 0.5 {
            continue;
        }
        let kind = match v("type", 0.0).round() as i64 {
            0 | 9..=13 => 4.0,
            1 | 15 => 3.0,
            2 | 14 => 6.0,
            3 => 5.0,
            5 => 0.0,
            6 => 1.0,
            7 => 2.0,
            _ => {
                d.without.push("a comb, all-pass or morphing stage");
                continue;
            }
        };
        let deep = matches!(v("type", 0.0).round() as i64, 9 | 10 | 12);
        let slope = if deep { 1.0 } else { [0.0, 0.0, 1.0, 3.0][(v("slope", 1.0).clamp(0.0, 3.0)) as usize] };
        if v("lfo_on", 0.0) > 0.5 || v("env_on", 0.0) > 0.5 || v("dyn_depth", 0.0) != 0.0 {
            d.without.push("the movement");
        }
        if v("drive", 0.0) > 0.5 {
            d.without.push("the drive");
        }
        band(&mut sets, &mut n, kind, v("cutoff", 1000.0), v("gain", 0.0), v("q", 0.707), slope);
    }
    d.chain.extend(sets.into_iter().map(|x| ("karvus.eq", x)));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn states_unpack() {
        // three bytes are four letters, the lowest bits first
        assert_eq!(blob("3.B..A").unwrap(), [2, 0, 4]);
        assert_eq!(blob("0.").unwrap(), Vec::<u8>::new());
        for bad in ["", "9", "99999999999999999999.A", "5.A", "1.!!"] {
            assert_eq!(blob(bad), None, "{bad}");
        }
        assert_eq!(state_xml("VkMyIQ=="), None);
        assert_eq!(state_xml("not base64"), None);
    }

    /// Every device and parameter named here exists, and wild settings stay in range.
    #[test]
    fn effects_name_real_parameters() {
        let all = ["xletheq", "xlethfilter", "compressor", "limiter", "glue", "opto", "fet", "varimu", "overdone", "gloss", "apex", "transientproc", "distortion", "waveshaper", "amp", "uniflange", "chorus", "flanger", "phaser", "phanjer", "delay", "reverb", "smartbalance", "fedda", "szkrezh", "pitchshifter"];
        for kind in all {
            for wild in [None, Some(1e9), Some(-1e9), Some(4.0)] {
                let ids = ["b0_freq", "b9_freq", "b0_type", "s0_cutoff", "s0_enabled", "f_mix", "p_mix", "mode", "sync", "sync_div_l", "stages", "release", "mix", "drive"];
                let s = Set(wild.map(|w| ids.iter().map(|i| (i.to_string(), w)).collect()).unwrap_or_default());
                let (label, d) = device(kind, &s, None).unwrap_or_else(|| panic!("{kind}"));
                for (id, set) in &d.chain {
                    let desc = builtin::find(id).unwrap_or_else(|| panic!("{label}: no {id}"));
                    for (p, v) in set {
                        let i = param_index(desc, p).unwrap_or_else(|| panic!("{id} has no {p}"));
                        let c = clamped(id, p, *v);
                        assert!(c >= desc.params[i].min && c <= desc.params[i].max, "{id} {p}: {c}");
                    }
                }
            }
        }
        assert!(device("something else", &Set(HashMap::new()), None).is_none());
    }
}
