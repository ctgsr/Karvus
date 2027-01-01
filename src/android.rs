//! The app for phones and tablets: how it starts, and what it asks Android for. The other half
//! is Java (android/java/…): `KarvusActivity`, whose public methods are called here, and which
//! calls the `Java_…` functions below from threads of its own. android/build.sh packs both.

use jni::objects::{JClass, JObject, JString, JValue};
use jni::{EnvUnowned, JavaVM, jni_sig, jni_str};
use parking_lot::Mutex;
use std::path::PathBuf;
use std::sync::OnceLock;
use winit::platform::android::activity::AndroidApp;

/// The activity. (Android keeps it as long as the process: android_main ends the process when
/// the activity goes.)
static APP: OnceLock<AndroidApp> = OnceLock::new();
static CTX: OnceLock<egui::Context> = OnceLock::new();

/// What Java said since the last frame.
struct Heard {
    events: Vec<egui::Event>,
    /// The keyboard was put away.
    put_away: bool,
    /// Covered edges in pixels: left, top, right, bottom.
    insets: Option<[i32; 4]>,
    picking: bool,
    picked: Option<Result<Vec<PathBuf>, String>>,
    leaving: bool,
    /// The phone is held the other way than the screen shows.
    tilted: bool,
    /// May Karvus use the phone's files? And where they are: folders with their names.
    allowed: bool,
    volumes: Vec<(PathBuf, String)>,
}

static HEARD: Mutex<Heard> = Mutex::new(Heard { events: Vec::new(), put_away: false, insets: None, picking: false, picked: None, leaving: false, tilted: false, allowed: false, volumes: Vec::new() });

/// Called by the activity on a thread of its own.
#[unsafe(no_mangle)]
fn android_main(app: AndroidApp) {
    let _ = APP.set(app.clone());
    // where our files go (platform.rs reads these on every system)
    if let Some(dir) = app.internal_data_path() {
        let home = ask_path(jni_str!("folder")).unwrap_or_else(|| dir.clone());
        let programs = ask_path(jni_str!("programs"));
        // SAFETY: nothing else of ours runs yet
        unsafe {
            std::env::set_var("HOME", &home);
            std::env::set_var("XDG_CONFIG_HOME", dir.join("config"));
            std::env::set_var("XDG_DATA_HOME", dir.join("data"));
            std::env::set_var("XDG_CACHE_HOME", dir.join("cache"));
            std::env::set_var("TMPDIR", dir.join("tmp"));
            if let Some(p) = programs {
                std::env::set_var("KARVUS_FFMPEG_DIR", p);
            }
        }
        // (left over from a run that Android ended)
        let _ = std::fs::remove_dir_all(dir.join("tmp"));
        let _ = std::fs::create_dir_all(dir.join("tmp"));
    }
    crate::settings::load();
    crate::log::catch_panics();
    let options = eframe::NativeOptions { android_app: Some(app), ..Default::default() };
    let run = eframe::run_native("Karvus", options, Box::new(|cc| {
        let _ = CTX.set(cc.egui_ctx.clone());
        Ok(Box::new(crate::app::App::new(cc, None)))
    }));
    if let Err(e) = run {
        crate::log::say!("app", "could not start the window: {e}");
    }
    // an event loop can only be made once in a process: the next start gets a new one
    crate::platform::quick_exit(0);
}

// ---------------------------------------------------------------------- asking Java

/// Call something on the activity.
fn with<T>(f: impl FnOnce(&mut jni::Env, &JObject) -> jni::errors::Result<T>) -> Option<T> {
    let app = APP.get()?;
    // SAFETY: both pointers are the running app's
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) };
    let r = vm.attach_current_thread(|env| {
        // SAFETY: a global reference that lives as long as the activity; not ours to delete, and
        // a JObject doesn't
        let activity = unsafe { JObject::from_raw(env, app.activity_as_ptr().cast()) };
        let r = f(env, &activity);
        if r.is_err() {
            // (an exception left pending would end the app at the next call)
            env.exception_clear();
        }
        r
    });
    match r {
        Ok(v) => Some(v),
        Err(e) => {
            crate::log::say!("app", "Android refused: {e}");
            None
        }
    }
}

fn ask_path(name: &jni::strings::JNIStr) -> Option<PathBuf> {
    with(|env, a| {
        let o = env.call_method(a, name, jni_sig!("()Ljava/lang/String;"), &[])?.l()?;
        JString::cast_local(env, o)?.try_to_string(env)
    })
    .map(PathBuf::from)
}

/// May Karvus record? If not yet, Android asks now, and the next try can work.
pub fn microphone() -> bool {
    with(|env, a| env.call_method(a, jni_str!("microphone"), jni_sig!("()Z"), &[])?.z()).unwrap_or(false)
}

/// Turn the screen from upright to on its side, or back.
pub fn rotate() {
    HEARD.lock().tilted = false;
    with(|env, a| env.call_method(a, jni_str!("rotate"), jni_sig!("()V"), &[]).map(|_| ()));
}

/// Is the phone held the other way than the screen shows, without the screen following?
pub fn tilted() -> bool {
    HEARD.lock().tilted
}

/// Go to the background, as the back button does in other apps.
pub fn to_back() {
    with(|env, a| env.call_method(a, jni_str!("toBack"), jni_sig!("()V"), &[]).map(|_| ()));
}

/// May Karvus use all of the phone's files, as on a computer?
pub fn all_files() -> bool {
    HEARD.lock().allowed
}

/// Where they are (the phone, an SD card…), with names; none while Karvus may not.
pub fn volumes() -> Vec<(PathBuf, String)> {
    HEARD.lock().volumes.clone()
}

/// Ask for them: Android shows a page of its settings.
pub fn ask_all_files() {
    with(|env, a| env.call_method(a, jni_str!("askFiles"), jni_sig!("()V"), &[]).map(|_| ()));
}

/// Open the system's file picker. `picked` has the copies later.
pub fn pick(several: bool) {
    HEARD.lock().picking = true;
    if with(|env, a| env.call_method(a, jni_str!("pick"), jni_sig!("(Z)V"), &[JValue::from(several)]).map(|_| ())).is_none() {
        HEARD.lock().picking = false;
    }
}

pub fn picking() -> bool {
    HEARD.lock().picking
}

pub fn picked() -> Option<Result<Vec<PathBuf>, String>> {
    HEARD.lock().picked.take()
}

// ---------------------------------------------------------------------- every frame

/// Put what Java said into the frame's input.
pub fn input(ctx: &egui::Context, raw: &mut egui::RawInput) {
    let ppp = ctx.pixels_per_point();
    let mut h = HEARD.lock();
    // the keyboard is a window of its own: Karvus's doesn't lose the text field for it
    raw.focused = true;
    raw.events.retain(|e| !matches!(e, egui::Event::WindowFocused(false)));
    for e in &mut raw.events {
        // the back button closes what Escape closes
        if let egui::Event::Key { key: key @ egui::Key::BrowserBack, .. } = e {
            *key = egui::Key::Escape;
        }
    }
    raw.events.append(&mut h.events);
    if let Some([l, t, r, b]) = h.insets {
        let m = |v: i32| v as f32 / ppp;
        raw.safe_area_insets = Some(egui::SafeAreaInsets(egui::epaint::MarginF32 { left: m(l), top: m(t), right: m(r), bottom: m(b) }));
    }
    if std::mem::take(&mut h.put_away) {
        ctx.memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
    }
}

/// After everything is drawn: the keyboard comes and goes with the text field in use, and the
/// screen stays on while the song plays.
pub fn after(ctx: &egui::Context, playing: bool) {
    static NOW: Mutex<(bool, bool)> = Mutex::new((false, false));
    // taken from egui: winit would open a second keyboard, for a window that can't be typed into
    let field = ctx.output_mut(|o| o.ime.take());
    let typing = field.is_some();
    crate::ui::touch::leave_field(ctx, field.map(|f| f.rect));
    // (egui has no clipboard here: it would keep the text to itself)
    let copied = ctx.output(|o| o.commands.iter().rev().find_map(|c| if let egui::OutputCommand::CopyText(t) = c { Some(t.clone()) } else { None }));
    if let Some(t) = copied {
        with(|env, a| {
            let t = env.new_string(&t)?;
            env.call_method(a, jni_str!("copy"), jni_sig!("(Ljava/lang/String;)V"), &[JValue::from(&t)]).map(|_| ())
        });
    }
    let mut now = NOW.lock();
    if typing != now.0 {
        now.0 = typing;
        with(|env, a| env.call_method(a, jni_str!("showKeyboard"), jni_sig!("(ZZ)V"), &[JValue::from(typing), JValue::from(false)]).map(|_| ()));
    }
    if playing != now.1 {
        now.1 = playing;
        with(|env, a| env.call_method(a, jni_str!("awake"), jni_sig!("(Z)V"), &[JValue::from(playing)]).map(|_| ()));
    }
}

/// Did another app just come to the front? (Android may end this one without a word.)
pub fn leaving() -> bool {
    std::mem::take(&mut HEARD.lock().leaving)
}

// ---------------------------------------------------------------------- called by Java

fn heard(f: impl FnOnce(&mut Heard)) {
    f(&mut HEARD.lock());
    if let Some(c) = CTX.get() {
        c.request_repaint();
    }
}

fn text(env: &mut EnvUnowned, s: &JString) -> String {
    env.with_env(|env| -> jni::errors::Result<String> { s.try_to_string(env) }).resolve::<jni::errors::LogErrorAndDefault>()
}

fn press(key: egui::Key) -> [egui::Event; 2] {
    [true, false].map(|pressed| egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: egui::Modifiers::NONE })
}

#[unsafe(no_mangle)]
extern "system" fn Java_net_spartaremix_karvus_KarvusActivity_picked<'a>(mut env: EnvUnowned<'a>, _c: JClass<'a>, paths: JString<'a>, error: JString<'a>) {
    let (paths, error) = (text(&mut env, &paths), text(&mut env, &error));
    heard(|h| {
        h.picking = false;
        let v: Vec<PathBuf> = paths.lines().filter(|l| !l.is_empty()).map(PathBuf::from).collect();
        h.picked = Some(if v.is_empty() && !error.is_empty() { Err(error) } else { Ok(v) });
    });
}

#[unsafe(no_mangle)]
extern "system" fn Java_net_spartaremix_karvus_KarvusActivity_typed<'a>(mut env: EnvUnowned<'a>, _c: JClass<'a>, new: JString<'a>, deleted: i32) {
    let new = text(&mut env, &new);
    heard(|h| {
        for _ in 0..deleted.clamp(0, 1000) {
            h.events.extend(press(egui::Key::Backspace));
        }
        if !new.is_empty() {
            h.events.push(egui::Event::Text(new));
        }
    });
}

#[unsafe(no_mangle)]
extern "system" fn Java_net_spartaremix_karvus_KarvusActivity_key<'a>(_env: EnvUnowned<'a>, _c: JClass<'a>, which: i32) {
    heard(|h| if which == 0 { h.events.extend(press(egui::Key::Enter)) } else { h.put_away = true });
}

#[unsafe(no_mangle)]
extern "system" fn Java_net_spartaremix_karvus_KarvusActivity_insets<'a>(_env: EnvUnowned<'a>, _c: JClass<'a>, l: i32, t: i32, r: i32, b: i32) {
    heard(|h| h.insets = Some([l, t, r, b]));
}

#[unsafe(no_mangle)]
extern "system" fn Java_net_spartaremix_karvus_KarvusActivity_tilted<'a>(_env: EnvUnowned<'a>, _c: JClass<'a>, on: i32) {
    heard(|h| h.tilted = on != 0);
}

#[unsafe(no_mangle)]
extern "system" fn Java_net_spartaremix_karvus_KarvusActivity_storage<'a>(mut env: EnvUnowned<'a>, _c: JClass<'a>, allowed: i32, folders: JString<'a>) {
    let folders = text(&mut env, &folders);
    heard(|h| {
        h.allowed = allowed != 0;
        h.volumes = folders.lines().filter_map(|l| l.split_once('\t')).map(|(p, n)| (PathBuf::from(p), n.to_string())).collect();
    });
}

#[unsafe(no_mangle)]
extern "system" fn Java_net_spartaremix_karvus_KarvusActivity_leaving<'a>(_env: EnvUnowned<'a>, _c: JClass<'a>) {
    heard(|h| h.leaving = true);
}
