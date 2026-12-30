//! Clean shifter: Signalsmith Stretch as a device.

use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{choice, lin, log, toggle, ParamDesc};
use crate::dsp::rt::DelayLine;
use crate::dsp::signalsmith::Shifter;
use crate::plugins::{MidiEvent, BLOCK};

const P: &[ParamDesc] = &[
    lin("Semitones", -24.0, 24.0, 0.0, "st"),
    lin("Fine", -100.0, 100.0, 0.0, "ct"),
    toggle("Keep formants", false),
    lin("Formant", -12.0, 12.0, 0.0, "st"),
    log("Tonality limit", 1000.0, 20_000.0, 8000.0, "Hz"),
    choice("Quality", &["Clean", "Quick"], 0.0),
    lin("Mix", 0.0, 100.0, 100.0, "%"),
];

pub static DESC: Desc = Desc {
    id: "karvus.cleanshift",
    name: "Clean shifter",
    category: "Voice",
    instrument: false,
    help: "Shifts the pitch of anything, chords and whole songs too, without grain or wobble. Keep formants leaves a voice its own throat. Above the tonality limit highs move less, so a shifted mix isn't shrill. It hears a tenth of a second ahead, which playback makes up for; Quick halves that and is less exact: for single notes and drums.",
    params: P,
    meters: 0,
    scope: 0,
    new: || Box::new(CleanShift::default()),
};

#[derive(Default)]
struct CleanShift {
    /// Clean and quick, both made beforehand.
    shift: Option<[Shifter; 2]>,
    dry: [DelayLine; 2],
    set: [f32; 4],
    quick: usize,
    buf: [Vec<f32>; 2],
}

impl Dsp for CleanShift {
    fn reset(&mut self, sr: f32) {
        self.shift = Shifter::new(sr, false).zip(Shifter::new(sr, true)).map(|(a, b)| [a, b]);
        let late = self.shift.as_ref().map_or(0, |s| s[0].latency());
        self.dry.iter_mut().for_each(|d| d.resize(late + 8));
        self.set = [f32::NAN; 4];
        self.buf = [vec![0.0; BLOCK], vec![0.0; BLOCK]];
    }

    fn latency(&self, p: &[f32]) -> usize {
        self.shift.as_ref().map_or(0, |s| s[(p[5] > 0.5) as usize].latency())
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        let [ol, or] = output;
        let Some(shift) = &mut self.shift else {
            ol.copy_from_slice(&input[0][..ol.len()]);
            or.copy_from_slice(&input[1][..or.len()]);
            return;
        };
        let quick = (p[5] > 0.5) as usize;
        let set = [p[0] * 100.0 + p[1], p[2], p[3], p[4]];
        if set != self.set || quick != self.quick {
            (self.set, self.quick) = (set, quick);
            // (all the way up: no limit)
            let limit = if p[4] >= 19_999.0 { 0.0 } else { p[4] };
            shift[quick].set(2f32.powf(set[0] / 1200.0), limit, 2f32.powf(p[3] / 12.0), p[2] > 0.5);
        }
        let late = shift[quick].latency() as f32;
        let wet = p[6] / 100.0;
        for from in (0..ol.len()).step_by(BLOCK) {
            let to = (from + BLOCK).min(ol.len());
            let [a, b] = &mut self.buf;
            shift[quick].process([&input[0][from..to], &input[1][from..to]], [&mut a[..to - from], &mut b[..to - from]]);
            for i in from..to {
                self.dry[0].write(input[0][i]);
                self.dry[1].write(input[1][i]);
                let (x, z) = (self.dry[0].read(late + 1.0), self.dry[1].read(late + 1.0));
                ol[i] = x + (a[i - from] - x) * wet;
                or[i] = z + (b[i - from] - z) * wet;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine, tone_level};
    use crate::audio::AudioBuf;

    #[test]
    fn shifts_a_chord() {
        let sr = 48_000;
        let mut x = AudioBuf::new(2, sr as usize, sr);
        for c in x.channels.iter_mut() {
            for (i, v) in c.iter_mut().enumerate() {
                *v = [220.0f32, 277.2, 329.6].iter().map(|f| 0.1 * (2.0 * std::f32::consts::PI * f * i as f32 / sr as f32).sin()).sum();
            }
        }
        let r = 2f32.powf(5.0 / 12.0);
        let y = render("karvus.cleanshift", &[("Semitones", 5.0)], &x);
        for f in [220.0, 277.2, 329.6] {
            let (new, old) = (tone_level(&y.channels[0][9600..], f * r, sr), tone_level(&y.channels[0][9600..], f, sr));
            assert!(new > 0.04 && new > old * 20.0, "{f} Hz: {new} {old}");
        }
        let level = rms(&y.channels[0][9600..]) / rms(&x.channels[0][9600..]);
        assert!((level - 1.0).abs() < 0.2, "{level}");
        // the quick one keeps up with single notes
        let x = sine(220.0, 1.0, 0.3, sr);
        let y = render("karvus.cleanshift", &[("Semitones", 5.0), ("Quality", 1.0)], &x);
        let z = &y.channels[0][9600..];
        let waves = z.windows(2).filter(|w| w[0] < 0.0 && w[1] >= 0.0).count() as f32;
        let hz = waves * sr as f32 / z.len() as f32;
        assert!((hz / (220.0 * r)).log2().abs() * 1200.0 < 30.0, "{hz}");
        assert!((rms(z) / rms(&x.channels[0]) - 1.0).abs() < 0.1);
    }
}
