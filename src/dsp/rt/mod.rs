//! Streaming DSP building blocks for the built-in devices (audio thread: no allocation
//! after construction / `reset`).

pub mod cloud;
pub mod limit;
pub mod ring;
pub mod shift;
pub mod split;
pub mod stft;
pub mod tank;
pub mod track;
pub mod wear;

/// One-pole smoothing towards a target, for parameters that would click if they jumped.
#[derive(Clone, Copy, Debug)]
pub struct Smoother {
    pub value: f32,
    coef: f32,
    fresh: bool,
}

impl Default for Smoother {
    fn default() -> Self {
        Self { value: 0.0, coef: 0.0, fresh: true }
    }
}

impl Smoother {
    /// Time constant `ms` at `sr`.
    pub fn reset(&mut self, sr: f32, ms: f32) {
        self.coef = (-1.0 / (ms.max(0.01) * 0.001 * sr)).exp();
        self.fresh = true;
    }
    /// Next value towards `target` (the first call jumps straight to it).
    #[inline]
    pub fn next(&mut self, target: f32) -> f32 {
        if self.fresh {
            self.fresh = false;
            self.value = target;
        }
        self.value = target + (self.value - target) * self.coef;
        self.value
    }
}

/// Tells when an effect has nothing left to do: nothing has come in and its tail has faded.
#[derive(Clone, Copy, Debug, Default)]
pub struct Rest {
    quiet: usize,
}

impl Rest {
    /// (-180 dB)
    const FLOOR: f32 = 1e-9;
    /// Whether this block can be left out: silence in, and nothing heard for `hold` samples (as
    /// long as anything can stay hidden inside the effect).
    pub fn now(&mut self, input: [&[f32]; 2], hold: usize) -> bool {
        if input.iter().any(|c| c.iter().any(|v| *v != 0.0)) {
            self.quiet = 0;
        }
        self.quiet >= hold
    }
    /// What came out of a block that was worked out.
    pub fn heard(&mut self, out: [&[f32]; 2]) {
        let n = out[0].len();
        self.quiet = if out.iter().all(|c| peak(c) < Self::FLOOR) { self.quiet.saturating_add(n) } else { 0 };
    }
}

/// DC blocker (first-order high-pass around 10 Hz).
#[derive(Clone, Copy, Debug, Default)]
pub struct DcBlock {
    x1: f32,
    y1: f32,
    r: f32,
}

impl DcBlock {
    pub fn reset(&mut self, sr: f32) {
        *self = Self { r: 1.0 - (2.0 * std::f32::consts::PI * 10.0 / sr), ..Default::default() };
    }
    #[inline]
    pub fn next(&mut self, x: f32) -> f32 {
        let y = x - self.x1 + self.r * self.y1;
        self.x1 = x;
        self.y1 = y;
        y
    }
}

#[inline]
pub fn db_to_gain(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

#[inline]
pub fn gain_to_db(g: f32) -> f32 {
    20.0 * g.max(1e-9).log10()
}

/// Peak of a block.
pub fn peak(x: &[f32]) -> f32 {
    // (lanes the compiler makes vectors of; what isn't a number is passed over)
    let more = |m: f32, v: f32| if v.abs() > m { v.abs() } else { m };
    let mut top = [0.0f32; 8];
    let parts = x.chunks_exact(8);
    let rest = parts.remainder();
    for p in parts {
        for (m, v) in top.iter_mut().zip(p) {
            *m = more(*m, *v);
        }
    }
    top.iter().chain(rest).fold(0.0, |m, v| more(m, *v))
}

/// Biquad coefficients (b0, b1, b2, a1, a2), normalised; see `effects::biquad_coeffs`.
pub type Coeffs = (f32, f32, f32, f32, f32);

pub const BYPASS: Coeffs = (1.0, 0.0, 0.0, 0.0, 0.0);

/// Streaming biquad (transposed direct form II).
#[derive(Clone, Copy, Debug)]
pub struct Biquad {
    pub c: Coeffs,
    z1: f32,
    z2: f32,
}

impl Default for Biquad {
    fn default() -> Self {
        Self { c: BYPASS, z1: 0.0, z2: 0.0 }
    }
}

impl Biquad {
    pub fn new(c: Coeffs) -> Self {
        Self { c, z1: 0.0, z2: 0.0 }
    }
    pub fn clear(&mut self) {
        self.z1 = 0.0;
        self.z2 = 0.0;
    }
    #[inline]
    pub fn next(&mut self, x: f32) -> f32 {
        let (b0, b1, b2, a1, a2) = self.c;
        let y = b0 * x + self.z1;
        self.z1 = b1 * x - a1 * y + self.z2;
        self.z2 = b2 * x - a2 * y;
        y
    }
}

/// Magnitude of a biquad at `f` Hz, in dB.
pub fn biquad_db(c: Coeffs, f: f32, sr: f32) -> f32 {
    let w = 2.0 * std::f32::consts::PI * f / sr;
    let (c1, s1) = (w.cos(), w.sin());
    let (c2, s2) = ((2.0 * w).cos(), (2.0 * w).sin());
    let (b0, b1, b2, a1, a2) = c;
    let nr = b0 + b1 * c1 + b2 * c2;
    let ni = -(b1 * s1 + b2 * s2);
    let dr = 1.0 + a1 * c1 + a2 * c2;
    let di = -(a1 * s1 + a2 * s2);
    10.0 * ((nr * nr + ni * ni) / (dr * dr + di * di).max(1e-20)).max(1e-20).log10()
}

/// Zero-delay-feedback state-variable filter (Simper / Cytomic). One `next` gives every
/// output at once.
#[derive(Clone, Copy, Debug, Default)]
pub struct Svf {
    ic1: f32,
    ic2: f32,
    a1: f32,
    a2: f32,
    a3: f32,
    g: f32,
    k: f32,
}

#[derive(Clone, Copy, Debug)]
pub struct SvfOut {
    pub lp: f32,
    pub bp: f32,
    pub hp: f32,
}

impl Svf {
    pub fn clear(&mut self) {
        self.ic1 = 0.0;
        self.ic2 = 0.0;
    }
    /// `res` 0..1 (1 = self-oscillation edge).
    pub fn set(&mut self, cutoff: f32, res: f32, sr: f32) {
        let f = cutoff.clamp(5.0, sr * 0.49);
        self.g = (std::f32::consts::PI * f / sr).tan();
        self.k = 2.0 - 1.98 * res.clamp(0.0, 1.0);
        self.a1 = 1.0 / (1.0 + self.g * (self.g + self.k));
        self.a2 = self.g * self.a1;
        self.a3 = self.g * self.a2;
    }
    pub fn k(&self) -> f32 {
        self.k
    }
    #[inline]
    pub fn next(&mut self, x: f32) -> SvfOut {
        let v3 = x - self.ic2;
        let v1 = self.a1 * self.ic1 + self.a2 * v3;
        let v2 = self.ic2 + self.a2 * self.ic1 + self.a3 * v3;
        self.ic1 = 2.0 * v1 - self.ic1;
        self.ic2 = 2.0 * v2 - self.ic2;
        SvfOut { lp: v2, bp: v1, hp: x - self.k * v1 - v2 }
    }
}

/// Envelope follower with separate attack and release times.
#[derive(Clone, Copy, Debug, Default)]
pub struct EnvFollower {
    pub value: f32,
    att: f32,
    rel: f32,
}

/// Coefficient of a one-pole with time constant `ms`.
pub fn ms_coef(sr: f32, ms: f32) -> f32 {
    if ms <= 0.0 {
        0.0
    } else {
        (-1.0 / (ms * 0.001 * sr)).exp()
    }
}

impl EnvFollower {
    pub fn set(&mut self, sr: f32, attack_ms: f32, release_ms: f32) {
        self.att = ms_coef(sr, attack_ms);
        self.rel = ms_coef(sr, release_ms);
    }
    #[inline]
    pub fn next(&mut self, x: f32) -> f32 {
        let a = if x > self.value { self.att } else { self.rel };
        self.value = x + (self.value - x) * a;
        self.value
    }
}

/// LFO waveform names, in the order `lfo_shape` takes them.
pub const LFO_SHAPES: &[&str] = &["Sine", "Triangle", "Saw up", "Saw down", "Square", "Random"];

/// Tempo-sync choices: label and length in beats (0 = free rate in Hz).
pub const SYNC_CHOICES: &[&str] = &["Free (Hz)", "1/32", "1/16", "1/8", "1/4", "1/2", "1 bar", "2 bars", "4 bars", "1/16 dotted", "1/8 dotted", "1/16 triplet", "1/8 triplet"];
pub fn sync_beats(i: usize, beats_per_bar: u32) -> f64 {
    let bar = beats_per_bar.max(1) as f64;
    match i {
        1 => 0.125,
        2 => 0.25,
        3 => 0.5,
        4 => 1.0,
        5 => 2.0,
        6 => bar,
        7 => 2.0 * bar,
        8 => 4.0 * bar,
        9 => 0.375,
        10 => 0.75,
        11 => 1.0 / 6.0,
        12 => 1.0 / 3.0,
        _ => 0.0,
    }
}

/// Bipolar LFO value (-1..1) at `phase` (0..1). `rnd` is the held random value of the
/// current cycle (shape 5).
#[inline]
pub fn lfo_shape(shape: usize, phase: f32, rnd: f32) -> f32 {
    let p = phase - phase.floor();
    match shape {
        1 => 1.0 - 4.0 * (p - 0.5).abs(),
        2 => 2.0 * p - 1.0,
        3 => 1.0 - 2.0 * p,
        4 => {
            if p < 0.5 {
                1.0
            } else {
                -1.0
            }
        }
        5 => rnd,
        _ => (2.0 * std::f32::consts::PI * p).sin(),
    }
}

/// An LFO that runs free in Hz or locks to the song position.
#[derive(Clone, Copy, Debug, Default)]
pub struct Lfo {
    phase: f64,
    cycle: i64,
    rnd: f32,
    seed: u32,
}

impl Lfo {
    /// Advance by one sample (sample `i` of the block) and return the value (-1..1).
    /// `sync` is a `SYNC_CHOICES` index; 0 runs free at `hz`.
    #[inline]
    pub fn next(&mut self, shape: usize, hz: f32, sync: usize, t: &crate::plugins::Transport, i: usize, sr: f32) -> f32 {
        let ph = self.advance(hz, sync, t, i, sr);
        lfo_shape(shape, ph as f32, self.rnd)
    }

    /// Advance by one sample and return the phase in cycles (only the fraction matters),
    /// for devices that read several shifted copies (stereo, chorus voices).
    ///
    /// While the song plays, the phase comes from the song position, also at a free rate (as
    /// if the LFO had run since the start), so playback and export sweep the same way.
    #[inline]
    pub fn advance(&mut self, hz: f32, sync: usize, t: &crate::plugins::Transport, i: usize, sr: f32) -> f64 {
        let len = sync_beats(sync, t.beats_per_bar);
        if len > 0.0 && t.playing {
            self.phase = beat_at(t, i, sr) / len;
        } else if t.playing {
            self.phase = (t.sample_pos + i as u64) as f64 / sr as f64 * hz as f64;
        } else {
            // stopped (live keys, offline renders): run on at the tempo / rate
            let rate = if len > 0.0 { t.bpm / 60.0 / len } else { hz as f64 };
            self.phase += rate / sr as f64;
            if self.phase > 1.0e6 {
                self.phase -= 1.0e6;
            }
        }
        let c = self.phase.floor() as i64;
        if c != self.cycle {
            self.cycle = c;
            // a hash of the cycle, so random steps are the same on every render
            let mut h = (c as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ self.seed as u64;
            h ^= h >> 29;
            h = h.wrapping_mul(0xBF58_476D_1CE4_E5B9);
            h ^= h >> 32;
            self.rnd = (h >> 40) as f32 / (1u64 << 24) as f32 * 2.0 - 1.0;
        }
        self.phase
    }

    /// Different random sequences for different LFOs.
    pub fn with_seed(seed: u32) -> Self {
        Self { seed, ..Default::default() }
    }

    /// The held random value of the current cycle.
    pub fn random(&self) -> f32 {
        self.rnd
    }
}

/// Song position (beats) of sample `i` of a block.
#[inline]
pub fn beat_at(t: &crate::plugins::Transport, i: usize, sr: f32) -> f64 {
    t.beat + i as f64 * t.bpm / 60.0 / sr as f64
}

/// Fixed-size delay line.
#[derive(Clone, Debug, Default)]
pub struct Delay {
    buf: Vec<f32>,
    pos: usize,
}

impl Delay {
    /// Allocates: call from `reset`, not while processing.
    pub fn resize(&mut self, len: usize) {
        self.buf = vec![0.0; len.max(1)];
        self.pos = 0;
    }
    /// Write `x`, return the sample written `len` samples ago.
    #[inline]
    pub fn push(&mut self, x: f32) -> f32 {
        let y = self.buf[self.pos];
        self.buf[self.pos] = x;
        self.pos += 1;
        if self.pos == self.buf.len() {
            self.pos = 0;
        }
        y
    }
}

/// Minimum over the last `n` values (monotonic queue, no allocation after `resize`).
#[derive(Clone, Debug, Default)]
pub struct SlidingMin {
    vals: Vec<f32>,
    idx: Vec<u64>,
    head: usize,
    len: usize,
    t: u64,
    n: u64,
}

impl SlidingMin {
    pub fn resize(&mut self, n: usize) {
        self.vals = vec![0.0; n + 1];
        self.idx = vec![0; n + 1];
        self.head = 0;
        self.len = 0;
        self.t = 0;
        self.n = n.max(1) as u64;
    }
    #[inline]
    pub fn push(&mut self, x: f32) -> f32 {
        let cap = self.vals.len();
        // drop larger values from the back
        while self.len > 0 {
            let b = (self.head + self.len - 1) % cap;
            if self.vals[b] >= x {
                self.len -= 1;
            } else {
                break;
            }
        }
        let b = (self.head + self.len) % cap;
        self.vals[b] = x;
        self.idx[b] = self.t;
        self.len += 1;
        // drop values that left the window from the front
        while self.idx[self.head] + self.n <= self.t {
            self.head = (self.head + 1) % cap;
            self.len -= 1;
        }
        self.t += 1;
        self.vals[self.head]
    }
}

/// Running mean over the last `n` values.
#[derive(Clone, Debug, Default)]
pub struct BoxMean {
    d: Delay,
    sum: f64,
    n: usize,
}

impl BoxMean {
    pub fn resize(&mut self, n: usize, fill: f32) {
        self.d.resize(n);
        self.d.buf.iter_mut().for_each(|v| *v = fill);
        self.sum = fill as f64 * n.max(1) as f64;
        self.n = n.max(1);
    }
    #[inline]
    pub fn push(&mut self, x: f32) -> f32 {
        let old = self.d.push(x);
        self.sum += x as f64 - old as f64;
        (self.sum / self.n as f64) as f32
    }
}

/// Lock-free ring of recent samples for displays (spectrum, scope). One writer (the audio
/// thread), any number of readers; a reader may see a block being written, which only
/// matters for drawing.
pub struct Scope {
    buf: Vec<std::sync::atomic::AtomicU32>,
    pos: std::sync::atomic::AtomicUsize,
}

impl Scope {
    pub fn new(len: usize) -> Self {
        Self { buf: (0..len.max(1)).map(|_| std::sync::atomic::AtomicU32::new(0)).collect(), pos: std::sync::atomic::AtomicUsize::new(0) }
    }
    pub fn len(&self) -> usize {
        self.buf.len()
    }
    pub fn write(&self, x: &[f32]) {
        use std::sync::atomic::Ordering::Relaxed;
        let n = self.buf.len();
        let mut p = self.pos.load(Relaxed);
        for v in x {
            self.buf[p].store(v.to_bits(), Relaxed);
            p = (p + 1) % n;
        }
        self.pos.store(p, std::sync::atomic::Ordering::Release);
    }
    /// The last `out.len()` samples, oldest first.
    pub fn read(&self, out: &mut [f32]) {
        use std::sync::atomic::Ordering::Relaxed;
        let n = self.buf.len();
        let p = self.pos.load(std::sync::atomic::Ordering::Acquire);
        let m = out.len().min(n);
        for (k, o) in out.iter_mut().take(m).enumerate() {
            *o = f32::from_bits(self.buf[(p + n - m + k) % n].load(Relaxed));
        }
    }
}

/// Delay line read at fractional positions (cubic interpolation).
#[derive(Clone, Debug, Default)]
pub struct DelayLine {
    buf: Vec<f32>,
    /// The longest delay there is room for.
    most: f32,
    w: usize,
}

impl DelayLine {
    /// Room for `max` samples of delay. Allocates: call from `reset`.
    pub fn resize(&mut self, max: usize) {
        self.buf = vec![0.0; max + 4];
        self.most = max.min(1 << 30) as f32;
        self.w = 0;
    }
    pub fn max_delay(&self) -> f32 {
        self.most
    }
    pub fn clear(&mut self) {
        self.buf.iter_mut().for_each(|v| *v = 0.0);
    }
    #[inline]
    pub fn write(&mut self, x: f32) {
        self.buf[self.w] = x;
        self.w += 1;
        if self.w == self.buf.len() {
            self.w = 0;
        }
    }
    /// `at(0)` is the newest sample (written 1 sample ago).
    #[inline]
    fn at(&self, back: isize) -> f32 {
        let n = self.buf.len();
        let back = (back.max(0) as usize).min(n - 1);
        // w + n - 1 - back is in 0..2n: one compare instead of a division
        let k = self.w + n - 1 - back;
        self.buf[if k >= n { k - n } else { k }]
    }
    /// The sample written `d` samples ago (`d` >= 1 is the last one written), interpolated.
    #[inline]
    pub fn read(&self, d: f32) -> f32 {
        let n = self.buf.len();
        // (what isn't a number becomes 1)
        let d = if d > 1.0 { d.min(self.most.max(1.0)) } else { 1.0 };
        // SAFETY: from 1 to `most`, which is at most 2^30
        let i: i32 = unsafe { d.to_int_unchecked() };
        let t = d - i as f32;
        let i = i as usize;
        // Hermite over the samples around the read point (as `at`, without its conversions)
        let base = self.w + n - 1;
        // nearly always the four lie in a row
        let k = base - (i + 1).min(base);
        let k = if k >= n { k - n } else { k };
        if i >= 2 && let Some(&[x2, x1, x0, xm1]) = self.buf.get(k..k + 4) {
            return Self::hermite([xm1, x0, x1, x2], t);
        }
        let get = |back: usize| {
            let k = base - back.min(n - 1);
            self.buf[if k >= n { k - n } else { k }]
        };
        Self::hermite([get(i.saturating_sub(2)), get(i - 1), get(i), get(i + 1)], t)
    }
    #[inline]
    fn hermite([xm1, x0, x1, x2]: [f32; 4], t: f32) -> f32 {
        let c1 = 0.5 * (x1 - xm1);
        let c2 = xm1 - 2.5 * x0 + 2.0 * x1 - 0.5 * x2;
        let c3 = 0.5 * (x2 - xm1) + 1.5 * (x0 - x1);
        ((c3 * t + c2) * t + c1) * t + x0
    }
}

/// First-order allpass at a break frequency (phasers).
#[derive(Clone, Copy, Debug, Default)]
pub struct Allpass1 {
    a: f32,
    z: f32,
}

impl Allpass1 {
    pub fn set(&mut self, f: f32, sr: f32) {
        let t = (std::f32::consts::PI * f.clamp(5.0, sr * 0.45) / sr).tan();
        self.a = (t - 1.0) / (t + 1.0);
    }
    #[inline]
    pub fn next(&mut self, x: f32) -> f32 {
        let y = self.a * x + self.z;
        self.z = x - self.a * y;
        y
    }
    /// y = coef * x + state (for solving feedback around a chain).
    pub fn coef(&self) -> f32 {
        self.a
    }
    pub fn state(&self) -> f32 {
        self.z
    }
}

/// Schroeder allpass diffuser over a fixed delay.
#[derive(Clone, Debug, Default)]
pub struct Diffuser {
    d: Delay,
    pub g: f32,
}

impl Diffuser {
    pub fn resize(&mut self, len: usize, g: f32) {
        self.d.resize(len);
        self.g = g;
    }
    #[inline]
    pub fn next(&mut self, x: f32) -> f32 {
        let delayed = self.d.buf[self.d.pos];
        let v = x + self.g * delayed;
        self.d.push(v);
        delayed - self.g * v
    }
}

/// In-place fast Walsh-Hadamard transform of 8 values, normalised (energy preserving).
#[inline]
pub fn hadamard8(x: &mut [f32; 8]) {
    let mut h = 1;
    while h < 8 {
        let mut i = 0;
        while i < 8 {
            for j in i..i + h {
                let (a, b) = (x[j], x[j + h]);
                x[j] = a + b;
                x[j + h] = a - b;
            }
            i += 2 * h;
        }
        h *= 2;
    }
    let k = 1.0 / 8f32.sqrt();
    for v in x.iter_mut() {
        *v *= k;
    }
}

/// Tanh-like soft saturation (cheap, odd, unity slope at 0).
#[inline]
pub fn saturate(x: f32) -> f32 {
    let x = x.clamp(-3.0, 3.0);
    x * (27.0 + x * x) / (27.0 + 9.0 * x * x)
}

/// Delay time in samples for a sync choice (or `ms` when free) at the transport's tempo.
pub fn sync_samples(sync: usize, ms: f32, t: &crate::plugins::Transport, sr: f32) -> f32 {
    let beats = sync_beats(sync, t.beats_per_bar);
    if beats > 0.0 {
        (beats * 60.0 / t.bpm.max(1.0) * sr as f64) as f32
    } else {
        ms * 0.001 * sr
    }
}

/// Zero non-finite values and flush denormals (feedback loops must never blow up or stall).
#[inline]
pub fn sane(x: f32) -> f32 {
    if x.is_finite() && x.abs() > 1e-20 {
        x
    } else {
        0.0
    }
}

/// Dry / wet gains for modulation effects: equal at the middle (the deepest notch), full dry
/// at 0, full wet at 1, normalised so the level stays put.
#[inline]
pub fn mod_mix(mix: f32) -> (f32, f32) {
    let (d, w) = ((2.0 * (1.0 - mix)).clamp(0.0, 1.0), (2.0 * mix).clamp(0.0, 1.0));
    let n = (d + w).max(1e-6);
    (d / n, w / n)
}

/// 4× oversampling with a 6th-order low pass on the way up and down (for distortion).
#[derive(Default)]
pub struct Oversampler {
    up: [Biquad; 3],
    down: [Biquad; 3],
}

impl Oversampler {
    pub const FACTOR: usize = 4;
    pub fn reset(&mut self, sr: f32) {
        let os = sr * Self::FACTOR as f32;
        // Butterworth 6th order as three biquads
        for (k, q) in [0.5176f32, 0.7071, 1.9319].into_iter().enumerate() {
            let c = crate::dsp::effects::biquad_coeffs(0, 0.45 * sr, q, 0.0, os);
            self.up[k] = Biquad { c, ..Default::default() };
            self.down[k] = Biquad { c, ..Default::default() };
        }
    }
    /// Run `f` at 4× the rate on one input sample; returns the output sample.
    #[inline]
    pub fn run(&mut self, x: f32, mut f: impl FnMut(f32) -> f32) -> f32 {
        let mut y = 0.0;
        for k in 0..Self::FACTOR {
            let mut u = if k == 0 { x * Self::FACTOR as f32 } else { 0.0 };
            for b in self.up.iter_mut() {
                u = b.next(u);
            }
            let mut v = f(u);
            for b in self.down.iter_mut() {
                v = b.next(v);
            }
            y = v;
        }
        y
    }
}

/// Two allpass chains whose outputs are 90° apart over ~20 Hz – 20 kHz (an analytic signal),
/// for frequency shifting. Olli Niemitalo's published 4 + 4 coefficient design.
#[derive(Default, Clone)]
pub struct Hilbert {
    a: [[f32; 4]; 4],
    b: [[f32; 4]; 4],
    delayed: f32,
}

const HILBERT_A: [f32; 4] = [0.479_400_86, 0.876_218_6, 0.976_597_6, 0.997_499_5];
const HILBERT_B: [f32; 4] = [0.161_758_5, 0.733_028_95, 0.945_349_7, 0.990_599_2];

impl Hilbert {
    #[inline]
    fn chain(st: &mut [[f32; 4]; 4], coefs: &[f32; 4], x: f32) -> f32 {
        // each stage: y[n] = c (x[n] + y[n-2]) - x[n-2]; state = [x1, x2, y1, y2]
        let mut v = x;
        for (s, c) in st.iter_mut().zip(coefs) {
            let y = c * (v + s[3]) - s[1];
            s[1] = s[0];
            s[0] = v;
            s[3] = s[2];
            s[2] = y;
            v = y;
        }
        v
    }
    /// (in-phase, quadrature) of `x`.
    #[inline]
    pub fn next(&mut self, x: f32) -> (f32, f32) {
        // the A chain takes the input one sample late: then the outputs are 90° apart
        let i = Self::chain(&mut self.a, &HILBERT_A, self.delayed);
        let q = Self::chain(&mut self.b, &HILBERT_B, x);
        self.delayed = x;
        (i, q)
    }
}

/// PolyBLEP correction for a discontinuity at phase 0 (`t` phase 0..1, `dt` phase step).
#[inline]
pub fn poly_blep(t: f32, dt: f32) -> f32 {
    if t < dt {
        let x = t / dt;
        x + x - x * x - 1.0
    } else if t > 1.0 - dt {
        let x = (t - 1.0) / dt;
        x * x + x + x + 1.0
    } else {
        0.0
    }
}

/// Band-limited saw, −1..1.
#[derive(Default, Clone, Copy)]
pub struct Saw {
    pub phase: f32,
}

impl Saw {
    #[inline]
    pub fn next(&mut self, hz: f32, sr: f32) -> f32 {
        let dt = (hz / sr).clamp(0.0, 0.5);
        let v = 2.0 * self.phase - 1.0 - poly_blep(self.phase, dt);
        self.phase += dt;
        if self.phase >= 1.0 {
            self.phase -= 1.0;
        }
        v
    }
}

/// Small fast random generator (xorshift), −1..1.
#[derive(Clone, Copy)]
pub struct Noise(pub u32);

impl Default for Noise {
    fn default() -> Self {
        Self(0x1234_5678)
    }
}

impl Noise {
    #[inline]
    pub fn next(&mut self) -> f32 {
        let mut h = self.0;
        h ^= h << 13;
        h ^= h >> 17;
        h ^= h << 5;
        self.0 = h;
        (h >> 8) as f32 / (1u32 << 23) as f32 - 1.0
    }
}
