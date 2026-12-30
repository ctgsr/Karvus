//! The dock: panels as tabs along the bottom of the arrangement (or filling its place, when
//! maximised). A tab dragged up out of the dock becomes a floating window; a floating window
//! dropped by its title bar on the tab row goes back into the dock.

use crate::ui::HintExt as _;
use crate::ui::layouts::{self, Edge};
use crate::ui::theme::*;
use crate::app::App;
use crate::daw::{Win, Windows};
use egui::{vec2, Id, Rect, RichText, Sense, Ui};

/// Height of the tab row.
pub const TAB_H: f32 = 26.0;

/// Where the tab row was drawn this frame (floating windows dropped on it are docked).
fn tab_row_id() -> Id {
    Id::NULL.with("karvus_dock_tabs")
}

/// Where a window taken out of the dock first appears (the pointer, when dragged out).
pub fn float_at_id(w: Win) -> Id {
    Id::NULL.with(("karvus_float_at", w as usize))
}

pub fn tab_row_rect(ctx: &egui::Context) -> Option<Rect> {
    ctx.data(|d| d.get_temp(tab_row_id()))
}

/// The dock along the bottom. Call before the central panel.
pub fn bottom(app: &mut App, ui: &mut Ui) {
    if app.daw.windows.tabs().is_empty() {
        return;
    }
    let open = app.daw.windows.dock_open;
    let max = open && app.daw.windows.dock_max;
    if max {
        return;
    }
    let edge = app.daw.windows.edge;
    let place = place(app);
    if !open {
        // (folded, it is a row of tabs: beside the arrangement that would be a column)
        let edge = if edge == Edge::Top { Edge::Top } else { Edge::Bottom };
        backdrop::panel(ui, layouts::edge("daw_dock_tabs", edge).resizable(false), backdrop::Place::Dock, pal::bg(), MARGIN, |ui| tab_row(&mut app.daw.windows, ui));
        return;
    }
    let panel = layouts::edge("daw_dock", edge).resizable(true);
    let panel = if matches!(edge, Edge::Left | Edge::Right) {
        let full = ui.available_width();
        panel.default_size((full * 0.45).clamp(300.0, 1000.0)).size_range(300.0..=(full - 300.0).max(340.0))
    } else {
        let full = ui.available_height();
        panel.default_size((full * 0.5).clamp(220.0, 540.0)).size_range(TAB_H + 80.0..=(full - 80.0).max(TAB_H + 120.0))
    };
    backdrop::panel(ui, panel, place, pal::bg(), MARGIN, |ui| contents(app, ui));
}

/// The dock in place of the arrangement (maximised). Returns false when it isn't maximised.
pub fn central(app: &mut App, ui: &mut Ui) -> bool {
    let w = &app.daw.windows;
    if !(w.dock_open && w.dock_max && !w.tabs().is_empty()) {
        return false;
    }
    let place = place(app);
    backdrop::central(ui, place, pal::bg(), MARGIN, |ui| contents(app, ui));
    true
}

const MARGIN: egui::Margin = egui::Margin::symmetric(6, 4);

/// What the theme calls the panel shown in the dock.
fn place(app: &App) -> backdrop::Place {
    if app.daw.windows.tab == Win::Mixer { backdrop::Place::Mixer } else { backdrop::Place::Dock }
}

fn contents(app: &mut App, ui: &mut Ui) {
    tab_row(&mut app.daw.windows, ui);
    ui.add_space(2.0);
    let tab = app.daw.windows.tab;
    let body = ui.available_rect_before_wrap();
    crate::ui::tutorial::mark(ui.ctx(), crate::ui::tutorial::Spot::Panel(tab), body);
    if ui.input(|i| i.pointer.any_pressed() && i.pointer.press_origin().is_some_and(|p| body.contains(p))) {
        app.daw.windows.focus = tab;
    }
    ui.push_id(("dock_body", tab as usize), |ui| {
        ui.set_min_size(body.size());
        super::panel_body(app, ui, tab);
    });
}

/// The tabs, then the dock's own buttons on the right.
pub fn tab_row(ws: &mut Windows, ui: &mut Ui) {
    let tabs = ws.tabs();
    let (open, max, cur) = (ws.dock_open, ws.dock_max, ws.tab);
    let dragging_window = ui.ctx().data(|d| d.get_temp::<bool>(Id::NULL.with("karvus_window_dragging"))).unwrap_or(false);
    let mut pop_out: Option<(Win, Option<egui::Pos2>)> = None;
    // the row never asks for more width than there is: the dock's buttons sit at the right,
    // the tabs scroll sideways in what's left (a wide row would widen the whole dock)
    let full = ui.available_rect_before_wrap();
    let rect = Rect::from_min_size(full.min, vec2(full.width(), TAB_H));
    ui.allocate_rect(rect, Sense::hover());
    let mut buttons = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::right_to_left(egui::Align::Center)));
    {
        let ui = &mut buttons;
            ui.spacing_mut().item_spacing.x = 4.0;
            if open {
                if ui.small_button("Hide").hint("Fold the dock down to its tabs").clicked() {
                    ws.dock_open = false;
                }
                if ui.small_button(if max { "Restore" } else { "Maximise" }).hint(format!("The dock fills the arrangement's place ({})", crate::ui::shortcuts::label(crate::ui::shortcuts::Cmd::DockMax))).clicked() {
                    ws.dock_max = !max;
                }
                if Windows::dockable(cur) && ui.small_button("Pop out").hint("Show this panel in its own window (drag a window's title bar onto these tabs to dock it again)").clicked() {
                    pop_out = Some((cur, None));
                }
            } else if ui.small_button("Show").hint("Open the dock").clicked() {
                ws.dock_open = true;
            }
            if dragging_window {
                ui.label(RichText::new("Drop here to dock").small().color(pal::accent()));
            }
    }
    let used = buttons.min_rect().width();
    let tabs_rect = Rect::from_min_max(rect.min, egui::pos2((rect.right() - used - 8.0).max(rect.left() + 40.0), rect.bottom()));
    let mut tui = ui.new_child(egui::UiBuilder::new().max_rect(tabs_rect).layout(egui::Layout::left_to_right(egui::Align::Center)));
    tui.set_clip_rect(tabs_rect.intersect(ui.clip_rect()));
    egui::ScrollArea::horizontal().id_salt("dock_tabs_scroll").scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden).auto_shrink([false, true]).show(&mut tui, |ui| {
        ui.horizontal(|ui| {
            ui.set_min_height(TAB_H);
            ui.spacing_mut().item_spacing.x = 2.0;
                for w in &tabs {
                    let on = open && *w == cur;
                    let text = RichText::new(w.title()).color(if on { crate::ui::color::polarity_text(pal::text()) } else { pal::text() });
                    let b = egui::Button::new(text).fill(if on { pal::text() } else { pal::bg_raised() }).min_size(vec2(0.0, TAB_H - 4.0)).sense(Sense::click_and_drag());
                    let r = ui.add(b).hint(format!("{} ({}). Click: show / hide. Drag it out of the dock: its own window", w.title(), crate::ui::shortcuts::label(w.cmd())));
                    if r.clicked() {
                        if on {
                            ws.dock_open = false;
                        } else {
                            ws.show(*w);
                        }
                    }
                    if r.dragged() {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::Grabbing);
                    }
                    if r.drag_stopped() {
                        let pos = ui.input(|i| i.pointer.latest_pos());
                        let row_top = r.rect.top();
                        // (a dock elsewhere: anywhere well away from the tabs)
                        if pos.is_some_and(|p| if ws.edge == Edge::Bottom { p.y < row_top - 30.0 } else { !rect.expand(40.0).contains(p) }) {
                            pop_out = Some((*w, pos));
                        }
                    }
                }
        });
    });
    if dragging_window {
        ui.painter().rect_stroke(rect.expand(1.0), cr(3.0), egui::Stroke::new(lw(1.5), pal::accent()), egui::StrokeKind::Outside);
    }
    ui.ctx().data_mut(|d| d.insert_temp(tab_row_id(), rect));
    if let Some((w, pos)) = pop_out {
        if let Some(p) = pos {
            ui.ctx().data_mut(|d| d.insert_temp(float_at_id(w), p - vec2(60.0, 12.0)));
        }
        ws.float(w);
    }
}

#[cfg(test)]
mod tests {
    use crate::daw::{Win, Windows};

    /// Docked panels show as the dock's tab; floating them and docking them again keeps
    /// them open, and the dock picks another tab when its shown one leaves.
    #[test]
    fn dock_and_float_round_trip() {
        let mut w = Windows::new();
        assert!(w.is_docked(Win::PianoRoll) && !w.is_docked(Win::Preview) && !w.is_docked(Win::Render));
        // the Preview and Render always float, also when old settings list them as docked
        w.dock(Win::Preview);
        w.set_docked(&["Preview".into(), "Render".into(), "PianoRoll".into()]);
        assert!(!w.is_docked(Win::Preview) && !w.is_docked(Win::Render) && w.is_docked(Win::PianoRoll));
        w = Windows::new();
        w.show(Win::PianoRoll);
        assert!(w.is_open(Win::PianoRoll) && !w.is_open(Win::Devices), "one tab at a time");
        assert_eq!(w.focus, Win::PianoRoll);
        w.toggle(Win::PianoRoll);
        assert!(!w.is_open(Win::PianoRoll) && !w.dock_open, "toggling the shown tab folds the dock");
        w.show(Win::PianoRoll);
        w.float(Win::PianoRoll);
        assert!(!w.is_docked(Win::PianoRoll) && w.is_open(Win::PianoRoll) && w.raise == Some(Win::PianoRoll));
        assert!(w.is_docked(w.tab), "the dock shows another of its tabs");
        w.dock(Win::Mixer);
        assert!(w.is_docked(Win::Mixer) && w.is_open(Win::Mixer) && !w.open[Win::Mixer as usize]);
        w.dock(Win::Preview);
        assert!(!w.is_docked(Win::Preview), "the video Preview stays a window");
        w.dock(Win::Render);
        assert!(!w.is_docked(Win::Render), "the Render dialog stays a window");
        // settings round trip
        let names = w.docked_names();
        let mut v = Windows::new();
        v.set_docked(&names);
        assert_eq!(v.docked, w.docked);
        // a layout saved before the Session panel: it takes its default place in the dock,
        // and the panels the old layout left out float
        let mut v = Windows::new();
        v.set_docked(&["Devices".into(), "PianoRoll".into()]);
        assert!(v.is_docked(Win::Session) && v.is_docked(Win::PianoRoll) && !v.is_docked(Win::Mixer));
        // floated in a new layout: it stays floating
        v.float(Win::Session);
        let names = v.docked_names();
        let mut u = Windows::new();
        u.set_docked(&names);
        assert!(!u.is_docked(Win::Session) && !u.is_docked(Win::Mixer) && u.is_docked(Win::Devices));
        // nothing docked: the dock closes
        for t in w.tabs() {
            w.float(t);
        }
        assert!(w.tabs().is_empty() && !w.dock_open);
    }

    /// A tab dragged up out of the dock becomes a floating window; a click on a tab shows it
    /// (headless egui on the tab row).
    #[test]
    fn drag_a_tab_out_of_the_dock() {
        use egui::{pos2, vec2, Event, PointerButton, RawInput, Rect};
        let mut ws = Windows::new();
        let ctx = egui::Context::default();
        let mut t = 0.0;
        let mut run = |ws: &mut Windows, events: Vec<Event>| {
            t += 1.0 / 60.0;
            let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1400.0, 900.0))), time: Some(t), events, ..Default::default() };
            let _ = ctx.run_ui(input, |ui| {
                ui.add_space(600.0);
                super::tab_row(ws, ui);
            });
        };
        for _ in 0..3 {
            run(&mut ws, vec![]);
        }
        let row = super::tab_row_rect(&ctx).expect("tab row drawn");
        let press = |p: egui::Pos2, down: bool| Event::PointerButton { pos: p, button: PointerButton::Primary, pressed: down, modifiers: Default::default() };
        // click along the row until the Mixer tab shows
        let mut grab = None;
        for x in (row.left() as i32 + 4..row.left() as i32 + 700).step_by(10) {
            let p = pos2(x as f32, row.center().y);
            run(&mut ws, vec![Event::PointerMoved(p), press(p, true)]);
            run(&mut ws, vec![press(p, false)]);
            if ws.dock_open && ws.tab == Win::Mixer {
                grab = Some(p);
                break;
            }
        }
        let p = grab.expect("clicking the Mixer tab shows it");
        let to = pos2(p.x + 40.0, p.y - 300.0);
        run(&mut ws, vec![Event::PointerMoved(p)]);
        run(&mut ws, vec![press(p, true)]);
        for k in 1..=12 {
            run(&mut ws, vec![Event::PointerMoved(p + (to - p) * (k as f32 / 12.0))]);
        }
        run(&mut ws, vec![press(to, false)]);
        run(&mut ws, vec![]);
        assert!(!ws.is_docked(Win::Mixer), "dragged out of the dock");
        assert!(ws.is_open(Win::Mixer), "and open in its own window");
        assert!(ctx.data(|d| d.get_temp::<egui::Pos2>(super::float_at_id(Win::Mixer))).is_some(), "placed where it was dropped");
    }

    /// In a narrow dock the tab row keeps to the width it has (it used to push the dock
    /// wider, under the side panels, with its buttons drawn over the tabs).
    #[test]
    fn tab_row_fits_a_narrow_dock() {
        use egui::{pos2, vec2, RawInput, Rect};
        let mut ws = Windows::new();
        let ctx = egui::Context::default();
        for f in 0..3 {
            let input = RawInput { screen_rect: Some(Rect::from_min_size(egui::Pos2::ZERO, vec2(1400.0, 900.0))), time: Some(f as f64 / 60.0), ..Default::default() };
            let _ = ctx.run_ui(input, |ui| {
                let area = Rect::from_min_size(pos2(100.0, 500.0), vec2(320.0, 300.0));
                let mut child = ui.new_child(egui::UiBuilder::new().max_rect(area).layout(egui::Layout::top_down(egui::Align::Min)));
                super::tab_row(&mut ws, &mut child);
                let used = child.min_rect();
                assert!(used.right() <= area.right() + 0.5, "row is {used:?}, room {area:?}");
            });
        }
        let row = super::tab_row_rect(&ctx).unwrap();
        assert!(row.width() <= 320.5, "{row:?}");
    }
}
