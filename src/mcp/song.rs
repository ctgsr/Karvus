//! More MCP tools: the timeline (loop, markers, tempo changes), clips, routing, effects in
//! place, instruments of a rack, automation and modulators, freeze and bounce.

use super::tools::*;
use crate::daw::automation::{pan_to_norm, vol_to_norm, Lane, Lfo, Point, Route, SParam, Target};
use crate::daw::clipshift::{Engine, STRETCH};
use crate::daw::project::{ClipData, InstKind, Marker, PluginSlot, Project, TrackKind, TrackSend};
use crate::daw::tempo::{SigPoint, TempoPoint};
use crate::daw::{BounceFrom, DawState};
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};

fn flag(a: &Value, k: &str) -> Option<bool> {
    a.get(k).and_then(|v| v.as_bool())
}

/// A number that may be left out, but not be nonsense or outside `lo..=hi`.
fn within(a: &Value, k: &str, lo: f64, hi: f64) -> Result<Option<f64>> {
    match a.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_f64().filter(|v| (lo..=hi).contains(v)).map(Some).ok_or_else(|| anyhow!("{k} is a number from {lo} to {hi}")),
    }
}

fn need_track(d: &DawState, a: &Value, k: &str) -> Result<u64> {
    track_of(d, a.get(k).unwrap_or(&Value::Null))
}

fn list<'a>(a: &'a Value, k: &str) -> Result<Option<&'a Vec<Value>>> {
    match a.get(k) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v.as_array().map(Some).ok_or_else(|| anyhow!("{k} must be a list")),
    }
}

const FAR: f64 = 1e6;

// ---- timeline

pub fn set_loop(c: &mut Ctx, a: &Value) -> Result<Value> {
    let p = &mut c.daw.project;
    let start = within(a, "start", 0.0, FAR)?.unwrap_or(p.loop_start);
    let end = within(a, "end", 0.0, FAR)?.unwrap_or(p.loop_end);
    let on = flag(a, "on").unwrap_or(true);
    if on && end <= start {
        bail!("the loop's end must be after its start");
    }
    (p.loop_start, p.loop_end, p.loop_on) = (start, end, on);
    Ok(json!({ "start": start, "end": end, "on": on }))
}

pub fn set_markers(c: &mut Ctx, a: &Value) -> Result<Value> {
    let l = list(a, "markers")?.ok_or_else(|| anyhow!("markers is missing"))?;
    let new: Vec<(f64, String)> = l.iter().enumerate().map(|(i, m)| Ok((within(m, "beat", 0.0, FAR)?.ok_or_else(|| anyhow!("a marker has no beat"))?, str_arg(m, "name").map_or_else(|| format!("Marker {}", i + 1), str::to_string)))).collect::<Result<_>>()?;
    let p = &mut c.daw.project;
    let mut out = Vec::new();
    for (beat, name) in new {
        out.push(Marker { id: p.new_id(), beat, name });
    }
    out.sort_by(|a, b| a.beat.total_cmp(&b.beat));
    p.markers = out;
    Ok(json!({ "markers": p.markers.len() }))
}

/// The tempo and signature changes `set_tempo` was given (none: as they are).
pub fn tempo_changes(p: &Project, a: &Value) -> Result<crate::daw::tempo::TempoMap> {
    let mut map = p.tempo_map.clone();
    if let Some(l) = list(a, "changes")? {
        let point = |v: &Value| Ok(TempoPoint { beat: within(v, "beat", 0.0, FAR)?.filter(|b| *b > 0.0).ok_or_else(|| anyhow!("a tempo change has a beat above 0 (bpm is the tempo at the start)"))?, bpm: within(v, "bpm", 10.0, 999.0)?.ok_or_else(|| anyhow!("a tempo change has no bpm"))?, ramp: flag(v, "ramp").unwrap_or(false) });
        map.points = l.iter().map(point).collect::<Result<_>>()?;
    }
    if let Some(l) = list(a, "signatures")? {
        let sig = |v: &Value| {
            let den = v.get("den").map_or(Some(4), |d| d.as_u64()).filter(|d| [1, 2, 4, 8, 16, 32].contains(d));
            let num = v.get("num").and_then(|n| n.as_u64()).filter(|n| (1..=32).contains(n));
            let (Some(num), Some(den)) = (num, den) else { bail!("a signature has num 1-32 and den 1, 2, 4, 8, 16 or 32") };
            Ok(SigPoint { beat: within(v, "beat", 0.0, FAR)?.ok_or_else(|| anyhow!("a signature has no beat"))?, num: num as u32, den: den as u32 })
        };
        map.sigs = l.iter().map(sig).collect::<Result<_>>()?;
    }
    map.normalise();
    Ok(map)
}

pub fn set_project(c: &mut Ctx, a: &Value) -> Result<Value> {
    let vol = within(a, "master_volume", 0.0, 2.0)?;
    let ks = super::pitch::read_scale(a, c.daw.project.key_scale)?;
    let p = &mut c.daw.project;
    p.master_volume = vol.map_or(p.master_volume, |v| v as f32);
    p.key_scale = ks;
    p.metronome = flag(a, "metronome").unwrap_or(p.metronome);
    if vol.is_some() {
        c.daw.take_over(Target::MasterVolume);
    }
    Ok(json!("changed"))
}

// ---- clips

pub fn set_clip(c: &mut Ctx, a: &Value) -> Result<Value> {
    let id = id_arg(a, "clip")?;
    let gain = within(a, "gain", 0.0, 8.0)?;
    let key = within(a, "key", 0.0, 9.0)?;
    let fades = [("fade_in", "fade_in_curve"), ("fade_out", "fade_out_curve")].map(|(l, k)| Ok::<_, anyhow::Error>((within(a, l, 0.0, FAR)?, within(a, k, -1.0, 1.0)?)));
    let [fin, fout] = fades;
    let (fin, fout) = (fin?, fout?);
    let moves: Vec<(&str, &Value)> = ["vibrato", "scratch"].iter().filter_map(|k| a.get(*k).filter(|v| !v.is_null()).map(|v| (*k, v))).collect();
    let pitch = within(a, "pitch", -48.0, 48.0)?;
    let stretch = within(a, "stretch", *STRETCH.start(), *STRETCH.end())?;
    let formants = flag(a, "keep_formants");
    let engine: Option<Engine> = str_arg(a, "engine").map(|e| serde_json::from_value(json!(e)).map_err(|_| anyhow!("engine is one of {:?}", Engine::ALL))).transpose()?;
    let reverse = flag(a, "reverse");
    let flip: Option<Option<crate::video::model::FlipMode>> = match str_arg(a, "flip") {
        None => None,
        Some(f) if f.eq_ignore_ascii_case("track") => Some(None),
        Some(f) => Some(Some(serde_json::from_value(json!(f)).map_err(|_| anyhow!("flip is Track or one of {:?}", crate::video::model::FlipMode::ALL))?)),
    };
    if reverse.is_some() && c.daw.project.is_film_sound(id) {
        bail!("this sound belongs to a clip of the film: reverse that one (edit_film)");
    }
    let shift = reverse.is_some() || pitch.is_some() || stretch.is_some() || formants.is_some() || engine.is_some();
    if shift {
        if c.daw.project.clip(id).is_some_and(|(t, _)| t.frozen.is_some()) {
            bail!("the clip's track is frozen: unfreeze it first");
        }
        if c.daw.project.is_film_sound(id) && (stretch.is_some() || engine == Some(Engine::Tape)) {
            bail!("this sound belongs to a clip of the film: set the speed there (edit_film)");
        }
        if engine == Some(Engine::Tape) && pitch.is_some() && stretch.is_some() {
            bail!("a tape's pitch and speed are one: give pitch or stretch");
        }
    }
    let sound = shift || gain.is_some() || !moves.is_empty() || [fin, fout].iter().any(|f| f.0.is_some() || f.1.is_some());
    let clip = c.daw.project.clip_mut(id).ok_or_else(|| anyhow!("no clip {id}"))?;
    let len = clip.len;
    match &mut clip.data {
        ClipData::Audio(x) => {
            if !moves.is_empty() {
                let mut v = serde_json::to_value(&x.moves)?;
                for (k, patch) in moves {
                    if !patch.is_object() {
                        bail!("{k} is an object, like {}", v[k]);
                    }
                    if let Some(u) = unknown_key(&v[k], patch, k) {
                        bail!("a clip has no setting {u}");
                    }
                    crate::presets::merge(&mut v[k], patch);
                }
                x.moves = serde_json::from_value(v).map_err(|e| anyhow!("bad settings: {e}"))?;
                x.moves.scratch.sort();
            }
            x.gain = gain.map_or(x.gain, |g| g as f32);
            for (f, (l, k)) in [(&mut x.fade_in, fin), (&mut x.fade_out, fout)] {
                f.len = l.unwrap_or(f.len).min(len);
                f.curve = k.map_or(f.curve, |k| k as f32);
            }
        }
        ClipData::Midi(_) if sound => bail!("pitch, stretch, reverse, gain, fades, vibrato and scratch are for audio clips; notes have velocities, and the sampler has the others"),
        ClipData::Midi(_) => {}
    }
    if let Some(n) = str_arg(a, "name") {
        clip.name = n.to_string();
    }
    clip.flip = flip.unwrap_or(clip.flip);
    if reverse.is_some_and(|r| c.daw.project.clip(id).and_then(|(_, x)| x.shift()).is_some_and(|s| s.back != r)) {
        c.daw.reverse_clips(&[id]);
    }
    if shift {
        c.daw.shift_clips(&[id], |mut s| {
            s.formants = formants.unwrap_or(s.formants);
            s = engine.map_or(s, |e| s.with_engine(e));
            s = pitch.map_or(s, |p| s.with_cents(p * 100.0));
            stretch.map_or(s, |x| s.with_stretch(x))
        });
    }
    if let Some(k) = key {
        c.daw.set_clip_key(id, k as u8);
    }
    Ok(json!("changed"))
}

pub fn make_unique(c: &mut Ctx, a: &Value) -> Result<Value> {
    let ids: Vec<u64> = a.get("clips").and_then(|v| v.as_array()).ok_or_else(|| anyhow!("clips (a list of clip ids) is missing"))?.iter().map(|v| v.as_u64().filter(|id| c.daw.project.clip(*id).is_some()).ok_or_else(|| anyhow!("no clip {v}"))).collect::<Result<_>>()?;
    let first = *ids.first().ok_or_else(|| anyhow!("clips is empty"))?;
    c.daw.status = None;
    let n = c.daw.make_clips_unique(&ids, first);
    if n == 0 {
        bail!("{}", c.daw.status.take().unwrap_or_else(|| "nothing to unlink".into()));
    }
    Ok(json!({ "unlinked": n }))
}

pub fn split_clip(c: &mut Ctx, a: &Value) -> Result<Value> {
    let id = id_arg(a, "clip")?;
    let at = need_num(a, "at")?;
    let (tid, clip) = c.daw.project.tracks.iter().find_map(|t| t.clips.iter().find(|x| x.id == id).map(|x| (t.id, x.clone()))).ok_or_else(|| anyhow!("no clip {id} in the arrangement"))?;
    if clip.start + 1e-6 >= at || clip.end() - 1e-6 <= at {
        bail!("beat {at} isn't inside the clip ({} to {})", clip.start, clip.end());
    }
    Ok(json!({ "clips": [id, c.daw.split_one(tid, &clip, at)] }))
}

pub fn duplicate_clips(c: &mut Ctx, a: &Value) -> Result<Value> {
    let ids: Vec<u64> = list(a, "clips")?.ok_or_else(|| anyhow!("clips is missing"))?.iter().map(|v| v.as_u64().ok_or_else(|| anyhow!("clips are ids"))).collect::<Result<_>>()?;
    let times = within(a, "times", 1.0, 256.0)?.unwrap_or(1.0) as usize;
    let linked = flag(a, "linked").unwrap_or(true);
    let to = opt_track(c.daw, a)?;
    let mut src = Vec::new();
    for id in &ids {
        let (t, x) = c.daw.project.tracks.iter().find_map(|t| t.clips.iter().find(|x| x.id == *id).map(|x| (t.id, x.clone()))).ok_or_else(|| anyhow!("no clip {id} in the arrangement"))?;
        let on = to.unwrap_or(t);
        let kind = c.daw.project.track(on).map(|t| t.kind);
        if kind != Some(if x.is_midi() { TrackKind::Instrument } else { TrackKind::Audio }) {
            bail!("clip {id} can't go on that track");
        }
        src.push((on, x));
    }
    if src.is_empty() || src.len() * times > 10_000 {
        bail!("from 1 to 10000 copies at a time");
    }
    let from = src.iter().map(|x| x.1.start).fold(f64::MAX, f64::min);
    let till = src.iter().map(|x| x.1.end()).fold(0.0, f64::max);
    let at = within(a, "at", 0.0, FAR)?.unwrap_or(till);
    let every = within(a, "every", 0.001, FAR)?.unwrap_or(till - from);
    let mut made = Vec::new();
    for i in 0..times {
        // copies of one pattern stay copies of each other, also when they leave the old one
        let mut own = std::collections::HashMap::new();
        for (on, x) in &src {
            let mut n = c.daw.fresh_clip(x);
            n.id = c.daw.project.new_id();
            n.start = at + i as f64 * every + x.start - from;
            if !linked && n.pattern != 0 {
                n.pattern = *own.entry(n.pattern).or_insert_with(|| c.daw.project.new_id());
            }
            made.push(n.id);
            if let Some(t) = c.daw.project.track_mut(*on) {
                t.clips.push(n);
            }
        }
    }
    Ok(json!({ "clips": made }))
}

pub fn import_midi(c: &mut Ctx, a: &Value) -> Result<Value> {
    use crate::daw::midi_import as m;
    let path = existing_path(a, "path")?;
    let at = within(a, "at", 0.0, FAR)?.unwrap_or(0.0);
    let track = opt_track(c.daw, a)?;
    if track.is_some_and(|t| c.daw.project.track(t).is_none_or(|t| t.kind != TrackKind::Instrument)) {
        bail!("MIDI goes on an instrument track");
    }
    let f = m::read(&path)?;
    let name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    match track {
        Some(t) => Ok(json!({ "clip": m::import_clip(c.daw, &f, &name, t, at).ok_or_else(|| anyhow!("couldn't add the clip"))? })),
        None => Ok(json!({ "tracks": m::import_tracks(c.daw, &f, &name, at) })),
    }
}

// ---- routing, effects, racks

pub fn set_send(c: &mut Ctx, a: &Value) -> Result<Value> {
    let (from, to) = (need_track(c.daw, a, "track")?, need_track(c.daw, a, "to")?);
    let amount = within(a, "amount", 0.0, 4.0)?;
    let p = &mut c.daw.project;
    if p.track(to).is_none_or(|t| t.kind != TrackKind::Group) {
        bail!("sends go to group tracks");
    }
    let remove = flag(a, "remove").unwrap_or(false);
    // whether the group's sound comes back to the track (through outputs and sends)
    let (mut seen, mut next) = (vec![to], 0);
    while next < seen.len() {
        let Some(t) = p.track(seen[next]) else { break };
        let on: Vec<u64> = t.sends.iter().map(|s| s.to).chain(p.parent_of(t.id)).filter(|x| !seen.contains(x)).collect();
        seen.extend(on);
        next += 1;
    }
    if !remove && seen.contains(&from) {
        bail!("that send would make a loop");
    }
    let id = p.new_id();
    let sends = &mut p.track_mut(from).ok_or_else(|| anyhow!("no such track"))?.sends;
    if remove {
        let n = sends.len();
        sends.retain(|s| s.to != to);
        if sends.len() == n {
            bail!("there is no such send");
        }
        return Ok(json!("removed"));
    }
    if !sends.iter().any(|s| s.to == to) {
        sends.push(TrackSend { id, to, amount: 0.5, pre: false, enabled: true });
    }
    let s = sends.iter_mut().find(|s| s.to == to).ok_or_else(|| anyhow!("no send"))?;
    s.amount = amount.map_or(s.amount, |v| v as f32);
    s.pre = flag(a, "pre").unwrap_or(s.pre);
    s.enabled = flag(a, "on").unwrap_or(s.enabled);
    Ok(json!({ "amount": s.amount, "pre": s.pre, "on": s.enabled }))
}

/// The chain an effect is in, and its place there.
fn chain_of(p: &mut Project, id: u64) -> Option<(&mut Vec<PluginSlot>, usize)> {
    let tracks = p.tracks.iter_mut().flat_map(|t| std::iter::once(&mut t.fx).chain(t.clips.iter_mut().map(|c| &mut c.fx)));
    std::iter::once(&mut p.master_fx).chain(tracks).find_map(|l| l.iter().position(|s| s.id == id).map(|i| (l, i)))
}

pub fn set_effect(c: &mut Ctx, a: &Value) -> Result<Value> {
    let id = id_arg(a, "effect")?;
    let mix = within(a, "mix", 0.0, 1.0)?;
    let place = within(a, "position", 0.0, 1e4)?;
    let side = match a.get("sidechain") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(v) => Some(Some(track_of(c.daw, v)?)),
    };
    let (l, i) = chain_of(&mut c.daw.project, id).ok_or_else(|| anyhow!("no effect {id}"))?;
    let s = &mut l[i];
    if side.flatten().is_some() {
        let takes = match &s.builtin {
            Some(b) => crate::plugins::builtin::takes_sidechain(b.desc.id),
            None => crate::plugins::caps(&s.plugin).takes_sidechain,
        };
        if !takes {
            bail!("{} has no sidechain input", s.name);
        }
    }
    let mut cabinet = Value::Null;
    if str_arg(a, "cabinet").is_some() {
        use crate::plugins::builtin::amp;
        let Some(sh) = s.builtin.as_ref().filter(|b| b.desc.id == amp::DESC.id) else { bail!("{} has no cabinet", s.name) };
        sh.set_data(amp::cabinet_file(&existing_path(a, "cabinet")?)?);
        sh.set(amp::CABINET, amp::OWN as f32);
        cabinet = json!(amp::cabinet_name(&sh.data()));
    }
    s.sidechain = side.unwrap_or(s.sidechain);
    s.enabled = flag(a, "on").unwrap_or(s.enabled);
    s.mix = mix.map_or(s.mix, |v| v as f32);
    if let Some(to) = place {
        let s = l.remove(i);
        l.insert((to as usize).min(l.len()), s);
    }
    Ok(json!({ "chain": l.iter().map(|s| json!({ "id": s.id, "name": s.name, "on": s.enabled })).collect::<Vec<_>>(), "cabinet": cabinet }))
}

pub fn set_soundfont(c: &mut Ctx, a: &Value) -> Result<Value> {
    use crate::plugins::builtin::sfplayer::{self, Choice};
    let (t, id) = (need_track(c.daw, a, "track")?, id_arg(a, "instrument")?);
    let slot = c.daw.project.track(t).and_then(|t| t.instruments.iter().find(|s| s.id == id)).ok_or_else(|| anyhow!("no instrument {id} on that track"))?;
    let sh = match &slot.kind {
        InstKind::Plugin(p) => p.builtin.clone().filter(|s| s.desc.id == sfplayer::ID),
        _ => None,
    };
    let sh = sh.ok_or_else(|| anyhow!("that instrument isn't a SoundFont player"))?;
    let now = Choice::of(&sh.data());
    let path = match str_arg(a, "path") {
        Some(p) => std::path::absolute(p)?,
        None => now.as_ref().map(|c| c.path.clone()).ok_or_else(|| anyhow!("it has no file yet: give a path"))?,
    };
    let bank = crate::soundfont::load(&path).map_err(|e| anyhow!("{}: {e}", path.display()))?;
    let same = now.filter(|n| n.path == path).and_then(|n| bank.programs.iter().find(|p| (p.bank, p.number) == (n.bank, n.number)));
    let p = match str_arg(a, "program") {
        Some(w) => {
            let number = w.split_once(':').and_then(|(b, n)| Some((b.trim().parse::<u16>().ok()?, n.trim().parse::<u16>().ok()?)));
            let l = w.to_lowercase();
            let by = |f: &dyn Fn(&str) -> bool| bank.programs.iter().find(|p| f(&p.name.to_lowercase()));
            match number {
                Some(n) => bank.programs.iter().find(|p| (p.bank, p.number) == n),
                None => by(&|n| n.trim() == l.trim()).or_else(|| by(&|n| n.contains(l.trim()))),
            }
            .ok_or_else(|| anyhow!("no instrument {w} in that file"))?
        }
        None => same.unwrap_or(&bank.programs[0]),
    };
    let to = Choice { path, bank: p.bank, number: p.number }.data();
    if *sh.data() != to {
        sh.set_data(to);
        c.daw.snap_dirty = true;
    }
    let words = str_arg(a, "search").unwrap_or_default().to_lowercase();
    let list: Vec<_> = bank.programs.iter().filter(|p| p.name.to_lowercase().contains(&words)).take(300).map(|p| format!("{}:{} {}", p.bank, p.number, p.name)).collect();
    Ok(json!({ "plays": format!("{}:{} {}", p.bank, p.number, p.name), "instruments": list, "in_all": bank.programs.len(), "missing_samples": bank.missing.len() }))
}

pub fn set_instrument(c: &mut Ctx, a: &Value) -> Result<Value> {
    let (t, id) = (need_track(c.daw, a, "track")?, id_arg(a, "instrument")?);
    let (vol, pan, semis) = (within(a, "volume", 0.0, 4.0)?, within(a, "pan", -1.0, 1.0)?, within(a, "transpose", -96.0, 96.0)?);
    let key = |k: &str| a.get(k).filter(|v| !v.is_null()).map(parse_key).transpose();
    let (lo, hi) = (key("key_low")?, key("key_high")?);
    let place = within(a, "position", 0.0, 1e4)?;
    let rack = &mut c.daw.project.track_mut(t).ok_or_else(|| anyhow!("no such track"))?.instruments;
    let i = rack.iter().position(|s| s.id == id).ok_or_else(|| anyhow!("no instrument {id} on that track"))?;
    let s = &mut rack[i];
    let (lo, hi) = (lo.unwrap_or(s.key_lo), hi.unwrap_or(s.key_hi));
    if lo > hi {
        bail!("key_low is above key_high");
    }
    (s.key_lo, s.key_hi) = (lo, hi);
    if let Some(m) = flag(a, "mpe") {
        if !s.can_mpe() {
            bail!("mpe is for plugins; Karvus's own instruments follow every note's pitch as it is");
        }
        s.mpe = m;
    }
    if let Some(n) = within(a, "copies", 1.0, crate::plugins::copies::MOST as f64)? {
        if n > 1.0 && !s.can_mpe() {
            bail!("copies are for plugins; Karvus's own instruments follow every note's pitch as it is");
        }
        s.copies = n as u8;
        s.mpe &= s.copies < 2;
    }
    if let Some(r) = within(a, "bend_range", 1.0, 48.0)? {
        s.bend_range = r as u8;
    }
    if let Some(m) = flag(a, "makes_notes") {
        if m && !s.can_mpe() {
            bail!("makes_notes is for plugins that send MIDI");
        }
        s.feeds = m;
    }
    if let Some(m) = flag(a, "mts_esp") {
        if !s.can_mpe() {
            bail!("mts_esp is for plugins; Karvus's own instruments follow every note's pitch as it is");
        }
        if m && !crate::plugins::mts::installed() {
            bail!("MTS-ESP isn't installed on this computer");
        }
        s.mts = m;
    }
    s.enabled = flag(a, "on").unwrap_or(s.enabled);
    s.volume = vol.map_or(s.volume, |v| v as f32);
    s.pan = pan.map_or(s.pan, |v| v as f32);
    s.transpose = semis.map_or(s.transpose, |v| v.round() as i32);
    if let Some(to) = place {
        let s = rack.remove(i);
        rack.insert((to as usize).min(rack.len()), s);
    }
    for (set, target) in [(vol.is_some(), Target::SlotVolume(t, id)), (pan.is_some(), Target::SlotPan(t, id))] {
        if set {
            c.daw.take_over(target);
        }
    }
    Ok(json!("changed"))
}

pub fn remove_instrument(c: &mut Ctx, a: &Value) -> Result<Value> {
    let (t, id) = (need_track(c.daw, a, "track")?, id_arg(a, "instrument")?);
    if c.daw.project.track(t).is_none_or(|t| t.instruments.iter().all(|s| s.id != id)) {
        bail!("no instrument {id} on that track");
    }
    c.daw.remove_instrument(t, id);
    Ok(json!("removed"))
}

// ---- automation

pub fn target_arg() -> Value {
    json!({
        "type": "object",
        "description": "What moves: {\"kind\": \"master_volume\"} | {\"kind\": \"track_volume\" or \"track_pan\", \"track\"} | {\"kind\": \"instrument_volume\" or \"instrument_pan\", \"track\", \"instrument\"} | {\"kind\": \"param\", \"device\" (an effect or plugin instrument), \"param\" (name or index)} | {\"kind\": \"sampler\", \"track\", \"instrument\" (default the first sampler), \"param\": Volume, Pan, Pitch, Filter cutoff, Filter resonance, Attack, Decay, Sustain, Release, Sample start, Vibrato depth, Vibrato rate or Glide} | {\"kind\": \"video_fx\", \"track\", \"effect\", \"param\"}",
        "properties": { "kind": { "type": "string", "enum": ["master_volume", "track_volume", "track_pan", "track_version", "instrument_volume", "instrument_pan", "param", "sampler", "video_fx"] }, "track": { "type": ["integer", "string"] }, "instrument": { "type": "integer" }, "device": { "type": "integer" }, "effect": { "type": "integer" }, "param": { "type": ["integer", "string"] } },
        "required": ["kind"]
    })
}

/// Which of `names` a parameter is, by index or name.
fn named(v: Option<&Value>, names: &[&str]) -> Result<usize> {
    let v = v.ok_or_else(|| anyhow!("param is missing"))?;
    let i = v.as_u64().map(|i| i as usize).filter(|i| *i < names.len());
    i.or_else(|| v.as_str().and_then(|s| names.iter().position(|n| n.eq_ignore_ascii_case(s.trim())))).ok_or_else(|| anyhow!("no parameter {v}; there are: {}", names.iter().take(60).copied().collect::<Vec<_>>().join(", ")))
}

fn target(d: &DawState, v: &Value) -> Result<Target> {
    let p = &d.project;
    let slot = |t: u64| -> Result<u64> {
        let id = id_arg(v, "instrument")?;
        p.track(t).and_then(|t| t.instruments.iter().find(|s| s.id == id)).map(|s| s.id).ok_or_else(|| anyhow!("no instrument {id} on that track"))
    };
    Ok(match str_arg(v, "kind").unwrap_or("") {
        "master_volume" => Target::MasterVolume,
        "track_volume" => Target::TrackVolume(need_track(d, v, "track")?),
        "track_version" => Target::Version(need_track(d, v, "track")?),
        "track_pan" => Target::TrackPan(need_track(d, v, "track")?),
        "instrument_volume" => need_track(d, v, "track").and_then(|t| Ok(Target::SlotVolume(t, slot(t)?)))?,
        "instrument_pan" => need_track(d, v, "track").and_then(|t| Ok(Target::SlotPan(t, slot(t)?)))?,
        "param" => {
            let id = id_arg(v, "device")?;
            let track = if p.master_fx.iter().any(|s| s.id == id) { None } else { Some(p.tracks.iter().find(|t| p.plugin_slot(Some(t.id), id).is_some()).ok_or_else(|| anyhow!("no plugin device {id}"))?.id) };
            let s = p.plugin_slot(track, id).ok_or_else(|| anyhow!("no plugin device {id}"))?;
            let index = param_index(s, v.get("param").ok_or_else(|| anyhow!("param is missing"))?)?;
            Target::Param { track, plugin: id, index: index as u32 }
        }
        "sampler" => {
            let track = need_track(d, v, "track")?;
            let rack = &p.track(track).ok_or_else(|| anyhow!("no such track"))?.instruments;
            let want = v.get("instrument").and_then(|v| v.as_u64());
            let s = rack.iter().find(|s| s.sampler().is_some() && want.is_none_or(|w| w == s.id)).ok_or_else(|| anyhow!("no such sampler on that track"))?;
            Target::Sampler { track, slot: s.id, param: named(v.get("param"), &SParam::ALL.map(|x| x.name()))? as u8 }
        }
        "video_fx" => {
            let (track, fx) = (need_track(d, v, "track")?, id_arg(v, "effect")?);
            let f = p.track(track).and_then(|t| t.video.fx.iter().find(|f| f.id == fx)).ok_or_else(|| anyhow!("no video effect {fx} on that track"))?;
            let names: Vec<&str> = f.kind.params().iter().map(|d| d.name).collect();
            Target::VideoFx { track, fx, param: named(v.get("param"), &names)? as u32 }
        }
        k => bail!("no kind of target called {k:?}"),
    })
}

/// A target as `target` reads it.
fn describe(p: &Project, t: Target) -> Value {
    match t {
        Target::MasterVolume => json!({ "kind": "master_volume" }),
        Target::TrackVolume(t) => json!({ "kind": "track_volume", "track": t }),
        Target::Version(t) => json!({ "kind": "track_version", "track": t }),
        Target::TrackPan(t) => json!({ "kind": "track_pan", "track": t }),
        Target::SlotVolume(t, s) => json!({ "kind": "instrument_volume", "track": t, "instrument": s }),
        Target::SlotPan(t, s) => json!({ "kind": "instrument_pan", "track": t, "instrument": s }),
        Target::Param { track, plugin, index } => {
            let name = p.plugin_slot(track, plugin).and_then(|s| match &s.builtin {
                Some(b) => b.desc.params.get(index as usize).map(|x| x.name.to_string()),
                None => s.plugin.lock().param_info(index as usize).map(|x| x.name.to_string()),
            });
            json!({ "kind": "param", "device": plugin, "param": name.map_or(json!(index), Value::from) })
        }
        Target::VideoFx { track, fx, param } => json!({ "kind": "video_fx", "track": track, "effect": fx, "param": param }),
        Target::Sampler { track, slot, param } => json!({ "kind": "sampler", "track": track, "instrument": slot, "param": SParam::of(param).map(|x| x.name()) }),
    }
}

/// A value in the target's own unit as 0..1.
fn norm(p: &Project, t: Target, v: f64) -> Result<f32> {
    let dev = crate::plugins::builtin::to_norm;
    Ok(match t {
        Target::MasterVolume | Target::TrackVolume(_) | Target::SlotVolume(..) => vol_to_norm(v as f32),
        Target::Version(_) => crate::daw::trigger::version_norm(v.clamp(0.0, 8.0) as u8),
        Target::TrackPan(_) | Target::SlotPan(..) => pan_to_norm(v as f32),
        Target::Param { track, plugin, index } => {
            let s = p.plugin_slot(track, plugin).ok_or_else(|| anyhow!("no such device"))?;
            let d = s.builtin.as_ref().and_then(|b| b.desc.params.get(index as usize)).ok_or_else(|| anyhow!("real values are for Karvus devices; give 0..1"))?;
            dev(d, v as f32) as f32
        }
        Target::VideoFx { track, fx, param } => {
            let f = p.track(track).and_then(|t| t.video.fx.iter().find(|f| f.id == fx)).ok_or_else(|| anyhow!("no such effect"))?;
            dev(f.kind.params().get(param as usize).ok_or_else(|| anyhow!("no such parameter"))?, v as f32) as f32
        }
        Target::Sampler { param, .. } => SParam::of(param).ok_or_else(|| anyhow!("no such parameter"))?.to_norm(v),
    })
}

pub fn get_automation(c: &mut Ctx, _: &Value) -> Result<Value> {
    let p = &c.daw.project;
    let mods = p.automation.lfos.iter().map(|l| {
        let mut v = serde_json::to_value(l)?;
        v["routes"] = l.routes.iter().map(|r| json!({ "target": describe(p, r.target), "amount": r.amount, "base": r.base })).collect();
        Ok(v)
    });
    Ok(json!({
        "lanes": p.automation.lanes.iter().map(|l| json!({ "target": describe(p, l.target), "lane": l.id, "on": l.enabled, "points": l.points, "clips": l.clips })).collect::<Vec<_>>(),
        "patterns": p.automation.patterns,
        "modulators": mods.collect::<Result<Vec<_>>>()?,
    }))
}

/// Points as the tools give them.
fn points_arg(p: &Project, t: Target, l: &[Value], real: bool) -> Result<Vec<Point>> {
    l.iter()
        .map(|v| {
            let value = need_num(v, "value")?;
            let value = if real { norm(p, t, value)? } else { within(v, "value", 0.0, 1.0)?.unwrap_or(0.0) as f32 };
            let ease = v.get("ease").map(|e| serde_json::from_value(e.clone()).map_err(|_| anyhow!("no ease {e}"))).transpose()?.unwrap_or_default();
            Ok(Point { beat: within(v, "beat", 0.0, FAR)?.ok_or_else(|| anyhow!("a point has no beat"))?, value, curve: within(v, "curve", -1.0, 1.0)?.unwrap_or(0.0) as f32, ease })
        })
        .collect()
}

pub fn set_automation(c: &mut Ctx, a: &Value) -> Result<Value> {
    let t = target(c.daw, a.get("target").ok_or_else(|| anyhow!("target is missing"))?)?;
    let p = &mut c.daw.project;
    if flag(a, "remove").unwrap_or(false) {
        let n = p.automation.lanes.len();
        p.automation.lanes.retain(|l| l.target != t);
        if p.automation.lanes.len() == n {
            bail!("that isn't automated");
        }
        c.daw.prune_auto_patterns();
        return Ok(json!("removed"));
    }
    let real = flag(a, "real").unwrap_or(false);
    let points = list(a, "points")?.map(|l| points_arg(p, t, l, real));
    let points = points.transpose()?;
    let au = &mut p.automation;
    if !au.lanes.iter().any(|l| l.target == t) {
        if points.as_ref().is_none_or(|p| p.is_empty()) {
            bail!("points is missing");
        }
        let id = au.new_id();
        au.lanes.push(Lane { id, target: t, enabled: true, clips: Vec::new(), points: Vec::new() });
    }
    let l = au.lanes.iter_mut().find(|l| l.target == t).ok_or_else(|| anyhow!("no lane"))?;
    if let Some(new) = points {
        if flag(a, "append").unwrap_or(false) {
            // (a point on the beat of an old one takes its place)
            l.points.retain(|o| new.iter().all(|n| (n.beat - o.beat).abs() > 1e-6));
            l.points.extend(new);
        } else {
            l.points = new;
        }
        l.sort();
    }
    l.enabled = flag(a, "on").unwrap_or(l.enabled);
    Ok(json!({ "points": l.points.len(), "on": l.enabled }))
}

/// Automation clips: make one, change one, or edit the pattern it plays.
pub fn set_automation_clip(c: &mut Ctx, a: &Value) -> Result<Value> {
    use crate::daw::autoclip::{AutoClip, ClipEdit, MIN_LEN};
    let d = &mut *c.daw;
    let old = a.get("clip").filter(|v| !v.is_null()).map(|_| id_arg(a, "clip")).transpose()?;
    if let Some(id) = old {
        if d.project.automation.clip(id).is_none() {
            bail!("no automation clip {id}");
        }
        if flag(a, "remove").unwrap_or(false) {
            d.delete_auto_clip(id);
            return Ok(json!("removed"));
        }
        if flag(a, "to_points").unwrap_or(false) {
            d.auto_clip_to_points(id);
            return Ok(json!("turned into points of its lane"));
        }
    }
    let t = match old.and_then(|id| d.project.automation.clip(id)) {
        Some((lane, _)) => d.project.automation.lanes.iter().find(|l| l.id == lane).map(|l| l.target).ok_or_else(|| anyhow!("no lane"))?,
        None => target(d, a.get("target").ok_or_else(|| anyhow!("target is missing (or clip, to change one)"))?)?,
    };
    // everything is read before anything changes
    let real = flag(a, "real").unwrap_or(false);
    let points = list(a, "points")?.map(|l| points_arg(&d.project, t, l, real)).transpose()?;
    let len = within(a, "len", MIN_LEN, FAR)?;
    let pattern_len = within(a, "pattern_len", MIN_LEN, FAR)?;
    let edit = ClipEdit { start: within(a, "start", 0.0, FAR)?, len, offset: within(a, "offset", 0.0, FAR)?, looped: flag(a, "looped"), muted: flag(a, "muted") };
    let pattern = a.get("pattern").filter(|v| !v.is_null()).map(|_| id_arg(a, "pattern")).transpose()?;
    if let Some(p) = pattern.filter(|p| d.project.automation.pattern(*p).is_none()) {
        bail!("no automation pattern {p}");
    }
    let rows = d.project.session.scenes.len();
    let scene = a.get("scene").filter(|v| !v.is_null()).map(|v| v.as_u64().map(|r| r as usize).filter(|r| *r < rows).ok_or_else(|| anyhow!("scene is a row of the session from 0"))).transpose()?;
    if let Some(r) = scene {
        if t.track().and_then(|t| d.project.track(t)?.slots.get(r)?.as_ref()).is_none() {
            bail!("that track has no session clip in scene {r}");
        }
    }
    let id = match old {
        Some(id) => {
            if flag(a, "unique").unwrap_or(false) {
                d.unlink_auto_clip(id);
            }
            if let Some(p) = pattern {
                if let Some(k) = d.project.automation.clip_mut(id) {
                    k.pattern = p;
                }
                d.prune_auto_patterns();
            }
            id
        }
        None => {
            let start = edit.start.ok_or_else(|| anyhow!("start is missing"))?;
            let had = d.project.automation.lane_for(t).is_some();
            if !had {
                // (without a point: nothing counts but the clips, whose last value stays)
                let id = d.project.automation.new_id();
                d.project.automation.lanes.push(Lane { id, target: t, enabled: true, clips: Vec::new(), points: Vec::new() });
            }
            let lane = d.project.automation.lane_for(t).map(|l| l.id).ok_or_else(|| anyhow!("no lane"))?;
            let new = if flag(a, "from_points").unwrap_or(false) {
                d.points_to_auto_clip(lane, start, start + len.ok_or_else(|| anyhow!("len is missing"))?)
            } else if let Some(p) = pattern {
                let plen = d.project.automation.pattern(p).map_or(4.0, |p| p.len);
                d.put_auto_clip(lane, AutoClip { pattern: p, start, len: len.unwrap_or(plen), looped: true, ..Default::default() })
            } else {
                d.add_auto_clip(lane, start, len.or(pattern_len).unwrap_or(4.0))
            };
            new.ok_or_else(|| anyhow!("there is no automation to make a clip of"))?
        }
    };
    d.edit_auto_clip(id, edit);
    let pid = d.project.automation.clip(id).map(|c| c.1.pattern).ok_or_else(|| anyhow!("no clip"))?;
    if let Some(p) = d.project.automation.pattern_mut(pid) {
        if let Some(l) = pattern_len {
            p.len = l;
        }
        if let Some(n) = str_arg(a, "name") {
            p.name = n.to_string();
        }
        if let Some(new) = points {
            p.points = new;
            p.points.sort_by(|a, b| a.beat.total_cmp(&b.beat));
        }
    }
    let times = a.get("times").and_then(|v| v.as_u64()).unwrap_or(0).min(1000);
    let (mut copies, mut last) = (Vec::new(), id);
    for _ in 0..times {
        last = d.duplicate_auto_clip(last).ok_or_else(|| anyhow!("no clip"))?;
        copies.push(last);
    }
    let session = scene.and_then(|r| d.auto_to_slot(id, r));
    d.snap_dirty = true;
    let k = d.project.automation.clip(id).map(|c| c.1.clone());
    Ok(json!({ "clip": id, "pattern": pid, "is": k, "copies": copies, "plays_with_scene": session }))
}

pub fn set_modulator(c: &mut Ctx, a: &Value) -> Result<Value> {
    let old = match a.get("modulator").filter(|v| !v.is_null()) {
        Some(_) => {
            let id = id_arg(a, "modulator")?;
            Some(c.daw.project.automation.lfos.iter().find(|l| l.id == id).cloned().ok_or_else(|| anyhow!("no modulator {id}"))?)
        }
        None => None,
    };
    if flag(a, "remove").unwrap_or(false) {
        let id = old.ok_or_else(|| anyhow!("modulator (an id) is missing"))?.id;
        c.daw.project.automation.lfos.retain(|l| l.id != id);
        return Ok(json!("removed"));
    }
    let new = old.is_none();
    let mut l = old.unwrap_or_default();
    if let Some(patch) = a.get("settings").filter(|v| !v.is_null()) {
        let mut patch = patch.as_object().cloned().ok_or_else(|| anyhow!("settings must be an object"))?;
        if let Some(s) = patch.remove("source") {
            l.source = if s.is_null() { None } else { Some(track_of(c.daw, &s)?) };
        }
        let mut v = serde_json::to_value(&l)?;
        for (k, x) in patch {
            if k == "id" || k == "routes" || v.get(&k).is_none() {
                bail!("a modulator has no setting {k}");
            }
            v[&k] = x;
        }
        l = serde_json::from_value(v).map_err(|e| anyhow!("bad settings: {e}"))?;
        if l.steps.is_empty() || l.steps.len() > 64 {
            bail!("a modulator has 1 to 64 steps");
        }
        l.steps.iter_mut().for_each(|s| *s = s.clamp(0.0, 1.0));
        l.beats = l.beats.clamp(1.0 / 64.0, 4096.0);
        l.hz = l.hz.clamp(0.001, 100.0);
        for v in [&mut l.phase, &mut l.skew, &mut l.sustain, &mut l.glide] {
            *v = v.clamp(0.0, 1.0);
        }
        for v in [&mut l.attack, &mut l.decay, &mut l.release, &mut l.delay, &mut l.fade] {
            *v = v.clamp(0.0, 600.0);
        }
    }
    if let Some(r) = list(a, "routes")? {
        l.routes = r
            .iter()
            .map(|r| {
                let t = target(c.daw, r.get("target").ok_or_else(|| anyhow!("a route has no target"))?)?;
                let base = within(r, "base", 0.0, 1.0)?.map(|v| v as f32).or_else(|| c.daw.project.target_value(t)).unwrap_or(0.5);
                Ok(Route { target: t, amount: within(r, "amount", -1.0, 1.0)?.unwrap_or(0.5) as f32, base })
            })
            .collect::<Result<_>>()?;
    }
    let au = &mut c.daw.project.automation;
    if new {
        l.id = au.new_id();
        au.lfos.push(l.clone());
    } else if let Some(x) = au.lfos.iter_mut().find(|x| x.id == l.id) {
        *x = Lfo { ..l.clone() };
    }
    Ok(json!({ "modulator": l.id }))
}

// ---- freeze, bounce, renders

/// Headless, `job` is waited for; in the window it goes on in the background.
fn wait(c: &mut Ctx, busy: impl Fn(&DawState) -> bool) -> bool {
    while c.headless && busy(c.daw) {
        std::thread::sleep(std::time::Duration::from_millis(20));
        c.daw.update(false);
    }
    busy(c.daw)
}

fn said(c: &Ctx) -> anyhow::Error {
    anyhow!(c.daw.status.clone().unwrap_or_else(|| "it didn't work".into()))
}

pub fn freeze_track(c: &mut Ctx, a: &Value) -> Result<Value> {
    let t = need_track(c.daw, a, "track")?;
    if !flag(a, "on").unwrap_or(true) {
        c.daw.unfreeze_track(t);
        return Ok(json!("unfrozen"));
    }
    if c.daw.freeze.is_some() {
        bail!("a freeze is already running");
    }
    c.daw.freeze_track(t);
    if c.daw.freeze.is_none() {
        return Err(said(c));
    }
    if wait(c, |d| d.freeze.is_some()) {
        return Ok(json!("freezing in the background; get_project shows frozen when it's done"));
    }
    if c.daw.project.track(t).is_none_or(|t| t.frozen.is_none()) {
        return Err(said(c));
    }
    Ok(json!("frozen"))
}

pub fn bounce_track(c: &mut Ctx, a: &Value) -> Result<Value> {
    let t = need_track(c.daw, a, "track")?;
    let from = match str_arg(a, "from").unwrap_or("inserts") {
        "inserts" => BounceFrom::Inserts,
        "fader" => BounceFrom::Fader,
        "mix" => BounceFrom::Mix,
        x => bail!("from is inserts, fader or mix, not {x}"),
    };
    if c.daw.bounce.is_some() {
        bail!("a bounce is already running");
    }
    let before: Vec<u64> = c.daw.project.tracks.iter().map(|t| t.id).collect();
    c.daw.bounce_track(t, from, flag(a, "video_only").unwrap_or(false));
    if c.daw.bounce.is_none() {
        return Err(said(c));
    }
    if wait(c, |d| d.bounce.is_some()) {
        return Ok(json!("bouncing in the background; the new track shows in get_project when it's done"));
    }
    let new = c.daw.project.tracks.iter().find(|t| !before.contains(&t.id)).map(|t| t.id);
    new.map(|t| json!({ "track": t })).ok_or_else(|| said(c))
}

pub fn turn_clips(c: &mut Ctx, a: &Value) -> Result<Value> {
    use crate::daw::clipnotes::{Sound, Take};
    let take = match list(a, "clips")? {
        Some(v) => {
            let ids = v.iter().map(|v| v.as_u64().filter(|id| c.daw.project.clip(*id).is_some()).ok_or_else(|| anyhow!("{v} is not a clip id"))).collect::<Result<_>>()?;
            Take::Clips(ids)
        }
        None => Take::Track(need_track(c.daw, a, "track")?),
    };
    let r = match str_arg(a, "to") {
        Some("notes") => c.daw.clips_to_notes(&take),
        Some("clips") => {
            let sound = match str_arg(a, "path") {
                Some(_) => {
                    let path = existing_path(a, "path")?;
                    let (buf, _) = DawState::load_audio(&path, c.daw.engine.sample_rate()).map_err(|e| anyhow!(e))?;
                    Some(Sound { buf, name: path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default(), path: Some(path) })
                }
                None => None,
            };
            c.daw.notes_to_clips(&take, sound)
        }
        _ => bail!("to is notes or clips"),
    };
    let r = r.map_err(|e| anyhow!(e))?;
    Ok(json!({ "tracks": r.tracks, "groups": r.groups, "made": r.made, "left_out": r.lost }))
}

pub fn render_status(c: &mut Ctx, a: &Value) -> Result<Value> {
    use std::sync::atomic::Ordering;
    if let Some(j) = &c.daw.render {
        let cancel = flag(a, "cancel").unwrap_or(false);
        if cancel {
            j.cancel.store(true, Ordering::Relaxed);
        }
        return Ok(json!({ "status": if cancel { "cancelling" } else { "rendering" }, "file": j.out.display().to_string(), "progress": j.progress.load(Ordering::Relaxed) as f32 / 1000.0, "stage": j.stage.lock().clone() }));
    }
    Ok(match &c.daw.last_render {
        Some(Ok(p)) => json!({ "status": "done", "file": p.display().to_string(), "report": c.daw.last_render_report }),
        Some(Err(e)) => json!({ "status": "failed", "error": e }),
        None => json!({ "status": "nothing was rendered" }),
    })
}

/// What `get_project` says about a clip besides its place.
pub fn clip_extras(o: &mut Value, clip: &crate::daw::project::Clip) {
    if clip.key > 0 {
        o["key"] = json!(clip.key);
    }
    if let Some(f) = clip.flip {
        o["flip"] = json!(f);
    }
    if !clip.fx.is_empty() {
        o["effects"] = clip.fx.iter().map(|s| json!({ "id": s.id, "name": s.name, "on": s.enabled })).collect();
    }
    if let ClipData::Audio(x) = &clip.data {
        o["gain"] = json!(x.gain);
        let s = x.shift.want;
        if s.back {
            o["reverse"] = json!(true);
        }
        if !s.in_tune() {
            (o["pitch"], o["stretch"], o["engine"], o["keep_formants"]) = (json!(s.cents / 100.0), json!(s.stretch), json!(s.engine), json!(s.formants));
        }
        if x.moves.active() {
            o["vibrato"] = json!(x.moves.vibrato);
            o["scratch"] = json!(x.moves.scratch);
        }
        for (k, f) in [("fade_in", x.fade_in), ("fade_out", x.fade_out)] {
            if f.len > 0.0 {
                o[k] = json!(f.len);
            }
        }
    }
}

/// And about an instrument of a rack.
pub fn slot_extras(o: &mut Value, s: &crate::daw::project::InstSlot) {
    o["sampler"] = json!(matches!(s.kind, InstKind::Sampler(_)));
    for (k, v, plain) in [("volume", json!(s.volume), s.volume == 1.0), ("pan", json!(s.pan), s.pan == 0.0), ("transpose", json!(s.transpose), s.transpose == 0), ("key_low", json!(s.key_lo), s.key_lo == 0), ("key_high", json!(s.key_hi), s.key_hi == 127)] {
        if !plain {
            o[k] = v;
        }
    }
}
