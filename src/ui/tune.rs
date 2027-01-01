//! Tune tab: detect a sample's pitch and retune it to C5 (or anything) with full control.

use crate::ui::HintExt as _;
use super::layout::preview_apply;
use super::theme::*;
use super::widgets::{card, combo, section};
use crate::app::{App, TargetKind};
use crate::dsp::notes::{describe_hz, midi_to_hz, OctaveConvention, Scale, NOTE_NAMES};
use crate::dsp::pitch::PitchAlgo;
use crate::dsp::pitch_detect::{DetectAlgo, Summary};
use crate::dsp::resample::Interp;
use crate::dsp::stretch::StretchAlgo;
use crate::dsp::tune::{Correction, OctaveMode};
use egui::{RichText, Ui};

const FRAME_SIZES: [usize; 5] = [1024, 2048, 4096, 8192, 16384];

pub fn panel(app: &mut App, ui: &mut Ui) {
    if app.buf.is_empty() {
        ui.label("Open a sample to tune it.");
        return;
    }
    let conv = app.convention;
    let a4 = app.tune.settings.a4;
    let mut detect_changed = false;

    // ------------------------------------------------ detection
    section(ui, "1 · Detect pitch");
    card(ui, |ui| {
        let t = &mut app.tune;
        let d = &mut t.settings.detect;
        let mut ai = DetectAlgo::ALL.iter().position(|x| *x == d.algo).unwrap_or(0);
        ui.horizontal(|ui| {
            ui.label("Algorithm");
            let labels: Vec<&str> = DetectAlgo::ALL.iter().map(|a| a.label()).collect();
            if combo(ui, "det_algo", &mut ai, &labels) {
                d.algo = DetectAlgo::ALL[ai];
                detect_changed = true;
            }
        });
        ui.horizontal(|ui| {
            ui.label("Range");
            detect_changed |= ui.add(egui::DragValue::new(&mut d.min_hz).range(20.0..=2000.0).suffix(" Hz").speed(1.0)).changed();
            ui.label("to");
            detect_changed |= ui.add(egui::DragValue::new(&mut d.max_hz).range(60.0..=8000.0).suffix(" Hz").speed(5.0)).changed();
            for (lbl, lo, hi) in [("Bass", 30.0, 400.0), ("Voice", 70.0, 1100.0), ("Any", 40.0, 2500.0), ("High", 200.0, 5000.0)] {
                if ui.small_button(lbl).clicked() {
                    d.min_hz = lo;
                    d.max_hz = hi;
                    detect_changed = true;
                }
            }
        });
        egui::CollapsingHeader::new("Detection details").id_salt("detdetail").show(ui, |ui| {
            detect_changed |= ui.add(egui::Slider::new(&mut d.threshold, 0.02..=0.6).text("Threshold / strictness")).changed();
            detect_changed |= ui.add(egui::Slider::new(&mut d.gate_db, -90.0..=-10.0).text("Silence gate").suffix(" dB")).changed();
            let mut fi = FRAME_SIZES.iter().position(|x| *x == d.frame_size).unwrap_or(1);
            ui.horizontal(|ui| {
                ui.label("Frame");
                let labels: Vec<String> = FRAME_SIZES.iter().map(|x| x.to_string()).collect();
                let lr: Vec<&str> = labels.iter().map(|s| s.as_str()).collect();
                if combo(ui, "frame", &mut fi, &lr) {
                    d.frame_size = FRAME_SIZES[fi];
                    detect_changed = true;
                }
                ui.label("Hop");
                detect_changed |= ui.add(egui::DragValue::new(&mut d.hop).range(32..=4096)).changed();
            });
        });
        let mut si = Summary::ALL.iter().position(|x| *x == t.settings.summary).unwrap_or(0);
        ui.horizontal(|ui| {
            ui.label("Pitch of sample =");
            let labels: Vec<&str> = Summary::ALL.iter().map(|a| a.label()).collect();
            if combo(ui, "summary", &mut si, &labels) {
                t.settings.summary = Summary::ALL[si];
                detect_changed = true;
            }
        });
        ui.horizontal(|ui| {
            detect_changed |= ui.checkbox(&mut t.manual_source, "I know the pitch:").changed();
            ui.add_enabled_ui(t.manual_source, |ui| {
                detect_changed |= ui.add(egui::DragValue::new(&mut t.manual_hz).range(10.0..=10000.0).suffix(" Hz").speed(0.5)).changed();
                ui.label(RichText::new(describe_hz(t.manual_hz, a4, conv)).color(pal::text_dim()));
            });
        });
        if t.manual_source {
            ui.horizontal(|ui| {
                ui.label(RichText::new("nudge").color(pal::text_dim()));
                for (l, st) in [("-1 oct", -12.0), ("-1 st", -1.0), ("-10c", -0.1), ("+10c", 0.1), ("+1 st", 1.0), ("+1 oct", 12.0)] {
                    if ui.small_button(l).clicked() {
                        t.manual_hz *= 2f64.powf(st / 12.0);
                        detect_changed = true;
                    }
                }
            });
        }
        ui.horizontal(|ui| {
            if ui.button("Analyze").clicked() {
                detect_changed = true;
            }
            ui.checkbox(&mut t.show_contour, "Show contour");
        });
    });
    if detect_changed {
        app.analyze_tune();
    }

    // results
    app.sync_tune_target();
    if let Some(a) = app.tune.analysis.as_mut() {
        if let Some(src) = a.source_hz {
            let tgt = app.tune.settings.target_for(src);
            a.target_hz = Some(tgt);
            a.ratio = tgt / src;
        }
    }
    card(ui, |ui| match &app.tune.analysis {
        Some(a) => match a.source_hz {
            Some(h) => {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("Detected").color(pal::text_dim()));
                    ui.label(RichText::new(describe_hz(h, a4, conv)).size(ts(22.0)).strong().color(pal::contour()));
                    ui.label(RichText::new(format!("{h:.2} Hz")).monospace());
                });
                ui.label(RichText::new(format!("voiced {:.0}% of frames", a.track.voiced_ratio() * 100.0)).color(pal::text_dim()).small());
                if let Some(t) = a.target_hz {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("Target").color(pal::text_dim()));
                        ui.label(RichText::new(describe_hz(t, a4, conv)).size(ts(22.0)).strong().color(pal::target()));
                        ui.label(RichText::new(format!("{t:.2} Hz")).monospace());
                    });
                    let st = a.shift_semitones();
                    ui.label(RichText::new(format!("Shift {:+.2} semitones ({:+.0} cents), ratio {:.4}", st, st * 100.0, a.ratio)).strong());
                }
            }
            None => {
                ui.label(RichText::new("No stable pitch found.").color(pal::warn()));
                ui.label(RichText::new("Try another algorithm, widen the range, lower the gate, or enter the pitch manually.").small().color(pal::text_dim()));
            }
        },
        None => {
            ui.label("Press Analyze.");
        }
    });

    // ------------------------------------------------ target
    section(ui, "2 · Target");
    card(ui, |ui| {
        let t = &mut app.tune;
        ui.horizontal(|ui| {
            ui.selectable_value(&mut t.kind, TargetKind::Note, "Note");
            ui.selectable_value(&mut t.kind, TargetKind::Scale, "Nearest in scale");
            ui.selectable_value(&mut t.kind, TargetKind::Hz, "Frequency");
        });
        match t.kind {
            TargetKind::Note => {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing.x = 3.0;
                    for (i, n) in NOTE_NAMES.iter().enumerate() {
                        let black = n.contains('#');
                        let b = egui::Button::new(RichText::new(*n).monospace().color(if black { pal::text_dim() } else { pal::text() }))
                            .selected(t.pitch_class == i)
                            .min_size(egui::vec2(28.0, 22.0));
                        if ui.add(b).clicked() {
                            t.pitch_class = i;
                        }
                    }
                });
                ui.horizontal(|ui| {
                    ui.label("Octave");
                    ui.add(egui::DragValue::new(&mut t.octave).range(-2..=10));
                    let midi = conv.note_to_midi(t.pitch_class, t.octave);
                    ui.label(RichText::new(format!("= {} · {:.2} Hz · MIDI {}", conv.midi_to_name(midi), midi_to_hz(midi as f64, a4), midi)).color(pal::target()));
                });
                ui.horizontal(|ui| {
                    ui.label(RichText::new("presets").color(pal::text_dim()));
                    for (pc, oct_fl) in [(0usize, 5i32), (0, 4), (0, 6), (9, 4), (2, 5), (4, 5), (5, 5), (7, 5)] {
                        let midi = OctaveConvention::FlStudio.note_to_midi(pc, oct_fl);
                        if ui.small_button(conv.midi_to_name(midi)).clicked() {
                            t.pitch_class = pc;
                            t.octave = conv.midi_octave(midi);
                        }
                    }
                });
            }
            TargetKind::Scale => {
                let mut si = Scale::ALL.iter().position(|s| *s == t.scale).unwrap_or(0);
                ui.horizontal(|ui| {
                    ui.label("Scale");
                    let labels: Vec<&str> = Scale::ALL.iter().map(|s| s.label()).collect();
                    if combo(ui, "scale", &mut si, &labels) {
                        t.scale = Scale::ALL[si];
                    }
                    ui.label("Root");
                    combo(ui, "scale_root", &mut t.scale_root, &NOTE_NAMES);
                });
                ui.label(RichText::new("Snaps to the closest note of the scale. With \"Flatten\" every frame snaps separately (autotune).").small().color(pal::text_dim()));
            }
            TargetKind::Hz => {
                ui.horizontal(|ui| {
                    ui.add(egui::DragValue::new(&mut t.custom_hz).range(10.0..=20000.0).suffix(" Hz").speed(0.5));
                    ui.label(RichText::new(describe_hz(t.custom_hz, a4, conv)).color(pal::text_dim()));
                });
            }
        }
        if t.kind != TargetKind::Scale {
            let mut oi = OctaveMode::ALL.iter().position(|m| *m == t.settings.octave_mode).unwrap_or(0);
            ui.horizontal(|ui| {
                ui.label("Octave handling");
                let labels: Vec<&str> = OctaveMode::ALL.iter().map(|m| m.label()).collect();
                if combo(ui, "octmode", &mut oi, &labels) {
                    t.settings.octave_mode = OctaveMode::ALL[oi];
                }
            });
        }
        ui.add(egui::Slider::new(&mut t.settings.cents_offset, -100.0..=100.0).text("Fine offset").suffix(" c"));
        ui.horizontal(|ui| {
            ui.label("A4 =");
            ui.add(egui::DragValue::new(&mut t.settings.a4).range(400.0..=480.0).suffix(" Hz").speed(0.1));
            if ui.small_button("440").clicked() {
                t.settings.a4 = 440.0;
            }
            if ui.small_button("432").clicked() {
                t.settings.a4 = 432.0;
            }
        });
        ui.horizontal(|ui| {
            if ui.toggle_value(&mut t.ref_tone, "Reference tone").hint("Plays a sine at the target pitch so you can tune by ear").changed() {}
            if let Some(p) = &app.player {
                let mut v = p.state.lock().tone_volume;
                if ui.add(egui::Slider::new(&mut v, 0.0..=0.5).show_value(false)).changed() {
                    p.state.lock().tone_volume = v;
                }
            }
        });
    });

    // ------------------------------------------------ correction
    section(ui, "3 · How to tune");
    card(ui, |ui| {
        let s = &mut app.tune.settings;
        super::wrapped(ui, |ui| {
            ui.selectable_value(&mut s.correction, Correction::Static, "Static shift").hint("One fixed transposition: keeps slides/vibrato, like a sampler's pitch knob");
            ui.selectable_value(&mut s.correction, Correction::Flatten, "Flatten (autotune)").hint("Correct every frame toward the target: robotic/T-Pain at fast retune");
            ui.selectable_value(&mut s.correction, Correction::Vocoder, "Vocoder").hint("Analyse with the WORLD vocoder and resynthesise at the target pitch: very clean on voices and held notes");
            ui.selectable_value(&mut s.correction, Correction::RootNoteOnly, "Root note only").hint("Don't change audio, just store the detected root note in the WAV");
        });
        if s.correction == Correction::Flatten {
            ui.add(egui::Slider::new(&mut s.strength, 0.0..=1.0).text("Strength"));
            ui.add(egui::Slider::new(&mut s.retune_ms, 0.0..=500.0).text("Retune speed").suffix(" ms").logarithmic(true).smallest_positive(1.0));
            ui.add(egui::Slider::new(&mut s.keep_vibrato, 0.0..=1.0).text("Keep vibrato"));
            if !s.pitch.algo.supports_varying() {
                ui.label(RichText::new("This algorithm can't vary over time; the average correction is used. Use Spectral, PSOLA or Resample for real flattening.").small().color(pal::warn()));
            }
        }
        if s.correction == Correction::Vocoder {
            vocoder_ui(ui, s);
        } else if s.correction != Correction::RootNoteOnly {
            pitch_algo_ui(ui, &mut s.pitch, "tune");
        }
    });

    // ------------------------------------------------ go
    ui.add_space(6.0);
    ui.checkbox(&mut app.tune.write_root, "Write root note into WAV on save (smpl chunk: FL Studio, DecentSampler, Kontakt…)");
    if app.tune.settings.correction == Correction::RootNoteOnly {
        if ui.button("Set root note to detected pitch").clicked() {
            if let Some(h) = app.tune.analysis.as_ref().and_then(|a| a.source_hz) {
                let m = crate::dsp::notes::hz_to_midi(h, a4);
                let n = m.round();
                app.push_undo("Set root note");
                app.meta.root_note = Some(n.clamp(0.0, 127.0) as u8);
                app.meta.fine_cents = ((m - n) * 100.0) as f32;
                app.dirty = true;
                app.status = format!("Root note set to {}", conv.midi_to_name(n as i32));
            }
        }
    } else if let Some(t) = preview_apply(ui, app.job.is_some()) {
        app.run_tune(t);
    }
    super::tune_clean::panel(app, ui);
    super::tune_export::panel(app, ui);
}

fn vocoder_ui(ui: &mut Ui, s: &mut crate::dsp::tune::TuneSettings) {
    use crate::dsp::world::{Engine, Voicing};
    let v = &mut s.vocoder;
    let mut ei = Engine::ALL.iter().position(|e| *e == v.engine).unwrap_or(0);
    ui.horizontal(|ui| {
        ui.label("Engine");
        let labels: Vec<&str> = Engine::ALL.iter().map(|e| e.label()).collect();
        if combo(ui, "voc_engine", &mut ei, &labels) {
            v.engine = Engine::ALL[ei];
        }
    });
    ui.label(RichText::new(match v.engine {
        Engine::Hard => "Every voiced frame lands exactly on the target: perfectly flat.",
        Engine::Soft => "Pulls the pitch toward the target by Strength, gliding at the retune speed; vibrato kept as set.",
        Engine::VocalTract => "Soft retune where the low formants follow the pitch change a little (Warp), like a real voice.",
        Engine::Hnm => "Vocal-tract retune resynthesised as harmonics plus shaped noise: airy, smooth.",
    }).small().color(pal::text_dim()));
    let default_voicing = v.engine.default_voicing();
    let mut vi = match v.voicing { None => 0, Some(x) => 1 + Voicing::ALL.iter().position(|y| *y == x).unwrap_or(0) };
    ui.horizontal(|ui| {
        ui.label("Voicing");
        let mut labels = vec![format!("Default ({})", default_voicing.label())];
        labels.extend(Voicing::ALL.iter().map(|x| x.label().to_string()));
        let refs: Vec<&str> = labels.iter().map(|s| s.as_str()).collect();
        if combo(ui, "voc_voicing", &mut vi, &refs) {
            v.voicing = if vi == 0 { None } else { Some(Voicing::ALL[vi - 1]) };
        }
    });
    if v.engine != Engine::Hard {
        ui.add(egui::Slider::new(&mut s.strength, 0.0..=1.0).text("Strength"));
        ui.add(egui::Slider::new(&mut s.retune_ms, 0.0..=500.0).text("Retune speed").suffix(" ms").logarithmic(true).smallest_positive(1.0));
        ui.add(egui::Slider::new(&mut s.keep_vibrato, 0.0..=1.0).text("Keep vibrato"));
    }
    let v = &mut s.vocoder;
    match v.engine {
        Engine::Hard | Engine::Soft => {
            ui.add(egui::Slider::new(&mut v.formant_cents, -1200.0..=1200.0).text("Formant shift").suffix(" c")).hint("0 keeps the formants where they are (no chipmunk)");
        }
        Engine::VocalTract => {
            ui.add(egui::Slider::new(&mut v.beta, 0.0..=1.0).text("Warp")).hint("How much the formants below 3 kHz follow the pitch change");
        }
        Engine::Hnm => {}
    }
    ui.add(egui::Slider::new(&mut v.breath, 0.0..=5.0).text("Breathiness")).hint("1 = unchanged, 0 = fully periodic (no air), above 1 more air");
    ui.add(egui::Slider::new(&mut v.hf_bias, 0.0..=1.0).text("Breath: highs only")).hint("0 changes the air at every frequency, 1 only above about 1.5 kHz");
}

/// Shared pitch-algorithm editor (used by Tune and Stretch/Pitch tabs).
pub fn pitch_algo_ui(ui: &mut Ui, p: &mut crate::dsp::pitch::PitchParams, id: &str) {
    let mut ai = PitchAlgo::ALL.iter().position(|a| *a == p.algo).unwrap_or(0);
    ui.horizontal(|ui| {
        ui.label("Pitch algorithm");
        let labels: Vec<&str> = PitchAlgo::ALL.iter().map(|a| a.label()).collect();
        if combo(ui, &format!("{id}_palgo"), &mut ai, &labels) {
            p.algo = PitchAlgo::ALL[ai];
        }
    });
    pitch_params_ui(ui, p, id);
}

/// Settings of the chosen pitch algorithm (without the algorithm selector).
pub fn pitch_params_ui(ui: &mut Ui, p: &mut crate::dsp::pitch::PitchParams, id: &str) {
    match p.algo {
        PitchAlgo::Resample => interp_ui(ui, &mut p.interp, id),
        PitchAlgo::StretchResample => {
            stretch_algo_ui(ui, &mut p.stretch, &format!("{id}_sr"));
            interp_ui(ui, &mut p.interp, id);
        }
        PitchAlgo::Spectral => {
            fft_ui(ui, &mut p.fft_size, &format!("{id}_fft"));
            ui.checkbox(&mut p.preserve_formants, "Preserve formants (no chipmunk)");
            ui.add(egui::Slider::new(&mut p.formant_shift, -24.0..=24.0).text("Formant shift").suffix(" st"));
        }
        PitchAlgo::Psola => {
            ui.add(egui::Slider::new(&mut p.formant_shift, -12.0..=12.0).text("Formant shift").suffix(" st"));
            ui.label(RichText::new("PSOLA follows the detected pitch: set the detection range to fit the sample.").small().color(pal::text_dim()));
        }
        PitchAlgo::RubberBand => {
            ui.checkbox(&mut p.preserve_formants, "Preserve formants");
            ui.add(egui::Slider::new(&mut p.formant_shift, -24.0..=24.0).text("Formant shift").suffix(" st"));
            rb_ui(ui, &mut p.stretch.rb, id);
        }
        PitchAlgo::Signalsmith => {
            ui.checkbox(&mut p.preserve_formants, "Preserve formants");
            ui.add(egui::Slider::new(&mut p.formant_shift, -24.0..=24.0).text("Formant shift").suffix(" st"));
        }
        PitchAlgo::Bungee => {}
        PitchAlgo::Harmonic | PitchAlgo::ZeroPadded => {
            ui.checkbox(&mut p.preserve_formants, "Preserve formants (no chipmunk)");
        }
        PitchAlgo::VoiceWorld | PitchAlgo::VoiceHarmonics | PitchAlgo::VoiceFilter | PitchAlgo::VoiceClear | PitchAlgo::LiveGrains | PitchAlgo::LiveFilter => {
            ui.add(egui::Slider::new(&mut p.formant_shift, -12.0..=12.0).text("Formant shift").suffix(" st")).hint("Up: a smaller, younger voice; down: a bigger one. The pitch stays");
            if matches!(p.algo, PitchAlgo::VoiceWorld | PitchAlgo::VoiceHarmonics) {
                ui.add(egui::Slider::new(&mut p.breath, 0.0..=3.0).text("Breath")).hint("1 = as it was, 0 = none, more = whispery");
            }
            if p.algo == PitchAlgo::VoiceClear {
                rb_ui(ui, &mut p.stretch.rb, id);
            }
        }
        PitchAlgo::FrequencyShift => {
            ui.label(RichText::new("Moves every partial by the same Hz amount: the fundamental lands on target, harmonics go inharmonic (metallic).").small().color(pal::text_dim()));
        }
    }
}

pub fn interp_ui(ui: &mut Ui, it: &mut Interp, id: &str) {
    let mut ii = Interp::ALL.iter().position(|x| x == it).unwrap_or(3);
    ui.horizontal(|ui| {
        ui.label("Interpolation");
        let labels: Vec<&str> = Interp::ALL.iter().map(|a| a.label()).collect();
        // (its names are long for a narrow column)
        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Truncate);
        if combo(ui, &format!("{id}_interp"), &mut ii, &labels) {
            *it = Interp::ALL[ii];
        }
    });
}

pub fn fft_ui(ui: &mut Ui, n: &mut usize, id: &str) {
    const SIZES: [usize; 7] = [512, 1024, 2048, 4096, 8192, 16384, 32768];
    let mut i = SIZES.iter().position(|x| x == n).unwrap_or(2);
    ui.horizontal(|ui| {
        ui.label("FFT size");
        let labels: Vec<String> = SIZES.iter().map(|x| x.to_string()).collect();
        let lr: Vec<&str> = labels.iter().map(|s| s.as_str()).collect();
        if combo(ui, id, &mut i, &lr) {
            *n = SIZES[i];
        }
    })
    .response
    .hint("Smaller: tighter timing. Larger: smoother tone");
}

pub fn stretch_algo_ui(ui: &mut Ui, p: &mut crate::dsp::stretch::StretchParams, id: &str) {
    let mut ai = StretchAlgo::ALL.iter().position(|a| *a == p.algo).unwrap_or(0);
    ui.horizontal(|ui| {
        ui.label("Stretch algorithm");
        let labels: Vec<&str> = StretchAlgo::ALL.iter().map(|a| a.label()).collect();
        if combo(ui, &format!("{id}_salgo"), &mut ai, &labels) {
            p.algo = StretchAlgo::ALL[ai];
        }
    });
    stretch_params_ui(ui, p, id);
}

/// Settings of the chosen stretch algorithm (without the algorithm selector).
pub fn stretch_params_ui(ui: &mut Ui, p: &mut crate::dsp::stretch::StretchParams, id: &str) {
    match p.algo {
        StretchAlgo::Resample => interp_ui(ui, &mut p.interp, id),
        StretchAlgo::Ola | StretchAlgo::Wsola => {
            ui.add(egui::Slider::new(&mut p.window_ms, 5.0..=200.0).text("Window").suffix(" ms").logarithmic(true));
            if p.algo == StretchAlgo::Wsola {
                ui.add(egui::Slider::new(&mut p.jitter, 0.05..=1.0).text("Search range"));
            }
        }
        StretchAlgo::PhaseVocoder | StretchAlgo::PhaseLocked | StretchAlgo::PvTransient => {
            fft_ui(ui, &mut p.fft_size, &format!("{id}_fft"));
            let mut ov = p.overlap as u32;
            if ui.add(egui::Slider::new(&mut ov, 2..=16).text("Overlap")).changed() {
                p.overlap = ov as usize;
            }
            if p.algo == StretchAlgo::PvTransient {
                ui.add(egui::Slider::new(&mut p.transient, 0.0..=1.0).text("Sensitivity")).hint("How easily a sound counts as a hit, which is kept sharp");
            }
        }
        StretchAlgo::PaulStretch => {
            fft_ui(ui, &mut p.fft_size, &format!("{id}_fft"));
            ui.label(RichText::new("Bigger FFT = smoother, more smeared. Use 8192+ for pads.").small().color(pal::text_dim()));
        }
        StretchAlgo::RubberBand => rb_ui(ui, &mut p.rb, id),
        StretchAlgo::Signalsmith | StretchAlgo::Bungee => {}
        StretchAlgo::Cyclic => {
            ui.add(egui::Slider::new(&mut p.window_ms, 5.0..=300.0).text("Cycle").suffix(" ms").logarithmic(true)).hint("Short cycles buzz, long ones stutter");
        }
        StretchAlgo::HitsTone | StretchAlgo::MultiRes => {
            fft_ui(ui, &mut p.fft_size, &format!("{id}_fft"));
            ui.add(egui::Slider::new(&mut p.transient, 0.0..=1.0).text("Sensitivity")).hint("How easily a sound counts as a hit, which is kept sharp");
        }
        StretchAlgo::Slices => {
            ui.add(egui::Slider::new(&mut p.transient, 0.0..=1.0).text("Sensitivity")).hint("Higher finds more places to cut");
        }
        StretchAlgo::VoiceWorld => {
            ui.label(RichText::new("Takes the voice apart into pitch, throat and breath: smooth at any length.").small().color(pal::text_dim()));
        }
        StretchAlgo::VoiceGrains => {
            ui.label(RichText::new("One grain per wave of the voice, following its pitch.").small().color(pal::text_dim()));
        }
        StretchAlgo::VoiceSpeech => {
            ui.add(egui::Slider::new(&mut p.window_ms, 10.0..=100.0).text("Window").suffix(" ms"));
            ui.label(RichText::new("The vowels take the change, like a person speaking slowly. The video keeps an even speed.").small().color(pal::text_dim()));
        }
        StretchAlgo::Psola => {
            ui.label(RichText::new("Grains follow the sound's own pitch period: best on held, pitched notes.").small().color(pal::text_dim()));
        }
        StretchAlgo::Granular => {
            ui.add(egui::Slider::new(&mut p.window_ms, 5.0..=500.0).text("Grain size").suffix(" ms").logarithmic(true));
            let mut ov = p.overlap as u32;
            if ui.add(egui::Slider::new(&mut ov, 2..=16).text("Density")).changed() {
                p.overlap = ov as usize;
            }
            ui.add(egui::Slider::new(&mut p.jitter, 0.0..=1.0).text("Jitter"));
        }
    }
}

/// Every Rubber Band option.
pub fn rb_ui(ui: &mut Ui, o: &mut crate::dsp::rubberband::RbOptions, id: &str) {
    use crate::dsp::rubberband::*;
    if !available() {
        ui.label(egui::RichText::new("The Rubber Band library isn't installed: Karvus's own phase vocoder is used instead, and these options do nothing.").small().color(pal::text_dim()));
    }
    ui.horizontal(|ui| {
        ui.label("Engine");
        ui.selectable_value(&mut o.finer, true, "R3 finer").hint("Best quality, slower");
        ui.selectable_value(&mut o.finer, false, "R2 faster").hint("Classic engine, with options for transients, detector and phase");
    });
    let mut pm = o.pitch_mode;
    ui.horizontal(|ui| {
        ui.label("Pitch mode");
        if combo(ui, &format!("{id}_rbpm"), &mut pm, &PITCH_MODES) {
            o.pitch_mode = pm;
        }
    });
    let mut w = o.window;
    ui.horizontal(|ui| {
        ui.label("Window");
        if combo(ui, &format!("{id}_rbwin"), &mut w, &WINDOWS) {
            o.window = w;
        }
    });
    if !o.finer {
        let mut t = o.transients;
        ui.horizontal(|ui| {
            ui.label("Transients");
            if combo(ui, &format!("{id}_rbtr"), &mut t, &TRANSIENTS) {
                o.transients = t;
            }
        });
        let mut d = o.detector;
        ui.horizontal(|ui| {
            ui.label("Detector");
            if combo(ui, &format!("{id}_rbdet"), &mut d, &DETECTORS) {
                o.detector = d;
            }
        });
        ui.horizontal_wrapped(|ui| {
            ui.checkbox(&mut o.phase_independent, "Independent phase").hint("Looser, more 'phasey'");
            ui.checkbox(&mut o.smoothing, "Smoothing");
        });
    }
    ui.horizontal_wrapped(|ui| {
        ui.checkbox(&mut o.preserve_formants, "Preserve formants");
        ui.checkbox(&mut o.channels_together, "Channels together").hint("Process left and right together");
    });
}
