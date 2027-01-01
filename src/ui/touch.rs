//! Fingers instead of a mouse, for the phone layout. What egui makes of touches by itself (the
//! first finger is a mouse button, down at once) would draw a note whenever two fingers start
//! to zoom, so `Fingers` waits until it knows what is meant:
//!
//! - a tap is a click; a finger that moves drags from where it went down
//! - on empty ground of a view (`canvas`, less what can be dragged: `block`) it moves the view
//! - in a list of things to drag (`list`), up and down scrolls and sideways drags
//! - held still, it is a right-click
//! - two fingers move the view, or zoom: across, or up and down when one is above the other
//!   (the piano roll's keys), as Alt with the wheel does
//! - on keys that sound (`instant`), a finger counts at once
//!
//! The editors see mouse events and wheel turns as ever. Switches on the screen (`Hold`) stand
//! for Ctrl and Shift, and for drawing on empty ground.

use egui::{Context, Event, Modifiers, MouseWheelUnit, PointerButton, Pos2, RawInput, Rect, TouchId, TouchPhase, Vec2};
use std::cell::RefCell;
use std::collections::VecDeque;

/// How far a finger may slip and still be a tap (points).
const SLIP: f32 = 9.0;
/// How long held still is a right-click (seconds).
const LONG: f64 = 0.45;

/// How far apart two taps may be and still be a double-click (seconds): fingers are slower than
/// a mouse.
const DOUBLE: f64 = 0.45;
/// And how far apart they may land (points).
const NEAR: f32 = 28.0;

/// The switches on the screen.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Hold {
    /// Ctrl: draw a box to select, drag out copies.
    pub select: bool,
    /// Shift: off the grid, and add to what is selected.
    pub free: bool,
    /// One finger draws on empty ground instead of moving the view.
    pub draw: bool,
}

impl Hold {
    fn modifiers(self) -> Modifiers {
        Modifiers { ctrl: self.select, command: self.select, shift: self.free, ..Modifiers::NONE }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum State {
    #[default]
    Idle,
    /// Down, but not known yet what for.
    Waiting { id: TouchId, at: Pos2, since: f64 },
    Drag { id: TouchId, last: Pos2 },
    /// One finger moves the view.
    Pan { id: TouchId, last: Pos2 },
    /// Two fingers: where their middle and distance were, and what it turned out to be.
    Two { a: TouchId, b: TouchId, mid: Pos2, dist: f32, upright: bool, zoom: Option<bool> },
    /// Done with; the other fingers still have to leave.
    Over,
}

#[derive(Default)]
struct Fingers {
    /// Where each finger is, and where it went down.
    down: Vec<(TouchId, Pos2, Pos2)>,
    state: State,
    out: VecDeque<Event>,
    /// The modifiers egui was last told.
    told: Modifiers,
    /// The last tap, for the second one of a double tap; and whether that has just come.
    tap: Option<(f64, Pos2)>,
    double: bool,
    /// Held long enough, as of the last frame.
    held: bool,
}

impl Fingers {
    fn button(&mut self, pos: Pos2, button: PointerButton, pressed: bool) {
        self.out.push_back(Event::PointerButton { pos, button, pressed, modifiers: self.told });
    }

    fn wheel(&mut self, delta: Vec2) {
        self.out.push_back(Event::MouseWheel { unit: MouseWheelUnit::Point, delta, phase: TouchPhase::Move, source: egui::MouseWheelSource::Trackpad, modifiers: Modifiers::NONE });
    }

    fn tell(&mut self, m: Modifiers) {
        if m != self.told {
            self.told = m;
            self.out.push_back(Event::ModifiersChanged(m));
        }
    }

    fn at(&self, id: TouchId) -> Option<Pos2> {
        self.down.iter().find(|f| f.0 == id).map(|f| f.1)
    }

    fn touch(&mut self, id: TouchId, phase: TouchPhase, pos: Pos2, now: f64, hold: Hold, marks: &Marks) {
        match phase {
            TouchPhase::Start => {
                self.down.retain(|f| f.0 != id);
                self.down.push((id, pos, pos));
                match self.state {
                    State::Idle => {
                        self.out.push_back(Event::PointerMoved(pos));
                        if marks.instant.iter().any(|r| r.contains(pos)) {
                            self.button(pos, PointerButton::Primary, true);
                            self.state = State::Drag { id, last: pos };
                        } else {
                            self.state = State::Waiting { id, at: pos, since: now };
                        }
                    }
                    State::Waiting { id: first, at, .. } => {
                        let d = pos - at;
                        let mid = at + d * 0.5;
                        self.state = State::Two { a: first, b: id, mid, dist: d.length(), upright: d.y.abs() > 2.0 * d.x.abs(), zoom: None };
                        self.out.push_back(Event::PointerMoved(mid));
                    }
                    _ => {}
                }
            }
            TouchPhase::Move => {
                if let Some(f) = self.down.iter_mut().find(|f| f.0 == id) {
                    f.1 = pos;
                }
                match self.state {
                    State::Waiting { id: i, at, .. } if i == id && at.distance(pos) > SLIP => {
                        let d = pos - at;
                        let scrolls = d.y.abs() > d.x.abs() && marks.list.iter().any(|r| r.contains(at));
                        if scrolls || (!hold.draw && !hold.select && marks.moves(at)) {
                            self.state = State::Pan { id, last: pos };
                            self.wheel(pos - at);
                        } else {
                            // (from where it went down, not from where it was noticed)
                            self.button(at, PointerButton::Primary, true);
                            self.out.push_back(Event::PointerMoved(pos));
                            self.state = State::Drag { id, last: pos };
                        }
                    }
                    State::Drag { id: i, .. } if i == id => {
                        self.out.push_back(Event::PointerMoved(pos));
                        self.state = State::Drag { id, last: pos };
                    }
                    State::Pan { id: i, last } if i == id => {
                        self.wheel(pos - last);
                        self.state = State::Pan { id, last: pos };
                    }
                    State::Two { a, b, mid, dist, upright, zoom } if id == a || id == b => {
                        let (Some(p), Some(q)) = (self.at(a), self.at(b)) else { return };
                        let (m, d) = (p + (q - p) * 0.5, p.distance(q).max(20.0));
                        let kind = zoom.or(if (d - dist.max(20.0)).abs() > 14.0 {
                            Some(true)
                        } else if m.distance(mid) > SLIP {
                            Some(false)
                        } else {
                            None
                        });
                        let Some(z) = kind else { return };
                        if z {
                            if upright {
                                self.tell(Modifiers::ALT);
                            }
                            self.out.push_back(Event::Zoom((d / dist.max(20.0)).clamp(0.5, 2.0)));
                        } else {
                            self.wheel(m - mid);
                        }
                        self.state = State::Two { a, b, mid: m, dist: d, upright, zoom: kind };
                    }
                    _ => {}
                }
            }
            TouchPhase::End | TouchPhase::Cancel => {
                self.down.retain(|f| f.0 != id);
                let mine = match self.state {
                    State::Waiting { id: i, at, .. } if i == id => {
                        if phase == TouchPhase::End {
                            // (egui wants both in the same place)
                            let first = self.tap.take().filter(|t| now - t.0 < DOUBLE && t.1.distance(at) < NEAR);
                            self.double = first.is_some();
                            let at = first.map_or(at, |t| t.1);
                            if !self.double {
                                self.tap = Some((now, at));
                            }
                            self.out.push_back(Event::PointerMoved(at));
                            self.button(at, PointerButton::Primary, true);
                            self.button(at, PointerButton::Primary, false);
                        }
                        true
                    }
                    // (a cancelled drag ends where it was: a button must never stay down)
                    State::Drag { id: i, last } if i == id => {
                        self.button(if phase == TouchPhase::End { pos } else { last }, PointerButton::Primary, false);
                        true
                    }
                    State::Pan { id: i, .. } => i == id,
                    State::Two { a, b, .. } => a == id || b == id,
                    _ => false,
                };
                if mine {
                    self.out.push_back(Event::PointerGone);
                    self.state = State::Over;
                }
                if self.down.is_empty() {
                    if self.state == State::Over {
                        self.out.push_back(Event::PointerGone);
                    }
                    self.state = State::Idle;
                }
            }
        }
    }

    /// The events of one frame: one press or release at most, as the editors look at each.
    fn frame(&mut self, now: f64, hold: Hold) -> Vec<Event> {
        // (only in the frame after: when one took long, the finger may have left in the meantime)
        let held = std::mem::take(&mut self.held);
        if let State::Waiting { at, since, .. } = self.state {
            self.held = now - since >= LONG;
            if self.held && held {
                self.button(at, PointerButton::Secondary, true);
                self.button(at, PointerButton::Secondary, false);
                self.state = State::Over;
            }
        }
        // (moving the view isn't meant by the switches)
        let want = match self.state {
            State::Two { zoom: Some(true), upright: true, .. } => Modifiers::ALT,
            State::Two { .. } | State::Pan { .. } => Modifiers::NONE,
            _ => hold.modifiers(),
        };
        let mut v = Vec::new();
        if self.out.iter().all(|e| !matches!(e, Event::PointerButton { .. })) || self.told != want {
            let before = self.out.len();
            self.tell(want);
            if self.out.len() > before {
                // before what it is meant for
                let e = self.out.pop_back().unwrap();
                v.push(e);
                for e in &mut self.out {
                    if let Event::PointerButton { modifiers, .. } = e {
                        *modifiers = want;
                    }
                }
            }
        }
        while let Some(e) = self.out.pop_front() {
            let last = matches!(e, Event::PointerButton { .. });
            v.push(e);
            if last {
                break;
            }
        }
        v
    }
}

/// Places on the screen, as drawn in the last frame.
#[derive(Clone, Default)]
struct Marks {
    /// A finger there counts at once: keys that sound.
    instant: Vec<Rect>,
    /// Views that can be moved with one finger, and what in them is dragged instead.
    canvas: Vec<Rect>,
    block: Vec<Rect>,
    /// Lists of things that can be dragged out: up and down scrolls, sideways drags.
    list: Vec<Rect>,
}

impl Marks {
    fn moves(&self, p: Pos2) -> bool {
        self.canvas.iter().any(|r| r.contains(p)) && !self.block.iter().any(|r| r.contains(p))
    }
}

#[derive(Default)]
struct Touch {
    fingers: Fingers,
    marks: Marks,
    next: Marks,
    hold: Hold,
}

thread_local! {
    static T: RefCell<Touch> = RefCell::default();
}

/// Keys that sound are drawn here: no waiting for what a finger means.
pub fn instant(r: Rect) {
    T.with(|t| t.borrow_mut().next.instant.push(r));
}

/// A view that one finger moves, where nothing else is (`block`).
pub fn canvas(r: Rect) {
    T.with(|t| t.borrow_mut().next.canvas.push(r));
}

/// A list whose rows can be dragged somewhere: up and down scrolls it, sideways takes a row.
pub fn list(r: Rect) {
    T.with(|t| t.borrow_mut().next.list.push(r));
}

/// Something in a canvas that a finger drags.
pub fn block(r: Rect) {
    T.with(|t| t.borrow_mut().next.block.push(r));
}

/// All fingers on the screen that went down inside `r`, and where they are now.
pub fn fingers(r: Rect) -> Vec<Pos2> {
    T.with(|t| t.borrow().fingers.down.iter().filter(|f| r.contains(f.2)).map(|f| f.1).collect())
}

pub fn hold() -> Hold {
    T.with(|t| t.borrow().hold)
}

pub fn set_hold(h: Hold) {
    T.with(|t| t.borrow_mut().hold = h);
}

/// Before each frame: put what the fingers mean in the place of the touches.
pub fn input(ctx: &Context, raw: &mut RawInput) {
    let now = raw.time.unwrap_or_else(|| ctx.input(|i| i.time) + raw.predicted_dt as f64);
    T.with(|t| {
        let t = &mut *t.borrow_mut();
        t.marks = std::mem::take(&mut t.next);
        let touched = raw.events.iter().any(|e| matches!(e, Event::Touch { .. }));
        if touched || t.fingers.state != State::Idle {
            // (what egui-winit made of the first finger)
            raw.events.retain(|e| !matches!(e, Event::PointerMoved(_) | Event::PointerButton { .. } | Event::PointerGone));
        }
        let mut first = false;
        for e in &raw.events {
            if let Event::Touch { id, phase, pos, .. } = e {
                first |= !ctx.input(|i| i.has_touch_screen());
                t.fingers.touch(*id, *phase, *pos, now, t.hold, &t.marks);
            }
        }
        // egui learns once that there is a touch screen (lists then scroll by dragging), but not
        // of the fingers: it would zoom and right-click by itself on top
        let mut kept = false;
        raw.events.retain_mut(|e| match e {
            Event::Touch { phase, .. } if first && !kept => {
                kept = true;
                *phase = TouchPhase::Cancel;
                true
            }
            Event::Touch { .. } => false,
            _ => true,
        });
        raw.events.extend(t.fingers.frame(now, t.hold));
        // (a slow phone may draw the second click long after the tap)
        ctx.options_mut(|o| o.input_options.max_double_click_delay = if t.fingers.double { 5.0 } else { DOUBLE });
        if !t.fingers.out.is_empty() {
            ctx.request_repaint();
        } else if let State::Waiting { since, .. } = t.fingers.state {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64((since + LONG - now).max(0.005)));
        }
    });
}

/// Is Karvus used with fingers?
pub fn used(ctx: &Context) -> bool {
    super::phone::on() || ctx.input(|i| i.has_touch_screen())
}

/// The way out of the text field at `field` (None: nothing is typed into), at the end of a frame: a tap anywhere else, or
/// the "Done" button over the keyboard.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub fn leave_field(ctx: &Context, field: Option<Rect>) {
    let id = egui::Id::NULL.with("touch_typing_in");
    let Some(field) = field else {
        ctx.data_mut(|d| d.remove::<Option<egui::Id>>(id));
        return;
    };
    let now = ctx.memory(|m| m.focused());
    let was = ctx.data(|d| d.get_temp::<Option<egui::Id>>(id)).flatten();
    ctx.data_mut(|d| d.insert_temp(id, now));
    let at = ctx.content_rect().right_bottom() - egui::vec2(8.0, 8.0);
    let done = egui::Area::new(egui::Id::NULL.with("touch_done")).order(egui::Order::Tooltip).pivot(egui::Align2::RIGHT_BOTTOM).fixed_pos(at);
    let done = done.show(ctx, |ui| ui.add(egui::Button::new("Done").min_size(egui::vec2(76.0, 42.0))).clicked()).inner;
    // (a tap that just opened this field was elsewhere, too)
    // (`field` is only as large as the text in it, which may be nothing)
    let field = now.and_then(|id| ctx.read_response(id)).map_or(field, |r| r.rect.union(field));
    let elsewhere = ctx.input(|i| i.pointer.any_click() && i.pointer.interact_pos().is_some_and(|p| !field.expand(6.0).contains(p)));
    if let Some(f) = now.filter(|f| was == Some(*f) && (done || elsewhere)) {
        ctx.memory_mut(|m| m.surrender_focus(f));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use egui::{pos2, vec2};

    struct Hand(Fingers, Marks, Hold, f64);
    impl Hand {
        fn new() -> Self {
            Self(Fingers::default(), Marks::default(), Hold::default(), 0.0)
        }
        fn go(&mut self, id: u64, phase: TouchPhase, x: f32, y: f32) -> Vec<Event> {
            self.3 += 0.016;
            self.0.touch(TouchId(id), phase, pos2(x, y), self.3, self.2, &self.1);
            self.0.frame(self.3, self.2)
        }
        fn rest(&mut self) -> Vec<Vec<Event>> {
            let mut v = Vec::new();
            while !self.0.out.is_empty() {
                v.push(self.0.frame(self.3, self.2));
            }
            v
        }
    }
    fn buttons(v: &[Event]) -> Vec<(PointerButton, bool, Pos2)> {
        v.iter().filter_map(|e| if let Event::PointerButton { button, pressed, pos, .. } = e { Some((*button, *pressed, *pos)) } else { None }).collect()
    }
    use PointerButton::{Primary, Secondary};
    use TouchPhase::{Cancel, End, Move, Start};

    #[test]
    fn a_tap_is_a_click() {
        let mut h = Hand::new();
        assert!(buttons(&h.go(1, Start, 50.0, 50.0)).is_empty(), "not known yet");
        assert!(buttons(&h.go(1, Move, 54.0, 50.0)).is_empty(), "a finger never lies still");
        // press and release in frames of their own
        assert_eq!(buttons(&h.go(1, End, 54.0, 50.0)), [(Primary, true, pos2(50.0, 50.0))]);
        let r = h.rest();
        assert_eq!(buttons(&r[0]), [(Primary, false, pos2(50.0, 50.0))]);
        assert!(r.iter().flatten().any(|e| matches!(e, Event::PointerGone)));
        assert_eq!(h.0.state, State::Idle);
    }

    #[test]
    fn a_drag_starts_where_the_finger_went_down() {
        let mut h = Hand::new();
        h.go(1, Start, 50.0, 50.0);
        assert_eq!(buttons(&h.go(1, Move, 80.0, 50.0)), [(Primary, true, pos2(50.0, 50.0))]);
        assert!(h.rest().iter().flatten().any(|e| *e == Event::PointerMoved(pos2(80.0, 50.0))));
        // a second finger doesn't disturb it, and a cancelled one lets go
        assert!(h.go(2, Start, 200.0, 50.0).is_empty());
        assert_eq!(buttons(&h.go(1, Cancel, 0.0, 0.0)), [(Primary, false, pos2(80.0, 50.0))]);
        h.rest();
        h.go(2, End, 200.0, 50.0);
        assert_eq!(h.0.state, State::Idle);
    }

    #[test]
    fn held_still_is_a_right_click() {
        let mut h = Hand::new();
        h.go(1, Start, 50.0, 50.0);
        h.3 += LONG;
        assert!(h.0.frame(h.3, h.2).is_empty(), "the finger may have left already");
        let v = h.0.frame(h.3, h.2);
        assert_eq!(buttons(&v), [(Secondary, true, pos2(50.0, 50.0))]);
        assert_eq!(buttons(&h.rest().concat()), [(Secondary, false, pos2(50.0, 50.0))]);
        assert!(buttons(&h.go(1, End, 50.0, 50.0)).is_empty(), "no click after it");
    }

    /// A frame that took long: that the finger left is only heard after it.
    #[test]
    fn a_tap_in_a_slow_frame_is_no_right_click() {
        let mut h = Hand::new();
        h.go(1, Start, 50.0, 50.0);
        h.3 += LONG + 0.1;
        assert!(h.0.frame(h.3, h.2).is_empty());
        assert_eq!(buttons(&h.go(1, End, 50.0, 50.0)), [(Primary, true, pos2(50.0, 50.0))]);
        h.rest();
        // the next one waits as well
        h.go(1, Start, 150.0, 50.0);
        h.3 += LONG;
        assert!(h.0.frame(h.3, h.2).is_empty());
    }

    #[test]
    fn two_fingers_zoom_or_move_and_never_press() {
        for (dx, dy, zoom) in [(30.0, 0.0, true), (0.0, 0.0, false)] {
            let mut h = Hand::new();
            h.2.select = true;
            let mut all = h.go(1, Start, 100.0, 100.0);
            all.extend(h.go(2, Start, 200.0, 100.0));
            for i in 1..=6 {
                let f = i as f32;
                all.extend(h.go(2, Move, 200.0 + if zoom { dx * f } else { 0.0 }, 100.0 + if zoom { dy } else { 10.0 * f }));
                all.extend(h.go(1, Move, 100.0, 100.0 + if zoom { 0.0 } else { 10.0 * f }));
            }
            all.extend(h.go(1, End, 100.0, 100.0));
            all.extend(h.go(2, End, 200.0, 100.0));
            all.extend(h.rest().concat());
            assert!(buttons(&all).is_empty());
            let z: f32 = all.iter().filter_map(|e| if let Event::Zoom(z) = e { Some(*z) } else { None }).product();
            let moved: Vec2 = all.iter().filter_map(|e| if let Event::MouseWheel { delta, .. } = e { Some(*delta) } else { None }).fold(Vec2::ZERO, |a, b| a + b);
            assert_eq!(z > 1.5, zoom, "{z}");
            assert_eq!(moved.y > 30.0, !zoom, "{moved:?}");
            assert_eq!(h.0.state, State::Idle);
            // the switch counts again afterwards
            h.0.frame(h.3, h.2);
            assert!(h.0.told.ctrl);
        }
    }

    #[test]
    fn fingers_above_each_other_zoom_the_keys() {
        let mut h = Hand::new();
        h.go(1, Start, 100.0, 100.0);
        h.go(2, Start, 100.0, 200.0);
        let v = h.go(2, Move, 100.0, 260.0);
        assert!(v.contains(&Event::ModifiersChanged(Modifiers::ALT)), "{v:?}");
        assert!(v.iter().any(|e| matches!(e, Event::Zoom(z) if *z > 1.2)));
        h.go(2, End, 100.0, 260.0);
        h.go(1, End, 100.0, 100.0);
        h.rest();
        h.0.frame(h.3, h.2);
        assert!(h.0.told.is_none());
    }

    #[test]
    fn switches_and_keys_that_sound() {
        let mut h = Hand::new();
        h.1.block.push(Rect::from_min_size(pos2(150.0, 0.0), vec2(50.0, 300.0)));
        h.1.canvas.push(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 300.0)));
        h.1.instant.push(Rect::from_min_size(pos2(300.0, 0.0), vec2(50.0, 300.0)));
        h.go(1, Start, 100.0, 100.0);
        let v = h.go(1, Move, 100.0, 140.0);
        assert!(buttons(&v).is_empty() && v.iter().any(|e| matches!(e, Event::MouseWheel { delta, .. } if delta.y == 40.0)), "empty ground moves the view: {v:?}");
        h.go(1, End, 100.0, 140.0);
        h.rest();
        // what lies in it is dragged
        h.go(1, Start, 170.0, 100.0);
        assert_eq!(buttons(&h.go(1, Move, 170.0, 140.0)).len(), 1);
        h.go(1, End, 170.0, 140.0);
        h.rest();
        // with a switch on it drags as ever, with Ctrl, and Ctrl comes before the press
        h.2.select = true;
        h.go(1, Start, 400.0, 100.0);
        let mut v = h.go(1, Move, 440.0, 100.0);
        v.extend(h.rest().concat());
        assert!(v.iter().any(|e| matches!(e, Event::PointerButton { pressed: true, modifiers, .. } if modifiers.command)), "{v:?}");
        h.go(1, End, 440.0, 100.0);
        h.rest();
        assert_eq!(buttons(&h.go(1, Start, 320.0, 100.0)).len(), 1, "a key sounds at once");
    }

    #[test]
    fn lists_scroll_and_let_go_of_rows_sideways() {
        for (dx, dy, drags) in [(4.0, 40.0, 0), (40.0, 4.0, 1)] {
            let mut h = Hand::new();
            h.1.list.push(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 300.0)));
            h.go(1, Start, 100.0, 100.0);
            assert_eq!(buttons(&h.go(1, Move, 100.0 + dx, 100.0 + dy)).len(), drags);
        }
    }

    /// A name being typed (which asks for the keyboard as long as it is there) is left by a tap
    /// elsewhere and by "Done".
    #[test]
    fn fields_can_be_left() {
        for (x, y) in [(150.0, 200.0), (260.0, 370.0)] {
            let ctx = Context::default();
            let (mut now, mut name, mut left) = (0.0, String::from("a"), false);
            let mut frame = |touch: Option<TouchPhase>| {
                now += 0.05;
                let events = touch.into_iter().map(|phase| Event::Touch { device_id: egui::TouchDeviceId(1), id: TouchId(7), phase, pos: pos2(x, y), force: None }).collect();
                let mut raw = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 400.0))), time: Some(now), events, ..Default::default() };
                input(&ctx, &mut raw);
                let _ = ctx.run_ui(raw, |ui| {
                    if !left {
                        let r = ui.add(egui::TextEdit::singleline(&mut name));
                        if r.lost_focus() { left = true } else { r.request_focus() }
                    }
                    let f = ui.ctx().output(|o| o.ime.as_ref().map(|i| i.rect));
                    leave_field(ui.ctx(), f);
                });
                left
            };
            assert!(!(0..5).any(|_| frame(None)));
            frame(Some(Start));
            frame(Some(End));
            assert!((0..5).any(|_| frame(None)), "a tap at {x}, {y}");
        }
    }

    /// The same field opens again after it was left, and stays when it is tapped while typing.
    #[test]
    fn fields_open_again() {
        let ctx = Context::default();
        let (mut now, mut name) = (0.0, String::from("abc"));
        let mut frame = |touch: Option<(TouchPhase, f32, f32)>| {
            now += 0.05;
            let events = touch.into_iter().map(|(phase, x, y)| Event::Touch { device_id: egui::TouchDeviceId(1), id: TouchId(7), phase, pos: pos2(x, y), force: None }).collect();
            let mut raw = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 400.0))), time: Some(now), events, ..Default::default() };
            input(&ctx, &mut raw);
            let mut typing = false;
            let _ = ctx.run_ui(raw, |ui| {
                ui.add_sized(vec2(200.0, 40.0), egui::TextEdit::singleline(&mut name));
                let f = ui.ctx().output_mut(|o| o.ime.take());
                typing = f.is_some();
                leave_field(ui.ctx(), f.map(|i| i.rect));
            });
            typing
        };
        let mut tap = |x: f32, y: f32| {
            frame(Some((Start, x, y)));
            frame(Some((End, x, y)));
            (0..12).map(|_| frame(None)).last().unwrap()
        };
        for round in 0..3 {
            assert!(tap(30.0, 20.0), "opens, round {round}");
            assert!(tap(180.0, 32.0), "stays, round {round}");
            assert!(!tap(150.0, 250.0), "leaves, round {round}");
        }
    }

    /// Two quick taps are a double-click, however few frames a slow phone draws in the meantime.
    #[test]
    fn two_taps_are_a_double_click() {
        for (dt, together) in [(0.016, false), (0.05, false), (0.12, false), (0.05, true)] {
            let ctx = Context::default();
            let (mut now, mut double) = (0.0, 0);
            let mut frame = |t: &[(TouchPhase, f32, f32)]| {
                now += dt;
                let events = t.iter().map(|&(phase, x, y)| Event::Touch { device_id: egui::TouchDeviceId(1), id: TouchId(7), phase, pos: pos2(x, y), force: None }).collect();
                let mut raw = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 400.0))), time: Some(now), events, ..Default::default() };
                input(&ctx, &mut raw);
                let _ = ctx.run_ui(raw, |ui| {
                    let (_, r) = ui.allocate_exact_size(vec2(200.0, 200.0), egui::Sense::click_and_drag());
                    double += r.double_clicked() as i32;
                });
            };
            frame(&[]);
            if together {
                frame(&[(Start, 50.0, 50.0), (End, 50.0, 50.0), (Start, 64.0, 58.0), (End, 64.0, 58.0)]);
            } else {
                frame(&[(Start, 50.0, 50.0), (End, 50.0, 50.0)]);
                frame(&[]);
                frame(&[(Start, 64.0, 58.0), (End, 64.0, 58.0)]);
            }
            (0..8).for_each(|_| frame(&[]));
            assert_eq!(double, 1, "frames of {dt} s, together: {together}");
        }
    }

    /// Real touches through egui: a tap clicks a button once, a finger held on it is a
    /// right-click, and a list scrolls under a finger.
    #[test]
    fn egui_understands() {
        let ctx = Context::default();
        let mut now = 0.0;
        let mut frame = |events: Vec<(TouchPhase, f32, f32)>| {
            now += 0.05;
            let events = events.into_iter().map(|(phase, x, y)| Event::Touch { device_id: egui::TouchDeviceId(1), id: TouchId(7), phase, pos: pos2(x, y), force: None }).collect();
            let mut raw = RawInput { screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(300.0, 400.0))), time: Some(now), events, ..Default::default() };
            input(&ctx, &mut raw);
            let mut got = (0, 0, 0.0);
            let _ = ctx.run_ui(raw, |ui| {
                let r = ui.add_sized(vec2(200.0, 60.0), egui::Button::new("x"));
                got.0 += r.clicked() as i32;
                got.1 += r.secondary_clicked() as i32;
                got.2 = egui::ScrollArea::vertical().show(ui, |ui| ui.allocate_space(vec2(100.0, 2000.0))).state.unclamped_offset().y;
            });
            got
        };
        let mut run = |steps: Vec<Vec<(TouchPhase, f32, f32)>>| steps.into_iter().map(&mut frame).fold((0, 0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1, b.2));
        run(vec![vec![], vec![]]);
        let still = || (0..5).map(|_| vec![]).collect::<Vec<_>>();
        let mut tap = vec![vec![(Start, 60.0, 40.0)], vec![(End, 60.0, 40.0)]];
        tap.extend(still());
        assert_eq!(run(tap), (1, 0, 0.0));
        let mut long = vec![vec![(Start, 60.0, 40.0)]];
        long.extend((0..15).map(|_| vec![]));
        long.push(vec![(End, 60.0, 40.0)]);
        long.extend(still());
        assert_eq!(run(long), (0, 1, 0.0));
        let mut drag = vec![vec![(Start, 60.0, 300.0)]];
        drag.extend((1..10).map(|i| vec![(Move, 60.0, 300.0 - 15.0 * i as f32)]));
        drag.push(vec![(End, 60.0, 165.0)]);
        drag.extend(still());
        let r = run(drag);
        assert!(r.0 == 0 && r.1 == 0 && r.2 > 80.0, "{r:?}");
    }
}
