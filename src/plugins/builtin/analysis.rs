//! Analysis devices: Spectrum, Oscilloscope and Tuner. They pass the sound through untouched
//! and write it to their display ring; the panels (`ui/daw/builtin.rs`) do the analysis on
//! the UI thread.

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{choice, lin, toggle, ParamDesc};
use crate::plugins::{MidiEvent, BLOCK};

const SPECTRUM_P: &[ParamDesc] = &[
    choice("Resolution", &["Fast", "Normal", "Fine"], 1.0),
    lin("Smoothing", 0.0, 100.0, 60.0, "%"),
    toggle("Peak hold", true),
    toggle("Freeze", false),
];
pub const SP_RES: usize = 0;
pub const SP_SMOOTH: usize = 1;
pub const SP_HOLD: usize = 2;

pub static SPECTRUM: Desc = Desc {
    id: "karvus.spectrum",
    name: "Spectrum",
    category: "Analysis",
    instrument: false,
    help: "Shows the frequencies in the sound, with note names along the bottom. Peak hold keeps the highest level for a moment; Freeze stops the display.",
    params: SPECTRUM_P,
    meters: 0,
    scope: 16384,
    new: || Box::new(Pass::default()),
};

const SCOPE_P: &[ParamDesc] = &[
    lin("Time", 1.0, 100.0, 20.0, "ms"),
    choice("Trigger", &["Rising", "Falling", "Free"], 0.0),
    lin("Zoom", 0.25, 8.0, 1.0, "×"),
    toggle("Freeze", false),
];
pub const OS_TIME: usize = 0;
pub const OS_TRIGGER: usize = 1;
pub const OS_ZOOM: usize = 2;

pub static OSCILLOSCOPE: Desc = Desc {
    id: "karvus.scope",
    name: "Oscilloscope",
    category: "Analysis",
    instrument: false,
    help: "Draws the waveform. The trigger lines up each sweep on a zero crossing so a steady note stands still.",
    params: SCOPE_P,
    meters: 0,
    scope: 16384,
    new: || Box::new(Pass::default()),
};

const TUNER_P: &[ParamDesc] = &[lin("Reference", 415.0, 466.0, 440.0, "Hz")];
pub const TU_REF: usize = 0;

pub static TUNER: Desc = Desc {
    id: "karvus.tuner",
    name: "Tuner",
    category: "Analysis",
    instrument: false,
    help: "Shows the note being played and how many cents it is off, for tuning samples by ear and by eye.",
    params: TUNER_P,
    meters: 0,
    scope: 8192,
    new: || Box::new(Pass::default()),
};

/// Passes audio through and feeds the display ring (mono).
#[derive(Default)]
struct Pass {
    mono: Vec<f32>,
}

impl Dsp for Pass {
    fn reset(&mut self, _sr: f32) {
        self.mono = vec![0.0; BLOCK];
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let [ol, or] = output;
        let n = ol.len();
        ol.copy_from_slice(&input[0][..n]);
        or.copy_from_slice(&input[1][..n]);
        // the freeze switch is the last parameter of the spectrum and the scope
        let frozen = cx.shared.desc.params.last().is_some_and(|d| d.name == "Freeze") && cx.p[cx.p.len() - 1] > 0.5;
        if let Some(sc) = cx.shared.scope.as_ref().filter(|_| !frozen) {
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
    use super::super::tests::{render, sine};

    #[test]
    fn analysis_devices_pass_through() {
        let x = sine(440.0, 0.2, 0.5, 48000);
        for id in ["karvus.spectrum", "karvus.scope", "karvus.tuner"] {
            let y = render(id, &[], &x);
            assert!(y.channels[0].iter().zip(&x.channels[0]).all(|(a, b)| a == b), "{id}");
        }
    }
}
