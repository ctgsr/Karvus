//! The controls of Audikus: the same ids, ranges and defaults as on the web page, so its
//! settings files go both ways.

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{json, Value};

macro_rules! choice {
    ($(#[$m:meta])* $name:ident { $($v:ident = $id:literal, $label:literal;)+ } default $d:ident) => {
        $(#[$m])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        pub enum $name { $(#[serde(rename = $id)] $v),+ }
        impl $name {
            pub const ALL: &'static [$name] = &[$($name::$v),+];
            pub fn label(self) -> &'static str { match self { $($name::$v => $label),+ } }
        }
        impl Default for $name { fn default() -> Self { $name::$d } }
    };
}

choice! { Follow { Partials = "partials", "Every partial"; Melody = "melody", "Melody only (one pitch)"; } default Partials }
choice! { Window { Hann = "hann", "Hann (sharpest)"; Blackman = "blackman", "Blackman"; Bh = "bh", "Blackman-Harris (cleanest)"; } default Blackman }
choice! { ScanBy { Manual = "manual", "Manual position"; Time = "time", "Song position"; Lfo = "lfo", "LFO"; Age = "age", "Note age"; Level = "level", "Loudness"; Pitch = "pitch", "Pitch"; } default Time }
choice! { TransFrom { Waveform = "waveform", "Your waveform"; Original = "original", "The original"; } default Waveform }
choice! { Grid {
    Off = "off", "Off"; N1 = "1/1", "1/1 notes"; N2 = "1/2", "1/2 notes"; N4 = "1/4", "1/4 notes"; N8 = "1/8", "1/8 notes";
    N16 = "1/16", "1/16 notes"; N32 = "1/32", "1/32 notes"; T8 = "1/8T", "1/8 triplets"; T16 = "1/16T", "1/16 triplets";
} default Off }
choice! {
    /// How the waveform is used.
    Mode { Cycle = "cycle", "Single cycle (wavetable)"; Scan = "scan", "Wavetable scan (morph through frames)"; Loop = "loop", "Sampler, looped"; Oneshot = "oneshot", "Sampler, one-shot"; } default Cycle
}
choice! { CycleFrom { Loudest = "loudest", "Cycle from the loudest part"; Sine = "sine", "Cycle from the most sine-like part"; Manual = "manual", "Cycle from the chosen position"; } default Loudest }

choice! {
    /// What the display shows.
    View { Partials = "partials", "Partials"; Orig = "orig", "Original spectrogram"; Res = "res", "Result spectrogram"; Split = "split", "Original over result"; Diff = "diff", "Difference"; } default Partials
}

impl Mode {
    pub fn sampler(self) -> bool {
        matches!(self, Mode::Loop | Mode::Oneshot)
    }
}

impl Grid {
    /// Its length in beats (quarter notes).
    pub fn beats(self) -> f64 {
        match self {
            Grid::Off => 0.0,
            Grid::N1 => 4.0,
            Grid::N2 => 2.0,
            Grid::N4 => 1.0,
            Grid::N8 => 0.5,
            Grid::N16 => 0.25,
            Grid::N32 => 0.125,
            Grid::T8 => 1.0 / 3.0,
            Grid::T16 => 1.0 / 6.0,
        }
    }
}

/// How a sound is cut into the frames of a wavetable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FrameSize {
    #[default]
    Auto,
    Pitch,
    Size(u32),
}

impl FrameSize {
    pub const ALL: [FrameSize; 6] = [FrameSize::Auto, FrameSize::Pitch, FrameSize::Size(2048), FrameSize::Size(1024), FrameSize::Size(512), FrameSize::Size(256)];
    pub fn label(self) -> String {
        match self {
            FrameSize::Auto => "Auto".into(),
            FrameSize::Pitch => "Pitch-tracked cycles".into(),
            FrameSize::Size(n) => format!("{n}-sample blocks"),
        }
    }
}

impl Serialize for FrameSize {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            FrameSize::Auto => s.serialize_str("auto"),
            FrameSize::Pitch => s.serialize_str("pitch"),
            FrameSize::Size(n) => s.serialize_u32(*n),
        }
    }
}

impl<'de> Deserialize<'de> for FrameSize {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        // (the page writes a number, or a text with one)
        let v = Value::deserialize(d)?;
        let n = v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok()));
        match (v.as_str(), n) {
            (Some("auto"), _) => Ok(FrameSize::Auto),
            (Some("pitch"), _) => Ok(FrameSize::Pitch),
            (_, Some(n @ (256 | 512 | 1024 | 2048))) => Ok(FrameSize::Size(n as u32)),
            _ => Err(serde::de::Error::custom("frameSize is auto, pitch, 2048, 1024, 512 or 256")),
        }
    }
}

/// Every control, by the page's ids.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Knobs {
    pub amode: Follow,
    /// The slider, 0..300 for 1..1000 partials (`max_partials`).
    pub partials: f64,
    pub fft: u32,
    pub over: u32,
    pub zp: u32,
    pub win: Window,
    pub multires: bool,
    pub stereo: bool,
    pub floor: f64,
    pub rel: f64,
    pub fmin: f64,
    pub fmax: f64,
    pub lock: bool,
    pub fit: bool,
    /// Percent.
    pub noise: f64,
    pub glide: f64,
    pub snap: bool,
    pub aa: bool,
    pub formant: bool,
    pub norm: bool,
    pub loop_ms: f64,
    pub xfade_ms: f64,
    pub scan_by: ScanBy,
    pub scan_rate: f64,
    pub scan_time: f64,
    pub flip: bool,
    pub frame_size: FrameSize,
    pub frames: u32,
    pub bpm: f64,
    pub grid: Grid,
    /// Milliseconds from the target's start to its first beat.
    pub grid_off: f64,
    pub retrig: f64,
    pub gate: f64,
    pub trans: f64,
    pub trans_from: TransFrom,
    pub trans_ms: f64,
    pub trans_sens: f64,
    pub bits: u32,
    pub stems: bool,
    pub midi_poly: u32,
    pub midi_drums: bool,
}

impl Default for Knobs {
    fn default() -> Self {
        Self {
            amode: Follow::Partials,
            partials: 200.0,
            fft: 4096,
            over: 4,
            zp: 2,
            win: Window::Blackman,
            multires: false,
            stereo: false,
            floor: -80.0,
            rel: -80.0,
            fmin: 30.0,
            fmax: 16000.0,
            lock: true,
            fit: true,
            noise: 0.0,
            glide: 1.0,
            snap: false,
            aa: true,
            formant: false,
            norm: true,
            loop_ms: 0.0,
            xfade_ms: 10.0,
            scan_by: ScanBy::Time,
            scan_rate: 1.0,
            scan_time: 1.0,
            flip: false,
            frame_size: FrameSize::Auto,
            frames: 64,
            bpm: 120.0,
            grid: Grid::Off,
            grid_off: 0.0,
            retrig: 100.0,
            gate: 100.0,
            trans: 0.0,
            trans_from: TransFrom::Waveform,
            trans_ms: 30.0,
            trans_sens: 1.0,
            bits: 16,
            stems: false,
            midi_poly: 4,
            midi_drums: true,
        }
    }
}

pub const FFTS: [u32; 7] = [512, 1024, 2048, 4096, 8192, 16384, 32768];
pub const OVERS: [u32; 4] = [2, 4, 8, 16];
pub const ZPS: [u32; 3] = [1, 2, 4];
pub const FRAMES: [u32; 6] = [8, 16, 32, 64, 128, 256];
pub const BITS: [u32; 3] = [16, 24, 32];

impl Knobs {
    pub fn max_partials(&self) -> usize {
        10f64.powf(self.partials / 100.0).round() as usize
    }

    /// Everything in its range.
    pub fn clamp(&mut self) {
        let d = Knobs::default();
        let fix = |v: &mut f64, lo: f64, hi: f64, d: f64| *v = if v.is_finite() { v.clamp(lo, hi) } else { d };
        fix(&mut self.partials, 0.0, 300.0, d.partials);
        fix(&mut self.floor, -120.0, -20.0, d.floor);
        fix(&mut self.rel, -120.0, -10.0, d.rel);
        fix(&mut self.fmin, 20.0, 1000.0, d.fmin);
        fix(&mut self.fmax, 500.0, 22000.0, d.fmax);
        fix(&mut self.noise, 0.0, 200.0, d.noise);
        fix(&mut self.glide, 0.25, 3.0, d.glide);
        fix(&mut self.loop_ms, 0.0, 2000.0, d.loop_ms);
        fix(&mut self.xfade_ms, 0.0, 200.0, d.xfade_ms);
        fix(&mut self.scan_rate, 0.05, 20.0, d.scan_rate);
        fix(&mut self.scan_time, 0.05, 10.0, d.scan_time);
        fix(&mut self.bpm, 40.0, 300.0, d.bpm);
        fix(&mut self.grid_off, 0.0, 2000.0, d.grid_off);
        fix(&mut self.retrig, 0.0, 100.0, d.retrig);
        fix(&mut self.gate, 5.0, 100.0, d.gate);
        fix(&mut self.trans, 0.0, 200.0, d.trans);
        fix(&mut self.trans_ms, 5.0, 200.0, d.trans_ms);
        fix(&mut self.trans_sens, 0.25, 4.0, d.trans_sens);
        let one_of = |v: &mut u32, l: &[u32], d: u32| {
            if !l.contains(v) {
                *v = d;
            }
        };
        one_of(&mut self.fft, &FFTS, d.fft);
        one_of(&mut self.over, &OVERS, d.over);
        one_of(&mut self.zp, &ZPS, d.zp);
        one_of(&mut self.frames, &FRAMES, d.frames);
        one_of(&mut self.bits, &BITS, d.bits);
        self.midi_poly = self.midi_poly.clamp(1, 16);
    }

    /// Take the values of a JSON object. Returns the keys that made no sense (left as they were).
    pub fn read(&mut self, v: &Value) -> Vec<String> {
        let mut bad = Vec::new();
        for (k, x) in v.as_object().into_iter().flatten() {
            let mut now = serde_json::to_value(&*self).unwrap_or_default();
            let known = now.get(k).is_some();
            now[k.as_str()] = x.clone();
            match serde_json::from_value(now) {
                Ok(n) if known => *self = n,
                _ => bad.push(k.clone()),
            }
        }
        self.clamp();
        bad
    }

    /// The controls a preset sets, put back (the rest is about the waveform or the output).
    fn preset_base(&mut self) {
        let d = Knobs::default();
        *self = Knobs {
            loop_ms: self.loop_ms,
            xfade_ms: self.xfade_ms,
            scan_by: self.scan_by,
            scan_rate: self.scan_rate,
            scan_time: self.scan_time,
            flip: self.flip,
            frame_size: self.frame_size,
            frames: self.frames,
            bpm: self.bpm,
            grid_off: self.grid_off,
            trans_ms: self.trans_ms,
            trans_sens: self.trans_sens,
            bits: self.bits,
            stems: self.stems,
            midi_poly: self.midi_poly,
            midi_drums: self.midi_drums,
            ..d
        };
    }

    /// These controls with a built-in preset on them.
    pub fn with_preset(&self, i: usize) -> Knobs {
        let mut k = self.clone();
        k.preset_base();
        match PRESETS.get(i).copied().unwrap_or_default() {
            "Faithful" => {
                (k.partials, k.over, k.win, k.multires, k.stereo) = (260.0, 8, Window::Bh, true, true);
                (k.floor, k.rel, k.noise, k.trans) = (-90.0, -90.0, 100.0, 50.0);
            }
            "Max detail (slow)" => {
                (k.partials, k.fft, k.over, k.zp, k.win) = (300.0, 8192, 8, 4, Window::Bh);
                (k.multires, k.stereo, k.floor, k.rel, k.noise, k.glide) = (true, true, -110.0, -110.0, 100.0, 0.5);
            }
            "Crunchy YTPMV" => {
                (k.partials, k.zp, k.floor, k.rel) = (78.0, 1, -60.0, -40.0);
                (k.lock, k.fit, k.snap, k.aa) = (false, false, true, false);
            }
            "Melody only" => (k.amode, k.floor, k.lock, k.glide) = (Follow::Melody, -60.0, false, 1.5),
            "Stutter" => (k.amode, k.snap, k.lock, k.grid, k.gate) = (Follow::Melody, true, false, Grid::N16, 60.0),
            _ => {}
        }
        k
    }
}

pub const PRESETS: [&str; 6] = ["Balanced", "Faithful", "Max detail (slow)", "Crunchy YTPMV", "Melody only", "Stutter"];

/// The part of the spectrum that is soloed or muted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Band {
    pub lo: f64,
    pub hi: f64,
    pub solo: bool,
}

impl Band {
    pub fn keeps(&self, f: f64) -> bool {
        (f >= self.lo && f < self.hi) == self.solo
    }
}

/// The controls with how the waveform is used.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Setup {
    pub knobs: Knobs,
    pub mode: Mode,
    /// The waveform's pitch in Hz (0: found by itself).
    pub root: f64,
    pub cycle_from: CycleFrom,
    /// Where the waveform is taken from, 0..1.
    pub pos: f64,
}

impl Setup {
    pub fn clamp(&mut self) {
        self.knobs.clamp();
        self.root = if self.root.is_finite() && self.root > 0.0 { self.root.clamp(10.0, 10000.0) } else { 0.0 };
        self.pos = if self.pos.is_finite() { self.pos.clamp(0.0, 1.0) } else { 0.0 };
    }

    /// A settings file, as the web page writes it.
    pub fn to_file(&self) -> Value {
        let root = if self.root > 0.0 { self.root.to_string() } else { String::new() };
        json!({ "app": "Audikus", "version": 3, "knobs": self.knobs, "mode": self.mode, "root": root, "cycleFrom": self.cycle_from, "pos": (self.pos * 1000.0).round() })
    }

    /// Read a settings file (the page's, or `to_file`'s); what makes no sense in it is left out.
    pub fn from_file(v: &Value) -> Result<Setup, String> {
        if v.get("app").and_then(|a| a.as_str()) != Some("Audikus") {
            return Err("not an Audikus settings file".into());
        }
        let mut s = Setup::default();
        if let Some(k) = v.get("knobs") {
            s.knobs.read(k);
        }
        let get = |k: &str| v.get(k).cloned().unwrap_or_default();
        s.mode = serde_json::from_value(get("mode")).unwrap_or_default();
        s.cycle_from = serde_json::from_value(get("cycleFrom")).unwrap_or_default();
        let number = |v: Value| v.as_f64().or_else(|| v.as_str().and_then(|t| t.trim().parse().ok())).unwrap_or(0.0);
        s.root = number(get("root"));
        s.pos = number(get("pos")) / 1000.0;
        s.clamp();
        Ok(s)
    }
}
