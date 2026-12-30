//! Built-in effects. Every effect is described by a static parameter table so the UI can be
//! generated automatically and presets are plain `Vec<f32>`.

use super::fft::{hann, Fft, C32};
use super::shape;
use super::notes::semitones_to_ratio;
use super::pitch::{freq_shift, shift_constant, spectral_shift, PitchAlgo, PitchParams};
use super::resample::{read, resample_speed, Interp};
use super::stretch::{stretch, Rng, StretchAlgo, StretchParams};
use crate::audio::AudioBuf;
use std::f32::consts::PI;

#[derive(Clone, Copy, Debug)]
pub enum PK {
    Lin(&'static str),
    Log(&'static str),
    Int,
    Choice(&'static [&'static str]),
    Toggle,
    /// Whole numbers shown by the given function (devices whose controls are another
    /// program's raw values, such as the FL engines).
    Text(fn(f32) -> String),
    /// Continuous values shown by the given function (an FL engine's 0..1 float controls).
    Shown(fn(f32) -> String),
}

impl PartialEq for PK {
    fn eq(&self, o: &Self) -> bool {
        match (self, o) {
            (PK::Lin(a), PK::Lin(b)) | (PK::Log(a), PK::Log(b)) => a == b,
            (PK::Int, PK::Int) | (PK::Toggle, PK::Toggle) => true,
            (PK::Choice(a), PK::Choice(b)) => a == b,
            // a device's own label function: the same kind of control
            (PK::Text(_), PK::Text(_)) | (PK::Shown(_), PK::Shown(_)) => true,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ParamDesc {
    pub name: &'static str,
    pub min: f32,
    pub max: f32,
    pub default: f32,
    pub kind: PK,
}

pub(crate) const fn lin(name: &'static str, min: f32, max: f32, default: f32, unit: &'static str) -> ParamDesc {
    ParamDesc { name, min, max, default, kind: PK::Lin(unit) }
}
pub(crate) const fn log(name: &'static str, min: f32, max: f32, default: f32, unit: &'static str) -> ParamDesc {
    ParamDesc { name, min, max, default, kind: PK::Log(unit) }
}
pub(crate) const fn text(name: &'static str, min: f32, max: f32, default: f32, show: fn(f32) -> String) -> ParamDesc {
    ParamDesc { name, min, max, default, kind: PK::Text(show) }
}
pub(crate) const fn ftext(name: &'static str, min: f32, max: f32, default: f32, show: fn(f32) -> String) -> ParamDesc {
    ParamDesc { name, min, max, default, kind: PK::Shown(show) }
}
pub(crate) const fn int(name: &'static str, min: f32, max: f32, default: f32) -> ParamDesc {
    ParamDesc { name, min, max, default, kind: PK::Int }
}
pub(crate) const fn choice(name: &'static str, opts: &'static [&'static str], default: f32) -> ParamDesc {
    ParamDesc { name, min: 0.0, max: (opts.len() - 1) as f32, default, kind: PK::Choice(opts) }
}
pub(crate) const fn toggle(name: &'static str, default: bool) -> ParamDesc {
    ParamDesc { name, min: 0.0, max: 1.0, default: if default { 1.0 } else { 0.0 }, kind: PK::Toggle }
}

const STRETCH_ALGOS: &[&str] = &[
    "Resample (tape)", "OLA", "WSOLA", "Phase vocoder", "PV phase-locked", "PV + transients", "PaulStretch", "Granular",
    "Rubber Band", "TD-PSOLA", "Cyclic", "Hits + tone", "Multi-resolution", "Slices", "Voice: WORLD", "Voice: grains", "Voice: keep consonants", "Signalsmith", "Bungee",
];
const RB_ENGINES: &[&str] = &["R3 finer (best)", "R2 faster"];
const PITCH_ALGOS: &[&str] = &["Resample (len changes)", "Stretch+resample", "PSOLA", "Spectral", "Frequency shift", "Rubber Band", "Harmonic shift", "Zero-padded vocoder", "Voice: WORLD", "Voice: harmonics + breath", "Voice: source + filter", "Voice: keep consonants", "Live voice: grains", "Live voice: source + filter", "Signalsmith", "Bungee"];
const INTERPS: &[&str] = &["Nearest (crunchy)", "Linear", "Cubic", "Sinc (HQ)"];
const FFT_SIZES: &[&str] = &["512", "1024", "2048", "4096", "8192", "16384", "32768"];
const CURVES: &[&str] = &["Linear", "Exponential", "Logarithmic", "S-curve"];

fn fft_size(v: f32) -> usize {
    512 << (v.round() as usize).min(6)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EffectType {
    Gain,
    Normalize,
    FadeIn,
    FadeOut,
    Reverse,
    Invert,
    DcRemove,
    TrimSilence,
    PadSilence,
    Stereo,
    TimeStretch,
    PitchShift,
    Speed,
    FormantShift,
    PitchEnvelope,
    TapeStop,
    Vibrato,
    Filter,
    Comb,
    Compressor,
    Limiter,
    Gate,
    TransientShaper,
    Envelope,
    Distortion,
    Bitcrusher,
    Chorus,
    Flanger,
    Phaser,
    Tremolo,
    AutoPan,
    RingMod,
    FreqShift,
    Delay,
    Reverb,
    ReverseReverb,
    Stutter,
    MakeLoop,
    Robotize,
    Whisperize,
    Stack,
    Saturation,
    NoiseBlur,
    ResonanceSuppressor,
    HarmonicCleanup,
    HarmonicLimiter,
    Breathiness,
}

impl EffectType {
    pub const ALL: &'static [EffectType] = &[
        EffectType::Gain, EffectType::Normalize, EffectType::FadeIn, EffectType::FadeOut, EffectType::Reverse,
        EffectType::Invert, EffectType::DcRemove, EffectType::TrimSilence, EffectType::PadSilence, EffectType::Stereo,
        EffectType::TimeStretch, EffectType::PitchShift, EffectType::Speed, EffectType::FormantShift,
        EffectType::PitchEnvelope, EffectType::TapeStop, EffectType::Vibrato, EffectType::Stack, EffectType::Filter, EffectType::Comb,
        EffectType::ResonanceSuppressor,
        EffectType::Compressor, EffectType::Limiter, EffectType::Gate, EffectType::TransientShaper,
        EffectType::Envelope, EffectType::Distortion, EffectType::Saturation, EffectType::Bitcrusher, EffectType::Chorus,
        EffectType::Flanger, EffectType::Phaser, EffectType::Tremolo, EffectType::AutoPan, EffectType::RingMod,
        EffectType::FreqShift, EffectType::Delay, EffectType::Reverb, EffectType::ReverseReverb, EffectType::NoiseBlur,
        EffectType::Stutter, EffectType::MakeLoop, EffectType::Robotize, EffectType::Whisperize,
        EffectType::HarmonicCleanup, EffectType::HarmonicLimiter, EffectType::Breathiness,
    ];

    pub fn name(self) -> &'static str {
        match self {
            EffectType::Gain => "Gain",
            EffectType::Normalize => "Normalize",
            EffectType::FadeIn => "Fade in",
            EffectType::FadeOut => "Fade out",
            EffectType::Reverse => "Reverse",
            EffectType::Invert => "Invert polarity",
            EffectType::DcRemove => "DC offset removal",
            EffectType::TrimSilence => "Trim silence",
            EffectType::PadSilence => "Pad silence",
            EffectType::Stereo => "Stereo tools",
            EffectType::TimeStretch => "Time stretch",
            EffectType::PitchShift => "Pitch shift",
            EffectType::Speed => "Speed / resample",
            EffectType::FormantShift => "Formant shift",
            EffectType::PitchEnvelope => "Pitch envelope (drum drop)",
            EffectType::TapeStop => "Tape stop / start",
            EffectType::Vibrato => "Vibrato",
            EffectType::Filter => "Filter / EQ band",
            EffectType::Comb => "Comb filter (tuned)",
            EffectType::Compressor => "Compressor",
            EffectType::Limiter => "Limiter",
            EffectType::Gate => "Gate",
            EffectType::TransientShaper => "Transient shaper",
            EffectType::Envelope => "Amp envelope (AHDSR)",
            EffectType::Distortion => "Distortion",
            EffectType::Bitcrusher => "Bitcrusher",
            EffectType::Chorus => "Chorus",
            EffectType::Flanger => "Flanger",
            EffectType::Phaser => "Phaser",
            EffectType::Tremolo => "Tremolo",
            EffectType::AutoPan => "Auto-pan",
            EffectType::RingMod => "Ring modulator",
            EffectType::FreqShift => "Frequency shifter",
            EffectType::Delay => "Delay / echo",
            EffectType::Reverb => "Reverb",
            EffectType::ReverseReverb => "Reverse reverb",
            EffectType::Stutter => "Stutter / retrigger",
            EffectType::MakeLoop => "Make loopable (crossfade)",
            EffectType::Robotize => "Robotize",
            EffectType::Whisperize => "Whisperize",
            EffectType::Stack => "Stack (pitched copies)",
            EffectType::Saturation => "Saturation (oversampled)",
            EffectType::NoiseBlur => "Noise blur (texture)",
            EffectType::ResonanceSuppressor => "Resonance suppressor",
            EffectType::HarmonicCleanup => "Harmonic cleanup",
            EffectType::HarmonicLimiter => "Harmonic limiter",
            EffectType::Breathiness => "Breathiness",
        }
    }

    pub fn category(self) -> &'static str {
        use EffectType::*;
        match self {
            Gain | Normalize | FadeIn | FadeOut | Reverse | Invert | DcRemove | TrimSilence | PadSilence | Stereo => "Utility",
            TimeStretch | PitchShift | Speed | FormantShift | PitchEnvelope | TapeStop | Vibrato | Stack => "Time & pitch",
            Filter | Comb | ResonanceSuppressor => "Filter",
            Compressor | Limiter | Gate | TransientShaper | Envelope => "Dynamics & drums",
            Distortion | Saturation | Bitcrusher => "Distortion",
            Chorus | Flanger | Phaser | Tremolo | AutoPan | RingMod | FreqShift => "Modulation",
            Delay | Reverb | ReverseReverb | NoiseBlur => "Space",
            Stutter | MakeLoop | Robotize | Whisperize => "YTPMV / spectral",
            HarmonicCleanup | HarmonicLimiter | Breathiness => "Harmonics (pitched sounds)",
        }
    }

    pub fn params(self) -> &'static [ParamDesc] {
        use EffectType::*;
        match self {
            Gain => { const P: &[ParamDesc] = &[lin("Gain", -48.0, 24.0, 0.0, "dB")]; P }
            Normalize => { const P: &[ParamDesc] = &[choice("Mode", &["Peak", "RMS"], 0.0), lin("Target", -40.0, 0.0, -0.3, "dB")]; P }
            FadeIn | FadeOut => { const P: &[ParamDesc] = &[log("Length (0 = all)", 0.0, 10000.0, 0.0, "ms"), choice("Curve", CURVES, 0.0)]; P }
            Reverse | Invert => { const P: &[ParamDesc] = &[]; P }
            DcRemove => { const P: &[ParamDesc] = &[log("Cutoff", 2.0, 80.0, 10.0, "Hz")]; P }
            TrimSilence => { const P: &[ParamDesc] = &[
                lin("Threshold", -90.0, -10.0, -50.0, "dB"),
                choice("Where", &["Both ends", "Start", "End"], 0.0),
                lin("Keep", 0.0, 100.0, 2.0, "ms"),
            ]; P }
            PadSilence => { const P: &[ParamDesc] = &[log("Before", 0.0, 10000.0, 0.0, "ms"), log("After", 0.0, 10000.0, 500.0, "ms")]; P }
            Stereo => { const P: &[ParamDesc] = &[
                choice("Mode", &["Width (M/S)", "To mono", "Swap L/R", "Left only", "Right only", "Pan", "Mono to stereo (Haas)"], 0.0),
                lin("Amount", -1.0, 3.0, 1.0, ""),
            ]; P }
            TimeStretch => { const P: &[ParamDesc] = &[
                log("Factor (length x)", 0.05, 50.0, 2.0, "x"),
                choice("Algorithm", STRETCH_ALGOS, 4.0),
                choice("FFT size", FFT_SIZES, 3.0),
                int("Overlap", 2.0, 16.0, 4.0),
                log("Window / grain", 5.0, 500.0, 40.0, "ms"),
                lin("Jitter / search", 0.0, 1.0, 0.3, ""),
                lin("Transient sens.", 0.0, 1.0, 0.5, ""),
                choice("Interpolation", INTERPS, 3.0),
                choice("RB engine", RB_ENGINES, 0.0),
                choice("RB transients", &["Crisp", "Mixed", "Smooth"], 0.0),
            ]; P }
            PitchShift => { const P: &[ParamDesc] = &[
                lin("Semitones", -48.0, 48.0, 0.0, "st"),
                lin("Cents", -100.0, 100.0, 0.0, "c"),
                choice("Algorithm", PITCH_ALGOS, 3.0),
                toggle("Preserve formants", false),
                lin("Formant shift", -24.0, 24.0, 0.0, "st"),
                choice("Stretch algo", STRETCH_ALGOS, 4.0),
                choice("FFT size", FFT_SIZES, 2.0),
                choice("Interpolation", INTERPS, 3.0),
                choice("RB engine", RB_ENGINES, 0.0),
            ]; P }
            Speed => { const P: &[ParamDesc] = &[log("Speed", 0.05, 20.0, 1.0, "x"), choice("Interpolation", INTERPS, 3.0)]; P }
            FormantShift => { const P: &[ParamDesc] = &[lin("Shift", -24.0, 24.0, 4.0, "st"), choice("FFT size", FFT_SIZES, 2.0)]; P }
            PitchEnvelope => { const P: &[ParamDesc] = &[
                lin("Start", -48.0, 48.0, 12.0, "st"),
                lin("End", -48.0, 48.0, 0.0, "st"),
                log("Time", 1.0, 5000.0, 120.0, "ms"),
                choice("Curve", CURVES, 1.0),
                choice("Interpolation", INTERPS, 3.0),
            ]; P }
            TapeStop => { const P: &[ParamDesc] = &[
                choice("Mode", &["Stop (end)", "Start (begin)"], 0.0),
                log("Time", 20.0, 10000.0, 800.0, "ms"),
                choice("Curve", CURVES, 0.0),
            ]; P }
            Vibrato => { const P: &[ParamDesc] = &[log("Rate", 0.1, 30.0, 5.5, "Hz"), lin("Depth", 0.0, 200.0, 30.0, "c")]; P }
            Filter => { const P: &[ParamDesc] = &[
                choice("Type", &["Low-pass", "High-pass", "Band-pass", "Notch", "Peak", "Low shelf", "High shelf", "All-pass"], 0.0),
                log("Frequency", 10.0, 22000.0, 1000.0, "Hz"),
                log("Q", 0.1, 30.0, 0.707, ""),
                lin("Gain", -36.0, 36.0, 0.0, "dB"),
                int("Stages (slope)", 1.0, 8.0, 1.0),
            ]; P }
            Comb => { const P: &[ParamDesc] = &[
                log("Tuned to", 20.0, 5000.0, 261.63, "Hz"),
                lin("Feedback", -0.99, 0.99, 0.85, ""),
                lin("Mix", 0.0, 1.0, 0.5, ""),
            ]; P }
            Compressor => { const P: &[ParamDesc] = &[
                lin("Threshold", -60.0, 0.0, -18.0, "dB"),
                log("Ratio", 1.0, 100.0, 4.0, ":1"),
                log("Attack", 0.05, 500.0, 5.0, "ms"),
                log("Release", 1.0, 3000.0, 120.0, "ms"),
                lin("Knee", 0.0, 24.0, 6.0, "dB"),
                lin("Makeup", -12.0, 36.0, 0.0, "dB"),
                choice("Detector", &["Peak", "RMS"], 0.0),
                lin("Mix", 0.0, 1.0, 1.0, ""),
                lin("Lookahead", 0.0, 20.0, 0.0, "ms"),
            ]; P }
            Limiter => { const P: &[ParamDesc] = &[
                lin("Ceiling", -24.0, 0.0, -0.3, "dB"),
                lin("Input gain", 0.0, 36.0, 0.0, "dB"),
                log("Lookahead", 0.1, 20.0, 3.0, "ms"),
                log("Release", 1.0, 2000.0, 80.0, "ms"),
            ]; P }
            Gate => { const P: &[ParamDesc] = &[
                lin("Threshold", -90.0, 0.0, -40.0, "dB"),
                log("Attack", 0.05, 100.0, 0.5, "ms"),
                log("Hold", 0.0, 1000.0, 20.0, "ms"),
                log("Release", 1.0, 3000.0, 80.0, "ms"),
                lin("Range", -90.0, 0.0, -90.0, "dB"),
            ]; P }
            TransientShaper => { const P: &[ParamDesc] = &[lin("Attack", -24.0, 24.0, 6.0, "dB"), lin("Sustain", -24.0, 24.0, 0.0, "dB"), log("Speed", 1.0, 100.0, 15.0, "ms")]; P }
            Envelope => { const P: &[ParamDesc] = &[
                log("Attack", 0.0, 2000.0, 0.0, "ms"),
                log("Hold", 0.0, 5000.0, 30.0, "ms"),
                log("Decay", 0.0, 10000.0, 200.0, "ms"),
                lin("Sustain", 0.0, 1.0, 0.0, ""),
                log("Release (end)", 0.0, 5000.0, 0.0, "ms"),
                choice("Curve", CURVES, 1.0),
            ]; P }
            Distortion => { const P: &[ParamDesc] = &[
                choice("Type", &["Soft (tanh)", "Hard clip", "Foldback", "Fuzz (asym)", "Sine fold", "Full rectify", "Half rectify", "Overdrive (cubic)"], 0.0),
                lin("Drive", 0.0, 48.0, 12.0, "dB"),
                lin("Output", -36.0, 12.0, -6.0, "dB"),
                lin("Mix", 0.0, 1.0, 1.0, ""),
            ]; P }
            Bitcrusher => { const P: &[ParamDesc] = &[lin("Bits", 1.0, 24.0, 8.0, "bit"), log("Downsample", 1.0, 64.0, 4.0, "x"), toggle("Dither", false)]; P }
            Chorus => { const P: &[ParamDesc] = &[log("Rate", 0.05, 10.0, 0.8, "Hz"), lin("Depth", 0.0, 20.0, 4.0, "ms"), lin("Delay", 1.0, 50.0, 15.0, "ms"), int("Voices", 1.0, 8.0, 3.0), lin("Mix", 0.0, 1.0, 0.5, "")]; P }
            Flanger => { const P: &[ParamDesc] = &[log("Rate", 0.02, 10.0, 0.3, "Hz"), lin("Depth", 0.0, 10.0, 2.0, "ms"), lin("Delay", 0.1, 10.0, 1.0, "ms"), lin("Feedback", -0.95, 0.95, 0.6, ""), lin("Mix", 0.0, 1.0, 0.5, "")]; P }
            Phaser => { const P: &[ParamDesc] = &[log("Rate", 0.02, 10.0, 0.5, "Hz"), int("Stages", 2.0, 16.0, 6.0), log("Min freq", 50.0, 5000.0, 300.0, "Hz"), log("Max freq", 200.0, 18000.0, 3000.0, "Hz"), lin("Feedback", -0.95, 0.95, 0.5, ""), lin("Mix", 0.0, 1.0, 0.5, "")]; P }
            Tremolo => { const P: &[ParamDesc] = &[log("Rate", 0.1, 50.0, 6.0, "Hz"), lin("Depth", 0.0, 1.0, 0.7, ""), choice("Shape", &["Sine", "Square", "Triangle", "Saw down"], 0.0)]; P }
            AutoPan => { const P: &[ParamDesc] = &[log("Rate", 0.05, 20.0, 1.0, "Hz"), lin("Depth", 0.0, 1.0, 1.0, "")]; P }
            RingMod => { const P: &[ParamDesc] = &[log("Frequency", 1.0, 5000.0, 440.0, "Hz"), choice("Wave", &["Sine", "Square", "Triangle"], 0.0), lin("Mix", 0.0, 1.0, 1.0, "")]; P }
            FreqShift => { const P: &[ParamDesc] = &[
                lin("Shift", -2000.0, 2000.0, 100.0, "Hz"),
                lin("Mix", 0.0, 1.0, 1.0, ""),
                choice("Mode", &["Hz (inharmonic)", "Cents (resample)"], 0.0),
                lin("Cents", -2400.0, 2400.0, 0.0, "c"),
            ]; P }
            Delay => { const P: &[ParamDesc] = &[log("Time", 1.0, 2000.0, 250.0, "ms"), lin("Feedback", 0.0, 0.98, 0.4, ""), toggle("Ping-pong", false), log("Damping", 500.0, 20000.0, 8000.0, "Hz"), lin("Mix", 0.0, 1.0, 0.35, ""), log("Tail", 0.0, 10000.0, 1000.0, "ms")]; P }
            Reverb => { const P: &[ParamDesc] = &[lin("Room size", 0.0, 1.0, 0.7, ""), lin("Damping", 0.0, 1.0, 0.4, ""), lin("Width", 0.0, 1.0, 1.0, ""), log("Pre-delay", 0.0, 200.0, 10.0, "ms"), lin("Mix", 0.0, 1.0, 0.3, ""), log("Tail", 0.0, 10000.0, 2000.0, "ms")]; P }
            ReverseReverb => { const P: &[ParamDesc] = &[lin("Room size", 0.0, 1.0, 0.8, ""), lin("Damping", 0.0, 1.0, 0.3, ""), log("Swell length", 50.0, 8000.0, 1200.0, "ms"), lin("Reverb level", 0.0, 2.0, 1.0, "")]; P }
            Stutter => { const P: &[ParamDesc] = &[
                log("Slice length", 5.0, 2000.0, 125.0, "ms"),
                int("Repeats", 1.0, 64.0, 4.0),
                lin("Decay per repeat", -12.0, 6.0, 0.0, "dB"),
                lin("Pitch step per repeat", -12.0, 12.0, 0.0, "st"),
                log("Fade per slice", 0.0, 50.0, 2.0, "ms"),
                toggle("Then play rest", true),
            ]; P }
            MakeLoop => { const P: &[ParamDesc] = &[log("Crossfade", 1.0, 2000.0, 50.0, "ms"), choice("Curve", &["Equal power", "Linear"], 0.0)]; P }
            Robotize => { const P: &[ParamDesc] = &[log("Robot pitch", 30.0, 1000.0, 130.81, "Hz"), choice("FFT size", FFT_SIZES, 1.0)]; P }
            Whisperize => { const P: &[ParamDesc] = &[choice("FFT size", FFT_SIZES, 0.0), int("Seed", 0.0, 9999.0, 1.0)]; P }
            Stack => { const P: &[ParamDesc] = &[
                int("Copies", 0.0, 12.0, 2.0),
                lin("Interval", -2400.0, 2400.0, 700.0, "c"),
                choice("Spacing", &["Linear", "Exponential (x1.5)"], 0.0),
                toggle("Mirror (copies below too)", false),
                choice("Taper", &["None", "Linear", "Exponential"], 0.0),
                lin("Taper amount", 0.0, 1.0, 0.5, ""),
                lin("Output", -24.0, 12.0, -6.0, "dB"),
            ]; P }
            Saturation => { const P: &[ParamDesc] = &[
                choice("Mode", &["Soft (tanh)", "Hard clip", "Tube (asym)"], 0.0),
                lin("Drive", 0.0, 1.0, 0.3, ""),
                lin("Output", -24.0, 6.0, 0.0, "dB"),
                lin("Mix", 0.0, 1.0, 1.0, ""),
                choice("Oversampling", &["2x (fast)", "4x", "8x (high)"], 1.0),
            ]; P }
            NoiseBlur => { const P: &[ParamDesc] = &[
                choice("Noise", &["White", "Pink", "Brown"], 0.0),
                lin("Blend", 0.0, 1.0, 0.2, ""),
                log("Tail", 0.0, 5000.0, 0.0, "ms"),
                lin("Tail end", -96.0, -6.0, -48.0, "dB"),
                lin("Width", 0.0, 1.0, 0.3, ""),
                lin("Smoothness", 0.0, 1.0, 0.3, ""),
                log("Noise tone", 200.0, 22000.0, 22000.0, "Hz"),
                int("Seed (0 = random)", 0.0, 9999.0, 1.0),
            ]; P }
            ResonanceSuppressor => { const P: &[ParamDesc] = &[
                lin("Depth", 0.0, 1.0, 0.3, ""),
                lin("Sharpness", 0.0, 1.0, 0.5, ""),
                lin("Selectivity", 0.0, 10.0, 3.0, ""),
                log("Attack", 1.0, 100.0, 5.0, "ms"),
                log("Release", 10.0, 500.0, 50.0, "ms"),
                lin("Mix", 0.0, 1.0, 1.0, ""),
                toggle("Listen to removed", false),
                lin("Removed gain", 0.0, 24.0, 12.0, "dB"),
            ]; P }
            HarmonicCleanup => { const P: &[ParamDesc] = &[
                lin("Cleanliness", 0.0, 100.0, 60.0, "%"),
                lin("Smart low cut", 0.0, 100.0, 0.0, "%"),
            ]; P }
            HarmonicLimiter => { const P: &[ParamDesc] = &[
                lin("Compression amount", 0.0, 100.0, 50.0, ""),
                lin("H1", -48.0, 0.0, 0.0, "dB"), lin("H2", -48.0, 0.0, 0.0, "dB"), lin("H3", -48.0, 0.0, 0.0, "dB"),
                lin("H4", -48.0, 0.0, 0.0, "dB"), lin("H5", -48.0, 0.0, 0.0, "dB"), lin("H6", -48.0, 0.0, 0.0, "dB"),
                lin("H7", -48.0, 0.0, 0.0, "dB"), lin("H8", -48.0, 0.0, 0.0, "dB"), lin("H9", -48.0, 0.0, 0.0, "dB"),
                lin("H10", -48.0, 0.0, 0.0, "dB"), lin("H11", -48.0, 0.0, 0.0, "dB"), lin("H12", -48.0, 0.0, 0.0, "dB"),
                lin("H13", -48.0, 0.0, 0.0, "dB"), lin("H14", -48.0, 0.0, 0.0, "dB"), lin("H15", -48.0, 0.0, 0.0, "dB"),
                lin("H16", -48.0, 0.0, 0.0, "dB"), lin("H17", -48.0, 0.0, 0.0, "dB"), lin("H18", -48.0, 0.0, 0.0, "dB"),
                lin("H19", -48.0, 0.0, 0.0, "dB"), lin("H20", -48.0, 0.0, 0.0, "dB"),
            ]; P }
            Breathiness => { const P: &[ParamDesc] = &[
                lin("Amount", 0.0, 5.0, 1.0, "×"),
                lin("Highs only", 0.0, 1.0, 0.0, ""),
            ]; P }
        }
    }

    pub fn defaults(self) -> Vec<f32> {
        self.params().iter().map(|p| p.default).collect()
    }

    /// Effects that may change the length of the audio.
    pub fn changes_length(self) -> bool {
        use EffectType::*;
        matches!(self, TrimSilence | PadSilence | TimeStretch | PitchShift | Speed | PitchEnvelope | TapeStop
            | Delay | Reverb | ReverseReverb | Stutter | MakeLoop | Stack | NoiseBlur)
    }

    pub fn process(self, v: &[f32], buf: &AudioBuf) -> AudioBuf {
        process(self, v, buf)
    }
}

// ---------------------------------------------------------------------------

fn db(x: f32) -> f32 {
    10f32.powf(x / 20.0)
}
fn ms(sr: u32, m: f32) -> usize {
    (m.max(0.0) * sr as f32 / 1000.0) as usize
}
fn curve(c: usize, t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    match c {
        1 => t * t * t,                     // exponential-ish (slow start)
        2 => 1.0 - (1.0 - t).powi(3),       // logarithmic-ish (fast start)
        3 => t * t * (3.0 - 2.0 * t),       // S
        _ => t,
    }
}
fn interp(v: f32) -> Interp {
    Interp::from_index(v.round() as usize)
}

fn process(t: EffectType, v: &[f32], buf: &AudioBuf) -> AudioBuf {
    use EffectType::*;
    let sr = buf.sample_rate;
    let srf = sr as f32;
    let len = buf.len();
    let c = |i: usize| v[i].round() as usize;
    match t {
        Gain => {
            let g = db(v[0]);
            buf.map_channels(|_, ch| ch.iter().map(|s| s * g).collect())
        }
        Normalize => {
            let cur = if c(0) == 0 { buf.peak() } else { buf.rms() };
            if cur <= 1e-9 {
                return buf.clone();
            }
            let g = db(v[1]) / cur;
            buf.map_channels(|_, ch| ch.iter().map(|s| s * g).collect())
        }
        FadeIn | FadeOut => {
            let n = if v[0] <= 0.0 { len } else { ms(sr, v[0]).min(len) };
            buf.map_channels(|_, ch| {
                let mut o = ch.to_vec();
                for i in 0..n {
                    let x = i as f32 / n.max(1) as f32;
                    if t == FadeIn {
                        o[i] *= curve(c(1), x);
                    } else {
                        o[len - 1 - i] *= curve(c(1), x);
                    }
                }
                o
            })
        }
        Reverse => buf.map_channels(|_, ch| ch.iter().rev().copied().collect()),
        Invert => buf.map_channels(|_, ch| ch.iter().map(|s| -s).collect()),
        DcRemove => {
            let r = (-2.0 * PI * v[0] / srf).exp();
            buf.map_channels(|_, ch| {
                let (mut x1, mut y1) = (0.0f32, 0.0f32);
                ch.iter().map(|&x| {
                    let y = x - x1 + r * y1;
                    x1 = x;
                    y1 = y;
                    y
                }).collect()
            })
        }
        TrimSilence => {
            let thr = db(v[0]);
            let keep = ms(sr, v[2]);
            let loud = |i: usize| buf.channels.iter().any(|ch| ch[i].abs() > thr);
            let mut s = 0;
            let mut e = len;
            if c(1) != 2 {
                while s < len && !loud(s) { s += 1; }
                s = s.saturating_sub(keep);
            }
            if c(1) != 1 {
                while e > s && !loud(e - 1) { e -= 1; }
                e = (e + keep).min(len);
            }
            buf.slice(s, e.max(s))
        }
        PadSilence => {
            let (a, b) = (ms(sr, v[0]), ms(sr, v[1]));
            buf.map_channels(|_, ch| {
                let mut o = vec![0.0; a];
                o.extend_from_slice(ch);
                o.extend(std::iter::repeat(0.0).take(b));
                o
            })
        }
        Stereo => stereo(buf, c(0), v[1]),
        TimeStretch => {
            let p = StretchParams {
                algo: StretchAlgo::from_index(c(1)),
                fft_size: fft_size(v[2]),
                overlap: c(3).max(2),
                window_ms: v[4],
                jitter: v[5],
                transient: v[6],
                interp: interp(v[7]),
                seed: 1,
                rb: crate::dsp::rubberband::RbOptions { finer: c(8) == 0, transients: c(9), ..Default::default() },
            };
            stretch(buf, v[0] as f64, &p)
        }
        PitchShift => {
            let ratio = semitones_to_ratio(v[0] as f64 + v[1] as f64 / 100.0);
            let p = PitchParams {
                algo: PitchAlgo::from_index(c(2)),
                preserve_formants: v[3] > 0.5,
                formant_shift: v[4],
                stretch: StretchParams {
                    algo: StretchAlgo::from_index(c(5)),
                    fft_size: fft_size(v[6]).max(2048),
                    rb: crate::dsp::rubberband::RbOptions { finer: c(8) == 0, ..Default::default() },
                    ..Default::default()
                },
                fft_size: fft_size(v[6]),
                interp: interp(v[7]),
                ..Default::default()
            };
            shift_constant(buf, ratio, &p)
        }
        Speed => buf.map_channels(|_, ch| resample_speed(ch, v[0] as f64, interp(v[1]))),
        FormantShift => {
            let n = fft_size(v[1]);
            buf.map_channels(|_, ch| spectral_shift(ch, n, &|_| 1.0, false, v[0]))
        }
        PitchEnvelope => {
            let tn = ms(sr, v[2]).max(1) as f32;
            let (a, b, cv, it) = (v[0], v[1], c(3), interp(v[4]));
            varispeed_out(buf, it, |o| {
                let x = o as f32 / tn;
                let st = a + (b - a) * curve(cv, x.min(1.0));
                semitones_to_ratio(st as f64)
            })
        }
        TapeStop => {
            let tn = ms(sr, v[1]).max(1);
            let start_mode = c(0) == 1;
            let cv = c(2);
            if start_mode {
                varispeed_out(buf, Interp::Cubic, |o| {
                    let x = o as f32 / tn as f32;
                    (curve(cv, x.min(1.0)) as f64).max(0.002)
                })
            } else {
                // speed falls from 1 to 0 over the last `tn` output samples
                let stop_at = len.saturating_sub(tn);
                let out = varispeed_out(buf, Interp::Cubic, |o| {
                    if o < stop_at { 1.0 } else {
                        let x = (o - stop_at) as f32 / tn as f32;
                        (1.0 - curve(cv, x.min(1.0)) as f64).max(0.0)
                    }
                });
                out
            }
        }
        Vibrato => {
            let depth = v[1] / 1200.0; // octaves
            let rate = v[0];
            // delay modulation equivalent to +-depth cents
            let max_d = depth * std::f32::consts::LN_2 * srf / (2.0 * PI * rate);
            buf.map_channels(|_, ch| {
                (0..len).map(|i| {
                    let d = max_d * (1.0 + (2.0 * PI * rate * i as f32 / srf).sin()) + 2.0;
                    read(ch, i as f64 - d as f64, Interp::Cubic, 1.0)
                }).collect()
            })
        }
        Filter => {
            let co = biquad_coeffs(c(0), v[1].min(srf * 0.49), v[2], v[3], srf);
            let stages = c(4).max(1);
            buf.map_channels(|_, ch| {
                let mut o = ch.to_vec();
                for _ in 0..stages {
                    biquad(&mut o, co);
                }
                o
            })
        }
        Comb => {
            let d = (srf / v[0]).max(1.0);
            let (fb, mix) = (v[1], v[2]);
            buf.map_channels(|_, ch| {
                let mut y = vec![0.0f32; len];
                for i in 0..len {
                    let past = read(&y, i as f64 - d as f64, Interp::Linear, 1.0);
                    y[i] = ch[i] + fb * past;
                }
                let peak = y.iter().fold(0.0f32, |m, s| m.max(s.abs())).max(1e-9);
                let inpk = ch.iter().fold(0.0f32, |m, s| m.max(s.abs()));
                let k = (inpk / peak).min(1.0);
                ch.iter().zip(&y).map(|(x, w)| x * (1.0 - mix) + w * k * mix).collect()
            })
        }
        Compressor => compressor(buf, v),
        Limiter => limiter(buf, v),
        Gate => gate(buf, v),
        TransientShaper => {
            let fast_a = (-1.0 / (0.0005 * srf)).exp();
            let slow_a = (-1.0 / (v[2] / 1000.0 * srf)).exp();
            let mono = buf.mono();
            let (mut f, mut s) = (0.0f32, 0.0f32);
            let gains: Vec<f32> = mono.iter().map(|x| {
                let a = x.abs();
                f = if a > f { a } else { fast_a * f + (1.0 - fast_a) * a };
                s = slow_a * s + (1.0 - slow_a) * a;
                let diff = ((f - s) / (f + 1e-6)).clamp(0.0, 1.0);
                let sus = ((s - f) / (s + 1e-6)).clamp(0.0, 1.0);
                db(v[0] * diff) * db(v[1] * (1.0 - diff) * (0.5 + sus))
            }).collect();
            // smooth gain a bit
            let mut g = 1.0;
            let ga = (-1.0 / (0.0003 * srf)).exp();
            let gains: Vec<f32> = gains.iter().map(|x| { g = ga * g + (1.0 - ga) * x; g }).collect();
            buf.map_channels(|_, ch| ch.iter().zip(&gains).map(|(x, g)| x * g).collect())
        }
        Envelope => {
            let (a, h, d, s, r) = (ms(sr, v[0]), ms(sr, v[1]), ms(sr, v[2]), v[3], ms(sr, v[4]));
            let cv = c(5);
            let env: Vec<f32> = (0..len).map(|i| {
                let mut e = if i < a {
                    curve(cv, i as f32 / a.max(1) as f32)
                } else if i < a + h {
                    1.0
                } else if i < a + h + d {
                    let x = (i - a - h) as f32 / d.max(1) as f32;
                    s + (1.0 - s) * (1.0 - curve(if cv == 1 { 2 } else if cv == 2 { 1 } else { cv }, x))
                } else {
                    s
                };
                if r > 0 && i + r >= len {
                    e *= (len - i) as f32 / r as f32;
                }
                e
            }).collect();
            buf.map_channels(|_, ch| ch.iter().zip(&env).map(|(x, e)| x * e).collect())
        }
        Distortion => {
            let (ty, drive, outg, mix) = (c(0), db(v[1]), db(v[2]), v[3]);
            buf.map_channels(|_, ch| ch.iter().map(|&x| {
                let d = x * drive;
                let y = match ty {
                    0 => d.tanh(),
                    1 => d.clamp(-1.0, 1.0),
                    2 => {
                        let mut y = d;
                        for _ in 0..16 {
                            if y > 1.0 { y = 2.0 - y } else if y < -1.0 { y = -2.0 - y } else { break }
                        }
                        y
                    }
                    3 => if d > 0.0 { d.tanh() } else { (d * 0.4).tanh() * 1.3 + 0.0 },
                    4 => (d * PI * 0.5).sin(),
                    5 => d.abs().min(1.5),
                    6 => d.max(0.0).min(1.5),
                    _ => { let z = d.clamp(-1.0, 1.0); 1.5 * z - 0.5 * z * z * z }
                };
                x * (1.0 - mix) + y * outg * mix
            }).collect())
        }
        Bitcrusher => {
            let levels = 2f32.powf(v[0] - 1.0);
            let step = v[1].max(1.0) as f64;
            let dither = v[2] > 0.5;
            let mut rng = Rng(7);
            buf.map_channels(|_, ch| {
                let mut o = vec![0.0; len];
                let mut held = 0.0f32;
                let mut next = 0.0f64;
                for i in 0..len {
                    if i as f64 >= next {
                        let dn = if dither { rng.bi() * 0.5 / levels } else { 0.0 };
                        held = ((ch[i] + dn) * levels).round() / levels;
                        next += step;
                    }
                    o[i] = held;
                }
                o
            })
        }
        Chorus => {
            let (rate, depth, delay, voices, mix) = (v[0], v[1], v[2], c(3).max(1), v[4]);
            buf.map_channels(|ci, ch| {
                (0..len).map(|i| {
                    let mut wet = 0.0;
                    for k in 0..voices {
                        let ph = 2.0 * PI * (rate * i as f32 / srf + k as f32 / voices as f32 + ci as f32 * 0.25);
                        let d = (delay + depth * 0.5 * (1.0 + ph.sin())) * srf / 1000.0;
                        wet += read(ch, i as f64 - d as f64, Interp::Linear, 1.0);
                    }
                    ch[i] * (1.0 - mix) + wet / voices as f32 * mix
                }).collect()
            })
        }
        Flanger => {
            let (rate, depth, delay, fb, mix) = (v[0], v[1], v[2], v[3], v[4]);
            buf.map_channels(|ci, ch| {
                let mut line = vec![0.0f32; len];
                let mut o = vec![0.0f32; len];
                for i in 0..len {
                    let ph = 2.0 * PI * rate * i as f32 / srf + ci as f32 * 0.5;
                    let d = (delay + depth * 0.5 * (1.0 + ph.sin())) * srf / 1000.0;
                    let dl = read(&line, i as f64 - d as f64, Interp::Linear, 1.0);
                    line[i] = ch[i] + fb * dl;
                    o[i] = ch[i] * (1.0 - mix) + dl * mix;
                }
                o
            })
        }
        Phaser => {
            let (rate, stages, fmin, fmax, fb, mix) = (v[0], c(1).max(1), v[2], v[3], v[4], v[5]);
            buf.map_channels(|ci, ch| {
                let mut z = vec![0.0f32; stages];
                let mut last = 0.0f32;
                (0..len).map(|i| {
                    let lfo = 0.5 * (1.0 + (2.0 * PI * rate * i as f32 / srf + ci as f32 * 0.7).sin());
                    let f = fmin * (fmax / fmin).powf(lfo);
                    let tn = (PI * f / srf).tan();
                    let a = (tn - 1.0) / (tn + 1.0);
                    let mut x = ch[i] + fb * last;
                    for s in z.iter_mut() {
                        let y = a * x + *s;
                        *s = x - a * y;
                        x = y;
                    }
                    last = x;
                    ch[i] * (1.0 - mix) + x * mix
                }).collect()
            })
        }
        Tremolo => {
            let (rate, depth, shape) = (v[0], v[1], c(2));
            buf.map_channels(|_, ch| ch.iter().enumerate().map(|(i, x)| {
                let ph = (rate * i as f32 / srf).fract();
                let l = lfo(shape, ph);
                x * (1.0 - depth * (1.0 - l))
            }).collect())
        }
        AutoPan => {
            let b2 = buf.with_channels(2);
            let (rate, depth) = (v[0], v[1]);
            b2.map_channels(|ci, ch| ch.iter().enumerate().map(|(i, x)| {
                let p = (2.0 * PI * rate * i as f32 / srf).sin() * depth; // -1..1
                let ang = (p + 1.0) * PI / 4.0;
                x * if ci == 0 { ang.cos() } else { ang.sin() } * std::f32::consts::SQRT_2
            }).collect())
        }
        RingMod => {
            let (f, shape, mix) = (v[0], c(1), v[2]);
            buf.map_channels(|_, ch| ch.iter().enumerate().map(|(i, x)| {
                let ph = (f * i as f32 / srf).fract();
                let m = match shape { 1 => if ph < 0.5 { 1.0 } else { -1.0 }, 2 => 1.0 - 4.0 * (ph - 0.5).abs(), _ => (2.0 * PI * ph).sin() };
                x * (1.0 - mix) + x * m * mix
            }).collect())
        }
        FreqShift => {
            let (hz, mix) = (v[0] as f64, v[1]);
            if c(2) == 1 {
                if v[3].abs() < 1e-6 {
                    return buf.clone();
                }
                return buf.map_channels(|_, ch| resample_speed(ch, 2f64.powf(v[3] as f64 / 1200.0), Interp::Sinc));
            }
            buf.map_channels(|_, ch| {
                let w = freq_shift(ch, srf as f64, &|_| hz);
                ch.iter().zip(&w).map(|(a, b)| a * (1.0 - mix) + b * mix).collect()
            })
        }
        Delay => {
            let d = ms(sr, v[0]).max(1);
            let (fb, pp, damp, mix) = (v[1], v[2] > 0.5, v[3], v[4]);
            let tail = ms(sr, v[5]);
            let mut b = buf.with_channels(if pp { 2 } else { buf.num_channels() });
            b.resize(len + tail);
            let n = b.len();
            let a = (-2.0 * PI * damp / srf).exp();
            let nch = b.num_channels();
            let mut y = vec![vec![0.0f32; n]; nch];
            let mut lp = vec![0.0f32; nch];
            let past = |y: &Vec<Vec<f32>>, c: usize, i: usize| if i >= d { y[c][i - d] } else { 0.0 };
            for i in 0..n {
                if pp {
                    let input = (b.channels[0][i] + b.channels[1][i]) * 0.5;
                    let from_r = past(&y, 1, i);
                    lp[0] = a * lp[0] + (1.0 - a) * from_r;
                    y[0][i] = input + fb * lp[0];
                    y[1][i] = past(&y, 0, i);
                } else {
                    for ci in 0..nch {
                        let p = past(&y, ci, i);
                        lp[ci] = a * lp[ci] + (1.0 - a) * p;
                        y[ci][i] = b.channels[ci][i] + fb * lp[ci];
                    }
                }
            }
            let mut out = b.clone();
            for ci in 0..nch {
                for i in 0..n {
                    out.channels[ci][i] = b.channels[ci][i] * (1.0 - mix) + past(&y, ci, i) * mix;
                }
            }
            out
        }
        Reverb => {
            let tail = ms(sr, v[5]);
            let mut b = buf.with_channels(2);
            b.resize(len + tail);
            let wet = freeverb(&b, v[0], v[1], v[2], ms(sr, v[3]));
            let mix = v[4];
            AudioBuf::from_channels(
                (0..2).map(|ci| b.channels[ci].iter().zip(&wet.channels[ci]).map(|(d, w)| d * (1.0 - mix) + w * mix).collect()).collect(),
                sr,
            )
        }
        ReverseReverb => {
            let swell = ms(sr, v[2]);
            let mut rev = buf.with_channels(2).map_channels(|_, ch| ch.iter().rev().copied().collect());
            rev.resize(len + swell);
            let wet = freeverb(&rev, v[0], v[1], 1.0, 0);
            // reverse the wet back so it swells into the original
            let wet = wet.map_channels(|_, ch| ch.iter().rev().copied().collect());
            let mut dry = buf.with_channels(2);
            // pad dry at the start so it lines up with the swell
            dry = dry.map_channels(|_, ch| { let mut o = vec![0.0; swell]; o.extend_from_slice(ch); o });
            AudioBuf::from_channels(
                (0..2).map(|ci| dry.channels[ci].iter().zip(&wet.channels[ci]).map(|(d, w)| d + w * v[3]).collect()).collect(),
                sr,
            )
        }
        Stutter => {
            let sl = ms(sr, v[0]).max(16).min(len.max(16));
            let reps = c(1).max(1);
            let (decay, step, fade, rest) = (v[2], v[3], ms(sr, v[4]), v[5] > 0.5);
            let slice = buf.slice(0, sl);
            let mut out: Vec<Vec<f32>> = vec![Vec::new(); buf.num_channels()];
            for r in 0..reps {
                let g = db(decay * r as f32);
                let piece = if step != 0.0 {
                    let ratio = semitones_to_ratio((step * r as f32) as f64);
                    let mut p = slice.map_channels(|_, ch| resample_speed(ch, ratio, Interp::Cubic));
                    p.resize(sl);
                    p
                } else {
                    slice.clone()
                };
                for (ci, ch) in piece.channels.iter().enumerate() {
                    let n = ch.len();
                    for (i, s) in ch.iter().enumerate() {
                        let mut e = g;
                        if fade > 0 {
                            if i < fade { e *= i as f32 / fade as f32; }
                            if i + fade > n { e *= (n - i) as f32 / fade as f32; }
                        }
                        out[ci].push(s * e);
                    }
                }
            }
            if rest && len > sl {
                for (ci, ch) in buf.channels.iter().enumerate() {
                    out[ci].extend_from_slice(&ch[sl..]);
                }
            }
            AudioBuf::from_channels(out, sr)
        }
        MakeLoop => {
            let xf = ms(sr, v[0]).min(len / 2).max(1);
            let eqp = c(1) == 0;
            buf.map_channels(|_, ch| {
                let n = len - xf;
                let mut o = ch[..n].to_vec();
                for i in 0..xf {
                    let x = i as f32 / xf as f32;
                    let (gi, go) = if eqp { ((x * PI / 2.0).sin(), (x * PI / 2.0).cos()) } else { (x, 1.0 - x) };
                    o[i] = ch[i] * gi + ch[n + i] * go;
                }
                o
            })
        }
        Robotize => {
            let n = fft_size(v[1]);
            let hop = (srf / v[0]).round().max(1.0) as usize;
            buf.map_channels(|_, ch| stft_phase(ch, n, hop, |spec, _| {
                for c in spec.iter_mut() { *c = C32::new(c.norm(), 0.0); }
            }))
        }
        Whisperize => {
            let n = fft_size(v[0]);
            let mut rng = Rng(v[1] as u64 + 1);
            buf.map_channels(|_, ch| stft_phase(ch, n, n / 4, |spec, _| {
                for c in spec.iter_mut() { *c = C32::from_polar(c.norm(), rng.next_f32() * 2.0 * PI); }
            }))
        }
        Stack => shape::stack(buf, c(0), v[1], c(2) == 1, v[3] > 0.5, c(4), v[5], v[6]),
        Saturation => shape::saturate(buf, c(0), v[1], v[2], v[3], 2 << c(4).min(2)),
        NoiseBlur => shape::noise_blur(buf, &shape::BlurParams {
            colour: c(0),
            blend: v[1],
            tail_ms: v[2],
            tail_db: v[3],
            width: v[4],
            smoothness: v[5],
            tone_hz: v[6],
            seed: v[7] as u64,
            bands: Vec::new(),
            ir: None,
        }),
        ResonanceSuppressor => shape::suppress_resonances(buf, &shape::ResonanceParams {
            depth: v[0],
            sharpness: v[1],
            selectivity: v[2],
            attack_ms: v[3],
            release_ms: v[4],
            mix: v[5],
            delta: v[6] > 0.5,
            delta_gain_db: v[7],
            sensitivity: Vec::new(),
        }),
        HarmonicCleanup => crate::dsp::clean::Cleanup { cleanliness: v[0], low_cut: v[1], ..Default::default() }.apply(buf),
        HarmonicLimiter => crate::dsp::clean::Cleanup { limiter: true, limit_amount: v[0], offsets: v[1..].to_vec(), ..Default::default() }.apply(buf),
        Breathiness => buf.map_channels(|_, ch| crate::dsp::world::breathe(ch, buf.sample_rate, v[0] as f64, v[1] as f64)),
    }
}

fn lfo(shape: usize, ph: f32) -> f32 {
    match shape {
        1 => if ph < 0.5 { 1.0 } else { 0.0 },
        2 => 1.0 - 2.0 * (ph - 0.5).abs(),
        3 => 1.0 - ph,
        _ => 0.5 * (1.0 + (2.0 * PI * ph).sin()),
    }
}

/// Variable-speed playback where speed is a function of *output* sample index.
fn varispeed_out(buf: &AudioBuf, it: Interp, speed: impl Fn(usize) -> f64) -> AudioBuf {
    let len = buf.len() as f64;
    let mut positions = Vec::with_capacity(buf.len());
    let mut pos = 0.0f64;
    let mut o = 0usize;
    while pos < len && positions.len() < buf.len() * 64 {
        let s = speed(o);
        positions.push((pos, s));
        if s <= 0.0 && o > buf.len() {
            break;
        }
        pos += s;
        o += 1;
        if s <= 1e-6 {
            break;
        }
    }
    buf.map_channels(|_, ch| positions.iter().map(|(p, s)| read(ch, *p, it, *s)).collect())
}

fn stereo(buf: &AudioBuf, mode: usize, amt: f32) -> AudioBuf {
    let b = buf.with_channels(2);
    let (l, r) = (&b.channels[0], &b.channels[1]);
    let sr = buf.sample_rate;
    let pair = |f: &dyn Fn(f32, f32) -> (f32, f32)| {
        let (mut ol, mut or) = (Vec::with_capacity(l.len()), Vec::with_capacity(l.len()));
        for (a, b) in l.iter().zip(r) {
            let (x, y) = f(*a, *b);
            ol.push(x);
            or.push(y);
        }
        AudioBuf::from_channels(vec![ol, or], sr)
    };
    match mode {
        0 => pair(&|a, b| {
            let m = (a + b) * 0.5;
            let s = (a - b) * 0.5 * amt;
            (m + s, m - s)
        }),
        1 => buf.with_channels(1),
        2 => pair(&|a, b| (b, a)),
        3 => pair(&|a, _| (a, a)),
        4 => pair(&|_, b| (b, b)),
        5 => {
            let p = amt.clamp(-1.0, 1.0);
            let ang = (p + 1.0) * PI / 4.0;
            let (gl, gr) = (ang.cos() * std::f32::consts::SQRT_2, ang.sin() * std::f32::consts::SQRT_2);
            pair(&|a, b| (a * gl, b * gr))
        }
        _ => {
            let d = (amt.abs().max(0.05) * 20.0 / 1000.0 * sr as f32) as usize;
            let m = buf.mono();
            let mut rr = vec![0.0; m.len()];
            for i in d..m.len() {
                rr[i] = m[i - d];
            }
            AudioBuf::from_channels(vec![m, rr], sr)
        }
    }
}

type Coeffs = (f32, f32, f32, f32, f32);

/// RBJ cookbook biquad. Returns normalized (b0, b1, b2, a1, a2).
pub fn biquad_coeffs(ty: usize, f: f32, q: f32, gain_db: f32, sr: f32) -> Coeffs {
    let w0 = 2.0 * PI * f.max(1.0) / sr;
    let (sw, cw) = w0.sin_cos();
    let q = q.max(0.01);
    let alpha = sw / (2.0 * q);
    let a = 10f32.powf(gain_db / 40.0);
    let (b0, b1, b2, a0, a1, a2) = match ty {
        0 => ((1.0 - cw) / 2.0, 1.0 - cw, (1.0 - cw) / 2.0, 1.0 + alpha, -2.0 * cw, 1.0 - alpha),
        1 => ((1.0 + cw) / 2.0, -(1.0 + cw), (1.0 + cw) / 2.0, 1.0 + alpha, -2.0 * cw, 1.0 - alpha),
        2 => (alpha, 0.0, -alpha, 1.0 + alpha, -2.0 * cw, 1.0 - alpha),
        3 => (1.0, -2.0 * cw, 1.0, 1.0 + alpha, -2.0 * cw, 1.0 - alpha),
        4 => (1.0 + alpha * a, -2.0 * cw, 1.0 - alpha * a, 1.0 + alpha / a, -2.0 * cw, 1.0 - alpha / a),
        5 => {
            let s = 2.0 * a.sqrt() * alpha;
            (
                a * ((a + 1.0) - (a - 1.0) * cw + s),
                2.0 * a * ((a - 1.0) - (a + 1.0) * cw),
                a * ((a + 1.0) - (a - 1.0) * cw - s),
                (a + 1.0) + (a - 1.0) * cw + s,
                -2.0 * ((a - 1.0) + (a + 1.0) * cw),
                (a + 1.0) + (a - 1.0) * cw - s,
            )
        }
        6 => {
            let s = 2.0 * a.sqrt() * alpha;
            (
                a * ((a + 1.0) + (a - 1.0) * cw + s),
                -2.0 * a * ((a - 1.0) + (a + 1.0) * cw),
                a * ((a + 1.0) + (a - 1.0) * cw - s),
                (a + 1.0) - (a - 1.0) * cw + s,
                2.0 * ((a - 1.0) - (a + 1.0) * cw),
                (a + 1.0) - (a - 1.0) * cw - s,
            )
        }
        _ => (1.0 - alpha, -2.0 * cw, 1.0 + alpha, 1.0 + alpha, -2.0 * cw, 1.0 - alpha),
    };
    (b0 / a0, b1 / a0, b2 / a0, a1 / a0, a2 / a0)
}

pub fn biquad(x: &mut [f32], (b0, b1, b2, a1, a2): Coeffs) {
    let (mut x1, mut x2, mut y1, mut y2) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    for s in x.iter_mut() {
        let x0 = *s;
        let y = b0 * x0 + b1 * x1 + b2 * x2 - a1 * y1 - a2 * y2;
        x2 = x1;
        x1 = x0;
        y2 = y1;
        y1 = y;
        *s = y;
    }
}

fn coef(sr: f32, ms: f32) -> f32 {
    if ms <= 0.0 { 0.0 } else { (-1.0 / (ms / 1000.0 * sr)).exp() }
}

fn compressor(buf: &AudioBuf, v: &[f32]) -> AudioBuf {
    let gains = compressor_gains(buf, v);
    let makeup = db(v[5]);
    let mix = v.get(7).copied().unwrap_or(1.0).clamp(0.0, 1.0);
    buf.map_channels(|_, ch| ch.iter().zip(&gains).map(|(x, g)| x * (1.0 - mix) + x * g * makeup * mix).collect())
}

/// The compressor's gain per sample (without makeup), lookahead applied.
pub fn compressor_gains(buf: &AudioBuf, v: &[f32]) -> Vec<f32> {
    let sr = buf.sample_rate as f32;
    let (thr, ratio, att, rel, knee, makeup, rms) = (v[0], v[1], coef(sr, v[2]), coef(sr, v[3]), v[4], db(v[5]), v[6] > 0.5);
    let len = buf.len();
    let mut env = 0.0f32;
    let rms_a = coef(sr, 10.0);
    let mut ms_acc = 0.0f32;
    let mut gr_db = 0.0f32;
    let mut gains = vec![1.0f32; len];
    for i in 0..len {
        let lvl = buf.channels.iter().map(|c| c[i].abs()).fold(0.0, f32::max);
        let det = if rms {
            ms_acc = rms_a * ms_acc + (1.0 - rms_a) * lvl * lvl;
            ms_acc.sqrt()
        } else {
            lvl
        };
        env = det.max(1e-9);
        let x = 20.0 * env.log10();
        let over = x - thr;
        let target = if 2.0 * over < -knee {
            0.0
        } else if 2.0 * over.abs() <= knee && knee > 0.0 {
            (1.0 / ratio - 1.0) * (over + knee / 2.0).powi(2) / (2.0 * knee)
        } else {
            (1.0 / ratio - 1.0) * over
        };
        let a = if target < gr_db { att } else { rel };
        gr_db = a * gr_db + (1.0 - a) * target;
        gains[i] = db(gr_db);
    }
    let _ = (env, makeup);
    // lookahead: each sample takes the deepest reduction of the next `la` samples
    let la = (v.get(8).copied().unwrap_or(0.0).clamp(0.0, 20.0) / 1000.0 * sr) as usize;
    if la > 0 {
        let mut q: std::collections::VecDeque<usize> = std::collections::VecDeque::new();
        let mut out = vec![1.0f32; len];
        for j in (0..len).rev() {
            while q.back().is_some_and(|&b| gains[b] >= gains[j]) {
                q.pop_back();
            }
            q.push_back(j);
            while q.front().is_some_and(|&f| f > j + la) {
                q.pop_front();
            }
            out[j] = gains[*q.front().unwrap()];
        }
        return out;
    }
    gains
}

fn limiter(buf: &AudioBuf, v: &[f32]) -> AudioBuf {
    let sr = buf.sample_rate as f32;
    let (ceil, ing) = (db(v[0]), db(v[1]));
    let la = ((v[2] / 1000.0) * sr).max(1.0) as usize;
    let rel = coef(sr, v[3]);
    let len = buf.len();
    let need: Vec<f32> = (0..len)
        .map(|i| {
            let p = buf.channels.iter().map(|c| (c[i] * ing).abs()).fold(0.0, f32::max);
            if p > ceil { ceil / p } else { 1.0 }
        })
        .collect();
    // forward-looking min over [i, i+la]
    let mut minf = vec![1.0f32; len];
    let mut dq: std::collections::VecDeque<usize> = Default::default();
    for j in (0..len).rev() {
        while let Some(&b) = dq.back() {
            if need[b] >= need[j] { dq.pop_back(); } else { break; }
        }
        dq.push_back(j);
        while let Some(&f) = dq.front() {
            if f > j + la { dq.pop_front(); } else { break; }
        }
        minf[j] = need[*dq.front().unwrap()];
    }
    // release smoothing (upward only), then box average to round the attack
    let mut g = 1.0f32;
    let mut sm = vec![1.0f32; len];
    for i in 0..len {
        g = if minf[i] < g { minf[i] } else { rel * g + (1.0 - rel) * minf[i] };
        sm[i] = g;
    }
    let mut acc = 0.0f32;
    let mut avg = vec![1.0f32; len];
    for i in 0..len {
        acc += sm[i];
        if i >= la { acc -= sm[i - la]; }
        avg[i] = (acc / (i + 1).min(la) as f32).min(sm[i].max(minf[i]));
    }
    buf.map_channels(|_, ch| ch.iter().zip(&avg).map(|(x, g)| (x * ing * g).clamp(-ceil, ceil)).collect())
}

fn gate(buf: &AudioBuf, v: &[f32]) -> AudioBuf {
    let sr = buf.sample_rate as f32;
    let (thr, att, hold, rel, range) = (db(v[0]), coef(sr, v[1]), ms(buf.sample_rate, v[2]), coef(sr, v[3]), db(v[4]));
    let len = buf.len();
    let mut g = range;
    let mut held = 0usize;
    let gains: Vec<f32> = (0..len).map(|i| {
        let lvl = buf.channels.iter().map(|c| c[i].abs()).fold(0.0, f32::max);
        let open = if lvl > thr { held = hold; true } else if held > 0 { held -= 1; true } else { false };
        let target = if open { 1.0 } else { range };
        let a = if target > g { att } else { rel };
        g = a * g + (1.0 - a) * target;
        g
    }).collect();
    buf.map_channels(|_, ch| ch.iter().zip(&gains).map(|(x, g)| x * g).collect())
}

/// Freeverb (Jezar) on a stereo buffer; returns the 100% wet signal.
fn freeverb(b: &AudioBuf, room: f32, damp: f32, width: f32, predelay: usize) -> AudioBuf {
    const COMBS: [usize; 8] = [1116, 1188, 1277, 1356, 1422, 1491, 1557, 1617];
    const APS: [usize; 4] = [556, 441, 341, 225];
    const SPREAD: usize = 23;
    let scale = b.sample_rate as f32 / 44100.0;
    let fb = room * 0.28 + 0.7;
    let damp = damp * 0.4;
    let len = b.len();
    let mut outs = vec![vec![0.0f32; len]; 2];
    let input: Vec<f32> = (0..len).map(|i| {
        let j = i as isize - predelay as isize;
        if j < 0 { 0.0 } else { (b.channels[0][j as usize] + b.channels[1][j as usize]) * 0.015 }
    }).collect();
    for ch in 0..2 {
        let sp = if ch == 1 { SPREAD } else { 0 };
        let mut combs: Vec<(Vec<f32>, usize, f32)> =
            COMBS.iter().map(|&d| (vec![0.0; ((d + sp) as f32 * scale) as usize + 1], 0, 0.0)).collect();
        let mut aps: Vec<(Vec<f32>, usize)> = APS.iter().map(|&d| (vec![0.0; ((d + sp) as f32 * scale) as usize + 1], 0)).collect();
        for i in 0..len {
            let x = input[i];
            let mut s = 0.0;
            for (buf, idx, store) in combs.iter_mut() {
                let y = buf[*idx];
                *store = y * (1.0 - damp) + *store * damp;
                buf[*idx] = x + *store * fb;
                *idx = (*idx + 1) % buf.len();
                s += y;
            }
            for (buf, idx) in aps.iter_mut() {
                let bo = buf[*idx];
                let y = -s + bo;
                buf[*idx] = s + bo * 0.5;
                *idx = (*idx + 1) % buf.len();
                s = y;
            }
            outs[ch][i] = s * 3.0;
        }
    }
    let w1 = width / 2.0 + 0.5;
    let w2 = (1.0 - width) / 2.0;
    let (l, r) = (&outs[0], &outs[1]);
    let ol: Vec<f32> = l.iter().zip(r).map(|(a, b)| a * w1 + b * w2).collect();
    let or: Vec<f32> = l.iter().zip(r).map(|(a, b)| b * w1 + a * w2).collect();
    AudioBuf::from_channels(vec![ol, or], b.sample_rate)
}

/// Generic STFT -> modify -> ISTFT helper.
fn stft_phase(x: &[f32], n: usize, hop: usize, mut f: impl FnMut(&mut [C32], usize)) -> Vec<f32> {
    let win = hann(n);
    let mut fft = Fft::new(n);
    let mut spec = vec![C32::new(0.0, 0.0); fft.bins()];
    let mut frame = vec![0.0f32; n];
    let mut ifr = vec![0.0f32; n];
    let len = x.len();
    let mut out = vec![0.0f32; len + n];
    let mut norm = vec![0.0f32; len + n];
    let mut start: isize = -(n as isize / 2);
    let mut k = 0;
    while start < len as isize {
        for i in 0..n {
            let j = start + i as isize;
            frame[i] = if j >= 0 && (j as usize) < len { x[j as usize] * win[i] } else { 0.0 };
        }
        fft.forward(&frame, &mut spec);
        f(&mut spec, k);
        fft.inverse(&mut spec, &mut ifr);
        for i in 0..n {
            let j = start + i as isize;
            if j >= 0 && (j as usize) < out.len() {
                out[j as usize] += ifr[i] * win[i];
                norm[j as usize] += win[i] * win[i];
            }
        }
        start += hop as isize;
        k += 1;
    }
    let maxn = norm.iter().cloned().fold(0.0f32, f32::max);
    for (s, w) in out.iter_mut().zip(&norm) {
        *s /= w.max(maxn * 0.1).max(1e-6);
    }
    out.truncate(len);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn every_effect_runs() {
        let x: Vec<f32> = (0..22050).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
        let b = AudioBuf::from_channels(vec![x.clone(), x], 44100);
        for t in EffectType::ALL {
            let o = t.process(&t.defaults(), &b);
            assert!(!o.is_empty(), "{:?} empty", t);
            assert!(o.channels.iter().flatten().all(|s| s.is_finite()), "{:?} produced NaN", t);
            assert!(o.peak() < 20.0, "{:?} peak {}", t, o.peak());
        }
    }
}
