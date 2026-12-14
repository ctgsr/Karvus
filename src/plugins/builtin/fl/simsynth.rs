// SPDX-License-Identifier: AGPL-3.0-or-later
//! Primer: a three-oscillator subtractive synth compatible with FL Studio's SimSynth. Ported
//! from LYNX SHARE (src/core/SimSynth.cpp, AGPL-3.0-or-later, © the LYNX SHARE authors), a
//! clean-room rebuild of the plugin's engine and of its front-end's state handling.
//!
//! 12 voices, each with three 4096-point table oscillators (pulse, half cosine, triangle,
//! sine / sine⁴ mix, with optional +1 / +2 octave layers, read twice per sample and averaged,
//! an optional detuned "warm" copy) or a filtered noise source, ring modulation of osc 1 by
//! osc 2, an LFO (square, saw, triangle, sample & hold, with fade-in) on the pitches and the
//! cutoff, linear amp and filter envelopes, a two-stage state-variable filter with an LP / HP /
//! BP mix, the host's per-voice pan law and the plugin's "chorus" (the left channel through a
//! 20 ms modulated delay). The parameters are FL's 58 editor controls in their raw ranges
//! (knobs 0…65535, coarse pitch in semitones), so a saved state maps onto them one to one.
//! Not ported: FL's channel envelopes and filter (SimSynth ignores them), mod-wheel.

use crate::dsp::effects::{choice, text, toggle, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::{MidiEvent, TUNING};

const NUM_P: usize = 45;
const NUM_S: usize = 19;
const VOICES: usize = 12;
const STATE_BYTES: usize = 564;
const TAB: usize = 4096;
const FILTER_OFF: u16 = 0x2253;
const CHUNK: usize = 512;
pub const HOST_PARAMS: usize = 58;

/// Host parameter -> (kind: 1 knob, 0 switch, 2 wave selector; engine index; knob scale).
const HOST: [(u8, usize, i32); HOST_PARAMS] = [
    (1, 3, 65535), (1, 4, 65535), (1, 5, 65535), (1, 10, 65535), (1, 11, 65535), (1, 12, 65535), (1, 17, 65535),
    (1, 18, 65535), (1, 19, 65535), (1, 21, 65535), (1, 22, 65535), (1, 26, 65535), (1, 27, 65535), (1, 28, 65535),
    (1, 29, 65535), (1, 32, 65535), (1, 33, 65535), (1, 35, 65535), (1, 36, 65535), (1, 37, 65535), (1, 38, 65535),
    (1, 39, 65535), (1, 41, 65535), (1, 42, 65535), (1, 43, 65535), (1, 44, 65535), (1, 0, 65535), (1, 1, 20160),
    (1, 2, 65535), (1, 7, 65535), (1, 8, 20160), (1, 9, 65535), (1, 14, 65535), (1, 15, 20160), (1, 16, 65535),
    (1, 30, 65535), (0, 18, 0), (0, 13, 0), (0, 16, 0), (0, 12, 0), (0, 14, 0), (0, 0, 0), (0, 4, 0), (0, 8, 0),
    (0, 17, 0), (0, 1, 0), (0, 2, 0), (0, 3, 0), (0, 5, 0), (0, 6, 0), (0, 7, 0), (0, 9, 0), (0, 10, 0),
    (0, 11, 0), (2, 6, 65535), (2, 13, 65535), (2, 20, 65535), (2, 24, 65535),
];
const WAVE_SEL: [f64; 5] = [0.2, 0.1, 0.0, 0.4, 0.3];
/// The engine's built-in patch.
const DEFAULT_P: [f64; NUM_P] = [
    0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.5, 0.0, 0.5, 0.5, 0.5, 0.0, 0.25,
    1.0, 0.6, 0.5, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0, 0.5, 1.0, 0.0, 0.5, 0.0, 0.0,
];
const DEFAULT_S: [i32; NUM_S] = [1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 1];
/// The front-end's control values right after creation (FL's default patch).
const FRONT_P: [f64; NUM_P] = [
    0.49999237048905165, 0.5, 0.52343022812237738, 0.49999237048905165, 0.49999237048905165, 0.49999237048905165, 0.1,
    0.49999237048905165, 0.25, 0.48825818265049209, 0.49999237048905165, 0.49999237048905165, 0.49999237048905165, 0.1,
    0.77343404287785156, 0.0, 0.49999237048905165, 0.63279163805600058, 0.49999237048905165, 0.49999237048905165, 0.2, 0.0,
    0.49999237048905165, 0.5, 0.0, 0.0, 0.20543221179522392, 0.19790951400015258, 0.68494697489890899, 0.49999237048905165,
    0.36719310292210272, 0.0, 0.0, 0.0, 0.0, 0.0, 0.65624475471122301, 0.82420080872816048, 0.12108033875028611,
    0.57419699397268631, 1.0, 0.093736171511406119, 0.22262912947280078, 0.3632715342946517, 0.11326771953917754,
];
const FRONT_S: [i32; NUM_S] = [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

// ------------------------------------------------------------------------------ parameters

fn x01(v: f32) -> f64 {
    v as f64 / 65535.0
}
fn pos(v: f32) -> String {
    format!("{}%", (x01(v) * 100.0).round() as i32)
}
fn bip(v: f32) -> String {
    format!("{:+}%", (x01(v) * 200.0 - 100.0) as i32)
}
fn fine(v: f32) -> String {
    format!("{:+} c", (x01(v) * 200.0 - 100.0) as i32)
}
fn semis(v: f32) -> String {
    format!("{:+} st", v.round() as i32)
}
fn ms(ms: i32) -> String {
    if ms < 1000 {
        format!("{ms} ms")
    } else {
        format!("{:.2} s", ms as f64 / 1000.0)
    }
}
fn cubic_ms(v: f32) -> String {
    let x = x01(v);
    ms((x * x * x * 8000.0) as i32)
}
fn square_ms(v: f32) -> String {
    let x = x01(v);
    ms((x * x * 8000.0) as i32)
}

const WAVES: &[&str] = &["Pulse", "Half cosine", "Triangle", "Noise", "Sine"];
const LFO_SHAPES: &[&str] = &["Square", "Saw", "Triangle", "Sample & hold"];

const fn knob(name: &'static str, default: f32, show: fn(f32) -> String) -> ParamDesc {
    text(name, 0.0, 65535.0, default, show)
}

/// FL's 58 editor controls, in FL's order.
static P: [ParamDesc; HOST_PARAMS] = [
    knob("Osc 1 level", 32767.0, pos),
    knob("Osc 1 LFO pitch", 32767.0, bip),
    knob("Osc 1 env pitch", 32767.0, bip),
    knob("Osc 2 level", 32767.0, pos),
    knob("Osc 2 LFO pitch", 32767.0, bip),
    knob("Osc 2 env pitch", 32767.0, bip),
    knob("Osc 3 level", 41470.0, pos),
    knob("Osc 3 LFO pitch", 32767.0, bip),
    knob("Osc 3 env pitch", 32767.0, bip),
    knob("LFO delay", 0.0, pos),
    knob("LFO rate", 32767.0, pos),
    knob("Cutoff", 13463.0, pos),
    knob("Emphasis", 12970.0, pos),
    knob("Filter env amount", 44888.0, bip),
    knob("Filter LFO amount", 32767.0, bip),
    knob("Filter high", 0.0, pos),
    knob("Filter band", 0.0, pos),
    knob("Attack", 0.0, cubic_ms),
    knob("Decay", 43007.0, square_ms),
    knob("Sustain", 54014.0, pos),
    knob("Release", 7935.0, square_ms),
    knob("Volume", 37630.0, pos),
    knob("Filter attack", 6143.0, cubic_ms),
    knob("Filter decay", 14590.0, square_ms),
    knob("Filter sustain", 23807.0, pos),
    knob("Filter release", 7423.0, square_ms),
    knob("Osc 1 shape", 32767.0, pos),
    text("Osc 1 coarse", -24.0, 24.0, 0.0, semis),
    knob("Osc 1 fine", 34303.0, fine),
    knob("Osc 2 shape", 32767.0, pos),
    text("Osc 2 coarse", -24.0, 24.0, -12.0, semis),
    knob("Osc 2 fine", 31998.0, fine),
    knob("Osc 3 shape", 50687.0, pos),
    text("Osc 3 coarse", -24.0, 24.0, -24.0, semis),
    knob("Osc 3 fine", 32767.0, fine),
    knob("Key track", 24064.0, pos),
    toggle("Chorus", false),
    toggle("LFO retrigger", false),
    toggle("Filter on amp env", false),
    toggle("LFO", false),
    toggle("Filter", false),
    toggle("Osc 1", true),
    toggle("Osc 2", false),
    toggle("Osc 3", false),
    toggle("Ring mod", false),
    toggle("Osc 1 +1 oct", false),
    toggle("Osc 1 +2 oct", false),
    toggle("Osc 1 warm", false),
    toggle("Osc 2 +1 oct", false),
    toggle("Osc 2 +2 oct", false),
    toggle("Osc 2 warm", false),
    toggle("Osc 3 +1 oct", false),
    toggle("Osc 3 +2 oct", false),
    toggle("Osc 3 warm", false),
    choice("Osc 1 wave", WAVES, 1.0),
    choice("Osc 2 wave", WAVES, 1.0),
    choice("Osc 3 wave", WAVES, 0.0),
    choice("LFO shape", LFO_SHAPES, 2.0),
];

pub static PRIMER: Desc = Desc {
    id: "karvus.primer",
    name: "Primer",
    category: "Synth",
    instrument: true,
    help: "Three oscillators (pulse, half cosine, triangle, sine or noise, with octave layers and a warm detuned copy), ring mod, an LFO, amp and filter envelopes, a multimode filter and a chorus. Also plays the matching instrument of imported .flp projects. Tuned like FL's SimSynth.",
    params: &P,
    meters: 0,
    scope: 0,
    new: || Box::new(Primer::new()),
};

/// A Karvus value -> the engine's raw host value.
fn host_raw(h: usize, v: f32) -> i32 {
    let (kind, _, scale) = HOST[h];
    match kind {
        1 if scale == 20160 => 420 * (v.round() as i32 + 24).clamp(0, 48),
        1 => (v.round() as i32).clamp(0, 65535),
        0 => (v > 0.5) as i32,
        _ => (v.round() as i32).clamp(0, 4),
    }
}

// ------------------------------------------------------------------------------ globals

/// In FL's DLL these are process globals; here one copy per instance.
struct Globals {
    crt_rand: u32,
    rnd: Vec<f32>,
    ridx: u16,
    inc: Vec<i32>,
    period: Vec<i32>,
    pitch_map: Vec<u16>,
    table_rate: f32,
    half_cos: Vec<f32>,
    sine: Vec<f32>,
    sine4: Vec<f32>,
    tri: Vec<f32>,
    blocks: u32,
    chorus_turn: i32,
    rate: f32,
    rate_ratio: f32,
    ms_rate: f32,
}

impl Globals {
    fn new() -> Self {
        Self {
            crt_rand: 1,
            rnd: vec![0.0; 65536],
            ridx: 0,
            inc: vec![0; 30020],
            period: vec![0; 30000],
            pitch_map: vec![0; 0x10020],
            table_rate: 0.0,
            half_cos: vec![0.0; TAB],
            sine: vec![0.0; TAB],
            sine4: vec![0.0; TAB],
            tri: vec![0.0; TAB],
            blocks: 0,
            chorus_turn: 0,
            rate: 44100.0,
            rate_ratio: 1.0,
            ms_rate: 44.099_998_5,
        }
    }

    fn crt(&mut self) -> i32 {
        self.crt_rand = self.crt_rand.wrapping_mul(214013).wrapping_add(2531011);
        ((self.crt_rand >> 16) & 0x7fff) as i32
    }

    fn draw(&mut self) -> f32 {
        let v = self.rnd[self.ridx as usize];
        self.ridx = self.ridx.wrapping_add(1);
        v
    }

    fn build(&mut self, r: f32) {
        if self.table_rate == r {
            return;
        }
        let k = 4294967296.0f32 / r;
        for i in 0..30000 {
            let f = (2f64.powf(i as f64 / 1200.0) * 4.088681697845459) as f32;
            self.period[i] = (r / f) as i64 as i32;
            self.inc[i] = (k * f) as i64 as i32;
        }
        for j in 0..20 {
            self.inc[30000 + j] = self.period[j];
        }
        self.table_rate = r;
        for i in 0..42 {
            self.pitch_map[i] = 10;
        }
        for i in 42..74 {
            self.pitch_map[i] = 0;
        }
        for i in 74..0x754c {
            self.pitch_map[i] = (i - 32) as u16;
        }
        for i in 0x754c..0x10020 {
            self.pitch_map[i] = 0x752c;
        }
        for i in 0..65536 {
            self.rnd[i] = self.crt() as f32 / 32767.0;
        }
        let mut x = 1.0f32;
        for v in self.half_cos.iter_mut() {
            *v = ((x as f64) * 1.5707963267948966).sin() as f32;
            x += -0.000_488_281_25;
        }
        let mut y = 0.0f32;
        for i in 0..TAB {
            let s = (y as f64).sin() as f32;
            y += 0.001_533_980_8;
            self.sine[i] = s;
            self.sine4[i] = s * s * s * s;
        }
        let mut t = 0.0f32;
        for i in 0..TAB {
            self.tri[i] = t;
            t += if (1024..3072).contains(&i) { -0.000_976_562_5 } else { 0.000_976_562_5 };
        }
    }
}

// ------------------------------------------------------------------------------ patch data

#[derive(Clone, Copy, Default)]
struct OscData {
    lfo_pitch: i32,
    shape: i32,
    coarse: i32,
    fine: i32,
    level: i32,
    env_pitch: i32,
    off: i32,
    octave_up: i32,
    octave_up2: i32,
    unison: i32,
    kind: i32,
    ring: i32,
}

struct Data {
    tab: Vec<[f32; TAB]>,
    quality: u8,
    render_mode: u8,
    osc: [OscData; 3],
    sync: i32,
    lfo_rate: i32,
    lfo_delay: i32,
    lfo_off: i32,
    lfo_retrigger: i32,
    lfo_shape: i32,
    amp_time: [i32; 5],
    amp_level: [i32; 5],
    filt_time: [i32; 5],
    filt_level: [i32; 5],
    filter_env_own: u8,
    cutoff: i32,
    env_amt: i32,
    lfo_amt: i32,
    res: i32,
    mix_a: i32,
    mix_b: i32,
    key_track: f32,
    filter_mark: i32,
}

impl Data {
    fn new() -> Self {
        let mut osc = [OscData::default(); 3];
        for o in osc.iter_mut() {
            o.kind = 1;
            o.shape = 0x32;
            o.level = 0xff;
        }
        osc[1].off = 1;
        osc[2].off = 1;
        Self {
            tab: vec![[0.0; TAB]; 3],
            quality: 0,
            render_mode: 0,
            osc,
            sync: 0,
            lfo_rate: 0xc,
            lfo_delay: 0,
            lfo_off: 0,
            lfo_retrigger: 0,
            lfo_shape: 2,
            amp_time: [0, 400, 0, 0, 2],
            amp_level: [0xff, 0, 0, 0, 0],
            filt_time: [0, 0x40, 0, 0, 2],
            filt_level: [0xff, 0, 0, 0, 0],
            filter_env_own: 0,
            cutoff: 0x40,
            env_amt: 0x40,
            lfo_amt: 0,
            res: 0,
            mix_a: 0xff,
            mix_b: 0,
            key_track: 0.0,
            filter_mark: 0x2254,
        }
    }
}

// ------------------------------------------------------------------------------ voice parts

#[derive(Clone, Copy)]
struct Env {
    stage: u32,
    count: i32,
    step: f32,
    counts: [i32; 5],
    steps: [f32; 5],
    targets: [f32; 5],
    levels: [f32; 5],
    times: [u32; 5],
    level: f32,
}

impl Default for Env {
    fn default() -> Self {
        Self { stage: 4, count: 0, step: 0.0, counts: [0; 5], steps: [0.0; 5], targets: [0.0; 5], levels: [0.0; 5], times: [0; 5], level: 0.0 }
    }
}

impl Env {
    fn setup(&mut self, t: &[u32; 5], l: &[u16; 5], ms_rate: f32) {
        for i in 0..5 {
            self.levels[i] = l[i] as f32 / 65280.0;
            self.times[i] = t[i];
        }
        let n = ((t[0] as i64 as f32) * ms_rate) as i32;
        self.steps[0] = if n == 0 { 0.0 } else { 1.0 / n as f32 };
        self.targets[0] = 1.0;
        self.counts[0] = n;
        let l2 = self.levels[2];
        let n = ((t[1] as i64 as f32) * ms_rate) as i32;
        self.steps[1] = if n == 0 { 0.0 } else { (l2 - 1.0) / n as f32 };
        self.targets[1] = l2;
        self.counts[1] = n;
        self.targets[2] = l2;
        self.counts[2] = 0x4fff_ffff;
        self.steps[2] = 0.0;
        let n = ((t[3] as i64 as f32) * ms_rate) as i32;
        self.steps[3] = if n == 0 { 0.0 } else { (0.0 - l2) / n as f32 };
        self.targets[3] = 0.0;
        self.targets[4] = 0.0;
        self.counts[3] = n;
        self.count = self.counts[0];
        self.step = self.steps[0];
        self.counts[4] = 0x4fff_ffff;
        self.steps[4] = 0.0;
        self.stage = 0;
        self.level = 0.0;
    }

    fn set_sustain(&mut self, v: i32, ms_rate: f32) {
        let s = v as f32 / 255.0;
        self.levels[2] = s;
        self.levels[1] = s;
        let n = ((self.times[1] as i32 as f32) * ms_rate) as i32;
        self.steps[1] = if n == 0 { 0.0 } else { (s - self.levels[0]) / n as f32 };
        self.targets[1] = s;
        self.counts[1] = n;
        let n = ((self.times[3] as i32 as f32) * ms_rate) as i32;
        self.steps[3] = if n == 0 { 0.0 } else { (self.levels[3] - s) / n as f32 };
        self.targets[3] = self.levels[3];
        self.counts[3] = n;
        if self.stage == 2 {
            self.level = s;
        }
    }

    fn set_time(&mut self, seg: usize, ms: i32, ms_rate: f32) {
        self.times[seg] = ms as u32;
        let n = (ms as f32 * ms_rate) as i32;
        let to = match seg {
            0 => self.levels[0],
            1 => self.levels[1],
            _ => self.levels[3],
        };
        let from = match seg {
            0 => 0.0,
            1 => self.levels[0],
            _ => self.levels[2],
        };
        self.targets[seg] = to;
        self.counts[seg] = n;
        self.steps[seg] = if n == 0 { 0.0 } else { (to - from) / n as f32 };
    }

    fn release(&mut self) {
        if self.stage < 3 {
            self.count = if self.counts[3] == 0 { 1 } else { self.counts[3] };
            self.stage = 3;
            self.step = -(self.level / self.count as u32 as f32);
        }
    }

    fn tick(&mut self, square: bool) -> f32 {
        let mut v;
        loop {
            if self.count != 0 {
                v = self.step + self.level;
                self.count = self.count.wrapping_sub(1);
                self.level = v;
                if !square || self.stage == 0 {
                    return v;
                }
                return v * v;
            }
            v = self.targets[(self.stage as usize).min(4)];
            let s = self.stage + 1;
            self.level = v;
            self.stage = s;
            if s > 4 {
                break;
            }
            self.count = self.counts[s as usize].wrapping_add(self.count);
            self.step = self.steps[s as usize];
            if s == 2 && v == 0.0 {
                break;
            }
        }
        self.stage = 4;
        self.count = -1;
        self.step = 0.0;
        if square {
            v * v
        } else {
            v
        }
    }
}

#[derive(Clone, Copy)]
struct Lfo {
    shape: u32,
    count: i32,
    period: u32,
    inv: f32,
    half: u32,
    frac: f32,
    random: f32,
    gain: f32,
    gain_step: f32,
    delay_count: i32,
    delay: u32,
    retrigger: u32,
    out1: f32,
    out2: f32,
}

impl Default for Lfo {
    fn default() -> Self {
        Self { shape: 0, count: 0, period: 64, inv: 0.0, half: 0, frac: 1.0, random: 0.0, gain: 0.0, gain_step: 0.0, delay_count: 0, delay: 0, retrigger: 0, out1: 0.0, out2: 0.0 }
    }
}

impl Lfo {
    fn set_rate(&mut self, v: u16, rate: f32) {
        let x = 1.0 - v as f32 / 999.0;
        let mut p = (x * x * x * rate * 4.0) as i64 as u32;
        if p < 0x40 {
            p = 0x40;
        }
        self.period = p;
        self.inv = 1.0 / p as f32;
        self.count = (p as f32 * self.frac) as i64 as i32;
    }

    fn reset(&mut self, n: u32, g: &mut Globals) {
        if n == 0 {
            self.delay_count = 0;
            if self.delay != 0 {
                let c = self.delay.wrapping_mul(0xdc8) as i32;
                self.gain = 0.0;
                self.delay_count = c;
                self.gain_step = 1.0 / c as f32;
            }
        }
        let r = n % self.period;
        self.half = (n / self.period) & 1;
        self.frac = 1.0 - r as f32 * self.inv;
        self.count = (self.period as f32 * self.frac) as i64 as i32;
        if r == 0 {
            self.random = g.draw();
        }
    }

    fn tick(&mut self, g: &mut Globals) {
        let mut f = self.frac - self.inv;
        self.frac = f;
        self.count = self.count.wrapping_sub(1);
        if self.count == 0 {
            self.half = self.half.wrapping_sub(1) & 1;
            self.count = self.period as i32;
            self.frac = 1.0;
            self.random = g.draw();
            f = 1.0;
        }
        match self.half * 4 | self.shape {
            0 => {
                self.out1 = 0.0;
                self.out2 = 0.0;
            }
            2 => {
                let mut a = 1.0 - f;
                self.out1 = a;
                if !(f > 0.5) {
                    a = f;
                }
                self.out2 = -(a + a);
            }
            3 | 7 => {
                self.out1 = self.random;
                self.out2 = self.random;
            }
            1 | 5 => {
                self.out1 = f;
                self.out2 = f;
            }
            4 => {
                self.out1 = 1.0;
                self.out2 = 1.0;
            }
            6 => {
                self.out1 = f;
                if f > 0.5 {
                    f = 1.0 - f;
                }
                self.out2 = f + f;
            }
            _ => {}
        }
        if self.delay_count != 0 {
            let gn = self.gain;
            self.delay_count -= 1;
            self.out1 *= gn;
            self.out2 *= gn;
            self.gain = gn + self.gain_step;
        }
    }
}

/// kind 2: the two-reads-per-sample table oscillator; 4: filtered noise.
#[derive(Clone, Copy)]
struct Osc {
    kind: i32,
    cur: u16,
    base: u16,
    level: f32,
    tab: usize,
    inc: u32,
    ph: u32,
    inc2: u32,
    ph2: u32,
    unison: i32,
    prev1: f32,
    prev2: f32,
    detune: i32,
    n1: f32,
    n2: f32,
    ncoef: f32,
}

impl Default for Osc {
    fn default() -> Self {
        Self { kind: 0, cur: 0, base: 0, level: 0.0, tab: 0, inc: 0, ph: 0, inc2: 0, ph2: 0, unison: 0, prev1: 0.0, prev2: 0.0, detune: 0, n1: 0.0, n2: 0.0, ncoef: 0.3025 }
    }
}

impl Osc {
    fn set_pitch(&mut self, offset: i32, g: &Globals) {
        if self.kind != 2 {
            return;
        }
        let p = offset.wrapping_add(self.base as i32) as u16;
        if p == self.cur {
            return;
        }
        let at = (self.detune.wrapping_add(0x20).wrapping_add(p as i32) as u32).min(0x1001f);
        let i = g.pitch_map[at as usize] as usize;
        self.cur = i as u16;
        self.inc = g.inc[i].wrapping_add(self.detune) as u32;
        self.inc2 = g.inc[i + 20].wrapping_add(self.detune) as u32;
    }

    fn reset_phase2(&mut self) {
        if self.kind == 2 {
            self.ph2 = self.ph;
        }
    }

    fn render(&mut self, d: &Data, g: &mut Globals) -> f32 {
        if self.kind == 4 {
            let c = self.ncoef;
            let r = g.draw();
            let s1 = self.n2 * c + self.n1;
            self.n1 = s1;
            let t = (r - s1) - self.n2;
            self.n2 = t * c + self.n2;
            return self.n2 * 16.0;
        }
        let t = &d.tab[self.tab];
        let mut a = t[(self.ph >> 20) as usize] + self.prev1;
        self.ph = self.ph.wrapping_add(self.inc);
        a = (a + t[(self.ph >> 20) as usize]) * 0.333_332_99;
        self.ph = self.ph.wrapping_add(self.inc);
        self.prev1 = a;
        if self.unison == 0 {
            return a;
        }
        let mut b = t[(self.ph2 >> 20) as usize] + self.prev2;
        self.ph2 = self.ph2.wrapping_add(self.inc2);
        b = (b + t[(self.ph2 >> 20) as usize]) * 0.333_332_99;
        self.ph2 = self.ph2.wrapping_add(self.inc2);
        self.prev2 = b;
        b + a
    }
}

#[derive(Clone, Copy, Default)]
struct Filter {
    base: f32,
    res: u16,
    mix_low: f64,
    mix_band: f64,
    mix_high: f64,
    low1: f64,
    band1: f64,
    f1: f64,
    f2: f64,
    damp: f64,
    low2: f64,
    band2: f64,
}

impl Filter {
    fn set_cutoff(&mut self, v: f32, rate_ratio: f32) {
        let mut x = v + self.base;
        if x > 1.0 {
            x = 1.0;
        } else if x < 9.999_999_7e-5 {
            x = 9.999_999_7e-5;
        }
        let a = x * rate_ratio;
        self.f1 = a as f64;
        if 1.0 < a as f64 {
            self.f1 = 1.0;
        }
        self.f2 = rate_ratio as f64 * (x * x) as f64;
        if 1.0 < self.f2 {
            self.f2 = 1.0;
        }
    }

    fn process(&mut self, input: f32) -> f32 {
        let (b2, b1) = (self.band2, self.band1);
        let l1 = b1 * self.f1 + self.low1;
        self.low1 = l1;
        let l2 = self.f2 * b2 + self.low2;
        self.low2 = l2;
        let h2 = (input as f64 - l2) - self.damp * b2;
        let nb2 = h2 * self.f2 + b2;
        self.band2 = nb2;
        let h1 = ((nb2 * self.mix_band + l2 * self.mix_low + h2 * self.mix_high) - l1) - b1 * self.damp;
        let nb1 = h1 * self.f1 + b1;
        self.band1 = nb1;
        (nb1 * self.mix_band + l1 * self.mix_low + h1 * self.mix_high) as f32
    }

    fn set_res(&mut self, v: i32) {
        let r = 1.0 - v as f64 / 255.0;
        let q = 1.0 - r * r;
        self.damp = 1.1 - q;
    }

    fn clear_state(&mut self) {
        self.low1 = 0.0;
        self.band1 = 0.0;
        self.low2 = 0.0;
        self.band2 = 0.0;
    }
}

#[derive(Clone, Copy, Default)]
struct Voice {
    quality: u8,
    render_mode: u8,
    amp: Env,
    filt: Env,
    filter_env_own: u8,
    smooth: f32,
    ring: bool,
    osc: [Option<Osc>; 3],
    osc_kind: [i32; 3],
    lfo_on: i32,
    lfo: Lfo,
    lfo_pitch: [f32; 3],
    env_pitch: [f32; 3],
    pitch: i32,
    osc_base: [u16; 3],
    pitch_offset: f32,
    cutoff_param: f32,
    counter: u32,
    filter_on: u8,
    filter: Filter,
    env_amt: f32,
    lfo_amt: f32,
    env_amt_on: u8,
    lfo_amt_on: u8,
    spread: i32,
}

/// Oscillator k's table from its wave kind, shape and octave layers.
fn build_table(d: &mut Data, k: usize, g: &Globals, temp: &mut [f32], temp2: &mut [f32]) {
    let o = d.osc[k];
    let shape = o.shape as u16;
    match o.kind {
        0 => {
            let mut v = 0.0f32;
            let mut i = 0usize;
            let w = shape as f32 * 0.009_999_999_8 * 4096.0;
            if 0.0 < w {
                loop {
                    i += 1;
                    v = v * 0.649_999_98 + 0.227_499_99;
                    temp[i - 1] = v;
                    if !((i as f32) < w) || i >= TAB {
                        break;
                    }
                }
            }
            while i < 0xff8 {
                v = v * 0.649_999_98 - 0.227_499_99;
                temp[i] = v;
                i += 1;
            }
            while i < TAB {
                v *= 0.649_999_98;
                temp[i] = v;
                i += 1;
            }
        }
        1 => temp.copy_from_slice(&g.half_cos),
        2 => temp.copy_from_slice(&g.tri),
        4 => {
            let m = (shape as f32 + 2.0) / 96.0;
            let n = 1.0 - m;
            for i in 0..TAB {
                temp[i] = g.sine[i] * n + g.sine4[i] * m;
            }
        }
        // 3 (noise): the temporary keeps what the last build left in it
        _ => {}
    }
    let t = &mut d.tab[k];
    t.copy_from_slice(temp);
    if o.octave_up == 0 {
        if o.octave_up2 != 0 {
            for j in 0..TAB {
                t[j] = temp[j] + temp[4 * (j & 1023)];
            }
        }
    } else if o.octave_up2 == 0 {
        for j in 0..TAB {
            t[j] = temp[j] + temp[2 * (j & 2047)];
        }
    } else {
        for j in 0..TAB {
            temp2[j] = temp[2 * (j & 2047)];
        }
        for j in 0..TAB {
            t[j] = temp2[j] + temp[4 * (j & 1023)] + temp[j];
        }
    }
    if d.render_mode == 0 {
        for i in 0..4094 {
            t[i] = ((t[i + 1] + t[i]) as f64 * 0.5) as f32;
        }
        t[4094] = ((t[4095] + t[4094]) as f64 * 0.5) as f32;
    }
}

fn phase_from_draw(r: f32) -> u32 {
    let x = r * 2147483648.0;
    if x >= 2147483648.0 {
        0x8000_0000
    } else {
        x as i32 as u32
    }
}

fn osc_kind_for(d: &Data, v: &Voice, k: usize) -> i32 {
    if d.osc[k].kind == 3 {
        return 4;
    }
    if k == 2 && d.osc[1].off == 0 && d.osc[1].kind != 3 && d.sync != 0 {
        return 6;
    }
    if v.render_mode != 0 {
        return 7;
    }
    if v.quality != 0 {
        2
    } else {
        1
    }
}

fn set_levels(d: &Data, v: &mut Voice) {
    for k in 0..3 {
        if let Some(o) = &mut v.osc[k] {
            let a = d.osc[k].level as f32 / 100.0;
            o.level = a * a;
        }
    }
}

fn setup_oscs(d: &Data, g: &mut Globals, v: &mut Voice) {
    for k in 0..3 {
        v.env_pitch[k] = 0.0;
        v.lfo_pitch[k] = 0.0;
        let od = d.osc[k];
        if od.off != 0 {
            v.osc[k] = None;
            v.osc_kind[k] = 0;
            continue;
        }
        let kind = osc_kind_for(d, v, k);
        if kind != v.osc_kind[k] {
            let mut keep = 0;
            if v.osc_kind[k] != 0 && (v.osc_kind[k] == 1 || v.osc_kind[k] == 2) {
                if let Some(o) = &v.osc[k] {
                    keep = o.ph;
                }
            }
            v.osc_kind[k] = kind;
            v.osc[k] = Some(Osc { kind, ph: keep, ph2: keep, ..Default::default() });
        }
        let spread = v.spread;
        let o = v.osc[k].as_mut().unwrap();
        let p = od.coarse.wrapping_add(v.pitch).wrapping_add(od.fine) as u16;
        if kind == 4 {
            o.cur = p;
            o.base = p;
            o.level = 1.0;
        } else if kind == 2 {
            o.cur = p;
            o.base = p;
            o.unison = od.unison;
            o.level = 0.5;
            o.ph2 = o.ph;
            o.tab = k;
            o.set_pitch(1, g);
            o.set_pitch(0x12c0, g);
            let ph = phase_from_draw(g.draw());
            o.ph = ph;
            o.ph2 = ph;
            o.detune = spread + k as i32;
        } else if kind == 1 || kind == 7 {
            o.cur = p;
            o.base = p;
            g.draw();
        }
        if od.lfo_pitch != 0 {
            v.lfo_pitch[k] = od.lfo_pitch as f32 * 12.0;
        }
        if od.env_pitch != 0 {
            v.env_pitch[k] = od.env_pitch as f32 * 12.0;
        }
    }
    for k in 0..3 {
        if let Some(o) = &v.osc[k] {
            v.osc_base[k] = o.base;
        }
    }
    set_levels(d, v);
}

fn osc_pitch_changed(d: &Data, v: &mut Voice, k: usize) {
    let pitch = v.pitch;
    if let Some(o) = &mut v.osc[k] {
        let s = d.osc[k].coarse.wrapping_add(d.osc[k].fine) as u16;
        o.base = s.wrapping_add(pitch as u16);
        v.osc_base[k] = o.base;
    }
}

fn lfo_setup(d: &Data, g: &mut Globals, v: &mut Voice) {
    v.lfo_on = 0;
    v.lfo.out1 = 0.0;
    if d.lfo_off == 0 {
        v.lfo_on = 1;
        v.lfo.shape = d.lfo_shape as u32;
        v.lfo.set_rate(d.lfo_rate as u16, g.rate);
        v.lfo.retrigger = d.lfo_retrigger as u32;
        v.lfo.half = 0;
        v.lfo.delay = d.lfo_delay as u16 as u32;
        v.lfo.reset(0, g);
    }
}

fn filter_setup(d: &Data, v: &mut Voice) {
    v.filter_on = 0;
    if d.filter_mark as u16 == FILTER_OFF {
        return;
    }
    let f = &mut v.filter;
    let angle_b = (d.mix_b as u16 as f64 / 255.0) * 1.5707963267948966;
    let angle_a = (d.mix_a as u16 as f64 / 255.0) * 1.5707963267948966;
    f.base = d.cutoff as u16 as f32 / 255.0;
    let cb = angle_b.cos();
    f.mix_high = angle_a.sin() * cb;
    f.mix_low = angle_a.cos() * cb;
    f.mix_band = angle_b.sin();
    f.res = d.res as u16;
    f.set_res(f.res as i32);
    v.filter_on = 1;
    v.env_amt_on = 0;
    v.lfo_amt_on = 0;
    if d.env_amt != 0 {
        v.env_amt_on = 1;
        v.env_amt = d.env_amt as f32 * 0.0078125;
    }
    if d.lfo_amt != 0 {
        v.lfo_amt_on = 1;
        v.lfo_amt = d.lfo_amt as f32 * 0.0078125;
    }
}

fn check_osc(d: &Data, g: &mut Globals, v: &mut Voice, k: usize) {
    let kind = if d.osc[k].off != 0 { -1 } else { osc_kind_for(d, v, k) };
    if d.osc[k].off != 0 || kind != v.osc_kind[k] {
        setup_oscs(d, g, v);
        return;
    }
    if v.osc[k].is_none() {
        return;
    }
    v.lfo_pitch[k] = d.osc[k].lfo_pitch as f32 * 12.0;
    v.env_pitch[k] = d.osc[k].env_pitch as f32 * 12.0;
    let o = v.osc[k].as_mut().unwrap();
    if o.kind == 2 {
        o.tab = k;
        o.unison = d.osc[k].unison;
        o.ph2 = o.ph;
        o.cur = o.base;
        o.set_pitch(1, g);
        o.set_pitch(0x12c0, g);
        let ph = phase_from_draw(g.draw());
        o.ph = ph;
        o.ph2 = ph;
    }
    osc_pitch_changed(d, v, k);
}

// ------------------------------------------------------------------------------ the engine

#[derive(Clone, Copy, Default)]
struct Slot {
    used: bool,
    pan: i32,
    pitch: i32,
    vol: f32,
    fcut: f32,
    fres: f32,
    l: f32,
    r: f32,
    dl: f32,
    dr: f32,
    ramp: i32,
    last_res: f32,
    started: u32,
    released: u32,
    id: i32,
}

struct Engine {
    g: Globals,
    d: Data,
    temp: Vec<f32>,
    temp2: Vec<f32>,
    voices: [Voice; VOICES],
    p: [f64; NUM_P],
    s: [i32; NUM_S],
    pitch_base: i32,
    gain: f32,
    chorus_on: i32,
    slots: [Slot; VOICES],
    samples: u32,
    line: Vec<f32>,
    rpos: f64,
    speed: f64,
    speed_step: f64,
    speed_max: f64,
    speed_min: f64,
    wpos: u32,
    tail: i32,
    tail_len: i32,
    mix_l: Vec<f32>,
    mix_r: Vec<f32>,
    mono: Vec<f32>,
}

impl Engine {
    fn new() -> Box<Self> {
        let mut e = Box::new(Self {
            g: Globals::new(),
            d: Data::new(),
            temp: vec![0.0; TAB],
            temp2: vec![0.0; TAB],
            voices: [Voice::default(); VOICES],
            p: [0.0; NUM_P],
            s: [0; NUM_S],
            pitch_base: 0,
            gain: 0.5,
            chorus_on: 0,
            slots: [Slot { id: -1, vol: 1.0, ..Default::default() }; VOICES],
            samples: 0,
            line: vec![0.0; 65536],
            rpos: 0.0,
            speed: 1.0,
            speed_step: 0.0,
            speed_max: 1.0,
            speed_min: 1.0,
            wpos: 0,
            tail: 0,
            tail_len: 0,
            mix_l: vec![0.0; CHUNK],
            mix_r: vec![0.0; CHUNK],
            mono: vec![0.0; CHUNK],
        });
        e.create();
        e
    }

    /// CreatePlugInstance: the engine's patch, then the front-end's controls.
    fn create(&mut self) {
        self.chorus_setup();
        for i in 0..VOICES {
            self.init_voice(i, false);
        }
        self.set_spread();
        self.d.quality = 1;
        self.d.render_mode = 0;
        for i in 0..VOICES {
            self.init_voice(i, false);
        }
        self.apply_patch(&DEFAULT_P, &DEFAULT_S);
        self.pitch_base = 0x960;
        self.p = DEFAULT_P;
        self.s = DEFAULT_S;
        self.chorus_on = 1;
        self.gain = 0.5;
        for h in 0..HOST_PARAMS {
            let (kind, index, scale) = HOST[h];
            let v = match kind {
                1 => (FRONT_P[index] * scale as f64).round() as i32,
                0 => FRONT_S[index],
                _ => {
                    let x = FRONT_P[index];
                    if x == 0.2 {
                        0
                    } else if x == 0.1 {
                        1
                    } else if x == 0.0 {
                        2
                    } else if x == 0.4 {
                        3
                    } else {
                        4
                    }
                }
            };
            self.host_set(h, v);
        }
    }

    fn host_set(&mut self, h: usize, v: i32) {
        let (kind, index, scale) = HOST[h];
        match kind {
            1 => {
                self.p[index] = v as f64 / scale as f64;
                self.set_param(index, self.p[index], true);
            }
            0 => self.set_switch(index, (v != 0) as i32, true),
            _ => {
                self.p[index] = WAVE_SEL[v.clamp(0, 4) as usize];
                self.set_param(index, self.p[index], true);
            }
        }
    }

    fn set_rate(&mut self, fs: f64) {
        self.g.rate = fs as f32;
        self.g.rate_ratio = 44100.0 / self.g.rate;
        self.g.ms_rate = self.g.rate / 1000.0;
        self.chorus_setup();
        self.d.render_mode = 0;
        self.d.quality = 1;
        for i in 0..VOICES {
            self.init_voice(i, false);
        }
    }

    fn apply_patch(&mut self, p: &[f64; NUM_P], s: &[i32; NUM_S]) {
        for i in 0..NUM_S {
            self.set_switch(i, s[i], false);
        }
        for i in 0..NUM_P {
            self.set_param(i, p[i], false);
        }
        for i in 0..VOICES {
            self.init_voice(i, false);
        }
    }

    fn rebuild(&mut self, k: usize) {
        let Engine { d, g, temp, temp2, .. } = self;
        build_table(d, k, g, temp, temp2);
    }

    fn set_switch(&mut self, i: usize, v: i32, propagate: bool) {
        self.s[i] = v;
        let mut rebuild = None;
        let d = &mut self.d;
        match i {
            0 => d.osc[0].off = (v == 0) as i32,
            1 => (d.osc[0].octave_up, rebuild) = (v, Some(0)),
            2 => (d.osc[0].octave_up2, rebuild) = (v, Some(0)),
            3 => d.osc[0].unison = v,
            4 => d.osc[1].off = (v == 0) as i32,
            5 => (d.osc[1].octave_up, rebuild) = (v, Some(1)),
            6 => (d.osc[1].octave_up2, rebuild) = (v, Some(1)),
            7 => d.osc[1].unison = v,
            8 => d.osc[2].off = (v == 0) as i32,
            9 => (d.osc[2].octave_up, rebuild) = (v, Some(2)),
            10 => (d.osc[2].octave_up2, rebuild) = (v, Some(2)),
            11 => d.osc[2].unison = v,
            12 => d.lfo_off = (v == 0) as i32,
            13 => d.lfo_retrigger = v,
            14 => d.filter_mark = if v != 0 { 0 } else { FILTER_OFF as i32 },
            15 => {}
            16 => d.filter_env_own = (v == 0) as u8,
            17 => d.osc[0].ring = v,
            18 => {
                self.chorus_on = (v == 1) as i32;
                return;
            }
            _ => {}
        }
        if let Some(k) = rebuild {
            self.rebuild(k);
        }
        if !propagate {
            return;
        }
        for n in 0..VOICES {
            let Engine { d, g, voices, .. } = self;
            let vc = &mut voices[n];
            match i {
                0 | 4 | 8 => setup_oscs(d, g, vc),
                1..=3 => check_osc(d, g, vc, 0),
                5..=7 => check_osc(d, g, vc, 1),
                9..=11 => check_osc(d, g, vc, 2),
                12 | 13 => lfo_setup(d, g, vc),
                14 => filter_setup(d, vc),
                16 => vc.filter_env_own = d.filter_env_own,
                17 => vc.ring = d.osc[0].ring != 0,
                _ => {}
            }
        }
        if i == 0 || i == 4 || i == 8 {
            let b = i / 4 * 7;
            self.set_param(b + 1, self.p[b + 1], true);
            self.set_param(b + 3, self.p[b + 3], true);
            self.set_param(b, self.p[b], true);
        }
    }

    fn set_param(&mut self, idx0: usize, value0: f64, propagate: bool) {
        let (mut idx, mut value) = (idx0, value0);
        loop {
            self.p[idx] = value;
            let x = value.clamp(0.0, 1.0);
            let mut chain = None;
            let k = (idx / 7).min(2);
            let mut rebuild = false;
            let wave = |d: &mut Data, chain: &mut Option<usize>| {
                let ok = &mut d.osc[k];
                let mut b = true;
                if x == 0.0 {
                    ok.kind = 2;
                } else if x == 0.1 {
                    ok.kind = 1;
                } else if x == 0.2 {
                    ok.kind = 0;
                } else if x == 0.3 {
                    ok.kind = 4;
                } else {
                    b = false;
                    if x == 0.4 {
                        ok.kind = 3;
                    }
                }
                *chain = Some(k * 7 + 1);
                b
            };
            let d = &mut self.d;
            match idx {
                0 | 7 | 14 => {
                    d.osc[k].shape = 2 - (x * -96.0) as i32;
                    rebuild = true;
                }
                1 | 8 | 15 => d.osc[k].coarse = (((x * 48.0).floor() - 24.0) as i32) * 100,
                2 | 9 | 16 => d.osc[k].fine = (x * 200.0 - 100.0) as i32,
                3 | 10 | 17 => d.osc[k].level = (x * 100.0) as i32,
                4 | 11 | 18 => d.osc[k].lfo_pitch = (x * 200.0 - 100.0) as i32,
                5 | 12 | 19 => d.osc[k].env_pitch = (x * 200.0 - 100.0) as i32,
                6 | 13 | 20 => rebuild = wave(d, &mut chain),
                21 => d.lfo_delay = (x * 100.0) as i32,
                22 => d.lfo_rate = (x * 999.0) as i32,
                24 => {
                    if x == 0.0 {
                        d.lfo_shape = 2;
                    } else if x == 0.1 {
                        d.lfo_shape = 1;
                    } else if x == 0.2 {
                        d.lfo_shape = 0;
                    } else if x == 0.4 {
                        d.lfo_shape = 3;
                    }
                }
                26 => d.cutoff = (x * 255.0) as i32,
                27 => d.res = (x * 255.0) as i32,
                28 => d.env_amt = ((x - 0.5) * 255.0) as i32,
                29 => d.lfo_amt = ((x - 0.5) * 255.0) as i32,
                30 => d.key_track = x as f32,
                32 => d.mix_a = (x * 255.0) as i32,
                33 => d.mix_b = (x * 255.0) as i32,
                35 => {
                    d.amp_time[0] = (x * x * x * 8000.0) as i32;
                    d.amp_level[0] = 0xff;
                }
                36 => d.amp_time[1] = (x * x * 8000.0) as i32,
                37 => {
                    d.amp_level[1] = (x * 255.0) as i32;
                    d.amp_level[2] = d.amp_level[1];
                    d.amp_time[2] = -1;
                }
                38 => {
                    d.amp_level[3] = 0;
                    d.amp_time[3] = (x * x * 8000.0) as i32;
                }
                39 => {
                    self.gain = x as f32;
                    return;
                }
                41 => {
                    d.filt_time[0] = (x * x * x * 8000.0) as i32;
                    d.filt_level[0] = 0xff;
                }
                42 => d.filt_time[1] = (x * x * 8000.0) as i32,
                43 => {
                    d.filt_level[1] = (x * 255.0) as i32;
                    d.filt_level[2] = d.filt_level[1];
                    d.filt_time[2] = -1;
                }
                44 => {
                    d.filt_level[3] = 0;
                    d.filt_time[3] = (x * x * 8000.0) as i32;
                }
                _ => {}
            }
            if rebuild {
                self.rebuild(k);
            }
            if !propagate {
                return;
            }
            for n in 0..VOICES {
                self.update_voice(n, idx, x);
            }
            match chain {
                Some(c) => {
                    idx = c;
                    value = self.p[idx];
                }
                None => return,
            }
        }
    }

    fn update_voice(&mut self, n: usize, idx: usize, x: f64) {
        let Engine { d, g, voices, .. } = self;
        let v = &mut voices[n];
        let ms_rate = g.ms_rate;
        match idx {
            0 | 7 | 14 | 23 | 25 => {}
            1 | 8 | 15 => {
                if let Some(o) = &mut v.osc[idx / 7] {
                    if o.kind == 4 {
                        let c = x as f32 * 0.899_999_98 + 0.100_000_001;
                        o.ncoef = c * c;
                    }
                }
                osc_pitch_changed(d, v, idx / 7);
            }
            2 | 9 | 16 => osc_pitch_changed(d, v, idx / 7),
            3 | 10 | 17 => set_levels(d, v),
            4 | 11 | 18 => v.lfo_pitch[idx / 7] = d.osc[idx / 7].lfo_pitch as f32 * 12.0,
            5 | 12 | 19 => v.env_pitch[idx / 7] = d.osc[idx / 7].env_pitch as f32 * 12.0,
            6 | 13 | 20 => setup_oscs(d, g, v),
            21 | 22 => {
                if d.lfo_off != 0 {
                    v.lfo_on = 0;
                    v.lfo.out1 = 0.0;
                } else {
                    v.lfo_on = 1;
                    if idx == 22 {
                        v.lfo.set_rate(d.lfo_rate as u16, g.rate);
                    } else {
                        v.lfo.delay = d.lfo_delay as u16 as u32;
                    }
                }
            }
            24 => lfo_setup(d, g, v),
            26 => v.filter.base = d.cutoff as f32 / 255.0,
            27 => {
                v.filter.res = d.res as u16;
                v.filter.set_res(v.filter.res as i32);
            }
            28 => {
                if v.env_amt_on != 0 {
                    v.env_amt = d.env_amt as f32 * 0.0078125;
                } else {
                    filter_setup(d, v);
                }
            }
            29 => {
                if v.lfo_amt_on != 0 {
                    v.lfo_amt = d.lfo_amt as f32 * 0.0078125;
                } else {
                    filter_setup(d, v);
                }
            }
            35 => v.amp.set_time(0, d.amp_time[0], ms_rate),
            36 => v.amp.set_time(1, d.amp_time[1], ms_rate),
            37 => v.amp.set_sustain(d.amp_level[2], ms_rate),
            38 => v.amp.set_time(3, d.amp_time[3].max(2), ms_rate),
            39 | 40 => {}
            41 => v.filt.set_time(0, d.filt_time[0], ms_rate),
            42 => v.filt.set_time(1, d.filt_time[1], ms_rate),
            43 => v.filt.set_sustain(d.filt_level[2], ms_rate),
            44 => v.filt.set_time(3, d.filt_time[3].max(1), ms_rate),
            _ => filter_setup(d, v),
        }
    }

    fn init_voice(&mut self, n: usize, keep_playing: bool) {
        let r = if self.d.quality != 0 && self.d.render_mode == 0 { self.g.rate * 2.0 } else { self.g.rate };
        self.g.build(r);
        let ms_rate = self.g.ms_rate;
        fn env_from(e: &mut Env, times: &mut [i32; 5], levels: &[i32; 5], min_release: i32, ms_rate: f32) {
            if times[3] < min_release {
                times[3] = min_release;
            }
            let mut t = [0u32; 5];
            let mut l = [0u16; 5];
            for i in 0..5 {
                t[i] = times[i] as u32;
                let s = (levels[i] << 8) as u16;
                l[i] = if s == 0x100 { 1 } else { s };
            }
            e.setup(&t, &l, ms_rate);
        }
        {
            let Engine { d, g, voices, .. } = self;
            let v = &mut voices[n];
            v.quality = d.quality;
            v.render_mode = d.render_mode;
            env_from(&mut v.amp, &mut d.amp_time, &d.amp_level, 2, ms_rate);
            v.filter_env_own = d.filter_env_own;
            env_from(&mut v.filt, &mut d.filt_time, &d.filt_level, 1, ms_rate);
            lfo_setup(d, g, v);
            setup_oscs(d, g, v);
        }
        for k in 0..3 {
            if self.d.osc[k].off == 0 {
                self.rebuild(k);
            }
        }
        let Engine { d, g, voices, .. } = self;
        let v = &mut voices[n];
        v.ring = d.osc[0].ring != 0;
        v.filter_on = 0;
        if d.filter_mark as u16 != FILTER_OFF {
            filter_setup(d, v);
            v.filter.clear_state();
        }
        v.counter = 0;
        g.crt_rand = 666;
        for k in 0..3 {
            if let Some(o) = &v.osc[k] {
                v.osc_base[k] = o.base;
            }
        }
        let b = v.osc_base;
        if let Some(o) = &mut v.osc[0] {
            o.base = b[0];
        }
        if let Some(o) = &mut v.osc[1] {
            o.base = b[1].wrapping_sub(4);
        }
        if let Some(o) = &mut v.osc[2] {
            o.base = b[2].wrapping_add(4);
        }
        for o in v.osc.iter_mut().flatten() {
            o.set_pitch(0, g);
        }
        v.lfo.reset(0, g);
        v.smooth = 0.0;
        v.pitch_offset = 0.0;
        if !keep_playing {
            v.amp.stage = 4;
            v.filt.stage = 4;
        }
    }

    fn set_spread(&mut self) {
        let (mut up, mut down, mut cur) = (-8.0f64, 8.0f64, 0.0f64);
        let step = 8.0 / (VOICES / 2).max(1) as f64;
        for v in self.voices.iter_mut() {
            v.spread = cur as i32;
            if 0.0 <= cur {
                cur = up;
                up += step;
            } else {
                cur = down;
                down -= step;
            }
        }
    }

    fn chorus_setup(&mut self) {
        let len = 333 + self.g.chorus_turn;
        self.g.chorus_turn = (self.g.chorus_turn + 5) % 0x35;
        self.rpos = (65536.0f32 - (self.g.rate / 1000.0) * 20.0) as f64;
        let dd = 0.12 * 0.12 * 0.5;
        self.speed_max = dd + 1.0;
        self.speed_min = 1.0 - dd;
        let f = len as f32 * self.g.ms_rate;
        self.speed = 1.0;
        let s = (self.speed_max - self.speed_min) / f as f64;
        self.speed_step = -(s + s);
        self.tail = 0;
        self.tail_len = ((self.g.rate / 1000.0) * 20.0) as i32;
    }

    fn voice_pitch(&mut self, n: usize, p: i32) {
        let mut x = p.wrapping_add(self.pitch_base);
        if x < 100 {
            x = 100;
        }
        let Engine { d, voices, .. } = self;
        let v = &mut voices[n];
        v.pitch = x + 0x960;
        for k in 0..3 {
            osc_pitch_changed(d, v, k);
        }
    }

    fn note_on_voice(&mut self, n: usize, p: i32, counter: u32, fcut: f32, fres: f32) {
        let mut x = (p as u32).wrapping_add(self.pitch_base as u32) as i32;
        if x < 100 {
            x = 100;
        }
        let Engine { d, g, voices, .. } = self;
        let v = &mut voices[n];
        v.pitch = x + 0x960;
        for k in 0..3 {
            osc_pitch_changed(d, v, k);
        }
        let r = (v.filter.res as i32 - (fres * -255.0) as i32).clamp(0, 0xff);
        v.filter.set_res(r);
        v.cutoff_param = x as f32 / 12700.0 * d.key_track + fcut;
        v.counter = 0;
        if v.amp.level == 0.0 && v.filter_on != 0 {
            v.filter.clear_state();
        }
        v.amp.count = v.amp.counts[0];
        v.amp.step = v.amp.steps[0];
        v.filt.count = v.filt.counts[0];
        v.filt.step = v.filt.steps[0];
        v.amp.stage = 0;
        v.amp.level = 0.0;
        v.filt.stage = 0;
        v.filt.level = 0.0;
        let b = v.osc_base;
        if let Some(o) = &mut v.osc[0] {
            o.base = b[0];
        }
        if let Some(o) = &mut v.osc[1] {
            o.base = b[1].wrapping_sub(4);
        }
        if let Some(o) = &mut v.osc[2] {
            o.base = b[2].wrapping_add(4);
        }
        for o in v.osc.iter_mut().flatten() {
            o.reset_phase2();
        }
        for o in v.osc.iter_mut().flatten() {
            o.set_pitch(0, g);
        }
        if v.lfo_on == 1 {
            let at = if v.lfo.retrigger != 0 { 0 } else { counter };
            v.lfo.reset(at, g);
        }
        v.smooth = 0.0;
    }

    fn host_lr(pan: i32, vol: f32) -> (f32, f32) {
        super::voice::pan_law(pan as f32 * 0.015625, vol)
    }

    /// FL's TriggerVoice reads the old record's integer pitch as a float: the first block
    /// plays a pitch the next render corrects.
    fn pitch_as_float(p: i32) -> i32 {
        let f = f32::from_bits(p as u32);
        if !(f > -2147483648.0 && f < 2147483648.0) {
            i32::MIN
        } else {
            f as i32
        }
    }

    fn trigger(&mut self, id: i32, pan: i32, vol: f32, pitch: i32) -> usize {
        let slot = match (0..VOICES).find(|&i| !self.slots[i].used) {
            Some(s) => s,
            None => {
                let mut best = None;
                let mut best_age = 0u32;
                for i in 0..VOICES {
                    let age = self.g.blocks.wrapping_sub(self.slots[i].released);
                    if age != self.g.blocks && best_age < age {
                        best = Some(i);
                        best_age = age;
                    }
                }
                let best = best.unwrap_or_else(|| {
                    let (mut b, mut top) = (0, 0u32);
                    for i in 0..VOICES {
                        if top < self.slots[i].started {
                            top = self.slots[i].started;
                            b = i;
                        }
                    }
                    b
                });
                self.voices[best].amp.stage = 4;
                self.voices[best].filt.stage = 4;
                best
            }
        };
        let (l, r) = Self::host_lr(pan, self.gain * vol);
        self.slots[slot] = Slot { used: true, id, pan, vol, pitch, l, r, started: self.g.blocks, ..Default::default() };
        let p = (Self::pitch_as_float(pitch) as u32).wrapping_add(0x960) as i32;
        let samples = self.samples;
        self.note_on_voice(slot, p, samples, 0.0, 0.0);
        slot
    }

    fn release(&mut self, slot: usize) {
        if !self.slots[slot].used {
            return;
        }
        self.slots[slot].released = self.g.blocks;
        self.voices[slot].amp.release();
        self.voices[slot].filt.release();
    }

    fn kill(&mut self, slot: usize) {
        if !self.slots[slot].used {
            return;
        }
        self.voices[slot].amp.stage = 4;
        self.voices[slot].filt.stage = 4;
        self.slots[slot].used = false;
    }

    fn render_voice(&mut self, n: usize, len: usize) {
        let Engine { d, g, voices, mono, .. } = self;
        let v = &mut voices[n];
        if v.amp.stage == 4 {
            return;
        }
        let mut sm = v.smooth;
        let ring = v.ring && v.osc[0].is_some() && v.osc[1].is_some();
        let la = [v.lfo_pitch[0] != 0.0, v.lfo_pitch[1] != 0.0, v.lfo_pitch[2] != 0.0];
        let ea = [v.env_pitch[0] != 0.0, v.env_pitch[1] != 0.0, v.env_pitch[2] != 0.0];
        let mut c = v.counter;
        let (mut lfo_a, mut lfo_b) = (0.0f32, 0.0f32);
        for out in mono[..len].iter_mut() {
            let env = v.amp.tick(true);
            let fe = v.filt.tick(false);
            let fenv = if v.filter_env_own != 0 { fe } else { env };
            if v.lfo_on == 1 {
                v.lfo.tick(g);
                lfo_a = v.lfo.out1;
                lfo_b = v.lfo.out2;
            }
            let control = c & 0x1f == 0;
            let mut s = 0.0f32;
            for k in 0..3 {
                let (po, lp, ep) = (v.pitch_offset, v.lfo_pitch[k], v.env_pitch[k]);
                if let Some(o) = &mut v.osc[k] {
                    if control {
                        let mut p = po;
                        if la[k] {
                            p += lfo_b * lp;
                        }
                        if ea[k] {
                            p += env * ep;
                        }
                        o.set_pitch(p as i32, g);
                    }
                    let x = o.render(d, g) * o.level;
                    s = match k {
                        0 => x + 0.0,
                        1 if ring => s * (x + x),
                        _ => s + x,
                    };
                }
            }
            if v.filter_on != 0 {
                if control {
                    let mut f = v.cutoff_param;
                    if v.env_amt_on != 0 {
                        f += fenv * v.env_amt;
                    }
                    if v.lfo_amt_on != 0 {
                        f += lfo_a * v.lfo_amt;
                    }
                    v.filter.set_cutoff(f, g.rate_ratio);
                }
                s = v.filter.process(s);
            }
            sm += (env * env - sm) * 0.029_999_999;
            if sm < 5.960_465e-8 && -5.960_465e-8 < sm {
                sm = 0.0;
            }
            *out = s * sm;
            c = c.wrapping_add(1);
        }
        v.smooth = sm;
        v.counter = c;
    }

    fn chorus_tap(&mut self, input: f32) -> f32 {
        self.line[self.wpos as usize] = input;
        self.wpos = (self.wpos + 1) & 0xffff;
        let p = self.rpos;
        let i = p as i32;
        let a = self.line[(i & 0xffff) as usize];
        let b = self.line[(i as i16).wrapping_add(1) as u16 as usize];
        let np = self.speed + p;
        self.rpos = np;
        if 65536.0 <= np {
            self.rpos = np - 65536.0;
        }
        let st = self.speed_step;
        let ns = st + self.speed;
        self.speed = ns;
        if ns <= 0.9928 || 1.0072 <= ns {
            self.speed_step = -st;
            if self.speed_min <= ns {
                if self.speed_max < ns {
                    self.speed = self.speed_max;
                }
            } else {
                self.speed = self.speed_min;
            }
        }
        (b - a) * (p as f32 - i as f32) + a
    }

    /// Gen_Render into ol / or (zeroed, at most CHUNK frames); returns the finished slots as bits.
    fn render(&mut self, ol: &mut [f32], or: &mut [f32]) -> u32 {
        let n = ol.len();
        let mut any = false;
        for i in 0..VOICES {
            if !self.slots[i].used || self.voices[i].amp.stage == 4 {
                continue;
            }
            if !any {
                self.mix_l[..n].fill(0.0);
                self.mix_r[..n].fill(0.0);
                any = true;
            }
            let s = self.slots[i];
            let mut s2 = s;
            if s.ramp == 0 {
                let (l, r) = Self::host_lr(s.pan, s.vol * self.gain);
                if l != s.l || r != s.r {
                    s2.ramp = 0x80;
                    s2.dl = (l - s.l) * 0.0078125;
                    s2.dr = (r - s.r) * 0.0078125;
                }
            }
            self.voice_pitch(i, s.pitch + 0x960);
            {
                let mut f = self.pitch_base as f32 + (s.pitch + 0x960) as f32;
                if !(100.0 <= f) {
                    f = 100.0;
                }
                self.voices[i].cutoff_param = (f / 12700.0) * self.d.key_track + s.fcut;
            }
            if s.fres != s.last_res {
                s2.last_res = s.fres;
                let x = (self.voices[i].filter.res as i32 + (s.fres * 255.0) as i32).clamp(0, 0xff);
                self.voices[i].filter.set_res(x);
            }
            self.render_voice(i, n);
            let (mut l, mut r, mut ramp) = (s2.l, s2.r, s2.ramp);
            for j in 0..n {
                let x = self.mono[j];
                if ramp != 0 {
                    l += s2.dl;
                    r += s2.dr;
                    ramp -= 1;
                }
                self.mix_l[j] += x * l;
                self.mix_r[j] += x * r;
            }
            s2.l = l;
            s2.r = r;
            s2.ramp = ramp;
            self.slots[i] = s2;
        }
        let mut written = n;
        if any {
            if self.chorus_on == 0 {
                for j in 0..n {
                    ol[j] += self.mix_l[j];
                    or[j] += self.mix_r[j];
                }
                for o in ol.iter_mut() {
                    if self.tail == 0 {
                        break;
                    }
                    *o += self.chorus_tap(0.0);
                    self.tail -= 1;
                }
            } else {
                for j in 0..n {
                    ol[j] += self.chorus_tap(self.mix_l[j]);
                    or[j] += self.mix_r[j];
                }
                self.tail = self.tail_len;
            }
        } else if self.chorus_on == 0 || self.tail == 0 {
            written = 0;
        } else {
            let mut left = n;
            for o in ol.iter_mut() {
                *o += self.chorus_tap(0.0);
                self.tail -= 1;
                if self.tail == 0 {
                    break;
                }
                left -= 1;
            }
            written = n - left;
        }
        let mut finished = 0u32;
        for i in 0..VOICES {
            if self.slots[i].used && self.voices[i].amp.stage == 4 {
                finished |= 1 << i;
            }
        }
        self.samples = self.samples.wrapping_add(written as u32);
        self.g.blocks = self.g.blocks.wrapping_add(1);
        finished
    }
}

// ------------------------------------------------------------------------------ the device

struct Primer {
    eng: Box<Engine>,
    last: [f32; HOST_PARAMS],
    held: [i32; 128],
    open: [bool; VOICES],
    tune: [f32; 128],
    bend: f32,
}

impl Primer {
    fn new() -> Self {
        let mut eng = Engine::new();
        eng.set_rate(44100.0);
        Self { eng, last: std::array::from_fn(|i| P[i].default), held: [-1; 128], open: [false; VOICES], tune: [0.0; 128], bend: 0.0 }
    }

    fn key_pitch(&self, k: usize) -> i32 {
        100 * (k as i32 - 60) + (self.tune[k] + self.bend).round() as i32
    }

    fn event(&mut self, e: &MidiEvent) {
        let k = e.d1.min(127) as usize;
        match e.status & 0xf0 {
            0x90 if e.d2 > 0 => {
                if self.held[k] >= 0 {
                    let h = self.held[k] as usize;
                    self.eng.release(h);
                    self.open[h] = false;
                }
                self.tune[k] = 0.0;
                let vol = super::voice::velocity_level(e.d2 as f64 / 127.0);
                let sl = self.eng.trigger(k as i32, 0, vol, self.key_pitch(k));
                for h in self.held.iter_mut() {
                    if *h == sl as i32 {
                        *h = -1;
                    }
                }
                self.held[k] = sl as i32;
                self.open[sl] = true;
            }
            0x80 | 0x90 => {
                for v in 0..VOICES {
                    if self.open[v] && self.eng.slots[v].used && self.eng.slots[v].id == k as i32 {
                        self.eng.release(v);
                        self.open[v] = false;
                    }
                }
                self.held[k] = -1;
            }
            0xb0 if e.d1 == 120 || e.d1 == 123 => {
                for v in 0..VOICES {
                    if e.d1 == 120 {
                        self.eng.kill(v);
                    } else {
                        self.eng.release(v);
                    }
                    self.open[v] = false;
                }
                self.held = [-1; 128];
            }
            0xe0 => {
                self.bend = ((((e.d2 as i32) << 7) | e.d1 as i32) - 8192) as f32 / 8192.0 * 200.0;
                self.repitch();
            }
            _ if e.status == TUNING => {
                self.tune[k] = e.tuning as f32 / 100.0;
                self.repitch();
            }
            _ => {}
        }
    }

    fn repitch(&mut self) {
        for v in 0..VOICES {
            let s = self.eng.slots[v];
            if s.used && (0..128).contains(&s.id) {
                self.eng.slots[v].pitch = self.key_pitch(s.id as usize);
            }
        }
    }
}

impl Dsp for Primer {
    fn reset(&mut self, sr: f32) {
        let sr = if sr > 0.0 { sr as f64 } else { 44100.0 };
        for v in 0..VOICES {
            self.eng.kill(v);
        }
        self.eng.set_rate(sr);
        self.held = [-1; 128];
        self.open = [false; VOICES];
    }

    fn process(&mut self, cx: &Cx, _input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        for h in 0..HOST_PARAMS {
            if cx.p[h] != self.last[h] {
                self.last[h] = cx.p[h];
                self.eng.host_set(h, host_raw(h, cx.p[h]));
            }
        }
        let [l, r] = output;
        l.fill(0.0);
        r.fill(0.0);
        let n = l.len();
        let mut ev = 0;
        let mut pos = 0;
        while pos < n {
            while ev < events.len() && events[ev].offset as usize <= pos {
                self.event(&events[ev]);
                ev += 1;
            }
            let until = events.get(ev).map_or(n, |e| (e.offset as usize).clamp(pos + 1, n));
            let len = (until - pos).min(CHUNK);
            let finished = self.eng.render(&mut l[pos..pos + len], &mut r[pos..pos + len]);
            for i in 0..VOICES {
                if finished & (1 << i) != 0 {
                    for h in self.held.iter_mut() {
                        if *h == i as i32 {
                            *h = -1;
                        }
                    }
                    self.open[i] = false;
                    self.eng.kill(i);
                }
            }
            pos += len;
        }
        while ev < events.len() {
            self.event(&events[ev]);
            ev += 1;
        }
    }
}

// ------------------------------------------------------------------------------ FL's state

/// FL's saved SimSynth state (564 bytes: 45 doubles, 19 switches, version) as the 58 controls,
/// as the plugin's front-end reads them back after loading it.
pub fn simsynth_params(b: &[u8]) -> Option<Vec<f32>> {
    if b.len() < STATE_BYTES {
        return None;
    }
    let mut q = [0.0f64; NUM_P];
    for (i, v) in q.iter_mut().enumerate() {
        *v = f64::from_le_bytes(b[8 * i..8 * i + 8].try_into().ok()?);
        if !v.is_finite() {
            return None;
        }
    }
    let sw = 0x168 + 19 * 4;
    let s: Vec<i32> = (0..NUM_S).map(|i| super::i32_at(b, sw + 4 * i).unwrap_or(0)).collect();
    let version = super::i32_at(b, STATE_BYTES - 4)?;
    if version == 0 {
        q[39] *= 0.75;
    }
    if version < 5 {
        for k in [1, 8, 15] {
            let mut x = (q[k] * 24.0 + -12.0) as i32;
            if q[k + 5] == 0.3 {
                x += 12;
            }
            q[k] = (x + 24) as f64 / 48.0;
        }
    }
    if version < 13 {
        for k in [1, 8, 15] {
            let x = (q[k] * 48.0 - 24.0) as i32;
            q[k] = (x + 24) as f64 / 48.0;
        }
    }
    let mut out = Vec::with_capacity(HOST_PARAMS);
    for (h, &(kind, index, scale)) in HOST.iter().enumerate() {
        let d = &P[h];
        let v = match kind {
            0 => (s[index] != 0) as i32 as f32,
            2 => {
                let x = q[index];
                (if x == 0.0 {
                    2
                } else if x == 0.4 {
                    3
                } else if x == 0.2 {
                    0
                } else if x == 0.3 {
                    4
                } else {
                    1
                }) as f32
            }
            _ => {
                // the front-end's read-back and re-set, then the value it shows
                let mut v = (scale as f64 * q[index]).floor() as i32;
                if scale == 20160 {
                    v = ((v as f64 * 0.002380952380952381).round_ties_even() as i32) * 420;
                }
                let p = v as f64 / scale as f64;
                let shown = (scale as f64 * p).floor() as i32;
                if scale == 20160 {
                    (shown as f64 / 420.0).round_ties_even() as f32 - 24.0
                } else {
                    shown as f32
                }
            }
        };
        out.push(v.clamp(d.min, d.max));
    }
    if out[57] > 3.0 {
        out[57] = 2.0;
    }
    Some(out)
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

    fn primer(set: &[(&str, f32)]) -> Box<dyn Plugin> {
        let mut p = crate::plugins::builtin::create("karvus.primer", 48000.0).unwrap();
        p.activate(48000.0, 512).unwrap();
        let sh = p.builtin_shared().unwrap();
        for (name, v) in set {
            let i = super::P.iter().position(|d| d.name == *name).unwrap();
            sh.set(i, *v);
        }
        p
    }

    fn hz(s: &[f32]) -> f64 {
        let ups = s.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count() as f64;
        ups / (s.len() as f64 / 48000.0)
    }

    /// Key 69 on a lone triangle plays 440 Hz (+4 cents, FL's default fine tune), releases to
    /// silence; the default patch sounds; the filter, chorus and all three oscillators stay finite.
    #[test]
    fn primer_plays() {
        let mut p = primer(&[("Osc 1 wave", 2.0)]);
        let y = play(&mut p, 70, &[(0, note(0, true, 69)), (40, note(0, false, 69))]);
        let f = hz(&y[4800..19200]);
        assert!((f - 441.0).abs() < 5.0, "{f} Hz");
        assert!(y[4800..19200].iter().fold(0.0f32, |m, x| m.max(x.abs())) > 0.01);
        assert!(y[56 * 512..].iter().all(|x| x.abs() < 1e-6), "still sounding after the release");

        let mut p = primer(&[("Osc 2", 1.0), ("Osc 3", 1.0), ("Filter", 1.0), ("Chorus", 1.0), ("LFO", 1.0), ("Osc 2 wave", 3.0), ("Osc 1 warm", 1.0), ("Ring mod", 1.0)]);
        let y = play(&mut p, 40, &[(0, note(0, true, 60)), (0, note(5, true, 64)), (20, note(0, false, 60)), (20, note(0, false, 64))]);
        assert!(y[2000..10000].iter().fold(0.0f32, |m, x| m.max(x.abs())) > 0.001);
    }

    /// FL's default state (the front-end's patch, version 14) reads back as the defaults.
    #[test]
    fn primer_state() {
        let mut st = vec![0u8; super::STATE_BYTES];
        for (i, v) in super::FRONT_P.iter().enumerate() {
            st[8 * i..8 * i + 8].copy_from_slice(&v.to_le_bytes());
        }
        for (i, v) in super::FRONT_S.iter().enumerate() {
            let o = 0x168 + 19 * 4 + 4 * i;
            st[o..o + 4].copy_from_slice(&v.to_le_bytes());
        }
        let n = st.len();
        st[n - 4..].copy_from_slice(&14i32.to_le_bytes());
        let p = super::simsynth_params(&st).unwrap();
        let want: Vec<f32> = super::P.iter().map(|d| d.default).collect();
        assert_eq!(p, want);
        let (id, q, _) = super::super::generator("SimSynth", &st, &[], None, 96).unwrap();
        assert_eq!((id, q), ("karvus.primer", want));
        assert!(super::simsynth_params(&st[..500]).is_none());
    }
}
