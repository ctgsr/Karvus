// SPDX-License-Identifier: AGPL-3.0-or-later
//! Raster: an image played as a spectrogram, compatible with FL Studio's BeepMap. Ported from
//! LYNX SHARE (src/core/BeepMap.cpp, default picture after src/core/BeepMapBank.cpp,
//! AGPL-3.0-or-later, © the LYNX SHARE authors), a clean-room rebuild.
//!
//! One sine oscillator per pixel row (the top row is the highest), the columns played left to
//! right, each lasting "Length". A pixel's red is the row's left level, green its right level
//! (scaled by 1 / (255·√height)); with "Use blue" the blue narrows the row's pitch step.
//! "Scale" maps rows to pitch: cents around the note (span = "Frequency"), Hz around the note,
//! or harmonics of the note two octaves down (with a roll-off above "Frequency"). Levels ramp
//! across each column; "Grainy" multiplies each column by one sine cycle; "Loop" restarts the
//! image, otherwise the note ends after the last column; "Widen" gives the right channel random
//! phases. Then FL's channel voice processor (`voice.rs`: envelopes, filter, pan law).
//!
//! The picture is the device's data block: an FL BeepMap state (version, settings, channel
//! snapshot, the bitmap as an uncompressed 24 / 32-bit BMP). With none loaded it plays a
//! built-in additive saw picture. Not ported: other image formats, FL's own image scaler for
//! pictures taller than "Max height" (rows are picked by nearest neighbour here), FL's
//! process-wide random seed (phases differ from any given FL render).

use super::voice::{self, Proc, Settings, Ticks, ENV_P, SNAPSHOT};
use crate::dsp::effects::{choice, text, toggle, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::{MidiEvent, TUNING};

const OWN: usize = 8;
const SETTINGS: usize = 15;
const MAX_VOICES: usize = 64;
const MAX_ROWS: usize = 1024;
const BLOCK: usize = 512;
const LN2_CENTS: f64 = (std::f64::consts::LN_2 / 12.0) / 100.0;
/// 523.2511306…·2^32.
const C5_PHASE: f64 = 2247346493527.166;
const C5_HZ: f64 = 523.251130601197;

/// Samples per column for "Length" at a rate.
fn samples_per_column(len: i32, fs: i32) -> i32 {
    let x = (len as f64 / 4096.0) as f32;
    let e = (x as f64 * 33f64.ln()).exp();
    let steps = (((e - 1.0) as f32 * 256.0) as f64).round_ties_even() as i64;
    ((steps + 64) * fs as i64 / 44100).max(1) as i32
}

fn length_text(v: f32) -> String {
    let spc = samples_per_column(v.round() as i32, 44100);
    format!("{:.1} ms", spc as f64 / 44.1)
}

const SCALES: &[&str] = &["Log (cents)", "Linear (Hz)", "Harmonics"];

const fn own_params() -> [ParamDesc; OWN] {
    [
        text("Frequency", 24.0, 9600.0, 7200.0, |v| format!("{}", v.round() as i32)),
        text("Length", 0.0, 4096.0, 600.0, length_text),
        choice("Scale", SCALES, 2.0),
        toggle("Use blue", false),
        toggle("Grainy", false),
        toggle("Loop", true),
        toggle("Widen", false),
        text("Max height", 3.0, 999.0, 512.0, |v| format!("{} rows", v.round() as i32)),
    ]
}

static P: [ParamDesc; OWN + ENV_P.len()] = voice::env_params(own_params());

pub static RASTER: Desc = Desc {
    id: "karvus.raster",
    name: "Raster",
    category: "Synth",
    instrument: true,
    help: "Plays a picture as a spectrogram: one sine per pixel row, the columns left to right (red = left, green = right). Rows map to cents, Hz or harmonics of the note; loop, grainy and widen; a volume envelope and a channel filter on Mod X / Y. Pictures come from imported .flp projects (FL's BeepMap); with none it plays a built-in additive saw. C5 sounds at 523 Hz, like FL.",
    params: &P,
    meters: 0,
    scope: 0,
    new: || Box::new(Raster::new()),
};

fn i32_at(d: &[u8], o: usize) -> i32 {
    super::i32_at(d, o).unwrap_or(0)
}

/// A decoded picture: rows top to bottom, B, G, R per pixel.
struct Image {
    width: usize,
    height: usize,
    bgr: Vec<u8>,
}

/// An uncompressed 24 / 32-bit BMP (bottom-up or top-down).
fn decode_bmp(b: &[u8]) -> Option<Image> {
    let n = b.len();
    if n < 54 || b[0] != b'B' || b[1] != b'M' {
        return None;
    }
    let offset = i32_at(b, 10) as u32 as usize;
    let hdr = i32_at(b, 14) as u32 as usize;
    if hdr < 40 || 14 + hdr > n {
        return None;
    }
    let (w, h_raw) = (i32_at(b, 18), i32_at(b, 22));
    let bpp = (b[28] as i32) | (b[29] as i32) << 8;
    let comp = i32_at(b, 30) as u32;
    if w <= 0 || w > 1 << 16 || h_raw == 0 || (h_raw as i64).abs() > 1 << 16 || (bpp != 24 && bpp != 32) || !(comp == 0 || (comp == 3 && bpp == 32)) {
        return None;
    }
    let (w, h) = (w as usize, (h_raw as i64).unsigned_abs() as usize);
    let stride = (w * bpp as usize).div_ceil(32) * 4;
    if offset > n || stride * h > n - offset {
        return None;
    }
    let mut bgr = vec![0u8; 3 * w * h];
    let px = bpp as usize / 8;
    for y in 0..h {
        let src = if h_raw > 0 { h - 1 - y } else { y };
        let row = &b[offset + stride * src..];
        for x in 0..w {
            bgr[3 * (y * w + x)..3 * (y * w + x) + 3].copy_from_slice(&row[x * px..x * px + 3]);
        }
    }
    Some(Image { width: w, height: h, bgr })
}

/// FL's BeepMap state: the 15 settings, the channel snapshot (version 1), the bitmap.
fn parse(d: &[u8]) -> Option<([i32; SETTINGS], Option<[u8; SNAPSHOT]>, Image)> {
    if d.len() < 4 {
        return None;
    }
    let version = i32_at(d, 0);
    if !(0..=1).contains(&version) {
        return None;
    }
    let body = if version == 0 { 0x3c } else { 0x1a8 };
    if d.len() < 4 + body + 4 {
        return None;
    }
    let p: [i32; SETTINGS] = std::array::from_fn(|k| i32_at(d, 4 + 4 * k));
    let snap = (version == 1).then(|| d[4 + 0x3c..4 + 0x3c + SNAPSHOT].try_into().unwrap());
    let at = 4 + body;
    let len = i32_at(d, at);
    if len <= 0 || len as usize > d.len() - at - 4 {
        return None;
    }
    let img = decode_bmp(&d[at + 4..at + 4 + len as usize])?;
    if img.height <= 2 {
        return None;
    }
    Some((p, snap, img))
}

/// The built-in picture: LYNX's "Additive Saw" (64 rows, harmonic k of the note at 1/k, one
/// looped column, harmonics scale).
fn default_image() -> Image {
    let h = 64usize;
    let mut lv = vec![0.0f64; h];
    let mut k = 1;
    while 4 * k <= h {
        lv[h - 4 * k] = 1.0 / k as f64;
        k += 1;
    }
    // every column's levels add up to at most 0.55 (no clipping on its own)
    let sum: f64 = lv.iter().sum();
    let gain = (0.55 * (h as f64).sqrt() / sum).min(1.0);
    let mut bgr = vec![0u8; 3 * h];
    for y in 0..h {
        let v = ((lv[y] * gain).clamp(0.0, 1.0) * 255.0).round() as u8;
        bgr[3 * y + 1] = v;
        bgr[3 * y + 2] = v;
    }
    Image { width: 1, height: h, bgr }
}

#[derive(Clone, Copy)]
struct Row {
    phase: u32,
    offset_r: u32,
    inc: u32,
    freq: i32,
    amp_l: f32,
    amp_r: f32,
    d_l: f32,
    d_r: f32,
    t_l: f32,
    t_r: f32,
    w: i32,
    active: bool,
}

impl Default for Row {
    fn default() -> Self {
        Self { phase: 0, offset_r: 0, inc: 0, freq: 0, amp_l: 0.0, amp_r: 0.0, d_l: 0.0, d_r: 0.0, t_l: 0.0, t_r: 0.0, w: 256, active: false }
    }
}

#[derive(Clone, Copy, Default)]
struct Voice {
    cents: i32,
    column: i32,
    counter: i32,
    boundary: i32,
    grain_phase: u32,
    grain_inc: u32,
    ended: bool,
    fpitch: f32,
    fpitch_base: f32,
    fvol: f32,
    key: u8,
    proc: Proc,
}

fn flush(a: &mut f32) {
    if a.to_bits() & 0x7fff_ffff < 0x3380_0000 {
        *a = 0.0;
    }
}

struct Raster {
    img: Image,
    data_snap: [u8; SNAPSHOT],
    snap: [u8; SNAPSHOT],
    p: [i32; OWN],
    height: usize,
    fs: i32,
    sr: f64,
    rate: f32,
    spc: i32,
    inv_column: f32,
    level_scale: f32,
    seed: u32,
    settings: Settings,
    ppq: i32,
    tempo: f64,
    last: Vec<f32>,
    voices: Box<[Voice; MAX_VOICES]>,
    rows: Vec<Row>,
    used: [bool; MAX_VOICES],
    order: [usize; MAX_VOICES],
    count: usize,
    listed: bool,
    ticks: Ticks,
    tune: [f32; 128],
    bend: f32,
    buf_a: Vec<f32>,
    buf_b: Vec<f32>,
}

impl Raster {
    fn new() -> Self {
        voice::warm();
        let mut r = Self {
            img: default_image(),
            data_snap: voice::default_snapshot(),
            snap: voice::default_snapshot(),
            p: [0; OWN],
            height: 0,
            fs: 44100,
            sr: 44100.0,
            rate: 0.0,
            spc: 64,
            inv_column: 0.0,
            level_scale: 0.0,
            seed: 0,
            settings: Settings::default(),
            ppq: 96,
            tempo: 0.0,
            last: vec![f32::NAN; P.len()],
            voices: Box::new([Voice::default(); MAX_VOICES]),
            rows: vec![Row::default(); MAX_VOICES * MAX_ROWS],
            used: [false; MAX_VOICES],
            order: [0; MAX_VOICES],
            count: 0,
            listed: false,
            ticks: Ticks::default(),
            tune: [0.0; 128],
            bend: 0.0,
            buf_a: vec![0.0; 2 * BLOCK],
            buf_b: vec![0.0; 2 * BLOCK],
        };
        r.reset(44100.0);
        r
    }

    /// The rows the picture plays as ("Max height": taller pictures by nearest neighbour).
    fn rows_for(&self, max_h: i32) -> usize {
        let h = self.img.height;
        let eff = if h > max_h as usize && max_h > 2 { max_h as usize } else { h };
        eff.min(MAX_ROWS)
    }

    /// A pixel of the played picture (row r of `height`).
    fn pixel(&self, x: usize, r: usize) -> [u8; 3] {
        let sy = if self.height == self.img.height { r } else { r * self.img.height / self.height };
        let o = 3 * (sy * self.img.width + x);
        [self.img.bgr[o], self.img.bgr[o + 1], self.img.bgr[o + 2]]
    }

    fn update(&mut self, p: &[f32]) {
        for i in 0..OWN {
            self.p[i] = p[i].round() as i32;
        }
        let h = self.rows_for(self.p[7]);
        if h != self.height {
            self.count = 0;
            self.used = [false; MAX_VOICES];
            self.height = h;
        }
        self.spc = samples_per_column(self.p[1], self.fs);
        self.inv_column = (1.0 / self.spc as f64) as f32;
        self.level_scale = (1.0 / ((self.height as f64).sqrt() * 255.0)) as f32;
        for i in 0..self.count {
            self.voices[self.order[i]].cents = i32::MAX;
        }
        self.snap = self.data_snap;
        self.ppq = voice::apply_knobs(&mut self.snap, &p[OWN..]);
    }

    fn random(&mut self, range: u32) -> u32 {
        self.seed = self.seed.wrapping_mul(0x808_8405).wrapping_add(1);
        ((self.seed as u64 * range as u64) >> 32) as u32
    }

    fn remove_at(&mut self, i: usize) {
        if i >= self.count {
            return;
        }
        self.used[self.order[i]] = false;
        self.order.copy_within(i + 1..self.count, i);
        self.count -= 1;
    }

    fn trigger(&mut self, key: u8, vel: f32) {
        if self.count >= MAX_VOICES {
            self.remove_at(0);
        }
        let slot = (0..MAX_VOICES).find(|&s| !self.used[s]).unwrap_or(0);
        self.used[slot] = true;
        for r in 0..self.height {
            let mut o = Row { phase: self.random(0x100_0000) << 8, ..Default::default() };
            if self.p[6] != 0 {
                o.offset_r = self.random(0x100_0000) << 8;
            }
            self.rows[slot * MAX_ROWS + r] = o;
        }
        self.tune[key as usize] = 0.0;
        let pitch = 100.0 * (key as f32 - 60.0) + self.bend;
        let mut v = Voice { cents: i32::MAX, column: -1, key, fpitch: pitch, fpitch_base: pitch, fvol: voice::velocity_level(vel as f64), ..Default::default() };
        v.proc.init(&self.settings);
        self.voices[slot] = v;
        self.order[self.count] = slot;
        self.count += 1;
    }

    /// The rows' phase increments for the voice's pitch, by "Scale".
    fn increments(&mut self, slot: usize) {
        let height = self.height as i32;
        let h1 = height - 1;
        let cents = self.voices[slot].cents;
        let (p0, mode) = (self.p[0], self.p[2]);
        let rows = &mut self.rows[slot * MAX_ROWS..slot * MAX_ROWS + self.height];
        if mode == 0 {
            for (r, o) in rows.iter_mut().enumerate() {
                let d = ((r as i32 * 2 - h1).wrapping_mul(p0).wrapping_mul(o.w)) / (h1 * 0x200);
                let c = (cents.wrapping_sub(d) as i64).clamp(-4800, 4800);
                o.inc = (self.rate as f64 * (c as f64 * LN2_CENTS).exp()).round_ties_even() as i64 as u32;
            }
            return;
        }
        if mode != 1 && mode != 2 {
            return;
        }
        let quarter = self.fs / 4;
        let e = ((if mode == 1 { cents } else { cents.wrapping_sub(2400) }) as f64 * LN2_CENTS).exp();
        let mut base = (e * C5_HZ).round_ties_even();
        if (quarter as f64) < base {
            base = quarter as f64;
        }
        let hz = base as i32;
        let limit = if hz != 0 { (quarter / hz) * hz } else { quarter };
        let span = (p0 * 3) / 2;
        for (r, o) in rows.iter_mut().enumerate() {
            let f = if mode == 1 { hz - ((r as i32 * 2 - h1).wrapping_mul(span).wrapping_mul(o.w)) / (h1 * 0x200) } else { (height - r as i32).wrapping_mul(hz).wrapping_mul(9 - o.w / 32) };
            o.freq = f;
            let mut cl = f as i64;
            if cl < 0x29 {
                cl = 0x28;
            }
            if (limit as i64) < cl {
                cl = limit as i64;
            }
            o.inc = (((cl as u32 as u64) << 32) / self.fs as u32 as u64) as u32;
        }
    }

    /// A new column: the pixels' levels as ramp targets.
    fn column(&mut self, slot: usize) {
        let mut roll_off = i32::MAX;
        if self.p[2] == 2 {
            let x = (self.p[0] as f64 * 0.00010416666666666667) as f32;
            let e = (x as f64 * 11f64.ln()).exp();
            roll_off = (((e - 1.0) as f32) as f64 * 1102.5).round_ties_even() as i32;
        }
        let width = self.img.width as i32;
        let mut lit = self.height as i32;
        {
            let v = &mut self.voices[slot];
            if width <= v.column {
                if self.p[5] < 1 {
                    lit = -1;
                } else {
                    v.column = 0;
                }
                if width == 0 {
                    lit = -1;
                }
            }
        }
        let column = self.voices[slot].column.max(0) as usize;
        for r in 0..self.height {
            let px = if (r as i32) < lit { Some(self.pixel(column, r)) } else { None };
            let (scale, blue) = (self.level_scale, self.p[3] > 0);
            let o = &mut self.rows[slot * MAX_ROWS + r];
            flush(&mut o.amp_l);
            flush(&mut o.amp_r);
            o.w = 256;
            o.t_l = 0.0;
            o.t_r = 0.0;
            if let Some(px) = px {
                o.t_l = px[2] as f32 * scale;
                o.t_r = px[1] as f32 * scale;
                if blue {
                    o.w = 256 - px[0] as i32;
                }
            }
        }
        self.increments(slot);
        let inv = self.inv_column;
        for o in &mut self.rows[slot * MAX_ROWS..slot * MAX_ROWS + self.height] {
            if roll_off < o.freq {
                let g = ((1.0 - (o.freq - roll_off) as f64 * 0.0020833333333333333) as f32).max(0.0);
                o.t_l *= g;
                o.t_r *= g;
            }
            o.d_l = (o.t_l - o.amp_l) * inv;
            o.d_r = (o.t_r - o.amp_r) * inv;
            o.active = !(o.amp_l.to_bits() == 0 && o.amp_r.to_bits() == 0 && o.t_l.to_bits() == 0 && o.t_r.to_bits() == 0);
        }
        self.voices[slot].grain_inc = (0x1_0000_0000u64 / self.spc as u32 as u64) as u32;
    }

    /// The oscillator bank into buf_a (interleaved stereo); true once the image has played.
    fn voice_render(&mut self, slot: usize, n: usize) -> bool {
        let c = (self.voices[slot].fpitch as f64).round_ties_even() as i32;
        if c != self.voices[slot].cents {
            self.voices[slot].cents = c;
            self.increments(slot);
        }
        let sine = voice::sine_table();
        let end = self.voices[slot].counter + n as i32;
        let mut y0 = 0usize;
        while self.voices[slot].counter < end {
            if self.voices[slot].counter == self.voices[slot].boundary {
                self.voices[slot].boundary += self.spc;
                self.voices[slot].column += 1;
                self.column(slot);
            }
            let v = &mut self.voices[slot];
            let from = v.counter;
            let to = v.boundary.min(end);
            v.counter = to;
            let m = (to - from) as usize;
            let y = &mut self.buf_a[2 * y0..2 * (y0 + m)];
            for (r, o) in self.rows[slot * MAX_ROWS..slot * MAX_ROWS + self.height].iter_mut().enumerate() {
                if r > 0 && !o.active {
                    o.phase = o.phase.wrapping_add(o.inc.wrapping_mul(m as u32));
                    continue;
                }
                let (mut al, mut ar) = (o.amp_l as f64, o.amp_r as f64);
                let (sl, sr) = (o.d_l as f64, o.d_r as f64);
                let mut ph = o.phase;
                for i in 0..m {
                    let l = sine[(ph >> 18) as usize] as f64 * al;
                    let rr = sine[(ph.wrapping_add(o.offset_r) >> 18) as usize] as f64 * ar;
                    if r == 0 {
                        y[2 * i] = l as f32;
                        y[2 * i + 1] = rr as f32;
                    } else {
                        y[2 * i] = (l + y[2 * i] as f64) as f32;
                        y[2 * i + 1] = (rr + y[2 * i + 1] as f64) as f32;
                    }
                    al += sl;
                    ar += sr;
                    ph = ph.wrapping_add(o.inc);
                }
                o.phase = ph;
                o.amp_l = al as f32;
                o.amp_r = ar as f32;
            }
            if self.p[4] > 0 {
                let mut ph = v.grain_phase;
                for i in 0..m {
                    let t = sine[(ph >> 18) as usize];
                    y[2 * i] *= t;
                    y[2 * i + 1] *= t;
                    ph = ph.wrapping_add(v.grain_inc);
                }
                v.grain_phase = ph;
            }
            y0 += m;
        }
        (self.img.width as i32) < self.voices[slot].column
    }

    fn render(&mut self, l: &mut [f32], r: &mut [f32], tick: bool) {
        let n = l.len();
        if tick && self.listed {
            self.settings.advance_global();
        }
        if self.count > 0 {
            self.listed = true;
        }
        if self.height <= 2 {
            return;
        }
        for i in 0..self.count {
            let slot = self.order[i];
            {
                let s = self.settings;
                let v = &mut self.voices[slot];
                if tick || v.proc.first > 0 {
                    v.proc.control(&s);
                    v.fpitch = v.fpitch_base + v.proc.pitch;
                }
            }
            let done = self.voice_render(slot, n);
            let s = self.settings;
            let v = &mut self.voices[slot];
            let fvol = v.fvol;
            if v.proc.mix(&s, &mut self.buf_a[..2 * n], &mut self.buf_b[..2 * n], fvol, 0.0, l, r) || done {
                v.ended = true;
            }
        }
        for i in (0..self.count).rev() {
            if self.voices[self.order[i]].ended {
                self.remove_at(i);
            }
        }
    }

    fn repitch(&mut self, key: Option<u8>) {
        for i in 0..self.count {
            let v = &mut self.voices[self.order[i]];
            if key.is_none_or(|k| k == v.key) && !v.proc.released {
                let base = 100.0 * (v.key as f32 - 60.0) + self.tune[v.key as usize] + self.bend;
                v.fpitch += base - v.fpitch_base;
                v.fpitch_base = base;
            }
        }
    }

    fn event(&mut self, e: &MidiEvent) {
        match e.status & 0xf0 {
            0x90 if e.d2 > 0 => self.trigger(e.d1.min(127), e.d2 as f32 / 127.0),
            0x80 | 0x90 => {
                let s = self.settings;
                for i in 0..self.count {
                    let v = &mut self.voices[self.order[i]];
                    if v.key == e.d1 && !v.proc.released {
                        v.proc.release(&s);
                    }
                }
            }
            0xb0 if e.d1 == 120 || e.d1 == 123 => {
                let s = self.settings;
                for i in 0..self.count {
                    let v = &mut self.voices[self.order[i]];
                    if !v.proc.released {
                        if e.d1 == 120 {
                            v.proc.kill();
                        } else {
                            v.proc.release(&s);
                        }
                    }
                }
            }
            0xe0 => {
                self.bend = ((((e.d2 as i32) << 7) | e.d1 as i32) - 8192) as f32 / 8192.0 * 200.0;
                self.repitch(None);
            }
            _ if e.status == TUNING => {
                self.tune[e.d1.min(127) as usize] = e.tuning as f32 / 100.0;
                self.repitch(Some(e.d1));
            }
            _ => {}
        }
    }
}

impl Dsp for Raster {
    fn reset(&mut self, sr: f32) {
        self.sr = if sr > 0.0 { sr as f64 } else { 44100.0 };
        self.fs = self.sr.round() as i32;
        self.rate = (C5_PHASE / self.fs as f64) as f32;
        self.settings.set_rate(self.fs as f64);
        self.count = 0;
        self.used = [false; MAX_VOICES];
        self.listed = false;
        self.settings.reset_global();
        self.ticks = Ticks::default();
        self.seed = 0;
        self.last.fill(f32::NAN);
    }

    /// A BeepMap state: its picture and (version 1) its channel snapshot; anything else
    /// restores the built-in picture. A new picture silences the voices, as in FL.
    fn load_data(&mut self, data: &[u8]) {
        match parse(data) {
            Some((_, snap, img)) => {
                self.img = img;
                self.data_snap = snap.unwrap_or_else(voice::default_snapshot);
            }
            None => {
                self.img = default_image();
                self.data_snap = voice::default_snapshot();
            }
        }
        self.count = 0;
        self.used = [false; MAX_VOICES];
        self.height = 0;
        self.last.fill(f32::NAN);
    }

    fn process(&mut self, cx: &Cx, _input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        let tempo = if cx.transport.bpm > 0.0 { cx.transport.bpm } else { 140.0 };
        if cx.p != &self.last[..] || tempo != self.tempo {
            if cx.p != &self.last[..] {
                self.last.copy_from_slice(cx.p);
                self.update(cx.p);
            }
            self.tempo = tempo;
            self.settings.build(&self.snap, self.ppq, tempo);
        }
        let [l, r] = output;
        l.fill(0.0);
        r.fill(0.0);
        let n = l.len();
        let per = self.ticks.start(tempo, self.ppq, self.sr, cx.transport.beat, cx.transport.playing);
        let mut ev = 0;
        let mut pos = 0;
        while pos < n {
            while ev < events.len() && events[ev].offset as usize <= pos {
                self.event(&events[ev]);
                ev += 1;
            }
            let (tick, to_next) = self.ticks.next(per, pos == 0);
            let until = events.get(ev).map_or(n, |e| (e.offset as usize).clamp(pos + 1, n));
            let len = to_next.min(until - pos).min(BLOCK);
            self.render(&mut l[pos..pos + len], &mut r[pos..pos + len], tick);
            self.ticks.advance(len, to_next, per);
            pos += len;
        }
        while ev < events.len() {
            self.event(&events[ev]);
            ev += 1;
        }
    }
}

/// The device for an imported BeepMap channel: its settings and the volume / filter knobs as
/// parameters; the data block is the state as version 1 (settings, the channel's snapshot,
/// the bitmap). None when the state or its picture can't be read.
pub fn from_channel(state: &[u8], envelopes: &[Vec<u8>], filter: Option<(i32, i32, i32)>, ppq: i32) -> Option<(Vec<f32>, Vec<u8>)> {
    let (s, snap, _) = parse(state)?;
    let snap = if !envelopes.is_empty() || filter.is_some() { voice::channel_snapshot(envelopes, filter) } else { snap.unwrap_or_else(voice::default_snapshot) };
    let mut p: Vec<f32> = [0usize, 1, 2, 3, 4, 5, 6, 14].iter().enumerate().map(|(i, &k)| (s[k] as f32).clamp(P[i].min, P[i].max)).collect();
    p.extend(voice::knobs_of(&snap, ppq.clamp(24, 960)));
    let version = i32_at(state, 0);
    let at = 4 + if version == 0 { 0x3c } else { 0x1a8 };
    let mut data = 1i32.to_le_bytes().to_vec();
    data.extend_from_slice(&state[4..4 + 0x3c]);
    data.extend_from_slice(&snap);
    data.extend_from_slice(&state[at..]);
    Some((p, data))
}

#[cfg(test)]
mod tests {
    use crate::plugins::{MidiEvent, Plugin};

    fn note(offset: u32, on: bool, key: u8) -> MidiEvent {
        MidiEvent { offset, status: if on { 0x90 } else { 0x80 }, d1: key, d2: if on { 100 } else { 0 }, tuning: 0 }
    }

    fn play(p: &mut Box<dyn Plugin>, blocks: usize, events: &[(usize, MidiEvent)]) -> Vec<f32> {
        let mut out = Vec::new();
        let zero = vec![0.0f32; 512];
        for b in 0..blocks {
            let ev: Vec<MidiEvent> = events.iter().filter(|e| e.0 == b).map(|e| e.1).collect();
            let (mut l, mut r) = (vec![0.0f32; 512], vec![0.0f32; 512]);
            p.process_block([&zero, &zero], [&mut l, &mut r], &ev);
            for x in l.iter().chain(&r) {
                assert!(x.is_finite());
            }
            out.extend(l);
        }
        out
    }

    /// A version-0 state: 3 rows, the middle one lit (red 255, green 128), Log scale over 200
    /// cents, shortest columns, looped.
    fn state() -> Vec<u8> {
        let mut d = 0i32.to_le_bytes().to_vec();
        for v in [200i32, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 999] {
            d.extend(v.to_le_bytes());
        }
        let (w, h) = (2usize, 3usize);
        let stride = (w * 3).div_ceil(4) * 4;
        let mut bmp = vec![0u8; 54 + stride * h];
        bmp[0] = b'B';
        bmp[1] = b'M';
        let n = bmp.len() as u32;
        bmp[2..6].copy_from_slice(&n.to_le_bytes());
        bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
        bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
        bmp[18..22].copy_from_slice(&(w as u32).to_le_bytes());
        bmp[22..26].copy_from_slice(&(h as u32).to_le_bytes());
        bmp[26] = 1;
        bmp[28] = 24;
        for x in 0..w {
            // bottom-up: the middle row is file row 1
            let o = 54 + stride + 3 * x;
            bmp[o + 1] = 128;
            bmp[o + 2] = 255;
        }
        d.extend((bmp.len() as i32).to_le_bytes());
        d.extend(bmp);
        d
    }

    fn hz(s: &[f32]) -> f64 {
        let ups = s.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count() as f64;
        ups / (s.len() as f64 / 48000.0)
    }

    /// The built-in picture (additive saw) plays key 57 at 440 Hz: the fundamental is the
    /// strongest partial, and nothing sounds an octave down; a note off ends it.
    #[test]
    fn raster_default_picture() {
        let mut p = crate::plugins::builtin::create("karvus.raster", 48000.0).unwrap();
        p.activate(48000.0, 512).unwrap();
        let y = play(&mut p, 60, &[(0, note(0, true, 57)), (40, note(0, false, 57))]);
        let s = &y[4800..19200];
        let lv = |f: f32| crate::plugins::builtin::tests::tone_level(s, f, 48000);
        assert!(lv(440.0) > 0.01, "fundamental {}", lv(440.0));
        assert!(lv(440.0) > 1.5 * lv(880.0) && lv(440.0) > 10.0 * lv(220.0) && lv(440.0) > 10.0 * lv(466.16));
        assert!(y[42 * 512..].iter().all(|x| x.abs() < 1e-6), "still sounding after the note off");
    }

    /// An imported state: its settings become the parameters, its picture the data block; the
    /// lit middle row plays the key (key 57 = 440 Hz), red left louder than green right.
    #[test]
    fn raster_state() {
        let st = state();
        let (id, params, data) = super::super::generator("BeepMap", &st, &[], None, 96).unwrap();
        assert_eq!(id, "karvus.raster");
        assert_eq!(&params[..8], &[200.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 999.0]);
        assert!(super::parse(&data).is_some());
        assert!(super::super::generator("BeepMap", &st[..60], &[], None, 96).is_none());

        let mut p = crate::plugins::builtin::create(id, 48000.0).unwrap();
        let sh = p.builtin_shared().unwrap();
        for (i, v) in params.iter().enumerate() {
            sh.set(i, *v);
        }
        let saved = crate::plugins::builtin::state_with_data(&p.save_state().unwrap(), &data).unwrap();
        let mut p = crate::plugins::builtin::create(id, 48000.0).unwrap();
        assert!(p.load_state(&saved));
        p.activate(48000.0, 512).unwrap();
        let mut out_r = Vec::new();
        let mut out_l = Vec::new();
        let zero = vec![0.0f32; 512];
        for b in 0..40 {
            let ev = if b == 0 { vec![note(0, true, 57)] } else { vec![] };
            let (mut l, mut r) = (vec![0.0f32; 512], vec![0.0f32; 512]);
            p.process_block([&zero, &zero], [&mut l, &mut r], &ev);
            out_l.extend(l);
            out_r.extend(r);
        }
        let f = hz(&out_l[4800..19200]);
        assert!((f - 440.0).abs() < 5.0, "{f} Hz");
        let pk = |v: &[f32]| v.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        let (a, b) = (pk(&out_l[4800..19200]), pk(&out_r[4800..19200]));
        assert!(a > 0.05 && (a / b - 2.0).abs() < 0.1, "left {a} right {b}");
    }
}
