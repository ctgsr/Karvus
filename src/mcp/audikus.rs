//! MCP: Audikus (`crate::audikus`), a sound rebuilt from the waveform of another one.

use super::tools::*;
use crate::audikus::settings::{Band, Mode, Setup, PRESETS};
use crate::audikus::{Job, Rendered, Request, Wave, Zone};
use crate::daw::audikus::{Raw, Source};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The render running, and what to do with its result.
struct Running {
    of: String,
    src: Source,
    wave: String,
    setup: Setup,
    band: Option<Band>,
    place: bool,
    mute: bool,
    level: bool,
    midi: bool,
    save: Option<PathBuf>,
    /// Files it is made from, which `save` must not touch.
    from: Vec<PathBuf>,
    job: Job,
}
static JOB: Mutex<Option<Running>> = Mutex::new(None);

fn flag(a: &Value, k: &str, d: bool) -> bool {
    a.get(k).and_then(|v| v.as_bool()).unwrap_or(d)
}

fn choice<T: serde::de::DeserializeOwned>(a: &Value, k: &str) -> Result<Option<T>> {
    a.get(k).filter(|v| !v.is_null()).map(|v| serde_json::from_value(v.clone()).map_err(|e| anyhow!("{k}: {e}"))).transpose()
}

/// `wave`, or a sound by `wave_clip`, `wave_track` (its sampler) or `wave_path`.
fn wave_of(c: &mut Ctx, a: &Value) -> Result<Option<Wave>> {
    let sound = |r: Raw, name: &str| r.sound(name).map(|s| Some(Wave::Sound(Arc::new(s)))).map_err(|e| anyhow!("{e}"));
    if a.get("wave_clip").is_some_and(|v| !v.is_null()) {
        c.daw.finish_clips();
        let (s, raw) = c.daw.audikus_clip(id_arg(a, "wave_clip")?).map_err(|e| anyhow!("{e}"))?;
        return sound(raw, &s.name);
    }
    if let Some(t) = a.get("wave_track").filter(|v| !v.is_null()) {
        let t = track_of(c.daw, t)?;
        let s = c.daw.project.track(t).and_then(|t| t.instruments.iter().find_map(|i| i.sampler())).filter(|s| s.sample.is_some()).ok_or_else(|| anyhow!("that track has no sampler with a sample"))?;
        let b = s.sample.clone().ok_or_else(|| anyhow!("no sample"))?;
        let n = b.len();
        return sound(Raw::Audio(b, 0, n), &s.sample_name);
    }
    if str_arg(a, "wave_path").is_some() {
        let (s, raw) = c.daw.audikus_file(&existing_path(a, "wave_path")?);
        return sound(raw, &s.name);
    }
    match str_arg(a, "wave") {
        None => Ok(None),
        Some("target") => Ok(Some(Wave::Target)),
        Some(t) => Wave::from_tag(t).map(Some).ok_or_else(|| anyhow!("wave is sine, square, saw, triangle, pulse, morph or target; for a sound use wave_clip, wave_track or wave_path")),
    }
}

fn start(c: &mut Ctx, a: &Value, of: String) -> Result<Running> {
    c.daw.finish_clips();
    let (src, raw) = if str_arg(a, "path").is_some() { c.daw.audikus_file(&existing_path(a, "path")?) } else { c.daw.audikus_clip(id_arg(a, "clip")?).map_err(|e| anyhow!("{e}"))? };
    let mut setup = Setup::default();
    if let Some(p) = str_arg(a, "preset") {
        let i = PRESETS.iter().position(|n| n.eq_ignore_ascii_case(p)).ok_or_else(|| anyhow!("the presets are {}", PRESETS.join(", ")))?;
        setup.knobs = setup.knobs.with_preset(i);
    }
    if let Some(k) = a.get("settings").filter(|v| !v.is_null()) {
        if !k.is_object() {
            bail!("settings is an object");
        }
        let bad = setup.knobs.read(k);
        if !bad.is_empty() {
            bail!("these settings don't exist or can't have that value: {}. All of them with their defaults: {}", bad.join(", "), json!(crate::audikus::settings::Knobs::default()));
        }
    }
    let wave = wave_of(c, a)?.ok_or_else(|| anyhow!("wave (or wave_clip, wave_track, wave_path) is missing"))?;
    setup.mode = choice(a, "mode")?.unwrap_or(if matches!(wave, Wave::Morph) { Mode::Scan } else { Mode::Cycle });
    if matches!(wave, Wave::Morph) && setup.mode != Mode::Scan {
        bail!("the morph table is for mode scan");
    }
    setup.cycle_from = choice(a, "cycle_from")?.unwrap_or(if a.get("position").is_some() { crate::audikus::settings::CycleFrom::Manual } else { Default::default() });
    (setup.root, setup.pos) = (num(a, "root").unwrap_or(0.0), num(a, "position").unwrap_or(0.0));
    setup.clamp();
    let mut zones = Vec::new();
    for z in a.get("zones").and_then(|v| v.as_array()).into_iter().flatten() {
        let (lo, hi) = (need_num(z, "lo")?, need_num(z, "hi")?);
        if hi <= lo || lo < 0.0 {
            bail!("a zone goes from lo to a higher hi, in Hz");
        }
        let wave = wave_of(c, z)?.ok_or_else(|| anyhow!("a zone needs a wave"))?;
        zones.push(Zone { mode: choice(z, "mode")?.unwrap_or(if matches!(wave, Wave::Morph) { Mode::Scan } else { Mode::Cycle }), wave, lo, hi });
    }
    let band = match a.get("band").filter(|v| !v.is_null()) {
        Some(b) => {
            let b = Band { lo: need_num(b, "lo")?, hi: need_num(b, "hi")?, solo: !flag(b, "mute", false) };
            if b.hi <= b.lo {
                bail!("a band goes from lo to a higher hi, in Hz");
            }
            Some(b)
        }
        None => None,
    };
    let zones_too = a.get("zones").and_then(|v| v.as_array()).into_iter().flatten();
    let from: Vec<PathBuf> = std::iter::once(a).chain(zones_too).flat_map(|v| ["path", "wave_path"].map(|k| str_arg(v, k))).flatten().map(PathBuf::from).collect();
    // (a name without .wav gets it)
    let named = str_arg(a, "save").map(|p| if p.to_lowercase().ends_with(".wav") { p.to_string() } else { format!("{p}.wav") });
    let save = named.map(|p| wav_path(Path::new(&p), &from, &c.daw.project)).transpose()?;
    let (place, midi) = (flag(a, "place", true), flag(a, "midi", false));
    if !place && !midi && save.is_none() {
        bail!("nothing to do with the result: place, midi or save");
    }
    let target = Arc::new(raw.target().map_err(|e| anyhow!("{e}"))?);
    let at = |k: &str, d: usize| num(a, k).filter(|v| v.is_finite()).map_or(d, |s| (s.max(0.0) * target.sr) as usize);
    let range = (at("from", 0), at("to", target.len()).min(target.len()));
    if range.1 < range.0 + 64 {
        bail!("from and to are seconds into the target, which is {:.2} s long", target.secs());
    }
    let song = flag(a, "follow_song", true).then(|| c.daw.audikus_song(&src));
    let r = Request { target, wave: wave.clone(), zones, setup: setup.clone(), band, range, song };
    Ok(Running { of, src, wave: wave.name(), setup, band, place, midi, save, from, mute: flag(a, "mute", true), level: flag(a, "match_level", true), job: Job::start(r, Default::default(), || {}) })
}

pub fn audikus(c: &mut Ctx, a: &Value) -> Result<Value> {
    let mut g = JOB.lock().unwrap_or_else(|e| e.into_inner());
    if flag(a, "cancel", false) {
        // (dropping the job stops it)
        return Ok(json!(if g.take().is_some() { "stopped" } else { "nothing was running" }));
    }
    let of = match (a.get("clip").and_then(|v| v.as_u64()), str_arg(a, "path")) {
        (Some(_), Some(_)) => bail!("either clip or path, not both"),
        (Some(id), _) => format!("clip {id}"),
        (_, Some(p)) => p.to_string(),
        _ => bail!("clip (an id) or path is missing"),
    };
    if let Some(r) = g.as_ref().filter(|r| r.of != of) {
        bail!("Audikus is still working on {}: wait for it, or cancel it", r.of);
    }
    if g.is_none() {
        *g = Some(start(c, a, of)?);
    }
    let r = g.as_ref().ok_or_else(|| anyhow!("nothing is running"))?;
    // headless there is no window to keep drawing: wait for it
    let done = if c.headless { Some(r.job.wait()) } else { r.job.take() };
    let Some(done) = done else {
        return Ok(json!({ "status": "rendering", "progress": (r.job.fraction() * 100.0).round(), "note": "call audikus again with the same clip or path in a little while" }));
    };
    let Some(r) = g.take() else { bail!("nothing is running") };
    drop(g);
    let out: Rendered = done.map_err(|e| anyhow!("{e}"))?;
    let mut v = json!({ "status": "done", "waveform": out.osc.note, "seconds": out.mix.duration_secs(), "clipped": out.clipped });
    if let Some(m) = out.close {
        v["spectral_match_percent"] = json!((m.spectral * 10.0).round() / 10.0);
        v["waveform_snr_db"] = json!((m.snr * 10.0).round() / 10.0);
    }
    if let Some(p) = &r.save {
        let k = &r.setup.knobs;
        for f in out.files(p, k.stems) {
            wav_path(&f, &r.from, &c.daw.project)?;
        }
        v["files"] = json!(out.save(p, k.bits, k.stems).map_err(|e| anyhow!("{e}"))?);
    }
    if r.midi {
        match c.daw.audikus_notes(&r.src, &out, r.setup.knobs.midi_poly as usize, r.band) {
            Some((t, n)) => v["midi"] = json!({ "track": t, "notes": n }),
            None => v["midi"] = json!("no notes found"),
        }
    }
    if r.place {
        let (t, say) = c.daw.place_audikus(&r.src, &out, &r.wave, r.level, r.mute);
        (v["track"], v["note"]) = (json!(t), json!(say));
    }
    Ok(v)
}
