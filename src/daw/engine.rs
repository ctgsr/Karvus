//! Realtime engine: plays the project snapshot sample-accurately in blocks, drives
//! instruments (sampler or plugin) with MIDI, runs FX plugin chains, mixes to master.

use super::automation::{note_event, notes_off, norm_to_pan, norm_to_vol, AutoSnap, NoteState, Target, MOD_OUT};
use super::project::{slide_bend, ClipSnapData, InstSnap, Note, Snap};
use super::sampler::SamplerVoices;
use crate::audio::AudioBuf;
use crate::plugins::{MidiEvent, BLOCK};
use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

#[derive(Default)]
pub struct Transport {
    pub playing: bool,
    /// Song position in samples.
    pub pos: u64,
    /// Set by the UI when the position jumps (seek/stop): hanging notes get released.
    pub jumped: bool,
}

struct Preview {
    buf: Arc<AudioBuf>,
    pos: f64,
    step: f64,
    /// Short fades around a jump or a stop, so neither clicks.
    gain: f32,
    /// Fade out, then go on from here.
    jump: Option<f64>,
    /// Fade out, then end.
    stopping: bool,
    /// Ended. Kept until the UI replaces it, so its sound is never freed on the audio thread.
    done: bool,
}

impl Preview {
    /// Add the next frames to `l` / `r` (audio thread).
    fn mix(&mut self, l: &mut [f32], r: &mut [f32], sr: u32) {
        use crate::dsp::resample::{read, Interp};
        let (Some(a), fade) = (self.buf.channels.first(), 1.0 / (sr as f32 * 0.004).max(1.0)) else { return };
        let b = self.buf.channels.get(1).unwrap_or(a);
        for (l, r) in l.iter_mut().zip(r.iter_mut()) {
            if self.done {
                return;
            }
            if self.stopping || self.jump.is_some() {
                self.gain -= fade;
                if self.gain <= 0.0 {
                    self.gain = 0.0;
                    match self.jump.take() {
                        Some(p) => self.pos = p,
                        None => {
                            self.done = true;
                            return;
                        }
                    }
                }
            } else {
                self.gain = (self.gain + fade).min(1.0);
            }
            if self.pos >= a.len() as f64 {
                self.done = true;
                return;
            }
            *l += read(a, self.pos, Interp::Cubic, self.step) * 0.8 * self.gain;
            *r += read(b, self.pos, Interp::Cubic, self.step) * 0.8 * self.gain;
            self.pos += self.step;
        }
    }
}

pub struct Shared {
    pub snap: Mutex<Arc<Snap>>,
    pub transport: Mutex<Transport>,
    /// Live MIDI from the UI (keyboard, piano roll clicks) and MIDI inputs: (track id, event).
    pub live: Mutex<Vec<(u64, MidiEvent)>>,
    /// The tracks MIDI inputs play (set by the UI).
    pub midi_targets: Mutex<Vec<u64>>,
    /// The sub-sampler MIDI input notes play (the piano roll's choice; 0 = the main one).
    pub midi_sub: std::sync::atomic::AtomicU8,
    rt: Mutex<Rt>,
    /// Peaks since the UI last read them: (track id, peak) and the master's. The audio
    /// thread hands them over after each block (with `try_lock`, keeping them in `Rt` when
    /// the UI holds this), so reading meters never waits for a block to finish.
    meters: Mutex<(Vec<(u64, [f32; 2])>, [f32; 2])>,
    pub suspended: AtomicBool,
    preview: Mutex<Option<Preview>>,
    pub sample_rate: u32,
    /// DSP load: the share of each callback's time spent rendering (f32 bits, the peak
    /// since the UI last read it).
    load: AtomicU32,
    /// Recording: the input stream adds its frames (stereo, interleaved) here while `rec_on`;
    /// the UI drains it every frame.
    pub rec_on: AtomicBool,
    pub rec_buf: Mutex<Vec<f32>>,
    /// The monitor section (`MON_MONO` | `MON_DIM` | `MON_MUTE`): what reaches the speakers
    /// only, never renders.
    pub monitor: AtomicU32,
}

pub const MON_MONO: u32 = 1;
pub const MON_DIM: u32 = 2;
pub const MON_MUTE: u32 = 4;
/// The dimmed level (-20 dB) and the muted level of the monitor section, as in Zrythm's
/// control room (`engine/session/control_room.cpp`, AGPL-3.0-or-later).
pub const DIM_AMP: f32 = 0.1;
pub const MUTE_AMP: f32 = 0.0;

/// Apply the monitor section to the device output.
pub fn monitor(flags: u32, l: &mut [f32], r: &mut [f32]) {
    if flags & MON_MONO != 0 {
        for (a, b) in l.iter_mut().zip(r.iter_mut()) {
            let m = (*a + *b) * 0.5;
            *a = m;
            *b = m;
        }
    }
    let g = if flags & MON_MUTE != 0 { MUTE_AMP } else if flags & MON_DIM != 0 { DIM_AMP } else { 1.0 };
    if g != 1.0 {
        l.iter_mut().chain(r.iter_mut()).for_each(|v| *v *= g);
    }
}

#[derive(Default)]
struct TrackRt {
    /// Playing a session clip (the arrangement is silent) as of the last block.
    session: bool,
    /// Sampler voices per rack slot.
    voices: HashMap<u64, SamplerVoices>,
    ev2: Vec<MidiEvent>,
    il: Vec<f32>,
    ir: Vec<f32>,
    /// Notes started by the arrangement and not yet released: (key, song sample of its note-off).
    held: Vec<(u8, u64)>,
    /// VST2 slots: the pitch bend last sent (-1..1).
    bend_sent: HashMap<u64, f64>,
    flush: bool,
    all_off: bool,
    events: Vec<MidiEvent>,
    l: Vec<f32>,
    r: Vec<f32>,
    tl: Vec<f32>,
    tr: Vec<f32>,
    /// The track's output after its effects and fader (mute aside): sidechain keys.
    ol: Vec<f32>,
    or: Vec<f32>,
    /// Groups: the sum of the tracks inside, this block.
    gl: Vec<f32>,
    gr: Vec<f32>,
    /// A clip with its own effects plays here first (cl / cr), through them (ctl / ctr).
    cl: Vec<f32>,
    cr: Vec<f32>,
    ctl: Vec<f32>,
    ctr: Vec<f32>,
    peak: [f32; 2],
    /// Delay compensation of the track's output, and of each rack slot.
    delay: Delay,
    slot_delay: HashMap<u64, Delay>,
}

/// A stereo delay line for plugin delay compensation (`MAX_PDC` long, allocated the first
/// time it is needed).
#[derive(Default)]
struct Delay {
    buf: [Vec<f32>; 2],
    w: usize,
}

impl Delay {
    fn run(&mut self, l: &mut [f32], r: &mut [f32], d: usize) {
        use super::project::MAX_PDC;
        if self.buf[0].len() != MAX_PDC {
            self.buf = [vec![0.0; MAX_PDC], vec![0.0; MAX_PDC]];
            self.w = 0;
        }
        let m = MAX_PDC - 1;
        let d = d.min(m);
        for i in 0..l.len() {
            self.buf[0][self.w] = l[i];
            self.buf[1][self.w] = r[i];
            let rd = (self.w + MAX_PDC - d) & m;
            l[i] = self.buf[0][rd];
            r[i] = self.buf[1][rd];
            self.w = (self.w + 1) & m;
        }
    }
}

/// Sidechain keys copied for one track's effects (at most this many keyed effects).
const MAX_KEYS: usize = 8;

struct Rt {
    sr: f64,
    /// Offline render: sampler keys wait for their renders.
    offline: bool,
    tracks: HashMap<u64, TrackRt>,
    was_playing: bool,
    zeros: Vec<f32>,
    /// Sidechain keys of the track being processed (`MAX_KEYS`).
    keys: Vec<[Vec<f32>; 2]>,
    ml: Vec<f32>,
    mr: Vec<f32>,
    mtl: Vec<f32>,
    mtr: Vec<f32>,
    master_peak: [f32; 2],
    click_left: usize,
    click_hz: f64,
    click_phase: f64,
    /// Free-running clock for unsynced LFOs, in seconds.
    free_secs: f64,
    /// Automation values at the start and end of the current block, per `AutoSnap` target.
    auto_vals: Vec<[f32; 2]>,
    /// Plugin parameters last set by automation: (plugin slot id, index, value).
    sent: Vec<(u64, u32, f32)>,
    /// Seconds since the engine started (never wraps or stops): note-triggered modulators.
    clock: f64,
    /// Notes heard by each modulator of the snapshot: (modulator id, state).
    mod_notes: Vec<(u64, NoteState)>,
    /// Modulator outputs at the block's start and end.
    mod_v: [Vec<f32>; 2],
}

/// Value of an automation target in this block, if it is automated or modulated.
fn auto_val(a: &AutoSnap, vals: &[[f32; 2]], t: Target) -> Option<[f32; 2]> {
    a.index(t).and_then(|i| vals.get(i).copied())
}

/// Left/right gains at the start and end of a block for a (volume, pan), each either
/// static or automated (normalised).
fn ramp_gains(vol: f32, pan: f32, av: Option<[f32; 2]>, ap: Option<[f32; 2]>) -> [[f32; 2]; 2] {
    let g = |k: usize| {
        let v = av.map(|a| norm_to_vol(a[k])).unwrap_or(vol);
        let p = ap.map(|a| norm_to_pan(a[k])).unwrap_or(pan).clamp(-1.0, 1.0);
        [v * (1.0 - p).min(1.0), v * (1.0 + p).min(1.0)]
    };
    [g(0), g(1)]
}

/// Set automated parameters of plugin `id` (only when they changed).
fn apply_params(a: &AutoSnap, vals: &[[f32; 2]], sent: &mut Vec<(u64, u32, f32)>, id: u64, p: &mut dyn crate::plugins::Plugin) {
    for (i, t) in a.targets.iter().enumerate() {
        let Target::Param { plugin, index, .. } = t.target else { continue };
        if plugin != id {
            continue;
        }
        let v = vals[i][1];
        match sent.iter_mut().find(|s| s.0 == id && s.1 == index) {
            Some(s) if (s.2 - v).abs() < 1e-4 => continue,
            Some(s) => s.2 = v,
            None => {
                if sent.len() < sent.capacity() {
                    sent.push((id, index, v));
                }
            }
        }
        p.set_param(index as usize, v as f64);
    }
}

impl Rt {
    fn new(sr: f64) -> Self {
        Self {
            sr,
            offline: false,
            tracks: HashMap::new(),
            was_playing: false,
            zeros: vec![0.0; BLOCK],
            keys: (0..MAX_KEYS).map(|_| [vec![0.0; BLOCK], vec![0.0; BLOCK]]).collect(),
            ml: vec![0.0; BLOCK],
            mr: vec![0.0; BLOCK],
            mtl: vec![0.0; BLOCK],
            mtr: vec![0.0; BLOCK],
            master_peak: [0.0; 2],
            click_left: 0,
            click_hz: 1000.0,
            click_phase: 0.0,
            free_secs: 0.0,
            auto_vals: Vec::with_capacity(1024),
            sent: Vec::with_capacity(1024),
            clock: 0.0,
            mod_notes: Vec::with_capacity(64),
            mod_v: [Vec::with_capacity(64), Vec::with_capacity(64)],
        }
    }

    fn release_all(&mut self, hard: bool) {
        for t in self.tracks.values_mut() {
            t.flush = true;
            t.all_off |= hard;
        }
    }

    /// Render `out_l.len()` frames starting at song position `pos`. Returns the new position.
    fn process(&mut self, snap: &Snap, playing: bool, mut pos: u64, live: &[(u64, MidiEvent)], out_l: &mut [f32], out_r: &mut [f32], use_loop: bool) -> u64 {
        if self.was_playing && !playing {
            self.release_all(true);
        }
        self.was_playing = playing;
        let tm = snap.tempo.clone();
        let loop_s = if use_loop { snap.loop_range.map(|(a, b)| ((tm.secs(a) * self.sr) as u64, (tm.secs(b) * self.sr) as u64)) } else { None };
        let total = out_l.len();
        let mut done = 0;
        let mut first = true;
        while done < total {
            let mut n = (total - done).min(BLOCK);
            if playing {
                if let Some((a, b)) = loop_s {
                    if pos >= b && b > a {
                        pos = a;
                        self.release_all(false);
                    } else if pos < b && pos + n as u64 > b {
                        n = (b - pos) as usize;
                    }
                }
            }
            let n = n.max(1).min(total - done);
            self.block(snap, playing, pos, if first { live } else { &[] }, &mut out_l[done..done + n], &mut out_r[done..done + n]);
            first = false;
            done += n;
            if playing {
                pos += n as u64;
                if let Some((a, b)) = loop_s {
                    if pos >= b && b > a {
                        pos = a;
                        self.release_all(false);
                    }
                }
            }
        }
        pos
    }

    fn block(&mut self, snap: &Snap, playing: bool, p: u64, live: &[(u64, MidiEvent)], out_l: &mut [f32], out_r: &mut [f32]) {
        let n = out_l.len();
        let sr = self.sr;
        let tm = &*snap.tempo;
        // beats -> song samples, and back
        let smp = |b: f64| tm.secs(b) * sr;
        let beat_of = |s: f64| tm.beat(s / sr);
        self.ml[..n].fill(0.0);
        self.mr[..n].fill(0.0);
        let p_end = p + n as u64;
        // automation and LFOs: values at the block's start and end
        let mut av = std::mem::take(&mut self.auto_vals);
        av.clear();
        let (b0, b1) = (beat_of(p as f64), beat_of(p_end as f64));
        let bpm = tm.bpm(b0);
        let tp = crate::plugins::Transport { bpm, beat: b0, playing, beats_per_bar: snap.beats_per_bar, sample_pos: p };
        let (s0, s1) = (self.free_secs, self.free_secs + n as f64 / sr);
        self.free_secs = s1 % 1.0e6;
        let ramp = |i: usize, g: [[f32; 2]; 2], k: usize| g[0][k] + (g[1][k] - g[0][k]) * (i as f32 / n as f32);
        // every track's notes for this block first: note-triggered modulators need them
        for t in snap.tracks.iter() {
            let trt = self.tracks.entry(t.id).or_default();
            if trt.l.len() < BLOCK {
                trt.l = vec![0.0; BLOCK];
                trt.r = vec![0.0; BLOCK];
                trt.tl = vec![0.0; BLOCK];
                trt.tr = vec![0.0; BLOCK];
                trt.il = vec![0.0; BLOCK];
                trt.ir = vec![0.0; BLOCK];
                trt.ol = vec![0.0; BLOCK];
                trt.or = vec![0.0; BLOCK];
                trt.gl = vec![0.0; BLOCK];
                trt.gr = vec![0.0; BLOCK];
                trt.cl = vec![0.0; BLOCK];
                trt.cr = vec![0.0; BLOCK];
                trt.ctl = vec![0.0; BLOCK];
                trt.ctr = vec![0.0; BLOCK];
            }
            trt.gl[..n].fill(0.0);
            trt.gr[..n].fill(0.0);
            trt.events.clear();
            if trt.flush {
                for (k, _) in trt.held.drain(..) {
                    trt.events.push(MidiEvent::note_off(0, k));
                }
                trt.flush = false;
            }
            if trt.all_off {
                trt.events.push(MidiEvent::all_notes_off(0));
                trt.all_off = false;
            }
            for (id, e) in live {
                if *id == t.id {
                    trt.events.push(MidiEvent { offset: 0, ..*e });
                }
            }
            // arrangement notes, or the launched session clips' (a track plays one or the other)
            if playing {
                // a sampler that fits its sample to the notes needs their lengths
                let fits = t.insts.iter().any(|s| matches!(&s.inst, InstSnap::Sampler(u) if u.iter().flatten().any(|rt| rt.settings().stretch.per_note())));
                let session = snap.session_only || t.launch.iter().any(|l| l.live(b0, b1));
                if session != trt.session {
                    trt.session = session;
                    for (k, _) in trt.held.drain(..) {
                        trt.events.push(MidiEvent::note_off(0, k));
                    }
                }
                let mut lp = [(0usize, 0.0f64, 0.0f64, 0.0f64); 8];
                let nl = launch_passes(&t.launch, b0, b1, 0.0, &mut lp);
                let arr = t.clips.iter().filter(|_| !session).map(|c| (c, c.start, c.len, c.start));
                let ses = lp[..nl].iter().map(|&(li, s, l, f)| (&t.launch[li].clip, s, l, f));
                for (c, c_start, c_len, from) in arr.chain(ses) {
                    let ClipSnapData::Midi(notes) = &c.data else { continue };
                    let cs = smp(c_start);
                    let ce = smp(c_start + c_len);
                    if ce <= p as f64 || cs >= p_end as f64 {
                        continue;
                    }
                    let has_slides = notes.iter().any(|n| n.slide);
                    for note in notes.iter() {
                        if note.start >= c_len || note.start < 0.0 || note.slide {
                            continue;
                        }
                        let on = smp(c_start + note.start).round() as u64;
                        let off = smp(c_start + (note.start + note.len).min(c_len)).round() as u64;
                        if has_slides && on < p_end && off > p {
                            slide_events(&mut trt.events, notes, note, c_start, &smp, &beat_of, p, n, on, off, c_len);
                        }
                        if on >= p && on < p_end && off > on && c_start + note.start >= from - 1e-9 {
                            // the note-off is due at `off`, whatever happens to the clip meanwhile
                            trt.held.push((note.key, off));
                            if note.sub > 0 {
                                trt.events.push(MidiEvent::sub((on - p) as u32, note.key, note.sub));
                            }
                            if note.syl > 0 || note.syl_off > 0.0 || fits {
                                let len = tm.secs(c_start + (note.start + note.len).min(c_len)) - tm.secs(c_start + note.start);
                                trt.events.push(MidiEvent::slice((on - p) as u32, note.key, note.syl, note.syl_off, len));
                            }
                            trt.events.push(MidiEvent::note_on((on - p) as u32, note.key, note.vel));
                        }
                    }
                }
                // the note-offs due in this block, kept from their note-ons: they never depend
                // on finding the clip again (it may have ended on this block's first sample, been
                // moved, muted, shortened or deleted since)
                let mut i = 0;
                while i < trt.held.len() {
                    let (k, off) = trt.held[i];
                    if off < p_end {
                        trt.held.remove(i);
                        trt.events.push(MidiEvent::note_off(off.saturating_sub(p) as u32, k));
                    } else {
                        i += 1;
                    }
                }
            }
            // at one offset: note offs, then note ons, then the tunings of the new notes
            trt.events.sort_by_key(|e| (e.offset, if e.is_tuning() { 2u8 } else { e.is_note_on() as u8 }));
        }
        // modulators: outputs at the block's start, the notes, then outputs at its end
        let (c0, c1) = (self.clock, self.clock + n as f64 / sr);
        self.clock = c1;
        let lfos = &snap.auto.lfos;
        if self.mod_notes.len() != lfos.len() || self.mod_notes.iter().zip(lfos).any(|(a, l)| a.0 != l.id) {
            let old = std::mem::take(&mut self.mod_notes);
            self.mod_notes = lfos.iter().map(|l| (l.id, old.iter().find(|o| o.0 == l.id).map(|o| o.1).unwrap_or_default())).collect();
        }
        let [mut m0, mut m1] = std::mem::take(&mut self.mod_v);
        m0.clear();
        m1.clear();
        for (li, l) in lfos.iter().enumerate() {
            let ns = &mut self.mod_notes[li].1;
            m0.push(l.output(ns, b0, s0, c0, bpm).1);
            if let Some(src) = &snap.auto.sources[li] {
                for t in snap.tracks.iter().filter(|t| src.is_empty() || src.contains(&t.id)) {
                    let Some(trt) = self.tracks.get(&t.id) else { continue };
                    for e in &trt.events {
                        let te = c0 + e.offset as f64 / sr;
                        if e.is_note_on() {
                            note_event(l, ns, te, true, e.d1, e.d2);
                        } else if e.is_note_off() {
                            note_event(l, ns, te, false, e.d1, 0);
                        } else if e.status & 0xF0 == 0xB0 && e.d1 == 123 {
                            notes_off(l, ns, te);
                        }
                    }
                }
            }
            let (cy, v) = l.output(ns, b1, s1, c1, bpm);
            snap.auto.out.set(li, l.id, cy, v);
            m1.push(v);
        }
        for li in lfos.len()..MOD_OUT {
            snap.auto.out.set(li, 0, 0.0, 0.0);
        }
        for i in 0..snap.auto.targets.len() {
            av.push([snap.auto.value_with(i, b0, &m0), snap.auto.value_with(i, b1, &m1)]);
        }
        self.mod_v = [m0, m1];
        for &ti in snap.order.iter() {
            let Some(t) = snap.tracks.get(ti) else { continue };
            // sidechain keys: the source tracks' outputs (this block's, as sources run
            // first; the previous block's in a loop)
            let mut k = 0;
            for fx in t.fx.iter().filter(|f| f.enabled) {
                if let Some(src) = fx.sidechain {
                    if k < MAX_KEYS {
                        let [kl, kr] = &mut self.keys[k];
                        match self.tracks.get(&src) {
                            Some(s) if s.ol.len() >= n => {
                                kl[..n].copy_from_slice(&s.ol[..n]);
                                kr[..n].copy_from_slice(&s.or[..n]);
                            }
                            _ => {
                                kl[..n].fill(0.0);
                                kr[..n].fill(0.0);
                            }
                        }
                    }
                    k += 1;
                }
            }
            let trt = self.tracks.get_mut(&t.id).expect("added above");
            // video only: no sound at all
            if t.silent {
                for b in [&mut trt.l, &mut trt.r, &mut trt.ol, &mut trt.or] {
                    b[..n].fill(0.0);
                }
                continue;
            }
            // a group starts from the tracks inside it (they ran first)
            trt.l[..n].copy_from_slice(&trt.gl[..n]);
            trt.r[..n].copy_from_slice(&trt.gr[..n]);
            // frozen: its audio from the song start in place of instruments, clips and inserts
            if let Some(buf) = &t.frozen {
                if playing && !buf.is_empty() {
                    let ratio = buf.sample_rate as f64 / sr;
                    let ch0 = &buf.channels[0];
                    let ch1 = &buf.channels[(buf.num_channels() - 1).min(1)];
                    for i in 0..n {
                        let src = (p + i as u64) as f64 * ratio;
                        let k = src as usize;
                        if k + 1 >= ch0.len() {
                            break;
                        }
                        let f = (src - k as f64) as f32;
                        trt.l[i] += ch0[k] + (ch0[k + 1] - ch0[k]) * f;
                        trt.r[i] += ch1[k] + (ch1[k + 1] - ch1[k]) * f;
                    }
                }
            }
            // instrument rack: every slot gets the notes in its key range (transposed)
            if t.frozen.is_none() {
                let TrackRt { voices, events, ev2, il, ir, l, r, bend_sent, slot_delay, .. } = &mut *trt;
                for slot in &t.insts {
                    ev2.clear();
                    for e in events.iter() {
                        if e.is_note_on() || e.is_note_off() || e.is_tuning() || e.is_sampler_only() {
                            if e.d1 < slot.key_lo || e.d1 > slot.key_hi {
                                continue;
                            }
                            let k = (e.d1 as i32 + slot.transpose).clamp(0, 127) as u8;
                            ev2.push(MidiEvent { d1: k, ..*e });
                        } else {
                            ev2.push(*e);
                        }
                    }
                    if slot.bend_range > 0 {
                        tunings_to_pitch_bend(ev2, bend_sent.entry(slot.id).or_insert(0.0), slot.bend_range as f64);
                    }
                    il[..n].fill(0.0);
                    ir[..n].fill(0.0);
                    match &slot.inst {
                        InstSnap::Sampler(s) => {
                            let v = voices.entry(slot.id).or_default();
                            // the sampler's automated / modulated parameters (block-end values; the
                            // sampler smooths them)
                            let sampled = snap.auto.targets.iter().any(|x| matches!(x.target, Target::Sampler { slot: sl, .. } if sl == slot.id));
                            for (i, m) in v.mods.iter_mut().enumerate() {
                                *m = if sampled { auto_val(&snap.auto, &av, Target::Sampler { track: t.id, slot: slot.id, param: i as u8 }).map(|x| x[1]) } else { None };
                            }
                            v.offline = self.offline;
                            v.spb = 60.0 / bpm.max(1.0);
                            v.render_with(&|i| s.get(i as usize).and_then(|x| x.as_deref()), ev2, [&mut il[..n], &mut ir[..n]], sr)
                        }
                        InstSnap::Plugin(pl) => {
                            // syllable choices are for samplers only
                            ev2.retain(|e| !e.is_sampler_only());
                            let mut g = pl.lock();
                            apply_params(&snap.auto, &av, &mut self.sent, slot.id, &mut **g);
                            g.set_transport(&tp);
                            g.process_block([&self.zeros[..n], &self.zeros[..n]], [&mut il[..n], &mut ir[..n]], ev2);
                        }
                    }
                    if slot.delay > 0 {
                        slot_delay.entry(slot.id).or_default().run(&mut il[..n], &mut ir[..n], slot.delay);
                    }
                    let g = ramp_gains(slot.volume, slot.pan, auto_val(&snap.auto, &av, Target::SlotVolume(t.id, slot.id)), auto_val(&snap.auto, &av, Target::SlotPan(t.id, slot.id)));
                    for i in 0..n {
                        l[i] += il[i] * ramp(i, g, 0);
                        r[i] += ir[i] * ramp(i, g, 1);
                    }
                }
            }
            // audio clips (or the launched session clips)
            if playing && t.frozen.is_none() {
                let session = snap.session_only || t.launch.iter().any(|l| l.live(b0, b1));
                let tail_b = super::project::CLIP_FX_TAIL_SECS * bpm / 60.0;
                let mut lp = [(0usize, 0.0f64, 0.0f64, 0.0f64); 8];
                let nl = launch_passes(&t.launch, b0, b1, tail_b, &mut lp);
                let arr = t.clips.iter().filter(|_| !session).map(|c| (c, c.start, c.len, c.start));
                let ses = lp[..nl].iter().map(|&(li, s, l, f)| (&t.launch[li].clip, s, l, f));
                for (c, c_start, c_len, from) in arr.chain(ses) {
                    let ClipSnapData::Audio { buf, offset, gain, fade_in, fade_out } = &c.data else { continue };
                    let cs = smp(c_start) as i64;
                    let ce = smp(c_start + c_len) as i64;
                    let has_fx = c.fx.iter().any(|f| f.enabled);
                    // a clip's effects run on past its end for their tails
                    let tail_end = if has_fx { ce + (super::project::CLIP_FX_TAIL_SECS * sr) as i64 } else { ce };
                    if (p as i64) >= tail_end || (p_end as i64) <= cs || buf.is_empty() {
                        continue;
                    }
                    let a = (p as i64).max(cs).max(smp(from) as i64);
                    let b = (p_end as i64).min(ce);
                    let TrackRt { l: tl_, r: tr_, cl, cr, ctl, ctr, .. } = &mut *trt;
                    if has_fx {
                        cl[..n].fill(0.0);
                        cr[..n].fill(0.0);
                    }
                    let (dl, dr): (&mut [f32], &mut [f32]) = if has_fx { (&mut cl[..], &mut cr[..]) } else { (&mut tl_[..], &mut tr_[..]) };
                    let ratio = buf.sample_rate as f64 / sr;
                    let ch0 = &buf.channels[0];
                    let ch1 = &buf.channels[(buf.num_channels() - 1).min(1)];
                    // fades (in output samples) and a short anti-click where the clip cuts into the audio
                    let clip_n = (ce - cs) as f64;
                    let audio_end = cs as f64 + (ch0.len() as f64 - *offset as f64) / ratio;
                    let (fi, fo) = (smp(c_start + fade_in.len.min(c_len)) - cs as f64, ce as f64 - smp(c_start + c_len - fade_out.len.min(c_len)));
                    let declick = super::project::DECLICK_SECS * sr;
                    let (cut_in, cut_out) = (*offset > 0, audio_end > ce as f64 + 1.0);
                    let fading = fi > 0.0 || fo > 0.0 || cut_in || cut_out;
                    for i in a..b {
                        let src = *offset as f64 + (i - cs) as f64 * ratio;
                        let k = src as usize;
                        if k + 1 >= ch0.len() {
                            break;
                        }
                        let f = (src - k as f64) as f32;
                        let o = (i - p as i64) as usize;
                        let g = if fading { gain * super::project::clip_fade_gain((i - cs) as f64, clip_n, (fi, *fade_in), (fo, *fade_out), declick, cut_in, cut_out) } else { *gain };
                        dl[o] += (ch0[k] + (ch0[k + 1] - ch0[k]) * f) * g;
                        dr[o] += (ch1[k] + (ch1[k + 1] - ch1[k]) * f) * g;
                    }
                    if has_fx {
                        for fx in c.fx.iter().filter(|f| f.enabled) {
                            {
                                let mut g = fx.plugin.lock();
                                apply_params(&snap.auto, &av, &mut self.sent, fx.id, &mut **g);
                                g.set_transport(&tp);
                                g.set_sidechain(None);
                                g.process_block([&cl[..n], &cr[..n]], [&mut ctl[..n], &mut ctr[..n]], &[]);
                            }
                            let m = fx.mix;
                            for i in 0..n {
                                cl[i] = cl[i] * (1.0 - m) + ctl[i] * m;
                                cr[i] = cr[i] * (1.0 - m) + ctr[i] * m;
                            }
                        }
                        for i in 0..n {
                            tl_[i] += cl[i];
                            tr_[i] += cr[i];
                        }
                    }
                }
            }
            // fx
            let mut k = 0;
            for fx in &t.fx {
                if !fx.enabled || t.frozen.is_some() {
                    continue;
                }
                {
                    let mut g = fx.plugin.lock();
                    apply_params(&snap.auto, &av, &mut self.sent, fx.id, &mut **g);
                    g.set_transport(&tp);
                    if fx.sidechain.is_some() {
                        match self.keys.get(k) {
                            Some([kl, kr]) => g.set_sidechain(Some([&kl[..n], &kr[..n]])),
                            None => g.set_sidechain(None),
                        }
                        k += 1;
                    } else {
                        g.set_sidechain(None);
                    }
                    g.process_block([&trt.l[..n], &trt.r[..n]], [&mut trt.tl[..n], &mut trt.tr[..n]], &[]);
                }
                let m = fx.mix;
                for i in 0..n {
                    trt.l[i] = trt.l[i] * (1.0 - m) + trt.tl[i] * m;
                    trt.r[i] = trt.r[i] * (1.0 - m) + trt.tr[i] * m;
                }
            }
            let g = ramp_gains(t.volume, t.pan, auto_val(&snap.auto, &av, Target::TrackVolume(t.id)), auto_val(&snap.auto, &av, Target::TrackPan(t.id)));
            let sign = if t.invert { -1.0 } else { 1.0 };
            let mut pk = [0.0f32; 2];
            for i in 0..n {
                trt.ol[i] = trt.l[i] * ramp(i, g, 0) * sign;
                trt.or[i] = trt.r[i] * ramp(i, g, 1) * sign;
            }
            if t.delay > 0 {
                let TrackRt { ol, or, delay, .. } = &mut *trt;
                delay.run(&mut ol[..n], &mut or[..n], t.delay);
            }
            if t.audible {
                for i in 0..n {
                    pk[0] = pk[0].max(trt.ol[i].abs());
                    pk[1] = pk[1].max(trt.or[i].abs());
                }
            }
            trt.peak = [trt.peak[0].max(pk[0]), trt.peak[1].max(pk[1])];
            if t.audible {
                // sends into groups (before the fader: after the effects)
                let (ol, or) = (std::mem::take(&mut trt.ol), std::mem::take(&mut trt.or));
                let (pl, pr) = (std::mem::take(&mut trt.l), std::mem::take(&mut trt.r));
                for &(to, amount, pre) in &t.sends {
                    let Some(g) = self.tracks.get_mut(&to).filter(|g| g.gl.len() >= n) else { continue };
                    let (sl, sr) = if pre { (&pl, &pr) } else { (&ol, &or) };
                    for i in 0..n {
                        g.gl[i] += sl[i] * amount;
                        g.gr[i] += sr[i] * amount;
                    }
                }
                let trt = self.tracks.get_mut(&t.id).expect("added above");
                (trt.l, trt.r) = (pl, pr);
                // into its group, else the master
                let (dl, dr) = match t.parent.and_then(|g| self.tracks.get_mut(&g)).filter(|g| g.gl.len() >= n) {
                    Some(g) => (&mut g.gl, &mut g.gr),
                    None => (&mut self.ml, &mut self.mr),
                };
                for i in 0..n {
                    dl[i] += ol[i];
                    dr[i] += or[i];
                }
                let trt = self.tracks.get_mut(&t.id).expect("added above");
                (trt.ol, trt.or) = (ol, or);
            }
        }
        // metronome
        if playing && snap.metronome {
            let mut prev = beat_of(p as f64 - 1.0);
            for i in 0..n {
                let beat = beat_of((p + i as u64) as f64);
                let click = tm.click_at(prev, beat);
                prev = beat;
                if let Some(bar) = click {
                    self.click_hz = if bar { 1600.0 } else { 1000.0 };
                    self.click_left = (0.03 * sr) as usize;
                    self.click_phase = 0.0;
                }
                if self.click_left > 0 {
                    let env = self.click_left as f64 / (0.03 * sr);
                    let v = ((self.click_phase * std::f64::consts::TAU).sin() * env * env * 0.35) as f32;
                    self.click_phase += self.click_hz / sr;
                    self.click_left -= 1;
                    self.ml[i] += v;
                    self.mr[i] += v;
                }
            }
        }
        // master
        for fx in &snap.master_fx {
            if !fx.enabled {
                continue;
            }
            {
                let mut g = fx.plugin.lock();
                apply_params(&snap.auto, &av, &mut self.sent, fx.id, &mut **g);
                g.set_transport(&tp);
                g.process_block([&self.ml[..n], &self.mr[..n]], [&mut self.mtl[..n], &mut self.mtr[..n]], &[]);
            }
            let m = fx.mix;
            for i in 0..n {
                self.ml[i] = self.ml[i] * (1.0 - m) + self.mtl[i] * m;
                self.mr[i] = self.mr[i] * (1.0 - m) + self.mtr[i] * m;
            }
        }
        // a tap: one track's signal instead of the master
        if let Some((id, pt)) = snap.tap {
            self.auto_vals = av;
            match self.tracks.get(&id).filter(|t| t.l.len() >= n) {
                Some(t) => {
                    let (l, r) = match pt {
                        super::project::TapPoint::PreFader => (&t.l, &t.r),
                        super::project::TapPoint::PostFader => (&t.ol, &t.or),
                    };
                    out_l.copy_from_slice(&l[..n]);
                    out_r.copy_from_slice(&r[..n]);
                }
                None => {
                    out_l.fill(0.0);
                    out_r.fill(0.0);
                }
            }
            return;
        }
        let mv = auto_val(&snap.auto, &av, Target::MasterVolume).map(|a| [norm_to_vol(a[0]), norm_to_vol(a[1])]).unwrap_or([snap.master_volume; 2]);
        self.auto_vals = av;
        for i in 0..n {
            let mv = mv[0] + (mv[1] - mv[0]) * (i as f32 / n as f32);
            out_l[i] = self.ml[i] * mv;
            out_r[i] = self.mr[i] * mv;
            self.master_peak[0] = self.master_peak[0].max(out_l[i].abs());
            self.master_peak[1] = self.master_peak[1].max(out_r[i].abs());
        }
    }
}

pub struct Engine {
    pub shared: Arc<Shared>,
    _stream: Option<crate::audio_dev::Stream>,
    /// The audio input (opened for the first recording): (stream, its sample rate).
    input: Option<(crate::audio_dev::Stream, u32)>,
    pub device_name: String,
    /// The audio backend in use ("ALSA", "JACK"…).
    pub host: String,
    /// Frames per callback when the device was given a fixed size (0: its default).
    pub buffer: u32,
    pub error: Option<String>,
}

impl Engine {
    pub fn new() -> Self {
        match Self::try_new() {
            Ok(e) => e,
            Err(e) => {
                let shared = Arc::new(Shared::new(48000));
                Engine { shared, _stream: None, input: None, device_name: String::new(), host: String::new(), buffer: 0, error: Some(format!("{e:#}")) }
            }
        }
    }

    fn try_new() -> Result<Self> {
        let out = crate::audio_dev::open_output(&crate::settings::get().audio, None)?;
        let shared = Arc::new(Shared::new(out.rate));
        let mut e = Engine { shared, _stream: None, input: None, device_name: String::new(), host: String::new(), buffer: 0, error: None };
        e.start(out)?;
        Ok(e)
    }

    fn start(&mut self, out: crate::audio_dev::Output) -> Result<()> {
        let (name, host, buffer) = (out.name.clone(), out.host.clone(), out.buffer);
        let stream = out.start("audio stream", callback(self.shared.clone()))?;
        (self._stream, self.device_name, self.host, self.buffer, self.error) = (Some(stream), name, host, buffer, None);
        Ok(())
    }

    /// Open the audio device again with the current Settings (after they changed; `App::reopen_audio`
    /// closes the editor's player first, which ASIO needs). The
    /// engine keeps its sample rate: a device that can't run at it is refused, and a new
    /// rate applies at the next start.
    pub fn reopen(&mut self) -> Result<()> {
        self._stream = None;
        self.input = None;
        crate::audio_dev::closed();
        let sr = self.sample_rate();
        let r = crate::audio_dev::open_output(&crate::settings::get().audio, Some(sr)).and_then(|out| {
            if out.rate != sr {
                return Err(anyhow!("{} can't run at {sr} Hz: the new rate applies when Karvus starts again", out.name));
            }
            self.start(out)
        });
        if let Err(e) = &r {
            self.error = Some(format!("{e:#}"));
        }
        r
    }

    pub fn sample_rate(&self) -> u32 {
        self.shared.sample_rate
    }

    /// Open the audio input from Settings (once). Returns its sample rate.
    pub fn open_input(&mut self) -> Result<u32> {
        if let Some((_, sr)) = &self.input {
            return Ok(*sr);
        }
        let input = crate::audio_dev::open_input(&crate::settings::get().audio)?;
        let sr = input.rate;
        let shared = self.shared.clone();
        shared.rec_buf.lock().reserve(1 << 18);
        // while recording, frames go to `Shared::rec_buf` as stereo (a mono input on both
        // sides). The UI drains the buffer every frame, so it rarely grows.
        let stream = input.start(move |data, channels| {
            if !shared.rec_on.load(Ordering::Relaxed) {
                return;
            }
            let mut b = shared.rec_buf.lock();
            for f in data.chunks(channels) {
                b.push(f[0]);
                b.push(f[if channels > 1 { 1 } else { 0 }]);
            }
        })?;
        self.input = Some((stream, sr));
        Ok(sr)
    }
}

impl Shared {
    /// Engine state without an audio device (offline rendering / tests).
    pub fn offline(sr: u32) -> Arc<Self> {
        Arc::new(Self::new(sr))
    }

    fn new(sr: u32) -> Self {
        Self {
            snap: Mutex::new(Arc::new(Snap::default())),
            transport: Mutex::new(Transport::default()),
            live: Mutex::new(Vec::new()),
            midi_targets: Mutex::new(Vec::new()),
            midi_sub: std::sync::atomic::AtomicU8::new(0),
            rt: Mutex::new(Rt::new(sr as f64)),
            meters: Mutex::new((Vec::with_capacity(64), [0.0; 2])),
            suspended: AtomicBool::new(false),
            monitor: AtomicU32::new(0),
            preview: Mutex::new(None),
            sample_rate: sr,
            load: std::sync::atomic::AtomicU32::new(0),
            rec_on: AtomicBool::new(false),
            rec_buf: Mutex::new(Vec::new()),
        }
    }

    /// The DSP load since the last call (0..1, can go above 1 when it can't keep up).
    pub fn take_load(&self) -> f32 {
        f32::from_bits(self.load.swap(0, Ordering::Relaxed))
    }

    /// How late the master output is after plugin delay compensation (samples).
    pub fn latency(&self) -> usize {
        self.snap.lock().latency
    }

    pub fn set_snap(&self, s: Snap) {
        *self.snap.lock() = Arc::new(s);
    }

    pub fn play(&self) {
        self.transport.lock().playing = true;
    }

    pub fn stop(&self) {
        let mut t = self.transport.lock();
        t.playing = false;
        t.jumped = true;
    }

    pub fn seek(&self, pos: u64) {
        let mut t = self.transport.lock();
        t.pos = pos;
        t.jumped = true;
    }

    pub fn is_playing(&self) -> bool {
        self.transport.lock().playing
    }

    pub fn position(&self) -> u64 {
        self.transport.lock().pos
    }

    pub fn send_live(&self, track: u64, e: MidiEvent) {
        self.live.lock().push((track, e));
    }

    pub fn preview(&self, buf: Arc<AudioBuf>) {
        self.preview_from(buf, 0.0);
    }

    /// Preview `buf` from sample `pos` on; one that is playing jumps there.
    pub fn preview_from(&self, buf: Arc<AudioBuf>, pos: f64) {
        let mut g = self.preview.lock();
        if let Some(p) = g.as_mut().filter(|p| !p.done && Arc::ptr_eq(&p.buf, &buf)) {
            p.jump = Some(pos);
            p.stopping = false;
            return;
        }
        let step = buf.sample_rate as f64 / self.sample_rate as f64;
        // from the very start there is nothing to fade in: keep the attack
        let gain = if pos <= 0.0 { 1.0 } else { 0.0 };
        let old = g.replace(Preview { buf, pos, step, gain, jump: None, stopping: false, done: false });
        // (a long sound takes a while to free: not while the audio thread may wait)
        drop(g);
        drop(old);
    }

    /// Where the preview of `buf` is (samples), while it plays.
    pub fn preview_pos(&self, buf: &Arc<AudioBuf>) -> Option<f64> {
        let g = self.preview.lock();
        g.as_ref().filter(|p| !p.done && !p.stopping && Arc::ptr_eq(&p.buf, buf)).map(|p| p.jump.unwrap_or(p.pos))
    }

    /// End the preview, whatever it plays.
    pub fn stop_preview(&self) {
        if let Some(p) = self.preview.lock().as_mut() {
            p.jump = None;
            p.stopping = true;
        }
    }

    /// Release every hanging note (e.g. after editing).
    pub fn panic(&self) {
        self.rt.lock().release_all(true);
    }

    /// Take decayed peak meters (track id -> [l, r]).
    pub fn take_meters(&self) -> (HashMap<u64, [f32; 2]>, [f32; 2]) {
        let mut g = self.meters.lock();
        let mut m = HashMap::with_capacity(g.0.len());
        for (id, p) in g.0.iter_mut() {
            m.insert(*id, *p);
            *p = [0.0; 2];
        }
        let mm = g.1;
        g.1 = [0.0; 2];
        (m, mm)
    }

    /// Hand the block's peaks to `meters` (audio thread; never waits).
    fn publish_meters(&self, rt: &mut Rt) {
        let Some(mut g) = self.meters.try_lock() else { return };
        for (id, t) in rt.tracks.iter_mut() {
            match g.0.iter_mut().find(|e| e.0 == *id) {
                Some(e) => e.1 = [e.1[0].max(t.peak[0]), e.1[1].max(t.peak[1])],
                None => g.0.push((*id, t.peak)),
            }
            t.peak = [0.0; 2];
        }
        g.1 = [g.1[0].max(rt.master_peak[0]), g.1[1].max(rt.master_peak[1])];
        rt.master_peak = [0.0; 2];
    }

    /// Offline mixdown of `len` samples from the song start (no loop). The realtime stream
    /// is paused while rendering; plugins keep their state.
    pub fn render_offline(&self, snap: &Snap, len: u64, progress: &dyn Fn(f32)) -> AudioBuf {
        self.render_offline_from(snap, 0, len, progress)
    }

    /// Offline render of `len` samples starting `start` samples into the song.
    pub fn render_offline_from(&self, snap: &Snap, start: u64, len: u64, progress: &dyn Fn(f32)) -> AudioBuf {
        self.suspended.store(true, Ordering::SeqCst);
        let mut guard = self.rt.lock();
        guard.release_all(true);
        // let instruments receive the note-offs before the render starts
        let mut dl = vec![0.0f32; BLOCK];
        let mut dr = vec![0.0f32; BLOCK];
        guard.process(snap, false, 0, &[], &mut dl, &mut dr, false);
        let mut rt = Rt::new(self.sample_rate as f64);
        rt.offline = true;
        let mut out = AudioBuf::new(2, len as usize, self.sample_rate);
        let mut pos = 0u64;
        let chunk = BLOCK * 16;
        while pos < len {
            let n = chunk.min((len - pos) as usize);
            let (l, r) = out.channels.split_at_mut(1);
            rt.process(snap, true, start + pos, &[], &mut l[0][pos as usize..pos as usize + n], &mut r[0][pos as usize..pos as usize + n], false);
            pos += n as u64;
            progress(pos as f32 / len as f32);
        }
        // silence the offline voices in the plugins
        rt.release_all(true);
        rt.process(snap, false, 0, &[], &mut dl, &mut dr, false);
        guard.release_all(true);
        drop(guard);
        self.suspended.store(false, Ordering::SeqCst);
        out
    }
}

fn callback(shared: Arc<Shared>) -> impl FnMut(&mut [f32], usize) + Send + 'static {
    let mut l = vec![0.0f32; 8192];
    let mut r = vec![0.0f32; 8192];
    move |data: &mut [f32], channels: usize| {
        let t0 = std::time::Instant::now();
        let frames = data.len() / channels.max(1);
        if l.len() < frames {
            l.resize(frames, 0.0);
            r.resize(frames, 0.0);
        }
        if shared.suspended.load(Ordering::Relaxed) {
            for s in data.iter_mut() {
                *s = 0.0;
            }
            return;
        }
        let snap = shared.snap.lock().clone();
        let (playing, pos, jumped) = {
            let mut t = shared.transport.lock();
            let j = t.jumped;
            t.jumped = false;
            (t.playing, t.pos, j)
        };
        let live = std::mem::take(&mut *shared.live.lock());
        let new_pos = {
            let Some(mut rt) = shared.rt.try_lock_for(std::time::Duration::from_millis(2)) else {
                for s in data.iter_mut() {
                    *s = 0.0;
                }
                return;
            };
            if jumped {
                rt.release_all(false);
            }
            let p = rt.process(&snap, playing, pos, &live, &mut l[..frames], &mut r[..frames], true);
            shared.publish_meters(&mut rt);
            p
        };
        if playing {
            let mut t = shared.transport.lock();
            if !t.jumped && t.playing {
                t.pos = new_pos;
            }
        }
        // browser / clip preview
        {
            let mut pv = shared.preview.lock();
            if let Some(p) = pv.as_mut() {
                p.mix(&mut l[..frames], &mut r[..frames], shared.sample_rate);
            }
        }
        monitor(shared.monitor.load(Ordering::Relaxed), &mut l[..frames], &mut r[..frames]);
        for (i, frame) in data.chunks_mut(channels).enumerate() {
            for (c, o) in frame.iter_mut().enumerate() {
                let v = if c == 0 { l[i] } else if c == 1 { r[i] } else { 0.0 };
                *o = v.clamp(-1.0, 1.0);
            }
        }
        let load = t0.elapsed().as_secs_f32() * shared.sample_rate as f32 / frames.max(1) as f32;
        let _ = shared.load.fetch_max(load.to_bits(), Ordering::Relaxed);
    }
}

/// Tuning events for one sounding note bent by slide notes, every few samples while a
/// slide moves it and at the end of each slide. `on` / `off`: the note's sample range.
#[allow(clippy::too_many_arguments)]
/// The passes of each launched clip that touch `b0 - back .. b1`: (launch index, start,
/// length, play from). No allocation (audio thread).
fn launch_passes(launch: &[super::session::LaunchSnap], b0: f64, b1: f64, back: f64, out: &mut [(usize, f64, f64, f64); 8]) -> usize {
    let mut n = 0;
    for (li, l) in launch.iter().enumerate() {
        let mut tmp = [(0.0, 0.0, 0.0); 4];
        let k = l.passes(b0, b1, back, &mut tmp);
        for &(s, len, from) in &tmp[..k] {
            if n < out.len() {
                out[n] = (li, s, len, from);
                n += 1;
            }
        }
    }
    n
}

fn slide_events(out: &mut Vec<MidiEvent>, notes: &[Note], note: &Note, clip_start: f64, smp: &dyn Fn(f64) -> f64, beat_of: &dyn Fn(f64) -> f64, p: u64, n: usize, on: u64, off: u64, clip_len: f64) {
    const STEP: usize = 32;
    let p_end = p + n as u64;
    let ramps = || {
        notes.iter().filter(|s| s.slide && s.start >= note.start && s.start < (note.start + note.len).min(clip_len)).map(|s| (smp(clip_start + s.start).round() as u64, smp(clip_start + s.start + s.len).round() as u64))
    };
    if !ramps().any(|(a, b)| a < p_end && b >= p) {
        return;
    }
    let at = |x: u64| MidiEvent::tuning((x - p) as u32, note.key, slide_bend(notes, note, beat_of(x as f64) - clip_start));
    for o in (0..n).step_by(STEP) {
        let x = p + o as u64;
        if x >= on && x < off {
            out.push(at(x));
        }
    }
    // exactly on the target when a slide ends
    for (_, b) in ramps() {
        if b >= p && b < p_end && b >= on && b < off {
            out.push(at(b));
        }
    }
}

/// VST2 has no per-note tuning: send the newest tuning as channel pitch bend, and centre
/// the bend again before a note starts unbent.
fn tunings_to_pitch_bend(ev: &mut Vec<MidiEvent>, sent: &mut f64, range: f64) {
    if !ev.iter().any(|e| e.is_tuning() || (e.is_note_on() && *sent != 0.0)) {
        return;
    }
    let mut out = Vec::with_capacity(ev.len());
    for e in ev.iter() {
        if e.is_tuning() {
            let v = (e.semitones() / range).clamp(-1.0, 1.0);
            if (v - *sent).abs() > 1e-5 {
                *sent = v;
                out.push(MidiEvent::pitch_bend(e.offset, v));
            }
        } else {
            if e.is_note_on() && *sent != 0.0 {
                *sent = 0.0;
                out.push(MidiEvent::pitch_bend(e.offset, 0.0));
            }
            out.push(*e);
        }
    }
    *ev = out;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vst2_slides_become_pitch_bend() {
        let mut ev = vec![MidiEvent::note_on(0, 60, 100), MidiEvent::tuning(10, 60, 1.0), MidiEvent::tuning(20, 60, 1.0), MidiEvent::note_on(30, 64, 100)];
        let mut sent = 0.0;
        tunings_to_pitch_bend(&mut ev, &mut sent, 2.0);
        let bends: Vec<(u32, u16)> = ev.iter().filter(|e| e.status == 0xE0).map(|e| (e.offset, e.d1 as u16 | (e.d2 as u16) << 7)).collect();
        // half the range up once (repeats dropped), then centred before the next note
        assert_eq!(bends, vec![(10, 8192 + 4096), (30, 8192)]);
        assert_eq!(sent, 0.0);
        assert!(ev.iter().all(|e| !e.is_tuning()));
    }
}

#[cfg(test)]
mod held_note_tests {
    use super::*;
    use crate::daw::project::{ClipData, Note, TrackKind};

    /// A note that lasts to its clip's end gets its note-off even when the clip ends just
    /// before a block boundary (the off rounds onto the next block's first sample).
    #[test]
    fn note_off_at_a_clip_end_on_a_block_boundary() {
        let sr = 48000.0;
        let mut d = crate::daw::DawState::new();
        d.project.bpm = 120.0;
        let tid = d.project.tracks.iter().find(|t| t.kind == TrackKind::Instrument).unwrap().id;
        // 1023.7 samples long: the end rounds to 1024, the start of the third block
        let len = 1023.7 / 24000.0;
        let cid = d.add_midi_clip(tid, 0.0, len).unwrap();
        if let Some(c) = d.project.clip_mut(cid) {
            c.len = len;
            c.data = ClipData::Midi(vec![Note { start: 0.0, len, key: 60, vel: 100, ..Default::default() }]);
        }
        let snap = d.project.snapshot();
        let mut rt = Rt::new(sr);
        let (mut l, mut r) = (vec![0.0f32; BLOCK], vec![0.0f32; BLOCK]);
        let mut pos = 0;
        for _ in 0..4 {
            pos = rt.process(&snap, true, pos, &[], &mut l, &mut r, false);
        }
        let held = rt.tracks.get(&tid).map(|t| t.held.clone()).unwrap_or_default();
        assert!(held.is_empty(), "still held after the clip ended: {held:?}");
        // a clip deleted while its note sounds: the note still ends on time
        if let Some(c) = d.project.clip_mut(cid) {
            c.len = 1.0;
            c.data = ClipData::Midi(vec![Note { start: 0.0, len: 0.5, key: 62, vel: 100, ..Default::default() }]);
        }
        let mut rt = Rt::new(sr);
        let mut pos = rt.process(&d.project.snapshot(), true, 0, &[], &mut l, &mut r, false);
        assert_eq!(rt.tracks[&tid].held.len(), 1, "the note started");
        d.project.tracks.iter_mut().for_each(|t| t.clips.clear());
        let empty = d.project.snapshot();
        for _ in 0..30 {
            pos = rt.process(&empty, true, pos, &[], &mut l, &mut r, false);
        }
        assert!(rt.tracks[&tid].held.is_empty(), "still held after its clip was deleted");
    }
}

#[cfg(test)]
mod monitor_tests {
    use super::*;

    /// A preview starts at full level, jumps and stops through a short fade, and ends by itself.
    #[test]
    fn preview_jumps_and_stops() {
        let sh = Shared::offline(48000);
        let run = |n: usize| {
            let (mut l, mut r) = (vec![0.0f32; n], vec![0.0f32; n]);
            if let Some(p) = sh.preview.lock().as_mut() {
                p.mix(&mut l, &mut r, 48000);
            }
            l
        };
        let buf = Arc::new(AudioBuf::from_channels(vec![vec![0.5; 24000]], 24000));
        sh.preview(buf.clone());
        let l = run(1000);
        assert!((l[0] - 0.4).abs() < 1e-3, "the attack is kept: {}", l[0]);
        assert!((sh.preview_pos(&buf).unwrap() - 500.0).abs() < 1.0, "at the file's own rate");
        sh.preview_from(buf.clone(), 12000.0);
        assert_eq!(sh.preview_pos(&buf), Some(12000.0), "shown at once");
        let l = run(1000);
        assert!(l.windows(2).all(|w| (w[1] - w[0]).abs() < 0.01), "no click");
        assert!(sh.preview_pos(&buf).unwrap() > 12300.0);
        sh.stop_preview();
        assert_eq!(sh.preview_pos(&buf), None);
        let l = run(1000);
        assert!(l[0] > 0.3 && l[999] == 0.0 && l.windows(2).all(|w| (w[1] - w[0]).abs() < 0.01));
        // played again after a stop, to its end
        sh.preview_from(buf.clone(), 23900.0);
        assert!(sh.preview_pos(&buf).is_some());
        run(1000);
        assert_eq!(sh.preview_pos(&buf), None, "over");
    }

    /// Mono folds both sides together; dim is -20 dB; mute wins over dim.
    #[test]
    fn monitor_section() {
        let (mut l, mut r) = (vec![1.0f32, 0.0], vec![0.0f32, 1.0]);
        monitor(MON_MONO, &mut l, &mut r);
        assert_eq!((l.clone(), r.clone()), (vec![0.5, 0.5], vec![0.5, 0.5]));
        monitor(MON_DIM, &mut l, &mut r);
        assert!((l[0] - 0.05).abs() < 1e-6);
        monitor(MON_DIM | MON_MUTE, &mut l, &mut r);
        assert_eq!(l[0], 0.0);
        let (mut l, mut r) = (vec![0.3f32], vec![-0.2f32]);
        monitor(0, &mut l, &mut r);
        assert_eq!((l[0], r[0]), (0.3, -0.2));
    }
}
