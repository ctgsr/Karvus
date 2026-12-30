//! MCP: the exact pitch of notes (tuning, curves, vibrato), the song's tuning, and tracing a
//! voice.

use super::tools::{id_arg, str_arg, Ctx};
use crate::daw::bend::{self, Bend, NoteVibrato, Point, Shape};
use crate::daw::project::{ClipData, KeyScale, Note, TrackKind};
use crate::daw::trace::TraceOptions;
use crate::daw::transcribe::{self, Engine, Job, Options};
use crate::plugins::Expr;
use crate::daw::scales;
use crate::daw::tuning::{key_row, root_name, StepSet, EDO_RANGE};
use crate::ui::daw::transcribe::{place, Source, Target};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

/// A number in `lo..=hi`, or None when it is left out.
fn within(a: &Value, k: &str, lo: f64, hi: f64) -> Result<Option<f64>> {
    match a.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_f64().filter(|v| (lo..=hi).contains(v)).map(Some).ok_or_else(|| anyhow!("{k} is a number from {lo} to {hi}")),
    }
}

fn read_curve(v: &Value, name: &str, field: &str, (lo, hi): (f32, f32), len: f64) -> Result<Vec<Point>> {
    let Some(c) = v.get(name).filter(|c| !c.is_null()) else { return Ok(Vec::new()) };
    let l = c.as_array().filter(|l| l.len() <= bend::MAX_POINTS).ok_or_else(|| anyhow!("{name} is a list of at most {} points", bend::MAX_POINTS))?;
    let mut out: Vec<Point> = Vec::with_capacity(l.len());
    for p in l {
        let need = |k: &str, lo, hi| within(p, k, lo, hi)?.ok_or_else(|| anyhow!("a point of {name} needs {k}"));
        out.push(Point { t: need("at", 0.0, len)?, semis: need(field, lo as f64, hi as f64)? as f32, curve: within(p, "bend", -1.0, 1.0)?.unwrap_or(0.0) as f32 });
    }
    if out.windows(2).any(|w| w[1].t < w[0].t) {
        bail!("the points of {name} are in order of at");
    }
    Ok(out)
}

fn curve_json(c: &[Point], field: &str) -> Value {
    c.iter()
        .map(|p| {
            let mut o = json!({ "at": p.t, field: p.semis });
            if p.curve != 0.0 {
                o["bend"] = json!(p.curve);
            }
            o
        })
        .collect()
}

/// Read a note's `pitch`, `tune`, `curve`, `vibrato` and expression into `n` (its key and length are set).
pub fn read_pitch(v: &Value, n: &mut Note) -> Result<()> {
    // (get_notes gives both: pitch is the whole of it)
    match (within(v, "pitch", 0.0, 127.0)?, within(v, "tune", -100.0, 100.0)?) {
        (Some(p), _) => n.set_pitch(p),
        (None, Some(t)) => n.set_pitch(n.pitch() + t / 100.0),
        _ => {}
    }
    n.mute = v.get("mute").and_then(|v| v.as_bool()).unwrap_or(false);
    n.rel = within(v, "release", 0.0, 127.0)?.unwrap_or(0.0) as u8;
    n.art = within(v, "articulation", 0.0, crate::daw::pattern::MAX_ARTS as f64)?.unwrap_or(0.0) as u8;
    let mut b = Bend::default();
    let semis = bend::MAX_SEMIS;
    b.points = read_curve(v, "curve", "semitones", (-semis, semis), n.len)?;
    for e in Expr::ALL {
        *b.curve_mut(e) = read_curve(v, &e.name().to_lowercase(), "value", e.range(), n.len)?;
    }
    if let Some(o) = v.get("vibrato").filter(|o| !o.is_null()) {
        if !o.is_object() {
            bail!("vibrato is an object: depth, rate, synced, delay, fade");
        }
        let d = NoteVibrato::default();
        let get = |k: &str, hi: f64, old: f64| Ok::<f64, anyhow::Error>(within(o, k, 0.0, hi)?.unwrap_or(old));
        b.vibrato = Some(NoteVibrato {
            depth: get("depth", 1200.0, d.depth as f64)? as _,
            rate: get("rate", 50.0, d.rate as f64)? as _,
            synced: o.get("synced").and_then(|s| s.as_bool()).unwrap_or(d.synced),
            delay: get("delay", 64.0, d.delay as f64)? as _,
            fade: get("fade", 64.0, d.fade as f64)? as _,
        });
    }
    n.bend = b.clean().map(Arc::new);
    Ok(())
}

/// Add what `read_pitch` reads to a note's JSON, where there is any.
pub fn write_pitch(o: &mut Value, n: &Note) {
    if n.tune != 0.0 {
        o["tune"] = json!(n.tune);
        o["pitch"] = json!(n.pitch());
    }
    if n.mute {
        o["mute"] = json!(true);
    }
    for (k, v) in [("release", n.rel), ("articulation", n.art)] {
        if v > 0 {
            o[k] = json!(v);
        }
    }
    if let Some(b) = &n.bend {
        if !b.points.is_empty() {
o["curve"] = curve_json(&b.points, "semitones");
        }
        for e in Expr::ALL.into_iter().filter(|e| !b.curve(*e).is_empty()) {
            o[e.name().to_lowercase()] = curve_json(b.curve(e), "value");
        }
        if let Some(v) = b.vibrato {
            o["vibrato"] = json!({ "depth": v.depth, "rate": v.rate, "synced": v.synced, "delay": v.delay, "fade": v.fade });
        }
    }
}

pub fn list_scales(_: &mut Ctx, a: &Value) -> Result<Value> {
    let edo = a.get("edo").and_then(|v| v.as_u64());
    let words = str_arg(a, "search").unwrap_or_default().to_lowercase();
    let hits: Vec<_> = scales::NAMED.iter().filter(|n| edo.is_none_or(|e| n.edo as u64 == e) && n.matches(&words)).collect();
    let list: Vec<_> = hits.iter().take(150).map(|n| json!({ "name": n.label, "also": n.also, "group": n.group, "edo": n.edo, "steps": n.steps })).collect();
    Ok(json!({ "found": hits.len(), "shown": list.len(), "scales": list }))
}

/// The tuning, key and scale fields of set_project.
pub fn read_scale(a: &Value, mut ks: KeyScale) -> Result<KeyScale> {
    use crate::dsp::notes::Scale;
    if let Some(e) = a.get("edo").filter(|v| !v.is_null()) {
        let e = e.as_u64().and_then(|e| u8::try_from(e).ok()).filter(|e| EDO_RANGE.contains(e)).ok_or_else(|| anyhow!("edo is a whole number from {} to {}", EDO_RANGE.start(), EDO_RANGE.end()))?;
        ks.set_edo(e);
    }
    match a.get("key").filter(|v| !v.is_null()) {
        Some(Value::String(s)) => {
            let s = s.trim();
            ks.root = match (0..ks.edo).find(|&i| root_name(i, ks.edo).eq_ignore_ascii_case(s)) {
                Some(i) => i,
                None => key_row((super::tools::parse_key(&json!(format!("{s}5")))? % 12) as i32, ks.edo) as u8,
            };
        }
        Some(v) => ks.root = v.as_u64().filter(|r| *r < ks.edo as u64).ok_or_else(|| anyhow!("key is a note name like C or F#, or a step from 0 to {}", ks.edo - 1))? as u8,
        None => {}
    }
    if let Some(s) = str_arg(a, "scale") {
        if let Some(u) = Scale::ALL.into_iter().find(|x| x.label().eq_ignore_ascii_case(s.trim())) {
            (ks.scale, ks.own) = (u, StepSet(0));
        } else {
            let n = scales::find(s, ks.edo).ok_or_else(|| anyhow!("no scale {s}; there are: {} and those of list_scales", Scale::ALL.map(|x| x.label()).join(", ")))?;
            if n.edo != 12 && a.get("edo").is_none_or(|v| v.is_null()) {
                ks.set_edo(n.edo);
            }
            ks.set_steps(n.set(ks.edo));
        }
    }
    if let Some(v) = a.get("scale_steps").filter(|v| !v.is_null()) {
        let steps: Option<Vec<u8>> = v.as_array().and_then(|l| l.iter().map(|x| x.as_u64().and_then(|x| u8::try_from(x).ok())).collect());
        ks.own = steps.and_then(|s| StepSet::from_steps(&s, ks.edo)).ok_or_else(|| anyhow!("scale_steps are the sizes of the scale's steps, whole numbers that add up to {}", ks.edo))?;
    }
    let flag = |k: &str| a.get(k).and_then(|v| v.as_bool());
    ks.snap = flag("snap_to_scale").unwrap_or(ks.snap);
    ks.step_keys = flag("one_step_per_key").unwrap_or(ks.step_keys);
    Ok(ks)
}

fn clips_arg(c: &Ctx, a: &Value) -> Result<Vec<u64>> {
    let ids: Vec<u64> = a.get("clips").and_then(|v| v.as_array()).ok_or_else(|| anyhow!("clips (a list of MIDI clip ids) is missing"))?.iter().map(|v| v.as_u64().ok_or_else(|| anyhow!("{v} is not a clip id"))).collect::<Result<_>>()?;
    for &id in &ids {
        if !c.daw.project.clip(id).is_some_and(|(_, c)| c.is_midi()) {
            bail!("no MIDI clip {id}");
        }
    }
    if ids.is_empty() {
        bail!("clips is empty");
    }
    Ok(ids)
}

pub fn fit_to_tuning(c: &mut Ctx, a: &Value) -> Result<Value> {
    let clips = clips_arg(c, a)?;
    let moved = c.daw.fit_to_tuning(&clips);
    Ok(json!({ "moved": moved, "edo": c.daw.project.key_scale.edo }))
}

fn midi_clip<'a>(c: &'a mut Ctx, id: u64) -> Result<&'a mut crate::daw::project::Clip> {
    c.daw.selected_clip = Some(id);
    c.daw.project.clip_mut(id).filter(|c| c.is_midi()).ok_or_else(|| anyhow!("no MIDI clip {id}"))
}

pub fn set_lane(c: &mut Ctx, a: &Value) -> Result<Value> {
    use crate::daw::pattern::{set_lane, PRESSURE, WHEEL};
    let id = id_arg(a, "clip")?;
    let cc = match a.get("lane") {
        Some(Value::String(s)) if s == "pressure" => PRESSURE,
        Some(Value::String(s)) if s == "wheel" => WHEEL,
        v => v.and_then(|v| v.as_u64()).filter(|c| *c < 128).ok_or_else(|| anyhow!("lane is a controller from 0 to 127, \"pressure\" or \"wheel\""))? as u8,
    };
    let points = read_curve(a, "points", "value", (0.0, 1.0), 1e6)?;
    let count = points.len();
    set_lane(midi_clip(c, id)?, cc, points);
    c.daw.sync_patterns();
    c.daw.snap_dirty = true;
    Ok(json!({ "points": count }))
}

pub fn set_articulations(c: &mut Ctx, a: &Value) -> Result<Value> {
    use crate::daw::pattern::{Articulation, MAX_ARTS};
    let id = id_arg(a, "track")?;
    let l = a.get("articulations").and_then(|v| v.as_array()).filter(|l| l.len() <= MAX_ARTS).ok_or_else(|| anyhow!("articulations is a list of at most {MAX_ARTS}"))?;
    let mut out = Vec::new();
    for x in l {
        let name = str_arg(x, "name").ok_or_else(|| anyhow!("an articulation needs a name"))?.to_string();
        let cc = within(x, "cc", 0.0, 127.0)?.map(|c| Ok::<_, anyhow::Error>((c as u8, within(x, "value", 0.0, 127.0)?.unwrap_or(127.0) as u8))).transpose()?;
        let key = match x.get("key") {
            Some(k) => super::tools::parse_key(k)?,
            None if cc.is_some() => 0,
            None => bail!("{name} needs a key, or cc and value"),
        };
        out.push(Articulation { name, key, cc });
    }
    let t = c.daw.project.track_mut(id).ok_or_else(|| anyhow!("no track {id}"))?;
    t.arts = out;
    c.daw.snap_dirty = true;
    Ok(json!({ "articulations": l.len() }))
}

pub fn set_behind(c: &mut Ctx, a: &Value) -> Result<Value> {
    let p = &mut c.daw.project;
    let mut b = p.behind.clone();
    if let Some(l) = a.get("layers") {
        b.layers = serde_json::from_value(l.clone())?;
        if let Some(l) = b.layers.iter().find(|l| !p.track(l.track).is_some_and(|t| t.kind == crate::daw::project::TrackKind::Audio)) {
            bail!("{} is no audio track", l.track);
        }
    }
    if let Some(v) = a.get("picture") {
        b.picture = serde_json::from_value(v.clone())?;
        if let Some(p) = &mut b.picture {
            p.path = std::path::absolute(&p.path)?;
        }
    }
    p.behind = b.clean();
    Ok(serde_json::to_value(&p.behind)?)
}

pub fn set_triggers(c: &mut Ctx, a: &Value) -> Result<Value> {
    use crate::daw::trigger::Trigger;
    let id = id_arg(a, "clip")?;
    let Some((t, cl)) = c.daw.project.clip(id).filter(|x| x.1.is_midi()) else { bail!("no MIDI clip {id}") };
    let (tid, mut mode) = (t.id, t.trigger);
    let mut list = cl.extra.as_ref().map_or(Vec::new(), |x| x.triggers.clone());
    if let Some(v) = a.get("triggers").and_then(|v| v.as_array()) {
        list.clear();
        for v in v {
            let mut t = Trigger::default();
            t.key = super::tools::parse_key(v.get("key").ok_or_else(|| anyhow!("a trigger needs a key"))?)?;
            t.from = v.get("from").and_then(|x| x.as_f64()).unwrap_or(t.from);
            t.len = v.get("len").and_then(|x| x.as_f64()).unwrap_or(t.len);
            t.hold = v.get("hold").and_then(|x| x.as_bool()).unwrap_or(t.hold);
            t.looped = v.get("looped").and_then(|x| x.as_bool()).unwrap_or(t.looped);
            if !t.ok() {
                bail!("a stretch out of range: {v}");
            }
            list.push(t);
        }
    }
    if let Some(v) = a.get("on").and_then(|v| v.as_bool()) {
        mode.on = v;
    }
    if let Some(v) = a.get("mono").and_then(|v| v.as_bool()) {
        mode.mono = v;
    }
    if let Some(v) = within(a, "sync", 0.0, 64.0)? {
        mode.sync = v;
    }
    if let Some(cl) = c.daw.project.clip_mut(id) {
        crate::daw::pattern::edit(cl, |x| x.triggers = list.clone());
    }
    if let Some(t) = c.daw.project.track_mut(tid) {
        t.trigger = mode;
    }
    c.daw.snap_dirty = true;
    Ok(json!({ "track": tid, "mode": mode, "triggers": list }))
}

pub fn make_notes(c: &mut Ctx, a: &Value) -> Result<Value> {
    use crate::daw::notescript::Way;
    use crate::ui::daw::maker::{make, placed};
    let id = id_arg(a, "clip")?;
    let (notes, len) = match c.daw.project.clip(id) {
        Some((_, c)) => match &c.data {
            ClipData::Midi(n) => (n.clone(), c.len),
            _ => bail!("clip {id} has no notes"),
        },
        None => bail!("no clip {id}"),
    };
    let yes = |k: &str, or: bool| a.get(k).and_then(|v| v.as_bool()).unwrap_or(or);
    let (text, way) = match (str_arg(a, "formula"), str_arg(a, "script")) {
        (Some(f), None) => (f, Some(Way { glide: yes("glide", false), degrees: yes("degrees", true) })),
        (None, Some(s)) => (s, None),
        _ => bail!("give a formula or a script"),
    };
    let sliders = a.get("sliders").and_then(|v| v.as_object()).map(|m| m.iter().filter_map(|(k, v)| Some((k.clone(), v.as_f64()?))).collect()).unwrap_or_default();
    let was = c.daw.pr.snap;
    if let Some(g) = within(a, "grid", 1.0 / 64.0, 64.0)? {
        c.daw.pr.snap = g;
    }
    let made = make(c.daw, id, &notes, len, text, way, &sliders);
    c.daw.pr.snap = was;
    let made = made.map_err(|e| anyhow!("{e}"))?;
    if let Some(cl) = c.daw.project.clip_mut(id) {
        cl.data = ClipData::Midi(placed(&notes, &made.notes, yes("add", false)));
    }
    c.daw.grow_clip(id);
    c.daw.selected_clip = Some(id);
    c.daw.sync_patterns();
    c.daw.snap_dirty = true;
    Ok(json!({ "notes_made": made.notes.len(), "sliders": made.sliders.iter().map(|s| json!({ "name": s.name, "from": s.lo, "to": s.hi, "value": s.value })).collect::<Vec<_>>(), "said": made.said }))
}

pub fn export_midi(c: &mut Ctx, a: &Value) -> Result<Value> {
    let id = id_arg(a, "clip")?;
    let path = std::path::absolute(str_arg(a, "path").ok_or_else(|| anyhow!("path is missing"))?)?;
    if !crate::daw::midi_import::is_midi(&path) {
        bail!("the file's name ends in .mid");
    }
    let (bytes, shared, _) = c.daw.mpe_file(id).ok_or_else(|| anyhow!("no MIDI clip {id}"))?;
    if a.get("mpe").and_then(|v| v.as_bool()) == Some(false) {
        let notes = c.daw.project.clip(id).map(|c| c.1.played_notes()).unwrap_or_default();
        std::fs::write(&path, crate::daw::midi_import::write(&notes, c.daw.project.bpm, 480))?;
        return Ok(json!({ "file": path, "lost": crate::daw::midi_import::lost(&notes) }));
    }
    std::fs::write(&path, bytes)?;
    Ok(json!({ "file": path, "notes_sharing_a_channel": shared }))
}

pub fn retune(c: &mut Ctx, a: &Value) -> Result<Value> {
    use crate::daw::retune::{Just, A4_RANGE};
    let d = &mut *c.daw;
    if let Some(p) = str_arg(a, "scl") {
        d.load_scala(std::path::Path::new(p), str_arg(a, "kbm").map(std::path::Path::new)).map_err(|e| anyhow!("{p}: {e}"))?;
    } else if str_arg(a, "kbm").is_some() {
        bail!("a kbm goes with a scl");
    }
    let mut r = d.project.retune.as_ref().clone();
    if let Some(hz) = within(a, "a4", *A4_RANGE.start(), *A4_RANGE.end())? {
        r.a4 = hz;
    }
    if a.get("equal").and_then(|v| v.as_bool()) == Some(true) {
        r.table = None;
    }
    let key = match str_arg(a, "over") {
        None => r.just.is_some_and(|j| j.key),
        Some("key") => true,
        Some("bass") => false,
        Some(x) => bail!("over is bass or key, not {x}"),
    };
    let limit = match a.get("just").filter(|v| !v.is_null()) {
        None => r.just.map(|j| j.limit),
        Some(v) => match v.as_str().map(str::to_string).unwrap_or_else(|| v.to_string()).as_str() {
            "off" => None,
            "5" => Some(0),
            "7" => Some(1),
            "11" => Some(2),
            _ => bail!("just is off, 5, 7 or 11"),
        },
    };
    r.just = limit.map(|limit| Just { limit, key });
    d.set_retune(r);
    let baked = if a.get("bake").and_then(|v| v.as_bool()) == Some(true) { Some(d.bake_retune()) } else { None };
    let r = &d.project.retune;
    Ok(json!({
        "a4": r.a4, "edo": d.project.key_scale.edo, "just": r.just.map(|j| [5, 7, 11][j.limit as usize]), "over": r.just.map(|j| if j.key { "key" } else { "bass" }),
        "scale": r.table.as_ref().map(|t| json!({ "name": t.name, "cents": t.cents, "period": t.period })), "notes_written": baked,
    }))
}

pub fn find_chords(c: &mut Ctx, a: &Value) -> Result<Value> {
    use crate::daw::chords;
    let id = id_arg(a, "clip")?;
    let ks = c.daw.project.key_scale;
    let Some(ClipData::Midi(ns)) = c.daw.project.clip(id).map(|c| &c.1.data) else { bail!("no MIDI clip {id}") };
    let end = ns.iter().map(|n| n.start + n.len).fold(0.0, f64::max);
    let list = chords::track(ns, 0.0, end);
    let tail: Vec<f64> = ns.iter().filter(|n| !n.slide && n.start + n.len > end - 0.02).map(|n| n.pitch()).collect();
    let last = chords::find(&tail).map(|c| (c.0, c.1));
    let next = chords::suggest(last, &ks, a.get("sevenths").and_then(|v| v.as_bool()).unwrap_or(false));
    Ok(json!({
        "chords": list.iter().take(500).map(|(a, b, n)| json!({ "from": a, "to": b, "name": n })).collect::<Vec<_>>(),
        "keys": chords::guess_key(ns).iter().take(3).map(|(r, s, fit)| json!({ "key": chords::pc_name(*r), "scale": s.label(), "fit": (fit * 100.0).round() / 100.0 })).collect::<Vec<_>>(),
        "next": next.iter().take(10).map(|s| json!({ "chord": s.name, "why": s.why })).collect::<Vec<_>>(),
    }))
}

pub fn place_chord(c: &mut Ctx, a: &Value) -> Result<Value> {
    use crate::daw::chords::{Arp, Pick, Saved, Stamp};
    let id = id_arg(a, "clip")?;
    let ks = c.daw.project.key_scale;
    let need = |k: &str, lo, hi| within(a, k, lo, hi)?.ok_or_else(|| anyhow!("{k} is missing"));
    let (start, len) = (need("start", 0.0, 1e6)?, need("length", 1e-3, 1e5)?);
    let sym = str_arg(a, "chord").ok_or_else(|| anyhow!("chord is missing"))?;
    let flag = |k: &str| a.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
    let arp = match str_arg(a, "arp") {
        None => Arp::Off,
        Some("up") => Arp::Up,
        Some("down") => Arp::Down,
        Some("updown") => Arp::UpDown,
        Some(x) => bail!("no arp {x}"),
    };
    let base = 12 * within(a, "octave", 0.0, 10.0)?.unwrap_or(5.0) as i32;
    let mut st = Stamp { inversion: within(a, "inversion", -6.0, 6.0)?.unwrap_or(0.0) as i32, bass: flag("bass"), open: flag("open"), arp, rate: within(a, "rate", 1.0 / 32.0, 16.0)?.unwrap_or(0.25), strum: within(a, "strum", 0.0, 4.0)?.unwrap_or(0.0), ..Default::default() };
    let like = Note { len, vel: within(a, "velocity", 1.0, 127.0)?.unwrap_or(100.0) as u8, ..Default::default() };
    let new = if let Some(n) = [("triad", 3), ("seventh", 4), ("ninth", 5)].iter().find(|x| x.0 == sym).map(|x| x.1) {
        st.pick = Pick::InKey(n);
        let root = a.get("root").filter(|v| !v.is_null()).map(super::tools::parse_key).transpose()?.map_or(ks.root as i32 + key_row(base, ks.edo), |k| key_row(k as i32, ks.edo));
        st.notes(root, start, &like, &ks)
    } else {
        let keys = crate::daw::notation::chord(sym, base).filter(|k| !k.is_empty()).ok_or_else(|| anyhow!("{sym} isn't a chord"))?;
        if let Some((_, kind, _)) = crate::daw::chords::find(&keys.iter().map(|k| *k as f64).collect::<Vec<_>>()).filter(|c| c.0 == c.2 && c.0 == keys[0] % 12) {
            st.pick = Pick::Kind(kind);
            st.notes(key_row(keys[0], ks.edo), start, &like, &ks)
        } else {
            // a chord with another bass, or changed notes: as it is written
            if st.inversion != 0 || st.bass || st.open || arp != Arp::Off || st.strum != 0.0 {
                bail!("{sym} is placed as it is written: leave out inversion, bass, open, arp and strum");
            }
            st.pick = Pick::Own(Saved { notes: keys.iter().map(|k| (0.0, len, (k - keys[0]) as f64, like.vel)).collect(), ..Default::default() });
            st.notes(key_row(keys[0], ks.edo), start, &like, &ks)
        }
    };
    let count = new.len();
    let cl = midi_clip(c, id)?;
    if let ClipData::Midi(ns) = &mut cl.data {
        ns.extend(new);
        ns.sort_by(|a, b| a.start.total_cmp(&b.start));
    }
    c.daw.sync_patterns();
    c.daw.snap_dirty = true;
    Ok(json!({ "notes": count }))
}

pub fn save_point(c: &mut Ctx, a: &Value) -> Result<Value> {
    use crate::daw::pattern::SAVES;
    let id = id_arg(a, "clip")?;
    let cl = midi_clip(c, id)?;
    let have = |c: &crate::daw::project::Clip, i: usize| c.extra.as_ref().is_some_and(|x| x.saves.get(i).is_some_and(|s| s.is_some()));
    let point = match str_arg(a, "point") {
        Some(p) => Some((0..SAVES).find(|i| p.eq_ignore_ascii_case(&((b'A' + *i as u8) as char).to_string())).ok_or_else(|| anyhow!("point is a letter from A to H"))?),
        None => None,
    };
    let there = |i: Option<usize>, c: &crate::daw::project::Clip| i.filter(|i| have(c, *i)).ok_or_else(|| anyhow!("nothing is saved there"));
    match str_arg(a, "action") {
        None => {}
        Some("play") => cl.plays = if point.is_some() { there(point, cl)? as u8 + 1 } else { 0 },
        Some("save") => {
            let i = point.ok_or_else(|| anyhow!("which point?"))?;
            c.daw.save_point(id, i);
        }
        Some("load") => {
            let i = there(point, cl)?;
            c.daw.load_point(id, i);
        }
        Some("clear") => {
            let i = there(point, cl)?;
            c.daw.clear_point(id, i);
        }
        Some(x) => bail!("no action {x}"),
    }
    c.daw.sync_patterns();
    c.daw.snap_dirty = true;
    let cl = midi_clip(c, id)?;
    let list: Vec<String> = (0..SAVES).filter(|i| have(cl, *i)).map(|i| ((b'A' + i as u8) as char).to_string()).collect();
    Ok(json!({ "saved": list, "plays": (cl.plays > 0).then(|| ((b'A' + cl.plays - 1) as char).to_string()) }))
}

pub fn shape_notes(c: &mut Ctx, a: &Value) -> Result<Value> {
    let id = id_arg(a, "clip")?;
    let name = str_arg(a, "shape").ok_or_else(|| anyhow!("shape is missing"))?;
    let s = Shape::ALL.into_iter().find(|s| s.name().eq_ignore_ascii_case(name)).ok_or_else(|| anyhow!("no shape {name}; there are: {}", Shape::ALL.map(|s| s.name()).join(", ")))?;
    let d = &mut *c.daw;
    let Some(ClipData::Midi(ns)) = d.project.clip_mut(id).map(|c| &mut c.data) else { bail!("no MIDI clip {id}") };
    let picked: Vec<usize> = match a.get("notes").filter(|v| !v.is_null()) {
        Some(v) => v.as_array().and_then(|l| l.iter().map(|i| i.as_u64().map(|i| i as usize).filter(|i| ns.get(*i).is_some_and(|n| !n.slide))).collect::<Option<Vec<_>>>()).ok_or_else(|| anyhow!("notes are numbers of notes as get_notes gives them (index)"))?,
        None => (0..ns.len()).filter(|&i| !ns[i].slide).collect(),
    };
    let all = ns.clone();
    for &i in &picked {
        ns[i].bend = bend::shape(s, &all[i], bend::next_note(&all, &all[i]));
    }
    d.selected_clip = Some(id);
    d.sync_patterns();
    d.snap_dirty = true;
    Ok(json!({ "shaped": picked.len() }))
}

struct Running {
    clip: u64,
    src: Source,
    target: Target,
    fit: bool,
    job: Job,
}
static JOB: Mutex<Option<Running>> = Mutex::new(None);

pub fn trace_pitch(c: &mut Ctx, a: &Value) -> Result<Value> {
    let clip = id_arg(a, "clip")?;
    let mut g = JOB.lock().unwrap_or_else(|e| e.into_inner());
    if a.get("cancel").and_then(|v| v.as_bool()).unwrap_or(false) {
        return Ok(json!(match g.take() {
            Some(r) => {
                r.job.cancel();
                "stopped"
            }
            None => "nothing was running",
        }));
    }
    if let Some(r) = g.as_ref().filter(|r| r.clip != clip) {
        bail!("another clip is being traced (clip {}): wait for it, or cancel it", r.clip);
    }
    if g.is_none() {
        c.daw.finish_clips();
        let src = Source::of_clip(c.daw, clip).ok_or_else(|| anyhow!("no audio clip {clip}"))?;
        let target = match a.get("track").filter(|v| !v.is_null()) {
            Some(t) => {
                let t = super::tools::track_of(c.daw, t)?;
                if c.daw.project.track(t).map(|t| t.kind) != Some(TrackKind::Instrument) {
                    bail!("the notes go on an instrument track");
                }
                Target::Track(t)
            }
            None => Target::NewTracks,
        };
        let d = TraceOptions::default();
        let o = TraceOptions {
            strictness: within(a, "strictness", 0.0, 1.0)?.map_or(d.strictness, |v| v as f32),
            detail: within(a, "detail", 0.0, 1.0)?.map_or(d.detail, |v| v as f32),
            fit: a.get("fit").and_then(|v| v.as_bool()).unwrap_or(d.fit),
        };
        let job = transcribe::start(src.buf.clone(), src.start, src.end, Options { engine: Engine::Trace(o), ..Default::default() });
        *g = Some(Running { clip, src, target, fit: o.fit, job });
    }
    let r = g.as_ref().ok_or_else(|| anyhow!("nothing is running"))?;
    // headless there is no window to keep drawing: wait for it
    let done = if c.headless { r.job.rx.recv().map_err(|_| anyhow!("the tracing stopped")) } else {
        match r.job.rx.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                return Ok(json!({ "status": "tracing", "progress": (r.job.fraction() * 100.0).round(), "note": "call trace_pitch again with the same clip in a little while" }));
            }
            r => r.map_err(|_| anyhow!("the tracing stopped")),
        }
    };
    let Some(r) = g.take() else { bail!("nothing is running") };
    drop(g);
    let id = place(c.daw, &r.src, r.target, r.fit, done??).ok_or_else(|| anyhow!("no clear pitch found: try a lower strictness"))?;
    let (t, cl) = c.daw.project.clip(id).ok_or_else(|| anyhow!("the clip is gone"))?;
    Ok(json!({ "status": "done", "track": t.id, "clip": id, "notes": match &cl.data { ClipData::Midi(n) => n.len(), _ => 0 } }))
}
