//! Tutorials: a tour when Karvus opens for the first time, and a short one the first time each
//! feature is used. A card beside the control it talks about explains one step; steps with a
//! simple action move on once it is done. Settings > Tutorials starts them again.
//!
//! `LESSONS` is all they say. `Guide` decides what shows, from plain `Facts`; widgets that a step
//! points at say where they are with `mark`.

use super::shortcuts::{self, Cmd};
use super::theme::*;
use super::HintExt as _;
use crate::app::{App, Mode};
use crate::daw::{DawState, Win};
use crate::settings::Tutorials;
use egui::{pos2, vec2, Id, Order, Pos2, Rect, RichText, Sense, Stroke, Vec2};

/// Something on screen a step can point at.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Spot {
    Modes,
    Settings,
    Play,
    RenderButton,
    Browser,
    Arrangement,
    Timeline,
    FilmAdd,
    FilmSide,
    EditorSend,
    EditorWave,
    EditorSide,
    /// A panel, in the dock or in its own window.
    Panel(Win),
    /// The window of a feature.
    Window(Topic),
}

/// The feature a tutorial is about: using it for the first time starts the tutorial.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Topic {
    /// The tour, when Karvus opens.
    Tour,
    Film,
    Editor,
    Panel(Win),
    Finder,
    Picker,
    Chorus,
    Audikus,
    Transcribe,
    Stems,
}

/// What a step waits for: done once there is more of it than when the step began.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Watch {
    Sounds,
    MidiClips,
    Notes,
    Playing,
    Effects,
    Lanes,
    LanePoints,
    SessionClips,
    Launched,
    Scenes,
    FilmClips,
    EditorSound,
    Selection,
    FinderFile,
}

/// Where a step happens; shown when the step begins.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Place {
    Daw,
    Panel(Win),
    Film,
    Editor,
    Finder,
    Picker,
    Chorus,
    Audikus,
}

pub struct Step {
    pub title: &'static str,
    /// `{id}` stands for the keys of the command with that id.
    pub text: &'static str,
    pub spot: Option<Spot>,
    pub place: Place,
    pub watch: Option<Watch>,
}

pub struct Lesson {
    /// Saved in the settings once seen: keep stable.
    pub id: &'static str,
    pub topic: Topic,
    pub name: &'static str,
    pub about: &'static str,
    pub steps: &'static [Step],
}

const fn step(title: &'static str, text: &'static str, place: Place, spot: Spot) -> Step {
    Step { title, text, spot: Some(spot), place, watch: None }
}

const fn todo(title: &'static str, text: &'static str, place: Place, spot: Spot, watch: Watch) -> Step {
    Step { title, text, spot: Some(spot), place, watch: Some(watch) }
}

const fn panel(w: Win, title: &'static str, text: &'static str) -> Step {
    step(title, text, Place::Panel(w), Spot::Panel(w))
}

pub static LESSONS: &[Lesson] = &[
    Lesson {
        id: "tour",
        topic: Topic::Tour,
        name: "First steps",
        about: "Make a tiny song: a sound, some notes, the picture, a render",
        steps: &[
            Step {
                title: "Welcome to Karvus",
                text: "Karvus turns sounds and videos into music: take a sound, play it as notes, and its video plays along.\n\nShall I show you around? We'll make a tiny song together. You can use everything while a card like this is open.",
                spot: None,
                place: Place::Daw,
                watch: None,
            },
            step("Three pages", "DAW is where songs are made. Video is a film editor on the same song. Sample editor cuts and tunes one sound.", Place::Daw, Spot::Modes),
            todo(
                "Get a sound",
                "Under Files, click a sound or a video to hear it, then drag it onto the \"Sampler 1\" track in the middle.\n\nNothing at hand? Click an instrument under Plugins instead: it gets a track of its own.",
                Place::Daw,
                Spot::Browser,
                Watch::Sounds,
            ),
            todo("Make a clip", "Notes live in clips. Double-click an empty spot to the right of your track's name to make one.", Place::Daw, Spot::Arrangement, Watch::MidiClips),
            todo(
                "Write some notes",
                "Click in the grid to put in a note: higher up sounds higher. Drag a note to move it, drag its right edge to make it longer, right-click it to take it away.",
                Place::Panel(Win::PianoRoll),
                Spot::Panel(Win::PianoRoll),
                Watch::Notes,
            ),
            todo("Listen", "Press Play, or {play} on the keyboard. The same again pauses.", Place::Daw, Spot::Play, Watch::Playing),
            panel(Win::Preview, "See it", "If your sound came from a video, its picture shows here with every note. The Video panel sets how it looks."),
            step(
                "Save and render",
                "{save} saves your project. Render makes a video or sound file of the song, to share.",
                Place::Daw,
                Spot::RenderButton,
            ),
            step(
                "That's a song",
                "Every panel has a short tutorial of its own, which shows the first time you use it. All of them are in Settings > Tutorials, to see again whenever you like.",
                Place::Daw,
                Spot::Settings,
            ),
        ],
    },
    Lesson {
        id: "piano_roll",
        topic: Topic::Panel(Win::PianoRoll),
        name: "Piano roll",
        about: "Write and change the notes of a clip",
        steps: &[
            todo(
                "Draw notes",
                "This shows the notes of the selected clip. Click in the grid to put one in. (No clip yet? Double-click an empty spot on an instrument track.)",
                Place::Panel(Win::PianoRoll),
                Spot::Panel(Win::PianoRoll),
                Watch::Notes,
            ),
            panel(Win::PianoRoll, "Change notes", "Drag a note to move it, or its edges to change its length. Right-click takes it away. Ctrl+drag on a note copies it; on empty space it selects several."),
            panel(Win::PianoRoll, "Get around", "Ctrl+wheel zooms in time, Alt+wheel changes how tall the keys are, and Fit shows the whole clip. Hold Shift or Alt while dragging to leave the grid."),
            panel(Win::PianoRoll, "Tools", "Tools has ready-made changes such as Strum, Arpeggiate and Chop: you hear and see them before you Apply. Pitch ({roll_pitch}) draws slides and vibrato on the notes."),
        ],
    },
    Lesson {
        id: "instrument",
        topic: Topic::Panel(Win::Instrument),
        name: "Instrument",
        about: "What plays the notes of a track: the sampler and plugins",
        steps: &[
            todo(
                "The rack",
                "On the left are the instruments of the selected track; several play together. Drag a sound onto the sampler to play it on every key, or use \"+ Add instrument\" for a plugin.",
                Place::Panel(Win::Instrument),
                Spot::Panel(Win::Instrument),
                Watch::Sounds,
            ),
            panel(Win::Instrument, "The sampler", "Every key plays your sound at another pitch. If it sounds out of tune, check its root note; the pitch algorithm decides how it sounds far away from there."),
            panel(Win::Instrument, "Knobs", "Drag a knob up or down. Right-click one to type a value or to automate it. Point at anything to read what it does in the status bar."),
        ],
    },
    Lesson {
        id: "devices",
        topic: Topic::Panel(Win::Devices),
        name: "Devices",
        about: "The effects a track goes through",
        steps: &[
            panel(Win::Devices, "A track, left to right", "The selected track's instruments come first, then its effects, in the order the sound goes through them. With no track selected you see the master."),
            todo("Add an effect", "Click \"+ Effect\" and choose one. The search finds Karvus's own and your plugins.", Place::Panel(Win::Devices), Spot::Panel(Win::Devices), Watch::Effects),
            panel(Win::Devices, "Work with it", "Each card can be switched off, mixed with the dry sound or removed. Drag its title to change the order. Chains keeps several effects for later."),
        ],
    },
    Lesson {
        id: "mixer",
        topic: Topic::Panel(Win::Mixer),
        name: "Mixer",
        about: "How loud everything is, and where",
        steps: &[
            panel(Win::Mixer, "One strip for each track", "The fader sets how loud a track is, the balance knob how far left or right. M mutes, S plays it alone. The strip called Master has everything."),
            panel(Win::Mixer, "Keep it clean", "If the master's meter goes into the red, turn tracks down rather than the master."),
            panel(Win::Mixer, "Effects and sends", "Each strip lists its effects: click one for its settings. A send also passes the track on to a group track, for a reverb that several tracks share."),
        ],
    },
    Lesson {
        id: "automation",
        topic: Topic::Panel(Win::Automation),
        name: "Automation",
        about: "Let knobs move by themselves",
        steps: &[
            todo("Choose a knob", "Click \"+ Automation lane\" and pick what should move: a volume, an effect's knob, a video effect…", Place::Panel(Win::Automation), Spot::Panel(Win::Automation), Watch::Lanes),
            todo("Draw how it moves", "Click in the lane to put in points, and drag them. The value follows the line while the song plays.", Place::Panel(Win::Automation), Spot::Panel(Win::Automation), Watch::LanePoints),
            panel(Win::Automation, "Movement that repeats", "\"+ Modulator\" makes an LFO, an envelope or steps, which can move any number of knobs, in time with the song or with every note."),
        ],
    },
    Lesson {
        id: "patterns",
        topic: Topic::Panel(Win::Patterns),
        name: "Patterns",
        about: "Clips that share their notes",
        steps: &[
            panel(Win::Patterns, "Linked copies", "Copies of a note clip share one pattern: change one and all of them change. Every pattern of the song is listed here."),
            panel(Win::Patterns, "Use them", "Drag a pattern onto a track to place it, or Insert it at the playhead. Double-click opens it in the piano roll."),
            panel(Win::Patterns, "Make one different", "Make unique gives the selected clip notes of its own, so its changes stay with it."),
        ],
    },
    Lesson {
        id: "session",
        topic: Topic::Panel(Win::Session),
        name: "Session",
        about: "Launch clips live and try out song parts",
        steps: &[
            todo(
                "Fill the grid",
                "Tracks are columns, scenes are rows. Drag clips here from the arrangement, or patterns from Patterns. (Double-click an empty slot of an instrument track for a new clip.)",
                Place::Panel(Win::Session),
                Spot::Panel(Win::Session),
                Watch::SessionClips,
            ),
            todo("Launch", "Click a clip to start it: it begins on the next bar and loops. Click a scene's name to start its whole row.", Place::Panel(Win::Session), Spot::Panel(Win::Session), Watch::Launched),
            panel(Win::Session, "Back to the song", "While you launch clips the arrangement is silent; \"Back to arrangement\" brings it back. \"Write to arrangement\" records what you launch into the song."),
        ],
    },
    Lesson {
        id: "video_panel",
        topic: Topic::Panel(Win::Video),
        name: "Video panel",
        about: "How the picture follows the notes",
        steps: &[
            panel(Win::Video, "Track", "Here you choose what the selected track shows for its notes: its video, whether it flips on each note, and its effects. \"Set video…\" gives a picture to any instrument."),
            todo("Scenes", "A scene is a grid that says where each track shows. On the Scenes page, click New to make one, then drag its clips in the picture: move them, size them by their corners, turn them by the round grip.", Place::Panel(Win::Video), Spot::Panel(Win::Video), Watch::Scenes),
            panel(Win::Video, "Cues", "On the Cues page, add a cue at the playhead to change to another scene there, with a transition if you like."),
        ],
    },
    Lesson {
        id: "multiplayer",
        topic: Topic::Panel(Win::Multiplayer),
        name: "Multiplayer",
        about: "Work on one song with others, live",
        steps: &[
            panel(Win::Multiplayer, "Host or join", "Unlock a Nostr account, then host the song that is open and invite others by their npub or Nostr address (name@domain). Invitations to you show here too. Everything between you is encrypted. Your picture and profile are in Settings, on the Nostr page."),
            panel(Win::Multiplayer, "Who may do what", "You let each person in yourself. Editors change the song, viewers watch and listen. In the arrangement you see what each of them has selected, and Undo only takes back your own changes. Solo and mute are only for your own ears. Follow keeps your view where someone is."),
            panel(Win::Multiplayer, "Profiles and plugins", "Click someone's picture to read their Nostr profile. Plugins that someone in the session doesn't have are gray in the plugin lists, so the song sounds the same for everyone."),
            panel(Win::Multiplayer, "Share files", "Drop files on this panel, or right-click them in the Files tab or the project bin: everyone gets a copy, in their project bin too. A shared folder lets them look for themselves, read-only, until the session ends. Nothing else on your computer can be seen. Settings, on the Sharing page, clears the files of old sessions."),
            panel(Win::Multiplayer, "Talk", "The chat is only for the people in the session, and is gone when it ends. Own window ({win_chat}) puts it beside your work, and the @ button adds a place in the song the others can click. The song stays with everyone."),
        ],
    },
    Lesson {
        id: "chat",
        topic: Topic::Panel(Win::Chat),
        name: "Chat",
        about: "Talk with the people in a multiplayer session",
        steps: &[
            panel(Win::Chat, "Talk while you work", "Only the people in the session can read this, and it is gone when the session ends. Right-click the Chat button at the top to put this panel in the dock."),
            panel(Win::Chat, "Point at a place", "The @ button adds where the playhead is. A click on it takes the others there. Files someone shares show here too: click one to listen, or drag it onto a track."),
        ],
    },
    Lesson {
        id: "render",
        topic: Topic::Panel(Win::Render),
        name: "Render",
        about: "Make a video or sound file of the song",
        steps: &[
            panel(Win::Render, "What to make", "Choose video with sound or sound only, and the whole song or just the loop region. The formats already chosen are fine for most sites."),
            panel(Win::Render, "Where it goes", "Pick a folder and a name at the bottom, then press Render. You can go on working while it runs."),
        ],
    },
    Lesson {
        id: "video_mode",
        topic: Topic::Film,
        name: "Video page",
        about: "Edit the film around your song",
        steps: &[
            todo(
                "Add something",
                "\"+ Add\" puts footage, text, colours or a 3D scene on the timeline, at the playhead. You can also drag files here. The first clip brings your song's own picture along.",
                Place::Film,
                Spot::FilmAdd,
                Watch::FilmClips,
            ),
            step("The timeline", "Drag clips to move them and their edges to trim them. Tracks further up cover the ones below. {split} cuts at the playhead.", Place::Film, Spot::Timeline),
            step("Make it look right", "Click a clip, then set its place, size and effects here. The diamond beside a value sets a keyframe, so it changes over time.", Place::Film, Spot::FilmSide),
            step("Finish", "Render makes the whole film, with the song's sound.", Place::Film, Spot::RenderButton),
        ],
    },
    Lesson {
        id: "sample_editor",
        topic: Topic::Editor,
        name: "Sample editor",
        about: "Cut, clean and tune one sound",
        steps: &[
            todo("Open a sound", "Drop a sound or a video here, or press {open}.", Place::Editor, Spot::EditorWave, Watch::EditorSound),
            todo("Select a part", "Drag over the waveform to select. {play} plays it, {crop} keeps only that part, {undo} takes any change back.", Place::Editor, Spot::EditorWave, Watch::Selection),
            step("Improve it", "The Improve tab cleans your sound and makes it hit harder by itself. Every value it picked can be changed, and nothing happens to the sound until Apply.", Place::Editor, Spot::EditorSide),
            step("Tune it", "The Tune tab finds the pitch of your sound and moves it to a clean note. Preview lets you hear it first, Apply does it.", Place::Editor, Spot::EditorSide),
            step("Back to the song", "The buttons here send the sound to the DAW as a sampler track or a clip, with its video. In the song, {clip_up} and {clip_down} change the pitch of a selected clip, and dragging its edge with Ctrl held stretches it.", Place::Editor, Spot::EditorSend),
        ],
    },
    Lesson {
        id: "find_sounds",
        topic: Topic::Finder,
        name: "Find sounds",
        about: "Search a long video for sounds to sample",
        steps: &[
            todo("Choose a file", "Open a video or a recording. Karvus listens through it and sorts what it hears into drums, notes and noises. For a film with surround sound you can choose the centre speaker, where speech is cleanest.", Place::Finder, Spot::Window(Topic::Finder), Watch::FinderFile),
            step("Sort the results", "Too many sounds, or too few? The sliders on the left say how strictly each kind has to fit.", Place::Finder, Spot::Window(Topic::Finder)),
            step("Use them", "Play a sound to hear it, then send it to a Sampler, a Clip or the Editor, or drag it onto a track. Its video comes along. Download saves it as a file, Download all the whole list.", Place::Finder, Spot::Window(Topic::Finder)),
        ],
    },
    Lesson {
        id: "picker",
        topic: Topic::Picker,
        name: "Mark samples",
        about: "Sort parts of a recording into the project bin",
        steps: &[
            step("Mark a part", "Drag over the waveform, or press {pick_next} to go to the next sound past any silence. {pick_in} and {pick_out} set the start and end while it plays.", Place::Picker, Spot::Window(Topic::Picker)),
            step("Say what it is", "Kick, Snare, Pitch, Quote… The digits 1 to 9 choose one, {pick_add} adds the sample to the project bin.", Place::Picker, Spot::Window(Topic::Picker)),
            step("Change it everywhere", "Drag samples from the bin onto tracks. Edit a sample there later, or mark its part again here, and every clip and sampler that plays it changes with it.", Place::Picker, Spot::Window(Topic::Picker)),
        ],
    },
    Lesson {
        id: "chorus",
        topic: Topic::Chorus,
        name: "Chorus builder",
        about: "Type a sparta chorus as numbers",
        steps: &[
            step("Number your clips", "Right-click a clip in the arrangement and choose Number key…, so the pattern can call it 1, 2, 3 and so on.", Place::Chorus, Spot::Window(Topic::Chorus)),
            step("Type a pattern", "Each number plays that clip for one step, _ is a rest. Listen loops it without changing your song. You can also click the blocks to change them.", Place::Chorus, Spot::Window(Topic::Chorus)),
            step("Put it in the song", "It is laid out from the playhead on. Random writes patterns for you when you're out of ideas.", Place::Chorus, Spot::Window(Topic::Chorus)),
        ],
    },
    Lesson {
        id: "audikus",
        topic: Topic::Audikus,
        name: "Audikus",
        about: "Rebuild a song out of another sound",
        steps: &[
            step("One sound made of another", "Audikus takes the target apart into its tones and plays every one of them on a waveform you choose. The selected clip is the target; any other clip or file can be one too.", Place::Audikus, Spot::Window(Topic::Audikus)),
            step("Pick a waveform", "A built-in shape, or a sound of yours: a voice, a kick, a sample from the song. Single cycle takes one period out of it, the sampler modes play all of it.", Place::Audikus, Spot::Window(Topic::Audikus)),
            step("Listen and compare", "Every change renders by itself. Play it, and switch between A (the original) and B (the result). The presets are good places to start.", Place::Audikus, Spot::Window(Topic::Audikus)),
            step("Put it in the song", "Place in song puts the result on a new track under the clip, with its picture, and mutes the original.", Place::Audikus, Spot::Window(Topic::Audikus)),
        ],
    },
    Lesson {
        id: "transcribe",
        topic: Topic::Transcribe,
        name: "Convert to MIDI",
        about: "Turn a recording into notes",
        steps: &[
            step("From sound to notes", "Right-click an audio clip in the arrangement and choose Convert to MIDI…. Karvus writes down the notes it hears.", Place::Daw, Spot::Window(Topic::Transcribe)),
            step("Choose how", "Melody is for one voice or instrument. Pitch line also keeps slides and vibrato. MuScriptor hears whole songs with drums, but needs a download first.", Place::Daw, Spot::Window(Topic::Transcribe)),
            step("Convert", "The notes go on new tracks unless you choose one. Then give them any instrument you like.", Place::Daw, Spot::Window(Topic::Transcribe)),
        ],
    },
    Lesson {
        id: "stems",
        topic: Topic::Stems,
        name: "Separate stems",
        about: "Split a song into voice, drums, bass…",
        steps: &[
            step("Take a song apart", "Right-click an audio clip in the arrangement and choose Separate stems…. Each part becomes a clip on a track of its own.", Place::Daw, Spot::Window(Topic::Stems)),
            step("Get a model", "A model does the work, and different ones find different parts. Download one from the list; it is kept for next time.", Place::Daw, Spot::Window(Topic::Stems)),
            step("Choose what to keep", "Tick the parts you want, then start. Without a graphics card this can take many times as long as the song.", Place::Daw, Spot::Window(Topic::Stems)),
        ],
    },
];

pub fn find(id: &str) -> Option<&'static Lesson> {
    LESSONS.iter().find(|l| l.id == id)
}

/// `text` with the keys of its commands filled in.
fn with_keys(text: &str) -> String {
    let mut s = text.to_string();
    for c in Cmd::ALL {
        let tag = format!("{{{}}}", c.id());
        if s.contains(&tag) {
            let k = shortcuts::label(*c);
            s = s.replace(&tag, if k.is_empty() { "its key (none is set in Settings > Shortcuts)" } else { &k });
        }
    }
    s
}

// ---------------------------------------------------------------- where things are

fn spot_id(s: Spot) -> Id {
    Id::NULL.with(("karvus_tutorial_spot", s))
}

/// Say that `s` is drawn at `r` this frame.
pub fn mark(ctx: &egui::Context, s: Spot, r: Rect) {
    let n = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(spot_id(s), (n, r)));
}

fn marked(ctx: &egui::Context, s: Spot) -> Option<Rect> {
    let (n, r) = ctx.data(|d| d.get_temp::<(u64, Rect)>(spot_id(s)))?;
    (n + 1 >= ctx.cumulative_pass_nr() && r.is_positive()).then_some(r)
}

/// Where `s` is, if it is on screen.
fn spot_rect(app: &App, ctx: &egui::Context, s: Spot) -> Option<Rect> {
    let area = |id: Id| ctx.memory(|m| m.area_rect(id));
    match s {
        Spot::Panel(w) if app.mode != Mode::Editor && app.daw.windows.is_open(w) && !app.daw.windows.is_docked(w) => area(Id::NULL.with(("karvus_window", w as usize))),
        Spot::Window(t) if open(app).contains(&t) => area(Id::NULL.with(match t {
            Topic::Finder => "karvus_finder",
            Topic::Picker => "karvus_picker",
            Topic::Chorus => "karvus_chorus",
            Topic::Audikus => "karvus_audikus",
            Topic::Transcribe => "karvus_transcribe",
            Topic::Stems => "karvus_stems",
            _ => return None,
        })),
        _ => marked(ctx, s),
    }
}

// ---------------------------------------------------------------- what the app is doing

/// The features on screen, the ones over the others first.
fn open(app: &App) -> Vec<Topic> {
    let d = &app.daw;
    let mut v = Vec::new();
    if app.finder.open {
        v.push(Topic::Finder);
    }
    if app.picker.open {
        v.push(Topic::Picker);
    }
    if app.mode == Mode::Daw {
        for (on, t) in [(d.audikus.open, Topic::Audikus), (d.chorus.open, Topic::Chorus), (d.transcribe.source.is_some(), Topic::Transcribe), (d.stems.source.is_some(), Topic::Stems)] {
            if on {
                v.push(t);
            }
        }
    }
    if app.mode != Mode::Editor {
        // (the Video page only has the Render window)
        v.extend(Win::ALL.into_iter().filter(|w| d.windows.is_open(*w) && (app.mode == Mode::Daw || *w == Win::Render)).map(Topic::Panel));
    }
    match app.mode {
        Mode::Video => v.push(Topic::Film),
        Mode::Editor => v.push(Topic::Editor),
        Mode::Daw => {}
    }
    v
}

fn count(app: &App, w: Watch) -> usize {
    match w {
        Watch::EditorSound => !app.buf.is_empty() as usize,
        Watch::Selection => app.selection.is_some_and(|(a, b)| b > a) as usize,
        Watch::FinderFile => app.finder.path.is_some() as usize,
        _ => count_daw(&app.daw, w),
    }
}

fn count_daw(d: &DawState, w: Watch) -> usize {
    use crate::daw::project::{ClipData, InstKind};
    let p = &d.project;
    let clips = || p.tracks.iter().flat_map(|t| &t.clips);
    match w {
        Watch::Sounds => p
            .tracks
            .iter()
            .flat_map(|t| &t.instruments)
            .filter(|s| match &s.kind {
                InstKind::Sampler(s) => s.sample.is_some(),
                InstKind::Plugin(_) => true,
            })
            .count(),
        Watch::MidiClips => clips().filter(|c| c.is_midi()).count(),
        Watch::Notes => clips().chain(p.tracks.iter().flat_map(|t| &t.slots).flatten().map(|s| &s.clip)).map(|c| if let ClipData::Midi(n) = &c.data { n.len() } else { 0 }).sum(),
        Watch::Playing => d.engine.shared.is_playing() as usize,
        Watch::Effects => p.master_fx.len() + p.tracks.iter().map(|t| t.fx.len()).sum::<usize>(),
        Watch::Lanes => p.automation.lanes.len(),
        Watch::LanePoints => p.automation.lanes.iter().map(|l| l.points.len()).sum(),
        Watch::SessionClips => p.tracks.iter().flat_map(|t| &t.slots).flatten().count(),
        Watch::Launched => d.launcher.is_active() as usize,
        Watch::Scenes => p.video.scenes.len(),
        Watch::FilmClips => p.video.film.clips().count(),
        Watch::EditorSound | Watch::Selection | Watch::FinderFile => 0,
    }
}

/// What `Guide` needs to know about the app in a frame.
#[derive(Clone, Default)]
pub struct Facts {
    /// The features on screen.
    pub open: Vec<Topic>,
    /// The one of them that is being used.
    pub active: Option<Topic>,
    /// The mouse was pressed in the active one.
    pub pressed: bool,
    /// Not a moment to open a card: something plays, is dragged or typed, or a dialog is open.
    pub busy: bool,
    /// What the step waits for (`Watch`), counted.
    pub count: usize,
    pub now: f64,
}

fn facts(app: &App, ctx: &egui::Context, watch: Option<Watch>) -> Facts {
    let d = &app.daw;
    let open = open(app);
    let active = match open.first() {
        // of several panels, the one with the keyboard
        Some(Topic::Panel(_)) => {
            let f = Topic::Panel(d.windows.focus);
            open.contains(&f).then_some(f).or(open.iter().copied().find(|t| !matches!(t, Topic::Panel(_))))
        }
        t => t.copied(),
    };
    let area = match active {
        Some(Topic::Panel(w)) => spot_rect(app, ctx, Spot::Panel(w)),
        Some(Topic::Film | Topic::Editor) | None => None,
        Some(t) => spot_rect(app, ctx, Spot::Window(t)),
    };
    let press = ctx.input(|i| i.pointer.any_pressed().then(|| i.pointer.press_origin()).flatten());
    // (a menu over a panel is not the panel)
    let pressed = press.is_some_and(|p| area.is_some_and(|r| r.contains(p)) && ctx.layer_id_at(p).is_none_or(|l| l.order != Order::Foreground));
    let busy = ctx.input(|i| i.pointer.any_down())
        || ctx.egui_wants_keyboard_input()
        || egui::Popup::is_any_open(ctx)
        || d.engine.shared.is_playing()
        || d.recording.is_some()
        || d.midi_take.is_some()
        || d.pr.tool.is_some()
        || d.pr.maker.is_some()
        || d.exchange_open.is_some()
        || d.cleanup.is_some()
        || app.is_playing()
        || app.job.is_some()
        || app.confirm.is_some()
        || !app.recover.is_empty()
        || app.relink.is_some()
        || app.settings_open
        || app.about_open
        || app.crab.open
        || app.themes.open;
    Facts { open, active, pressed, busy, count: watch.map_or(0, |w| count(app, w)), now: ctx.input(|i| i.time) }
}

// ---------------------------------------------------------------- what shows when

/// How long "Done" shows before the next step.
const DONE_SECS: f64 = 1.2;

/// A tutorial that is running.
pub struct Run {
    pub lesson: &'static Lesson,
    pub step: usize,
    /// The least there was of what the step waits for.
    base: Option<usize>,
    done: Option<f64>,
    /// Its feature has been on screen.
    opened: bool,
    /// The step's place still has to be shown.
    go: bool,
    /// Where the card was dragged to, from its own place.
    moved: Vec2,
}

impl Run {
    fn new(lesson: &'static Lesson) -> Self {
        Self { lesson, step: 0, base: None, done: None, opened: false, go: true, moved: Vec2::ZERO }
    }
    pub fn now(&self) -> &'static Step {
        &self.lesson.steps[self.step.min(self.lesson.steps.len() - 1)]
    }
    fn to(&mut self, step: usize) {
        *self = Self { step, opened: self.opened, ..Self::new(self.lesson) };
    }
}

/// What a click on the card asks for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Act {
    Next,
    Back,
    Skip,
    AllOff,
}

#[derive(Default)]
pub struct Guide {
    pub run: Option<Run>,
    /// What was active in the last frame (None: no frame yet).
    was: Option<Option<Topic>>,
    /// A feature just used for the first time, waiting for a quiet moment.
    wanted: Option<Topic>,
    /// Never start by itself (GUI checks).
    pub quiet: bool,
    /// The Preview was put away for a step, and comes back at the end.
    hid_preview: bool,
}

impl Guide {
    /// As the app starts: quiet for GUI checks; `KARVUS_TUTORIAL=ID` or `ID:STEP` shows one.
    pub fn new() -> Self {
        let mut g = Self { quiet: std::env::var_os("KARVUS_WINDOWS").is_some(), ..Default::default() };
        if let Ok(t) = std::env::var("KARVUS_TUTORIAL") {
            g.quiet = true;
            let (id, step) = t.split_once(':').unwrap_or((&t, "1"));
            if let Some(l) = find(id) {
                let mut r = Run::new(l);
                r.to(step.parse::<usize>().unwrap_or(1).clamp(1, l.steps.len()) - 1);
                g.run = Some(r);
            }
        }
        g
    }

    pub fn start(&mut self, lesson: &'static Lesson) {
        self.run = Some(Run::new(lesson));
        self.wanted = None;
    }

    fn end(&mut self, set: &mut Tutorials) {
        if let Some(r) = self.run.take() {
            set.seen.insert(r.lesson.id.into());
        }
        self.wanted = None;
    }

    /// Once a frame.
    pub fn tick(&mut self, set: &mut Tutorials, f: &Facts) {
        let was = self.was.replace(f.active);
        if let Some(r) = &mut self.run {
            // its panel was closed: over, and if it had only begun, it comes again next time
            let open = f.open.contains(&r.lesson.topic);
            if r.opened && !open && !r.go {
                if r.step == 0 {
                    self.run = None;
                } else {
                    self.end(set);
                }
            } else {
                r.opened |= open;
            }
        }
        if let Some(r) = &mut self.run {
            if r.now().watch.is_some() && r.done.is_none() {
                let base = r.base.map_or(f.count, |b| b.min(f.count));
                r.base = Some(base);
                if f.count > base {
                    r.done = Some(f.now);
                }
            }
            if r.done.is_some_and(|t| f.now - t >= DONE_SECS) {
                self.act(Act::Next, set);
            }
            return;
        }
        if self.quiet || !set.on {
            self.wanted = None;
            return;
        }
        // just opened, or worked in for the first time (what is open at the start doesn't count)
        let new = |t: &Topic| LESSONS.iter().any(|l| l.topic == *t && !set.seen.contains(l.id));
        if f.active.is_some() && (was.is_some_and(|w| w != f.active) || f.pressed) {
            self.wanted = f.active.filter(new);
        }
        if self.wanted != f.active {
            self.wanted = None;
        }
        if f.busy {
            return;
        }
        let topic = if new(&Topic::Tour) { Some(Topic::Tour) } else { self.wanted };
        if let Some(l) = topic.and_then(|t| LESSONS.iter().find(|l| l.topic == t)) {
            self.start(l);
        }
    }

    pub fn act(&mut self, a: Act, set: &mut Tutorials) {
        let Some(r) = &mut self.run else { return };
        match a {
            Act::Next if r.step + 1 < r.lesson.steps.len() => r.to(r.step + 1),
            Act::Back => r.to(r.step.saturating_sub(1)),
            Act::Next | Act::Skip => self.end(set),
            Act::AllOff => {
                self.end(set);
                set.on = false;
            }
        }
    }
}

// ---------------------------------------------------------------- the card

const CARD_W: f32 = 330.0;
const GAP: f32 = 12.0;

/// Where a card of `size` goes: beside `spot` without covering it if there is room, always on
/// the screen.
fn place(size: Vec2, spot: Option<Rect>, screen: Rect) -> Pos2 {
    let s = screen.shrink(GAP);
    let fit = |p: Pos2| pos2(p.x.min(s.right() - size.x).max(s.left()), p.y.min(s.bottom() - size.y).max(s.top()));
    let Some(r) = spot else { return fit(s.center() - size * 0.5) };
    let mid = r.center() - size * 0.5;
    let beside = [pos2(mid.x, r.bottom() + GAP), pos2(mid.x, r.top() - GAP - size.y), pos2(r.right() + GAP, mid.y), pos2(r.left() - GAP - size.x, mid.y)];
    let corners = [s.right_bottom(), s.right_top(), s.left_bottom(), s.left_top()];
    let covers = |p: Pos2| {
        let x = Rect::from_min_size(p, size).intersect(r);
        if x.is_positive() { x.area() } else { 0.0 }
    };
    // the first that covers least
    let mut best = fit(beside[0]);
    for p in beside.into_iter().chain(corners).map(fit) {
        if covers(p) + 1.0 < covers(best) {
            best = p;
        }
    }
    best
}

fn card_id() -> Id {
    Id::NULL.with("karvus_tutorial")
}

/// The outline around what the step is about, with the rest dimmed a little: over the panels
/// and windows, under menus. It takes no clicks.
fn point_at(ctx: &egui::Context, r: Rect, done: bool) {
    let p = ctx.layer_painter(egui::LayerId::new(Order::Middle, card_id().with("dim")));
    let s = ctx.content_rect();
    let r = r.expand(3.0).intersect(s);
    let dim = pal::bg_deep().gamma_multiply(0.3);
    for x in [
        Rect::from_min_max(s.min, pos2(s.right(), r.top())),
        Rect::from_min_max(pos2(s.left(), r.bottom()), s.max),
        Rect::from_min_max(pos2(s.left(), r.top()), pos2(r.left(), r.bottom())),
        Rect::from_min_max(pos2(r.right(), r.top()), pos2(s.right(), r.bottom())),
    ] {
        if x.is_positive() {
            p.rect_filled(x, 0.0, dim);
        }
    }
    p.rect_stroke(r, cr(4.0), Stroke::new(lw(2.0), if done { pal::good() } else { pal::accent() }), egui::StrokeKind::Inside);
}

/// Draw the card of `run`; what was clicked.
fn card(ctx: &egui::Context, run: &mut Run, spot: Option<Rect>) -> Option<Act> {
    let step = run.now();
    let (n, of) = (run.step, run.lesson.steps.len());
    let done = run.done.is_some();
    if let Some(r) = spot {
        point_at(ctx, r, done);
    }
    let screen = ctx.content_rect();
    let size = ctx.memory(|m| m.area_rect(card_id())).map_or(vec2(CARD_W, 180.0), |r| r.size());
    let at = place(size, spot, screen) + run.moved;
    let mut act = None;
    egui::Area::new(card_id()).order(Order::Foreground).fixed_pos(at).constrain_to(screen).show(ctx, |ui| {
        let frame = egui::Frame::window(ui.style()).fill(pal::bg()).stroke(Stroke::new(lw(1.0), pal::accent())).inner_margin(egui::Margin::same(14));
        frame.show(ui, |ui| {
            ui.set_width(ts(CARD_W - 28.0).min(screen.width() - 60.0));
            // the top line moves the card
            let top = ui.horizontal(|ui| {
                ui.label(RichText::new(run.lesson.name).size(ts(11.0)).color(pal::text_dim()));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| ui.label(RichText::new(format!("{} of {of}", n + 1)).size(ts(11.0)).color(pal::text_dim())));
            });
            let drag = ui.interact(top.response.rect, card_id().with("move"), Sense::drag()).on_hover_cursor(egui::CursorIcon::Grab);
            run.moved += drag.drag_delta();
            ui.label(RichText::new(step.title).size(ts(17.0)).strong());
            ui.add_space(4.0);
            ui.add(egui::Label::new(with_keys(step.text)).wrap());
            ui.add_space(6.0);
            if done {
                ui.label(RichText::new("Done!").strong().color(pal::good()));
            } else if step.watch.is_some() {
                ui.label(RichText::new("Try it: the next step comes by itself.").small().color(pal::accent()));
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if n + 1 < of && ui.button("Skip").hint("Close this tutorial (Settings > Tutorials has it again)").clicked() {
                    act = Some(Act::Skip);
                }
                if n == 0 && ui.add(egui::Button::new(RichText::new("Turn off all").color(pal::text_dim())).frame(false)).hint("No tutorials by themselves any more (Settings > Tutorials turns them on again)").clicked() {
                    act = Some(Act::AllOff);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let next = if n + 1 == of {
                        "Finish"
                    } else if run.lesson.topic == Topic::Tour && n == 0 {
                        "Show me around"
                    } else {
                        "Next"
                    };
                    if ui.add(egui::Button::new(RichText::new(next).strong().color(pal::primary_text())).fill(pal::primary())).clicked() {
                        act = Some(Act::Next);
                    }
                    if n > 0 && ui.button("Back").clicked() {
                        act = Some(Act::Back);
                    }
                });
            });
        });
    });
    act
}

/// Show where a step happens.
fn go(app: &mut App, p: Place) {
    let shows = |app: &App, w| app.daw.windows.is_open(w);
    match p {
        Place::Daw => app.mode = Mode::Daw,
        Place::Film => app.mode = Mode::Video,
        Place::Editor => app.mode = Mode::Editor,
        Place::Panel(w) => {
            // (Render is on the Video page too)
            if app.mode == Mode::Editor || w != Win::Render {
                app.mode = Mode::Daw;
            }
            if !shows(app, w) {
                app.daw.show(w);
            }
        }
        Place::Finder => app.finder.open = true,
        Place::Picker => app.picker.open = true,
        Place::Chorus => {
            app.mode = Mode::Daw;
            if !app.daw.chorus.open {
                super::daw::chorus::open(&mut app.daw.chorus);
            }
        }
        Place::Audikus => {
            app.mode = Mode::Daw;
            if !app.daw.audikus.open {
                super::daw::audikus::open(&mut app.daw);
            }
        }
    }
}

/// Once a frame, after everything else is drawn.
pub fn show(app: &mut App, ctx: &egui::Context) {
    let watch = app.guide.run.as_ref().and_then(|r| r.now().watch);
    let f = facts(app, ctx, watch);
    let mut set = app.prefs.tutorials.clone();
    app.guide.tick(&mut set, &f);
    if let Some(p) = app.guide.run.as_mut().and_then(|r| std::mem::take(&mut r.go).then(|| r.now())) {
        go(app, p.place);
        // the side panels a step points at
        match p.spot {
            Some(Spot::Browser) => {
                app.daw.inspector.browser = true;
                // (it starts over the browser; the step about it shows it again)
                if app.daw.windows.is_open(Win::Preview) {
                    app.daw.windows.hide(Win::Preview);
                    app.guide.hid_preview = true;
                }
            }
            Some(Spot::FilmSide) => app.daw.inspector.open = true,
            Some(Spot::Arrangement) => app.daw.windows.dock_max = false,
            _ => {}
        }
        ctx.request_repaint();
    }
    let blocked = app.confirm.is_some() || !app.recover.is_empty();
    if !blocked && app.guide.run.is_some() {
        let spot = app.guide.run.as_ref().and_then(|r| r.now().spot).and_then(|s| spot_rect(app, ctx, s));
        if let Some(a) = app.guide.run.as_mut().and_then(|r| card(ctx, r, spot)) {
            app.guide.act(a, &mut set);
        }
        // (actions are noticed, and "Done!" passes, without the mouse moving)
        if watch.is_some() {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
        }
    }
    if app.guide.run.is_none() && std::mem::take(&mut app.guide.hid_preview) {
        app.daw.windows.open[Win::Preview as usize] = true;
    }
    keep(app, set);
}

/// Save what has been seen.
pub fn keep(app: &mut App, set: Tutorials) {
    if app.prefs.tutorials == set {
        return;
    }
    app.prefs.tutorials = set.clone();
    let mut s = crate::settings::get();
    s.tutorials = set;
    if let Err(e) = crate::settings::save(&s) {
        app.daw.status = Some(format!("Couldn't save the settings: {e}"));
    }
}

/// Settings > Tutorials: all of them, to start again.
pub fn list(app: &mut App, ui: &mut egui::Ui) {
    let mut set = app.prefs.tutorials.clone();
    super::settings::card(ui, |ui| {
        ui.checkbox(&mut set.on, "Show a tutorial the first time I use something").hint("Each one shows once. Off: only when you start one here");
        ui.add_space(4.0);
        if ui.add_enabled(!set.seen.is_empty(), egui::Button::new("Show all again")).hint("As if Karvus were new: the tour comes when you close Settings, the others when you use their feature").clicked() {
            set.seen.clear();
            set.on = true;
            app.guide.quiet = false;
        }
    });
    ui.add_space(8.0);
    let mut start = None;
    super::settings::card(ui, |ui| {
        for (i, l) in LESSONS.iter().enumerate() {
            if i > 0 {
                ui.separator();
            }
            ui.horizontal(|ui| {
                let w = (ui.available_width() - ts(120.0)).max(80.0);
                ui.allocate_ui_with_layout(vec2(w, 0.0), egui::Layout::top_down(egui::Align::Min), |ui| {
                    ui.set_width(w);
                    ui.label(RichText::new(l.name).strong());
                    ui.add(egui::Label::new(RichText::new(l.about).small().color(pal::text_dim())).wrap());
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Start").clicked() {
                        start = Some(l);
                    }
                    if set.seen.contains(l.id) {
                        ui.label(RichText::new("seen").small().color(pal::good()));
                    }
                });
            });
        }
    });
    keep(app, set);
    if let Some(l) = start {
        app.guide.start(l);
        app.settings_open = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, PointerButton, RawInput};

    fn seen(ids: &[&str]) -> Tutorials {
        Tutorials { on: true, seen: ids.iter().map(|s| s.to_string()).collect() }
    }

    fn at(active: Option<Topic>, now: f64) -> Facts {
        Facts { open: active.into_iter().collect(), active, now, ..Default::default() }
    }

    const MIXER: Topic = Topic::Panel(Win::Mixer);
    const ROLL: Topic = Topic::Panel(Win::PianoRoll);

    /// Every feature has one lesson, ids are unique, and the keys named in texts exist.
    #[test]
    fn lessons_are_sound() {
        for (i, l) in LESSONS.iter().enumerate() {
            assert!(LESSONS[..i].iter().all(|o| o.id != l.id && o.topic != l.topic), "{}", l.id);
            assert!((2..=9).contains(&l.steps.len()), "{}", l.id);
            for s in l.steps {
                let t = with_keys(s.text);
                assert!(!t.contains('{') && !t.contains('}'), "{}: {t}", l.id);
                assert!(t.len() < 330, "{}: too long: {t}", l.id);
            }
        }
        assert_eq!(LESSONS[0].topic, Topic::Tour);
        for w in Win::ALL {
            assert!(w == Win::Preview || LESSONS.iter().any(|l| l.topic == Topic::Panel(w)), "{}", w.title());
        }
    }

    /// The tour comes first, once; then each feature's when it is opened or worked in, but not
    /// what was already open at the start.
    #[test]
    fn each_comes_once() {
        let (mut g, mut s) = (Guide::default(), seen(&[]));
        g.tick(&mut s, &at(Some(MIXER), 0.0));
        assert_eq!(g.run.as_ref().unwrap().lesson.id, "tour");
        g.act(Act::Skip, &mut s);
        assert!(s.seen.contains("tour"));
        for i in 0..5 {
            g.tick(&mut s, &at(Some(MIXER), i as f64));
        }
        assert!(g.run.is_none(), "open since the start");
        g.tick(&mut s, &Facts { pressed: true, ..at(Some(MIXER), 5.0) });
        assert_eq!(g.run.as_ref().unwrap().lesson.id, "mixer");
        for _ in 0..g.run.as_ref().unwrap().lesson.steps.len() {
            g.act(Act::Next, &mut s);
        }
        assert!(g.run.is_none() && s.seen.contains("mixer"));
        g.tick(&mut s, &at(Some(ROLL), 6.0));
        assert_eq!(g.run.as_ref().unwrap().lesson.id, "piano_roll");
        g.act(Act::Skip, &mut s);
        g.tick(&mut s, &at(Some(MIXER), 7.0));
        g.tick(&mut s, &at(Some(ROLL), 8.0));
        assert!(g.run.is_none(), "each only once");
    }

    /// Nothing opens while the user is busy; it comes after, if the feature is still in use.
    #[test]
    fn waits_for_a_quiet_moment() {
        let (mut g, mut s) = (Guide::default(), seen(&["tour"]));
        g.tick(&mut s, &at(None, 0.0));
        g.tick(&mut s, &Facts { busy: true, ..at(Some(MIXER), 1.0) });
        assert!(g.run.is_none());
        g.tick(&mut s, &at(Some(MIXER), 2.0));
        assert!(g.run.is_some());
        let mut g = Guide::default();
        g.tick(&mut s, &at(None, 0.0));
        g.tick(&mut s, &Facts { busy: true, ..at(Some(MIXER), 1.0) });
        g.tick(&mut s, &at(None, 2.0));
        assert!(g.run.is_none(), "closed again before that");
    }

    /// A step moves on when there is more than at its start, not for what was there already.
    #[test]
    fn steps_notice_what_is_done() {
        let (mut g, mut s) = (Guide::default(), seen(&["tour"]));
        g.start(find("piano_roll").unwrap());
        g.run.as_mut().unwrap().go = false;
        let mut tick = |g: &mut Guide, count, now| g.tick(&mut s, &Facts { count, ..at(Some(ROLL), now) });
        tick(&mut g, 7, 0.0);
        tick(&mut g, 7, 5.0);
        assert_eq!(g.run.as_ref().unwrap().step, 0, "the notes that were there don't count");
        // one is taken away, then one drawn
        tick(&mut g, 6, 6.0);
        tick(&mut g, 7, 7.0);
        assert!(g.run.as_ref().unwrap().done.is_some() && g.run.as_ref().unwrap().step == 0);
        tick(&mut g, 7, 7.1 + DONE_SECS);
        assert_eq!(g.run.as_ref().unwrap().step, 1);
    }

    /// Closing the panel ends its tutorial; one that had only begun comes again.
    #[test]
    fn closing_the_panel() {
        let (mut g, mut s) = (Guide::default(), seen(&["tour"]));
        for (step, kept) in [(0, false), (1, true)] {
            g.start(find("mixer").unwrap());
            g.run.as_mut().unwrap().to(step);
            g.run.as_mut().unwrap().go = false;
            g.tick(&mut s, &at(Some(MIXER), 0.0));
            assert!(g.run.is_some());
            g.tick(&mut s, &at(None, 1.0));
            assert!(g.run.is_none());
            assert_eq!(s.seen.contains("mixer"), kept);
        }
        // one started from Settings, whose window needs a clip first, stays
        g.start(find("stems").unwrap());
        g.run.as_mut().unwrap().go = false;
        g.tick(&mut s, &at(None, 2.0));
        assert!(g.run.is_some());
    }

    #[test]
    fn all_off() {
        let (mut g, mut s) = (Guide::default(), seen(&[]));
        g.tick(&mut s, &at(None, 0.0));
        g.act(Act::AllOff, &mut s);
        g.tick(&mut s, &at(Some(MIXER), 1.0));
        assert!(!s.on && g.run.is_none());
    }

    /// The card stays on the screen and beside what it talks about, where there is room.
    #[test]
    fn card_keeps_off_its_spot() {
        let size = vec2(330.0, 200.0);
        for screen in [vec2(1920.0, 1080.0), vec2(900.0, 600.0)] {
            let screen = Rect::from_min_size(Pos2::ZERO, screen);
            let (w, h) = (screen.width(), screen.height());
            for (r, free) in [
                (Rect::from_min_size(pos2(4.0, 40.0), vec2(60.0, 30.0)), true),
                (Rect::from_min_size(pos2(w - 240.0, 100.0), vec2(240.0, h - 130.0)), true),
                (Rect::from_min_size(pos2(0.0, h * 0.5), vec2(w, h * 0.5)), true),
                (screen, false),
            ] {
                let c = Rect::from_min_size(place(size, Some(r), screen), size);
                assert!(screen.contains_rect(c), "{r:?}: {c:?}");
                assert!(!free || !c.intersect(r).is_positive(), "{r:?}: {c:?}");
            }
        }
    }

    /// Every card fits a small window, and its button leads through to the end.
    #[test]
    fn clicking_through() {
        let screen = Rect::from_min_size(Pos2::ZERO, vec2(800.0, 500.0));
        for l in LESSONS {
            let ctx = egui::Context::default();
            let (mut g, mut s) = (Guide::default(), seen(&[]));
            g.start(l);
            let mut t = 0.0;
            let mut frame = |g: &mut Guide, s: &mut Tutorials, events: Vec<Event>| {
                t += 0.1;
                let input = RawInput { screen_rect: Some(screen), time: Some(t), events, ..Default::default() };
                let mut hit = None;
                let mut out = ctx.run_ui(input, |ui| {
                    if let Some(r) = &mut g.run {
                        if let Some(a) = card(ui.ctx(), r, Some(Rect::from_min_size(pos2(300.0, 10.0), vec2(80.0, 30.0)))) {
                            g.act(a, s);
                        }
                    }
                });
                for c in out.shapes.drain(..) {
                    if let egui::Shape::Text(x) = &c.shape {
                        if ["Next", "Finish", "Show me around"].contains(&x.galley.text()) {
                            hit = Some(x.pos + x.galley.size() * 0.5);
                        }
                    }
                }
                (hit, ctx.memory(|m| m.area_rect(card_id())))
            };
            for i in 0..l.steps.len() {
                assert_eq!(g.run.as_ref().map(|r| r.step), Some(i), "{}", l.id);
                for _ in 0..3 {
                    frame(&mut g, &mut s, vec![]);
                }
                let (hit, area) = frame(&mut g, &mut s, vec![]);
                assert!(screen.contains_rect(area.unwrap()), "{} {i}: {area:?}", l.id);
                let pos = hit.expect("a button");
                let press = |pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Default::default() };
                frame(&mut g, &mut s, vec![Event::PointerMoved(pos)]);
                frame(&mut g, &mut s, vec![press(true)]);
                frame(&mut g, &mut s, vec![press(false)]);
            }
            assert!(g.run.is_none() && s.seen.contains(l.id), "{}", l.id);
        }
    }
}
