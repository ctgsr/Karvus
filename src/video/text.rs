//! Text as a picture source: titles, lyrics, captions. A `text:{…}` path (the style as JSON,
//! stored in the project like a file path) is drawn into a transparent picture by the video
//! cache, so a text cell takes every effect, mask, blend mode and keyframe a video does.

use super::media::Image;
use ab_glyph::{Font, FontArc, PxScale, ScaleFont};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const PREFIX: &str = "text:";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct TextSpec {
    /// Lines split at `\n`.
    pub text: String,
    /// Letter height as a fraction of the picture's height.
    pub size: f32,
    pub color: [u8; 3],
    /// Outline thickness as a fraction of the letter height (0: none).
    pub outline_w: f32,
    pub outline: [u8; 3],
    /// 0 left, 1 centre, 2 right.
    pub align: u8,
    /// A .ttf / .otf file; None: the built-in sans.
    pub font: Option<PathBuf>,
    /// A box behind the text (None: transparent).
    pub bg: Option<[u8; 3]>,
}

impl Default for TextSpec {
    fn default() -> Self {
        Self { text: "Text".into(), size: 0.18, color: [255, 255, 255], outline_w: 0.06, outline: [0, 0, 0], align: 1, font: None, bg: None }
    }
}

/// The source path for `spec`.
pub fn text_source(spec: &TextSpec) -> PathBuf {
    format!("{PREFIX}{}", serde_json::to_string(spec).unwrap_or_default()).into()
}

/// The style of a `text_source` path.
pub fn source_text(p: &Path) -> Option<TextSpec> {
    serde_json::from_str(p.to_str()?.strip_prefix(PREFIX)?).ok()
}

pub fn is_text(p: &Path) -> bool {
    p.to_str().is_some_and(|s| s.starts_with(PREFIX))
}

const MAX_FONT: u64 = 64 << 20;

impl TextSpec {
    /// Its sizes are numbers that can be drawn.
    pub fn sane(&self) -> bool {
        self.size.is_finite() && self.outline_w.is_finite() && (0.0..=1.0).contains(&self.outline_w)
    }

    /// The letters' height in a picture `h` pixels high.
    pub(super) fn px(&self, h: u32) -> f32 {
        (if self.size.is_finite() { self.size.clamp(0.01, 2.0) } else { 0.18 } * h as f32).max(4.0)
    }
}

/// A letter in its place: where its baseline starts, its width, and the line and word it is in.
pub(super) struct Letter {
    pub id: ab_glyph::GlyphId,
    pub ch: char,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub line: usize,
    pub word: usize,
}

/// Where the letters of `spec` go in a 16:9 picture `h` pixels high.
pub(super) fn layout(spec: &TextSpec, f: &FontArc, h: u32) -> Vec<Letter> {
    let w = (h as f32 * 16.0 / 9.0).round();
    let px = spec.px(h);
    let sf = f.as_scaled(PxScale::from(px));
    let lines: Vec<&str> = spec.text.split('\n').collect();
    let line_h = sf.height() + sf.line_gap();
    let top = (h as f32 - line_h * lines.len() as f32) * 0.5;
    let mut out: Vec<Letter> = Vec::new();
    let mut word = 0;
    for (li, line) in lines.iter().enumerate() {
        let first = out.len();
        let mut x = 0.0;
        let mut prev = None;
        for ch in line.chars() {
            let id = f.glyph_id(ch);
            if let Some(p) = prev {
                x += sf.kern(p, id);
            }
            if ch.is_whitespace() {
                word += 1;
            }
            let adv = sf.h_advance(id);
            out.push(Letter { id, ch, x, y: top + li as f32 * line_h + sf.ascent(), w: adv, line: li, word });
            x += adv;
            prev = Some(id);
        }
        word += 1;
        // the whole line's width is known now
        let by = match spec.align {
            0 => px * 0.3,
            2 => w - px * 0.3 - x,
            _ => (w - x) * 0.5,
        };
        out[first..].iter_mut().for_each(|l| l.x += by);
    }
    out
}

pub(super) fn font(spec: &TextSpec) -> FontArc {
    // (projects come from other people: only a plain file, not a pipe or a device, and no giant)
    let read = |p: &PathBuf| crate::platform::stat(p).ok().filter(|m| m.is_file() && m.len() <= MAX_FONT).and_then(|_| std::fs::read(p).ok());
    if let Some(f) = spec.font.as_ref().and_then(read).and_then(|b| FontArc::try_from_vec(b).ok()) {
        return f;
    }
    FontArc::try_from_slice(epaint_default_fonts::UBUNTU_LIGHT).expect("built-in font")
}

/// `spec` drawn into a 16:9 picture `h` pixels high: straight alpha, the colour of the letters
/// (or their outline) carried into the transparent pixels, so filtering leaves no dark fringe.
pub fn render(spec: &TextSpec, h: u32) -> Image {
    let h = h.clamp(16, 2160);
    let w = (h as f32 * 16.0 / 9.0).round() as u32;
    let f = font(spec);
    let px = spec.px(h);
    let (wu, hu) = (w as usize, h as usize);
    let mut fill = vec![0f32; wu * hu];
    for l in layout(spec, &f, h) {
        let g = l.id.with_scale_and_position(PxScale::from(px), ab_glyph::point(l.x, l.y));
        if let Some(o) = f.outline_glyph(g) {
            let b = o.px_bounds();
            o.draw(|gx, gy, c| {
                let (xx, yy) = (b.min.x as i32 + gx as i32, b.min.y as i32 + gy as i32);
                if xx >= 0 && yy >= 0 && (xx as usize) < wu && (yy as usize) < hu {
                    let i = yy as usize * wu + xx as usize;
                    fill[i] = (fill[i] + c).min(1.0);
                }
            });
        }
    }
    // outline: the letters grown by a disc (max filter)
    let r = ((if spec.outline_w.is_finite() { spec.outline_w.clamp(0.0, 1.0) } else { 0.0 } * px).round() as i32).min(h as i32 / 2);
    let edge = if r > 0 {
        let e = grown(&fill, wu, r as usize);
        Some(e)
    } else {
        None
    };
    let mut img = Image::new(w, h);
    for i in 0..wu * hu {
        let a = fill[i];
        let (rgb, alpha) = match &edge {
            // letters over their outline
            Some(e) => {
                let al = a + e[i] * (1.0 - a);
                let mix = if al > 0.0 { a / al } else { 0.0 };
                (std::array::from_fn::<f32, 3, _>(|k| spec.outline[k] as f32 + (spec.color[k] as f32 - spec.outline[k] as f32) * mix), al)
            }
            None => (spec.color.map(|c| c as f32), a),
        };
        let (rgb, alpha) = match spec.bg {
            Some(bg) => (std::array::from_fn(|k| bg[k] as f32 + (rgb[k] - bg[k] as f32) * alpha), 1.0),
            None => (rgb, alpha),
        };
        img.px[i * 4..i * 4 + 4].copy_from_slice(&[rgb[0] as u8, rgb[1] as u8, rgb[2] as u8, (alpha * 255.0).round() as u8]);
    }
    img
}

/// `fill` (rows of `w`) with every pixel spread over a disc of radius `r` with a soft rim one
/// pixel wide: the most of what reaches each pixel. The full part of each of the disc's rows
/// is a running maximum, so big outlines on big pictures stay quick.
pub(super) fn grown(fill: &[f32], w: usize, r: usize) -> Vec<f32> {
    let mut e = vec![0f32; fill.len()];
    let h = fill.len() / w.max(1);
    // the part of each row with something in it
    let used: Vec<Option<(usize, usize)>> = fill.chunks_exact(w).map(|l| Some((l.iter().position(|v| *v > 0.0)?, l.iter().rposition(|v| *v > 0.0)? + 1))).collect();
    let threads = if h * r < 4000 { 1 } else { std::thread::available_parallelism().map_or(1, |n| n.get()).min(8) };
    let band = h.div_ceil(threads).max(1);
    std::thread::scope(|s| {
        for (i, to) in e.chunks_mut(band * w).enumerate() {
            let used = &used;
            s.spawn(move || grow_rows(fill, used, w, r, i * band, to));
        }
    });
    e
}

/// The rows from `y0` of `grown`.
fn grow_rows(fill: &[f32], used: &[Option<(usize, usize)>], w: usize, r: usize, y0: usize, out: &mut [f32]) {
    let ri = r as i32;
    let (mut pad, mut left, mut right) = (Vec::new(), Vec::new(), Vec::new());
    for dy in -ri..=ri {
        let k = |dx: i32| (r as f32 + 0.5 - ((dx * dx + dy * dy) as f32).sqrt()).clamp(0.0, 1.0);
        // -full..full of this row of the disc are covered whole
        let full = (0..=ri).take_while(|dx| k(*dx) >= 1.0).count();
        let rim: Vec<(i32, f32)> = (full as i32..=ri + 1).flat_map(|dx| [(dx, k(dx)), (-dx, k(dx))]).filter(|x| x.1 > 0.0).collect();
        for (oy, to) in out.chunks_exact_mut(w).enumerate() {
            let y = (y0 + oy) as i32 - dy;
            let Some((a, b)) = usize::try_from(y).ok().and_then(|y| *used.get(y)?) else { continue };
            let from = &fill[y as usize * w + a..y as usize * w + b];
            if full > 0 {
                // van Herk: maxima from both ends of blocks as long as the window, with room for
                // whole windows on both sides
                let (reach, win) = (full - 1, 2 * full - 1);
                pad.clear();
                pad.resize(2 * reach, 0.0);
                pad.extend_from_slice(from);
                pad.resize(from.len() + 4 * reach, 0.0);
                left.clone_from(&pad);
                right.clone_from(&pad);
                for c in left.chunks_mut(win) {
                    let mut m = 0f32;
                    c.iter_mut().for_each(|v| {
                        m = m.max(*v);
                        *v = m;
                    });
                }
                for c in right.chunks_mut(win) {
                    let mut m = 0f32;
                    c.iter_mut().rev().for_each(|v| {
                        m = m.max(*v);
                        *v = m;
                    });
                }
                let (x0, x1) = (a.saturating_sub(reach), (b + reach).min(w));
                let lo = x0 + reach - a;
                for ((t, r), l) in to[x0..x1].iter_mut().zip(&right[lo..]).zip(&left[lo + 2 * reach..]) {
                    *t = t.max(*r).max(*l);
                }
            }
            for &(dx, k) in &rim {
                let (x0, x1) = ((a as i32 + dx).max(0), (b as i32 + dx).min(w as i32));
                if x0 < x1 {
                    let src = &from[(x0 - dx) as usize - a..(x1 - dx) as usize - a];
                    for (t, v) in to[x0 as usize..x1 as usize].iter_mut().zip(src) {
                        *t = t.max(v * k);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The quick outline is the plain one: each pixel's most over the whole disc.
    #[test]
    fn outlines_grow_by_a_disc() {
        let (w, h) = (61usize, 40usize);
        let mut x = 7u32;
        let mut fill = vec![0f32; w * h];
        for (i, v) in fill.iter_mut().enumerate() {
            x = x.wrapping_mul(1664525).wrapping_add(1013904223);
            let edge = i % w == 0 || i % w == w - 1 || i < w;
            if (x >> 16) % if edge { 9 } else { 60 } == 0 {
                *v = ((x >> 8) & 255) as f32 / 255.0;
            }
        }
        for r in [1usize, 2, 3, 5, 9, 24, 110] {
            let e = grown(&fill, w, r);
            for (i, got) in e.iter().enumerate() {
                let (px, py) = ((i % w) as i32, (i / w) as i32);
                let want = fill.iter().enumerate().fold(0f32, |m, (j, v)| {
                    let (dx, dy) = ((j % w) as i32 - px, (j / w) as i32 - py);
                    m.max(v * (r as f32 + 0.5 - ((dx * dx + dy * dy) as f32).sqrt()).clamp(0.0, 1.0))
                });
                assert!((got - want).abs() < 1e-6, "radius {r} at {px}, {py}: {got}, not {want}");
            }
        }
        // nonsense from a project file draws something, quickly
        for (size, outline_w) in [(f32::NAN, 1e30), (f32::INFINITY, f32::NAN), (-1.0, -1.0)] {
            let s = TextSpec { size, outline_w, font: Some("/dev/zero".into()), ..Default::default() };
            assert!(!s.sane());
            render(&s, 64);
        }
        // a big one at a render's size
        let t = std::time::Instant::now();
        render(&TextSpec { text: "W".into(), size: 1.0, outline_w: 0.1, ..Default::default() }, 2160);
        assert!(t.elapsed().as_secs_f32() < 10.0, "{:?}", t.elapsed());
    }

    #[test]
    fn text_pictures() {
        let spec = TextSpec { text: "HI".into(), size: 0.5, ..Default::default() };
        let p = text_source(&spec);
        assert!(is_text(&p) && !crate::video::is_video(&p));
        assert_eq!(source_text(&p), Some(spec.clone()));
        let img = render(&spec, 90);
        assert_eq!((img.w, img.h), (160, 90));
        let alpha = |x: u32, y: u32| img.px[((y * img.w + x) * 4 + 3) as usize];
        // corners are see-through, the middle line crosses letters
        assert_eq!(alpha(1, 1), 0);
        assert!((0..img.w).any(|x| alpha(x, 45) > 200));
        // white letters, black outline: both colours appear, nothing else
        let mut white = 0;
        let mut black = 0;
        for p in img.px.chunks_exact(4).filter(|p| p[3] > 250) {
            if p[0] > 240 {
                white += 1;
            } else if p[0] < 15 {
                black += 1;
            }
        }
        assert!(white > 50 && black > 50, "{white} {black}");
        // left-aligned text starts further left than right-aligned
        let first = |a: u8| {
            let img = render(&TextSpec { align: a, ..spec.clone() }, 90);
            (0..img.w).find(|&x| (0..img.h).any(|y| img.px[((y * img.w + x) * 4 + 3) as usize] > 0)).unwrap()
        };
        assert!(first(0) < first(1) && first(1) < first(2));
        // a box behind: opaque everywhere
        let b = render(&TextSpec { bg: Some([10, 20, 30]), ..spec }, 90);
        assert!(b.px.chunks_exact(4).all(|p| p[3] == 255));
        assert_eq!(&b.px[..3], &[10, 20, 30]);
    }
}
