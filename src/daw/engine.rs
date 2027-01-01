//! Realtime engine: plays the project snapshot sample-accurately in blocks, drives
//! instruments (sampler or plugin) with MIDI, runs FX plugin chains, mixes to master.

use super::automation::{note_event, notes_off, norm_to_pan, norm_to_vol, AutoSnap, NoteState, Target, MOD_OUT};
use super::project::{note_bend, ClipSnapData, InstSnap, Note, Snap, TrackSnap};
use super::sampler::SamplerVoices;
use crate::audio::AudioBuf;
use crate::plugins::rawmidi::RawMidi;
use crate::plugins::{Expr, MidiEvent, BLOCK};
use anyhow::{anyhow, Result};
use parking_lot::{Condvar, Mutex, RwLock};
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
    /// How MIDI inputs play the song's tuning, and the key ranges of what they play.
    pub midi_tuning: Mutex<(super::tuning::LiveTuning, Vec<(u8, u8)>)>,
    rt: Mutex<Rt>,
    /// Peaks since the UI last read them: (track id, peak) and the master's. The audio
    /// thread hands them over after each block (with `try_lock`, keeping them in `Rt` when
    /// the UI holds this), so reading meters never waits for a block to finish.
    meters: Mutex<(Vec<(u64, [f32; 2])>, [f32; 2])>,
    /// While a recording listens: the notes that plugins made (track, song beat, event).
    pub made: Mutex<Vec<(u64, f64, MidiEvent)>>,
    pub made_on: AtomicBool,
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
    /// Notes started by the arrangement and not yet released: (key, song sample of its note-off, how fast).
    held: Vec<(u8, u64, u8)>,
    /// What the lanes of its clips said last, and the articulation chosen last.
    told: super::pattern::Told,
    art: u8,
    /// VST2 slots: the pitch bend last sent (-1..1).
    raw: HashMap<u64, RawMidi>,
    flush: bool,
    all_off: bool,
    /// What a note-making plugin of the rack played this block, and which one (0: none).
    fed: Vec<MidiEvent>,
    fed_by: u64,
    /// Stretches of patterns that keys started.
    runs: super::trigger::Runs,
    /// Live events that wait for the next block (see `play_live`).
    late: Vec<MidiEvent>,
    events: Vec<MidiEvent>,
    heard: Heard,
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
    /// Plugin parameters last set by automation: (plugin slot id, index, value).
    sent: Vec<(u64, u32, f32)>,
}

impl TrackRt {
    /// What is played by hand, all at the block's start. Note offs are sorted before note ons
    /// there, so a key that went down in this block comes up in the next one (else it would
    /// hang), and whatever else is for that key waits behind it.
    fn play_live(&mut self, t: &TrackSnap, live: &[(u64, MidiEvent)], beat: Option<f64>) {
        let (mut down, mut waits) = (0u128, 0u128);
        let mut late = std::mem::take(&mut self.late);
        let before = late.len();
        for i in 0..before + live.len() {
            let e = match i.checked_sub(before) {
                None => late[i],
                Some(j) if live[j].0 == t.id => MidiEvent { offset: 0, ..live[j].1 },
                _ => continue,
            };
            let of_key = e.is_note_on() || e.is_note_off() || e.is_tuning() || e.is_expr() || e.is_sampler_only();
            let key = if of_key { 1u128 << (e.d1 & 127) } else { 0 };
            if waits & key != 0 || (e.is_note_off() && down & key != 0) {
                waits |= key;
                late.push(e);
                continue;
            }
            if e.is_note_on() {
                down |= key;
            }
            if !t.trig.as_ref().is_some_and(|s| self.runs.press(s, &e, beat, &mut self.events)) {
                self.events.push(e);
            }
        }
        late.drain(..before);
        self.late = late;
    }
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

/// The notes of other tracks that a track's effects follow (their sidechain), in this block.
#[derive(Clone, Default)]
struct Heard {
    events: Vec<MidiEvent>,
    /// Which effect hears which of them.
    of: Vec<(u64, usize, usize)>,
}

impl Heard {
    fn of(&self, fx: u64) -> &[MidiEvent] {
        self.of.iter().find(|o| o.0 == fx).and_then(|o| self.events.get(o.1..o.2)).unwrap_or(&[])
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
    /// Samples since the start (far from 0, so what began a while ago has a place).
    ran: u64,
    /// Notes that plugins made, for a recording.
    taken: Vec<(u64, f64, MidiEvent)>,
    taking: bool,
    /// `TrackRt::sent`, for the master's plugins.
    sent: Vec<(u64, u32, f32)>,
    /// Seconds since the engine started (never wraps or stops): note-triggered modulators.
    clock: f64,
    /// Notes heard by each modulator of the snapshot: (modulator id, state).
    mod_notes: Vec<(u64, NoteState)>,
    /// Modulator outputs at the block's start and end.
    mod_v: [Vec<f32>; 2],
}

static ZEROS: [f32; BLOCK] = [0.0; BLOCK];

/// A block's place and values, worked out before its tracks play.
struct Moment {
    /// Automation values at its start and end, per target.
    av: Vec<[f32; 2]>,
    tp: crate::plugins::Transport,
    n: usize,
    p: u64,
    b: [f64; 2],
}

/// What every track shares in a block.
struct Now<'a> {
    snap: &'a Snap,
    /// Automation values at the block's start and end, per target.
    av: &'a [[f32; 2]],
    tp: crate::plugins::Transport,
    offline: bool,
    /// Tracks run side by side: others' plugins take turns.
    side: bool,
    sr: f64,
    n: usize,
    /// The block's place in the song: samples, and beats.
    p: u64,
    b: [f64; 2],
}

/// One track's block, from its notes (`TrackRt::events`) and what came into it (`gl` / `gr`) to
/// its output (`ol` / `or`). It touches nothing of the other tracks.
fn track_block(t: &TrackSnap, trt: &mut TrackRt, keys: &[[Vec<f32>; 2]], now: &Now) {
    let &Now { snap, av, ref tp, offline, side, sr, n, p, b: [b0, b1] } = now;
    let (auto, tm, playing, bpm, p_end) = (&snap.auto, &*snap.tempo, tp.playing, tp.bpm, p + n as u64);
    let smp = |b: f64| tm.secs(b) * sr;
    let ramp = |i: usize, g: [[f32; 2]; 2], k: usize| g[0][k] + (g[1][k] - g[0][k]) * (i as f32 / n as f32);
    // video only: no sound at all
    if t.silent {
        for b in [&mut trt.l, &mut trt.r, &mut trt.ol, &mut trt.or] {
            b[..n].fill(0.0);
        }
        return;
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
        let TrackRt { voices, events, ev2, il, ir, l, r, raw, slot_delay, sent, fed, fed_by, .. } = &mut *trt;
        // the last note maker says who the notes after it come from
        let feeder = t.insts.iter().rev().find(|s| s.feeds).map_or(0, |s| s.id);
        if feeder != *fed_by {
            *fed_by = feeder;
            events.insert(0, MidiEvent::all_notes_off(0));
        }
        fed.clear();
        let mut from_fed = false;
        for slot in &t.insts {
            ev2.clear();
            for e in if from_fed { fed.iter() } else { events.iter() } {
                if e.is_note_on() || e.is_note_off() || e.is_tuning() || e.is_expr() || e.is_sampler_only() {
                    if e.d1 < slot.key_lo || e.d1 > slot.key_hi {
                        continue;
                    }
                    let k = (e.d1 as i32 + slot.transpose).clamp(0, 127) as u8;
                    ev2.push(MidiEvent { d1: k, ..*e });
                } else {
                    ev2.push(*e);
                }
            }
            if let Some(keys) = snap.mts.as_ref().filter(|_| slot.mts) {
                bend_from(ev2, keys);
            }
            if slot.bend_range == 0 && !slot.mpe {
                // (it has notes with a pitch of their own; back from MPE it is told once)
                if let Some(mut m) = raw.remove(&slot.id) {
                    m.leave(ev2);
                }
            } else {
                raw.entry(slot.id).or_default().convert(ev2, slot.bend_range as f64, slot.mpe);
            }
            il[..n].fill(0.0);
            ir[..n].fill(0.0);
            match &slot.inst {
                InstSnap::Sampler(s) => {
                    let v = voices.entry(slot.id).or_default();
                    // the sampler's automated / modulated parameters (block-end values; the
                    // sampler smooths them)
                    let sampled = auto.targets.iter().any(|x| matches!(x.target, Target::Sampler { slot: sl, .. } if sl == slot.id));
                    for (i, m) in v.mods.iter_mut().enumerate() {
                        *m = if sampled { auto_val(auto, av, Target::Sampler { track: t.id, slot: slot.id, param: i as u8 }).map(|x| x[1]) } else { None };
                    }
                    v.offline = offline;
                    v.spb = 60.0 / bpm.max(1.0);
                    v.render_with(&|i| s.get(i as usize).and_then(|x| x.as_deref()), ev2, [&mut il[..n], &mut ir[..n]], sr)
                }
                InstSnap::Plugin(pl) => {
                    // syllable choices are for samplers only
                    ev2.retain(|e| !e.is_sampler_only());
                    let _turn = side.then(|| turn(pl)).flatten();
                    let mut g = pl.lock();
                    apply_params(auto, av, sent, slot.id, &mut **g);
                    g.set_transport(tp);
                    g.process_block([&ZEROS[..n], &ZEROS[..n]], [&mut il[..n], &mut ir[..n]], ev2);
                    if slot.feeds {
                        // (what ends all notes reaches those after it too)
                        ev2.clear();
                        ev2.extend(if from_fed { fed.iter() } else { events.iter() }.filter(|e| e.status & 0xF0 == 0xB0 && e.d1 == 123));
                        g.made_notes(ev2);
                        ev2.iter_mut().for_each(|e| e.offset = e.offset.min(n as u32 - 1));
                        ev2.sort_by_key(|e| (e.offset, if e.is_tuning() { 2u8 } else { e.is_note_on() as u8 }));
                        std::mem::swap(ev2, fed);
                        from_fed = true;
                    }
                }
            }
            if slot.delay > 0 {
                slot_delay.entry(slot.id).or_default().run(&mut il[..n], &mut ir[..n], slot.delay);
            }
            let g = ramp_gains(slot.volume, slot.pan, auto_val(auto, av, Target::SlotVolume(t.id, slot.id)), auto_val(auto, av, Target::SlotPan(t.id, slot.id)));
            for (k, (to, x)) in [(&mut l[..n], &il[..n]), (&mut r[..n], &ir[..n])].into_iter().enumerate() {
                for (i, (to, x)) in to.iter_mut().zip(x).enumerate() {
                    *to += x * ramp(i, g, k);
                }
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
            let ClipSnapData::Audio { buf, offset, gain, fade_in, fade_out, way } = &c.data else { continue };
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
            let TrackRt { events, l: tl_, r: tr_, cl, cr, ctl, ctr, sent, .. } = &mut *trt;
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
            let (cut_in, cut_out) = (*offset > 0 || way.is_some(), audio_end > ce as f64 + 1.0 || way.is_some());
            let fading = fi > 0.0 || fo > 0.0 || cut_in || cut_out;
            for i in a..b {
                let src = match way {
                    // its vibrato and scratch say where it is
                    Some(w) => match w.at((i - cs) as f64 / sr) {
                        Some(s) => s * buf.sample_rate as f64,
                        None => continue,
                    },
                    None => *offset as f64 + (i - cs) as f64 * ratio,
                };
                let k = src as usize;
                if k.saturating_add(1) >= ch0.len() {
                    if way.is_some() {
                        continue;
                    }
                    break;
                }
                let f = (src - k as f64) as f32;
                let o = (i - p as i64) as usize;
                let g = if fading { gain * super::project::clip_fade_gain((i - cs) as f64, clip_n, (fi, *fade_in), (fo, *fade_out), declick, cut_in, cut_out) } else { *gain };
                if way.is_some() {
                    // (at changing speeds, a better reading than straight lines)
                    let cubic = crate::dsp::resample::Interp::Cubic;
                    dl[o] += crate::dsp::resample::read(ch0, src, cubic, 1.0) * g;
                    dr[o] += crate::dsp::resample::read(ch1, src, cubic, 1.0) * g;
                    continue;
                }
                dl[o] += (ch0[k] + (ch0[k + 1] - ch0[k]) * f) * g;
                dr[o] += (ch1[k] + (ch1[k + 1] - ch1[k]) * f) * g;
            }
            if has_fx {
                for fx in c.fx.iter().filter(|f| f.enabled) {
                    {
                        let _turn = side.then(|| turn(&fx.plugin)).flatten();
                        let mut g = fx.plugin.lock();
                        apply_params(auto, av, sent, fx.id, &mut **g);
                        g.set_transport(tp);
                        g.set_sidechain(None);
                        g.process_block([&cl[..n], &cr[..n]], [&mut ctl[..n], &mut ctr[..n]], if fx.notes { events } else { &[] });
                    }
                    let m = fx.mix;
                    blend(&mut cl[..n], &ctl[..n], m);
                    blend(&mut cr[..n], &ctr[..n], m);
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
            let _turn = side.then(|| turn(&fx.plugin)).flatten();
            let mut g = fx.plugin.lock();
            apply_params(auto, av, &mut trt.sent, fx.id, &mut **g);
            g.set_transport(tp);
            if fx.sidechain.is_some() {
                match keys.get(k) {
                    Some([kl, kr]) => g.set_sidechain(Some([&kl[..n], &kr[..n]])),
                    None => g.set_sidechain(None),
                }
                k += 1;
            } else {
                g.set_sidechain(None);
            }
            g.process_block([&trt.l[..n], &trt.r[..n]], [&mut trt.tl[..n], &mut trt.tr[..n]], match fx.sidechain {
                _ if !fx.notes => &[],
                Some(_) if fx.follows => trt.heard.of(fx.id),
                _ => &trt.events,
            });
        }
        let m = fx.mix;
        blend(&mut trt.l[..n], &trt.tl[..n], m);
        blend(&mut trt.r[..n], &trt.tr[..n], m);
    }
    let g = ramp_gains(t.volume, t.pan, auto_val(auto, av, Target::TrackVolume(t.id)), auto_val(auto, av, Target::TrackPan(t.id)));
    let sign = if t.invert { -1.0 } else { 1.0 };
    for (k, (to, x)) in [(&mut trt.ol[..n], &trt.l[..n]), (&mut trt.or[..n], &trt.r[..n])].into_iter().enumerate() {
        for (i, (to, x)) in to.iter_mut().zip(x).enumerate() {
            *to = x * ramp(i, g, k) * sign;
        }
    }
    if t.delay > 0 {
        let TrackRt { ol, or, delay, .. } = &mut *trt;
        delay.run(&mut ol[..n], &mut or[..n], t.delay);
    }
    if t.audible {
        let peak = crate::dsp::rt::peak;
        trt.peak = [trt.peak[0].max(peak(&trt.ol[..n])), trt.peak[1].max(peak(&trt.or[..n]))];
    }
}

/// Adds `amount` of `x`.
fn mix(to: &mut [f32], x: &[f32], amount: f32) {
    for (to, x) in to.iter_mut().zip(x) {
        *to += x * amount;
    }
}

/// `x` with `m` of what an effect made of it. (Slices of one length become vector code.)
fn blend(x: &mut [f32], wet: &[f32], m: f32) {
    for (x, w) in x.iter_mut().zip(wet) {
        *x = *x * (1.0 - m) + w * m;
    }
}

/// The outputs `t`'s sidechains listen to, as the tracks they come from last left them.
fn fill_keys(t: &TrackSnap, tracks: &HashMap<u64, TrackRt>, keys: &mut [[Vec<f32>; 2]], n: usize) {
    for (src, [kl, kr]) in t.fx.iter().filter(|f| f.enabled).filter_map(|f| f.sidechain).zip(keys) {
        match tracks.get(&src) {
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
}

/// Whether a plugin, or one inside it, isn't Karvus's own. Those are only ever run by one thread
/// at a time (VST2 plugins, for one, all read the same clock).
fn foreign(p: &crate::plugins::SharedPlugin) -> bool {
    let inner = {
        let g = p.lock();
        if g.format() != crate::plugins::Format::Builtin {
            return true;
        }
        g.builtin_shared().map(|s| s.inner()).unwrap_or_default()
    };
    inner.iter().any(foreign)
}

/// Held while a plugin that isn't Karvus's own sets its place in the song and plays, when tracks
/// run side by side. (Taken before the plugin's own lock.)
fn turn(p: &crate::plugins::SharedPlugin) -> Option<parking_lot::MutexGuard<'static, ()>> {
    static TURN: Mutex<()> = Mutex::new(());
    foreign(p).then(|| TURN.lock())
}

/// Blocks an offline render works out at a time, and how many of them a track plays in a row.
const AHEAD: usize = 64;
const RUN: usize = 4;

/// Runs the tracks of an offline render on all cores. The notes and values of many blocks are
/// worked out first; then every track plays on as far as the tracks it hears have got, without
/// waiting for the rest. What comes out is, to the bit, what they give one after another:
/// everything is summed in the tracks' order.
struct SideBySide {
    /// In the order they play (`Snap::order`).
    lanes: Vec<Lane>,
    /// Lanes that go straight to the master.
    master: Vec<usize>,
    /// Blocks in a run (one, when sidechains go in a circle: they hear the block before).
    run: usize,
}

struct Lane {
    track: usize,
    /// Lanes that play into this one, in order.
    from: Vec<usize>,
    /// What each sidechain listens to, and whether that plays after this one (so its last block
    /// is heard). None: a track that isn't there.
    keyed: Vec<Option<(usize, bool)>>,
    /// Lanes that wait for this one, and whether it is their next block that does.
    to: Vec<(usize, bool)>,
    /// Whether what it has before the fader is wanted too.
    pre: bool,
    /// Its output in the last block of the blocks before.
    last: [Vec<f32>; 2],
    state: Mutex<LaneState>,
    /// What each run gave: the output, and before the fader.
    outs: Vec<RwLock<[Vec<f32>; 4]>>,
}

#[derive(Default)]
struct LaneState {
    rt: TrackRt,
    keys: Vec<[Vec<f32>; 2]>,
    /// Its notes in each block.
    notes: Vec<Vec<MidiEvent>>,
    heard: Vec<Heard>,
}

/// Runs that are ready for the master (they come in order), and whether something went wrong.
#[derive(Default)]
struct Waiting {
    ready: Mutex<(usize, bool)>,
    more: Condvar,
}

impl Waiting {
    /// Waits until run `run` can go to the master; false once something went wrong.
    fn wait(&self, run: usize) -> bool {
        let mut r = self.ready.lock();
        while r.0 <= run && !r.1 {
            self.more.wait(&mut r);
        }
        !r.1
    }
}

/// Wakes the calling thread if the work it waits for panics (the scope then passes the panic on).
struct Alarm<'a>(&'a Waiting);

impl Drop for Alarm<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.ready.lock().1 = true;
            self.0.more.notify_one();
        }
    }
}

/// One round of `SideBySide`.
struct Round<'a> {
    lanes: &'a [Lane],
    snap: &'a Snap,
    moments: &'a [Moment],
    sr: f64,
    run: usize,
    runs: usize,
    /// How many others each run of each lane still waits for; then the master's.
    left: Vec<AtomicU32>,
    /// Lanes the master waits for.
    ends: &'a [usize],
    waiting: Waiting,
}

impl<'a> Round<'a> {
    /// Counts one down; whether that was the last.
    fn ready(&self, lane: usize, run: usize) -> bool {
        self.left[lane * self.runs + run].fetch_sub(1, Ordering::AcqRel) == 1
    }

    /// Plays one run of a lane.
    fn play(&self, lane: usize, run: usize) {
        let l = &self.lanes[lane];
        let t = &self.snap.tracks[l.track];
        let mut st = l.state.lock();
        let LaneState { rt, keys, notes, heard } = &mut *st;
        let mut out = l.outs[run].write();
        let from: Vec<_> = l.from.iter().map(|&i| (&self.snap.tracks[self.lanes[i].track], self.lanes[i].outs[run].read())).collect();
        for (at, k) in (run * self.run..self.moments.len()).take(self.run).enumerate() {
            let m = &self.moments[k];
            let (n, at) = (m.n, at * BLOCK);
            rt.gl[..n].fill(0.0);
            rt.gr[..n].fill(0.0);
            for (s, o) in &from {
                let mut add = |a: &[f32], b: &[f32], amount: f32| {
                    mix(&mut rt.gl[..n], &a[at..at + n], amount);
                    mix(&mut rt.gr[..n], &b[at..at + n], amount);
                };
                for &(_, amount, pre) in s.sends.iter().filter(|x| x.0 == t.id) {
                    if pre { add(&o[2], &o[3], amount) } else { add(&o[0], &o[1], amount) }
                }
                if s.parent == Some(t.id) {
                    add(&o[0], &o[1], 1.0);
                }
            }
            for (key, [kl, kr]) in l.keyed.iter().zip(keys.iter_mut()) {
                let mut hear = |a: &[f32], b: &[f32]| {
                    kl[..n].copy_from_slice(&a[..n]);
                    kr[..n].copy_from_slice(&b[..n]);
                };
                match *key {
                    None => hear(&ZEROS, &ZEROS),
                    // (then a run is one block)
                    Some((s, true)) if run == 0 => hear(&self.lanes[s].last[0], &self.lanes[s].last[1]),
                    Some((s, late)) => {
                        let o = self.lanes[s].outs[run - late as usize].read();
                        hear(&o[0][at..], &o[1][at..]);
                    }
                }
            }
            std::mem::swap(&mut rt.events, &mut notes[k]);
            std::mem::swap(&mut rt.heard, &mut heard[k]);
            track_block(t, rt, keys, &Now { snap: self.snap, av: &m.av, tp: m.tp, offline: true, side: true, sr: self.sr, n, p: m.p, b: m.b });
            out[0][at..at + n].copy_from_slice(&rt.ol[..n]);
            out[1][at..at + n].copy_from_slice(&rt.or[..n]);
            if l.pre {
                out[2][at..at + n].copy_from_slice(&rt.l[..n]);
                out[3][at..at + n].copy_from_slice(&rt.r[..n]);
            }
        }
    }

    /// The lanes whose turn it is after that run of `lane`.
    fn after(&self, lane: usize, run: usize) -> Vec<(usize, usize)> {
        for _ in self.ends.iter().filter(|&&e| e == lane) {
            // (a lane's runs end in order, so those of the master are ready in order)
            if self.ready(self.lanes.len(), run) {
                self.waiting.ready.lock().0 += 1;
                self.waiting.more.notify_one();
            }
        }
        let next = std::iter::once((lane, run + 1)).chain(self.lanes[lane].to.iter().map(|&(to, late)| (to, run + late as usize)));
        next.filter(|&(to, run)| run < self.runs && self.ready(to, run)).collect()
    }

    /// Plays that run and what follows from it, sharing out all but one of the ways on.
    fn go<'s>(&'s self, s: &rayon::Scope<'s>, mut at: (usize, usize)) {
        let _alarm = Alarm(&self.waiting);
        loop {
            self.play(at.0, at.1);
            let mut free = self.after(at.0, at.1).into_iter();
            let Some(next) = free.next() else { return };
            free.for_each(|x| s.spawn(move |s| self.go(s, x)));
            at = next;
        }
    }
}

impl SideBySide {
    /// None: there is but one track.
    fn new(snap: &Snap) -> Option<Self> {
        let ts = &snap.tracks;
        let idx = |id: u64| ts.iter().position(|t| t.id == id);
        let mut place = vec![usize::MAX; ts.len()];
        for (at, &i) in snap.order.iter().enumerate() {
            *place.get_mut(i)? = at;
        }
        let feeds = |s: usize, to: usize| s != to && ts[s].audible && !ts[s].silent && (ts[s].parent == Some(ts[to].id) || ts[s].sends.iter().any(|x| x.0 == ts[to].id));
        let mut lanes: Vec<Lane> = Vec::new();
        for (at, &i) in snap.order.iter().enumerate() {
            let t = &ts[i];
            let keyed: Vec<_> = t.fx.iter().filter(|f| f.enabled).filter_map(|f| f.sidechain).take(MAX_KEYS).map(|id| idx(id).map(|s| place[s]).filter(|p| *p < ts.len()).map(|p| (p, p >= at))).collect();
            lanes.push(Lane {
                track: i,
                from: (0..at).filter(|&s| feeds(snap.order[s], i)).collect(),
                keyed,
                to: Vec::new(),
                pre: t.sends.iter().any(|x| x.2) || snap.tap.is_some_and(|x| x.0 == t.id),
                last: Default::default(),
                state: Default::default(),
                outs: Vec::new(),
            });
        }
        if lanes.len() < 2 {
            return None;
        }
        for i in 0..lanes.len() {
            let hears: Vec<_> = lanes[i].from.iter().map(|&s| (s, false)).chain(lanes[i].keyed.iter().flatten().copied()).collect();
            for (s, late) in hears {
                lanes[s].to.push((i, late));
            }
        }
        let run = if lanes.iter().any(|l| l.keyed.iter().flatten().any(|k| k.1)) { 1 } else { RUN };
        for l in &mut lanes {
            let room = |wanted: bool| vec![0.0; if wanted { run * BLOCK } else { 0 }];
            l.outs = (0..AHEAD.div_ceil(run)).map(|_| RwLock::new([room(true), room(true), room(l.pre), room(l.pre)])).collect();
            let st = l.state.get_mut();
            st.keys = l.keyed.iter().map(|_| [vec![0.0; BLOCK], vec![0.0; BLOCK]]).collect();
            st.notes = vec![Vec::new(); AHEAD];
            st.heard = vec![Heard::default(); AHEAD];
        }
        // into a group that isn't there: the master
        let master = (0..lanes.len()).filter(|&i| Some(&ts[lanes[i].track]).is_some_and(|t| t.audible && !t.silent && t.parent.and_then(idx).is_none())).collect();
        Some(Self { lanes, master, run })
    }

    /// Threads of their own: a sampler may wait for a key that rayon's others are rendering.
    fn pool() -> Option<&'static rayon::ThreadPool> {
        static POOL: std::sync::OnceLock<Option<rayon::ThreadPool>> = std::sync::OnceLock::new();
        POOL.get_or_init(|| rayon::ThreadPoolBuilder::new().thread_name(|i| format!("mixdown-{i}")).build().ok()).as_ref()
    }

    /// Plays up to `AHEAD` blocks from `p` on.
    fn round(&mut self, rt: &mut Rt, pool: &rayon::ThreadPool, snap: &Snap, p: u64, out: [&mut [f32]; 2]) {
        let total = out[0].len();
        let mut moments = Vec::with_capacity(AHEAD);
        for at in (0..total).step_by(BLOCK) {
            moments.push(rt.prepare(snap, true, p + at as u64, (total - at).min(BLOCK), &[]));
            for l in &mut self.lanes {
                let trt = rt.tracks.get_mut(&snap.tracks[l.track].id).expect("prepared");
                let st = l.state.get_mut();
                std::mem::swap(&mut trt.events, &mut st.notes[at / BLOCK]);
                std::mem::swap(&mut trt.heard, &mut st.heard[at / BLOCK]);
            }
        }
        for l in &mut self.lanes {
            let trt = rt.tracks.get_mut(&snap.tracks[l.track].id).expect("prepared");
            if self.run == 1 {
                l.last = [trt.ol.clone(), trt.or.clone()];
            }
            l.state.get_mut().rt = std::mem::take(trt);
        }
        // the master waits for all that play into it, and for the track a tap listens to
        let tapped = snap.tap.and_then(|(id, pt)| Some((self.lanes.iter().position(|l| snap.tracks[l.track].id == id)?, pt)));
        let ends: Vec<usize> = self.master.iter().copied().chain(tapped.map(|t| t.0)).collect();
        let runs = moments.len().div_ceil(self.run);
        let mut left = Vec::with_capacity((self.lanes.len() + 1) * runs);
        for l in &self.lanes {
            let late = l.keyed.iter().flatten().filter(|k| k.1).count();
            let now = l.from.len() + l.keyed.iter().flatten().count() - late;
            left.extend((0..runs).map(|r| AtomicU32::new((now + if r > 0 { 1 + late } else { 0 }) as u32)));
        }
        left.extend((0..runs).map(|_| AtomicU32::new(ends.len() as u32)));
        let round = Round { lanes: &self.lanes, snap, moments: &moments, sr: rt.sr, run: self.run, runs, left, ends: &ends, waiting: Waiting::default() };
        let first: Vec<usize> = (0..self.lanes.len()).filter(|&l| round.left[l * runs].load(Ordering::Relaxed) == 0).collect();
        let [out_l, out_r] = out;
        pool.in_place_scope(|s| {
            let round = &round;
            for l in first {
                s.spawn(move |s| round.go(s, (l, 0)));
            }
            for run in 0..runs {
                if !ends.is_empty() && !round.waiting.wait(run) {
                    return;
                }
                let from: Vec<_> = self.master.iter().map(|&i| round.lanes[i].outs[run].read()).collect();
                for (at, k) in (run * round.run..moments.len()).take(round.run).enumerate() {
                    let (m, at) = (&moments[k], at * BLOCK);
                    let n = m.n;
                    rt.ml[..n].fill(0.0);
                    rt.mr[..n].fill(0.0);
                    for o in &from {
                        mix(&mut rt.ml[..n], &o[0][at..at + n], 1.0);
                        mix(&mut rt.mr[..n], &o[1][at..at + n], 1.0);
                    }
                    let (l, r) = (&mut out_l[k * BLOCK..][..n], &mut out_r[k * BLOCK..][..n]);
                    rt.finish(snap, m, true, l, r);
                    if let Some((lane, pt)) = tapped {
                        let o = round.lanes[lane].outs[run].read();
                        let c = if pt == super::project::TapPoint::PreFader { 2 } else { 0 };
                        l.copy_from_slice(&o[c][at..at + n]);
                        r.copy_from_slice(&o[c + 1][at..at + n]);
                    }
                }
            }
        });
        for l in &mut self.lanes {
            *rt.tracks.get_mut(&snap.tracks[l.track].id).expect("prepared") = std::mem::take(&mut l.state.get_mut().rt);
        }
    }
}

/// Notes of plugins that wait for the recording to take them.
const MAX_TAKEN: usize = 4096;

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
            ran: 1 << 40,
            taken: Vec::with_capacity(MAX_TAKEN),
            taking: false,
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
            // (all notes end: one that waits must not start after that)
            if hard {
                t.late.clear();
            }
        }
    }

    /// Render `out_l.len()` frames starting at song position `pos`. Returns the new position.
    fn process(&mut self, snap: &Snap, playing: bool, pos: u64, live: &[(u64, MidiEvent)], out_l: &mut [f32], out_r: &mut [f32], use_loop: bool) -> u64 {
        self.process_with(snap, playing, pos, live, out_l, out_r, use_loop, None)
    }

    /// `process`, with the tracks `side` by side (for offline renders: no loop, nothing live).
    #[allow(clippy::too_many_arguments)]
    fn process_with(&mut self, snap: &Snap, playing: bool, mut pos: u64, live: &[(u64, MidiEvent)], out_l: &mut [f32], out_r: &mut [f32], use_loop: bool, side: Option<&mut SideBySide>) -> u64 {
        if self.was_playing && !playing {
            self.release_all(true);
        }
        self.was_playing = playing;
        let tm = snap.tempo.clone();
        let loop_s = if use_loop { snap.loop_range.map(|(a, b)| ((tm.secs(a) * self.sr) as u64, (tm.secs(b) * self.sr) as u64)) } else { None };
        let total = out_l.len();
        if let Some((side, pool)) = side.zip(SideBySide::pool()) {
            for (l, r) in out_l.chunks_mut(AHEAD * BLOCK).zip(out_r.chunks_mut(AHEAD * BLOCK)) {
                let n = l.len() as u64;
                side.round(self, pool, snap, pos, [l, r]);
                pos += n;
            }
            return pos;
        }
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
            let at = pos;
            self.block(snap, playing, pos, if first { live } else { &[] }, &mut out_l[done..done + n], &mut out_r[done..done + n]);
            if playing && self.taking {
                for t in snap.tracks.iter().filter(|t| t.insts.iter().any(|s| s.feeds)) {
                    let Some(trt) = self.tracks.get(&t.id) else { continue };
                    for e in trt.fed.iter().filter(|e| e.is_note_on() || e.is_note_off() || e.is_tuning()) {
                        if self.taken.len() < MAX_TAKEN {
                            self.taken.push((t.id, tm.beat((at + e.offset as u64) as f64 / self.sr), *e));
                        }
                    }
                }
            }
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
        let m = self.prepare(snap, playing, p, n, live);
        self.in_turn(snap, &m);
        self.finish(snap, &m, false, out_l, out_r);
        // a tap: one track's signal instead of the master
        if let Some((id, pt)) = snap.tap {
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
        }
        self.auto_vals = m.av;
    }

    /// Every track's notes in a block, the modulators and the automation. (All that needs the
    /// tracks' notes, and nothing that needs their sound.)
    fn prepare(&mut self, snap: &Snap, playing: bool, p: u64, n: usize, live: &[(u64, MidiEvent)]) -> Moment {
        let sr = self.sr;
        let tm = &*snap.tempo;
        // beats -> song samples, and back
        let smp = |b: f64| tm.secs(b) * sr;
        let beat_of = |s: f64| tm.beat(s / sr);
        let p_end = p + n as u64;
        // automation and LFOs: values at the block's start and end
        let mut av = std::mem::take(&mut self.auto_vals);
        av.clear();
        let (b0, b1) = (beat_of(p as f64), beat_of(p_end as f64));
        let bpm = tm.bpm(b0);
        let tp = crate::plugins::Transport { bpm, beat: b0, playing, beats_per_bar: snap.beats_per_bar, sample_pos: p, offline: self.offline };
        let (s0, s1) = (self.free_secs, self.free_secs + n as f64 / sr);
        self.free_secs = s1 % 1.0e6;
        // a little more than the block, in beats
        let near = (beat_of(p as f64 - 4.0), beat_of(p_end as f64 + 4.0));
        let ran = self.ran;
        self.ran += n as u64;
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
                trt.sent = Vec::with_capacity(256);
                trt.runs.list.reserve(super::trigger::VOICES);
                trt.runs.held.reserve(256);
                trt.late.reserve(256);
            }
            trt.gl[..n].fill(0.0);
            trt.gr[..n].fill(0.0);
            trt.events.clear();
            if trt.flush {
                for (k, ..) in trt.held.drain(..) {
                    trt.events.push(MidiEvent::note_off(0, k));
                }
                trt.flush = false;
            }
            if trt.all_off || t.trig.is_none() {
                trt.runs.clear(&mut trt.events);
            }
            if trt.all_off {
                trt.events.push(MidiEvent::all_notes_off(0));
                trt.all_off = false;
            }
            trt.play_live(t, live, playing.then_some(b0));
            if let Some(s) = t.trig.as_ref().filter(|_| !trt.runs.list.is_empty()) {
                run_events(s, t, trt, ran, n, sr, bpm / 60.0);
            }
            if !playing || trt.all_off {
                trt.told.rest(&mut trt.events);
            }
            // arrangement notes, or the launched session clips' (a track plays one or the other)
            if playing {
                let fits = fits_notes(t);
                let session = snap.session_only || t.launch.iter().any(|l| l.live(b0, b1));
                if session != trt.session {
                    trt.session = session;
                    for (k, ..) in trt.held.drain(..) {
                        trt.events.push(MidiEvent::note_off(0, k));
                    }
                }
                let mut lp = [(0usize, 0.0f64, 0.0f64, 0.0f64); 8];
                let nl = launch_passes(&t.launch, b0, b1, 0.0, &mut lp);
                let arr = t.clips.iter().filter(|_| !session).map(|c| (c, c.start, c.len, c.start));
                let ses = lp[..nl].iter().map(|&(li, s, l, f)| (&t.launch[li].clip, s, l, f));
                let mut covered = false;
                for (c, c_start, c_len, from) in arr.chain(ses) {
                    let ClipSnapData::Midi(notes, keys) = &c.data else { continue };
                    let cs = smp(c_start);
                    let ce = smp(c_start + c_len);
                    if ce <= p as f64 || cs >= p_end as f64 {
                        continue;
                    }
                    covered = true;
                    if !c.cc.is_empty() {
                        let (a, b) = ((cs - p as f64).max(0.0).ceil() as usize, ((ce - p as f64).ceil().max(0.0) as usize).min(n));
                        trt.told.play(&mut trt.events, &c.cc, |i| beat_of((p + i as u64) as f64) - c_start + c.offset, a, b);
                    }
                    let has_slides = notes.iter().any(|n| n.slide);
                    // once one note is bent, all say their tuning: a key may have kept the last one's
                    let tuned = notes.iter().any(|n| n.is_bent());
                    for (note, &key) in notes.iter().zip(keys.iter()) {
                        // (most notes are nowhere near)
                        if !has_slides && note.bend.is_none() && !(near.0..=near.1).contains(&(c_start + note.start)) {
                            continue;
                        }
                        if note.start >= c_len || note.start < 0.0 || note.slide {
                            continue;
                        }
                        let on = smp(c_start + note.start).round() as u64;
                        let off = smp(c_start + (note.start + note.len).min(c_len)).round() as u64;
                        if (has_slides || tuned) && on < p_end && off > p {
                            tuning_events(&mut trt.events, notes, note, key, tuned, c_start, &smp, &beat_of, sr, p, n, on, off, c_len);
                        }
                        if on < p_end && off > p {
                            expr_events(&mut trt.events, note, key, c_start, &beat_of, p, n, on, off);
                        }
                        if on >= p && on < p_end && off > on && c_start + note.start >= from - 1e-9 {
                            // the note-off is due at `off`, whatever happens to the clip meanwhile
                            trt.held.push((key, off, note.rel));
                            if note.art > 0 && note.art != trt.art {
                                if let Some(a) = t.arts.get(note.art as usize - 1) {
                                    trt.art = note.art;
                                    let at = (on - p) as u32;
                                    match a.cc {
                                        Some((c, v)) => trt.events.push(MidiEvent { offset: at, status: 0xB0, d1: c & 127, d2: v & 127, tuning: 0 }),
                                        None => {
                                            trt.events.push(MidiEvent::note_on(at, a.key, 100));
                                            trt.held.push((a.key & 127, on + (sr * 0.03) as u64, 0));
                                        }
                                    }
                                }
                            }
                            if note.sub > 0 {
                                trt.events.push(MidiEvent::sub((on - p) as u32, key, note.sub));
                            }
                            if note.syl > 0 || note.syl_off > 0.0 || fits {
                                let len = tm.secs(c_start + (note.start + note.len).min(c_len)) - tm.secs(c_start + note.start);
                                trt.events.push(MidiEvent::slice((on - p) as u32, key, note.syl, note.syl_off, len));
                            }
                            trt.events.push(MidiEvent::note_on((on - p) as u32, key, note.vel));
                        }
                    }
                }
                if !covered {
                    trt.told.rest(&mut trt.events);
                }
                // the note-offs due in this block, kept from their note-ons: they never depend
                // on finding the clip again (it may have ended on this block's first sample, been
                // moved, muted, shortened or deleted since)
                let mut i = 0;
                while i < trt.held.len() {
                    let (k, off, rel) = trt.held[i];
                    if off < p_end {
                        trt.held.remove(i);
                        let e = MidiEvent::note_off(off.saturating_sub(p) as u32, k);
                        trt.events.push(MidiEvent { d2: if rel > 0 { rel & 127 } else { e.d2 }, ..e });
                    } else {
                        i += 1;
                    }
                }
            }
            // at one offset: note offs, then note ons, then the tunings of the new notes
            trt.events.sort_by_key(|e| (e.offset, if e.is_tuning() || e.is_expr() { 2u8 } else { e.is_note_on() as u8 }));
        }
        // effects that follow another track's notes
        for t in snap.tracks.iter() {
            let Some(trt) = self.tracks.get_mut(&t.id) else { continue };
            let mut heard = std::mem::take(&mut trt.heard);
            heard.events.clear();
            heard.of.clear();
            for (fx, src) in t.fx.iter().filter(|f| f.enabled && f.follows).filter_map(|f| Some((f.id, f.sidechain?))) {
                let from = heard.events.len();
                if let Some(s) = self.tracks.get(&src) {
                    heard.events.extend_from_slice(&s.events);
                }
                heard.of.push((fx, from, heard.events.len()));
            }
            if let Some(trt) = self.tracks.get_mut(&t.id) {
                trt.heard = heard;
            }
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
        Moment { av, tp, n, p, b: [b0, b1] }
    }

    /// The tracks one after another, into the master.
    fn in_turn(&mut self, snap: &Snap, m: &Moment) {
        let n = m.n;
        self.ml[..n].fill(0.0);
        self.mr[..n].fill(0.0);
        let now = Now { snap, av: &m.av, tp: m.tp, offline: self.offline, side: false, sr: self.sr, n, p: m.p, b: m.b };
        for &ti in &snap.order {
            let Some(t) = snap.tracks.get(ti) else { continue };
            // sidechain keys: the source tracks' outputs (this block's, as sources run
            // first; the previous block's in a loop)
            fill_keys(t, &self.tracks, &mut self.keys, n);
            let trt = self.tracks.get_mut(&t.id).expect("added above");
            track_block(t, trt, &self.keys, &now);
            if t.silent {
                continue;
            }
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
    }

    /// The metronome, the master's effects and its volume, from what the tracks left in `ml` / `mr`.
    fn finish(&mut self, snap: &Snap, m: &Moment, side: bool, out_l: &mut [f32], out_r: &mut [f32]) {
        let &Moment { ref av, tp, n, p, .. } = m;
        let (sr, tm) = (self.sr, &*snap.tempo);
        let beat_of = |s: f64| tm.beat(s / sr);
        // metronome
        if tp.playing && snap.metronome {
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
                let _turn = side.then(|| turn(&fx.plugin)).flatten();
                let mut g = fx.plugin.lock();
                apply_params(&snap.auto, av, &mut self.sent, fx.id, &mut **g);
                g.set_transport(&tp);
                g.process_block([&self.ml[..n], &self.mr[..n]], [&mut self.mtl[..n], &mut self.mtr[..n]], &[]);
            }
            let m = fx.mix;
            blend(&mut self.ml[..n], &self.mtl[..n], m);
            blend(&mut self.mr[..n], &self.mtr[..n], m);
        }
        if snap.tap.is_some() {
            return;
        }
        let mv = auto_val(&snap.auto, av, Target::MasterVolume).map(|a| [norm_to_vol(a[0]), norm_to_vol(a[1])]).unwrap_or([snap.master_volume; 2]);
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

    /// No sound card: renders then have the plugins to themselves.
    #[cfg(test)]
    pub fn unplug(&mut self) {
        self._stream = None;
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
        #[cfg(target_os = "android")]
        if !crate::android::microphone() {
            anyhow::bail!("allow Karvus to use the microphone, then record again");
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
            midi_tuning: Mutex::new(Default::default()),
            rt: Mutex::new(Rt::new(sr as f64)),
            meters: Mutex::new((Vec::with_capacity(64), [0.0; 2])),
            made: Mutex::new(Vec::with_capacity(MAX_TAKEN)),
            made_on: AtomicBool::new(false),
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
        self.render_offline_as(snap, start, len, progress, true)
    }

    /// `render_offline_from` with the tracks side by side, or one after another.
    fn render_offline_as(&self, snap: &Snap, start: u64, len: u64, progress: &dyn Fn(f32), side_by_side: bool) -> AudioBuf {
        self.suspended.store(true, Ordering::SeqCst);
        let mut guard = self.rt.lock();
        guard.release_all(true);
        // let instruments receive the note-offs before the render starts
        let mut dl = vec![0.0f32; BLOCK];
        let mut dr = vec![0.0f32; BLOCK];
        guard.process(snap, false, 0, &[], &mut dl, &mut dr, false);
        // (else the echoes of what was played last are at the start of the render)
        snap.clear_plugins();
        let mut rt = Rt::new(self.sample_rate as f64);
        rt.offline = true;
        let mut out = AudioBuf::new(2, len as usize, self.sample_rate);
        let mut pos = 0u64;
        let chunk = BLOCK * AHEAD;
        while pos < len {
            let n = chunk.min((len - pos) as usize);
            let (l, r) = out.channels.split_at_mut(1);
            // (made again now and then: a device can get a plugin inside it meanwhile)
            let mut side = side_by_side.then(|| SideBySide::new(snap)).flatten();
            rt.process_with(snap, true, start + pos, &[], &mut l[0][pos as usize..pos as usize + n], &mut r[0][pos as usize..pos as usize + n], false, side.as_mut());
            pos += n as u64;
            progress(pos as f32 / len as f32);
        }
        // silence the offline voices in the plugins
        rt.release_all(true);
        rt.process(snap, false, 0, &[], &mut dl, &mut dr, false);
        // (and the render's end isn't heard when playback starts again)
        snap.clear_plugins();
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
            rt.taking = shared.made_on.load(Ordering::Relaxed);
            let p = rt.process(&snap, playing, pos, &live, &mut l[..frames], &mut r[..frames], true);
            shared.publish_meters(&mut rt);
            if !rt.taken.is_empty() {
                if let Some(mut m) = shared.made.try_lock() {
                    let room = MAX_TAKEN * 8 - m.len().min(MAX_TAKEN * 8);
                    let k = rt.taken.len().min(room);
                    m.extend(rt.taken.drain(..).take(k));
                }
            }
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
                // (`clamp` lets through what is no number, and nobody knows what a sound card does then)
                *o = if v.is_nan() { 0.0 } else { v.clamp(-1.0, 1.0) };
            }
        }
        let load = t0.elapsed().as_secs_f32() * shared.sample_rate as f32 / frames.max(1) as f32;
        let _ = shared.load.fetch_max(load.to_bits(), Ordering::Relaxed);
    }
}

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

/// For a synth that has a tuning of its own: `keys` says how far each key sounds from its place
/// in it, and notes are bent by what is left.
fn bend_from(ev: &mut Vec<MidiEvent>, keys: &[f64; 128]) {
    let count = ev.len();
    for i in 0..count {
        let e = ev[i];
        let by = keys[e.d1 as usize & 127];
        if e.is_tuning() {
            ev[i] = MidiEvent::tuning(e.offset, e.d1, e.semitones() - by);
        } else if e.is_note_on() && by.abs() > 1e-5 && !ev[i + 1..count].iter().take_while(|x| x.offset == e.offset).any(|x| x.is_tuning() && x.d1 == e.d1) {
            ev.push(MidiEvent::tuning(e.offset, e.d1, -by));
        }
    }
    if ev.len() > count {
        ev.sort_by_key(|e| (e.offset, if e.is_tuning() || e.is_expr() { 2u8 } else { e.is_note_on() as u8 }));
    }
}

/// A sampler that fits its sample to the notes needs their lengths.
fn fits_notes(t: &TrackSnap) -> bool {
    t.insts.iter().any(|s| matches!(&s.inst, InstSnap::Sampler(u) if u.iter().flatten().any(|rt| rt.settings().stretch.per_note())))
}

/// The notes of the stretches that keys started, for `n` samples from `p` on the engine's own
/// clock (they play while the song stands still, too).
fn run_events(s: &super::trigger::TrigSnap, t: &TrackSnap, trt: &mut TrackRt, p: u64, n: usize, sr: f64, bps: f64) {
    let p_end = p + n as u64;
    let fits = fits_notes(t);
    let per = sr / bps.max(1e-3);
    let runs = &mut trt.runs;
    for r in runs.list.iter_mut() {
        let Some(st) = s.list.get(r.i) else {
            r.over = true;
            continue;
        };
        let tuned = st.notes.iter().any(|n| n.is_bent());
        let has_slides = st.notes.iter().any(|n| n.slide);
        let len = st.t.len.max(1.0 / 64.0);
        let end = r.pos + n as f64 / per;
        // each time round that this block sees
        let (first, last) = ((r.pos.max(0.0) / len).floor(), (end.max(0.0) / len).floor());
        let mut k = first;
        while k <= last && (st.t.looped || k < 1.0) {
            let zero = p as f64 + (k * len - r.pos) * per;
            let smp = |b: f64| zero + b * per;
            let beat_of = |x: f64| (x - zero) / per;
            for (note, &key) in st.notes.iter().zip(&st.keys).filter(|(m, _)| !m.slide && m.start < len) {
                let on = smp(note.start).round() as u64;
                let off = smp((note.start + note.len).min(len)).round() as u64;
                if on >= p_end || off <= p {
                    continue;
                }
                if has_slides || tuned {
                    tuning_events(&mut trt.events, &st.notes, note, key, tuned, 0.0, &smp, &beat_of, sr, p, n, on, off, len);
                }
                expr_events(&mut trt.events, note, key, 0.0, &beat_of, p, n, on, off);
                if on >= p && off > on {
                    let at = (on - p) as u32;
                    runs.held.push((key, off, note.rel, r.id));
                    if note.sub > 0 {
                        trt.events.push(MidiEvent::sub(at, key, note.sub));
                    }
                    if note.syl > 0 || note.syl_off > 0.0 || fits {
                        trt.events.push(MidiEvent::slice(at, key, note.syl, note.syl_off, (off - on) as f64 / sr));
                    }
                    trt.events.push(MidiEvent::note_on(at, key, super::trigger::loud(note.vel, r.vel)));
                }
            }
            k += 1.0;
        }
        r.pos = end;
        r.over = !st.t.looped && end >= len;
    }
    runs.held.retain(|&(k, off, rel, _)| {
        if off < p_end {
            let e = MidiEvent::note_off(off.saturating_sub(p) as u32, k);
            trt.events.push(MidiEvent { d2: if rel > 0 { rel & 127 } else { e.d2 }, ..e });
        }
        off >= p_end
    });
    // (a note that ends right where the block does is still held: its run goes with it)
    runs.list.retain(|r| !r.over || runs.held.iter().any(|h| h.3 == r.id));
}

/// Tuning events for one sounding note: where it starts (in clips with bent notes), every
/// few samples while a slide, curve or vibrato moves it, and at the end of each slide.
/// `key`: the key it plays on; `on` / `off`: the note's sample range.
#[allow(clippy::too_many_arguments)]
fn tuning_events(out: &mut Vec<MidiEvent>, notes: &[Note], note: &Note, key: u8, tuned: bool, clip_start: f64, smp: &dyn Fn(f64) -> f64, beat_of: &dyn Fn(f64) -> f64, sr: f64, p: u64, n: usize, on: u64, off: u64, clip_len: f64) {
    const STEP: usize = 32;
    let p_end = p + n as u64;
    let ramps = || {
        notes.iter().filter(|s| s.slide && s.start >= note.start && s.start < (note.start + note.len).min(clip_len)).map(|s| (smp(clip_start + s.start).round() as u64, smp(clip_start + s.start + s.len).round() as u64))
    };
    let shift = note.key as f64 - key as f64;
    let at = |x: u64| MidiEvent::tuning((x - p) as u32, key, shift + note_bend(notes, note, beat_of(x as f64) - clip_start, x.saturating_sub(on) as f64 / sr));
    if tuned && on >= p && on < p_end {
        out.push(at(on));
    }
    let moves = note.bend.as_ref().is_some_and(|b| !b.points.is_empty() || b.vibrato.is_some());
    if !moves && !ramps().any(|(a, b)| a < p_end && b >= p) {
        return;
    }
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

/// The expression of one sounding note: where it starts, then every few samples while a curve
/// moves. A note without curves sends nothing.
#[allow(clippy::too_many_arguments)]
fn expr_events(out: &mut Vec<MidiEvent>, note: &Note, key: u8, clip_start: f64, beat_of: &dyn Fn(f64) -> f64, p: u64, n: usize, on: u64, off: u64) {
    const STEP: usize = 32;
    let Some(b) = &note.bend else { return };
    for x in Expr::ALL {
        let c = b.curve(x);
        let (Some(first), Some(last)) = (c.first(), c.last()) else { continue };
        let at = |s: u64| beat_of(s as f64) - clip_start - note.start;
        let mut put = |s: u64| out.push(MidiEvent::expr((s - p) as u32, key, x, super::bend::value(c, at(s)).unwrap_or(0.0) as f64));
        if on >= p && on < p + n as u64 {
            put(on);
        }
        // (one step more than the curve, for its end)
        let room = at(p + STEP as u64) - at(p);
        if c.len() < 2 || at(p + n as u64) < first.t || at(p) > last.t + room {
            continue;
        }
        for s in (0..n).step_by(STEP).map(|o| p + o as u64).filter(|s| *s > on && *s < off) {
            put(s);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Notes without curves or tuning get the events they always had: none, but every 32
    /// samples of a slide, and one on its target.
    #[test]
    fn plain_songs_are_unchanged() {
        let n = |start: f64, len: f64, key: u8, slide: bool| Note { start, len, key, vel: 100, slide, ..Default::default() };
        let notes = [n(0.0, 4.0, 60, false), n(2.0, 1.0, 64, true)];
        // a beat is 480 samples
        let block = |p: u64| {
            let mut out = Vec::new();
            tuning_events(&mut out, &notes, &notes[0], 60, false, 0.0, &|b| b * 480.0, &|x| x / 480.0, 48_000.0, p, 512, 0, 1920, 4.0);
            out.iter().map(|e| (e.offset, e.d1, (e.semitones() * 1000.0).round() as i32)).collect::<Vec<_>>()
        };
        assert!(block(0).is_empty() && block(1472).is_empty());
        let mut old: Vec<(u32, u8, i32)> = (0..16).map(|i| (i * 32, 60, (4000.0 * (i * 32) as f64 / 480.0).min(4000.0).round() as i32)).collect();
        old.push((480, 60, 4000));
        assert_eq!(block(960), old);
    }

    /// A trigger key starts its stretch (never itself), song or no song, and its notes end.
    #[test]
    fn keys_play_stretches() {
        use super::super::trigger::{Trigger, TriggerMode};
        let mut d = crate::daw::DawState::new();
        let t = d.project.tracks.iter().find(|t| t.kind == super::super::project::TrackKind::Instrument).unwrap().id;
        let c = d.add_midi_clip(t, 0.0, 4.0).unwrap();
        d.project.bpm = 120.0;
        let clip = d.project.clip_mut(c).unwrap();
        clip.muted = true;
        clip.data = super::super::project::ClipData::Midi((0..4).map(|i| Note { start: i as f64 * 0.5, len: 0.5, key: 60 + i, vel: 100, ..Default::default() }).collect());
        super::super::pattern::edit(clip, |x| x.triggers = vec![Trigger { key: 36, from: 0.5, len: 1.0, hold: true, looped: true }, Trigger { key: 37, from: 0.0, len: 1.0, hold: false, looped: false }]);
        d.project.track_mut(t).unwrap().trigger = TriggerMode { on: true, ..Default::default() };
        let snap = d.project.snapshot();
        // (block, key, on) for a second at 48 kHz: a beat is 24000 samples
        let go = |playing: bool, live: &[(usize, MidiEvent)]| {
            let mut rt = Rt::new(48_000.0);
            let (mut l, mut r) = (vec![0.0; 480], vec![0.0; 480]);
            let mut out = Vec::new();
            for b in 0..150usize {
                let ev: Vec<(u64, MidiEvent)> = live.iter().filter(|e| e.0 == b).map(|e| (t, e.1)).collect();
                rt.block(&snap, playing, b as u64 * 480, &ev, &mut l, &mut r);
                out.extend(rt.tracks[&t].events.iter().filter(|e| e.is_note_on() || e.is_note_off()).map(|e| (b, e.d1, e.is_note_on())));
            }
            assert!(rt.tracks[&t].runs.held.is_empty(), "nothing hangs");
            out
        };
        for playing in [false, true] {
            // held over one and a half times round
            let ev = go(playing, &[(0, MidiEvent::note_on(0, 36, 100)), (70, MidiEvent::note_off(0, 36)), (10, MidiEvent::note_on(0, 90, 100)), (11, MidiEvent::note_off(0, 90))]);
            let ons: Vec<_> = ev.iter().filter(|e| e.2).map(|e| (e.0, e.1)).collect();
            assert_eq!(ons, [(0, 61), (10, 90), (25, 62), (50, 61)], "{ev:?}");
            assert_eq!(ev.last(), Some(&(70, 61, false)));
            // once through
            let ev = go(playing, &[(0, MidiEvent::note_on(0, 37, 100)), (1, MidiEvent::note_off(0, 37))]);
            assert_eq!(ev.iter().filter(|e| e.2).map(|e| (e.0, e.1)).collect::<Vec<_>>(), [(0, 60), (25, 61)]);
        }
    }

    /// Keys swiped over so fast that they go down and up within one block end all the same, in
    /// the order they were played; a key that is still down stays down.
    #[test]
    fn swiped_keys_end() {
        let d = crate::daw::DawState::new();
        let t = d.project.tracks.iter().find(|t| t.kind == super::super::project::TrackKind::Instrument).unwrap().id;
        let snap = d.project.snapshot();
        let (on, off) = (|k| (t, MidiEvent::note_on(0, k, 100)), |k| (t, MidiEvent::note_off(0, k)));
        let live = [on(60), off(60), on(62), off(62), on(60), off(60), on(64)];
        // (one sample is the shortest block there is, at the end of a loop)
        for n in [1usize, 480] {
            for playing in [false, true] {
                let mut rt = Rt::new(48_000.0);
                let (mut l, mut r) = (vec![0.0; n], vec![0.0; n]);
                let mut heard = Vec::new();
                for b in 0..6 {
                    rt.block(&snap, playing, (b * n) as u64, if b == 0 { &live } else { &[] }, &mut l, &mut r);
                    assert!(rt.tracks[&t].events.iter().all(|e| (e.offset as usize) < n));
                    heard.extend(rt.tracks[&t].events.iter().filter(|e| e.is_note_on() || e.is_note_off()).map(|e| (e.d1, e.is_note_on())));
                }
                let of = |k: u8| heard.iter().filter(|e| e.0 == k).map(|e| e.1).collect::<Vec<_>>();
                assert_eq!((of(60), of(62), of(64)), (vec![true, false, true, false], vec![true, false], vec![true]), "{heard:?}");
                // a jump in the song doesn't lose what waits, and ending everything does
                for hard in [false, true] {
                    rt.block(&snap, playing, 0, &[on(70), off(70), on(70)], &mut l, &mut r);
                    rt.release_all(hard);
                    rt.block(&snap, playing, 0, &[], &mut l, &mut r);
                    let ev: Vec<_> = rt.tracks[&t].events.iter().filter(|e| e.d1 == 70).map(|e| e.is_note_on()).collect();
                    assert_eq!(ev, if hard { vec![] } else { vec![false, true] });
                }
            }
        }
    }

    /// A plugin that makes notes plays the ones below it, in place of the track's notes, and a
    /// recording gets what it played.
    #[test]
    fn note_makers_feed_the_rack() {
        use crate::plugins::{Format, PluginRef};
        let dir = std::env::temp_dir().join(format!("karvus-maker-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // up an octave, 100 samples late; and a tone as loud as its key is high
        let up = "desc:Up\nin_pin:none\nout_pin:none\n@block\nwhile(midirecv(o,m,n,v)) ( (m&$xF0)==$x90 || (m&$xF0)==$x80 ? midisend(o+100,m,n+12,v) : midisend(o,m,n,v); );\n";
        let tone = "desc:Tone\nin_pin:none\nout_pin:L\nout_pin:R\n@init\nv=0;\n@block\nwhile(midirecv(o,m,n,w)) ( (m&$xF0)==$x90 ? v=n/127 : (m&$xF0)==$x80 ? v=0; );\n@sample\nspl0=spl1=v;\n";
        let mut d = crate::daw::DawState::new();
        let t = d.project.tracks.iter().find(|t| t.kind == super::super::project::TrackKind::Instrument).unwrap().id;
        d.project.track_mut(t).unwrap().instruments.clear();
        d.project.bpm = 120.0;
        for (name, src) in [("up.jsfx", up), ("tone.jsfx", tone)] {
            std::fs::write(dir.join(name), src).unwrap();
            let r = PluginRef { format: Format::Jsfx, path: dir.join(name), sub_id: None, name: name.into() };
            assert!(d.add_instrument_plugin(t, &r).is_some(), "{:?}", d.status);
        }
        let c = d.add_midi_clip(t, 0.0, 4.0).unwrap();
        d.project.clip_mut(c).unwrap().data = super::super::project::ClipData::Midi(vec![Note { start: 0.01, len: 0.02, key: 60, vel: 100, ..Default::default() }]);
        let go = |d: &crate::daw::DawState| {
            let snap = d.project.snapshot();
            let mut rt = Rt::new(d.engine.sample_rate() as f64);
            rt.taking = true;
            let (mut l, mut r) = (vec![0.0; 4096], vec![0.0; 4096]);
            rt.process(&snap, true, 0, &[], &mut l, &mut r, false);
            (l.iter().fold(0.0f32, |a, b| a.max(b.abs())), rt.taken)
        };
        let (plain, none) = go(&d);
        assert!(none.is_empty() && plain > 0.0);
        d.project.track_mut(t).unwrap().instruments[0].feeds = true;
        let (loud, got) = go(&d);
        assert!((loud / plain - 72.0 / 60.0).abs() < 0.01, "{loud} {plain}");
        assert_eq!(got.iter().map(|g| (g.0, g.2.d1, g.2.is_note_on())).collect::<Vec<_>>(), [(t, 72, true), (t, 72, false)]);
        let late = 100.0 / d.engine.sample_rate() as f64 * 2.0;
        assert!((got[0].1 - 0.01 - late).abs() < 1e-3);
        // recorded as made; its maker rests then
        d.project.track_mut(t).unwrap().armed = true;
        assert!(d.start_midi_take(0.0));
        *d.engine.shared.made.lock() = got;
        d.finish_midi_take(1.0);
        let t = d.project.track(t).unwrap();
        assert!(!t.instruments[0].enabled && t.instruments[1].enabled);
        let n = t.clips.last().unwrap().played_notes();
        assert!(n.len() == 1 && n[0].key == 72 && (n[0].len - 0.02).abs() < 1e-3, "{n:?}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn vst2_slides_become_pitch_bend() {
        let mut ev = vec![MidiEvent::note_on(0, 60, 100), MidiEvent::tuning(10, 60, 1.0), MidiEvent::tuning(20, 60, 1.0), MidiEvent::note_on(30, 64, 100)];
        RawMidi::default().convert(&mut ev, 2.0, false);
        let bends: Vec<(u32, u16)> = ev.iter().filter(|e| e.status == 0xE0).map(|e| (e.offset, e.d1 as u16 | (e.d2 as u16) << 7)).collect();
        // half the range up once (repeats dropped), then centred before the next note
        assert_eq!(bends, vec![(10, 8192 + 4096), (30, 8192)]);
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

    /// A synth with a tuning of its own is only bent by the rest.
    #[test]
    fn bends_from_a_tuning() {
        let mut keys = [0.0; 128];
        keys[64] = -0.1369;
        let mut ev = vec![MidiEvent::note_on(0, 60, 100), MidiEvent::note_on(0, 64, 100), MidiEvent::tuning(0, 60, 0.5), MidiEvent::note_on(9, 64, 100), MidiEvent::tuning(9, 64, -0.1369)];
        bend_from(&mut ev, &keys);
        let t: Vec<(u32, u8, i32)> = ev.iter().filter(|e| e.is_tuning()).map(|e| (e.offset, e.d1, (e.semitones() * 1e4).round() as i32)).collect();
        assert_eq!(t, [(0, 60, 5000), (0, 64, 1369), (9, 64, 0)]);
        assert!(ev.windows(2).all(|w| w[0].offset <= w[1].offset));
    }

    /// Controller lanes, key switches, release speeds and save points as MIDI.
    #[test]
    fn lanes_and_key_switches_are_sent() {
        use crate::daw::pattern::{edit, set_lane, Articulation, WHEEL};
        let mut d = crate::daw::DawState::new();
        d.project.bpm = 120.0;
        let tid = d.project.tracks.iter().find(|t| t.kind == TrackKind::Instrument).unwrap().id;
        let cid = d.add_midi_clip(tid, 0.0, 1.0).unwrap();
        let n = |start: f64, key: u8, art: u8, rel: u8| Note { start, len: 0.2, key, vel: 100, art, rel, ..Default::default() };
        let c = d.project.clip_mut(cid).unwrap();
        c.data = ClipData::Midi(vec![n(0.0, 60, 0, 0), n(0.25, 62, 2, 9), n(0.5, 64, 2, 0), n(0.75, 65, 1, 0)]);
        let p = |t: f64, v: f32| crate::daw::bend::Point { t, semis: v, curve: 0.0 };
        set_lane(c, 1, vec![p(0.0, 0.0), p(1.0, 1.0)]);
        set_lane(c, WHEEL, vec![p(0.0, 1.0)]);
        d.project.track_mut(tid).unwrap().arts = vec![Articulation { name: "Slow".into(), key: 24, cc: Some((32, 5)) }, Articulation { name: "Short".into(), key: 25, cc: None }];
        let run = |d: &crate::daw::DawState| {
            let (mut l, mut r) = (vec![0.0f32; BLOCK], vec![0.0f32; BLOCK]);
            let (mut rt, mut pos, mut out) = (Rt::new(48_000.0), 0, Vec::new());
            let snap = d.project.snapshot();
            for _ in 0..60 {
                let from = pos;
                pos = rt.process(&snap, true, pos, &[], &mut l, &mut r, false);
                out.extend(rt.tracks[&tid].events.iter().map(|e| (from + e.offset as u64, e.status, e.d1, e.d2)));
            }
            out
        };
        let ev = run(&d);
        let ons: Vec<(u64, u8)> = ev.iter().filter(|e| e.1 == 0x90).map(|e| (e.0, e.2)).collect();
        assert_eq!(ons, [(0, 60), (6000, 25), (6000, 62), (12000, 64), (18000, 65)], "a switch only when it changes");
        assert!(ev.contains(&(18000, 0xB0, 32, 5)) && ev.iter().any(|e| (e.1, e.2) == (0x80, 25)));
        assert_eq!(ev.iter().filter(|e| e.1 == 0x80 && e.2 != 25).map(|e| e.3).collect::<Vec<_>>(), [64, 9, 64, 64]);
        let wheel: Vec<_> = ev.iter().filter(|e| e.1 & 0xF0 == 0xB0 && e.2 == 1).map(|e| e.3).collect();
        assert!(wheel.len() == 128 && wheel.windows(2).all(|w| w[1] > w[0]), "{}", wheel.len());
        let bends: Vec<_> = ev.iter().filter(|e| e.1 == 0xE0).map(|e| (e.0 >= 24_000, e.3)).collect();
        assert_eq!(bends, [(false, 127), (true, 64)], "up, and back when the clip is over");
        // another version, which this copy plays
        assert!(d.save_point(cid, 1));
        let c = d.project.clip_mut(cid).unwrap();
        c.data = ClipData::Midi(vec![n(0.0, 72, 0, 0)]);
        edit(c, |x| x.cc.clear());
        assert_eq!(run(&d).len(), 2);
        d.project.clip_mut(cid).unwrap().plays = 2;
        assert_eq!(run(&d).iter().filter(|e| e.1 == 0x90).count(), 5);
        assert!(d.load_point(cid, 1) && !d.load_point(cid, 3));
        assert_eq!(d.project.clip(cid).unwrap().1.extra.as_ref().unwrap().cc.len(), 2);
    }
}

#[cfg(test)]
mod side_by_side_tests {
    use super::*;
    use crate::daw::project::{ClipData, Note, TrackKind, TrackSend};
    use crate::daw::DawState;
    use crate::plugins::builtin;

    /// Samplers and sounds through effects, groups in groups, sends and sidechains (two of them
    /// in a circle, if wanted).
    fn song(circle: bool) -> DawState {
        let sr = 48_000u32;
        let mut d = DawState::new();
        d.project.bpm = 140.0;
        let noise = |n: usize, seed: u32| {
            let mut s = seed;
            let v: Vec<f32> = (0..n)
                .map(|i| {
                    s = s.wrapping_mul(1664525).wrapping_add(1013904223);
                    ((s >> 8) as f32 / (1 << 23) as f32 - 1.0) * 0.2 + 0.3 * (i as f32 * 0.02 * seed as f32).sin()
                })
                .collect();
            Arc::new(AudioBuf::from_channels(vec![v.clone(), v.iter().rev().copied().collect()], sr))
        };
        let mut ids = Vec::new();
        for i in 0..4u32 {
            let t = d.project.add_track(TrackKind::Instrument, &format!("I{i}"));
            d.load_sample_into(t, None, noise(20_000, i + 1), "s", None, Some((60, 0.0)));
            let c = d.add_midi_clip(t, 0.0, 8.0).unwrap();
            d.project.clip_mut(c).unwrap().data = ClipData::Midi((0..16).map(|n| Note { start: n as f64 * 0.37, len: 0.5, key: 52 + ((n * 5 + i) % 24) as u8, vel: 90, ..Default::default() }).collect());
            ids.push(t);
        }
        for i in 0..3u32 {
            let t = d.project.add_track(TrackKind::Audio, &format!("A{i}"));
            d.add_audio_clip(Some(t), i as f64 * 0.5, noise(60_000, i + 9), "a", None);
            ids.push(t);
        }
        let inner = d.group_tracks(&[ids[0], ids[4]]).unwrap();
        let outer = d.group_tracks(&[inner, ids[1]]).unwrap();
        let bus = d.group_tracks(&[ids[5]]).unwrap();
        let (comp, verb, delay) = (builtin::plugin_ref(&&builtin::comp::DESC), builtin::plugin_ref(&&builtin::reverb::DESC), builtin::plugin_ref(&&builtin::delay::DESC));
        for (t, r) in [(ids[0], &delay), (ids[2], &comp), (ids[3], &comp), (ids[6], &comp), (inner, &verb), (outer, &comp), (bus, &verb)] {
            d.add_fx(Some(t), r);
        }
        for (t, key) in [(ids[2], ids[3]), (ids[3], ids[2]), (ids[6], bus), (outer, ids[5])].into_iter().skip(!circle as usize) {
            d.project.track_mut(t).unwrap().fx[0].sidechain = Some(key);
        }
        for (n, (t, to, pre)) in [(ids[2], bus, true), (ids[4], bus, false), (ids[1], bus, false)].into_iter().enumerate() {
            d.project.track_mut(t).unwrap().sends.push(TrackSend { id: 90_000 + n as u64, to, amount: 0.4, pre, enabled: true });
        }
        d.project.track_mut(ids[1]).unwrap().volume = 0.6;
        d.project.track_mut(ids[4]).unwrap().pan = -0.4;
        // (no sound card: the live engine would play through the same effects)
        d.engine._stream = None;
        // (the samplers are silent until they are built)
        d.settle();
        d
    }

    /// An offline render with its tracks side by side is the one with them in turn, to the bit.
    #[test]
    fn same_sound_as_in_turn() {
        let len = 48_000 * 3;
        for circle in [true, false] {
            let render = |side: bool| Shared::offline(48_000).render_offline_as(&song(circle).project.snapshot(), 700, len, &|_| {}, side);
            let turn = render(false);
            assert!(turn.channels.iter().all(|c| c.iter().any(|x| x.abs() > 0.05)), "there is something to hear");
            for _ in 0..2 {
                assert!(render(true).channels == turn.channels);
            }
            let side = SideBySide::new(&song(circle).project.snapshot()).expect("there are tracks that run at once");
            assert_eq!(side.run, if circle { 1 } else { RUN });
        }
    }

    /// A render doesn't begin with the echoes of what was played before it, and leaves none.
    #[test]
    fn renders_start_and_end_clean() {
        let d = song(false);
        let (snap, sh) = (d.project.snapshot(), Shared::offline(48_000));
        let fresh = sh.render_offline(&snap, 48_000, &|_| {});
        // the live engine plays a loud second and is stopped in the middle of it
        let play = |sh: &Shared, playing: bool| {
            let mut out = [vec![0.0; BLOCK * 90], vec![0.0; BLOCK * 90]];
            let [l, r] = &mut out;
            sh.rt.lock().process(&snap, playing, 0, &[], l, r, false);
            crate::dsp::rt::peak(l)
        };
        assert!(play(&sh, true) > 0.05);
        let again = sh.render_offline(&snap, 48_000, &|_| {});
        assert!(again.channels == fresh.channels, "something of before is in the render");
        // (on another engine: this one still lets go of its own notes)
        assert!(play(&Shared::offline(48_000), false) < 1e-4, "something of the render is left");
    }

    /// One track taken out of the mix, before and after its fader, is the same too.
    #[test]
    fn taps_are_the_same_as_in_turn() {
        let tracks = song(false).project.tracks.len();
        for pt in [crate::daw::project::TapPoint::PreFader, crate::daw::project::TapPoint::PostFader] {
            let mut heard = Vec::new();
            for i in 0..tracks {
                let render = |side: bool| {
                    let d = song(false);
                    let mut snap = d.project.snapshot();
                    snap.tap = Some((snap.tracks[i].id, pt));
                    (Shared::offline(48_000).render_offline_as(&snap, 0, 48_000, &|_| {}, side), d.project.tracks[i].name.clone())
                };
                let (turn, name) = render(false);
                assert!(render(true).0.channels == turn.channels, "{name} {pt:?}");
                heard.push((name, crate::dsp::rt::peak(&turn.channels[0])));
            }
            assert!(heard.iter().filter(|h| h.1 > 0.05).count() >= 10, "{pt:?}: {heard:?}");
        }
    }

    /// A track that panics ends the render, rather than leaving it waiting.
    #[test]
    fn a_panic_is_passed_on() {
        let mut snap = song(false).project.snapshot();
        let sound = Arc::new(AudioBuf::new(0, 0, 48_000));
        let broken = AudioBuf { channels: vec![vec![0.5; 48_000], Vec::new()], ..(*sound).clone() };
        let t = snap.tracks.iter_mut().find(|t| t.audible && t.parent.is_none()).unwrap();
        t.frozen = Some(Arc::new(broken));
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| Shared::offline(48_000).render_offline(&snap, 48_000, &|_| {})));
        assert!(r.is_err());
    }

    /// One track after another is all there is: no threads for that.
    #[test]
    fn nothing_to_share_out() {
        let mut d = DawState::new();
        d.project.tracks.truncate(1);
        assert!(SideBySide::new(&d.project.snapshot()).is_none());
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
