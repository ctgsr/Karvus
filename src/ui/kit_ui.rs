//! The drum kit's UI: pads, layers with trim and node chains, the pad chain, the step loop,
//! analysis and export. The model is in `kit.rs`.

use super::curves::{self, Axes, Editor, FREQ_GRID};
use super::kit::*;
use super::theme::*;
use super::widgets::{card, param, section};
use crate::app::App;
use crate::audio::{load_file, save_wav, AudioBuf, SampleMeta, WavFormat};
use crate::dsp::effects::EffectType;
use crate::dsp::shaper::{self, Band, BandKind, EnvPoint, PitchPoint, ENV_MIN_DB, EQ_MAX_BANDS};
use crate::multisample::safe_name;
use egui::{pos2, vec2, Key, Modifiers, RichText, Sense, Stroke, Ui};
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::Arc;

/// Display data of a node, computed once per (input, settings).
#[derive(Default, Clone)]
struct NodeView {
    reduction_db: Option<f32>,
    fundamental: Option<f32>,
    heat: Option<Vec<Vec<f32>>>,
}

struct Analysis {
    key: u64,
    pad: Vec<(f64, f64)>,
    dry: Vec<(f64, f64)>,
    reference: Option<Vec<(f64, f64)>>,
    crest: Option<f64>,
    ref_crest: Option<f64>,
    correlation: Option<f64>,
}

#[derive(Default)]
pub struct KitUi {
    views: HashMap<u64, NodeView>,
    analysis: Option<Analysis>,
    attack_only: bool,
    show_analysis: bool,
    /// What the A key played last: true = dry.
    heard_dry: bool,
    trim_drag: Option<bool>,
}

fn file_name(p: &Path) -> String {
    p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "sound".into())
}

/// The editor's sound as a layer; the oldest undo step is its dry version.
fn editor_layer(app: &App) -> Option<Layer> {
    if app.buf.is_empty() {
        return None;
    }
    let name = app.path.as_ref().map(|p| file_name(p)).unwrap_or_else(|| "edited".into());
    let mut l = Layer::new(&name, app.buf.clone(), app.path.clone());
    if let Some(u) = app.undo.first() {
        l.original = u.0.clone();
    }
    Some(l)
}

fn file_layers() -> Vec<(String, Layer)> {
    let Some(paths) = rfd::FileDialog::new().add_filter("Audio", &["wav", "flac", "mp3", "ogg", "aif", "aiff", "m4a"]).pick_files() else {
        return Vec::new();
    };
    paths
        .into_iter()
        .filter_map(|p| {
            let (buf, _) = load_file(&p).ok()?;
            let n = file_name(&p);
            Some((n.clone(), Layer::new(&n, Arc::new(buf), Some(p))))
        })
        .collect()
}

fn play(app: &mut App, buf: AudioBuf, looping: bool) {
    let len = buf.len();
    app.drums.kit.looping &= looping;
    app.play_buffer(Arc::new(buf), 0, len, 1.0, looping);
}

fn open_layer_in_editor(app: &mut App, p: usize, l: usize) {
    let Some(layer) = app.drums.kit.pads.get(p).and_then(|pad| pad.layers.get(l)) else { return };
    let buf = layer.trimmed();
    app.stop();
    app.push_undo("Open kit layer");
    app.set_buffer(buf);
    app.meta = SampleMeta::default();
    // saving must never write over the layer's source file
    app.path = None;
    app.selection = None;
    app.zoom_to_fit_next = true;
    app.drums.kit.editing = Some((p, l));
    app.status = format!("Editing pad {} layer {}: shape it, then Store", p + 1, l + 1);
}

enum Action {
    Play,
    Dry,
    Reference,
    ClearReference,
    LoadReference,
    ExportPad,
    QuickExport,
    RemovePad,
    MovePad(i32),
    Edit(usize),
    Store(usize),
    Freeze(usize),
    RemoveLayer(usize),
    LayerFromEditor,
    LayerFromFiles,
    Merge,
    ListenLayer(usize, usize),
    ListenPad(usize),
}

pub fn panel(app: &mut App, ui: &mut Ui) {
    keys(app, ui);
    section(ui, "Kit");
    card(ui, |ui| {
        ui.label(RichText::new("Pads mix layers; each layer is trimmed and shaped by its chain of nodes, then the pad's own chain runs on the mix").small().color(pal::text_dim()));
        toolbar(app, ui);
        if app.drums.kit.pads.is_empty() {
            return;
        }
        pad_grid(app, ui);
        ui.separator();
        selected_pad(app, ui);
    });
    if !app.drums.kit.pads.is_empty() {
        section(ui, "Step loop");
        card(ui, |ui| steps(app, ui));
        section(ui, "Analysis");
        card(ui, |ui| analysis(app, ui));
        section(ui, "Export kit");
        card(ui, |ui| export(app, ui));
    }
    // one undo step per finished gesture
    if !ui.input(|i| i.pointer.any_down()) && ui.memory(|m| m.focused().is_none()) {
        app.drums.kit.checkpoint();
    }
    loop_tick(app);
}

fn keys(app: &mut App, ui: &mut Ui) {
    if ui.memory(|m| m.focused().is_some()) || app.drums.kit.pads.is_empty() {
        return;
    }
    if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::A)) {
        let dry = !app.drums.ui.heard_dry;
        app.drums.ui.heard_dry = dry;
        run(app, if dry { Action::Dry } else { Action::Play });
    }
    if ui.input_mut(|i| i.consume_key(Modifiers::SHIFT, Key::R)) {
        run(app, Action::Reference);
    }
    if ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::K)) {
        toggle_loop(app);
    }
}

fn toolbar(app: &mut App, ui: &mut Ui) {
    ui.horizontal_wrapped(|ui| {
        let full = app.drums.kit.pads.len() >= MAX_PADS;
        if ui.add_enabled(!full && !app.buf.is_empty(), egui::Button::new("+ Pad from editor")).clicked() {
            if let Some(l) = editor_layer(app) {
                let n = l.name.clone();
                app.drums.kit.add_pad(&n, l);
            }
        }
        if ui.add_enabled(!full, egui::Button::new("+ Pads from files…")).on_hover_text("One pad per file").clicked() {
            for (n, l) in file_layers() {
                if app.drums.kit.add_pad(&n, l).is_none() {
                    app.status = "A kit holds 16 pads.".into();
                    break;
                }
            }
        }
        ui.separator();
        if ui.button("Open kit…").clicked() {
            if let Some(p) = rfd::FileDialog::new().add_filter("Karvus kit", &["karvuskit"]).pick_file() {
                match Kit::load(&p) {
                    Ok(k) => {
                        app.drums.kit = k;
                        app.status = format!("Opened kit {}", p.display());
                    }
                    Err(e) => app.status = format!("Couldn't open the kit: {e:#}"),
                }
            }
        }
        if ui.add_enabled(!app.drums.kit.pads.is_empty(), egui::Button::new("Save kit…")).clicked() {
            if let Some(p) = rfd::FileDialog::new().add_filter("Karvus kit", &["karvuskit"]).set_file_name("kit.karvuskit").save_file() {
                let p = if p.extension().is_none() { p.with_extension("karvuskit") } else { p };
                app.status = match app.drums.kit.save(&p) {
                    Ok(()) => format!("Saved kit {}", p.display()),
                    Err(e) => format!("Couldn't save the kit: {e:#}"),
                };
            }
        }
        ui.separator();
        let kit = &mut app.drums.kit;
        if ui.add_enabled(kit.can_undo(), egui::Button::new("Undo")).on_hover_text("Undo the last kit change").clicked() {
            kit.undo();
        }
        if ui.add_enabled(kit.can_redo(), egui::Button::new("Redo")).clicked() {
            kit.redo();
        }
    });
}

fn pad_grid(app: &mut App, ui: &mut Ui) {
    let kit = &mut app.drums.kit;
    let mut hit = None;
    egui::Grid::new("kit_pads").spacing([4.0, 4.0]).show(ui, |ui| {
        for (i, p) in kit.pads.iter().enumerate() {
            let sel = i == kit.selected;
            let mut text = format!("{}\n{}", i + 1, p.name);
            if p.mute {
                text += " (M)";
            }
            if p.solo {
                text += " (S)";
            }
            let col = if p.mute { pal::text_dim() } else { pal::text() };
            let b = egui::Button::new(RichText::new(text).size(11.0).color(col)).min_size(vec2(78.0, 40.0)).fill(if sel { pal::accent().gamma_multiply(0.35) } else { pal::bg() });
            if ui.add(b).on_hover_text("Select and play").clicked() {
                hit = Some(i);
            }
            if i % 4 == 3 {
                ui.end_row();
            }
        }
    });
    if let Some(i) = hit {
        kit.selected = i;
        let b = kit.pads[i].render(None, &mut kit.cache);
        play(app, b, false);
    }
}

fn selected_pad(app: &mut App, ui: &mut Ui) {
    let si = app.drums.kit.selected.min(app.drums.kit.pads.len() - 1);
    app.drums.kit.selected = si;
    let mut action: Option<Action> = None;
    {
        let kit = &mut app.drums.kit;
        let n = kit.pads.len();
        let has_ref = kit.reference.as_ref().map(|r| r.0.clone());
        let pad = &mut kit.pads[si];
        ui.horizontal_wrapped(|ui| {
            ui.label(format!("Pad {}", si + 1));
            ui.add(egui::TextEdit::singleline(&mut pad.name).desired_width(140.0));
            ui.label("Volume");
            ui.add(egui::DragValue::new(&mut pad.volume_db).range(-48.0..=12.0).speed(0.1).suffix(" dB"));
            ui.toggle_value(&mut pad.mute, "M").on_hover_text("Mute this pad in the loop");
            ui.toggle_value(&mut pad.solo, "S").on_hover_text("Solo: only soloed pads play in the loop");
            if ui.add_enabled(si > 0, egui::Button::new("<").small()).on_hover_text("Move the pad left").clicked() {
                action = Some(Action::MovePad(-1));
            }
            if ui.add_enabled(si + 1 < n, egui::Button::new(">").small()).on_hover_text("Move the pad right").clicked() {
                action = Some(Action::MovePad(1));
            }
        });
        ui.horizontal_wrapped(|ui| {
            if ui.button("Play").clicked() {
                action = Some(Action::Play);
            }
            if ui.button("Dry").on_hover_text("The layers as they arrived  (A switches)").clicked() {
                action = Some(Action::Dry);
            }
            match &has_ref {
                Some(n) => {
                    if ui.button("Reference").on_hover_text(format!("Play the reference hit: {n}  (Shift+R)")).clicked() {
                        action = Some(Action::Reference);
                    }
                    if ui.small_button("×").on_hover_text("Forget the reference").clicked() {
                        action = Some(Action::ClearReference);
                    }
                }
                None => {
                    if ui.button("Load reference…").on_hover_text("A hit to compare with").clicked() {
                        action = Some(Action::LoadReference);
                    }
                }
            }
            ui.separator();
            if ui.button("Export pad…").clicked() {
                action = Some(Action::ExportPad);
            }
            let can_quick = pad.layers.iter().any(|l| l.source.is_some());
            if ui.add_enabled(can_quick, egui::Button::new("Quick export")).on_hover_text("SOURCE_shaped.wav next to the first layer's file: 24-bit, -1 dBFS, tail trimmed, mono").clicked() {
                action = Some(Action::QuickExport);
            }
            if ui.button("Remove pad").clicked() {
                action = Some(Action::RemovePad);
            }
        });
        ui.label(RichText::new("Layers").strong());
        let editing = kit.editing;
        let pad = &mut kit.pads[si];
        let nl = pad.layers.len();
        for li in 0..nl {
            let l = &mut pad.layers[li];
            let here = editing == Some((si, li));
            ui.horizontal_wrapped(|ui| {
                let arrow = if l.open { "[-]" } else { "[+]" };
                if ui.add(egui::Label::new(RichText::new(format!("{arrow} {}", l.name)).color(if here { pal::accent() } else { pal::text() })).sense(Sense::click())).on_hover_text("Show the trim and the chain").clicked() {
                    l.open = !l.open;
                }
                if !l.chain.is_empty() {
                    ui.label(RichText::new(format!("{} nodes", l.chain.len())).small().color(pal::text_dim()));
                }
                ui.toggle_value(&mut l.mute, "M");
                ui.toggle_value(&mut l.solo, "S");
                ui.add(egui::DragValue::new(&mut l.gain_db).range(-96.0..=24.0).speed(0.1).suffix(" dB")).on_hover_text("Gain");
                ui.add(egui::DragValue::new(&mut l.offset_ms).range(-1000.0..=1000.0).speed(0.2).suffix(" ms")).on_hover_text("Start offset");
                ui.add(egui::DragValue::new(&mut l.pitch).range(-48.0..=48.0).speed(0.05).suffix(" st")).on_hover_text("Pitch (tape style: the length changes too)");
                if ui.small_button("Edit").on_hover_text("Open the trimmed sound in the editor").clicked() {
                    action = Some(Action::Edit(li));
                }
                if here && ui.small_button("Store").on_hover_text("Put the editor's sound back into this layer").clicked() {
                    action = Some(Action::Store(li));
                }
                if ui.small_button("Freeze").on_hover_text("Render the trim and chain into the layer's sound").clicked() {
                    action = Some(Action::Freeze(li));
                }
                if ui.small_button("Remove").clicked() {
                    action = Some(Action::RemoveLayer(li));
                }
            });
        }
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(!app.buf.is_empty(), egui::Button::new("+ Layer from editor")).clicked() {
                action = Some(Action::LayerFromEditor);
            }
            if ui.button("+ Layers from files…").clicked() {
                action = Some(Action::LayerFromFiles);
            }
            if nl > 1 && ui.button("Merge layers").on_hover_text("Replace the layers with their mix, to shape the whole hit").clicked() {
                action = Some(Action::Merge);
            }
        });
    }
    // open layers: trim and chain
    let nl = app.drums.kit.pads[si].layers.len();
    for li in 0..nl {
        if !app.drums.kit.pads[si].layers[li].open {
            continue;
        }
        egui::Frame::new().fill(pal::bg_deep()).corner_radius(6.0).inner_margin(egui::Margin::same(6)).show(ui, |ui| {
            ui.label(RichText::new(format!("Layer: {}", app.drums.kit.pads[si].layers[li].name)).strong());
            trim_view(app, ui, si, li);
            if let Some(a) = layer_chain(app, ui, si, li) {
                action = Some(a);
            }
        });
    }
    // the pad chain
    let open = app.drums.kit.pads[si].chain_open;
    let label = format!("{} Pad chain (after the mix): {} nodes", if open { "[-]" } else { "[+]" }, app.drums.kit.pads[si].chain.len());
    if ui.add(egui::Label::new(RichText::new(label).strong()).sense(Sense::click())).clicked() {
        app.drums.kit.pads[si].chain_open = !open;
    }
    if app.drums.kit.pads[si].chain_open {
        if let Some(a) = pad_chain(app, ui, si) {
            action = Some(a);
        }
    }
    if let Some(a) = action {
        run(app, a);
    }
}

fn run(app: &mut App, a: Action) {
    let kit = &mut app.drums.kit;
    if kit.pads.is_empty() {
        return;
    }
    let si = kit.selected.min(kit.pads.len() - 1);
    match a {
        Action::Play => {
            let b = kit.pads[si].render(None, &mut kit.cache);
            app.drums.ui.heard_dry = false;
            play(app, b, false);
        }
        Action::Dry => {
            let b = kit.pads[si].render_dry();
            app.drums.ui.heard_dry = true;
            play(app, b, false);
        }
        Action::Reference => {
            if let Some((_, b)) = &kit.reference {
                let b = (**b).clone();
                play(app, b, false);
            }
        }
        Action::ClearReference => kit.reference = None,
        Action::LoadReference => {
            if let Some(p) = rfd::FileDialog::new().add_filter("Audio", &["wav", "flac", "mp3", "ogg", "aif", "aiff"]).pick_file() {
                match load_file(&p) {
                    Ok((b, _)) => kit.reference = Some((file_name(&p), Arc::new(b))),
                    Err(e) => app.status = format!("Couldn't open the reference: {e:#}"),
                }
            }
        }
        Action::ExportPad => {
            let name = safe_name(&kit.pads[si].name);
            if let Some(path) = rfd::FileDialog::new().add_filter("WAV", &["wav"]).set_file_name(format!("{name}.wav")).save_file() {
                let path = path.with_extension("wav");
                let b = kit.export.prepare(&kit.pads[si].render(None, &mut kit.cache));
                app.status = match save_wav(&path, &b, kit.export.format, &SampleMeta::default()) {
                    Ok(()) => format!("Saved {}", path.display()),
                    Err(e) => format!("Export failed: {e:#}"),
                };
            }
        }
        Action::QuickExport => {
            app.status = match kit.quick_export(si) {
                Ok(p) => format!("Saved {}", p.display()),
                Err(e) => format!("Quick export failed: {e:#}"),
            }
        }
        Action::RemovePad => kit.remove_pad(si),
        Action::MovePad(d) => {
            let to = (si as i32 + d).clamp(0, kit.pads.len() as i32 - 1) as usize;
            kit.move_pad(si, to);
        }
        Action::Edit(li) => open_layer_in_editor(app, si, li),
        Action::Store(li) => {
            let b = app.buf.clone();
            if let Some(l) = kit.pads.get_mut(si).and_then(|p| p.layers.get_mut(li)) {
                l.input = b;
                l.trim = None;
                app.status = format!("Stored the editor's sound in pad {} layer {}", si + 1, li + 1);
            }
        }
        Action::Freeze(li) => {
            let l = &kit.pads[si].layers[li];
            let b = l.render(None, &mut kit.cache);
            let l = &mut kit.pads[si].layers[li];
            l.input = b;
            l.trim = None;
            l.chain.clear();
        }
        Action::RemoveLayer(li) => {
            let pad = &mut kit.pads[si];
            if pad.layers.len() <= 1 {
                kit.remove_pad(si);
            } else {
                pad.layers.remove(li);
                kit.editing = match kit.editing {
                    Some((p, l)) if p == si && l == li => None,
                    Some((p, l)) if p == si && l > li => Some((p, l - 1)),
                    e => e,
                };
            }
        }
        Action::LayerFromEditor => {
            if let Some(l) = editor_layer(app) {
                app.drums.kit.pads[si].layers.push(l);
            }
        }
        Action::LayerFromFiles => {
            for (_, l) in file_layers() {
                app.drums.kit.pads[si].layers.push(l);
            }
        }
        Action::Merge => {
            let pad = &kit.pads[si];
            let sr = pad.sample_rate();
            let mixed = pad.mix(sr, &mut kit.cache);
            let dry = pad.render_dry();
            let src = pad.layers.iter().find_map(|l| l.source.clone());
            let mut l = Layer::new("mix", Arc::new(mixed), src);
            l.original = Arc::new(dry);
            kit.pads[si].layers = vec![l];
            if matches!(kit.editing, Some((p, _)) if p == si) {
                kit.editing = None;
            }
        }
        Action::ListenLayer(li, upto) => {
            let b = (*kit.pads[si].layers[li].render(Some(upto), &mut kit.cache)).clone();
            play(app, b, false);
        }
        Action::ListenPad(upto) => {
            let mut b = (*kit.pad_chain_at(si, upto)).clone();
            let v = 10f32.powf(kit.pads[si].volume_db / 20.0);
            b.channels.iter_mut().flatten().for_each(|s| *s *= v);
            play(app, b, false);
        }
    }
}

// ------------------------------------------------------------------ trim

fn trim_view(app: &mut App, ui: &mut Ui, si: usize, li: usize) {
    let kit = &mut app.drums.kit;
    let st = &mut app.drums.ui;
    let l = &mut kit.pads[si].layers[li];
    let n = l.input.len().max(1);
    let sr = l.input.sample_rate.max(1) as f32;
    let (s, e) = l.trim_range();
    let w = ui.available_width().min(720.0);
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 56.0), Sense::click_and_drag());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 4.0, pal::bg());
    curves::wave_behind(&p, rect, &l.input);
    let x_of = |i: usize| rect.left() + i as f32 / n as f32 * rect.width();
    let shade = pal::bg_deep().gamma_multiply(0.85);
    p.rect_filled(egui::Rect::from_min_max(rect.min, pos2(x_of(s), rect.bottom())), 0.0, shade);
    p.rect_filled(egui::Rect::from_min_max(pos2(x_of(e), rect.top()), rect.max), 0.0, shade);
    for x in [x_of(s), x_of(e)] {
        p.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(2.0, pal::target()));
    }
    if resp.drag_started() {
        if let Some(at) = ui.input(|i| i.pointer.press_origin()) {
            st.trim_drag = Some((at.x - x_of(s)).abs() <= (at.x - x_of(e)).abs());
        }
    }
    if resp.dragged() {
        if let (Some(start), Some(pos)) = (st.trim_drag, resp.interact_pointer_pos()) {
            let i = (((pos.x - rect.left()) / rect.width()).clamp(0.0, 1.0) * n as f32) as usize;
            if start {
                l.set_trim(i.min(e), e);
            } else {
                l.set_trim(s, i.max(s));
            }
        }
    }
    if resp.drag_stopped() {
        st.trim_drag = None;
    }
    resp.on_hover_text("Drag the handles to trim");
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new(format!("{:.1} – {:.1} ms", s as f32 / sr * 1000.0, e as f32 / sr * 1000.0)).small().color(pal::text_dim()));
        if ui.small_button("Detect silence").on_hover_text("Trim the silence at both ends (-60 dB, 5 ms kept)").clicked() && !l.detect_silence() {
            app.status = "That layer is silent.".into();
        }
        if ui.small_button("Reset trim").clicked() {
            l.trim = None;
        }
        if ui.checkbox(&mut l.zero_snap, "Snap to zero crossings").changed() && l.zero_snap {
            let (s, e) = l.trim_range();
            l.set_trim(s, e);
        }
    });
}

// ------------------------------------------------------------------ chains

enum NodeAct {
    Listen,
    Up,
    Down,
    Remove,
}

fn add_menu(ui: &mut Ui, chain: &mut Vec<Node>) {
    ui.menu_button("+ Add node", |ui| {
        for (cat, names) in NODE_MENU {
            ui.label(RichText::new(*cat).color(pal::accent()).small());
            for name in names.iter() {
                if ui.button(*name).clicked() {
                    if let Some(n) = Node::by_name(name) {
                        chain.push(n);
                    }
                    ui.close();
                }
            }
        }
        ui.menu_button("Every effect", |ui| {
            egui::ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                for &ty in EffectType::ALL {
                    if ui.button(ty.name()).clicked() {
                        if let Some(n) = Node::by_name(ty.name()) {
                            chain.push(n);
                        }
                        ui.close();
                    }
                }
            });
        });
    });
}

fn view_key(input: &Arc<AudioBuf>, node: &Node) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (Arc::as_ptr(input) as usize).hash(&mut h);
    format!("{:?}", node.kind).hash(&mut h);
    h.finish()
}

/// Computes what an open node shows (once per input and settings).
fn node_view(views: &mut HashMap<u64, NodeView>, node: &Node, input: &Arc<AudioBuf>, output: Option<&Arc<AudioBuf>>) -> NodeView {
    let key = view_key(input, node);
    if let Some(v) = views.get(&key) {
        return v.clone();
    }
    let mut v = NodeView::default();
    match &node.kind {
        NodeKind::Effect { ty: EffectType::Compressor, values } => {
            let g = crate::dsp::effects::compressor_gains(input, values);
            let min = g.iter().cloned().fold(1.0f32, f32::min).max(1e-6);
            v.reduction_db = Some(-20.0 * min.log10());
        }
        NodeKind::Effect { ty: EffectType::FreqShift, .. } => {
            let head = input.slice(0, input.len().min(input.sample_rate as usize));
            v.fundamental = crate::dsp::pitch_detect::detect_hz(&head.mono(), input.sample_rate, &Default::default(), crate::dsp::pitch_detect::Summary::Median);
        }
        NodeKind::Resonance { .. } => {
            if let Some(o) = output {
                v.heat = Some(curves::reduction_map(input, o));
            }
        }
        _ => {}
    }
    if views.len() > 64 {
        views.clear();
    }
    views.insert(key, v.clone());
    v
}

/// The cards of a chain. `io(i)` gives node i's input and output (only asked for open nodes).
fn chain_cards(ui: &mut Ui, salt: (usize, i64), chain: &mut Vec<Node>, ios: &[Option<(Arc<AudioBuf>, Arc<AudioBuf>)>], views: &mut HashMap<u64, NodeView>, conv: crate::dsp::notes::OctaveConvention) -> Option<(usize, NodeAct)> {
    let mut act = None;
    let n = chain.len();
    for i in 0..n {
        let node = &mut chain[i];
        egui::Frame::new().fill(if node.bypass { pal::bg_deep() } else { pal::bg_raised() }).corner_radius(6.0).inner_margin(egui::Margin::same(5)).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let mut on = !node.bypass;
                if ui.checkbox(&mut on, "").on_hover_text("On / bypass").changed() {
                    node.bypass = !on;
                }
                let arrow = if node.open { "[-]" } else { "[+]" };
                if ui.add(egui::Label::new(RichText::new(format!("{arrow} {}", node.name())).strong()).sense(Sense::click())).clicked() {
                    node.open = !node.open;
                }
                ui.separator();
                if ui.small_button("Listen").on_hover_text("Play the sound right after this node").clicked() {
                    act = Some((i, NodeAct::Listen));
                }
                if i > 0 && ui.small_button("^").on_hover_text("Move up").clicked() {
                    act = Some((i, NodeAct::Up));
                }
                if i + 1 < n && ui.small_button("v").on_hover_text("Move down").clicked() {
                    act = Some((i, NodeAct::Down));
                }
                if ui.small_button("x").on_hover_text("Remove").clicked() {
                    act = Some((i, NodeAct::Remove));
                }
            });
            if node.open {
                let io = ios.get(i).and_then(|x| x.as_ref());
                node_body(ui, (salt, i), node, io, views, conv);
            }
        });
    }
    act
}

fn apply_node_act(chain: &mut Vec<Node>, i: usize, a: &NodeAct) {
    match a {
        NodeAct::Up if i > 0 => chain.swap(i, i - 1),
        NodeAct::Down if i + 1 < chain.len() => chain.swap(i, i + 1),
        NodeAct::Remove => {
            chain.remove(i);
        }
        _ => {}
    }
}

fn layer_chain(app: &mut App, ui: &mut Ui, si: usize, li: usize) -> Option<Action> {
    let conv = app.convention;
    let kit = &mut app.drums.kit;
    let ios: Vec<Option<(Arc<AudioBuf>, Arc<AudioBuf>)>> = {
        let l = &kit.pads[si].layers[li];
        (0..l.chain.len()).map(|i| l.chain[i].open.then(|| (l.render(Some(i), &mut kit.cache), l.render(Some(i + 1), &mut kit.cache)))).collect()
    };
    let chain = &mut kit.pads[si].layers[li].chain;
    let r = chain_cards(ui, (si, li as i64), chain, &ios, &mut app.drums.ui.views, conv);
    add_menu(ui, chain);
    match r {
        Some((i, NodeAct::Listen)) => Some(Action::ListenLayer(li, i + 1)),
        Some((i, a)) => {
            apply_node_act(chain, i, &a);
            None
        }
        None => None,
    }
}

fn pad_chain(app: &mut App, ui: &mut Ui, si: usize) -> Option<Action> {
    let conv = app.convention;
    let kit = &mut app.drums.kit;
    let n = kit.pads[si].chain.len();
    let ios: Vec<Option<(Arc<AudioBuf>, Arc<AudioBuf>)>> =
        (0..n).map(|i| kit.pads[si].chain[i].open.then(|| (kit.pad_chain_at(si, i), kit.pad_chain_at(si, i + 1)))).collect();
    let chain = &mut kit.pads[si].chain;
    let r = chain_cards(ui, (si, -1), chain, &ios, &mut app.drums.ui.views, conv);
    add_menu(ui, chain);
    match r {
        Some((i, NodeAct::Listen)) => Some(Action::ListenPad(i + 1)),
        Some((i, a)) => {
            apply_node_act(chain, i, &a);
            None
        }
        None => None,
    }
}

// ------------------------------------------------------------------ node editors

const DB_GRID: &[(f64, &str)] = &[(0.0, "0 dB"), (-24.0, "-24"), (-48.0, "-48"), (-72.0, "-72")];
const CENT_GRID: &[(f64, &str)] = &[(1200.0, "+12 st"), (0.0, "0"), (-1200.0, "-12 st")];
const GAIN_GRID: &[(f64, &str)] = &[(12.0, "+12"), (0.0, "0 dB"), (-12.0, "-12")];

fn env_db_at(pts: &[EnvPoint], t: f64) -> f64 {
    let (Some(f), Some(l)) = (pts.first(), pts.last()) else { return 0.0 };
    if t <= f.t {
        return f.db;
    }
    if t >= l.t {
        return l.db;
    }
    for w in pts.windows(2) {
        if w[0].t <= t && t <= w[1].t {
            let span = w[1].t - w[0].t;
            if span <= 0.0 {
                return w[1].db;
            }
            let e = if w[1].tension.abs() <= 1e-8 { 1.0 } else { 4f64.powf(w[1].tension) };
            return w[0].db + (w[1].db - w[0].db) * ((t - w[0].t) / span).powf(e);
        }
    }
    l.db
}

fn eq_editor(ui: &mut Ui, bands: &mut Vec<Band>, sel: &mut Option<usize>, gain_db: f64, sr: u32, min_bands: usize) -> bool {
    let b2 = bands.clone();
    let curve = move |f: f64| shaper::response_db(&b2, gain_db, sr, &[f])[0];
    let e = Editor {
        size: vec2(ui.available_width().min(640.0), 150.0),
        axes: Axes { x0: 20.0, x1: 20000.0, y0: -24.0, y1: 24.0, log_x: true },
        min_points: min_bands,
        max_points: EQ_MAX_BANDS,
        sorted: false,
        snap_y: None,
        curve: Some(&curve),
        grid_y: GAIN_GRID,
        grid_x: FREQ_GRID,
    };
    let mut changed = curves::edit(ui, &e, bands, sel, |_, _| {});
    if let Some(i) = sel.filter(|i| *i < bands.len()) {
        let b = &mut bands[i];
        ui.horizontal_wrapped(|ui| {
            egui::ComboBox::from_id_salt(ui.scope_id().with(("bandkind", i))).selected_text(b.kind.label()).show_ui(ui, |ui| {
                for k in BandKind::ALL {
                    changed |= ui.selectable_value(&mut b.kind, k, k.label()).changed();
                }
            });
            changed |= ui.add(egui::DragValue::new(&mut b.freq).range(20.0..=20000.0).speed(5.0).suffix(" Hz")).changed();
            if b.kind.has_gain() {
                changed |= ui.add(egui::DragValue::new(&mut b.gain_db).range(-24.0..=24.0).speed(0.1).suffix(" dB")).changed();
            }
            changed |= ui.add(egui::DragValue::new(&mut b.q).range(0.1..=20.0).speed(0.01).prefix("Q ")).changed();
        });
    }
    ui.horizontal_wrapped(|ui| {
        if ui.add_enabled(bands.len() < EQ_MAX_BANDS, egui::Button::new("+ Band").small()).clicked() {
            bands.push(Band::new(1000.0));
            *sel = Some(bands.len() - 1);
            changed = true;
        }
        if let Some(i) = sel.filter(|i| *i < bands.len()) {
            if ui.add_enabled(bands.len() > min_bands, egui::Button::new("Remove band").small()).clicked() {
                bands.remove(i);
                *sel = None;
                changed = true;
            }
        }
    });
    changed
}

fn node_body(ui: &mut Ui, salt: impl Hash + std::fmt::Debug + Copy, node: &mut Node, io: Option<&(Arc<AudioBuf>, Arc<AudioBuf>)>, views: &mut HashMap<u64, NodeView>, conv: crate::dsp::notes::OctaveConvention) {
    let input = io.map(|x| &x.0);
    let sr = input.map(|b| b.sample_rate).unwrap_or(44100);
    let dur = input.map(|b| b.duration_secs()).unwrap_or(1.0).max(0.01);
    let view = input.map(|i| node_view(views, node, i, io.map(|x| &x.1))).unwrap_or_default();
    let w = ui.available_width().min(640.0);
    let sel = &mut node.sel;
    match &mut node.kind {
        NodeKind::Effect { ty, values } => {
            for (pi, d) in ty.params().iter().enumerate() {
                param(ui, (salt, pi), d, &mut values[pi]);
            }
            match ty {
                EffectType::Compressor => {
                    if let Some(r) = view.reduction_db {
                        ui.label(RichText::new(format!("Peak reduction {r:.1} dB")).color(pal::target()));
                    }
                }
                EffectType::FreqShift => match view.fundamental {
                    Some(h) => {
                        let m = crate::dsp::notes::hz_to_midi(h as f64, 440.0);
                        ui.label(RichText::new(format!("Input pitch {} ({h:.1} Hz)", conv.midi_to_name(m.round() as i32))).color(pal::contour()));
                    }
                    None => {
                        ui.label(RichText::new("No clear pitch in the input").small().color(pal::text_dim()));
                    }
                },
                EffectType::Stack => {
                    let offs = crate::dsp::shape::stack_offsets(values[0].round() as usize, values[1], values[2].round() as usize == 1, values[3] > 0.5);
                    let gains = crate::dsp::shape::stack_gains(&offs, values[4].round() as usize, values[5]);
                    ui.label(RichText::new("Voices").small().color(pal::text_dim()));
                    for (o, g) in offs.iter().zip(&gains) {
                        let what = if *o == 0.0 { "original".to_string() } else { shaper::interval_label(*o as f64) };
                        ui.label(RichText::new(format!("{what}  ·  {:+.1} dB", 20.0 * g.max(1e-6).log10())).small().monospace());
                    }
                }
                _ => {}
            }
            if ty.params().is_empty() {
                ui.label(RichText::new("No settings.").small().color(pal::text_dim()));
            }
        }
        NodeKind::Envelope(env) => {
            let eff = env.effective(dur);
            let curve = |t: f64| env_db_at(&eff, t);
            let e = Editor {
                size: vec2(w, 140.0),
                axes: Axes { x0: 0.0, x1: dur, y0: ENV_MIN_DB, y1: 24.0, log_x: false },
                min_points: 1,
                max_points: 64,
                sorted: true,
                snap_y: None,
                curve: Some(&curve),
                grid_y: DB_GRID,
                grid_x: &[],
            };
            let mut pts = env.points.clone();
            if env.auto_end && pts.len() >= 2 {
                let l = pts.len() - 1;
                pts[l].t = dur;
                pts[l].db = ENV_MIN_DB;
            }
            if curves::edit(ui, &e, &mut pts, sel, |p, r| {
                if let Some(b) = input {
                    curves::wave_behind(p, r, b);
                }
            }) {
                // moving the end point up stops pinning it to silence
                if env.auto_end && pts.last().is_some_and(|p| p.db > ENV_MIN_DB + 0.01) {
                    env.auto_end = false;
                }
                env.points = pts;
            }
            ui.horizontal_wrapped(|ui| {
                ui.add(egui::Slider::new(&mut env.pre_gain_db, -24.0..=24.0).text("Pre-gain").suffix(" dB"));
                ui.checkbox(&mut env.auto_end, "Fade to silence at the end");
            });
            if let Some(p) = sel.and_then(|i| env.points.get_mut(i)) {
                ui.add(egui::Slider::new(&mut p.tension, -1.0..=1.0).text("Curve into this point")).on_hover_text("-1 drops fast, 0 straight, 1 holds then drops");
            }
        }
        NodeKind::Pitch(pc) => {
            let mut sorted = pc.points.clone();
            sorted.sort_by(|a, b| a.t.total_cmp(&b.t));
            let curve = |t: f64| shaper::pitch_at(&sorted, t);
            let e = Editor {
                size: vec2(w, 140.0),
                axes: Axes { x0: 0.0, x1: dur, y0: -shaper::PITCH_MAX_CENTS, y1: shaper::PITCH_MAX_CENTS, log_x: false },
                min_points: 2,
                max_points: 64,
                sorted: true,
                snap_y: pc.snap.then_some(100.0),
                curve: Some(&curve),
                grid_y: CENT_GRID,
                grid_x: &[],
            };
            let mut pts: Vec<PitchPoint> = pc.points.clone();
            if curves::edit(ui, &e, &mut pts, sel, |p, r| {
                if let Some(b) = input {
                    curves::wave_behind(p, r, b);
                }
            }) {
                pc.points = pts;
            }
            ui.horizontal_wrapped(|ui| {
                ui.add(egui::Slider::new(&mut pc.pre_shift_cents, -2400.0..=2400.0).text("Pre-shift").suffix(" c"));
                ui.checkbox(&mut pc.snap, "Snap to semitones");
            });
            if let Some(p) = sel.and_then(|i| pc.points.get_mut(i)) {
                ui.add(egui::Slider::new(&mut p.tension, -1.0..=1.0).text("Curve from this point"));
            }
            ui.label(RichText::new("Tape style: the length follows the pitch. The last point holds to the end.").small().color(pal::text_dim()));
        }
        NodeKind::Eq(eq) => {
            let g = eq.gain_db;
            eq_editor(ui, &mut eq.bands, sel, g, sr, 1);
            ui.add(egui::Slider::new(&mut eq.gain_db, -24.0..=24.0).text("Output gain").suffix(" dB"));
        }
        NodeKind::Blur { values, bands, ir } => {
            for (pi, d) in EffectType::NoiseBlur.params().iter().enumerate() {
                param(ui, (salt, pi), d, &mut values[pi]);
            }
            ui.label(RichText::new("Noise EQ").small().color(pal::text_dim()));
            eq_editor(ui, bands, sel, 0.0, sr, 0);
            ui.horizontal_wrapped(|ui| {
                match ir {
                    Some(f) => {
                        ui.label(RichText::new(format!("Impulse response: {}", file_name(&f.path))).color(pal::wave()));
                        if ui.small_button("Clear").clicked() {
                            *ir = None;
                        }
                    }
                    None => {
                        ui.label(RichText::new("Generated noise").small().color(pal::text_dim()));
                    }
                }
                if ui.small_button("Load impulse response…").on_hover_text("Convolve with a recorded room or texture instead of the generated noise").clicked() {
                    if let Some(p) = rfd::FileDialog::new().add_filter("Audio", &["wav", "flac", "aif", "aiff", "ogg", "mp3"]).pick_file() {
                        if let Ok((b, _)) = load_file(&p) {
                            *ir = Some(IrFile { path: p, buf: Arc::new(b) });
                        }
                    }
                }
            });
        }
        NodeKind::Resonance { values, sensitivity } => {
            for (pi, d) in EffectType::ResonanceSuppressor.params().iter().enumerate() {
                param(ui, (salt, pi), d, &mut values[pi]);
            }
            ui.label(RichText::new("Sensitivity: raise where the detector should hear more, lower to protect").small().color(pal::text_dim()));
            let s2 = sensitivity.clone();
            let curve = move |f: f64| crate::dsp::shape::sensitivity_db(&s2, 8192, 44100.0).get((f * 8192.0 / 44100.0).round() as usize).copied().unwrap_or(0.0) as f64;
            let e = Editor {
                size: vec2(w, 110.0),
                axes: Axes { x0: 20.0, x1: 20000.0, y0: -24.0, y1: 24.0, log_x: true },
                min_points: 0,
                max_points: 16,
                sorted: true,
                snap_y: None,
                curve: Some(&curve),
                grid_y: GAIN_GRID,
                grid_x: FREQ_GRID,
            };
            curves::edit(ui, &e, sensitivity, sel, |_, _| {});
            if let Some(h) = &view.heat {
                ui.label(RichText::new("Reduction").small().color(pal::text_dim()));
                curves::heatmap(ui, h, vec2(w, 80.0));
            }
        }
    }
}

// ------------------------------------------------------------------ loop

fn toggle_loop(app: &mut App) {
    let kit = &mut app.drums.kit;
    if kit.looping {
        kit.looping = false;
        app.stop();
    } else {
        kit.looping = true;
        kit.loop_key = 0;
    }
}

fn loop_tick(app: &mut App) {
    let kit = &mut app.drums.kit;
    if kit.looping {
        let key = kit.sound_key();
        if key != kit.loop_key {
            kit.loop_key = key;
            let b = kit.render_loop();
            let len = b.len();
            app.play_buffer(Arc::new(b), 0, len, 1.0, true);
        }
    }
}

fn steps(app: &mut App, ui: &mut Ui) {
    let mut toggle = false;
    {
        let kit = &mut app.drums.kit;
        ui.horizontal_wrapped(|ui| {
            ui.label("Tempo");
            ui.add(egui::DragValue::new(&mut kit.bpm).range(20.0..=300.0).speed(0.2).suffix(" BPM"));
            if ui.button(if kit.looping { "Stop loop" } else { "Play loop" }).on_hover_text("K").clicked() {
                toggle = true;
            }
            ui.menu_button("Rhythm", |ui| {
                for (i, p) in super::kit::PRESETS.iter().enumerate() {
                    if ui.button(p.name).on_hover_text("Sets the rows of the first three pads (kick, snare, hat)").clicked() {
                        kit.apply_preset(i);
                        ui.close();
                    }
                }
            });
        });
        let w = ((ui.available_width() - 150.0) / STEPS as f32 - 2.0).clamp(8.0, 20.0);
        egui::Grid::new("kit_steps").spacing([2.0, 2.0]).min_col_width(0.0).show(ui, |ui| {
            for (i, p) in kit.pads.iter_mut().enumerate() {
                ui.label(RichText::new(format!("{} {}", i + 1, p.name.chars().take(10).collect::<String>())).small().color(if p.mute { pal::text_dim() } else { pal::text() }));
                ui.toggle_value(&mut p.mute, RichText::new("M").small());
                ui.toggle_value(&mut p.solo, RichText::new("S").small());
                for (k, s) in p.steps.iter_mut().enumerate() {
                    let beat = k % 4 == 0;
                    let fill = if *s { pal::accent() } else if beat { pal::bg_raised().gamma_multiply(1.6) } else { pal::bg() };
                    if ui.add(egui::Button::new("").min_size(vec2(w, 18.0)).fill(fill)).clicked() {
                        *s = !*s;
                    }
                }
                ui.end_row();
            }
        });
    }
    if toggle {
        toggle_loop(app);
    }
}

// ------------------------------------------------------------------ analysis

fn analysis(app: &mut App, ui: &mut Ui) {
    let st = &mut app.drums.ui;
    ui.horizontal_wrapped(|ui| {
        ui.checkbox(&mut st.show_analysis, "Show");
        ui.selectable_value(&mut st.attack_only, false, "Whole hit");
        ui.selectable_value(&mut st.attack_only, true, "Attack (first 100 ms)");
    });
    if !st.show_analysis {
        return;
    }
    let kit = &mut app.drums.kit;
    let si = kit.selected.min(kit.pads.len() - 1);
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (kit.sound_key(), si, st.attack_only, kit.reference.as_ref().map(|r| Arc::as_ptr(&r.1) as usize)).hash(&mut h);
    let key = h.finish();
    if st.analysis.as_ref().map(|a| a.key != key).unwrap_or(true) {
        let pad = kit.pads[si].render(None, &mut kit.cache);
        let dry = kit.pads[si].render_dry();
        let sr = kit.pads[si].sample_rate();
        let mix = kit.pads[si].mix(sr, &mut kit.cache).mono();
        let layers: Vec<Vec<f32>> = kit.pads[si]
            .placed_layers(sr, &mut kit.cache)
            .into_iter()
            .map(|(_, at, b)| {
                let mut v = vec![0.0f32; mix.len()];
                for (j, s) in b.mono().iter().enumerate() {
                    let k = at + j as isize;
                    if k >= 0 && (k as usize) < v.len() {
                        v[k as usize] = *s;
                    }
                }
                v
            })
            .collect();
        st.analysis = Some(Analysis {
            key,
            pad: shaper::spectrum(&pad, st.attack_only, 400),
            dry: shaper::spectrum(&dry, st.attack_only, 400),
            reference: kit.reference.as_ref().map(|r| shaper::spectrum(&r.1, st.attack_only, 400)),
            crest: shaper::crest_db(&pad),
            ref_crest: kit.reference.as_ref().and_then(|r| shaper::crest_db(&r.1)),
            correlation: if layers.len() > 1 { shaper::correlation(&mix, &layers) } else { None },
        });
    }
    let Some(a) = &st.analysis else { return };
    let w = ui.available_width().min(720.0);
    let (rect, _) = ui.allocate_exact_size(vec2(w, 160.0), Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, 4.0, pal::bg());
    let ax = Axes { x0: 20.0, x1: 20000.0, y0: -100.0, y1: 0.0, log_x: true };
    for (f, l) in FREQ_GRID {
        let x = ax.pos(rect, *f, 0.0).x;
        p.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(1.0, pal::text_dim().gamma_multiply(0.18)));
        p.text(pos2(x + 2.0, rect.bottom() - 2.0), egui::Align2::LEFT_BOTTOM, *l, egui::FontId::proportional(9.0), pal::text_dim());
    }
    curves::plot(&p, rect, &ax, &a.dry, pal::text_dim().gamma_multiply(0.6), 1.0);
    if let Some(r) = &a.reference {
        curves::plot(&p, rect, &ax, r, pal::target(), 1.5);
    }
    curves::plot(&p, rect, &ax, &a.pad, pal::accent(), 2.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(RichText::new("pad").color(pal::accent()));
        ui.label(RichText::new("dry").color(pal::text_dim()));
        if a.reference.is_some() {
            ui.label(RichText::new("reference").color(pal::target()));
        }
        ui.separator();
        let crest = |c: Option<f64>| c.map(|c| format!("{c:.1} dB")).unwrap_or_else(|| "silent".into());
        ui.label(format!("Crest factor {}", crest(a.crest))).on_hover_text("Peak over RMS: higher means a sharper transient");
        if a.reference.is_some() {
            ui.label(format!("(reference {})", crest(a.ref_crest)));
        }
        if let Some(c) = a.correlation {
            let warn = c < 0.0;
            ui.label(RichText::new(format!("Layer phase {c:+.2}")).color(if warn { pal::warn() } else { pal::text() }))
                .on_hover_text("The lowest correlation between the mix and a layer: near +1 the layers agree, below 0 one cancels the others (try Polarity or an offset)");
        }
    });
}

// ------------------------------------------------------------------ export

fn export(app: &mut App, ui: &mut Ui) {
    let conv = app.convention;
    let e = &mut app.drums.kit.export;
    ui.horizontal_wrapped(|ui| {
        egui::ComboBox::from_id_salt("kit_fmt").selected_text(e.format.label()).show_ui(ui, |ui| {
            for f in WavFormat::ALL {
                ui.selectable_value(&mut e.format, f, f.label());
            }
        });
        ui.label("Normalize");
        egui::ComboBox::from_id_salt("kit_norm").selected_text(e.normalize.label()).show_ui(ui, |ui| {
            for n in Normalize::ALL {
                ui.selectable_value(&mut e.normalize, n, n.label());
            }
        });
        ui.checkbox(&mut e.trim_tail, "Trim silent tail").on_hover_text("Keeps 50 ms after the last sound");
        ui.checkbox(&mut e.stereo, "Stereo").on_hover_text("Off: every file is mixed to mono");
    });
    ui.horizontal_wrapped(|ui| {
        ui.checkbox(&mut e.sfz, "SFZ map");
        ui.label("from key");
        let mut r = e.root as i32;
        if ui.add(egui::DragValue::new(&mut r).range(0..=127).speed(0.2).custom_formatter(move |v, _| conv.midi_to_name(v.round() as i32))).changed() {
            e.root = r as u8;
        }
        ui.label("File suffix");
        ui.add(egui::TextEdit::singleline(&mut e.suffix).desired_width(80.0));
        ui.checkbox(&mut e.overwrite, "Replace files").on_hover_text("Off: existing files are kept and new ones numbered");
    });
    if ui.button("Export kit…").on_hover_text("One one-shot WAV per pad (muted pads too), named after the pads").clicked() {
        if let Some(dir) = rfd::FileDialog::new().set_title("Folder for the kit").pick_folder() {
            app.status = match app.drums.kit.export(&dir) {
                Ok(f) => format!("Exported {} pads to {}", f.len(), dir.display()),
                Err(e) => format!("Kit export failed: {e:#}"),
            };
        }
    }
}
