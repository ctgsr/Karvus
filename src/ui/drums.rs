use crate::ui::HintExt as _;
use super::theme::*;
use super::widgets::{card, section};
use crate::app::{App, Tab};
use crate::audio::{save_wav, AudioBuf, SampleMeta};
use crate::dsp::effects::EffectType;
use crate::dsp::fft::{hann, Fft, C32};
use egui::{RichText, Ui};

pub fn panel(app: &mut App, ui: &mut Ui) {
    if app.buf.is_empty() {
        ui.label("Open a drum sample or loop, or build a kit from files.");
        super::kit_ui::panel(app, ui);
        return;
    }
    section(ui, "One-click drum fixes");
    card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            let fixes: [(&str, &str, EffectType, Option<Vec<f32>>); 10] = [
                ("Trim silence", "Cut silence at both ends", EffectType::TrimSilence, Some(vec![-55.0, 0.0, 1.0])),
                ("Normalize", "Peak to -0.3 dB", EffectType::Normalize, None),
                ("Punch", "Transient shaper +6 dB attack", EffectType::TransientShaper, Some(vec![6.0, -2.0, 15.0])),
                ("Tighten", "Shorter decay via amp envelope", EffectType::Envelope, Some(vec![0.0, 20.0, 180.0, 0.0, 0.0, 1.0])),
                ("Kick drop", "Pitch envelope +12 -> 0 st over 80 ms", EffectType::PitchEnvelope, Some(vec![12.0, 0.0, 80.0, 1.0, 3.0])),
                ("Snap fade", "5 ms fade out at the end", EffectType::FadeOut, Some(vec![5.0, 0.0])),
                ("Declick start", "1 ms fade in", EffectType::FadeIn, Some(vec![1.0, 0.0])),
                ("Crunch", "8-bit / ÷4 bitcrush", EffectType::Bitcrusher, Some(vec![8.0, 4.0, 0.0])),
                ("Saturate", "Warm tanh saturation", EffectType::Distortion, Some(vec![0.0, 9.0, -6.0, 1.0])),
                ("Reverse", "Reverse", EffectType::Reverse, None),
            ];
            for (l, tip, ty, v) in fixes {
                if ui.button(l).hint(tip).clicked() {
                    app.quick_effect(ty, v);
                }
            }
        });
        ui.horizontal(|ui| {
            if ui.button("Tune this drum…").hint("Drums: use Harmonic Product Spectrum and the most common note").clicked() {
                app.tune.settings.detect.algo = crate::dsp::pitch_detect::DetectAlgo::Hps;
                app.tune.settings.summary = crate::dsp::pitch_detect::Summary::MostCommonNote;
                app.tune.settings.detect.min_hz = 30.0;
                app.tune.settings.detect.max_hz = 1200.0;
                app.analyze_tune();
                app.tab = Tab::Tune;
            }
        });
    });

    section(ui, "Hit detection & slicing");
    card(ui, |ui| {
        ui.add(egui::Slider::new(&mut app.drums.sensitivity, 0.0..=1.0).text("Sensitivity"));
        ui.add(egui::Slider::new(&mut app.drums.min_gap_ms, 10.0..=500.0).text("Min gap").suffix(" ms"));
        ui.horizontal(|ui| {
            if ui.button("Detect hits").clicked() {
                app.drums.onsets = detect_onsets(&app.buf, app.drums.sensitivity, app.drums.min_gap_ms);
                app.drums.onsets_gen = app.generation;
                app.status = format!("Found {} hits", app.drums.onsets.len());
            }
            if !app.drums.onsets.is_empty() && ui.button("Clear").clicked() {
                app.drums.onsets.clear();
            }
        });
        let valid = app.drums.onsets_gen == app.generation && !app.drums.onsets.is_empty();
        if valid {
            ui.label(format!("{} hits", app.drums.onsets.len()));
            ui.horizontal_wrapped(|ui| {
                let n = app.drums.onsets.len();
                for i in 0..n {
                    if ui.small_button(format!("{}", i + 1)).hint("Select this hit").clicked() {
                        let s = app.drums.onsets[i];
                        let e = app.drums.onsets.get(i + 1).copied().unwrap_or(app.buf.len());
                        app.selection = Some((s, e));
                        app.play();
                    }
                }
            });
            if ui.button("Export every hit as WAV…").clicked() {
                export_slices(app);
            }
        }
    });
    super::kit_ui::panel(app, ui);
}

fn export_slices(app: &mut App) {
    let Some(dir) = rfd::FileDialog::new().pick_folder() else { return };
    let stem = app.path.as_ref().and_then(|p| p.file_stem()).map(|s| s.to_string_lossy().to_string()).unwrap_or("slice".into());
    let mut n = 0;
    let ons = app.drums.onsets.clone();
    for (i, &s) in ons.iter().enumerate() {
        let e = ons.get(i + 1).copied().unwrap_or(app.buf.len());
        let slice: AudioBuf = app.buf.slice(s, e);
        let p = dir.join(format!("{stem}_{:02}.wav", i + 1));
        if save_wav(&p, &slice, app.export_format, &SampleMeta::default()).is_ok() {
            n += 1;
        }
    }
    app.status = format!("Exported {n} slices to {}", dir.display());
}

/// Spectral-flux onset detector with adaptive threshold.
pub fn detect_onsets(buf: &AudioBuf, sensitivity: f32, min_gap_ms: f32) -> Vec<usize> {
    let x = buf.mono();
    let n = 1024;
    let hop = 256;
    let win = hann(n);
    let mut fft = Fft::new(n);
    let mut spec = vec![C32::new(0.0, 0.0); fft.bins()];
    let mut prev = vec![0.0f32; fft.bins()];
    let mut flux = Vec::new();
    let mut frame = vec![0.0f32; n];
    let mut pos = 0usize;
    while pos < x.len() {
        for i in 0..n {
            frame[i] = x.get(pos + i).copied().unwrap_or(0.0) * win[i];
        }
        fft.forward(&frame, &mut spec);
        let mut f = 0.0;
        for (b, c) in spec.iter().enumerate() {
            let m = (1.0 + 100.0 * c.norm()).ln();
            f += (m - prev[b]).max(0.0);
            prev[b] = m;
        }
        flux.push(f);
        pos += hop;
    }
    let maxf = flux.iter().cloned().fold(0.0f32, f32::max).max(1e-9);
    let k = 1.0 + (1.0 - sensitivity) * 2.5;
    let delta = (1.0 - sensitivity) * 0.15 * maxf + 0.01 * maxf;
    let gap = (min_gap_ms / 1000.0 * buf.sample_rate as f32 / hop as f32).max(1.0) as usize;
    let mut out = Vec::new();
    let mut last: Option<usize> = None;
    for i in 0..flux.len() {
        let lo = i.saturating_sub(8);
        let hi = (i + 3).min(flux.len());
        let local_mean = flux[lo..hi].iter().sum::<f32>() / (hi - lo) as f32;
        let is_peak = (lo..hi).all(|j| flux[j] <= flux[i]);
        if is_peak && flux[i] > local_mean * k + delta {
            if last.map(|l| i - l >= gap).unwrap_or(true) {
                // move back a little to catch the very start of the hit
                let s = (i * hop).saturating_sub(hop);
                out.push(s.min(x.len()));
                last = Some(i);
            }
        }
    }
    let _ = pal::text_dim();
    let _ = RichText::new("");
    out
}
