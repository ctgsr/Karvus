//! MCP: the sample editor's Improve tab (`crate::improve`) on a file.

use super::tools::*;
use crate::audio::AudioBuf;
use crate::improve::{self, Kind, Plan, Settings, Step, PARAMS};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::{Arc, Mutex};

struct Done {
    buf: AudioBuf,
    plan: Plan,
    settings: Settings,
    /// Distance to what it goes toward, before and after the search.
    found: Option<(f32, f32)>,
}

/// The work under way, and what was asked for: that is done with its result.
struct Running {
    path: PathBuf,
    args: Value,
    stop: Arc<AtomicBool>,
    rx: Receiver<Result<Done>>,
}
impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}
static JOB: Mutex<Option<Running>> = Mutex::new(None);

fn settings(a: &Value) -> Result<Settings> {
    let mut s = Settings::default();
    if let Some(p) = str_arg(a, "preset") {
        let all = crate::presets::improvers();
        let p = all.iter().find(|x| x.name.eq_ignore_ascii_case(p)).ok_or_else(|| anyhow!("the presets are {}", all.iter().map(|x| x.name.as_str()).collect::<Vec<_>>().join(", ")))?;
        s = crate::presets::apply_improver(&s, p);
    }
    if let Some(k) = str_arg(a, "type").filter(|k| !k.eq_ignore_ascii_case("auto")) {
        let name = |k: Kind| format!("{k:?}").to_lowercase();
        s.kind = Some(Kind::ALL.into_iter().find(|x| name(*x) == k.to_lowercase()).ok_or_else(|| anyhow!("type is auto, {}", Kind::ALL.map(name).join(", ")))?);
    }
    if a.get("amount").is_some_and(|v| !v.is_null()) {
        s.amount = need_num(a, "amount")?.clamp(0.0, 100.0) as f32;
    }
    let values = match a.get("values").filter(|v| !v.is_null()) {
        Some(v) => v.as_object().ok_or_else(|| anyhow!("values is an object"))?.clone(),
        None => Default::default(),
    };
    for (k, v) in &values {
        let v = v.as_bool().map(|b| b as u8 as f64).or(v.as_f64());
        let Some((i, v)) = improve::param(k).zip(v) else {
            let all: Vec<String> = PARAMS.iter().map(|(id, d)| format!("{id} ({}, {} to {})", d.name, d.min, d.max)).collect();
            bail!("{k} is no value, or not a number. The values are: {}", all.join("; "));
        };
        s.set(i, v as f32);
    }
    Ok(s)
}

fn work(path: &Path, mut s: Settings, reference: Option<PathBuf>, search: bool, sr: u32, stop: &AtomicBool) -> Result<Done> {
    let load = |p: &Path| crate::daw::DawState::load_audio(p, sr).map(|x| x.0).map_err(|e| anyhow!(e));
    let to = match reference {
        Some(p) => Some(improve::reference(&*load(&p)?).ok_or_else(|| anyhow!("there is nothing to hear in the reference"))?),
        None => None,
    };
    let input = load(path)?;
    let (mut buf, r, mut plan) = improve::improve(&input, &s, to.as_ref()).map_err(|e| anyhow!(e))?;
    let mut found = None;
    if search {
        if to.is_none() && !plan.kind.is_drum() {
            bail!("voices and effects have no usual shape: match needs a reference for them");
        }
        let f = improve::search::find(&input, &r, &plan, to.as_ref(), &Default::default(), stop).ok_or_else(|| anyhow!("no match was found"))?;
        f.values.iter().for_each(|(i, v)| s.set(*i, *v));
        plan = improve::plan(&r, &s, to.as_ref());
        buf = improve::render(&input, &r, &plan, to.as_ref());
        found = Some((f.before, f.after));
    }
    Ok(Done { buf, plan, settings: s, found })
}

/// The files the result comes from, which it must not replace.
fn made_from(path: &Path, a: &Value) -> Vec<PathBuf> {
    std::iter::once(path.to_path_buf()).chain(str_arg(a, "reference").map(PathBuf::from)).collect()
}

pub fn improve_sample(c: &mut Ctx, a: &Value) -> Result<Value> {
    let mut g = JOB.lock().unwrap_or_else(|e| e.into_inner());
    let flag = |k: &str| a.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
    if flag("cancel") {
        return Ok(json!(if g.take().is_some() { "stopped" } else { "nothing was running" }));
    }
    let path = existing_path(a, "path")?;
    if let Some(r) = g.as_ref().filter(|r| r.path != path) {
        bail!("still improving {}: wait for it, or cancel it", r.path.display());
    }
    if g.is_none() {
        if !matches!(a.get("as"), None | Some(Value::Null)) && !matches!(str_arg(a, "as"), Some("sampler" | "clip")) {
            bail!("as is sampler or clip");
        }
        str_arg(a, "save").map(|p| wav_path(Path::new(p), &made_from(&path, a), &c.daw.project)).transpose()?;
        let s = settings(a)?;
        let to = str_arg(a, "reference").map(|_| existing_path(a, "reference")).transpose()?;
        let (stop, (tx, rx)) = (Arc::new(AtomicBool::new(false)), std::sync::mpsc::channel());
        let (p, st, search, sr) = (path.clone(), stop.clone(), flag("match"), c.daw.sr() as u32);
        std::thread::spawn(move || {
            let _ = tx.send(work(&p, s, to, search, sr, &st));
        });
        *g = Some(Running { path: path.clone(), args: a.clone(), stop, rx });
    }
    let r = g.as_ref().ok_or_else(|| anyhow!("nothing is running"))?;
    // headless there is no window to keep drawing: wait for it
    let done = if c.headless { r.rx.recv().map_err(|_| TryRecvError::Disconnected) } else { r.rx.try_recv() };
    if matches!(done, Err(TryRecvError::Empty)) {
        return Ok(json!({ "status": "working", "note": "call improve_sample again with the same path in a little while" }));
    }
    let Some(r) = g.take() else { bail!("nothing is running") };
    drop(g);
    let d = done.map_err(|_| anyhow!("improving stopped unexpectedly"))??;
    let (a, p) = (&r.args, &d.plan);
    let num = |v: f32| json!((v * 10.0).round() / 10.0);
    let steps: serde_json::Map<String, Value> = Step::ALL.iter().zip(&p.why).map(|(s, why)| (s.name().to_string(), json!({ "on": p.on(s.params().0), "why": why }))).collect();
    let values: serde_json::Map<String, Value> = PARAMS.iter().zip(&p.values).map(|((id, _), v)| (id.to_string(), num(*v))).collect();
    let mut v = json!({ "status": "done", "type": p.kind.label(), "seconds": d.buf.duration_secs(), "steps": steps, "values": values, "set_by_hand": d.settings.own.keys().collect::<Vec<_>>() });
    if let Some((before, after)) = d.found {
        (v["distance_before"], v["distance_after"]) = (num(before), num(after));
    }
    if let Some(out) = str_arg(a, "save") {
        // (again: a while has passed)
        let out = wav_path(Path::new(out), &made_from(&path, a), &c.daw.project)?;
        crate::audio::save_wav(&out, &d.buf, crate::audio::WavFormat::Pcm24, &Default::default())?;
        v["file"] = json!(out);
    }
    if str_arg(a, "as").is_some() {
        let sr = d.buf.sample_rate;
        // where in the file it is: the picture is cut the same way
        let from = p.values[improve::START] as f64 / 1000.0 * p.on(improve::TRIM) as u8 as f64;
        let seg = crate::video::timemap::Seg { len: d.buf.len(), src: Some((from, from + d.buf.len() as f64 / sr.max(1) as f64)) };
        let video = crate::video::is_video(&path).then(|| (path.clone(), crate::video::timemap::TimeMap { segs: vec![seg] }));
        let name = str_arg(a, "name").map(str::to_string).unwrap_or_else(|| path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default());
        let placed = place_sound(c, a, d.buf, &name, video, None)?;
        for (k, x) in placed.as_object().into_iter().flatten() {
            v[k.as_str()] = x.clone();
        }
    }
    Ok(v)
}
