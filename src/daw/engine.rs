//! Realtime engine: plays the project snapshot sample-accurately in blocks, drives
//! instruments (sampler or plugin) with MIDI, runs FX plugin chains, mixes to master.

use super::project::{ClipSnapData, InstSnap, Snap};
use super::sampler::SamplerVoices;
use crate::audio::AudioBuf;
use crate::plugins::{MidiEvent, BLOCK};
use anyhow::{anyhow, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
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
}

pub struct Shared {
    pub snap: Mutex<Arc<Snap>>,
    pub transport: Mutex<Transport>,
    /// Live MIDI from the UI (keyboard, piano roll clicks): (track id, event).
    pub live: Mutex<Vec<(u64, MidiEvent)>>,
    rt: Mutex<Rt>,
    pub suspended: AtomicBool,
    preview: Mutex<Option<Preview>>,
    pub sample_rate: u32,
}

#[derive(Default)]
struct TrackRt {
    /// Sampler voices per rack slot.
    voices: HashMap<u64, SamplerVoices>,
    ev2: Vec<MidiEvent>,
    il: Vec<f32>,
    ir: Vec<f32>,
    /// Notes started by the arrangement and not yet released.
    held: Vec<u8>,
    flush: bool,
    all_off: bool,
    events: Vec<MidiEvent>,
    l: Vec<f32>,
    r: Vec<f32>,
    tl: Vec<f32>,
    tr: Vec<f32>,
    peak: [f32; 2],
}

struct Rt {
    sr: f64,
    tracks: HashMap<u64, TrackRt>,
    was_playing: bool,
    zeros: Vec<f32>,
    ml: Vec<f32>,
    mr: Vec<f32>,
    mtl: Vec<f32>,
    mtr: Vec<f32>,
    master_peak: [f32; 2],
    click_left: usize,
    click_hz: f64,
    click_phase: f64,
}

impl Rt {
    fn new(sr: f64) -> Self {
        Self {
            sr,
            tracks: HashMap::new(),
            was_playing: false,
            zeros: vec![0.0; BLOCK],
            ml: vec![0.0; BLOCK],
            mr: vec![0.0; BLOCK],
            mtl: vec![0.0; BLOCK],
            mtr: vec![0.0; BLOCK],
            master_peak: [0.0; 2],
            click_left: 0,
            click_hz: 1000.0,
            click_phase: 0.0,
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
        let spb = self.sr * 60.0 / snap.bpm.max(1.0);
        let loop_s = if use_loop { snap.loop_range.map(|(a, b)| ((a * spb) as u64, (b * spb) as u64)) } else { None };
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
            self.block(snap, playing, pos, if first { live } else { &[] }, &mut out_l[done..done + n], &mut out_r[done..done + n], spb);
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

    fn block(&mut self, snap: &Snap, playing: bool, p: u64, live: &[(u64, MidiEvent)], out_l: &mut [f32], out_r: &mut [f32], spb: f64) {
        let n = out_l.len();
        let sr = self.sr;
        self.ml[..n].fill(0.0);
        self.mr[..n].fill(0.0);
        let p_end = p + n as u64;
        for t in snap.tracks.iter() {
            let trt = self.tracks.entry(t.id).or_default();
            if trt.l.len() < BLOCK {
                trt.l = vec![0.0; BLOCK];
                trt.r = vec![0.0; BLOCK];
                trt.tl = vec![0.0; BLOCK];
                trt.tr = vec![0.0; BLOCK];
                trt.il = vec![0.0; BLOCK];
                trt.ir = vec![0.0; BLOCK];
            }
            trt.events.clear();
            if trt.flush {
                for k in trt.held.drain(..) {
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
            // arrangement notes
            if playing {
                for c in &t.clips {
                    let ClipSnapData::Midi(notes) = &c.data else { continue };
                    let cs = c.start * spb;
                    let ce = (c.start + c.len) * spb;
                    if ce <= p as f64 || cs >= p_end as f64 {
                        continue;
                    }
                    for note in notes.iter() {
                        if note.start >= c.len || note.start < 0.0 {
                            continue;
                        }
                        let on = (cs + note.start * spb).round() as u64;
                        let off = (cs + (note.start + note.len).min(c.len) * spb).round() as u64;
                        if off >= p && off < p_end {
                            if let Some(i) = trt.held.iter().position(|k| *k == note.key) {
                                trt.held.remove(i);
                                trt.events.push(MidiEvent::note_off((off - p) as u32, note.key));
                            }
                        }
                        if on >= p && on < p_end && off > on {
                            trt.held.push(note.key);
                            trt.events.push(MidiEvent::note_on((on - p) as u32, note.key, note.vel));
                        }
                    }
                }
            }
            trt.events.sort_by_key(|e| (e.offset, e.is_note_on() as u8));
            trt.l[..n].fill(0.0);
            trt.r[..n].fill(0.0);
            // instrument rack: every slot gets the notes in its key range (transposed)
            {
                let TrackRt { voices, events, ev2, il, ir, l, r, .. } = &mut *trt;
                for slot in &t.insts {
                    ev2.clear();
                    for e in events.iter() {
                        if e.is_note_on() || e.is_note_off() {
                            if e.d1 < slot.key_lo || e.d1 > slot.key_hi {
                                continue;
                            }
                            let k = (e.d1 as i32 + slot.transpose).clamp(0, 127) as u8;
                            ev2.push(MidiEvent { d1: k, ..*e });
                        } else {
                            ev2.push(*e);
                        }
                    }
                    il[..n].fill(0.0);
                    ir[..n].fill(0.0);
                    match &slot.inst {
                        InstSnap::Sampler(s) => voices.entry(slot.id).or_default().render(s, ev2, [&mut il[..n], &mut ir[..n]], sr),
                        InstSnap::Plugin(pl) => {
                            let mut g = pl.lock();
                            g.process_block([&self.zeros[..n], &self.zeros[..n]], [&mut il[..n], &mut ir[..n]], ev2);
                        }
                    }
                    let pan = slot.pan.clamp(-1.0, 1.0);
                    let gl = slot.volume * (1.0 - pan).min(1.0);
                    let gr = slot.volume * (1.0 + pan).min(1.0);
                    for i in 0..n {
                        l[i] += il[i] * gl;
                        r[i] += ir[i] * gr;
                    }
                }
            }
            // audio clips
            if playing {
                for c in &t.clips {
                    let ClipSnapData::Audio { buf, offset, gain } = &c.data else { continue };
                    let cs = (c.start * spb) as i64;
                    let ce = ((c.start + c.len) * spb) as i64;
                    let a = (p as i64).max(cs);
                    let b = (p_end as i64).min(ce);
                    if a >= b || buf.is_empty() {
                        continue;
                    }
                    let ratio = buf.sample_rate as f64 / sr;
                    let ch0 = &buf.channels[0];
                    let ch1 = &buf.channels[(buf.num_channels() - 1).min(1)];
                    for i in a..b {
                        let src = *offset as f64 + (i - cs) as f64 * ratio;
                        let k = src as usize;
                        if k + 1 >= ch0.len() {
                            break;
                        }
                        let f = (src - k as f64) as f32;
                        let o = (i - p as i64) as usize;
                        trt.l[o] += (ch0[k] + (ch0[k + 1] - ch0[k]) * f) * gain;
                        trt.r[o] += (ch1[k] + (ch1[k + 1] - ch1[k]) * f) * gain;
                    }
                }
            }
            // fx
            for fx in &t.fx {
                if !fx.enabled {
                    continue;
                }
                {
                    let mut g = fx.plugin.lock();
                    g.process_block([&trt.l[..n], &trt.r[..n]], [&mut trt.tl[..n], &mut trt.tr[..n]], &[]);
                }
                let m = fx.mix;
                for i in 0..n {
                    trt.l[i] = trt.l[i] * (1.0 - m) + trt.tl[i] * m;
                    trt.r[i] = trt.r[i] * (1.0 - m) + trt.tr[i] * m;
                }
            }
            let pan = t.pan.clamp(-1.0, 1.0);
            let gl = t.volume * (1.0 - pan).min(1.0);
            let gr = t.volume * (1.0 + pan).min(1.0);
            let mut pk = [0.0f32; 2];
            if t.audible {
                for i in 0..n {
                    let a = trt.l[i] * gl;
                    let b = trt.r[i] * gr;
                    pk[0] = pk[0].max(a.abs());
                    pk[1] = pk[1].max(b.abs());
                    self.ml[i] += a;
                    self.mr[i] += b;
                }
            }
            trt.peak = [trt.peak[0].max(pk[0]), trt.peak[1].max(pk[1])];
        }
        // metronome
        if playing && snap.metronome {
            for i in 0..n {
                let s = p + i as u64;
                let beat = s as f64 / spb;
                if (beat - beat.floor()) * spb < 1.0 {
                    let bar = (beat.floor() as u64) % snap.beats_per_bar.max(1) as u64 == 0;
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
                g.process_block([&self.ml[..n], &self.mr[..n]], [&mut self.mtl[..n], &mut self.mtr[..n]], &[]);
            }
            let m = fx.mix;
            for i in 0..n {
                self.ml[i] = self.ml[i] * (1.0 - m) + self.mtl[i] * m;
                self.mr[i] = self.mr[i] * (1.0 - m) + self.mtr[i] * m;
            }
        }
        let mv = snap.master_volume;
        for i in 0..n {
            out_l[i] = self.ml[i] * mv;
            out_r[i] = self.mr[i] * mv;
            self.master_peak[0] = self.master_peak[0].max(out_l[i].abs());
            self.master_peak[1] = self.master_peak[1].max(out_r[i].abs());
        }
    }
}

pub struct Engine {
    pub shared: Arc<Shared>,
    _stream: Option<cpal::Stream>,
    pub device_name: String,
    pub error: Option<String>,
}

impl Engine {
    pub fn new() -> Self {
        match Self::try_new() {
            Ok(e) => e,
            Err(e) => {
                let shared = Arc::new(Shared::new(48000));
                Engine { shared, _stream: None, device_name: String::new(), error: Some(format!("{e:#}")) }
            }
        }
    }

    fn try_new() -> Result<Self> {
        let host = cpal::default_host();
        let device = host.default_output_device().ok_or_else(|| anyhow!("no audio output device"))?;
        let device_name = device.id().map(|d| d.to_string()).unwrap_or_else(|_| "default".into());
        let config = device.default_output_config()?;
        let fmt = config.sample_format();
        let cfg: cpal::StreamConfig = config.into();
        let shared = Arc::new(Shared::new(cfg.sample_rate as u32));
        let stream = match fmt {
            cpal::SampleFormat::F32 => build::<f32>(&device, cfg, shared.clone())?,
            cpal::SampleFormat::I16 => build::<i16>(&device, cfg, shared.clone())?,
            cpal::SampleFormat::I32 => build::<i32>(&device, cfg, shared.clone())?,
            cpal::SampleFormat::F64 => build::<f64>(&device, cfg, shared.clone())?,
            other => return Err(anyhow!("unsupported output sample format {other}")),
        };
        stream.play()?;
        Ok(Engine { shared, _stream: Some(stream), device_name, error: None })
    }

    pub fn sample_rate(&self) -> u32 {
        self.shared.sample_rate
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
            rt: Mutex::new(Rt::new(sr as f64)),
            suspended: AtomicBool::new(false),
            preview: Mutex::new(None),
            sample_rate: sr,
        }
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
        let step = buf.sample_rate as f64 / self.sample_rate as f64;
        *self.preview.lock() = Some(Preview { buf, pos: 0.0, step });
    }

    /// Release every hanging note (e.g. after editing).
    pub fn panic(&self) {
        self.rt.lock().release_all(true);
    }

    /// Take decayed peak meters (track id -> [l, r]).
    pub fn take_meters(&self) -> (HashMap<u64, [f32; 2]>, [f32; 2]) {
        let mut rt = self.rt.lock();
        let mut m = HashMap::new();
        for (id, t) in rt.tracks.iter_mut() {
            m.insert(*id, t.peak);
            t.peak = [0.0; 2];
        }
        let mm = rt.master_peak;
        rt.master_peak = [0.0; 2];
        (m, mm)
    }

    /// Offline mixdown of `len` samples from the song start (no loop). The realtime stream
    /// is paused while rendering; plugins keep their state.
    pub fn render_offline(&self, snap: &Snap, len: u64, progress: &dyn Fn(f32)) -> AudioBuf {
        self.suspended.store(true, Ordering::SeqCst);
        let mut guard = self.rt.lock();
        guard.release_all(true);
        // let instruments receive the note-offs before the render starts
        let mut dl = vec![0.0f32; BLOCK];
        let mut dr = vec![0.0f32; BLOCK];
        guard.process(snap, false, 0, &[], &mut dl, &mut dr, false);
        let mut rt = Rt::new(self.sample_rate as f64);
        let mut out = AudioBuf::new(2, len as usize, self.sample_rate);
        let mut pos = 0u64;
        let chunk = BLOCK * 16;
        while pos < len {
            let n = chunk.min((len - pos) as usize);
            let (l, r) = out.channels.split_at_mut(1);
            rt.process(snap, true, pos, &[], &mut l[0][pos as usize..pos as usize + n], &mut r[0][pos as usize..pos as usize + n], false);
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

fn build<T>(device: &cpal::Device, cfg: cpal::StreamConfig, shared: Arc<Shared>) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = cfg.channels as usize;
    let mut l = vec![0.0f32; 8192];
    let mut r = vec![0.0f32; 8192];
    let stream = device.build_output_stream(
        cfg,
        move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
            let frames = data.len() / channels.max(1);
            if l.len() < frames {
                l.resize(frames, 0.0);
                r.resize(frames, 0.0);
            }
            if shared.suspended.load(Ordering::Relaxed) {
                for s in data.iter_mut() {
                    *s = T::from_sample(0.0f32);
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
                        *s = T::from_sample(0.0f32);
                    }
                    return;
                };
                if jumped {
                    rt.release_all(false);
                }
                rt.process(&snap, playing, pos, &live, &mut l[..frames], &mut r[..frames], true)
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
                    let nch = p.buf.num_channels().max(1);
                    for i in 0..frames {
                        let k = p.pos as usize;
                        if k >= p.buf.len() {
                            *pv = None;
                            break;
                        }
                        l[i] += p.buf.channels[0][k] * 0.8;
                        r[i] += p.buf.channels[(nch - 1).min(1)][k] * 0.8;
                        p.pos += p.step;
                    }
                }
            }
            for (i, frame) in data.chunks_mut(channels).enumerate() {
                for (c, o) in frame.iter_mut().enumerate() {
                    let v = if c == 0 { l[i] } else if c == 1 { r[i] } else { 0.0 };
                    *o = T::from_sample(v.clamp(-1.0, 1.0));
                }
            }
        },
        |e| eprintln!("audio stream error: {e}"),
        None,
    )?;
    Ok(stream)
}
