//! VEGAS's own video effects as Karvus's. Their maths is measured (see `veg`): brightness and
//! contrast, black and white, inversion and hue come out the same, blurs as wide as they were,
//! spheres, masks and keys close to it.

use super::veg::{Curve, Fx, Key as VegKey};
use super::veg_sound::ease;
use crate::video::fx::{VideoFx, VideoFxType as F};
use crate::video::model::Ease;
use crate::video::motion::Key;

/// What an effect is measured against, and when: `beat` turns its seconds into beats from the
/// clip's start.
pub(super) struct Cx<'a> {
    pub size: (f64, f64),
    pub beat: &'a dyn Fn(f64) -> f64,
}

/// An effect here, and one of its parameters.
struct Made<'a> {
    f: VideoFx,
    from: &'a Fx,
    cx: &'a Cx<'a>,
}

impl Made<'_> {
    fn put(&mut self, i: usize, v: f64) {
        if let (Some(p), Some(x), true) = (self.f.kind.params().get(i), self.f.params.get_mut(i), v.is_finite()) {
            *x = (v as f32).clamp(p.min, p.max);
        }
    }
    /// Parameter `i` from one of the effect's, with its keyframes.
    fn take(&mut self, i: usize, name: &str, or: f64, map: impl Fn(f64) -> f64) {
        self.put(i, map(self.from.num(name, or)));
        let keys: &[VegKey<f64>] = self.from.keys(name);
        let Some(p) = self.f.kind.params().get(i) else { return };
        let made: Vec<Key> = keys.iter().map(|k| Key { at: (self.cx.beat)(k.t), v: (map(k.v) as f32).clamp(p.min, p.max), ease: ease(k.curve) }).filter(|k| k.at.is_finite() && k.v.is_finite()).collect();
        match &made[..] {
            [] => {}
            all if all.iter().all(|k| k.v == all[0].v) => self.f.params[i] = all[0].v,
            _ => {
                self.f.keys.insert(i as u16, made);
            }
        }
    }
}

impl Made<'_> {
    /// A turn of the colours: the parameter goes half a turn each way, so one that goes on past
    /// it comes back in at the other end.
    fn hue(&mut self, i: usize, name: &str) {
        self.put(i, hue(self.from.num(name, 0.0) * 360.0));
        let keys = self.from.keys(name);
        let (Some(first), Some(last)) = (keys.first(), keys.last()) else { return };
        if keys.iter().all(|k| k.v == first.v) {
            return;
        }
        let side = |v: f64| ((v * 360.0 + 180.0) / 360.0).floor();
        if keys.iter().all(|k| side(k.v) == side(first.v)) {
            let by = side(first.v) * 360.0;
            return self.take(i, name, 0.0, |v| v * 360.0 - by);
        }
        let mut out: Vec<Key> = Vec::new();
        let mut put = |t: f64, v: f64, hold: bool| {
            let at = (self.cx.beat)(t);
            if at.is_finite() && out.last().is_none_or(|k| at - k.at > 2e-3) {
                out.push(Key { at, v: v as f32, ease: if hold { Ease::Hold } else { Ease::Linear } });
            }
        };
        for (a, b) in keys.iter().zip(&keys[1..]) {
            const N: usize = 16;
            let v = |k: usize| a.v + (b.v - a.v) * a.curve.at(k as f64 / N as f64);
            for k in 0..N {
                // (the step over the edge is a jump)
                put(a.t + (b.t - a.t) * k as f64 / N as f64, hue(v(k) * 360.0), side(v(k)) != side(v(k + 1)) || a.curve == Curve::Hold);
            }
        }
        put(last.t, hue(last.v * 360.0), true);
        self.f.keys.insert(i as u16, out);
    }
}

/// The effect here (None: there is none like it). `lost` hears what it can't do.
pub(super) fn convert(fx: &Fx, cx: &Cx, lost: &mut dyn FnMut(String)) -> Option<VideoFx> {
    let new = |kind: F| Made { f: VideoFx::new(kind), from: fx, cx };
    // the longest a value gets
    let most = |name: &str| fx.keys(name).iter().map(|k| k.v).chain([fx.num(name, 0.0)]).fold(0.0, f64::max);
    let (w, h) = cx.size;
    let centre = |m: &mut Made, x: usize, y: usize| {
        let c = fx.pair("Center").unwrap_or([0.5, 0.5]);
        m.put(x, c[0]);
        m.put(y, 1.0 - c[1]);
    };
    let m = match fx.id.as_str() {
        "brightnessandcontrast" => {
            let mut m = new(F::Color);
            m.take(0, "Brightness", 0.0, |v| v);
            m.take(1, "Contrast", 0.0, |v| 1.0 + v);
            if (fx.num("ContrastCenter", 0.5) - 0.5).abs() > 0.01 {
                lost("the centre of a contrast".into());
            }
            m
        }
        "blackandwhite" => {
            let mut m = new(F::Color);
            m.take(2, "BlendAmount", 1.0, |v| 1.0 - v);
            m
        }
        "invert" => {
            let mut m = new(F::Invert);
            m.take(0, "BlendAmount", 1.0, |v| v);
            m
        }
        "hsladjust" => {
            let mut m = new(F::Color);
            m.hue(3, "AddToHue");
            m.take(2, "Saturation", 1.0, |v| v);
            // a multiplication: contrast around black
            m.take(1, "Luminance", 1.0, |v| v);
            m.take(0, "Luminance", 1.0, |v| 0.5 * v - 0.5);
            m
        }
        "gaussianblur" => {
            let (a, b) = (most("HorizontalRange") * w, most("VerticalRange") * h);
            if a.max(b) < 0.25 {
                return None;
            }
            // (its reach is four times the spread; a streak spreads by its length / √12)
            const STREAK: f64 = 0.866;
            let (name, side, across) = if a >= b { ("HorizontalRange", w, true) } else { ("VerticalRange", h, false) };
            if a.min(b) > 0.25 * a.max(b) {
                let mut m = new(F::Blur);
                m.take(0, name, 0.0, |v| v * side / 2.0);
                m
            } else {
                let mut m = new(F::MotionBlur);
                m.take(0, name, 0.0, |v| v * side * STREAK);
                m.put(1, if across { 0.0 } else { 90.0 });
                m
            }
        }
        "linearblur" => {
            let mut m = new(F::MotionBlur);
            m.take(0, "Amount", 0.05, |v| v * w);
            m.take(1, "Angle", 0.0, |v| hue(-v));
            m
        }
        "radialblur" => {
            let mut m = new(F::ZoomBlur);
            m.take(0, "Amount", 0.1, |v| v);
            centre(&mut m, 1, 2);
            m
        }
        "sharpen" => {
            let mut m = new(F::Sharpen);
            m.take(0, "Amount", 0.5, |v| v);
            m
        }
        "spherize" => {
            let mut m = new(F::Bulge);
            // (half way out, both move the picture as far)
            m.take(0, "Amount", 1.0, |v| -(1.0 - 0.5657 * v.clamp(-1.5, 1.5)).log2());
            // (an ellipse as large as the frame there, a circle here)
            let scale = (fx.num("ScalingHorizontal", 1.0) * fx.num("ScalingVertical", 1.0)).abs().sqrt();
            m.put(1, (w * h).sqrt() / w.min(h) * scale);
            centre(&mut m, 2, 3);
            m
        }
        "cookiecutter" => {
            let mut m = new(F::Mask);
            let r = (w * w + h * h).sqrt();
            // (how far it reaches from its middle for a size of 1, in pixels)
            let (shape, x, y) = match fx.num("Shape", 0.0) as i32 {
                0 => (1.0, r, r),
                1 => (1.0, r * 1.511, r * 1.084),
                2 => (1.0, r * 1.084, r * 1.511),
                3 => (0.0, w, h),
                4 => (2.0, r * 1.3445, r * 1.3445),
                5 => (0.0, r * 0.8862, r * 0.8862),
                _ => {
                    lost("a shape of the effect cookiecutter".into());
                    return None;
                }
            };
            m.put(0, shape);
            m.take(3, "Size", 0.25, |v| v.abs() * x * 4.0 / w);
            m.take(4, "Size", 0.25, |v| v.abs() * y * 4.0 / h);
            let c = fx.pair("Center").unwrap_or([0.5, 0.5]);
            m.put(1, c[0] * 2.0 - 1.0);
            m.put(2, 1.0 - c[1] * 2.0);
            m.take(5, "Feather", 0.0, |v| v);
            m.put(6, fx.num("Method", 0.0));
            if most("Border") > 0.0 {
                lost("the border of the effect cookiecutter".into());
            }
            m
        }
        "chromakeyer" => {
            let c = fx.rgb("color").unwrap_or([0.0, 1.0, 0.0]);
            let (hi, lo) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
            if hi - lo < 0.1 {
                lost("the effect chromakeyer on a grey".into());
                return None;
            }
            let mut m = new(F::ChromaKey);
            m.put(0, hue_of(c, hi, hi - lo));
            let (a, b) = (fx.num("LowThreshold", 0.0), fx.num("HighThreshold", 1.0));
            m.put(1, a.min(b));
            m.put(2, (b - a).abs().max(0.02));
            m.put(3, 0.0);
            m
        }
        "colorcorrector" => {
            let mut m = new(F::Grade);
            m.take(4, "Saturation", 1.0, |v| v);
            m.take(7, "Gamma", 1.0, |v| v);
            m.take(8, "Gain", 1.0, |v| v);
            m.take(6, "Offset", 0.0, |v| v / 255.0);
            if ["Low", "Mid", "High"].iter().any(|n| fx.pair(n).is_some_and(|v| v[1].abs() > 0.01)) {
                lost("the colour wheels of the effect colorcorrector".into());
            }
            m
        }
        "mirror" => {
            // which side stays: 0 the top, 90 the right, 180 the bottom, -90 the left
            let side = (fx.num("Angle", 0.0) / 90.0).round().rem_euclid(4.0) as usize;
            let mut m = new(F::Mirror);
            m.put(0, [2.0, 1.0, 3.0, 0.0][side]);
            m
        }
        _ => {
            lost(format!("the video effect {}", fx.id));
            return None;
        }
    };
    Some(m.f).filter(|f| !f.keys.is_empty() || f.params != f.kind.defaults() || !matches!(f.kind, F::Color | F::Grade))
}

fn hue(deg: f64) -> f64 {
    (deg + 180.0).rem_euclid(360.0) - 180.0
}

fn hue_of(c: [f64; 3], hi: f64, d: f64) -> f64 {
    let [r, g, b] = c;
    60.0 * if hi == r {
        ((g - b) / d).rem_euclid(6.0)
    } else if hi == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    }
}
