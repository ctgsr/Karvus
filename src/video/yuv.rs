//! Pictures as video files keep them: YUV 4:2:0 (BT.601, limited range; what ffmpeg makes of RGB
//! unless told otherwise). An export hands these over instead of RGBA: less than half the bytes, and
//! nothing left for ffmpeg to convert. The card makes them itself (`yuv` in tools.wgsl).

use super::media::Image;
use rayon::prelude::*;

/// Bytes of a `w` × `h` picture (both even).
pub fn size(w: u32, h: u32) -> usize {
    w as usize * h as usize * 3 / 2
}

/// `img` (even sides) as planes one after another: brightness, blue, red.
pub fn from_rgba(img: &Image, out: &mut Vec<u8>) {
    let (w, h) = (img.w as usize, img.h as usize);
    out.resize(size(img.w, img.h), 0);
    let (y, uv) = out.split_at_mut(w * h);
    let (u, v) = uv.split_at_mut(w * h / 4);
    let level = |base: f32, k: [f32; 3], c: [f32; 3]| (base + (k[0] * c[0] + k[1] * c[1] + k[2] * c[2]) / 255.0 + 0.5) as u8;
    let rows = y.par_chunks_exact_mut(w * 2).zip(u.par_chunks_exact_mut(w / 2).zip(v.par_chunks_exact_mut(w / 2)));
    rows.zip(img.px.par_chunks_exact(w * 8)).for_each(|((y, (u, v)), px)| {
        for (y, p) in y.iter_mut().zip(px.chunks_exact(4)) {
            *y = level(16.0, [65.481, 128.553, 24.966], [p[0] as f32, p[1] as f32, p[2] as f32]);
        }
        let (top, low) = px.split_at(w * 4);
        for ((u, v), (a, b)) in u.iter_mut().zip(v).zip(top.chunks_exact(8).zip(low.chunks_exact(8))) {
            let c = [0, 1, 2].map(|i| (a[i] as u32 + a[i + 4] as u32 + b[i] as u32 + b[i + 4] as u32) as f32 / 4.0);
            *u = level(128.0, [-37.797, -74.203, 112.0], c);
            *v = level(128.0, [112.0, -93.786, -18.214], c);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Plain colours come out as the standard has them, each plane in its place.
    #[test]
    fn known_colours() {
        for (rgb, yuv) in [([0, 0, 0], [16, 128, 128]), ([255, 255, 255], [235, 128, 128]), ([255, 0, 0], [81, 90, 240]), ([0, 255, 0], [145, 54, 34]), ([0, 0, 255], [41, 240, 110])] {
            let mut img = Image::new(6, 10);
            img.px.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]));
            let mut out = Vec::new();
            from_rgba(&img, &mut out);
            assert_eq!(out.len(), 90);
            assert!(out[..60].iter().all(|v| *v == yuv[0]) && out[60..75].iter().all(|v| *v == yuv[1]) && out[75..].iter().all(|v| *v == yuv[2]), "{rgb:?}: {out:?}");
        }
    }
}
