//! FL Studio project (.flp) reader. The event layout follows DawVert's FLP parser
//! (objects/file_proj/proj_flp.py and _flp/*.py, by SatyrDiamond, GPL-3.0-or-later).
//!
//! An .flp is an IFF-like file: an `FLhd` chunk (channel count, PPQ) and an `FLdt` chunk of
//! events. Event ids 0..63 carry a byte, 64..127 a u16, 128..191 a u32, 192 and up a
//! varint-length blob (text or binary).

use anyhow::{anyhow, Result};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default)]
pub struct Wrapper {
    /// 4: instrument, 0: effect (VST wrapper's plugin type)
    pub kind: Option<u32>,
    pub name: String,
    pub file: String,
    pub vendor: String,
    pub clap_id: String,
    /// A VST2 chunk (effSetChunk data), when the wrapper saved one.
    pub vst2_chunk: Option<Vec<u8>>,
}

#[derive(Clone, Debug)]
pub struct Channel {
    /// 0 sampler, 1 / 2 plugin, 3 layer, 4 audio clip, 5 automation clip
    pub kind: u32,
    pub name: String,
    /// FL's internal plugin name ("Fruity Wrapper" for VST / CLAP plugins).
    pub plugin: String,
    pub wrapper: Option<Wrapper>,
    pub enabled: bool,
    pub color: Option<u32>,
    pub sample: Option<String>,
    /// The key that plays the sample unpitched (60 = C5).
    pub middle_note: i32,
    /// -1..1
    pub pan: f64,
    /// 0..1, FL's default is 0.78125
    pub volume: f64,
    /// Channel pitch knob, cents.
    pub pitch_cents: f64,
    /// Time-stretch pitch, cents.
    pub stretch_pitch_cents: f64,
    pub stretch_time: u32,
    /// Sample region (0..1 of the sample).
    pub start: f64,
    pub length: f64,
    pub reverse: bool,
    pub looped: bool,
    pub ping_pong: bool,
    pub layer_children: Vec<u32>,
    pub mixer_track: u32,
    /// A native plugin's saved state (event 213), for the FL engines.
    pub plugin_data: Option<Vec<u8>>,
    /// The channel's articulator records (event 218: pan, volume, cutoff, resonance, pitch;
    /// up to 68 bytes each), which FL's own generators read.
    pub envelopes: Vec<Vec<u8>>,
    /// Filter Mod X, Mod Y and type from the levels event (219), when present.
    pub filter: Option<(i32, i32, i32)>,
}

impl Default for Channel {
    fn default() -> Self {
        Self {
            kind: 0,
            name: String::new(),
            plugin: String::new(),
            wrapper: None,
            enabled: true,
            color: None,
            sample: None,
            middle_note: 60,
            pan: 0.0,
            volume: 0.78125,
            pitch_cents: 0.0,
            stretch_pitch_cents: 0.0,
            stretch_time: 0,
            start: 0.0,
            length: 1.0,
            reverse: false,
            looped: false,
            ping_pong: false,
            layer_children: Vec::new(),
            mixer_track: 0,
            plugin_data: None,
            envelopes: Vec::new(),
            filter: None,
        }
    }
}

/// An effect in a mixer insert's slot.
#[derive(Clone, Debug, Default)]
pub struct Slot {
    /// 0..9, FL's slot place.
    pub index: u32,
    /// FL's internal plugin name ("Fruity Wrapper" for VST / CLAP plugins).
    pub plugin: String,
    /// The name the user gave the slot (else empty).
    pub name: String,
    pub state: Vec<u8>,
    pub wrapper: Option<Wrapper>,
    pub enabled: bool,
    /// Dry / wet, 0..1.
    pub mix: f64,
}

/// A mixer insert (0 = Master).
#[derive(Clone, Debug)]
pub struct Insert {
    pub name: String,
    pub slots: Vec<Slot>,
    /// Inserts it sends to (0 = Master). Without a routes event, only the Master.
    pub routes: Option<Vec<u32>>,
    /// Route levels by destination, as fader positions (0..1, 0.8 = 0 dB).
    pub route_levels: BTreeMap<u32, f64>,
    /// Fader position 0..1 (0.8 = 0 dB, the default).
    pub volume: f64,
    /// -1..1
    pub pan: f64,
}

impl Default for Insert {
    fn default() -> Self {
        Self { name: String::new(), slots: Vec::new(), routes: None, route_levels: BTreeMap::new(), volume: 0.8, pan: 0.0 }
    }
}

/// FL's fader curve: gain of a fader position 0..1 (0.8 = 0 dB, 1 = +5.6 dB).
pub fn fader_gain(pos: f64) -> f64 {
    (11f64.powf(pos.clamp(0.0, 1.0) * 1.25) - 1.0) / 10.0
}

/// FL's channel volume curve: gain of a channel volume 0..1 (the default 0.78 is -5.2 dB).
pub fn channel_gain(vol: f64) -> f64 {
    (11f64.powf(vol.clamp(0.0, 1.0)) - 1.0) / 10.0
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Note {
    /// Ticks (at the project's PPQ).
    pub pos: u32,
    pub dur: u32,
    /// Channel index.
    pub rack: u16,
    /// 60 = C5 (FL naming)
    pub key: u16,
    /// 0..128 (100 default)
    pub velocity: u8,
    pub slide: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Pattern {
    pub name: String,
    pub color: Option<u32>,
    pub notes: Vec<Note>,
}

#[derive(Clone, Copy, Debug)]
pub struct Item {
    /// Ticks.
    pub position: u32,
    pub length: u32,
    pub pattern_base: u16,
    pub item_index: u16,
    pub flags: u16,
    /// Pattern clips: start offset in ticks.
    pub start_offset: Option<u32>,
    /// Audio clips: FL's start offset (raw float / 125; DawVert reads it as beats × 4).
    pub audio_offset: f64,
}

impl Item {
    /// A pattern clip (else an audio / automation clip of channel `item_index`).
    pub fn pattern(&self) -> Option<u32> {
        (self.item_index > self.pattern_base).then(|| (self.item_index - self.pattern_base) as u32)
    }
    pub fn muted(&self) -> bool {
        self.flags & 0x1000 != 0
    }
}

#[derive(Clone, Debug, Default)]
pub struct Arrangement {
    pub name: String,
    pub items: Vec<Item>,
}

#[derive(Clone, Debug)]
pub struct Flp {
    pub version: String,
    pub ppq: u32,
    pub tempo: f64,
    pub numerator: u32,
    pub denominator: u32,
    pub title: String,
    pub data_path: String,
    pub channels: BTreeMap<u32, Channel>,
    pub patterns: BTreeMap<u32, Pattern>,
    pub arrangements: BTreeMap<u32, Arrangement>,
    pub mixer_inserts: usize,
    /// The mixer: index 0 is the Master, then inserts 1, 2…
    pub mixer: Vec<Insert>,
}

struct Reader<'a> {
    b: &'a [u8],
    p: usize,
}

impl<'a> Reader<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, p: 0 }
    }
    fn left(&self) -> usize {
        self.b.len().saturating_sub(self.p)
    }
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        let s = self.b.get(self.p..self.p + n)?;
        self.p += n;
        Some(s)
    }
    fn skip(&mut self, n: usize) {
        self.p = (self.p + n).min(self.b.len());
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|s| s[0])
    }
    fn u16(&mut self) -> Option<u16> {
        self.take(2).map(|s| u16::from_le_bytes([s[0], s[1]]))
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }
    fn i32(&mut self) -> Option<i32> {
        self.u32().map(|v| v as i32)
    }
    fn f64(&mut self) -> Option<f64> {
        self.take(8).map(|s| f64::from_le_bytes(s.try_into().unwrap()))
    }
    fn varint(&mut self) -> Option<usize> {
        let mut v = 0usize;
        for shift in (0..35).step_by(7) {
            let b = self.u8()?;
            v |= ((b & 0x7f) as usize) << shift;
            if b & 0x80 == 0 {
                return Some(v);
            }
        }
        None
    }
}

enum Value<'a> {
    Int(u32),
    Data(&'a [u8]),
}

fn text(utf16: bool, d: &[u8]) -> String {
    if d == [0, 0] || d == [0] || d.is_empty() {
        return String::new();
    }
    if utf16 && d.len() >= 2 {
        let w: Vec<u16> = d.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        String::from_utf16_lossy(&w).trim_end_matches('\0').to_string()
    } else {
        String::from_utf8_lossy(d).trim_end_matches('\0').to_string()
    }
}

/// The VST / CLAP plugin inside an FL "Fruity Wrapper".
fn parse_wrapper(d: &[u8]) -> Wrapper {
    let mut w = Wrapper::default();
    let mut r = Reader::new(d);
    r.skip(4);
    while r.left() >= 12 {
        let (Some(ty), Some(size)) = (r.u32(), r.u32()) else { break };
        r.skip(4);
        let size = size as usize;
        let Some(data) = r.take(size.min(r.left())) else { break };
        let s = || String::from_utf8_lossy(data).trim_end_matches('\0').to_string();
        match ty {
            50 if data.len() >= 4 => w.kind = Some(u32::from_le_bytes(data[..4].try_into().unwrap())),
            53 => {
                // [f7 ff ff ff] [12 | 13] [fe ff ff ff] size(4) pad(4) program(4) chunk...
                if data.len() > 21 && data[0..4] == [0xf7, 0xff, 0xff, 0xff] && data[5..9] == [0xfe, 0xff, 0xff, 0xff] && matches!(data[4], 12 | 13) {
                    w.vst2_chunk = Some(data[21..].to_vec());
                }
            }
            54 => w.name = s(),
            55 => w.file = s(),
            56 => w.vendor = s(),
            58 => w.clap_id = s(),
            _ => {}
        }
    }
    w
}

pub fn parse(bytes: &[u8]) -> Result<Flp> {
    if bytes.starts_with(b"PK") {
        return Err(anyhow!("this is a zipped loop package: unzip it and open the .flp inside"));
    }
    if !bytes.starts_with(b"FLhd") {
        return Err(anyhow!("not an FL Studio project"));
    }
    let mut f = Flp {
        version: String::new(),
        ppq: 96,
        tempo: 140.0,
        numerator: 4,
        denominator: 4,
        title: String::new(),
        data_path: String::new(),
        channels: BTreeMap::new(),
        patterns: BTreeMap::new(),
        arrangements: BTreeMap::new(),
        mixer_inserts: 0,
        mixer: Vec::new(),
    };
    // chunks
    let mut r = Reader::new(bytes);
    let mut events: Option<&[u8]> = None;
    while r.left() >= 8 {
        let id = r.take(4).unwrap();
        let len = r.u32().unwrap() as usize;
        let Some(body) = r.take(len.min(r.left())) else { break };
        match id {
            b"FLhd" if body.len() >= 6 => f.ppq = u16::from_le_bytes([body[4], body[5]]).max(1) as u32,
            b"FLdt" => events = Some(body),
            _ => {}
        }
    }
    let ev = events.ok_or_else(|| anyhow!("no event data in the project"))?;

    let mut utf16 = true;
    let mut cur_ch: Option<u32> = None;
    let mut cur_pat: u32 = 0;
    let mut cur_arr: u32 = 0;
    let mut mixer_mode = false;
    let mut plugin_name = String::new();
    // mixer: the effect slot being described (closed by event 98, or by the next slot in old files)
    let mut slot: Option<Slot> = None;
    let mut slot_index: Option<u32> = None;
    let mut insert_name = String::new();
    // control values (event 225): (id, value)
    let mut controls: Vec<(u32, i32)> = Vec::new();
    let version_at_least = |v: &str, maj: u32, min: u32, pat: u32| -> bool {
        let mut it = v.split('.').map(|x| x.trim_end_matches('\0').parse::<u32>().unwrap_or(0));
        let t = (it.next().unwrap_or(0), it.next().unwrap_or(0), it.next().unwrap_or(0));
        t >= (maj, min, pat)
    };
    let mut r = Reader::new(ev);
    while r.left() > 0 {
        let Some(id) = r.u8() else { break };
        let val = match id {
            0..=63 => r.u8().map(|v| Value::Int(v as u32)),
            64..=127 => r.u16().map(|v| Value::Int(v as u32)),
            128..=191 => r.u32().map(Value::Int),
            _ => r.varint().and_then(|n| r.take(n)).map(Value::Data),
        };
        let Some(val) = val else { break };
        let int = match val {
            Value::Int(v) => v,
            Value::Data(_) => 0,
        };
        let data: &[u8] = match val {
            Value::Data(d) => d,
            Value::Int(_) => &[],
        };
        match id {
            199 => {
                f.version = String::from_utf8_lossy(data).trim_end_matches('\0').to_string();
                let major: u32 = f.version.split('.').next().and_then(|v| v.parse().ok()).unwrap_or(20);
                utf16 = major > 10;
            }
            156 => f.tempo = int as f64 / 1000.0,
            17 => f.numerator = int.max(1),
            18 => f.denominator = int.max(1),
            194 => f.title = text(utf16, data),
            202 => f.data_path = text(utf16, data),
            // patterns
            65 => {
                cur_pat = int;
                f.patterns.entry(cur_pat).or_default();
            }
            224 => {
                let p = f.patterns.entry(cur_pat).or_default();
                for n in data.chunks_exact(24) {
                    let mut nr = Reader::new(n);
                    let pos = nr.u32().unwrap();
                    let flags = nr.u16().unwrap();
                    let rack = nr.u16().unwrap();
                    let dur = nr.u32().unwrap();
                    let key = nr.u16().unwrap();
                    nr.skip(2 + 1 + 1 + 1 + 1 + 1); // group, finep, u1, rel, midich, pan
                    let velocity = nr.u8().unwrap();
                    p.notes.push(Note { pos, dur, rack, key, velocity, slide: flags & 0b1000 != 0 });
                }
            }
            150 => f.patterns.entry(cur_pat).or_default().color = Some(int),
            193 => f.patterns.entry(cur_pat).or_default().name = text(utf16, data),
            // playlist
            99 => {
                cur_arr = int;
                f.arrangements.entry(cur_arr).or_default();
            }
            241 => f.arrangements.entry(cur_arr).or_default().name = text(utf16, data),
            233 => {
                let major: u32 = f.version.split('.').next().and_then(|v| v.parse().ok()).unwrap_or(20);
                let minor: u32 = f.version.split('.').nth(1).and_then(|v| v.parse().ok()).unwrap_or(0);
                let size = if major > 20 || (major == 20 && minor >= 99) { 60 } else { 32 };
                let a = f.arrangements.entry(cur_arr).or_default();
                for it in data.chunks_exact(size) {
                    let mut ir = Reader::new(it);
                    let position = ir.u32().unwrap();
                    let pattern_base = ir.u16().unwrap();
                    let item_index = ir.u16().unwrap();
                    let length = ir.u32().unwrap();
                    ir.skip(4); // playlist track
                    ir.skip(2);
                    let flags = ir.u16().unwrap();
                    ir.skip(4);
                    let so = ir.u32().unwrap();
                    let _eo = ir.u32().unwrap();
                    let none = so == 0xffff_ffff || so == 0xbf80_0000;
                    let is_pat = item_index > pattern_base;
                    a.items.push(Item {
                        position,
                        length,
                        pattern_base,
                        item_index,
                        flags,
                        start_offset: (is_pat && !none).then_some(so),
                        audio_offset: if is_pat || none { 0.0 } else { f32::from_bits(so) as f64 / 125.0 },
                    });
                }
            }
            // channels
            64 => {
                cur_ch = Some(int);
                f.channels.entry(int).or_default();
            }
            236 => {
                close_slot(&mut f.mixer, &mut slot, &mut slot_index);
                mixer_mode = true;
                f.mixer_inserts += 1;
                f.mixer.push(Insert { name: std::mem::take(&mut insert_name), ..Default::default() });
            }
            // the next insert's name and colour come before the 236 that opens it
            204 if mixer_mode || cur_ch.is_none() => insert_name = text(utf16, data),
            225 => {
                for c in data.chunks_exact(12) {
                    let raw = u32::from_le_bytes(c[4..8].try_into().unwrap());
                    let v = i32::from_le_bytes(c[8..12].try_into().unwrap());
                    controls.push((normalize_control(raw), v));
                }
            }
            _ => {}
        }
        if mixer_mode {
            match id {
                201 => {
                    close_slot(&mut f.mixer, &mut slot, &mut slot_index);
                    slot = Some(Slot { plugin: text(utf16, data), enabled: true, mix: 1.0, ..Default::default() });
                }
                212 if data.len() >= 8 => slot_index = Some(u32::from_le_bytes(data[4..8].try_into().unwrap())),
                213 => {
                    if let Some(s) = slot.as_mut() {
                        s.state = data.to_vec();
                    }
                }
                203 => {
                    if let Some(s) = slot.as_mut() {
                        s.name = text(utf16, data);
                    }
                }
                98 => {
                    if let Some(mut s) = slot.take() {
                        s.index = int;
                        if let Some(ins) = f.mixer.last_mut() {
                            ins.slots.push(s);
                        }
                    }
                    slot_index = None;
                }
                235 => {
                    close_slot(&mut f.mixer, &mut slot, &mut slot_index);
                    let old85 = !version_at_least(&f.version, 8, 5, 0);
                    let old129 = !version_at_least(&f.version, 12, 9, 0);
                    let old242 = !version_at_least(&f.version, 24, 2, 99);
                    if let Some(ins) = f.mixer.last_mut() {
                        let mut routes = Vec::new();
                        for (i, &b) in data.iter().enumerate() {
                            if b == 0 {
                                continue;
                            }
                            let mut t = i as u32;
                            if old85 && t > 64 {
                                t += 35;
                            } else if old129 && t > 103 {
                                t += 397;
                            } else if old242 && t > 125 {
                                t += 375;
                            }
                            routes.push(t);
                        }
                        ins.routes = Some(routes);
                    }
                }
                _ => {}
            }
            continue;
        }
        let Some(ch) = cur_ch.and_then(|c| f.channels.get_mut(&c)) else {
            if id == 201 {
                plugin_name = text(utf16, data);
            }
            continue;
        };
        match id {
            21 => ch.kind = int,
            201 => plugin_name = text(utf16, data),
            212 => ch.plugin = plugin_name.clone(),
            213 => ch.plugin_data = Some(data.to_vec()),
            203 => ch.name = text(utf16, data),
            128 => ch.color = Some(int),
            0 => ch.enabled = int != 0,
            70 => ch.reverse = int & 2 != 0,
            22 => ch.mixer_track = int,
            94 => ch.layer_children.push(int),
            135 => ch.middle_note = int as i32,
            196 => ch.sample = Some(text(utf16, data)).filter(|s| !s.is_empty()),
            143 => ch.looped = int & 8 != 0,
            20 => ch.ping_pong = int != 0,
            219 => {
                let mut b = Reader::new(data);
                if let (Some(pan), Some(vol), Some(pitch)) = (b.u32(), b.u32(), b.i32()) {
                    ch.pan = ((pan as f64 / 12800.0) - 0.5) * 2.0;
                    ch.volume = vol as f64 / 12800.0;
                    ch.pitch_cents = pitch as f64;
                    ch.filter = Some((256, 0, 0));
                    if let (Some(x), Some(y), Some(t)) = (b.i32(), b.i32(), b.i32()) {
                        ch.filter = Some((x, y, t));
                    }
                }
            }
            218 if data.len() >= 32 && ch.envelopes.len() < 5 => ch.envelopes.push(data[..data.len().min(0x44)].to_vec()),
            215 => {
                let mut b = Reader::new(data);
                b.skip(96);
                if let (Some(st), Some(sp)) = (b.u32(), b.i32()) {
                    ch.stretch_time = st;
                    ch.stretch_pitch_cents = sp as f64;
                }
                b.p = 128;
                if let (Some(s), Some(l)) = (b.f64(), b.f64()) {
                    if s.is_finite() && l.is_finite() && (0.0..=1.0).contains(&s) && (0.0..=1.0).contains(&l) {
                        ch.start = s;
                        ch.length = l;
                    }
                }
            }
            _ => {}
        }
    }
    close_slot(&mut f.mixer, &mut slot, &mut slot_index);
    for ch in f.channels.values_mut() {
        if ch.plugin.eq_ignore_ascii_case("fruity wrapper") {
            if let Some(d) = ch.plugin_data.take() {
                ch.wrapper = Some(parse_wrapper(&d));
            }
        }
    }
    for ins in &mut f.mixer {
        for s in &mut ins.slots {
            if s.plugin.eq_ignore_ascii_case("fruity wrapper") && !s.state.is_empty() {
                s.wrapper = Some(parse_wrapper(&s.state));
            }
        }
    }
    // mixer levels, pans, slot bypass / mix and route levels
    for &(raw, v) in &controls {
        if raw < 0x7000_0000 {
            continue;
        }
        let track = ((raw - 0x7000_0000) >> 22) as usize;
        let slot = (raw >> 16) & 0x3f;
        let param = raw & 0xffff;
        let Some(ins) = f.mixer.get_mut(track) else { continue };
        match param {
            0x1fc0 => ins.volume = (v as f64 / 16000.0).clamp(0.0, 1.0),
            0x1fc1 => ins.pan = (v as f64 / 6400.0).clamp(-1.0, 1.0),
            0x1f00 | 0x1f01 => {
                if let Some(s) = ins.slots.iter_mut().find(|s| s.index == slot) {
                    if param == 0x1f00 {
                        s.enabled = v != 0;
                    } else {
                        s.mix = (v as f64 / 12800.0).clamp(0.0, 1.0);
                    }
                }
            }
            p if (0x2000..0x2000 + 1024).contains(&p) => {
                ins.route_levels.insert(p - 0x2000, (v as f64 / 16000.0).clamp(0.0, 1.0));
            }
            _ => {}
        }
    }
    Ok(f)
}

/// Old files (FL 11 and before) have no event 98: the next slot, route or insert closes one.
fn close_slot(mixer: &mut [Insert], slot: &mut Option<Slot>, index: &mut Option<u32>) {
    if let (Some(i), Some(ins)) = (index.take(), mixer.last_mut()) {
        if let Some(mut s) = slot.take() {
            s.index = i;
            ins.slots.push(s);
        }
    }
}

/// Control ids (event 225) in today's layout: before FL 24.2.99 the mixer class was 0x2…
/// (FL adds 0x50000000 on load) and the sends sat at 0x1F40 + destination.
fn normalize_control(mut raw: u32) -> u32 {
    if raw >> 28 == 2 || raw >> 28 == 3 {
        raw = raw.wrapping_add(0x5000_0000);
        let p = raw & 0xffff;
        if (0x1f40..0x1fc0).contains(&p) {
            raw = (raw & 0xffff_0000) | (0x2000 + (p - 0x1f40));
        }
    }
    raw
}
