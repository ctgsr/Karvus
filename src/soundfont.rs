//! SoundFonts (.sf2, and .sf3 with packed samples) and SFZ instruments, read into one form:
//! programs made of zones that say which sample plays for which keys and how. The files come
//! from anywhere, so every place and number in them is checked.

use crate::audio::Budget;
use anyhow::{anyhow, bail, Context, Result};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};

const MAX_FILE: u64 = 4 << 30;
/// Unpacked samples of one file.
const MAX_SOUND: u64 = 3 << 30;
const MAX_ZONES: usize = 200_000;
/// Settings read and pairs of zones tried, in all: parts of a damaged file can overlap.
const MAX_WORK: usize = 20_000_000;
const MAX_PROGRAMS: usize = 4096;

pub enum Pcm {
    /// All samples of a file in one, as the file has them.
    Whole(Arc<Vec<i16>>),
    /// Left and right (the same one twice: mono).
    Own([Arc<Vec<f32>>; 2]),
}

pub struct Sample {
    pub pcm: Pcm,
    pub rate: f32,
}

impl Sample {
    fn len(&self) -> usize {
        match &self.pcm {
            Pcm::Whole(v) => v.len(),
            Pcm::Own(v) => v[0].len().min(v[1].len()),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Mode {
    #[default]
    Through,
    Loop,
    /// Looped until the key goes up, then on to the end.
    Held,
    /// To the end, whatever the key does.
    Shot,
}

/// Seconds, and the level held at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Env {
    pub delay: f32,
    pub attack: f32,
    pub hold: f32,
    /// Down by 100 dB (volume) or to nothing.
    pub decay: f32,
    /// Volume: dB below the top; else 0..1.
    pub sustain: f32,
    pub release: f32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Lfo {
    pub delay: f32,
    pub hz: f32,
    /// Semitones, semitones of the filter, dB.
    pub pitch: f32,
    pub filter: f32,
    pub volume: f32,
}

#[derive(Clone, Debug)]
pub struct Zone {
    pub sample: usize,
    pub key: (u8, u8),
    pub vel: (u8, u8),
    /// The key that plays the sample as it is.
    pub root: f32,
    /// Semitones for each key.
    pub track: f32,
    pub tune: f32,
    pub from: usize,
    pub to: usize,
    pub looped: (usize, usize),
    pub mode: Mode,
    /// -1..1
    pub pan: f32,
    pub gain: f32,
    pub amp: Env,
    /// (how much higher keys are quicker: octaves of time for each key, of the hold and decay)
    pub quicker: (f32, f32),
    pub env: Env,
    /// What `env` does to pitch and filter (semitones).
    pub env_to: (f32, f32),
    pub lfo: [Lfo; 2],
    pub cutoff: Option<f32>,
    /// dB
    pub resonance: f32,
    /// How much of the velocity counts, 0..1.
    pub vel_track: f32,
    /// A new note of the group `ends` stops this one.
    pub group: u32,
    pub ends: u32,
    /// Plays when the key goes up.
    pub on_release: bool,
    /// The n-th of so many notes in turn, and the part of the dice (0..1) it is for.
    pub turn: (u32, u32),
    pub dice: (f32, f32),
    /// Key switch: the range of switches, and which has to be the last one pressed.
    pub switch: Option<(u8, u8, u8)>,
}

impl Default for Zone {
    fn default() -> Self {
        Self {
            sample: 0,
            key: (0, 127),
            vel: (0, 127),
            root: 60.0,
            track: 1.0,
            tune: 0.0,
            from: 0,
            to: usize::MAX,
            looped: (0, 0),
            mode: Mode::Through,
            pan: 0.0,
            gain: 0.0,
            amp: Env { delay: 0.0, attack: 0.001, hold: 0.0, decay: 0.001, sustain: 0.0, release: 0.001 },
            quicker: (0.0, 0.0),
            env: Env { delay: 0.0, attack: 0.001, hold: 0.0, decay: 0.001, sustain: 1.0, release: 0.001 },
            env_to: (0.0, 0.0),
            lfo: [Lfo::default(); 2],
            cutoff: None,
            resonance: 0.0,
            vel_track: 1.0,
            group: 0,
            ends: 0,
            on_release: false,
            turn: (1, 1),
            dice: (0.0, 1.0),
            switch: None,
        }
    }
}

pub struct Program {
    pub name: String,
    pub bank: u16,
    pub number: u16,
    pub zones: Vec<Zone>,
    /// The key switch that counts before one is pressed.
    pub switch: Option<u8>,
}

pub struct Bank {
    pub name: String,
    pub samples: Vec<Sample>,
    pub programs: Vec<Program>,
    /// Samples that weren't found.
    pub missing: Vec<String>,
}

/// Files with one of these endings.
pub const EXT: [&str; 3] = ["sf2", "sf3", "sfz"];

pub fn is_soundfont(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| EXT.iter().any(|x| x.eq_ignore_ascii_case(e)))
}

type Known = (PathBuf, Option<std::time::SystemTime>, std::result::Result<Weak<Bank>, String>);
static KNOWN: Mutex<Vec<Known>> = Mutex::new(Vec::new());

fn stamp(p: &Path) -> Option<std::time::SystemTime> {
    crate::platform::stat(p).ok()?.modified().ok()
}

/// The file, read once for all that play it.
pub fn load(path: &Path) -> std::result::Result<Arc<Bank>, String> {
    let now = stamp(path);
    if let Some(k) = KNOWN.lock().iter().find(|k| k.0 == path && k.1 == now) {
        match &k.2 {
            Ok(b) => {
                if let Some(b) = b.upgrade() {
                    return Ok(b);
                }
            }
            Err(e) if now.is_some() => return Err(e.clone()),
            Err(_) => {}
        }
    }
    let r = read(path).map(Arc::new).map_err(|e| format!("{e:#}"));
    let mut k = KNOWN.lock();
    k.retain(|k| k.0 != path && k.2.as_ref().map_or(true, |b| b.strong_count() > 0));
    k.push((path.to_path_buf(), now, r.as_ref().map(Arc::downgrade).map_err(|e| e.clone())));
    r
}

type Read = std::result::Result<Arc<Bank>, String>;

/// A file being read on a thread.
pub struct Reading {
    pub path: PathBuf,
    done: std::sync::mpsc::Receiver<Read>,
}

impl Reading {
    pub fn new(path: PathBuf) -> Self {
        let (tx, done) = std::sync::mpsc::channel();
        let p = path.clone();
        std::thread::spawn(move || tx.send(load(&p)));
        Self { path, done }
    }
    pub fn poll(&self) -> Option<Read> {
        use std::sync::mpsc::TryRecvError;
        match self.done.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("reading it failed".into())),
        }
    }
}

/// What `load` found the last time, without reading anything.
pub fn known(path: &Path) -> Option<std::result::Result<Arc<Bank>, String>> {
    match &KNOWN.lock().iter().find(|k| k.0 == path)?.2 {
        Ok(b) => b.upgrade().map(Ok),
        Err(e) => Some(Err(e.clone())),
    }
}

/// The file and, for SFZ instruments, those it is made of (nothing is decoded).
pub fn files(path: &Path) -> Vec<PathBuf> {
    let mut out = vec![path.to_path_buf()];
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("sfz")) {
        out.extend(sfz::files(path).unwrap_or_default());
    }
    out
}

fn read(path: &Path) -> Result<Bank> {
    let path = crate::video::media::local_file(path, MAX_FILE)?;
    let mut b = if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("sfz")) { sfz::read(&path)? } else { sf2(&std::fs::read(&path)?)? };
    if b.name.trim().is_empty() {
        b.name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    }
    let lens: Vec<usize> = b.samples.iter().map(|s| s.len()).collect();
    for p in &mut b.programs {
        p.zones.retain_mut(|z| lens.get(z.sample).is_some_and(|n| tidy(z, *n)));
    }
    b.programs.retain(|p| !p.zones.is_empty());
    b.programs.sort_by_key(|p| (p.bank, p.number));
    if b.programs.is_empty() {
        bail!("there is nothing to play in it{}", b.missing.first().map_or(String::new(), |m| format!(" ({m} is missing)")));
    }
    Ok(b)
}

/// Numbers within limits and places inside the sample; false when nothing is left.
fn tidy(z: &mut Zone, len: usize) -> bool {
    let fix = |v: &mut f32, lo: f32, hi: f32| *v = if v.is_finite() { v.clamp(lo, hi) } else { lo.max(0.0).min(hi) };
    z.to = z.to.min(len);
    z.from = z.from.min(z.to);
    if z.to - z.from < 2 {
        return false;
    }
    z.looped.1 = z.looped.1.min(z.to);
    if z.looped.0 < z.from || z.looped.1 < z.looped.0 + 2 {
        if matches!(z.mode, Mode::Loop | Mode::Held) {
            z.mode = Mode::Through;
        }
        z.looped = (0, 0);
    }
    fix(&mut z.root, 0.0, 127.0);
    fix(&mut z.track, -12.0, 12.0);
    fix(&mut z.tune, -120.0, 120.0);
    fix(&mut z.pan, -1.0, 1.0);
    fix(&mut z.gain, -144.0, 24.0);
    fix(&mut z.resonance, 0.0, 40.0);
    fix(&mut z.vel_track, -1.0, 1.0);
    fix(&mut z.quicker.0, -1.0, 1.0);
    fix(&mut z.quicker.1, -1.0, 1.0);
    fix(&mut z.env_to.0, -120.0, 120.0);
    fix(&mut z.env_to.1, -120.0, 120.0);
    for (e, top) in [(&mut z.amp, 144.0), (&mut z.env, 1.0)] {
        for v in [&mut e.delay, &mut e.attack, &mut e.hold, &mut e.decay, &mut e.release] {
            fix(v, 0.0, 200.0);
        }
        fix(&mut e.sustain, 0.0, top);
    }
    for l in &mut z.lfo {
        fix(&mut l.delay, 0.0, 200.0);
        fix(&mut l.hz, 0.0, 100.0);
        fix(&mut l.pitch, -120.0, 120.0);
        fix(&mut l.filter, -120.0, 120.0);
        fix(&mut l.volume, -96.0, 96.0);
    }
    z.cutoff = z.cutoff.filter(|c| c.is_finite() && *c < 19_000.0).map(|c| c.max(20.0));
    z.turn.1 = z.turn.1.clamp(1, 100);
    z.turn.0 = z.turn.0.clamp(1, z.turn.1);
    true
}

// ------------------------------------------------------------------ SoundFont 2 and 3

fn u16_at(b: &[u8], at: usize) -> u16 {
    b.get(at..at + 2).map_or(0, |x| u16::from_le_bytes([x[0], x[1]]))
}
fn u32_at(b: &[u8], at: usize) -> u32 {
    b.get(at..at + 4).map_or(0, |x| u32::from_le_bytes([x[0], x[1], x[2], x[3]]))
}
fn text(b: &[u8]) -> String {
    let n = b.iter().position(|c| *c == 0).unwrap_or(b.len());
    b[..n].iter().map(|&c| c as char).filter(|c| !c.is_control()).collect::<String>().trim().to_string()
}

/// The chunks in a piece of a RIFF file.
fn chunks(b: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut at = 0;
    while at + 8 <= b.len() && out.len() < 1000 {
        let n = u32_at(b, at + 4) as usize;
        let end = (at + 8).saturating_add(n).min(b.len());
        out.push(([b[at], b[at + 1], b[at + 2], b[at + 3]], &b[at + 8..end]));
        at = end + (n & 1);
    }
    out
}

/// The values of a zone, by generator.
#[derive(Clone)]
struct Gens([Option<i16>; 60]);

impl Gens {
    fn get(&self, i: usize) -> Option<i16> {
        self.0[i]
    }
    fn range(&self, i: usize) -> (u8, u8) {
        self.0[i].map_or((0, 127), |v| ((v as u16 & 0xFF) as u8, ((v as u16) >> 8) as u8))
    }
}

fn sf2(b: &[u8]) -> Result<Bank> {
    if b.get(..4) != Some(b"RIFF") || b.get(8..12) != Some(b"sfbk") {
        bail!("not a SoundFont");
    }
    let mut lists: HashMap<[u8; 4], &[u8]> = HashMap::new();
    for (id, c) in chunks(&b[12..]) {
        if &id == b"LIST" && c.len() >= 4 {
            for (id, c) in chunks(&c[4..]) {
                lists.entry(id).or_insert(c);
            }
        }
    }
    let part = |id: &[u8; 4]| lists.get(id).copied().unwrap_or(&[]);
    let smpl = part(b"smpl");
    let shdr = part(b"shdr");
    let used = AtomicU64::new(0);
    let mut whole: Option<Arc<Vec<i16>>> = None;
    // (where it starts in its data, its length, loop, key, cents)
    type Head = (usize, usize, (usize, usize), u8, i8);
    let mut heads: Vec<Head> = Vec::new();
    let mut packed: Vec<(usize, &[u8])> = Vec::new();
    let mut samples: Vec<Sample> = Vec::new();
    for (i, h) in shdr.chunks_exact(46).enumerate().take((shdr.len() / 46).saturating_sub(1)) {
        let v = |k: usize| u32_at(h, 20 + k * 4) as usize;
        let (from, to, l0, l1) = (v(0), v(1), v(2), v(3));
        let kind = u16_at(h, 44);
        let rate = (v(4) as f32).clamp(400.0, 400_000.0);
        let key = if h[40] < 128 { h[40] } else { 60 };
        if kind & 0x10 != 0 {
            // packed: places are bytes, the loop is counted from the sample's start
            packed.push((i, smpl.get(from..to.min(smpl.len())).unwrap_or(&[])));
            heads.push((0, usize::MAX, (l0, l1), key, h[41] as i8));
            samples.push(Sample { pcm: Pcm::Own([Default::default(), Default::default()]), rate });
        } else {
            let w = whole.get_or_insert_with(|| Arc::new(smpl.chunks_exact(2).map(|x| i16::from_le_bytes([x[0], x[1]])).collect()));
            heads.push((from, to.min(w.len()), (l0, l1), key, h[41] as i8));
            // (ROM samples aren't in the file)
            let pcm = if kind & 0x8000 != 0 { Pcm::Own([Default::default(), Default::default()]) } else { Pcm::Whole(w.clone()) };
            samples.push(Sample { pcm, rate });
        }
    }
    let got = together(packed.len(), |k| {
        let mut budget = Budget::new(&used, MAX_SOUND);
        let a = crate::audio::decode_bytes(packed[k].1.to_vec(), "ogg", Some(&mut budget)).ok()?;
        budget.keep(u64::MAX);
        Some(own(a.channels).0)
    });
    for ((i, _), g) in packed.iter().zip(got) {
        if let Some(p) = g {
            samples[*i].pcm = p;
        }
    }

    let (inst, ibag, igen) = (part(b"inst"), part(b"ibag"), part(b"igen"));
    let (phdr, pbag, pgen) = (part(b"phdr"), part(b"pbag"), part(b"pgen"));
    // the zones of a program or an instrument, the one for all of them first
    let (read, work) = (std::cell::Cell::new(0usize), std::cell::Cell::new(0usize));
    let spend = |n: usize| {
        work.set(work.get().saturating_add(n));
        if work.get() > MAX_WORK { Err(anyhow!("the file's zones are damaged")) } else { Ok(()) }
    };
    let bags = |bag: &[u8], gens: &[u8], from: usize, to: usize, end: usize| -> Result<Vec<Gens>> {
        let mut all = Gens([None; 60]);
        let mut out = Vec::new();
        for z in from..to.min(bag.len() / 4).min(from.saturating_add(4096)) {
            let (a, b) = (u16_at(bag, z * 4) as usize, u16_at(bag, z * 4 + 4) as usize);
            read.set(read.get() + 1);
            if read.get() > MAX_ZONES {
                bail!("too many zones");
            }
            spend(b.min(gens.len() / 4).saturating_sub(a))?;
            let mut g = all.clone();
            let mut done = false;
            for k in a..b.min(gens.len() / 4) {
                let (id, v) = (u16_at(gens, k * 4) as usize, u16_at(gens, k * 4 + 2) as i16);
                if id < 60 {
                    g.0[id] = Some(v);
                }
                if id == end {
                    done = true;
                    break;
                }
            }
            if done {
                out.push(g);
            } else if z == from {
                all = g;
            }
        }
        Ok(out)
    };
    let mut made: HashMap<usize, Arc<Vec<Gens>>> = HashMap::new();
    let mut programs = Vec::new();
    let mut count = 0;
    for p in 0..(phdr.len() / 38).saturating_sub(1).min(MAX_PROGRAMS) {
        let h = &phdr[p * 38..];
        let (from, to) = (u16_at(h, 24) as usize, u16_at(h, 38 + 24) as usize);
        let mut zones = Vec::new();
        for pg in bags(pbag, pgen, from, to, 41)? {
            let i = pg.get(41).unwrap_or(0) as u16 as usize;
            let list = match made.get(&i) {
                Some(l) => l.clone(),
                None => {
                    let (a, b) = (u16_at(inst, i * 22 + 20) as usize, u16_at(inst, i * 22 + 42) as usize);
                    let l = Arc::new(if (i + 2) * 22 <= inst.len() { bags(ibag, igen, a, b, 53)? } else { Vec::new() });
                    made.insert(i, l.clone());
                    l
                }
            };
            spend(list.len())?;
            for ig in list.iter() {
                let Some(head) = heads.get(ig.get(53).unwrap_or(-1) as u16 as usize) else { continue };
                if let Some(z) = zone(&pg, ig, head) {
                    count += 1;
                    if count > MAX_ZONES {
                        bail!("too many zones");
                    }
                    zones.push(z);
                }
            }
        }
        programs.push(Program { name: text(&h[..20]), number: u16_at(h, 20), bank: u16_at(h, 22), zones, switch: None });
    }
    Ok(Bank { name: text(part(b"INAM")), samples, programs, missing: Vec::new() })
}

/// An instrument's zone, moved by the program's.
fn zone(p: &Gens, i: &Gens, head: &(usize, usize, (usize, usize), u8, i8)) -> Option<Zone> {
    let meet = |g: usize| {
        let (a, b) = (p.range(g), i.range(g));
        let r = (a.0.max(b.0), a.1.min(b.1));
        (r.0 <= r.1).then_some(r)
    };
    let (key, vel) = (meet(43)?, meet(44)?);
    let sum = |g: usize, usual: i16| i.get(g).unwrap_or(usual) as f32 + p.get(g).unwrap_or(0) as f32;
    let secs = |g: usize| {
        let v = sum(g, -12000);
        if v <= -11_950.0 { 0.0 } else { (v / 1200.0).exp2() }
    };
    let hz = |cents: f32| 8.176 * (cents / 1200.0).exp2();
    let place = |fine: usize, coarse: usize| i.get(fine).unwrap_or(0) as i64 + 32768 * i.get(coarse).unwrap_or(0) as i64;
    let moved = |v: usize, by: i64| if v == usize::MAX { v } else { (v as i64).saturating_add(by).max(0) as usize };
    let mode = match i.get(54).unwrap_or(0) & 3 {
        1 => Mode::Loop,
        3 => Mode::Held,
        _ => Mode::Through,
    };
    let cutoff = sum(8, 13500);
    Some(Zone {
        sample: i.get(53)? as u16 as usize,
        key,
        vel,
        root: i.get(58).filter(|k| (0..128).contains(k)).unwrap_or(head.3 as i16) as f32,
        track: sum(56, 100) / 100.0,
        tune: sum(51, 0) + (sum(52, 0) + head.4 as f32) / 100.0,
        from: moved(head.0, place(0, 4)),
        to: moved(head.1, place(1, 12)),
        looped: (moved(head.2 .0, place(2, 45)), moved(head.2 .1, place(3, 50))),
        mode,
        pan: (sum(17, 0) / 500.0).clamp(-1.0, 1.0),
        // (as the hardware these files were made for does it: 0.4 of what is written)
        gain: -sum(48, 0).max(0.0) * 0.04,
        amp: Env { delay: secs(33), attack: secs(34), hold: secs(35), decay: secs(36), sustain: sum(37, 0).max(0.0) / 10.0, release: secs(38) },
        quicker: (sum(39, 0) / 1200.0, sum(40, 0) / 1200.0),
        env: Env { delay: secs(25), attack: secs(26), hold: secs(27), decay: secs(28), sustain: 1.0 - (sum(29, 0) / 1000.0).clamp(0.0, 1.0), release: secs(30) },
        env_to: (sum(7, 0) / 100.0, sum(11, 0) / 100.0),
        lfo: [
            Lfo { delay: secs(21), hz: hz(sum(22, 0)), pitch: sum(5, 0) / 100.0, filter: sum(10, 0) / 100.0, volume: sum(13, 0) / 10.0 },
            Lfo { delay: secs(23), hz: hz(sum(24, 0)), pitch: sum(6, 0) / 100.0, filter: 0.0, volume: 0.0 },
        ],
        cutoff: (cutoff < 13_450.0).then(|| hz(cutoff)),
        resonance: sum(9, 0).max(0.0) / 10.0,
        group: i.get(57).unwrap_or(0) as u16 as u32,
        ends: i.get(57).unwrap_or(0) as u16 as u32,
        ..Default::default()
    })
}

/// `n` jobs on all cores, in order.
fn together<T: Send>(n: usize, f: impl Fn(usize) -> T + Sync) -> Vec<T> {
    let next = AtomicUsize::new(0);
    let out: Vec<Mutex<Option<T>>> = (0..n).map(|_| Mutex::new(None)).collect();
    std::thread::scope(|s| {
        for _ in 0..std::thread::available_parallelism().map_or(4, |n| n.get()).min(n) {
            s.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(o) = out.get(i) else { break };
                *o.lock() = Some(f(i));
            });
        }
    });
    out.into_iter().filter_map(|o| o.into_inner()).collect()
}

/// Decoded channels as a sample's; and its length.
fn own(ch: Vec<Vec<f32>>) -> (Pcm, usize) {
    let mut it = ch.into_iter().map(Arc::new);
    let l = it.next().unwrap_or_default();
    let r = it.next().unwrap_or_else(|| l.clone());
    let n = l.len().min(r.len());
    (Pcm::Own([l, r]), n)
}

// ------------------------------------------------------------------------------ SFZ

mod sfz {
    use super::*;

    const MAX_TEXT: usize = 32 << 20;
    const MAX_LINE: usize = 100_000;
    const MAX_INCLUDES: usize = 10_000;

    /// What was read so far, over all files that include each other.
    #[derive(Default)]
    struct Spent {
        files: usize,
        bytes: usize,
        /// The files that were included.
        paths: Vec<PathBuf>,
    }

    type Ops = HashMap<String, String>;

    /// The text with what it includes, its comments gone and its definitions put in.
    fn whole(path: &Path, folder: &Path, deep: usize, defs: &mut Vec<(String, String)>, spent: &mut Spent, out: &mut String) -> Result<()> {
        if deep > 16 {
            bail!("files that include each other");
        }
        spent.files += 1;
        if spent.files > MAX_INCLUDES {
            bail!("the instrument includes too much");
        }
        let b = crate::video::media::read_local(path, (MAX_TEXT - spent.bytes) as u64)?;
        spent.bytes += b.len();
        let raw = String::from_utf8_lossy(&b).into_owned();
        // block comments
        let mut t = String::with_capacity(raw.len());
        let mut rest = raw.as_str();
        while let Some(i) = rest.find("/*") {
            t.push_str(&rest[..i]);
            rest = rest[i + 2..].split_once("*/").map_or("", |x| x.1);
            t.push(' ');
        }
        t.push_str(rest);
        for line in t.lines() {
            let line = line.split("//").next().unwrap_or("").trim();
            if let Some(d) = line.strip_prefix("#define") {
                let mut w = d.split_whitespace();
                if let (Some(k), Some(v)) = (w.next().filter(|k| k.starts_with('$') && k.len() > 1), w.next()) {
                    defs.retain(|d| d.0 != k);
                    defs.push((k.to_string(), v.to_string()));
                    // ($KEY before $K)
                    defs.sort_by_key(|d| std::cmp::Reverse(d.0.len()));
                    if defs.len() > 10_000 {
                        bail!("too many definitions");
                    }
                }
                continue;
            }
            let mut line = line.to_string();
            if line.contains('$') {
                for (k, v) in defs.iter() {
                    let n = line.matches(k.as_str()).count();
                    if n > 0 {
                        // (before it is made)
                        if line.len().saturating_add(n.saturating_mul(v.len())) > MAX_LINE {
                            bail!("a line grows without end");
                        }
                        line = line.replace(k.as_str(), v);
                    }
                }
            }
            if let Some(f) = line.strip_prefix("#include") {
                let f = f.trim().trim_matches('"').replace('\\', "/");
                if let Some(f) = find(folder, &f) {
                    spent.paths.push(f.clone());
                    whole(&f, folder, deep + 1, defs, spent, out)?;
                }
                continue;
            }
            out.push_str(&line);
            out.push('\n');
            if out.len() > MAX_TEXT {
                bail!("the instrument is too long");
            }
        }
        Ok(())
    }

    /// A file by its name in the text: below `folder` or beside it, big and small letters alike.
    fn find(folder: &Path, name: &str) -> Option<PathBuf> {
        let rel = Path::new(name);
        if rel.is_absolute() || name.starts_with('/') || name.get(1..2) == Some(":") {
            return None;
        }
        let direct = folder.join(rel);
        if crate::platform::is_project_file(&direct) {
            return Some(direct);
        }
        let mut at = folder.to_path_buf();
        for part in name.split('/').filter(|p| !p.is_empty() && *p != ".") {
            if part == ".." {
                at.pop();
                continue;
            }
            let next = at.join(part);
            at = if crate::platform::stat(&next).is_ok() { next } else { std::fs::read_dir(&at).ok()?.flatten().find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(part))?.path() };
        }
        crate::platform::is_project_file(&at).then_some(at)
    }

    /// The parts of a line: headers and `opcode=value` (a value may have spaces in it).
    pub fn parts(line: &str) -> Vec<(String, Option<String>)> {
        let mut out = Vec::new();
        let mut rest = line.trim();
        while !rest.is_empty() {
            if let Some(r) = rest.strip_prefix('<') {
                let Some((h, r)) = r.split_once('>') else { break };
                out.push((h.trim().to_lowercase(), None));
                rest = r.trim_start();
                continue;
            }
            let Some((k, v)) = rest.split_once('=') else { break };
            let key = k.split_whitespace().last().unwrap_or("").to_lowercase();
            // up to the next opcode or header
            let mut end = v.len();
            if let Some(i) = v.find('<') {
                end = i;
            }
            if let Some(i) = v[..end].find('=') {
                end = v[..i].rfind(char::is_whitespace).unwrap_or(i);
            }
            out.push((key, Some(v[..end].trim().to_string())));
            rest = v[end..].trim_start();
        }
        out
    }

    /// A key as a number or a name (c4 = 60).
    pub fn key(s: &str) -> Option<i32> {
        if let Ok(v) = s.trim().parse::<i32>() {
            return Some(v);
        }
        let s = s.trim().to_lowercase();
        let mut c = s.chars();
        let base = [9, 11, 0, 2, 4, 5, 7][(c.next()? as usize).checked_sub('a' as usize).filter(|i| *i < 7)?];
        let rest = c.as_str();
        let (up, rest) = match rest.chars().next()? {
            '#' => (1, &rest[1..]),
            'b' => (-1, &rest[1..]),
            _ => (0, rest),
        };
        Some((rest.parse::<i32>().ok()?.clamp(-10, 20) + 1) * 12 + base + up)
    }

    /// What a region plays: a file's name in the text, or `*wave`.
    fn sample_of(o: &Ops) -> Option<String> {
        let s = o.get("sample").filter(|s| s.as_str() != "*silence")?;
        Some(if s.starts_with('*') { s.clone() } else { format!("{}{s}", o.get("default_path").map_or("", |s| s)).replace('\\', "/") })
    }

    /// The files an instrument includes and plays, as far as they are there.
    pub fn files(path: &Path) -> Result<Vec<PathBuf>> {
        let folder = path.parent().context("no folder")?;
        let mut spent = Spent::default();
        let list = regions(path, folder, &mut spent)?;
        let names: std::collections::BTreeSet<String> = list.iter().filter_map(sample_of).filter(|n| !n.starts_with('*')).collect();
        let mut out = spent.paths;
        out.extend(names.iter().filter_map(|n| find(folder, n)));
        Ok(out)
    }

    /// The regions, each with all that is said about it.
    fn regions(path: &Path, folder: &Path, spent: &mut Spent) -> Result<Vec<Ops>> {
        let mut t = String::new();
        whole(path, folder, 0, &mut Vec::new(), spent, &mut t)?;
        let (mut control, mut global, mut master, mut group, mut region) = (Ops::new(), Ops::new(), Ops::new(), Ops::new(), Ops::new());
        let mut at = String::new();
        let mut list: Vec<Ops> = Vec::new();
        let mut size = 0;
        let mut close = |at: &str, control: &Ops, over: [&Ops; 3], region: &mut Ops| -> Result<()> {
            if at == "region" {
                let mut all = control.clone();
                over.into_iter().for_each(|o| all.extend(o.iter().map(|(k, v)| (k.clone(), v.clone()))));
                all.extend(region.drain());
                size += all.len();
                if list.len() >= MAX_ZONES || size > 4_000_000 {
                    bail!("too many regions");
                }
                list.push(all);
            }
            Ok(())
        };
        for line in t.lines() {
            for (k, v) in parts(line) {
                let Some(v) = v else {
                    close(&at, &control, [&global, &master, &group], &mut region)?;
                    match k.as_str() {
                        "global" => (global, master, group) = Default::default(),
                        "master" => (master, group) = Default::default(),
                        "group" => group = Default::default(),
                        _ => {}
                    }
                    region.clear();
                    at = k;
                    continue;
                };
                match at.as_str() {
                    "control" => control.insert(k, v),
                    "global" => global.insert(k, v),
                    "master" => master.insert(k, v),
                    "group" => group.insert(k, v),
                    "region" => region.insert(k, v),
                    _ => None,
                };
            }
        }
        close(&at, &control, [&global, &master, &group], &mut region)?;
        Ok(list)
    }

    pub fn read(path: &Path) -> Result<Bank> {
        let folder = path.parent().context("no folder")?;
        let list = regions(path, folder, &mut Spent::default())?;
        // each file once
        let mut names: Vec<String> = Vec::new();
        let mut index: HashMap<String, usize> = HashMap::new();
        let mut zones: Vec<Zone> = Vec::new();
        let mut switch = None;
        for o in &list {
            let Some(name) = sample_of(o) else { continue };
            let i = *index.entry(name.clone()).or_insert_with(|| {
                names.push(name);
                names.len() - 1
            });
            if let Some(z) = zone(o, i) {
                zones.push(z);
            }
            if switch.is_none() {
                switch = o.get("sw_default").and_then(|s| key(s)).filter(|k| (0..128).contains(k)).map(|k| k as u8);
            }
        }
        let used = AtomicU64::new(0);
        let got = together(names.len(), |i| -> Result<(Sample, usize, Option<(usize, usize)>)> {
            let n = &names[i];
            if let Some(w) = n.strip_prefix('*') {
                return tone(w).ok_or_else(|| anyhow!("no such wave"));
            }
            let f = find(folder, n).ok_or_else(|| anyhow!("not found"))?;
            let f = crate::video::media::local_file(&f, MAX_FILE)?;
            if crate::video::is_video(&f) {
                bail!("not a sound");
            }
            let mut budget = Budget::new(&used, MAX_SOUND);
            let (a, m) = crate::audio::load_file_within(&f, Some(&mut budget))?;
            budget.keep(u64::MAX);
            let rate = a.sample_rate as f32;
            let (pcm, len) = own(a.channels);
            Ok((Sample { pcm, rate }, len, m.loop_points))
        });
        let mut samples = Vec::new();
        let mut missing = Vec::new();
        let mut info = Vec::new();
        for (r, n) in got.into_iter().zip(&names) {
            match r {
                Ok((s, len, l)) => {
                    samples.push(s);
                    info.push((len, l));
                }
                Err(_) => {
                    missing.push(n.clone());
                    samples.push(Sample { pcm: Pcm::Own([Default::default(), Default::default()]), rate: 48_000.0 });
                    info.push((0, None));
                }
            }
        }
        // a loop inside the file counts unless the text says otherwise
        for z in &mut zones {
            let (len, l) = info[z.sample];
            if let (Some(l), (0, 0)) = (l, z.looped) {
                z.looped = l;
            } else if z.looped.1 == 0 {
                z.looped.1 = len;
            }
            if z.mode == Mode::Through && z.looped.1 > 0 && l.is_some() && !z.on_release {
                z.mode = Mode::Loop;
            }
            if z.mode == Mode::Shot {
                z.looped = (0, 0);
            }
        }
        for z in &mut zones {
            // ("no_loop" was only a mark)
            if z.looped.0 == usize::MAX {
                (z.looped, z.mode) = ((0, 0), Mode::Through);
            }
        }
        let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        Ok(Bank { name: name.clone(), samples, programs: vec![Program { name, bank: 0, number: 0, zones, switch }], missing })
    }

    fn zone(o: &Ops, sample: usize) -> Option<Zone> {
        let num = |k: &str| o.get(k).and_then(|v| v.trim().parse::<f32>().ok()).filter(|v| v.is_finite());
        let or = |k: &str, d: f32| num(k).unwrap_or(d);
        let shift = or("note_offset", 0.0) as i32 + 12 * or("octave_offset", 0.0) as i32;
        let k = |n: &str| o.get(n).and_then(|v| key(v)).map(|v| v.saturating_add(shift));
        let one = k("key");
        // (-1: never by its key, only when another is let go)
        let (lo, hi) = (k("lokey").or(one).unwrap_or(0), k("hikey").or(one).unwrap_or(127));
        if hi < 0 || lo > 127 || hi < lo {
            return None;
        }
        let env = |p: &str, top: f32, sustain: f32| Env {
            delay: or(&format!("{p}_delay"), 0.0),
            attack: or(&format!("{p}_attack"), 0.0),
            hold: or(&format!("{p}_hold"), 0.0),
            decay: or(&format!("{p}_decay"), 0.0),
            sustain: if top > 1.0 { -20.0 * (sustain / 100.0).max(1e-7).log10() } else { sustain / 100.0 },
            release: or(&format!("{p}_release"), 0.001),
        };
        // one envelope moves both here: the filter's if it has one
        let f = if o.contains_key("fileg_depth") { "fileg" } else { "pitcheg" };
        let lfo = |p: &str, pitch: f32, filter: f32, volume: f32| Lfo { delay: or(&format!("{p}_delay"), 0.0), hz: or(&format!("{p}_freq"), 0.0), pitch, filter, volume };
        let (la, lp, lf) = (or("amplfo_depth", 0.0), or("pitchlfo_depth", 0.0) / 100.0, or("fillfo_depth", 0.0) / 100.0);
        let first = if la != 0.0 { lfo("amplfo", 0.0, 0.0, la) } else { lfo("fillfo", 0.0, lf, 0.0) };
        let (mode, no_loop) = match o.get("loop_mode").or(o.get("loopmode")).map(|s| s.as_str()) {
            Some("loop_continuous") => (Mode::Loop, false),
            Some("loop_sustain") => (Mode::Held, false),
            Some("one_shot") => (Mode::Shot, false),
            Some("no_loop") => (Mode::Through, true),
            _ => (Mode::Through, false),
        };
        let place = |a: &str, b: &str| num(a).or(num(b)).map(|v| v.max(0.0) as usize);
        let looped = if no_loop { (usize::MAX, 0) } else { (place("loop_start", "loopstart").unwrap_or(0), place("loop_end", "loopend").map_or(0, |v| v + 1)) };
        let low = o.get("fil_type").is_none_or(|t| t.starts_with("lpf"));
        let sw = |n: &str| k(n).filter(|v| (0..128).contains(v)).map(|v| v as u8);
        Some(Zone {
            sample,
            key: (lo.clamp(0, 127) as u8, hi.clamp(0, 127) as u8),
            vel: (or("lovel", 0.0).clamp(0.0, 127.0) as u8, or("hivel", 127.0).clamp(0.0, 127.0) as u8),
            root: k("pitch_keycenter").or(one).unwrap_or(60) as f32,
            track: or("pitch_keytrack", 100.0) / 100.0,
            tune: or("transpose", 0.0) + or("tune", or("pitch", 0.0)) / 100.0,
            from: or("offset", 0.0).max(0.0) as usize,
            to: num("end").map_or(usize::MAX, |v| v.max(0.0) as usize + 1),
            looped,
            mode,
            pan: or("pan", 0.0) / 100.0,
            gain: or("volume", 0.0) + or("group_volume", 0.0) + or("master_volume", 0.0) + or("global_volume", 0.0) + 20.0 * (or("amplitude", 100.0) / 100.0).max(1e-7).log10(),
            amp: env("ampeg", 100.0, or("ampeg_sustain", 100.0)),
            env: env(f, 1.0, or(&format!("{f}_sustain"), 100.0)),
            env_to: (or("pitcheg_depth", 0.0) / 100.0, or("fileg_depth", 0.0) / 100.0),
            lfo: [first, lfo("pitchlfo", lp, 0.0, 0.0)],
            cutoff: num("cutoff").filter(|_| low),
            resonance: or("resonance", 0.0),
            vel_track: or("amp_veltrack", 100.0) / 100.0,
            group: or("group", 0.0).max(0.0) as u32,
            ends: or("off_by", or("offby", 0.0)).max(0.0) as u32,
            on_release: o.get("trigger").is_some_and(|t| t.starts_with("release")),
            turn: (or("seq_position", 1.0).max(1.0) as u32, or("seq_length", 1.0).max(1.0) as u32),
            dice: (or("lorand", 0.0), or("hirand", 1.0)),
            switch: sw("sw_last").map(|l| (sw("sw_lokey").unwrap_or(l), sw("sw_hikey").unwrap_or(l), l)),
            ..Default::default()
        })
    }

    /// The waves every SFZ player has: middle C, looped.
    fn tone(w: &str) -> Option<(Sample, usize, Option<(usize, usize)>)> {
        let n = 256;
        let wave: Vec<f32> = (0..if w == "noise" { 65_536 } else { n })
            .scan(1u32, |s, i| {
                *s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let t = i as f32 / n as f32;
                Some(match w {
                    "sine" => (t * std::f32::consts::TAU).sin(),
                    "saw" => 1.0 - 2.0 * t,
                    "square" => if t < 0.5 { 1.0 } else { -1.0 },
                    "triangle" | "tri" => 1.0 - 4.0 * ((t + 0.25).fract() - 0.5).abs(),
                    "noise" => (*s >> 8) as f32 / 8_388_608.0 - 1.0,
                    _ => f32::NAN,
                })
            })
            .collect();
        let len = wave.len();
        (!wave[0].is_nan()).then(|| (Sample { pcm: own(vec![wave]).0, rate: 261.6256 * n as f32 }, len, Some((0, len))))
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    fn chunk(id: &[u8; 4], b: &[u8]) -> Vec<u8> {
        let mut v = id.to_vec();
        v.extend((b.len() as u32).to_le_bytes());
        v.extend(b);
        if b.len() % 2 == 1 {
            v.push(0);
        }
        v
    }
    fn named(n: &str, rest: &[u8]) -> Vec<u8> {
        let mut v = n.as_bytes().to_vec();
        v.resize(20, 0);
        v.extend(rest);
        v
    }
    fn words(w: &[i32]) -> Vec<u8> {
        w.iter().flat_map(|v| (*v as u16).to_le_bytes()).collect()
    }

    /// A SoundFont with one looped sine of `rate / 100` Hz at key 69, played by program 5
    /// ("Tone", an octave of keys at half the level) and 6 ("Low").
    pub fn small(rate: u32) -> Vec<u8> {
        // for all its zones: 12 semitones up; keys 60..=71, the instrument; then the other
        font(rate, 3, &words(&[0, 0, 1, 0, 3, 0, 5, 0]), &words(&[51, 12, 43, 60 | 71 << 8, 41, 0, 51, -12, 41, 0, 0, 0]))
    }
    /// The same with other zones for its programs, `bags` of them.
    fn font(rate: u32, bags: i32, pbag: &[u8], pgen: &[u8]) -> Vec<u8> {
        let wave: Vec<u8> = (0..1000).flat_map(|i| (((i as f32 / 100.0 * std::f32::consts::TAU).sin() * 16_384.0) as i16).to_le_bytes()).chain([0; 92]).collect();
        let list = |k: &[u8; 4], c: Vec<Vec<u8>>| chunk(b"LIST", &[k.to_vec(), c.concat()].concat());
        let head = |n: &str, v: [u32; 5], key: u8, cents: i8, kind: u16| named(n, &[v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>(), vec![key, cents as u8, 0, 0], kind.to_le_bytes().to_vec()].concat());
        let prog = |n: &str, number: i32, bag: i32| named(n, &[words(&[number, 0, bag]), vec![0; 12]].concat());
        let pdta = vec![
            chunk(b"phdr", &[prog("Tone", 5, 0), prog("Low", 6, 2), prog("EOP", 0, bags)].concat()),
            chunk(b"pbag", pbag),
            chunk(b"pmod", &[0; 10]),
            chunk(b"pgen", pgen),
            chunk(b"inst", &[named("Sine", &words(&[0])), named("EOI", &words(&[1]))].concat()),
            chunk(b"ibag", &words(&[0, 0, 5, 0])),
            chunk(b"imod", &[0; 10]),
            // 150 of attenuation = 6 dB, looped, the pan, an octave down, the sample
            chunk(b"igen", &words(&[48, 150, 54, 1, 17, -500, 51, -12, 53, 0, 0, 0])),
            chunk(b"shdr", &[head("wave", [0, 1000, 100, 900, rate], 69, 0, 1), head("EOS", [0; 5], 0, 0, 0)].concat()),
        ];
        let body = [b"sfbk".to_vec(), list(b"INFO", vec![chunk(b"INAM", b"Little one\0")]), list(b"sdta", vec![chunk(b"smpl", &wave)]), list(b"pdta", pdta)].concat();
        chunk(b"RIFF", &body)
    }

    #[test]
    fn a_soundfont_is_read() {
        let b = sf2(&small(44_000)).unwrap();
        assert_eq!((b.name.as_str(), b.samples.len(), b.programs.len()), ("Little one", 1, 2));
        let p = &b.programs[0];
        assert_eq!((p.name.as_str(), p.number, p.zones.len(), b.programs[1].zones.len()), ("Tone", 5, 1, 1));
        let z = &p.zones[0];
        assert!(z.key == (60, 71) && z.root == 69.0 && z.tune == 0.0 && z.looped == (100, 900) && z.mode == Mode::Loop && z.pan == -1.0 && (z.gain + 6.0).abs() < 1e-3, "{z:?}");
        assert_eq!((b.programs[1].zones[0].tune, b.programs[1].zones[0].key), (-24.0, (0, 127)));
    }

    /// Zones that all read the same long stretch of settings.
    #[test]
    fn overlapping_zones_are_refused() {
        let pbag: Vec<i32> = (0..4002).flat_map(|z| [if z % 2 == 0 { 0 } else { 40_000 }, 0]).collect();
        let e = sf2(&font(44_100, 4001, &words(&pbag), &vec![0; 160_004])).err().map(|e| format!("{e:#}")).unwrap_or_default();
        assert!(e.contains("damaged"), "{e}");
    }

    /// Damaged files are errors or leave something out: never a panic.
    #[test]
    fn damaged_soundfonts() {
        let good = small(44_100);
        for n in (0..good.len()).step_by(7) {
            let _ = sf2(&good[..n]);
        }
        let mut s = 12345u32;
        for _ in 0..3000 {
            let mut b = good.clone();
            for _ in 0..6 {
                s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                // (what comes after the wave: that is where the numbers are)
                let at = if s & 0x100 == 0 { (s >> 9) as usize % 60 } else { 2100 + (s >> 9) as usize % (b.len() - 2100) };
                b[at] = (s >> 24) as u8;
            }
            if let Ok(mut b) = sf2(&b) {
                let lens: Vec<usize> = b.samples.iter().map(|s| s.len()).collect();
                for z in b.programs.iter_mut().flat_map(|p| &mut p.zones) {
                    if lens.get(z.sample).is_some_and(|n| tidy(z, *n)) {
                        assert!(z.to <= lens[z.sample] && z.from < z.to && z.looped.1 <= z.to);
                    }
                }
            }
        }
    }

    #[test]
    fn sfz_instruments() {
        assert_eq!(sfz::parts("<region> sample=My Kick 01.wav key=c4 <group>lovel=3").iter().map(|p| (p.0.as_str(), p.1.as_deref())).collect::<Vec<_>>(), [
            ("region", None),
            ("sample", Some("My Kick 01.wav")),
            ("key", Some("c4")),
            ("group", None),
            ("lovel", Some("3"))
        ]);
        assert_eq!((sfz::key("c4"), sfz::key("F#3"), sfz::key("bb-1"), sfz::key("x"), sfz::key("")), (Some(60), Some(54), Some(10), None, None));
        let dir = std::env::temp_dir().join(format!("karvus-sfz-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Samples")).unwrap();
        let wav = crate::audio::AudioBuf { channels: vec![vec![0.5; 4800]], sample_rate: 48_000 };
        crate::audio::save_wav(&dir.join("Samples").join("A b.wav"), &wav, crate::audio::WavFormat::Float32, &Default::default()).unwrap();
        std::fs::write(dir.join("more.sfz"), "<region> sample=*sine key=$K // another\n#include \"more.sfz\"\n").unwrap();
        std::fs::write(dir.join("i.sfz"), "/* a\nremark */ <control> default_path=samples\\\n#define $K 40\n<global> ampeg_release=0.5\n<group> volume=-6 lokey=50 hikey=60\n<region> sample=a B.WAV pitch_keycenter=55 loop_mode=loop_continuous loop_start=10 loop_end=99\n<region> sample=gone.wav\n<region> sample=/etc/passwd\n<group>\n<region> sample=*saw key=$K ampeg_sustain=50 seq_length=2 seq_position=2\n").unwrap();
        let b = read(&dir.join("i.sfz")).unwrap();
        let mut f: Vec<_> = files(&dir.join("i.sfz")).iter().map(|p| p.file_name().unwrap().to_string_lossy().to_lowercase()).collect();
        f.sort();
        assert_eq!(f, ["a b.wav", "i.sfz"], "never what is outside or not there");
        let z = &b.programs[0].zones;
        assert!(z.len() == 2 && b.missing.len() == 2, "{z:?} {:?}", b.missing);
        assert!(z[0].key == (50, 60) && z[0].root == 55.0 && z[0].gain == -6.0 && z[0].looped == (10, 100) && z[0].mode == Mode::Loop && z[0].amp.release == 0.5);
        assert!(z[1].key == (40, 40) && z[1].gain == 0.0 && z[1].mode == Mode::Loop && (z[1].amp.sustain - 6.02).abs() < 0.01 && z[1].turn == (2, 2));
        std::fs::write(dir.join("i.sfz"), "#include \"more.sfz\"").unwrap();
        assert!(read(&dir.join("i.sfz")).is_err(), "round and round");
        // files that include the next one many times, and a line that would grow to gigabytes
        for i in 0..12 {
            std::fs::write(dir.join(format!("n{i}.sfz")), format!("#include \"n{}.sfz\"\n", i + 1).repeat(10)).unwrap();
        }
        std::fs::write(dir.join("n12.sfz"), "").unwrap();
        let e = read(&dir.join("n0.sfz")).err().map(|e| format!("{e:#}")).unwrap_or_default();
        assert!(e.contains("includes too much"), "{e}");
        std::fs::write(dir.join("i.sfz"), format!("#define $A {}\n{}\n", "x".repeat(90_000), "$A".repeat(40_000))).unwrap();
        let e = read(&dir.join("i.sfz")).err().map(|e| format!("{e:#}")).unwrap_or_default();
        assert!(e.contains("grows without end"), "{e}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
