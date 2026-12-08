//! Automation lanes and LFO modulators.
//!
//! Every target is a normalised 0..1 value: an automation lane (breakpoints over the song)
//! sets it, otherwise its static value does; each LFO routed to it then adds its output
//! times the route's amount (−1..1), and the sum is clamped to 0..1.
//!
//! The UI owns `Automation`; the engine gets an `AutoSnap` inside the project snapshot and
//! evaluates it at the start and end of every block (gains ramp across the block).

use serde::{Deserialize, Serialize};

/// Highest linear gain of the volume targets (track, slot and master volume).
pub const VOL_MAX: f32 = 1.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Target {
    MasterVolume,
    TrackVolume(u64),
    TrackPan(u64),
    /// (track, instrument slot)
    SlotVolume(u64, u64),
    SlotPan(u64, u64),
    /// A plugin parameter. `track` None = master FX; `plugin` is the slot id (instrument
    /// slot or FX slot).
    Param { track: Option<u64>, plugin: u64, index: u32 },
}

impl Target {
    /// Map the ids inside (for saving/loading). None drops the target.
    pub fn map(self, track: &impl Fn(u64) -> Option<u64>, plugin: &impl Fn(Option<u64>, u64) -> Option<u64>) -> Option<Target> {
        Some(match self {
            Target::MasterVolume => Target::MasterVolume,
            Target::TrackVolume(t) => Target::TrackVolume(track(t)?),
            Target::TrackPan(t) => Target::TrackPan(track(t)?),
            Target::SlotVolume(t, s) => Target::SlotVolume(track(t)?, plugin(Some(t), s)?),
            Target::SlotPan(t, s) => Target::SlotPan(track(t)?, plugin(Some(t), s)?),
            Target::Param { track: t, plugin: p, index } => {
                let nt = match t {
                    Some(t) => Some(track(t)?),
                    None => None,
                };
                Target::Param { track: nt, plugin: plugin(t, p)?, index }
            }
        })
    }
    pub fn track(self) -> Option<u64> {
        match self {
            Target::MasterVolume => None,
            Target::TrackVolume(t) | Target::TrackPan(t) | Target::SlotVolume(t, _) | Target::SlotPan(t, _) => Some(t),
            Target::Param { track, .. } => track,
        }
    }
    pub fn is_pan(self) -> bool {
        matches!(self, Target::TrackPan(_) | Target::SlotPan(..))
    }
}

/// Normalised value of a gain (0..VOL_MAX).
pub fn vol_to_norm(g: f32) -> f32 {
    (g / VOL_MAX).clamp(0.0, 1.0)
}
pub fn norm_to_vol(n: f32) -> f32 {
    n.clamp(0.0, 1.0) * VOL_MAX
}
pub fn pan_to_norm(p: f32) -> f32 {
    ((p + 1.0) * 0.5).clamp(0.0, 1.0)
}
pub fn norm_to_pan(n: f32) -> f32 {
    n.clamp(0.0, 1.0) * 2.0 - 1.0
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub beat: f64,
    pub value: f32,
    /// Shape of the segment to the next point: 0 straight, >0 slow start, <0 fast start.
    #[serde(default)]
    pub curve: f32,
}

/// Bend 0..1 by a curve amount in −1..1.
pub fn bend(t: f32, curve: f32) -> f32 {
    let c = curve.clamp(-1.0, 1.0);
    if c >= 0.0 { t.powf(1.0 + 4.0 * c) } else { 1.0 - (1.0 - t).powf(1.0 - 4.0 * c) }
}

/// Value of a breakpoint envelope at `beat` (points sorted by beat).
pub fn envelope(points: &[Point], beat: f64) -> Option<f32> {
    let first = points.first()?;
    if beat <= first.beat {
        return Some(first.value);
    }
    let i = points.partition_point(|p| p.beat <= beat);
    if i >= points.len() {
        return points.last().map(|p| p.value);
    }
    let (a, b) = (points[i - 1], points[i]);
    let span = b.beat - a.beat;
    let t = if span <= 0.0 { 1.0 } else { ((beat - a.beat) / span) as f32 };
    Some(a.value + (b.value - a.value) * bend(t, a.curve))
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Lane {
    pub id: u64,
    pub target: Target,
    pub enabled: bool,
    pub points: Vec<Point>,
}

impl Lane {
    pub fn sort(&mut self) {
        self.points.sort_by(|a, b| a.beat.total_cmp(&b.beat));
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Shape {
    #[default]
    Sine,
    Triangle,
    SawUp,
    SawDown,
    Square,
    /// Sample & hold: a new random value every cycle.
    Random,
    /// Random values joined by smooth curves.
    Smooth,
}

impl Shape {
    pub const ALL: [Shape; 7] = [Shape::Sine, Shape::Triangle, Shape::SawUp, Shape::SawDown, Shape::Square, Shape::Random, Shape::Smooth];
    pub fn label(self) -> &'static str {
        match self {
            Shape::Sine => "Sine",
            Shape::Triangle => "Triangle",
            Shape::SawUp => "Saw up",
            Shape::SawDown => "Saw down",
            Shape::Square => "Square",
            Shape::Random => "Random (S&H)",
            Shape::Smooth => "Smooth random",
        }
    }
}

/// Tempo-synced LFO periods, in beats.
pub const SYNC_RATES: [(f64, &str); 12] = [
    (0.125, "1/32"),
    (0.25, "1/16"),
    (1.0 / 3.0, "1/8T"),
    (0.5, "1/8"),
    (2.0 / 3.0, "1/4T"),
    (1.0, "1/4"),
    (2.0, "1/2"),
    (4.0, "1 bar"),
    (8.0, "2 bars"),
    (16.0, "4 bars"),
    (32.0, "8 bars"),
    (64.0, "16 bars"),
];

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Route {
    pub target: Target,
    /// −1..1 of the target's range.
    pub amount: f32,
    /// Centre value used for plugin parameters that have no automation lane.
    #[serde(default = "half")]
    pub base: f32,
}

fn half() -> f32 {
    0.5
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Lfo {
    pub id: u64,
    pub name: String,
    pub enabled: bool,
    pub shape: Shape,
    /// Synced: one cycle every `beats` beats of the song. Free: `hz` cycles per second.
    pub sync: bool,
    pub beats: f64,
    pub hz: f32,
    /// Start phase, 0..1.
    pub phase: f32,
    /// Square: pulse width. Triangle: where the peak sits. 0..1.
    pub skew: f32,
    /// −1..1 output (centred on the target's value) or 0..1 (only adds).
    pub bipolar: bool,
    pub routes: Vec<Route>,
}

impl Default for Lfo {
    fn default() -> Self {
        Self { id: 0, name: "LFO".into(), enabled: true, shape: Shape::Sine, sync: true, beats: 1.0, hz: 1.0, phase: 0.0, skew: 0.5, bipolar: true, routes: Vec::new() }
    }
}

fn hash01(n: i64, seed: u64) -> f32 {
    let mut x = (n as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ seed.wrapping_mul(0xD1B5_4A32_D192_ED03);
    x ^= x >> 31;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 29;
    (x >> 40) as f32 / (1u64 << 24) as f32
}

impl Lfo {
    /// Phase (cycles) at a song position in beats / free-running seconds.
    pub fn cycles(&self, beat: f64, secs: f64) -> f64 {
        (if self.sync { beat / self.beats.max(1e-3) } else { secs * self.hz as f64 }) + self.phase as f64
    }

    /// Raw shape value in 0..1 at `cycles`.
    pub fn shape_at(&self, cycles: f64) -> f32 {
        let ph = cycles.rem_euclid(1.0) as f32;
        let n = cycles.floor() as i64;
        let skew = self.skew.clamp(0.01, 0.99);
        match self.shape {
            Shape::Sine => 0.5 - 0.5 * (ph * std::f32::consts::TAU).cos(),
            Shape::Triangle => {
                if ph < skew { ph / skew } else { 1.0 - (ph - skew) / (1.0 - skew) }
            }
            Shape::SawUp => ph,
            Shape::SawDown => 1.0 - ph,
            Shape::Square => {
                if ph < skew { 1.0 } else { 0.0 }
            }
            Shape::Random => hash01(n, self.id),
            Shape::Smooth => {
                let (a, b) = (hash01(n, self.id), hash01(n + 1, self.id));
                let t = 0.5 - 0.5 * (ph * std::f32::consts::PI).cos();
                a + (b - a) * t
            }
        }
    }

    /// Output: −1..1 when bipolar, 0..1 otherwise.
    pub fn value(&self, beat: f64, secs: f64) -> f32 {
        let v = self.shape_at(self.cycles(beat, secs));
        if self.bipolar { v * 2.0 - 1.0 } else { v }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Automation {
    pub lanes: Vec<Lane>,
    pub lfos: Vec<Lfo>,
    pub next_id: u64,
}

impl Automation {
    pub fn new_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }
    pub fn lane_for(&self, t: Target) -> Option<&Lane> {
        self.lanes.iter().find(|l| l.target == t)
    }
    /// Drop lanes and routes whose target matches `f` (a deleted track or plugin).
    pub fn forget(&mut self, f: impl Fn(Target) -> bool) {
        self.lanes.retain(|l| !f(l.target));
        for l in self.lfos.iter_mut() {
            l.routes.retain(|r| !f(r.target));
        }
    }
    /// Map ids for saving / loading; targets that don't map are dropped.
    pub fn map(&mut self, track: impl Fn(u64) -> Option<u64>, plugin: impl Fn(Option<u64>, u64) -> Option<u64>) {
        self.lanes.retain_mut(|l| match l.target.map(&track, &plugin) {
            Some(t) => {
                l.target = t;
                true
            }
            None => false,
        });
        for lfo in self.lfos.iter_mut() {
            lfo.routes.retain_mut(|r| match r.target.map(&track, &plugin) {
                Some(t) => {
                    r.target = t;
                    true
                }
                None => false,
            });
        }
    }
}

/// One modulated target, ready for the engine.
#[derive(Clone, Debug)]
pub struct TargetSnap {
    pub target: Target,
    /// Value without automation / modulation.
    pub base: f32,
    pub lane: Option<Vec<Point>>,
    /// (index into `AutoSnap::lfos`, amount)
    pub mods: Vec<(usize, f32)>,
}

#[derive(Clone, Debug, Default)]
pub struct AutoSnap {
    pub targets: Vec<TargetSnap>,
    pub lfos: Vec<Lfo>,
}

impl AutoSnap {
    /// `base` gives the static value of a target (from the project).
    pub fn build(a: &Automation, base: impl Fn(Target) -> Option<f32>) -> Self {
        let lfos: Vec<Lfo> = a.lfos.iter().filter(|l| l.enabled && !l.routes.is_empty()).cloned().collect();
        let mut targets: Vec<TargetSnap> = Vec::new();
        let entry = |t: Target, fallback: f32, targets: &mut Vec<TargetSnap>| -> usize {
            if let Some(i) = targets.iter().position(|x| x.target == t) {
                return i;
            }
            targets.push(TargetSnap { target: t, base: base(t).unwrap_or(fallback), lane: None, mods: Vec::new() });
            targets.len() - 1
        };
        for l in a.lanes.iter().filter(|l| l.enabled && !l.points.is_empty()) {
            let i = entry(l.target, 0.5, &mut targets);
            targets[i].lane = Some(l.points.clone());
        }
        for (li, lfo) in lfos.iter().enumerate() {
            for r in &lfo.routes {
                if r.amount == 0.0 {
                    continue;
                }
                let i = entry(r.target, r.base, &mut targets);
                targets[i].mods.push((li, r.amount));
            }
        }
        AutoSnap { targets, lfos }
    }

    /// Value of target `i` at song beat `beat` (and free-running time `secs`).
    pub fn value(&self, i: usize, beat: f64, secs: f64) -> f32 {
        let t = &self.targets[i];
        let mut v = t.lane.as_deref().and_then(|p| envelope(p, beat)).unwrap_or(t.base);
        for (li, amt) in &t.mods {
            v += self.lfos[*li].value(beat, secs) * amt;
        }
        v.clamp(0.0, 1.0)
    }

    pub fn index(&self, t: Target) -> Option<usize> {
        self.targets.iter().position(|x| x.target == t)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn envelope_and_curves() {
        let p = vec![Point { beat: 0.0, value: 0.0, curve: 0.0 }, Point { beat: 4.0, value: 1.0, curve: 0.5 }, Point { beat: 8.0, value: 0.5, curve: 0.0 }];
        assert_eq!(envelope(&p, -1.0), Some(0.0));
        assert_eq!(envelope(&p, 2.0), Some(0.5));
        assert_eq!(envelope(&p, 6.0), Some(1.0 + (0.5 - 1.0) * bend(0.5, 0.5)));
        assert!(bend(0.5, 0.5) < 0.5 && bend(0.5, -0.5) > 0.5);
        assert_eq!(envelope(&p, 99.0), Some(0.5));
        assert_eq!(envelope(&[], 1.0), None);
    }

    #[test]
    fn lfo_shapes_and_sync() {
        let mut l = Lfo { shape: Shape::SawUp, sync: true, beats: 2.0, bipolar: false, ..Default::default() };
        assert!((l.value(1.0, 0.0) - 0.5).abs() < 1e-6, "half a cycle at beat 1 of 2");
        l.bipolar = true;
        assert!((l.value(1.0, 0.0)).abs() < 1e-6);
        l.shape = Shape::Square;
        l.skew = 0.25;
        assert_eq!(l.value(0.4, 0.0), 1.0);
        assert_eq!(l.value(0.6, 0.0), -1.0);
        l.sync = false;
        l.hz = 2.0;
        l.shape = Shape::Sine;
        l.bipolar = false;
        assert!((l.value(0.0, 0.25) - 1.0).abs() < 1e-5, "free running: peak half a cycle in");
        // S&H holds within a cycle
        l.shape = Shape::Random;
        assert_eq!(l.value(0.0, 0.05), l.value(0.0, 0.2));
    }

    #[test]
    fn snap_combines_lane_and_lfo() {
        let mut a = Automation::default();
        a.lanes.push(Lane { id: 1, target: Target::TrackVolume(7), enabled: true, points: vec![Point { beat: 0.0, value: 0.4, curve: 0.0 }] });
        let route = Route { target: Target::TrackVolume(7), amount: 0.5, base: 0.5 };
        a.lfos.push(Lfo { id: 2, shape: Shape::Square, skew: 0.5, routes: vec![route], ..Default::default() });
        let s = AutoSnap::build(&a, |_| Some(0.9));
        let i = s.index(Target::TrackVolume(7)).unwrap();
        // square high (+1) in the first half of the cycle: 0.4 + 0.5
        assert!((s.value(i, 0.1, 0.0) - 0.9).abs() < 1e-6);
        assert!((s.value(i, 0.6, 0.0) - 0.0).abs() < 1e-6, "0.4 - 0.5 clamps to 0");
        // without the lane the static value is the centre
        a.lanes.clear();
        let s = AutoSnap::build(&a, |_| Some(0.3));
        assert!((s.value(0, 0.1, 0.0) - 0.8).abs() < 1e-6);
    }
}
