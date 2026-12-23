//! Render window: one place to render the song to a file, as video with its audio or as
//! audio only, with the format, quality, range and output file.

use crate::ui::HintExt as _;
use crate::app::App;
use crate::daw::render::{AudioFormat, Quality, Range, RenderSettings, StemContent, VideoFormat, What, BITRATES};
use crate::ui::theme::*;
use egui::{RichText, Ui};
use std::sync::atomic::Ordering;

const LABEL_W: f32 = 74.0;

/// Buttons side by side, one of them selected.
fn segmented<T: Copy + PartialEq>(ui: &mut Ui, v: &mut T, opts: &[(T, &str)]) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 2.0;
        for (x, l) in opts {
            if ui.add(egui::Button::new(*l).selected(*v == *x).min_size(egui::vec2(0.0, 22.0))).clicked() && *v != *x {
                *v = *x;
                changed = true;
            }
        }
    });
    changed
}

fn combo<T: Copy + PartialEq>(ui: &mut Ui, id: &str, v: &mut T, all: &[T], label: impl Fn(T) -> String) {
    egui::ComboBox::from_id_salt(id).selected_text(label(*v)).width(ui.available_width().min(240.0)).show_ui(ui, |ui| {
        for x in all {
            ui.selectable_value(v, *x, label(*x));
        }
    });
}

/// A row: dim label on the left, the controls after it.
fn row(ui: &mut Ui, label: &str, add: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.allocate_ui_with_layout(egui::vec2(LABEL_W, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_min_width(LABEL_W);
            ui.label(RichText::new(label).color(pal::text_dim()));
        });
        add(ui);
    });
}

pub(super) fn heading(ui: &mut Ui, t: &str) {
    ui.add_space(8.0);
    ui.label(RichText::new(t).strong().color(pal::accent()));
    ui.add_space(2.0);
}

const SIZES: [(u32, u32, &str); 7] = [
    (1280, 720, "1280×720 (720p)"),
    (1920, 1080, "1920×1080 (1080p)"),
    (2560, 1440, "2560×1440 (1440p)"),
    (854, 480, "854×480"),
    (1080, 1080, "1080×1080 square"),
    (1080, 1920, "1080×1920 vertical"),
    (720, 1280, "720×1280 vertical"),
];

pub fn view(app: &mut App, ui: &mut Ui) {
    let d = &mut app.daw;
    let (a, b) = d.render_range();
    let tempo = d.project.tempo();
    let secs = tempo.dur(a, b.max(a));
    let snap = crate::video::snap::VideoSnap::build(&d.project);
    let has_video = !snap.layers.is_empty() || snap.film.is_some();
    drop(snap);
    let running = d.render.is_some();
    let project_name = d.project.name.clone();
    let project_path = d.project.path.clone();

    let mut share = None;
    egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| {
        ui.add_enabled_ui(!running, |ui| {
            let s: &mut RenderSettings = &mut d.project.render;
            row(ui, "Render", |ui| {
                segmented(ui, &mut s.what, &[(What::Video, "Video + audio"), (What::Audio, "Audio only")]);
            });
            row(ui, "Range", |ui| {
                segmented(ui, &mut s.range, &[(Range::Song, "Whole song"), (Range::Loop, "Loop region")]);
            });
            let first = tempo.bar_at(a).0 + 1;
            let (lb, ls) = tempo.bar_at(b);
            let last = (if b - ls > 1e-6 { lb + 1 } else { lb }).max(first);
            let bars = if last > first { format!("bars {first}–{last}") } else { format!("bar {first}") };
            row(ui, "", |ui| {
                let tail = if s.range == Range::Song { " + 2 s tail" } else { "" };
                ui.label(RichText::new(format!("{bars} · {secs:.1} s{tail}")).small().color(pal::text_dim()));
            });

            if s.what == What::Video {
                heading(ui, "Picture");
                if !has_video {
                    ui.label(RichText::new("Nothing sends video yet, so the picture will be the background only. Load a video into an instrument first.").small().color(pal::warn()));
                }
                row(ui, "Format", |ui| combo(ui, "r_vfmt", &mut s.video, &VideoFormat::ALL, |v| v.label().into()));
                if matches!(s.video, VideoFormat::Mp4H264 | VideoFormat::Mp4H265) && crate::settings::get().video_hw_encode {
                    crate::video::hwenc::probe_soon();
                    let note = match crate::video::hwenc::found_now() {
                        None => "Looking for a hardware encoder…".to_string(),
                        Some(f) => match if s.video == VideoFormat::Mp4H265 { f.hevc } else { f.h264 } {
                            Some(hw) => format!("Encoded on the graphics card ({})", hw.label()),
                            None => "No hardware encoder: encoded in software".to_string(),
                        },
                    };
                    row(ui, "", |ui| {
                        ui.label(RichText::new(note).small().color(pal::text_dim()));
                    });
                }
                let v = &mut d.project.video;
                let cur = SIZES.iter().find(|x| x.0 == v.width && x.1 == v.height).map(|x| x.2.to_string()).unwrap_or(format!("{}×{}", v.width, v.height));
                row(ui, "Size", |ui| {
                    egui::ComboBox::from_id_salt("r_size").selected_text(cur).width(150.0).show_ui(ui, |ui| {
                        for (w, h, l) in SIZES {
                            if ui.selectable_label(v.width == w && v.height == h, l).clicked() {
                                v.width = w;
                                v.height = h;
                            }
                        }
                    });
                    ui.label(RichText::new("fps").color(pal::text_dim()));
                    egui::ComboBox::from_id_salt("r_fps").width(46.0).selected_text(v.fps.to_string()).show_ui(ui, |ui| {
                        for f in [24, 25, 30, 50, 60] {
                            ui.selectable_value(&mut v.fps, f, f.to_string());
                        }
                    });
                });
                row(ui, "Motion blur", |ui| {
                    let v = &mut d.project.video;
                    let label = |n: u32| if n < 2 { "Off".to_string() } else { format!("{n} samples") };
                    egui::ComboBox::from_id_salt("r_blur").width(90.0).selected_text(label(v.motion_blur)).show_ui(ui, |ui| {
                        for n in [0, 2, 4, 8, 16] {
                            ui.selectable_value(&mut v.motion_blur, n, label(n));
                        }
                    })
                    .response
                    .hint("Blend several moments into each frame, so fast moves smear like a camera's. Rendering takes that many times longer.");
                    if v.motion_blur >= 2 {
                        ui.label(RichText::new("shutter").color(pal::text_dim()));
                        ui.add(egui::Slider::new(&mut v.shutter, 0.05..=1.0).show_value(false)).hint("How much of each frame's time is blended");
                    }
                });
                let s = &mut d.project.render;
                row(ui, "Quality", |ui| combo(ui, "r_q", &mut s.quality, &Quality::ALL, |q| q.label().into()));
                heading(ui, "Sound");
                if s.video.lossy_audio() {
                    let codec = if s.video == VideoFormat::WebmVp9 { "Opus" } else { "AAC" };
                    row(ui, "Bitrate", |ui| {
                        combo(ui, "r_kbps", &mut s.kbps, &BITRATES, |k| format!("{k} kbps"));
                        ui.label(RichText::new(codec).small().color(pal::text_dim()));
                    });
                } else {
                    row(ui, "Audio", |ui| {
                        ui.label(RichText::new("24-bit PCM (uncompressed)").color(pal::text_dim()));
                    });
                }
            } else {
                heading(ui, "Sound");
                row(ui, "Format", |ui| combo(ui, "r_afmt", &mut s.audio, &AudioFormat::ALL, |f| f.label().into()));
                if s.audio.lossy() {
                    row(ui, "Bitrate", |ui| combo(ui, "r_kbps", &mut s.kbps, &BITRATES, |k| format!("{k} kbps")));
                }
                row(ui, "Stems", |ui| {
                    ui.checkbox(&mut s.stems, "One file per track").hint("Render every track that plays into its own file, all the same length, in a folder");
                });
                if s.stems {
                    row(ui, "", |ui| {
                        combo(ui, "r_stem", &mut s.stem_content, &StemContent::ALL, |c| c.label().into());
                    });
                    row(ui, "", |ui| {
                        ui.label(
                            RichText::new(match s.stem_content {
                                StemContent::Mix => "Each track through its groups and the master effects: the stems add up to the song.",
                                StemContent::TrackOnly => "Each track's own output after its fader, without group or master effects.",
                            })
                            .small()
                            .color(pal::text_dim()),
                        );
                    });
                    row(ui, "", |ui| {
                        ui.checkbox(&mut s.stem_groups, "Group stems").hint("Group tracks get a stem of their own too");
                    });
                }
            }

            let s = &mut d.project.render;
            if !s.stem_render() {
                heading(ui, "Loudness");
                row(ui, "Normalise", |ui| {
                    ui.checkbox(&mut s.loudness.on, "To a loudness").hint("Measure the mixdown (EBU R128) and bring it to this integrated loudness, keeping the true peak under the ceiling");
                });
                if s.loudness.on {
                    row(ui, "Target", |ui| {
                        ui.add(egui::DragValue::new(&mut s.loudness.lufs).range(-40.0..=-5.0).speed(0.1).suffix(" LUFS"));
                        for (v, name) in [(-14.0, "Streaming"), (-16.0, "Podcast"), (-23.0, "EBU")] {
                            if ui.small_button(name).hint(format!("{v} LUFS")).clicked() {
                                s.loudness.lufs = v;
                            }
                        }
                    });
                    row(ui, "Ceiling", |ui| {
                        ui.add(egui::DragValue::new(&mut s.loudness.ceiling).range(-12.0..=0.0).speed(0.1).suffix(" dBTP"));
                    });
                }
            }
            heading(ui, "File");
            let folder = s.folder.clone().unwrap_or_else(|| RenderSettings::default_folder(project_path.as_deref()));
            row(ui, "Folder", |ui| {
                if ui.button("Choose…").clicked() {
                    if let Some(p) = rfd::FileDialog::new().set_directory(&folder).pick_folder() {
                        s.folder = Some(p);
                    }
                }
                ui.add(egui::Label::new(RichText::new(folder.display().to_string()).small().color(pal::text_dim())).truncate()).hint(folder.display().to_string());
            });
            let stems = s.stem_render();
            row(ui, "Name", |ui| {
                ui.add(egui::TextEdit::singleline(&mut s.name).hint_text(&project_name).desired_width(170.0));
                let ext = if stems { " stems/".to_string() } else { format!(".{}", s.ext()) };
                ui.label(RichText::new(ext).color(pal::text_dim()));
            });
        });
        let s = &d.project.render;
        let (out, what) = if s.stem_render() { (s.stem_dir(&project_name, project_path.as_deref()), "A folder with this name exists: stems in it with the same names will be replaced.") } else { (s.out_path(&project_name, project_path.as_deref()), "A file with this name exists and will be replaced.") };
        if !running && crate::platform::stat(&out).is_ok() {
            row(ui, "", |ui| {
                ui.label(RichText::new(what).small().color(pal::warn()));
            });
        }

        ui.add_space(10.0);
        match &d.render {
            Some(job) => {
                let p = job.progress.load(Ordering::Relaxed) as f32 / 1000.0;
                ui.label(RichText::new(format!("Rendering {}", job.out.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default())).color(pal::text_dim()));
                ui.add(egui::ProgressBar::new(p).text(format!("{}  {:.0}%", job.stage.lock(), p * 100.0)));
                if ui.button("Cancel").clicked() {
                    job.cancel.store(true, Ordering::Relaxed);
                }
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(100));
            }
            None => {
                let b = egui::Button::new(RichText::new("Render").strong().size(ts(15.0)).color(pal::primary_text())).fill(pal::primary()).min_size(egui::vec2(ui.available_width(), 30.0));
                if ui.add(b).clicked() {
                    d.start_render();
                }
            }
        }
        match &d.last_render {
            Some(Ok(p)) => {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(format!("Saved {}", p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default())).color(pal::good())).hint(p.display().to_string());
                    if ui.small_button("Open folder").clicked() {
                        if let Some(dir) = if p.is_dir() { Some(p.as_path()) } else { p.parent() } {
                            let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
                        }
                    }
                    if !p.is_dir() && ui.small_button("Share on Nostr…").hint("Upload this render and post it on Nostr").clicked() {
                        share = Some(p.clone());
                    }
                });
            }
            Some(Err(e)) => {
                ui.label(RichText::new(format!("Render failed: {e}")).color(pal::warn()));
            }
            None => {}
        }
        if let (Some(Ok(_)), Some(r)) = (&d.last_render, &d.last_render_report) {
            ui.label(RichText::new(format!("Loudness: {r}")).small().color(pal::text_dim()));
        }
    });
    if let Some(p) = share {
        let v = &app.daw.project.video;
        let dim = crate::nostr::is_video(&p).then_some((v.width, v.height));
        let title = if app.daw.project.render.name.trim().is_empty() { project_name.clone() } else { app.daw.project.render.name.clone() };
        app.daw.share.open(p, dim, &title);
    }
}
