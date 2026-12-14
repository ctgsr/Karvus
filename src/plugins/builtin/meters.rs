//! Metering devices after Ardour's: a Loudness meter (EBU R128: momentary, short-term,
//! integrated, loudness range, true peak) and a Correlation meter with a goniometer. Both
//! pass the sound through untouched.

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{choice, lin, ParamDesc};
use crate::dsp::loudness::R128;
use crate::plugins::MidiEvent;

pub const TARGETS: &[&str] = &["-14 LUFS (streaming)", "-16 LUFS (podcasts)", "-23 LUFS (EBU broadcast)", "-24 LUFS (ATSC broadcast)", "-9 LUFS (loud club)"];
pub const TARGET_LUFS: [f32; 5] = [-14.0, -16.0, -23.0, -24.0, -9.0];

const LOUD_P: &[ParamDesc] = &[choice("Target", TARGETS, 0.0)];
pub const L_M: usize = 0;
pub const L_S: usize = 1;
pub const L_I: usize = 2;
pub const L_LRA: usize = 3;
pub const L_TP: usize = 4;
/// Set by the panel to start a new measurement; the device clears it.
pub const L_RESET: usize = 5;
/// History of the momentary loudness, one value per 100 ms (60 s).
pub const L_HISTORY: usize = 600;

pub static LOUDNESS: Desc = Desc {
    id: "karvus.loudness",
    name: "Loudness meter",
    category: "Analysis",
    instrument: false,
    help: "EBU R128 loudness: momentary (400 ms), short-term (3 s), integrated over the whole run, loudness range and true peak. Put it last on the master and play the song through; Reset starts again.",
    params: LOUD_P,
    meters: 6,
    scope: L_HISTORY,
    new: || Box::new(Loud { m: None }),
};

struct Loud {
    m: Option<R128>,
}

impl Dsp for Loud {
    fn reset(&mut self, sr: f32) {
        self.m = Some(R128::new(sr));
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let [ol, or] = output;
        ol.copy_from_slice(input[0]);
        or.copy_from_slice(input[1]);
        let Some(m) = &mut self.m else { return };
        let sh = cx.shared;
        if sh.meter(L_RESET) > 0.5 {
            m.reset();
            sh.set_meter(L_RESET, 0.0);
        }
        let before = m.blocks();
        m.process(input[0], input[1]);
        if m.blocks() != before {
            sh.set_meter(L_M, m.momentary());
            sh.set_meter(L_S, m.short_term());
            sh.set_meter(L_I, m.integrated());
            sh.set_meter(L_LRA, m.lra());
            if let Some(s) = &sh.scope {
                s.write(&[m.momentary()]);
            }
        }
        sh.set_meter(L_TP, m.true_peak_db());
    }
}

const CORR_P: &[ParamDesc] = &[lin("Window", 50.0, 1000.0, 300.0, "ms")];
pub const C_CORR: usize = 0;
pub const C_BAL: usize = 1;
pub const C_WIDTH: usize = 2;
/// Recent samples, interleaved left / right, for the goniometer.
pub const C_SCOPE: usize = 4096;

pub static CORRELATION: Desc = Desc {
    id: "karvus.correlation",
    name: "Correlation meter",
    category: "Analysis",
    instrument: false,
    help: "Phase correlation (+1 mono, 0 wide, below 0 parts cancel in mono), left / right balance and width, and a goniometer: a vertical line is mono, a circle is wide, a horizontal line is out of phase.",
    params: CORR_P,
    meters: 3,
    scope: C_SCOPE,
    new: || Box::new(Corr::default()),
};

#[derive(Default)]
struct Corr {
    sr: f32,
    ll: f64,
    rr: f64,
    lr: f64,
    mm: f64,
    ss: f64,
    buf: Vec<f32>,
}

impl Dsp for Corr {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, buf: Vec::with_capacity(crate::plugins::BLOCK * 2), ..Default::default() };
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let [ol, or] = output;
        ol.copy_from_slice(input[0]);
        or.copy_from_slice(input[1]);
        let k = 1.0 - (-1.0 / (cx.p[0] as f64 / 1000.0 * self.sr as f64)).exp();
        self.buf.clear();
        for (&l, &r) in input[0].iter().zip(input[1]) {
            let (l, r) = (l as f64, r as f64);
            self.ll += (l * l - self.ll) * k;
            self.rr += (r * r - self.rr) * k;
            self.lr += (l * r - self.lr) * k;
            let (m, s) = (l + r, l - r);
            self.mm += (m * m - self.mm) * k;
            self.ss += (s * s - self.ss) * k;
            if self.buf.len() + 2 <= self.buf.capacity() {
                self.buf.push(l as f32);
                self.buf.push(r as f32);
            }
        }
        let sh = cx.shared;
        let quiet = self.ll + self.rr < 1e-10;
        sh.set_meter(C_CORR, if quiet { 1.0 } else { (self.lr / (self.ll * self.rr).sqrt().max(1e-20)).clamp(-1.0, 1.0) as f32 });
        sh.set_meter(C_BAL, if quiet { 0.0 } else { (10.0 * ((self.ll + 1e-20) / (self.rr + 1e-20)).log10()).clamp(-60.0, 60.0) as f32 });
        sh.set_meter(C_WIDTH, if quiet { 0.0 } else { (self.ss / (self.mm + self.ss)).clamp(0.0, 1.0) as f32 });
        if let Some(s) = &sh.scope {
            s.write(&self.buf);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::builtin::create;

    fn run(id: &str, l: &[f32], r: &[f32]) -> std::sync::Arc<crate::plugins::builtin::Shared> {
        let mut p = create(id, 48000.0).unwrap();
        p.activate(48000.0, 512).unwrap();
        let (mut a, mut b) = (vec![0f32; 512], vec![0f32; 512]);
        for (x, y) in l.chunks(512).zip(r.chunks(512)) {
            p.process_block([x, y], [&mut a[..x.len()], &mut b[..y.len()]], &[]);
        }
        p.builtin_shared().unwrap()
    }

    #[test]
    fn loudness_meter_reads_and_resets() {
        let x: Vec<f32> = (0..48000 * 5).map(|i| 0.1 * (std::f32::consts::TAU * 1000.0 * i as f32 / 48000.0).sin()).collect();
        let sh = run(LOUDNESS.id, &x, &x);
        assert!((sh.meter(L_I) + 20.0).abs() < 0.2, "I {}", sh.meter(L_I));
        assert!((sh.meter(L_TP) + 20.0).abs() < 0.3, "TP {}", sh.meter(L_TP));
        let mut hist = vec![0f32; 10];
        sh.scope.as_ref().unwrap().read(&mut hist);
        assert!(hist.iter().all(|v| (v + 20.0).abs() < 0.3), "{hist:?}");
    }

    #[test]
    fn correlation_reads_mono_wide_and_inverted() {
        let x: Vec<f32> = (0..24000).map(|i| (i as f32 * 0.05).sin() * 0.5).collect();
        let y: Vec<f32> = (0..24000).map(|i| (i as f32 * 0.05).cos() * 0.5).collect();
        let neg: Vec<f32> = x.iter().map(|v| -v).collect();
        assert!(run(CORRELATION.id, &x, &x).meter(C_CORR) > 0.99);
        assert!(run(CORRELATION.id, &x, &y).meter(C_CORR).abs() < 0.1);
        let sh = run(CORRELATION.id, &x, &neg);
        assert!(sh.meter(C_CORR) < -0.99 && sh.meter(C_WIDTH) > 0.99);
        let quiet: Vec<f32> = x.iter().map(|v| v * 0.1).collect();
        assert!((run(CORRELATION.id, &x, &quiet).meter(C_BAL) - 20.0).abs() < 0.5, "balance");
    }
}
