//! Guitar amp and cabinet: gate, preamp stages (4× oversampled), tone controls, a power amp
//! that sags, then a speaker heard by a microphone that can be moved, or the user's own
//! cabinet impulse. All from textbook parts, voiced by the tables below.

use super::{Cx, Desc, Dsp};
use crate::audio::AudioBuf;
use crate::dsp::conv::{Convolver, Impulse};
use crate::dsp::effects::{biquad_coeffs, choice, lin, ParamDesc};
use crate::dsp::rt::{db_to_gain, ms_coef, peak, Biquad, DcBlock, DelayLine, Oversampler, Rest, Smoother};
use crate::plugins::MidiEvent;
use anyhow::{anyhow, Result};
use std::any::Any;

const P: &[ParamDesc] = &[
    choice("Amp", &["Clean", "Warm", "Crunch", "Lead", "Metal", "Bass"], 2.0),
    lin("Gain", 0.0, 10.0, 5.0, ""),
    lin("Bass", 0.0, 10.0, 5.0, ""),
    lin("Middle", 0.0, 10.0, 5.0, ""),
    lin("Treble", 0.0, 10.0, 5.0, ""),
    lin("Presence", 0.0, 10.0, 5.0, ""),
    lin("Power", 0.0, 10.0, 4.0, ""),
    lin("Sag", 0.0, 100.0, 30.0, "%"),
    lin("Gate", -90.0, -20.0, -90.0, "dB"),
    choice("Cabinet", &["Off", "1x12 open", "2x12 combo", "4x12 classic", "4x12 modern", "1x15 bass", "8x10 bass", "Small radio", "Own file"], 3.0),
    lin("Off centre", 0.0, 100.0, 30.0, "%"),
    lin("Distance", 0.0, 100.0, 10.0, "%"),
    lin("Output", -24.0, 24.0, 0.0, "dB"),
];
const AMP: usize = 0;
const GAIN: usize = 1;
const BASS: usize = 2;
const MIDDLE: usize = 3;
const TREBLE: usize = 4;
const PRESENCE: usize = 5;
const POWER: usize = 6;
const SAG: usize = 7;
const GATE: usize = 8;
pub const CABINET: usize = 9;
const MIC_POS: usize = 10;
const MIC_DIST: usize = 11;
const OUTPUT: usize = 12;
/// The cabinet choice that uses the user's file.
pub const OWN: usize = 8;

pub static DESC: Desc = Desc {
    id: "karvus.amp",
    name: "Guitar Amp",
    category: "Distortion",
    instrument: false,
    help: "A guitar or bass amp into a cabinet with a movable microphone. Off centre moves it from the middle of the speaker (bright) to its edge (dark). Load your own cabinet impulse with the button.",
    params: P,
    meters: 2,
    scope: 0,
    new: || Box::new(Amp::default()),
};

/// How one amp is voiced.
struct Voice {
    stages: usize,
    /// Gain in dB at 0 and 10 on the dial.
    gain: (f32, f32),
    /// Lows cut before the distortion, and highs kept between its stages.
    tight: f32,
    smooth: f32,
    /// How lopsided each stage is (even harmonics).
    bias: f32,
    bass: f32,
    mid: (f32, f32),
    treble: f32,
    level: f32,
}
const VOICES: [Voice; 6] = [
    Voice { stages: 1, gain: (-12.0, 18.0), tight: 40.0, smooth: 9000.0, bias: 0.15, bass: 110.0, mid: (500.0, 0.6), treble: 3000.0, level: 3.0 },
    Voice { stages: 2, gain: (-8.0, 26.0), tight: 60.0, smooth: 7000.0, bias: 0.35, bass: 120.0, mid: (450.0, 0.6), treble: 2500.0, level: -2.0 },
    Voice { stages: 2, gain: (0.0, 40.0), tight: 110.0, smooth: 7500.0, bias: 0.25, bass: 130.0, mid: (700.0, 0.7), treble: 2800.0, level: -6.0 },
    Voice { stages: 3, gain: (8.0, 54.0), tight: 160.0, smooth: 6500.0, bias: 0.2, bass: 130.0, mid: (800.0, 0.7), treble: 2600.0, level: -8.0 },
    Voice { stages: 3, gain: (14.0, 66.0), tight: 240.0, smooth: 8000.0, bias: 0.08, bass: 100.0, mid: (600.0, 0.9), treble: 3500.0, level: -8.0 },
    Voice { stages: 2, gain: (-10.0, 30.0), tight: 25.0, smooth: 5000.0, bias: 0.25, bass: 80.0, mid: (400.0, 0.7), treble: 2000.0, level: -2.0 },
];

/// How one speaker sounds up close at its middle.
struct Speaker {
    low: (f32, f32),
    peaks: [(f32, f32, f32); 4],
    high: f32,
    level: f32,
}
const SPEAKERS: [Speaker; 7] = [
    Speaker { low: (90.0, 0.9), peaks: [(140.0, 1.2, 2.0), (420.0, 1.0, -3.0), (2300.0, 1.3, 5.0), (3900.0, 2.5, 3.0)], high: 5200.0, level: 0.0 },
    Speaker { low: (80.0, 1.0), peaks: [(130.0, 1.2, 2.5), (500.0, 0.9, -3.0), (2100.0, 1.2, 4.0), (3300.0, 2.5, 4.0)], high: 5000.0, level: 0.0 },
    Speaker { low: (75.0, 1.3), peaks: [(115.0, 1.4, 4.0), (400.0, 0.8, -4.0), (2500.0, 1.4, 5.0), (3600.0, 3.0, 4.0)], high: 4800.0, level: -1.0 },
    Speaker { low: (68.0, 1.5), peaks: [(100.0, 1.5, 5.0), (450.0, 0.7, -5.0), (1800.0, 1.4, 3.0), (4200.0, 2.5, 5.0)], high: 5600.0, level: -1.0 },
    Speaker { low: (45.0, 1.1), peaks: [(80.0, 1.2, 3.0), (350.0, 0.9, -2.0), (1500.0, 1.2, 2.0), (2600.0, 2.0, 2.0)], high: 3500.0, level: 0.0 },
    Speaker { low: (55.0, 1.0), peaks: [(95.0, 1.2, 3.0), (500.0, 0.8, -3.0), (1800.0, 1.2, 4.0), (3100.0, 2.0, 3.0)], high: 4500.0, level: 0.0 },
    Speaker { low: (420.0, 1.2), peaks: [(700.0, 2.0, 4.0), (1300.0, 2.0, 5.0), (2400.0, 3.0, 6.0), (3300.0, 4.0, 3.0)], high: 3800.0, level: 0.0 },
];

/// Most samples of an own cabinet impulse (at the device's sample rate).
pub const MOST: usize = 16384;
/// Longest one read from a file, in seconds.
const MOST_SECS: f64 = 0.3;

/// The device's data for a cabinet impulse: a name and the sound.
fn pack(name: &str, b: &AudioBuf) -> Vec<u8> {
    let name: String = name.chars().take(60).collect();
    let mut d = b"KIR1".to_vec();
    d.extend(b.sample_rate.to_le_bytes());
    d.extend((b.channels.len().min(2) as u32).to_le_bytes());
    d.extend((name.len() as u32).to_le_bytes());
    d.extend(name.as_bytes());
    for c in b.channels.iter().take(2) {
        d.extend(c.iter().flat_map(|v| v.to_le_bytes()));
    }
    d
}

fn unpack(d: &[u8]) -> Option<(String, AudioBuf)> {
    let num = |i: usize| d.get(i..i + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
    if d.get(..4)? != b"KIR1" {
        return None;
    }
    let (sr, ch, n) = (num(4)?, num(8)? as usize, num(12)? as usize);
    if !(8000..=384_000).contains(&sr) || !(1..=2).contains(&ch) || n > 400 {
        return None;
    }
    let name = String::from_utf8_lossy(d.get(16..16 + n)?).into_owned();
    let x: Vec<f32> = d.get(16 + n..)?.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).map(|v| if v.is_finite() { v.clamp(-8.0, 8.0) } else { 0.0 }).collect();
    let len = (x.len() / ch).min((sr as f64 * MOST_SECS) as usize);
    if len == 0 {
        return None;
    }
    Some((name, AudioBuf::from_channels((0..ch).map(|c| x[c * (x.len() / ch)..][..len].to_vec()).collect(), sr)))
}

/// Read a cabinet impulse from a sound file, as the device's data.
pub fn cabinet_file(path: &std::path::Path) -> Result<Vec<u8>> {
    let (b, _) = crate::audio::load_file(path)?;
    // it starts where the sound does
    let top = b.channels.iter().map(|c| peak(c)).fold(0.0, f32::max);
    if top <= 0.0 {
        return Err(anyhow!("that file is silent"));
    }
    let from = (0..b.len()).find(|i| b.channels.iter().any(|c| c[*i].abs() > top * 0.01)).unwrap_or(0).saturating_sub(4);
    let to = (from + (b.sample_rate as f64 * MOST_SECS) as usize).min(b.len());
    let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    Ok(pack(&name, &AudioBuf::from_channels(b.channels.iter().map(|c| c[from..to].to_vec()).collect(), b.sample_rate)))
}

/// The name of the impulse in the device's data.
pub fn cabinet_name(data: &[u8]) -> Option<String> {
    unpack(data).map(|(n, _)| n)
}

/// The impulse ready to play at `sr`, equally loud whatever the file's level.
pub fn prepare(data: &[u8], sr: f32) -> Option<Box<dyn Any + Send>> {
    let (_, b) = unpack(data)?;
    let mut b = b;
    if b.sample_rate as f32 != sr {
        let speed = b.sample_rate as f64 / sr as f64;
        for c in b.channels.iter_mut() {
            *c = crate::dsp::resample::resample_speed(c, speed, crate::dsp::resample::Interp::Sinc);
        }
    }
    let energy: f32 = b.channels.iter().map(|c| c.iter().map(|v| v * v).sum::<f32>()).fold(0.0, f32::max);
    let g = 1.0 / energy.sqrt().max(1e-9);
    for c in b.channels.iter_mut() {
        c.truncate(MOST);
        let n = c.len();
        let fade = (n / 8).max(1);
        for (i, v) in c.iter_mut().enumerate() {
            *v *= g * ((n - i) as f32 / fade as f32).min(1.0);
        }
    }
    Some(Box::new(Impulse::new(&b.channels)))
}

/// One channel.
struct Side {
    os: Oversampler,
    tight: Biquad,
    /// Between the stages, at 4× the rate: what the high and low pass hold.
    hp: [f32; 3],
    lp: [f32; 3],
    dc: DcBlock,
    tone: [Biquad; 3],
    presence: Biquad,
    supply: f32,
    power: Oversampler,
    cab: [Biquad; 8],
    echo: DelayLine,
    conv: Convolver,
}

impl Default for Side {
    fn default() -> Self {
        Self { os: Default::default(), tight: Default::default(), hp: [0.0; 3], lp: [0.0; 3], dc: Default::default(), tone: Default::default(), presence: Default::default(), supply: 0.0, power: Default::default(), cab: Default::default(), echo: Default::default(), conv: Convolver::new(MOST) }
    }
}

#[derive(Default)]
struct Amp {
    sr: f32,
    side: [Side; 2],
    seen: Vec<f32>,
    gain: Smoother,
    power: Smoother,
    out: Smoother,
    gate: Smoother,
    key: f32,
    own: Option<Impulse>,
    rest: Rest,
}

impl Amp {
    fn voice(&mut self, p: &[f32]) {
        let v = &VOICES[(p[AMP] as usize).min(VOICES.len() - 1)];
        let sr = self.sr;
        let dial = |i: usize, range: f32| (p[i] - 5.0) / 5.0 * range;
        let cab = p[CABINET] as usize;
        let (pos, far) = (p[MIC_POS] / 100.0, p[MIC_DIST] / 100.0);
        for s in self.side.iter_mut() {
            s.tight.c = biquad_coeffs(1, v.tight, 0.707, 0.0, sr);
            s.tone[0].c = biquad_coeffs(5, v.bass, 0.7, dial(BASS, 12.0), sr);
            // (a guitar amp's middle is scooped even at noon)
            s.tone[1].c = biquad_coeffs(4, v.mid.0, v.mid.1, dial(MIDDLE, 10.0) - 3.0, sr);
            s.tone[2].c = biquad_coeffs(6, v.treble, 0.7, dial(TREBLE, 12.0), sr);
            s.presence.c = biquad_coeffs(6, 3800.0, 0.8, dial(PRESENCE, 8.0) + 2.0, sr);
            if (1..OWN).contains(&cab) {
                let k = &SPEAKERS[cab - 1];
                let hz = |f: f32| f.min(sr * 0.45);
                s.cab[0].c = biquad_coeffs(1, k.low.0, k.low.1, 0.0, sr);
                for (i, (f, q, db)) in k.peaks.iter().enumerate() {
                    // towards the edge the speaker's bite goes first
                    let db = if *f > 1000.0 { db * (1.0 - 1.4 * pos) } else { *db };
                    s.cab[1 + i].c = biquad_coeffs(4, hz(*f), *q, db, sr);
                }
                let top = k.high * (1.15 - 0.6 * pos) * (1.0 - 0.15 * far);
                s.cab[5].c = biquad_coeffs(0, hz(top), 0.9, 0.0, sr);
                s.cab[6].c = biquad_coeffs(0, hz(top * 1.25), 0.6, 0.0, sr);
                // a microphone up close hears more lows
                s.cab[7].c = biquad_coeffs(5, 160.0, 0.7, 4.0 - 7.0 * far, sr);
            }
        }
    }
}

/// A valve stage: soft both ways, sooner on one side. `rest` is `bias.tanh()`.
#[inline]
fn valve(x: f32, bias: f32, rest: f32) -> f32 {
    (x + bias).tanh() - rest
}

impl Dsp for Amp {
    fn reset(&mut self, sr: f32) {
        *self = Self { sr, ..Default::default() };
        for s in self.side.iter_mut() {
            s.os.reset(sr);
            s.power.reset(sr);
            s.dc.reset(sr);
            s.echo.resize((sr * 0.012) as usize);
        }
        for s in [&mut self.gain, &mut self.power, &mut self.out] {
            s.reset(sr, 15.0);
        }
        self.gate.reset(sr, 4.0);
    }

    fn take(&mut self, mail: &mut Option<Box<dyn Any + Send>>) {
        // (swapped in place: nothing is freed here)
        if let Some(m) = mail.as_mut().and_then(|m| m.downcast_mut::<Impulse>()) {
            std::mem::swap(self.own.get_or_insert_with(Impulse::empty), m);
        }
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let p = cx.p;
        if self.seen.len() != p.len() || (0..p.len()).any(|i| self.seen[i] != p[i]) {
            self.voice(p);
            if self.seen.len() != p.len() {
                self.seen.resize(p.len(), 0.0);
            }
            self.seen.copy_from_slice(p);
        }
        let v = &VOICES[(p[AMP] as usize).min(VOICES.len() - 1)];
        let drive = db_to_gain(v.gain.0 + (v.gain.1 - v.gain.0) * p[GAIN] / 10.0);
        // spread over the stages, so each adds its part
        let per = drive.powf(1.0 / v.stages as f32);
        let power = db_to_gain(-6.0 + 2.4 * p[POWER]);
        let sag = p[SAG] / 100.0;
        let cab = p[CABINET] as usize;
        let speaker = (1..OWN).contains(&cab).then(|| &SPEAKERS[cab - 1]);
        let level = db_to_gain(p[OUTPUT] + v.level + speaker.map_or(0.0, |s| s.level) - 1.2 * p[POWER]);
        let far = p[MIC_DIST] / 100.0;
        let os = self.sr * Oversampler::FACTOR as f32;
        let one = |hz: f32| 1.0 - (-std::f32::consts::TAU * hz / os).exp();
        let (c_lp, c_hp) = (one(v.smooth), one(v.tight * 0.5));
        let (up, fall) = (ms_coef(self.sr, 12.0), ms_coef(self.sr, 140.0));
        let gate_at = db_to_gain(p[GATE]);
        let key_c = ms_coef(self.sr, 30.0);
        let rest = v.bias.tanh();
        let [ol, or] = output;
        // (the longest it can hide is the cabinet's impulse and the gate's fall)
        if self.rest.now(input, MOST + (self.sr * 0.5) as usize) {
            ol.fill(0.0);
            or.fill(0.0);
            (self.gain.value, self.power.value, self.out.value) = (per, power, level);
            cx.shared.peak_meter(0, 0.0);
            cx.shared.peak_meter(1, 0.0);
            return;
        }
        for i in 0..ol.len() {
            let (g, pw, o) = (self.gain.next(per), self.power.next(power), self.out.next(level));
            let k = input[0][i].abs().max(input[1][i].abs());
            self.key = k.max(self.key * key_c);
            let open = self.gate.next(if p[GATE] <= -89.5 || self.key > gate_at { 1.0 } else { 0.0 });
            for (c, s) in self.side.iter_mut().enumerate() {
                let x = s.tight.next(input[c][i] * open);
                let (hp, lp) = (&mut s.hp, &mut s.lp);
                let y = s.os.run(x, |x| {
                    let mut x = x;
                    for n in 0..v.stages {
                        x = if n % 2 == 0 { valve(x * g, v.bias, rest) } else { valve(x * g, -v.bias, -rest) };
                        lp[n] += (x - lp[n]) * c_lp;
                        hp[n] += (lp[n] - hp[n]) * c_hp;
                        x = lp[n] - hp[n];
                    }
                    x
                });
                let mut y = s.dc.next(y);
                for t in s.tone.iter_mut() {
                    y = t.next(y);
                }
                // the harder it works, the less the supply gives
                let load = (y * pw).abs().min(2.0);
                s.supply = load + (s.supply - load) * if load > s.supply { up } else { fall };
                let give = 1.0 / (1.0 + sag * s.supply);
                let y = s.power.run(y * pw, |x| {
                    let room = 1.1 * give;
                    room * (x / room).tanh()
                });
                let mut y = s.presence.next(y);
                if speaker.is_some() {
                    for b in s.cab.iter_mut() {
                        y = b.next(y);
                    }
                    // the floor's reflection
                    s.echo.write(y);
                    y += 0.45 * far * s.echo.read(self.sr * (0.0008 + 0.006 * far));
                } else if let (OWN, Some(ir)) = (cab, &self.own) {
                    y = s.conv.next(y, ir, c);
                }
                let y = y * o;
                if c == 0 {
                    ol[i] = y;
                } else {
                    or[i] = y;
                }
            }
        }
        self.rest.heard([&*ol, &*or]);
        cx.shared.peak_meter(0, peak(input[0]).max(peak(input[1])));
        cx.shared.peak_meter(1, peak(ol).max(peak(or)));
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::{render, rms, sine, tone_level};
    use super::*;

    #[test]
    fn amps_distort_and_stay_in_bounds() {
        let x = sine(220.0, 0.5, 0.3, 48000);
        for a in 0..VOICES.len() {
            let mut dirt = Vec::new();
            for gain in [0.0, 10.0] {
                let y = render("karvus.amp", &[("Amp", a as f32), ("Gain", gain), ("Cabinet", 0.0)], &x);
                let y = &y.channels[0];
                assert!(peak(y) < 2.5 && rms(&y[9600..]) > 0.02, "amp {a} gain {gain}: peak {} rms {}", peak(y), rms(&y[9600..]));
                dirt.push((tone_level(y, 440.0, 48000) + tone_level(y, 660.0, 48000)) / tone_level(y, 220.0, 48000));
            }
            assert!(dirt[1] > dirt[0] * 1.5, "amp {a}: more gain, more harmonics: {dirt:?}");
        }
    }

    #[test]
    fn cabinets_cut_the_top_and_the_mic_moves() {
        let at = |hz: f32, set: &[(&str, f32)]| tone_level(&render("karvus.amp", &[&[("Amp", 0.0), ("Gain", 0.0), ("Sag", 0.0), ("Power", 0.0)], set].concat(), &sine(hz, 0.5, 0.05, 48000)).channels[0], hz, 48000);
        for c in 1..OWN {
            let c = ("Cabinet", c as f32);
            assert!(at(10000.0, &[c]) < 0.15 * at(1000.0, &[c]), "cabinet {c:?}");
        }
        let c = ("Cabinet", 3.0);
        assert!(at(3500.0, &[c, ("Off centre", 100.0)]) < 0.6 * at(3500.0, &[c, ("Off centre", 0.0)]));
        assert!(at(120.0, &[c, ("Distance", 100.0)]) < 0.8 * at(120.0, &[c, ("Distance", 0.0)]));
    }

    /// An impulse of the user's own is saved with the device and heard; damaged data isn't.
    #[test]
    fn own_cabinet() {
        // a single echo: the output comes twice
        let mut ir = vec![0.0; 2400];
        ir[0] = 1.0;
        ir[2000] = 1.0;
        let data = pack("test", &AudioBuf::from_channels(vec![ir], 48000));
        assert_eq!(cabinet_name(&data).as_deref(), Some("test"));
        let mut a = super::super::create("karvus.amp", 48000.0).unwrap();
        let sh = a.builtin_shared().unwrap();
        sh.set(CABINET, OWN as f32);
        sh.set_data(data.clone());
        let state = a.save_state().unwrap();
        let mut b = super::super::create("karvus.amp", 48000.0).unwrap();
        assert!(b.load_state(&state));
        assert_eq!(*b.builtin_shared().unwrap().data(), data);
        let mut x = AudioBuf::new(2, 9600, 48000);
        x.channels[0][100..160].fill(0.2);
        for p in [&mut a, &mut b] {
            let y = p.process(&x, 0.0).unwrap();
            let first = peak(&y.channels[0][100..300]);
            let echo = peak(&y.channels[0][2100..2300]);
            assert!(first > 0.01 && (echo / first - 1.0).abs() < 0.3, "{first} {echo}");
        }
        for n in 0..data.len().min(40) {
            prepare(&data[..n], 48000.0);
        }
    }
}
