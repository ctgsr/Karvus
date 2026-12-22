//! Ready-made 3D scenes to start from.

use super::*;

pub const NAMES: [&str; 6] = ["Wall of screens", "Tunnel", "Temple", "Forest", "Planet", "Empty"];

fn screens(tracks: &[u64], name: &str, copies: Copies, place: Moves) -> Node {
    let glow = Push { track: None, prop: P3::Edge, amount: 1.3, secs: 0.35, alternate: false };
    let pop = Push { track: None, prop: P3::Size, amount: 0.08, secs: 0.2, alternate: false };
    let mut place = place;
    place.hits.extend([glow, pop]);
    Node { copies, edge_hue: 35.0, ..Node::new(name, What::Screens { tracks: tracks.to_vec(), voice: 0, dim: 0.4 }, place) }
}

fn shot(at: f64, v: &[(P3, f32)], per_beat: &[(P3, f32)]) -> Shot {
    let mut place = Moves::of(v);
    place.per_beat = per_beat.iter().copied().collect();
    Shot { at, glide: 0.0, place }
}

/// A standing column, 1 high.
fn column() -> What {
    What::Lathe { points: vec![[0.0, 0.0], [0.17, 0.0], [0.17, 0.04], [0.13, 0.06], [0.12, 0.09], [0.1, 0.88], [0.12, 0.91], [0.16, 0.94], [0.17, 0.95], [0.17, 1.0], [0.0, 1.0]], sides: 20, smooth: false }
}

fn tree() -> What {
    What::Lathe { points: vec![[0.0, 0.12], [0.26, 0.14], [0.12, 0.42], [0.2, 0.42], [0.08, 0.7], [0.13, 0.7], [0.0, 1.0]], sides: 9, smooth: false }
}

/// The scene called `name` for these tracks of the song (its ids still to be given).
pub fn make(name: &str, tracks: &[u64]) -> Option<Space> {
    let name = NAMES.iter().find(|n| n.eq_ignore_ascii_case(name.trim()))?;
    let n = tracks.len().max(1) as u32;
    let own = |v: Vec<Node>| -> Vec<Node> { v.into_iter().filter(|n| !matches!(&n.what, What::Screens { tracks, .. } if tracks.is_empty())).collect() };
    use P3::*;
    let mut s = match *name {
        "Wall of screens" => {
            let cols = 4u32.max(n.div_ceil(3)).min(8);
            let rows = n.div_ceil(cols).max(3);
            let wall = Copies { n: cols * rows, layout: Layout::Wall, cols, gap: [1.95, 1.14, 0.0], radius: 9.0, ..Default::default() };
            Space {
                world: World { top: [10, 6, 14], bottom: [150, 62, 22], sun: 0.7, sun_color: [255, 130, 50], light_yaw: 180.0, light_pitch: 6.0, stars: 0.3, floor_color: [8, 6, 8], mirror: 0.55, grid: 0.0, fog: 0.012, ambient: 0.6, ..Default::default() },
                nodes: own(vec![screens(tracks, "Wall", wall, Moves::of(&[(Y, 0.75 + rows as f32 * 0.57)]))]),
                shots: vec![
                    shot(0.0, &[(Y, 2.3), (Dist, 7.5), (Yaw, -24.0), (Pitch, 3.0)], &[(Yaw, 2.0)]),
                    shot(4.0, &[(Y, 2.4), (Dist, 6.6), (Pitch, 0.0)], &[(Dist, -0.12)]),
                    shot(8.0, &[(Y, 2.0), (Dist, 7.0), (Yaw, 26.0), (Pitch, 9.0), (Roll, 4.0)], &[(Yaw, -2.0)]),
                    shot(12.0, &[(Y, 2.4), (Dist, 5.6)], &[(Dist, 0.15)]),
                ],
                repeat: 16.0,
                from: 0.0,
                worlds: Vec::new(),
            }
        }
        "Tunnel" => {
            let tube = Copies { n: 6 * 60, layout: Layout::Tunnel, cols: 6, gap: [0.0, 0.0, 2.1], radius: 2.6, ..Default::default() };
            let ribs = Copies { n: 60, layout: Layout::Row, gap: [0.0, 0.0, -4.2], ..Default::default() };
            let mut rib = Node { color: [40, 230, 120], copies: ribs, ..Node::new("Ribs", What::Ring { thick: 0.006 }, Moves::of(&[(Z, -62.0), (Size, 6.4), (Glow, 0.8)])) };
            rib.place.hits.push(Push { track: tracks.first().copied(), prop: Glow, amount: 1.5, secs: 0.3, alternate: false });
            let fly = |at: f64, v: &[(P3, f32)], roll: f32| {
                let mut v = v.to_vec();
                v.push((Z, -3.0 - at as f32 * 2.0));
                shot(at, &v, &[(Z, -2.0), (Roll, roll)])
            };
            Space {
                world: World { top: [2, 8, 6], bottom: [2, 16, 10], stars: 0.0, floor: false, fog: 0.045, ambient: 0.5, ..Default::default() },
                nodes: own(vec![screens(tracks, "Tube", tube, Moves::of(&[(Z, 4.0)])), rib]),
                shots: vec![fly(0.0, &[(Dist, 3.0)], 2.0), fly(8.0, &[(Dist, 3.0), (X, 0.8), (Yaw, 24.0)], -3.0), fly(16.0, &[(Dist, 3.0), (Y, -0.8), (Pitch, -20.0)], 3.0), fly(24.0, &[(Dist, 3.0), (Fov, 85.0)], 6.0)],
                repeat: 32.0,
                from: 0.0,
                worlds: Vec::new(),
            }
        }
        "Temple" => {
            let gold = [232, 196, 120];
            let row = |x: f32| Node { color: gold, copies: Copies { n: 7, gap: [0.0, 0.0, 3.0], ..Default::default() }, ..Node::new("Columns", column(), Moves::of(&[(X, x), (Y, 0.4), (Size, 5.0)])) };
            let slab = |name: &str, y: f32, w: f32, h: f32, d: f32| Node { color: gold, ..Node::new(name, What::Cube, Moves::of(&[(Y, y), (W, w), (H, h), (D, d)])) };
            let roof = Node { color: gold, ..Node::new("Roof", What::Extrude { points: vec![[-0.5, 0.0], [0.5, 0.0], [0.0, 0.24]] }, Moves::of(&[(Y, 5.8), (W, 9.6), (H, 9.0), (D, 21.5)])) };
            let side = |x: f32, turn: f32, t: Vec<u64>| screens(&t, "Pictures", Copies { n: 6, gap: [0.0, 0.0, -3.0], ..Default::default() }, Moves::of(&[(X, x), (Y, 2.8), (Size, 1.5), (Spin, turn)]));
            let half = |k: usize| tracks.iter().copied().skip(k).step_by(2).collect::<Vec<_>>();
            let main = screens(&tracks[..tracks.len().min(1)], "Altar", Copies::default(), Moves::of(&[(Y, 2.9), (Z, -8.5), (Size, 3.2)]));
            Space {
                world: World { top: [28, 60, 130], bottom: [240, 190, 130], sun: 0.8, sun_color: [255, 220, 150], light_yaw: 38.0, light_pitch: 32.0, stars: 0.0, floor_color: [170, 130, 80], mirror: 0.15, grid: 1.5, grid_color: [120, 86, 50], fog: 0.012, ambient: 0.42, ..Default::default() },
                nodes: own(vec![slab("Step", 0.1, 11.0, 0.2, 23.0), slab("Floor", 0.3, 9.6, 0.2, 21.5), row(-4.0), row(4.0), slab("Beam", 5.6, 9.6, 0.4, 21.5), roof, side(-3.3, 90.0, half(0)), side(3.3, -90.0, if tracks.len() > 1 { half(1) } else { half(0) }), main]),
                shots: vec![
                    shot(0.0, &[(Y, 2.6), (Z, 6.0), (Dist, 13.0), (Pitch, 6.0), (Yaw, 24.0)], &[(Yaw, -2.0)]),
                    shot(8.0, &[(Y, 2.4), (Z, 4.0), (Dist, 4.0), (Fov, 65.0)], &[(Z, -0.6)]),
                    shot(16.0, &[(Y, 3.0), (Z, -3.0), (Dist, 6.0), (Yaw, -35.0), (Pitch, -6.0), (Fov, 65.0)], &[(Yaw, 3.0)]),
                ],
                repeat: 24.0,
                from: 0.0,
                worlds: Vec::new(),
            }
        }
        "Forest" => {
            let wood = Copies { n: 150, layout: Layout::Scatter, gap: [46.0, 0.0, 110.0], radius: 3.4, seed: 4, ..Default::default() };
            let pines = Node { color: [22, 52, 46], copies: wood, ..Node::new("Pines", tree(), Moves::of(&[(Z, -40.0), (Size, 9.0)])) };
            let trunks = Node { color: [58, 40, 44], copies: Copies { n: 90, seed: 9, radius: 2.7, ..wood }, ..Node::new("Trunks", What::Cylinder { top: 0.6, sides: 9 }, Moves::of(&[(Z, -40.0), (H, 14.0), (W, 0.7), (D, 0.7)])) };
            let count = n.max(8) * 2;
            let path = |x: f32, turn: f32, skip: usize| {
                let mut t = tracks.to_vec();
                if !t.is_empty() {
                    let k = skip % t.len();
                    t.rotate_left(k);
                }
                screens(&t, "Pictures", Copies { n: count / 2, gap: [0.0, 0.0, -5.0], ..Default::default() }, Moves::of(&[(X, x), (Y, 1.9), (Z, count as f32 * -1.25), (Size, 1.7), (Spin, turn)]))
            };
            Space {
                world: World { top: [24, 22, 58], bottom: [214, 104, 84], sun: 0.6, sun_color: [255, 150, 90], light_yaw: 172.0, light_pitch: 7.0, stars: 0.5, floor_color: [24, 28, 34], mirror: 0.0, grid: 0.0, fog: 0.024, ambient: 0.55, ..Default::default() },
                nodes: own(vec![pines, trunks, path(-2.3, 38.0, 0), path(2.3, -38.0, n as usize / 2)]),
                shots: vec![
                    shot(0.0, &[(Y, 1.9), (Z, 2.0), (Dist, 4.0)], &[(Z, -0.8)]),
                    shot(8.0, &[(Y, 1.7), (Z, -5.0), (Dist, 4.0), (Yaw, 22.0), (Pitch, -5.0)], &[(Z, -0.8)]),
                    shot(16.0, &[(Y, 2.4), (Z, -12.0), (Dist, 4.5), (Yaw, -20.0), (Pitch, 8.0)], &[(Z, -0.8)]),
                ],
                repeat: 24.0,
                from: 0.0,
                worlds: Vec::new(),
            }
        }
        "Planet" => {
            let round = |y: f32, r: f32, turn: f32, count: u32| screens(tracks, "Orbit", Copies { n: count, layout: Layout::Ring, gap: [0.0; 3], radius: r, ..Default::default() }, Moves::of(&[(Y, y), (Size, 1.1)]).rate(Yaw, turn));
            let mut ball = Node { color: [60, 90, 170], ..Node::new("Planet", What::Ball { sides: 48 }, Moves::of(&[(Size, 5.0)]).rate(Yaw, 4.0)) };
            ball.place.hits.push(Push { track: tracks.first().copied(), prop: Size, amount: 0.05, secs: 0.25, alternate: false });
            Space {
                world: World { top: [4, 4, 16], bottom: [18, 10, 40], stars: 1.2, sun: 0.5, sun_color: [170, 150, 255], light_yaw: 50.0, light_pitch: 25.0, floor: false, fog: 0.0, ambient: 0.2, ..Default::default() },
                nodes: own(vec![ball, round(0.0, 4.4, 5.0, n.max(12)), round(1.7, 3.8, -6.0, n.max(10)), round(-1.7, 3.8, -6.0, n.max(10))]),
                shots: vec![shot(0.0, &[(Dist, 11.0), (Pitch, 14.0)], &[(Yaw, 3.0)]), shot(8.0, &[(Dist, 8.5), (Pitch, -10.0), (Roll, 12.0)], &[(Yaw, -4.0)])],
                repeat: 16.0,
                from: 0.0,
                worlds: Vec::new(),
            }
        }
        _ => Space { shots: vec![shot(0.0, &[(Y, 1.2), (Dist, 8.0), (Pitch, 10.0)], &[])], ..Default::default() },
    };
    for (i, n) in s.nodes.iter_mut().enumerate() {
        n.id = i as u64 + 1;
    }
    Some(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn presets_are_sound() {
        for name in NAMES {
            for t in [&[][..], &[5], &[5, 6, 7, 8, 9]] {
                let s = make(name, t).unwrap();
                s.check().unwrap();
                assert!(s.nodes.iter().all(|n| mesh::build(&n.what).is_ok()), "{name}");
                let on = HashMap::new();
                let now = Now { t: 1.0, beat: 2.0, spb: 0.5, onsets: &on };
                assert!(name == "Empty" || t.is_empty() || items(&s, &now).iter().any(|i| i.track.is_some()), "{name}");
            }
        }
        assert!(make("tunnel", &[1]).is_some() && make("nothing", &[1]).is_none());
    }
}
