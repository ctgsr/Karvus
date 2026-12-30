//! What every effect of the newer kinds must do, whatever it is for: stay in bounds, sound the
//! same in blocks of any size, tell its delay, and never allocate while it plays.

use super::{from_norm, Cx, Desc, Dsp, Shared};
use crate::dsp::effects::PK;
use crate::dsp::rt::{track::tests::voice, Noise};
use crate::plugins::{MidiEvent, Transport};

mod counting {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::cell::Cell;

    pub struct Counting;
    thread_local! {
        pub static COUNT: Cell<Option<usize>> = const { Cell::new(None) };
    }
    fn count() {
        let _ = COUNT.try_with(|c| c.set(c.get().map(|n| n + 1)));
    }
    // SAFETY: the system's allocator, and a number beside it
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 {
            count();
            unsafe { System.alloc(l) }
        }
        unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
            count();
            unsafe { System.alloc_zeroed(l) }
        }
        unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
            count();
            unsafe { System.dealloc(p, l) }
        }
        unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
            count();
            unsafe { System.realloc(p, l, n) }
        }
    }
    #[global_allocator]
    static ALL: Counting = Counting;
}

/// How often `f` allocated or freed on this thread.
fn allocations(f: impl FnOnce()) -> usize {
    counting::COUNT.with(|c| c.set(Some(0)));
    f();
    counting::COUNT.with(|c| c.take()).unwrap_or(0)
}

/// Devices from before these rules, with tests of their own.
const OLD: &str = "pitch robot vocoder eq compressor glue opto fet varimu limiter gate filter utility graph ott tonal_balancer widener reverb delay reverse chorus flanger phaser tremolo autopan repeat tapestop \
    crush distortion ringmod freqshift pcm amp spectrum scope tuner loudness correlation";

/// The effects these rules hold for: all newer ones.
fn devices() -> Vec<&'static Desc> {
    let old = |id: &str| OLD.split_whitespace().any(|o| id.strip_prefix("karvus.") == Some(o)) || super::fl::ALL.iter().any(|d| d.id == id);
    let v: Vec<_> = super::all().filter(|d| !d.instrument && !old(d.id)).collect();
    assert!(v.len() >= 14, "{}", v.len());
    v
}

struct Rig {
    d: &'static Desc,
    sh: Shared,
    dsp: Box<dyn Dsp>,
    sr: f32,
    pos: usize,
}

impl Rig {
    fn new(d: &'static Desc, sr: f32) -> Self {
        let mut dsp = (d.new)();
        dsp.reset(sr);
        Self { d, sh: Shared::new(d), dsp, sr, pos: 0 }
    }
    fn set(&mut self, name: &str, v: f32) -> bool {
        let i = self.d.params.iter().position(|p| p.name == name);
        if let Some(i) = i {
            self.sh.set(i, v);
        }
        i.is_some()
    }
    fn block(&mut self, x: [&[f32]; 2], y: [&mut [f32]; 2], p: &[f32], ev: &[MidiEvent]) {
        let t = Transport { bpm: 120.0, beat: self.pos as f64 / self.sr as f64 * 2.0, playing: true, beats_per_bar: 4, sample_pos: self.pos as u64, offline: true };
        let n = x[0].len();
        self.dsp.process(&Cx { sr: self.sr, p, key: None, transport: &t, shared: &self.sh }, x, y, ev);
        self.pos += n;
    }
    fn run(&mut self, x: &[Vec<f32>; 2], size: usize, notes: bool) -> [Vec<f32>; 2] {
        let n = x[0].len();
        let mut y = [vec![0.0; n], vec![0.0; n]];
        let p = self.sh.values();
        for a in (0..n).step_by(size) {
            let b = (a + size).min(n);
            let ev: Vec<MidiEvent> = [(3000, true, 60), (3000, true, 64), (9000, false, 60), (12_000, true, 67)].iter().filter(|e| notes && (a..b).contains(&e.0)).map(|(at, on, k)| if *on { MidiEvent::note_on((at - a) as u32, *k, 100) } else { MidiEvent::note_off((at - a) as u32, *k) }).collect();
            let [l, r] = &mut y;
            self.block([&x[0][a..b], &x[1][a..b]], [&mut l[a..b], &mut r[a..b]], &p, &ev);
        }
        y
    }
}

/// A voice on one side, the same with noise on the other, with a pause.
fn sound(sr: f32, n: usize) -> [Vec<f32>; 2] {
    let mut noise = Noise(99);
    let v = voice(sr, n, |i| 180.0 + 30.0 * (i as f32 / sr * 9.0).sin());
    let v: Vec<f32> = v.iter().enumerate().map(|(i, x)| if (n / 2..n / 2 + n / 10).contains(&i) { 0.0 } else { *x }).collect();
    let r = v.iter().map(|x| x * 0.8 + noise.next() * 0.03).collect();
    [v, r]
}

/// Settings under which a device's choices all do something.
fn lively(r: &mut Rig) {
    match r.d.id {
        "karvus.vowel" => {
            r.set("LFO depth", 2.0);
            r.set("Vowel", 2.0);
            r.set("LFO rate", 1.3);
        }
        "karvus.crack" => {
            r.set("Chance", 100.0);
            r.set("Rate", 8.0);
            r.set("Threshold", -20.0);
        }
        "karvus.octaver" => {
            r.set("One up", -3.0);
        }
        "karvus.deesser" => {
            r.set("Sensitivity", 90.0);
        }
        "karvus.denoiser" => r.dsp.load_data(&super::speech::noise_data(&[0.0; super::speech::NOISE_BANDS])),
        "karvus.dyneq" => {
            for k in 1..=6 {
                r.set(&format!("Band {k} gain"), 6.0);
            }
        }
        "karvus.tilt" => {
            r.set("Tilt", 6.0);
        }
        "karvus.graphiceq" => {
            r.set("1000 Hz", 6.0);
            r.set("1250 Hz", 6.0);
        }
        "karvus.triplecomb" => {
            r.set("Follow the pitch", 1.0);
        }
        "karvus.trancegate" => {
            r.set("Step sync", 0.0);
            r.set("Rate", 40.0);
            r.set("Step 9", 0.0);
            r.set("Step 17", 30.0);
        }
        "karvus.multitap" => {
            r.set("Tap 1 step", 1.0);
        }
        "karvus.badmp3" => {
            r.set("Lost pieces", 70.0);
        }
        _ => {}
    }
}

/// `f` for every device, several at a time.
fn each(f: impl Fn(&'static Desc) -> Vec<String> + Sync) {
    let all = devices();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let wrong = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..4 {
            s.spawn(|| {
                while let Some(d) = all.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
                    let w = f(d);
                    wrong.lock().unwrap().extend(w.into_iter().map(|w| format!("{}: {w}", d.id)));
                }
            });
        }
    });
    let wrong = wrong.into_inner().unwrap();
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn every_effect_stays_sane() {
    each(|d| {
        let mut wrong = Vec::new();
        let mut check = |what: String, r: &mut Rig| {
            let n = (r.sr * 0.12) as usize;
            let mut noise = Noise(7);
            let sounds: [Vec<f32>; 3] = [(0..n).map(|_| noise.next()).collect(), (0..n).map(|i| if i / 100 % 2 == 0 { 1.0 } else { -1.0 }).collect(), vec![0.0; n]];
            for (k, x) in sounds.iter().enumerate() {
                let y = r.run(&[x.clone(), x.clone()], 512, true);
                let top = y.iter().flatten().fold(0.0f32, |m, v| if v.is_finite() { m.max(v.abs()) } else { f32::INFINITY });
                // (six bands of 24 dB may lie on top of each other)
                if top > if d.id == "karvus.dyneq" { 2000.0 } else { 60.0 } {
                    wrong.push(format!("{what}, sound {k}: {top}"));
                }
            }
        };
        for sr in [44_100.0, 48_000.0, 96_000.0, 192_000.0] {
            check(format!("as it comes at {sr}"), &mut Rig::new(d, sr));
        }
        for (i, p) in d.params.iter().enumerate() {
            for v in [p.min, p.max] {
                let mut r = Rig::new(d, 48_000.0);
                r.sh.set(i, v);
                check(format!("{} at {v}", p.name), &mut r);
            }
        }
        let mut noise = Noise(d.id.bytes().fold(1, |h, b| h * 31 % 65_521 + b as u32));
        let mut r = Rig::new(d, 44_100.0);
        for k in 0..20 {
            // (one instance all along: settings change while it plays)
            let at: Vec<f32> = d.params.iter().map(|p| from_norm(p, 0.5 + 0.5 * noise.next() as f64)).collect();
            at.iter().enumerate().for_each(|(i, v)| r.sh.set(i, *v));
            check(format!("random {k} {at:?}"), &mut r);
        }
        wrong
    });
}

#[test]
fn block_sizes_do_not_matter() {
    let x = sound(48_000.0, 24_000);
    each(|d| {
        let run = |size: usize| {
            let mut r = Rig::new(d, 48_000.0);
            lively(&mut r);
            r.run(&x, size, true)
        };
        let whole = run(512);
        [1, 37].iter().filter_map(|size| {
            let y = run(*size);
            let off = whole.iter().flatten().zip(y.iter().flatten()).fold(0.0f32, |m, (a, b)| m.max((a - b).abs()));
            (off > 1e-3).then(|| format!("blocks of {size}: {off} off"))
        }).collect()
    });
}

#[test]
fn kinds_differ() {
    let x = sound(48_000.0, 36_000);
    each(|d| {
        let mut wrong = Vec::new();
        for (i, p) in d.params.iter().enumerate() {
            let PK::Choice(names) = p.kind else { continue };
            // (the longer times only show in longer sounds; a file of one's own and a sidechain
            // aren't here)
            if names == crate::dsp::rt::SYNC_CHOICES || d.id == "karvus.hybridroom" || names.contains(&"The sidechain") {
                continue;
            }
            let all: Vec<_> = (0..names.len()).map(|k| {
                let mut r = Rig::new(d, 48_000.0);
                lively(&mut r);
                r.sh.set(i, k as f32);
                r.run(&x, 512, true)
            }).collect();
            for a in 0..all.len() {
                for b in 0..a {
                    // (a scale may have the same nearest notes for this one line)
                    if p.name != "Scale" && p.name != "Key" && all[a] == all[b] {
                        wrong.push(format!("{}: {} is {}", p.name, names[a], names[b]));
                    }
                }
            }
        }
        wrong
    });
}

#[test]
fn latency_is_told() {
    // what passes untouched comes out as late as the device says
    let dry: &[(&str, &[(&str, f32)])] = &[
        ("karvus.harmonizer", &[("Voice 1 level", -48.0), ("Voice 2 level", -48.0)]),
        ("karvus.octaver", &[("One down", -48.0)]),
        ("karvus.crack", &[("Chance", 0.0)]),
        ("karvus.deesser", &[("Range", 0.0)]),
        ("karvus.leveler", &[("Amount", 0.0)]),
        ("karvus.denoiser", &[("Amount", 0.0)]),
        ("karvus.whisper", &[("Amount", 0.0)]),
        ("karvus.unison", &[("Blend", 0.0)]),
        ("karvus.doubler", &[("Takes", -48.0)]),
        ("karvus.crisp", &[("Amount", 0.0)]),
        ("karvus.submaker", &[("Octave down", -48.0)]),
        ("karvus.autogain", &[("Does", 1.0)]),
        ("karvus.noiselayer", &[("Level", -80.0)]),
    ];
    each(|d| {
        let mut wrong = Vec::new();
        for sr in [44_100.0, 96_000.0] {
            // (each choice may have a delay of its own)
            for (i, k) in std::iter::once((0, None)).chain(d.params.iter().enumerate().flat_map(|(i, p)| match p.kind {
                PK::Choice(c) if ["Range", "Mode", "Quality"].contains(&p.name) => (0..c.len()).map(|k| (i, Some(k))).collect::<Vec<_>>(),
                _ => vec![],
            })) {
                let mut r = Rig::new(d, sr);
                match dry.iter().find(|x| x.0 == d.id) {
                    Some((_, set)) => set.iter().for_each(|(n, v)| assert!(r.set(n, *v), "{n}")),
                    None => assert!(r.set("Mix", 0.0), "{} has no way to pass", d.id),
                }
                if let Some(k) = k {
                    r.sh.set(i, k as f32);
                }
                let mut x = vec![0.0; 40_000];
                x[1000] = 0.5;
                let y = r.run(&[x.clone(), x], 512, false);
                let at = (0..40_000).max_by(|a, b| y[0][*a].abs().total_cmp(&y[0][*b].abs())).unwrap();
                let told = r.dsp.latency(&r.sh.values());
                // (a crossover may turn the peak by a sample)
                if at.abs_diff(1000 + told) > 1 {
                    wrong.push(format!("at {sr}, {i} {k:?}: tells {told}, is {}", at as i64 - 1000));
                }
            }
        }
        wrong
    });
}

#[test]
fn nothing_is_allocated_while_playing() {
    let x = sound(48_000.0, 24_000);
    each(|d| {
        let mut wrong = Vec::new();
        let mut noise = Noise(5);
        for k in 0..6 {
            let mut r = Rig::new(d, 48_000.0);
            lively(&mut r);
            if k > 0 {
                d.params.iter().enumerate().for_each(|(i, p)| r.sh.set(i, from_norm(p, 0.5 + 0.5 * noise.next() as f64)));
            }
            let p = r.sh.values();
            let (mut l, mut m) = ([0.0; 512], [0.0; 512]);
            let ev = [MidiEvent::note_on(0, 60, 100), MidiEvent::note_on(40, 64, 100), MidiEvent::note_off(400, 60)];
            let n = allocations(|| {
                for a in (0..23_552).step_by(512) {
                    r.block([&x[0][a..a + 512], &x[1][a..a + 512]], [&mut l, &mut m], &p, &ev);
                }
            });
            if n > 0 {
                wrong.push(format!("{n} times"));
            }
        }
        wrong
    });
}

/// `cargo test --release effect_speed -- --ignored --nocapture`: how much of a core each takes.
#[test]
#[ignore]
fn effect_speed() {
    let x = sound(48_000.0, 96_000);
    for d in devices() {
        let mut r = Rig::new(d, 48_000.0);
        lively(&mut r);
        r.run(&x, 512, true);
        let t = std::time::Instant::now();
        r.run(&x, 512, true);
        println!("{:24} {:5.2} % of a core", d.id, t.elapsed().as_secs_f32() / 2.0 * 100.0);
    }
}
