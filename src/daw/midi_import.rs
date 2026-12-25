//! Standard MIDI files (.mid): read the notes, tempos and time signatures, and import them
//! as instrument tracks (one per MIDI track and channel) or as one clip.

use super::bend::{self, Point};
use super::pattern::{CcLane, Extras, PRESSURE};
use super::project::{Clip, ClipData, Note, TrackKind};
use super::DawState;
use anyhow::{anyhow, Result};
use crate::plugins::Expr;
use std::path::Path;
use std::sync::Arc;

pub fn is_midi(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("mid") || e.eq_ignore_ascii_case("midi") || e.eq_ignore_ascii_case("smf"))
}

/// The notes of one MIDI track on one channel.
#[derive(Debug, Clone, Default)]
pub struct Part {
    pub name: String,
    pub channel: u8,
    pub program: Option<u8>,
    pub notes: Vec<Note>,
    /// Its controllers over time.
    pub cc: Vec<CcLane>,
}

/// What a channel says besides its notes: (beat, value).
#[derive(Default)]
struct Chan {
    /// In semitones.
    bend: Vec<(f64, f32)>,
    pressure: Vec<(f64, f32)>,
    cc: std::collections::BTreeMap<u8, Vec<(f64, f32)>>,
    rpn: (u8, u8),
    range: f32,
}

/// The part of a channel's line that is under a note.
fn under(line: &[(f64, f32)], n: &Note, cents: f32) -> Vec<Point> {
    let first = line.partition_point(|p| p.0 <= n.start + 1e-9);
    let start = first.checked_sub(1).map(|i| (0.0, line[i].1));
    let v: Vec<(f64, f32)> = start.into_iter().chain(line[first..].iter().take_while(|p| p.0 < n.start + n.len - 1e-9).map(|p| (p.0 - n.start, p.1))).collect();
    bend::from_steps(&v, n.len, cents)
}

/// Gives notes their channel's bends, and in MPE its pressure, slide and pan.
fn with_lines(notes: &mut [Note], c: &Chan, mpe: bool) {
    if c.bend.is_empty() && !mpe {
        return;
    }
    let none = Vec::new();
    for n in notes {
        let mut b = bend::Bend { points: under(&c.bend, n, 2.0), ..Default::default() };
        if mpe {
            for (e, l) in [(Expr::Pressure, &c.pressure), (Expr::Slide, c.cc.get(&74).unwrap_or(&none)), (Expr::Pan, c.cc.get(&10).unwrap_or(&none))] {
                let mut v = under(l, n, 1.0);
                if e == Expr::Pan {
                    v.iter_mut().for_each(|p| p.semis = p.semis * 2.0 - 1.0);
                }
                *b.curve_mut(e) = v;
            }
        }
        // a bend that stays is the note's own pitch
        if let Some(by) = b.points.first().map(|p| p.semis).filter(|by| b.points.iter().all(|p| (p.semis - by).abs() < 1e-4)) {
            n.set_pitch(n.pitch() + by as f64);
            b.points.clear();
        }
        n.bend = b.clean().map(Arc::new);
    }
}

#[derive(Debug, Clone, Default)]
pub struct MidiFile {
    pub format: u16,
    pub ppq: u16,
    /// (beat, bpm), in order.
    pub tempos: Vec<(f64, f64)>,
    /// (beat, numerator, denominator), in order.
    pub signatures: Vec<(f64, u32, u32)>,
    pub parts: Vec<Part>,
    /// Beat of the last event.
    pub end: f64,
}

struct Reader<'a> {
    b: &'a [u8],
    i: usize,
}

impl Reader<'_> {
    fn u8(&mut self) -> Result<u8> {
        let v = *self.b.get(self.i).ok_or_else(|| anyhow!("the file ends early"))?;
        self.i += 1;
        Ok(v)
    }
    fn bytes(&mut self, n: usize) -> Result<&[u8]> {
        let s = self.b.get(self.i..self.i + n).ok_or_else(|| anyhow!("the file ends early"))?;
        self.i += n;
        Ok(s)
    }
    fn u16(&mut self) -> Result<u16> {
        let s = self.bytes(2)?;
        Ok(u16::from_be_bytes([s[0], s[1]]))
    }
    fn u32(&mut self) -> Result<u32> {
        let s = self.bytes(4)?;
        Ok(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
    }
    /// Variable-length quantity.
    fn vlq(&mut self) -> Result<u32> {
        let mut v = 0u32;
        for _ in 0..4 {
            let b = self.u8()?;
            v = (v << 7) | (b & 0x7f) as u32;
            if b & 0x80 == 0 {
                return Ok(v);
            }
        }
        Err(anyhow!("bad variable-length number"))
    }
}

/// General MIDI program names (for track names), by family.
fn gm_family(program: u8) -> &'static str {
    const F: [&str; 16] = ["Piano", "Chromatic perc.", "Organ", "Guitar", "Bass", "Strings", "Ensemble", "Brass", "Reed", "Pipe", "Synth lead", "Synth pad", "Synth FX", "Ethnic", "Percussive", "Sound FX"];
    F[(program / 8) as usize % 16]
}

pub fn parse(bytes: &[u8]) -> Result<MidiFile> {
    let mut r = Reader { b: bytes, i: 0 };
    // RIFF-wrapped MIDI (.rmi)
    if bytes.starts_with(b"RIFF") {
        let at = bytes.windows(4).position(|w| w == b"MThd").ok_or_else(|| anyhow!("no MIDI data in the RIFF file"))?;
        r.i = at;
    }
    if r.bytes(4)? != b"MThd" {
        return Err(anyhow!("not a MIDI file"));
    }
    let hlen = r.u32()? as usize;
    let format = r.u16()?;
    let ntrks = r.u16()?;
    let division = r.u16()?;
    r.i += hlen.saturating_sub(6);
    if division & 0x8000 != 0 {
        return Err(anyhow!("SMPTE-timed MIDI files aren't supported"));
    }
    let ppq = division.max(1);
    let mut f = MidiFile { format, ppq, ..Default::default() };
    for _ in 0..ntrks {
        // skip unknown chunks
        let (id, len) = loop {
            if r.i + 8 > bytes.len() {
                return Ok(finish(f));
            }
            let id: [u8; 4] = r.bytes(4)?.try_into().unwrap();
            let len = r.u32()? as usize;
            if &id == b"MTrk" {
                break (id, len);
            }
            r.i += len;
        };
        let _ = id;
        let end = (r.i + len).min(bytes.len());
        let mut t = Reader { b: &bytes[..end], i: r.i };
        r.i = end;
        let mut tick: u64 = 0;
        let mut status = 0u8;
        let mut name = String::new();
        // per channel: open notes (key -> starts), notes, program
        let mut open: Vec<Vec<Vec<(u64, u8)>>> = vec![vec![Vec::new(); 128]; 16];
        let mut notes: Vec<Vec<Note>> = vec![Vec::new(); 16];
        let mut programs: [Option<u8>; 16] = [None; 16];
        let mut chans: Vec<Chan> = (0..16).map(|_| Chan { range: 2.0, ..Default::default() }).collect();
        let mut mpe = false;
        let beat = |tick: u64| tick as f64 / ppq as f64;
        while t.i < end {
            tick += t.vlq()? as u64;
            let mut b = t.u8()?;
            if b == 0xff {
                let kind = t.u8()?;
                let n = t.vlq()? as usize;
                let data = t.bytes(n)?;
                match kind {
                    0x03 if name.is_empty() => name = String::from_utf8_lossy(data).trim().to_string(),
                    0x51 if n >= 3 => {
                        let us = ((data[0] as u32) << 16) | ((data[1] as u32) << 8) | data[2] as u32;
                        if us > 0 {
                            f.tempos.push((beat(tick), 60_000_000.0 / us as f64));
                        }
                    }
                    0x58 if n >= 2 => f.signatures.push((beat(tick), data[0] as u32, 1u32 << data[1].min(6))),
                    0x2f => break,
                    _ => {}
                }
                f.end = f.end.max(beat(tick));
                continue;
            }
            if b == 0xf0 || b == 0xf7 {
                let n = t.vlq()? as usize;
                t.bytes(n)?;
                continue;
            }
            if b < 0x80 {
                // running status: this byte is the first data byte
                if status == 0 {
                    return Err(anyhow!("running status without a status byte"));
                }
                t.i -= 1;
                b = status;
            } else {
                status = b;
            }
            let ch = (b & 0x0f) as usize;
            match b & 0xf0 {
                0x80 | 0x90 => {
                    let key = t.u8()? & 0x7f;
                    let vel = t.u8()? & 0x7f;
                    if b & 0xf0 == 0x90 && vel > 0 {
                        open[ch][key as usize].push((tick, vel));
                    } else if !open[ch][key as usize].is_empty() {
                        // first in, first out
                        let (start, on) = open[ch][key as usize].remove(0);
                        notes[ch].push(Note { start: beat(start), len: beat(tick - start).max(1.0 / 64.0), key, vel: on, rel: if b & 0xf0 == 0x80 && vel != 0 && vel != 64 { vel } else { 0 }, selected: false, slide: false, ..Default::default() });
                    }
                    f.end = f.end.max(beat(tick));
                }
                0xa0 => {
                    t.bytes(2)?;
                }
                0xb0 => {
                    let (cc, v) = (t.u8()? & 0x7f, t.u8()? & 0x7f);
                    let c = &mut chans[ch];
                    match (cc, c.rpn) {
                        (101, _) => c.rpn.0 = v,
                        (100, _) => c.rpn.1 = v,
                        (6, (0, 0)) => {
                            c.range = v as f32;
                        }
                        (6, (0, 6)) if ch == 0 || ch == 15 => {
                            mpe = v > 0;
                            if mpe {
                                chans.iter_mut().skip(1).filter(|c| c.range == 2.0).for_each(|c| c.range = 48.0);
                            }
                        }
                        (0 | 6 | 32 | 38 | 96..=99 | 120..=127, _) => {}
                        _ => c.cc.entry(cc).or_default().push((beat(tick), v as f32 / 127.0)),
                    }
                }
                0xe0 => {
                    let v = (t.u8()? & 0x7f) as i32 | ((t.u8()? & 0x7f) as i32) << 7;
                    let c = &mut chans[ch];
                    c.bend.push((beat(tick), (v - 8192) as f32 / 8192.0 * c.range));
                }
                0xc0 => {
                    programs[ch].get_or_insert(t.u8()? & 0x7f);
                }
                0xd0 => {
                    let v = t.u8()? & 0x7f;
                    chans[ch].pressure.push((beat(tick), v as f32 / 127.0));
                }
                _ => return Err(anyhow!("bad MIDI event {b:#x}")),
            }
        }
        // notes never released end with the track
        for ch in 0..16 {
            for key in 0..128 {
                for &(start, vel) in &open[ch][key] {
                    notes[ch].push(Note { start: beat(start), len: (beat(tick) - beat(start)).max(0.25), key: key as u8, vel, selected: false, slide: false, ..Default::default() });
                }
            }
        }
        for c in 0..16 {
            with_lines(&mut notes[c], &chans[c], mpe && c > 0);
        }
        if mpe {
            // the channels are one instrument's
            let all: Vec<Note> = notes[1..].iter_mut().flat_map(std::mem::take).collect();
            notes[0].extend(all);
        }
        let used: Vec<usize> = (0..16).filter(|&c| !notes[c].is_empty()).collect();
        for &c in &used {
            let mut n = std::mem::take(&mut notes[c]);
            n.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.key.cmp(&b.key)));
            let base = if !name.is_empty() {
                name.clone()
            } else if c == 9 {
                "Drums".into()
            } else if let Some(p) = programs[c] {
                gm_family(p).into()
            } else {
                format!("Channel {}", c + 1)
            };
            let name = if used.len() > 1 && !(c == 9 && base == "Drums") { format!("{base} (ch {})", c + 1) } else { base };
            let lane = |cc: u8, v: &Vec<(f64, f32)>| CcLane { cc, points: bend::from_steps(v, f64::MAX, 0.5) };
            let mut cc: Vec<CcLane> = chans[c].cc.iter().map(|(k, v)| lane(*k, v)).collect();
            if !chans[c].pressure.is_empty() {
                cc.push(lane(PRESSURE, &chans[c].pressure));
            }
            f.parts.push(Part { name, channel: c as u8 + 1, program: programs[c], notes: n, cc });
        }
    }
    Ok(finish(f))
}

fn finish(mut f: MidiFile) -> MidiFile {
    f.tempos.sort_by(|a, b| a.0.total_cmp(&b.0));
    f.signatures.sort_by(|a, b| a.0.total_cmp(&b.0));
    // tracks often repeat the conductor's events; and only the last change at a beat counts
    f.tempos.dedup_by(|b, a| (a.0 - b.0).abs() < 1e-9 && {
        a.1 = b.1;
        true
    });
    f.tempos.dedup_by(|b, a| (a.1 - b.1).abs() < 1e-6);
    f.signatures.dedup_by(|b, a| (a.0 - b.0).abs() < 1e-9 && {
        *a = *b;
        true
    });
    f
}

pub fn read(path: &Path) -> Result<MidiFile> {
    parse(&std::fs::read(path)?)
}

/// A summary for `--midi-info`.
pub fn describe(f: &MidiFile) -> String {
    let mut s = format!("format {}, {} ticks per beat, {:.1} beats\n", f.format, f.ppq, f.end);
    for (b, bpm) in f.tempos.iter().take(12) {
        s += &format!("tempo {bpm:.2} at beat {b:.2}\n");
    }
    if f.tempos.len() > 12 {
        s += &format!("… {} more tempo changes\n", f.tempos.len() - 12);
    }
    for (b, n, d) in &f.signatures {
        s += &format!("time signature {n}/{d} at beat {b:.2}\n");
    }
    for p in &f.parts {
        let (lo, hi) = p.notes.iter().fold((127, 0), |(lo, hi), n| (lo.min(n.key), hi.max(n.key)));
        let prog = p.program.map(|x| format!("  program {x} ({})", gm_family(x))).unwrap_or_default();
        s += &format!("{:<28} ch {:>2}  {:>5} notes  keys {lo}-{hi}{prog}\n", p.name, p.channel, p.notes.len());
    }
    s
}

/// Import as new instrument tracks (one per MIDI track and channel), each with one clip
/// starting at `beat`. An empty project takes the file's tempo map and time signatures.
/// Returns the new track ids.
pub fn import_tracks(d: &mut DawState, f: &MidiFile, name: &str, beat: f64) -> Vec<u64> {
    d.push_undo();
    let empty = d.project.tracks.iter().all(|t| t.clips.is_empty());
    if empty {
        apply_tempo_map(d, f, beat);
    }
    let bpb = d.project.tempo().bar_len(beat);
    let mut ids = Vec::new();
    for p in &f.parts {
        let tid = d.project.add_track(TrackKind::Instrument, &p.name);
        let end = p.notes.iter().map(|n| n.start + n.len).fold(0.0, f64::max);
        let len = ((end / bpb).ceil() * bpb).max(bpb);
        let id = d.project.new_id();
        let pattern = d.project.new_id();
        if let Some(t) = d.project.track_mut(tid) {
            t.clips.push(Clip { id, name: format!("{name}: {}", p.name), start: beat, len, data: ClipData::Midi(p.notes.clone()), muted: false, pattern, extra: extras(&p.cc), ..Default::default() });
        }
        ids.push(tid);
    }
    if let Some(&t) = ids.first() {
        d.selected_track = Some(t);
    }
    d.snap_dirty = true;
    ids
}

/// Take the file's tempos and signatures (the first ones become the project's own; the rest
/// go into the tempo map, shifted by `at`).
fn apply_tempo_map(d: &mut DawState, f: &MidiFile, at: f64) {
    use super::tempo::{SigPoint, TempoMap, TempoPoint};
    let mut map = TempoMap::default();
    for (i, &(b, bpm)) in f.tempos.iter().enumerate() {
        let bpm = (bpm * 100.0).round() / 100.0;
        if i == 0 && b < 1e-9 {
            d.project.bpm = bpm;
        } else {
            map.points.push(TempoPoint { beat: b + at, bpm, ramp: false });
        }
    }
    for (i, &(b, n, dd)) in f.signatures.iter().enumerate() {
        if i == 0 && b < 1e-9 {
            // beats are quarter notes: 6/8 is 3 beats a bar; the signature itself (counted
            // in eighths) is kept as a change at 0
            d.project.beats_per_bar = ((n as f64 * 4.0 / dd as f64).round() as u32).clamp(1, 32);
            if dd != 4 {
                map.sigs.push(SigPoint { beat: 0.0, num: n, den: dd });
            }
        } else {
            map.sigs.push(SigPoint { beat: b + at, num: n, den: dd });
        }
    }
    map.normalise();
    d.project.tempo_map = map;
}

fn extras(cc: &[CcLane]) -> Option<Arc<Extras>> {
    Extras { cc: cc.to_vec(), ..Default::default() }.clean()
}

/// Import every note of the file as one clip on `track` at `beat`.
pub fn import_clip(d: &mut DawState, f: &MidiFile, name: &str, track: u64, beat: f64) -> Option<u64> {
    let mut notes: Vec<Note> = f.parts.iter().flat_map(|p| p.notes.iter().cloned()).collect();
    notes.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.key.cmp(&b.key)));
    let bpb = d.project.tempo().bar_len(beat);
    let end = notes.iter().map(|n| n.start + n.len).fold(0.0, f64::max);
    let id = d.add_midi_clip(track, beat, ((end / bpb).ceil() * bpb).max(bpb))?;
    if let Some((t, i)) = d.project.find_clip_mut(id) {
        t.clips[i].name = name.to_string();
        t.clips[i].data = ClipData::Midi(notes);
        // (controllers of several parts would be in each other's way)
        if let [p] = &f.parts[..] {
            t.clips[i].extra = extras(&p.cc);
        }
    }
    d.snap_dirty = true;
    Some(id)
}

/// What of these notes a MIDI file can't hold.
pub fn lost(notes: &[Note]) -> Option<&'static str> {
    let curves = notes.iter().any(|n| !n.slide && n.bend.is_some());
    match (notes.iter().any(|n| !n.slide && n.tune != 0.0), curves) {
        (true, true) => Some("notes are at the nearest key, without their curves"),
        (true, false) => Some("notes are at the nearest key"),
        (false, true) => Some("without the notes' curves"),
        _ => None,
    }
}

/// Write notes as a type-0 MIDI file (for "Export MIDI" and the round-trip test).
pub fn write(notes: &[Note], bpm: f64, ppq: u16) -> Vec<u8> {
    let mut ev: Vec<(u64, u8, Vec<u8>)> = Vec::new();
    let tick = |b: f64| (b * ppq as f64).round().max(0.0) as u64;
    for n in notes.iter().filter(|n| !n.slide) {
        ev.push((tick(n.start), 1, vec![0x90, n.key, n.vel.max(1)]));
        ev.push((tick(n.start + n.len), 0, vec![0x80, n.key, n.rel]));
    }
    file(ev, bpm, ppq)
}

/// The bend range MPE files are written with, in semitones.
const RANGE: f64 = 48.0;

/// Write notes with their exact pitch, curves and expression as MPE: each on a channel of its
/// own. Also says how many had to share one (more than 15 at once).
pub fn write_mpe(notes: &[Note], bpm: f64, ppq: u16) -> (Vec<u8>, usize) {
    let mut ev: Vec<(u64, u8, Vec<u8>)> = Vec::new();
    let tick = |b: f64| (b * ppq as f64).round().max(0.0) as u64;
    let mut say = |t: u64, order: u8, b: &[u8]| ev.push((t, order, b.to_vec()));
    for b in [[0xb0, 101, 0], [0xb0, 100, 6], [0xb0, 6, 15]] {
        say(0, 0, &b);
    }
    for ch in 1..16u8 {
        for b in [[0xb0 | ch, 101, 0], [0xb0 | ch, 100, 0], [0xb0 | ch, 6, RANGE as u8], [0xb0 | ch, 38, 0]] {
            say(0, 0, &b);
        }
    }
    let mut order: Vec<&Note> = notes.iter().filter(|n| !n.slide).collect();
    order.sort_by(|a, b| a.start.total_cmp(&b.start));
    // until when each channel is taken, and what it was told last
    let mut free = [0u64; 16];
    let mut told: [Option<[i32; 4]>; 16] = [None; 16];
    let mut shared = 0;
    // (a point every 1/96 beat: finer than keyboards send)
    let step = (ppq as u64 / 96).max(1);
    let bps = bpm.max(1.0) / 60.0;
    for n in order {
        let (a, b) = (tick(n.start), tick(n.start + n.len).max(tick(n.start) + 1));
        let ch = (1..16).min_by_key(|&c| free[c]).unwrap_or(1);
        shared += (free[ch] > a) as usize;
        free[ch] = b;
        let c = ch as u8;
        let value = |t: u64| {
            let at = (t - a) as f64 / ppq as f64;
            let bend = super::project::note_bend(notes, n, n.start + at, at / bps);
            let x = |e: Expr, none: f32| (n.bend.as_ref().and_then(|b| bend::value(b.curve(e), at)).unwrap_or(none) * 127.0).round() as i32;
            let pan = n.bend.as_ref().and_then(|b| bend::value(&b.pan, at)).unwrap_or(0.0);
            [((bend / RANGE).clamp(-1.0, 1.0) * 8191.0).round() as i32 + 8192, x(Expr::Pressure, 0.0), x(Expr::Slide, 0.5), (((pan + 1.0) * 63.5).round() as i32).min(127)]
        };
        let still = n.bend.is_none() && !notes.iter().any(|s| s.slide && s.start < n.start + n.len && s.start >= n.start);
        let mut t = a;
        while t < b {
            let now = value(t);
            let was = told[ch].replace(now);
            let new = |i: usize| was.is_none_or(|w| w[i] != now[i]);
            // (the start of a note comes before it)
            let o = if t == a { 1 } else { 3 };
            if new(0) {
                say(t, o, &[0xe0 | c, (now[0] & 127) as u8, (now[0] >> 7) as u8]);
            }
            if new(1) && (was.is_some() || now[1] > 0) {
                say(t, o, &[0xd0 | c, now[1] as u8]);
            }
            if new(2) {
                say(t, o, &[0xb0 | c, 74, now[2] as u8]);
            }
            if new(3) {
                say(t, o, &[0xb0 | c, 10, now[3] as u8]);
            }
            if still {
                break;
            }
            t += step;
        }
        say(a, 2, &[0x90 | c, n.key, n.vel.max(1)]);
        say(b, 0, &[0x80 | c, n.key, if n.rel > 0 { n.rel } else { 64 }]);
    }
    (file(ev, bpm, ppq), shared)
}

/// The bytes of a file with these events: tick, order at one tick, message.
fn file(mut ev: Vec<(u64, u8, Vec<u8>)>, bpm: f64, ppq: u16) -> Vec<u8> {
    ev.sort_by_key(|e| (e.0, e.1));
    let mut trk = Vec::new();
    let vlq = |out: &mut Vec<u8>, mut v: u64| {
        let mut buf = vec![(v & 0x7f) as u8];
        v >>= 7;
        while v > 0 {
            buf.push((v & 0x7f) as u8 | 0x80);
            v >>= 7;
        }
        out.extend(buf.iter().rev());
    };
    let us = (60_000_000.0 / bpm.max(1.0)).round() as u32;
    trk.extend([0x00, 0xff, 0x51, 0x03, (us >> 16) as u8, (us >> 8) as u8, us as u8]);
    let mut last = 0;
    for (t, _, e) in ev {
        vlq(&mut trk, t - last);
        last = t;
        trk.extend(e);
    }
    trk.extend([0x00, 0xff, 0x2f, 0x00]);
    let mut out = b"MThd".to_vec();
    out.extend(6u32.to_be_bytes());
    out.extend(0u16.to_be_bytes());
    out.extend(1u16.to_be_bytes());
    out.extend(ppq.to_be_bytes());
    out.extend(b"MTrk");
    out.extend((trk.len() as u32).to_be_bytes());
    out.extend(trk);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn n(start: f64, len: f64, key: u8) -> Note {
        Note { start, len, key, vel: 100, selected: false, slide: false, ..Default::default() }
    }

    /// Written notes read back the same, with the tempo.
    #[test]
    fn midi_export_says_what_is_lost() {
        let plain = Note { len: 1.0, key: 60, vel: 100, ..Default::default() };
        let tuned = Note { tune: 38.0, ..plain.clone() };
        let bent = Note { bend: super::super::bend::shape(super::super::bend::Shape::Fall, &plain, None), ..plain.clone() };
        assert_eq!(lost(&[plain.clone()]), None);
        assert_eq!(lost(&[plain.clone(), tuned.clone()]), Some("notes are at the nearest key"));
        assert!(lost(&[bent.clone()]).unwrap().contains("curves") && lost(&[tuned.clone(), bent]).unwrap().contains("curves"));
        assert_eq!(write(&[tuned], 120.0, 480), write(&[plain], 120.0, 480));
    }

    /// Pitch, curves and expression through an MPE file and back; and a pitch wheel in a plain one.
    #[test]
    fn mpe_round_trip() {
        let line = vec![Point { t: 0.0, semis: -2.0, curve: 0.4 }, Point { t: 1.0, semis: 0.0, curve: 0.0 }];
        let mut a = Note { tune: 38.0, rel: 20, ..n(0.0, 2.0, 60) };
        a.bend = bend::with_line(&a, line);
        a.bend = bend::with_curve(&a, Expr::Pressure, vec![Point { t: 0.0, semis: 0.2, curve: 0.0 }, Point { t: 2.0, semis: 1.0, curve: 0.0 }]);
        let b = Note { tune: -50.0, ..n(0.5, 1.0, 60) };
        let (bytes, shared) = write_mpe(&[a.clone(), b.clone()], 120.0, 480);
        let f = parse(&bytes).unwrap();
        assert_eq!((shared, f.parts.len(), f.parts[0].notes.len()), (0, 1, 2));
        let v = &f.parts[0].notes;
        let p = |n: &Note, t: f64| n.pitch() + n.bend.as_ref().map_or(0.0, |b| b.at(t, 0.0));
        for i in 0..=19 {
            let t = i as f64 / 10.0;
            assert!((p(&a, t) - p(&v[0], t)).abs() < 0.06, "{t}: {} {}", p(&a, t), p(&v[0], t));
        }
        assert!((v[1].pitch() - b.pitch()).abs() < 0.01 && !v[1].bend.as_ref().is_some_and(|b| !b.points.is_empty()));
        assert!((bend::value(&v[0].bend.as_ref().unwrap().pressure, 1.0).unwrap() - 0.6).abs() < 0.02 && v[0].rel == 20);
        // twenty at once don't fit
        let many: Vec<Note> = (0..20).map(|i| n(0.0, 1.0, 40 + i)).collect();
        assert_eq!(write_mpe(&many, 120.0, 480).1, 5);
        // an ordinary file: the wheel (range 2) and a controller
        let f = parse(&file(vec![(0, 0, vec![0x90, 60, 100]), (240, 1, vec![0xe0, 0, 96]), (240, 1, vec![0xb0, 1, 127]), (480, 2, vec![0x80, 60, 0])], 120.0, 480)).unwrap();
        assert!((p(&f.parts[0].notes[0], 0.8) - 61.0).abs() < 1e-3 && p(&f.parts[0].notes[0], 0.3) == 60.0);
        assert_eq!((f.parts[0].cc.len(), f.parts[0].cc[0].cc), (1, 1));
    }

    #[test]
    fn round_trip() {
        let notes = vec![n(0.0, 1.0, 60), n(0.0, 0.5, 64), n(1.5, 0.25, 67), n(2.0, 2.0, 60)];
        let f = parse(&write(&notes, 128.0, 480)).unwrap();
        assert_eq!(f.parts.len(), 1);
        assert_eq!(f.tempos, vec![(0.0, 60_000_000.0 / (60_000_000.0f64 / 128.0).round())]);
        let got: Vec<(f64, f64, u8)> = f.parts[0].notes.iter().map(|n| (n.start, n.len, n.key)).collect();
        assert_eq!(got, vec![(0.0, 1.0, 60), (0.0, 0.5, 64), (1.5, 0.25, 67), (2.0, 2.0, 60)]);
    }

    /// A hand-made type-1 file: a tempo track, then a track with two channels (one of them
    /// drums), running status and a note-on with velocity 0 as the note off.
    #[test]
    fn type1_channels_and_running_status() {
        let mut b = b"MThd".to_vec();
        b.extend(6u32.to_be_bytes());
        b.extend([0, 1, 0, 2, 0, 96]);
        let conductor = [0x00, 0xff, 0x51, 0x03, 0x07, 0xa1, 0x20, 0x00, 0xff, 0x58, 0x04, 6, 3, 24, 8, 0x00, 0xff, 0x2f, 0x00];
        b.extend(b"MTrk");
        b.extend((conductor.len() as u32).to_be_bytes());
        b.extend(conductor);
        let music: Vec<u8> = vec![
            0x00, 0xff, 0x03, 4, b'L', b'e', b'a', b'd', //
            0x00, 0xc0, 30, // program 30 on ch 1
            0x00, 0x90, 60, 100, // ch1 on
            0x30, 62, 90, // running status: another on, 48 ticks later
            0x30, 60, 0, // vel 0 = off (96 ticks after it started)
            0x00, 62, 0, //
            0x00, 0x99, 36, 120, // drums
            0x60, 0x89, 36, 0, //
            0x00, 0xff, 0x2f, 0x00,
        ];
        b.extend(b"MTrk");
        b.extend((music.len() as u32).to_be_bytes());
        b.extend(music);
        let f = parse(&b).unwrap();
        assert_eq!(f.tempos, vec![(0.0, 120.0)]);
        assert_eq!(f.signatures, vec![(0.0, 6, 8)]);
        assert_eq!(f.parts.len(), 2);
        assert_eq!(f.parts[0].name, "Lead (ch 1)");
        assert_eq!(f.parts[0].program, Some(30));
        let k: Vec<(f64, f64, u8)> = f.parts[0].notes.iter().map(|n| (n.start, n.len, n.key)).collect();
        assert_eq!(k, vec![(0.0, 1.0, 60), (0.5, 0.5, 62)]);
        assert_eq!(f.parts[1].channel, 10);
        assert_eq!(f.parts[1].notes[0].start, 1.0);
        // into an empty project: the tempo, 6/8 as 3 beats a bar, a track per part
        let mut d = DawState::new();
        let before = d.project.tracks.len();
        let ids = import_tracks(&mut d, &f, "song", 0.0);
        assert_eq!((ids.len(), d.project.tracks.len()), (2, before + 2));
        assert_eq!((d.project.bpm, d.project.beats_per_bar), (120.0, 3));
        // 6/8 counts eighths: beat 1.5 is the 4th eighth of bar 1
        assert_eq!(d.project.tempo().bar_beat_label(1.5), "1.4");
        assert!(parse(b"nope").is_err());
    }

    /// Tempo and signature changes later in a file go into the tempo map.
    #[test]
    fn tempo_changes_import() {
        let f = MidiFile { tempos: vec![(0.0, 100.0), (8.0, 150.0)], signatures: vec![(0.0, 4, 4), (16.0, 7, 8)], parts: vec![Part { name: "x".into(), notes: vec![Note { start: 0.0, len: 1.0, key: 60, vel: 100, selected: false, slide: false, ..Default::default() }], ..Default::default() }], ..Default::default() };
        let mut d = DawState::new();
        import_tracks(&mut d, &f, "song", 0.0);
        assert_eq!(d.project.bpm, 100.0);
        let t = d.project.tempo();
        assert_eq!((t.bpm(4.0), t.bpm(9.0)), (100.0, 150.0));
        assert_eq!(t.sig(17.0), (7, 8));
        assert!((t.secs(8.0) - 4.8).abs() < 1e-9);
    }
}
