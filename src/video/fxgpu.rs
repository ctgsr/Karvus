//! Runs library effects as fast as this computer can. Effects next to each other go to the
//! graphics card together, as EffectCraft's own compute versions, which take the same steps as
//! the CPU ones; the CPU does what the card can't (some settings, sizes, no card) and what isn't
//! worth the trip, by the times measured here. What doesn't change between frames is kept.

use super::fxlib::{self, At, LibId, Show};
use super::fx::VideoFx;
use effectcraft_effects::{self as ec, Buf};
use effectcraft_gpu::Gpu;
use effectcraft_render::{Accelerator, FxStep};
use parking_lot::Mutex;
use rayon::prelude::*;
use std::collections::{HashMap, VecDeque};
use std::hash::{Hash, Hasher};
use std::sync::OnceLock;
use std::time::Instant;

/// The card, if it can be used. (A device of its own: the effects need more than the compositor.)
fn gpu() -> Option<&'static Gpu> {
    static G: OnceLock<Option<Gpu>> = OnceLock::new();
    G.get_or_init(|| std::panic::catch_unwind(Gpu::headless).ok().flatten()).as_ref().filter(|g| g.available())
}

/// One effect of a chain, with where it works.
pub struct Step<'a> {
    pub fx: &'a VideoFx,
    pub id: LibId,
    pub at: At<'a>,
}

/// The effects one after another on the card. None: not there, or not with these settings.
pub fn on_card(steps: &[Step], buf: &Buf) -> Option<Buf> {
    let g = gpu()?;
    let ps: Vec<_> = steps.iter().map(|s| fxlib::values(s.fx, s.id, &s.at)).collect();
    let chain = steps.iter().zip(&ps).map(|(s, p)| Some(FxStep { spec: s.id.get()?.spec, ctx: fxlib::context(s.fx, p, &s.at) })).collect::<Option<Vec<_>>>()?;
    if !chain.iter().all(|c| g.supports_effect(c.spec.id)) {
        return None;
    }
    let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| g.effects(&chain, buf, None))).ok()??;
    let (w, h) = (out.img.width, out.img.height);
    (w > 0 && h > 0 && w <= 16_384 && h <= 16_384).then_some(out)
}

// ---------------------------------------------------------------- CPU or card

/// Nanoseconds a pixel each way took lately.
#[derive(Default)]
struct Rate {
    cpu: Option<f32>,
    card: Option<f32>,
    /// Times on the card (the first one builds its programs and doesn't count).
    warm: u32,
    runs: u32,
}

/// The slower way is tried again after this many frames (settings change what is fast).
const AGAIN: u32 = 120;
/// Smaller pictures stay on the CPU.
const SMALL: usize = 100_000;

fn rates() -> &'static Mutex<HashMap<Vec<LibId>, Rate>> {
    static R: OnceLock<Mutex<HashMap<Vec<LibId>, Rate>>> = OnceLock::new();
    R.get_or_init(Default::default)
}

impl Rate {
    fn wants_card(&self) -> bool {
        match (self.cpu, self.card) {
            (None, _) => false,
            (_, None) => true,
            (Some(c), Some(g)) => (g < c) != (self.runs % AGAIN == AGAIN - 1),
        }
    }
    fn took(&mut self, card: bool, rate: f32) {
        self.runs += 1;
        if card {
            self.warm += 1;
            if self.warm == 1 {
                return;
            }
        }
        let r = if card { &mut self.card } else { &mut self.cpu };
        *r = Some(r.map_or(rate, |r| r * 0.7 + rate * 0.3));
    }
}

/// Run library effects that are next to each other.
pub fn run(steps: &[Step], buf: Buf) -> Buf {
    let _p = crate::prof::scope("video: library effects");
    let kept = steps.iter().all(|s| still(s)).then(|| key(steps, &buf));
    if let Some(b) = kept.and_then(|k| cache().lock().get(k)) {
        return b;
    }
    let began = Instant::now();
    let out = work(steps, buf);
    if let Some(k) = kept.filter(|_| began.elapsed().as_millis() >= 6) {
        cache().lock().put(k, &out);
    }
    out
}

fn work(steps: &[Step], mut buf: Buf) -> Buf {
    let px = buf.img.data.len();
    let card = px >= SMALL && crate::settings::get().video_gpu;
    let ids: Vec<LibId> = steps.iter().map(|s| s.id).collect();
    let ns = |t: Instant| t.elapsed().as_nanos() as f32 / px.max(1) as f32;
    if card && rates().lock().entry(ids.clone()).or_default().wants_card() {
        let t = Instant::now();
        let r = on_card(steps, &buf);
        let mut all = rates().lock();
        let rate = all.entry(ids.clone()).or_default();
        match r {
            Some(b) => {
                rate.took(true, ns(t));
                return b;
            }
            // not with these settings: ask again some time later
            None => (rate.card, rate.runs) = (Some(f32::MAX), 0),
        }
    }
    // each by itself, some of them on the card perhaps
    let t = Instant::now();
    for s in steps {
        buf = if steps.len() > 1 { work(std::slice::from_ref(s), buf) } else { fxlib::run(s.fx, s.id, buf, &s.at) };
    }
    if card {
        rates().lock().entry(ids).or_default().took(false, ns(t));
    }
    buf
}

/// A frame is done: working pictures of sizes no longer used can go.
pub fn frame_end() {
    static USED: OnceLock<()> = OnceLock::new();
    if USED.get().is_some() || !rates().lock().is_empty() {
        let _ = USED.set(());
        if let Some(g) = gpu() {
            g.frame_end();
        }
    }
}

// ---------------------------------------------------------------- results kept

/// Whether an effect gives the same for the same picture: nothing of it moves by itself, and it
/// looks at no other track or sound.
fn still(s: &Step) -> bool {
    s.fx.marks.iter().all(|m| !m.moves()) && s.id.get().is_some_and(|l| !ec::is_time_dependent(l.spec.id) && l.params.iter().all(|p| !matches!(p.show, Show::Track | Show::Sound) || s.fx.p(p.at) == 0.0))
}

/// What a result depends on: the pixels and the settings.
fn key(steps: &[Step], buf: &Buf) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    let parts: Vec<u64> = buf
        .img
        .data
        .par_chunks(1 << 16)
        .map(|c| c.iter().fold(0xcbf2_9ce4_8422_2325u64, |h, p| {
            let [a, b, c, d] = p.map(|v| v.to_bits() as u64);
            let h = (h ^ (a | b << 32)).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(29);
            (h ^ (c | d << 32)).wrapping_mul(0xbf58_476d_1ce4_e5b9).rotate_left(31)
        }))
        .collect();
    (parts, buf.img.width, buf.img.height, buf.scale.to_bits(), buf.offset.map(f64::to_bits)).hash(&mut h);
    for s in steps {
        s.id.hash(&mut h);
        (s.fx.id, s.fx.params.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), &s.fx.texts, &s.fx.file, &s.fx.files, s.at.size.map(f64::to_bits), s.at.index).hash(&mut h);
        for f in s.fx.file.iter().chain(s.fx.files.values()) {
            crate::platform::stat(f).ok().and_then(|m| m.modified().ok()).hash(&mut h);
        }
        if !s.fx.marks.is_empty() {
            format!("{:?}", s.fx.marks).hash(&mut h);
        }
        for m in s.at.masks {
            (&m.name, m.closed, m.inverted, m.points.iter().map(|p| p.map(f64::to_bits)).collect::<Vec<_>>()).hash(&mut h);
        }
    }
    h.finish()
}

/// Results of effects on pictures that stay the same, the ones used last at the end.
#[derive(Default)]
struct Cache {
    kept: VecDeque<(u64, Buf)>,
    /// Made once: worth keeping when they are asked for again.
    seen: VecDeque<u64>,
}

const KEEP_BYTES: usize = 384 << 20;

fn cache() -> &'static Mutex<Cache> {
    static C: OnceLock<Mutex<Cache>> = OnceLock::new();
    C.get_or_init(Default::default)
}

impl Cache {
    fn get(&mut self, k: u64) -> Option<Buf> {
        let i = self.kept.iter().position(|x| x.0 == k)?;
        let x = self.kept.remove(i)?;
        let b = x.1.clone();
        self.kept.push_back(x);
        Some(b)
    }
    fn put(&mut self, k: u64, b: &Buf) {
        if !self.seen.contains(&k) {
            self.seen.push_back(k);
            if self.seen.len() > 256 {
                self.seen.pop_front();
            }
            return;
        }
        let size = |b: &Buf| b.img.data.len() * 16;
        if size(b) > KEEP_BYTES / 2 || self.kept.iter().any(|x| x.0 == k) {
            return;
        }
        self.kept.push_back((k, b.clone()));
        while self.kept.iter().map(|x| size(&x.1)).sum::<usize>() > KEEP_BYTES {
            self.kept.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::fx::VideoFxType;

    struct Alone;
    impl ec::EffectHost for Alone {
        fn layer(&self, _: u64, _: bool) -> Option<ec::LayerPixels> {
            None
        }
        fn audio(&self, _: u64, _: f64, _: usize, _: u32) -> Option<Vec<f32>> {
            None
        }
    }

    fn picture(w: u32, h: u32) -> Buf {
        let mut img = ec::Image::new(w, h);
        img.data.iter_mut().enumerate().for_each(|(i, p)| {
            let (x, y) = ((i as u32 % w) as f32 / w as f32, (i as u32 / w) as f32 / h as f32);
            *p = if x > 0.1 { [(x * 9.0).sin().abs(), y, ((x * 40.0) as i32 % 2) as f32, 1.0] } else { [0.0; 4] };
        });
        Buf { img, offset: [0.0; 2], scale: 1.0 }
    }

    fn at() -> At<'static> {
        At { time: 0.5, song: 3.0, size: [480.0, 270.0], fps: 30.0, masks: &[], host: &Alone, index: 0, beat: 0.0 }
    }

    /// Settings a fifth of the way from the default to the slider's end, where numbers are
    /// numbers: many effects do nothing by default.
    fn some(id: LibId) -> VideoFx {
        let mut fx = VideoFx::new(VideoFxType::Lib(id));
        for (i, d) in id.descs().iter().enumerate() {
            if matches!(d.kind, crate::dsp::effects::PK::Lin(_)) {
                fx.set(i, fx.limit(i, d.default + (d.max - d.default) * 0.2));
            }
        }
        fx
    }

    fn apart(a: &Buf, b: &Buf) -> f64 {
        if (a.img.width, a.img.height) != (b.img.width, b.img.height) {
            return 9.0;
        }
        a.img.data.iter().zip(&b.img.data).map(|(a, b)| (0..4).map(|k| (a[k] - b[k]).abs()).fold(0.0, f32::max).min(1.0) as f64).sum::<f64>() / a.img.data.len() as f64
    }

    /// Every effect the card takes looks there as it does on the CPU.
    #[test]
    fn card_matches_cpu() {
        if gpu().is_none() {
            return;
        }
        let src = picture(480, 270);
        let bad: Vec<_> = fxlib::all()
            .filter_map(|id| {
                let fx = some(id);
                let g = on_card(&[Step { fx: &fx, id, at: at() }], &src)?;
                let d = apart(&g, &fxlib::run(&fx, id, src.clone(), &at()));
                (d > 0.004).then_some((id, d))
            })
            .collect();
        assert!(bad.is_empty(), "{bad:?}");
    }

    /// A chain gives the same whichever way it goes, and a picture that stays is worked out twice
    /// at most.
    #[test]
    fn chains_and_what_is_kept() {
        let id = |s: &str| LibId::find(s).unwrap();
        let (a, b) = (some(id("ec.blur.radial")), some(id("ec.stylize.cartoon")));
        let steps = || [Step { fx: &a, id: id("ec.blur.radial"), at: at() }, Step { fx: &b, id: id("ec.stylize.cartoon"), at: at() }];
        let src = picture(480, 270);
        let plain = fxlib::run(&b, id("ec.stylize.cartoon"), fxlib::run(&a, id("ec.blur.radial"), src.clone(), &at()), &at());
        for _ in 0..5 {
            assert!(apart(&run(&steps(), src.clone()), &plain) < 0.004);
        }
        let k = key(&steps(), &src);
        assert!(steps().iter().all(still) && k != key(&steps()[..1], &src));
        let mut other = src.clone();
        other.img.data[70_000][1] += 0.01;
        assert_ne!(k, key(&steps(), &other));
        let noise = some(id("ec.noise.noise"));
        assert!(!still(&Step { fx: &noise, id: id("ec.noise.noise"), at: at() }));
        let mut c = Cache::default();
        c.put(1, &src);
        assert!(c.get(1).is_none(), "seen once");
        c.put(1, &src);
        assert!(c.get(1).is_some());
    }

    /// Times every effect on a full HD frame: CPU, card, how far apart.
    #[test]
    #[ignore]
    fn library_speed() {
        let src = picture(1920, 1080);
        let at = || At { size: [1920.0, 1080.0], ..at() };
        let mut rows = Vec::new();
        for id in fxlib::all() {
            let fx = some(id);
            let step = || on_card(&[Step { fx: &fx, id, at: at() }], &src);
            let first = step();
            let n = Instant::now();
            let g = first.and_then(|_| step());
            let card = n.elapsed().as_secs_f32() * 1e3;
            let input = src.clone();
            let n = Instant::now();
            let c = fxlib::run(&fx, id, input, &at());
            rows.push((n.elapsed().as_secs_f32() * 1e3, g.map(|g| (card, apart(&g, &c))), id));
        }
        rows.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (c, g, id) in rows {
            println!("{c:7.1} {} {id:?}", g.map_or("      -       -".into(), |(g, o)| format!("{g:7.1} {o:.5}")));
        }
    }
}
