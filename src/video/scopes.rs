//! Video scopes for the preview: waveform (luma), RGB parade, histogram and vectorscope,
//! drawn from a frame into a small RGBA picture.

use super::media::Image;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Scope {
    #[default]
    Off,
    Waveform,
    Parade,
    Histogram,
    Vectorscope,
}

impl Scope {
    pub const ALL: [Scope; 5] = [Scope::Off, Scope::Waveform, Scope::Parade, Scope::Histogram, Scope::Vectorscope];
    pub fn label(self) -> &'static str {
        match self {
            Scope::Off => "No scope",
            Scope::Waveform => "Waveform",
            Scope::Parade => "RGB parade",
            Scope::Histogram => "Histogram",
            Scope::Vectorscope => "Vectorscope",
        }
    }
}

const LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

fn luma(p: &[u8]) -> f32 {
    (LUMA[0] * p[0] as f32 + LUMA[1] * p[1] as f32 + LUMA[2] * p[2] as f32) / 255.0
}

/// Every `step`-th pixel of `img` (scopes don't need them all).
fn pixels(img: &Image, budget: usize) -> impl Iterator<Item = (u32, u32, &[u8])> {
    let n = (img.w as usize * img.h as usize).max(1);
    let step = ((n as f32 / budget as f32).sqrt().floor() as u32).max(1);
    let w = img.w;
    (0..img.h).step_by(step as usize).flat_map(move |y| (0..w).step_by(step as usize).map(move |x| (x, y))).map(move |(x, y)| {
        let i = ((y * w + x) * 4) as usize;
        (x, y, &img.px[i..i + 4])
    })
}

/// Counts to brightness: a log curve, so faint traces still show.
fn glow(count: u32, max: u32) -> f32 {
    if count == 0 {
        return 0.0;
    }
    ((count as f32).ln_1p() / (max.max(1) as f32).ln_1p()).clamp(0.0, 1.0).powf(0.6)
}

fn put(out: &mut Image, x: u32, y: u32, c: [f32; 3]) {
    if x >= out.w || y >= out.h {
        return;
    }
    let i = ((y * out.w + x) * 4) as usize;
    for k in 0..3 {
        out.px[i + k] = (out.px[i + k] as f32 + c[k] * 255.0).min(255.0) as u8;
    }
}

fn line(out: &mut Image, x0: u32, x1: u32, y: u32, c: [f32; 3]) {
    for x in x0..x1 {
        put(out, x, y, c);
    }
}

/// `img`'s scope at `w` × `h` (dark, translucent background; alpha is kept for the overlay).
pub fn draw(scope: Scope, img: &Image, w: u32, h: u32) -> Image {
    let mut out = Image::new(w, h);
    for p in out.px.chunks_exact_mut(4) {
        p.copy_from_slice(&[8, 8, 10, 200]);
    }
    if img.w == 0 || img.h == 0 || scope == Scope::Off {
        return out;
    }
    let budget = 60_000;
    // graticule: 0, 25, 50, 75, 100 %
    let grid = [0.18, 0.18, 0.2];
    match scope {
        Scope::Off => {}
        Scope::Waveform | Scope::Parade => {
            for q in 0..5 {
                let y = ((1.0 - q as f32 / 4.0) * (h - 1) as f32) as u32;
                line(&mut out, 0, w, y, grid);
            }
            let parts: &[(usize, [f32; 3])] = if scope == Scope::Waveform { &[(3, [0.55, 1.0, 0.6])] } else { &[(0, [1.0, 0.3, 0.3]), (1, [0.3, 1.0, 0.4]), (2, [0.35, 0.5, 1.0])] };
            let pw = w / parts.len() as u32;
            for (pi, (ch, col)) in parts.iter().enumerate() {
                let mut counts = vec![0u32; (pw * h) as usize];
                for (x, _, p) in pixels(img, budget) {
                    let v = if *ch == 3 { luma(p) } else { p[*ch] as f32 / 255.0 };
                    let cx = (x as u64 * pw as u64 / img.w as u64) as u32;
                    let cy = ((1.0 - v) * (h - 1) as f32).round() as u32;
                    counts[(cy * pw + cx) as usize] += 1;
                }
                let max = counts.iter().copied().max().unwrap_or(1);
                for y in 0..h {
                    for x in 0..pw {
                        let g = glow(counts[(y * pw + x) as usize], max);
                        if g > 0.0 {
                            put(&mut out, pi as u32 * pw + x, y, col.map(|c| c * g));
                        }
                    }
                }
            }
        }
        Scope::Histogram => {
            let mut bins = [[0u32; 256]; 3];
            for (_, _, p) in pixels(img, budget) {
                for k in 0..3 {
                    bins[k][p[k] as usize] += 1;
                }
            }
            let max = bins.iter().flat_map(|b| b.iter()).copied().max().unwrap_or(1).max(1);
            let cols = [[0.75, 0.2, 0.2], [0.2, 0.75, 0.25], [0.25, 0.35, 0.8]];
            for x in 0..w {
                let b = (x as usize * 256 / w as usize).min(255);
                for k in 0..3 {
                    let top = ((1.0 - (bins[k][b] as f32 / max as f32).sqrt()) * (h - 1) as f32) as u32;
                    for y in top..h {
                        put(&mut out, x, y, cols[k]);
                    }
                }
            }
        }
        Scope::Vectorscope => {
            let s = w.min(h);
            let (ox, oy) = ((w - s) / 2, (h - s) / 2);
            let r = s as f32 * 0.5 - 2.0;
            let (cx, cy) = (ox as f32 + s as f32 * 0.5, oy as f32 + s as f32 * 0.5);
            // circle, axes and the skin-tone line
            for i in 0..720 {
                let a = i as f32 / 720.0 * std::f32::consts::TAU;
                put(&mut out, (cx + r * a.cos()) as u32, (cy + r * a.sin()) as u32, grid);
            }
            line(&mut out, ox, ox + s, cy as u32, grid.map(|g| g * 0.6));
            for y in oy..oy + s {
                put(&mut out, cx as u32, y, grid.map(|g| g * 0.6));
            }
            let skin = (-123.0f32).to_radians();
            for i in 0..(r as u32) {
                put(&mut out, (cx + i as f32 * skin.cos()) as u32, (cy + i as f32 * skin.sin()) as u32, [0.35, 0.25, 0.15]);
            }
            let mut counts = vec![0u32; (s * s) as usize];
            for (_, _, p) in pixels(img, budget) {
                let (u, v) = cbcr(p);
                let x = ((u * 2.0 * r) + s as f32 * 0.5).round();
                let y = ((-v * 2.0 * r) + s as f32 * 0.5).round();
                if x >= 0.0 && y >= 0.0 && (x as u32) < s && (y as u32) < s {
                    counts[(y as u32 * s + x as u32) as usize] += 1;
                }
            }
            let max = counts.iter().copied().max().unwrap_or(1);
            for y in 0..s {
                for x in 0..s {
                    let g = glow(counts[(y * s + x) as usize], max);
                    if g > 0.0 {
                        put(&mut out, ox + x, oy + y, [0.6 * g, 1.0 * g, 0.7 * g]);
                    }
                }
            }
        }
    }
    out
}

/// Cb, Cr of a pixel (−0.5..0.5).
fn cbcr(p: &[u8]) -> (f32, f32) {
    let (r, g, b) = (p[0] as f32 / 255.0, p[1] as f32 / 255.0, p[2] as f32 / 255.0);
    (-0.1687 * r - 0.3313 * g + 0.5 * b, 0.5 * r - 0.4187 * g - 0.0813 * b)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(rgb: [u8; 3]) -> Image {
        let mut img = Image::new(64, 36);
        for p in img.px.chunks_exact_mut(4) {
            p.copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
        img
    }

    /// The brightest spot of a scope (ignores the graticule's dim grey).
    fn brightest(s: &Image) -> (u32, u32) {
        let mut best = (0, 0, 0u32);
        for y in 0..s.h {
            for x in 0..s.w {
                let i = ((y * s.w + x) * 4) as usize;
                let v = s.px[i] as u32 + s.px[i + 1] as u32 + s.px[i + 2] as u32;
                if v > best.2 {
                    best = (x, y, v);
                }
            }
        }
        (best.0, best.1)
    }

    #[test]
    fn scopes_place_colours() {
        // a grey frame: the waveform's trace at mid height
        let (_, y) = brightest(&draw(Scope::Waveform, &solid([128, 128, 128]), 200, 101));
        assert!((y as i32 - 50).abs() <= 1, "{y}");
        // white: the trace at the top
        let (_, y) = brightest(&draw(Scope::Waveform, &solid([255, 255, 255]), 200, 101));
        assert!(y <= 1);
        // red in the parade: high in the first third, at the bottom in the others
        let p = draw(Scope::Parade, &solid([255, 0, 0]), 300, 101);
        let at = |x: u32, y: u32| p.px[((y * p.w + x) * 4) as usize..][..3].to_vec();
        assert!(at(50, 0)[0] > 150 && at(150, 100)[1] > 150 && at(250, 100)[2] > 150);
        // vectorscope: red sits up and to the left of the middle (Cr up, Cb down), blue right
        let (x, y) = brightest(&draw(Scope::Vectorscope, &solid([255, 0, 0]), 101, 101));
        assert!(x < 50 && y < 30, "red at {x},{y}");
        let (x, _) = brightest(&draw(Scope::Vectorscope, &solid([0, 0, 255]), 101, 101));
        assert!(x > 80, "blue at {x}");
        // histogram of black: a bar at the far left only
        let hst = draw(Scope::Histogram, &solid([0, 0, 0]), 256, 50);
        let col = |x: u32| hst.px[((25 * hst.w + x) * 4) as usize] as u32 + hst.px[((25 * hst.w + x) * 4 + 1) as usize] as u32;
        assert!(col(0) > 100 && col(128) < 40);
    }
}
