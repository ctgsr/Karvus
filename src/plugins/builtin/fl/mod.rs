// SPDX-License-Identifier: AGPL-3.0-or-later
//! Engines compatible with FL Studio's native plugins, so imported .flp projects sound as
//! they did in FL. Ported from LYNX SHARE (AGPL-3.0-or-later, © the LYNX SHARE authors;
//! src/core/Fruity*.cpp and friends), whose engines are clean-room rebuilds written from the
//! plugins' behaviour (no Image-Line code or data). FL Studio and the plugin names are
//! Image-Line's trademarks, used here only to say which plugin each engine is compatible with.
//!
//! Each device takes FL's own controls, in FL's order and raw range, so a saved state maps
//! onto its parameters one to one (`from_state`). The arithmetic follows LYNX's step by step
//! (f32 / f64 in the same places; Rust never fuses multiply-adds). Where LYNX computes in x87
//! 80-bit floats to be bit-exact with FL, these run in f64, so they match FL very closely
//! (differences around 1e-16 relative) rather than bit for bit.

pub mod basic;
pub mod beepmap;
pub mod convolver;
pub mod delay;
pub mod distructor;
pub mod dx10;
pub mod dynamics;
pub mod effector;
pub mod envmap;
pub mod flangus;
pub mod fruitkick;
pub mod grossbeat;
pub mod harmless;
pub mod harmless_fx;
pub mod lovephilter;
pub mod morphine;
pub mod peq;
pub mod phaser;
pub mod plucked;
pub mod poizone;
pub mod reverb;
pub mod simsynth;
pub mod stereo;
pub mod sytrus;
pub mod sytrus_engine;
pub mod sytrus_state;
pub mod threeosc;
pub mod vocodex;
pub mod voice;
pub mod waveshaper;

use super::Desc;

/// Every FL engine, in picker order.
pub static ALL: &[&Desc] = &[&basic::BALANCE, &basic::SWAY, &basic::BLOODLINE, &flangus::FASTDIST, &flangus::FLANGUS, &flangus::FLANGER, &delay::DELAY2, &reverb::REEVERB2, &dynamics::CLAMPDOWN, &dynamics::PRESSBOX, &peq::CONTOUR, &phaser::ORBIT, &stereo::SPLAY, &stereo::STRIKE, &waveshaper::BEND, &grossbeat::TIMEBENDER, &convolver::IMPULSE, &vocodex::CARRIER, &threeosc::TRIO, &poizone::VIPER, &morphine::CHIMERA, &harmless::HALCYON, &plucked::TWANG, &fruitkick::THUMP, &dx10::FERRO, &simsynth::PRIMER, &beepmap::RASTER, &sytrus::LATTICE, &effector::GADGET, &distructor::WRECKER, &lovephilter::SIEVE];

/// The device and parameter values for an FL plugin's saved state (`plugin` is FL's internal
/// plugin name), when Karvus has an engine for it.
pub fn from_state(plugin: &str, state: &[u8]) -> Option<(&'static str, Vec<f32>)> {
    match plugin {
        "Fruity Balance" => basic::balance_params(state).map(|p| (basic::BALANCE.id, p)),
        "Fruity Fast Dist" => flangus::fastdist_params(state).map(|p| (flangus::FASTDIST.id, p)),
        "Fruity Flangus" => flangus::flangus_params(state).map(|p| (flangus::FLANGUS.id, p)),
        "Fruity Flanger" => flangus::flanger_params(state).map(|p| (flangus::FLANGER.id, p)),
        "Fruity Delay 2" => delay::delay2_params(state).map(|p| (delay::DELAY2.id, p)),
        "Fruity Limiter" => dynamics::limiter_params(state).map(|p| (dynamics::CLAMPDOWN.id, p)),
        "Fruity Compressor" => dynamics::compressor_params(state).map(|p| (dynamics::PRESSBOX.id, p)),
        "Fruity parametric EQ 2" | "Fruity Parametric EQ 2" => peq::peq2_params(state).map(|p| (peq::CONTOUR.id, p)),
        "Fruity PanOMatic" => basic::panomatic_params(state).map(|p| (basic::SWAY.id, p)),
        "Fruity Blood Overdrive" => basic::overdrive_params(state).map(|p| (basic::BLOODLINE.id, p)),
        "Fruity WaveShaper" => waveshaper::waveshaper_params(state).map(|p| (waveshaper::BEND.id, p)),
        "Fruity Phaser" => phaser::phaser_params(state).map(|p| (phaser::ORBIT.id, p)),
        "Fruity Stereo Enhancer" => stereo::enhancer_params(state).map(|p| (stereo::SPLAY.id, p)),
        "Transient Processor" => stereo::transient_params(state).map(|p| (stereo::STRIKE.id, p)),
        "Fruity Reeverb 2" => reverb::reeverb2_params(state).map(|p| (reverb::REEVERB2.id, p)),
        "Distructor" => distructor::distructor_params(state).map(|p| (distructor::WRECKER.id, p)),
        "Effector" => effector::effector_params(state).map(|p| (effector::GADGET.id, p)),
        "Fruity Love Philter" => lovephilter::lovephilter_params(state).map(|p| (lovephilter::SIEVE.id, p)),
        "Fruity Convolver" => convolver::impulse_params(state).map(|p| (convolver::IMPULSE.id, p)),
        "Vocodex" => vocodex::carrier_params(state).map(|p| (vocodex::CARRIER.id, p)),
        "Gross Beat" => grossbeat::timebender_params(state).map(|p| (grossbeat::TIMEBENDER.id, p)),
        _ => None,
    }
}

/// The Karvus instrument for an FL generator channel: the device id, its parameters and its
/// data block. `envelopes` / `filter` are the channel's articulator records and filter
/// settings, which FL's generators read; `ppq` the project's ticks per beat.
pub fn generator(plugin: &str, state: &[u8], envelopes: &[Vec<u8>], filter: Option<(i32, i32, i32)>, ppq: i32) -> Option<(&'static str, Vec<f32>, Vec<u8>)> {
    match plugin {
        "PoiZone" => poizone::poizone_params(state).map(|p| (poizone::VIPER.id, p, Vec::new())),
        "Plucked!" => plucked::plucked_params(state).map(|p| (plucked::TWANG.id, p, Vec::new())),
        "Fruit Kick" => fruitkick::from_channel(state, envelopes, filter).map(|(p, d)| (fruitkick::THUMP.id, p, d)),
        "Fruity DX10" | "DX10" => dx10::from_channel(state, envelopes, filter, ppq).map(|(p, d)| (dx10::FERRO.id, p, d)),
        "SimSynth" => simsynth::simsynth_params(state).map(|p| (simsynth::PRIMER.id, p, Vec::new())),
        "BeepMap" => beepmap::from_channel(state, envelopes, filter, ppq).map(|(p, d)| (beepmap::RASTER.id, p, d)),
        "Sytrus" => sytrus::from_state(state).map(|(p, d)| (sytrus::LATTICE.id, p, d)),
        "Harmless" => harmless::harmless_params(state).map(|(p, d)| (harmless::HALCYON.id, p, d)),
        "Morphine" => morphine::morphine_params(state).map(|p| (morphine::CHIMERA.id, p, state.to_vec())),
        "3x Osc" => threeosc::from_channel(state, envelopes, filter, ppq).map(|(p, d)| (threeosc::TRIO.id, p, d)),
        _ => None,
    }
}

/// The data block an FL plugin's device needs besides its parameters (FL's own saved state,
/// for the devices that read curves or envelopes from it); empty for the others.
pub fn data_from_state(plugin: &str, state: &[u8]) -> Vec<u8> {
    match plugin {
        "Fruity WaveShaper" | "Fruity Love Philter" | "Gross Beat" | "Fruity Convolver" => state.to_vec(),
        "Vocodex" => vocodex::strip_trailer(state).to_vec(),
        _ => Vec::new(),
    }
}

/// FL engines process in calls of at most this many frames (gain ramps are per call).
pub const ENGINE_BLOCK: usize = 512;

pub(crate) fn i32_at(d: &[u8], o: usize) -> Option<i32> {
    d.get(o..o + 4).map(|b| i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// FL's level law "L11" (a volume 0…320 where 256 = 1 exactly), with FL's float constants.
pub(crate) fn volume_gain(raw: i32) -> f32 {
    let f = raw as f32 * 0.00390625f32;
    if f == 1.0 {
        return f;
    }
    ((((f * 2.397_895_34_f32) as f64).exp() - 1.0) * 0.1f32 as f64) as f32
}

/// The host's gain-ramp step: 0.001 per sample at 44.1 kHz, scaled by 44100 / rate.
pub(crate) fn ramp_step(rate: i32) -> f32 {
    (44100.0 / rate.max(1) as f64 * 0.001) as f32
}

/// One gain's ramp over a call of `n` frames: returns (start, per-frame delta) and moves `cur`
/// to where the call ends.
pub(crate) fn ramp(cur: &mut f32, target: f32, n: usize, max_step: f32) -> (f32, f32) {
    let start = *cur;
    let mut d = target - start;
    if d.to_bits() == 0 {
        return (start, 0.0);
    }
    *cur = target;
    d /= n as f32;
    if d.abs() > max_step {
        d = f32::from_bits((d.to_bits() & 0x8000_0000) | max_step.to_bits());
        *cur = start + d * n as f32;
        if cur.to_bits() & 0x7fff_ffff < 0x3380_0000 {
            // below 2^-24: lands on 0
            *cur = 0.0;
            d = -start / n as f32;
        }
    }
    (start, d)
}

/// The stereo gain matrix: L' = L·g0 + R·g2, R' = R·g1 + L·g3, the gains stepping by `d`.
pub(crate) fn matrix(left: &mut [f32], right: &mut [f32], g0: [f32; 4], d: [f32; 4]) {
    let mut g = g0;
    let n = left.len().min(right.len());
    if d.iter().any(|x| x.to_bits() != 0) {
        for i in 0..n {
            let (l, r) = (left[i], right[i]);
            left[i] = l * g[0] + r * g[2];
            right[i] = r * g[1] + l * g[3];
            for k in 0..4 {
                g[k] += d[k];
            }
        }
        return;
    }
    if g[2].to_bits() | g[3].to_bits() != 0 {
        for i in 0..n {
            let (l, r) = (left[i], right[i]);
            left[i] = l * g[0] + r * g[2];
            right[i] = r * g[1] + l * g[3];
        }
        return;
    }
    if g[0].to_bits() == 0x3f80_0000 && g[1].to_bits() == 0x3f80_0000 {
        return;
    }
    for i in 0..n {
        left[i] *= g[0];
        right[i] *= g[1];
    }
}

/// "-3.2 dB" for a gain.
pub(crate) fn db_text(g: f32) -> String {
    if g <= 1e-6 {
        "-inf dB".into()
    } else {
        format!("{:.1} dB", 20.0 * (g as f64).log10())
    }
}

/// A pan of `v` out of ±`span`: "Centred", "40% left"…
pub(crate) fn pan_text(v: f32, span: f32) -> String {
    let p = (v / span * 100.0).round() as i32;
    match p {
        0 => "Centred".into(),
        p if p < 0 => format!("{}% left", -p),
        p => format!("{p}% right"),
    }
}

/// Copy the input to the output (the FL engines work in place).
pub(crate) fn copy_in(input: [&[f32]; 2], output: &mut [&mut [f32]; 2]) {
    for c in 0..2 {
        let n = output[c].len().min(input[c].len());
        output[c][..n].copy_from_slice(&input[c][..n]);
    }
}

#[cfg(test)]
mod tests {
    use crate::audio::AudioBuf;

    /// Every FL engine runs on noise at its defaults: finite output, not silent unless meant.
    #[test]
    fn every_engine_runs() {
        let n = 48000;
        let mut seed = 1u32;
        let mut noise = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5
        };
        let l: Vec<f32> = (0..n).map(|_| noise() * 0.5).collect();
        let r: Vec<f32> = (0..n).map(|_| noise() * 0.5).collect();
        let input = AudioBuf::from_channels(vec![l, r], 48000);
        for d in super::ALL.iter().filter(|d| !d.instrument) {
            let mut p = crate::plugins::builtin::create(d.id, 48000.0).unwrap();
            p.activate(48000.0, 512).unwrap();
            let out = p.process(&input, 0.5).unwrap();
            let mut peak = 0.0f32;
            for c in &out.channels {
                for &x in c {
                    assert!(x.is_finite(), "{}: not finite", d.id);
                    peak = peak.max(x.abs());
                }
            }
            assert!(peak > 0.01 && peak < 8.0, "{}: peak {peak}", d.id);
        }
    }

    /// Saved states load as the controls they hold.
    #[test]
    fn states_map_to_controls() {
        let st: Vec<u8> = [96i32, 7, 1, 64, 100].iter().flat_map(|v| v.to_le_bytes()).collect();
        let (id, p) = super::from_state("Fruity Fast Dist", &st).unwrap();
        assert_eq!((id, p), ("karvus.snapclip", vec![96.0, 7.0, 1.0, 64.0, 100.0]));
        assert!(super::from_state("Fruity Fast Dist", &st[..8]).is_none(), "too short");
        assert!(super::from_state("Not A Plugin", &st).is_none());
        let st: Vec<u8> = [0i32, 128, 128, 64, 144, 0, 2, 128].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(super::from_state("Fruity Delay 2", &st).unwrap().1[6], 2.0);
    }

    fn sine_through(id: &str, set: &[(usize, f32)], amp: f32) -> (Vec<f32>, usize) {
        let n = 48000;
        let l: Vec<f32> = (0..n).map(|i| amp * (i as f32 * 440.0 * std::f32::consts::TAU / 48000.0).sin()).collect();
        let input = AudioBuf::from_channels(vec![l.clone(), l], 48000);
        let mut p = crate::plugins::builtin::create(id, 48000.0).unwrap();
        p.activate(48000.0, 512).unwrap();
        for &(i, v) in set {
            let d = &crate::plugins::builtin::find(id).unwrap().params[i];
            p.set_param(i, ((v - d.min) / (d.max - d.min)) as f64);
        }
        let lat = p.latency();
        (p.process(&input, 0.5).unwrap().channels[0].clone(), lat)
    }

    /// Clampdown holds a signal 12 dB over its 0 dB ceiling at the ceiling, with its look-ahead
    /// reported; Pressbox turns a loud sine down and reports its 64-sample look-ahead.
    #[test]
    fn dynamics_engines() {
        let (out, lat) = sine_through("karvus.clampdown", &[], 4.0);
        let peak = out.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(peak <= 1.0 + 1e-6 && peak > 0.9, "limiter peak {peak}");
        assert_eq!(lat, (super::dynamics::tests_attack_samples(1115, 48000)));
        let tail = &out[24000..];
        let tail_peak = tail.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(tail_peak > 0.9, "settled at the ceiling, not crushed: {tail_peak}");

        // threshold -20 dB, ratio 4:1, hard knee: 0 dBFS in comes out around -15 dB
        let (out, lat) = sine_through("karvus.pressbox", &[(0, -200.0), (1, 40.0)], 1.0);
        assert_eq!(lat, 64);
        let rms = (out[24000..].iter().map(|x| x * x).sum::<f32>() / 24000.0).sqrt();
        let db = 20.0 * (rms * std::f32::consts::SQRT_2).log10();
        assert!((-18.0..-12.0).contains(&db), "compressed to {db} dB");
        let (_, lat) = sine_through("karvus.pressbox", &[(6, 0.0)], 1.0);
        assert_eq!(lat, 0);
    }

    /// Contour: band 4 (1 kHz by default) at +12 dB boosts a 1 kHz sine by 12 dB and leaves
    /// 100 Hz nearly alone, in plain and HQ mode.
    #[test]
    fn contour_peak() {
        let level = |id: &str, set: &[(usize, f32)], hz: f32| {
            let n = 48000;
            let l: Vec<f32> = (0..n).map(|i| 0.1 * (i as f32 * hz * std::f32::consts::TAU / 48000.0).sin()).collect();
            let input = AudioBuf::from_channels(vec![l.clone(), l], 48000);
            let mut p = crate::plugins::builtin::create(id, 48000.0).unwrap();
            p.activate(48000.0, 512).unwrap();
            for &(i, v) in set {
                let d = &crate::plugins::builtin::find(id).unwrap().params[i];
                p.set_param(i, ((v - d.min) / (d.max - d.min)) as f64);
            }
            let out = p.process(&input, 0.5).unwrap();
            let rms = (out.channels[0][24000..].iter().map(|x| x * x).sum::<f32>() / 24000.0).sqrt();
            20.0 * (rms * std::f32::consts::SQRT_2 / 0.1).log10()
        };
        for hq in [0.0, 1.0] {
            let at = level("karvus.contour", &[(9, 1200.0), (36, hq)], 1000.0);
            assert!((at - 12.0).abs() < 0.3, "hq {hq}: 1 kHz at {at} dB");
            let low = level("karvus.contour", &[(9, 1200.0), (36, hq)], 100.0);
            assert!(low.abs() < 0.5, "hq {hq}: 100 Hz at {low} dB");
        }
    }

    fn run_stereo(id: &str, set: &[(usize, f32)], l: Vec<f32>, r: Vec<f32>) -> Vec<Vec<f32>> {
        let input = AudioBuf::from_channels(vec![l, r], 48000);
        let mut p = crate::plugins::builtin::create(id, 48000.0).unwrap();
        p.activate(48000.0, 512).unwrap();
        for &(i, v) in set {
            let d = &crate::plugins::builtin::find(id).unwrap().params[i];
            p.set_param(i, ((v - d.min) / (d.max - d.min)) as f64);
        }
        p.process(&input, 0.5).unwrap().channels
    }

    /// Splay at +96 separation feeds 0.75 of the left into the right (after its fade-in), and
    /// Strike at its defaults passes a sine through (its split bands sum back to the input).
    #[test]
    fn splay_and_strike() {
        let n = 48000;
        let sine: Vec<f32> = (0..n).map(|i| 0.25 * (i as f32 * 440.0 * std::f32::consts::TAU / 48000.0).sin()).collect();
        let out = run_stereo("karvus.splay", &[(2, 96.0)], sine.clone(), vec![0.0; n]);
        let k = 30027;
        assert!(sine[k].abs() > 0.1);
        let ratio = out[1][k] / out[0][k];
        assert!((ratio - 0.75).abs() < 1e-4, "cross-feed {ratio}");
        let out = run_stereo("karvus.strike", &[], sine.clone(), sine.clone());
        let err = out[0][24000..].iter().zip(&sine[24000..]).fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(err < 0.01, "Strike at its defaults changed a sine by {err}");
    }

    /// Sway's square LFO on the pan swings the left level between windows; with the LFO off the
    /// level stays put. Bloodline distorts a sine (adds harmonics) without blowing up.
    #[test]
    fn sway_and_bloodline() {
        let n = 96000;
        let sine: Vec<f32> = (0..n).map(|i| 0.5 * (i as f32 * 440.0 * std::f32::consts::TAU / 48000.0).sin()).collect();
        let swing = |set: &[(usize, f32)]| {
            let out = run_stereo("karvus.sway", set, sine.clone(), sine.clone());
            let lv: Vec<f32> = out[0][..n].chunks(2400).map(|c| (c.iter().map(|x| x * x).sum::<f32>() / c.len() as f32).sqrt()).collect();
            let (lo, hi) = lv.iter().fold((f32::MAX, 0.0f32), |(a, b), &x| (a.min(x), b.max(x)));
            hi - lo
        };
        assert!(swing(&[(2, 2.0), (3, 1.0), (4, 128.0), (5, 50000.0)]) > 0.1, "LFO on the pan");
        let off = swing(&[]);
        assert!(off < 1e-3, "LFO off: {off}");
        let out = run_stereo("karvus.bloodline", &[(2, 8000.0), (3, 1.0)], sine.clone(), sine.clone());
        let tail = &out[0][48000..n];
        let peak = tail.iter().fold(0.0f32, |m, x| m.max(x.abs()));
        assert!(peak > 0.05 && peak <= 1.0, "overdrive peak {peak}");
        // a driven sine flattens: its crest factor falls below a sine's √2
        let rms = (tail.iter().map(|x| x * x).sum::<f32>() / tail.len() as f32).sqrt();
        assert!(peak / rms < 1.38, "crest {}", peak / rms);
    }

    /// An FL WaveShaper state (layout 3, map version 2) with these points (dt, level).
    fn ws_state(points: &[(f64, f64)]) -> Vec<u8> {
        let mut d = Vec::new();
        for v in [3i32, 128, 128, 128] {
            d.extend(v.to_le_bytes());
        }
        d.extend([0u8, 0]);
        d.extend(0i32.to_le_bytes());
        for v in [0i32, 2, points.len() as i32] {
            d.extend(v.to_le_bytes());
        }
        for &(dt, y) in points {
            d.extend(dt.to_le_bytes());
            d.extend(y.to_le_bytes());
            d.extend(0f32.to_le_bytes());
            d.extend([0u8; 4]);
        }
        d.extend([0u8; 24]);
        d.push(0);
        d
    }

    /// Bend's default curve passes a sine; an imported clip curve (0 -> 1 over the first half,
    /// then flat) doubles small levels and holds the rest at full scale, also through the
    /// project path (data block saved and loaded with the state).
    #[test]
    fn bend_curves() {
        let n = 48000;
        let sine: Vec<f32> = (0..n).map(|i| 0.5 * (i as f32 * 440.0 * std::f32::consts::TAU / 48000.0).sin()).collect();
        let out = run_stereo("karvus.bend", &[], sine.clone(), sine.clone());
        let err = out[0][..n].iter().zip(&sine).fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
        assert!(err < 2e-3, "identity curve error {err}");
        let rms = |v: &[f32]| (v.iter().map(|x| x * x).sum::<f32>() / v.len() as f32).sqrt();
        for os in 1..=4 {
            let out = run_stereo("karvus.bend", &[(3, os as f32), (4, 1.0), (5, 1.0), (6, 1.0)], sine.clone(), sine.clone());
            let (a, b) = (rms(&out[1][24000..n]), rms(&sine[24000..]));
            assert!((a / b - 1.0).abs() < 0.02, "oversampling {os}: level {a} vs {b}");
        }

        let st = ws_state(&[(0.0, 0.0), (0.5, 1.0), (0.5, 1.0)]);
        let (id, params) = super::from_state("Fruity WaveShaper", &st).unwrap();
        assert_eq!(id, "karvus.bend");
        assert_eq!(params, vec![128.0, 128.0, 128.0, 0.0, 0.0, 0.0, 0.0, 0.0]);
        let mut p = crate::plugins::builtin::create(id, 48000.0).unwrap();
        let saved = crate::plugins::builtin::state_with_data(&p.save_state().unwrap(), &super::data_from_state("Fruity WaveShaper", &st)).unwrap();
        assert!(p.load_state(&saved));
        let again = p.save_state().unwrap();
        let mut p = crate::plugins::builtin::create(id, 48000.0).unwrap();
        assert!(p.load_state(&again));
        p.activate(48000.0, 512).unwrap();
        let x: Vec<f32> = [0.25f32, -0.25, 0.8, -0.8].iter().flat_map(|&v| std::iter::repeat_n(v, 64)).collect();
        let input = AudioBuf::from_channels(vec![x.clone(), x], 48000);
        let y = p.process(&input, 0.0).unwrap().channels;
        for (k, want) in [0.5f32, -0.5, 1.0, -1.0].iter().enumerate() {
            let got = y[0][k * 64 + 32];
            assert!((got - want).abs() < 2e-3, "level {k}: {got} for {want}");
        }
    }
}
