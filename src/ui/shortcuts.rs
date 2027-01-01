//! Keyboard shortcuts: one table of commands with their default keys; Settings > Shortcuts
//! rebinds them (saved as `settings.shortcuts`, only the changed ones). Every single-key command
//! goes through `pressed`; families of keys stay fixed (the computer piano, digits for clip keys
//! and syllables, arrows in the piano roll, Enter in text fields).

use egui::{Event, InputState, Key, KeyboardShortcut, Modifiers};
use super::HintExt as _;
use parking_lot::RwLock;
use std::collections::BTreeMap;

/// Where a command works. Commands of scopes that are live at once can't share a key.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Scope {
    Everywhere,
    Editor,
    Kit,
    Daw,
    Film,
    Picker,
}

impl Scope {
    pub fn label(self) -> &'static str {
        match self {
            Scope::Everywhere => "Everywhere",
            Scope::Editor => "Sample editor",
            Scope::Kit => "Drum kit",
            Scope::Daw => "Arrangement and piano roll",
            Scope::Film => "Video mode",
            Scope::Picker => "Mark samples",
        }
    }
    fn overlaps(self, o: Scope) -> bool {
        // the drum kit's keys only work on its tab, where it takes over A from the editor
        self == o || self == Scope::Everywhere || o == Scope::Everywhere
    }
}

macro_rules! commands {
    ($($v:ident, $id:literal, $label:literal, $scope:ident, [$($key:literal),*];)*) => {
        #[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
        pub enum Cmd { $($v),* }
        impl Cmd {
            pub const ALL: &'static [Cmd] = &[$(Cmd::$v),*];
            /// Saved in settings: keep stable.
            pub fn id(self) -> &'static str { match self { $(Cmd::$v => $id),* } }
            pub fn label(self) -> &'static str { match self { $(Cmd::$v => $label),* } }
            pub fn scope(self) -> Scope { match self { $(Cmd::$v => Scope::$scope),* } }
            pub fn default_keys(self) -> &'static [&'static str] { match self { $(Cmd::$v => &[$($key),*]),* } }
        }
    };
}

commands! {
    Open, "open", "Open", Everywhere, ["Ctrl+O"];
    Save, "save", "Save", Everywhere, ["Ctrl+S"];
    SaveAs, "save_as", "Save as", Everywhere, ["Ctrl+Shift+S"];
    Undo, "undo", "Undo", Everywhere, ["Ctrl+Z"];
    Redo, "redo", "Redo", Everywhere, ["Ctrl+Shift+Z", "Ctrl+Y"];
    Play, "play", "Play / stop", Everywhere, ["Space"];
    Copy, "copy", "Copy", Everywhere, ["Ctrl+C"];
    Cut, "cut", "Cut", Everywhere, ["Ctrl+X"];
    Paste, "paste", "Paste", Everywhere, ["Ctrl+V"];
    SelectAll, "select_all", "Select all", Everywhere, ["Ctrl+A"];
    Delete, "delete", "Delete", Everywhere, ["Delete", "Backspace"];
    Deselect, "deselect", "Deselect (and stop, in the editor)", Everywhere, ["Escape"];
    Settings, "settings", "Settings", Everywhere, ["Ctrl+Comma"];
    Themes, "themes", "Theme window", Everywhere, ["Ctrl+Shift+T"];
    Fullscreen, "fullscreen", "Full screen", Everywhere, ["Shift+F11"];
    Home, "home", "Cursor to the start", Editor, ["Home"];
    Crop, "crop", "Crop to the selection", Editor, ["Ctrl+T"];
    Compare, "compare", "A/B compare with the preview", Editor, ["A"];
    Export, "export", "Export (save as)", Editor, ["Ctrl+E"];
    QuickExport, "quick_export", "Quick export", Editor, ["Ctrl+Shift+E"];
    Multisample, "multisample", "Multisample", Editor, ["Ctrl+M"];
    TuneUp, "tune_up", "Tune target up a semitone", Editor, ["Ctrl+Up"];
    TuneDown, "tune_down", "Tune target down a semitone", Editor, ["Ctrl+Down"];
    TuneOctUp, "tune_oct_up", "Tune target up an octave", Editor, ["Ctrl+Shift+Up"];
    TuneOctDown, "tune_oct_down", "Tune target down an octave", Editor, ["Ctrl+Shift+Down"];
    KitDry, "kit_dry", "Hear the kit dry / played", Kit, ["A"];
    KitReference, "kit_reference", "Hear the reference", Kit, ["Shift+R"];
    KitLoop, "kit_loop", "Step loop on / off", Kit, ["K"];
    Duplicate, "duplicate", "Duplicate", Daw, ["Ctrl+D"];
    Record, "record", "Record", Daw, ["Ctrl+R"];
    Split, "split", "Split at the playhead", Daw, ["Ctrl+E"];
    ClipUp, "clip_up", "Audio clip up a semitone", Daw, ["Plus", "Equals"];
    ClipDown, "clip_down", "Audio clip down a semitone", Daw, ["Minus"];
    ClipOctUp, "clip_oct_up", "Audio clip up an octave", Daw, ["Shift+Plus", "Shift+Equals"];
    ClipOctDown, "clip_oct_down", "Audio clip down an octave", Daw, ["Shift+Minus"];
    ClipCentUp, "clip_cent_up", "Audio clip up a cent", Daw, ["Ctrl+Plus", "Ctrl+Equals"];
    ClipCentDown, "clip_cent_down", "Audio clip down a cent", Daw, ["Ctrl+Minus"];
    ClipReverse, "clip_reverse", "Reverse audio clips", Daw, ["Alt+R"];
    ClipUnique, "clip_unique", "Make clips unique", Daw, ["Alt+U"];
    Marker, "marker", "Add a marker", Daw, ["Ctrl+M"];
    Inspector, "inspector", "Show / hide the inspector", Daw, ["Ctrl+I"];
    Browser, "browser", "Show / hide the browser", Daw, ["Ctrl+B"];
    DockMax, "dock_max", "Maximise the dock", Daw, ["Ctrl+Shift+D"];
    DetailSwap, "detail_swap", "Devices / piano roll", Daw, ["Shift+Tab"];
    WinDevices, "win_devices", "Devices", Daw, ["F4"];
    WinRender, "win_render", "Render", Daw, ["F5"];
    WinInstrument, "win_instrument", "Instrument", Daw, ["F6"];
    WinPianoRoll, "win_piano_roll", "Piano roll", Daw, ["F7"];
    RollPitch, "roll_pitch", "Pitch lines in the piano roll", Daw, ["Alt+P"];
    WinPatterns, "win_patterns", "Patterns", Daw, ["F8"];
    WinMixer, "win_mixer", "Mixer", Daw, ["F9"];
    WinAutomation, "win_automation", "Automation", Daw, ["F10"];
    WinVideo, "win_video", "Video", Daw, ["F11"];
    WinPreview, "win_preview", "Preview", Daw, ["F12"];
    WinSession, "win_session", "Session (clip launcher)", Daw, ["F3"];
    WinMultiplayer, "win_multiplayer", "Multiplayer", Daw, ["Shift+F3"];
    WinChat, "win_chat", "Chat (multiplayer)", Daw, ["Shift+F4"];
    FilmSelect, "film_select", "Select tool", Film, ["V"];
    FilmRippleTool, "film_ripple", "Ripple tool", Film, ["B"];
    FilmRoll, "film_roll", "Roll tool", Film, ["N"];
    FilmSlip, "film_slip", "Slip tool", Film, ["Y"];
    FilmSlide, "film_slide", "Slide tool", Film, ["U"];
    FilmCut, "film_cut", "Cut tool", Film, ["C"];
    FilmRippleDelete, "film_ripple_delete", "Delete and close the gap", Film, ["Shift+Backspace", "Alt+Delete"];
    FilmTrimStart, "film_trim_start", "Trim the start to the playhead", Film, ["Q"];
    FilmTrimEnd, "film_trim_end", "Trim the end to the playhead", Film, ["W"];
    FilmPrevFrame, "film_prev_frame", "Back one frame", Film, ["Left"];
    FilmNextFrame, "film_next_frame", "Forward one frame", Film, ["Right"];
    FilmPrevCut, "film_prev_cut", "To the cut before", Film, ["Up"];
    FilmNextCut, "film_next_cut", "To the next cut", Film, ["Down"];
    FilmHide, "film_hide", "Hide / show the selected clips or object", Film, ["H"];
    FilmSolo, "film_solo", "Solo the selected tracks or object", Film, ["S"];
    FilmShowAll, "film_show_all", "Show everything, end solo", Film, ["Alt+H"];
    FilmLock, "film_lock", "Lock the selected clips' tracks or object", Film, ["Ctrl+L"];
    FilmUnlockAll, "film_unlock_all", "Unlock everything", Film, ["Ctrl+Shift+L"];
    SpaceMove, "space_move", "3D: move", Film, ["E"];
    SpaceTurn, "space_turn", "3D: turn", Film, ["R"];
    SpaceScale, "space_scale", "3D: size", Film, ["T"];
    SpaceFocus, "space_focus", "3D: look at the selected object", Film, ["F"];
    SpaceFree, "space_free", "3D: look around freely / through the camera", Film, ["O"];
    FilmHome, "film_home", "To the start", Film, ["Home"];
    PickIn, "pick_in", "Start of the sample", Picker, ["I"];
    PickOut, "pick_out", "End of the sample", Picker, ["O"];
    PickNext, "pick_next", "Mark the next sound", Picker, ["N"];
    PickPrev, "pick_prev", "Mark the sound before", Picker, ["P"];
    PickAdd, "pick_add", "Add the sample", Picker, ["Enter"];
}

/// "Ctrl+Shift+Z" -> the shortcut. Ctrl means Cmd on macOS.
pub fn parse(s: &str) -> Option<KeyboardShortcut> {
    let mut m = Modifiers::NONE;
    let mut key = None;
    for part in s.split('+').map(str::trim) {
        match part {
            "Ctrl" | "Cmd" => m = m | Modifiers::COMMAND,
            "Shift" => m = m | Modifiers::SHIFT,
            "Alt" => m = m | Modifiers::ALT,
            k => key = Some(Key::from_name(k)?),
        }
    }
    Some(KeyboardShortcut::new(m, key?))
}

/// The shortcut as `parse` reads it.
pub fn format(k: &KeyboardShortcut) -> String {
    let mut s = String::new();
    if k.modifiers.command || k.modifiers.ctrl || k.modifiers.mac_cmd {
        s += "Ctrl+";
    }
    if k.modifiers.shift {
        s += "Shift+";
    }
    if k.modifiers.alt {
        s += "Alt+";
    }
    s + k.logical_key.name()
}

/// For people: "Ctrl+," and "Up" rather than the saved names.
pub fn pretty(k: &KeyboardShortcut) -> String {
    let s = format(k);
    let (mods, key) = s.rsplit_once('+').map(|(a, b)| (format!("{a}+"), b.to_string())).unwrap_or((String::new(), s.clone()));
    let key = match k.logical_key {
        Key::Comma => ",".into(),
        Key::Plus => "+".into(),
        Key::Minus => "-".into(),
        Key::Equals => "=".into(),
        Key::ArrowUp => "Up".into(),
        Key::ArrowDown => "Down".into(),
        Key::ArrowLeft => "Left".into(),
        Key::ArrowRight => "Right".into(),
        Key::Escape => "Esc".into(),
        _ => key,
    };
    mods + &key
}

type Table = BTreeMap<&'static str, Vec<KeyboardShortcut>>;
static TABLE: RwLock<Option<Table>> = RwLock::new(None);
// While Settings waits for a new key, no command fires: the input time it last drew the
// waiting editor at (so closing Settings mid-wait can't leave the keys dead). Per thread:
// the UI is drawn on one, and parallel tests each have their own.
thread_local! {
    static RECORDING: std::cell::Cell<f64> = const { std::cell::Cell::new(0.0) };
}

fn recording(now: f64) -> bool {
    let t = RECORDING.with(|r| r.get());
    t > 0.0 && now - t < 0.5
}

fn build(over: &BTreeMap<String, Vec<String>>) -> Table {
    Cmd::ALL
        .iter()
        .map(|c| {
            let keys = match over.get(c.id()) {
                Some(v) => v.iter().filter_map(|s| parse(s)).collect(),
                None => c.default_keys().iter().filter_map(|s| parse(s)).collect(),
            };
            (c.id(), keys)
        })
        .collect()
}

/// Read the bindings from the settings again (after Settings changed them).
pub fn reload() {
    *TABLE.write() = Some(build(&crate::settings::get().shortcuts));
}

/// The keys of `c`.
pub fn keys(c: Cmd) -> Vec<KeyboardShortcut> {
    if TABLE.read().is_none() {
        reload();
    }
    TABLE.read().as_ref().and_then(|t| t.get(c.id()).cloned()).unwrap_or_default()
}

/// The first key of `c` for labels, e.g. "Ctrl+S" (empty when it has none).
pub fn label(c: Cmd) -> String {
    keys(c).first().map(pretty).unwrap_or_default()
}

/// `text` followed by the command's key in brackets, for menu items and hover text.
pub fn with_key(text: &str, c: Cmd) -> String {
    match label(c) {
        k if k.is_empty() => text.to_string(),
        k => format!("{text}  ({k})"),
    }
}

/// Take one press of `k` (exact modifiers, so Ctrl+S doesn't fire with Ctrl+Shift+S).
fn take(i: &mut InputState, k: &KeyboardShortcut) -> bool {
    let mut hit = false;
    i.events.retain(|e| match e {
        Event::Key { key, pressed: true, modifiers, .. } if !hit && *key == k.logical_key && modifiers.matches_exact(k.modifiers) => {
            hit = true;
            false
        }
        _ => true,
    });
    hit
}

thread_local! {
    /// Commands from buttons, with how many frames they have waited.
    static ASKED: std::cell::RefCell<Vec<(Cmd, u8)>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Do `c` as if its key was pressed: whatever the key would reach takes it in the next frame.
pub fn ask(c: Cmd) {
    ASKED.with(|a| a.borrow_mut().push((c, 0)));
}

/// Once a frame: drop the commands that nothing wanted.
pub fn tick() {
    ASKED.with(|a| {
        a.borrow_mut().retain_mut(|x| {
            x.1 += 1;
            x.1 <= 2
        })
    });
}

/// Was `c` pressed this frame? Takes the key press, so it fires once.
pub fn pressed(i: &mut InputState, c: Cmd) -> bool {
    if recording(i.time) {
        return false;
    }
    let asked = ASKED.with(|a| {
        let mut a = a.borrow_mut();
        a.iter().position(|x| x.0 == c).map(|n| a.remove(n)).is_some()
    });
    if asked {
        return true;
    }
    let ks = keys(c);
    let mut hit = ks.iter().any(|k| take(i, k));
    // egui turns Ctrl+C / X / V into clipboard events (the key press itself may not arrive):
    // they count while the command keeps its usual key
    let usual = |key: Key| ks.iter().any(|k| k.logical_key == key && k.modifiers.matches_exact(Modifiers::COMMAND));
    hit |= match c {
        Cmd::Copy => usual(Key::C) && i.events.iter().any(|e| matches!(e, Event::Copy)),
        Cmd::Cut => usual(Key::X) && i.events.iter().any(|e| matches!(e, Event::Cut)),
        Cmd::Paste => usual(Key::V) && i.events.iter().any(|e| matches!(e, Event::Paste(_))),
        _ => false,
    };
    hit
}

/// Shorthand for `ui.input_mut(|i| pressed(i, c))`.
pub fn on(ui: &egui::Ui, c: Cmd) -> bool {
    ui.input_mut(|i| pressed(i, c))
}

/// Narrower than this, a command's keys go under its name.
const NARROW: f32 = 520.0;

/// Settings > Shortcuts: every command with its keys; click one to change it (the next key
/// pressed), × removes one, + adds one, Reset goes back to the default.
pub fn editor(ui: &mut egui::Ui, prefs: &mut crate::settings::Settings) {
    use super::theme::pal;
    let rec_id = egui::Id::NULL.with("shortcut_recording");
    // (command index, binding index: usize::MAX adds one)
    let mut rec: Option<(usize, usize)> = ui.data(|d| d.get_temp(rec_id)).flatten();
    if let Some((ci, bi)) = rec {
        let got = ui.input_mut(|i| {
            let mut got = None;
            i.events.retain(|e| match e {
                Event::Key { key, pressed: true, modifiers, .. } if got.is_none() => {
                    got = Some(if *key == Key::Escape && modifiers.is_none() { None } else { Some(KeyboardShortcut::new(*modifiers, *key)) });
                    false
                }
                _ => true,
            });
            got
        });
        if let Some(got) = got {
            if let Some(k) = got {
                let c = Cmd::ALL[ci];
                let mut v: Vec<String> = keys_in(prefs, c);
                let s = format(&KeyboardShortcut::new(clean(k.modifiers), k.logical_key));
                if bi < v.len() {
                    v[bi] = s;
                } else if !v.contains(&s) {
                    v.push(s);
                }
                set_keys(prefs, c, v);
            }
            rec = None;
        }
    }
    let table = build(&prefs.shortcuts);
    let clash = |c: Cmd, k: &KeyboardShortcut| -> Option<Cmd> {
        Cmd::ALL.iter().copied().find(|o| *o != c && o.scope().overlaps(c.scope()) && table.get(o.id()).is_some_and(|v| v.contains(k)))
    };
    ui.label(egui::RichText::new("Click a key to change it, then press the new one (Esc: keep the old one).").color(pal::text_dim()));
    for scope in [Scope::Everywhere, Scope::Daw, Scope::Film, Scope::Editor, Scope::Kit, Scope::Picker] {
        ui.add_space(4.0);
        ui.label(egui::RichText::new(scope.label()).strong());
        let mut keys = |ui: &mut egui::Ui, ci: usize, c: &Cmd| {
            let ks = table.get(c.id()).cloned().unwrap_or_default();
            let mut remove = None;
            for (bi, k) in ks.iter().enumerate() {
                let waiting = rec == Some((ci, bi));
                let other = clash(*c, k);
                let text = if waiting { "press a key…".to_string() } else { pretty(k) };
                let col = if other.is_some() { pal::warn() } else { pal::text() };
                let r = ui.add(egui::Button::new(egui::RichText::new(text).monospace().color(col)).selected(waiting));
                let r = match other {
                    Some(o) => r.hint(format!("Also {} ({})", o.label(), o.scope().label())),
                    None => r.hint("Click, then press the new key"),
                };
                if r.clicked() {
                    rec = Some((ci, bi));
                }
                if ui.small_button("×").hint("Remove this key").clicked() {
                    remove = Some(bi);
                }
            }
            let adding = rec == Some((ci, usize::MAX));
            if ui.add(egui::Button::new(if adding { "press a key…" } else { "+" }).small().selected(adding)).hint("Add another key").clicked() {
                rec = Some((ci, usize::MAX));
            }
            if let Some(bi) = remove {
                let mut v = keys_in(prefs, *c);
                if bi < v.len() {
                    v.remove(bi);
                }
                set_keys(prefs, *c, v);
            }
            if prefs.shortcuts.contains_key(c.id()) && ui.small_button("Reset").clicked() {
                prefs.shortcuts.remove(c.id());
            }
        };
        let cmds = Cmd::ALL.iter().enumerate().filter(|(_, c)| c.scope() == scope);
        if ui.available_width() < super::theme::ts(NARROW) {
            // (a phone, the sample editor's side panel)
            for (ci, c) in cmds {
                ui.add(egui::Label::new(c.label()).wrap());
                ui.horizontal_wrapped(|ui| keys(ui, ci, c));
                ui.add_space(4.0);
            }
            continue;
        }
        egui::Grid::new(ui.scope_id().with(scope.label())).num_columns(2).spacing([12.0, 2.0]).striped(true).show(ui, |ui| {
            for (ci, c) in cmds {
                ui.label(c.label());
                ui.horizontal(|ui| keys(ui, ci, c));
                ui.end_row();
            }
        });
    }
    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        if ui.add_enabled(!prefs.shortcuts.is_empty(), egui::Button::new("Reset all")).hint("Every command back to its default keys").clicked() {
            prefs.shortcuts.clear();
        }
        let ask = ui.button("Save…").hint("Save your shortcuts to a file (to share them or keep them for another computer)").clicked();
        if let Some(mut p) = crate::ui::dialog::FileDialog::new().add_filter("Karvus shortcuts", &["json"]).set_file_name("karvus-shortcuts.json").save_at(ui, ask) {
            if p.extension().is_none() {
                p.set_extension("json");
            }
            let msg = match save_file(&p, &prefs.shortcuts) {
                Ok(()) => format!("Saved to {}", p.display()),
                Err(e) => format!("Couldn't save: {e:#}"),
            };
            ui.data_mut(|d| d.insert_temp(egui::Id::NULL.with("shortcut_file_msg"), msg));
        }
        let ask = ui.button("Load…").hint("Use the shortcuts saved in a file (the keys it doesn't name go back to their defaults)").clicked();
        if let Some(p) = crate::ui::dialog::FileDialog::new().add_filter("Karvus shortcuts", &["json"]).file_at(ui, ask) {
            let msg = match load_file(&p) {
                Ok(m) => {
                    let n = m.len();
                    prefs.shortcuts = m;
                    format!("Loaded {n} changed command(s)")
                }
                Err(e) => format!("Couldn't load: {e:#}"),
            };
            ui.data_mut(|d| d.insert_temp(egui::Id::NULL.with("shortcut_file_msg"), msg));
        }
        if let Some(m) = ui.data(|d| d.get_temp::<String>(egui::Id::NULL.with("shortcut_file_msg"))) {
            ui.label(egui::RichText::new(m).small().color(pal::text_dim()));
        }
    });
    let now = ui.input(|i| i.time).max(1e-6);
    RECORDING.with(|r| r.set(if rec.is_some() { now } else { 0.0 }));
    ui.data_mut(|d| d.insert_temp(rec_id, rec));
}

/// A shortcuts file: the changed commands, by id.
#[derive(serde::Serialize, serde::Deserialize)]
struct ShortcutFile {
    karvus_shortcuts: u32,
    shortcuts: BTreeMap<String, Vec<String>>,
}

pub fn save_file(path: &std::path::Path, m: &BTreeMap<String, Vec<String>>) -> anyhow::Result<()> {
    let f = ShortcutFile { karvus_shortcuts: 1, shortcuts: m.clone() };
    std::fs::write(path, serde_json::to_string_pretty(&f)?)?;
    Ok(())
}

/// Read a shortcuts file, keeping only known commands and keys that parse.
pub fn load_file(path: &std::path::Path) -> anyhow::Result<BTreeMap<String, Vec<String>>> {
    let f: ShortcutFile = serde_json::from_str(&std::fs::read_to_string(path)?).map_err(|e| anyhow::anyhow!("not a Karvus shortcuts file ({e})"))?;
    Ok(f.shortcuts
        .into_iter()
        .filter(|(id, _)| Cmd::ALL.iter().any(|c| c.id() == id))
        .map(|(id, keys)| (id, keys.into_iter().filter(|k| parse(k).is_some()).collect()))
        .collect())
}

/// Only the modifiers a binding keeps (Ctrl / Cmd as one).
fn clean(m: Modifiers) -> Modifiers {
    let mut o = Modifiers::NONE;
    if m.command || m.ctrl || m.mac_cmd {
        o = o | Modifiers::COMMAND;
    }
    if m.shift {
        o = o | Modifiers::SHIFT;
    }
    if m.alt {
        o = o | Modifiers::ALT;
    }
    o
}

fn keys_in(prefs: &crate::settings::Settings, c: Cmd) -> Vec<String> {
    prefs.shortcuts.get(c.id()).cloned().unwrap_or_else(|| c.default_keys().iter().map(|s| s.to_string()).collect())
}

fn set_keys(prefs: &mut crate::settings::Settings, c: Cmd, v: Vec<String>) {
    let def: Vec<String> = c.default_keys().iter().map(|s| s.to_string()).collect();
    if v == def {
        prefs.shortcuts.remove(c.id());
    } else {
        prefs.shortcuts.insert(c.id().to_string(), v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The keys go under the names where there is no room beside them (a phone).
    #[test]
    fn the_list_fits_a_phone() {
        for w in [280.0, 340.0, 700.0] {
            let ctx = egui::Context::default();
            let mut prefs = crate::settings::Settings::default();
            for _ in 0..3 {
                let input = egui::RawInput { screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(w, 800.0))), ..Default::default() };
                let _ = ctx.run_ui(input, |ui| {
                    let room = ui.available_width();
                    let used = ui.scope(|ui| editor(ui, &mut prefs)).response.rect.width();
                    assert!(used <= room + 1.0, "{used} in {room}");
                });
            }
        }
    }

    #[test]
    fn shortcut_table() {
        // every default parses and prints back the same
        for c in Cmd::ALL {
            assert!(!c.default_keys().is_empty(), "{c:?}");
            for k in c.default_keys() {
                let p = parse(k).unwrap_or_else(|| panic!("{c:?}: {k}"));
                assert_eq!(format(&p), *k);
            }
        }
        // ids are unique
        let mut ids: Vec<_> = Cmd::ALL.iter().map(|c| c.id()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), Cmd::ALL.len());
        // the defaults don't clash
        let t = build(&BTreeMap::new());
        for (ai, a) in Cmd::ALL.iter().enumerate() {
            for b in &Cmd::ALL[ai + 1..] {
                if a.scope().overlaps(b.scope()) {
                    for k in &t[a.id()] {
                        assert!(!t[b.id()].contains(k), "{a:?} and {b:?} share {}", format(k));
                    }
                }
            }
        }
        // an override replaces the defaults
        let t = build(&BTreeMap::from([("play".to_string(), vec!["Ctrl+Shift+P".to_string()])]));
        assert_eq!(t["play"], vec![KeyboardShortcut::new(Modifiers::COMMAND | Modifiers::SHIFT, Key::P)]);
    }

    #[test]
    fn rebind_in_settings() {
        use egui::{PointerButton, Pos2, RawInput, Rect};
        let ctx = egui::Context::default();
        let mut prefs = crate::settings::Settings::default();
        let mut t = 0.0;
        let mut frame = |prefs: &mut crate::settings::Settings, events: Vec<Event>| {
            t += 1.0 / 60.0;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, egui::vec2(700.0, 3000.0))), time: Some(t), events, ..Default::default() };
            let out = ctx.run_ui(input, |ui| editor(ui, prefs));
            out.shapes.iter().filter_map(|cs| if let egui::epaint::Shape::Text(ts) = &cs.shape { Some((ts.galley.text().to_string(), ts.visual_bounding_rect().center())) } else { None }).collect::<Vec<_>>()
        };
        let labels = frame(&mut prefs, vec![]);
        // Play's key: the first "Space" painted
        let at = labels.iter().find(|(s, _)| s == "Space").expect("Space is shown").1;
        for ev in [
            vec![Event::PointerMoved(at)],
            vec![Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: true, modifiers: Default::default() }],
            vec![Event::PointerButton { pos: at, button: PointerButton::Primary, pressed: false, modifiers: Default::default() }],
        ] {
            frame(&mut prefs, ev);
        }
        let labels = frame(&mut prefs, vec![]);
        assert!(labels.iter().any(|(s, _)| s == "press a key…"), "waiting for the key");
        let key = Event::Key { key: Key::P, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::COMMAND | Modifiers::SHIFT };
        frame(&mut prefs, vec![key]);
        assert_eq!(prefs.shortcuts.get("play"), Some(&vec!["Ctrl+Shift+P".to_string()]));
        // a key another command has is marked (Ctrl+S on Play clashes with Save)
        prefs.shortcuts.insert("play".into(), vec!["Ctrl+S".into()]);
        let labels = frame(&mut prefs, vec![]);
        assert_eq!(labels.iter().filter(|(s, _)| s == "Ctrl+S").count(), 2);
    }

    #[test]
    fn shortcut_files() {
        let tmp = crate::video::TempFile::new("karvus_keys", "json").unwrap();
        let m = BTreeMap::from([("play".to_string(), vec!["Ctrl+Shift+P".to_string()]), ("save".to_string(), vec![])]);
        save_file(&tmp.0, &m).unwrap();
        assert_eq!(load_file(&tmp.0).unwrap(), m);
        // unknown commands and keys that don't parse are dropped
        std::fs::write(&tmp.0, r#"{"karvus_shortcuts":1,"shortcuts":{"nope":["A"],"undo":["Ctrl+Bogus","Ctrl+U"]}}"#).unwrap();
        assert_eq!(load_file(&tmp.0).unwrap(), BTreeMap::from([("undo".to_string(), vec!["Ctrl+U".to_string()])]));
        std::fs::write(&tmp.0, "{}").unwrap();
        assert!(load_file(&tmp.0).is_err());
    }

    #[test]
    fn exact_modifiers() {
        let ctx = egui::Context::default();
        let key = |k: Key, m: Modifiers| Event::Key { key: k, physical_key: None, pressed: true, repeat: false, modifiers: m };
        let mut hit = (false, false);
        let _ = ctx.run_ui(egui::RawInput { events: vec![key(Key::S, Modifiers::COMMAND | Modifiers::SHIFT)], ..Default::default() }, |ui| {
            hit = ui.input_mut(|i| (pressed(i, Cmd::Save), pressed(i, Cmd::SaveAs)));
        });
        assert_eq!(hit, (false, true), "Ctrl+Shift+S is Save as, not Save");
    }
}
