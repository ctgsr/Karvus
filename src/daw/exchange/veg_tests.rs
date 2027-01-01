//! VEGAS projects made here, chunk by chunk (no one's real projects).

use super::*;
use crate::daw::relink::{self, Named};
use crate::video::film::{FilmClip, FilmKind};
use crate::video::motion::Prop;

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("karvus_veg_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// A body to write numbers into, as long as it needs to be.
#[derive(Clone, Default)]
struct W(Vec<u8>);
impl W {
    fn new(len: usize) -> Self {
        Self(vec![0; len])
    }
    fn b(mut self, at: usize, b: &[u8]) -> Self {
        if self.0.len() < at + b.len() {
            self.0.resize(at + b.len(), 0);
        }
        self.0[at..at + b.len()].copy_from_slice(b);
        self
    }
    fn u(self, at: usize, v: u32) -> Self {
        self.b(at, &v.to_le_bytes())
    }
    fn i(self, at: usize, v: i32) -> Self {
        self.b(at, &v.to_le_bytes())
    }
    fn f(self, at: usize, v: f32) -> Self {
        self.b(at, &v.to_le_bytes())
    }
    fn d(self, at: usize, v: f64) -> Self {
        self.b(at, &v.to_le_bytes())
    }
    fn t(self, at: usize, secs: f64) -> Self {
        self.b(at, &((secs * 1e7).round() as i64).to_le_bytes())
    }
    fn s(self, at: usize, s: &str) -> Self {
        self.b(at, &utf16(s))
    }
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect()
}

fn chunk(id: u32, body: W) -> Vec<u8> {
    let mut o = id.to_le_bytes().to_vec();
    o.extend([7; 12]);
    o.extend((body.0.len() as u64 + 24).to_le_bytes());
    o.extend(body.0);
    o.resize(o.len().next_multiple_of(8), 0);
    o
}

fn boxed(tag: &[u8; 4], id: u32, parts: &[Vec<u8>]) -> Vec<u8> {
    let body: Vec<u8> = parts.concat();
    let mut o = tag.to_vec();
    o.extend([7; 12]);
    o.extend((body.len() as u64 + 40).to_le_bytes());
    o.extend(id.to_le_bytes());
    o.extend([7; 12]);
    o.extend(body);
    o
}

fn list(id: u32, parts: &[Vec<u8>]) -> Vec<u8> {
    boxed(b"list", id, parts)
}

/// A project of 1280 × 720 at 120 bpm.
fn veg(media: &[Vec<u8>], tracks: &[Vec<u8>]) -> Vec<u8> {
    let head = chunk(0xb28f_2d5a, W::new(0x1c0).u(12, 48000).d(0x10, 30.0).d(0x18, 120.0).u(0x184, 1280).u(0x188, 720).u(0x18c, 0x1c));
    boxed(b"riff", 1, &[head, list(0xb28f_2d5b, media), list(0x4d6c_0747, tracks)])
}

fn file(id: u32, path: &str) -> Vec<u8> {
    chunk(0xb28f_2d5d, W::new(0x80).u(0, 0x80).b(0x30, &[255, 255, 255, 255, 0, 0, 0, 0]).u(0x3c, id).s(0x80, path))
}

fn track(video: bool, name: &str, parts: &[Vec<u8>]) -> Vec<u8> {
    let mut all = vec![chunk(0x4d6c_0749, W::new(0x38).u(12, if video { 3 } else { 2 }).s(0x38, name))];
    all.extend(parts.iter().cloned());
    list(0x4d6c_0748, &all)
}

/// An event: when, how long, how fast, and from where in which file.
fn event(video: bool, at: f64, len: f64, rate: f64, from: f64, media: u32, parts: &[Vec<u8>]) -> Vec<u8> {
    let e = W::new(184).u(0, 0x60).u(8, if video { 3 } else { 2 }).t(0x10, at).t(0x18, len).d(0x28, rate).f(0x6c, 1.0).f(0x70, 1.0).i(0x74, 1).i(0x78, 1);
    let mut all = vec![chunk(0x168d_206a, e), chunk(0x168d_206d, W::new(0x2a).t(0x10, from).u(0x24, media).s(0x2a, "take"))];
    all.extend(parts.iter().cloned());
    list(0x4d6c_074a, &all)
}

/// Pan / crop of a 1920 × 1080 picture: time, curve, width, height, centre, turn.
fn crop(keys: &[(f64, u32, [f64; 5])]) -> Vec<u8> {
    let mut w = W::new(80).u(64, 1920).u(68, 1080);
    for (t, curve, v) in keys {
        let at = w.0.len();
        w = w.b(at, b"POSK").u(at + 4, 60).t(at + 8, *t).u(at + 24, *curve);
        for (i, v) in v.iter().enumerate() {
            w = w.d(at + 28 + i * 8, *v);
        }
    }
    chunk(0x884b_acff, w)
}

/// Track motion: time, x, y, width, height, turn (radians).
fn motion(base: f64, keys: &[(f64, [f64; 5])]) -> Vec<u8> {
    let mut w = W::new(0x28).d(0x14, base).u(0x24, keys.len() as u32);
    for (t, [x, y, wi, he, r]) in keys {
        let at = w.0.len();
        w = w.b(at, &[0; 0xb0]).u(at, 0xb0).t(at + 8, *t).d(at + 0x30, *x).d(at + 0x38, *y).d(at + 0x50, *wi).d(at + 0x58, *he).d(at + 0x90, (r / 2.0).cos()).d(at + 0xa8, (r / 2.0).sin());
    }
    chunk(0xcd69_15d8, w)
}

fn envelope(kind: u32, points: &[(f64, f32, i32)]) -> Vec<u8> {
    let mut w = W::new(0x38).u(8, kind).u(0x34, 24);
    for (t, v, c) in points {
        let at = w.0.len();
        w = w.t(at, *t).f(at + 8, *v).i(at + 12, *c).b(at + 16, &[0; 8]);
    }
    chunk(0x8470_1b5c, w)
}

const OFX: [u8; 16] = [0x41, 0x1a, 0xfc, 0xa2, 0xf6, 0x01, 0x0e, 0x46, 0xae, 0x5a, 0x2b, 0xe4, 0xaf, 0x57, 0xb9, 0x2e];

fn ofx(id: &str, params: &[(&str, Vec<u8>)]) -> W {
    let id = utf16(&format!("{{Svfx:com.vegas:{id}}}"));
    let mut w = W::new(0x30).b(4, &OFX).u(0x28, id.len() as u32).b(0x30, &id);
    let at = w.0.len();
    w = w.u(at, 0).u(at + 4, params.len() as u32);
    for (n, v) in params {
        let (at, n) = (w.0.len(), utf16(n));
        w = w.u(at, v.len() as u32).u(at + 4, n.len() as u32).b(at + 8, &n).b(at + 8 + n.len(), v);
    }
    w
}

fn nums(v: &[f64]) -> Vec<u8> {
    let mut b: Vec<u8> = v.iter().flat_map(|v| v.to_le_bytes()).collect();
    // (8 bytes alone are a whole number)
    b.resize(b.len().max(12), 0);
    b
}

fn tone(hz: f32, secs: f32) -> AudioBuf {
    AudioBuf::from_channels(vec![(0..(secs * 48000.0) as usize).map(|i| (i as f32 * hz * std::f32::consts::TAU / 48000.0).sin() * 0.5).collect()], 48000)
}

fn save(p: &Path, b: &AudioBuf) {
    crate::audio::save_wav(p, b, crate::audio::WavFormat::Float32, &Default::default()).unwrap();
}

fn sound(c: &Clip) -> &AudioClip {
    let ClipData::Audio(a) = &c.data else { panic!("not an audio clip") };
    a
}

fn render(d: &mut DawState) -> AudioBuf {
    d.finish_clips();
    let len = d.beat_to_sample(d.project.song_end()) as u64;
    d.engine.shared.render_offline(&d.project.snapshot(), len, &|_| {})
}

fn hz(b: &AudioBuf, from: f64, to: f64) -> f64 {
    let m = b.mono();
    let sr = b.sample_rate as f64;
    let s = &m[(from * sr) as usize..((to * sr) as usize).min(m.len())];
    s.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count() as f64 / (to - from)
}

fn level(b: &AudioBuf, from: f64, to: f64) -> f32 {
    let m = b.mono();
    let sr = b.sample_rate as f64;
    m[(from * sr) as usize..((to * sr) as usize).min(m.len())].iter().fold(0.0, |a, v| a.max(v.abs()))
}

/// An event at 1 s for 1 s, twice as fast, from the second half of a sound that changes.
fn sounds_project() -> Vec<u8> {
    let head = chunk(0x69d4_6c27, W::new(0x14).f(12, 0.5).f(16, -0.25));
    let stretch = chunk(0xd54a_d82a, W::new(0x1c).u(8, 8));
    veg(
        &[file(7, "C:\\Users\\someone\\sounds\\two tones.wav")],
        &[track(false, "Lead", &[head, event(false, 1.0, 0.5, 2.0, 0.5, 7, &[stretch]), event(false, 2.0, 0.5, 2.0, 0.0, 7, &[])]), track(false, "", &[envelope(0, &[(0.0, 1.0, 1), (1.0, 0.0, 1)])])],
    )
}

fn two_tones(p: &Path) {
    let mut b = tone(300.0, 1.0);
    b.channels[0].extend(&tone(500.0, 1.0).channels[0]);
    save(p, &b);
}

#[test]
fn sounds_from_beside_the_project() {
    let dir = dir("beside");
    two_tones(&dir.join("two tones.wav"));
    let p = dir.join("song.veg");
    std::fs::write(&p, sounds_project()).unwrap();
    assert!(veg::missing(&p).unwrap().is_empty());
    let mut d = DawState::new();
    let w = open(&mut d, &p, None).unwrap();
    assert!(w.is_empty(), "{w:?}");
    assert_eq!((d.project.bpm, d.project.tracks.len()), (120.0, 2));
    let t = &d.project.tracks[0];
    assert_eq!((t.name.as_str(), t.volume, t.pan, t.clips.len()), ("Lead", 0.5, -0.25, 2));
    assert_eq!((t.clips[0].start, t.clips[0].len), (2.0, 1.0));
    assert_eq!(d.project.automation.lanes.len(), 1);
    let out = render(&mut d);
    assert!(level(&out, 0.0, 0.95) < 1e-3);
    // stretched: its own pitch; like a tape: an octave up
    let (a, b) = (hz(&out, 1.1, 1.4), hz(&out, 2.1, 2.4));
    assert!((a - 500.0).abs() < 15.0 && (b - 600.0).abs() < 15.0, "{a} {b}");
    let _ = std::fs::remove_dir_all(dir);
}

/// What isn't there is asked for, keeps its place, and is asked for again in the saved song.
#[test]
fn lost_sounds_are_found_later() {
    let dir = dir("lost");
    let p = dir.join("song.veg");
    std::fs::write(&p, sounds_project()).unwrap();
    let gone = veg::missing(&p).unwrap();
    assert_eq!(gone.len(), 1);
    let named = PathBuf::from("C:\\Users\\someone\\sounds\\two tones.wav");
    let mut d = DawState::new();
    let w = open(&mut d, &p, None).unwrap();
    assert!(w.len() == 1 && w[0].contains("1 of 1 files"), "{w:?}");
    assert_eq!(d.project.lost.len(), 1);
    assert!(Arc::ptr_eq(sound(&d.project.tracks[0].clips[0]).original(), &d.project.lost[0].buf));
    assert!(level(&render(&mut d), 0.0, 2.5) < 1e-6);

    let song = dir.join("song.karvus");
    super::super::file::save(&d, &song).unwrap();
    let gone = super::super::file::missing(&song).unwrap();
    let list = format!("{:?}", gone.iter().map(|m| &m.named).collect::<Vec<_>>());
    assert!(gone.len() == 1 && gone[0].named == Named::Path(named.clone()), "{list}");
    // still gone: the same again
    let mut d = DawState::new();
    super::super::file::load(&mut d, &song).unwrap();
    assert_eq!(d.project.lost.len(), 1);
    super::super::file::save(&d, &song).unwrap();
    assert_eq!(super::super::file::missing(&song).unwrap().len(), 1);

    // found somewhere else
    std::fs::create_dir_all(dir.join("else")).unwrap();
    let real = dir.join("else/two tones.wav");
    two_tones(&real);
    let found = relink::Found { paths: [(named, real)].into(), ..Default::default() };
    let w = super::super::file::load_with(&mut d, &song, &found).unwrap();
    assert!(w.is_empty() && d.project.lost.is_empty(), "{w:?}");
    let out = render(&mut d);
    let (a, b) = (hz(&out, 1.1, 1.4), hz(&out, 2.1, 2.4));
    assert!((a - 500.0).abs() < 15.0 && (b - 600.0).abs() < 15.0, "{a} {b}");
    // and from then on it is the song's own
    super::super::file::save(&d, &song).unwrap();
    assert!(super::super::file::missing(&song).unwrap().is_empty());
    let _ = std::fs::remove_dir_all(dir);
}

fn film(name: &str, tracks: &[Vec<u8>]) -> (DawState, Vec<String>) {
    let dir = dir(name);
    let p = dir.join("film.veg");
    std::fs::write(&p, veg(&[file(1, "C:\\a.mp4"), chunk(0xb28f_2d5d, W::new(0x60).u(0, 0x60).u(0x3c, 2).s(0x60, "D:\\b.mp4"))], tracks)).unwrap();
    let mut d = DawState::new();
    let w = open(&mut d, &p, None).unwrap();
    let _ = std::fs::remove_dir_all(dir);
    (d, w)
}

fn clips(d: &DawState, track: usize) -> &[FilmClip] {
    &d.project.video.film.tracks[track].clips
}

fn close(a: &[f32], b: &[f32]) {
    assert!(a.len() == b.len() && a.iter().zip(b).all(|(a, b)| (a - b).abs() < 2e-3), "{a:?} instead of {b:?}");
}

fn place(c: &FilmClip) -> [f32; 7] {
    [c.x, c.y, c.place.w, c.place.h, c.place.zoom, c.place.inner_x, c.place.inner_y]
}

#[test]
fn crops_and_motion() {
    let full = [1920.0, 1080.0, 960.0, 540.0, 0.0];
    let (d, _) = film(
        "place",
        &[
            track(true, "top", &[event(true, 0.0, 1.0, 1.0, 3.0, 1, &[crop(&[(0.0, 0, full)])])]),
            // the left upper quarter, mirrored
            track(true, "quarter", &[event(true, 0.0, 1.0, 1.0, 0.0, 1, &[crop(&[(0.0, 0, [-960.0, 540.0, 480.0, 270.0, 0.0])])])]),
            // a square out of the middle, in a track half as large on the right, a bit up
            track(true, "square", &[motion(16.0 / 9.0, &[(0.0, [16.0 / 9.0 / 2.0, 0.5, 8.0 / 9.0, 0.5, 0.0])]), event(true, 0.0, 1.0, 1.0, 0.0, 1, &[crop(&[(0.0, 0, [1080.0, 1080.0, 960.0, 540.0, 0.0])])])]),
        ],
    );
    let f = &d.project.video;
    assert_eq!((f.width, f.height, f.fps), (1280, 720, 30));
    // (bottom to top here)
    assert_eq!(f.film.tracks.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["square", "quarter", "top"]);
    let c = &clips(&d, 2)[0];
    close(&place(c), &[0.0, 0.0, 1.0, 1.0, 1.0, 0.0, 0.0]);
    assert_eq!((c.start, c.len, c.src_in, c.flip_h), (0.0, 2.0, 3.0, false));
    assert!(matches!(&c.kind, FilmKind::Media(p) if p.to_str() == Some("C:\\a.mp4")));
    let c = &clips(&d, 1)[0];
    // (the picture's middle is half a frame to the right of the window's, mirrored: to the left)
    close(&place(c), &[0.0, 0.0, 1.0, 1.0, 2.0, -0.5, 0.5]);
    assert!(c.flip_h && !c.flip_v);
    let c = &clips(&d, 0)[0];
    close(&place(c), &[0.25, -0.25, 0.28125, 0.5, 16.0 / 9.0, 0.0, 0.0]);
}

/// A crop that turns over on the way becomes two clips; a zoom keyframes.
#[test]
fn flips_and_zooms_on_the_way() {
    let c = |w: f64| [w, 1080.0 * (w / 1920.0).abs(), 960.0, 540.0, 0.0];
    let (d, _) = film(
        "ways",
        &[track(true, "", &[event(true, 0.0, 2.0, 1.0, 0.0, 1, &[crop(&[(0.0, 1, c(1920.0)), (1.0, 1, c(-1920.0))])]), event(true, 2.0, 2.0, 1.0, 0.0, 1, &[crop(&[(0.0, 2, c(1920.0)), (1.0, 0, c(960.0))])])])],
    );
    let all = clips(&d, 0);
    assert_eq!(all.iter().map(|c| (c.start, c.len, c.flip_h, c.src_in)).collect::<Vec<_>>(), [(0.0, 2.0, false, 0.0), (2.0, 2.0, true, 1.0), (4.0, 4.0, false, 0.0)]);
    assert!(all[0].keys.is_empty() && all[1].keys.is_empty());
    // the window gets smaller slowly at first: the zoom is one over it
    let k = &all[2].keys[&Prop::Zoom];
    for i in 0..=40 {
        let beat = i as f64 / 10.0;
        let u = (beat / 2.0).min(1.0);
        let want = 1.0 / (1.0 - 0.5 * u * u);
        let got = crate::video::motion::value(k, beat).unwrap() as f64;
        assert!((got - want).abs() < 0.02, "at {beat}: {got} instead of {want}");
    }
}

#[test]
fn overlaps_masks_and_mutes() {
    let comp = |flags: u32, mode: i32| chunk(0x69d4_6c29, W::new(0x70).u(12, flags).i(0x64, mode).f(0x68, 1.0));
    let whole = crop(&[(0.0, 0, [1920.0, 1080.0, 960.0, 540.0, 0.0])]);
    let (d, _) = film(
        "overlaps",
        &[
            track(true, "fade", &[comp(0, 1), event(true, 0.0, 2.0, 1.0, 0.0, 1, std::slice::from_ref(&whole)), event(true, 1.5, 2.0, 1.0, 0.0, 2, &[whole])]),
            track(true, "mask", &[comp(0x40, 3), event(true, 0.0, 1.0, 1.0, 0.0, 1, &[])]),
            track(true, "child", &[comp(0x20, 4), event(true, 0.0, 1.0, 1.0, 0.0, 1, &[])]),
            track(true, "free", &[comp(0, 4), event(true, 0.0, 1.0, 1.0, 0.0, 1, &[])]),
        ],
    );
    let t = &d.project.video.film.tracks;
    assert_eq!(t.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["free", "child", "mask", "fade", "fade (2)"]);
    // only the one on top fades
    assert_eq!((t[3].clips[0].fade_out, t[4].clips[0].fade_in), (0.0, 1.0));
    assert_eq!(t[3].clips[0].blend, 1);
    assert!(matches!(&t[4].clips[0].kind, FilmKind::Media(p) if p.to_str() == Some("D:\\b.mp4")));
    let m = t[1].clips[0].matte.expect("no mask");
    assert!(m.track == t[2].id && m.luma && !m.invert);
    assert!(t[0].clips[0].matte.is_none());
}

#[test]
fn effects_and_generators() {
    let fx = |w: W| chunk(0x1af0_e4e6, w);
    // a key at frame 15 and 30, from 0 to 1
    let keyed = {
        let mut w = W::new(0).d(0, 0.0).u(8, 2);
        for (i, (f, v)) in [(15.0, 0.0), (30.0, 1.0)].iter().enumerate() {
            w = w.b(12 + i * 52, &[0; 52]).d(12 + i * 52, *f).u(20 + i * 52, 1).d(24 + i * 52, *v);
        }
        w.0
    };
    let color = chunk(0xb28f_2d5d, {
        let g = ofx("solidcolor", &[("Color", nums(&[1.0, 0.0, 0.5, 1.0]))]);
        W::new(0x80).u(0, 0x80).b(0x30, &[255, 255, 255, 255, 0, 0, 0, 0]).u(0x3c, 3).s(0x80, "META:\\Video Generator\\{Svfx:com.vegas:solidcolor} (1)[3]").b(0x200, &g.0)
    });
    let p = dir("fx").join("fx.veg");
    let e = |t: f64, media: u32, f: W| event(true, t, 2.0, 1.0, 0.0, media, &[fx(f)]);
    let t = track(
        true,
        "",
        &[
            e(0.0, 3, ofx("invert", &[("BlendAmount", nums(&[1.0, 0.0]))])),
            e(2.0, 1, ofx("blackandwhite", &[("BlendAmount", keyed)])),
            e(4.0, 1, ofx("gaussianblur", &[("HorizontalRange", nums(&[0.02, 0.0])), ("VerticalRange", nums(&[0.0, 0.0]))])),
            e(6.0, 1, ofx("something", &[])),
        ],
    );
    std::fs::write(&p, veg(&[file(1, "C:\\a.mp4"), color], &[t])).unwrap();
    let mut d = DawState::new();
    let w = open(&mut d, &p, None).unwrap().join("\n");
    assert!(w.contains("the video effect something") && !w.contains("invert"), "{w}");
    let c = clips(&d, 0);
    assert!(matches!(&c[0].kind, FilmKind::Media(p) if crate::video::source_color(p) == Some([255, 0, 128])));
    use crate::video::fx::VideoFxType as F;
    assert_eq!(c.iter().map(|c| c.fx.first().map(|f| f.kind)).collect::<Vec<_>>(), [Some(F::Invert), Some(F::Color), Some(F::MotionBlur), None]);
    // (half a second is a beat; saturation is the other way round)
    let k = &c[1].fx[0].keys[&2];
    assert_eq!(k.iter().map(|k| (k.at, k.v)).collect::<Vec<_>>(), [(1.0, 1.0), (2.0, 0.0)]);
    assert!((c[2].fx[0].params[0] - 0.02 * 1280.0 * 0.866).abs() < 0.01);
    let _ = std::fs::remove_dir_all(p.parent().unwrap());
}

/// Cut short or with nonsense in it, a file is refused or read in part.
#[test]
fn damaged_files_do_no_harm() {
    let dir = dir("damaged");
    let whole = crop(&[(0.0, 0, [1920.0, 1080.0, 960.0, 540.0, 0.1]), (0.5, 4, [-900.0, 500.0, 0.0, 0.0, 3.0])]);
    let b = veg(
        &[file(7, "C:\\two tones.wav"), file(1, "..\\..\\a.mp4")],
        &[
            track(true, "v", &[motion(1.0, &[(0.0, [0.0; 5]), (1.0, [1.0, 1.0, -1.0, 0.5, 2.0])]), envelope(29, &[(0.0, 1.0, 4), (1.0, 0.0, 0)]), event(true, 0.0, 1.0, 1.0, 0.0, 1, std::slice::from_ref(&whole)), event(true, 0.5, 1.0, 1.0, 0.0, 1, &[whole, chunk(0x1af0_e4e6, ofx("spherize", &[("Amount", nums(&[1.0]))]))])]),
            track(false, "a", &[event(false, 0.0, 1.0, 1.5, 0.0, 7, &[])]),
        ],
    );
    let p = dir.join("x.veg");
    let mut d = DawState::new();
    for n in (0..b.len()).step_by(37) {
        let _ = veg::read(&b[..n]);
    }
    let mut seed = 1u64;
    let mut rnd = |n: usize| {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as usize % n
    };
    for i in 0..400 {
        let mut x = b.clone();
        for _ in 0..1 + i % 4 {
            let at = rnd(x.len() - 8);
            match rnd(4) {
                0 => x[at] = rnd(256) as u8,
                1 => x[at..at + 8].fill(0xff),
                2 => x[at..at + 8].copy_from_slice(&f64::NAN.to_le_bytes()),
                _ => x[at..at + 8].copy_from_slice(&1e300f64.to_le_bytes()),
            }
        }
        if veg::read(&x).is_ok() && i % 4 == 0 {
            std::fs::write(&p, &x).unwrap();
            let _ = open(&mut d, &p, None);
            let s = crate::video::snap::VideoSnap::build(&d.project);
            drop(s);
        }
    }
    // lists in lists in lists
    let mut deep = list(5, &[]);
    for _ in 0..2000 {
        deep = list(5, &[deep]);
    }
    let _ = veg::read(&boxed(b"riff", 1, &[deep]));
    assert!(veg::read(b"riff").is_err() && veg::read(&[0; 100]).is_err());
    let _ = std::fs::remove_dir_all(dir);
}

/// A name out of the project never leads out of its folder.
#[test]
fn files_are_looked_for_beside_the_project() {
    let dir = dir("locate");
    std::fs::create_dir_all(dir.join("in/media")).unwrap();
    std::fs::write(dir.join("secret.wav"), "x").unwrap();
    std::fs::write(dir.join("in/media/a.wav"), "x").unwrap();
    let at = |n: &str| veg::locate(&dir.join("in/p.veg"), Path::new(n));
    assert_eq!(at("E:\\work\\media\\a.wav"), Some(dir.join("in/media/a.wav")));
    assert_eq!(at("..\\secret.wav"), None);
    assert_eq!(at("\\\\host\\share\\x.wav"), None);
    let _ = std::fs::remove_dir_all(dir);
}
