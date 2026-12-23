//! Text that moves: every letter, word or line comes in, goes out, keeps moving or follows the
//! notes of a track, each a little after the one before. A clip can have several of these at
//! once; they add up.

use super::media::Image;
use super::model::Ease;
use super::motion::Onsets;
use super::text::{self, TextSpec};
use ab_glyph::{Font, PxScale};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    #[default]
    Letters,
    Words,
    Lines,
    All,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum When {
    /// Comes from there at the clip's start.
    #[default]
    In,
    /// Goes there at its end.
    Out,
    /// Swings between here and there all the time.
    Loop,
    /// Each note of the track brings the next part in.
    Notes,
    /// Each note of the track pushes a part there (the next one each time), and it settles back.
    Hits,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    #[default]
    Forward,
    Backward,
    Middle,
    Random,
}

/// "There" is moved, sized, turned and coloured by the values here, against its own place.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TextAnim {
    pub part: Part,
    pub when: When,
    /// The song's track, for `notes` and `hits`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track: Option<u64>,
    pub order: Order,
    /// How long each part takes, how much later the next one starts, and all of it (beats).
    pub beats: f64,
    pub stagger: f64,
    pub delay: f64,
    /// In letter heights.
    pub x: f32,
    pub y: f32,
    pub scale: f32,
    /// Degrees.
    pub turn: f32,
    pub opacity: f32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<[u8; 3]>,
    pub ease: Ease,
}

impl Default for TextAnim {
    fn default() -> Self {
        Self { part: Part::Letters, when: When::In, track: None, order: Order::Forward, beats: 1.0, stagger: 0.125, delay: 0.0, x: 0.0, y: 0.0, scale: 1.0, turn: 0.0, opacity: 1.0, color: None, ease: Ease::Out }
    }
}

impl TextAnim {
    pub fn check(&self) -> Result<(), String> {
        let sane = |v: f64, lo: f64, hi: f64| (lo..=hi).contains(&v);
        if !(sane(self.beats, 0.0, 4096.0) && sane(self.stagger, 0.0, 256.0) && sane(self.delay, 0.0, 4096.0)) {
            return Err("text: beats, stagger and delay are beats, from 0".into());
        }
        if ![self.x, self.y, self.turn].iter().all(|v| v.is_finite() && v.abs() <= 1e4) || !sane(self.scale as f64, 0.0, 20.0) || !sane(self.opacity as f64, 0.0, 1.0) {
            return Err("text: scale goes from 0 to 20 and opacity from 0 to 1".into());
        }
        if self.track.is_none() && matches!(self.when, When::Notes | When::Hits) {
            return Err("text: notes and hits need a track of the song".into());
        }
        Ok(())
    }
}

pub const PRESETS: [&str; 11] = ["Typewriter", "Fade up", "Pop", "Drop in", "Spin in", "Words slide in", "Wave", "Shiver", "One letter a note", "Bounce on notes", "Fade out"];

/// The animation called `name`; those that follow notes take `track`.
pub fn preset(name: &str, track: Option<u64>) -> Option<TextAnim> {
    let a = TextAnim::default();
    let name = PRESETS.iter().find(|n| n.eq_ignore_ascii_case(name.trim()))?;
    Some(match *name {
        "Typewriter" => TextAnim { beats: 0.01, stagger: 0.25, opacity: 0.0, ..a },
        "Fade up" => TextAnim { y: 0.6, opacity: 0.0, ..a },
        "Pop" => TextAnim { scale: 0.0, opacity: 0.0, ease: Ease::Back, ..a },
        "Drop in" => TextAnim { y: -3.0, opacity: 0.0, ease: Ease::Bounce, beats: 1.5, ..a },
        "Spin in" => TextAnim { turn: -180.0, scale: 0.2, opacity: 0.0, order: Order::Random, ..a },
        "Words slide in" => TextAnim { part: Part::Words, x: -2.0, opacity: 0.0, stagger: 0.5, ..a },
        "Wave" => TextAnim { when: When::Loop, y: -0.25, beats: 2.0, ease: Ease::Linear, ..a },
        "Shiver" => TextAnim { when: When::Loop, turn: 6.0, x: 0.03, beats: 0.25, stagger: 0.09, order: Order::Random, ease: Ease::Linear, ..a },
        "One letter a note" => TextAnim { when: When::Notes, track, scale: 1.8, opacity: 0.0, beats: 0.25, ..a },
        "Bounce on notes" => TextAnim { when: When::Hits, track, part: Part::All, scale: 1.3, beats: 0.5, ..a },
        _ => TextAnim { when: When::Out, y: -0.6, opacity: 0.0, ease: Ease::In, ..a },
    })
}

/// A text clip that moves, for the compositor.
#[derive(Clone, Debug)]
pub struct TextSnap {
    pub spec: TextSpec,
    pub anims: Vec<TextAnim>,
    /// The clip, in beats and seconds of the song.
    pub start: f64,
    pub end: f64,
    pub from: f64,
    pub onsets: HashMap<u64, Onsets>,
}

/// A letter drawn once: its cover and the outline's, with the baseline's start inside it.
struct Sprite {
    w: usize,
    h: usize,
    ox: f32,
    oy: f32,
    fill: Vec<f32>,
    edge: Vec<f32>,
}

struct Set {
    letters: Vec<text::Letter>,
    sprites: HashMap<char, Sprite>,
    /// Sprite pixels per picture pixel.
    fine: f32,
    px: f32,
}

type Key = (String, u32, u32);

/// Most pixels the letters of one text take together.
const SPRITE_PX: f32 = 16e6;

/// Letters drawn lately (every frame of a clip uses the same ones).
fn set(spec: &TextSpec, h: u32, fine: f32) -> Arc<Set> {
    static SETS: parking_lot::Mutex<Vec<(Key, Arc<Set>)>> = parking_lot::Mutex::new(Vec::new());
    let key: Key = (serde_json::to_string(spec).unwrap_or_default(), h, (fine * 16.0) as u32);
    if let Some(s) = SETS.lock().iter().find(|s| s.0 == key) {
        return s.1.clone();
    }
    let f = text::font(spec);
    let px = spec.px(h);
    let letters = text::layout(spec, &f, h);
    // big letters needn't be drawn finer than a picture, and all of them together stay in bounds
    // (a project can ask for any size, outline and number of letters)
    let mut fine = fine.min(2160.0 / px);
    let edge_px = if spec.sane() { spec.outline_w * px } else { 0.0 };
    let glyphs: HashMap<char, _> = letters.iter().map(|l| (l.ch, l.id)).collect();
    let room: f32 = glyphs.values().filter_map(|id| f.outline_glyph(id.with_scale(PxScale::from(px)))).map(|o| (o.px_bounds().width() + edge_px * 2.0) * (o.px_bounds().height() + edge_px * 2.0)).sum();
    if room * fine * fine > SPRITE_PX {
        fine = (SPRITE_PX / room).sqrt();
    }
    let r = (edge_px * fine).round() as usize;
    let mut sprites = HashMap::new();
    for l in &letters {
        if sprites.contains_key(&l.ch) {
            continue;
        }
        let Some(o) = f.outline_glyph(l.id.with_scale_and_position(PxScale::from(px * fine), ab_glyph::point(0.0, 0.0))) else { continue };
        let b = o.px_bounds();
        let pad = r + 2;
        let (w, h) = ((b.width().ceil() as usize + pad * 2 + 1).min(8192), (b.height().ceil() as usize + pad * 2 + 1).min(8192));
        let mut fill = vec![0f32; w * h];
        o.draw(|x, y, c| {
            let (x, y) = (x as usize + pad, y as usize + pad);
            if x < w && y < h {
                fill[y * w + x] = c.min(1.0);
            }
        });
        let edge = if r > 0 { text::grown(&fill, w, r) } else { Vec::new() };
        sprites.insert(l.ch, Sprite { w, h, ox: pad as f32 - b.min.x, oy: pad as f32 - b.min.y, fill, edge });
    }
    let s = Arc::new(Set { letters, sprites, fine, px });
    let mut all = SETS.lock();
    let held = |s: &Set| s.sprites.values().map(|p| p.fill.len() + p.edge.len()).sum::<usize>();
    while all.len() >= 8 || (!all.is_empty() && all.iter().map(|x| held(&x.1)).sum::<usize>() + held(&s) > SPRITE_PX as usize * 4) {
        all.remove(0);
    }
    all.push((key, s.clone()));
    s
}

impl Sprite {
    fn at(v: &[f32], w: usize, h: usize, x: f32, y: f32) -> f32 {
        let (x, y) = (x - 0.5, y - 0.5);
        let (fx, fy) = (x.floor(), y.floor());
        let p = |i: f32, j: f32| if i >= 0.0 && j >= 0.0 && (i as usize) < w && (j as usize) < h { v[j as usize * w + i as usize] } else { 0.0 };
        let (ax, ay) = (x - fx, y - fy);
        let top = p(fx, fy) * (1.0 - ax) + p(fx + 1.0, fy) * ax;
        let bot = p(fx, fy + 1.0) * (1.0 - ax) + p(fx + 1.0, fy + 1.0) * ax;
        top * (1.0 - ay) + bot * ay
    }
}

/// How far "there" part `i` of `n` is: 1 all the way, 0 in its own place.
fn away(a: &TextAnim, s: &TextSnap, i: usize, n: usize, t: f64, beat: f64) -> f32 {
    let i = match a.order {
        Order::Forward => i as f64,
        Order::Backward => (n - 1 - i) as f64,
        Order::Middle => (i as f64 - (n - 1) as f64 * 0.5).abs(),
        // (each part's own place in a shuffled list)
        Order::Random => {
            let h = |k: usize| (k as u32 + 1).wrapping_mul(2_654_435_761).rotate_left(13).wrapping_mul(2_246_822_519);
            (0..n).filter(|k| (h(*k), *k) < (h(i), i)).count() as f64
        }
    };
    let len = a.beats.max(1e-6);
    let ease = |p: f64| a.ease.apply(p, false) as f32;
    let on = a.track.and_then(|t| s.onsets.get(&t));
    match a.when {
        When::In => 1.0 - ease((beat - s.start - a.delay - i * a.stagger) / len),
        When::Out => {
            let last = match a.order {
                Order::Middle => (n - 1) as f64 * 0.5,
                _ => (n - 1) as f64,
            };
            ease((beat - (s.end - a.delay - len - (last - i) * a.stagger)) / len)
        }
        When::Loop => ((((beat - s.start - a.delay) / len - i * a.stagger) * std::f64::consts::TAU).sin()) as f32,
        When::Notes => {
            let Some(on) = on else { return 1.0 };
            let first = on.partition_point(|o| o.0 < s.from - 1e-3);
            // (its beats are measured by the song's tempo there)
            match on.get(first + i as usize) {
                Some(o) if o.0 <= t + 1e-6 => 1.0 - ease((beat - s.beat_at(o.0, t, beat)) / len),
                _ => 1.0,
            }
        }
        When::Hits => {
            let Some(on) = on else { return 0.0 };
            let first = on.partition_point(|o| o.0 < s.from - 1e-3);
            // the last note that was this part's
            let k = on.partition_point(|o| o.0 <= t + 1e-6);
            let Some(mine) = (first..k).rev().find(|k| (k - first) % n == i as usize) else { return 0.0 };
            on[mine].1 * (1.0 - ease((beat - s.beat_at(on[mine].0, t, beat)) / len))
        }
    }
}

impl TextSnap {
    /// The beat at second `x`, near second `t` which is `beat`.
    fn beat_at(&self, x: f64, t: f64, beat: f64) -> f64 {
        let (a, b) = (self.from, self.start);
        if t - a > 1e-6 { b + (x - a) * (beat - b) / (t - a) } else { beat }
    }

    /// The picture at song time `t` (which is `beat`), 16:9 and `h` high.
    pub fn draw(&self, t: f64, beat: f64, h: u32) -> Image {
        let _p = crate::prof::scope("video: moving text");
        let h = h.clamp(16, 2160);
        let most = self.anims.iter().map(|a| a.scale).fold(1.0f32, f32::max).min(4.0);
        let set = set(&self.spec, h, most);
        let w = (h as f32 * 16.0 / 9.0).round() as u32;
        let mut img = Image::new(w, h);
        let (wi, hi) = (w as i32, h as i32);
        let mut acc = vec![[0f32; 4]; (w * h) as usize];
        if let Some(c) = self.spec.bg {
            acc.fill([c[0] as f32, c[1] as f32, c[2] as f32, 1.0]);
        }
        let of = |l: &text::Letter, nth: usize, p: Part| match p {
            Part::Letters => nth,
            Part::Words => l.word,
            Part::Lines => l.line,
            Part::All => 0,
        };
        // the parts that have letters, numbered in order, and their middles
        let seen: Vec<&text::Letter> = set.letters.iter().filter(|l| !l.ch.is_whitespace()).collect();
        let parts: Vec<(Vec<usize>, Vec<[f32; 2]>)> = self
            .anims
            .iter()
            .map(|a| {
                let mut ids: Vec<usize> = seen.iter().enumerate().map(|(i, l)| of(l, i, a.part)).collect();
                let mut all = ids.clone();
                all.dedup();
                ids.iter_mut().for_each(|i| *i = all.iter().position(|x| x == i).unwrap_or(0));
                let mid = (0..all.len()).map(|k| {
                    let mine = seen.iter().zip(&ids).filter(|x| *x.1 == k).map(|x| x.0);
                    let b = mine.fold([f32::MAX, f32::MAX, f32::MIN, f32::MIN], |b, l| [b[0].min(l.x), b[1].min(l.y - set.px * 0.7), b[2].max(l.x + l.w), b[3].max(l.y)]);
                    [(b[0] + b[2]) * 0.5, (b[1] + b[3]) * 0.5]
                });
                let mid = mid.collect();
                (ids, mid)
            })
            .collect();
        struct Placed<'a> {
            s: &'a Sprite,
            /// From the picture to the sprite.
            m: [f32; 6],
            clip: [i32; 4],
            alpha: f32,
            color: [f32; 3],
        }
        let mut list = Vec::new();
        for (li, l) in seen.iter().enumerate() {
            let Some(s) = set.sprites.get(&l.ch) else { continue };
            // letter to picture: x' = a x + c y + e, y' = b x + d y + f (from the baseline's start)
            let mut m = [1.0f32, 0.0, 0.0, 1.0, l.x, l.y];
            let mut alpha = 1.0f32;
            let mut color = self.spec.color.map(|c| c as f32);
            for (a, (ids, mid)) in self.anims.iter().zip(&parts) {
                let q = away(a, self, ids[li], mid.len(), t, beat);
                if q == 0.0 {
                    continue;
                }
                let k = (1.0 + (a.scale - 1.0) * q).max(0.0);
                let (sn, cs) = (a.turn * q).to_radians().sin_cos();
                let c = mid[ids[li]];
                let (x, y) = (m[4] - c[0], m[5] - c[1]);
                let r = |x: f32, y: f32| (k * (cs * x - sn * y), k * (sn * x + cs * y));
                let ((ma, mb), (mc, md), (x, y)) = (r(m[0], m[1]), r(m[2], m[3]), r(x, y));
                m = [ma, mb, mc, md, c[0] + x + a.x * q * set.px, c[1] + y + a.y * q * set.px];
                alpha *= (1.0 + (a.opacity - 1.0) * q.abs()).clamp(0.0, 1.0);
                if let Some(to) = a.color {
                    (0..3).for_each(|i| color[i] += (to[i] as f32 - color[i]) * q.abs().min(1.0));
                }
            }
            let det = m[0] * m[3] - m[1] * m[2];
            if alpha <= 0.002 || det.abs() < 1e-6 || !m.iter().all(|v| v.is_finite()) {
                continue;
            }
            let f = set.fine;
            let corner = |x: f32, y: f32| {
                let (x, y) = ((x - s.ox) / f, (y - s.oy) / f);
                [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]]
            };
            let c = [corner(0.0, 0.0), corner(s.w as f32, 0.0), corner(0.0, s.h as f32), corner(s.w as f32, s.h as f32)];
            let lo = |k: usize| c.iter().map(|p| p[k]).fold(f32::MAX, f32::min).floor();
            let hi_of = |k: usize| c.iter().map(|p| p[k]).fold(f32::MIN, f32::max).ceil();
            let clip = [(lo(0) as i32).max(0), (lo(1) as i32).max(0), (hi_of(0) as i32).min(wi), (hi_of(1) as i32).min(hi)];
            let inv = [m[3] / det * f, -m[1] / det * f, -m[2] / det * f, m[0] / det * f, 0.0, 0.0];
            let (e, g) = (inv[0] * m[4] + inv[2] * m[5], inv[1] * m[4] + inv[3] * m[5]);
            list.push(Placed { s, m: [inv[0], inv[1], inv[2], inv[3], s.ox - e, s.oy - g], clip, alpha, color });
        }
        // outlines first, so no letter is under its neighbour's
        let outline = self.spec.outline.map(|c| c as f32);
        for edge in [true, false] {
            for p in &list {
                let v = if edge { &p.s.edge } else { &p.s.fill };
                if v.is_empty() {
                    continue;
                }
                let col = if edge { outline } else { p.color };
                let rows = p.clip[1].max(0) as usize..p.clip[3].max(p.clip[1]).max(0) as usize;
                let (xa, xb) = (p.clip[0], p.clip[2]);
                if rows.is_empty() || xa >= xb {
                    continue;
                }
                let band = &mut acc[rows.start * w as usize..rows.end * w as usize];
                let draw = |(j, row): (usize, &mut [[f32; 4]])| {
                    let y = (rows.start + j) as i32;
                    for x in xa..xb {
                        let (fx, fy) = (x as f32 + 0.5, y as f32 + 0.5);
                        let (sx, sy) = (p.m[0] * fx + p.m[2] * fy + p.m[4], p.m[1] * fx + p.m[3] * fy + p.m[5]);
                        let mut a = Sprite::at(v, p.s.w, p.s.h, sx, sy) * p.alpha;
                        if edge && a > 0.0 && p.alpha < 1.0 && !p.s.fill.is_empty() {
                            // half there, its outline must not show through its own fill
                            let f = Sprite::at(&p.s.fill, p.s.w, p.s.h, sx, sy);
                            a *= (1.0 - f) / (1.0 - p.alpha * f);
                        }
                        if a > 0.002 {
                            let o = &mut row[x as usize];
                            for k in 0..3 {
                                o[k] = col[k] * a + o[k] * (1.0 - a);
                            }
                            o[3] = a + o[3] * (1.0 - a);
                        }
                    }
                };
                // (small letters aren't worth the threads)
                if rows.len() * (xb - xa) as usize > 20_000 {
                    band.par_chunks_mut(w as usize).enumerate().for_each(draw);
                } else {
                    band.chunks_mut(w as usize).enumerate().for_each(draw);
                }
            }
        }
        let rim = if self.spec.outline_w > 0.0 { self.spec.outline } else { self.spec.color };
        img.px.par_chunks_mut(w as usize * 4).zip(acc.par_chunks(w as usize)).for_each(|(row, acc)| {
            for (o, p) in row.chunks_exact_mut(4).zip(acc) {
                let c = if p[3] > 0.0 { [0, 1, 2].map(|k| (p[k] / p[3] + 0.5) as u8) } else { rim };
                o.copy_from_slice(&[c[0], c[1], c[2], (p[3] * 255.0 + 0.5) as u8]);
            }
        });
        img
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(anims: Vec<TextAnim>) -> TextSnap {
        let on = Arc::new(vec![(1.0, 1.0), (2.0, 1.0), (3.0, 1.0)]);
        TextSnap { spec: TextSpec { text: "ab cd".into(), size: 0.3, ..Default::default() }, anims, start: 0.0, end: 8.0, from: 0.0, onsets: [(7, on)].into() }
    }

    fn ink(i: &Image) -> u32 {
        i.px.chunks_exact(4).map(|p| p[3] as u32).sum::<u32>() / 255
    }

    /// A project can ask for any size of letters: they stay within a fixed amount of memory.
    #[test]
    fn huge_letters_stay_small() {
        let spec = TextSpec { text: ('a'..='z').chain('A'..='Z').chain('0'..='9').collect(), size: 2.0, outline_w: 1.0, ..Default::default() };
        let s = set(&spec, 2160, 4.0);
        let all: usize = s.sprites.values().map(|p| p.w * p.h).sum();
        assert!(s.sprites.len() > 50 && all < SPRITE_PX as usize * 5 / 4, "{all}");
    }

    /// A beat is a second here.
    #[test]
    fn letters_move() {
        let still = snap(vec![TextAnim::default()]);
        let whole = ink(&still.draw(5.0, 5.0, 180));
        let plain = ink(&text::render(&still.spec, 180));
        assert!((whole as f32 / plain as f32 - 1.0).abs() < 0.03, "as the still text is drawn: {whole} {plain}");
        let mut half = snap(vec![TextAnim { when: When::In, opacity: 0.0, beats: 2.0, stagger: 0.0, ease: Ease::Linear, ..Default::default() }]);
        half.spec.outline_w = 0.1;
        half.spec.text = "a".into(); // (neighbours' outlines do overlap)
        let top = half.draw(1.0, 1.0, 180).px.chunks_exact(4).map(|p| p[3]).max().unwrap();
        assert!((120..=135).contains(&top), "half there is half there, outline and fill together: {top}");
        let ty = snap(vec![preset("typewriter", None).unwrap()]);
        let n: Vec<u32> = [0.0, 0.3, 0.6, 0.9].iter().map(|t| ink(&ty.draw(*t, *t, 180))).collect();
        assert!(n[0] < n[1] && n[1] < n[2] && n[2] < n[3] && n[3] <= whole + 5, "{n:?}");
        let notes = snap(vec![preset("One letter a note", Some(7)).unwrap()]);
        let n: Vec<u32> = [0.5, 1.6, 2.6, 7.0].iter().map(|t| ink(&notes.draw(*t, *t, 180))).collect();
        assert!(n[0] == 0 && n[1] > 0 && n[2] > n[1] && n[3] > n[2] && n[3] < whole, "three notes, three letters: {n:?}");
        for p in PRESETS {
            let a = preset(p, Some(7)).unwrap();
            a.check().unwrap();
            let s = snap(vec![a.clone()]);
            for t in [0.01, 1.05, 7.9] {
                s.draw(t, t, 90);
            }
            let j = serde_json::to_string(&a).unwrap();
            assert_eq!(serde_json::from_str::<TextAnim>(&j).unwrap(), a);
        }
        let out = snap(vec![preset("fade out", None).unwrap()]);
        assert!(ink(&out.draw(7.999, 7.999, 180)) < whole / 20 && ink(&out.draw(4.0, 4.0, 180)) > whole * 9 / 10);
        assert!(preset("Bounce on notes", None).unwrap().check().is_err());
    }
}
