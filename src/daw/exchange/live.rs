//! Ableton Live's own effects on Karvus's devices. The parameter names, ranges and laws follow
//! LYNX's src/core/AlsDevices.cpp and AlsDevicesLot2.cpp (AGPL-3.0-or-later), which measured
//! many of them against Live; what has no counterpart is left out, so these are close
//! relatives, not copies.

use super::als::{flag, manual, target_id};
use super::dawproject::N;

/// A Karvus device standing in for one of Live's.
pub struct Dev {
    pub id: &'static str,
    pub set: Vec<(String, f32)>,
    /// Live automation target -> parameter, and how its values convert.
    pub links: Vec<(String, String, fn(f64) -> f64)>,
    /// Settings that matter and have no counterpart.
    pub without: Vec<&'static str>,
}

struct Map<'a> {
    n: N<'a>,
    dev: Dev,
}

impl Map<'_> {
    fn set(&mut self, param: &str, v: f64) {
        self.dev.set.push((param.to_string(), v.clamp(-1e9, 1e9) as f32));
    }
    /// Live's `path` as `param`.
    fn put(&mut self, path: &str, param: &str, law: fn(f64) -> f64) {
        let Some(v) = manual(self.n, path) else { return };
        self.set(param, law(v));
        if let Some(id) = target_id(self.n, path) {
            self.dev.links.push((id.to_string(), param.to_string(), law));
        }
    }
    fn flag(&mut self, path: &str, param: &str) {
        self.set(param, flag(self.n, path) as u8 as f64);
    }
    fn without(&mut self, on: bool, what: &'static str) {
        if on {
            self.dev.without.push(what);
        }
    }
}

fn same(v: f64) -> f64 {
    v
}
fn db(g: f64) -> f64 {
    20.0 * g.max(1e-7).log10()
}
fn percent(v: f64) -> f64 {
    v * 100.0
}

/// The counterpart of the device `n`, at a tempo of `bpm`.
pub fn device(n: N, bpm: f64) -> Option<Dev> {
    let id = match n.tag_name().name() {
        "Eq8" | "ChannelEq" => "karvus.eq",
        "Compressor2" => "karvus.compressor",
        "GlueCompressor" => "karvus.glue",
        "Limiter" => "karvus.limiter",
        "Gate" => "karvus.gate",
        "StereoGain" => "karvus.utility",
        "Reverb" => "karvus.reverb",
        "Delay" => "karvus.delay",
        "AutoFilter" | "AutoFilter2" => "karvus.filter",
        "Saturator" | "Overdrive" => "karvus.distortion",
        "Chorus2" => "karvus.chorus",
        "Redux2" => "karvus.crush",
        "AutoPan" => "karvus.autopan",
        _ => return None,
    };
    let mut m = Map { n, dev: Dev { id, set: Vec::new(), links: Vec::new(), without: Vec::new() } };
    match n.tag_name().name() {
        "Eq8" => eq8(&mut m),
        "ChannelEq" => {
            for (k, (kind, hz, q)) in [(1.0, 100.0, 0.7), (0.0, 1500.0, 0.6), (2.0, 6000.0, 0.7)].into_iter().enumerate() {
                let k = k + 1;
                m.set(&format!("{k} On"), 1.0);
                m.set(&format!("{k} Type"), kind);
                m.set(&format!("{k} Freq"), hz);
                m.set(&format!("{k} Q"), q);
            }
            m.put("LowShelfGain", "1 Gain", db);
            m.put("MidGain", "2 Gain", db);
            m.put("MidFrequency", "2 Freq", same);
            m.put("HighShelfGain", "3 Gain", db);
            m.put("Gain", "Output", db);
            if flag(n, "HighpassOn") {
                m.set("4 On", 1.0);
                m.set("4 Type", 3.0);
                m.set("4 Freq", 80.0);
            }
        }
        "Compressor2" => {
            // (as an expander it does the opposite)
            if manual(n, "Model") == Some(2.0) {
                return None;
            }
            m.put("Threshold", "Threshold", db);
            m.put("Ratio", "Ratio", |r| r.min(20.0));
            m.put("Attack", "Attack", same);
            m.put("Release", "Release", same);
            m.put("Knee", "Knee", same);
            m.put("Gain", "Makeup", same);
            m.put("DryWet", "Mix", percent);
            m.flag("GainCompensation", "Auto makeup");
            m.set("Detector", (manual(n, "Model") == Some(1.0)) as u8 as f64);
            m.without(manual(n, "Gain").is_some_and(|g| g < -0.1), "a negative output gain");
        }
        "GlueCompressor" => {
            m.put("Threshold", "Threshold", same);
            m.put("Ratio", "Ratio", same);
            m.put("Attack", "Attack", |i| (i - 1.0).max(0.0));
            m.put("Release", "Release", |i| [0.0, 1.0, 2.0, 3.0, 3.0, 4.0, 5.0][i.clamp(0.0, 6.0) as usize]);
            m.put("Makeup", "Makeup", same);
            m.put("DryWet", "Mix", percent);
            m.without(flag(n, "PeakClipIn"), "soft clip");
        }
        "Limiter" => {
            m.put("Gain", "Input", same);
            m.put("Ceiling", "Ceiling", same);
            m.put("Release", "Release", same);
        }
        "Gate" => {
            m.put("Threshold", "Threshold", db);
            m.put("Attack", "Attack", same);
            m.put("Hold", "Hold", same);
            m.put("Release", "Release", same);
            m.put("Gain", "Range", |v| if v <= -74.95 { -80.0 } else { v });
            m.without(manual(n, "FlipMode").is_some_and(|v| v != 0.0) || flag(n, "FlipMode"), "Flip");
        }
        "StereoGain" => {
            // (older versions kept the gain in decibels)
            if manual(n, "Gain").is_some() {
                m.put("Gain", "Gain", db);
            } else {
                m.put("LegacyGain", "Gain", same);
            }
            m.put("Balance", "Pan", same);
            m.put("StereoWidth", "Width", same);
            m.flag("Mono", "Mono");
            m.flag("PhaseInvertL", "Invert L");
            m.flag("PhaseInvertR", "Invert R");
            m.flag("DcFilter", "DC filter");
            m.set("Swap L/R", (manual(n, "ChannelMode") == Some(3.0)) as u8 as f64);
            if flag(n, "Mute") {
                m.set("Gain", -60.0);
            }
            m.without(matches!(manual(n, "ChannelMode"), Some(0.0 | 2.0)), "one-sided channel mode");
            m.without(flag(n, "BassMono"), "Bass Mono");
        }
        "Reverb" => {
            m.put("DecayTime", "Decay", |ms| ms / 1000.0);
            m.put("PreDelay", "Pre-delay", same);
            m.put("MixDirect", "Mix", percent);
            m.put("RoomSize", "Size", |s| (s / 100.0).max(0.0).cbrt());
            if flag(n, "BandHighOn") || flag(n, "BandLowOn") {
                let (f, w) = (manual(n, "BandFreq").unwrap_or(830.0), manual(n, "BandWidth").unwrap_or(5.85));
                if flag(n, "BandLowOn") {
                    m.set("Low cut", f * 2f64.powf(-w / 2.0));
                }
                if flag(n, "BandHighOn") {
                    m.set("High cut", f * 2f64.powf(w / 2.0));
                }
            }
            m.flag("FreezeOn", "Freeze");
        }
        "Delay" => {
            let beats = 0.25 * [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 8.0, 16.0][manual(n, "DelayLine_SyncedSixteenthL").unwrap_or(2.0).clamp(0.0, 7.0) as usize];
            let beats = beats * (1.0 + manual(n, "DelayLine_OffsetL").unwrap_or(0.0).clamp(-0.5, 0.5));
            if manual(n, "DelayLine_SyncL").is_none_or(|_| flag(n, "DelayLine_SyncL")) {
                let i = [(0.125, 1.0), (0.25, 2.0), (0.5, 3.0), (1.0, 4.0), (2.0, 5.0), (0.375, 9.0), (0.75, 10.0)].iter().find(|x| (x.0 - beats).abs() < 1e-3);
                m.set("Sync", i.map_or(0.0, |x| x.1));
                m.set("Time", beats * 60_000.0 / bpm);
            } else {
                m.set("Sync", 0.0);
                m.put("DelayLine_TimeL", "Time", |s| s * 1000.0);
            }
            m.put("Feedback", "Feedback", percent);
            m.put("DryWet", "Mix", percent);
            m.set("Mode", flag(n, "DelayLine_PingPong") as u8 as f64);
            m.flag("Freeze", "Freeze");
            if flag(n, "Filter_On") {
                let (f, w) = (manual(n, "Filter_Frequency").unwrap_or(1000.0), manual(n, "Filter_Bandwidth").unwrap_or(8.0));
                m.set("Low cut", f * 2f64.powf(-w / 2.0));
                m.set("High cut", f * 2f64.powf(w / 2.0));
            }
            m.without(!flag(n, "DelayLine_Link") && !flag(n, "DelayLine_PingPong"), "the right side's own time");
        }
        tag @ ("AutoFilter" | "AutoFilter2") => {
            let new = tag == "AutoFilter2";
            let kind = manual(n, if new { "Filter_Type" } else { "FilterType" }).unwrap_or(0.0);
            let steep = if new { manual(n, "Filter_Slope").is_some_and(|v| v > 0.5) || flag(n, "Filter_Slope") } else { flag(n, "Slope") };
            m.set("Type", match kind as i64 {
                0 => steep as u8 as f64,
                1 => 2.0 + steep as u8 as f64,
                2 => 4.0,
                3 => 5.0,
                _ => return None,
            });
            if new {
                m.put("Filter_Frequency", "Cutoff", same);
                m.put("Filter_Resonance", "Resonance", |r| r.min(1.0));
            } else {
                // (a pitch, as a MIDI note)
                m.put("Cutoff", "Cutoff", |p| 440.0 * 2f64.powf((p - 69.0) / 12.0));
                m.put("Resonance", "Resonance", |r| (r / 1.25).min(1.0));
            }
            m.put("DryWet", "Mix", percent);
            m.without(true, "its LFO and envelope");
        }
        "Saturator" => {
            m.set("Type", 0.0);
            m.put("PreDrive", "Drive", same);
            m.put("PostDrive", "Output", same);
            m.set("Tone", 20_000.0);
            m.put("DryWet", "Mix", percent);
        }
        "Overdrive" => {
            m.set("Type", 1.0);
            m.put("Drive", "Drive", |v| v * 0.3);
            m.put("Tone", "Tone", |v| 500.0 * 40f64.powf((v / 100.0).clamp(0.0, 1.0)));
            m.put("DryWet", "Mix", same);
        }
        "Chorus2" => {
            m.put("Mode", "Mode", same);
            m.put("Rate", "Rate", same);
            m.put("Amount", "Amount", percent);
            m.put("Feedback", "Feedback", percent);
            m.put("Warmth", "Warmth", percent);
            m.put("Width", "Width", percent);
            m.put("DryWet", "Mix", percent);
        }
        "Redux2" => {
            m.put("SampleRate", "Rate", same);
            m.put("BitDepth", "Bits", same);
            m.put("Jitter", "Jitter", percent);
            m.put("DryWet", "Mix", percent);
        }
        "AutoPan" => {
            m.put("Lfo/Frequency", "Rate", same);
            m.put("Lfo/LfoAmount", "Amount", percent);
            m.put("Lfo/Phase", "Phase", |p| if p > 180.0 { 360.0 - p } else { p });
            m.without(manual(n, "Lfo/RateType").is_some_and(|v| v != 0.0), "a rate in beats");
        }
        _ => {}
    }
    Some(m.dev)
}

fn eq8(m: &mut Map) {
    let scale = manual(m.n, "Scale").unwrap_or(1.0);
    for b in 0..8 {
        let (k, p) = (b + 1, format!("Bands.{b}/ParameterA/"));
        m.flag(&format!("{p}IsOn"), &format!("{k} On"));
        // low cut 48 / 12, low shelf, bell, notch, high shelf, high cut 12 / 48
        let (kind, slope) = match manual(m.n, &format!("{p}Mode")).unwrap_or(3.0) as i64 {
            0 => (3.0, 3.0),
            1 => (3.0, 0.0),
            2 => (1.0, 0.0),
            4 => (5.0, 0.0),
            5 => (2.0, 0.0),
            6 => (4.0, 0.0),
            7 => (4.0, 3.0),
            _ => (0.0, 0.0),
        };
        m.set(&format!("{k} Type"), kind);
        m.set(&format!("{k} Slope"), slope);
        m.put(&format!("{p}Freq"), &format!("{k} Freq"), same);
        m.put(&format!("{p}Q"), &format!("{k} Q"), same);
        m.put(&format!("{p}Gain"), &format!("{k} Gain"), same);
        if scale != 1.0 {
            let g = manual(m.n, &format!("{p}Gain")).unwrap_or(0.0) * scale;
            m.set(&format!("{k} Gain"), g);
        }
    }
    m.put("GlobalGain", "Output", same);
    m.without(super::als::number(m.n, "Mode").is_some_and(|v| v != 0.0), "separate curves for the two channels");
}
