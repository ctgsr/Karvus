//! Standard MIDI files (.mid): read the notes, tempos and time signatures, and import them
//! as instrument tracks (one per MIDI track and channel) or as one clip.

use super::project::{Clip, ClipData, Note, TrackKind};
use super::DawState;
use anyhow::{anyhow, Result};
use std::path::Path;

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
                        let (start, vel) = open[ch][key as usize].remove(0);
                        notes[ch].push(Note { start: beat(start), len: beat(tick - start).max(1.0 / 64.0), key, vel, selected: false, slide: false, ..Default::default() });
                    }
                    f.end = f.end.max(beat(tick));
                }
                0xa0 | 0xb0 | 0xe0 => {
                    t.bytes(2)?;
                }
                0xc0 => {
                    programs[ch].get_or_insert(t.u8()? & 0x7f);
                }
                0xd0 => {
                    t.u8()?;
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
            f.parts.push(Part { name, channel: c as u8 + 1, program: programs[c], notes: n });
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
            t.clips.push(Clip { id, name: format!("{name}: {}", p.name), start: beat, len, data: ClipData::Midi(p.notes.clone()), muted: false, pattern, ..Default::default() });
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

/// Import every note of the file as one clip on `track` at `beat`.
pub fn import_clip(d: &mut DawState, f: &MidiFile, name: &str, track: u64, beat: f64) -> Option<u64> {
    let mut notes: Vec<Note> = f.parts.iter().flat_map(|p| p.notes.iter().copied()).collect();
    notes.sort_by(|a, b| a.start.total_cmp(&b.start).then(a.key.cmp(&b.key)));
    let bpb = d.project.tempo().bar_len(beat);
    let end = notes.iter().map(|n| n.start + n.len).fold(0.0, f64::max);
    let id = d.add_midi_clip(track, beat, ((end / bpb).ceil() * bpb).max(bpb))?;
    if let Some((t, i)) = d.project.find_clip_mut(id) {
        t.clips[i].name = name.to_string();
        t.clips[i].data = ClipData::Midi(notes);
    }
    d.snap_dirty = true;
    Some(id)
}

/// Write notes as a type-0 MIDI file (for "Export MIDI" and the round-trip test).
pub fn write(notes: &[Note], bpm: f64, ppq: u16) -> Vec<u8> {
    let mut ev: Vec<(u64, [u8; 3])> = Vec::new();
    let tick = |b: f64| (b * ppq as f64).round().max(0.0) as u64;
    for n in notes.iter().filter(|n| !n.slide) {
        ev.push((tick(n.start), [0x90, n.key, n.vel.max(1)]));
        ev.push((tick(n.start + n.len), [0x80, n.key, 0]));
    }
    // offs before ons at the same tick
    ev.sort_by_key(|e| (e.0, e.1[0] == 0x90));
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
    for (t, e) in ev {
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
