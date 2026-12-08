//! EQ: 8 bands (bell, shelves, cuts up to 48 dB/oct, notch, band pass) and an output gain.

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{biquad_coeffs, choice, lin, log, toggle, ParamDesc};
use crate::dsp::rt::{biquad_db, db_to_gain, Biquad, Coeffs, Smoother, BYPASS};
use crate::plugins::MidiEvent;

pub const TYPES: &[&str] = &["Bell", "Low shelf", "High shelf", "Low cut", "High cut", "Notch", "Band pass"];
pub const SLOPES: &[&str] = &["12 dB/oct", "24 dB/oct", "36 dB/oct", "48 dB/oct"];
pub const BANDS: usize = 8;
/// Parameters per band: On, Type, Freq, Gain, Q, Slope.
pub const PER_BAND: usize = 6;
pub const ON: usize = 0;
pub const TYPE: usize = 1;
pub const FREQ: usize = 2;
pub const GAIN: usize = 3;
pub const Q: usize = 4;
pub const SLOPE: usize = 5;
pub const OUTPUT: usize = BANDS * PER_BAND;

macro_rules! eq_params {
    ($( ($n:literal, $f:expr, $t:expr) ),*) => {
        &[
            $(
                toggle(concat!($n, " On"), false),
                choice(concat!($n, " Type"), TYPES, $t),
                log(concat!($n, " Freq"), 20.0, 20000.0, $f, "Hz"),
                lin(concat!($n, " Gain"), -24.0, 24.0, 0.0, "dB"),
                log(concat!($n, " Q"), 0.1, 18.0, 0.707, ""),
                choice(concat!($n, " Slope"), SLOPES, 1.0),
            )*
            lin("Output", -24.0, 24.0, 0.0, "dB"),
        ]
    };
}

const P: &[ParamDesc] = eq_params!((1, 40.0, 3.0), (2, 100.0, 1.0), (3, 250.0, 0.0), (4, 600.0, 0.0), (5, 1500.0, 0.0), (6, 3500.0, 0.0), (7, 8000.0, 2.0), (8, 16000.0, 4.0));

pub static DESC: Desc = Desc {
    id: "karvus.eq",
    name: "EQ",
    category: "Mixing",
    instrument: false,
    help: "8-band EQ. Click the graph to add a band, drag a dot to move it, wheel over a dot for Q, right-click a dot to turn it off.",
    params: P,
    meters: 0,
    scope: 4096,
    new: || Box::new(Eq::default()),
};

/// The filter of band `b` for parameter values `p`: coefficients and how many times to run
/// it (cuts cascade for steeper slopes). None when the band is off.
pub fn band_filter(p: &[f32], b: usize, sr: f32) -> Option<(Coeffs, usize)> {
    let o = b * PER_BAND;
    if p[o + ON] < 0.5 {
        return None;
    }
    let (f, g, q) = (p[o + FREQ].min(sr * 0.49), p[o + GAIN], p[o + Q]);
    let ty = p[o + TYPE].round() as usize;
    let rbj = [4, 5, 6, 1, 0, 3, 2][ty.min(6)];
    let stages = if ty == 3 || ty == 4 { p[o + SLOPE].round() as usize + 1 } else { 1 };
    Some((biquad_coeffs(rbj, f, q, g, sr), stages))
}

/// Total response at `f` Hz, in dB (without the output gain).
pub fn response_db(p: &[f32], f: f32, sr: f32) -> f32 {
    (0..BANDS).filter_map(|b| band_filter(p, b, sr)).map(|(c, n)| biquad_db(c, f, sr) * n as f32).sum()
}

#[derive(Default)]
struct Eq {
    /// [channel][band][stage]
    f: [[[Biquad; 4]; BANDS]; 2],
    active: [usize; BANDS],
    last: Vec<f32>,
    out: Smoother,
    mono: Vec<f32>,
}

impl Dsp for Eq {
    fn reset(&mut self, sr: f32) {
        self.f = Default::default();
        self.active = [0; BANDS];
        self.last = Vec::with_capacity(P.len());
        self.out.reset(sr, 20.0);
        self.mono = vec![0.0; crate::plugins::BLOCK];
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        if self.last.as_slice() != p {
            for b in 0..BANDS {
                let (c, n) = band_filter(p, b, cx.sr).unwrap_or((BYPASS, 0));
                if n > self.active[b] {
                    // a band coming on starts from silence, not from stale state
                    for ch in self.f.iter_mut() {
                        for s in ch[b].iter_mut() {
                            s.clear();
                        }
                    }
                }
                self.active[b] = n;
                for ch in self.f.iter_mut() {
                    for s in ch[b].iter_mut() {
                        s.c = c;
                    }
                }
            }
            self.last.clear();
            self.last.extend_from_slice(p);
        }
        let g = db_to_gain(p[OUTPUT]);
        let [ol, or] = output;
        let n = ol.len();
        for i in 0..n {
            let gi = self.out.next(g);
            let mut x = [input[0][i], input[1][i]];
            for (c, xc) in x.iter_mut().enumerate() {
                for b in 0..BANDS {
                    for s in self.f[c][b].iter_mut().take(self.active[b]) {
                        *xc = s.next(*xc);
                    }
                }
            }
            ol[i] = x[0] * gi;
            or[i] = x[1] * gi;
        }
        if let Some(sc) = &cx.shared.scope {
            let m = n.min(self.mono.len());
            for i in 0..m {
                self.mono[i] = 0.5 * (ol[i] + or[i]);
            }
            sc.write(&self.mono[..m]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine};

    fn gain_at(hz: f32, set: &[(&str, f32)]) -> f32 {
        let x = sine(hz, 0.5, 0.25, 48000);
        let y = render("karvus.eq", set, &x);
        20.0 * (rms(&y.channels[0][12000..]) / rms(&x.channels[0][12000..])).log10()
    }

    #[test]
    fn bell_and_cut() {
        let bell = [("3 On", 1.0), ("3 Freq", 1000.0), ("3 Gain", 6.0), ("3 Q", 1.0)];
        let g = gain_at(1000.0, &bell);
        assert!((g - 6.0).abs() < 0.2, "bell +6 dB at centre: {g}");
        assert!(gain_at(100.0, &bell).abs() < 0.3, "bell leaves 100 Hz alone");
        // a 48 dB/oct low cut at 1 kHz: 2 octaves below is far down
        let cut = [("1 On", 1.0), ("1 Freq", 1000.0), ("1 Slope", 3.0)];
        let g = gain_at(250.0, &cut);
        assert!(g < -80.0, "low cut: {g}");
        assert!(gain_at(8000.0, &cut).abs() < 0.5);
        // the drawn curve matches what is heard
        let mut p: Vec<f32> = super::P.iter().map(|d| d.default).collect();
        p[2 * super::PER_BAND + super::ON] = 1.0;
        p[2 * super::PER_BAND + super::FREQ] = 1000.0;
        p[2 * super::PER_BAND + super::GAIN] = 6.0;
        p[2 * super::PER_BAND + super::Q] = 1.0;
        assert!((super::response_db(&p, 1000.0, 48000.0) - 6.0).abs() < 0.05);
    }
}
