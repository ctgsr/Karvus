//! Grouped panels for built-in devices with many controls (the FL-compatible engines, the
//! synths): parameters sorted into titled cards by their names ("Osc 1 …", "Filter …",
//! "Env 2 …"), or by a hand-made layout, each card with an envelope or filter graph when its
//! parameters make one (drag the points), and displays for Wave ROM, Modal percussion and
//! Vintage PCM. Everything goes through the lock-free `Shared`.

use crate::ui::HintExt as _;
use super::builtin::{f_of_x, freq_curve, freq_grid, param_knob_as, switch, switch_as, x_of_f};
use crate::dsp::effects::PK;
use crate::plugins::builtin::{modal, pcm, waverom, Desc, Shared};
use crate::ui::theme::*;
use egui::{pos2, vec2, Color32, Pos2, Rect, RichText, Sense, Stroke, Ui};

/// Hand-made layouts: (card title, parameter names).
fn layout(id: &str) -> Option<&'static [(&'static str, &'static [&'static str])]> {
    Some(match id {
        "karvus.waverom" => &[
            ("Oscillators", &["Wave 1", "Wave 2", "Osc 2 pitch", "Osc 2 detune", "Osc mix", "Table read"]),
            ("Wave scan", &["Scan", "Scan env", "Scan LFO", "Scan mode"]),
            ("Filter", &["Cutoff", "Resonance", "Filter env", "Key track"]),
            ("Amp envelope", &["Attack", "Decay", "Sustain", "Release"]),
            ("Env 2: filter and scan", &["Env 2 attack", "Env 2 decay", "Env 2 sustain", "Env 2 release"]),
            ("LFO and output", &["LFO rate", "Vibrato", "Velocity", "Spread", "DAC rate", "Volume"]),
        ],
        "karvus.modal" => &[
            ("Material", &["Material", "Modes", "Decay", "Damping", "Brightness", "Inharmonic"]),
            ("Strike", &["Position", "Hardness", "Noise", "Noise decay", "Tone", "Vel → bright"]),
            ("Play", &["Release damp", "Spread", "Tune", "Fine", "Volume"]),
        ],
        "karvus.autotune" => &[
            ("Notes", &["Transpose", "Follow", "Key", "Scale"]),
            ("Correction", &["Speed", "Amount", "Humanize", "Keep vibrato"]),
            ("Voice", &["Formant", "Mix", "Range"]),
        ],
        "karvus.harmonizer" => &[
            ("Notes", &["Lead", "Loosen", "Follow", "Key", "Scale", "Range"]),
            ("Voice 1", &["Voice 1 interval", "Voice 1 level", "Voice 1 pan", "Voice 1 delay", "Voice 1 formant"]),
            ("Voice 2", &["Voice 2 interval", "Voice 2 level", "Voice 2 pan", "Voice 2 delay", "Voice 2 formant"]),
            ("Voice 3", &["Voice 3 interval", "Voice 3 level", "Voice 3 pan", "Voice 3 delay", "Voice 3 formant"]),
            ("Voice 4", &["Voice 4 interval", "Voice 4 level", "Voice 4 pan", "Voice 4 delay", "Voice 4 formant"]),
        ],
        "karvus.vowel" => &[
            ("Mouth", &["Vowel", "Size", "Sharpness", "Voice"]),
            ("Movement", &["LFO depth", "LFO rate", "Follow level", "LFO sync", "LFO shape"]),
            ("Output", &["Mix", "Output"]),
        ],
        "karvus.threestage" => &[
            ("Route", &["Route", "Low split", "High split", "Mix", "Output"]),
            ("Stage 1", &["Stage 1 type", "Stage 1 drive", "Stage 1 bias", "Stage 1 tone", "Stage 1 feedback"]),
            ("Stage 2", &["Stage 2 type", "Stage 2 drive", "Stage 2 bias", "Stage 2 tone", "Stage 2 feedback"]),
            ("Stage 3", &["Stage 3 type", "Stage 3 drive", "Stage 3 bias", "Stage 3 tone", "Stage 3 feedback"]),
        ],
        "karvus.multidrive" => &[
            ("Lows", &["Low type", "Low drive", "Low level"]),
            ("Mids", &["Mid type", "Mid drive", "Mid level"]),
            ("Highs", &["High type", "High drive", "High level"]),
            ("Output", &["Low split", "High split", "Mix", "Output"]),
        ],
        "karvus.cloudreverb" => &[
            ("First echoes", &["Taps", "Tap length", "Tap shape", "Taps level"]),
            ("Tail", &["Decay", "Size", "Diffusion", "Damping", "Movement", "Movement rate"]),
            ("Output", &["Low cut", "High cut", "Width", "Seed", "Mix"]),
        ],
        "karvus.graindelay" => &[
            ("Delay", &["Time", "Feedback", "High cut", "Mix", "Sync"]),
            ("Grains", &["Grain size", "Density", "Spray", "Spread"]),
            ("Pitch", &["Pitch", "Random pitch", "Backwards"]),
        ],
        "karvus.crystal" => &[
            ("Pieces", &["Cut length", "Soft edges", "Cut every", "Backwards"]),
            ("Pitch", &["Interval", "Pitch from", "Key", "Scale"]),
            ("Delay", &["Wait", "Feedback", "High cut", "Width", "Mix"]),
        ],
        "karvus.banddelay" => &[
            ("Bands", &["From", "To", "Seed", "Bands", "Pattern"]),
            ("Times", &["Shortest", "Longest", "Shortest sync", "Longest sync"]),
            ("Echoes", &["Low feedback", "High feedback", "Spread", "Mix"]),
        ],
        "karvus.flangephaser" => &[
            ("Sweep", &["Rate", "Depth", "Together", "Stereo", "Sync"]),
            ("Flanger", &["Flange", "Flange feedback"]),
            ("Phaser", &["Phase", "Phase feedback"]),
            ("Output", &["Even out", "Mix", "Output"]),
        ],
        "karvus.wah" => &[
            ("Moved by", &["Pedal", "Sensitivity", "Moved by"]),
            ("Level", &["Attack", "Release"]),
            ("LFO", &["Rate", "Sync"]),
            ("Peak", &["Resonance", "Lowest", "Highest", "Kind"]),
            ("Output", &["Drive", "Mix", "Output"]),
        ],
        "karvus.randomgate" => &[
            ("Slices", &["Rate", "Uneven", "Width", "Width varies", "Sync"]),
            ("At random", &["Skip", "Level varies", "Places"]),
            ("Output", &["Soft", "Closed", "Mix", "Output"]),
        ],
        "karvus.spectralresonator" => &[
            ("Notes", &["Note", "Chord"]),
            ("Partials", &["Partials", "Decay", "Highs decay", "Stretch", "Odd only", "Brightness", "Shimmer"]),
            ("Output", &["Width", "Mix", "Output"]),
        ],
        "karvus.granularcloud" => &[
            ("Where", &["Position", "Position varies", "Backwards", "Spread", "Freeze"]),
            ("Grains", &["Size", "Density", "Softness"]),
            ("Pitch", &["Pitch", "Pitch varies", "Octaves only"]),
            ("Output", &["Feedback", "Mix", "Output"]),
        ],
        "karvus.triplecomb" => &[
            ("Combs", &["Note", "Feedback", "Damping", "Width", "Follow the pitch", "Range"]),
            ("Comb 1", &["Comb 1 tune", "Comb 1 level"]),
            ("Comb 2", &["Comb 2 tune", "Comb 2 level"]),
            ("Comb 3", &["Comb 3 tune", "Comb 3 level"]),
            ("Output", &["Mix", "Output"]),
        ],
        "karvus.drumbus" => &[
            ("Colour", &["Drive", "Crunch", "Damp"]),
            ("Boom", &["Boom", "Boom tune", "Boom length"]),
            ("Shape", &["Hits", "Tails", "Glue"]),
            ("Output", &["Mix", "Output"]),
        ],
        "karvus.bandimager" => &[
            ("Low", &["Low width", "Low pan"]),
            ("Low mid", &["Low mid width", "Low mid pan"]),
            ("High mid", &["High mid width", "High mid pan"]),
            ("High", &["High width", "High pan"]),
            ("Bands", &["Split 1", "Split 2", "Split 3", "Mix", "Output", "Hear it in mono"]),
        ],
        "karvus.amp" => &[
            ("Amp", &["Amp", "Gain", "Gate"]),
            ("Tone", &["Bass", "Middle", "Treble", "Presence"]),
            ("Power amp", &["Power", "Sag"]),
            ("Cabinet", &["Cabinet", "Off centre", "Distance", "Output"]),
        ],
        "karvus.ott" => &[
            ("Amount", &["Depth", "Time", "Upward", "Downward"]),
            ("Bands", &["Low split", "High split", "Low gain", "Mid gain", "High gain"]),
            ("Level", &["Input", "Output"]),
        ],
        "karvus.pcm" => &[
            ("Converter", &["Coding", "Bits", "Rate", "Anti-alias", "DAC error", "Drift"]),
            ("Output", &["Output filter", "Tone", "Noise floor", "Drive", "Output", "Mix"]),
        ],
        _ => return None,
    })
}

pub struct Group {
    pub title: String,
    pub params: Vec<usize>,
}

/// The card a parameter goes in, from its name.
fn key_of(name: &str) -> String {
    let lower = name.to_lowercase();
    let t: Vec<&str> = name.split_whitespace().collect();
    match lower.as_str() {
        "attack" | "decay" | "sustain" | "release" | "hold" => return "Envelope".into(),
        "cutoff" | "resonance" | "emphasis" | "reso" | "key track" | "keytrack" => return "Filter".into(),
        _ => {}
    }
    if t.len() >= 3 && (t[1].parse::<u32>().is_ok() || (t[1].len() == 1 && t[1].chars().all(|c| c.is_ascii_uppercase()))) {
        return format!("{} {}", t[0], t[1]);
    }
    if t.len() >= 2 {
        return t[0].to_string();
    }
    String::new()
}

/// The cards of device `d`, in parameter order.
pub fn groups(d: &Desc) -> Vec<Group> {
    let mut out: Vec<Group> = Vec::new();
    if let Some(l) = layout(d.id) {
        let mut used = vec![false; d.params.len()];
        for (title, names) in l {
            let params: Vec<usize> = names.iter().filter_map(|n| d.params.iter().position(|p| p.name == *n)).collect();
            for &i in &params {
                used[i] = true;
            }
            out.push(Group { title: title.to_string(), params });
        }
        let rest: Vec<usize> = (0..d.params.len()).filter(|i| !used[*i]).collect();
        if !rest.is_empty() {
            out.push(Group { title: "More".into(), params: rest });
        }
        return out;
    }
    let keys: Vec<String> = d.params.iter().map(|p| key_of(p.name)).collect();
    let count = |k: &str| keys.iter().filter(|x| *x == k).count();
    for (i, k) in keys.iter().enumerate() {
        let title = if k.is_empty() || count(k) < 2 { "Main".to_string() } else { k.clone() };
        match out.iter_mut().find(|g| g.title == title) {
            Some(g) => g.params.push(i),
            None => out.push(Group { title, params: vec![i] }),
        }
    }
    out
}

/// Whether `d` gets a grouped panel (else the plain knob row).
pub fn wants(d: &Desc) -> bool {
    layout(d.id).is_some() || (d.params.len() > 10 && groups(d).len() > 1)
}

pub fn panel(ui: &mut Ui, sh: &Shared) {
    let d = sh.desc;
    match d.id {
        "karvus.waverom" => wave_display(ui, sh),
        "karvus.modal" => partials_display(ui, sh),
        "karvus.pcm" => pcm_display(ui, sh),
        _ => {}
    }
    // rows of cards, as many as fit side by side (frames can't wrap by themselves)
    let gs = groups(d);
    let avail = ui.available_width();
    let mut rows: Vec<Vec<usize>> = vec![Vec::new()];
    let mut used = 0.0;
    for (gi, g) in gs.iter().enumerate() {
        let w = card_width(d, g) + 18.0;
        if used + w > avail && !rows.last().unwrap().is_empty() {
            rows.push(Vec::new());
            used = 0.0;
        }
        rows.last_mut().unwrap().push(gi);
        used += w;
    }
    egui::ScrollArea::vertical().id_salt("devpanel_scroll").auto_shrink([false, true]).show(ui, |ui| {
        for row in rows {
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing = vec2(6.0, 6.0);
                for gi in row {
                    ui.push_id(gi, |ui| card(ui, sh, &gs[gi]));
                }
            });
            ui.add_space(2.0);
        }
    });
}

/// A parameter's name without its card's title in front ("Osc 1 level" in "Osc 1": "Level").
fn short(name: &str, title: &str) -> String {
    match name.strip_prefix(title).map(str::trim_start) {
        Some(rest) if !rest.is_empty() && name.as_bytes().get(title.len()) == Some(&b' ') => {
            let mut c = rest.chars();
            c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
        }
        _ => name.to_string(),
    }
}

fn knob_count(d: &Desc, g: &Group) -> usize {
    g.params.iter().filter(|&&i| matches!(d.params[i].kind, PK::Lin(_) | PK::Log(_) | PK::Int | PK::Text(_) | PK::Shown(_))).count()
}

/// Inner width of a card: up to six knobs a row, at least a graph's width.
fn card_width(d: &Desc, g: &Group) -> f32 {
    let cols = knob_count(d, g).clamp(3, 6) as f32;
    let graphs = find_env(d, &g.params).is_some() || find_filter(d, &g.params).is_some();
    (cols * 58.0).max(if graphs { 220.0 } else { 0.0 })
}

fn card(ui: &mut Ui, sh: &Shared, g: &Group) {
    let d = sh.desc;
    let knobs: Vec<usize> = g.params.iter().copied().filter(|&i| matches!(d.params[i].kind, PK::Lin(_) | PK::Log(_) | PK::Int | PK::Text(_) | PK::Shown(_))).collect();
    let switches: Vec<usize> = g.params.iter().copied().filter(|&i| matches!(d.params[i].kind, PK::Toggle | PK::Choice(_))).collect();
    let width = card_width(d, g);
    egui::Frame::new().fill(pal::bg_raised()).corner_radius(cr(6.0)).inner_margin(6.0).show(ui, |ui| {
        ui.set_max_width(width);
        ui.vertical(|ui| {
            ui.label(RichText::new(&g.title).small().strong().color(pal::accent()));
            if let Some(e) = find_env(d, &g.params) {
                env_graph(ui, sh, e, width);
            }
            if let Some(f) = find_filter(d, &g.params) {
                filter_graph(ui, sh, f, width);
            }
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 2.0;
                for &i in &knobs {
                    param_knob_as(ui, sh, i, &short(d.params[i].name, &g.title));
                }
            });
            if !switches.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    for &i in &switches {
                        switch_as(ui, sh, i, &short(d.params[i].name, &g.title));
                    }
                });
            }
        });
    });
}

// ---------------------------------------------------------------- envelope graph

#[derive(Clone, Copy)]
struct Env {
    a: usize,
    d: usize,
    s: Option<usize>,
    r: usize,
}

fn find_env(d: &Desc, ps: &[usize]) -> Option<Env> {
    let by = |w: &str| ps.iter().copied().find(|&i| d.params[i].name.to_lowercase().ends_with(w) && !matches!(d.params[i].kind, PK::Choice(_) | PK::Toggle));
    Some(Env { a: by("attack")?, d: by("decay")?, s: by("sustain"), r: by("release")? })
}

/// Attack, decay, sustain and release drawn from the knobs' positions; drag the three
/// points (the middle one sets the sustain level too).
fn env_graph(ui: &mut Ui, sh: &Shared, e: Env, w: f32) {
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 64.0), Sense::click_and_drag());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, cr(4.0), pal::graph());
    let seg = (rect.width() - 8.0) / 3.6;
    let x0 = rect.left() + 4.0;
    let y = |v: f32| rect.bottom() - 4.0 - v * (rect.height() - 8.0);
    let (na, nd, nr) = (sh.norm(e.a) as f32, sh.norm(e.d) as f32, sh.norm(e.r) as f32);
    let ns = e.s.map(|s| sh.norm(s) as f32).unwrap_or(0.0);
    let xa = x0 + na * seg;
    let xd = xa + nd * seg;
    let xs = xd + seg * 0.6;
    let xr = xs + nr * seg;
    let pts = [pos2(x0, y(0.0)), pos2(xa, y(1.0)), pos2(xd, y(ns)), pos2(xs, y(ns)), pos2(xr, y(0.0))];
    // a soft fill under the curve, column by column
    let col = pal::accent();
    for k in 0..pts.len() - 1 {
        let (a, b) = (pts[k], pts[k + 1]);
        let n = ((b.x - a.x) / 3.0).ceil().max(1.0) as usize;
        for j in 0..n {
            let t = j as f32 / n as f32;
            let x = a.x + (b.x - a.x) * t;
            let yy = a.y + (b.y - a.y) * t;
            p.line_segment([pos2(x, yy), pos2(x, y(0.0))], Stroke::new(lw(1.0), col.gamma_multiply(0.12)));
        }
    }
    backdrop::curve(&p, Glows::Curves, pts.to_vec(), Stroke::new(lw(1.5), col));
    let handles = [pts[1], pts[2], pts[4]];
    let key = resp.id.with("env_drag");
    if resp.drag_started() {
        let at = ui.input(|i| i.pointer.press_origin()).unwrap_or_default();
        let best = handles.iter().enumerate().min_by(|a, b| a.1.distance(at).total_cmp(&b.1.distance(at))).filter(|(_, h)| h.distance(at) < 16.0).map(|(k, _)| k);
        ui.data_mut(|m| m.insert_temp(key, best));
    }
    let held: Option<usize> = ui.data(|m| m.get_temp(key)).flatten();
    if let (true, Some(h), Some(pp)) = (resp.dragged(), held, resp.interact_pointer_pos()) {
        let t = |from: f32| ((pp.x - from) / seg).clamp(0.0, 1.0) as f64;
        match h {
            0 => sh.set_norm(e.a, t(x0)),
            1 => {
                sh.set_norm(e.d, t(xa));
                if let Some(s) = e.s {
                    sh.set_norm(s, ((rect.bottom() - 4.0 - pp.y) / (rect.height() - 8.0)).clamp(0.0, 1.0) as f64);
                }
            }
            _ => sh.set_norm(e.r, t(xs)),
        }
    }
    if resp.drag_stopped() {
        ui.data_mut(|m| m.remove::<Option<usize>>(key));
    }
    let hover = resp.hover_pos();
    for (k, h) in handles.iter().enumerate() {
        let hot = held == Some(k) || hover.is_some_and(|q| q.distance(*h) < 10.0);
        p.circle_filled(*h, if hot { 5.0 } else { 3.5 }, if hot { pal::target() } else { col });
    }
    for (x, l) in [(x0 + 2.0, "A"), (xa + 2.0, "D"), (xd + 2.0, "S"), (xs + 2.0, "R")] {
        p.text(pos2(x, rect.top() + 2.0), egui::Align2::LEFT_TOP, l, fid(9.0), pal::text_dim());
    }
}

// ---------------------------------------------------------------- filter graph

#[derive(Clone, Copy)]
struct Filt {
    cut: usize,
    res: Option<usize>,
}

fn find_filter(d: &Desc, ps: &[usize]) -> Option<Filt> {
    let has = |i: usize, w: &[&str]| {
        let n = d.params[i].name.to_lowercase();
        !matches!(d.params[i].kind, PK::Choice(_) | PK::Toggle) && w.iter().any(|w| n.contains(w))
    };
    let cut = ps.iter().copied().find(|&i| has(i, &["cutoff"]))?;
    let res = ps.iter().copied().find(|&i| has(i, &["reso", "emphasis"]));
    Some(Filt { cut, res })
}

/// Cutoff in Hz: the value itself for a knob in Hz, else the knob's position over 20 Hz..20 kHz.
fn cut_hz(sh: &Shared, i: usize) -> f32 {
    match sh.desc.params[i].kind {
        PK::Log("Hz") | PK::Lin("Hz") => sh.get(i),
        _ => 20.0 * 1000f32.powf(sh.norm(i) as f32),
    }
}

fn set_cut_hz(sh: &Shared, i: usize, f: f32) {
    let p = &sh.desc.params[i];
    match p.kind {
        PK::Log("Hz") | PK::Lin("Hz") => sh.set(i, f.clamp(p.min, p.max)),
        _ => sh.set_norm(i, ((f / 20.0).ln() / 1000f32.ln()).clamp(0.0, 1.0) as f64),
    }
}

/// A resonant low-pass curve from the cutoff and resonance; drag the point (sideways:
/// cutoff, up: resonance).
fn filter_graph(ui: &mut Ui, sh: &Shared, f: Filt, w: f32) {
    let (rect, resp) = ui.allocate_exact_size(vec2(w, 64.0), Sense::click_and_drag());
    freq_grid(ui, rect, 24.0);
    let fc = cut_hz(sh, f.cut);
    let r = f.res.map(|i| sh.norm(i) as f32).unwrap_or(0.0);
    let q = 0.6 + r * r * 12.0;
    let db_of = |hz: f32| {
        let x = hz / fc;
        let m = ((1.0 - x * x).powi(2) + (x / q).powi(2)).sqrt();
        -20.0 * m.max(1e-6).log10()
    };
    freq_curve(ui, rect, 24.0, pal::accent(), 1.5, db_of);
    let y_of = |db: f32| rect.center().y - rect.height() * 0.5 * db.clamp(-24.0, 24.0) / 24.0;
    let dot = pos2(x_of_f(rect, fc), y_of(db_of(fc)));
    if resp.dragged() {
        if let Some(pp) = resp.interact_pointer_pos() {
            set_cut_hz(sh, f.cut, f_of_x(rect, pp.x));
            if let Some(ri) = f.res {
                sh.set_norm(ri, ((rect.bottom() - pp.y) / rect.height()).clamp(0.0, 1.0) as f64);
            }
        }
    }
    let hot = resp.hovered() || resp.dragged();
    ui.painter_at(rect).circle_filled(dot, if hot { 5.0 } else { 4.0 }, if hot { pal::target() } else { pal::accent() });
    ui.painter_at(rect).text(rect.right_top() + vec2(-3.0, 2.0), egui::Align2::RIGHT_TOP, if fc >= 1000.0 { format!("{:.1} kHz", fc / 1000.0) } else { format!("{fc:.0} Hz") }, fid(9.0), pal::text_dim());
}

// ---------------------------------------------------------------- device displays

fn param(sh: &Shared, name: &str) -> f32 {
    sh.desc.params.iter().position(|p| p.name == name).map(|i| sh.get(i)).unwrap_or(0.0)
}

/// The wave at a (fractional) scan position, like the engine reads it.
fn wave_at(pos: f32, ph: f32, smooth: bool, steps: bool) -> f32 {
    let w = waverom::waves();
    let pos = pos.clamp(0.0, (w.len() - 1) as f32);
    let read = |t: &[f32; waverom::TABLE]| {
        let x = ph * waverom::TABLE as f32;
        let i = x as usize % waverom::TABLE;
        if smooth { t[i] + (t[(i + 1) % waverom::TABLE] - t[i]) * x.fract() } else { t[i] }
    };
    if steps {
        return read(&w[pos.round() as usize]);
    }
    let i = pos.floor() as usize;
    let a = read(&w[i]);
    if i + 1 >= w.len() { a } else { a + (read(&w[i + 1]) - a) * pos.fract() }
}

/// Both oscillators' waves at the current scan, and (faint) where Env 2 takes the scan.
fn wave_display(ui: &mut Ui, sh: &Shared) {
    let scan = param(sh, "Scan");
    let env = param(sh, "Scan env");
    let smooth = param(sh, "Table read") > 0.5;
    let steps = param(sh, "Scan mode") > 0.5;
    ui.horizontal(|ui| {
        for (k, name) in ["Wave 1", "Wave 2"].iter().enumerate() {
            let base = param(sh, name);
            let (rect, _) = ui.allocate_exact_size(vec2(200.0, 70.0), Sense::hover());
            let p = ui.painter_at(rect);
            p.rect_filled(rect, cr(4.0), pal::graph());
            p.line_segment([pos2(rect.left(), rect.center().y), pos2(rect.right(), rect.center().y)], Stroke::new(lw(1.0), pal::graph_strong()));
            let line = |pos: f32, col: Color32, w: f32| {
                let pts: Vec<Pos2> = (0..=rect.width() as usize)
                    .map(|i| {
                        let ph = i as f32 / rect.width();
                        pos2(rect.left() + i as f32, rect.center().y - wave_at(pos, ph.min(0.9999), smooth, steps) * (rect.height() * 0.42))
                    })
                    .collect();
                p.add(egui::Shape::line(pts, Stroke::new(w, col)));
            };
            if env.abs() > 0.01 {
                line(base + scan + env, pal::wave().gamma_multiply(0.35), 1.0);
            }
            line(base + scan, if k == 0 { pal::accent() } else { pal::wave() }, 1.5);
            let i = ((base + scan).round() as usize).min(waverom::WAVE_NAMES.len() - 1);
            p.text(rect.left_top() + vec2(4.0, 2.0), egui::Align2::LEFT_TOP, format!("Osc {}: {}", k + 1, waverom::WAVE_NAMES[i]), fid(10.0), pal::text_dim());
        }
    });
}

/// Each partial as a bar over its ratio (log scale): height = level, brightness = ring time.
fn partials_display(ui: &mut Ui, sh: &Shared) {
    let v = sh.values();
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width().min(420.0), 70.0), Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, cr(4.0), pal::graph());
    let parts: Vec<(f32, f32, f32)> = (0..modal::MAX_MODES).filter_map(|i| modal::partial(&v, i, 0.8, true)).collect();
    let peak = parts.iter().fold(1e-6f32, |m, x| m.max(x.1));
    let longest = parts.iter().fold(1e-6f32, |m, x| m.max(x.2));
    let (lo, hi) = (0.4f32, 64.0f32);
    let x_of = |r: f32| rect.left() + 6.0 + (rect.width() - 12.0) * ((r / lo).ln() / (hi / lo).ln()).clamp(0.0, 1.0);
    for r in [1.0f32, 2.0, 4.0, 8.0, 16.0, 32.0] {
        let x = x_of(r);
        p.line_segment([pos2(x, rect.top()), pos2(x, rect.bottom())], Stroke::new(lw(1.0), pal::graph_grid()));
        p.text(pos2(x + 2.0, rect.bottom() - 2.0), egui::Align2::LEFT_BOTTOM, format!("×{r}"), fid(9.0), pal::text_dim());
    }
    for (r, a, t) in parts {
        let x = x_of(r);
        let h = (a / peak).sqrt() * (rect.height() - 16.0);
        let col = pal::accent().gamma_multiply(0.35 + 0.65 * (t / longest).sqrt());
        p.line_segment([pos2(x, rect.bottom() - 12.0), pos2(x, rect.bottom() - 12.0 - h)], Stroke::new(lw(3.0), col));
    }
    p.text(rect.left_top() + vec2(4.0, 2.0), egui::Align2::LEFT_TOP, "Partials: height = level, brightness = ring time", fid(9.0), pal::text_dim());
}

/// A decaying tone (dim) and what the converter makes of it.
fn pcm_display(ui: &mut Ui, sh: &Shared) {
    let v = sh.values();
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width().min(420.0), 80.0), Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, cr(4.0), pal::graph());
    let n = 480;
    let (input, out) = pcm::preview(&v, n, 48000.0);
    let line = |s: &[f32], col: Color32, w: f32| {
        let pts: Vec<Pos2> = s.iter().enumerate().map(|(i, x)| pos2(rect.left() + i as f32 / n as f32 * rect.width(), rect.center().y - x * rect.height() * 0.45)).collect();
        p.add(egui::Shape::line(pts, Stroke::new(w, col)));
    };
    line(&input, pal::dk(90, 90, 90), 1.0);
    line(&out, pal::accent(), 1.3);
    let coding = pcm::CODINGS.get(v[0].round() as usize).copied().unwrap_or("?");
    p.text(rect.left_top() + vec2(4.0, 2.0), egui::Align2::LEFT_TOP, format!("{coding}, {:.0} Hz: 10 ms of a 220 Hz tone", v[2]), fid(9.0), pal::text_dim());
}

// ---------------------------------------------------------------- meters

use crate::plugins::builtin::meters;

fn lu_text(v: f32) -> String {
    if v <= crate::dsp::loudness::SILENT + 1.0 { "–".into() } else { format!("{v:.1}") }
}

/// Loudness meter: the five readings, the momentary loudness of the last minute against the
/// target, and Reset.
pub fn loudness_panel(ui: &mut Ui, sh: &Shared) {
    let target = meters::TARGET_LUFS[(sh.get(0).round() as usize).min(meters::TARGET_LUFS.len() - 1)];
    let (m, s, i, lra, tp) = (sh.meter(meters::L_M), sh.meter(meters::L_S), sh.meter(meters::L_I), sh.meter(meters::L_LRA), sh.meter(meters::L_TP));
    ui.horizontal(|ui| {
        for (label, v, unit, big) in [("Integrated", i, "LUFS", true), ("Short-term", s, "LUFS", false), ("Momentary", m, "LUFS", false), ("Range", lra, "LU", false), ("True peak", tp, "dBTP", false)] {
            egui::Frame::new().fill(pal::bg_raised()).corner_radius(cr(6.0)).inner_margin(8.0).show(ui, |ui| {
                ui.vertical(|ui| {
                    ui.label(RichText::new(label).small().color(pal::text_dim()));
                    let col = if label == "True peak" && v > -1.0 {
                        pal::warn()
                    } else if big && v > crate::dsp::loudness::SILENT + 1.0 {
                        if (v - target).abs() <= 1.0 { pal::good() } else { pal::accent() }
                    } else {
                        ui.visuals().text_color()
                    };
                    let text = if label == "Range" { format!("{lra:.1}") } else { lu_text(v) };
                    ui.label(RichText::new(text).monospace().size(if big { 26.0 } else { 18.0 }).color(col));
                    ui.label(RichText::new(unit).small().color(pal::text_dim()));
                });
            });
        }
    });
    if i > crate::dsp::loudness::SILENT + 1.0 {
        let d = target - i;
        ui.label(RichText::new(if d.abs() <= 0.5 { "On target.".to_string() } else { format!("{:+.1} dB to reach {target} LUFS", d) }).small().color(pal::text_dim()));
    }
    // the last minute
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width().min(520.0), 110.0), Sense::hover());
    let p = ui.painter_at(rect);
    p.rect_filled(rect, cr(4.0), pal::graph());
    let (lo, hi) = (-50.0f32, 0.0f32);
    let y_of = |v: f32| rect.bottom() - (v.clamp(lo, hi) - lo) / (hi - lo) * rect.height();
    for v in [-40.0, -30.0, -20.0, -10.0] {
        p.line_segment([pos2(rect.left(), y_of(v)), pos2(rect.right(), y_of(v))], Stroke::new(lw(1.0), pal::graph_grid()));
        p.text(pos2(rect.left() + 3.0, y_of(v)), egui::Align2::LEFT_BOTTOM, format!("{v}"), fid(9.0), pal::text_dim());
    }
    p.line_segment([pos2(rect.left(), y_of(target)), pos2(rect.right(), y_of(target))], Stroke::new(lw(1.0), pal::good()));
    if let Some(sc) = &sh.scope {
        let mut h = vec![crate::dsp::loudness::SILENT; meters::L_HISTORY];
        sc.read(&mut h);
        let n = h.len() as f32;
        let mut seg: Vec<Pos2> = Vec::new();
        for (k, v) in h.iter().enumerate() {
            let x = rect.left() + k as f32 / n * rect.width();
            if *v > lo - 20.0 {
                seg.push(pos2(x, y_of(*v)));
            } else if seg.len() > 1 {
                p.add(egui::Shape::line(std::mem::take(&mut seg), Stroke::new(lw(1.3), pal::accent())));
            } else {
                seg.clear();
            }
        }
        if seg.len() > 1 {
            p.add(egui::Shape::line(seg, Stroke::new(lw(1.3), pal::accent())));
        }
    }
    p.text(rect.right_top() + vec2(-4.0, 2.0), egui::Align2::RIGHT_TOP, "momentary, last 60 s", fid(9.0), pal::text_dim());
    ui.horizontal(|ui| {
        switch(ui, sh, 0);
        if ui.button("Reset").hint("Start a new measurement (integrated, range and true peak)").clicked() {
            sh.set_meter(meters::L_RESET, 1.0);
        }
    });
}

/// Correlation meter: goniometer, correlation and balance bars.
pub fn correlation_panel(ui: &mut Ui, sh: &Shared) {
    let corr = sh.meter(meters::C_CORR);
    let bal = sh.meter(meters::C_BAL);
    let width = sh.meter(meters::C_WIDTH);
    ui.horizontal_top(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(170.0, 170.0), Sense::hover());
        let p = ui.painter_at(rect);
        p.rect_filled(rect, cr(4.0), pal::graph());
        let c = rect.center();
        let r = rect.width() * 0.45;
        for (a, b) in [(vec2(0.0, -1.0), vec2(0.0, 1.0)), (vec2(-1.0, 0.0), vec2(1.0, 0.0)), (vec2(-0.707, -0.707), vec2(0.707, 0.707)), (vec2(0.707, -0.707), vec2(-0.707, 0.707))] {
            p.line_segment([c + a * r, c + b * r], Stroke::new(lw(1.0), pal::graph_grid()));
        }
        p.text(c + vec2(0.0, -r - 1.0), egui::Align2::CENTER_BOTTOM, "M", fid(9.0), pal::text_dim());
        p.text(c + vec2(-r * 0.72, -r * 0.72), egui::Align2::RIGHT_BOTTOM, "L", fid(9.0), pal::text_dim());
        p.text(c + vec2(r * 0.72, -r * 0.72), egui::Align2::LEFT_BOTTOM, "R", fid(9.0), pal::text_dim());
        if let Some(sc) = &sh.scope {
            let mut x = vec![0f32; meters::C_SCOPE];
            sc.read(&mut x);
            // the ring has an even length and is written in whole pairs, so pairs line up
            let peak = x.iter().fold(1e-3f32, |m, v| m.max(v.abs()));
            let g = r / peak.max(0.05) * 0.7;
            let col = pal::wave().gamma_multiply(0.5);
            for pr in x.chunks_exact(2) {
                let (l, rr) = (pr[0], pr[1]);
                let pt = c + vec2((rr - l) * 0.707 * g, -(l + rr) * 0.707 * g);
                p.rect_filled(Rect::from_center_size(pt, vec2(1.5, 1.5)), 0.0, col);
            }
        }
        ui.vertical(|ui| {
            let bar = |ui: &mut Ui, label: &str, v: f32, lo: f32, hi: f32, text: String, warn: bool| {
                ui.label(RichText::new(label).small().color(pal::text_dim()));
                let (rect, _) = ui.allocate_exact_size(vec2(220.0, 14.0), Sense::hover());
                let p = ui.painter_at(rect);
                p.rect_filled(rect, cr(3.0), pal::graph());
                let x_of = |v: f32| rect.left() + (v.clamp(lo, hi) - lo) / (hi - lo) * rect.width();
                let z = x_of(0.0f32.clamp(lo, hi));
                let x = x_of(v);
                p.rect_filled(Rect::from_x_y_ranges(z.min(x)..=z.max(x).max(z.min(x) + 2.0), rect.y_range()), cr(3.0), if warn { pal::warn() } else { pal::accent() });
                p.line_segment([pos2(z, rect.top()), pos2(z, rect.bottom())], Stroke::new(lw(1.0), pal::text_dim()));
                ui.label(RichText::new(text).monospace().small());
            };
            bar(ui, "Correlation", corr, -1.0, 1.0, format!("{corr:+.2}"), corr < 0.0);
            bar(ui, "Balance (L – R)", bal, -12.0, 12.0, format!("{bal:+.1} dB"), bal.abs() > 6.0);
            bar(ui, "Width (side share)", width, 0.0, 1.0, format!("{:.0} %", width * 100.0), width > 0.6);
            if corr < 0.0 {
                ui.label(RichText::new("Below 0: parts of the sound cancel when played in mono.").small().color(pal::warn()));
            }
            param_knob_as(ui, sh, 0, "Window");
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::builtin::{all, create};

    /// Every device gets sensible cards: each parameter in exactly one, FL synths split up.
    #[test]
    fn every_parameter_has_one_card() {
        for d in all() {
            let g = groups(d);
            let mut seen = vec![0; d.params.len()];
            for x in &g {
                for &i in &x.params {
                    seen[i] += 1;
                }
            }
            assert!(seen.iter().all(|n| *n == 1), "{}: {seen:?}", d.id);
        }
        let primer = crate::plugins::builtin::find("karvus.primer").or_else(|| all().find(|d| d.name == "Primer")).unwrap();
        let titles: Vec<String> = groups(primer).into_iter().map(|g| g.title).collect();
        assert!(titles.iter().any(|t| t == "Osc 1") && titles.iter().any(|t| t == "Filter"), "{titles:?}");
        assert!(find_env(primer, &groups(primer).iter().find(|g| g.title == "Filter").unwrap().params).is_some(), "filter envelope graph");
    }

    /// The panels draw, and dragging the envelope's release point lengthens the release.
    #[test]
    fn panels_draw_and_envelopes_drag() {
        for d in all().filter(|d| wants(d) || d.id.ends_with("loudness") || d.id.ends_with("correlation")) {
            let p = create(d.id, 48000.0).unwrap();
            let sh = p.builtin_shared().unwrap();
            let ctx = egui::Context::default();
            for _ in 0..2 {
                let _ = ctx.run_ui(Default::default(), |ui| super::super::builtin::panel(ui, &sh, "t"));
            }
        }
        let p = create("karvus.waverom", 48000.0).unwrap();
        let sh = p.builtin_shared().unwrap();
        let rel = sh.desc.params.iter().position(|x| x.name == "Release").unwrap();
        let before = sh.norm(rel);
        let ctx = egui::Context::default();
        let mut t = 0.0;
        let mut frame = |ev: Vec<egui::Event>| {
            t += 1.0 / 60.0;
            let input = egui::RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1200.0, 900.0))), time: Some(t), events: ev, ..Default::default() };
            let out = ctx.run_ui(input, |ui| panel(ui, &sh));
            // the release point: the last circle painted in the amp envelope card
            out.shapes.iter().filter_map(|c| if let egui::Shape::Circle(c) = &c.shape { (c.radius == 3.5).then_some(c.center) } else { None }).collect::<Vec<_>>()
        };
        let circles = frame(vec![]);
        // envelope handles (radius 3.5): amp attack, decay, release, then env 2's
        assert_eq!(circles.len(), 6, "{circles:?}");
        let r = circles[2];
        let to = r + vec2(25.0, 0.0);
        frame(vec![egui::Event::PointerMoved(r)]);
        frame(vec![egui::Event::PointerButton { pos: r, button: egui::PointerButton::Primary, pressed: true, modifiers: Default::default() }]);
        for k in 1..=5 {
            frame(vec![egui::Event::PointerMoved(r + (to - r) * k as f32 / 5.0)]);
        }
        frame(vec![egui::Event::PointerButton { pos: to, button: egui::PointerButton::Primary, pressed: false, modifiers: Default::default() }]);
        assert!(sh.norm(rel) > before + 0.05, "release {before} -> {}", sh.norm(rel));
    }
}
