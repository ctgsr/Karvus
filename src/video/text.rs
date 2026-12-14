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

fn font(spec: &TextSpec) -> FontArc {
    if let Some(f) = spec.font.as_ref().and_then(|p| std::fs::read(p).ok()).and_then(|b| FontArc::try_from_vec(b).ok()) {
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
    let px = (spec.size.clamp(0.01, 2.0) * h as f32).max(4.0);
    let sf = f.as_scaled(PxScale::from(px));
    let lines: Vec<&str> = spec.text.split('\n').collect();
    let line_h = sf.height() + sf.line_gap();
    let top = (h as f32 - line_h * lines.len() as f32) * 0.5;
    let (wu, hu) = (w as usize, h as usize);
    let mut fill = vec![0f32; wu * hu];
    for (li, line) in lines.iter().enumerate() {
        // width first, for the alignment
        let mut width = 0.0;
        let mut prev = None;
        for ch in line.chars() {
            let id = f.glyph_id(ch);
            if let Some(p) = prev {
                width += sf.kern(p, id);
            }
            width += sf.h_advance(id);
            prev = Some(id);
        }
        let margin = px * 0.3;
        let mut x = match spec.align {
            0 => margin,
            2 => w as f32 - margin - width,
            _ => (w as f32 - width) * 0.5,
        };
        let base = top + li as f32 * line_h + sf.ascent();
        let mut prev = None;
        for ch in line.chars() {
            let id = f.glyph_id(ch);
            if let Some(p) = prev {
                x += sf.kern(p, id);
            }
            let g = id.with_scale_and_position(PxScale::from(px), ab_glyph::point(x, base));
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
            x += sf.h_advance(id);
            prev = Some(id);
        }
    }
    // outline: the letters grown by a disc (max filter)
    let r = (spec.outline_w.max(0.0) * px).round() as i32;
    let edge = if r > 0 {
        let mut e = vec![0f32; wu * hu];
        let offs: Vec<(i32, i32, f32)> = (-r - 1..=r + 1).flat_map(|dy| (-r - 1..=r + 1).map(move |dx| (dx, dy))).filter_map(|(dx, dy)| {
            // a soft rim, one pixel wide
            let k = (r as f32 + 0.5 - ((dx * dx + dy * dy) as f32).sqrt()).clamp(0.0, 1.0);
            (k > 0.0).then_some((dx, dy, k))
        }).collect();
        for y in 0..hu as i32 {
            for x in 0..wu as i32 {
                let mut m = 0f32;
                for &(dx, dy, k) in &offs {
                    let (xx, yy) = (x + dx, y + dy);
                    if xx >= 0 && yy >= 0 && xx < wu as i32 && yy < hu as i32 {
                        m = m.max(fill[yy as usize * wu + xx as usize] * k);
                        if m >= 1.0 {
                            break;
                        }
                    }
                }
                e[y as usize * wu + x as usize] = m;
            }
        }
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

#[cfg(test)]
mod tests {
    use super::*;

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
