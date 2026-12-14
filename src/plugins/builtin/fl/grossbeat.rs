// SPDX-License-Identifier: AGPL-3.0-or-later
//! Timebender: tempo-synced time travel and volume shaping, compatible with FL Studio's Gross
//! Beat. Ported from LYNX SHARE (src/core/GrossBeat.cpp / GrossBeat.h, AGPL-3.0-or-later,
//! © the LYNX SHARE authors), a clean-room rebuild of the plugin's engine (no Image-Line code).
//!
//! The input is recorded into a ring of three bars (at 10 BPM, allocated in `reset`) and read
//! back through a windowed-sinc reader where the selected time slot's envelope says (level 1 =
//! now, 0 = two bars back), then multiplied by the volume slot's envelope through an
//! attack / release follower. 36 time and 36 volume slots; MIDI notes C5…B7 pick time slots and
//! C2…B4 volume slots (when the state allows it). It follows the transport: stopped, the signal
//! passes. The slots are the data block (FL's own saved state); without one it plays LYNX's
//! factory bank (stutters, half speed, tape stops, reverses, gates, pumps). Not ported: the
//! envelope editor; FL's x87 / SIMD rounding runs in f64 / plain f32 here.

use super::envmap::{self, Pt};
use super::i32_at;
use crate::dsp::effects::{text, toggle, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::MidiEvent;

const PI: f64 = std::f64::consts::PI;
const TWO_PI_F: f32 = 6.283_185_5;
const INT_MAX: i32 = i32::MAX;
const HOLD_NOW: i32 = i32::MIN + 1;
const SLOTS: usize = 36;
const BAR: f64 = 4.0;
/// Ticks per beat of the engine's clock (sync points are whole ticks).
const PPQ: i32 = 96;
const MAX_BLOCK: usize = 4096;
const GUARD: usize = 16;

const RAW_MIN: [i32; 9] = [0, 0, 0, 0, 0, 0, -256, 0, 0];
const RAW_MAX: [i32; 9] = [35, 35, 256, 256, 10000, 10000, 256, 1, 65536];

/// The plugin's vector exp for the volume tension (IPP's 11-bit exp: a cubic in the remainder,
/// with fused multiply-adds, scaled by 2^n).
fn exp11(x: f32) -> f32 {
    let n = (x * 1.442_695_02).round_ties_even();
    let r = x - n * 0.693_147_18;
    let p = 0.165_419_28f32.mul_add(r, 0.503_705_4).mul_add(r, 1.000_118).mul_add(r, 1.0);
    p * 2f32.powi(n as i32)
}

fn follower_ms(raw: f32) -> f64 {
    (((raw * 9.999_999_75e-05f32) as f64 * 501f64.ln()).exp() - 1.0) as f32 as f64
}

const P: &[ParamDesc] = &[
    text("Time slot", 0.0, 35.0, 0.0, |v| format!("{}", v as i32 + 1)),
    text("Volume slot", 0.0, 35.0, 0.0, |v| format!("{}", v as i32 + 1)),
    text("Time mix", 0.0, 256.0, 256.0, |v| format!("{}%", (v as f64 / 2.56).round() as i32)),
    text("Volume mix", 0.0, 256.0, 256.0, |v| format!("{}%", (v as f64 / 2.56).round() as i32)),
    text("Attack", 0.0, 10000.0, 1765.0, |v| format!("{:.1} ms", follower_ms(v.round()))),
    text("Release", 0.0, 10000.0, 5000.0, |v| format!("{:.1} ms", follower_ms(v.round()))),
    text("Tension", -256.0, 256.0, 0.0, |v| format!("{}%", (v as f64 / 2.56).round() as i32)),
    toggle("Hold", false),
    text("Scratch", 0.0, 65536.0, 65536.0, |v| format!("{:+.2} beats", (v as f64 / 65536.0 - 1.0) * 8.0)),
];

pub static TIMEBENDER: Desc = Desc {
    id: "karvus.timebender",
    name: "Timebender",
    category: "Glitch",
    instrument: false,
    help: "Tempo-synced time travel (stutters, half speed, tape stops, reverses, scratches) and volume shaping from 36 + 36 slots of beat envelopes. Plays while the song plays; MIDI notes C5-B7 / C2-B4 pick slots. Also plays the matching effect of imported .flp projects, with their slots.",
    params: P,
    meters: 0,
    scope: 0,
    new: || Box::new(Timebender::new()),
};

// ------------------------------------------------------------------------------ state

#[derive(Clone, Debug, Default)]
pub struct Slot {
    pub name: String,
    pub trigger_sync: i32,
    pub position_sync: i32,
    pub hold: i32,
    pub link: bool,
    pub key_held: bool,
    pub one_shot: bool,
    pub points: Vec<Pt>,
    /// Every level equal to the default 1.0: the slot does nothing.
    pub flat: bool,
}

#[derive(Clone, Debug)]
pub struct State {
    pub version: i32,
    pub params: [i32; 9],
    pub options: [u8; 9],
    /// 0…35 time travel, 36…71 volume.
    pub slots: Vec<Slot>,
    pub midi_trigger: bool,
}

/// FL's map point insertion (used when a map does not start at 0 or spans nothing).
fn insert_point(pts: &mut Vec<Pt>, x: f64, y: f64) {
    let x = x.clamp(0.0, BAR);
    let n = pts.len();
    let mut idx = n;
    let mut before = 0.0;
    if n >= 1 {
        let mut cum = pts[0].dx;
        before = cum;
        for i in 1..n {
            let next = cum + pts[i].dx;
            if x < next {
                idx = i;
                before = cum;
                break;
            }
            cum = next;
            before = cum;
        }
    }
    let gap = (x - before) as f32;
    let p = Pt { dx: if gap > 0.0 { gap as f64 } else { 0.0 }, y, ..Default::default() };
    pts.insert(idx, p);
    if idx < n {
        pts[idx + 1].dx -= pts[idx].dx;
    }
}

/// The map stretched to one 4-beat bar.
fn normalise(pts: &mut Vec<Pt>) {
    if pts.is_empty() {
        insert_point(pts, 0.0, 1.0);
    } else if pts[0].dx > 0.0 {
        let y = pts[0].y;
        insert_point(pts, 0.0, y);
    }
    let total: f64 = pts.iter().map(|p| p.dx).sum();
    if total > 0.0 {
        let f = BAR / total;
        if f != 1.0 {
            for p in pts.iter_mut() {
                p.dx *= f;
            }
        }
    } else {
        let y = pts.last().map(|p| p.y).unwrap_or(1.0);
        insert_point(pts, BAR, y);
    }
}

fn finish_slot(slot: &mut Slot) {
    if slot.points.is_empty() {
        slot.points = vec![Pt { dx: 0.0, y: 1.0, mode: 2, ..Default::default() }, Pt { dx: BAR, y: 1.0, mode: 2, ..Default::default() }];
    }
    normalise(&mut slot.points);
    envmap::prepare(&mut slot.points);
    let y0 = slot.points[0].y;
    slot.flat = y0 == 1.0 && slot.points.iter().all(|p| p.y.to_bits() == y0.to_bits());
}

/// FL's saved state (version ≤ 9): parameters, option bytes and the 72 slots.
pub fn parse_state(d: &[u8]) -> Option<State> {
    let mut v = i32_at(d, 0)?;
    if d.len() < 8 || v >= 0x90004 {
        return None;
    }
    if v > 0xffff {
        v = ((v as u32) >> 16) as i32;
    }
    let mut s = State { version: v, params: [0, 0, 256, 256, 1765, 5000, 0, 0, 0x10000], options: [0, 0, 0, 0, 0, 0, 0, 1, 1], slots: Vec::with_capacity(2 * SLOTS), midi_trigger: true };
    let mut pos = 4;
    let nparams = if v < 2 { 8 } else { 9 };
    for i in 0..nparams {
        s.params[i] = i32_at(d, pos + 4 * i)?;
    }
    pos += 4 * nparams;
    let mut nopt = if v < 3 { 8 } else { 9 };
    if v < 5 {
        nopt -= 1;
    }
    if pos + nopt > d.len() {
        return None;
    }
    s.options[..nopt].copy_from_slice(&d[pos..pos + nopt]);
    pos += nopt;
    for k in 0..2 * SLOTS {
        let mut slot = Slot::default();
        let mut len = *d.get(pos)? as usize;
        pos += 1;
        if len == 0xff {
            len = i32_at(d, pos)? as u32 as usize;
            pos += 4;
        }
        if pos + len + 15 + 12 > d.len() {
            return None;
        }
        slot.name = String::from_utf8_lossy(&d[pos..pos + len]).into_owned();
        pos += len;
        if v < 4 && slot.name == format!("Slot {}", k % SLOTS + 1) {
            slot.name.clear();
        }
        slot.trigger_sync = i32_at(d, pos)?;
        slot.position_sync = i32_at(d, pos + 4)?;
        slot.hold = i32_at(d, pos + 8)?;
        slot.link = d[pos + 12] != 0;
        slot.key_held = d[pos + 13] != 0;
        slot.one_shot = d[pos + 14] != 0;
        pos += 15;
        // envelope stream: kind (3 = map), version, point count, points, five integers
        if i32_at(d, pos)? != 3 {
            return None;
        }
        let ev = i32_at(d, pos + 4)?;
        pos += 8;
        if ev >= 4 {
            return None;
        }
        let n = i32_at(d, pos)?;
        pos += 4;
        let point_bytes = (if ev < 2 { 8 } else { 16 }) + (if ev < 1 { 4 } else { 8 });
        if !(0..=100000).contains(&n) || pos + n as usize * point_bytes + 20 > d.len() {
            return None;
        }
        for _ in 0..n {
            let mut p = Pt::default();
            let y;
            if ev < 2 {
                p.dx = f32::from_le_bytes(d[pos..pos + 4].try_into().ok()?) as f64;
                y = f32::from_le_bytes(d[pos + 4..pos + 8].try_into().ok()?);
                pos += 8;
            } else {
                p.dx = f64::from_le_bytes(d[pos..pos + 8].try_into().ok()?);
                y = f64::from_le_bytes(d[pos + 8..pos + 16].try_into().ok()?) as f32;
                pos += 16;
            }
            p.t = f32::from_le_bytes(d[pos..pos + 4].try_into().ok()?);
            if ev >= 1 {
                p.mode = d[pos + 4];
            }
            pos += if ev < 1 { 4 } else { 8 };
            if !p.dx.is_finite() {
                p.dx = 0.0;
            }
            p.y = if y.is_nan() { 1.0 } else { y as f64 };
            slot.points.push(p);
        }
        pos += 20;
        normalise(&mut slot.points);
        envmap::prepare(&mut slot.points);
        let y0 = slot.points[0].y;
        slot.flat = y0 == 1.0 && slot.points.iter().all(|p| p.y.to_bits() == y0.to_bits());
        s.slots.push(slot);
    }
    if v > 8 && pos < d.len() {
        s.midi_trigger = d[pos] != 0;
    }
    Some(s)
}

/// The control values of an FL state, clamped to FL's ranges.
pub fn timebender_params(d: &[u8]) -> Option<Vec<f32>> {
    let s = parse_state(d)?;
    Some((0..9).map(|i| s.params[i].clamp(RAW_MIN[i], RAW_MAX[i]) as f32).collect())
}

fn empty_state() -> State {
    let mut s = State { version: 9, params: [0, 0, 256, 256, 1765, 5000, 0, 0, 0x10000], options: [0, 0, 0, 0, 0, 0, 1, 1, 1], slots: Vec::with_capacity(2 * SLOTS), midi_trigger: false };
    for _ in 0..2 * SLOTS {
        let mut slot = Slot { trigger_sync: 5, position_sync: 5, ..Default::default() };
        finish_slot(&mut slot);
        s.slots.push(slot);
    }
    s
}

/// An edit point: x in beats (0…4), level, tension and the segment's mode.
#[derive(Clone, Copy)]
struct EditPoint {
    x: f64,
    y: f32,
    tension: f32,
    mode: u8,
}

fn set_points(slot: &mut Slot, points: &[EditPoint]) {
    slot.points.clear();
    let mut prev = 0.0;
    for (i, q) in points.iter().enumerate() {
        let mut x = q.x.clamp(prev, BAR);
        if i == 0 {
            x = 0.0;
        }
        if i + 1 == points.len() && points.len() > 1 {
            x = BAR;
        }
        slot.points.push(Pt { dx: x - prev, y: q.y.clamp(0.0, 1.0) as f64, t: q.tension.clamp(-1.0, 1.0), mode: q.mode, ..Default::default() });
        prev = x;
    }
    if slot.points.len() > 1 {
        for _ in 0..4 {
            let total: f64 = slot.points.iter().map(|p| p.dx).sum();
            if total == BAR {
                break;
            }
            let last = slot.points.last_mut().unwrap();
            last.dx = (last.dx + (BAR - total)).max(0.0);
        }
    }
    finish_slot(slot);
}

/// LYNX's factory bank: shapes drawn as steps (hold segments) and lines.
struct Shape(Vec<EditPoint>);

impl Shape {
    fn new(y0: f32) -> Self {
        Shape(vec![EditPoint { x: 0.0, y: y0, tension: 0.0, mode: 2 }])
    }
    fn step(mut self, x: f64, y: f32) -> Self {
        self.0.push(EditPoint { x, y, tension: 0.0, mode: 2 });
        self
    }
    fn line(self, x: f64, y: f32) -> Self {
        self.bent(x, y, 0.0)
    }
    fn bent(mut self, x: f64, y: f32, tension: f32) -> Self {
        self.0.push(EditPoint { x, y, tension, mode: 0 });
        self
    }
}

/// Time travel: a delay of d beats behind the present is level 1 − d/8.
fn delay_level(beats: f64) -> f32 {
    (1.0 - beats / 8.0) as f32
}

fn stutter(period: f64, cell: f64) -> Shape {
    let mut s = Shape::new(1.0);
    let mut start = 0.0;
    while start < BAR - 1e-9 {
        let mut c = cell;
        while c < period - 1e-9 {
            s = s.step(start + c, delay_level(c));
            c += cell;
        }
        s = s.step(start + period, 1.0);
        start += period;
    }
    s
}

fn gate(period: f64, open: f64, shift: f64) -> Shape {
    let mut s = Shape::new(if shift > 0.0 { 0.0 } else { 1.0 });
    let mut start = 0.0;
    while start < BAR - 1e-9 {
        if shift > 0.0 {
            s = s.step(start + shift, 1.0);
            if shift + open < period - 1e-9 {
                s = s.step(start + shift + open, 0.0);
            }
            s = s.step(start + period, 0.0);
        } else {
            s = s.step(start + open, 0.0).step(start + period, 1.0);
        }
        start += period;
    }
    s
}

fn pattern(bits: &str) -> Shape {
    let b = bits.as_bytes();
    let mut s = Shape::new(if b[0] == b'1' { 1.0 } else { 0.0 });
    for i in 1..=16 {
        let on = if i < 16 { b[i] == b'1' } else { b[0] == b'1' };
        s = s.step(i as f64 * 0.25, if on { 1.0 } else { 0.0 });
    }
    s
}

fn factory_state() -> State {
    let mut s = empty_state();
    let mut fill = |i: usize, name: &str, shape: Shape| {
        s.slots[i].name = name.into();
        set_points(&mut s.slots[i], &shape.0);
    };
    let t = |i: usize| i;
    let v = |i: usize| SLOTS + i;
    fill(t(1), "Repeat 1/2 beat", stutter(1.0, 0.5));
    fill(t(2), "Repeat 1/4 beat", stutter(0.5, 0.25));
    fill(t(3), "Stutter 1/8", stutter(1.0, 0.125));
    fill(t(4), "Stutter 1/16", stutter(0.5, 0.0625));
    fill(t(5), "Stutter triplet", stutter(1.0, 1.0 / 3.0));
    {
        let mut roll = Shape::new(1.0);
        let mut c = 0.25;
        while c < 1.0 - 1e-9 {
            roll = roll.step(2.0 + c, delay_level(c));
            c += 0.25;
        }
        roll = roll.step(3.0, 1.0);
        let mut c = 0.0625;
        while c < 1.0 - 1e-9 {
            roll = roll.step(3.0 + c, delay_level(c));
            c += 0.0625;
        }
        fill(t(6), "Build-up roll", roll.step(4.0, 1.0));
    }
    fill(t(7), "Half speed", Shape::new(1.0).line(4.0, delay_level(2.0)));
    fill(t(8), "Half speed 2 beats", Shape::new(1.0).line(2.0, delay_level(1.0)).step(2.0, 1.0).line(4.0, delay_level(1.0)));
    {
        let mut stop = Shape::new(1.0);
        for i in 1..=16 {
            let x = i as f64 * 0.25;
            stop = stop.line(x, delay_level(x * x / 8.0));
        }
        fill(t(9), "Tape stop", stop);
    }
    {
        let mut stop = Shape::new(1.0).step(3.0, 1.0);
        for i in 1..=8 {
            let u = i as f64 * 0.125;
            stop = stop.line(3.0 + u, delay_level(u * u / 2.0));
        }
        fill(t(10), "Tape stop last beat", stop);
    }
    {
        let mut rev = Shape::new(1.0);
        for b in 0..4 {
            rev = rev.line(b as f64 + 1.0, delay_level(2.0)).step(b as f64 + 1.0, 1.0);
        }
        fill(t(11), "Reverse beats", rev);
    }
    fill(t(12), "Reverse 2 beats", Shape::new(1.0).line(2.0, delay_level(4.0)).step(2.0, 1.0).line(4.0, delay_level(4.0)).step(4.0, 1.0));
    fill(t(13), "Reverse last beat", Shape::new(1.0).step(3.0, 1.0).line(4.0, delay_level(2.0)).step(4.0, 1.0));
    {
        let mut sc = Shape::new(1.0);
        for b in 0..4 {
            sc = sc.bent(b as f64 + 0.5, delay_level(1.0), 0.25).bent(b as f64 + 1.0, 1.0, -0.25);
        }
        fill(t(14), "Scratch", sc);
    }
    fill(t(15), "Echo beat 1", Shape::new(1.0).step(1.0, delay_level(1.0)).step(2.0, 1.0).step(4.0, 1.0));
    fill(t(16), "Repeat half bar", Shape::new(1.0).step(2.0, delay_level(2.0)).step(4.0, 1.0));
    fill(t(17), "Repeat 1 beat", Shape::new(1.0).step(1.0, delay_level(1.0)).step(2.0, delay_level(2.0)).step(3.0, delay_level(3.0)).step(4.0, 1.0));
    {
        let mut brake = Shape::new(1.0).step(2.0, 1.0);
        for i in 1..=16 {
            let u = i as f64 * 0.125;
            brake = brake.line(2.0 + u, delay_level(u * u / 4.0));
        }
        fill(t(18), "Vinyl brake", brake);
    }
    fill(t(19), "Spin back", Shape::new(1.0).step(3.0, 1.0).bent(4.0, delay_level(4.0), 0.2).step(4.0, 1.0));
    {
        let mut start = Shape::new(1.0);
        for i in 1..=8 {
            let u = i as f64 * 0.125;
            start = start.line(u, delay_level(u - u * u / 2.0));
        }
        fill(t(20), "Tape start", start.step(4.0, 1.0));
    }
    fill(t(21), "Repeat 3-3-2", Shape::new(1.0).step(1.5, delay_level(1.5)).step(3.0, delay_level(3.0)).step(4.0, 1.0));
    {
        let mut w = Shape::new(1.0);
        for i in 1..=32 {
            let x = i as f64 * 0.125;
            w = w.line(x, delay_level(0.015 * (1.0 - (std::f64::consts::TAU * x / 2.0).cos())));
        }
        fill(t(22), "Lo-fi wobble", w);
    }
    {
        let mut mix = Shape::new(1.0);
        let mut c = 0.125;
        while c < 1.0 - 1e-9 {
            mix = mix.step(2.0 + c, delay_level(c));
            c += 0.125;
        }
        fill(t(23), "Stutter into reverse", mix.step(3.0, 1.0).line(4.0, delay_level(2.0)).step(4.0, 1.0));
    }
    {
        let mut roll = Shape::new(1.0).step(3.0, 1.0);
        for k in 1..12 {
            roll = roll.step(3.0 + k as f64 / 12.0, delay_level(k as f64 / 12.0));
        }
        fill(t(24), "Triplet roll", roll.step(4.0, 1.0));
    }
    fill(t(25), "Half speed last beat", Shape::new(1.0).step(3.0, 1.0).line(4.0, delay_level(0.5)).step(4.0, 1.0));

    fill(v(1), "Gate 1 beat", gate(1.0, 0.5, 0.0));
    fill(v(2), "Gate 1/2 beat", gate(0.5, 0.25, 0.0));
    fill(v(3), "Gate 1/4 beat", gate(0.25, 0.125, 0.0));
    fill(v(4), "Gate 1/8 beat", gate(0.125, 0.0625, 0.0));
    fill(v(5), "Gate triplet", gate(1.0 / 3.0, 1.0 / 6.0, 0.0));
    fill(v(6), "Off-beat", gate(1.0, 0.5, 0.5));
    fill(v(7), "Swing gate", gate(1.0, 2.0 / 3.0, 0.0));
    fill(v(8), "Dotted gate", gate(0.75, 0.375, 0.0));
    {
        let mut pump = Shape::new(0.0);
        for b in 0..4 {
            pump = pump.bent(b as f64 + 0.75, 1.0, 0.35).step(b as f64 + 1.0, 0.0);
        }
        fill(v(9), "Pump", pump);
        let mut pump = Shape::new(0.0);
        for h in 0..8 {
            pump = pump.bent(h as f64 * 0.5 + 0.375, 1.0, 0.35).step(h as f64 * 0.5 + 0.5, 0.0);
        }
        fill(v(10), "Pump 1/2 beat", pump);
    }
    fill(v(11), "Trance gate A", pattern("1101101101101011"));
    fill(v(12), "Trance gate B", pattern("1011011010110110"));
    fill(v(13), "Trance gate C", pattern("1110111011101010"));
    fill(v(14), "Fade in", Shape::new(0.0).bent(4.0, 1.0, -0.3).step(4.0, 0.0));
    fill(v(15), "Fade out", Shape::new(1.0).bent(4.0, 0.0, 0.3).step(4.0, 1.0));
    fill(v(16), "Dip and back", Shape::new(1.0).line(2.0, 0.0).line(4.0, 1.0));
    {
        let (mut trem, mut fast) = (Shape::new(1.0), Shape::new(1.0));
        for i in 0..8 {
            trem = trem.bent(i as f64 * 0.5 + 0.25, 0.35, 0.4).bent(i as f64 * 0.5 + 0.5, 1.0, -0.4);
        }
        for i in 0..16 {
            fast = fast.bent(i as f64 * 0.25 + 0.125, 0.35, 0.4).bent(i as f64 * 0.25 + 0.25, 1.0, -0.4);
        }
        fill(v(17), "Tremolo", trem);
        fill(v(18), "Tremolo fast", fast);
    }
    {
        let mut build = Shape::new(1.0);
        for b in 0..4 {
            let period = 0.5 / (1u32 << b) as f64;
            let mut start = b as f64;
            while start < b as f64 + 1.0 - 1e-9 {
                build = build.step(start + period * 0.5, 0.0).step(start + period, 1.0);
                start += period;
            }
        }
        fill(v(19), "Build-up gate", build);
    }
    fill(v(20), "Stutter first beat", Shape::new(1.0).step(0.125, 0.0).step(0.25, 1.0).step(0.375, 0.0).step(0.5, 1.0).step(0.625, 0.0).step(0.75, 1.0).step(0.875, 0.0).step(1.0, 1.0).step(4.0, 1.0));
    fill(v(21), "Mute last 2 beats", Shape::new(1.0).step(2.0, 0.0).step(4.0, 1.0));
    fill(v(22), "Mute", Shape::new(0.0).step(4.0, 0.0));
    {
        let (mut hard, mut soft, mut half) = (Shape::new(0.0), Shape::new(0.3), Shape::new(0.0));
        for b in 0..4 {
            hard = hard.bent(b as f64 + 0.3, 1.0, 0.45).step(b as f64 + 1.0, 0.0);
            soft = soft.bent(b as f64 + 0.7, 1.0, 0.3).step(b as f64 + 1.0, 0.3);
        }
        for h in 0..8 {
            half = half.bent(h as f64 * 0.5 + 0.2, 1.0, 0.45).step(h as f64 * 0.5 + 0.5, 0.0);
        }
        fill(v(23), "Sidechain hard", hard);
        fill(v(24), "Sidechain soft", soft);
        fill(v(25), "Sidechain 1/2 beat", half);
    }
    fill(v(26), "Gate 3-3-2", pattern("1101101011011010"));
    {
        let mut swell = Shape::new(0.05);
        for b in 0..4 {
            swell = swell.bent(b as f64 + 1.0, 1.0, -0.45).step(b as f64 + 1.0, 0.05);
        }
        fill(v(27), "Reverse swell", swell);
        fill(v(28), "Half-bar swell", Shape::new(0.0).bent(2.0, 1.0, -0.4).step(2.0, 0.0).bent(4.0, 1.0, -0.4).step(4.0, 0.0));
    }
    fill(v(29), "Mute last beat", Shape::new(1.0).step(3.0, 0.0).step(4.0, 1.0));
    fill(v(30), "Stutter gate 1/16", gate(0.0625, 0.03125, 0.0));
    s.version = 8;
    s.midi_trigger = true;
    s
}

/// The slot a key selects: (kind, slot) — time slots on keys 60…95, volume slots on 24…59.
fn slot_for_key(key: i32) -> Option<(usize, usize)> {
    if (60..60 + SLOTS as i32).contains(&key) {
        return Some((0, (key - 60) as usize));
    }
    if (24..24 + SLOTS as i32).contains(&key) {
        return Some((1, (key - 24) as usize));
    }
    None
}

/// FL's MIDI slot picking with the key-held stacks (a Key-held slot goes back to the previous
/// slot when its key is released).
struct MidiSlots {
    held: Box<[bool; 4096]>,
    stacks: [(Vec<usize>, usize); 2],
}

impl MidiSlots {
    fn new() -> Self {
        Self { held: Box::new([false; 4096]), stacks: [(vec![0; SLOTS + 1], 0), (vec![0; SLOTS + 1], 0)] }
    }
    fn clear(&mut self) {
        self.held.fill(false);
        self.stacks[0].1 = 0;
        self.stacks[1].1 = 0;
    }
    fn note(&mut self, on: bool, channel: u8, key: u8, current: [i32; 2], key_held: &[bool]) -> Option<(usize, usize)> {
        let id = (((channel as usize & 15) << 8) | (key as usize & 127)) & 0xfff;
        let pick = slot_for_key(key as i32);
        if on {
            self.held[id] = true;
            let (kind, slot) = pick?;
            let (items, count) = &mut self.stacks[kind];
            if key_held[kind * SLOTS + slot] {
                if *count == 0 && *count < items.len() {
                    items[*count] = current[kind].max(0) as usize;
                    *count += 1;
                }
                if !items[..*count].contains(&slot) && *count < items.len() {
                    items[*count] = slot;
                    *count += 1;
                }
            }
            return Some((kind, slot));
        }
        if !self.held[id] {
            return None;
        }
        self.held[id] = false;
        let (kind, slot) = pick?;
        if !key_held[kind * SLOTS + slot] {
            return None;
        }
        let (items, count) = &mut self.stacks[kind];
        if let Some(i) = items[..*count].iter().position(|&s| s == slot) {
            items.copy_within(i + 1..*count, i);
            *count -= 1;
        }
        if *count == 0 {
            return None;
        }
        let back = items[*count - 1];
        if *count == 1 {
            *count = 0;
        }
        Some((kind, back))
    }
}

// ------------------------------------------------------------------------------ engine parts

/// The envelope player of one slot kind: loops over the bar, `adv` beats per step.
#[derive(Clone, Copy, Default)]
struct Player {
    idx: usize,
    phase: f64,
    rate: f64,
    start: f64,
    delta: f64,
}

impl Player {
    fn reset(&mut self, p: &[Pt]) {
        self.idx = 0;
        if p[0].dx == 0.0 {
            self.rate = 1.0;
            self.phase = 1.0;
        } else {
            self.rate = 1.0 / p[0].dx;
            self.phase = 0.0;
        }
        self.start = p[0].y;
        self.delta = 0.0;
    }

    fn step(&mut self, p: &[Pt], inc: &mut f64, adv: f64) -> f64 {
        self.phase += *inc;
        while envmap::phase_wrap(self.phase) {
            self.phase = if self.rate == 0.0 { adv } else { (self.phase - 1.0) / self.rate };
            self.start = p[self.idx].y;
            self.idx = if self.idx < p.len() - 1 { self.idx + 1 } else { 0 };
            self.delta = p[self.idx].y - self.start;
            let d = p[self.idx].dx;
            if d <= 0.0 {
                self.rate = 1.0;
                self.phase += 1.0;
            } else {
                self.rate = 1.0 / d;
                self.phase *= self.rate;
            }
            *inc = adv * self.rate;
        }
        self.start + envmap::shape(&p[self.idx], self.phase) * self.delta
    }

    fn render64(&mut self, p: &[Pt], out: &mut [f64], adv: f64) {
        let mut inc = adv * self.rate;
        for o in out {
            *o = self.step(p, &mut inc, adv);
        }
    }

    fn render32(&mut self, p: &[Pt], out: &mut [f32], adv: f64) {
        let mut inc = adv * self.rate;
        for o in out {
            *o = self.step(p, &mut inc, adv) as f32;
        }
    }

    fn advance(&mut self, p: &[Pt], adv: f64) {
        let mut inc = adv * self.rate;
        self.step(p, &mut inc, adv);
    }
}

/// One-pole follower with separate rise / fall coefficients.
#[derive(Clone, Copy, Default)]
struct Follower {
    up: f64,
    down: f64,
    state: f64,
}

impl Follower {
    fn set(&mut self, rise: f64, fall: f64) {
        let coef = |t: f64| if t > 0.0 { (0.01f64.ln() / t.max(1.0)).exp() } else { 0.0 };
        self.up = coef(rise);
        self.down = coef(fall);
    }
    fn run(&mut self, x: &mut [f32]) {
        let mut y = self.state;
        for v in x.iter_mut() {
            let xv = *v as f64;
            let c = if xv >= y { self.up } else { self.down };
            y = (y - xv) * c + xv;
            *v = y as f32;
        }
        self.state = if y.abs() > 5.960_464_48e-08 { y } else { 0.0 };
    }
}

/// The sinc reader's set-up: window cosines / band-limited sines, their recurrence seeds and the
/// tap distances (FL's x87 part, in f64 here).
fn reader_setup(fr: f64, c80: f64, cutoff: f64, cw: f64, cc: f64) -> ([f32; 4], [f32; 4], [f32; 4]) {
    let e0 = fr * -c80 + 1.570_796_326_794_896_6;
    let e1 = e0 + -c80;
    let e2 = fr * cutoff;
    let e3 = e2 + cutoff;
    let s0 = if e0 == 1.570_796_326_794_896_3 { 0.999_999_999_999_999_9 } else { e0.sin() };
    let (s1, s2, s3) = (e1.sin(), e2.sin(), e3.sin());
    let v = s0 * cw - s1;
    let v2 = v * cw - s0;
    let w = s2 * cc - s3;
    let w2 = w * cc - s2;
    let x = fr * PI;
    let xm = x - PI;
    (
        [w as f32, s2 as f32, v as f32, s0 as f32],
        [w2 as f32, s3 as f32, v2 as f32, s1 as f32],
        [xm as f32, x as f32, (xm - PI) as f32, (x + PI) as f32],
    )
}

#[derive(Clone, Copy)]
struct Reader {
    base: u32,
    taps: i32,
    c80: f64,
    cw: f64,
    cutoff: f64,
    cc: f64,
    speed: Follower,
}

impl Default for Reader {
    fn default() -> Self {
        Self { base: 0, taps: 8, c80: 0.0, cw: 0.0, cutoff: PI, cc: -2.0, speed: Follower::default() }
    }
}

impl Reader {
    fn set_taps(&mut self, n: i32) {
        if self.taps == n {
            return;
        }
        self.taps = n;
        self.c80 = PI / n as f64;
        self.cw = self.c80.cos() * 2.0;
    }
    fn set_cutoff(&mut self, ratio: f64) {
        let a = ratio.abs();
        if a <= 1.0 {
            self.cutoff = PI;
            self.cc = -2.0;
        } else {
            self.cutoff = PI / a;
            self.cc = self.cutoff.cos() * 2.0;
        }
    }
}

/// The windowed-sinc read of one frame at float index `at` (the frame's left sample) + `fr`.
fn kernel(taps: i32, c80: f64, cutoff: f64, cw: f64, cc: f64, ring: &[f32], at: usize, fr: f64) -> (f32, f32) {
    let fr = if fr < 1e-25 { 1e-25 } else { fr };
    let (mut a, mut b, mut xx) = reader_setup(fr, c80, cutoff, cw, cc);
    let c = [cc as f32, cc as f32, cw as f32, cw as f32];
    let s = [-TWO_PI_F, TWO_PI_F, -TWO_PI_F, TWO_PI_F];
    let mut acc = [0.0f32; 4];
    let mut fwd = at + 2;
    let mut bwd = at - 2;
    let win = |h: f32| ((0.64 * h) * h + h) + 0.36;
    for _ in 0..taps / 2 {
        let mut r = [0.0f32; 4];
        let mut a0 = [0.0f32; 4];
        for j in 0..4 {
            let rr = 1.0 / xx[j];
            r[j] = (rr + rr) - (xx[j] * rr) * rr;
            a0[j] = a[j];
            a[j] = b[j];
            b[j] = b[j] * c[j] - a0[j];
            xx[j] += s[j];
        }
        let q0 = (a0[0] * r[0]) * win(a0[2]);
        let q1 = (a0[1] * r[1]) * win(a0[3]);
        acc[0] += q0 * ring[fwd];
        acc[1] += q0 * ring[fwd + 1];
        acc[2] += q1 * ring[bwd + 2];
        acc[3] += q1 * ring[bwd + 3];
        let mut a1 = [0.0f32; 4];
        for j in 0..4 {
            a1[j] = a[j];
            a[j] = b[j];
            b[j] = b[j] * c[j] - a1[j];
        }
        let q0 = (a1[0] * r[2]) * win(a1[2]);
        let q1 = (a1[1] * r[3]) * win(a1[3]);
        acc[0] += q0 * ring[fwd + 2];
        acc[1] += q0 * ring[fwd + 3];
        acc[2] += q1 * ring[bwd];
        acc[3] += q1 * ring[bwd + 1];
        fwd += 4;
        bwd = bwd.wrapping_sub(4);
    }
    ((acc[2] + acc[0]) * 0.5, (acc[3] + acc[1]) * 0.5)
}

#[derive(Clone, Copy)]
struct Kind {
    current: i32,
    requested: i32,
    pending_index: i32,
    pending_time: i32,
    player: Player,
    attack_comp: f64,
}

impl Default for Kind {
    fn default() -> Self {
        Self { current: -1, requested: 0, pending_index: 0, pending_time: INT_MAX, player: Player::default(), attack_comp: 0.0 }
    }
}

struct Engine {
    st: State,
    fs: i32,
    tempo: f32,
    sync_ticks: [i32; 6],
    spb: f64,
    span: f64,
    step: f64,
    kinds: [Kind; 2],
    p: [i32; 9],
    tension_k: f32,
    tension_inv: f32,
    tension_ln: f32,
    vol_follow: [Follower; 2],
    attack_samples: f64,
    enabled: bool,
    reset_pending: bool,
    host_ticks: f64,
    last_l: f32,
    last_r: f32,
    ring: Vec<f32>,
    len: u32,
    write: u32,
    dirty: u32,
    reader: Reader,
    fade_reader: Reader,
    delay_buf: [f32; 30],
    delay_pos: usize,
    prev_pos: f64,
    click_off: [f32; 2],
    prev_out: [f32; 2],
    jump_level: f32,
    click_decay: f32,
    fade_len: i32,
    fade_left: i32,
    fade_span: f64,
    quality: i32,
    hold_mask: i32,
    hold_time: i32,
    hold_sync: usize,
    hold_base: i32,
    saved_base: i32,
    frozen: bool,
    dc_s: [f64; 2],
    dc_v: [f64; 2],
    dc_c2: f32,
    dc_c1: f32,
    scratch_state: [f64; 3],
    scratch_up: f64,
    scratch_down: f64,
    pos: Vec<f64>,
    pos_copy: Vec<f64>,
    cutoffs: Vec<f64>,
    ccs: Vec<f64>,
    gain: Vec<f32>,
    spd: Vec<f32>,
    time_l: Vec<f32>,
    time_r: Vec<f32>,
    old_l: Vec<f32>,
    old_r: Vec<f32>,
    dry_l: Vec<f32>,
    dry_r: Vec<f32>,
}

impl Engine {
    fn new(st: State) -> Self {
        let mut e = Self {
            st,
            fs: 44100,
            tempo: 120.0,
            sync_ticks: [0, PPQ / 4, PPQ / 2, PPQ, PPQ * 2, PPQ * 4],
            spb: 0.0,
            span: 0.0,
            step: 0.0,
            kinds: [Kind::default(); 2],
            p: [0; 9],
            tension_k: 0.0,
            tension_inv: 0.0,
            tension_ln: 0.0,
            vol_follow: [Follower::default(); 2],
            attack_samples: 0.0,
            enabled: false,
            reset_pending: false,
            host_ticks: 0.0,
            last_l: 0.0,
            last_r: 0.0,
            ring: Vec::new(),
            len: 0,
            write: 0,
            dirty: 0,
            reader: Reader::default(),
            fade_reader: Reader::default(),
            delay_buf: [0.0; 30],
            delay_pos: 0,
            prev_pos: 0.0,
            click_off: [0.0; 2],
            prev_out: [0.0; 2],
            jump_level: 0.0,
            click_decay: 0.0,
            fade_len: 44,
            fade_left: 0,
            fade_span: 0.0,
            quality: 8,
            hold_mask: 0,
            hold_time: INT_MAX,
            hold_sync: 5,
            hold_base: 0,
            saved_base: 0,
            frozen: false,
            dc_s: [0.0; 2],
            dc_v: [0.0; 2],
            dc_c2: 0.0,
            dc_c1: 0.96,
            scratch_state: [0.0; 3],
            scratch_up: 0.0,
            scratch_down: 0.0,
            pos: Vec::new(),
            pos_copy: Vec::new(),
            cutoffs: Vec::new(),
            ccs: Vec::new(),
            gain: Vec::new(),
            spd: Vec::new(),
            time_l: Vec::new(),
            time_r: Vec::new(),
            old_l: Vec::new(),
            old_r: Vec::new(),
            dry_l: Vec::new(),
            dry_r: Vec::new(),
        };
        e.load_params();
        e
    }

    fn load_params(&mut self) {
        self.p = self.st.params;
        for k in 0..2 {
            self.kinds[k].requested = self.p[k].clamp(0, SLOTS as i32 - 1);
        }
        self.hold_mask = 0;
        self.set_tension();
    }

    fn slot(&self, kind: usize, index: i32) -> &Slot {
        &self.st.slots[kind * SLOTS + index.clamp(0, SLOTS as i32 - 1) as usize]
    }
    fn current_slot(&self, kind: usize) -> &Slot {
        self.slot(kind, self.kinds[kind].current.max(0))
    }
    fn host_pos(&self) -> i32 {
        envmap::round_even(self.host_ticks) as i32
    }

    fn timing(&mut self) {
        self.spb = ((self.fs * 240) as f32 / self.tempo) as f64;
        let old_span = self.span;
        self.span = self.spb * 2.0;
        self.step = 4.0 / self.spb;
        let l = self.len as i64;
        let mut d = envmap::round_even(self.span + 0.5) + 15;
        if d < 16 {
            d = 15;
        }
        if d > l - 15 {
            d = l - 15;
        }
        let new_base = (l + ((self.write as i64 - d) + 2 * l) % l) as u32;
        if self.enabled && old_span > 0.0 && (self.span - old_span).abs() > 8.0 {
            self.fade_reader.base = self.reader.base % self.len + self.len;
            self.fade_span = old_span;
            self.fade_left = self.fade_len;
        }
        self.reader.base = new_base;
        self.saved_base = new_base as i32;
    }

    fn set_followers(&mut self) {
        let inv = 1.0 / 2f64.sqrt();
        self.attack_samples = follower_ms(self.p[4] as f32) * 0.001 * self.fs as f64;
        let comp = self.attack_samples * self.st.options[5] as i8 as f64;
        self.kinds[0].attack_comp = comp;
        self.kinds[1].attack_comp = comp;
        let rel = follower_ms(self.p[5] as f32) * 0.001 * self.fs as f64 * 2.0;
        for f in &mut self.vol_follow {
            f.set(self.attack_samples * inv, rel * inv);
        }
    }

    fn set_click_reduction(&mut self) {
        let opt = (self.st.options[8] as usize).min(2);
        const CLICK_MS: [f32; 3] = [25.0, 25.0, 35.0];
        const SPEED_MS: [f32; 3] = [1.0, 1.0, 5.0];
        self.click_decay = (0.01f64.ln() / (CLICK_MS[opt] as f64 * 0.001 * self.fs as f64)).exp() as f32;
        let sm = SPEED_MS[opt] as f64 * 0.001 * self.fs as f64;
        self.reader.speed.set(sm, sm);
    }

    fn set_tension(&mut self) {
        let mag = ((self.p[6] as f32 * 0.00390625) as f64).abs() as f32 as f64;
        let mut k = ((mag * 1001f64.ln()).exp() - 1.0) as f32;
        k *= self.p[6].signum() as f32;
        self.tension_k = k;
        if k != 0.0 {
            self.tension_inv = (1.0 / (k as f64).abs()) as f32;
            self.tension_ln = ((k as f64).abs() + 1.0).ln() as f32;
        }
    }

    /// Allocates the ring and the block buffers (not on the audio thread).
    fn prepare(&mut self, fs: i32) {
        self.fs = fs;
        self.scratch_up = (0.01f64.ln() / (0.2 * fs as f64 / 3f64.sqrt())).exp();
        self.scratch_down = (0.01f64.ln() / (0.3 * fs as f64 / 3f64.sqrt())).exp();
        self.scratch_state = [0.0; 3];
        // ring: three bars at 10 BPM plus margins
        let d = ((fs * 240) as f32 / 10.0) as f64;
        let size = envmap::round_even(d * 2.0 + d) + 16;
        self.len = (size + 32 + 8192) as u32;
        let want = (self.len as usize + 2 * GUARD) * 2;
        if self.ring.len() != want {
            self.ring = vec![0.0; want];
        } else {
            self.ring.fill(0.0);
        }
        self.write = (size + 16) as u32;
        self.dirty = 0;
        let cap = MAX_BLOCK + 8;
        for v in [&mut self.pos, &mut self.pos_copy, &mut self.cutoffs, &mut self.ccs] {
            *v = vec![0.0; cap];
        }
        for v in [&mut self.gain, &mut self.spd, &mut self.time_l, &mut self.time_r, &mut self.old_l, &mut self.old_r, &mut self.dry_l, &mut self.dry_r] {
            *v = vec![0.0; cap];
        }
        self.reader.taps = 0;
        self.reader.set_taps(8);
        self.fade_reader.taps = 0;
        self.fade_reader.set_taps(16);
        self.reader.set_cutoff(1.0);
        self.fade_reader.set_cutoff(1.0);
        self.fade_len = envmap::round_even(fs as f64 * 0.001).max(1) as i32;
        self.jump_level = (fs as f64 * 0.002) as f32;
        self.set_click_reduction();
        self.dc_c2 = (44100.0 / fs as f64 * 2.2834999999999997e-05) as f32;
        self.span = 0.0;
        self.enabled = false;
        self.timing();
        self.set_followers();
        self.quality = if self.st.options[6] != 0 { 16 } else { 8 };
    }

    fn sync_time(&self, combo: i32) -> i32 {
        if combo <= 0 || combo > 5 {
            return INT_MAX;
        }
        let period = self.sync_ticks[combo as usize] as i64;
        let p = self.host_pos() as i64;
        (((p + period - 1) / period) * period) as i32
    }

    fn switch_slot(&mut self, kind: usize, mut index: i32, cascade: bool) {
        let old_link = self.kinds[kind].current >= 0 && self.current_slot(kind).link;
        if kind == 1 && self.kinds[0].current >= 0 && self.current_slot(0).link {
            index = self.kinds[0].current;
            self.kinds[1].pending_time = INT_MAX;
        }
        self.kinds[kind].current = index.clamp(0, SLOTS as i32 - 1);
        let si = kind * SLOTS + self.kinds[kind].current as usize;
        let (hold, position_sync, one_shot, link) = {
            let s = &self.st.slots[si];
            (s.hold, s.position_sync, s.one_shot, s.link)
        };
        self.kinds[kind].player.reset(&self.st.slots[si].points);
        let bit = 2 << kind;
        if hold < 1 {
            let before = self.hold_mask;
            self.hold_mask &= !bit;
            if before > 0 && self.hold_mask == 0 {
                self.hold_time = HOLD_NOW;
            }
        } else {
            self.hold_mask |= bit;
            if self.hold_time == INT_MAX {
                self.hold_time = if hold == 1 { HOLD_NOW } else { self.host_pos() + self.sync_ticks[self.hold_sync] };
            }
        }
        let mut phase = 0.0;
        if position_sync > 0 && position_sync <= 5 {
            let period = self.sync_ticks[position_sync as usize];
            let p = self.host_pos() as f64;
            let mut t = p;
            if self.hold_mask > 0 && self.hold_time != INT_MAX {
                t = 0.0;
                if self.hold_time != HOLD_NOW {
                    t = (p + (PPQ << 8) as f64) - self.hold_time as f64;
                }
            }
            if t > 0.0 {
                let whole = (t / period as f64) as i64;
                phase = (t - (whole * period as i64) as f64) / PPQ as f64;
            }
        }
        let adv = phase + self.kinds[kind].attack_comp * self.step;
        let mut pl = self.kinds[kind].player;
        pl.advance(&self.st.slots[si].points, adv);
        self.kinds[kind].player = pl;
        if one_shot {
            self.kinds[kind].pending_index = 0;
            self.kinds[kind].pending_time = self.host_pos() + self.sync_ticks[5];
        }
        if cascade && (link || old_link) {
            let r = self.kinds[1].requested;
            self.switch_slot(1, r, false);
        }
    }

    fn request_slot(&mut self, kind: usize, index: i32) {
        let index = index.clamp(0, SLOTS as i32 - 1);
        if self.kinds[kind].requested == index {
            return;
        }
        self.kinds[kind].requested = index;
        if !self.enabled {
            return;
        }
        if kind == 1 && self.kinds[0].current >= 0 && self.current_slot(0).link {
            return;
        }
        let t = self.sync_time(self.slot(kind, index).trigger_sync);
        self.kinds[kind].pending_time = t;
        if t == INT_MAX {
            self.switch_slot(kind, index, true);
        } else {
            self.kinds[kind].pending_index = index;
        }
    }

    fn resync(&mut self) {
        if self.frozen {
            self.reader.base = self.saved_base as u32;
        }
        self.frozen = false;
        self.hold_time = INT_MAX;
        if self.hold_mask > 0 {
            self.hold_time = self.host_pos() + self.sync_ticks[self.hold_sync];
        }
        self.kinds[0].pending_time = INT_MAX;
        self.kinds[1].pending_time = INT_MAX;
        let (a, b) = (self.kinds[0].requested, self.kinds[1].requested);
        self.switch_slot(0, a, true);
        self.switch_slot(1, b, true);
    }

    fn start(&mut self, ticks: f64) {
        self.host_ticks = ticks;
        if self.enabled {
            return;
        }
        self.enabled = true;
        self.dc_s = [0.0; 2];
        self.dc_v = [0.0; 2];
        self.clear_ring();
        self.delay_buf = [0.0; 30];
        self.reset_pending = true;
        self.prev_pos = 0.0;
        self.reader.speed.state = 1.0;
        self.click_off = [0.0; 2];
        self.prev_out = [0.0; 2];
        self.last_l = 0.0;
        self.last_r = 0.0;
        self.fade_left = 0;
        self.resync();
    }

    fn stop(&mut self) {
        if !self.enabled {
            return;
        }
        self.enabled = false;
        self.clear_ring();
        self.fade_left = 0;
        self.hold_mask &= 1;
        self.hold_time = INT_MAX;
        for k in &mut self.kinds {
            k.current = -1;
            k.pending_time = INT_MAX;
        }
    }

    fn set_param(&mut self, index: usize, raw: i32) {
        if index > 8 {
            return;
        }
        let old = self.p[index];
        self.p[index] = raw;
        match index {
            0 | 1 => self.request_slot(index, raw),
            4 | 5 => self.set_followers(),
            6 => self.set_tension(),
            7 => {
                if (old > 0) != (raw > 0) {
                    self.hold_mask = (self.hold_mask & !1) | (raw > 0) as i32;
                    if self.hold_time == INT_MAX {
                        self.hold_time = self.sync_time(self.hold_sync as i32);
                    }
                }
            }
            _ => {}
        }
    }

    fn frame(&self, i: u32) -> usize {
        2 * (i as usize + GUARD)
    }

    fn clear_ring(&mut self) {
        if self.ring.is_empty() {
            return;
        }
        let l = self.len;
        if self.dirty >= l {
            self.ring.fill(0.0);
        } else if self.dirty > 0 {
            let first = (self.write + l - self.dirty) % l;
            let tail = self.dirty.min(l - first);
            let a = self.frame(first);
            self.ring[a..a + 2 * tail as usize].fill(0.0);
            let b = self.frame(0);
            self.ring[b..b + 2 * (self.dirty - tail) as usize].fill(0.0);
            self.ring[..2 * GUARD].fill(0.0);
            let n = self.ring.len();
            self.ring[n - 2 * GUARD..].fill(0.0);
        }
        self.dirty = 0;
    }

    fn write_ring(&mut self, l: &[f32], r: &[f32]) {
        for i in 0..l.len() {
            let f = self.frame(self.write);
            self.ring[f] = l[i];
            self.ring[f + 1] = r[i];
            self.write += 1;
            if self.write >= self.len {
                self.write = 0;
            }
        }
        self.dirty = self.len.min(self.dirty + l.len() as u32);
        // guard frames: the first frames repeated after the end, the last ones before the start
        let (end, start, last) = (self.frame(self.len), self.frame(0), self.frame(self.len - GUARD as u32));
        self.ring.copy_within(start..start + 2 * GUARD, end);
        self.ring.copy_within(last..last + 2 * GUARD, 0);
    }

    /// Positions (samples relative to the reader's moving base) to output frames.
    fn read(&mut self, fade: bool, n: usize, per_sample: bool) {
        let len = self.len as u64;
        for i in 0..n {
            let p = if fade { self.pos_copy[i] } else { self.pos[i] };
            let ip = p as i64;
            let fr = p - ip as f64;
            let rd = if fade { &mut self.fade_reader } else { &mut self.reader };
            let idx = ((rd.base as u64).wrapping_add(ip as u64) % len) as u32;
            rd.base = rd.base.wrapping_add(1);
            if per_sample {
                rd.cutoff = self.cutoffs[i];
                rd.cc = self.ccs[i];
            }
            let rd = *rd;
            let at = self.frame(idx);
            let (ol, or) = kernel(rd.taps, rd.c80, rd.cutoff, rd.cw, rd.cc, &self.ring, at, fr);
            if fade {
                self.old_l[i] = ol;
                self.old_r[i] = or;
            } else {
                self.time_l[i] = ol;
                self.time_r[i] = or;
            }
        }
    }

    fn process(&mut self, l: &mut [f32], r: &mut [f32], ticks: f64) {
        self.host_ticks = ticks;
        let n = l.len();
        if !self.enabled {
            if self.last_l != 0.0 || self.last_r != 0.0 {
                let last = (n.max(2) - 1) as f64;
                for i in 0..n {
                    let w = (((i as f64 * PI / last).cos() + 1.0) * 0.5) as f32;
                    l[i] = (l[i] as f64 * (1.0 - w as f64) + (self.last_l * w) as f64) as f32;
                    r[i] = (r[i] as f64 * (1.0 - w as f64) + (self.last_r * w) as f64) as f32;
                }
                self.last_l = 0.0;
                self.last_r = 0.0;
            }
            return;
        }
        let mut at = 0;
        while n - at > MAX_BLOCK {
            self.block(&mut l[at..at + MAX_BLOCK], &mut r[at..at + MAX_BLOCK]);
            at += MAX_BLOCK;
            self.host_ticks += MAX_BLOCK as f64 * self.tempo as f64 / 60.0 * PPQ as f64 / self.fs as f64;
        }
        self.block(&mut l[at..], &mut r[at..]);
    }

    fn block(&mut self, l: &mut [f32], r: &mut [f32]) {
        let n = l.len();
        if n == 0 {
            return;
        }
        let now = self.host_pos() as f64;
        for k in 0..2 {
            if self.kinds[k].pending_time as f64 <= now {
                self.kinds[k].pending_time = INT_MAX;
                let i = self.kinds[k].pending_index;
                self.switch_slot(k, i, true);
            }
        }

        // hold / repeat
        let mut hold_start = false;
        let declick = self.st.options[8] != 0;
        if self.hold_time as f64 <= now {
            if self.hold_mask < 1 {
                if self.frozen {
                    self.frozen = false;
                    self.reader.base = self.saved_base as u32;
                    self.hold_time = INT_MAX;
                    hold_start = declick;
                }
            } else {
                if !self.frozen {
                    self.saved_base = self.reader.base as i32;
                    let len = envmap::round_even(self.spb * self.sync_ticks[self.hold_sync] as f64 / (PPQ << 2) as f64);
                    self.hold_base = (self.reader.base as i64 + self.len as i64 - len) as i32;
                    self.frozen = true;
                }
                self.reader.base = self.hold_base as u32;
                self.hold_time = (envmap::round_even(now) as i32).saturating_add(self.sync_ticks[self.hold_sync]);
                hold_start = declick;
            }
        }

        // the dry path is delayed by 15 frames; the input also feeds the buffer
        if !self.frozen {
            self.write_ring(l, r);
        }
        for i in 0..n {
            let d = 2 * self.delay_pos;
            self.dry_l[i] = self.delay_buf[d];
            self.dry_r[i] = self.delay_buf[d + 1];
            self.delay_buf[d] = l[i];
            self.delay_buf[d + 1] = r[i];
            self.delay_pos += 1;
            if self.delay_pos >= 15 {
                self.delay_pos = 0;
            }
        }
        self.reader.base = self.reader.base % self.len + self.len;

        let ts = self.kinds[0].current.max(0) as usize;
        let scratch = self.p[8] as f64 / 65536.0 - 1.0;
        let scratching = scratch != 0.0 || self.scratch_state.iter().any(|v| (v - scratch).abs() > 5.96e-8);
        let time_on = (!self.st.slots[ts].flat && self.p[2] != 0) || self.frozen || self.click_off[0] != 0.0 || self.click_off[1] != 0.0 || hold_start || scratching;
        let mut use_time = false;
        if time_on {
            let mut pl = self.kinds[0].player;
            pl.render64(&self.st.slots[ts].points, &mut self.pos[..n], self.step);
            self.kinds[0].player = pl;
            if scratching {
                for i in 0..n {
                    let mut x = scratch;
                    for stage in &mut self.scratch_state {
                        let c = if x > *stage { self.scratch_up } else { self.scratch_down };
                        *stage = x + c * (*stage - x);
                        x = *stage;
                    }
                    self.pos[i] = (self.pos[i] + x).max(0.0);
                }
            }
            let fading = self.fade_left > 0;
            if fading {
                self.pos_copy[..n].copy_from_slice(&self.pos[..n]);
            }
            for p in &mut self.pos[..n] {
                *p *= self.span;
            }
            if self.reset_pending {
                self.prev_pos = self.pos[0];
            }
            let mut per_sample = false;
            let mut taps = 8;
            if self.quality < 9 {
                if declick {
                    for i in 0..n {
                        let pv = self.pos[i];
                        self.spd[i] = (pv - self.prev_pos) as f32;
                        self.prev_pos = pv;
                    }
                    for v in &mut self.spd[..n] {
                        *v = (*v + 1.0).abs();
                    }
                }
                self.prev_pos = self.pos[n - 1];
                self.reader.set_cutoff(1.0);
            } else {
                for i in 0..n {
                    let pv = self.pos[i];
                    self.gain[i] = (pv - self.prev_pos) as f32;
                    self.prev_pos = pv;
                }
                for v in &mut self.gain[..n] {
                    *v = (*v + 1.0).abs();
                }
                if declick {
                    self.spd[..n].copy_from_slice(&self.gain[..n]);
                }
                self.reader.speed.run(&mut self.gain[..n]);
                let (mut mn, mut mx) = (self.gain[0], self.gain[0]);
                for &g in &self.gain[1..n] {
                    mn = mn.min(g);
                    mx = mx.max(g);
                }
                let eps = 5.960_464_48e-08f32;
                per_sample = eps + 1.0 < mx;
                if !per_sample {
                    self.reader.set_cutoff(1.0);
                    taps = if 1.0 - eps <= mn { 8 } else { 16 };
                } else {
                    taps = 16;
                    for i in 0..n {
                        let sp = self.gain[i].max(1.0) as f64;
                        self.cutoffs[i] = PI / sp;
                        self.ccs[i] = self.cutoffs[i].cos() * 2.0;
                    }
                }
            }
            self.reader.set_taps(taps);
            self.read(false, n, per_sample);
            if fading {
                for p in &mut self.pos_copy[..n] {
                    *p *= self.fade_span;
                }
                self.read(true, n, per_sample);
                let len = self.fade_len.min(n as i32) as f64;
                for i in 0..n {
                    let w = (i as f64 / len).clamp(0.0, 1.0);
                    let o = 1.0 - w;
                    self.time_l[i] = (self.time_l[i] as f64 * w + self.old_l[i] as f64 * o) as f32;
                    self.time_r[i] = (self.time_r[i] as f64 * w + self.old_r[i] as f64 * o) as f32;
                }
                self.fade_left = 0;
            }
            if declick {
                if hold_start {
                    self.spd[0] = self.jump_level * 2.0;
                }
                let lim = self.jump_level.to_bits() as i32;
                for i in 0..n {
                    if lim < self.spd[i].to_bits() as i32 {
                        self.click_off[0] = (self.click_off[0] + self.prev_out[0]) - self.time_l[i];
                        self.click_off[1] = (self.click_off[1] + self.prev_out[1]) - self.time_r[i];
                    }
                    self.prev_out = [self.time_l[i], self.time_r[i]];
                    self.time_l[i] += self.click_off[0];
                    self.time_r[i] += self.click_off[1];
                    self.click_off[0] *= self.click_decay;
                    self.click_off[1] *= self.click_decay;
                }
                for v in &mut self.click_off {
                    if v.to_bits().wrapping_mul(2) < 5.960_464_48e-08f32.to_bits().wrapping_mul(2) {
                        *v = 0.0;
                    }
                }
            }
            if self.p[2] != 256 {
                let m = self.p[2] as f32 * 0.00390625;
                for i in 0..n {
                    self.time_l[i] = self.time_l[i] * m + self.dry_l[i] * (1.0 - m);
                    self.time_r[i] = self.time_r[i] * m + self.dry_r[i] * (1.0 - m);
                }
            }
            use_time = true;
        } else {
            let mut pl = self.kinds[0].player;
            pl.advance(&self.st.slots[ts].points, n as f64 * self.step);
            self.kinds[0].player = pl;
            self.prev_pos = self.span;
            self.reader.base = self.reader.base.wrapping_add(n as u32);
            self.fade_left = 0;
        }

        // volume
        let vs = SLOTS + self.kinds[1].current.max(0) as usize;
        let mut pl = self.kinds[1].player;
        if !self.st.slots[vs].flat && self.p[3] != 0 {
            pl.render32(&self.st.slots[vs].points, &mut self.gain[..n], self.step);
            if self.tension_k != 0.0 {
                let rising = self.tension_k.to_bits() & 0x8000_0000 == 0;
                for g in &mut self.gain[..n] {
                    let mut x = *g;
                    if rising {
                        x = 1.0 - x;
                    }
                    x *= self.tension_ln;
                    x = exp11(x) + -1.0;
                    x *= self.tension_inv;
                    if rising {
                        x = 1.0 - x;
                    }
                    *g = x;
                }
            }
            if self.p[3] != 256 {
                let m = self.p[3] as f32 * 0.00390625;
                for g in &mut self.gain[..n] {
                    *g = *g * m + (1.0 - m);
                }
            }
        } else {
            pl.advance(&self.st.slots[vs].points, n as f64 * self.step);
            self.gain[..n].fill(1.0);
        }
        self.kinds[1].player = pl;
        if self.reset_pending {
            for f in &mut self.vol_follow {
                f.state = self.gain[0] as f64;
            }
        }
        // (FL runs both followers over the same gains: the second smooths the first's output)
        for f in &mut self.vol_follow {
            f.run(&mut self.gain[..n]);
        }
        for i in 0..n {
            let g = self.gain[i];
            let (ol, or) = if use_time { (self.time_l[i], self.time_r[i]) } else { (self.dry_l[i], self.dry_r[i]) };
            l[i] = g * ol;
            r[i] = g * or;
        }
        if self.st.options[4] != 0 {
            let (c2, c1) = (self.dc_c2 as f64, self.dc_c1 as f64);
            for (c, x) in [&mut *l, &mut *r].into_iter().enumerate() {
                for v in x.iter_mut() {
                    let xv = *v as f64;
                    self.dc_v[c] += (xv - self.dc_s[c]) * c2;
                    self.dc_s[c] += self.dc_v[c];
                    self.dc_v[c] *= c1;
                    *v = (xv - self.dc_s[c]) as f32;
                }
            }
            for c in 0..2 {
                for s in [&mut self.dc_v[c], &mut self.dc_s[c]] {
                    if s.abs() <= 5.960_464_48e-08 {
                        *s = 0.0;
                    }
                }
            }
        }
        self.last_l = l[n - 1];
        self.last_r = r[n - 1];
        self.reset_pending = false;
    }
}

// ------------------------------------------------------------------------------ the device

struct Timebender {
    engine: Engine,
    prepared: bool,
    raw: [i32; 9],
    current: [i32; 2],
    midi: MidiSlots,
    key_held: Vec<bool>,
    expected: f64,
}

impl Timebender {
    fn new() -> Self {
        let mut s = Self { engine: Engine::new(factory_state()), prepared: false, raw: [0; 9], current: [0; 2], midi: MidiSlots::new(), key_held: vec![false; 2 * SLOTS], expected: 0.0 };
        s.take_state();
        s
    }

    fn take_state(&mut self) {
        self.raw = self.engine.st.params;
        self.current = [self.raw[0], self.raw[1]];
        for (k, h) in self.key_held.iter_mut().enumerate() {
            *h = self.engine.st.slots[k].key_held;
        }
        self.midi.clear();
    }
}

impl Dsp for Timebender {
    fn reset(&mut self, sr: f32) {
        self.engine.stop();
        self.engine.prepare(sr.max(1.0).round() as i32);
        self.prepared = true;
    }

    fn load_data(&mut self, data: &[u8]) {
        let st = parse_state(data).unwrap_or_else(factory_state);
        self.engine.stop();
        self.engine.st = st;
        self.engine.load_params();
        if self.prepared {
            self.engine.set_followers();
            self.engine.set_click_reduction();
            self.engine.quality = if self.engine.st.options[6] != 0 { 16 } else { 8 };
        }
        self.take_state();
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        let [l, r] = output;
        let n = l.len().min(r.len());
        l[..n].copy_from_slice(&input[0][..n]);
        r[..n].copy_from_slice(&input[1][..n]);
        if !self.prepared || n == 0 {
            return;
        }
        for i in 0..9 {
            let v = (cx.p.get(i).copied().unwrap_or(0.0).round() as i32).clamp(RAW_MIN[i], RAW_MAX[i]);
            if v != self.raw[i] {
                self.raw[i] = v;
                if i < 2 && v == self.current[i] {
                    continue;
                }
                self.engine.set_param(i, v);
                if i < 2 {
                    self.current[i] = v;
                }
            }
        }
        // MIDI notes pick slots as a click in FL's grids does (at the start of the block)
        if self.engine.st.midi_trigger {
            for e in events {
                let kind = e.status & 0xF0;
                if kind != 0x90 && kind != 0x80 {
                    continue;
                }
                let on = kind == 0x90 && e.d2 > 0;
                if let Some((k, slot)) = self.midi.note(on, e.status & 15, e.d1, self.current, &self.key_held) {
                    self.current[k] = slot as i32;
                    self.engine.set_param(k, slot as i32);
                }
            }
        }
        let t = cx.transport;
        let bpm = if t.bpm > 0.0 { t.bpm.max(10.0) } else { 120.0 };
        if bpm as f32 != self.engine.tempo {
            self.engine.tempo = bpm as f32;
            self.engine.timing();
        }
        let ticks = t.beat * PPQ as f64;
        if !t.playing {
            self.engine.stop();
        } else if !self.engine.enabled {
            self.engine.start(ticks);
        } else if (ticks - self.expected).abs() > 1.0 {
            self.engine.host_ticks = ticks;
            self.engine.resync();
        }
        self.expected = ticks + n as f64 * bpm / 60.0 * PPQ as f64 / cx.sr.max(1.0) as f64;
        self.engine.process(&mut l[..n], &mut r[..n], ticks);
    }
}

#[cfg(test)]
mod tests {
    use crate::plugins::builtin::tests::{render_playing, rms, sine};

    fn zero_crossings(x: &[f32]) -> usize {
        x.windows(2).filter(|w| (w[0] < 0.0) != (w[1] < 0.0)).count()
    }

    /// Slot 1 of both kinds passes the sine (15 frames late); "Half speed" (time slot 8) drops
    /// the pitch an octave over the bar; "Mute" (volume slot 23) silences it; all finite.
    #[test]
    fn timebender_plays_slots() {
        let input = sine(440.0, 2.0, 0.5, 48000);
        let out = render_playing("karvus.timebender", &[], &input, 120.0);
        let a = &out.channels[0][4800..48000];
        assert!(out.channels[0].iter().all(|x| x.is_finite()));
        let err = a.iter().zip(&input.channels[0][4800 - 15..48000 - 15]).fold(0.0f32, |m, (x, y)| m.max((x - y).abs()));
        assert!(err < 1e-3, "slot 1 changes the signal by {err}");

        // 120 BPM: one bar = 2 s; read the second beat
        let out = render_playing("karvus.timebender", &[("Time slot", 7.0)], &input, 120.0);
        let half = &out.channels[0][24000..48000];
        let zc = zero_crossings(half) as f32 / 0.5;
        assert!((zc / 2.0 - 220.0).abs() < 15.0, "half speed: {} Hz", zc / 2.0);
        assert!(out.channels[0].iter().all(|x| x.is_finite()));

        let out = render_playing("karvus.timebender", &[("Volume slot", 22.0)], &input, 120.0);
        assert!(rms(&out.channels[0][24000..]) < 1e-3, "mute slot");
    }

    /// The stopped transport passes the signal unchanged.
    #[test]
    fn timebender_stopped_passes() {
        let input = sine(440.0, 0.5, 0.5, 48000);
        let mut p = crate::plugins::builtin::create("karvus.timebender", 48000.0).unwrap();
        let out = p.process(&input, 0.0).unwrap();
        let err = out.channels[0].iter().zip(&input.channels[0]).fold(0.0f32, |m, (x, y)| m.max((x - y).abs()));
        assert!(err < 1e-6);
    }

    /// FL's state (version 8, as LYNX writes it) parses to its controls and slots; the factory
    /// bank names its slots.
    #[test]
    fn timebender_state() {
        let st = super::factory_state();
        assert_eq!(st.slots[7].name, "Half speed");
        assert!(st.slots[0].flat && !st.slots[7].flat);
        // a minimal state: version 8, the 9 controls, 9 option bytes, 72 flat slots
        let mut d = Vec::new();
        d.extend(0x0008_0003i32.to_le_bytes());
        for v in [3i32, 5, 200, 256, 1765, 5000, 0, 0, 65536] {
            d.extend(v.to_le_bytes());
        }
        d.extend([0u8, 0, 0, 0, 0, 0, 1, 1, 1]);
        for _ in 0..72 {
            d.push(0);
            for v in [5i32, 5, 0] {
                d.extend(v.to_le_bytes());
            }
            d.extend([0u8, 0, 0]);
            for v in [3i32, 3, 2] {
                d.extend(v.to_le_bytes());
            }
            for x in [0.0f64, 4.0] {
                d.extend(x.to_le_bytes());
                d.extend(1.0f64.to_le_bytes());
                d.extend(0f32.to_le_bytes());
                d.extend([2u8, 0, 0, 0]);
            }
            d.extend([0u8; 20]);
        }
        let (id, p) = super::super::from_state("Gross Beat", &d).unwrap();
        assert_eq!(id, "karvus.timebender");
        assert_eq!(p, vec![3.0, 5.0, 200.0, 256.0, 1765.0, 5000.0, 0.0, 0.0, 65536.0]);
        let s = super::parse_state(&d).unwrap();
        assert!(s.slots.iter().all(|s| s.flat));
        assert_eq!(super::super::data_from_state("Gross Beat", &d), d);
    }
}
