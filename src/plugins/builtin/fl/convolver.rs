// SPDX-License-Identifier: AGPL-3.0-or-later
//! Impulse: a zero-latency stereo convolution reverb, compatible with FL Studio's Fruity
//! Convolver. Ported from LYNX SHARE (src/core/ConvolverFx.cpp / ConvolverFx.h and
//! BlockConvolver.h, AGPL-3.0-or-later, © the LYNX SHARE authors), a clean-room rebuild (no
//! Image-Line code or data).
//!
//! The impulse response comes with the data block: FL's saved state with its embedded WAV (the
//! kernel is built as FL builds it: normalisation, volume, self-convolution blend, speed
//! resampling, EQ curve, silence trimming and predelay), or a plain RIFF/WAVE file. With no
//! data, an IR FL keeps as a file path, or audio that cannot be decoded, it uses a generated
//! default: 0.6 s of decaying stereo noise (deterministic). The engine runs input matrix →
//! partitioned convolution (a direct 128-tap head, then FFT levels spread over the block) →
//! dry + wet matrix with FL's gain ramps. Not ported: WavPack-compressed IRs, reading IR files
//! from an FL installation, the time envelopes other than a flat volume, the curve editor.

use super::envmap::Map;
use super::i32_at;
use crate::dsp::effects::{text, ParamDesc};
use crate::plugins::builtin::{Cx, Desc, Dsp};
use crate::plugins::MidiEvent;
use rustfft::num_complex::Complex;
use std::sync::OnceLock;

type C64 = Complex<f64>;
type C32 = Complex<f32>;

const PI: f64 = std::f64::consts::PI;
const SILENCE: f32 = 5.960_464_48e-08;
const QUIET_INPUT: f32 = 1.000_000_01e-06;
const CHUNK: usize = 512;
const RANGES: [(i32, i32); 4] = [(0, 1000), (0, 1000), (-1000, 1000), (-1000, 1000)];

/// FL's level law of the dry control: (e^(2.39789534·x) − 1)·0.1, exactly 1 at full scale.
fn dry_gain(v: i32) -> f32 {
    let x = v as f32 * 0.001;
    if x == 1.0 {
        return 1.0;
    }
    ((((x * 2.397_895_3) as f64).exp() - 1.0) * 0.1f32 as f64) as f32
}

/// The wet control: (1001^x − 1)·0.001.
fn wet_gain(v: i32) -> f32 {
    let x = v as f32 * 0.001;
    let e = ((x as f64 * 1001f64.ln()).exp() - 1.0) as f32;
    (e as f64 * 0.001) as f32
}

fn db(g: f32) -> String {
    if g <= 0.0 {
        "-inf dB".into()
    } else {
        format!("{:.1} dB", 20.0 * (g as f64).log10())
    }
}

fn sep_text(v: f32) -> String {
    let v = v.round() as i32;
    match v {
        0 => "Original".into(),
        v => format!("{}% {}", (v.abs() as f64 / 10.0).round() as i32, if v > 0 { "merged" } else { "separated" }),
    }
}

const P: &[ParamDesc] = &[
    text("Dry", 0.0, 1000.0, 1000.0, |v| db(dry_gain(v.round() as i32))),
    text("Wet", 0.0, 1000.0, 1000.0, |v| db(wet_gain(v.round() as i32))),
    text("Input stereo", -1000.0, 1000.0, 0.0, sep_text),
    text("Wet stereo", -1000.0, 1000.0, 0.0, sep_text),
];

pub static IMPULSE: Desc = Desc {
    id: "karvus.impulse",
    name: "Impulse",
    category: "Space",
    instrument: false,
    help: "Zero-latency convolution reverb with dry / wet levels and stereo separation of the input and the wet signal. Plays the impulse response of imported .flp projects (or a generated room). ",
    params: P,
    meters: 0,
    scope: 0,
    new: || Box::new(Impulse::new()),
};

// ------------------------------------------------------------------------------ state

/// What FL's plugin keeps in its state (versions 10…15).
#[derive(Clone, Debug)]
pub struct State {
    pub version: i32,
    pub params: [i32; 4],
    pub from_file: bool,
    pub wav: Vec<u8>,
    /// 4 time envelopes (Δt, level, tension, mode) and the EQ curve.
    pub envelopes: [Vec<(f64, f64, f32, u8)>; 5],
    pub flags: [u8; 4],
    /// page, predelay, blend, speed, EQ amount (raw).
    pub knobs: [i32; 5],
}

impl Default for State {
    fn default() -> Self {
        Self { version: 15, params: [1000, 1000, 0, 0], from_file: false, wav: Vec::new(), envelopes: Default::default(), flags: [0; 4], knobs: [0, 0, 0, 0, 1000] }
    }
}

pub fn parse_state(d: &[u8]) -> Option<State> {
    if d.len() < 4 + 16 + 2 {
        return None;
    }
    let raw = i32_at(d, 0)?;
    if raw >= 0xf0004 || raw <= 9 {
        return None;
    }
    let mut s = State { version: if raw > 0xffff { ((raw as u32) >> 16) as i32 } else { raw }, ..Default::default() };
    let mut o = 4;
    for k in 0..4 {
        s.params[k] = i32_at(d, o + 4 * k)?;
    }
    o += 16;
    s.from_file = d[o] != 0;
    o += 1;
    let mut len = d[o] as usize;
    o += 1;
    if len == 0xff {
        len = i32_at(d, o)? as u32 as usize;
        o += 4;
    }
    if d.len() < o + len {
        return None;
    }
    o += len; // the path (FL's own variables): not read
    if !s.from_file {
        let size = i32_at(d, o)?;
        o += 4;
        if size > 0 {
            let size = size as usize;
            if d.len() < o + size {
                return None;
            }
            s.wav = d[o..o + size].to_vec();
            o += size;
        }
    }
    o += 0x24; // editor header (selection / view)
    for e in 0..5 {
        let n = i32_at(d, o + 8)?;
        o += 12;
        if !(0..=100000).contains(&n) || d.len() < o + 24 * n as usize + 20 {
            return None;
        }
        for _ in 0..n {
            let dt = f64::from_le_bytes(d[o..o + 8].try_into().ok()?);
            let y = f64::from_le_bytes(d[o + 8..o + 16].try_into().ok()?);
            let t = f32::from_le_bytes(d[o + 16..o + 20].try_into().ok()?);
            s.envelopes[e].push((dt, y, t, d[o + 20]));
            o += 24;
        }
        o += 20;
    }
    if d.len() < o + 4 {
        return None;
    }
    s.flags.copy_from_slice(&d[o..o + 4]);
    o += 4;
    if s.version > 14 {
        i32_at(d, o)?;
        o += 4;
    }
    let nk = if s.version >= 11 { 5 } else { 4 };
    for k in 0..nk {
        s.knobs[k] = i32_at(d, o + 4 * k)?;
    }
    if nk == 4 {
        s.knobs[4] = 1000;
    }
    Some(s)
}

/// The four automatable controls of an FL state.
pub fn impulse_params(d: &[u8]) -> Option<Vec<f32>> {
    let s = parse_state(d)?;
    Some((0..4).map(|k| s.params[k].clamp(RANGES[k].0, RANGES[k].1) as f32).collect())
}

/// A decoded impulse response: planar channels and its rate.
struct Audio {
    l: Vec<f32>,
    r: Vec<f32>,
    rate: f64,
}

/// RIFF/WAVE: PCM 8/16/24/32, float 32/64, extensible.
fn decode_wav(b: &[u8]) -> Option<Audio> {
    if b.len() < 12 || &b[..4] != b"RIFF" || &b[8..12] != b"WAVE" {
        return None;
    }
    let u16_at = |o: usize| b[o] as u32 | (b[o + 1] as u32) << 8;
    let mut o = 12;
    let (mut tag, mut channels, mut bits, mut rate) = (0u32, 0usize, 0usize, 0.0f64);
    let mut data: Option<(usize, usize)> = None;
    while o + 8 <= b.len() {
        let n = i32_at(b, o + 4)? as u32 as usize;
        let id = &b[o..o + 4];
        if id == b"fmt " && o + 8 + 16 <= b.len() {
            tag = u16_at(o + 8);
            channels = u16_at(o + 10) as usize;
            rate = i32_at(b, o + 12)? as u32 as f64;
            bits = u16_at(o + 22) as usize;
            if tag == 0xfffe && n >= 40 && o + 8 + 26 <= b.len() {
                tag = u16_at(o + 8 + 24);
            }
        } else if id == b"data" {
            data = Some((o + 8, n.min(b.len() - (o + 8))));
        }
        o = o.checked_add(8 + n + (n & 1))?;
    }
    let (start, size) = data?;
    let bytes = bits / 8;
    if channels == 0 || rate <= 0.0 || bytes == 0 || !((tag == 1 && bytes <= 4) || (tag == 3 && (bytes == 4 || bytes == 8))) {
        return None;
    }
    let frames = size / (bytes * channels);
    let sample = |p: usize| -> f32 {
        let q = &b[p..p + bytes];
        match (tag, bytes) {
            (3, 4) => f32::from_le_bytes([q[0], q[1], q[2], q[3]]),
            (3, _) => f64::from_le_bytes(q.try_into().unwrap_or([0; 8])) as f32,
            (_, 1) => (q[0] as i32 - 128) as f32 * (1.0 / 128.0),
            (_, 2) => i16::from_le_bytes([q[0], q[1]]) as f32 * (1.0 / 32768.0),
            (_, 3) => {
                let mut v = q[0] as i32 | (q[1] as i32) << 8 | (q[2] as i32) << 16;
                if v & 0x80_0000 != 0 {
                    v -= 0x100_0000;
                }
                v as f32 * (1.0 / 8_388_608.0)
            }
            _ => (i32::from_le_bytes([q[0], q[1], q[2], q[3]]) as f64 * (1.0 / 2_147_483_648.0)) as f32,
        }
    };
    let mut a = Audio { l: Vec::with_capacity(frames), r: Vec::with_capacity(frames), rate };
    for i in 0..frames {
        let p = start + i * bytes * channels;
        let l = sample(p);
        a.l.push(l);
        a.r.push(if channels > 1 { sample(p + bytes) } else { l });
    }
    Some(a)
}

/// The default room: 0.6 s of decaying stereo noise at 44.1 kHz (a fixed seed), its energy
/// brought to 0.3 per channel.
fn default_ir() -> Audio {
    let n = 26460;
    let mut seed = 0x1234_5678u32;
    let mut noise = || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 8) as f32 / (1u32 << 23) as f32 - 1.0
    };
    let mut l = Vec::with_capacity(n);
    let mut r = Vec::with_capacity(n);
    for i in 0..n {
        let env = (-(i as f32) / 44100.0 / 0.11).exp();
        l.push(noise() * env);
        r.push(noise() * env);
    }
    for c in [&mut l, &mut r] {
        let e: f32 = c.iter().map(|x| x * x).sum();
        let g = (0.3 / e).sqrt();
        for x in c.iter_mut() {
            *x *= g;
        }
    }
    Audio { l, r, rate: 44100.0 }
}

// ------------------------------------------------------------------------------ kernel preparation

fn pow2_at_least(v: usize) -> usize {
    v.max(1).next_power_of_two()
}

/// An unscaled transform (both directions), for the one-off kernel preparation.
fn fft(z: &mut [C64], inverse: bool) {
    let mut planner = rustfft::FftPlanner::<f64>::new();
    let plan = if inverse { planner.plan_fft_inverse(z.len()) } else { planner.plan_fft_forward(z.len()) };
    plan.process(z);
}

/// The loudest 300 ms window of L² + R² gives the RMS `pk`; the gain brings it to 0.05.
fn normalise_gain(l: &[f32], r: &[f32], rate: f64) -> f32 {
    let win = (300.0 * rate * 0.001).round_ties_even() as usize;
    if win == 0 || l.is_empty() {
        return 0.0;
    }
    let mut c = vec![0.0f64; l.len() + 1];
    for i in 0..l.len() {
        c[i + 1] = c[i] + l[i] as f64 * l[i] as f64 + r[i] as f64 * r[i] as f64;
    }
    let mut best = 0.0f64;
    for j in 0..l.len() {
        let lo = (j + 1).saturating_sub(win);
        best = best.max(c[j + 1] - c[lo]);
    }
    let pk = (best / (win as f64 * 2.0)).sqrt() as f32;
    if !(pk > 0.0) {
        return 0.0;
    }
    (0.05 / pk as f64) as f32
}

/// "Blend": x·(1 − k/2) + (k/2)·g·(x ∗ x), the self-convolution cut to the sample's length.
fn self_convolve(l: &mut [f32], r: &mut [f32], k: f32) {
    let n = l.len();
    if n == 0 {
        return;
    }
    let (mut el, mut er) = (0.0f64, 0.0f64);
    for i in 0..n {
        el += l[i] as f64 * l[i] as f64;
        er += r[i] as f64 * r[i] as f64;
    }
    let e = el.max(er);
    let g = if e == 0.0 { 1.0 } else { (1.0 / e.sqrt()) as f32 };
    let b = k * 0.5;
    let a = 1.0 - k * 0.5;
    let bb = b * g;
    let size = pow2_at_least(2 * n);
    let mut z = vec![C64::new(0.0, 0.0); size];
    for i in 0..n {
        z[i] = C64::new(l[i] as f64, r[i] as f64);
    }
    fft(&mut z, false);
    let mut y = vec![C64::new(0.0, 0.0); size];
    for k2 in 0..size {
        let zk = z[k2];
        let zc = z[(size - k2) % size].conj();
        let xl = (zk + zc) * 0.5;
        let xr = (zk - zc) * C64::new(0.0, -0.5);
        y[k2] = xl * xl + C64::new(0.0, 1.0) * (xr * xr);
    }
    fft(&mut y, true);
    let inv = 1.0 / size as f64;
    for i in 0..n {
        l[i] = l[i] * a + (y[i].re * inv) as f32 * bb;
        r[i] = r[i] * a + (y[i].im * inv) as f32 * bb;
    }
}

/// FL's sample-player sinc resampler ("256 points"): a Blackman-like window over ±256 taps, the
/// cutoff lowered when shrinking; frames past either end repeat the first / last one.
fn resample(l: &mut Vec<f32>, r: &mut Vec<f32>, ratio: f64) {
    const N: i64 = 256;
    let n = l.len() as i64;
    if n == 0 {
        return;
    }
    let speed = 1.0 / ratio;
    let nout = ((n as f64 * ratio).round_ties_even() as i64).max(0);
    let w = if speed <= 1.0 { PI } else { PI / speed };
    let mut pos = vec![0.0f64; nout as usize];
    {
        let mut p = 0.0f64;
        let mut j = 0;
        while j < nout {
            let cnt = 1024.min(nout - j);
            let rp = p.round_ties_even() as i64;
            if rp < N - 1 + 3 || ((n - N - 3) as f64) <= p + speed * cnt as f64 {
                for k in 0..cnt {
                    pos[(j + k) as usize] = p;
                    p += speed;
                }
            } else {
                for k in 0..cnt {
                    pos[(j + k) as usize] = p + k as f64 * speed;
                }
                p += speed * cnt as f64;
            }
            j += cnt;
        }
    }
    let (cw, sw) = (w.cos(), w.sin());
    let (cn, sn) = ((PI / N as f64).cos(), (PI / N as f64).sin());
    let mut ol = Vec::with_capacity(nout as usize);
    let mut or = Vec::with_capacity(nout as usize);
    for &p in &pos {
        let i = p.floor() as i64;
        let f = p - i as f64 + 1e-25;
        let d0 = f + (N - 1) as f64;
        let (mut s1, mut c1) = ((w * d0).sin(), (w * d0).cos());
        let (mut s2, mut c2) = ((PI * d0 / N as f64).sin(), (PI * d0 / N as f64).cos());
        let (mut acc_l, mut acc_r) = (0.0f64, 0.0f64);
        for m in -N + 1..=N {
            let q = (i + m).clamp(0, n - 1) as usize;
            let d = f - m as f64;
            let (mut sv, mut cv) = (s1, c2);
            if d.abs() < 0.5 {
                sv = (w * d).sin();
                cv = (PI * d / N as f64).cos();
            }
            let h = sv / (PI * d) * (0.36 + cv + 0.64 * cv * cv) * 0.5;
            acc_l += h * l[q] as f64;
            acc_r += h * r[q] as f64;
            let ns1 = s1 * cw - c1 * sw;
            let nc1 = c1 * cw + s1 * sw;
            let ns2 = s2 * cn - c2 * sn;
            let nc2 = c2 * cn + s2 * sn;
            s1 = ns1;
            c1 = nc1;
            s2 = ns2;
            c2 = nc2;
        }
        ol.push(acc_l as f32);
        or.push(acc_r as f32);
    }
    *l = ol;
    *r = or;
}

/// A flat envelope (every level the same): that level (0.5 for an empty one).
fn flat(e: &[(f64, f64, f32, u8)]) -> Option<f64> {
    let Some(first) = e.first() else { return Some(0.5) };
    e.iter().all(|p| p.1 == first.1).then_some(first.1)
}

/// The EQ display's frequency axis: 130.8 Hz … 22 050 Hz, log-like, linear below.
struct FreqAxis {
    fmin: f64,
    fmax: f64,
    p1: f64,
    p4: f64,
    p6: f64,
}

fn freq_axis() -> &'static FreqAxis {
    static A: OnceLock<FreqAxis> = OnceLock::new();
    A.get_or_init(|| {
        let fmin = (0.057762265046662105f64 * -21.0).exp() * 440.0;
        let fmax = 22050.0;
        let c = fmax / fmin;
        FreqAxis { fmin, fmax, p1: 2f64.ln() / (fmax * 2.0 / fmin).ln(), p4: 1.0 / (c + 1.0).ln(), p6: c / (fmax - fmin) }
    })
}

impl FreqAxis {
    fn to_x(&self, hz: f64) -> f64 {
        if self.fmin <= hz {
            self.p1 + ((hz - self.fmin) * self.p6 + 1.0).ln() * self.p4 * (1.0 - self.p1)
        } else {
            hz * self.p1 / self.fmin
        }
    }
}

/// A curve level as a gain: (3^(2v) − 1)/2 — 0 = silence, 0.5 = unity, 1 = ×4.
fn level_gain(v: f64) -> f32 {
    let x = (v * 2.0) as f32;
    if x == 1.0 {
        return 1.0;
    }
    ((((x * 1.098_612_3) as f64).exp() - 1.0) * 0.5f32 as f64) as f32
}

/// A zero-phase response on M + 1 bins → its centred FIR of 2M taps (Hann-windowed).
fn centred_fir(mag: &[f32]) -> Vec<f32> {
    let m = mag.len() - 1;
    let n = 2 * m;
    let mut z = vec![C64::new(0.0, 0.0); n];
    for k in 0..=m {
        z[k] = C64::new(mag[k] as f64, 0.0);
    }
    for k in 1..m {
        z[n - k] = z[k];
    }
    fft(&mut z, true);
    let step = 2.0 * PI / (n + 1) as f64;
    (0..n)
        .map(|j| {
            let w = (0.5 - (step * (j + 1) as f64).cos() * 0.5) as f32;
            (z[(j + m) % n].re / n as f64 * w as f64) as f32
        })
        .collect()
}

/// y[t] = Σ h[m]·x[t + M − m] for t = from … from + count − 1, two real signals at once.
fn centred_convolve(h: &[f32], a: &[f32], b: Option<&[f32]>, from: usize, count: usize, out_a: &mut [f32], mut out_b: Option<&mut [f32]>) {
    let (k, n) = (h.len(), a.len());
    let mid = k / 2;
    let size = pow2_at_least(n + k - 1);
    let mut z = vec![C64::new(0.0, 0.0); size];
    let mut hz = vec![C64::new(0.0, 0.0); size];
    for i in 0..n {
        z[i] = C64::new(a[i] as f64, b.map_or(0.0, |b| b[i] as f64));
    }
    for i in 0..k {
        hz[i] = C64::new(h[i] as f64, 0.0);
    }
    fft(&mut z, false);
    fft(&mut hz, false);
    for i in 0..size {
        z[i] *= hz[i];
    }
    fft(&mut z, true);
    let inv = 1.0 / size as f64;
    for t in 0..count {
        let v = z[from + t + mid];
        out_a[t] = (v.re * inv) as f32;
        if let Some(ob) = out_b.as_deref_mut() {
            ob[t] = (v.im * inv) as f32;
        }
    }
}

/// The response smoother: a Gaussian on 65 537 bins made into its centred FIR.
fn smoothing_fir() -> &'static [f32] {
    static H: OnceLock<Vec<f32>> = OnceLock::new();
    H.get_or_init(|| {
        let n = 65537;
        let slope = (1.0 / (n as f64 * 0.0078125 * 0.25)) as f32;
        let g: Vec<f32> = (0..n)
            .map(|k| {
                let r = k as f32 * slope;
                (((r * r) * -0.5) as f64).exp() as f32
            })
            .collect();
        centred_fir(&g)
    })
}

/// The response smoothed along the frequency axis, each end extended by its own value.
fn smooth_response(g: &[f32]) -> Vec<f32> {
    let h = smoothing_fir();
    let (l, k) = (g.len() as i64, h.len() as i64);
    let s = k / 2;
    let mut sum = vec![0.0f64; k as usize + 1];
    for m in 0..k as usize {
        sum[m + 1] = sum[m] + h[m] as f64;
    }
    let range = |lo: i64, hi: i64| {
        let (lo, hi) = (lo.max(0), hi.min(k - 1));
        if hi < lo {
            0.0
        } else {
            sum[(hi + 1) as usize] - sum[lo as usize]
        }
    };
    let mut mid = vec![0.0f32; l as usize];
    centred_convolve(h, g, None, 0, l as usize, &mut mid, None);
    let (first, last) = (g[0] as f64, g[l as usize - 1] as f64);
    (0..l)
        .map(|t| {
            let ends = first * range(t + s + 1, l + t + s) + last * range(t + s - 2 * l + 1, t + s - l);
            (mid[t as usize] as f64 + ends) as f32
        })
        .collect()
}

/// The shaped EQ curve on the impulse response at `rate` (= host rate × speed), mixed by `amount`.
fn apply_eq_curve(l: &mut [f32], r: &mut [f32], curve: &[(f64, f64, f32, u8)], rate: f64, speed: f32, amount: f32) {
    let n = l.len();
    if n == 0 {
        return;
    }
    let want = (rate * 2.0).round_ties_even() as i64;
    let mut bits = 1;
    while (1i64 << bits) < want {
        bits += 1;
    }
    let m = 1usize << bits.clamp(4, 20);
    let ax = freq_axis();
    let q = rate / (m as f64 * ax.fmax * speed as f64 * 2.0);
    let map = Map::new(curve, 0.0);
    let mut cur = map.begin();
    let mut prev = 0.0;
    let g: Vec<f32> = (0..=m)
        .map(|k| {
            let x = (k as f64 * q) as f32;
            let pos = ax.to_x(x as f64 * ax.fmax) as f32 as f64;
            map.advance(&mut cur, pos - prev);
            prev = pos;
            level_gain(cur.value)
        })
        .collect();
    let h = centred_fir(&smooth_response(&g));
    let (mut fl, mut fr) = (vec![0.0f32; n], vec![0.0f32; n]);
    centred_convolve(&h, l, Some(r), 0, n, &mut fl, Some(&mut fr));
    let dry = 1.0 - amount;
    for i in 0..n {
        l[i] = fl[i] * amount + l[i] * dry;
        r[i] = fr[i] * amount + r[i] * dry;
    }
}

/// The kernel FL builds at the host rate `fs`: stereo, from time 0 (the predelay is part of
/// it), and the samples the plugin keeps processing after the input falls silent.
struct Kernel {
    l: Vec<f32>,
    r: Vec<f32>,
    tail: i32,
}

fn build_kernel(s: &State, ir: &Audio, fs: i32) -> Kernel {
    let volume = flat(&s.envelopes[1]).unwrap_or(0.5);
    let eq = flat(&s.envelopes[4]);
    let mut l = ir.l.clone();
    let mut r = ir.r.clone();
    r.resize(l.len(), 0.0);
    let scale = |x: &mut [f32], g: f32| x.iter_mut().for_each(|v| *v *= g);
    if s.flags[3] != 0 {
        let g = normalise_gain(&l, &r, ir.rate);
        if g > 0.0 {
            scale(&mut l, g);
            scale(&mut r, g);
        }
    }
    if volume != 0.5 {
        let g = volume as f32 * 2.0;
        scale(&mut l, g);
        scale(&mut r, g);
    }
    let blend = s.knobs[2] as f32 * 0.001;
    if blend != 0.0 {
        self_convolve(&mut l, &mut r, blend);
    }
    let speed = ((s.knobs[3] as f32 * 0.001) as f64 * std::f64::consts::LN_2).exp() as f32;
    let target = (fs as f32 * speed) as f64;
    if target != ir.rate && !l.is_empty() {
        resample(&mut l, &mut r, target / ir.rate);
    }
    match eq {
        Some(level) => {
            let g = level_gain(level);
            if g as f64 != 1.0 {
                scale(&mut l, g);
                scale(&mut r, g);
            }
        }
        None => {
            let amount = s.knobs[4] as f32 * 0.001;
            if amount > 0.0 {
                apply_eq_curve(&mut l, &mut r, &s.envelopes[4], (fs as f32 * speed) as f64, speed, amount);
            }
        }
    }
    // trailing silence
    let mut n = l.len();
    while n > 0 && l[n - 1].abs() < SILENCE && r[n - 1].abs() < SILENCE {
        n -= 1;
    }
    l.truncate(n);
    r.truncate(n);
    // predelay: (7^x − 1)·83.33 ms
    let px = s.knobs[1] as f32 * 0.001;
    let pv = ((px as f64 * 7f64.ln()).exp() - 1.0) as f32;
    let pre = (pv as f64 * 83.333333333333329 * 0.001 * fs as f64).round_ties_even() as i64;
    let tail = (pre + n as i64) as i32;
    // leading silence and predelay: a power-of-two delay (≥ 512) plus the rest as zeros
    let mut lead = 0usize;
    while lead < n && l[lead].abs() < SILENCE && r[lead].abs() < SILENCE {
        lead += 1;
    }
    let mut rest = pre + lead as i64;
    let mut big = 0i64;
    if rest >= 512 {
        big = 512;
        while big * 2 <= rest {
            big *= 2;
        }
        rest -= big;
    }
    let cut = lead as i64 - rest;
    let mut zeros = big;
    let mut from = 0usize;
    if cut > 0 {
        from = cut as usize;
    } else if cut < 0 {
        zeros += -cut + 1;
    }
    let from = from.min(n);
    let mut k = Kernel { l: vec![0.0; zeros as usize], r: vec![0.0; zeros as usize], tail };
    k.l.extend_from_slice(&l[from..]);
    k.r.extend_from_slice(&r[from..]);
    if k.l.is_empty() {
        k.l.push(0.0);
        k.r.push(0.0);
    }
    k
}

// ------------------------------------------------------------------------------ partitioned convolution

/// LYNX's radix-2 transform, runnable pass by pass (a large one spread over an audio block).
struct Fft {
    n: usize,
    tw: Vec<C64>,
    rev: Vec<usize>,
}

impl Fft {
    fn new(n: usize) -> Self {
        let tw = (0..n / 2)
            .map(|k| {
                let a = -2.0 * PI * k as f64 / n as f64;
                C64::new(a.cos(), a.sin())
            })
            .collect();
        let bits = n.trailing_zeros();
        let mut rev = vec![0usize; n];
        for i in 1..n {
            rev[i] = (rev[i >> 1] >> 1) | ((i & 1) << (bits - 1));
        }
        Self { n, tw, rev }
    }
    fn passes(&self) -> usize {
        self.n.trailing_zeros() as usize
    }
    fn bit_reverse(&self, a: &mut [C64]) {
        for i in 0..self.n {
            if i < self.rev[i] {
                a.swap(i, self.rev[i]);
            }
        }
    }
    fn pass(&self, a: &mut [C64], len: usize, inverse: bool) {
        let half = len / 2;
        let step = self.n / len;
        let mut i = 0;
        while i < self.n {
            for j in 0..half {
                let mut w = self.tw[j * step];
                if inverse {
                    w = w.conj();
                }
                let u = a[i + j];
                let v = a[i + j + half] * w;
                a[i + j] = u + v;
                a[i + j + half] = u - v;
            }
            i += len;
        }
    }
    fn run(&self, a: &mut [C64], inverse: bool) {
        self.bit_reverse(a);
        let mut len = 2;
        while len <= self.n {
            self.pass(a, len, inverse);
            len <<= 1;
        }
    }
}

/// Spectra of two real signals packed in z = a + ib (bins 0…N of a 2N transform).
fn split<T: Copy>(z: &[C64], a: &mut [T], b: &mut [T], conv: impl Fn(C64) -> T) {
    let size = z.len();
    for k in 0..=size / 2 {
        let zk = z[k];
        let zc = z[(size - k) % size].conj();
        a[k] = conv((zk + zc) * 0.5);
        b[k] = conv((zk - zc) * C64::new(0.0, -0.5));
    }
}

fn to32(c: C64) -> C32 {
    C32::new(c.re as f32, c.im as f32)
}

fn to64(c: C32) -> C64 {
    C64::new(c.re as f64, c.im as f64)
}

struct Level {
    n: usize,
    j0: usize,
    parts: usize,
    ages: usize,
    newest: usize,
    fft: Fft,
    hl: Vec<C32>,
    hr: Vec<C32>,
    xl: Vec<C32>,
    xr: Vec<C32>,
    work: Vec<C64>,
    acc_l: Vec<C64>,
    acc_r: Vec<C64>,
    out: Vec<f32>,
    next: Vec<f32>,
    spread: bool,
    units: usize,
    done: usize,
}

const HEAD: usize = 128;

/// Zero-latency stereo convolution: a direct head, then uniformly partitioned overlap-save
/// levels; the larger levels' blocks are computed a slice every 128 samples during the block
/// before they are heard.
#[derive(Default)]
struct Convolver {
    head_l: Vec<f32>,
    head_r: Vec<f32>,
    hist_l: Vec<f32>,
    hist_r: Vec<f32>,
    levels: Vec<Level>,
    ring: usize,
    t: i64,
}

impl Convolver {
    fn set_kernel(&mut self, kl: &[f32], kr: &[f32]) {
        let len = kl.len().max(kr.len());
        let at = |k: &[f32], t: usize| k.get(t).copied().unwrap_or(0.0);
        self.head_l = (0..HEAD).map(|i| if i < len { at(kl, i) } else { 0.0 }).collect();
        self.head_r = (0..HEAD).map(|i| if i < len { at(kr, i) } else { 0.0 }).collect();
        self.levels.clear();
        const SIZES: [usize; 4] = [128, 1024, 8192, 16384];
        const STARTS: [usize; 4] = [128, 2048, 16384, 65536];
        const ENDS: [usize; 4] = [2048, 16384, 65536, 1 << 30];
        for k in 0..4 {
            if STARTS[k] >= len {
                break;
            }
            let n = SIZES[k];
            let j0 = STARTS[k] / n;
            let stop = len.min(ENDS[k]);
            let parts = (stop - STARTS[k]).div_ceil(n);
            let fft = Fft::new(2 * n);
            let bins = n + 1;
            let mut hl = vec![C32::new(0.0, 0.0); parts * bins];
            let mut hr = vec![C32::new(0.0, 0.0); parts * bins];
            let mut z = vec![C64::new(0.0, 0.0); 2 * n];
            for p in 0..parts {
                z.fill(C64::new(0.0, 0.0));
                for i in 0..n {
                    let t = STARTS[k] + p * n + i;
                    if t < len {
                        z[i] = C64::new(at(kl, t) as f64, at(kr, t) as f64);
                    }
                }
                fft.run(&mut z, false);
                split(&z, &mut hl[p * bins..(p + 1) * bins], &mut hr[p * bins..(p + 1) * bins], to32);
            }
            let ages = j0 + parts - 1;
            let units = 1 + 1 + fft.passes() + parts + 1 + 1 + fft.passes() + 1;
            self.levels.push(Level {
                n,
                j0,
                parts,
                ages,
                newest: 0,
                fft,
                hl,
                hr,
                xl: vec![C32::new(0.0, 0.0); ages * bins],
                xr: vec![C32::new(0.0, 0.0); ages * bins],
                work: vec![C64::new(0.0, 0.0); 2 * n],
                acc_l: vec![C64::new(0.0, 0.0); bins],
                acc_r: vec![C64::new(0.0, 0.0); bins],
                out: vec![0.0; 2 * n],
                next: vec![0.0; 2 * n],
                spread: j0 >= 2,
                units,
                done: units,
            });
        }
        let max_n = self.levels.iter().map(|l| l.n).max().unwrap_or(128).max(128);
        self.ring = pow2_at_least(2 * max_n + HEAD);
        self.hist_l = vec![0.0; self.ring];
        self.hist_r = vec![0.0; self.ring];
        self.clear();
    }

    fn clear(&mut self) {
        self.hist_l.fill(0.0);
        self.hist_r.fill(0.0);
        for lv in &mut self.levels {
            lv.xl.fill(C32::new(0.0, 0.0));
            lv.xr.fill(C32::new(0.0, 0.0));
            lv.out.fill(0.0);
            lv.next.fill(0.0);
            lv.newest = 0;
            lv.done = lv.units;
        }
        self.t = 0;
    }

    /// The newest 2N inputs into the level's work buffer.
    fn load_inputs(hist_l: &[f32], hist_r: &[f32], ring: usize, t: i64, lv: &mut Level) {
        let mask = ring as i64 - 1;
        let n2 = 2 * lv.n as i64;
        for i in 0..n2 {
            let q = ((t - n2 + i) & mask) as usize;
            lv.work[i as usize] = C64::new(hist_l[q] as f64, hist_r[q] as f64);
        }
    }

    fn start_job(&mut self, k: usize) {
        let (ring, t) = (self.ring, self.t);
        let lv = &mut self.levels[k];
        Self::load_inputs(&self.hist_l, &self.hist_r, ring, t, lv);
        lv.newest = (lv.newest + lv.ages - 1) % lv.ages;
        lv.done = 0;
    }

    fn advance(lv: &mut Level, target: usize) {
        let n = lv.n;
        let bins = n + 1;
        let passes = lv.fft.passes();
        let target = target.min(lv.units);
        while lv.done < target {
            let mut u = lv.done;
            lv.done += 1;
            if u == 0 {
                lv.fft.bit_reverse(&mut lv.work);
                continue;
            }
            u -= 1;
            if u < passes {
                lv.fft.pass(&mut lv.work, 2 << u, false);
                continue;
            }
            u -= passes;
            if u == 0 {
                let at = lv.newest * bins;
                split(&lv.work, &mut lv.xl[at..at + bins], &mut lv.xr[at..at + bins], to32);
                lv.acc_l.fill(C64::new(0.0, 0.0));
                lv.acc_r.fill(C64::new(0.0, 0.0));
                continue;
            }
            u -= 1;
            if u < lv.parts {
                // partition p meets the input that will be j0 − 1 + p blocks old in the next block
                let p = u;
                let slot = (lv.newest + lv.j0 - 2 + p) % lv.ages;
                for k in 0..bins {
                    lv.acc_l[k] += to64(lv.xl[slot * bins + k]) * to64(lv.hl[p * bins + k]);
                    lv.acc_r[k] += to64(lv.xr[slot * bins + k]) * to64(lv.hr[p * bins + k]);
                }
                continue;
            }
            u -= lv.parts;
            if u == 0 {
                Self::combine(lv);
                continue;
            }
            u -= 1;
            if u == 0 {
                lv.fft.bit_reverse(&mut lv.work);
                continue;
            }
            u -= 1;
            if u < passes {
                lv.fft.pass(&mut lv.work, 2 << u, true);
                continue;
            }
            let inv = 1.0 / (2 * n) as f64;
            for i in 0..n {
                lv.next[i] = (lv.work[n + i].re * inv) as f32;
                lv.next[n + i] = (lv.work[n + i].im * inv) as f32;
            }
        }
    }

    /// Z = YL + i·YR over the full spectrum (Hermitian halves rebuilt).
    fn combine(lv: &mut Level) {
        let n = lv.n;
        let i1 = C64::new(0.0, 1.0);
        for k in 0..=n {
            lv.work[k] = lv.acc_l[k] + i1 * lv.acc_r[k];
        }
        for k in n + 1..2 * n {
            lv.work[k] = lv.acc_l[2 * n - k].conj() + i1 * lv.acc_r[2 * n - k].conj();
        }
    }

    fn step(&mut self, k: usize) {
        let (ring, t) = (self.ring, self.t);
        let lv = &mut self.levels[k];
        let n = lv.n;
        let bins = n + 1;
        Self::load_inputs(&self.hist_l, &self.hist_r, ring, t, lv);
        lv.fft.run(&mut lv.work, false);
        lv.newest = (lv.newest + lv.ages - 1) % lv.ages;
        let at = lv.newest * bins;
        split(&lv.work, &mut lv.xl[at..at + bins], &mut lv.xr[at..at + bins], to32);
        lv.acc_l.fill(C64::new(0.0, 0.0));
        lv.acc_r.fill(C64::new(0.0, 0.0));
        for p in 0..lv.parts {
            let slot = (lv.newest + lv.j0 - 1 + p) % lv.ages;
            for b in 0..bins {
                lv.acc_l[b] += to64(lv.xl[slot * bins + b]) * to64(lv.hl[p * bins + b]);
                lv.acc_r[b] += to64(lv.xr[slot * bins + b]) * to64(lv.hr[p * bins + b]);
            }
        }
        Self::combine(lv);
        lv.fft.run(&mut lv.work, true);
        let inv = 1.0 / (2 * n) as f64;
        for i in 0..n {
            lv.out[i] = (lv.work[n + i].re * inv) as f32;
            lv.out[n + i] = (lv.work[n + i].im * inv) as f32;
        }
    }

    /// In place, planar.
    fn process(&mut self, l: &mut [f32], r: &mut [f32]) {
        let mask = self.ring - 1;
        for s in 0..l.len() {
            if self.t & 127 == 0 {
                for k in 0..self.levels.len() {
                    let n = self.levels[k].n as i64;
                    let phase = (self.t % n) as usize;
                    if !self.levels[k].spread {
                        if phase == 0 {
                            self.step(k);
                        }
                        continue;
                    }
                    if phase == 0 {
                        let lv = &mut self.levels[k];
                        let u = lv.units;
                        Self::advance(lv, u);
                        std::mem::swap(&mut lv.out, &mut lv.next);
                        self.start_job(k);
                    }
                    let lv = &mut self.levels[k];
                    let target = (lv.units * (phase + 128)).div_ceil(lv.n);
                    Self::advance(lv, target);
                }
            }
            let w = self.t as usize & mask;
            self.hist_l[w] = l[s];
            self.hist_r[w] = r[s];
            let (mut yl, mut yr) = (0.0f64, 0.0f64);
            for k in 0..HEAD {
                let q = w.wrapping_sub(k) & mask;
                yl += self.head_l[k] as f64 * self.hist_l[q] as f64;
                yr += self.head_r[k] as f64 * self.hist_r[q] as f64;
            }
            for lv in &self.levels {
                let o = (self.t % lv.n as i64) as usize;
                yl += lv.out[o] as f64;
                yr += lv.out[lv.n + o] as f64;
            }
            l[s] = yl as f32;
            r[s] = yr as f32;
            self.t += 1;
        }
    }
}

// ------------------------------------------------------------------------------ gains and the engine

/// FL's stereo gain matrix (outL = m0·L + m2·R, outR = m1·R + m3·L): separation > 0 merges.
fn gain_matrix(gain: f32, sep: f32) -> [f32; 4] {
    if sep == 0.0 {
        return [gain, gain, 0.0, 0.0];
    }
    if gain == 0.0 {
        return [0.0; 4];
    }
    let a = 0.7853981633974483f64;
    let g = (gain * 1.414_213_5) as f64;
    let mut m = [(a.cos() * g) as f32, (a.sin() * g) as f32, 0.0, 0.0];
    let mut k = sep;
    if sep > 0.0 {
        k = ((sep as f64 * 5f64.ln()).exp() - 1.0) as f32 * 0.25;
    }
    let f = (0.0 + k).min(1.0);
    m[2] = m[0] * f * 0.5;
    m[0] *= 1.0 - f * 0.5;
    m[3] = m[1] * f * 0.5;
    m[1] *= 1.0 - f * 0.5;
    m
}

/// The per-call ramp: (start, increment), 0.001 per sample at most.
fn ramp(current: &mut f32, target: f32, n: usize) -> (f32, f32) {
    let start = *current;
    let mut inc = target - start;
    if inc != 0.0 {
        *current = target;
        inc /= n as f32;
        if inc.abs() > 0.001 {
            inc = 0.001f32.copysign(inc);
            *current = start + inc * n as f32;
        }
    }
    (start, inc)
}

/// dst (=, or += when `add`) src × matrix, the matrix ramped per sample in pairs.
fn apply_matrix(src: &[f32], dst: &mut [f32], n: usize, m0: [f32; 4], inc: [f32; 4], add: bool) {
    let put = |d: &mut f32, v: f32| *d = if add { v + *d } else { v };
    let mut m = m0;
    if inc.iter().all(|&x| x == 0.0) {
        if m[2] == 0.0 && m[3] == 0.0 {
            if m[0] == 0.0 && m[1] == 0.0 {
                if !add {
                    dst[..2 * n].fill(0.0);
                }
                return;
            }
            for i in 0..n {
                put(&mut dst[2 * i], src[2 * i] * m[0]);
                put(&mut dst[2 * i + 1], src[2 * i + 1] * m[1]);
            }
            return;
        }
        for i in 0..n {
            let (a, b) = (src[2 * i], src[2 * i + 1]);
            put(&mut dst[2 * i], a * m[0] + b * m[2]);
            put(&mut dst[2 * i + 1], b * m[1] + a * m[3]);
        }
        return;
    }
    let mut i = 0;
    while i + 1 < n {
        let m1: [f32; 4] = std::array::from_fn(|k| m[k] + inc[k]);
        let (a, b) = (src[2 * i], src[2 * i + 1]);
        put(&mut dst[2 * i], a * m[0] + b * m[2]);
        put(&mut dst[2 * i + 1], b * m[1] + a * m[3]);
        let (a, b) = (src[2 * i + 2], src[2 * i + 3]);
        put(&mut dst[2 * i + 2], a * m1[0] + b * m1[2]);
        put(&mut dst[2 * i + 3], b * m1[1] + a * m1[3]);
        m = std::array::from_fn(|k| m1[k] + inc[k]);
        i += 2;
    }
    if i < n {
        let (a, b) = (src[2 * i], src[2 * i + 1]);
        put(&mut dst[2 * i], a * m[0] + b * m[2]);
        put(&mut dst[2 * i + 1], b * m[1] + a * m[3]);
    }
}

struct Impulse {
    state: State,
    ir: Audio,
    conv: Convolver,
    has_kernel: bool,
    rate: i32,
    tail: i32,
    quiet_left: i32,
    rate_factor: f64,
    dry: f32,
    dry_now: f32,
    m_in: [f32; 4],
    m_in_now: [f32; 4],
    m_wet: [f32; 4],
    m_wet_now: [f32; 4],
    last_raw: Option<[i32; 4]>,
    src: Vec<f32>,
    out: Vec<f32>,
    buf: Vec<f32>,
    pl: Vec<f32>,
    pr: Vec<f32>,
}

impl Impulse {
    fn new() -> Self {
        Self {
            state: State::default(),
            ir: default_ir(),
            conv: Convolver::default(),
            has_kernel: false,
            rate: 0,
            tail: 0,
            quiet_left: 0,
            rate_factor: 1.0,
            dry: 1.0,
            dry_now: 1.0,
            m_in: [1.0, 1.0, 0.0, 0.0],
            m_in_now: [1.0, 1.0, 0.0, 0.0],
            m_wet: [1.0, 1.0, 0.0, 0.0],
            m_wet_now: [1.0, 1.0, 0.0, 0.0],
            last_raw: None,
            src: vec![0.0; 2 * CHUNK],
            out: vec![0.0; 2 * CHUNK],
            buf: vec![0.0; 2 * CHUNK],
            pl: vec![0.0; CHUNK],
            pr: vec![0.0; CHUNK],
        }
    }

    /// Builds the kernel for the current rate (allocates: reset / load_data only).
    fn build(&mut self) {
        if self.rate <= 0 {
            return;
        }
        let k = build_kernel(&self.state, &self.ir, self.rate);
        self.conv.set_kernel(&k.l, &k.r);
        self.tail = k.tail;
        self.has_kernel = true;
        self.quiet_left = 0;
        self.last_raw = None;
    }

    fn set_params(&mut self, raw: [i32; 4]) {
        self.dry = dry_gain(raw[0]);
        self.m_in = gain_matrix(1.0, raw[2] as f32 * 0.001);
        self.m_wet = gain_matrix((wet_gain(raw[1]) as f64 * self.rate_factor) as f32, raw[3] as f32 * 0.001);
    }

    fn snap(&mut self) {
        self.dry_now = self.dry;
        self.m_in_now = self.m_in;
        self.m_wet_now = self.m_wet;
    }

    /// One block, interleaved (`src` → `out`).
    fn render(&mut self, n: usize) {
        let src = &self.src[..2 * n];
        let quiet = src.iter().all(|x| !(x.abs() > QUIET_INPUT));
        self.quiet_left = if quiet { self.quiet_left - n as i32 } else { self.tail };
        if !(-(n as i32) < self.quiet_left) || !self.has_kernel {
            if self.has_kernel {
                self.quiet_left = 0;
            }
            self.out[..2 * n].copy_from_slice(src);
            self.snap();
            return;
        }
        // input matrix → kernel
        let mut st = [0.0f32; 4];
        let mut inc = [0.0f32; 4];
        for k in 0..4 {
            (st[k], inc[k]) = ramp(&mut self.m_in_now[k], self.m_in[k], n);
        }
        apply_matrix(&self.src, &mut self.buf, n, st, inc, false);
        for i in 0..n {
            self.pl[i] = self.buf[2 * i];
            self.pr[i] = self.buf[2 * i + 1];
        }
        self.conv.process(&mut self.pl[..n], &mut self.pr[..n]);
        for i in 0..n {
            self.buf[2 * i] = self.pl[i];
            self.buf[2 * i + 1] = self.pr[i];
        }
        // dry: ramped in pairs of samples; a silent block passes unchanged
        let (src, out) = (&self.src, &mut self.out);
        if quiet {
            out[..2 * n].copy_from_slice(&src[..2 * n]);
            self.dry_now = self.dry;
        } else {
            let (start, d) = ramp(&mut self.dry_now, self.dry, n);
            if d == 0.0 {
                if start == 0.0 {
                    out[..2 * n].fill(0.0);
                } else if start == 1.0 {
                    out[..2 * n].copy_from_slice(&src[..2 * n]);
                } else {
                    for i in 0..2 * n {
                        out[i] = src[i] * start;
                    }
                }
            } else {
                let (mut even, mut odd) = (start + 0.0, start + d);
                let inc2 = d + d;
                let mut i = 0;
                while i + 8 <= n {
                    let mut j = 0;
                    while j < 8 {
                        let (a, b) = (2 * (i + j), 2 * (i + j + 1));
                        out[a] = src[a] * even;
                        out[a + 1] = src[a + 1] * even;
                        out[b] = src[b] * odd;
                        out[b + 1] = src[b + 1] * odd;
                        even += inc2;
                        odd += inc2;
                        j += 2;
                    }
                    i += 8;
                }
                while i < n {
                    out[2 * i] = src[2 * i] * even;
                    out[2 * i + 1] = src[2 * i + 1] * even;
                    even += d;
                    i += 1;
                }
            }
        }
        // wet matrix, added
        for k in 0..4 {
            (st[k], inc[k]) = ramp(&mut self.m_wet_now[k], self.m_wet[k], n);
        }
        apply_matrix(&self.buf, &mut self.out, n, st, inc, true);
    }
}

impl Dsp for Impulse {
    fn reset(&mut self, sr: f32) {
        let fs = sr.round().max(1.0) as i32;
        self.rate_factor = 44100.0 / fs as f64;
        if fs != self.rate || !self.has_kernel {
            self.rate = fs;
            self.build();
        }
        self.conv.clear();
        self.quiet_left = 0;
        self.last_raw = None;
    }

    fn load_data(&mut self, data: &[u8]) {
        // FL's state with its embedded WAV, a plain WAV, or the generated default
        let (state, ir) = match parse_state(data) {
            Some(s) => {
                let ir = decode_wav(&s.wav).unwrap_or_else(default_ir);
                (s, ir)
            }
            None => (State::default(), decode_wav(data).unwrap_or_else(default_ir)),
        };
        self.state = state;
        self.ir = ir;
        self.build();
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let [l, r] = output;
        let n = l.len().min(r.len());
        l[..n].copy_from_slice(&input[0][..n]);
        r[..n].copy_from_slice(&input[1][..n]);
        if self.rate <= 0 {
            return;
        }
        let raw: [i32; 4] = std::array::from_fn(|k| (cx.p.get(k).copied().unwrap_or(0.0).round() as i32).clamp(RANGES[k].0, RANGES[k].1));
        if self.last_raw != Some(raw) {
            self.set_params(raw);
            if self.last_raw.is_none() {
                self.snap();
            }
            self.last_raw = Some(raw);
        }
        let mut at = 0;
        while at < n {
            let m = CHUNK.min(n - at);
            for i in 0..m {
                self.src[2 * i] = l[at + i];
                self.src[2 * i + 1] = r[at + i];
            }
            self.render(m);
            for i in 0..m {
                l[at + i] = self.out[2 * i];
                r[at + i] = self.out[2 * i + 1];
            }
            at += m;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioBuf;

    /// Direct convolution of a click train through the partitioned engine matches a direct sum
    /// for a kernel long enough to use every level.
    #[test]
    fn partitioned_matches_direct() {
        let len = 70000;
        let mut seed = 7u32;
        let mut rnd = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
        };
        let kl: Vec<f32> = (0..len).map(|i| rnd() * (-(i as f32) / 20000.0).exp()).collect();
        let kr: Vec<f32> = (0..len).map(|i| rnd() * (-(i as f32) / 20000.0).exp()).collect();
        let mut c = Convolver::default();
        c.set_kernel(&kl, &kr);
        let n = 90000;
        let x: Vec<f32> = (0..n).map(|i| if i % 9973 == 5 { 1.0 } else { 0.0 } + 0.1 * rnd()).collect();
        let (mut l, mut r) = (x.clone(), x.clone());
        for (a, b) in l.chunks_mut(300).zip(r.chunks_mut(300)) {
            c.process(a, b);
        }
        for &t in &[0usize, 127, 128, 2047, 2048, 20000, 65536, 70000, 89999] {
            let want: f64 = (0..=t.min(len - 1)).map(|k| kl[k] as f64 * x[t - k] as f64).sum();
            assert!((l[t] as f64 - want).abs() < 1e-3 * (1.0 + want.abs()), "{t}: {} vs {want}", l[t]);
            let want: f64 = (0..=t.min(len - 1)).map(|k| kr[k] as f64 * x[t - k] as f64).sum();
            assert!((r[t] as f64 - want).abs() < 1e-3 * (1.0 + want.abs()), "{t} R");
        }
    }

    /// A hand-built FL state (version 15) with an embedded 16-bit WAV of one click at 10 ms:
    /// the controls parse, and the wet signal is the input delayed by 10 ms (dry off); with no
    /// data the default room plays, finite, and dies away.
    #[test]
    fn impulse_state_and_sound() {
        let mut wav = Vec::new();
        let frames = 441 + 10;
        wav.extend(b"RIFF");
        wav.extend((36 + frames as u32 * 2).to_le_bytes());
        wav.extend(b"WAVEfmt ");
        wav.extend(16u32.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(1u16.to_le_bytes());
        wav.extend(44100u32.to_le_bytes());
        wav.extend((44100u32 * 2).to_le_bytes());
        wav.extend(2u16.to_le_bytes());
        wav.extend(16u16.to_le_bytes());
        wav.extend(b"data");
        wav.extend((frames as u32 * 2).to_le_bytes());
        for i in 0..frames {
            wav.extend((if i == 441 { 16384i16 } else { 0 }).to_le_bytes());
        }
        let mut d = Vec::new();
        d.extend(0x000f_0000i32.to_le_bytes());
        for v in [0i32, 1000, 0, 0] {
            d.extend(v.to_le_bytes());
        }
        d.push(0);
        d.push(0);
        d.extend((wav.len() as i32).to_le_bytes());
        d.extend(&wav);
        d.extend([0u8; 0x24]);
        for _ in 0..5 {
            d.extend(3i32.to_le_bytes());
            d.extend(3i32.to_le_bytes());
            d.extend(0i32.to_le_bytes());
            d.extend([0u8; 20]);
        }
        d.extend([0u8; 4]);
        d.extend(0i32.to_le_bytes());
        for v in [0i32, 0, 0, 0, 1000] {
            d.extend(v.to_le_bytes());
        }
        let (id, params) = crate::plugins::builtin::fl::from_state("Fruity Convolver", &d).unwrap();
        assert_eq!((id, params.clone()), ("karvus.impulse", vec![0.0, 1000.0, 0.0, 0.0]));

        let mut p = crate::plugins::builtin::create(id, 44100.0).unwrap();
        let st = crate::plugins::builtin::state_with_data(&p.save_state().unwrap(), &crate::plugins::builtin::fl::data_from_state("Fruity Convolver", &d)).unwrap();
        assert!(p.load_state(&st));
        for (i, v) in params.iter().enumerate() {
            let desc = &IMPULSE.params[i];
            p.set_param(i, ((v - desc.min) / (desc.max - desc.min)) as f64);
        }
        let n = 44100;
        let x: Vec<f32> = (0..n).map(|i| 0.5 * (i as f32 * 440.0 * std::f32::consts::TAU / 44100.0).sin()).collect();
        let out = p.process(&AudioBuf::from_channels(vec![x.clone(), x.clone()], 44100), 0.0).unwrap();
        // the click at 0.5 (16384 / 32768): out[t] = 0.5 · x[t − 441]
        for t in [10000usize, 20000, 30001] {
            assert!((out.channels[0][t] - 0.5 * x[t - 441]).abs() < 2e-3, "{t}: {} vs {}", out.channels[0][t], 0.5 * x[t - 441]);
        }

        let mut p = crate::plugins::builtin::create(id, 48000.0).unwrap();
        let mut click = vec![0.0f32; 96000];
        click[100] = 1.0;
        let out = p.process(&AudioBuf::from_channels(vec![click.clone(), click], 48000), 0.0).unwrap();
        let tail = &out.channels[0];
        assert!(tail.iter().all(|x| x.is_finite()));
        let early = tail[200..5000].iter().map(|x| x * x).sum::<f32>();
        let late = tail[60000..].iter().map(|x| x * x).sum::<f32>();
        assert!(early > 1e-3 && late < 1e-9, "room: {early} then {late}");
    }
}
