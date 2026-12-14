//! The MCP tools: what an assistant can do to the project. Each runs on the UI thread's
//! `DawState` (the open project in a running Karvus, or one loaded headless) and is one undo
//! step. Tracks are named by id or by name, notes by MIDI number or note name.

use crate::daw::project::{ClipData, InstKind, Note, TrackKind};
use crate::daw::DawState;
use crate::plugins::PluginRef;
use anyhow::{anyhow, bail, Result};
use serde_json::{json, Value};
use std::path::PathBuf;

/// What the tools work on.
pub struct Ctx<'a> {
    pub daw: &'a mut DawState,
    pub db: &'a mut crate::plugins::db::PluginDb,
    /// No window: renders finish before the call returns.
    pub headless: bool,
}

pub struct Tool {
    pub name: &'static str,
    pub description: &'static str,
    /// JSON schema of the arguments (the "properties" and "required" of an object).
    pub schema: fn() -> Value,
    pub run: fn(&mut Ctx, &Value) -> Result<Value>,
    /// Changes the project (a checkpoint after it, for undo).
    pub edits: bool,
}

fn obj(props: Value, required: &[&str]) -> Value {
    json!({ "type": "object", "properties": props, "required": required })
}

fn track_arg() -> Value {
    json!({ "description": "Track id (number) or name (text)", "type": ["integer", "string"] })
}

fn notes_arg() -> Value {
    json!({
        "type": "array",
        "description": "Notes. key: MIDI number or a name like C5 (middle C is C5 by default, as in FL Studio), F#4, Bb3. start and length are in beats (quarter notes) from the clip start; velocity 1-127 (default 100).",
        "items": { "type": "object", "properties": {
            "key": { "type": ["integer", "string"] },
            "start": { "type": "number" },
            "length": { "type": "number" },
            "velocity": { "type": "integer" }
        }, "required": ["key", "start", "length"] }
    })
}

pub fn all() -> &'static [Tool] {
    static TOOLS: &[Tool] = &[
        Tool { name: "get_project", description: "The open project: tempo, time signature, length, tracks (id, name, kind, volume, mute / solo, instruments, effects, clips) and the master effects.", schema: || obj(json!({}), &[]), run: get_project, edits: false },
        Tool {
            name: "add_track",
            description: "Add a track. kind: instrument (plays MIDI clips through its instruments), audio (plays audio clips) or group (a bus other tracks play into). Returns its id.",
            schema: || obj(json!({ "kind": { "type": "string", "enum": ["instrument", "audio", "group"] }, "name": { "type": "string" } }), &["kind"]),
            run: add_track,
            edits: true,
        },
        Tool { name: "remove_track", description: "Remove a track and its clips.", schema: || obj(json!({ "track": track_arg() }), &["track"]), run: remove_track, edits: true },
        Tool {
            name: "set_track",
            description: "Change a track: name, volume (linear gain, 1 = 0 dB), pan (-1..1), mute, solo, colour (0-11), output (a group track, or null for the master).",
            schema: || obj(json!({ "track": track_arg(), "name": { "type": "string" }, "volume": { "type": "number" }, "pan": { "type": "number" }, "mute": { "type": "boolean" }, "solo": { "type": "boolean" }, "color": { "type": "integer" }, "output": { "type": ["integer", "string", "null"] } }), &["track"]),
            run: set_track,
            edits: true,
        },
        Tool {
            name: "add_midi_clip",
            description: "Add a MIDI clip to an instrument track at a beat (0 = the song start), optionally with notes. Returns the clip id.",
            schema: || obj(json!({ "track": track_arg(), "start": { "type": "number", "description": "Beat" }, "length": { "type": "number", "description": "Beats" }, "name": { "type": "string" }, "notes": notes_arg() }), &["track", "start", "length"]),
            run: add_midi_clip,
            edits: true,
        },
        Tool {
            name: "set_notes",
            description: "Replace (or with append: true, add to) the notes of a MIDI clip. Linked copies of the same pattern follow.",
            schema: || obj(json!({ "clip": { "type": "integer" }, "notes": notes_arg(), "append": { "type": "boolean" } }), &["clip", "notes"]),
            run: set_notes,
            edits: true,
        },
        Tool { name: "get_notes", description: "The notes of a MIDI clip (key as MIDI number and name, start / length in beats, velocity).", schema: || obj(json!({ "clip": { "type": "integer" } }), &["clip"]), run: get_notes, edits: false },
        Tool {
            name: "move_clip",
            description: "Move or resize a clip: start (beat), length (beats), track, mute.",
            schema: || obj(json!({ "clip": { "type": "integer" }, "start": { "type": "number" }, "length": { "type": "number" }, "track": track_arg(), "mute": { "type": "boolean" } }), &["clip"]),
            run: move_clip,
            edits: true,
        },
        Tool { name: "remove_clip", description: "Remove a clip.", schema: || obj(json!({ "clip": { "type": "integer" } }), &["clip"]), run: remove_clip, edits: true },
        Tool {
            name: "add_audio_clip",
            description: "Put an audio or video file on an audio track at a beat (a video's picture shows in the video too). Without a track, a new audio track is made.",
            schema: || obj(json!({ "path": { "type": "string" }, "start": { "type": "number" }, "track": track_arg() }), &["path"]),
            run: add_audio_clip,
            edits: true,
        },
        Tool {
            name: "load_sample",
            description: "Load an audio or video file into a track's sampler (the first one, or a new one), tuned to its detected pitch. The video, if any, is what its notes show.",
            schema: || obj(json!({ "track": track_arg(), "path": { "type": "string" } }), &["track", "path"]),
            run: load_sample,
            edits: true,
        },
        Tool {
            name: "list_plugins",
            description: "Instruments and effects that can be added: Karvus's own devices (id builtin:...) and the installed VST2 / VST3 / CLAP plugins. Filter by a word in the name, vendor or category.",
            schema: || obj(json!({ "query": { "type": "string" }, "instruments": { "type": "boolean", "description": "Only instruments (true) or only effects (false)" } }), &[]),
            run: list_plugins,
            edits: false,
        },
        Tool {
            name: "add_instrument",
            description: "Add an instrument to an instrument track's rack: plugin is a device id (builtin:karvus.trio), a plugin's name, or \"sampler\".",
            schema: || obj(json!({ "track": track_arg(), "plugin": { "type": "string" } }), &["track", "plugin"]),
            run: add_instrument,
            edits: true,
        },
        Tool {
            name: "add_effect",
            description: "Add an effect at the end of a track's insert chain (no track: the master). plugin is a device id (builtin:karvus.reverb) or a plugin's name. Returns the effect id.",
            schema: || obj(json!({ "track": track_arg(), "plugin": { "type": "string" } }), &["plugin"]),
            run: add_effect,
            edits: true,
        },
        Tool { name: "remove_effect", description: "Remove an effect from a track's chain (no track: the master).", schema: || obj(json!({ "track": track_arg(), "effect": { "type": "integer" } }), &["effect"]), run: remove_effect, edits: true },
        Tool {
            name: "get_params",
            description: "Parameters of a device: an effect (by its id) or an instrument slot (by its id), with index, name, normalised value 0..1 and the value as shown.",
            schema: || obj(json!({ "device": { "type": "integer" }, "filter": { "type": "string" } }), &["device"]),
            run: get_params,
            edits: false,
        },
        Tool {
            name: "set_param",
            description: "Set a device parameter by index or name. value is normalised 0..1, or for Karvus devices with real: true in the parameter's own unit (Hz, dB, ms…).",
            schema: || obj(json!({ "device": { "type": "integer" }, "param": { "type": ["integer", "string"] }, "value": { "type": "number" }, "real": { "type": "boolean" } }), &["device", "param", "value"]),
            run: set_param,
            edits: true,
        },
        Tool {
            name: "set_tempo",
            description: "Set the starting tempo (BPM) and / or time signature (beats per bar).",
            schema: || obj(json!({ "bpm": { "type": "number" }, "beats_per_bar": { "type": "integer" } }), &[]),
            run: set_tempo,
            edits: true,
        },
        Tool {
            name: "transport",
            description: "play, stop, or seek to a beat (in a running Karvus; headless there is nothing to hear).",
            schema: || obj(json!({ "action": { "type": "string", "enum": ["play", "stop", "seek"] }, "beat": { "type": "number" } }), &["action"]),
            run: transport,
            edits: false,
        },
        Tool { name: "undo", description: "Undo the last change.", schema: || obj(json!({}), &[]), run: |c, _| {
            c.daw.undo();
            Ok(json!("undone"))
        }, edits: false },
        Tool { name: "redo", description: "Redo the last undone change.", schema: || obj(json!({}), &[]), run: |c, _| {
            c.daw.redo();
            Ok(json!("redone"))
        }, edits: false },
        Tool {
            name: "save",
            description: "Save the project (to path, a .karvus file, or where it was saved before).",
            schema: || obj(json!({ "path": { "type": "string" } }), &[]),
            run: save,
            edits: false,
        },
        Tool {
            name: "render",
            description: "Render the song to a file. The extension picks the format: wav, flac, mp3, ogg, opus (audio) or mp4, webm, mov (video with the mixdown). range: song (default) or loop.",
            schema: || obj(json!({ "path": { "type": "string" }, "range": { "type": "string", "enum": ["song", "loop"] } }), &["path"]),
            run: render,
            edits: false,
        },
    ];
    TOOLS
}

pub fn find(name: &str) -> Option<&'static Tool> {
    all().iter().find(|t| t.name == name)
}

/// Run a tool; an editing tool leaves one undo step.
pub fn call(ctx: &mut Ctx, name: &str, args: &Value) -> Result<Value> {
    let tool = find(name).ok_or_else(|| anyhow!("no tool named {name}"))?;
    if tool.edits {
        ctx.daw.checkpoint();
    }
    let r = (tool.run)(ctx, args);
    if tool.edits {
        ctx.daw.snap_dirty = true;
        ctx.daw.checkpoint();
    }
    r
}

// ---- arguments

fn str_arg<'a>(a: &'a Value, k: &str) -> Option<&'a str> {
    a.get(k).and_then(|v| v.as_str())
}

fn num(a: &Value, k: &str) -> Option<f64> {
    a.get(k).and_then(|v| v.as_f64())
}

fn need_num(a: &Value, k: &str) -> Result<f64> {
    num(a, k).filter(|v| v.is_finite()).ok_or_else(|| anyhow!("{k} (a number) is missing"))
}

fn id_arg(a: &Value, k: &str) -> Result<u64> {
    a.get(k).and_then(|v| v.as_u64()).ok_or_else(|| anyhow!("{k} (an id) is missing"))
}

/// A track by id or name.
fn track_of(d: &DawState, v: &Value) -> Result<u64> {
    if let Some(id) = v.as_u64() {
        if d.project.track(id).is_some() {
            return Ok(id);
        }
        bail!("no track with id {id}");
    }
    if let Some(name) = v.as_str() {
        if let Some(t) = d.project.tracks.iter().find(|t| t.name == name).or_else(|| d.project.tracks.iter().find(|t| t.name.eq_ignore_ascii_case(name))) {
            return Ok(t.id);
        }
        bail!("no track named {name}");
    }
    bail!("track must be an id or a name")
}

fn opt_track(d: &DawState, a: &Value) -> Result<Option<u64>> {
    match a.get("track") {
        None | Some(Value::Null) => Ok(None),
        Some(v) => track_of(d, v).map(Some),
    }
}

/// A file path from the caller: made absolute, and it must exist.
fn existing_path(a: &Value, k: &str) -> Result<PathBuf> {
    let p = PathBuf::from(str_arg(a, k).ok_or_else(|| anyhow!("{k} (a path) is missing"))?);
    let p = if p.is_absolute() { p } else { std::env::current_dir()?.join(p) };
    if !p.is_file() {
        bail!("{} is not a file", p.display());
    }
    Ok(p)
}

/// A note name (C5, F#4, Bb3, in the naming set in Settings) or a MIDI number.
pub fn parse_key(v: &Value) -> Result<u8> {
    if let Some(n) = v.as_i64() {
        return u8::try_from(n).ok().filter(|n| *n < 128).ok_or_else(|| anyhow!("key {n} is outside 0-127"));
    }
    let s = v.as_str().ok_or_else(|| anyhow!("key must be a number or a note name"))?.trim();
    let mut ch = s.chars();
    let letter = ch.next().ok_or_else(|| anyhow!("empty note name"))?.to_ascii_uppercase();
    let mut pc: i32 = match letter {
        'C' => 0,
        'D' => 2,
        'E' => 4,
        'F' => 5,
        'G' => 7,
        'A' => 9,
        'B' => 11,
        _ => bail!("{s} is not a note name"),
    };
    let rest: String = ch.collect();
    let mut oct = rest.as_str();
    for (sym, d) in [("#", 1), ("s", 1), ("b", -1)] {
        if let Some(r) = oct.strip_prefix(sym) {
            pc += d;
            oct = r;
        }
    }
    let octave: i32 = oct.parse().map_err(|_| anyhow!("{s}: no octave number"))?;
    let conv = crate::settings::get().note_names;
    let midi = conv.note_to_midi(0, octave) + pc;
    u8::try_from(midi).ok().filter(|m| *m < 128).ok_or_else(|| anyhow!("{s} is outside the MIDI range"))
}

fn parse_notes(v: Option<&Value>) -> Result<Vec<Note>> {
    let Some(v) = v else { return Ok(Vec::new()) };
    let list = v.as_array().ok_or_else(|| anyhow!("notes must be a list"))?;
    let mut out = Vec::with_capacity(list.len());
    for n in list {
        let key = parse_key(n.get("key").ok_or_else(|| anyhow!("a note has no key"))?)?;
        let start = need_num(n, "start")?.max(0.0);
        let len = need_num(n, "length")?;
        if len <= 0.0 {
            bail!("a note's length must be above 0");
        }
        let vel = n.get("velocity").and_then(|v| v.as_u64()).unwrap_or(100).clamp(1, 127) as u8;
        out.push(Note { start, len, key, vel, ..Default::default() });
    }
    Ok(out)
}

/// A plugin by `builtin:ID`, a device's id or name, or an installed plugin's name.
fn plugin_of(db: &mut crate::plugins::db::PluginDb, name: &str) -> Result<PluginRef> {
    if let Some(id) = name.strip_prefix("builtin:") {
        return crate::plugins::builtin::find(id).map(|d| crate::plugins::builtin::plugin_ref(&d)).ok_or_else(|| anyhow!("no Karvus device {id}"));
    }
    let entries = db.entries();
    let lower = name.to_lowercase();
    let hit = entries.iter().find(|e| e.r.name == name || e.r.sub_id.as_deref() == Some(name)).or_else(|| entries.iter().find(|e| e.r.name.to_lowercase() == lower)).or_else(|| entries.iter().find(|e| e.r.name.to_lowercase().contains(&lower)));
    hit.map(|e| e.r.clone()).ok_or_else(|| anyhow!("no plugin called {name} (list_plugins shows them)"))
}

fn kind_name(k: TrackKind) -> &'static str {
    match k {
        TrackKind::Instrument => "instrument",
        TrackKind::Audio => "audio",
        TrackKind::Group => "group",
    }
}

// ---- tools

fn get_project(c: &mut Ctx, _: &Value) -> Result<Value> {
    let d = &c.daw;
    let p = &d.project;
    let conv = crate::settings::get().note_names;
    let fx = |list: &Vec<crate::daw::project::PluginSlot>| list.iter().map(|s| json!({ "id": s.id, "name": s.name, "on": s.enabled, "mix": s.mix })).collect::<Vec<_>>();
    let tracks: Vec<Value> = p
        .tree(false)
        .into_iter()
        .filter_map(|(id, _)| p.track(id))
        .map(|t| {
            json!({
                "id": t.id, "name": t.name, "kind": kind_name(t.kind), "volume": t.volume, "pan": t.pan,
                "mute": t.mute, "solo": t.solo, "color": t.color,
                "output": t.parent,
                "instruments": t.instruments.iter().map(|s| json!({ "id": s.id, "name": s.name(), "on": s.enabled })).collect::<Vec<_>>(),
                "effects": fx(&t.fx),
                "clips": t.clips.iter().map(|cl| {
                    let mut o = json!({ "id": cl.id, "name": cl.name, "start": cl.start, "length": cl.len, "muted": cl.muted });
                    match &cl.data {
                        ClipData::Midi(n) => {
                            o["type"] = json!("midi");
                            o["notes"] = json!(n.len());
                            o["pattern"] = json!(cl.pattern);
                        }
                        ClipData::Audio(a) => {
                            o["type"] = json!("audio");
                            o["file"] = json!(a.path.as_ref().map(|p| p.display().to_string()));
                        }
                    }
                    o
                }).collect::<Vec<_>>(),
            })
        })
        .collect();
    Ok(json!({
        "name": p.name,
        "path": p.path.as_ref().map(|p| p.display().to_string()),
        "bpm": p.bpm,
        "beats_per_bar": p.beats_per_bar,
        "length_beats": p.song_end(),
        "note_names": format!("{} (middle C = {})", conv.label(), conv.midi_to_name(60)),
        "tracks": tracks,
        "master_effects": fx(&p.master_fx),
        "unsaved": d.unsaved(),
    }))
}

fn add_track(c: &mut Ctx, a: &Value) -> Result<Value> {
    let kind = match str_arg(a, "kind").unwrap_or("instrument") {
        "instrument" => TrackKind::Instrument,
        "audio" => TrackKind::Audio,
        "group" => TrackKind::Group,
        k => bail!("unknown track kind {k}"),
    };
    let id = c.daw.add_track(kind);
    if let (Some(name), Some(t)) = (str_arg(a, "name"), c.daw.project.track_mut(id)) {
        t.name = name.to_string();
    }
    Ok(json!({ "track": id }))
}

fn remove_track(c: &mut Ctx, a: &Value) -> Result<Value> {
    let t = track_of(c.daw, a.get("track").unwrap_or(&Value::Null))?;
    c.daw.remove_track(t);
    Ok(json!("removed"))
}

fn set_track(c: &mut Ctx, a: &Value) -> Result<Value> {
    let tid = track_of(c.daw, a.get("track").unwrap_or(&Value::Null))?;
    let output = match a.get("output") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(v) => Some(Some(track_of(c.daw, v)?)),
    };
    let t = c.daw.project.track_mut(tid).ok_or_else(|| anyhow!("no such track"))?;
    if let Some(n) = str_arg(a, "name") {
        t.name = n.to_string();
    }
    if let Some(v) = num(a, "volume") {
        t.volume = (v as f32).clamp(0.0, 4.0);
    }
    if let Some(v) = num(a, "pan") {
        t.pan = (v as f32).clamp(-1.0, 1.0);
    }
    if let Some(v) = a.get("mute").and_then(|v| v.as_bool()) {
        t.mute = v;
    }
    if let Some(v) = a.get("solo").and_then(|v| v.as_bool()) {
        t.solo = v;
    }
    if let Some(v) = a.get("color").and_then(|v| v.as_u64()) {
        t.color = v as usize % crate::ui::daw::TRACK_COLOR_COUNT;
    }
    if let Some(g) = output {
        if !c.daw.set_track_group(tid, g) {
            bail!("that output is not a group, or would make a loop");
        }
    }
    Ok(json!("changed"))
}

fn add_midi_clip(c: &mut Ctx, a: &Value) -> Result<Value> {
    let t = track_of(c.daw, a.get("track").unwrap_or(&Value::Null))?;
    if c.daw.project.track(t).map(|t| t.kind) != Some(TrackKind::Instrument) {
        bail!("MIDI clips go on instrument tracks");
    }
    let start = need_num(a, "start")?.max(0.0);
    let len = need_num(a, "length")?;
    if len <= 0.0 {
        bail!("length must be above 0");
    }
    let notes = parse_notes(a.get("notes"))?;
    let id = c.daw.add_midi_clip(t, start, len).ok_or_else(|| anyhow!("couldn't add the clip"))?;
    if let Some((tr, i)) = c.daw.project.find_clip_mut(id) {
        let clip = &mut tr.clips[i];
        if let Some(n) = str_arg(a, "name") {
            clip.name = n.to_string();
        }
        clip.data = ClipData::Midi(notes);
    }
    Ok(json!({ "clip": id }))
}

fn midi_notes_mut(d: &mut DawState, clip: u64) -> Result<&mut Vec<Note>> {
    let (t, i) = d.project.find_clip_mut(clip).ok_or_else(|| anyhow!("no clip {clip}"))?;
    match &mut t.clips[i].data {
        ClipData::Midi(n) => Ok(n),
        ClipData::Audio(_) => bail!("clip {clip} is an audio clip"),
    }
}

fn set_notes(c: &mut Ctx, a: &Value) -> Result<Value> {
    let clip = id_arg(a, "clip")?;
    let notes = parse_notes(a.get("notes"))?;
    let append = a.get("append").and_then(|v| v.as_bool()).unwrap_or(false);
    let list = midi_notes_mut(c.daw, clip)?;
    if !append {
        list.clear();
    }
    list.extend(notes);
    list.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.key.cmp(&b.key)));
    let n = list.len();
    // linked copies follow the edited clip
    c.daw.selected_clip = Some(clip);
    c.daw.sync_patterns();
    Ok(json!({ "notes": n }))
}

fn get_notes(c: &mut Ctx, a: &Value) -> Result<Value> {
    let clip = id_arg(a, "clip")?;
    let conv = crate::settings::get().note_names;
    let list = midi_notes_mut(c.daw, clip)?;
    Ok(json!(list.iter().filter(|n| !n.slide).map(|n| json!({ "key": n.key, "name": conv.midi_to_name(n.key as i32), "start": n.start, "length": n.len, "velocity": n.vel })).collect::<Vec<_>>()))
}

fn move_clip(c: &mut Ctx, a: &Value) -> Result<Value> {
    let clip = id_arg(a, "clip")?;
    let to_track = opt_track(c.daw, a)?;
    let (t, i) = c.daw.project.find_clip_mut(clip).ok_or_else(|| anyhow!("no clip {clip}"))?;
    let cl = &mut t.clips[i];
    if let Some(s) = num(a, "start") {
        cl.start = s.max(0.0);
    }
    if let Some(l) = num(a, "length") {
        if l <= 0.0 {
            bail!("length must be above 0");
        }
        cl.len = l;
    }
    if let Some(m) = a.get("mute").and_then(|v| v.as_bool()) {
        cl.muted = m;
    }
    let from = t.id;
    if let Some(to) = to_track.filter(|to| *to != from) {
        let midi = cl.is_midi();
        let kind = c.daw.project.track(to).map(|t| t.kind);
        if (midi && kind != Some(TrackKind::Instrument)) || (!midi && kind != Some(TrackKind::Audio)) {
            bail!("a {} clip can't go on that track", if midi { "MIDI" } else { "audio" });
        }
        let (t, i) = c.daw.project.find_clip_mut(clip).unwrap();
        let moved = t.clips.remove(i);
        c.daw.project.track_mut(to).unwrap().clips.push(moved);
    }
    Ok(json!("moved"))
}

fn remove_clip(c: &mut Ctx, a: &Value) -> Result<Value> {
    let clip = id_arg(a, "clip")?;
    if c.daw.project.clip(clip).is_none() {
        bail!("no clip {clip}");
    }
    c.daw.select_clips(vec![clip]);
    c.daw.delete_clips();
    Ok(json!("removed"))
}

fn add_audio_clip(c: &mut Ctx, a: &Value) -> Result<Value> {
    let path = existing_path(a, "path")?;
    let track = opt_track(c.daw, a)?;
    if let Some(t) = track {
        if c.daw.project.track(t).map(|t| t.kind) != Some(TrackKind::Audio) {
            bail!("audio clips go on audio tracks");
        }
    }
    let sr = c.daw.sr() as u32;
    let (buf, _) = DawState::load_audio(&path, sr).map_err(|e| anyhow!(e))?;
    let name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let beat = num(a, "start").unwrap_or(0.0).max(0.0);
    let id = c.daw.add_audio_clip(track, beat, buf, &name, Some(path.clone()));
    if crate::video::is_video(&path) {
        c.daw.set_target_video(crate::daw::VideoTarget::Clip(id), Some(path));
    }
    Ok(json!({ "clip": id }))
}

fn load_sample(c: &mut Ctx, a: &Value) -> Result<Value> {
    let t = track_of(c.daw, a.get("track").unwrap_or(&Value::Null))?;
    if c.daw.project.track(t).map(|t| t.kind) != Some(TrackKind::Instrument) {
        bail!("samples load into instrument tracks");
    }
    let path = existing_path(a, "path")?;
    let sr = c.daw.sr() as u32;
    let (buf, _) = DawState::load_audio(&path, sr).map_err(|e| anyhow!(e))?;
    let name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let slot = c.daw.project.track(t).and_then(|tr| tr.instruments.iter().find(|s| matches!(s.kind, InstKind::Sampler(_))).map(|s| s.id));
    let id = c.daw.load_sample_into(t, slot, buf, &name, Some(path), None).ok_or_else(|| anyhow!("couldn't load the sample"))?;
    Ok(json!({ "instrument": id }))
}

fn list_plugins(c: &mut Ctx, a: &Value) -> Result<Value> {
    let q = str_arg(a, "query").unwrap_or("").to_lowercase();
    let inst = a.get("instruments").and_then(|v| v.as_bool());
    let list: Vec<Value> = c
        .db
        .entries()
        .iter()
        .filter(|e| q.is_empty() || e.r.name.to_lowercase().contains(&q) || e.vendor.to_lowercase().contains(&q) || e.category.to_lowercase().contains(&q))
        .filter(|e| inst.is_none() || e.instrument == inst)
        .take(200)
        .map(|e| {
            let id = match e.r.format {
                crate::plugins::Format::Builtin => format!("builtin:{}", e.r.sub_id.as_deref().unwrap_or("")),
                _ => e.r.name.clone(),
            };
            json!({ "plugin": id, "name": e.r.name, "vendor": e.vendor, "format": e.r.format.label(), "category": e.category, "instrument": e.instrument })
        })
        .collect();
    Ok(json!(list))
}

fn add_instrument(c: &mut Ctx, a: &Value) -> Result<Value> {
    let t = track_of(c.daw, a.get("track").unwrap_or(&Value::Null))?;
    if c.daw.project.track(t).map(|t| t.kind) != Some(TrackKind::Instrument) {
        bail!("instruments go on instrument tracks");
    }
    let name = str_arg(a, "plugin").ok_or_else(|| anyhow!("plugin is missing"))?;
    let id = if name.eq_ignore_ascii_case("sampler") {
        c.daw.add_sampler(t)
    } else {
        let r = plugin_of(c.db, name)?;
        c.daw.add_instrument_plugin(t, &r)
    };
    id.map(|id| json!({ "instrument": id })).ok_or_else(|| anyhow!(c.daw.status.clone().unwrap_or_else(|| "couldn't add it".into())))
}

fn add_effect(c: &mut Ctx, a: &Value) -> Result<Value> {
    let track = opt_track(c.daw, a)?;
    let name = str_arg(a, "plugin").ok_or_else(|| anyhow!("plugin is missing"))?;
    let r = plugin_of(c.db, name)?;
    let before: Vec<u64> = c.daw.fx_list(track).map(|l| l.iter().map(|s| s.id).collect()).unwrap_or_default();
    c.daw.add_fx(track, &r);
    let new = c.daw.fx_list(track).and_then(|l| l.iter().find(|s| !before.contains(&s.id)).map(|s| s.id));
    // no plugin window popping up for an assistant's change
    if let Some(s) = new.and_then(|id| c.daw.fx_list(track).and_then(|l| l.iter().find(|s| s.id == id))) {
        let mut p = s.plugin.lock();
        if p.editor_open() {
            p.close_editor();
        }
    }
    new.map(|id| json!({ "effect": id })).ok_or_else(|| anyhow!(c.daw.status.clone().unwrap_or_else(|| "couldn't add it".into())))
}

fn remove_effect(c: &mut Ctx, a: &Value) -> Result<Value> {
    let track = opt_track(c.daw, a)?;
    let id = id_arg(a, "effect")?;
    if !c.daw.fx_list(track).is_some_and(|l| l.iter().any(|s| s.id == id)) {
        bail!("no effect {id} there");
    }
    c.daw.remove_fx(track, id);
    Ok(json!("removed"))
}

/// A device (effect, clip effect or plugin instrument) by its id.
fn device(d: &DawState, id: u64) -> Option<crate::daw::project::PluginSlot> {
    let p = &d.project;
    let tracks = p.tracks.iter();
    p.master_fx
        .iter()
        .chain(tracks.clone().flat_map(|t| t.fx.iter()))
        .chain(tracks.clone().flat_map(|t| t.clips.iter().flat_map(|c| c.fx.iter())))
        .find(|s| s.id == id)
        .cloned()
        .or_else(|| {
            tracks.flat_map(|t| t.instruments.iter()).find(|s| s.id == id).and_then(|s| match &s.kind {
                InstKind::Plugin(p) => Some(p.clone()),
                InstKind::Sampler(_) => None,
            })
        })
}

fn get_params(c: &mut Ctx, a: &Value) -> Result<Value> {
    let id = id_arg(a, "device")?;
    let slot = device(c.daw, id).ok_or_else(|| anyhow!("no plugin device {id} (samplers have no parameters here)"))?;
    let f = str_arg(a, "filter").unwrap_or("").to_lowercase();
    let mut out = Vec::new();
    if let Some(sh) = &slot.builtin {
        for (i, pd) in sh.desc.params.iter().enumerate() {
            if f.is_empty() || pd.name.to_lowercase().contains(&f) {
                out.push(json!({ "index": i, "name": pd.name, "value": sh.norm(i), "real": sh.get(i), "min": pd.min, "max": pd.max, "text": sh.text(i) }));
            }
        }
    } else {
        let mut p = slot.plugin.lock();
        for i in 0..p.param_count() {
            let Some(info) = p.param_info(i) else { continue };
            if f.is_empty() || info.name.to_lowercase().contains(&f) {
                out.push(json!({ "index": i, "name": info.name, "value": info.value, "text": p.param_text(i) }));
            }
            if out.len() >= 500 {
                break;
            }
        }
    }
    Ok(json!({ "device": slot.name, "params": out }))
}

fn set_param(c: &mut Ctx, a: &Value) -> Result<Value> {
    let id = id_arg(a, "device")?;
    let slot = device(c.daw, id).ok_or_else(|| anyhow!("no plugin device {id}"))?;
    let v = need_num(a, "value")?;
    let real = a.get("real").and_then(|v| v.as_bool()).unwrap_or(false);
    let pv = a.get("param").ok_or_else(|| anyhow!("param is missing"))?;
    if let Some(sh) = &slot.builtin {
        let i = match (pv.as_u64(), pv.as_str()) {
            (Some(i), _) => i as usize,
            (_, Some(n)) => sh.desc.params.iter().position(|p| p.name.eq_ignore_ascii_case(n)).ok_or_else(|| anyhow!("{} has no parameter {n}", slot.name))?,
            _ => bail!("param must be an index or a name"),
        };
        let pd = sh.desc.params.get(i).ok_or_else(|| anyhow!("no parameter {i}"))?;
        if real {
            sh.set(i, (v as f32).clamp(pd.min.min(pd.max), pd.max.max(pd.min)));
        } else {
            sh.set_norm(i, v.clamp(0.0, 1.0));
        }
        return Ok(json!({ "name": pd.name, "text": sh.text(i) }));
    }
    if real {
        bail!("real values are for Karvus devices; give a normalised 0..1 value");
    }
    let mut p = slot.plugin.lock();
    let i = match (pv.as_u64(), pv.as_str()) {
        (Some(i), _) => i as usize,
        (_, Some(n)) => (0..p.param_count()).find(|i| p.param_info(*i).is_some_and(|x| x.name.eq_ignore_ascii_case(n))).ok_or_else(|| anyhow!("{} has no parameter {n}", slot.name))?,
        _ => bail!("param must be an index or a name"),
    };
    if i >= p.param_count() {
        bail!("no parameter {i}");
    }
    p.set_param(i, v.clamp(0.0, 1.0));
    Ok(json!({ "index": i, "text": p.param_text(i) }))
}

fn set_tempo(c: &mut Ctx, a: &Value) -> Result<Value> {
    let p = &mut c.daw.project;
    if let Some(b) = num(a, "bpm") {
        if !(10.0..=999.0).contains(&b) {
            bail!("bpm must be 10-999");
        }
        p.bpm = b;
    }
    if let Some(n) = a.get("beats_per_bar").and_then(|v| v.as_u64()) {
        if !(1..=32).contains(&n) {
            bail!("beats_per_bar must be 1-32");
        }
        p.beats_per_bar = n as u32;
    }
    Ok(json!({ "bpm": p.bpm, "beats_per_bar": p.beats_per_bar }))
}

fn transport(c: &mut Ctx, a: &Value) -> Result<Value> {
    match str_arg(a, "action").unwrap_or("") {
        "play" => c.daw.play(),
        "stop" => c.daw.stop(),
        "seek" => c.daw.seek_beat(need_num(a, "beat")?.max(0.0)),
        x => bail!("unknown action {x}"),
    }
    Ok(json!({ "beat": c.daw.position_beats(), "playing": c.daw.engine.shared.is_playing() }))
}

fn save(c: &mut Ctx, a: &Value) -> Result<Value> {
    let path = match str_arg(a, "path") {
        Some(p) => {
            let p = PathBuf::from(p);
            let p = if p.is_absolute() { p } else { std::env::current_dir()?.join(p) };
            if p.extension().and_then(|e| e.to_str()) != Some("karvus") {
                bail!("projects are saved as .karvus files");
            }
            p
        }
        None => c.daw.project.path.clone().ok_or_else(|| anyhow!("the project has never been saved: give a path"))?,
    };
    crate::daw::file::save(c.daw, &path)?;
    c.daw.project.path = Some(path.clone());
    c.daw.project.name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    c.daw.mark_saved();
    Ok(json!({ "saved": path.display().to_string() }))
}

fn render(c: &mut Ctx, a: &Value) -> Result<Value> {
    use crate::daw::render::{AudioFormat, Range, VideoFormat, What};
    if c.daw.render.is_some() {
        bail!("a render is already running");
    }
    let path = PathBuf::from(str_arg(a, "path").ok_or_else(|| anyhow!("path is missing"))?);
    let path = if path.is_absolute() { path } else { std::env::current_dir()?.join(path) };
    crate::video::local_output(&path)?;
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    let old = c.daw.project.render.clone();
    let s = &mut c.daw.project.render;
    match ext.as_str() {
        "wav" => (s.what, s.audio) = (What::Audio, if matches!(s.audio, AudioFormat::Wav16 | AudioFormat::Wav24 | AudioFormat::Wav32) { s.audio } else { AudioFormat::Wav24 }),
        "flac" => (s.what, s.audio) = (What::Audio, AudioFormat::Flac),
        "mp3" => (s.what, s.audio) = (What::Audio, AudioFormat::Mp3),
        "ogg" => (s.what, s.audio) = (What::Audio, AudioFormat::Ogg),
        "opus" => (s.what, s.audio) = (What::Audio, AudioFormat::Opus),
        "mp4" => (s.what, s.video) = (What::Video, if matches!(s.video, VideoFormat::Mp4H264 | VideoFormat::Mp4H265) { s.video } else { VideoFormat::Mp4H264 }),
        "webm" => (s.what, s.video) = (What::Video, VideoFormat::WebmVp9),
        "mov" => (s.what, s.video) = (What::Video, VideoFormat::MovProRes),
        _ => bail!("unknown render format .{ext} (wav, flac, mp3, ogg, opus, mp4, webm, mov)"),
    }
    s.range = if str_arg(a, "range") == Some("loop") { Range::Loop } else { Range::Song };
    s.folder = path.parent().map(|p| p.to_path_buf());
    s.name = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    s.stems = false;
    c.daw.start_render();
    // the render settings of the project stay as they were
    c.daw.project.render = old;
    if c.daw.render.is_none() {
        bail!(c.daw.status.clone().or_else(|| c.daw.last_render.clone().and_then(|r| r.err())).unwrap_or_else(|| "the render didn't start".into()));
    }
    if !c.headless {
        return Ok(json!({ "started": path.display().to_string(), "note": "rendering in the background; get_project shows nothing about it, the file appears when done" }));
    }
    while c.daw.render.is_some() {
        std::thread::sleep(std::time::Duration::from_millis(50));
        c.daw.poll_render();
    }
    match c.daw.last_render.clone() {
        Some(Ok(p)) => Ok(json!({ "rendered": p.display().to_string(), "report": c.daw.last_render_report })),
        Some(Err(e)) => bail!("render failed: {e}"),
        None => bail!("render failed"),
    }
}
