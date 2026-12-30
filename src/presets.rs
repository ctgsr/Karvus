//! Presets: settings of a built-in device, chains of audio effects and of video effects. Factory presets
//! are built in; the user's own are JSON files in `~/.local/share/karvus/presets/`
//! (`<device id>/<name>.json`, `audio/<name>.json` and `video/<name>.json`). Device presets store parameters
//! by name, like project files, so they survive new parameters.

mod fx;

use crate::daw::sampler::SamplerSettings;
use crate::daw::FxCopy;
use crate::plugins::builtin::Shared;
use crate::video::fx::{VideoFx, VideoFxType};
use anyhow::{anyhow, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

pub fn dir() -> PathBuf {
    crate::daw::file::data_dir().join("presets")
}

/// A safe file name for a preset name.
fn file_name(name: &str) -> Result<String> {
    let clean: String = name.trim().chars().map(|c| if c.is_alphanumeric() || " -_.()+&'".contains(c) { c } else { '_' }).take(80).collect();
    let clean = clean.trim_start_matches('.').trim().to_string();
    if clean.is_empty() {
        return Err(anyhow!("give the preset a name"));
    }
    Ok(format!("{clean}.json"))
}

// ---------------------------------------------------------------------- devices

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DevicePreset {
    pub device: String,
    pub name: String,
    /// Parameters by name; any not listed take their default.
    pub params: Vec<(String, f32)>,
    #[serde(skip)]
    pub user: bool,
}

fn fp(device: &str, name: &str, params: &[(&str, f32)]) -> DevicePreset {
    DevicePreset { device: device.into(), name: name.into(), params: params.iter().map(|(n, v)| (n.to_string(), *v)).collect(), user: false }
}

/// The built-in presets of a device.
pub fn factory_devices(device: &str) -> Vec<DevicePreset> {
    match device {
        "karvus.ott" => vec![
            fp(device, "Half", &[("Depth", 50.0)]),
            fp(device, "Gentle glue", &[("Depth", 25.0), ("Time", 200.0)]),
            fp(device, "Bright lead", &[("Depth", 70.0), ("High gain", 3.0), ("Low gain", -3.0)]),
            fp(device, "Only up", &[("Downward", 0.0), ("Depth", 60.0)]),
            fp(device, "Fast and nasty", &[("Time", 20.0)]),
        ],
        "karvus.autotune" => vec![
            fp(device, "Hard tune", &[("Scale", 2.0), ("Speed", 0.0)]),
            fp(device, "Pop vocal", &[("Scale", 1.0), ("Speed", 25.0), ("Humanize", 30.0)]),
            fp(device, "Gentle fix", &[("Speed", 120.0), ("Humanize", 60.0), ("Keep vibrato", 100.0)]),
            fp(device, "Sing the notes", &[("Follow", 1.0), ("Speed", 5.0)]),
            fp(device, "Robot giant", &[("Scale", 11.0), ("Speed", 0.0), ("Transpose", -12.0), ("Formant", -4.0)]),
            fp(device, "Chipmunk choir girl", &[("Scale", 1.0), ("Speed", 10.0), ("Transpose", 12.0), ("Formant", 5.0)]),
        ],
        "karvus.harmonizer" => vec![
            fp(device, "Thirds and fifths", &[("Voice 1 interval", 2.0), ("Voice 2 interval", 4.0)]),
            fp(device, "Low choir", &[("Voice 1 interval", -3.0), ("Voice 2 interval", -7.0), ("Voice 2 formant", -2.0), ("Voice 3 interval", 2.0), ("Voice 3 level", -8.0), ("Loosen", 50.0)]),
            fp(device, "Four part", &[("Voice 1 interval", 2.0), ("Voice 2 interval", 4.0), ("Voice 3 interval", -3.0), ("Voice 3 level", -5.0), ("Voice 4 interval", -7.0), ("Voice 4 level", -5.0), ("Voice 4 formant", -2.0)]),
            fp(device, "Play the chord", &[("Follow", 2.0), ("Voice 1 level", 0.0), ("Voice 2 level", 0.0), ("Voice 3 level", 0.0), ("Voice 4 level", 0.0), ("Lead", -48.0)]),
            fp(device, "Octaves apart", &[("Follow", 0.0), ("Voice 1 interval", 12.0), ("Voice 2 interval", -12.0)]),
        ],
        "karvus.crack" => vec![
            fp(device, "Teenager", &[("Chance", 45.0), ("Rate", 2.0)]),
            fp(device, "Yodel", &[("When", 2.0), ("Chance", 100.0), ("Length", 140.0), ("Glide", 4.0)]),
            fp(device, "Breaks when shouting", &[("When", 1.0), ("Chance", 90.0), ("Threshold", -14.0)]),
            fp(device, "Squeaky toy", &[("Chance", 100.0), ("Rate", 8.0), ("Length", 50.0), ("Whole throat", 1.0)]),
        ],
        "karvus.octaver" => vec![
            fp(device, "Deep double", &[("One down", -3.0)]),
            fp(device, "Two floors down", &[("One down", -4.0), ("Two down", -2.0), ("Tone", 2500.0)]),
            fp(device, "Organ stack", &[("Mode", 1.0), ("One down", -6.0), ("One up", -8.0)]),
            fp(device, "Fuzzy bass pedal", &[("Mode", 2.0), ("One down", 0.0), ("Two down", -8.0), ("Tone", 1200.0)]),
        ],
        "karvus.unison" => vec![
            fp(device, "Wide and gentle", &[("Copies", 4.0), ("Detune", 9.0), ("Blend", 50.0)]),
            fp(device, "Seven saws", &[("Copies", 7.0), ("Detune", 28.0), ("Blend", 85.0), ("Spread", 100.0)]),
            fp(device, "Crowd", &[("Copies", 8.0), ("Detune", 45.0), ("Blend", 100.0), ("Loosen", 30.0)]),
            fp(device, "Octave shine", &[("Copies", 5.0), ("Octaves", 1.0), ("Detune", 12.0)]),
        ],
        "karvus.doubler" => vec![
            fp(device, "Lead vocal", &[]),
            fp(device, "Tight", &[("Delay", 9.0), ("Detune", 6.0), ("Drift", 20.0)]),
            fp(device, "Sloppy takes", &[("Delay", 32.0), ("Detune", 14.0), ("Drift", 100.0), ("Takes", -2.0)]),
        ],
        "karvus.cleanshift" => vec![
            fp(device, "Fourth down", &[("Semitones", -5.0)]),
            fp(device, "Octave up, same throat", &[("Semitones", 12.0), ("Keep formants", 1.0)]),
            fp(device, "Deeper voice, same note", &[("Keep formants", 1.0), ("Formant", -4.0)]),
            fp(device, "Smaller voice, same note", &[("Keep formants", 1.0), ("Formant", 4.0)]),
        ],
        "karvus.deesser" => vec![
            fp(device, "Gentle", &[("Range", 5.0), ("Sensitivity", 45.0)]),
            fp(device, "Harsh recording", &[("Range", 16.0), ("Sensitivity", 62.0), ("Frequency", 4500.0)]),
            fp(device, "Quick (sharpness)", &[("Finds", 1.0), ("Sensitivity", 70.0), ("Range", 12.0)]),
        ],
        "karvus.leveler" => vec![
            fp(device, "Even speech", &[]),
            fp(device, "Slow ride", &[("Speed", 1.5), ("Most up", 6.0), ("Most down", 6.0)]),
            fp(device, "Flat as a board", &[("Speed", 0.12), ("Most up", 20.0), ("Most down", 20.0)]),
        ],
        "karvus.denoiser" => vec![
            fp(device, "Light hiss", &[("Amount", 8.0), ("Sensitivity", 1.0)]),
            fp(device, "Noisy room", &[("Amount", 20.0), ("Sensitivity", 5.0), ("Smoothing", 70.0)]),
            fp(device, "Watery on purpose", &[("Amount", 40.0), ("Sensitivity", 12.0), ("Smoothing", 0.0)]),
        ],
        "karvus.whisper" => vec![
            fp(device, "Whisper", &[]),
            fp(device, "Hoarse", &[("Amount", 45.0)]),
            fp(device, "Ghost", &[("Formant", -5.0), ("Air", 8.0), ("Clarity", 80.0)]),
            fp(device, "Tiny whisper", &[("Formant", 6.0), ("Clarity", 70.0)]),
        ],
        "karvus.vowel" => vec![
            fp(device, "Slow A to U", &[("Vowel", 2.0), ("LFO depth", 4.0), ("LFO rate", 0.3)]),
            fp(device, "Wah on the beat", &[("Vowel", 2.5), ("LFO depth", 3.0), ("LFO sync", 3.0), ("LFO shape", 3.0)]),
            fp(device, "Says it when loud", &[("Vowel", 4.0), ("Follow level", -4.0), ("Sharpness", 70.0)]),
            fp(device, "Giant O", &[("Vowel", 3.0), ("Size", 7.0), ("Sharpness", 65.0)]),
        ],
        "karvus.resonator" => vec![
            fp(device, "Minor strings", &[]),
            fp(device, "Drums to harp", &[("Note", 60.0), ("Chord", 7.0), ("Decay", 2.5), ("Mix", 60.0), ("Brightness", 75.0), ("Output", -3.0)]),
            fp(device, "Bells", &[("Note", 72.0), ("Chord", 13.0), ("Stiffness", 60.0), ("Decay", 4.0), ("Brightness", 90.0)]),
            fp(device, "Played by the notes", &[("Chord", 14.0), ("Mix", 100.0), ("Decay", 1.0), ("Output", -5.0)]),
            fp(device, "Low drone", &[("Note", 36.0), ("Chord", 2.0), ("Decay", 12.0), ("Brightness", 30.0), ("Mix", 35.0)]),
        ],
        "karvus.telephone" => vec![
            fp(device, "Old phone", &[]),
            fp(device, "Bad mobile line", &[("Kind", 1.0), ("Break-up", 55.0)]),
            fp(device, "Over and out", &[("Kind", 2.0), ("Drive", 18.0), ("Noise", 40.0), ("Break-up", 15.0)]),
            fp(device, "Train station", &[("Kind", 4.0), ("Drive", 16.0)]),
            fp(device, "Doorbell", &[("Kind", 5.0), ("Noise", 35.0)]),
            fp(device, "Neighbours", &[("Kind", 7.0), ("Mono", 0.0), ("Drive", 0.0), ("Noise", 0.0)]),
        ],
        "karvus.amp" => vec![
            fp(device, "Clean sparkle", &[("Amp", 0.0), ("Gain", 4.0), ("Treble", 6.5), ("Cabinet", 2.0), ("Off centre", 15.0)]),
            fp(device, "Warm breakup", &[("Amp", 1.0), ("Gain", 6.0), ("Cabinet", 1.0), ("Sag", 60.0)]),
            fp(device, "Classic rock", &[("Amp", 2.0), ("Gain", 6.0), ("Middle", 7.0), ("Presence", 6.0), ("Cabinet", 3.0)]),
            fp(device, "Singing lead", &[("Amp", 3.0), ("Gain", 7.0), ("Middle", 7.5), ("Sag", 50.0), ("Cabinet", 3.0), ("Distance", 30.0)]),
            fp(device, "Modern metal", &[("Amp", 4.0), ("Gain", 6.5), ("Bass", 6.0), ("Middle", 3.5), ("Treble", 6.0), ("Sag", 10.0), ("Gate", -50.0), ("Cabinet", 4.0)]),
            fp(device, "Bass grit", &[("Amp", 5.0), ("Gain", 6.5), ("Cabinet", 6.0)]),
            fp(device, "Small radio", &[("Amp", 2.0), ("Gain", 5.0), ("Cabinet", 7.0)]),
        ],
        "karvus.compressor" => vec![
            fp(device, "Gentle glue", &[("Threshold", -14.0), ("Ratio", 2.0), ("Knee", 8.0), ("Attack", 30.0), ("Release", 200.0), ("Auto makeup", 1.0), ("Detector", 1.0)]),
            fp(device, "Vocal", &[("Threshold", -22.0), ("Ratio", 4.0), ("Knee", 6.0), ("Attack", 5.0), ("Release", 80.0), ("Auto makeup", 1.0)]),
            fp(device, "Drum smash", &[("Threshold", -30.0), ("Ratio", 12.0), ("Knee", 2.0), ("Attack", 1.0), ("Release", 60.0), ("Auto makeup", 1.0), ("Mix", 50.0)]),
            fp(device, "Sidechain pump (route a kick)", &[("Threshold", -32.0), ("Ratio", 20.0), ("Knee", 0.0), ("Attack", 0.5), ("Release", 180.0)]),
        ],
        "karvus.pcm" => vec![
            fp(device, "Early drum machine (8-bit µ-law, 25 kHz)", &[("Coding", 1.0), ("Bits", 8.0), ("Rate", 25000.0), ("Anti-alias", 0.0), ("Output filter", 1.0), ("DAC error", 20.0)]),
            fp(device, "12-bit drum sampler (26 kHz, raw)", &[("Coding", 0.0), ("Bits", 12.0), ("Rate", 26040.0), ("Anti-alias", 0.0), ("Output filter", 0.0), ("DAC error", 10.0)]),
            fp(device, "12-bit beat sampler (40 kHz)", &[("Coding", 0.0), ("Bits", 12.0), ("Rate", 40000.0), ("Anti-alias", 1.0), ("Output filter", 1.0), ("DAC error", 5.0)]),
            fp(device, "6-bit drum chip", &[("Coding", 0.0), ("Bits", 6.0), ("Rate", 25000.0), ("Anti-alias", 0.0), ("Output filter", 1.0), ("DAC error", 30.0)]),
            fp(device, "8-bit wave synth (32 kHz)", &[("Coding", 0.0), ("Bits", 8.0), ("Rate", 32000.0), ("Anti-alias", 1.0), ("Output filter", 2.0), ("DAC error", 10.0)]),
            fp(device, "Home keyboard ROM (8-bit, 16 kHz)", &[("Coding", 0.0), ("Bits", 8.0), ("Rate", 16000.0), ("Anti-alias", 0.0), ("Output filter", 2.0), ("Tone", 70.0), ("Noise floor", -60.0), ("DAC error", 25.0)]),
            fp(device, "4-bit ADPCM game sound", &[("Coding", 3.0), ("Rate", 16000.0), ("Anti-alias", 1.0), ("Output filter", 1.0)]),
            fp(device, "1-bit delta speech chip", &[("Coding", 4.0), ("Rate", 32000.0), ("Anti-alias", 1.0), ("Output filter", 2.0), ("Tone", 40.0)]),
            fp(device, "Telephone (A-law, 8 kHz)", &[("Coding", 2.0), ("Bits", 8.0), ("Rate", 8000.0), ("Anti-alias", 1.0), ("Output filter", 2.0), ("DAC error", 0.0)]),
            fp(device, "Worn tape-era sampler (drift)", &[("Coding", 0.0), ("Bits", 12.0), ("Rate", 31250.0), ("Drift", 60.0), ("Noise floor", -70.0), ("Output filter", 1.0), ("Tone", 80.0)]),
        ],
        "karvus.waverom" => vec![
            fp(device, "Digital brass", &[("Wave 1", 11.0), ("Wave 2", 2.0), ("Osc 2 detune", 9.0), ("Cutoff", 1500.0), ("Filter env", 55.0), ("Env 2 decay", 0.4), ("Attack", 30.0)]),
            fp(device, "Vox scan pad", &[("Wave 1", 13.0), ("Wave 2", 14.0), ("Scan LFO", 3.0), ("LFO rate", 0.3), ("Attack", 600.0), ("Release", 1.5), ("Cutoff", 5000.0), ("Filter env", 0.0)]),
            fp(device, "Stepped wave sweep", &[("Wave 1", 20.0), ("Wave 2", 21.0), ("Scan env", 10.0), ("Scan mode", 1.0), ("Env 2 decay", 1.5), ("Cutoff", 9000.0), ("Filter env", 0.0)]),
            fp(device, "Crunchy bell", &[("Wave 1", 9.0), ("Wave 2", 18.0), ("Osc 2 pitch", 12.0), ("Osc mix", 35.0), ("Decay", 2.5), ("Sustain", 0.0), ("Release", 1.5), ("Cutoff", 12000.0), ("DAC rate", 22050.0)]),
            fp(device, "8-bit organ", &[("Wave 1", 6.0), ("Wave 2", 7.0), ("Osc 2 pitch", 12.0), ("Sustain", 100.0), ("Release", 0.05), ("Cutoff", 20000.0), ("Filter env", 0.0)]),
            fp(device, "Digital bass", &[("Wave 1", 25.0), ("Wave 2", 26.0), ("Osc 2 pitch", -12.0), ("Osc 2 detune", 0.0), ("Cutoff", 600.0), ("Resonance", 40.0), ("Filter env", 60.0), ("Env 2 decay", 0.25), ("Env 2 sustain", 0.0), ("Spread", 0.0)]),
            fp(device, "Lo-fi choir", &[("Wave 1", 16.0), ("Wave 2", 13.0), ("Osc 2 detune", 12.0), ("Attack", 400.0), ("Release", 1.2), ("Vibrato", 12.0), ("DAC rate", 16000.0), ("Table read", 0.0)]),
        ],
        "karvus.modal" => vec![
            fp(device, "Marimba", &[("Material", 0.0), ("Decay", 1.0), ("Hardness", 45.0), ("Position", 22.0), ("Noise", 5.0)]),
            fp(device, "Vibraphone", &[("Material", 2.0), ("Decay", 4.0), ("Damping", 20.0), ("Hardness", 40.0), ("Release damp", 70.0)]),
            fp(device, "Glass", &[("Material", 3.0), ("Decay", 3.0), ("Brightness", 75.0), ("Hardness", 85.0), ("Damping", 15.0)]),
            fp(device, "Church bell", &[("Material", 4.0), ("Decay", 8.0), ("Damping", 10.0), ("Brightness", 70.0), ("Hardness", 80.0), ("Release damp", 0.0)]),
            fp(device, "Tom", &[("Material", 5.0), ("Decay", 0.5), ("Damping", 70.0), ("Noise", 35.0), ("Noise decay", 40.0), ("Hardness", 50.0), ("Inharmonic", 10.0)]),
            fp(device, "Metal plate hit", &[("Material", 6.0), ("Decay", 2.5), ("Damping", 25.0), ("Brightness", 80.0), ("Noise", 25.0), ("Inharmonic", 40.0)]),
            fp(device, "Plucked string", &[("Material", 7.0), ("Decay", 2.0), ("Damping", 35.0), ("Position", 12.0), ("Hardness", 75.0)]),
            fp(device, "Pipe knock", &[("Material", 8.0), ("Decay", 0.6), ("Damping", 50.0), ("Noise", 20.0), ("Tone", 2500.0)]),
        ],
        "karvus.gate" => vec![
            fp(device, "Tight drums", &[("Threshold", -30.0), ("Hold", 20.0), ("Release", 60.0)]),
            fp(device, "Keyed chop (route a rhythm)", &[("Threshold", -24.0), ("Attack", 0.2), ("Hold", 0.0), ("Release", 30.0)]),
        ],
        "karvus.reverb" => vec![
            fp(device, "Small room", &[("Decay", 0.6), ("Size", 0.6), ("Pre-delay", 5.0), ("Damping", 7000.0), ("Mix", 20.0)]),
            fp(device, "Hall", &[("Decay", 3.5), ("Size", 1.6), ("Pre-delay", 30.0), ("Mix", 30.0)]),
            fp(device, "Huge shimmerless wash", &[("Decay", 12.0), ("Size", 2.0), ("Pre-delay", 60.0), ("Mod depth", 60.0), ("Mix", 45.0)]),
            fp(device, "Ducked vocal", &[("Decay", 2.2), ("Pre-delay", 40.0), ("Ducking", 70.0), ("Mix", 30.0)]),
        ],
        "karvus.delay" => vec![
            fp(device, "Slapback", &[("Sync", 0.0), ("Time", 110.0), ("Feedback", 10.0), ("Mix", 25.0)]),
            fp(device, "Ping-pong eighths", &[("Mode", 1.0), ("Feedback", 45.0), ("Mix", 30.0)]),
            fp(device, "Tape echo", &[("Tape", 1.0), ("Feedback", 55.0), ("High cut", 4000.0), ("Wow depth", 35.0), ("Mix", 30.0)]),
        ],
        "karvus.filter" => vec![
            fp(device, "Wobble", &[("Type", 0.0), ("Cutoff", 400.0), ("Resonance", 0.6), ("Modulation", 1.0), ("Mod amount", 3.0)]),
            fp(device, "Envelope funk", &[("Type", 2.0), ("Cutoff", 500.0), ("Resonance", 0.7), ("Modulation", 2.0), ("Mod amount", 3.5)]),
        ],
        "karvus.crush" => vec![
            fp(device, "8-bit console", &[("Bits", 8.0), ("Rate", 16000.0)]),
            fp(device, "Telephone of doom", &[("Bits", 4.0), ("Rate", 4000.0), ("Jitter", 30.0), ("Drive", 6.0)]),
        ],
        "karvus.ferro" => crate::plugins::builtin::fl::dx10::presets().iter().map(|(n, v)| fp(device, n, v)).collect(),
        _ => fx::FX.iter().filter(|(d, _)| *d == device).flat_map(|(_, all)| all.iter().map(|(name, set)| fp(device, name, set))).collect(),
    }
}

fn device_dir(device: &str) -> PathBuf {
    dir().join(device.replace(['/', '\\'], "_"))
}

/// Factory presets, then the user's (by name).
pub fn device_presets(device: &str) -> Vec<DevicePreset> {
    let mut v = factory_devices(device);
    let mut user: Vec<DevicePreset> = std::fs::read_dir(device_dir(device))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|t| serde_json::from_str::<DevicePreset>(&t).ok())
        .filter(|p| p.device == device)
        .map(|p| DevicePreset { user: true, ..p })
        .collect();
    user.sort_by_key(|p| p.name.to_lowercase());
    v.extend(user);
    v
}

/// Set a device to a preset (parameters not in it go to their defaults).
pub fn apply_device(sh: &Shared, p: &DevicePreset) {
    for (i, d) in sh.desc.params.iter().enumerate() {
        let v = p.params.iter().find(|(n, _)| n == d.name).map(|x| x.1).unwrap_or(d.default);
        sh.set(i, v);
    }
}

/// Save the device's current settings as a user preset (replacing one of the same name).
pub fn save_device(sh: &Shared, name: &str) -> Result<()> {
    let d = device_dir(sh.desc.id);
    std::fs::create_dir_all(&d)?;
    let p = DevicePreset { device: sh.desc.id.into(), name: name.trim().into(), params: sh.desc.params.iter().enumerate().map(|(i, d)| (d.name.to_string(), sh.get(i))).collect(), user: true };
    std::fs::write(d.join(file_name(name)?), serde_json::to_string_pretty(&p)?)?;
    Ok(())
}

pub fn delete_device(device: &str, name: &str) -> Result<()> {
    std::fs::remove_file(device_dir(device).join(file_name(name)?))?;
    Ok(())
}

// ---------------------------------------------------------------------- samplers

/// How a sampler plays, without what belongs to its sample.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SamplerPreset {
    pub name: String,
    /// Settings by name; any not listed take their default.
    pub settings: serde_json::Value,
    #[serde(skip)]
    pub user: bool,
}

/// Settings that belong to the sample: presets leave them as they are.
const OF_THE_SAMPLE: [&str; 13] = ["root", "transpose", "fine_cents", "start", "end", "reverse", "loop_start", "loop_end", "syllables", "channels", "fade_in", "fade_out", "volume_db"];

/// `patch` put into `v`, objects field by field.
pub fn merge(v: &mut serde_json::Value, patch: &serde_json::Value) {
    match (v, patch) {
        (serde_json::Value::Object(a), serde_json::Value::Object(b)) => {
            for (k, x) in b {
                merge(a.entry(k.clone()).or_insert(serde_json::Value::Null), x);
            }
        }
        (v, x) => *v = x.clone(),
    }
}

pub fn factory_samplers() -> Vec<SamplerPreset> {
    use serde_json::json;
    let p = |name: &str, settings: serde_json::Value| SamplerPreset { name: name.into(), settings, user: false };
    let rb = json!({ "algo": "RubberBand" });
    vec![
        p("Plain sample", json!({})),
        p("Fit every note", json!({ "pitch": rb, "stretch": { "mode": "Note" } })),
        p("YTPMV lead (flat, legato glide)", json!({ "pitch": rb, "flatten": true, "mono": true, "legato": true, "glide_mode": "Overlap", "glide_shape": "EvenTime", "glide_ms": 70.0 })),
        p("Voice: clear words", json!({ "pitch": { "algo": "VoiceClear" }, "stretch": { "mode": "Note", "engine": { "algo": "VoiceSpeech" } } })),
        p("Voice: smooth singer", json!({ "pitch": { "algo": "VoiceWorld" }, "stretch": { "mode": "Note", "engine": { "algo": "VoiceWorld" } }, "vibrato": { "on": true, "depth_cents": 25.0, "rate_hz": 5.5, "delay_ms": 350.0 } })),
        p("Live voice: slides", json!({ "pitch": { "algo": "LiveGrains" }, "glide_mode": "Overlap", "glide_shape": "EvenTime", "glide_ms": 90.0 })),
        p("Live voice: robot choir", json!({ "pitch": { "algo": "LiveFilter" }, "unison": { "voices": 4, "detune_cents": 18.0, "width": 0.9 }, "warp": { "ring": 0.25, "ring_ratio": 2.0 } })),
        p("Oscillator (the sample as a wave)", json!({ "osc": { "on": true }, "keytrack": false, "attack_ms": 2.0, "release_ms": 15.0 })),
        p("Bell (note FM)", json!({ "warp": { "fm": 3.0, "fm_ratio": 3.5, "fm_decay_ms": 700.0 }, "release_ms": 400.0 })),
        p("Sync lead (falling sweep)", json!({ "mono": true, "legato": true, "warp": { "wave": "Sync", "wave_amount": 0.7, "wave_decay_ms": 900.0 } })),
        p("Reversing sync growl", json!({ "warp": { "wave": "Reverse", "wave_amount": 0.45 }, "drive": 0.25 })),
        p("Power chords (note distortion)", json!({ "warp": { "drive": 0.65, "shape": "Clip" } })),
        p("Voice: whisper", json!({ "pitch": { "algo": "VoiceWorld", "breath": 3.0 } })),
        p("Voice: giant", json!({ "pitch": { "algo": "VoiceFilter", "formant_shift": -5.0 } })),
        p("Voice: tiny", json!({ "pitch": { "algo": "VoiceWorld", "formant_shift": 5.0 } })),
        p("Gliding bass", json!({ "mono": true, "legato": true, "glide_mode": "Always", "glide_ms": 90.0, "drive": 0.35, "filter": { "on": true, "cutoff_hz": 700.0, "reso": 0.3, "steep": true, "keytrack": 0.5 }, "filter_env": { "on": true, "amount": 2.0, "decay_ms": 250.0 } })),
        p("Drum with a pitch drop", json!({ "one_shot": true, "cut_itself": true, "pitch_env": { "on": true, "amount": 24.0, "decay_ms": 90.0 } })),
        p("Scoop up into the note", json!({ "pitch_env": { "on": true, "amount": -5.0, "decay_ms": 110.0 } })),
        p("Wide pad", json!({ "unison": { "voices": 6, "detune_cents": 28.0, "width": 1.0 }, "loop_mode": "Forward", "loop_fade": 0.35, "attack_ms": 350.0, "release_ms": 900.0 })),
        p("Super stack lead", json!({ "unison": { "voices": 7, "detune_cents": 45.0, "width": 0.9 }, "drive": 0.15 })),
        p("Plucks", json!({ "decay_ms": 220.0, "sustain": 0.0, "filter": { "on": true, "cutoff_hz": 500.0, "reso": 0.25 }, "filter_env": { "on": true, "amount": 4.5, "decay_ms": 160.0 } })),
        p("Old hardware stretch", json!({ "stretch": { "mode": "Note", "engine": { "algo": "Cyclic", "window_ms": 45.0 } } })),
        p("Human repeats", json!({ "chance": { "pitch_cents": 9.0, "start_ms": 4.0, "volume_db": 2.5, "pan": 0.12 } })),
    ]
}

fn sampler_dir() -> PathBuf {
    dir().join("sampler")
}

pub fn samplers() -> Vec<SamplerPreset> {
    let mut v = factory_samplers();
    let mut user: Vec<SamplerPreset> = std::fs::read_dir(sampler_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|t| serde_json::from_str::<SamplerPreset>(&t).ok())
        .map(|c| SamplerPreset { user: true, ..c })
        .collect();
    user.sort_by_key(|c| c.name.to_lowercase());
    v.extend(user);
    v
}

/// The preset's sound with `s`'s own sample settings.
pub fn apply_sampler(s: &mut SamplerSettings, p: &SamplerPreset) -> Result<()> {
    let own = serde_json::to_value(&*s)?;
    let mut v = serde_json::to_value(SamplerSettings::default())?;
    merge(&mut v, &p.settings);
    for k in OF_THE_SAMPLE {
        if let Some(x) = own.get(k) {
            v[k] = x.clone();
        }
    }
    if own.get("syllables").is_none() {
        v.as_object_mut().map(|o| o.remove("syllables"));
    }
    *s = serde_json::from_value(v)?;
    s.sync_interp();
    Ok(())
}

pub fn save_sampler(name: &str, s: &SamplerSettings) -> Result<()> {
    std::fs::create_dir_all(sampler_dir())?;
    let mut settings = serde_json::to_value(s)?;
    if let Some(o) = settings.as_object_mut() {
        o.retain(|k, _| !OF_THE_SAMPLE.contains(&k.as_str()));
    }
    let p = SamplerPreset { name: name.trim().into(), settings, user: true };
    std::fs::write(sampler_dir().join(file_name(name)?), serde_json::to_string_pretty(&p)?)?;
    Ok(())
}

pub fn delete_sampler(name: &str) -> Result<()> {
    std::fs::remove_file(sampler_dir().join(file_name(name)?))?;
    Ok(())
}

// ---------------------------------------------------------------------- audio effect chains

/// A chain of audio effects: Karvus's own devices and plugins alike, with their settings.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FxChain {
    pub name: String,
    pub fx: Vec<ChainFx>,
    #[serde(skip)]
    pub user: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChainFx {
    pub plugin: crate::plugins::PluginRef,
    pub enabled: bool,
    pub mix: f32,
    /// The plugin's whole state, as base64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// For plugins without a state: every parameter, 0..1.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub params: Vec<f64>,
}

impl From<&FxCopy> for ChainFx {
    fn from(c: &FxCopy) -> Self {
        use base64::Engine as _;
        let state = c.state.as_ref().map(|s| base64::engine::general_purpose::STANDARD.encode(s));
        Self { plugin: c.r.clone(), enabled: c.enabled, mix: c.mix, params: if state.is_some() { Vec::new() } else { c.params.clone() }, state }
    }
}

impl ChainFx {
    pub fn copy(&self) -> FxCopy {
        use base64::Engine as _;
        let state = self.state.as_ref().and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok());
        let mix = if self.mix.is_finite() { self.mix.clamp(0.0, 1.0) } else { 1.0 };
        FxCopy { r: self.plugin.clone(), enabled: self.enabled, mix, state, params: self.params.clone() }
    }
}

/// The built-in chains, by device id and the parameters that aren't at their defaults.
const FACTORY_FX: &[(&str, &[(&str, &[(&str, f32)])])] = &[
    ("Voice: clean and loud", &[("karvus.compressor", &[("Threshold", -24.0), ("Ratio", 4.0), ("Attack", 4.0), ("Release", 90.0), ("Auto makeup", 1.0)]), ("karvus.limiter", &[])]),
    ("Loud and bright", &[("karvus.ott", &[("Depth", 40.0)]), ("karvus.limiter", &[])]),
    ("Lead guitar", &[("karvus.amp", &[("Amp", 3.0), ("Gain", 7.0), ("Middle", 7.0)]), ("karvus.delay", &[("Mix", 20.0)]), ("karvus.reverb", &[("Mix", 15.0)])]),
    ("Lo-fi phone", &[("karvus.filter", &[("Type", 2.0), ("Cutoff", 1400.0), ("Resonance", 0.2)]), ("karvus.crush", &[("Bits", 8.0), ("Rate", 8000.0)])]),
    ("Big room", &[("karvus.delay", &[("Mode", 1.0), ("Feedback", 35.0), ("Mix", 20.0)]), ("karvus.reverb", &[("Decay", 3.5), ("Size", 1.6), ("Mix", 30.0)])]),
];

pub fn factory_fx_chains() -> Vec<FxChain> {
    FACTORY_FX
        .iter()
        .map(|(name, fx)| FxChain {
            name: name.to_string(),
            fx: fx
                .iter()
                .filter_map(|(id, params)| {
                    let d = crate::plugins::builtin::find(id)?;
                    let c = FxCopy { r: crate::plugins::builtin::plugin_ref(&d), enabled: true, mix: 1.0, state: Some(crate::plugins::builtin::state_of(id, params)), params: Vec::new() };
                    Some(ChainFx::from(&c))
                })
                .collect(),
            user: false,
        })
        .collect()
}

fn fx_chain_dir() -> PathBuf {
    dir().join("audio")
}

/// The built-in chains, then the user's (by name). Files read before are kept until they change:
/// plugin states can be large, and the menu asks every frame.
pub fn fx_chains() -> Vec<FxChain> {
    type Seen = Vec<(PathBuf, Option<std::time::SystemTime>, u64)>;
    static KEPT: parking_lot::Mutex<Option<(Seen, Vec<FxChain>)>> = parking_lot::Mutex::new(None);
    let mut files: Seen = std::fs::read_dir(fx_chain_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.metadata().ok().filter(|m| m.is_file()).map(|m| (e.path(), m.modified().ok(), m.len())))
        .collect();
    files.sort();
    let mut k = KEPT.lock();
    if let Some((_, v)) = k.as_ref().filter(|(f, _)| *f == files) {
        return v.clone();
    }
    let mut user: Vec<FxChain> = files.iter().filter_map(|f| std::fs::read_to_string(&f.0).ok()).filter_map(|t| serde_json::from_str::<FxChain>(&t).ok()).map(|c| FxChain { user: true, ..c }).collect();
    user.sort_by_key(|c| c.name.to_lowercase());
    let mut v = factory_fx_chains();
    v.extend(user);
    *k = Some((files, v.clone()));
    v
}

pub fn save_fx_chain(name: &str, fx: &[FxCopy]) -> Result<()> {
    if fx.is_empty() {
        return Err(anyhow!("there are no effects to save"));
    }
    let file = fx_chain_dir().join(file_name(name)?);
    std::fs::create_dir_all(fx_chain_dir())?;
    let c = FxChain { name: name.trim().into(), fx: fx.iter().map(ChainFx::from).collect(), user: true };
    std::fs::write(file, serde_json::to_string(&c)?)?;
    Ok(())
}

pub fn delete_fx_chain(name: &str) -> Result<()> {
    std::fs::remove_file(fx_chain_dir().join(file_name(name)?))?;
    Ok(())
}

// ---------------------------------------------------------------------- the Improve tab

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImprovePreset {
    pub name: String,
    pub settings: crate::improve::Settings,
    #[serde(skip)]
    pub user: bool,
}

pub fn factory_improvers() -> Vec<ImprovePreset> {
    let p = |name: &str, amount: f32, own: &[(&str, f32)]| ImprovePreset { name: name.into(), settings: crate::improve::Settings { kind: None, amount, own: own.iter().map(|(k, v)| (k.to_string(), *v)).collect() }, user: false };
    vec![
        p("Clean and punchy", 70.0, &[]),
        p("Only clean", 60.0, &[("tone", 0.0), ("shape", 0.0), ("punch", 0.0), ("warmth", 0.0), ("push_db", 0.0)]),
        p("Hard hitting", 100.0, &[("punch", 1.0), ("punch_db", 8.0), ("warmth", 1.0), ("warmth_amount", 35.0), ("level", 1.0), ("push_db", 5.0)]),
        p("Tight and short", 80.0, &[("shape", 1.0), ("shape_amount", 65.0), ("shape_length", 55.0), ("punch", 1.0), ("punch_db", 5.0)]),
        p("Warm and thick", 70.0, &[("warmth", 1.0), ("warmth_amount", 55.0), ("level", 1.0), ("push_db", 4.0)]),
        p("Noisy recording", 70.0, &[("denoise", 1.0), ("denoise_amount", 85.0), ("denoise_depth_db", 26.0)]),
    ]
}

fn improve_dir() -> PathBuf {
    dir().join("improve")
}

pub fn improvers() -> Vec<ImprovePreset> {
    let mut v = factory_improvers();
    let mut user: Vec<ImprovePreset> = std::fs::read_dir(improve_dir()).into_iter().flatten().flatten().filter_map(|e| std::fs::read_to_string(e.path()).ok()).filter_map(|t| serde_json::from_str::<ImprovePreset>(&t).ok()).map(|p| ImprovePreset { user: true, ..p }).collect();
    user.sort_by_key(|p| p.name.to_lowercase());
    v.extend(user);
    v
}

/// The preset's settings; where the sound is cut stays, and so does a type chosen by hand when the
/// preset has none.
pub fn apply_improver(now: &crate::improve::Settings, p: &ImprovePreset) -> crate::improve::Settings {
    use crate::improve::{OF_THE_SOUND, PARAMS};
    let mut s = p.settings.clone();
    s.sanitize();
    s.kind = s.kind.or(now.kind);
    for i in OF_THE_SOUND {
        s.own.remove(PARAMS[i].0);
        if let Some(v) = now.own.get(PARAMS[i].0) {
            s.own.insert(PARAMS[i].0.to_string(), *v);
        }
    }
    s
}

pub fn save_improver(name: &str, s: &crate::improve::Settings) -> Result<()> {
    let file = improve_dir().join(file_name(name)?);
    std::fs::create_dir_all(improve_dir())?;
    let mut s = s.clone();
    s.own.retain(|k, _| !crate::improve::OF_THE_SOUND.iter().any(|i| crate::improve::PARAMS[*i].0 == k));
    std::fs::write(file, serde_json::to_string_pretty(&ImprovePreset { name: name.trim().into(), settings: s, user: true })?)?;
    Ok(())
}

pub fn delete_improver(name: &str) -> Result<()> {
    std::fs::remove_file(improve_dir().join(file_name(name)?))?;
    Ok(())
}

// ---------------------------------------------------------------------- video chains

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct VideoChain {
    pub name: String,
    pub fx: Vec<VideoFx>,
    #[serde(skip)]
    pub user: bool,
}

fn vfx(kind: VideoFxType, set: &[(&str, f32)]) -> VideoFx {
    let mut f = VideoFx::new(kind);
    for (n, v) in set {
        // (factory data: `factory_presets_are_valid` checks every name)
        let i = kind.params().iter().position(|p| p.name == *n).unwrap_or_else(|| panic!("{} has no parameter {n}", kind.name()));
        f.params[i] = *v;
    }
    f
}

pub fn factory_chains() -> Vec<VideoChain> {
    use VideoFxType::*;
    let c = |name: &str, fx: Vec<VideoFx>| VideoChain { name: name.into(), fx, user: false };
    vec![
        c("Worn VHS", vec![vfx(Tv, &[("Noise", 0.25), ("Jitter", 0.35), ("Bleed", 5.0), ("Vignette", 0.5)]), vfx(Color, &[("Saturation", 0.8), ("Contrast", 1.15)])]),
        c("Hit punch + shake", vec![vfx(Hit, &[("Amount", 0.4)]), vfx(Shake, &[("Amount", 0.05)])]),
        c("Arcade screen", vec![vfx(Pixelate, &[("Size", 6.0)]), vfx(Posterize, &[]), vfx(Scanlines, &[("Amount", 0.5)])]),
        c("Mirror pulse", vec![vfx(Mirror, &[]), vfx(Pulse, &[("Amount", 0.2)])]),
        c("Black and white film", vec![vfx(Color, &[("Saturation", 0.0), ("Contrast", 1.3)]), vfx(Tv, &[("Noise", 0.2), ("Jitter", 0.05), ("Bleed", 0.0), ("Vignette", 0.7)])]),
        c("Tiny planet", vec![vfx(Polar, &[("Mode", 0.0), ("Amount", 1.0)])]),
        c("Comic book", vec![vfx(Posterize, &[]), vfx(Edges, &[("Look", 0.0), ("Amount", 1.2)]), vfx(Halftone, &[("Dot size", 6.0), ("Ink", 1.0), ("Amount", 0.5)])]),
        c("Neon lines", vec![vfx(Edges, &[("Look", 2.0), ("Amount", 1.5), ("Hue", 300.0), ("Saturation", 0.8)]), vfx(Glow, &[])]),
        c("Datamosh glitch", vec![vfx(Glitch, &[("Amount", 0.6), ("Rate", 15.0)]), vfx(RgbSplit, &[("Distance", 6.0)])]),
        c("Fish-eye bounce", vec![vfx(Bulge, &[("Amount", 0.6), ("Radius", 1.0)]), vfx(Pulse, &[("Amount", 0.15)])]),
        c("Video wall", vec![vfx(Tile, &[("Across", 4.0), ("Down", 4.0), ("Mirror", 0.0)])]),
        c("Warp speed", vec![vfx(ZoomBlur, &[("Amount", 0.6)]), vfx(Vignette, &[])]),
        c("Duotone", vec![vfx(GradientMap, &[("Dark hue", 250.0), ("Light hue", 330.0), ("Saturation", 0.9)])]),
        c("Plasma background", vec![vfx(Pattern, &[("Pattern", 0.0), ("Speed", 0.3)])]),
        c("Hypno spiral", vec![vfx(Pattern, &[("Pattern", 5.0), ("Mix", 3.0), ("Amount", 0.7), ("Speed", 1.0)])]),
        c("Water drop", vec![vfx(Ripple, &[("Amount", 0.02), ("Waves", 14.0)])]),
    ]
}

fn chain_dir() -> PathBuf {
    dir().join("video")
}

pub fn chains() -> Vec<VideoChain> {
    let mut v = factory_chains();
    let mut user: Vec<VideoChain> = std::fs::read_dir(chain_dir())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|t| serde_json::from_str::<VideoChain>(&t).ok())
        .map(|c| VideoChain { user: true, ..c })
        .collect();
    user.sort_by_key(|c| c.name.to_lowercase());
    v.extend(user);
    v
}

pub fn save_chain(name: &str, fx: &[VideoFx]) -> Result<()> {
    std::fs::create_dir_all(chain_dir())?;
    // ids belong to a track: the chain gets fresh ones when it's used
    let fx: Vec<VideoFx> = fx.iter().map(|f| VideoFx { id: 0, formulas: Default::default(), ..f.clone() }).collect();
    let c = VideoChain { name: name.trim().into(), fx, user: true };
    std::fs::write(chain_dir().join(file_name(name)?), serde_json::to_string_pretty(&c)?)?;
    Ok(())
}

pub fn delete_chain(name: &str) -> Result<()> {
    std::fs::remove_file(chain_dir().join(file_name(name)?))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every factory sampler preset names real settings, and leaves the sample's own alone.
    #[test]
    fn sampler_presets_are_valid() {
        let own = SamplerSettings { root: 48.5, end: 0.7, volume_db: -3.0, mono: true, ..Default::default() };
        let all = serde_json::to_value(SamplerSettings::default()).unwrap();
        fn known(a: &serde_json::Value, b: &serde_json::Value, at: &str) {
            if let (Some(a), Some(b)) = (a.as_object(), b.as_object()) {
                for (k, v) in b {
                    known(a.get(k).unwrap_or_else(|| panic!("no setting {at}{k}")), v, &format!("{at}{k}."));
                }
            }
        }
        for p in factory_samplers() {
            known(&all, &p.settings, "");
            let mut s = own.clone();
            apply_sampler(&mut s, &p).unwrap_or_else(|e| panic!("{}: {e}", p.name));
            assert_eq!((s.root, s.end, s.volume_db), (48.5, 0.7, -3.0));
            if p.name != "Plain sample" {
                assert_ne!(s, SamplerSettings { root: 48.5, end: 0.7, volume_db: -3.0, ..Default::default() }, "{} does nothing", p.name);
            }
        }
    }

    /// Every factory preset names real parameters.
    #[test]
    fn factory_presets_are_valid() {
        for d in crate::plugins::builtin::all() {
            for p in factory_devices(d.id) {
                for (n, _) in &p.params {
                    assert!(d.params.iter().any(|x| x.name == n), "{} / {}: no parameter {n}", d.id, p.name);
                }
            }
        }
        for (name, fx) in FACTORY_FX {
            for (id, params) in *fx {
                let d = crate::plugins::builtin::find(id).unwrap_or_else(|| panic!("{name}: no device {id}"));
                for (n, v) in *params {
                    let p = d.params.iter().find(|x| x.name == *n).unwrap_or_else(|| panic!("{name}: {id} has no parameter {n}"));
                    assert!((p.min..=p.max).contains(v), "{name}: {n} = {v}");
                }
            }
        }
        for c in factory_chains() {
            assert!(!c.fx.is_empty());
        }
        assert!(!file_name("../../etc/passwd").unwrap().contains('/'));
        assert!(!file_name("..").map(|n| n.starts_with('.')).unwrap_or(false));
        assert!(file_name("  ").is_err());
    }
}
