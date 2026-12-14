//! Presets: settings of a built-in device, and chains of video effects. Factory presets
//! are built in; the user's own are JSON files in `~/.local/share/karvus/presets/`
//! (`<device id>/<name>.json` and `video/<name>.json`). Device presets store parameters
//! by name, like project files, so they survive new parameters.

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
        "karvus.compressor" => vec![
            fp(device, "Gentle glue", &[("Threshold", -14.0), ("Ratio", 2.0), ("Knee", 8.0), ("Attack", 30.0), ("Release", 200.0), ("Auto makeup", 1.0), ("Detector", 1.0)]),
            fp(device, "Vocal", &[("Threshold", -22.0), ("Ratio", 4.0), ("Knee", 6.0), ("Attack", 5.0), ("Release", 80.0), ("Auto makeup", 1.0)]),
            fp(device, "Drum smash", &[("Threshold", -30.0), ("Ratio", 12.0), ("Knee", 2.0), ("Attack", 1.0), ("Release", 60.0), ("Auto makeup", 1.0), ("Mix", 50.0)]),
            fp(device, "Sidechain pump (route a kick)", &[("Threshold", -32.0), ("Ratio", 20.0), ("Knee", 0.0), ("Attack", 0.5), ("Release", 180.0)]),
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
        _ => Vec::new(),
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
    let fx: Vec<VideoFx> = fx.iter().map(|f| VideoFx { id: 0, ..f.clone() }).collect();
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
        for c in factory_chains() {
            assert!(!c.fx.is_empty());
        }
        assert!(!file_name("../../etc/passwd").unwrap().contains('/'));
        assert!(!file_name("..").map(|n| n.starts_with('.')).unwrap_or(false));
        assert!(file_name("  ").is_err());
    }
}
