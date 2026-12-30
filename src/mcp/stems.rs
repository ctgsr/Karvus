//! MCP: stem separation (`crate::separate`).

use super::tools::*;
use crate::daw::stems::StemSource;
use crate::separate::{self, Job, StemModel, catalog};
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use std::sync::Mutex;

/// The separation running, for a clip.
struct Running {
    src: StemSource,
    clip: u64,
    keep: Option<Vec<String>>,
    mute: bool,
    model: String,
    job: Job,
}
static JOB: Mutex<Option<Running>> = Mutex::new(None);

/// The models there are; `download` gets one of Karvus's (duo, vocals, six) or of UVR's list.
pub fn separation_models(c: &mut Ctx, a: &Value) -> Result<Value> {
    let dl = &mut c.daw.transcribe.downloads;
    if let Some(n) = str_arg(a, "download") {
        separate::refresh();
        let uvr = catalog::find(n);
        // (asking how far it is must not start a failed one over without saying so)
        if let Some(e) = uvr.and_then(|i| dl.take_uvr_error(i)) {
            bail!("the download failed: {e}. Call again to try again");
        }
        let own = StemModel::ALL.into_iter().find(|m| format!("{m:?}").eq_ignore_ascii_case(n));
        match (own, uvr) {
            (Some(m), _) => dl.start(m),
            (None, Some(i)) if !dl.uvr(i).busy && !catalog::all()[i].installed(&separate::found()) => dl.start_uvr(i),
            (None, Some(_)) => {}
            (None, None) => bail!("there is no model called {n}: search lists them"),
        }
        let busy = |dl: &mut crate::models::Downloads| match (own, uvr) {
            (Some(m), _) => dl.get(m).busy(),
            (_, Some(i)) => dl.uvr(i).busy,
            _ => false,
        };
        while c.headless && busy(dl) {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        let failed = match (own, uvr) {
            (Some(m), _) => Some(dl.get(m)).filter(|j| j.phase() == crate::models::Phase::Failed).map(|j| j.error()),
            (_, Some(i)) => dl.uvr(i).error,
            _ => None,
        };
        if let Some(e) = failed {
            bail!("the download failed: {e}");
        }
    }
    let all = separate::scan();
    let list: Vec<Value> = all
        .iter()
        .map(|f| match &f.config {
            Ok(_) => json!({ "model": f.name, "stems": f.stems() }),
            Err(e) => json!({ "model": f.name, "cannot_run": e }),
        })
        .collect();
    let offers: Vec<Value> = StemModel::ALL
        .iter()
        .map(|m| {
            let j = dl.get(*m);
            let mut v = json!({ "download": format!("{m:?}").to_lowercase(), "name": m.label(), "about": m.help(), "mb": m.entry().bytes / 1_000_000, "installed": m.path().exists() || all.iter().any(|f| f.name == m.label()) });
            if j.busy() {
                v["downloading_percent"] = json!((j.progress() * 100.0).round());
            }
            v
        })
        .collect();
    // UVR's whole list only when asked for: it is long
    let uvr: Option<Vec<Value>> = str_arg(a, "search").map(|w| {
        (0..catalog::all().len())
            .filter(|i| catalog::all()[*i].matches(w))
            .map(|i| {
                let m = &catalog::all()[i];
                let s = dl.uvr(i);
                let mut v = json!({ "name": m.label(), "for": m.kind, "network": m.net, "runs_here": m.runs(), "mb": m.bytes() / 1_000_000, "license": m.license, "about": m.about, "installed": m.installed(&all) });
                if s.busy {
                    v["downloading_percent"] = json!((s.done as f64 / s.total.max(1) as f64 * 100.0).round());
                }
                v
            })
            .collect()
    });
    Ok(json!({ "uvr_models": uvr, "installed": list, "can_download": offers, "folder": separate::dir() }))
}

pub fn separate_stems(c: &mut Ctx, a: &Value) -> Result<Value> {
    let clip = id_arg(a, "clip")?;
    let mut g = JOB.lock().unwrap_or_else(|e| e.into_inner());
    if a.get("cancel").and_then(|v| v.as_bool()).unwrap_or(false) {
        // (dropping the job stops it)
        return Ok(json!(if g.take().is_some() { "stopped" } else { "nothing was running" }));
    }
    if g.as_ref().is_some_and(|r| r.clip != clip) {
        bail!("another clip is being separated (clip {}): wait for it, or cancel it", g.as_ref().map_or(0, |r| r.clip));
    }
    if g.is_none() {
        c.daw.finish_clips();
        let src = StemSource::of_clip(c.daw, clip).ok_or_else(|| anyhow!("no audio clip {clip}"))?;
        let all = separate::scan();
        let m = separate::pick(&all, str_arg(a, "model"))?.clone();
        if let Err(e) = &m.config {
            bail!("{}: {e}", m.name);
        }
        let keep = match a.get("stems").filter(|v| !v.is_null()) {
            Some(v) => {
                let names = m.stems();
                let l = v.as_array().filter(|l| !l.is_empty()).ok_or_else(|| anyhow!("stems is a list of names"))?;
                Some(l.iter().map(|s| names.iter().find(|n| s.as_str().is_some_and(|s| n.eq_ignore_ascii_case(s))).cloned().ok_or_else(|| anyhow!("{} makes {}, not {s}", m.name, names.join(", ")))).collect::<Result<Vec<_>>>()?)
            }
            None => None,
        };
        *g = Some(Running { clip, keep, mute: a.get("mute").and_then(|v| v.as_bool()).unwrap_or(true), model: m.name.clone(), job: Job::start(src.audio(), m, crate::settings::get().transcribe_gpu), src });
    }
    let r = g.as_ref().ok_or_else(|| anyhow!("nothing is running"))?;
    // headless there is no window to keep drawing: wait for it
    let done = if c.headless { r.job.rx.recv().map_err(|_| anyhow!("the separation stopped"))? } else {
        match r.job.rx.try_recv() {
            Ok(d) => d,
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                let phase = r.job.phase.lock().map(|p| p.clone()).unwrap_or_default();
                return Ok(json!({ "status": "separating", "progress": (r.job.fraction() * 100.0).round(), "phase": phase, "note": "call separate_stems again with the same clip in a little while" }));
            }
            Err(_) => Err(anyhow!("the separation stopped")),
        }
    };
    let Some(r) = g.take() else { bail!("nothing is running") };
    drop(g);
    let s = done?;
    let stems = s.stems.into_iter().filter(|x| r.keep.as_ref().is_none_or(|k| k.contains(&x.0))).collect();
    let p = c.daw.place_stems(&r.src, stems, r.mute);
    Ok(json!({
        "status": "done",
        "model": r.model,
        "ran_on": s.device,
        "tracks": p.tracks.iter().map(|(id, n)| json!({ "track": id, "stem": n })).collect::<Vec<_>>(),
        "silent": p.silent,
    }))
}
