//! The Video mode: the film (`video::film`) on a timeline under the picture, with the media
//! browser and the selected clip's settings on its sides. Every edit is a
//! `film::Op`, the same ones the MCP tools take. While something is dragged the timeline shows
//! what the edit would give; it is done when the button is let go.

use crate::app::{App, Pending};
use crate::daw::{DawState, Win};
use crate::ui::daw::{arrange, drag_snap, snap_beat, track_color};
use crate::ui::shortcuts::{self, on, with_key, Cmd};
use super::space::SceneKey;
use crate::video::space::P3;
use crate::ui::theme::*;
use crate::ui::tutorial::{mark, Spot};
use crate::ui::fxpanel::{self, FxCx};
use crate::ui::icons::{self, Icon};
use crate::ui::HintExt as _;
use crate::video::motion::{Hit, Key, Prop, KEY_EPS};
use crate::video::film::{BendSound, Edge, Film, FilmClip, FilmKind, MoveTo, Op, Patch, MAX_SPEED, MIN_SPEED};
use crate::video::fx::{BlendMode, VideoFx, VideoFxType};
use crate::video::media::Image;
use crate::video::model::{Ease, Fit, TrackVideo};
use crate::video::text::{source_text, text_source};
use egui::{pos2, vec2, Align2, Color32, CursorIcon, Rect, RichText, Sense, Stroke, StrokeKind, Ui};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};

const HEAD_W: f32 = 186.0;

/// How wide the tracks' names are.
fn head_w() -> f32 {
    if super::phone::on() { 118.0 } else { HEAD_W }
}
const RULER_H: f32 = 22.0;
const SONG_H: f32 = 30.0;
/// How tall the tracks are at first, and may be.
pub const ROW_H: f32 = 40.0;
pub const ROW_RANGE: std::ops::RangeInclusive<f32> = 18.0..=140.0;
/// Pixels a beat can have.
const PX_RANGE: std::ops::RangeInclusive<f32> = 2.0..=600.0;
/// The line under the tracks, with the zooms.
const FOOT_H: f32 = 22.0;
/// A row of keyframes under an unfolded track.
const KEY_H: f32 = 18.0;
/// How near an edge the pointer grabs it, and how near a drag sticks to something.
const EDGE: f32 = 7.0;
const STICK: f32 = 8.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tool {
    #[default]
    Select,
    Ripple,
    Roll,
    Slip,
    Slide,
    Cut,
}

impl Tool {
    pub const ALL: [Tool; 6] = [Tool::Select, Tool::Ripple, Tool::Roll, Tool::Slip, Tool::Slide, Tool::Cut];
    fn icon(self) -> Icon {
        match self {
            Tool::Select => Icon::Arrow,
            Tool::Ripple => Icon::Ripple,
            Tool::Roll => Icon::Roll,
            Tool::Slip => Icon::Slip,
            Tool::Slide => Icon::Slide,
            Tool::Cut => Icon::Razor,
        }
    }
    fn info(self) -> (&'static str, &'static str, Cmd) {
        match self {
            Tool::Select => ("Select", "Move clips; drag their edges to trim, their top corners to fade", Cmd::FilmSelect),
            Tool::Ripple => ("Ripple", "Drag an edge to trim it: the clips after it follow", Cmd::FilmRippleTool),
            Tool::Roll => ("Roll", "Drag the cut between two touching clips: one gets longer, the other shorter", Cmd::FilmRoll),
            Tool::Slip => ("Slip", "Drag a clip to show another part of its video, in the same place", Cmd::FilmSlip),
            Tool::Slide => ("Slide", "Drag a clip between its neighbours, which make room", Cmd::FilmSlide),
            Tool::Cut => ("Cut", "Click a clip to cut it there (Shift: every track)", Cmd::FilmCut),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum DragKind {
    /// The clips move by as much as the pointer (the one under it first).
    Move,
    Trim(Edge),
    Fade(Edge),
    /// The keyframes at this beat.
    Key(f64),
    Roll,
    Slip,
    Slide,
    Box,
    Seek,
}

#[derive(Clone, Debug)]
struct Drag {
    kind: DragKind,
    clip: u64,
    /// Where the button went down: beat, and the row.
    beat: f64,
    row: usize,
    pos: egui::Pos2,
    /// Selected before a box.
    was: Vec<u64>,
}

type ThumbKey = (PathBuf, u32);

/// The song's own editors, over the timeline.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SongTab {
    Tracks,
    Notes,
}

/// A clip dragged in the picture.
#[derive(Clone, Debug)]
struct PicDrag {
    clip: FilmClip,
    from: egui::Pos2,
    /// By a corner: its size changes.
    corner: bool,
    beat: f64,
}

/// The left panel's pages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Left {
    #[default]
    Media,
    Effects,
    /// The objects of the selected 3D scene.
    Scene,
}

/// The settings panel's pages for a clip.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PropTab {
    Scene,
    #[default]
    Clip,
    Effects,
}

/// An effect, or a chain of them, dragged onto a clip.
#[derive(Clone, Debug)]
enum FxDrag {
    One(VideoFxType),
    Chain(Vec<VideoFx>),
}

/// A row of keyframes: which value, its name, and the keyframes in beats of the song.
pub struct KeyLane {
    pub of: KeyOf,
    pub label: String,
    pub keys: Vec<(f64, Option<Ease>)>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum KeyOf {
    Clip(Prop),
    Scene(SceneKey),
    /// An effect's parameter.
    Fx(u64, u16),
    /// The outline of a mask.
    Mask(usize),
}

pub struct FilmUi {
    pub sel: Vec<u64>,
    pub tool: Tool,
    drag: Option<Drag>,
    clipboard: Vec<(u64, FilmClip)>,
    /// Small pictures of the clips' first frames, made one at a time in the background.
    thumbs: HashMap<ThumbKey, Option<egui::TextureHandle>>,
    thumb_job: Option<(ThumbKey, Receiver<Option<Image>>)>,
    rename: Option<(u64, String)>,
    scroll: f32,
    /// How tall each track is.
    pub row_h: f32,
    pub song: Option<SongTab>,
    /// The song panel has the keyboard.
    song_keys: bool,
    pic_drag: Option<PicDrag>,
    /// The 3D scene being edited.
    pub space: super::space::SpaceUi,
    pub left: Left,
    pub props: PropTab,
    /// Tracks whose keyframes are unfolded.
    pub open: HashSet<u64>,
    /// A keyframe dragged in its row: the clip, which, from where.
    key_drag: Option<(u64, KeyOf, f64)>,
    /// A track dragged by its header.
    head_drag: Option<u64>,
    /// The 3D clip selected last frame (its pages open by themselves).
    was_space: Option<u64>,
    fx_find: String,
    chains: Option<Vec<crate::presets::VideoChain>>,
    pub layers: super::filmlayers::LayerUi,
    /// The tool that draws in the picture for an effect.
    pub draw: Option<super::filmdraw::Draw>,
    pub graph: super::graph::GraphUi,
    /// The group worked in, and where the playhead was before.
    pub comp: Option<u64>,
    pub comp_back: Option<f64>,
}

impl Default for FilmUi {
    fn default() -> Self {
        Self { sel: Vec::new(), tool: Tool::Select, drag: None, clipboard: Vec::new(), thumbs: HashMap::new(), thumb_job: None, rename: None, scroll: 0.0, row_h: ROW_H, song: None, song_keys: false, pic_drag: None, space: Default::default(), left: Left::Media, props: PropTab::Clip, open: HashSet::new(), key_drag: None, head_drag: None, was_space: None, fx_find: String::new(), chains: None, layers: Default::default(), draw: None, graph: Default::default(), comp: None, comp_back: None }
    }
}

// ---------------------------------------------------------------- page

pub fn draw(app: &mut App, ui: &mut Ui) {
    // inside a group, the page works on its tracks
    let comp = app.daw.film_ui.comp.filter(|c| app.daw.project.video.film.comp(*c).is_some());
    if comp.is_none() && app.daw.film_ui.comp.is_some() {
        super::filmlayers::leave(&mut app.daw);
    }
    app.daw.project.video.film.enter(comp);
    page(app, ui);
    app.daw.project.video.film.enter(None);
}

fn page(app: &mut App, ui: &mut Ui) {
    let_go(&mut app.daw);
    keys(app, ui);
    if super::phone::on() {
        phone_page(app, ui);
        around(app, ui);
        return;
    }
    use super::layouts::{self, edge, side};
    let lay = app.prefs.layout.clone();
    let at = backdrop::Place::Video;
    backdrop::panel(ui, edge("film_transport", lay.transport), backdrop::Place::Top, pal::bg(), egui::Margin::symmetric(10, 6), |ui| super::daw::transport(app, ui));
    if let Some(p) = layouts::strip("film_status", lay.status) {
        backdrop::panel(ui, p, backdrop::Place::Status, pal::bg_deep(), egui::Margin::symmetric(10, 4), |ui| super::daw::status(app, ui));
    }
    let h = ui.available_height();
    follow_selection(&mut app.daw);
    // (the settings have the whole height: there are many of them)
    if app.daw.inspector.open {
        let p = side("film_props", lay.film_settings).resizable(true).default_size(300.0).size_range(240.0..=460.0);
        backdrop::panel(ui, p, at, pal::bg(), 6, |ui| {
            mark(ui.ctx(), Spot::FilmSide, ui.max_rect());
            properties(&mut app.daw, ui)
        });
    }
    let p = edge("film_timeline", lay.timeline).resizable(true).default_size((h * 0.38).max(220.0)).size_range(150.0..=(h * 0.75).max(160.0));
    backdrop::panel(ui, p, at, pal::bg(), 6, |ui| {
        mark(ui.ctx(), Spot::Timeline, ui.max_rect());
        timeline(&mut app.daw, ui)
    });
    remember(app, ui);
    if app.daw.film_ui.graph.open {
        let p = edge("film_graph", lay.timeline).resizable(true).default_size((h * 0.3).max(180.0)).size_range(110.0..=(h * 0.6).max(140.0));
        backdrop::panel(ui, p, at, pal::bg(), 6, |ui| super::graph::view(&mut app.daw, ui, head_w()));
    }
    let song = app.daw.film_ui.song.map(|tab| {
        let p = edge("film_song", lay.timeline).resizable(true).default_size((h * 0.36).max(200.0)).size_range(120.0..=(h * 0.6).max(140.0));
        backdrop::panel(ui, p, at, pal::bg(), 6, |ui| song_panel(app, ui, tab)).response.rect
    });
    if let Some(p) = ui.input(|i| i.pointer.any_pressed().then(|| i.pointer.press_origin()).flatten()) {
        app.daw.film_ui.song_keys = song.is_some_and(|r| r.contains(p));
    }
    if app.daw.inspector.browser {
        let p = side("film_browser", lay.film_browser).resizable(true).default_size(250.0).size_range(170.0..=480.0);
        backdrop::panel(ui, p, at, pal::bg(), 6, |ui| left(app, ui));
    }
    backdrop::central(ui, at, pal::bg_deep(), 6, |ui| {
        let r = super::daw::video::preview(app, ui);
        on_picture(&mut app.daw, ui, r);
    });
    app.daw.project.video.film.enter(None);
    super::daw::windows(app, ui);
    around(app, ui);
}

/// On a phone: the picture on top and the timeline under it, or in its place the media or the
/// clip's settings; on its side these are to the right of the picture.
fn phone_page(app: &mut App, ui: &mut Ui) {
    use super::phone::FilmPage;
    let at = backdrop::Place::Video;
    let screen = ui.ctx().content_rect();
    let wide = screen.width() > screen.height();
    let page = super::phone::film_bar(ui, wide);
    follow_selection(&mut app.daw);
    let full = ui.available_size();
    let side = |app: &mut App, ui: &mut Ui| match page {
        FilmPage::Media => left(app, ui),
        _ => properties(&mut app.daw, ui),
    };
    if wide && page != FilmPage::Timeline {
        backdrop::panel(ui, egui::Panel::right("phone_film_pane").resizable(false).exact_size(full.x * 0.48), at, pal::bg(), 4, |ui| side(app, ui));
    }
    let h = if wide { full.y * 0.58 } else { full.y * 0.64 };
    backdrop::panel(ui, egui::Panel::bottom("phone_film_lower").resizable(false).exact_size(h), at, pal::bg(), 4, |ui| {
        if !wide && page != FilmPage::Timeline {
            side(app, ui);
        } else if app.daw.film_ui.graph.open {
            super::graph::view(&mut app.daw, ui, head_w());
        } else {
            timeline(&mut app.daw, ui);
        }
    });
    backdrop::central(ui, at, pal::bg_deep(), 0, |ui| {
        let r = super::daw::video::preview_with(app, ui, false);
        on_picture(&mut app.daw, ui, r);
    });
    super::phone::message(app, ui);
}

/// What can lie over the page, and files dropped on it.
fn around(app: &mut App, ui: &mut Ui) {
    app.daw.project.video.film.enter(None);
    super::daw::share::window(app, ui);
    super::daw::multiplayer::toasts(app, ui);
    super::daw::who::window(app, ui);
    super::daw::cleanup_window(app, ui);
    // files dropped from outside go in at the playhead (or where they fall on the timeline)
    let files: Vec<PathBuf> = ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
    if let Some(p) = files.iter().find(|p| super::daw::is_project(p) || super::daw::archive::is_archive(p)) {
        super::daw::replace_project(app, Pending::Open(p.clone()));
    } else if !files.is_empty() {
        let at = app.daw.position_beats();
        add_files(&mut app.daw, &files, None, at, false);
    }
}

/// The 3D clip that is selected, if one is.
/// Keep the tracks' height for the next session, once the mouse is done with it.
fn remember(app: &mut App, ui: &Ui) {
    let h = app.daw.film_ui.row_h;
    if app.prefs.film_row == h || !ui.input(|i| !i.pointer.any_down() && i.smooth_scroll_delta() == egui::Vec2::ZERO && i.zoom_delta() == 1.0) {
        return;
    }
    app.prefs.film_row = h;
    let mut s = crate::settings::get();
    s.film_row = h;
    if let Err(e) = crate::settings::save(&s) {
        app.daw.status = Some(format!("Couldn't save the tracks' height: {e}"));
    }
}

fn sel_space(d: &DawState) -> Option<u64> {
    d.film_ui.sel.last().copied().filter(|id| d.project.video.film.clip(*id).is_some_and(|c| c.space().is_some()))
}

/// Selecting a 3D scene opens its pages; leaving it closes them.
fn follow_selection(d: &mut DawState) {
    let now = sel_space(d);
    if now != d.film_ui.was_space {
        let u = &mut d.film_ui;
        match now {
            Some(_) => (u.left, u.props) = (Left::Scene, PropTab::Scene),
            None => {
                if u.left == Left::Scene {
                    u.left = Left::Media;
                }
                u.space.free = None;
            }
        }
        u.was_space = now;
    }
    if now.is_none() && d.film_ui.props == PropTab::Scene {
        d.film_ui.props = PropTab::Clip;
    }
}

fn tabs<T: Copy + PartialEq>(ui: &mut Ui, now: &mut T, list: &[(T, Icon, String, &str)]) {
    let w = (ui.available_width() / list.len().max(1) as f32).floor();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        for (t, icon, name, help) in list {
            let (r, resp) = ui.allocate_exact_size(vec2(w, 26.0), Sense::click());
            let on = *now == *t;
            let col = if on || resp.hovered() { pal::text() } else { pal::text_dim() };
            let p = ui.painter();
            if on {
                p.rect_filled(r, cr(3.0), pal::bg_raised());
                p.hline(r.x_range(), r.bottom() - 1.0, Stroke::new(lw(2.0), pal::accent()));
            }
            let g = p.layout_no_wrap(name.clone(), fid(12.0), col);
            let x = r.center().x - (g.size().x + 18.0) * 0.5;
            icon.paint(p, Rect::from_min_size(pos2(x, r.top()), vec2(14.0, r.height())), 13.0, if on { pal::accent() } else { col });
            p.with_clip_rect(r).galley(pos2(x + 18.0, r.center().y - g.size().y * 0.5), g, col);
            if resp.hint(*help).clicked() {
                *now = *t;
            }
        }
    });
    ui.add_space(4.0);
}

fn left(app: &mut App, ui: &mut Ui) {
    let space = sel_space(&app.daw);
    let mut l = vec![(Left::Media, Icon::Group, "Media".to_string(), "Files, the project's media and plugins"), (Left::Effects, Icon::Effects, "Effects".to_string(), "Video effects and ready-made chains: click to put one on the selected clips, or drag it onto a clip")];
    if space.is_some() {
        l.push((Left::Scene, Icon::Cube, "Scene".to_string(), "The objects of the 3D scene"));
    }
    let was = app.daw.film_ui.left;
    let mut now = was;
    tabs(ui, &mut now, &l);
    if now != was {
        app.daw.film_ui.left = now;
        app.daw.film_ui.chains = None;
    }
    match (now, space) {
        (Left::Scene, Some(id)) => super::space::outliner(&mut app.daw, ui, id),
        (Left::Effects, _) => effects_browser(&mut app.daw, ui),
        _ => super::daw::side_browser(app, ui),
    }
}

/// Every video effect and chain, to click or drag onto clips.
fn effects_browser(d: &mut DawState, ui: &mut Ui) {
    ui.add(egui::TextEdit::singleline(&mut d.film_ui.fx_find).hint_text("Find an effect…").desired_width(f32::INFINITY));
    let find = d.film_ui.fx_find.to_lowercase();
    let chains = d.film_ui.chains.get_or_insert_with(crate::presets::chains).clone();
    let mut use_it = None;
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        let mut row = |ui: &mut Ui, name: &str, help: &str, icon: Icon, what: FxDrag| {
            let (r, resp) = ui.allocate_exact_size(vec2(ui.available_width(), 22.0), Sense::click_and_drag());
            let p = ui.painter();
            if resp.hovered() || resp.dragged() {
                p.rect_filled(r, cr(3.0), pal::bg_raised());
            }
            icon.paint(p, Rect::from_min_size(r.min, vec2(22.0, r.height())), 13.0, pal::accent());
            p.with_clip_rect(r).text(pos2(r.left() + 26.0, r.center().y), Align2::LEFT_CENTER, name, fid(12.0), pal::text());
            if resp.dragged() {
                if let Some(q) = ui.ctx().pointer_latest_pos() {
                    let p = ui.ctx().layer_painter(egui::LayerId::new(egui::Order::Tooltip, egui::Id::NULL.with("fx_drag")));
                    p.text(q + vec2(14.0, 4.0), Align2::LEFT_TOP, name, fid(12.0), pal::accent());
                }
            }
            resp.dnd_set_drag_payload(what.clone());
            if resp.hint(help).clicked() {
                use_it = Some(what);
            }
        };
        for (g, list) in fxpanel::catalog() {
            let found: Vec<_> = list.iter().filter(|k| find.is_empty() || fxpanel::matches(**k, &find)).collect();
            if found.is_empty() {
                continue;
            }
            // (searching opens every group that has some)
            ui.push_id(!find.is_empty(), |ui| {
                icons::section(ui, g, Icon::Effects, &format!("{g} ({})", found.len()), !find.is_empty(), |ui| {
                    for k in found {
                        row(ui, k.name(), k.help(), Icon::Effects, FxDrag::One(*k));
                    }
                });
            });
        }
        icons::section(ui, "fx_chains", Icon::Group, "Ready-made chains", true, |ui| {
            for c in chains.iter().filter(|c| find.is_empty() || c.name.to_lowercase().contains(&find)) {
                let help = c.fx.iter().map(|f| f.kind.name()).collect::<Vec<_>>().join(", ");
                row(ui, &c.name, &help, Icon::Group, FxDrag::Chain(c.fx.clone()));
            }
        });
    });
    if let Some(f) = use_it {
        let sel = d.film_ui.sel.clone();
        if sel.is_empty() {
            d.status = Some("Select a clip first, or drag the effect onto one".into());
        }
        add_effect(d, &sel, &f);
    }
}

fn add_effect(d: &mut DawState, clips: &[u64], f: &FxDrag) {
    for id in clips {
        let locked = d.project.video.film.find(*id).is_some_and(|(t, _)| d.project.video.film.tracks[t].locked);
        if locked {
            d.status = Some("The track is locked".into());
            continue;
        }
        let v = &mut d.project.video;
        let mut next = crate::collab::ids::raise(v.next_id, v.film.ids());
        let Some(c) = v.film.clip_mut(*id).filter(|c| c.kind != FilmKind::Song) else { continue };
        let list = match f {
            FxDrag::One(k) => vec![VideoFx::new(*k)],
            FxDrag::Chain(v) => v.clone(),
        };
        for mut x in list {
            x.id = next;
            next += 1;
            c.fx.push(x);
        }
        v.next_id = next;
        d.film_ui.sel = clips.to_vec();
        d.film_ui.props = PropTab::Effects;
        d.invalidate_video();
    }
}

/// Hide or show, or solo, what is worked on: the object of the open 3D scene, else the
/// selected clips (solo: their tracks).
fn switch(d: &mut DawState, solo: bool) {
    if let (Some(clip), Some(id), Left::Scene) = (sel_space(d), d.film_ui.space.sel, d.film_ui.left) {
        super::space::switch(d, clip, id, solo);
        return;
    }
    let film = &d.project.video.film;
    let sel = &d.film_ui.sel;
    let ops: Vec<Op> = if solo {
        let of: Vec<_> = film.tracks.iter().filter(|t| t.clips.iter().any(|c| sel.contains(&c.id))).collect();
        let on = !of.iter().all(|t| t.solo);
        of.iter().map(|t| set_track(t.id, |s| s.solo = Some(on))).collect()
    } else {
        let of: Vec<_> = film.clips().filter(|c| sel.contains(&c.id)).collect();
        let on = !of.iter().any(|c| c.enabled);
        of.iter().map(|c| Op::Set { clip: c.id, set: Patch { enabled: Some(on), ..Default::default() } }).collect()
    };
    if !ops.is_empty() {
        d.film_do(&ops);
    }
}

fn show_all(d: &mut DawState) {
    if let (Some(clip), Left::Scene) = (sel_space(d), d.film_ui.left) {
        super::space::show_all(d, clip);
        return;
    }
    let film = &d.project.video.film;
    let mut ops: Vec<Op> = film.tracks.iter().filter(|t| t.solo || !t.visible).map(|t| set_track(t.id, |s| (s.solo, s.visible) = (Some(false), Some(true)))).collect();
    ops.extend(film.clips().filter(|c| !c.enabled).map(|c| Op::Set { clip: c.id, set: Patch { enabled: Some(true), ..Default::default() } }));
    if !ops.is_empty() {
        d.film_do(&ops);
    }
}

/// Lock what is worked on (the object of the open 3D scene, else the selected clips' tracks), or
/// unlock everything there.
fn set_locks(d: &mut DawState, lock: bool) {
    if let (Some(clip), Left::Scene) = (sel_space(d), d.film_ui.left) {
        if !lock || d.film_ui.space.sel.is_some() {
            super::space::set_locks(d, clip, lock);
            return;
        }
    }
    let sel = &d.film_ui.sel;
    let of = |t: &&crate::video::film::FilmTrack| t.locked != lock && (!lock || t.clips.iter().any(|c| sel.contains(&c.id)));
    let ops: Vec<Op> = d.project.video.film.tracks.iter().filter(of).map(|t| set_track(t.id, |s| s.locked = Some(lock))).collect();
    if !ops.is_empty() {
        d.film_do(&ops);
        let_go(d);
    }
}

#[derive(Default)]
struct TrackSet {
    name: Option<String>,
    visible: Option<bool>,
    solo: Option<bool>,
    locked: Option<bool>,
    index: Option<usize>,
}

fn set_track(track: u64, f: impl FnOnce(&mut TrackSet)) -> Op {
    let mut s = TrackSet::default();
    f(&mut s);
    Op::SetTrack { track, name: s.name, visible: s.visible, solo: s.solo, locked: s.locked, index: s.index }
}

/// The arrangement, or the piano roll, of the song under the video: the same ones as in the DAW.
fn song_panel(app: &mut App, ui: &mut Ui, tab: SongTab) {
    // (keeps the height it was dragged to, whatever is in it)
    ui.set_min_height(ui.available_height());
    ui.horizontal(|ui| {
        for (t, name, help) in [(SongTab::Tracks, "Song tracks", "The song's tracks and clips, as in the DAW: move, cut and draw them here"), (SongTab::Notes, "Notes", "The notes of the selected MIDI clip")] {
            if ui.add(egui::Button::new(name).selected(tab == t)).hint(help).clicked() {
                show_song(&mut app.daw, t);
            }
        }
        if let Some((t, c)) = app.daw.selected_clip.and_then(|c| app.daw.project.clip(c)) {
            ui.label(RichText::new(format!("{} · {}", t.name, c.name)).color(pal::text_dim()));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.button("×").hint("Close the song's tracks").clicked() {
                app.daw.film_ui.song = None;
            }
        });
    });
    ui.add_space(2.0);
    match tab {
        SongTab::Tracks => {
            // a double-click on a MIDI clip asks for the piano roll: that is the other tab here
            app.daw.windows.focus = Win::Video;
            arrange::view(app, ui);
            if app.daw.windows.focus == Win::PianoRoll {
                app.daw.film_ui.song = Some(SongTab::Notes);
            }
        }
        SongTab::Notes => crate::ui::daw::pianoroll::view(app, ui),
    }
}

fn show_song(d: &mut DawState, tab: SongTab) {
    if tab == SongTab::Notes {
        // (its keys check that it is open)
        d.show(Win::PianoRoll);
    } else {
        d.windows.focus = Win::Video;
    }
    d.film_ui.song = Some(tab);
    d.film_ui.song_keys = true;
}

/// Open the notes a layer shows at a beat (no MIDI clip there: the song's tracks).
fn open_notes(d: &mut DawState, track: u64, beat: f64) {
    let Some(t) = d.project.track(track) else { return };
    let clip = t.clips.iter().find(|c| c.is_midi() && c.start <= beat && beat < c.end()).map(|c| c.id);
    d.selected_track = Some(track);
    match clip {
        Some(c) => {
            arrange::focus_piano_roll(d, c);
            show_song(d, SongTab::Notes);
        }
        None => {
            d.status = Some("No MIDI clip there: double-click the track to make one".into());
            show_song(d, SongTab::Tracks);
        }
    }
}

fn unpack(d: &mut DawState, clip: u64) {
    let moving = d.project.video.cues.iter().any(|c| c.transition != crate::video::model::Transition::Cut);
    if let Some(r) = d.film_do(&[Op::Unpack { clip }]) {
        d.film_ui.sel.clear();
        d.status = Some(format!("Unpacked into {} clips{}", r.iter().flatten().count(), if moving { " (scene transitions are cuts now)" } else { "" }));
    }
}

/// Pictures from elsewhere in the program: clips of the Video page, one after another from `at`.
pub fn add_pictures(d: &mut DawState, files: &[PathBuf], at: f64) {
    let has = |d: &DawState| d.project.video.film.clips().count();
    let before = has(d);
    d.status = None;
    add_files(d, files, None, at, false);
    let n = has(d).saturating_sub(before).min(files.len());
    // (what went wrong with one of them is worth more than what went well)
    if n > 0 && d.status.is_none() {
        d.status = Some(match files {
            [f] => format!("{} is now in the video: see the Video page", crate::video::source_label(f)),
            _ => format!("{n} pictures are now in the video, one after another: see the Video page"),
        });
    }
}

/// Put files one after another from `at`. Sound files go on an audio track.
fn add_files(d: &mut DawState, files: &[PathBuf], track: Option<u64>, at: f64, insert: bool) {
    let mut at = at;
    let mut track = track;
    for f in files {
        if let Some(why) = crate::video::unreadable_image(f) {
            d.status = Some(why);
            continue;
        }
        if !crate::video::is_video(f) && !crate::video::is_image(f) && super::daw::is_audio(f) {
            match DawState::load_audio_heard(f, d.engine.sample_rate(), crate::video::hear::of(f)) {
                Ok((b, _)) => {
                    let name = f.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
                    d.add_audio_clip(None, at, b, &name, Some(f.clone()));
                    d.status = Some(format!("{name}: put on an audio track"));
                }
                Err(e) => d.status = Some(format!("Could not open {}: {e}", f.display())),
            }
            continue;
        }
        let op = Op::Add { path: Some(f.clone()), text: None, color: None, song: false, notes: None, space: None, adjust: false, comp: None, track, start: at, len: None, src_in: 0.0, insert, set: None };
        let Some(id) = d.film_do(&[op]).and_then(|r| r.first()?.first().copied()) else { continue };
        let film = &d.project.video.film;
        if let Some((t, c)) = film.find(id) {
            at = film.tracks[t].clips[c].end();
            track = Some(film.tracks[t].id);
        }
        d.film_ui.sel = vec![id];
    }
}

fn add_op(d: &mut DawState, v: serde_json::Value) {
    let Ok(op) = serde_json::from_value::<Op>(v) else { return };
    if let Some(id) = d.film_do(&[op]).and_then(|r| r.first()?.first().copied()) {
        d.film_ui.sel = vec![id];
    }
}

fn keys(app: &mut App, ui: &mut Ui) {
    if on(ui, Cmd::SaveAs) {
        super::daw::save_project(app, true);
    }
    if on(ui, Cmd::Save) {
        super::daw::save_project(app, false);
    }
    if on(ui, Cmd::Open) {
        super::daw::replace_project(app, Pending::OpenDialog);
    }
    if ui.memory(|m| m.focused().is_some()) {
        return;
    }
    if let (Some(tab), true) = (app.daw.film_ui.song, app.daw.film_ui.song_keys) {
        app.daw.windows.focus = if tab == SongTab::Notes { Win::PianoRoll } else { Win::Video };
        super::daw::shortcuts(app, ui);
        return;
    }
    let d = &mut app.daw;
    if on(ui, Cmd::Undo) {
        d.undo();
    }
    if on(ui, Cmd::Redo) {
        d.redo();
    }
    if on(ui, Cmd::Play) {
        d.toggle_play();
    }
    if on(ui, Cmd::WinRender) {
        d.toggle(Win::Render);
    }
    if on(ui, Cmd::Inspector) {
        d.inspector.open = !d.inspector.open;
    }
    if on(ui, Cmd::Browser) {
        d.inspector.browser = !d.inspector.browser;
    }
    if on(ui, Cmd::Marker) {
        let at = d.position_beats();
        d.add_marker(at);
    }
    edit_keys(d, ui);
}

fn edit_keys(d: &mut DawState, ui: &mut Ui) {
    for t in Tool::ALL {
        if on(ui, t.info().2) {
            d.film_ui.tool = t;
        }
    }
    for (cmd, solo) in [(Cmd::FilmHide, false), (Cmd::FilmSolo, true)] {
        if on(ui, cmd) {
            switch(d, solo);
        }
    }
    if on(ui, Cmd::FilmShowAll) {
        show_all(d);
    }
    for (cmd, lock) in [(Cmd::FilmLock, true), (Cmd::FilmUnlockAll, false)] {
        if on(ui, cmd) {
            set_locks(d, lock);
        }
    }
    if let Some(clip) = sel_space(d) {
        if super::space::keys(d, ui, clip) {
            return;
        }
    }
    let at = d.position_beats();
    let sel = d.film_ui.sel.clone();
    if on(ui, Cmd::Split) {
        split(d, at);
    }
    if on(ui, Cmd::FilmRippleDelete) && !sel.is_empty() {
        d.film_do(&[Op::Delete { clips: sel.clone(), ripple: true }]);
    }
    if on(ui, Cmd::Delete) && !sel.is_empty() {
        d.film_do(&[Op::Delete { clips: sel.clone(), ripple: false }]);
    }
    let (copy, cut) = (on(ui, Cmd::Copy), on(ui, Cmd::Cut));
    if (copy || cut) && !sel.is_empty() {
        copy_sel(d);
        if cut {
            d.film_do(&[Op::Delete { clips: sel.clone(), ripple: false }]);
        }
    }
    if on(ui, Cmd::Paste) && !d.film_ui.clipboard.is_empty() {
        paste(d, at);
    }
    if on(ui, Cmd::Duplicate) && !sel.is_empty() {
        duplicate(d);
    }
    if on(ui, Cmd::SelectAll) {
        d.film_ui.sel = d.project.video.film.tracks.iter().filter(|t| !t.locked).flat_map(|t| &t.clips).map(|c| c.id).collect();
    }
    if on(ui, Cmd::Deselect) {
        d.film_ui.sel.clear();
        d.film_ui.drag = None;
    }
    // the selected clips' start or end to the playhead (none selected: the clips under it)
    for (cmd, edge) in [(Cmd::FilmTrimStart, Edge::Start), (Cmd::FilmTrimEnd, Edge::End)] {
        if on(ui, cmd) {
            let film = &d.project.video.film;
            let under = |c: &&FilmClip| c.start < at && (at < c.end() || c.until_end) && (sel.is_empty() || sel.contains(&c.id));
            let ops: Vec<Op> = film.tracks.iter().filter(|t| !t.locked).flat_map(|t| t.clips.iter()).filter(under).map(|c| Op::Trim { clip: c.id, edge, to: at, ripple: false }).collect();
            if !ops.is_empty() {
                d.film_do(&ops);
            }
        }
    }
    let tempo = d.project.tempo();
    let fps = d.project.video.fps.max(1) as f64;
    for (cmd, dir) in [(Cmd::FilmPrevFrame, -1.0), (Cmd::FilmNextFrame, 1.0)] {
        if on(ui, cmd) {
            // whole frames, just inside each so rounding can't show the one before
            let f = (tempo.secs(at) * fps + 0.25).floor() + dir;
            d.seek_beat(tempo.beat(((f + 0.01) / fps).max(0.0)));
        }
    }
    let cuts = || d.project.video.film.clips().flat_map(|c| [Some(c.start), (!c.until_end).then_some(c.end())]).flatten();
    let prev = cuts().filter(|b| *b < at - 1e-3).fold(0.0, f64::max);
    let next = cuts().filter(|b| *b > at + 1e-3).fold(f64::INFINITY, f64::min);
    if on(ui, Cmd::FilmPrevCut) {
        d.seek_beat(prev);
    }
    if on(ui, Cmd::FilmNextCut) && next.is_finite() {
        d.seek_beat(next);
    }
    if on(ui, Cmd::FilmHome) {
        d.seek_beat(0.0);
    }
}

fn split(d: &mut DawState, at: f64) {
    let film = &d.project.video.film;
    // the selected clips there, else every track
    let clips: Vec<u64> = film.clips().filter(|c| d.film_ui.sel.contains(&c.id) && c.start < at && (at < c.end() || c.until_end)).map(|c| c.id).collect();
    d.film_do(&[Op::Split { at, clips }]);
}

fn copy_sel(d: &mut DawState) {
    let sel = &d.film_ui.sel;
    d.film_ui.clipboard = d.project.video.film.tracks.iter().flat_map(|t| t.clips.iter().filter(|c| sel.contains(&c.id)).map(|c| (t.id, c.clone()))).collect();
}

fn paste(d: &mut DawState, at: f64) {
    let op = Op::Paste { clips: d.film_ui.clipboard.clone(), start: at };
    if let Some(r) = d.film_do(&[op]) {
        d.film_ui.sel = r.into_iter().flatten().collect();
    }
}

fn duplicate(d: &mut DawState) {
    let sel = d.film_ui.sel.clone();
    let end = d.project.video.film.clips().filter(|c| sel.contains(&c.id)).map(|c| c.end()).fold(0.0, f64::max);
    if let Some(r) = d.film_do(&[Op::Duplicate { clips: sel, start: end }]) {
        d.film_ui.sel = r.into_iter().flatten().collect();
    }
}

// ---------------------------------------------------------------- timeline

fn toolbar(d: &mut DawState, ui: &mut Ui) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        for t in Tool::ALL {
            let (name, help, cmd) = t.info();
            if icons::button(ui, t.icon(), d.film_ui.tool == t, with_key(&format!("{name}: {help}"), cmd)).clicked() {
                d.film_ui.tool = t;
            }
        }
        ui.separator();
        let at = d.position_beats();
        if icons::button(ui, Icon::Split, false, with_key("Split the selected clips (none: every track) at the playhead", Cmd::Split)).clicked() {
            split(d, at);
        }
        let any = !d.film_ui.sel.is_empty();
        ui.add_enabled_ui(any, |ui| {
            if icons::button(ui, Icon::Copy, false, with_key("Duplicate the selected clips", Cmd::Duplicate)).clicked() {
                duplicate(d);
            }
            if icons::button(ui, Icon::Bin, false, with_key("Take the selected clips out and leave a gap (Shift: close it)", Cmd::Delete)).clicked() {
                d.film_do(&[Op::Delete { clips: d.film_ui.sel.clone(), ripple: ui.input(|i| i.modifiers.shift) }]);
            }
            if icons::button(ui, Icon::EyeOff, false, with_key("Hide or show the selected clips", Cmd::FilmHide)).clicked() {
                switch(d, false);
            }
            if icons::button(ui, Icon::Solo, false, with_key("Solo the selected clips' tracks: only they show", Cmd::FilmSolo)).clicked() {
                switch(d, true);
            }
        });
        ui.separator();
        let add = ui.menu_button("+ Add", |ui| add_menu(d, ui, at)).response;
        mark(ui.ctx(), Spot::FilmAdd, add.rect);
        add.hint("Footage, text, colours, the song's picture and notes, 3D scenes, tracks: at the playhead");
        ui.separator();
        for (t, name) in [(SongTab::Tracks, "Song tracks"), (SongTab::Notes, "Notes")] {
            let open = d.film_ui.song == Some(t);
            if ui.add(egui::Button::new(name).selected(open)).hint("Edit the song's clips and notes here, over the timeline").clicked() {
                if open {
                    d.film_ui.song = None;
                } else {
                    show_song(d, t);
                }
            }
        }
        let mut on = d.film_ui.graph.open;
        if ui.add(egui::Button::new("Graph").selected(on)).hint("The selected clip's keyframes as curves over time: drag points and bend the way between them").clicked() {
            on = !on;
            d.film_ui.graph.open = on;
        }
        ui.separator();
        let mut all = d.project.video.film.ripple_all;
        if ui.checkbox(&mut all, "Ripple all tracks").hint("Ripple edits and inserts move the later clips of every unlocked track, so they stay in line").changed() {
            d.film_do(&[Op::SetFilm { bg: None, ripple_all: Some(all) }]);
        }
        let film = &d.project.video.film;
        if film.tracks.iter().any(|t| t.solo) && ui.button(RichText::new("Solo is on").color(pal::warn())).hint("Only solo tracks show, in renders too. Click to end it").clicked() {
            let ops: Vec<Op> = film.tracks.iter().filter(|t| t.solo).map(|t| set_track(t.id, |s| s.solo = Some(false))).collect();
            d.film_do(&ops);
        }
    });
}

fn add_menu(d: &mut DawState, ui: &mut Ui, at: f64) {
    if ui.button("Footage…").hint("Videos or pictures at the playhead (or drag them here from the browser)").clicked() {
        ui.close();
        crate::ui::dialog::FileDialog::new().add_filter("Video or picture", &crate::video::picture_ext()).files_then(move |app, f| add_files(&mut app.daw, &f, None, at, false));
    }
    if ui.button("Text").hint("A title or caption").clicked() {
        add_op(d, serde_json::json!({ "op": "add", "text": "Text", "start": at, "len": 8.0 }));
        ui.close();
    }
    if ui.button("Subtitles…").hint("A .srt or .vtt file as text clips on a track of their own, from the playhead").clicked() {
        ui.close();
        crate::ui::dialog::FileDialog::new().add_filter("Subtitles", &["srt", "vtt"]).file_then(move |app, f| {
            app.daw.status = Some(match app.daw.add_captions(&f, at) {
                Ok(v) => format!("Added {} subtitles", v.len()),
                Err(e) => format!("{e:#}"),
            });
        });
    }
    if ui.button("Colour").hint("A plain colour: a background, or with blending, a tint").clicked() {
        add_op(d, serde_json::json!({ "op": "add", "color": [40, 40, 60], "start": at, "len": 8.0 }));
        ui.close();
    }
    if ui.button("Adjustment layer").hint("No picture of its own: its effects, masks and blending work on everything under it").clicked() {
        add_op(d, serde_json::json!({ "op": "add", "adjust": true, "start": at, "len": 8.0 }));
        ui.close();
    }
    let inside = d.project.video.film.inside;
    let film = &d.project.video.film;
    let comps: Vec<(u64, String)> = film.comps.iter().filter(|c| inside.is_none_or(|i| c.id != i && !film.holds_comp(c.id, i))).map(|c| (c.id, c.name.clone())).collect();
    if !comps.is_empty() {
        ui.menu_button("Group again", |ui| {
            for (id, name) in comps {
                if ui.button(name).clicked() {
                    add_op(d, serde_json::json!({ "op": "add", "comp": id, "start": at }));
                    ui.close();
                }
            }
        })
        .response
        .hint("Another clip that shows a group you made; changing the group changes both");
    }
    ui.menu_button("3D scene", |ui| {
        if let Some(name) = super::space::menu(ui) {
            add_op(d, serde_json::json!({ "op": "add", "space": name, "start": at }));
        }
    })
    .response
    .hint("A 3D world with its own objects, lights and cameras, moving with the song's notes");
    ui.separator();
    ui.menu_button("Notes of a track", |ui| {
        let v = d.picture_tracks();
        if v.is_empty() {
            ui.label("No track of the song has video yet: load a video into a sampler");
        }
        for (id, name) in v {
            if ui.button(name).clicked() {
                add_op(d, serde_json::json!({ "op": "add", "notes": id, "start": 0.0 }));
                ui.close();
            }
        }
    })
    .response
    .hint("One track's note-driven video as a layer of its own, playing its notes live: move, animate and put effects on it");
    let has_song = d.project.video.film.clips().any(|c| c.kind == FilmKind::Song);
    if ui.add_enabled(!has_song, egui::Button::new("Song picture")).hint("The song's own video (its scenes and note-driven cells), live, as a clip: put footage under or over it").clicked() {
        add_op(d, serde_json::json!({ "op": "add", "song": true, "start": 0.0 }));
        ui.close();
    }
    ui.separator();
    if ui.button("Track").clicked() {
        d.film_do(&[Op::AddTrack { name: None, index: None }]);
        ui.close();
    }
}

/// The timeline's places on screen.
#[derive(Clone)]
struct View {
    lanes: Rect,
    x0: f32,
    beat0: f64,
    px: f32,
    rows: usize,
    /// Of a track without its keyframe rows.
    row_h: f32,
    /// Top and height (its keyframe rows too) of each film track.
    at: Vec<(f32, f32)>,
    /// The tracks these rows were made for.
    ids: Vec<u64>,
}

impl View {
    /// Are the tracks others by now? Then no row fits: `lay_out` again.
    fn is_old(&self, d: &DawState) -> bool {
        !self.ids.iter().copied().eq(d.project.video.film.tracks.iter().map(|t| t.id))
    }
    fn x(&self, b: f64) -> f32 {
        self.x0 + ((b - self.beat0) * self.px as f64) as f32
    }
    fn beat(&self, x: f32) -> f64 {
        self.beat0 + ((x - self.x0) / self.px) as f64
    }
    /// Film track at a height (the top row is the last track).
    fn track(&self, y: f32) -> Option<usize> {
        self.at.iter().position(|(top, h)| y >= *top && y < top + h)
    }
    fn row(&self, track: usize) -> f32 {
        self.at[track].0
    }
    fn rect(&self, track: usize, c: &FilmClip, end: f64) -> Rect {
        let y = self.row(track);
        Rect::from_min_max(pos2(self.x(c.start), y + 2.0), pos2(self.x(end), y + self.row_h - 2.0))
    }
}

/// The clip whose keyframes an unfolded track shows: the selected one, the one at the
/// playhead, or the first.
fn open_clip<'a>(d: &'a DawState, t: &'a crate::video::film::FilmTrack) -> Option<&'a FilmClip> {
    let at = d.position_beats();
    let sel = d.film_ui.sel.iter().rev().find_map(|id| t.clips.iter().find(|c| c.id == *id));
    sel.or_else(|| t.clips.iter().find(|c| c.start <= at && (at < c.end() || c.until_end))).or(t.clips.first())
}

pub fn key_lanes(c: &FilmClip) -> Vec<KeyLane> {
    let mut v: Vec<KeyLane> = c.keys.iter().map(|(p, k)| KeyLane { of: KeyOf::Clip(*p), label: p.label().into(), keys: k.iter().map(|k| (c.start + k.at, Some(k.ease))).collect() }).collect();
    for f in &c.fx {
        let names = f.kind.params();
        v.extend(f.keys.iter().filter_map(|(i, k)| Some(KeyLane { of: KeyOf::Fx(f.id, *i), label: format!("{}: {}", f.kind.name(), names.get(*i as usize)?.name), keys: k.iter().map(|k| (c.start + k.at, Some(k.ease))).collect() })));
    }
    v.extend(c.masks.iter().enumerate().filter(|(_, m)| !m.keys.is_empty()).map(|(i, m)| KeyLane { of: KeyOf::Mask(i), label: format!("{} (shape)", m.name), keys: m.keys.iter().map(|k| (c.start + k.at, Some(k.ease))).collect() }));
    if let Some(s) = c.space() {
        let on = c.start - s.from;
        v.extend(super::space::lanes(s).into_iter().map(|(of, label, keys)| KeyLane { of: KeyOf::Scene(of), label, keys: keys.into_iter().map(|(b, e)| (b + on, e)).collect() }));
    }
    v
}

/// The keyframes of one number (None: it isn't one).
pub fn raw_keys(c: &FilmClip, of: KeyOf) -> Option<Cow<'_, [Key]>> {
    match of {
        KeyOf::Clip(p) => c.keys.get(&p).map(|v| v.as_slice().into()),
        KeyOf::Fx(id, i) => c.fx.iter().find(|f| f.id == id)?.keys.get(&i).map(|v| v.as_slice().into()),
        // (their beats are the scene's, or their shot's)
        KeyOf::Scene(k) => {
            let s = c.space()?;
            let (m, p, on) = match k {
                SceneKey::Node(id, p) => (&s.node(id)?.place, p, 0.0),
                SceneKey::Shot(i, p) => s.shots.get(i).map(|x| (&x.place, p, x.at))?,
                SceneKey::Side(id, i, p) => (&s.node(id)?.sides.get(i)?.place, p, 0.0),
                SceneKey::Shots | SceneKey::WorldNum(_) => return Some(super::space::number_keys(s, k)?.into_iter().map(|k| Key { at: k.at - s.from, ..k }).collect()),
                SceneKey::World => return None,
            };
            Some(m.keys.get(&p)?.iter().map(|k| Key { at: k.at + on - s.from, ..*k }).collect())
        }
        KeyOf::Mask(_) => None,
    }
}

/// The object, its side or the shot, and what of it, a row of a 3D scene is.
fn scene_part(c: &FilmClip, k: SceneKey) -> Option<(Option<u64>, Option<String>, Option<usize>, P3)> {
    match k {
        SceneKey::Node(id, p) => Some((Some(id), None, None, p)),
        SceneKey::Side(id, i, p) => Some((Some(id), Some(c.space()?.node(id)?.sides.get(i)?.side.clone()), None, p)),
        SceneKey::Shot(i, p) => Some((None, None, Some(i), p)),
        SceneKey::Shots | SceneKey::World | SceneKey::WorldNum(_) => None,
    }
}

fn param_name(c: &FilmClip, id: u64, i: u16) -> String {
    c.fx.iter().find(|f| f.id == id).and_then(|f| f.kind.params().get(i as usize)).map(|p| p.name.to_string()).unwrap_or_default()
}

/// Set a keyframe of a number (`raw_keys`) at a beat of the song.
pub fn set_key_op(c: &FilmClip, of: KeyOf, at: f64, value: Option<f32>, ease: Option<Ease>) -> Op {
    match of {
        KeyOf::Fx(fx, i) => Op::SetFxKey { clip: c.id, fx, param: param_name(c, fx, i), at, value, ease },
        KeyOf::Clip(prop) => Op::SetKey { clip: c.id, prop, at, value, ease },
        KeyOf::Scene(k) => match scene_part(c, k) {
            Some((node, side, shot, prop)) => Op::SetSceneKey { clip: c.id, node, side, shot, prop, at, value, ease },
            None => scene_op(c, |s, on| super::space::set_number(s, k, None, at - on, value, ease)),
        },
        KeyOf::Mask(_) => Op::Set { clip: c.id, set: Patch::default() },
    }
}

/// A change of a scene's shots and worlds, as an edit. (`f` gets where the scene's time begins.)
fn scene_op(c: &FilmClip, f: impl FnOnce(&mut crate::video::space::Space, f64)) -> Op {
    let Some(mut s) = c.space().cloned() else { return Op::Set { clip: c.id, set: Patch::default() } };
    let on = c.start - s.from;
    f(&mut s, on);
    Op::SetSpace { clip: c.id, set: serde_json::json!({ "worlds": s.worlds, "world": s.world, "shots": s.shots }) }
}

/// Move a keyframe and give it a value, as edits.
pub fn move_key_ops(c: &FilmClip, of: KeyOf, from: f64, to: f64, v: f32, ease: Ease) -> Vec<Op> {
    match of {
        // (these are lists of their own, changed in one go)
        KeyOf::Scene(k @ (SceneKey::Shots | SceneKey::WorldNum(_))) => vec![scene_op(c, |s, on| super::space::set_number(s, k, Some(from - on), to - on, Some(v), None))],
        _ => std::iter::once(set_key_op(c, of, to, Some(v), Some(ease))).chain(drop_key_op(c, of, from)).collect(),
    }
}

pub fn drop_key_op(c: &FilmClip, of: KeyOf, at: f64) -> Option<Op> {
    Some(match of {
        KeyOf::Fx(fx, i) => Op::RemoveFxKey { clip: c.id, fx, param: param_name(c, fx, i), at: Some(at) },
        KeyOf::Clip(prop) => Op::RemoveKey { clip: c.id, prop, at: Some(at) },
        KeyOf::Mask(mask) => Op::MoveMaskKey { clip: c.id, mask, at, to: None, ease: None },
        KeyOf::Scene(k) => {
            let (node, side, shot, prop) = scene_part(c, k)?;
            Op::RemoveSceneKey { clip: c.id, node, side, shot, prop, at: Some(at) }
        }
    })
}

/// Where a clip ends on the timeline ("until the end": where the project or the next one does).
fn shown_end(film: &Film, t: usize, i: usize, song_end: f64) -> f64 {
    let v = &film.tracks[t].clips;
    let c = &v[i];
    if !c.until_end {
        return c.end();
    }
    v.get(i + 1).map(|n| n.start).unwrap_or(song_end.max(c.start + 4.0))
}

pub fn timeline(d: &mut DawState, ui: &mut Ui) {
    if super::phone::on() {
        egui::ScrollArea::horizontal().id_salt("film_tools").show(ui, |ui| ui.horizontal(|ui| toolbar(d, ui)));
    } else {
        toolbar(d, ui);
    }
    super::filmlayers::crumbs(d, ui);
    ui.add_space(4.0);
    let mut full = ui.available_rect_before_wrap();
    if full.width() < head_w() + 40.0 || full.height() < RULER_H + SONG_H + FOOT_H {
        return;
    }
    full.max.y -= FOOT_H;
    let resp = ui.allocate_rect(full, Sense::click_and_drag());
    let painter = ui.painter_at(full);
    let lanes = Rect::from_min_max(pos2(full.left() + head_w(), full.top()), full.max);
    let rows_area = Rect::from_min_max(pos2(full.left(), full.top() + RULER_H + SONG_H), full.max);
    zooms(d, ui, Rect::from_min_max(full.left_bottom(), pos2(full.right(), full.bottom() + FOOT_H)), lanes, rows_area);
    wheel_zoom(d, ui, lanes, rows_area);
    let tall = lay_out(d, lanes, rows_area).0.at.iter().map(|a| a.1).sum();
    navigate(d, ui, lanes, rows_area, tall);
    let (mut v, mut keys) = lay_out(d, lanes, rows_area);
    let_go(d);
    if super::phone::on() {
        // (as in the arrangement: a clip moves once it was tapped)
        super::touch::canvas(rows_area.intersect(lanes));
        super::touch::list(Rect::from_min_max(rows_area.min, pos2(lanes.left(), rows_area.bottom())));
        let end = d.project.song_end();
        let film = &d.project.video.film;
        for (t, tr) in film.tracks.iter().enumerate() {
            for (i, c) in tr.clips.iter().enumerate().filter(|(_, c)| d.film_ui.sel.contains(&c.id)) {
                super::touch::block(v.rect(t, c, shown_end(film, t, i, end)));
            }
        }
    }

    // what a drag would do
    pointer(d, ui, &resp, &v);
    let pointer = ui.input(|i| i.pointer.latest_pos());
    let ops = d.film_ui.drag.clone().zip(pointer).map(|(g, p)| drag_ops(d, ui, &v, &g, p)).unwrap_or_default();
    let tried = if ops.is_empty() { None } else { d.film_try(&ops).ok() };
    if ui.input(|i| i.pointer.any_released()) {
        if d.film_ui.drag.take().is_some() && !ops.is_empty() {
            d.film_do(&ops);
        }
    }
    // (a menu or a drop may have made or removed tracks)
    if v.is_old(d) {
        (v, keys) = lay_out(d, lanes, rows_area);
    }
    let n = v.rows;
    let film = tried.unwrap_or_else(|| d.project.video.film.clone());
    let song_end = d.project.song_end();

    // lanes
    painter.rect_filled(full, 0.0, pal::bg_deep());
    let tempo = d.project.tempo();
    let first = d.view_beat;
    let last = v.beat(lanes.right());
    let lp = ui.painter_at(lanes);
    for t in 0..n {
        let r = Rect::from_min_size(pos2(lanes.left(), v.row(t)), vec2(lanes.width(), v.at[t].1));
        ui.painter_at(rows_area.intersect(lanes)).rect_filled(r, 0.0, if t % 2 == 0 { pal::lane_a() } else { pal::lane_b() });
    }
    let bars: Vec<(i64, f64)> = tempo.bar_lines(first, last).collect();
    let bar_px = bars.windows(2).map(|w| v.x(w[1].1) - v.x(w[0].1)).next().unwrap_or(60.0);
    let step = arrange::every(bar_px, 46.0);
    lp.rect_filled(Rect::from_min_size(lanes.min, vec2(lanes.width(), RULER_H)), 0.0, pal::ruler());
    for (i, b) in &bars {
        let major = i % step == 0;
        if major || bar_px > 12.0 {
            lp.vline(v.x(*b), (if major { lanes.top() } else { lanes.top() + RULER_H })..=lanes.bottom(), Stroke::new(lw(1.0), pal::bar_line()));
        }
        if major {
            lp.text(pos2(v.x(*b) + 3.0, lanes.top() + 3.0), Align2::LEFT_TOP, format!("{}", i + 1), fmono(9.0), pal::ruler_text());
        }
    }
    song_strip(d, &lp, &v);
    for m in d.project.markers.iter().filter(|m| m.beat >= first && m.beat <= last) {
        let x = v.x(m.beat);
        lp.vline(x, lanes.y_range(), Stroke::new(lw(1.0), pal::target()));
        lp.text(pos2(x + 3.0, lanes.top() + 11.0), Align2::LEFT_TOP, &m.name, fid(9.0), pal::target());
    }

    // clips
    let cp = ui.painter_at(rows_area.intersect(lanes));
    for (ti, t) in film.tracks.iter().enumerate() {
        for i in 0..t.clips.len() {
            let r = v.rect(ti, &t.clips[i], shown_end(&film, ti, i, song_end));
            if r.right() >= lanes.left() && r.left() <= lanes.right() && r.bottom() >= rows_area.top() && r.top() <= rows_area.bottom() {
                clip(d, ui, &cp, &v, &t.clips[i], r, film.shows(t));
            }
        }
        if t.locked {
            let r = Rect::from_min_size(pos2(lanes.left(), v.row(ti)), vec2(lanes.width(), v.at[ti].1));
            cp.rect_filled(r, 0.0, pal::bg_deep().gamma_multiply(0.45));
        }
    }
    if n == 0 {
        cp.text(rows_area.center(), Align2::CENTER_CENTER, if super::phone::on() { "+ Add above: a video or picture" } else { "Drag videos or pictures here from the browser, or use + Add above" }, fid(13.0), pal::text_dim());
    }
    if let (Some(Drag { kind: DragKind::Box, pos, .. }), Some(p)) = (&d.film_ui.drag, pointer) {
        cp.rect(Rect::from_two_pos(*pos, p), 0.0, pal::sel().gamma_multiply(0.3), Stroke::new(lw(1.0), pal::accent()), StrokeKind::Inside);
    }
    if d.project.loop_on {
        lp.rect_filled(Rect::from_x_y_ranges(v.x(d.project.loop_start)..=v.x(d.project.loop_end), lanes.top()..=lanes.top() + 4.0), 0.0, pal::accent());
    }
    key_rows(d, ui, &v, &keys, rows_area);
    backdrop::playhead(&lp, v.x(d.position_beats()), lanes.y_range(), Stroke::new(lw(1.5), pal::playhead()));
    lp.add(egui::Shape::convex_polygon(vec![pos2(v.x(d.position_beats()) - 5.0, lanes.top()), pos2(v.x(d.position_beats()) + 5.0, lanes.top()), pos2(v.x(d.position_beats()), lanes.top() + 8.0)], pal::playhead(), Stroke::NONE));
    drop_media(d, ui, &resp, &v, &cp);
    if v.is_old(d) {
        (v, keys) = lay_out(d, lanes, rows_area);
        ui.ctx().request_repaint();
    }
    heads(d, ui, &v, &keys, rows_area);
    thumb_work(d, ui);
}

/// Where the tracks are now, and the keyframe rows of the unfolded ones.
fn lay_out(d: &DawState, lanes: Rect, rows: Rect) -> (View, Vec<Option<(FilmClip, Vec<KeyLane>)>>) {
    let tracks = &d.project.video.film.tracks;
    let row_h = d.film_ui.row_h;
    let mut keys = Vec::with_capacity(tracks.len());
    let mut at = vec![(0.0, 0.0); tracks.len()];
    for t in tracks {
        let c = d.film_ui.open.contains(&t.id).then(|| open_clip(d, t)).flatten();
        keys.push(c.map(|c| (c.clone(), key_lanes(c))));
    }
    let mut y = rows.top() - d.film_ui.scroll;
    for (i, t) in tracks.iter().enumerate().rev() {
        let h = row_h + if d.film_ui.open.contains(&t.id) { keys[i].as_ref().map_or(1, |k| k.1.len().max(1)) as f32 * KEY_H } else { 0.0 };
        at[i] = (y, h);
        y += h;
    }
    (View { lanes, x0: lanes.left(), beat0: d.view_beat, px: d.px_per_beat, rows: tracks.len(), row_h, at, ids: tracks.iter().map(|t| t.id).collect() }, keys)
}

/// Clips that are gone or on a locked track can't stay selected.
fn let_go(d: &mut DawState) {
    let film = &d.project.video.film;
    d.film_ui.sel.retain(|id| film.find(*id).is_some_and(|(t, _)| !film.tracks[t].locked));
}

/// Make the tracks `k` times as tall; what is `y` under the top of the tracks stays there.
fn zoom_rows(u: &mut FilmUi, k: f32, y: f32) {
    let was = u.row_h;
    u.row_h = (was * k).clamp(*ROW_RANGE.start(), *ROW_RANGE.end());
    u.scroll = (u.scroll + y) * (u.row_h / was) - y;
}

/// Ctrl+wheel over the names, or Alt+wheel anywhere: taller or thinner tracks.
fn wheel_zoom(d: &mut DawState, ui: &Ui, lanes: Rect, rows: Rect) {
    let Some(p) = ui.input(|i| i.pointer.hover_pos()).filter(|p| rows.union(lanes).contains(*p)) else { return };
    let (zoom, scroll, alt) = ui.input(|i| (i.zoom_delta(), i.smooth_scroll_delta().y, i.modifiers.alt));
    let k = if zoom != 1.0 && p.x < lanes.left() { zoom } else if alt { (scroll * 0.005).exp() } else { 1.0 };
    if k != 1.0 {
        zoom_rows(&mut d.film_ui, k, (p.y - rows.top()).max(0.0));
    }
}

/// The line under the tracks: how tall they are (under the names), and how much time shows.
fn zooms(d: &mut DawState, ui: &mut Ui, r: Rect, lanes: Rect, rows: Rect) {
    ui.painter().rect_filled(r, 0.0, pal::bg());
    let line = |ui: &mut Ui, id: &str, at: Rect, width: f32, body: &mut dyn FnMut(&mut Ui)| {
        ui.scope_builder(egui::UiBuilder::new().id_salt(id).max_rect(at).layout(egui::Layout::left_to_right(egui::Align::Center)), |ui| {
            ui.spacing_mut().slider_width = width;
            ui.spacing_mut().item_spacing.x = 5.0;
            body(ui);
        });
    };
    let mark = |ui: &mut Ui, i: Icon| {
        let (r, _) = ui.allocate_exact_size(vec2(16.0, 16.0), Sense::hover());
        i.paint(ui.painter(), r, 13.0, pal::text_dim());
    };
    let (head, time) = (Rect::from_min_max(r.min + vec2(6.0, 2.0), pos2(lanes.left() - 4.0, r.bottom())), Rect::from_min_max(pos2(lanes.left() + 6.0, r.top() + 2.0), r.max));
    line(ui, "film_rows", head, 90.0, &mut |ui| {
        mark(ui, Icon::RowsThin);
        let mut h = d.film_ui.row_h;
        let s = ui.add(egui::Slider::new(&mut h, ROW_RANGE).logarithmic(true).show_value(false)).hint("How tall the tracks are (also Alt+wheel, or Ctrl+wheel over their names). Double-click: as at first");
        if s.double_clicked() {
            h = ROW_H;
        }
        if h != d.film_ui.row_h {
            let k = h / d.film_ui.row_h;
            zoom_rows(&mut d.film_ui, k, 0.0);
        }
        mark(ui, Icon::RowsTall);
    });
    line(ui, "film_time", time, 160.0, &mut |ui| {
        mark(ui, Icon::ZoomOut);
        let mut px = d.px_per_beat;
        if ui.add(egui::Slider::new(&mut px, PX_RANGE).logarithmic(true).show_value(false)).hint("How much time shows (also Ctrl+wheel). The playhead stays in its place").changed() {
            // round the playhead, or the middle when it is out of view
            let x = ((d.position_beats() - d.view_beat) * d.px_per_beat as f64) as f32;
            let x = if (0.0..=rows.right() - lanes.left()).contains(&x) { x } else { lanes.width() / 2.0 };
            let k = px / d.px_per_beat;
            arrange::zoom_time_at(&mut d.view_beat, &mut d.px_per_beat, k, x, *PX_RANGE.start(), *PX_RANGE.end());
        }
        mark(ui, Icon::ZoomIn);
    });
}

/// Wheel: up / down over the tracks, Shift or sideways through time, Ctrl zooms (over the names
/// and with Alt: see `wheel_zoom`). Follows the playhead while playing.
fn navigate(d: &mut DawState, ui: &Ui, lanes: Rect, rows: Rect, tall: f32) {
    let hover = ui.input(|i| i.pointer.hover_pos()).filter(|p| rows.union(lanes).contains(*p));
    let max = (tall - rows.height() + 12.0).max(0.0);
    if let Some(p) = hover {
        let (zoom, scroll) = ui.input(|i| (i.zoom_delta(), if i.modifiers.alt { egui::Vec2::ZERO } else { i.smooth_scroll_delta() }));
        if zoom != 1.0 && p.x >= lanes.left() {
            arrange::zoom_time_at(&mut d.view_beat, &mut d.px_per_beat, zoom, p.x - lanes.left(), *PX_RANGE.start(), *PX_RANGE.end());
        }
        d.view_beat = (d.view_beat - (scroll.x / d.px_per_beat) as f64).max(0.0);
        if max > 0.0 {
            d.film_ui.scroll -= scroll.y;
        } else {
            d.view_beat = (d.view_beat - (scroll.y / d.px_per_beat) as f64).max(0.0);
        }
    }
    d.film_ui.scroll = d.film_ui.scroll.clamp(0.0, max);
    if d.follow && d.engine.shared.is_playing() && d.film_ui.drag.is_none() {
        let shown = (lanes.width() / d.px_per_beat) as f64;
        let at = d.position_beats();
        if at < d.view_beat || at > d.view_beat + shown * 0.95 {
            d.view_beat = (at - shown * 0.05).max(0.0);
        }
    }
}

/// The song's tracks in a strip: every clip, with its notes when there is room for them.
fn song_strip(d: &DawState, p: &egui::Painter, v: &View) {
    let area = Rect::from_min_size(pos2(v.lanes.left(), v.lanes.top() + RULER_H), vec2(v.lanes.width(), SONG_H));
    p.rect_filled(area, 0.0, pal::bg());
    let tracks: Vec<_> = d.project.tracks.iter().filter(|t| !t.clips.is_empty()).collect();
    let h = (SONG_H - 4.0) / tracks.len().max(1) as f32;
    for (i, t) in tracks.iter().enumerate() {
        let y = area.top() + 2.0 + i as f32 * h;
        for c in t.clips.iter().filter(|c| v.x(c.end()) >= area.left() && v.x(c.start) <= area.right()) {
            let r = Rect::from_min_max(pos2(v.x(c.start), y), pos2(v.x(c.end()), y + (h - 0.5).max(1.0)));
            let col = track_color(t.color).gamma_multiply(if c.muted { 0.3 } else { 1.0 });
            p.rect_filled(r, 0.0, col.gamma_multiply(0.35));
            if d.px_per_beat > 6.0 {
                for n in c.played_notes().iter() {
                    p.vline(v.x(c.start + n.start), r.y_range(), Stroke::new(lw(1.0), col));
                }
            }
        }
    }
}

fn kind_color(d: &DawState, c: &FilmClip) -> Color32 {
    if let Some(t) = c.notes_track().and_then(|t| d.project.track(t)) {
        return track_color(t.color);
    }
    match c.path() {
        None => track_color(6),
        Some(p) if source_text(p).is_some() => track_color(3),
        Some(p) => match crate::video::source_color(p) {
            Some(x) => Color32::from_rgb(x[0], x[1], x[2]),
            None if crate::video::is_image(p) => track_color(9),
            None => track_color(0),
        },
    }
}

fn clip(d: &mut DawState, ui: &Ui, p: &egui::Painter, v: &View, c: &FilmClip, r: Rect, visible: bool) {
    let look = current().clip(kind_color(d, c), !(c.enabled && visible));
    let sel = d.film_ui.sel.contains(&c.id);
    p.rect_filled(r, cr(3.0), look.body);
    let inner = p.with_clip_rect(p.clip_rect().intersect(r));
    if let Some(t) = c.notes_track().and_then(|t| d.project.track(t)) {
        notes_in(t, &inner, v, r, look.ink);
    }
    // its first frame
    let mut x = r.left() + 5.0;
    if let Some(path) = c.path().filter(|p| !crate::video::is_generated(p)) {
        let secs = if crate::video::is_image(path) { 0 } else { c.src_first(&d.project.tempo()).max(0.0) as u32 };
        let key = (path.to_path_buf(), secs);
        let w = (r.height() - 4.0) * 16.0 / 9.0;
        if r.width() > w * 1.5 {
            match d.film_ui.thumbs.get(&key) {
                Some(Some(t)) => {
                    inner.image(t.id(), Rect::from_min_size(r.min + vec2(2.0, 2.0), vec2(w, r.height() - 4.0)), Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0)), Color32::WHITE);
                }
                Some(None) => {}
                None => want_thumb(d, ui, key),
            }
            x += w;
        }
    }
    let mut name = c.name.clone();
    if (c.speed - 1.0).abs() > 1e-6 || c.reverse {
        name += &format!("  {}{:.0}%", if c.reverse { "-" } else { "" }, c.speed * 100.0);
    }
    // (thin: the name alone, in the middle)
    let thin = r.height() < 30.0;
    let (at, anchor) = if thin { (pos2(x, r.center().y), Align2::LEFT_CENTER) } else { (pos2(x, r.top() + 3.0), Align2::LEFT_TOP) };
    inner.text(at, anchor, name, fid(if r.height() < 18.0 { 9.5 } else { 11.0 }), super::color::polarity_text(look.body));
    let mut tags = Vec::new();
    if c.sound.is_some() {
        tags.push("sound".to_string());
    }
    if c.blend > 0 {
        tags.push(BlendMode::LABELS[(c.blend as usize).min(BlendMode::LABELS.len() - 1)].to_lowercase());
    }
    if !c.fx.is_empty() {
        tags.push(format!("{} fx", c.fx.len()));
    }
    if c.until_end {
        tags.push("until the end".into());
    }
    if !thin {
        inner.text(pos2(x, r.bottom() - 4.0), Align2::LEFT_BOTTOM, tags.join(" · "), fid(9.0), super::color::polarity_text(look.body).gamma_multiply(0.65));
    }
    for (len, from, to) in [(c.fade_in, r.left(), 1.0f32), (c.fade_out, r.right(), -1.0)] {
        if len > 0.0 {
            let w = (len as f32 * v.px).min(r.width()) * to;
            inner.add(egui::Shape::convex_polygon(vec![pos2(from, r.top()), pos2(from + w, r.top()), pos2(from, r.bottom())], pal::fade_shade(), Stroke::NONE));
            inner.line_segment([pos2(from, r.bottom()), pos2(from + w, r.top())], Stroke::new(lw(1.0), pal::fade_line()));
        }
    }
    for at in key_beats(c) {
        let m = pos2(v.x(at), r.bottom() - 6.0);
        let k = if sel { 4.5 } else { 3.0 };
        let shape = vec![m - vec2(0.0, k), m + vec2(k, 0.0), m + vec2(0.0, k), m - vec2(k, 0.0)];
        inner.add(egui::Shape::convex_polygon(shape, if sel { pal::accent() } else { look.ink }, Stroke::new(lw(1.0), look.body)));
    }
    p.rect_stroke(r, cr(3.0), if sel { Stroke::new(lw(2.0), pal::clip_selected()) } else { Stroke::new(lw(1.0), look.border) }, StrokeKind::Inside);
}

/// Beats (of the song) with keyframes, each once.
fn key_beats(c: &FilmClip) -> Vec<f64> {
    let fx = c.fx.iter().flat_map(|f| f.keys.values()).flatten();
    let mut v: Vec<f64> = c.keys.values().flatten().chain(fx).map(|k| k.at).chain(c.masks.iter().flat_map(|m| m.keys.iter().map(|k| k.at))).chain(c.fx.iter().flat_map(|f| &f.marks).filter(|m| m.keys.len() > 1).flat_map(|m| m.keys.iter().map(|k| k.at))).map(|at| c.start + at).collect();
    v.sort_by(f64::total_cmp);
    v.dedup_by(|b, a| (*b - *a).abs() <= KEY_EPS);
    v
}

/// A track's clips and notes, where they are in the song.
fn notes_in(t: &crate::daw::project::Track, p: &egui::Painter, v: &View, r: Rect, ink: Color32) {
    let shown = p.clip_rect();
    let area = Rect::from_min_max(pos2(r.left(), r.top() + if r.height() < 30.0 { 3.0 } else { 16.0 }), pos2(r.right(), r.bottom() - 3.0));
    for c in t.clips.iter().filter(|c| !c.muted && v.x(c.end()) >= shown.left() && v.x(c.start) <= shown.right()) {
        let b = Rect::from_x_y_ranges(v.x(c.start)..=v.x(c.end()), area.y_range());
        p.rect_filled(b, 0.0, ink.gamma_multiply(0.12));
        let notes = c.played_notes();
        let (lo, hi) = notes.iter().fold((127, 0), |(a, b), n| (a.min(n.key), b.max(n.key)));
        let row = area.height() / (hi.saturating_sub(lo) as f32 + 1.0).max(5.0);
        for n in notes.iter().filter(|n| !n.slide) {
            let y = area.bottom() - (n.key - lo) as f32 * row;
            let x = v.x(c.start + n.start);
            let end = v.x(c.start + (n.start + n.len).min(c.len)).max(x + 1.0);
            p.rect_filled(Rect::from_min_max(pos2(x, y - row.max(2.0)), pos2((end - 0.5).max(x + 1.0), y)), 0.0, ink.gamma_multiply(0.7));
        }
    }
}

/// The clip under a point, and which part of it. Those of locked tracks are out of reach.
fn hit(d: &DawState, v: &View, p: egui::Pos2) -> Option<(u64, usize, DragKind)> {
    let film = &d.project.video.film;
    let t = v.track(p.y)?;
    if p.y < v.lanes.top() + RULER_H + SONG_H {
        return None;
    }
    let song_end = d.project.song_end();
    let clips = &film.tracks[t].clips;
    if p.y > v.row(t) + v.row_h || film.tracks[t].locked {
        return None;
    }
    // inside a clip first, then just outside an edge
    let i = (0..clips.len()).find(|&i| v.rect(t, &clips[i], shown_end(film, t, i, song_end)).contains(p)).or_else(|| (0..clips.len()).find(|&i| v.rect(t, &clips[i], shown_end(film, t, i, song_end)).expand2(vec2(3.0, 0.0)).contains(p)))?;
    let r = v.rect(t, &clips[i], shown_end(film, t, i, song_end));
    let edge = EDGE.min(r.width() / 4.0);
    let near = |x: f32| (p.x - x).abs() <= edge;
    let c = &clips[i];
    let top = p.y < r.top() + (r.height() * 0.3).min(9.0);
    let key = key_beats(c).into_iter().find(|b| (v.x(*b) - p.x).abs() <= 5.0).filter(|_| d.film_ui.sel.contains(&c.id) && p.y > r.bottom() - (r.height() * 0.5).min(12.0));
    let kind = if let Some(k) = key {
        DragKind::Key(k)
    } else if top && r.width() > 40.0 && near(r.left() + c.fade_in as f32 * v.px + edge) {
        DragKind::Fade(Edge::Start)
    } else if top && r.width() > 40.0 && near(r.right() - c.fade_out as f32 * v.px - edge) {
        DragKind::Fade(Edge::End)
    } else if near(r.left()) {
        DragKind::Trim(Edge::Start)
    } else if near(r.right()) {
        DragKind::Trim(Edge::End)
    } else {
        DragKind::Move
    };
    Some((c.id, t, kind))
}

fn pointer(d: &mut DawState, ui: &mut Ui, resp: &egui::Response, v: &View) {
    let tool = d.film_ui.tool;
    let ruler = |p: egui::Pos2| p.x >= v.lanes.left() && p.y < v.lanes.top() + RULER_H + SONG_H;
    // what the tool makes of the part under the pointer
    let kind_of = |k: DragKind| match (tool, k) {
        (_, DragKind::Key(_)) => k,
        (Tool::Slip, _) => DragKind::Slip,
        (Tool::Slide, _) => DragKind::Slide,
        (Tool::Roll, DragKind::Trim(_)) => DragKind::Roll,
        (Tool::Ripple | Tool::Roll, DragKind::Fade(_)) => DragKind::Move,
        (_, k) => k,
    };
    if let Some(p) = resp.hover_pos() {
        if let Some((_, _, k)) = hit(d, v, p) {
            ui.ctx().set_cursor_icon(match (tool, kind_of(k)) {
                (Tool::Cut, _) => CursorIcon::Crosshair,
                (_, DragKind::Trim(_) | DragKind::Roll) => CursorIcon::ResizeHorizontal,
                (_, DragKind::Fade(_) | DragKind::Key(_)) => CursorIcon::PointingHand,
                (_, DragKind::Slip | DragKind::Slide) => CursorIcon::ResizeColumn,
                _ => CursorIcon::Default,
            });
        }
    }
    let mods = ui.input(|i| i.modifiers);
    if resp.drag_started_by(egui::PointerButton::Primary) {
        if let Some(p) = ui.input(|i| i.pointer.press_origin()).filter(|p| p.x >= v.lanes.left()) {
            let beat = v.beat(p.x);
            let row = v.track(p.y).unwrap_or(0);
            let new = |kind, clip, was| Some(Drag { kind, clip, beat, row, pos: p, was });
            d.film_ui.drag = if ruler(p) {
                new(DragKind::Seek, 0, vec![])
            } else {
                match hit(d, v, p) {
                    _ if tool == Tool::Cut => None,
                    Some((id, _, k)) => {
                        if !d.film_ui.sel.contains(&id) {
                            if !(mods.shift || mods.command) {
                                d.film_ui.sel.clear();
                            }
                            d.film_ui.sel.push(id);
                        }
                        // rolling from the right-hand clip's start is the same cut
                        let k = kind_of(k);
                        let film = &d.project.video.film;
                        let left = film.find(id).and_then(|(t, i)| Some(film.tracks[t].clips.get(i.checked_sub(1)?)?.id));
                        let near_start = film.clip(id).is_some_and(|c| (v.x(c.start) - p.x).abs() <= EDGE);
                        new(k, if k == DragKind::Roll && near_start { left.unwrap_or(id) } else { id }, vec![])
                    }
                    None => {
                        let was = if mods.shift || mods.command { d.film_ui.sel.clone() } else { vec![] };
                        new(DragKind::Box, 0, was)
                    }
                }
            };
        }
    }
    if resp.clicked() {
        if let Some(p) = resp.interact_pointer_pos().filter(|p| p.x >= v.lanes.left()) {
            let beat = v.beat(p.x).max(0.0);
            if ruler(p) {
                d.seek_beat(snap_beat(beat, drag_snap(ui, d.snap)).max(0.0));
            } else if let Some((id, _, _)) = hit(d, v, p) {
                if tool == Tool::Cut {
                    let at = stick(d, v, snap_beat(beat, drag_snap(ui, d.snap)), beat, &[], ui);
                    d.film_do(&[Op::Split { at, clips: if mods.shift { vec![] } else { vec![id] } }]);
                } else if mods.shift || mods.command {
                    match d.film_ui.sel.iter().position(|x| *x == id) {
                        Some(i) => {
                            d.film_ui.sel.remove(i);
                        }
                        None => d.film_ui.sel.push(id),
                    }
                } else {
                    d.film_ui.sel = vec![id];
                }
            } else {
                d.film_ui.sel.clear();
                if let Some(t) = v.track(p.y).map(|t| &d.project.video.film.tracks[t]).filter(|t| t.locked) {
                    d.status = Some(format!("{} is locked", t.name));
                }
            }
        }
    }
    if resp.double_clicked() && tool != Tool::Cut {
        if let Some(p) = resp.interact_pointer_pos() {
            let c = hit(d, v, p).and_then(|h| d.project.video.film.clip(h.0)).cloned();
            if let Some(c) = c.as_ref().filter(|c| matches!(c.kind, FilmKind::Comp { .. })) {
                super::filmlayers::enter(d, c);
            }
            match c.map(|c| (c.kind.clone(), c.notes_track())) {
                Some((_, Some(t))) => open_notes(d, t, v.beat(p.x)),
                Some((FilmKind::Song, _)) => show_song(d, SongTab::Tracks),
                _ => {}
            }
        }
    }
    let menu_id = resp.id.with("menu_at");
    if resp.secondary_clicked() {
        if let Some(p) = resp.interact_pointer_pos().filter(|p| p.x >= v.lanes.left()) {
            let at = hit(d, v, p);
            if let Some((id, _, _)) = at {
                if !d.film_ui.sel.contains(&id) {
                    d.film_ui.sel = vec![id];
                }
            }
            let track = v.track(p.y).map(|t| d.project.video.film.tracks[t].id);
            ui.data_mut(|m| m.insert_temp(menu_id, (at.map(|a| a.0), track, v.beat(p.x).max(0.0))));
        }
    }
    resp.context_menu(|ui| {
        let Some((id, track, beat)) = ui.data(|m| m.get_temp::<(Option<u64>, Option<u64>, f64)>(menu_id)) else { return };
        match id.and_then(|id| d.project.video.film.clip(id).cloned()) {
            Some(c) => clip_menu(d, ui, &c, beat),
            None => {
                let locked = track.is_some_and(|t| d.project.video.film.tracks.iter().any(|x| x.id == t && x.locked));
                if let Some(t) = track.filter(|_| locked) {
                    if ui.button("Unlock this track").clicked() {
                        d.film_do(&[set_track(t, |s| s.locked = Some(false))]);
                        ui.close();
                    }
                } else if let Some(t) = track {
                    if ui.button("Close this gap").clicked() {
                        d.film_do(&[Op::CloseGap { track: t, at: beat }]);
                        ui.close();
                    }
                }
                if ui.add_enabled(!d.film_ui.clipboard.is_empty(), egui::Button::new("Paste here")).clicked() {
                    paste(d, beat);
                    ui.close();
                }
            }
        }
    });
}

const UNPACK_HELP: &str = "Every cell of the song's picture becomes a clip of its own, in the same place and still playing its notes, to move, animate and change by itself";

fn clip_menu(d: &mut DawState, ui: &mut Ui, c: &FilmClip, beat: f64) {
    if ui.button(with_key(if c.enabled { "Hide" } else { "Show" }, Cmd::FilmHide)).clicked() {
        switch(d, false);
        ui.close();
    }
    if ui.button(with_key("Solo its track", Cmd::FilmSolo)).clicked() {
        switch(d, true);
        ui.close();
    }
    if ui.button(with_key("Show everything", Cmd::FilmShowAll)).clicked() {
        show_all(d);
        ui.close();
    }
    ui.separator();
    let sel = d.film_ui.sel.clone();
    if let Some(t) = c.notes_track() {
        if ui.button("Edit its notes").clicked() {
            open_notes(d, t, beat);
            ui.close();
        }
        ui.separator();
    }
    if c.kind == FilmKind::Song {
        if ui.button("Unpack into layers").hint(UNPACK_HELP).clicked() {
            unpack(d, c.id);
            ui.close();
        }
        ui.separator();
    }
    if ui.button("Group").hint("Make the selected clips one, to move, mask and put effects on as one").clicked() {
        let clips = if sel.contains(&c.id) { sel.clone() } else { vec![c.id] };
        if let Some(r) = d.film_do(&[Op::Group { clips, name: None }]) {
            d.film_ui.sel = vec![r[0][0]];
        }
        ui.close();
    }
    if matches!(c.kind, FilmKind::Comp { .. }) {
        if ui.button("Open the group").clicked() {
            super::filmlayers::enter(d, c);
            ui.close();
        }
        if ui.button("Take the group apart").clicked() {
            d.film_do(&[Op::Ungroup { clip: c.id }]);
            ui.close();
        }
    }
    ui.separator();
    let mut act = |ui: &mut Ui, label: &str, ops: Vec<Op>| {
        if ui.button(label).clicked() {
            d.film_do(&ops);
            ui.close();
        }
    };
    act(ui, "Cut here", vec![Op::Split { at: beat, clips: vec![c.id] }]);
    act(ui, "Delete", vec![Op::Delete { clips: sel.clone(), ripple: false }]);
    act(ui, "Ripple delete", vec![Op::Delete { clips: sel.clone(), ripple: true }]);
    act(ui, if c.enabled { "Turn off" } else { "Turn on" }, sel.iter().map(|id| Op::Set { clip: *id, set: Patch { enabled: Some(!c.enabled), ..Default::default() } }).collect());
    for (name, set) in [("Flip left/right", Patch { flip_h: Some(!c.flip_h), ..Default::default() }), ("Flip up/down", Patch { flip_v: Some(!c.flip_v), ..Default::default() })] {
        act(ui, name, sel.iter().map(|id| Op::Set { clip: *id, set: set.clone() }).collect());
    }
    if c.media_len.is_some() {
        act(ui, if c.reverse { "Play forwards" } else { "Play backwards" }, vec![Op::Speed { clip: c.id, speed: None, reverse: Some(!c.reverse), ripple: false }]);
        ui.menu_button("Speed", |ui| {
            for s in [0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 4.0] {
                if ui.button(format!("{:.0}%", s * 100.0)).clicked() {
                    d.film_do(&[Op::Speed { clip: c.id, speed: Some(s), reverse: None, ripple: false }]);
                    ui.close();
                }
            }
        });
    }
    if c.has_audio && ui.button(if c.sound_on { "Remove its sound" } else { "Use its sound" }).clicked() {
        d.film_do(&[Op::Set { clip: c.id, set: Patch { sound: Some(!c.sound_on), ..Default::default() } }]);
        ui.close();
    }
    ui.separator();
    if ui.button(with_key("Copy", Cmd::Copy)).clicked() {
        copy_sel(d);
        ui.close();
    }
    if ui.button(with_key("Duplicate", Cmd::Duplicate)).clicked() {
        duplicate(d);
        ui.close();
    }
}

/// `snapped`, or a clip edge, marker or the playhead when the pointer (`raw`) is near one.
fn stick(d: &DawState, v: &View, snapped: f64, raw: f64, not: &[u64], ui: &Ui) -> f64 {
    if super::daw::free(ui) {
        return raw;
    }
    let near = d
        .project
        .video
        .film
        .clips()
        .filter(|c| !not.contains(&c.id))
        .flat_map(|c| [Some(c.start), (!c.until_end).then_some(c.end())])
        .flatten()
        .chain(d.project.markers.iter().map(|m| m.beat))
        .chain([d.position_beats(), 0.0])
        .min_by(|a, b| (a - raw).abs().total_cmp(&(b - raw).abs()));
    near.filter(|b| ((b - raw).abs() * v.px as f64) < STICK as f64).unwrap_or(snapped)
}

/// The edits a drag stands for now. (Seeking and box selecting happen right away.)
fn drag_ops(d: &mut DawState, ui: &Ui, v: &View, g: &Drag, p: egui::Pos2) -> Vec<Op> {
    if !matches!(g.kind, DragKind::Box) && arrange::edge_scroll(&mut d.view_beat, d.px_per_beat, p.x, v.lanes.left(), v.lanes.right(), ui.input(|i| i.stable_dt).min(0.1)) {
        ui.ctx().request_repaint();
    }
    let raw = v.beat(p.x);
    let snap = drag_snap(ui, d.snap);
    let Some(c) = d.project.video.film.clip(g.clip).cloned() else {
        match g.kind {
            DragKind::Seek => d.seek_beat(snap_beat(raw, snap).max(0.0)),
            DragKind::Box => {
                let b = Rect::from_two_pos(g.pos, p);
                let song_end = d.project.song_end();
                let film = &d.project.video.film;
                let mut sel = g.was.clone();
                for (t, tr) in film.tracks.iter().enumerate().filter(|(_, t)| !t.locked) {
                    for (i, c) in tr.clips.iter().enumerate() {
                        if v.rect(t, c, shown_end(film, t, i, song_end)).intersects(b) && !sel.contains(&c.id) {
                            sel.push(c.id);
                        }
                    }
                }
                d.film_ui.sel = sel;
            }
            _ => {}
        }
        return vec![];
    };
    let by = raw - g.beat;
    let ripple = d.film_ui.tool == Tool::Ripple;
    match g.kind {
        DragKind::Move | DragKind::Slide => {
            let sel = d.film_ui.sel.clone();
            // either end may stick
            let start = c.start + by;
            let s0 = snap_beat(start, snap);
            let s = stick(d, v, s0, start, &sel, ui);
            let e = stick(d, v, start + c.len, start + c.len, &sel, ui) - c.len;
            let to = if s == s0 && (e - start).abs() > 1e-9 { e } else { s }.max(0.0);
            if g.kind == DragKind::Slide {
                return vec![Op::Slide { clip: c.id, to }];
            }
            let film = &d.project.video.film;
            let rows = v.track(p.y).map(|t| t as i64 - g.row as i64).unwrap_or(0);
            let first = film.clips().filter(|x| sel.contains(&x.id)).map(|x| x.start).fold(f64::INFINITY, f64::min);
            let by = (to - c.start).max(-first);
            let moves: Vec<MoveTo> = film
                .tracks
                .iter()
                .enumerate()
                .flat_map(|(t, tr)| tr.clips.iter().map(move |c| (t, c)))
                .filter(|(_, x)| sel.contains(&x.id))
                .map(|(t, x)| MoveTo { clip: x.id, start: x.start + by, track: film.tracks.get((t as i64 + rows).clamp(0, film.tracks.len() as i64 - 1) as usize).map(|t| t.id) })
                .collect();
            if by.abs() < 1e-9 && rows == 0 {
                return vec![];
            }
            vec![Op::Move { moves, insert: ui.input(|i| i.modifiers.command) }]
        }
        DragKind::Trim(edge) => vec![Op::Trim { clip: c.id, edge, to: stick(d, v, snap_beat(raw, snap), raw, &[c.id], ui), ripple }],
        DragKind::Key(from) => {
            let to = stick(d, v, snap_beat(raw, snap), raw, &[], ui).clamp(c.start, c.end().max(from));
            if (to - from).abs() < 1e-9 { vec![] } else { vec![Op::MoveKeys { clip: c.id, from, to, prop: None }] }
        }
        DragKind::Roll => vec![Op::Roll { clip: c.id, to: stick(d, v, snap_beat(raw, snap), raw, &[c.id], ui) }],
        DragKind::Slip => {
            let t = d.project.tempo();
            let secs = if by >= 0.0 { t.dur(g.beat, raw) } else { -t.dur(raw, g.beat) };
            // dragging right brings in earlier video, like pulling the film along
            vec![Op::Slip { clip: c.id, secs: -secs * c.rate() }]
        }
        DragKind::Fade(edge) => {
            let set = match edge {
                Edge::Start => Patch { fade_in: Some((c.fade_in + by).max(0.0)), ..Default::default() },
                Edge::End => Patch { fade_out: Some((c.fade_out - by).max(0.0)), ..Default::default() },
            };
            vec![Op::Set { clip: c.id, set }]
        }
        DragKind::Box | DragKind::Seek => vec![],
    }
}

/// The keyframes of the unfolded tracks: drag one in time, click it to go there, right-click it
/// for how it goes on.
fn key_rows(d: &mut DawState, ui: &mut Ui, v: &View, keys: &[Option<(FilmClip, Vec<KeyLane>)>], rows: Rect) {
    let area = rows.intersect(v.lanes);
    let p = ui.painter_at(area);
    let pointer = ui.input(|i| i.pointer.latest_pos());
    let mut done = None;
    for (t, k) in keys.iter().enumerate() {
        let Some((c, lanes)) = k else { continue };
        let locked = d.project.video.film.tracks[t].locked;
        for (i, l) in lanes.iter().enumerate() {
            let r = Rect::from_min_size(pos2(v.lanes.left(), v.row(t) + v.row_h + i as f32 * KEY_H), vec2(v.lanes.width(), KEY_H));
            if !r.intersects(area) {
                continue;
            }
            p.rect_filled(r.shrink2(vec2(0.0, 0.5)), 0.0, pal::bg().gamma_multiply(0.75));
            // (the clip's own stretch)
            let end = if c.until_end { r.right() } else { v.x(c.end()) };
            p.rect_filled(Rect::from_x_y_ranges(v.x(c.start)..=end, r.y_range()).shrink2(vec2(0.0, 0.5)), 0.0, pal::bg_raised().gamma_multiply(0.5));
            let y = r.center().y;
            for w in l.keys.windows(2).filter(|w| w[0].1.is_some()) {
                p.hline(v.x(w[0].0)..=v.x(w[1].0), y, Stroke::new(lw(1.0), pal::text_dim().gamma_multiply(0.6)));
            }
            for (n, (at, ease)) in l.keys.iter().enumerate() {
                let mut x = v.x(*at);
                if x < area.left() - 8.0 || x > area.right() + 8.0 {
                    continue;
                }
                let id = ui.scope_id().with(("film_key", c.id, i, n));
                let kr = Rect::from_center_size(pos2(x, y), vec2(12.0, KEY_H));
                let resp = ui.interact(kr.intersect(area), id, if locked { Sense::hover() } else { Sense::click_and_drag() });
                let mine = d.film_ui.key_drag == Some((c.id, l.of, *at));
                if resp.drag_started_by(egui::PointerButton::Primary) {
                    d.film_ui.key_drag = Some((c.id, l.of, *at));
                }
                if let (true, Some(q)) = (mine, pointer) {
                    let raw = v.beat(q.x);
                    let to = stick(d, v, snap_beat(raw, drag_snap(ui, d.snap)), raw, &[], ui).max(0.0);
                    x = v.x(to);
                    if ui.input(|i| i.pointer.any_released()) {
                        done = Some((c.id, l.of, *at, to));
                    }
                }
                if resp.clicked() {
                    d.seek_beat(at.max(0.0));
                }
                let col = if mine || resp.hovered() { pal::text() } else { pal::accent() };
                let k = 4.5;
                let m = pos2(x, y);
                // round: eased; square: straight; a diamond for the rest
                match ease {
                    None => p.rect_filled(Rect::from_center_size(m, vec2(3.0, KEY_H - 4.0)), 0.0, col),
                    Some(Ease::Linear) => p.add(egui::Shape::convex_polygon(vec![m - vec2(0.0, k), m + vec2(k, 0.0), m + vec2(0.0, k), m - vec2(k, 0.0)], col, Stroke::NONE)),
                    Some(Ease::Steps) => p.rect_filled(Rect::from_center_size(m, vec2(7.0, 7.0)), 0.0, col),
                    Some(_) => p.circle_filled(m, 4.0, col),
                };
                resp.hint(&format!("{} at beat {:.2}{}", l.label, at + 1.0, ease.map(|e| format!(", then {}", e.label())).unwrap_or_default())).context_menu(|ui| {
                    if let Some(now) = ease {
                        for e in Ease::ALL {
                            if ui.add(egui::Button::new(e.label()).selected(e == *now)).clicked() {
                                change_key(d, c, l.of, *at, KeyChange::Ease(e));
                                ui.close();
                            }
                        }
                        ui.separator();
                    }
                    if ui.button("Delete keyframe").clicked() {
                        change_key(d, c, l.of, *at, KeyChange::Delete);
                        ui.close();
                    }
                });
            }
        }
    }
    if ui.input(|i| i.pointer.any_released()) {
        d.film_ui.key_drag = None;
    }
    if let Some((id, of, from, to)) = done.filter(|x| (x.2 - x.3).abs() > 1e-9) {
        if let Some(c) = d.project.video.film.clip(id).cloned() {
            change_key(d, &c, of, from, KeyChange::Move(to));
        }
    }
}

pub enum KeyChange {
    Move(f64),
    Ease(Ease),
    Delete,
}

pub fn change_key(d: &mut DawState, c: &FilmClip, of: KeyOf, at: f64, what: KeyChange) {
    match of {
        KeyOf::Clip(prop) => {
            let clip = c.id;
            d.film_do(&[match what {
                KeyChange::Move(to) => Op::MoveKeys { clip, from: at, to, prop: Some(prop) },
                KeyChange::Ease(e) => Op::SetKey { clip, prop, at, value: None, ease: Some(e) },
                KeyChange::Delete => Op::RemoveKey { clip, prop, at: Some(at) },
            }]);
        }
        KeyOf::Fx(..) => {
            let Some(k) = raw_keys(c, of).and_then(|v| v.iter().find(|k| (c.start + k.at - at).abs() <= KEY_EPS).copied()) else { return };
            let ops: Vec<Op> = match what {
                KeyChange::Move(to) => std::iter::once(set_key_op(c, of, to, Some(k.v), Some(k.ease))).chain(drop_key_op(c, of, at).filter(|_| (to - at).abs() > KEY_EPS)).collect(),
                KeyChange::Ease(e) => vec![set_key_op(c, of, at, None, Some(e))],
                KeyChange::Delete => drop_key_op(c, of, at).into_iter().collect(),
            };
            d.film_do(&ops);
        }
        KeyOf::Mask(mask) => {
            let (to, ease) = match what {
                KeyChange::Move(to) => (Some(to), None),
                KeyChange::Ease(e) => (Some(at), Some(e)),
                KeyChange::Delete => (None, None),
            };
            d.film_do(&[Op::MoveMaskKey { clip: c.id, mask, at, to, ease }]);
        }
        KeyOf::Scene(k) => {
            let Some(s) = c.space() else { return };
            let on = c.start - s.from;
            let mut s = s.clone();
            match what {
                KeyChange::Move(to) => super::space::move_key(&mut s, k, at - on, to - on),
                KeyChange::Ease(e) => super::space::ease_key(&mut s, k, at - on, e),
                KeyChange::Delete => super::space::delete_key(&mut s, k, at - on),
            }
            super::space::put(d, c.id, s);
        }
    }
}

/// Files dragged from the browser: on a track where they fall, or above all of them on a new
/// one. Ctrl makes room instead of covering.
fn drop_media(d: &mut DawState, ui: &Ui, resp: &egui::Response, v: &View, p: &egui::Painter) {
    let Some(at) = ui.input(|i| i.pointer.latest_pos()).filter(|p| v.lanes.contains(*p)) else { return };
    let raw = v.beat(at.x).max(0.0);
    let beat = stick(d, v, snap_beat(raw, drag_snap(ui, d.snap)), raw, &[], ui);
    let track = v.track(at.y).map(|t| d.project.video.film.tracks[t].id);
    if resp.dnd_hover_payload::<PathBuf>().is_some() {
        p.vline(v.x(beat), v.lanes.y_range(), Stroke::new(lw(2.0), pal::accent()));
    }
    if resp.dnd_hover_payload::<FxDrag>().is_some() {
        if let Some((id, t, _)) = hit(d, v, at) {
            let film = &d.project.video.film;
            if let Some(i) = film.tracks[t].clips.iter().position(|c| c.id == id) {
                p.rect_stroke(v.rect(t, &film.tracks[t].clips[i], shown_end(film, t, i, d.project.song_end())), cr(3.0), Stroke::new(lw(2.5), pal::accent()), StrokeKind::Inside);
            }
        }
    }
    if let Some(f) = crate::ui::widgets::dropped::<FxDrag>(&resp) {
        match hit(d, v, at) {
            Some((id, _, _)) => add_effect(d, &[id], &f),
            None => {
                let locked = v.track(at.y).is_some_and(|t| d.project.video.film.tracks[t].locked);
                d.status = Some(if locked { "The track is locked" } else { "Drop the effect on a clip" }.into());
            }
        }
    }
    if let Some(f) = crate::ui::widgets::dropped::<PathBuf>(&resp) {
        let insert = ui.input(|i| i.modifiers.command);
        add_files(d, &[f.to_path_buf()], track, beat, insert);
    }
}

/// The tracks' names and switches. Drag one up or down to change what is in front.
fn heads(d: &mut DawState, ui: &mut Ui, v: &View, keys: &[Option<(FilmClip, Vec<KeyLane>)>], rows: Rect) {
    let col = Rect::from_min_max(pos2(v.lanes.left() - head_w(), v.lanes.top()), pos2(v.lanes.left(), v.lanes.bottom()));
    ui.painter().rect_filled(col, 0.0, pal::bg());
    ui.painter().text(pos2(col.left() + 6.0, col.top() + RULER_H + SONG_H / 2.0), Align2::LEFT_CENTER, "Song", fid(10.0), pal::text_dim());
    let clip = rows.intersect(ui.clip_rect());
    let mut ops = Vec::new();
    let film = d.project.video.film.clone();
    let mods = ui.input(|i| i.modifiers);
    let pointer = ui.input(|i| i.pointer.latest_pos());
    for (t, tr) in film.tracks.iter().enumerate() {
        let (top, tall) = v.at[t];
        let r = Rect::from_min_size(pos2(col.left(), top), vec2(head_w(), v.row_h)).shrink2(vec2(1.0, 1.0));
        if top + tall < rows.top() || top > rows.bottom() {
            continue;
        }
        let base = ui.scope_id().with(("film_head", tr.id));
        let p = ui.painter_at(clip);
        let hr = ui.interact(r.intersect(clip), base, Sense::click_and_drag());
        let shows = film.shows(tr);
        let has_sel = tr.clips.iter().any(|c| d.film_ui.sel.contains(&c.id));
        p.rect_filled(r, cr(3.0), if hr.hovered() || has_sel { pal::bg_raised() } else { pal::header() });
        let tint = tr.clips.first().map(|c| kind_color(d, c)).unwrap_or(pal::text_dim());
        p.rect_filled(Rect::from_min_size(r.min, vec2(3.0, r.height())), 0.0, if shows { tint } else { tint.gamma_multiply(0.3) });
        // fold
        let open = d.film_ui.open.contains(&tr.id);
        let fr = Rect::from_min_size(r.min + vec2(4.0, 0.0), vec2(18.0, r.height()));
        let f = ui.interact(fr.intersect(clip), base.with("fold"), Sense::click()).hint("Show the keyframes of its clip");
        icons::fold(&p, fr, open, if f.hovered() { pal::accent() } else { pal::text_dim() });
        if f.clicked() && !d.film_ui.open.remove(&tr.id) {
            d.film_ui.open.insert(tr.id);
        }
        // switches, from the right
        let sq = |i: usize| Rect::from_min_size(pos2(r.right() - 22.0 * (i + 1) as f32, r.center().y - r.height().min(22.0) / 2.0), vec2(22.0, r.height().min(22.0))).intersect(clip);
        let name = Rect::from_min_max(pos2(fr.right() + 2.0, r.top()), pos2(sq(2).left() - 2.0, r.bottom()));
        let eye = icons::toggle(ui, sq(2), base.with("eye"), if tr.visible { Icon::Eye } else { Icon::EyeOff }, tr.visible && shows, pal::text(), "Show this track's clips (their sound plays either way). Ctrl-click: only this one, and back");
        if eye.clicked() {
            if mods.command {
                let only = film.tracks.iter().all(|x| x.visible == (x.id == tr.id));
                ops.extend(film.tracks.iter().map(|x| set_track(x.id, |s| s.visible = Some(only || x.id == tr.id))));
            } else {
                ops.push(set_track(tr.id, |s| s.visible = Some(!tr.visible)));
            }
        }
        let solo = icons::toggle(ui, sq(1), base.with("solo"), Icon::Solo, tr.solo, pal::warn(), "Solo: while any track is solo, only those show. Ctrl-click: this one alone");
        if solo.clicked() {
            if mods.command {
                ops.extend(film.tracks.iter().filter(|x| x.solo && x.id != tr.id).map(|x| set_track(x.id, |s| s.solo = Some(false))));
            }
            ops.push(set_track(tr.id, |s| s.solo = Some(!tr.solo || mods.command)));
        }
        if icons::toggle(ui, sq(0), base.with("lock"), if tr.locked { Icon::Lock } else { Icon::Unlock }, tr.locked, pal::accent(), "Lock: its clips can't be selected, and edits (ripples too) leave them alone. Ctrl-click: lock all the others, and back").clicked() {
            if mods.command {
                let only = film.tracks.iter().all(|x| x.locked == (x.id != tr.id));
                ops.extend(film.tracks.iter().map(|x| set_track(x.id, |s| s.locked = Some(!only && x.id != tr.id))));
            } else {
                ops.push(set_track(tr.id, |s| s.locked = Some(!tr.locked)));
            }
        }
        match d.film_ui.rename.clone().filter(|x| x.0 == tr.id) {
            Some((id, mut n)) => {
                let e = ui.put(name.shrink2(vec2(0.0, ((name.height() - 22.0) / 2.0).max(0.0))), egui::TextEdit::singleline(&mut n));
                if e.lost_focus() {
                    d.film_ui.rename = None;
                    ops.push(set_track(id, |s| s.name = Some(n)));
                } else {
                    e.request_focus();
                    d.film_ui.rename = Some((id, n));
                }
            }
            None => {
                p.with_clip_rect(name.intersect(clip)).text(pos2(name.left(), name.center().y), Align2::LEFT_CENTER, &tr.name, fid(if v.row_h < 24.0 { 10.5 } else { 12.0 }), if shows { pal::text() } else { pal::text_dim() });
            }
        }
        if hr.double_clicked() {
            d.film_ui.rename = Some((tr.id, tr.name.clone()));
        } else if hr.clicked() && tr.locked {
            d.status = Some(format!("{} is locked", tr.name));
        } else if hr.clicked() {
            d.film_ui.sel = tr.clips.iter().map(|c| c.id).collect();
        }
        if hr.drag_started_by(egui::PointerButton::Primary) {
            d.film_ui.head_drag = Some(tr.id);
        }
        if let (true, Some(q)) = (d.film_ui.head_drag == Some(tr.id), pointer) {
            let to = v.track(q.y).unwrap_or(if q.y < v.at.last().map_or(0.0, |a| a.0) { v.rows - 1 } else { 0 });
            if to != t {
                let y = if to > t { v.at[to].0 } else { v.at[to].0 + v.at[to].1 };
                p.hline(r.x_range(), y, Stroke::new(lw(2.5), pal::accent()));
                if ui.input(|i| i.pointer.any_released()) {
                    ops.push(set_track(tr.id, |s| s.index = Some(to)));
                }
            }
        }
        hr.hint("Click: select its clips. Double-click: rename. Drag: in front or behind. Right-click: more").context_menu(|ui| {
            let mut item = |ui: &mut Ui, on: bool, label: &str, op: Op| {
                if ui.add_enabled(on, egui::Button::new(label)).clicked() {
                    ops.push(op);
                    ui.close();
                }
            };
            let to = |i: usize| set_track(tr.id, |s| s.index = Some(i));
            item(ui, t + 1 < v.rows, "Move up (in front)", to(t + 1));
            item(ui, t > 0, "Move down (behind)", to(t.saturating_sub(1)));
            item(ui, true, "New track above", Op::AddTrack { name: None, index: Some(t + 1) });
            item(ui, true, "Delete track", Op::RemoveTrack { track: tr.id });
            if ui.button("Rename").clicked() {
                d.film_ui.rename = Some((tr.id, tr.name.clone()));
                ui.close();
            }
            ui.separator();
            if ui.button(if tr.locked { "Unlock" } else { "Lock" }).clicked() {
                ops.push(set_track(tr.id, |s| s.locked = Some(!tr.locked)));
                ui.close();
            }
            if ui.add_enabled(film.tracks.iter().any(|x| x.locked), egui::Button::new(with_key("Unlock every track", Cmd::FilmUnlockAll))).clicked() {
                ops.extend(film.tracks.iter().filter(|x| x.locked).map(|x| set_track(x.id, |s| s.locked = Some(false))));
                ui.close();
            }
        });
        // the names of its keyframe rows
        if open {
            let lanes = keys.get(t).and_then(|k| k.as_ref()).map(|k| k.1.as_slice()).unwrap_or_default();
            let line = |i: usize| Rect::from_min_size(pos2(col.left() + 1.0, top + v.row_h + i as f32 * KEY_H), vec2(head_w() - 2.0, KEY_H));
            if lanes.is_empty() {
                p.text(line(0).left_center() + vec2(24.0, 0.0), Align2::LEFT_CENTER, "No keyframes yet", fid(10.0), pal::text_dim());
            }
            for (i, l) in lanes.iter().enumerate() {
                p.with_clip_rect(line(i).intersect(clip)).text(line(i).left_center() + vec2(24.0, 0.0), Align2::LEFT_CENTER, &l.label, fid(10.0), pal::text_dim());
            }
        }
    }
    if ui.input(|i| i.pointer.any_released()) {
        d.film_ui.head_drag = None;
    }
    if !ops.is_empty() {
        // (one after the other: each may fail by itself)
        for op in ops {
            d.film_do(&[op]);
        }
        let_go(d);
        ui.ctx().request_repaint();
    }
}

// ---------------------------------------------------------------- thumbnails

fn want_thumb(d: &mut DawState, ui: &Ui, key: ThumbKey) {
    if d.film_ui.thumb_job.is_some() {
        return;
    }
    let (tx, rx) = channel();
    let (ctx, k) = (ui.ctx().clone(), key.clone());
    std::thread::spawn(move || {
        let _ = tx.send(crate::video::media::grab_frame(&k.0, k.1 as f64, 128, 72).ok());
        ctx.request_repaint();
    });
    d.film_ui.thumb_job = Some((key, rx));
}

fn thumb_work(d: &mut DawState, ui: &Ui) {
    let Some((key, rx)) = &d.film_ui.thumb_job else { return };
    let img = match rx.try_recv() {
        Ok(i) => i,
        Err(std::sync::mpsc::TryRecvError::Empty) => return,
        Err(_) => None,
    };
    let key = key.clone();
    let tex = img.map(|i| ui.ctx().load_texture("film_thumb", egui::ColorImage::from_rgba_unmultiplied([i.w as usize, i.h as usize], &i.px), egui::TextureOptions::LINEAR));
    if d.film_ui.thumbs.len() > 300 {
        d.film_ui.thumbs.clear();
    }
    d.film_ui.thumbs.insert(key, tex);
    d.film_ui.thumb_job = None;
}

// ---------------------------------------------------------------- properties

fn properties(d: &mut DawState, ui: &mut Ui) {
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| match d.film_ui.sel.last().and_then(|id| d.project.video.film.clip(*id)).cloned() {
        Some(c) => clip_props(d, ui, &c),
        None => film_props(d, ui),
    });
}

fn head(ui: &mut Ui, t: &str) {
    ui.add_space(6.0);
    ui.label(RichText::new(t).strong().color(pal::accent()));
}

fn film_props(d: &mut DawState, ui: &mut Ui) {
    head(ui, "Video");
    let v = &mut d.project.video;
    egui::Grid::new("film_size").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
        ui.label("Size");
        ui.horizontal(|ui| {
            for (n, w, h) in [("720p", 1280, 720), ("1080p", 1920, 1080), ("4K", 3840, 2160), ("Tall", 1080, 1920)] {
                if ui.add(egui::Button::new(RichText::new(n).small()).selected((v.width, v.height) == (w, h))).clicked() {
                    (v.width, v.height) = (w, h);
                }
            }
        });
        ui.end_row();
        ui.label("Frames / s");
        ui.horizontal(|ui| {
            for f in [24, 25, 30, 50, 60] {
                if ui.add(egui::Button::new(RichText::new(f.to_string()).small()).selected(v.fps == f)).clicked() {
                    v.fps = f;
                }
            }
        });
        ui.end_row();
        ui.label("Background");
        let mut c = Color32::from_rgb(v.film.bg[0], v.film.bg[1], v.film.bg[2]);
        if egui::color_picker::color_edit_button_srgba(ui, &mut c, egui::color_picker::Alpha::Opaque).changed() {
            v.film.bg = [c.r(), c.g(), c.b()];
        }
        ui.end_row();
    });
    ui.add_space(8.0);
    ui.label(RichText::new("Click a clip to change how it looks. Drag clips in the picture to move them, their corners to resize them. The song's scenes are edited in the DAW's Video window.").small().color(pal::text_dim()));
    if ui.button(with_key("Render…", Cmd::WinRender)).clicked() {
        d.show(Win::Render);
    }
}

fn clip_props(d: &mut DawState, ui: &mut Ui, c: &FilmClip) {
    let locked = d.project.video.film.tracks.iter().any(|t| t.locked && t.clips.iter().any(|x| x.id == c.id));
    if locked {
        ui.label(RichText::new("The track is locked").color(pal::warn()));
    }
    ui.add_enabled_ui(!locked, |ui| clip_props_body(d, ui, c));
}

fn clip_props_body(d: &mut DawState, ui: &mut Ui, c: &FilmClip) {
    let mut p = Patch::default();
    let mut ops = Vec::new();
    ui.horizontal(|ui| {
        let mut on = c.enabled;
        if ui.checkbox(&mut on, "").hint("Show the clip and play its sound").changed() {
            p.enabled = Some(on);
        }
        let mut name = c.name.clone();
        if ui.text_edit_singleline(&mut name).changed() {
            p.name = Some(name);
        }
    });
    if c.kind != FilmKind::Song {
        let mut l = Vec::new();
        if c.space().is_some() {
            l.push((PropTab::Scene, Icon::Cube, "Scene".to_string(), "The selected object, the camera or the world"));
        }
        l.push((PropTab::Clip, Icon::Picture, "Clip".to_string(), "Its place, size, time and blending"));
        l.push((PropTab::Effects, Icon::Effects, if c.fx.is_empty() { "Effects".to_string() } else { format!("Effects ({})", c.fx.len()) }, "The effects on it, in order"));
        tabs(ui, &mut d.film_ui.props, &l);
        match d.film_ui.props {
            PropTab::Scene if c.space().is_some() => {
                super::space::props(d, ui, c.id);
                if p != Patch::default() {
                    d.film_do(&[Op::Set { clip: c.id, set: p }]);
                }
                return;
            }
            PropTab::Effects => {
                clip_effects(d, ui, c);
                if p != Patch::default() {
                    d.film_do(&[Op::Set { clip: c.id, set: p }]);
                }
                return;
            }
            _ => {}
        }
    }
    if let Some(mut s) = c.path().and_then(source_text) {
        let was = s.clone();
        icons::section(ui, "text", Icon::Text, "Text", true, |ui| {
            ui.add(egui::TextEdit::multiline(&mut s.text).desired_rows(2).desired_width(f32::INFINITY));
            crate::ui::daw::video::text_style(ui, c.id as usize, &mut s);
        });
        icons::section(ui, "text_moves", Icon::Move, "Text movement", !c.animate.is_empty(), |ui| super::filmlayers::text_moves(d, ui, c));
        if s != was {
            let path = text_source(&s);
            let named = c.name == crate::video::source_label(c.path().unwrap_or(&path));
            if let Some(x) = d.project.video.film.clip_mut(c.id) {
                if named {
                    x.name = crate::video::source_label(&path);
                }
                x.kind = FilmKind::Media(path);
            }
            d.invalidate_video();
        }
    }
    if let Some(rgb) = c.path().and_then(crate::video::source_color) {
        ui.horizontal(|ui| {
            ui.label("Colour");
            let mut col = Color32::from_rgb(rgb[0], rgb[1], rgb[2]);
            if egui::color_picker::color_edit_button_srgba(ui, &mut col, egui::color_picker::Alpha::Opaque).changed() {
                p.color = Some([col.r(), col.g(), col.b()]);
            }
        });
    }
    if c.kind == FilmKind::Song {
        ui.add_space(4.0);
        let mut u = c.until_end;
        if ui.checkbox(&mut u, "Until the end").hint("Last as long as the project does, however long it gets").changed() {
            p.until_end = Some(u);
        }
        if ui.button("Unpack into layers").hint(UNPACK_HELP).clicked() {
            unpack(d, c.id);
            return;
        }
        ui.label(RichText::new("The song's scenes and cells. Edit them in the DAW's Video window; clips on tracks below show through its background.").small().color(pal::text_dim()));
        if p != Patch::default() {
            d.film_do(&[Op::Set { clip: c.id, set: p }]);
        }
        return;
    }
    if let FilmKind::Notes { track, voice, delay } = c.kind {
        head(ui, "Notes");
        ui.label(format!("Plays the notes of {}", d.project.track(track).map(|t| t.name.as_str()).unwrap_or("?")));
        ui.horizontal(|ui| {
            if ui.button("Edit its notes").hint("Or double-click the clip on the timeline").clicked() {
                let at = d.position_beats();
                open_notes(d, track, at);
            }
            let mut u = c.until_end;
            if ui.checkbox(&mut u, "Until the end").hint("Last as long as the project does, however long it gets").changed() {
                p.until_end = Some(u);
            }
        });
        ui.horizontal(|ui| {
            let mut x = voice;
            ui.label("Voice");
            if ui.add(egui::DragValue::new(&mut x).range(0..=16).speed(0.05).custom_formatter(|v, _| if v < 1.0 { "all".into() } else { format!("{v:.0}") })).hint("Only one note of each chord: 1 is the lowest").changed() {
                p.voice = Some(x);
            }
            let mut x = delay;
            ui.label("Late by");
            if ui.add(egui::DragValue::new(&mut x).range(0.0..=64.0).speed(0.02).suffix(" beats").max_decimals(3)).hint("Show the notes this much later: a copy behind another one is a trail").changed() {
                p.delay = Some(x);
            }
        });
    }
    if matches!(c.kind, FilmKind::Comp { .. }) {
        super::filmlayers::comp_props(d, ui, c);
    }
    if c.kind == FilmKind::Adjust {
        fxpanel::note(ui, "An adjustment layer: its effects work on everything under it. Its place, size and masks say where, its opacity how much.");
    }
    if c.media_len.is_some() {
        head(ui, "Time");
        egui::Grid::new("film_time").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| prop_row(d, ui, c, Prop::Time, &mut ops));
        ui.horizontal(|ui| {
            // taken when the drag ends or a typed number is confirmed: the sound is rendered again
            let id = ui.scope_id().with("film_speed");
            let mut pc: f64 = ui.data(|m| m.get_temp(id)).unwrap_or(c.speed * 100.0);
            ui.label("Speed");
            let r = ui.add(egui::DragValue::new(&mut pc).range(MIN_SPEED * 100.0..=MAX_SPEED * 100.0).suffix(" %").speed(1.0));
            if r.dragged() || r.has_focus() {
                ui.data_mut(|m| m.insert_temp(id, pc));
            } else {
                ui.data_mut(|m| m.remove::<f64>(id));
                if (pc / 100.0 - c.speed).abs() > 1e-6 {
                    ops.push(Op::Speed { clip: c.id, speed: Some(pc / 100.0), reverse: None, ripple: false });
                }
            }
            let mut rev = c.reverse;
            if ui.checkbox(&mut rev, "Backwards").changed() {
                ops.push(Op::Speed { clip: c.id, speed: None, reverse: Some(rev), ripple: false });
            }
        });
        if c.has_audio {
            let mut s = c.sound_on;
            if ui.checkbox(&mut s, "Its sound").hint("The clip's own sound, on an audio track of the DAW (mix it and add effects there)").changed() {
                p.sound = Some(s);
            }
            if let Some(h) = c.path().filter(|_| c.sound_on).and_then(|f| super::hear::pick(ui, f, c.hear)) {
                p.hear = Some(h);
            }
            if c.sound_on && c.keys.contains_key(&Prop::Time) {
                egui::ComboBox::from_id_salt("film_bend_sound").width(90.0).selected_text(c.bend_sound.label()).show_ui(ui, |ui| {
                    for b in BendSound::ALL {
                        if ui.selectable_label(c.bend_sound == b, b.label()).clicked() {
                            p.bend_sound = Some(b);
                        }
                    }
                })
                .response
                .hint("What the keyframes of its time do to its sound: it follows them at its own pitch, or like a tape (slower is lower), or plays on");
            }
        }
    }
    icons::section(ui, "place", Icon::Move, "Place and size", true, |ui| {
        egui::Grid::new("film_place").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
        for q in [Prop::X, Prop::Y, Prop::Scale, Prop::Rotate, Prop::W, Prop::H] {
            prop_row(d, ui, c, q, &mut ops);
        }
        ui.label("Fit");
        ui.horizontal(|ui| {
            for (f, n, h) in [(Fit::Contain, "Whole", "All of it, with room around"), (Fit::Cover, "Fill", "Fill the frame, cutting what's over"), (Fit::Stretch, "Stretch", "Fill the frame, changing its shape")] {
                if ui.add(egui::Button::new(RichText::new(n).small()).selected(c.fit == f)).hint(h).clicked() {
                    p.fit = Some(f);
                }
            }
        });
        ui.end_row();
        ui.label("Mirror");
        ui.horizontal(|ui| {
            for (on, name, out) in [(c.flip_h, "Across", &mut p.flip_h), (c.flip_v, "Down", &mut p.flip_v)] {
                if ui.add(egui::Button::new(RichText::new(name).small()).selected(on)).clicked() {
                    *out = Some(!on);
                }
            }
        });
        ui.end_row();
        ui.label("Crop");
        ui.vertical(|ui| {
            let mut crop = c.crop;
            let mut ch = false;
            for row in [[(0, "left"), (2, "right")], [(1, "top"), (3, "bottom")]] {
                ui.horizontal(|ui| {
                    for (i, n) in row {
                        let mut x = crop[i] * 100.0;
                        if ui.add(egui::DragValue::new(&mut x).range(0.0..=95.0).suffix(format!("% {n}")).speed(0.3).max_decimals(1)).changed() {
                            crop[i] = x / 100.0;
                            ch = true;
                        }
                    }
                });
            }
            if ch {
                p.crop = Some(crop);
            }
        });
        ui.end_row();
        });
        key_row(d, ui, c, &mut ops);
    });
    icons::section(ui, "blend", Icon::Eye, "Opacity, blending and fades", true, |ui| {
        egui::Grid::new("film_blend_grid").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
        prop_row(d, ui, c, Prop::Opacity, &mut ops);
        ui.label("Blend");
        let mut b = (c.blend as usize).min(BlendMode::LABELS.len() - 1);
        egui::ComboBox::from_id_salt("film_blend").width(110.0).selected_text(BlendMode::LABELS[b]).show_ui(ui, |ui| {
            for (i, l) in BlendMode::LABELS.iter().enumerate() {
                if ui.selectable_value(&mut b, i, *l).changed() {
                    p.blend = Some(l.to_string());
                }
            }
        });
        ui.end_row();
        for (label, v, out) in [("Fade in", c.fade_in, &mut p.fade_in), ("Fade out", c.fade_out, &mut p.fade_out)] {
            ui.label(label);
            let mut x = v;
            if ui.add(egui::DragValue::new(&mut x).range(0.0..=c.len).suffix(" beats").speed(0.02).max_decimals(2)).changed() {
                *out = Some(x);
            }
            ui.end_row();
        }
        });
    });
    icons::section(ui, "inner", Icon::Focus, "Inside its box", false, |ui| {
        egui::Grid::new("film_inner").num_columns(2).spacing([8.0, 4.0]).show(ui, |ui| {
            for q in [Prop::Zoom, Prop::InnerX, Prop::InnerY, Prop::InnerRotate] {
                prop_row(d, ui, c, q, &mut ops);
            }
            ui.label("Wander");
            ui.horizontal(|ui| {
                let mut x = c.place.drift * 100.0;
                if ui.add(egui::DragValue::new(&mut x).range(0.0..=100.0).suffix(" %").speed(0.2).max_decimals(1)).hint("Float around its place, by this much of its box").changed() {
                    p.drift = Some(x / 100.0);
                }
                let mut x = c.place.drift_beats;
                if ui.add(egui::DragValue::new(&mut x).range(0.25..=256.0).suffix(" beats").speed(0.1).max_decimals(2)).hint("One round").changed() {
                    p.drift_beats = Some(x);
                }
            });
            ui.end_row();
        });
    });
    super::filmlayers::sections(d, ui, c);
    icons::section(ui, "hits", Icon::Effects, "Moves with notes", !c.hits.is_empty(), |ui| {
        if let Some(h) = hits(d, ui, c) {
            p.hits = Some(h);
        }
    });
    if p != Patch::default() {
        ops.push(Op::Set { clip: c.id, set: p });
    }
    if !ops.is_empty() {
        d.film_do(&ops);
    }
}

/// Whether the song was listened to for effects that draw its sound, and a button for it.
fn song_sound(d: &mut DawState, ui: &mut Ui) {
    ui.horizontal(|ui| {
        let busy = d.listening();
        let has = d.song_sound.is_some();
        if ui.add_enabled(!busy, egui::Button::new(if has { "Listen again" } else { "Listen to the song" })).hint("Plays the song through silently so these effects can draw its sound (playback stops). Renders always listen by themselves. Do it again after changing the music").clicked() {
            d.listen();
        }
        fxpanel::note(ui, if busy { "Listening…" } else if has { "Heard" } else { "Not heard yet: the effect draws silence" });
    });
}

/// The effects on a clip.
fn clip_effects(d: &mut DawState, ui: &mut Ui, c: &FilmClip) {
    let mut fx = c.fx.clone();
    let film = &d.project.video.film;
    let own = film.find(c.id).map(|(t, _)| film.tracks[t].id);
    let cx = FxCx {
        tracks: film.tracks.iter().filter(|t| Some(t.id) != own).map(|t| (t.id, t.name.clone())).collect(),
        song: d.project.names(),
        masks: c.masks.iter().map(|m| m.name.clone()).collect(),
        at: Some(key_beat(d, c) - c.start),
    };
    ui.horizontal(|ui| {
        if let Some(k) = fxpanel::add_button(ui, "+ Add effect") {
            add_effect(d, &[c.id], &FxDrag::One(k));
            if let Some(f) = d.project.video.film.clip(c.id).and_then(|c| c.fx.last()) {
                fxpanel::show_new(ui, f.id);
            }
            fx = d.project.video.film.clip(c.id).map(|c| c.fx.clone()).unwrap_or_default();
        }
        let mut tv = TrackVideo { fx: std::mem::take(&mut fx), ..Default::default() };
        ui.menu_button("Presets", |ui| crate::ui::daw::video::chain_presets(ui, &mut tv)).response.hint("Ready-made effect chains, and your own");
        fx = tv.fx;
    });
    if fx.is_empty() {
        fxpanel::note(ui, "None yet. They run in order, the top one first.");
    }
    let did = fxpanel::chain(ui, &mut fx, &cx, &mut Vec::new());
    if fx.iter().any(|f| !f.refs(crate::video::fxlib::Show::Sound).is_empty()) {
        song_sound(d, ui);
    }
    if let Some(b) = did.go {
        d.seek_beat((c.start + b).max(0.0));
    }
    let v = &mut d.project.video;
    if let Some(x) = v.film.clip_mut(c.id).filter(|x| x.fx != fx) {
        // (as Op::SetFormula does)
        if !x.has_formulas() {
            x.since = 0.0;
        }
        x.fx = fx;
        v.next_id = crate::collab::ids::raise(v.next_id, v.film.ids());
        d.invalidate_video();
    }
    if let Some(c) = d.project.video.film.clip(c.id).cloned() {
        super::filmdraw::tools(d, ui, &c);
    }
}

/// Where in the clip its keyframes are set: the playhead, kept inside it.
pub fn key_beat(d: &DawState, c: &FilmClip) -> f64 {
    key_beat_at(c, d.position_beats())
}

fn key_beat_at(c: &FilmClip, beat: f64) -> f64 {
    let end = if c.until_end { f64::INFINITY } else { c.end() };
    beat.clamp(c.start, end.max(c.start))
}

fn has_key(c: &FilmClip, p: Prop, beat: f64) -> bool {
    c.keys.get(&p).is_some_and(|k| k.iter().any(|k| (c.start + k.at - beat).abs() <= KEY_EPS))
}

/// Whether the line for a value's formula is open is kept by this.
fn formula_id(clip: u64, q: Prop) -> egui::Id {
    egui::Id::NULL.with(("film_formula", clip, q))
}

/// One value of a clip, with its keyframe buttons and a reset.
fn prop_row(d: &mut DawState, ui: &mut Ui, c: &FilmClip, q: Prop, ops: &mut Vec<Op>) {
    let at = key_beat(d, c);
    let line = formula_id(c.id, q);
    let l = ui.label(q.label());
    if q == Prop::Time {
        l.hint("The moment of the file that shows here. With keyframes it is bent: speed ramps, freezes, back and forth ");
    }
    ui.horizontal(|ui| {
        let (mul, unit) = super::graph::unit(KeyOf::Clip(q));
        let time = q == Prop::Time;
        let mut x = c.value(q, at) * mul;
        let (lo, hi) = q.range();
        if ui.add_sized(vec2(72.0, 20.0), egui::DragValue::new(&mut x).range(lo * mul..=hi * mul).suffix(unit).speed(if time { 0.02 } else { 0.5 }).max_decimals(if time { 3 } else { 1 })).changed() {
            ops.push(c.set_value(q, at, x / mul));
        }
        let keys: Vec<f64> = c.keys.get(&q).map(|k| k.iter().map(|k| c.start + k.at).collect()).unwrap_or_default();
        match key_nav(ui, &keys, at) {
            KeyClick::Toggle => ops.push(if has_key(c, q, at) { Op::RemoveKey { clip: c.id, prop: q, at: Some(at) } } else { Op::SetKey { clip: c.id, prop: q, at, value: None, ease: None } }),
            KeyClick::Clear => ops.push(Op::RemoveKey { clip: c.id, prop: q, at: None }),
            KeyClick::Go(b) => d.seek_beat(b.max(0.0)),
            KeyClick::None => {}
        }
        if !time {
            fxpanel::formula_button(ui, line, c.formulas.contains_key(&q));
        }
        if !keys.is_empty() || (!time && (c.value(q, at) - q.home()).abs() > 1e-6) {
            let (r, resp) = ui.allocate_exact_size(vec2(16.0, 18.0), Sense::click());
            Icon::Reset.paint(ui.painter(), r, 12.0, if resp.hovered() { pal::accent() } else { pal::text_dim() });
            if resp.hint("Back to normal").clicked() {
                if !keys.is_empty() {
                    ops.push(Op::RemoveKey { clip: c.id, prop: q, at: None });
                }
                if !time {
                    let mut bare = c.clone();
                    bare.keys.remove(&q);
                    ops.push(bare.set_value(q, at, q.home()));
                }
            }
        }
    });
    ui.end_row();
    if ui.data(|d| d.get_temp::<bool>(line)).unwrap_or(false) {
        ui.label("");
        if let Some(s) = fxpanel::formula_line(ui, line, "", c.formulas.get(&q), &d.project.names()) {
            ops.push(Op::SetFormula { clip: c.id, prop: Some(q), fx: None, param: None, formula: s });
        }
        ui.end_row();
    }
}

pub enum KeyClick {
    None,
    /// Set or take away the one at the playhead.
    Toggle,
    /// Take all away.
    Clear,
    Go(f64),
}

/// Before, here, next: the keyframes of one value, with the playhead at `at`.
pub fn key_nav(ui: &mut Ui, keys: &[f64], at: f64) -> KeyClick {
    let mut out = KeyClick::None;
    let here = keys.iter().any(|k| (k - at).abs() <= KEY_EPS);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = 0.0;
        let step = |ui: &mut Ui, icon: Icon, to: Option<f64>, help: &str| {
            let (r, resp) = ui.allocate_exact_size(vec2(12.0, 18.0), Sense::click());
            if !keys.is_empty() {
                icon.paint(ui.painter(), r, 11.0, if to.is_none() { pal::text_dim().gamma_multiply(0.35) } else if resp.hovered() { pal::accent() } else { pal::text() });
            }
            to.filter(|_| resp.hint(help).clicked())
        };
        if let Some(b) = step(ui, Icon::Prev, keys.iter().copied().filter(|k| *k < at - KEY_EPS).reduce(f64::max), "To the keyframe before") {
            out = KeyClick::Go(b);
        }
        let (r, resp) = ui.allocate_exact_size(vec2(16.0, 18.0), Sense::click());
        let col = if resp.hovered() || !keys.is_empty() { pal::accent() } else { pal::text_dim() };
        let (m, k) = (r.center(), 5.0);
        ui.painter().add(egui::Shape::convex_polygon(vec![m - vec2(0.0, k), m + vec2(k, 0.0), m + vec2(0.0, k), m - vec2(k, 0.0)], if here { col } else { Color32::TRANSPARENT }, Stroke::new(lw(1.3), col)));
        let resp = resp.hint(if here { "Take away the keyframe at the playhead (right-click: all of them)" } else { "Keyframe at the playhead: from then on, changing the value at another place moves it between them" });
        if resp.clicked() {
            out = KeyClick::Toggle;
        } else if resp.secondary_clicked() && !keys.is_empty() {
            out = KeyClick::Clear;
        }
        if let Some(b) = step(ui, Icon::Next, keys.iter().copied().filter(|k| *k > at + KEY_EPS).reduce(f64::min), "To the next keyframe") {
            out = KeyClick::Go(b);
        }
    });
    out
}

/// Steps between the clip's keyframes, and how the ones at the playhead go on.
fn key_row(d: &mut DawState, ui: &mut Ui, c: &FilmClip, ops: &mut Vec<Op>) {
    let beats = key_beats(c);
    if beats.is_empty() {
        return;
    }
    let at = key_beat(d, c);
    ui.horizontal(|ui| {
        ui.label("Keyframes");
        let prev = beats.iter().copied().rfind(|b| *b < at - KEY_EPS);
        let next = beats.iter().copied().find(|b| *b > at + KEY_EPS);
        for (label, to) in [("<", prev), (">", next)] {
            if ui.add_enabled(to.is_some(), egui::Button::new(label).small()).hint("To the keyframe before / after").clicked() {
                d.seek_beat(to.unwrap_or(at).max(0.0));
            }
        }
        let here: Vec<Prop> = Prop::ALL.into_iter().filter(|q| has_key(c, *q, at)).collect();
        let ease = here.first().and_then(|q| c.keys[q].iter().find(|k| (c.start + k.at - at).abs() <= KEY_EPS)).map(|k| k.ease);
        if let Some(mut e) = ease {
            egui::ComboBox::from_id_salt("film_ease").width(100.0).selected_text(e.label()).show_ui(ui, |ui| {
                for x in Ease::ALL {
                    if ui.selectable_value(&mut e, x, x.label()).changed() {
                        ops.extend(here.iter().map(|q| Op::SetKey { clip: c.id, prop: *q, at, value: None, ease: Some(x) }));
                    }
                }
            })
            .response
            .hint("How it goes from here to the next keyframe");
        }
    });
}

/// What the notes of the song's tracks do to the clip. Returns the new list when it changed.
fn hits(d: &DawState, ui: &mut Ui, c: &FilmClip) -> Option<Vec<Hit>> {
    let mut v = c.hits.clone();
    let tracks: Vec<(u64, String)> = d.project.tracks.iter().filter(|t| !t.clips.is_empty()).map(|t| (t.id, t.name.clone())).collect();
    ui.vertical(|ui| {
        let mut gone = None;
        for (i, h) in v.iter_mut().enumerate() {
            ui.push_id(i, |ui| {
                ui.horizontal(|ui| {
                    let name = d.project.track(h.track).map(|t| t.name.as_str()).unwrap_or("?");
                    egui::ComboBox::from_id_salt("hit_track").width(90.0).selected_text(name).show_ui(ui, |ui| {
                        for (id, n) in &tracks {
                            ui.selectable_value(&mut h.track, *id, n);
                        }
                    });
                    egui::ComboBox::from_id_salt("hit_prop").width(80.0).selected_text(h.prop.label()).show_ui(ui, |ui| {
                        for q in Prop::ALL {
                            ui.selectable_value(&mut h.prop, q, q.label());
                        }
                    });
                    if ui.small_button("×").clicked() {
                        gone = Some(i);
                    }
                });
                ui.horizontal(|ui| {
                    let mul = if h.prop.is_angle() { 1.0 } else { 100.0 };
                    let mut x = h.amount * mul;
                    if ui.add(egui::DragValue::new(&mut x).range(-1000.0..=1000.0).speed(0.5).suffix(if h.prop.is_angle() { "°" } else { " %" }).max_decimals(1)).hint("How far each note pushes it").changed() {
                        h.amount = x / mul;
                    }
                    let mut ms = h.secs * 1000.0;
                    if ui.add(egui::DragValue::new(&mut ms).range(10.0..=10_000.0).speed(5.0).suffix(" ms").max_decimals(0)).hint("Until it is back").changed() {
                        h.secs = ms / 1000.0;
                    }
                    ui.checkbox(&mut h.alternate, "Both ways").hint("Every other note pushes the other way");
                });
            });
        }
        if let Some(i) = gone {
            v.remove(i);
        }
        let first = c.notes_track().or(tracks.first().map(|t| t.0));
        if ui.add_enabled(first.is_some(), egui::Button::new("+ Hit")).hint("Each note of a track (a kick, say) pushes the clip's size, place, turn or opacity, and it settles back").clicked() {
            v.extend(first.map(|track| Hit { track, prop: Prop::Scale, amount: 0.15, secs: 0.25, alternate: false }));
        }
    });
    (v != c.hits).then_some(v)
}

// ---------------------------------------------------------------- the picture

/// The corners of a clip's box in the picture (its keyframes at `beat`, without the hits).
fn corners(c: &FilmClip, beat: f64, pic: Rect) -> [egui::Pos2; 4] {
    let v = |q| c.value(q, beat);
    let m = pic.center() + vec2(v(Prop::X) * pic.width(), v(Prop::Y) * pic.height());
    let half = vec2(pic.width() * v(Prop::W), pic.height() * v(Prop::H)) * v(Prop::Scale) * 0.5;
    let rot = egui::emath::Rot2::from_angle(v(Prop::Rotate).to_radians());
    [vec2(-1.0, -1.0), vec2(1.0, -1.0), vec2(1.0, 1.0), vec2(-1.0, 1.0)].map(|k| m + rot * (k * half))
}

/// Where a clip's box ends up, with everything that moves it.
fn real_corners(d: &mut DawState, clip: u64, beat: f64, pic: Rect) -> Option<[egui::Pos2; 4]> {
    let snap = d.video_snap();
    let mut out = None;
    snap.film.as_ref()?.each(false, &mut |i, _| {
        if i.clip == clip {
            let (r, _, _, turn) = i.motion.place(snap.tempo.secs(beat), beat, pic.width(), pic.height());
            let r = Rect::from_min_max(pos2(r[0], r[1]), pos2(r[2], r[3])).translate(pic.min.to_vec2());
            let rot = egui::emath::Rot2::from_angle(turn.to_radians());
            out = Some([r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()].map(|k| r.center() + rot * (k - r.center())));
        }
    });
    out
}

fn inside(q: &[egui::Pos2; 4], p: egui::Pos2) -> bool {
    (0..4).all(|i| {
        let (a, b) = (q[i], q[(i + 1) % 4]);
        (b - a).x * (p - a).y - (b - a).y * (p - a).x >= 0.0
    })
}

/// Clips are picked and moved in the picture itself; a corner of the selected one changes its
/// size. Something with keyframes gets one at the playhead.
fn on_picture(d: &mut DawState, ui: &mut Ui, pic: Rect) {
    // clips and their corners go past the frame: the room around it counts too (not the row of
    // buttons under it)
    let all = ui.max_rect();
    let area = Rect::from_min_max(all.min, pos2(all.max.x, all.max.y - super::daw::video::STATUS_H)).union(pic);
    let resp = ui.interact(area, ui.scope_id().with("film_picture"), Sense::click_and_drag());
    let beat = d.position_beats();
    let film = &d.project.video.film;
    let song_end = d.project.song_end();
    // what shows now, top first
    let mut shown: Vec<&FilmClip> = Vec::new();
    for (ti, t) in film.tracks.iter().enumerate().rev().filter(|(_, t)| film.shows(t) && !t.locked) {
        shown.extend(t.clips.iter().enumerate().filter(|(i, c)| c.enabled && c.start <= beat && beat < shown_end(film, ti, *i, song_end)).map(|(_, c)| c));
    }
    let sel = d.film_ui.sel.last().and_then(|id| shown.iter().find(|c| c.id == *id && c.kind != FilmKind::Song)).map(|c| (*c).clone());
    if let Some(c) = sel.as_ref().filter(|c| c.space().is_some()) {
        let q = Rect::from_points(&corners(c, beat, pic));
        if super::space::on_picture(d, ui, c.id, q, &resp) {
            return;
        }
    }
    if let Some(c) = sel.as_ref() {
        if super::filmdraw::on_picture(d, ui, c, corners(c, beat, pic), &resp) {
            return;
        }
        if super::filmlayers::on_picture(d, ui, c, corners(c, beat, pic), &resp) {
            return;
        }
    }
    let film = &d.project.video.film;
    let mut shown: Vec<&FilmClip> = Vec::new();
    for (ti, t) in film.tracks.iter().enumerate().rev().filter(|(_, t)| film.shows(t) && !t.locked) {
        shown.extend(t.clips.iter().enumerate().filter(|(i, c)| c.enabled && c.start <= beat && beat < shown_end(film, ti, *i, song_end)).map(|(_, c)| c));
    }
    let near = |p: egui::Pos2| sel.as_ref().is_some_and(|c| corners(c, beat, pic).iter().any(|k| k.distance(p) <= 8.0));
    let pick = |p: egui::Pos2| shown.iter().find(|c| if c.kind == FilmKind::Song { pic.contains(p) } else { inside(&corners(c, beat, pic), p) }).map(|c| (*c).clone());
    if resp.drag_started_by(egui::PointerButton::Primary) {
        if let Some(p) = ui.input(|i| i.pointer.press_origin()) {
            // the selected one goes first, also from under others
            let own = sel.clone().filter(|c| near(p) || inside(&corners(c, beat, pic), p));
            let g = own.or_else(|| pick(p)).filter(|c| c.kind != FilmKind::Song).map(|clip| PicDrag { corner: near(p), clip, from: p, beat });
            if let Some(g) = &g {
                d.film_ui.sel = vec![g.clip.id];
            }
            d.film_ui.pic_drag = g;
        }
    } else if resp.clicked() {
        if let Some(p) = resp.interact_pointer_pos() {
            let sel = pick(p).map(|c| c.id).into_iter().collect();
            d.film_ui.sel = sel;
        }
    } else if let Some(p) = resp.hover_pos() {
        if near(p) {
            ui.ctx().set_cursor_icon(CursorIcon::ResizeNwSe);
        }
    }
    if let (Some(g), Some(p)) = (d.film_ui.pic_drag.clone(), ui.input(|i| i.pointer.latest_pos())) {
        let at = key_beat_at(&g.clip, g.beat);
        let v = |q| g.clip.value(q, at);
        let ops = if g.corner {
            let m = pic.center() + vec2(v(Prop::X) * pic.width(), v(Prop::Y) * pic.height());
            let k = p.distance(m) / g.from.distance(m).max(1.0);
            vec![g.clip.set_value(Prop::Scale, at, v(Prop::Scale) * k)]
        } else {
            // the middle of the frame holds it a little
            let hold = |x: f32, size: f32| if !super::daw::free(ui) && (x * size).abs() < STICK { 0.0 } else { x };
            let by = p - g.from;
            vec![g.clip.set_value(Prop::X, at, hold(v(Prop::X) + by.x / pic.width(), pic.width())), g.clip.set_value(Prop::Y, at, hold(v(Prop::Y) + by.y / pic.height(), pic.height()))]
        };
        d.film_do(&ops);
        if ui.input(|i| i.pointer.any_released()) {
            d.film_ui.pic_drag = None;
        }
    }
    if let Some(c) = sel.and_then(|c| d.project.video.film.clip(c.id)) {
        let (id, moves) = (c.id, c.formulas.keys().any(|q| !matches!(q, Prop::Opacity | Prop::Zoom | Prop::InnerX | Prop::InnerY | Prop::InnerRotate)));
        let q = corners(c, beat, pic);
        let p = ui.painter_at(area);
        // the handles are where it is without its formulas: this is where they put it
        if let Some(r) = moves.then(|| real_corners(d, id, beat, pic)).flatten() {
            p.extend(egui::Shape::dashed_line(&[r[0], r[1], r[2], r[3], r[0]], Stroke::new(lw(1.0), pal::text()), 5.0, 4.0));
        }
        p.add(egui::Shape::closed_line(q.to_vec(), Stroke::new(lw(1.5), pal::accent())));
        for k in q {
            p.rect(Rect::from_center_size(k, vec2(8.0, 8.0)), 0.0, pal::accent(), Stroke::new(lw(1.0), pal::bg_deep()), StrokeKind::Outside);
        }
    }
}

/// The Clip menu of the menu bar.
pub fn menus(app: &mut App, ui: &mut Ui) {
    super::daw::project_menu(app, ui);
    let d = &mut app.daw;
    ui.menu_button("Edit", |ui| {
        if ui.add_enabled(d.can_undo(), egui::Button::new(with_key("Undo", Cmd::Undo))).clicked() {
            d.undo();
        }
        if ui.add_enabled(d.can_redo(), egui::Button::new(with_key("Redo", Cmd::Redo))).clicked() {
            d.redo();
        }
        ui.separator();
        ui.label(RichText::new(format!("Start / end to the playhead: {} / {}", shortcuts::label(Cmd::FilmTrimStart), shortcuts::label(Cmd::FilmTrimEnd))).small().color(pal::text_dim()));
        ui.label(RichText::new(format!("Frame back / forward: {} / {}", shortcuts::label(Cmd::FilmPrevFrame), shortcuts::label(Cmd::FilmNextFrame))).small().color(pal::text_dim()));
        ui.label(RichText::new(format!("Cut before / after: {} / {}", shortcuts::label(Cmd::FilmPrevCut), shortcuts::label(Cmd::FilmNextCut))).small().color(pal::text_dim()));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{Event, Modifiers, PointerButton, RawInput};

    struct Ui1 {
        ctx: egui::Context,
        d: DawState,
        t: f64,
    }

    impl Ui1 {
        /// Two colour clips of 4 beats on one track, at 20 px a beat, snapping to beats.
        fn new() -> Self {
            let mut d = DawState::new();
            (d.px_per_beat, d.snap, d.view_beat) = (20.0, 1.0, 0.0);
            let add = |s: f64| serde_json::from_value::<Op>(serde_json::json!({ "op": "add", "color": [90, 0, 0], "start": s, "len": 4.0 })).unwrap();
            d.film_edit(&[add(0.0), add(4.0)]).unwrap();
            let mut u = Self { ctx: egui::Context::default(), d, t: 0.0 };
            u.frame(vec![]);
            u.frame(vec![]);
            u
        }
        fn frame(&mut self, events: Vec<Event>) -> Vec<(String, egui::Pos2)> {
            self.t += 1.0 / 60.0;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1400.0, 500.0))), time: Some(self.t), events, ..Default::default() };
            let d = &mut self.d;
            let out = self.ctx.run_ui(input, |ui| {
                if !ui.memory(|m| m.focused().is_some()) {
                    edit_keys(d, ui);
                }
                timeline(d, ui)
            });
            out.shapes.iter().filter_map(|cs| if let egui::Shape::Text(ts) = &cs.shape { Some((ts.galley.text().to_string(), ts.visual_bounding_rect().center())) } else { None }).collect()
        }
        /// The screen place of a beat on the track (`up` pixels from the row's middle).
        fn at(&mut self, beat: f64, up: f32) -> egui::Pos2 {
            // the header's name is at the top of its row
            let y = self.frame(vec![]).iter().find(|l| l.0 == "V1").expect("the track's header").1.y;
            pos2(HEAD_W + 8.0 + beat as f32 * 20.0 - 8.0 + self.left(), y + 3.0 - up)
        }
        fn left(&mut self) -> f32 {
            // bar 1's number is 3 px right of beat 0
            let l = self.frame(vec![]);
            let one = l.iter().filter(|l| l.0 == "1").map(|l| l.1.x).fold(f32::INFINITY, f32::min);
            assert!(one.is_finite(), "no ruler: {l:?}");
            one - HEAD_W - 6.0
        }
        fn drag(&mut self, a: egui::Pos2, b: egui::Pos2) {
            let ev = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            self.frame(vec![Event::PointerMoved(a)]);
            self.frame(vec![ev(a, true)]);
            for i in 1..=4 {
                self.frame(vec![Event::PointerMoved(a + (b - a) * (i as f32 / 4.0))]);
            }
            self.frame(vec![ev(b, false)]);
            self.frame(vec![]);
        }
        fn click(&mut self, p: egui::Pos2) {
            let ev = |pressed| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            self.frame(vec![Event::PointerMoved(p)]);
            self.frame(vec![ev(true)]);
            self.frame(vec![ev(false)]);
            self.frame(vec![]);
        }
        fn key(&mut self, key: egui::Key, modifiers: Modifiers) {
            self.frame(vec![Event::ModifiersChanged(modifiers), Event::Key { key, physical_key: None, pressed: true, repeat: false, modifiers }]);
            self.frame(vec![Event::Key { key, physical_key: None, pressed: false, repeat: false, modifiers }, Event::ModifiersChanged(Modifiers::NONE)]);
        }
        fn clips(&self) -> Vec<(f64, f64)> {
            self.d.project.video.film.clips().map(|c| ((c.start * 1e3).round() / 1e3, (c.len * 1e3).round() / 1e3)).collect()
        }
    }

    /// Edits that add tracks in the middle of a frame: a file dropped on the timeline, and
    /// the song picture unpacked from the right-click menu. (The rows were laid out before.)
    #[test]
    fn new_tracks_in_mid_frame() {
        let dir = std::env::temp_dir().join(format!("karvus_film_drop_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("a.png");
        image::RgbaImage::from_pixel(32, 16, image::Rgba([200, 0, 0, 255])).save(&p).unwrap();
        let mut u = Ui1::new();
        let n = u.d.project.video.film.tracks.len();
        // over the clips that are there: it needs a track of its own
        let to = u.at(2.0, 0.0);
        let to = pos2(to.x, 490.0 - FOOT_H);
        let ev = |pressed| Event::PointerButton { pos: to, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
        for _ in 0..2 {
            u.frame(vec![Event::PointerMoved(to), ev(true)]);
            egui::DragAndDrop::set_payload(&u.ctx, p.clone());
            u.frame(vec![Event::PointerMoved(to)]);
            u.frame(vec![ev(false)]);
            u.frame(vec![]);
        }
        let film = &u.d.project.video.film;
        assert!(film.tracks.len() > n, "{} tracks", film.tracks.len());
        assert_eq!(film.clips().filter(|c| c.path() == Some(p.as_path())).count(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Pictures imported from the arrangement, a menu or a list: clips one after another, a
    /// cut-out over what is under it on both compositors, and an answer for what can't be read.
    #[test]
    fn pictures_into_the_video() {
        use crate::video::{compose, gpu, media::Image, snap::VideoSnap};
        let dir = std::env::temp_dir().join(format!("karvus_film_pictures_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // a red disc on nothing
        let (a, b) = (dir.join("a.png"), dir.join("b.QOI"));
        image::RgbaImage::from_fn(160, 90, |x, y| image::Rgba(if (x as f32 - 80.0).hypot(y as f32 - 45.0) < 30.0 { [255, 0, 0, 255] } else { [0, 0, 0, 0] })).save(&a).unwrap();
        std::fs::copy(&a, &b).unwrap();
        let mut d = DawState::new();
        let under = serde_json::from_value::<Op>(serde_json::json!({ "op": "add", "color": [0, 0, 255], "start": 0.0, "len": 16.0 })).unwrap();
        d.film_edit(&[under]).unwrap();
        add_pictures(&mut d, &[a.clone(), b.clone()], 2.0);
        let at = |d: &DawState, p: &PathBuf| d.project.video.film.clips().find(|c| c.path() == Some(p.as_path())).map(|c| (c.start, c.end())).unwrap();
        assert_eq!(at(&d, &a).0, 2.0);
        assert_eq!(at(&d, &b).0, at(&d, &a).1, "one after another");
        assert!(d.status.as_deref().is_some_and(|s| s.starts_with("2 pictures")), "{:?}", d.status);
        let n = d.project.video.film.clips().count();
        add_pictures(&mut d, &[dir.join("logo.svg")], 0.0);
        assert!(d.status.as_deref().is_some_and(|s| s.contains(".svg")), "{:?}", d.status);
        add_pictures(&mut d, &[dir.join("gone.png")], 0.0);
        assert!(d.status.is_some() && d.project.video.film.clips().count() == n);
        // saved, opened and drawn
        let file = dir.join("p.karvus");
        crate::daw::file::save(&mut d, &file).unwrap();
        let mut d = DawState::new();
        crate::daw::file::load(&mut d, &file).unwrap();
        let snap = VideoSnap::build(&d.project);
        let t = d.project.beats_to_secs(3.0);
        let get = |p: &std::path::Path| {
            let s = d.video_cache.get(p, 90, 30.0);
            s.wait();
            Some(s)
        };
        let (w, h) = (320u32, 180u32);
        let look = |i: &Image, who: &str| {
            let px = |x: u32, y: u32| &i.px[((y * w + x) * 4) as usize..][..3];
            assert!(px(160, 90)[0] > 240 && px(160, 90)[2] < 15, "{who}: the disc {:?}", px(160, 90));
            assert!(px(20, 90)[2] > 240 && px(20, 90)[0] < 15, "{who}: what is under it {:?}", px(20, 90));
            // across the edge it goes from one to the other, never dark
            for x in 80..160 {
                let p = px(x, 90);
                assert!(p[0] as u32 + p[2] as u32 > 225, "{who}: a dark rim at {x}: {p:?}");
            }
        };
        let mut i = Image::new(w, h);
        compose::render(&snap, t, &mut i, &get);
        look(&i, "CPU");
        if let Some(g) = gpu::get() {
            let mut i = Image::new(w, h);
            g.render(&snap, t, &mut i, &get).unwrap();
            look(&i, "GPU");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn drag_trim_and_cut() {
        let mut u = Ui1::new();
        let (a, b) = (u.at(6.0, 0.0), u.at(9.0, 0.0));
        u.drag(a, b);
        assert_eq!(u.clips(), vec![(0.0, 4.0), (7.0, 4.0)]);
        // the first clip's end sticks to the second one's start
        let (a, b) = (u.at(3.9, 0.0), u.at(6.8, 0.0));
        u.drag(a, b);
        assert_eq!(u.clips(), vec![(0.0, 7.0), (7.0, 4.0)]);
        u.key(egui::Key::C, Modifiers::NONE);
        assert_eq!(u.d.film_ui.tool, Tool::Cut);
        let p = u.at(3.1, 0.0);
        u.click(p);
        assert_eq!(u.clips(), vec![(0.0, 3.0), (3.0, 4.0), (7.0, 4.0)]);
        // roll the cut, then ripple-trim the first clip
        u.key(egui::Key::N, Modifiers::NONE);
        let (a, b) = (u.at(3.1, 0.0), u.at(5.0, 0.0));
        u.drag(a, b);
        assert_eq!(u.clips(), vec![(0.0, 5.0), (5.0, 2.0), (7.0, 4.0)]);
        u.key(egui::Key::B, Modifiers::NONE);
        let (a, b) = (u.at(4.9, 0.0), u.at(2.0, 0.0));
        u.drag(a, b);
        assert_eq!(u.clips(), vec![(0.0, 2.0), (2.0, 2.0), (4.0, 4.0)]);
    }

    /// The graph editor: points dragged in time and value, handles, new points and none.
    #[test]
    fn graph_points_and_handles() {
        let mut u = Ui1::new();
        let id = u.d.project.video.film.tracks[0].clips[0].id;
        let set = |at: f64, v: f64| serde_json::from_value::<Op>(serde_json::json!({ "op": "set_key", "clip": id, "prop": "opacity", "at": at, "value": v, "ease": "Linear" })).unwrap();
        u.d.film_edit(&[set(0.0, 0.0), set(2.0, 1.0)]).unwrap();
        u.d.film_ui.sel = vec![id];
        u.d.film_ui.graph.open = true;
        let mut t = 0.0;
        // returns the points drawn, by size (points of the curve, then handles)
        let mut frame = |u: &mut Ui1, events: Vec<Event>| {
            t += 1.0 / 60.0;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(900.0, 300.0))), time: Some(t), events, ..Default::default() };
            let d = &mut u.d;
            let out = u.ctx.run_ui(input, |ui| super::super::graph::view(d, ui, HEAD_W));
            let c: Vec<(egui::Pos2, f32)> = out.shapes.iter().filter_map(|s| if let egui::Shape::Circle(c) = &s.shape { Some((c.center, c.radius)) } else { None }).collect();
            c
        };
        let mut drag = |u: &mut Ui1, a: egui::Pos2, b: egui::Pos2| {
            let ev = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            frame(u, vec![Event::PointerMoved(a)]);
            frame(u, vec![ev(a, true)]);
            for i in 1..=4 {
                frame(u, vec![Event::PointerMoved(a + (b - a) * (i as f32 / 4.0))]);
            }
            frame(u, vec![ev(b, false)]);
            frame(u, vec![]);
            frame(u, vec![])
        };
        let keys = |u: &Ui1| u.d.project.video.film.clip(id).unwrap().keys.get(&Prop::Opacity).cloned().unwrap_or_default();
        let c = drag(&mut u, pos2(5.0, 5.0), pos2(5.0, 5.0));
        let pts: Vec<_> = c.iter().filter(|c| c.1 >= 4.5).map(|c| c.0).collect();
        assert_eq!(pts.len(), 2, "{c:?}");
        assert!((pts[1].x - pts[0].x - 40.0).abs() < 0.5 && pts[1].y < pts[0].y);
        // one beat later (it snaps), half as high
        let c = drag(&mut u, pts[1], pos2(pts[1].x + 22.0, (pts[0].y + pts[1].y) / 2.0));
        let k = keys(&u);
        assert!(k.len() == 2 && k[1].at == 3.0 && (k[1].v - 0.5).abs() < 0.02, "{k:?}");
        // it stays chosen: its handle bends the way in
        let h = c.iter().find(|c| c.1 == 4.0).expect("a handle").0;
        drag(&mut u, h, h + vec2(-10.0, -30.0));
        assert!(matches!(keys(&u)[0].ease, Ease::Curve(c) if c[2] < 667 && c[3] > 700), "{:?}", keys(&u));
    }

    /// Keyframes of a 3D scene's objects and shots are numbers for the graph too, in the clip's beats.
    #[test]
    fn scene_keys_in_the_graph() {
        let mut u = Ui1::new();
        let id = u.d.film_edit(&[serde_json::from_value(serde_json::json!({ "op": "add", "start": 8.0, "len": 8.0, "space": {
            "nodes": [{ "id": 5, "name": "Box", "what": "cube", "move": { "keys": { "yaw": [{ "at": 1.0, "v": 10.0 }, { "at": 3.0, "v": 50.0 }] } } }],
            "shots": [{ "at": 0.0 }, { "at": 4.0, "move": { "keys": { "dist": [{ "at": 1.0, "v": 8.0 }] } } }] } })).unwrap()]).unwrap()[0][0];
        let clip = |u: &Ui1| u.d.project.video.film.clip(id).unwrap().clone();
        let at = |u: &Ui1, of| raw_keys(&clip(u), of).unwrap().iter().map(|k| (k.at, k.v)).collect::<Vec<_>>();
        let (yaw, dist) = (KeyOf::Scene(SceneKey::Node(clip(&u).space().unwrap().nodes[0].id, P3::Yaw)), KeyOf::Scene(SceneKey::Shot(1, P3::Dist)));
        assert_eq!((at(&u, yaw), at(&u, dist)), (vec![(1.0, 10.0), (3.0, 50.0)], vec![(5.0, 8.0)]));
        // moved as the graph does it, also after the clip's start was cut away
        for (of, from) in [(yaw, 3.0), (dist, 5.0)] {
            let c = clip(&u);
            u.d.film_edit(&[set_key_op(&c, of, c.start + from + 0.5, Some(20.0), None), drop_key_op(&c, of, c.start + from).unwrap()]).unwrap();
        }
        assert_eq!((at(&u, yaw), at(&u, dist)), (vec![(1.0, 10.0), (3.5, 20.0)], vec![(5.5, 20.0)]));
        u.d.film_edit(&[Op::Trim { clip: id, edge: Edge::Start, to: 9.0, ripple: false }]).unwrap();
        assert_eq!(at(&u, yaw), [(0.0, 10.0), (2.5, 20.0)]);
        let c = clip(&u);
        u.d.film_edit(&[set_key_op(&c, yaw, 11.5, Some(30.0), None)]).unwrap();
        assert_eq!(at(&u, yaw), [(0.0, 10.0), (2.5, 30.0)]);
        // the world's numbers and the shots, moved in time and value in one edit
        let (fog, shots) = (KeyOf::Scene(SceneKey::WorldNum(5)), KeyOf::Scene(SceneKey::Shots));
        let c = clip(&u);
        assert!(raw_keys(&c, fog).is_none(), "the world doesn't change yet");
        let on = c.space().unwrap().from;
        for (b, v) in [(10.0, 0.5), (12.0, 1.0)] {
            let c = clip(&u);
            u.d.film_edit(&[set_key_op(&c, fog, b, Some(v), None)]).unwrap();
        }
        assert_eq!(at(&u, fog), [(1.0, 0.5), (3.0, 1.0)]);
        let c = clip(&u);
        u.d.film_edit(&move_key_ops(&c, fog, 12.0, 13.0, 2.0, Ease::Linear)).unwrap();
        assert_eq!(at(&u, fog), [(1.0, 0.5), (4.0, 2.0)]);
        let (c, was) = (clip(&u), at(&u, shots));
        let last = *was.last().unwrap();
        u.d.film_edit(&move_key_ops(&c, shots, c.start + last.0, c.start + last.0 + 1.0, 0.75, Ease::Hold)).unwrap();
        assert_eq!(at(&u, shots).last(), Some(&(last.0 + 1.0, 0.75)), "{was:?} {on}");
        assert_eq!(at(&u, shots).len(), was.len());
    }

    /// Strokes and pins are drawn in the picture: lines where the pointer went, a pin put down,
    /// moved, moved again later with keyframes, and taken away.
    #[test]
    fn drawing_for_effects() {
        let mut u = Ui1::new();
        let id = u.d.project.video.film.tracks[0].clips[0].id;
        let add = |u: &mut Ui1, lib: &str| u.d.film_edit(&[Op::AddFx { clip: id, kind: VideoFxType::Lib(crate::video::fxlib::LibId::find(lib).unwrap()), params: Default::default(), file: None, files: Default::default() }]).unwrap()[0][0];
        let (paint, puppet) = (add(&mut u, "ec.paint.paint"), add(&mut u, "ec.distort.puppet"));
        u.d.film_ui.sel = vec![id];
        let pic = Rect::from_min_size(pos2(100.0, 50.0), vec2(400.0, 200.0));
        let frame = |u: &mut Ui1, events: Vec<Event>| {
            let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(600.0, 340.0))), events, ..Default::default() };
            let d = &mut u.d;
            let _ = u.ctx.run_ui(input, |ui| on_picture(d, ui, pic));
        };
        let at = |x: f32, y: f32| pic.min + vec2(x * 400.0, y * 200.0);
        let drag = |u: &mut Ui1, a: egui::Pos2, b: egui::Pos2, button| {
            let ev = |pos, pressed| Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE };
            frame(u, vec![Event::PointerMoved(a)]);
            frame(u, vec![ev(a, true)]);
            frame(u, vec![Event::PointerMoved(a + (b - a) * 0.5)]);
            frame(u, vec![Event::PointerMoved(b)]);
            frame(u, vec![ev(b, false)]);
            frame(u, vec![]);
        };
        let marks = |u: &Ui1, fx: u64| u.d.project.video.film.clip(id).unwrap().fx.iter().find(|f| f.id == fx).unwrap().marks.clone();
        use crate::video::marks::MarkKind;
        u.d.film_ui.draw = Some(super::super::filmdraw::Draw::new(id, paint, MarkKind::Paint));
        drag(&mut u, at(0.2, 0.2), at(0.6, 0.4), PointerButton::Primary);
        let m = marks(&u, paint);
        assert!(m.len() == 1 && m[0].points.len() == 3 && (m[0].points[2][0] - 0.6).abs() < 0.01, "{m:?}");
        assert_eq!(u.d.project.video.film.clip(id).unwrap().x, 0.0);
        u.d.film_ui.draw = Some(super::super::filmdraw::Draw::new(id, puppet, MarkKind::Pin));
        drag(&mut u, at(0.5, 0.5), at(0.5, 0.5), PointerButton::Primary);
        drag(&mut u, at(0.5, 0.5), at(0.7, 0.5), PointerButton::Primary);
        let m = marks(&u, puppet);
        assert!(m.len() == 1 && m[0].points == [[0.5, 0.5]] && (m[0].shape(0.0)[0][0] - 0.7).abs() < 0.01, "{m:?}");
        // later, somewhere else
        u.d.film_ui.draw.as_mut().unwrap().animate = true;
        u.d.seek_beat(u.d.project.video.film.clip(id).unwrap().start + 2.0);
        drag(&mut u, at(0.7, 0.5), at(0.3, 0.5), PointerButton::Primary);
        let m = marks(&u, puppet);
        assert!(m[0].keys.len() == 2 && (m[0].shape(0.0)[0][0] - 0.7).abs() < 0.01 && (m[0].shape(2.0)[0][0] - 0.3).abs() < 0.01, "{m:?}");
        drag(&mut u, at(0.3, 0.5), at(0.3, 0.5), PointerButton::Secondary);
        assert!(marks(&u, puppet).is_empty());
        frame(&mut u, vec![Event::Key { key: egui::Key::Escape, physical_key: None, pressed: true, repeat: false, modifiers: Modifiers::NONE }]);
        assert!(u.d.film_ui.draw.is_none());
    }

    /// A mask drawn and changed in the picture: pen, a point, a new one on the line, a round
    /// one and one taken away.
    #[test]
    fn masks_in_the_picture() {
        let mut u = Ui1::new();
        let id = u.d.project.video.film.tracks[0].clips[0].id;
        u.d.film_edit(&[Op::AddMask { clip: id, mask: crate::video::film::MaskFrom::Own(Box::new(crate::video::mask::PathMask { closed: false, ..Default::default() })) }]).unwrap();
        u.d.film_ui.sel = vec![id];
        u.d.film_ui.layers.mask = Some((id, 0));
        u.d.film_ui.layers.pen = true;
        let pic = Rect::from_min_size(pos2(100.0, 50.0), vec2(400.0, 200.0));
        let mut t = 0.0;
        let mut frame = |u: &mut Ui1, events: Vec<Event>| {
            t += 1.0 / 60.0;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(600.0, 340.0))), time: Some(t), events, ..Default::default() };
            let d = &mut u.d;
            let _ = u.ctx.run_ui(input, |ui| on_picture(d, ui, pic));
        };
        let at = |x: f32, y: f32| pic.min + vec2(x * 400.0, y * 200.0);
        let mut press = |u: &mut Ui1, a: egui::Pos2, b: egui::Pos2, button: PointerButton| {
            let ev = |pos, pressed| Event::PointerButton { pos, button, pressed, modifiers: Modifiers::NONE };
            frame(u, vec![Event::PointerMoved(a)]);
            frame(u, vec![ev(a, true)]);
            if a != b {
                frame(u, vec![Event::PointerMoved(a + (b - a) * 0.5)]);
                frame(u, vec![Event::PointerMoved(b)]);
            }
            frame(u, vec![ev(b, false)]);
            // (so the next click isn't a double one)
            for _ in 0..40 {
                frame(u, vec![]);
            }
        };
        let mask = |u: &Ui1| u.d.project.video.film.clip(id).unwrap().masks[0].clone();
        for (x, y) in [(0.2, 0.2), (0.8, 0.2), (0.8, 0.8)] {
            press(&mut u, at(x, y), at(x, y), PointerButton::Primary);
        }
        press(&mut u, at(0.2, 0.8), at(0.2, 0.6), PointerButton::Primary);
        assert!(mask(&u).points.len() == 4 && mask(&u).points[3].oy < -0.15 && !mask(&u).closed, "{:?}", mask(&u));
        press(&mut u, at(0.2, 0.2), at(0.2, 0.2), PointerButton::Primary);
        assert!(mask(&u).closed && !u.d.film_ui.layers.pen && mask(&u).points.len() == 4);
        // a point moves alone, the clip doesn't
        press(&mut u, at(0.8, 0.2), at(0.9, 0.1), PointerButton::Primary);
        let p = mask(&u).points;
        assert!((p[1].x - 0.9).abs() < 0.01 && (p[1].y - 0.1).abs() < 0.01 && p[0].x == 0.2, "{p:?}");
        assert_eq!(u.d.project.video.film.clip(id).unwrap().x, 0.0);
        // on the line, then inside (all of it), then one away
        press(&mut u, at(0.85, 0.45), at(0.95, 0.45), PointerButton::Primary);
        assert_eq!(mask(&u).points.len(), 5);
        press(&mut u, at(0.5, 0.5), at(0.55, 0.5), PointerButton::Primary);
        assert!((mask(&u).points[0].x - 0.25).abs() < 0.01 && mask(&u).points.len() == 5);
        press(&mut u, at(0.25, 0.2), at(0.25, 0.2), PointerButton::Secondary);
        assert_eq!(mask(&u).points.len(), 4);
        // outside of it the clip is picked and moved as ever
        press(&mut u, at(0.05, 0.05), at(0.15, 0.05), PointerButton::Primary);
        assert!((u.d.project.video.film.clip(id).unwrap().x - 0.1).abs() < 0.02);
    }

    /// Working inside a group: edits, undo and saving all know where they are.
    #[test]
    fn inside_a_group() {
        let mut u = Ui1::new();
        let ids: Vec<u64> = u.d.project.video.film.clips().map(|c| c.id).collect();
        u.d.checkpoint();
        let r = u.d.film_do(&[Op::Group { clips: ids.clone(), name: None }]).unwrap().remove(0);
        u.d.checkpoint();
        let saved = crate::daw::file::fingerprint(&u.d);
        let c = u.d.project.video.film.clip(r[0]).unwrap().clone();
        super::super::filmlayers::enter(&mut u.d, &c);
        let comp = u.d.film_ui.comp;
        assert_eq!(comp, Some(r[1]));
        u.d.project.video.film.enter(comp);
        assert_eq!(u.clips(), vec![(0.0, 4.0), (4.0, 4.0)]);
        assert_eq!(crate::daw::file::fingerprint(&u.d), saved, "looking inside changes nothing");
        let p = u.at(2.0, 0.0);
        u.click(p);
        u.key(egui::Key::Delete, Modifiers::NONE);
        assert_eq!(u.clips(), vec![(4.0, 4.0)]);
        u.d.film_do(&[serde_json::from_value(serde_json::json!({ "op": "add", "color": [1, 1, 1], "start": 0, "len": 1 })).unwrap()]).unwrap();
        assert_eq!(u.clips().len(), 2, "a new clip goes where one works");
        assert!(u.d.film_do(&[serde_json::from_value(serde_json::json!({ "op": "add", "comp": r[1], "start": 0 })).unwrap()]).is_none());
        u.d.project.video.film.enter(None);
        assert_eq!(u.clips(), vec![(0.0, 8.0)]);
        assert_eq!(u.d.project.video.film.comp(r[1]).unwrap().tracks.iter().map(|t| t.clips.len()).sum::<usize>(), 2);
        u.d.checkpoint();
        // an undo while inside stays inside
        u.d.project.video.film.enter(comp);
        u.d.undo();
        assert_eq!((u.d.project.video.film.inside, u.clips()), (comp, vec![(0.0, 4.0), (4.0, 4.0)]));
        u.d.project.video.film.enter(None);
        super::super::filmlayers::leave(&mut u.d);
        assert_eq!(u.clips(), vec![(0.0, 8.0)]);
    }

    #[test]
    fn select_delete_and_copy() {
        let mut u = Ui1::new();
        let p = u.at(2.0, 0.0);
        u.click(p);
        assert_eq!(u.d.film_ui.sel.len(), 1);
        u.key(egui::Key::Backspace, Modifiers::SHIFT);
        assert_eq!(u.clips(), vec![(0.0, 4.0)], "the gap closed");
        let (a, b) = (u.at(10.0, 0.0), u.at(1.0, 5.0));
        u.drag(a, b);
        assert_eq!(u.d.film_ui.sel.len(), 1, "boxed");
        u.key(egui::Key::D, Modifiers::COMMAND);
        assert_eq!(u.clips(), vec![(0.0, 4.0), (4.0, 4.0)]);
        u.d.seek_beat(2.0);
        u.key(egui::Key::W, Modifiers::NONE);
        u.d.film_ui.sel.clear();
        u.d.seek_beat(5.0);
        u.key(egui::Key::Q, Modifiers::NONE);
        assert_eq!(u.clips(), vec![(0.0, 4.0), (5.0, 3.0)]);
        // the header's buttons work, and a locked track keeps its clips
        let l = u.frame(vec![]);
        let v1 = l.iter().find(|l| l.0 == "V1").unwrap().1;
        let x = u.left() + HEAD_W;
        // (eye, solo, lock: the eye and the solo switch hide it or the others)
        u.click(pos2(x - 56.0, v1.y));
        assert!(!u.d.project.video.film.tracks[0].visible);
        u.click(pos2(x - 56.0, v1.y));
        u.click(pos2(x - 34.0, v1.y));
        let f = &u.d.project.video.film;
        assert!(f.tracks[0].solo && f.tracks[0].visible && f.shows(&f.tracks[0]));
        u.key(egui::Key::H, Modifiers::ALT);
        assert!(!u.d.project.video.film.tracks[0].solo);
        u.d.film_ui.sel = vec![u.d.project.video.film.tracks[0].clips[0].id];
        u.click(pos2(x - 12.0, v1.y));
        assert!(u.d.project.video.film.tracks[0].locked && u.d.film_ui.sel.is_empty(), "locking lets go");
        let (a, b) = (u.at(2.0, 0.0), u.at(12.0, 0.0));
        u.drag(a, b);
        assert_eq!(u.clips(), vec![(0.0, 4.0), (5.0, 3.0)]);
        // nor can anything select them: a click, a box, the header, all
        u.click(a);
        assert!(u.d.film_ui.sel.is_empty());
        let (c, e) = (u.at(12.0, 0.0), u.at(1.0, 5.0));
        u.drag(c, e);
        assert!(u.d.film_ui.sel.is_empty());
        u.click(v1);
        u.key(egui::Key::A, Modifiers::COMMAND);
        assert!(u.d.film_ui.sel.is_empty());
        // by keys: everything unlocked, then the selected clip's track locked
        u.key(egui::Key::L, Modifiers::COMMAND | Modifiers::SHIFT);
        assert!(!u.d.project.video.film.tracks[0].locked);
        u.click(a);
        assert_eq!(u.d.film_ui.sel.len(), 1);
        u.key(egui::Key::L, Modifiers::COMMAND);
        assert!(u.d.project.video.film.tracks[0].locked && u.d.film_ui.sel.is_empty());
    }

    /// Taller and thinner tracks: the wheel, and clips that still take the mouse when thin.
    #[test]
    fn track_heights() {
        let mut u = Ui1::new();
        let wheel = |u: &mut Ui1, p: egui::Pos2, m: Modifiers, y: f32| {
            u.frame(vec![Event::PointerMoved(p), Event::ModifiersChanged(m)]);
            u.frame(vec![Event::MouseWheel { unit: egui::MouseWheelUnit::Point, delta: vec2(0.0, y), modifiers: m, phase: egui::TouchPhase::Move, source: egui::MouseWheelSource::Wheel }]);
            for _ in 0..30 {
                u.frame(vec![]);
            }
            u.frame(vec![Event::ModifiersChanged(Modifiers::NONE)]);
        };
        let (p, px) = (u.at(2.0, 0.0), u.d.px_per_beat);
        wheel(&mut u, p, Modifiers::ALT, 100.0);
        assert!(u.d.film_ui.row_h > ROW_H * 1.2 && u.d.px_per_beat == px, "{}", u.d.film_ui.row_h);
        let name = u.frame(vec![]).into_iter().find(|l| l.0 == "V1").unwrap().1;
        wheel(&mut u, name, Modifiers::COMMAND, -2000.0);
        assert!(u.d.film_ui.row_h == *ROW_RANGE.start() && u.d.px_per_beat == px, "{}", u.d.film_ui.row_h);
        // (no fade or keyframe handles in the way of a drag)
        let y = u.frame(vec![]).into_iter().find(|l| l.0 == "V1").unwrap().1.y;
        let x = u.left() + HEAD_W;
        u.drag(pos2(x + 120.0, y), pos2(x + 180.0, y));
        assert_eq!(u.clips(), vec![(0.0, 4.0), (7.0, 4.0)]);
        // the wheel over the lanes still zooms time
        wheel(&mut u, pos2(x + 50.0, y), Modifiers::COMMAND, 100.0);
        assert!(u.d.px_per_beat > px && u.d.film_ui.row_h == *ROW_RANGE.start());
        // another project keeps the height
        u.d.clear_history();
        assert_eq!(u.d.film_ui.row_h, *ROW_RANGE.start());
    }

    #[test]
    fn layers_keys_and_the_picture() {
        let mut u = Ui1::new();
        let t = u.d.project.add_track(crate::daw::project::TrackKind::Instrument, "Lead");
        u.d.project.track_mut(t).unwrap().instruments[0].video = Some("color:#ff0000".into());
        let midi = u.d.add_midi_clip(t, 8.0, 4.0).unwrap();
        u.d.selected_clip = None;
        let track = u.d.project.video.film.tracks[0].id;
        let id = u.d.film_edit(&[serde_json::from_value(serde_json::json!({ "op": "add", "notes": t, "start": 8, "len": 8, "track": track, "set": { "w": 0.5, "h": 0.5, "fit": "Cover" } })).unwrap()]).unwrap()[0][0];
        // a double-click on the layer opens the notes that play there
        let p = u.at(10.0, 0.0);
        u.click(p);
        u.click(p);
        assert_eq!((u.d.selected_clip, u.d.film_ui.song), (Some(midi), Some(SongTab::Notes)));
        // dragged in the picture: without keyframes the clip moves for good
        u.d.seek_beat(10.0);
        let pic = Rect::from_min_size(pos2(100.0, 100.0), vec2(320.0, 180.0));
        let drag = |u: &mut Ui1, a: egui::Pos2, b: egui::Pos2| {
            let ev = |pos, pressed| Event::PointerButton { pos, button: PointerButton::Primary, pressed, modifiers: Modifiers::NONE };
            for e in [vec![], vec![Event::PointerMoved(a)], vec![ev(a, true)], vec![Event::PointerMoved(a + (b - a) * 0.5)], vec![Event::PointerMoved(b)], vec![ev(b, false)], vec![]] {
                u.t += 1.0 / 60.0;
                let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1400.0, 500.0))), time: Some(u.t), events: e, ..Default::default() };
                let d = &mut u.d;
                let _ = u.ctx.run_ui(input, |ui| on_picture(d, ui, pic));
            }
        };
        let c = |u: &Ui1| u.d.project.video.film.clip(id).unwrap().clone();
        drag(&mut u, pic.center(), pic.center() + vec2(32.0, 18.0));
        assert!((c(&u).x - 0.1).abs() < 1e-3 && (c(&u).y - 0.1).abs() < 1e-3, "{:?}", (c(&u).x, c(&u).y));
        // with one, it gets another at the playhead
        u.d.film_edit(&[Op::SetKey { clip: id, prop: Prop::X, at: 10.0, value: None, ease: None }]).unwrap();
        u.d.seek_beat(14.0);
        let m = pic.center() + vec2(32.0, 18.0);
        drag(&mut u, m, m + vec2(64.0, 0.0));
        let k = c(&u).keys[&Prop::X].clone();
        assert!(k.len() == 2 && (k[1].at - 6.0).abs() < 1e-3 && (k[1].v - 0.3).abs() < 1e-3, "{k:?}");
        // a corner makes it bigger
        let q = corners(&c(&u), 14.0, pic)[2];
        let mid = pic.center() + vec2(96.0, 18.0);
        drag(&mut u, q, mid + (q - mid) * 1.5);
        assert!((c(&u).scale - 1.5).abs() < 0.02, "{}", c(&u).scale);
        // a keyframe dragged on the timeline
        u.d.film_ui.sel = vec![id];
        let (a, b) = (u.at(14.0, -9.0), u.at(12.0, -9.0));
        u.drag(a, b);
        assert!((c(&u).keys[&Prop::X][1].at - 4.0).abs() < 1e-3, "{:?}", c(&u).keys);
        assert_eq!(c(&u).start, 8.0);
    }

    /// A formula typed in the page: a mistake says so and leaves the one before it.
    #[test]
    fn typing_a_formula() {
        let mut u = Ui1::new();
        let kick = u.d.project.add_track(crate::daw::project::TrackKind::Instrument, "Kick");
        let id = u.d.project.video.film.clips().next().unwrap().id;
        let line = formula_id(id, Prop::X);
        let edit = line.with(("formula", ""));
        let step = |u: &mut Ui1, events: Vec<Event>| -> Vec<String> {
            u.t += 1.0 / 60.0;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(320.0, 1200.0))), time: Some(u.t), events, ..Default::default() };
            let c = u.d.project.video.film.clip(id).unwrap().clone();
            let d = &mut u.d;
            let out = u.ctx.run_ui(input, |ui| clip_props(d, ui, &c));
            assert!(out.shapes.iter().all(|s| s.shape.visual_bounding_rect().right() < 330.0 || !s.shape.visual_bounding_rect().is_finite()), "it fits");
            out.shapes.iter().filter_map(|cs| if let egui::Shape::Text(ts) = &cs.shape { Some(ts.galley.text().to_string()) } else { None }).collect()
        };
        step(&mut u, vec![]);
        u.ctx.data_mut(|d| d.insert_temp(line, true));
        step(&mut u, vec![]);
        u.ctx.memory_mut(|m| m.request_focus(edit));
        step(&mut u, vec![]);
        step(&mut u, vec![Event::Text("value + hit(\"Kick\")".into())]);
        let now = |u: &Ui1| u.d.project.video.film.clip(id).unwrap().formulas.get(&Prop::X).map(|f| f.show(&u.d.project.names()));
        assert_eq!(now(&u).as_deref(), Some("value + hit(\"Kick\")"));
        step(&mut u, vec![Event::Text(" * oops".into())]);
        let l = step(&mut u, vec![]);
        assert!(l.iter().any(|t| t.contains("no value oops")), "{l:?}");
        assert_eq!(now(&u).as_deref(), Some("value + hit(\"Kick\")"));
        // the track gets another name, the formula too
        u.d.project.track_mut(kick).unwrap().name = "Boom".into();
        assert_eq!(now(&u).as_deref(), Some("value + hit(\"Boom\")"));
        assert!(real_corners(&mut u.d, id, 1.0, Rect::from_min_size(pos2(0.0, 0.0), vec2(320.0, 180.0))).is_some());
    }
}
