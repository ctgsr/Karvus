//! Moving the clips of a scene by hand: what a drag in the picture does to a grid, without any UI,
//! so that the Scenes page and the Preview do the same. Places are in points on the screen.

use crate::video::model::{Grid, Slot};
use egui::{pos2, vec2, Pos2, Rect, Vec2};

/// How near (points) an edge must come to be caught.
const CATCH: f32 = 8.0;
/// How near to a cell, as a share of its size, a clip from the grid must come.
const CELL_CATCH: f32 = 0.35;
/// No side gets smaller than this by a drag.
const SMALLEST: f32 = 8.0;

/// What a drag took hold of.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Grab {
    Move,
    /// From the upper left, clockwise.
    Corner(usize),
    /// Left, top, right, bottom.
    Side(usize),
    Turn,
    /// Nothing: a place for a new clip, from this cell on.
    Draw(u32, u32),
}

impl Grab {
    /// Which way the moving edges lie from the middle.
    pub fn toward(self) -> Vec2 {
        match self {
            Grab::Corner(k) => [vec2(-1.0, -1.0), vec2(1.0, -1.0), vec2(1.0, 1.0), vec2(-1.0, 1.0)][k % 4],
            Grab::Side(k) => [vec2(-1.0, 0.0), vec2(0.0, -1.0), vec2(1.0, 0.0), vec2(0.0, 1.0)][k % 4],
            _ => Vec2::ZERO,
        }
    }
}

/// A drag in the picture.
pub struct Drag {
    /// The picture it is in (there can be two).
    pub owner: egui::Id,
    pub grab: Grab,
    pub slot: usize,
    /// The grid as it was: every frame starts from it, and Escape goes back to it.
    pub start: Grid,
    pub from: Pos2,
    pub last: Pos2,
    /// How far it went (less than the pointer, while that is slowed down).
    pub by: Vec2,
}

/// Where things are on the screen, and what may catch.
pub struct Stage<'a> {
    /// The whole picture, and the part of it the edited layer covers.
    pub pic: Rect,
    pub area: Rect,
    pub snap: bool,
    /// The clips that don't move.
    pub others: &'a [Rect],
}

/// Lines something was caught by.
pub type Guides = [Option<f32>; 2];

/// Where a slot shows, before it is turned.
pub fn shown(g: &Grid, s: &Slot, area: Rect) -> Rect {
    let r = s.roam.apply(g.slot_rect_in(s, [area.left(), area.top(), area.right(), area.bottom()]));
    Rect::from_min_max(pos2(r[0], r[1]), pos2(r[2], r[3]))
}

pub fn corners(r: Rect, degrees: f32) -> [Pos2; 4] {
    let rot = egui::emath::Rot2::from_angle(degrees.to_radians());
    [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom()].map(|p| r.center() + rot * (p - r.center()))
}

pub fn inside(r: Rect, degrees: f32, p: Pos2) -> bool {
    r.contains(r.center() + egui::emath::Rot2::from_angle(-degrees.to_radians()) * (p - r.center()))
}

/// `r` as fractions of the area.
pub fn to_box(r: Rect, area: Rect) -> [f32; 4] {
    let (w, h) = (area.width().max(1e-3), area.height().max(1e-3));
    [(r.left() - area.left()) / w, (r.top() - area.top()) / h, (r.right() - area.left()) / w, (r.bottom() - area.top()) / h]
}

/// An angle between -180 and 180.
pub fn turned(a: f32) -> f32 {
    let a = a.rem_euclid(360.0);
    if a > 180.0 { a - 360.0 } else { a }
}

impl Stage<'_> {
    /// An eighth of a cell on the screen.
    fn unit(&self, g: &Grid) -> Vec2 {
        vec2(self.area.width() / g.cols.max(1) as f32, self.area.height() / g.rows.max(1) as f32) / 8.0
    }

    /// Where a place in the grid is, with the gap `s` has there.
    fn at(&self, g: &Grid, s: &Slot, cells: [u32; 4]) -> Rect {
        let mut s = Slot { free: None, roam: Default::default(), ..*s };
        s.set_cells(cells);
        shown(g, &s, self.area)
    }

    /// The place in the grid, by its steps, where `s` would show at `r`.
    fn exact(&self, g: &Grid, s: &Slot, r: Rect) -> Option<[u32; 4]> {
        let (u, step) = (self.unit(g), g.step() as f32);
        let mut out = [0; 4];
        for axis in 0..2 {
            let n = ([g.cols, g.rows][axis] * 8) as f32;
            // (the gap is the same on both sides, and smaller than half a step for what fits)
            let o = g.around(s, [r.left(), r.top(), r.right(), r.bottom()]);
            let size = (((o[axis + 2] - o[axis]) / u[axis] / step).round().max(1.0) * step).min(n);
            let at = ((r.center()[axis] - self.area.min[axis]) / u[axis] - size * 0.5) / step;
            let at = (at.round() * step).clamp(0.0, n - size);
            (out[axis], out[axis + 2]) = (at as u32, size as u32);
        }
        let x = self.at(g, s, out);
        ((x.min - r.min).abs().max_elem() < 0.75 && (x.max - r.max).abs().max_elem() < 0.75).then_some(out)
    }

    /// The lines that can catch, across (0) or down (1).
    fn lines(&self, g: &Grid, s: &Slot, axis: usize) -> Vec<f32> {
        let of = |r: &Rect| [r.min[axis], r.center()[axis], r.max[axis]];
        let mut out: Vec<f32> = [self.pic, self.area].iter().chain(self.others).flat_map(of).collect();
        let (n, step) = ([g.cols, g.rows][axis] * 8, g.step());
        for k in (0..n).step_by(step as usize) {
            let c = self.at(g, s, if axis == 0 { [k, 0, step, step] } else { [0, k, step, step] });
            out.extend([c.min[axis], c.max[axis]]);
        }
        out
    }
}

/// The nearest of `lines` to one of `at`: how far, and the line.
fn catch(lines: &[f32], at: &[f32], within: f32) -> Option<(f32, f32)> {
    at.iter().flat_map(|a| lines.iter().map(move |l| (l - a, *l))).filter(|x| x.0.abs() <= within).min_by(|a, b| a.0.abs().total_cmp(&b.0.abs()))
}

/// The grid after the drag so far.
pub fn apply(d: &Drag, now: Pos2, by_steps: bool, st: &Stage) -> (Grid, Guides) {
    let mut g = d.start.clone();
    let mut guides = [None, None];
    let Some(s) = d.start.slots.get(d.slot).copied() else { return (g, guides) };
    let r0 = shown(&g, &s, st.area);
    let turn = s.roam.rotate;
    match d.grab {
        Grab::Draw(..) => return (g, guides),
        Grab::Turn => {
            let angle = |p: Pos2| (p - r0.center()).angle().to_degrees();
            let mut a = turned(turn + angle(now) - angle(d.from));
            if by_steps {
                a = turned((a / 15.0).round() * 15.0);
            } else if st.snap {
                let near = (a / 45.0).round() * 45.0;
                if (a - near).abs() < 3.0 {
                    a = turned(near);
                }
            }
            g.slots[d.slot].roam.rotate = a;
            return (g, guides);
        }
        _ if d.by == Vec2::ZERO => return (g, guides),
        _ => {}
    }
    // a clip of the grid goes from step to step, a little of the way free
    let home = s.cells().filter(|_| (s.roam.x, s.roam.y, s.roam.scale) == (0.0, 0.0, 1.0));
    if let Some(c) = home.filter(|_| st.snap).and_then(|h| stepped(&g, d, h, turn, st)) {
        // onto a clip that fills just this place: they trade
        if d.grab == Grab::Move && home != Some(c) {
            if let Some(o) = (0..g.slots.len()).rev().find(|i| *i != d.slot && g.slots[*i].cells() == Some(c)) {
                g.slots[o].set_cells(home.unwrap_or(c));
            }
        }
        g.slots[d.slot].set_cells(c);
        return (g, guides);
    }
    let mut r = if d.grab == Grab::Move {
        let mut r = r0.translate(d.by);
        if st.snap && st.exact(&g, &s, r).is_none() {
            for axis in 0..2 {
                let at = if turn == 0.0 { vec![r.min[axis], r.center()[axis], r.max[axis]] } else { vec![r.center()[axis]] };
                if let Some((by, line)) = catch(&st.lines(&g, &s, axis), &at, CATCH) {
                    r = r.translate(if axis == 0 { vec2(by, 0.0) } else { vec2(0.0, by) });
                    guides[axis] = Some(line);
                }
            }
        }
        r
    } else {
        sized(&g, &s, d, r0, turn, st, &mut guides)
    };
    // (never lost outside the picture)
    let keep = st.pic.expand(-SMALLEST);
    r = r.translate(vec2((keep.left() - r.right()).max(0.0) + (keep.right() - r.left()).min(0.0), (keep.top() - r.bottom()).max(0.0) + (keep.bottom() - r.top()).min(0.0)));
    match st.exact(&g, &s, r).filter(|_| st.snap) {
        Some(c) => g.slots[d.slot].set_cells(c),
        None => {
            let b = g.around(&s, to_box(r, st.area));
            g.slots[d.slot].set_free(b);
        }
    }
    (g, guides)
}

/// Where a clip at `home` in the grid goes, if the drag came near enough to a place on its steps.
fn stepped(g: &Grid, d: &Drag, home: [u32; 4], turn: f32, st: &Stage) -> Option<[u32; 4]> {
    if d.grab != Grab::Move && turn != 0.0 {
        return None;
    }
    let (u, step) = (st.unit(g), g.step() as f32);
    let way = d.grab.toward();
    let mut out = home;
    for axis in 0..2 {
        let n = ([g.cols, g.rows][axis] * 8) as f32;
        let (at, size) = (home[axis] as f32, home[axis + 2] as f32);
        let by = d.by[axis] / u[axis];
        let near = |x: f32, lo: f32, hi: f32| {
            let to = ((x / step).round() * step).clamp(lo.min(hi), hi);
            ((to - x).abs() <= step * CELL_CATCH || x < lo || x > hi).then_some(to)
        };
        if d.grab == Grab::Move {
            let x = at + by;
            // (past the edge it is free as well)
            let to = near(x, 0.0, (n - size).max(0.0)).filter(|t| (t - x).abs() <= step * CELL_CATCH)?;
            out[axis] = to as u32;
        } else if way[axis] > 0.0 {
            out[axis + 2] = (near(at + size + by, at + 1.0, n)? - at).max(1.0) as u32;
        } else if way[axis] < 0.0 {
            let to = near(at + by, 0.0, at + size - 1.0)?;
            (out[axis], out[axis + 2]) = (to as u32, (at + size - to).max(1.0) as u32);
        }
    }
    Some(out)
}

/// A corner keeps the shape and a side stretches it; what is opposite stays where it is.
fn sized(g: &Grid, s: &Slot, d: &Drag, r0: Rect, turn: f32, st: &Stage, guides: &mut Guides) -> Rect {
    let way = d.grab.toward();
    let rot = egui::emath::Rot2::from_angle(turn.to_radians());
    let by = rot.inverse() * d.by;
    let size0 = r0.size().max(Vec2::splat(1.0));
    let corner = matches!(d.grab, Grab::Corner(_));
    let fixed = r0.center() - way * size0 * 0.5;
    let free = size0 + way * by;
    // the shape kept: how far along its diagonal the corner went
    let k = if corner { (1.0 + (by * way).dot(size0) / size0.length_sq()).max((SMALLEST / size0.x).max(SMALLEST / size0.y)) } else { 1.0 };
    let mut size = if corner { size0 * k } else { free.max(Vec2::splat(SMALLEST).min(size0)) };
    if st.snap && turn == 0.0 {
        // where the moving edges would go by themselves, and what catches them there
        let caught = |axis: usize, size: f32, within: f32| {
            (way[axis] != 0.0).then(|| catch(&st.lines(g, s, axis), &[fixed[axis] + way[axis] * size], within)).flatten().map(|(_, line)| ((line - fixed[axis]) * way[axis], line)).filter(|c| c.0 >= SMALLEST)
        };
        let got = [caught(0, size.x, CATCH), caught(1, size.y, CATCH)];
        if corner {
            // one of the two: both would change the shape
            let off = |a: usize| got[a].map_or(f32::INFINITY, |c| (c.0 - size[a]).abs());
            let a = if off(0) <= off(1) { 0 } else { 1 };
            if let Some((s, line)) = got[a] {
                size = size0 * (s / size0[a]);
                guides[a] = Some(line);
            }
        } else {
            for a in 0..2 {
                if let Some((s, line)) = got[a] {
                    size[a] = s;
                    guides[a] = Some(line);
                }
            }
        }
    }
    // (turned, what is opposite stays where it is on the screen)
    let middle = r0.center() + rot * ((size - size0) * way * 0.5);
    Rect::from_center_size(middle, size)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIC: Rect = Rect { min: Pos2 { x: 100.0, y: 50.0 }, max: Pos2 { x: 700.0, y: 350.0 } };

    fn grid(gap: f32) -> Grid {
        Grid { cols: 3, rows: 3, gap, gap_each: true, sub: 1, slots: vec![Slot::new(1, 0, 0, 1, 1), Slot::new(2, 1, 1, 1, 1)] }
    }

    fn go(g: &Grid, slot: usize, grab: Grab, by: Vec2, snap: bool) -> (Grid, Guides) {
        let others: Vec<Rect> = g.slots.iter().enumerate().filter(|(i, _)| *i != slot).map(|(_, s)| shown(g, s, PIC)).collect();
        let d = Drag { owner: egui::Id::NULL, grab, slot, start: g.clone(), from: pos2(0.0, 0.0), last: pos2(0.0, 0.0), by };
        apply(&d, pos2(0.0, 0.0), false, &Stage { pic: PIC, area: PIC, snap, others: &others })
    }

    /// Cells are 200 x 100 here.
    #[test]
    fn from_cell_to_cell() {
        for gap in [0.0, 0.2] {
            let g = grid(gap);
            // near a cell: into it, and the grid's own numbers again
            let (n, _) = go(&g, 0, Grab::Move, vec2(430.0, 20.0), true);
            assert_eq!(n.slots[0], Slot::new(1, 2, 0, 1, 1), "gap {gap}");
            // onto another: they trade places
            let (n, _) = go(&g, 0, Grab::Move, vec2(180.0, 110.0), true);
            assert_eq!((n.slots[0].cells(), n.slots[1].cells()), (Some([8, 8, 8, 8]), Some([0, 0, 8, 8])));
            // half way: free, where the pointer has it
            let (n, _) = go(&g, 0, Grab::Move, vec2(95.0, 145.0), false);
            let r = shown(&n, &n.slots[0], PIC);
            assert!(n.slots[0].free.is_some() && (r.min - shown(&g, &g.slots[0], PIC).min - vec2(95.0, 145.0)).length() < 0.01);
            assert_eq!(n.slots[1], g.slots[1], "the others stay");
            // no way at all changes nothing
            assert_eq!(go(&g, 0, Grab::Move, Vec2::ZERO, true).0, g);
        }
    }

    #[test]
    fn corners_sides_and_edges() {
        let g = grid(0.1);
        // a corner of a clip in the grid goes to another cell's corner
        let (n, _) = go(&g, 0, Grab::Corner(2), vec2(190.0, 90.0), true);
        assert_eq!(n.slots[0].cells(), Some([0, 0, 16, 16]));
        let (n, _) = go(&g, 0, Grab::Side(2), vec2(410.0, 50.0), true);
        assert_eq!(n.slots[0].cells(), Some([0, 0, 24, 8]));
        // free, a corner keeps the shape and the opposite one its place
        let before = shown(&g, &g.slots[1], PIC);
        for k in 0..4 {
            let (n, _) = go(&g, 1, Grab::Corner(k), Grab::Corner(k).toward() * 37.0, false);
            let r = shown(&n, &n.slots[1], PIC);
            assert!((r.aspect_ratio() - before.aspect_ratio()).abs() < 1e-3 && r.width() > before.width());
            assert!((corners(r, 0.0)[(k + 2) % 4] - corners(before, 0.0)[(k + 2) % 4]).length() < 0.01);
        }
        // never inside out
        for grab in [Grab::Corner(0), Grab::Side(1), Grab::Side(2)] {
            let (n, _) = go(&g, 1, grab, grab.toward() * -900.0, false);
            let r = shown(&n, &n.slots[1], PIC);
            assert!(r.width() >= 1.0 && r.height() >= 1.0 && r.width() <= before.width() + 0.1, "{grab:?} {r:?}");
        }
        // a free clip is caught by another's edge, and says by which line
        let mut f = grid(0.0);
        f.slots[0].set_free([0.05, 0.02, 0.2, 0.15]);
        let r = shown(&f, &f.slots[0], PIC);
        let (n, guides) = go(&f, 0, Grab::Move, vec2(300.0 - r.right() + 5.0, 0.0), true);
        assert!((shown(&n, &n.slots[0], PIC).right() - 300.0).abs() < 0.01);
        assert_eq!(guides[0], Some(300.0));
        // and never leaves the picture for good
        let (n, _) = go(&f, 0, Grab::Move, vec2(-5000.0, 9000.0), true);
        assert!(shown(&n, &n.slots[0], PIC).intersects(PIC));
    }

    /// Cells in parts: halves and quarters are caught like cells, and the gap is of the clip's size.
    #[test]
    fn parts_of_cells() {
        let mut g = grid(0.2);
        g.sub = 2;
        let (n, _) = go(&g, 0, Grab::Move, vec2(108.0, 45.0), true);
        assert_eq!(n.slots[0].cells(), Some([4, 4, 8, 8]));
        let r = shown(&n, &n.slots[0], PIC);
        assert!((r.size() - vec2(160.0, 80.0)).length() < 0.01 && (r.center() - pos2(300.0, 150.0)).length() < 0.01, "{r:?}");
        let (n, _) = go(&g, 0, Grab::Corner(2), vec2(-95.0, -52.0), true);
        assert_eq!(n.slots[0].cells(), Some([0, 0, 4, 4]));
        g.sub = 4;
        let (n, _) = go(&g, 1, Grab::Side(0), vec2(52.0, 0.0), true);
        assert_eq!(n.slots[1].cells(), Some([10, 8, 6, 8]));
        // back to whole cells, one that sits between them is still moved by whole ones
        g.sub = 1;
        g.slots[0].set_cells([4, 0, 4, 8]);
        let (n, _) = go(&g, 0, Grab::Move, vec2(110.0, 4.0), true);
        assert_eq!(n.slots[0].cells(), Some([8, 0, 4, 8]));
        // free: the gap belongs to it there too, and it shows where the pointer has it
        let before = shown(&g, &g.slots[1], PIC);
        let (n, _) = go(&g, 1, Grab::Move, vec2(33.0, 21.0), false);
        assert!((shown(&n, &n.slots[1], PIC).min - before.min - vec2(33.0, 21.0)).length() < 0.01);
        assert!(n.slots[1].free.is_some());
    }

    #[test]
    fn turned_clips() {
        let mut g = grid(0.0);
        g.slots[1].roam.rotate = 30.0;
        let r = shown(&g, &g.slots[1], PIC);
        let (n, _) = go(&g, 1, Grab::Corner(2), vec2(40.0, 40.0), false);
        let now = shown(&n, &n.slots[1], PIC);
        assert!((corners(now, 30.0)[0] - corners(r, 30.0)[0]).length() < 0.05, "the opposite corner stays");
        assert_eq!(n.slots[1].roam.rotate, 30.0);
        // the grip: a quarter round, and by steps
        let at = r.center();
        let d = Drag { owner: egui::Id::NULL, grab: Grab::Turn, slot: 1, start: g.clone(), from: at + vec2(0.0, -50.0), last: at, by: Vec2::ZERO };
        let st = Stage { pic: PIC, area: PIC, snap: false, others: &[] };
        assert!((apply(&d, at + vec2(50.0, 0.0), false, &st).0.slots[1].roam.rotate - 120.0).abs() < 0.01);
        assert!((apply(&d, at + vec2(50.0, 4.0), true, &st).0.slots[1].roam.rotate - 120.0).abs() < 0.01);
        assert_eq!((turned(190.0), turned(-190.0), turned(360.0)), (-170.0, 170.0, 0.0));
    }

    /// What was moved and scaled before (old projects) stays where it shows when it is taken.
    #[test]
    fn moved_cells_keep_their_place() {
        let mut g = grid(0.1);
        (g.slots[0].roam.x, g.slots[0].roam.scale) = (0.4, 1.3);
        let r = shown(&g, &g.slots[0], PIC);
        let (n, _) = go(&g, 0, Grab::Move, vec2(0.0, 40.0), false);
        assert!((shown(&n, &n.slots[0], PIC).min - r.min - vec2(0.0, 40.0)).length() < 0.01);
    }
}
