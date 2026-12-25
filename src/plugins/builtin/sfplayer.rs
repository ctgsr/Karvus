//! The SoundFont player: plays the programs of .sf2 / .sf3 files and SFZ instruments, with the
//! zones, envelopes, filters and vibrato they were made with.

use super::synth::{self, Ev, Voiced};
use super::{Cx, Desc, Dsp};
use crate::dsp::effects::{int, lin, ParamDesc};
use crate::dsp::rt::{db_to_gain, Noise, Svf};
use crate::plugins::{MidiEvent, Touch};
use crate::soundfont::{self, Bank, Env, Mode, Pcm, Zone};
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::path::PathBuf;
use std::sync::Arc;

pub const ID: &str = "karvus.soundfont";
const VOICES: usize = 96;

const P: &[ParamDesc] = &[
    lin("Volume", -36.0, 12.0, -6.0, "dB"),
    lin("Velocity", 0.0, 100.0, 100.0, "%"),
    lin("Attack", -100.0, 100.0, 0.0, "%"),
    lin("Release", -100.0, 100.0, 0.0, "%"),
    lin("Brightness", -48.0, 48.0, 0.0, "st"),
    lin("Vibrato", 0.0, 100.0, 0.0, "c"),
    int("Bend range", 1.0, 24.0, 2.0),
    int("Transpose", -48.0, 48.0, 0.0),
];

pub static DESC: Desc = Desc {
    id: ID,
    name: "SoundFont",
    category: "Sampler",
    instrument: true,
    help: "Plays SoundFonts (.sf2, .sf3) and SFZ instruments. Attack and Release make the file's own envelopes shorter or longer (100% is eight times as long), Brightness moves its filters. The file stays where it is: a project keeps only its path.",
    params: P,
    meters: 1,
    scope: 0,
    new: || Box::new(Player::default()),
};

/// Which file and which of its programs, saved as the device's data.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Choice {
    pub path: PathBuf,
    pub bank: u16,
    pub number: u16,
}

impl Choice {
    pub fn of(data: &[u8]) -> Option<Self> {
        serde_json::from_slice(data).ok().filter(|c: &Choice| !c.path.as_os_str().is_empty())
    }
    pub fn data(&self) -> Vec<u8> {
        serde_json::to_vec(self).unwrap_or_default()
    }
}

pub struct Loaded {
    bank: Arc<Bank>,
    program: usize,
}

pub fn prepare(data: &[u8]) -> Option<Box<dyn Any + Send>> {
    let made = Choice::of(data).and_then(|c| {
        let bank = soundfont::load(&c.path).ok()?;
        let program = bank.programs.iter().position(|p| (p.bank, p.number) == (c.bank, c.number)).unwrap_or(0);
        Some(Loaded { bank, program })
    });
    Some(Box::new(made))
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Stage {
    #[default]
    Delay,
    Attack,
    Hold,
    Decay,
    Release,
    Done,
}

/// An envelope as SoundFonts have them. The volume's falls evenly in dB, the other evenly.
#[derive(Clone, Copy, Debug, Default)]
struct Gen {
    stage: Stage,
    level: f32,
    /// Samples left in the stage.
    left: f32,
}

impl Gen {
    fn new(e: &Env, sr: f32) -> Self {
        Self { stage: Stage::Delay, level: 0.0, left: e.delay * sr }
    }
    /// `sustain` 0..1, times in samples; `db`: how it falls.
    #[inline]
    fn next(&mut self, t: &Times, db: bool) -> f32 {
        match self.stage {
            Stage::Delay => {
                self.left -= 1.0;
                if self.left <= 0.0 {
                    self.stage = Stage::Attack;
                }
            }
            Stage::Attack => {
                self.level += t.up;
                if self.level >= 1.0 {
                    (self.level, self.stage, self.left) = (1.0, Stage::Hold, t.hold);
                }
            }
            Stage::Hold => {
                self.left -= 1.0;
                if self.left <= 0.0 {
                    self.stage = Stage::Decay;
                }
            }
            Stage::Decay => self.level = if db { self.level * t.down } else { self.level - t.down }.max(t.sustain),
            Stage::Release => {
                self.level = if db { self.level * t.out } else { self.level - t.out };
                if self.level < 1e-5 {
                    (self.level, self.stage) = (0.0, Stage::Done);
                }
            }
            Stage::Done => {}
        }
        self.level
    }
}

/// An envelope's times, for each sample.
#[derive(Clone, Copy, Debug, Default)]
struct Times {
    up: f32,
    hold: f32,
    down: f32,
    out: f32,
    sustain: f32,
}

impl Times {
    fn new(e: &Env, sr: f32, db: bool, quick: (f32, f32), scale: (f32, f32)) -> Self {
        // (never quicker than what clicks)
        let fall = |secs: f32| {
            let n = secs.max(0.002) * sr;
            if db { 10f32.powf(-5.0 / n) } else { 1.0 / n }
        };
        Self {
            up: 1.0 / ((e.attack * scale.0).max(0.0005) * sr),
            hold: e.hold * quick.0 * sr,
            down: fall(e.decay * quick.1),
            out: fall(e.release * scale.1),
            sustain: if db { 10f32.powf(-e.sustain / 20.0) } else { e.sustain },
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Voice {
    zone: usize,
    key: u8,
    age: u64,
    on: bool,
    /// The key is down; or the pedal holds it.
    held: bool,
    pedal: bool,
    pos: f64,
    gain: [f32; 2],
    amp: Gen,
    env: Gen,
    at: Times,
    et: Times,
    /// Samples since the start.
    t: f32,
    f: [Svf; 2],
    touch: Touch,
    /// Stopped by another: gone in a few milliseconds.
    choked: bool,
}

#[derive(Default)]
struct Player {
    sr: f32,
    p: Vec<f32>,
    now: Option<Loaded>,
    voices: Vec<Voice>,
    age: u64,
    bend: f32,
    tune: Vec<f32>,
    pedal: bool,
    wheel: f32,
    /// Controllers 7 and 11, and 10.
    loud: [f32; 2],
    pan: f32,
    /// Notes so far (for zones that take turns), and the velocity of each key.
    count: u32,
    vel: Vec<f32>,
    switch: Option<u8>,
    dice: Noise,
}

fn scale(p: f32) -> f32 {
    8f32.powf(p / 100.0)
}

/// Reads a sample between its points.
#[inline]
fn read(v: impl Fn(usize) -> f32, pos: f64, z: &Zone, looping: bool) -> f32 {
    let i = pos as usize;
    let f = (pos - i as f64) as f32;
    let at = |k: usize| {
        let k = if looping && k >= z.looped.1 { k - (z.looped.1 - z.looped.0) } else { k };
        if k < z.to { v(k) } else { 0.0 }
    };
    let (a, b, c, d) = (if i > z.from { v(i - 1) } else { at(i) }, at(i), at(i + 1), at(i + 2));
    let (m0, m1) = ((c - a) * 0.5, (d - b) * 0.5);
    let e = b - c;
    ((2.0 * e + m0 + m1) * f - (3.0 * e + 2.0 * m0 + m1)) * f * f + m0 * f + b
}

impl Player {
    fn start(&mut self, key: u8, vel: f32, release: bool) {
        let Self { now: Some(Loaded { bank, program }), voices, p, .. } = self else { return };
        let Some(prog) = bank.programs.get(*program) else { return };
        let v7 = (vel * 127.0).round().clamp(1.0, 127.0) as u8;
        self.dice.next();
        let dice = (self.dice.next() * 0.5 + 0.5).clamp(0.0, 0.999_99);
        let sw = self.switch.or(prog.switch);
        let first = self.age;
        for (zi, z) in prog.zones.iter().enumerate() {
            let fits = z.on_release == release && (z.key.0..=z.key.1).contains(&key) && (z.vel.0..=z.vel.1).contains(&v7) && z.dice.0 <= dice && dice < z.dice.1 && self.count % z.turn.1 == z.turn.0 - 1;
            if !fits || z.switch.is_some_and(|s| sw != Some(s.2)) {
                continue;
            }
            if z.group > 0 {
                // (not the ones that start with this note)
                for o in voices.iter_mut().filter(|o| o.on && o.age < first + 1 && prog.zones.get(o.zone).is_some_and(|x| x.ends == z.group)) {
                    o.choked = true;
                }
            }
            let i = synth::pick_voice(voices.len(), |i| (voices[i].on, !voices[i].held, voices[i].amp.level, voices[i].age));
            let depth = z.vel_track * p[1] / 100.0;
            let level = if depth >= 0.0 { 1.0 - depth + depth * vel * vel } else { 1.0 + depth * vel * vel };
            let g = db_to_gain(z.gain) * level;
            // (the pan of two mono halves: each full on its side)
            let side = (z.pan + 1.0) * std::f32::consts::FRAC_PI_4;
            let stretch = |by: f32| (by * (60.0 - key as f32)).exp2();
            self.age += 1;
            voices[i] = Voice {
                zone: zi,
                key,
                age: self.age,
                on: true,
                held: !release,
                pos: z.from as f64,
                gain: [g * side.cos(), g * side.sin()],
                amp: Gen::new(&z.amp, self.sr),
                env: Gen::new(&z.env, self.sr),
                at: Times::new(&z.amp, self.sr, true, (stretch(z.quicker.0), stretch(z.quicker.1)), (scale(p[2]), scale(p[3]))),
                et: Times::new(&z.env, self.sr, false, (1.0, 1.0), (1.0, 1.0)),
                ..Default::default()
            };
        }
    }

    fn let_go(&mut self, key: u8) {
        let Some(Loaded { bank, program }) = &self.now else { return };
        let zones = bank.programs.get(*program).map_or(&[][..], |p| &p.zones);
        for v in self.voices.iter_mut().filter(|v| v.on && v.held && v.key == key) {
            if self.pedal {
                v.pedal = true;
            } else if zones.get(v.zone).is_none_or(|z| z.mode != Mode::Shot) {
                (v.amp.stage, v.env.stage) = (Stage::Release, Stage::Release);
            }
            v.held = false;
        }
    }
}

impl Voiced for Player {
    fn event(&mut self, e: &MidiEvent) {
        let key = |k: u8, by: f32| (k as f32 + by).clamp(0.0, 127.0) as u8;
        let by = self.p[7];
        match synth::parse(e) {
            Ev::On(k, v) => {
                let k = key(k, by);
                self.tune[k as usize] = 0.0;
                if let Some(Loaded { bank, program }) = &self.now {
                    if bank.programs.get(*program).is_some_and(|p| p.zones.iter().any(|z| z.switch.is_some_and(|s| (s.0..=s.1).contains(&k)))) {
                        self.switch = Some(k);
                    }
                }
                self.let_go(k);
                self.vel[k as usize] = v;
                self.start(k, v, false);
                self.count = self.count.wrapping_add(1);
            }
            Ev::Off(k) => {
                let k = key(k, by);
                self.let_go(k);
                let v = std::mem::take(&mut self.vel[k as usize]);
                if v > 0.0 {
                    self.start(k, v, true);
                }
            }
            Ev::Bend(b) => self.bend = b / 2.0,
            Ev::Tune(k, c) => self.tune[key(k, by) as usize] = c,
            Ev::Touch(k, x, v) => {
                let k = key(k, by);
                self.voices.iter_mut().filter(|o| o.on && o.held && o.key == k).for_each(|o| o.touch.set(x, v));
            }
            Ev::Panic => {
                self.pedal = false;
                for k in 0..128 {
                    self.vel[k as usize] = 0.0;
                    self.let_go(k);
                }
                self.voices.iter_mut().filter(|v| v.pedal).for_each(|v| v.choked = true);
            }
            Ev::Other if e.status & 0xF0 == 0xB0 => {
                let v = e.d2 as f32 / 127.0;
                match e.d1 {
                    1 => self.wheel = v,
                    7 => self.loud[0] = v * v,
                    11 => self.loud[1] = v * v,
                    10 => self.pan = (v * 2.0 - 1.0).clamp(-1.0, 1.0),
                    64 => {
                        self.pedal = e.d2 >= 64;
                        if !self.pedal {
                            for v in self.voices.iter_mut().filter(|v| v.on && v.pedal) {
                                v.pedal = false;
                                (v.amp.stage, v.env.stage) = (Stage::Release, Stage::Release);
                            }
                        }
                    }
                    _ => {}
                }
            }
            Ev::Other => {}
        }
    }

    fn render(&mut self, l: &mut [f32], r: &mut [f32]) {
        let Self { now: Some(Loaded { bank, program }), voices, p, sr, tune, .. } = self else { return };
        let Some(prog) = bank.programs.get(*program) else { return };
        let sr = *sr;
        let n = l.len();
        let touch = Touch::speed(sr as f64);
        let vol = db_to_gain(p[0]) * self.loud[0] * self.loud[1];
        let side = [(1.0 - self.pan).min(1.0), (1.0 + self.pan).min(1.0)];
        for v in voices.iter_mut().filter(|v| v.on) {
            let Some(z) = prog.zones.get(v.zone) else {
                v.on = false;
                continue;
            };
            let s = &bank.samples[z.sample];
            // what moves slowly is worked out once for these few samples
            let lfo = |i: usize, extra: f32| {
                let l = &z.lfo[i];
                let hz = if l.hz > 0.0 { l.hz } else { 5.5 };
                let t = v.t / sr - l.delay;
                let x = if t > 0.0 { 1.0 - 4.0 * ((t * hz + 0.25).fract() - 0.5).abs() } else { 0.0 };
                [x * (l.pitch + extra), x * l.filter, x * l.volume]
            };
            let (a, b) = (lfo(0, 0.0), lfo(1, p[5] / 100.0 + self.wheel * 0.5));
            let env = v.env.level;
            let pitch = (v.key as f32 - z.root) * z.track + z.tune + tune[v.key as usize] / 100.0 + self.bend * p[6] + a[0] + b[0] + env * z.env_to.0;
            let step = (pitch as f64 / 12.0).exp2() * s.rate as f64 / sr as f64;
            let wave = db_to_gain(a[2] + b[2]);
            let shift = p[4] + a[1] + b[1] + env * z.env_to.1 + v.touch.octaves() * 12.0;
            let filter = z.cutoff.is_some() || shift < -0.01;
            if filter {
                let hz = z.cutoff.unwrap_or(19_000.0) * (shift / 12.0).exp2();
                // dB of resonance as the filter's damping (0 dB: flat)
                let res = 1.0 - 0.7071 * 10f32.powf(-z.resonance / 20.0);
                v.f.iter_mut().for_each(|f| f.set(hz.clamp(20.0, sr * 0.45), res, sr));
            }
            let choke = 10f32.powf(-5.0 / (0.02 * sr));
            for i in 0..n {
                let looping = z.mode == Mode::Loop || z.mode == Mode::Held && (v.held || v.pedal);
                if looping && v.pos >= z.looped.1 as f64 {
                    let len = (z.looped.1 - z.looped.0) as f64;
                    v.pos = z.looped.0 as f64 + (v.pos - z.looped.0 as f64).rem_euclid(len);
                }
                if v.pos >= z.to as f64 {
                    v.on = false;
                    break;
                }
                let x = match &s.pcm {
                    Pcm::Whole(w) => {
                        let x = read(|k| w[k] as f32 / 32_768.0, v.pos, z, looping);
                        [x, x]
                    }
                    Pcm::Own([a, b]) if Arc::ptr_eq(a, b) => {
                        let x = read(|k| a[k], v.pos, z, looping);
                        [x, x]
                    }
                    Pcm::Own([a, b]) => [read(|k| a[k], v.pos, z, looping), read(|k| b[k], v.pos, z, looping)],
                };
                let x = if filter { [v.f[0].next(x[0]).lp, v.f[1].next(x[1]).lp] } else { x };
                if v.amp.stage != Stage::Delay {
                    v.pos += step;
                }
                let e = v.amp.next(&v.at, true);
                v.env.next(&v.et, false);
                if v.choked {
                    v.gain = v.gain.map(|g| g * choke);
                }
                let t = v.touch.next(touch);
                let g = e * vol * wave;
                l[i] += x[0] * g * v.gain[0] * side[0] * t[0];
                r[i] += x[1] * g * v.gain[1] * side[1] * t[1];
            }
            v.t += n as f32;
            if v.amp.stage == Stage::Done || v.amp.stage == Stage::Decay && v.amp.level < 1e-5 || v.choked && v.gain[0].max(v.gain[1]) < 1e-5 {
                v.on = false;
            }
        }
    }
}

impl Dsp for Player {
    fn reset(&mut self, sr: f32) {
        let now = self.now.take();
        *self = Self { sr, now, p: P.iter().map(|d| d.default).collect(), tune: vec![0.0; 128], vel: vec![0.0; 128], voices: vec![Voice::default(); VOICES], loud: [1.0; 2], dice: Noise(0x5EED), ..Default::default() };
    }

    fn take(&mut self, mail: &mut Option<Box<dyn Any + Send>>) {
        if let Some(l) = mail.as_mut().and_then(|m| m.downcast_mut::<Option<Loaded>>()) {
            // (the old one goes back, to be dropped elsewhere)
            std::mem::swap(l, &mut self.now);
            self.voices.iter_mut().for_each(|v| v.on = false);
            self.switch = None;
        }
    }

    fn process(&mut self, cx: &Cx, _input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        self.p.copy_from_slice(&cx.p[..P.len()]);
        synth::run(self, events, output);
        cx.shared.set_meter(0, self.voices.iter().filter(|v| v.on).count() as f32);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::Plugin;

    fn device(name: &str, file: &[u8], number: u16) -> (Box<dyn Plugin>, PathBuf) {
        let path = std::env::temp_dir().join(format!("karvus-{}-{name}", std::process::id()));
        std::fs::write(&path, file).unwrap();
        let mut p = crate::plugins::builtin::create(ID, 48_000.0).unwrap();
        p.activate(48_000.0, 512).unwrap();
        p.builtin_shared().unwrap().set_data(Choice { path: path.clone(), bank: 0, number }.data());
        (p, path)
    }
    fn play(p: &mut Box<dyn Plugin>, blocks: usize, ev: &[(usize, MidiEvent)]) -> [Vec<f32>; 2] {
        let mut out = [Vec::new(), Vec::new()];
        for b in 0..blocks {
            let (mut l, mut r) = ([0f32; 512], [0f32; 512]);
            let e: Vec<MidiEvent> = ev.iter().filter(|e| e.0 == b).map(|e| e.1).collect();
            p.process_block([&[0.0; 512], &[0.0; 512]], [&mut l, &mut r], &e);
            out[0].extend(l);
            out[1].extend(r);
        }
        out
    }
    fn hz(x: &[f32]) -> f64 {
        // between the first and the last way up through zero
        let up: Vec<f64> = x.windows(2).enumerate().filter(|(_, w)| w[0] < 0.0 && w[1] >= 0.0).map(|(i, w)| i as f64 + (w[0] / (w[0] - w[1])) as f64).collect();
        (up.len() - 1) as f64 / (up[up.len() - 1] - up[0]) * 48_000.0
    }

    /// In tune at every key, on its side, at its level; bends, loops on, and ends.
    #[test]
    fn plays_a_soundfont() {
        let (mut p, path) = device("a.sf2", &crate::soundfont::tests::small(44_000), 5);
        let (on, off) = (|k, v| MidiEvent::note_on(0, k, v), |k| MidiEvent::note_off(0, k));
        let o = play(&mut p, 40, &[(0, on(69, 127)), (30, off(69))]);
        let mid = &o[0][4096..12_288];
        assert!((hz(mid) - 440.0).abs() < 0.05, "{}", hz(mid));
        let peak = |x: &[f32]| x.iter().fold(0f32, |a, b| a.max(b.abs()));
        // half of full scale, 6 dB down in the file and 6 on the knob
        assert!((peak(mid) - 0.5 * 0.25).abs() < 0.002 && peak(&o[1]) < 1e-6, "{}", peak(mid));
        assert!(peak(&o[0][18_000..]) < 1e-4, "ends");
        let o = play(&mut p, 30, &[(0, on(60, 127)), (0, MidiEvent::tuning(0, 60, 0.5)), (15, off(60)), (15, on(80, 127))]);
        let want = 440.0 * 2f64.powf(-8.5 / 12.0);
        assert!((hz(&o[0][2048..7168]) - want).abs() < 0.1, "a note's own tuning");
        assert!(peak(&o[0][9000..]) < 1e-3, "no zone there");
        // softer notes, and the pedal
        let o = play(&mut p, 40, &[(0, MidiEvent { offset: 0, status: 0xB0, d1: 64, d2: 127, tuning: 0 }), (0, on(69, 64)), (5, off(69)), (30, MidiEvent { offset: 0, status: 0xB0, d1: 64, d2: 0, tuning: 0 })]);
        let soft = peak(&o[0][8192..14_336]) / 0.125;
        assert!((soft - (64.0f32 / 127.0).powi(2)).abs() < 0.01, "{soft}");
        assert!(peak(&o[0][18_000..]) < 1e-4);
        // the choice is saved
        let st = p.save_state().unwrap();
        let mut q = crate::plugins::builtin::create(ID, 48_000.0).unwrap();
        q.activate(48_000.0, 512).unwrap();
        assert!(q.load_state(&st));
        let o = play(&mut q, 10, &[(0, on(69, 127))]);
        assert!((hz(&o[0][1024..]) - 440.0).abs() < 0.2);
        let _ = std::fs::remove_file(path);
    }

    /// Groups that stop each other, turns, notes when a key goes up, key switches.
    #[test]
    fn plays_sfz_rules() {
        let text = "<global> ampeg_release=0.001 amp_veltrack=0\n<region> sample=*square key=42 group=1 off_by=2 volume=-6\n<region> sample=*square key=46 group=2 off_by=1 volume=-6\n<region> sample=*sine key=60 pitch_keycenter=60 seq_length=2 seq_position=1\n<region> sample=*sine key=60 pitch_keycenter=48 seq_length=2 seq_position=2\n<region> sample=*sine key=62 trigger=release\n<region> sample=*silence key=62\n<region> sample=*sine key=64 sw_lokey=20 sw_hikey=21 sw_last=21 sw_default=20\n";
        let (mut p, path) = device("b.sfz", text.as_bytes(), 0);
        let (on, off) = (|k| MidiEvent::note_on(0, k, 100), |k| MidiEvent::note_off(0, k));
        let loud = |x: &[f32]| (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt();
        let o = play(&mut p, 20, &[(0, on(42)), (10, on(46))]);
        let (a, b) = (loud(&o[0][1024..5120]), loud(&o[0][7680..]));
        assert!(a > 0.05 && (a / b - 1.0).abs() < 0.03, "one stopped the other: {a} {b}");
        play(&mut p, 20, &[(0, off(46)), (0, off(42))]);
        // the third and fourth notes: turn one, then turn two an octave up
        let o = play(&mut p, 20, &[(0, on(60)), (8, off(60)), (10, on(60)), (18, off(60))]);
        let (x, y) = (hz(&o[0][512..4096]), hz(&o[0][5632..9216]));
        assert!((x - 261.63).abs() < 0.5 && (y - 523.25).abs() < 1.0, "{x} {y}");
        let o = play(&mut p, 12, &[(0, on(64)), (4, off(64)), (5, on(21)), (6, on(64)), (10, off(64))]);
        assert!(loud(&o[0][..2048]) < 1e-6 && loud(&o[0][3584..5120]) > 0.05);
        // a sound for letting go
        play(&mut p, 5, &[]);
        let o = play(&mut p, 12, &[(0, on(62)), (6, off(62))]);
        assert!(loud(&o[0][..3000]) < 1e-6 && loud(&o[0][3072..]) > 0.05);
        let _ = std::fs::remove_file(path);
    }
}
