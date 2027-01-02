pub mod about;
pub mod jsfx;
pub mod color;
pub mod crab;
pub mod daw;
pub mod dialog;
pub mod filepick;
pub mod drums;
pub mod effects;
pub mod keyboard;
pub mod curves;
pub mod kit;
pub mod kit_ui;
pub mod layout;
pub mod debug;
pub mod layouts;
pub mod parts;
pub mod phone;
pub mod picker;
pub mod playkeys;
pub mod plugins;
pub mod rawimport;
pub mod improve;
pub mod sandbox;
pub mod finder;
pub mod hear;
pub mod film;
pub mod filmdraw;
pub mod filmlayers;
pub mod graph;
pub mod fxpanel;
pub mod icons;
pub mod space;
pub mod settings;
pub mod shortcuts;
pub mod stretch;
pub mod theme;
pub mod themes;
pub mod tune;
pub mod touch;
pub mod tutorial;
pub mod tune_clean;
pub mod tune_export;
pub mod waveform;
pub mod widgets;

/// Hover text that also reaches the hint bar: the status line shows the hovered widget's text
/// at once (the tooltip itself still waits).
pub trait HintExt {
    fn hint(self, text: impl Into<egui::WidgetText>) -> Self;
    /// A menu button's menu, open from the start when `KARVUS_MENU` names it (screenshots).
    fn shown_open(self, name: &str) -> Self;
}

impl HintExt for egui::Response {
    fn hint(self, text: impl Into<egui::WidgetText>) -> Self {
        let t = text.into();
        if self.hovered() {
            set_hint(&self.ctx, t.text());
        }
        if phone::on() {
            // (the message over the bar says it; a tooltip would lie under the finger)
            return self;
        }
        self.on_hover_text(t)
    }
    fn shown_open(self, name: &str) -> Self {
        static WANTED: std::sync::LazyLock<Option<String>> = std::sync::LazyLock::new(|| std::env::var("KARVUS_MENU").ok());
        if WANTED.as_deref() == Some(name) {
            let id = egui::Id::NULL.with(("shown_open", name));
            // (once the window has settled)
            let n = self.ctx.data_mut(|d| {
                let n = d.get_temp_mut_or_default::<u32>(id);
                *n += 1;
                *n
            });
            if n < 30 {
                self.ctx.request_repaint();
            }
            if n == 30 {
                egui::Popup::open_id(&self.ctx, egui::Popup::default_response_id(&self));
            }
        }
        self
    }
}

fn hint_id() -> egui::Id {
    egui::Id::NULL.with("karvus_hint")
}

/// Show `text` in the hint bar this frame.
pub fn set_hint(ctx: &egui::Context, text: &str) {
    let n = ctx.cumulative_pass_nr();
    ctx.data_mut(|d| d.insert_temp(hint_id(), (n, text.to_owned())));
}

/// The hint of the widget under the pointer (this frame or the last), first line only.
pub fn current_hint(ctx: &egui::Context) -> Option<String> {
    let (n, t) = ctx.data(|d| d.get_temp::<(u64, String)>(hint_id()))?;
    (n + 1 >= ctx.cumulative_pass_nr() && !t.is_empty()).then(|| t.lines().next().unwrap_or_default().to_owned())
}

/// The status line: the hovered widget's hint, else `msg`.
pub fn status_text(ui: &mut egui::Ui, msg: &str) {
    use theme::pal;
    let r = match current_hint(ui.ctx()) {
        Some(h) => egui::RichText::new(h).color(pal::text()),
        None => egui::RichText::new(msg).color(pal::text_dim()),
    };
    // room for the chips on the right
    let w = ui.available_width() * 0.6;
    ui.scope(|ui| {
        ui.set_max_width(w);
        ui.add(egui::Label::new(r).truncate());
    });
}

/// `w`, or as much as a small screen has room for.
pub fn fit(ui: &egui::Ui, w: f32) -> f32 {
    w.min(ui.ctx().content_rect().width() - 28.0)
}

/// A window of its own (`egui::Window`), before it is shown. On a phone its sizes are left aside:
/// it takes as much of the screen as it needs, in the middle, and stays there. `scroll` unless
/// what is in it fits itself to the room there is.
pub fn place<'a>(w: egui::Window<'a>, ctx: &egui::Context, scroll: bool) -> egui::Window<'a> {
    if !phone::on() {
        return w;
    }
    // (asked first: the context can't be asked while its data is held)
    let frame = ctx.cumulative_frame_nr();
    ctx.data_mut(|d| d.insert_temp(egui::Id::NULL.with("phone_window"), frame));
    fitted(w, ctx, scroll)
}

fn fitted<'a>(w: egui::Window<'a>, ctx: &egui::Context, scroll: bool) -> egui::Window<'a> {
    let r = ctx.content_rect().shrink(4.0);
    w.pivot(egui::Align2::CENTER_CENTER).fixed_pos(r.center()).fixed_size(r.size()).constrain_to(ctx.content_rect()).collapsible(false).vscroll(scroll)
}

/// Is there a window (shown through `place`) over the phone's pages?
pub fn window_open(ctx: &egui::Context) -> bool {
    ctx.data(|d| d.get_temp::<u64>(egui::Id::NULL.with("phone_window"))).is_some_and(|n| n + 1 >= ctx.cumulative_frame_nr())
}

/// On a phone: was "back" meant for this window? (Not for a text field, a menu or a question
/// over it, which close first.) Ask once a frame, before it is drawn.
pub fn back(ctx: &egui::Context) -> bool {
    phone::on()
        && ctx.memory(|m| m.focused().is_none() && m.top_modal_layer().is_none())
        && !egui::Popup::is_any_open(ctx)
        && ctx.input_mut(|i| i.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
}

/// A row that wraps on a phone.
pub fn wrapped<R>(ui: &mut egui::Ui, add: impl FnOnce(&mut egui::Ui) -> R) -> egui::InnerResponse<R> {
    if phone::on() { ui.horizontal_wrapped(add) } else { ui.horizontal(add) }
}

/// A folder for display: the home folder shown as `~`.
pub fn home_short(p: &std::path::Path) -> String {
    match p.strip_prefix(crate::platform::home()) {
        Ok(r) if r.as_os_str().is_empty() => "~".into(),
        Ok(r) => format!("~{}{}", std::path::MAIN_SEPARATOR, r.display()),
        Err(_) => p.display().to_string(),
    }
}

/// The rect a floating window may move within: past the left, right and bottom edges of the
/// screen, like a tiling compositor's windows, but never above the top, and always leaving
/// part of the title bar on screen to grab it back. It is worked out from the window's size on
/// the last frame (`id` is the window's id); a window not shown yet stays on screen.
pub fn window_bounds(ctx: &egui::Context, id: egui::Id) -> egui::Rect {
    /// How much of the window stays on screen: across, and down from its top (the title bar).
    const KEEP_X: f32 = 80.0;
    const KEEP_Y: f32 = 34.0;
    let screen = ctx.content_rect();
    if phone::on() {
        return screen;
    }
    let Some(r) = ctx.memory(|m| m.area_rect(id)) else { return screen };
    let out_x = (r.width() - KEEP_X).max(0.0);
    let out_y = (r.height() - KEEP_Y).max(0.0);
    egui::Rect::from_min_max(egui::pos2(screen.left() - out_x, screen.top()), egui::pos2(screen.right() + out_x, screen.bottom() + out_y))
}

#[cfg(test)]
mod tests {
    use egui::{pos2, vec2, Event, PointerButton, RawInput, Rect};

    /// Whatever a window asks for and holds, on a phone all of it is on the screen, and what is
    /// too long for that scrolls.
    #[test]
    fn windows_fit_a_phone() {
        for screen in [vec2(412.0, 860.0), vec2(860.0, 412.0), vec2(360.0, 640.0)] {
            for lines in [3, 200] {
                let ctx = egui::Context::default();
                let screen = Rect::from_min_size(egui::Pos2::ZERO, screen);
                let mut got = Rect::NOTHING;
                for _ in 0..4 {
                    let _ = ctx.run_ui(RawInput { screen_rect: Some(screen), ..Default::default() }, |ui| {
                        let w = egui::Window::new("Test").default_size([1000.0, 640.0]).min_size([700.0, 360.0]).default_pos([300.0, 300.0]);
                        let r = super::fitted(w, ui.ctx(), true).show(ui.ctx(), |ui| {
                            for i in 0..lines {
                                ui.label(format!("Line {i}"));
                            }
                        });
                        got = r.unwrap().response.rect;
                    });
                }
                assert!(screen.contains_rect(got), "{got:?} in {screen:?}");
                assert!(lines == 3 || got.height() > screen.height() - 40.0, "{got:?} in {screen:?}");
            }
        }
    }

    /// A window dragged by its title bar goes past the bottom and side edges of the screen,
    /// but its title bar stays on screen, and it never goes above the top.
    #[test]
    fn windows_go_past_the_screen_edges() {
        let screen = Rect::from_min_size(egui::Pos2::ZERO, vec2(1000.0, 700.0));
        let ctx = egui::Context::default();
        let id = egui::Id::NULL.with("test_window");
        let mut t = 0.0;
        let mut run = |events: Vec<Event>| {
            t += 1.0 / 60.0;
            let input = RawInput { screen_rect: Some(screen), time: Some(t), events, ..Default::default() };
            let mut rect = Rect::NOTHING;
            let _ = ctx.run_ui(input, |ui| {
                let r = egui::Window::new("Test")
                    .id(id)
                    .default_rect(Rect::from_min_size(pos2(300.0, 200.0), vec2(400.0, 300.0)))
                    .constrain_to(super::window_bounds(ui.ctx(), id))
                    .show(ui.ctx(), |ui| ui.allocate_space(vec2(380.0, 260.0)));
                rect = r.unwrap().response.rect;
            });
            rect
        };
        for _ in 0..5 {
            run(vec![]);
        }
        // Title bar a little below the window's top edge.
        let start = run(vec![]);
        let mut drag = |from: egui::Pos2, to: egui::Pos2| {
            run(vec![Event::PointerMoved(from)]);
            run(vec![Event::PointerButton { pos: from, button: PointerButton::Primary, pressed: true, modifiers: Default::default() }]);
            for i in 1..=20 {
                run(vec![Event::PointerMoved(from + (to - from) * (i as f32 / 20.0))]);
            }
            run(vec![Event::PointerButton { pos: to, button: PointerButton::Primary, pressed: false, modifiers: Default::default() }]);
            run(vec![])
        };
        let grab = pos2(start.center().x, start.top() + 10.0);
        let r = drag(grab, pos2(grab.x + 2000.0, grab.y + 2000.0));
        assert!(r.bottom() > screen.bottom() + 100.0, "goes off the bottom: {r:?}");
        assert!(r.right() > screen.right() + 100.0, "goes off the right: {r:?}");
        assert!(r.top() <= screen.bottom() - 30.0, "title bar stays on screen: {r:?}");
        assert!(r.left() <= screen.right() - 60.0, "part of it stays on screen: {r:?}");
        // And back up: never above the top.
        let grab = pos2(r.left() + 30.0, r.top() + 10.0);
        let r = drag(grab, pos2(grab.x - 3000.0, grab.y - 3000.0));
        assert!(r.top() >= screen.top() - 0.5, "never above the top: {r:?}");
        assert!(r.right() >= screen.left() + 60.0, "part of it stays on screen: {r:?}");
        assert!(r.left() < screen.left() - 100.0, "goes off the left: {r:?}");
    }
}
