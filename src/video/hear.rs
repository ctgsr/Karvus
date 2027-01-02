//! What to hear of a file with more than stereo in it: which of its sound tracks (5.1, another
//! language, a commentary…) and which speakers of that one. Dialogue is mostly in the centre
//! channel of a 5.1 track, away from most of the music and effects.
//!
//! A choice belongs to a file: `choose` keeps it while Karvus runs, and whatever takes a sound
//! out of the file by hand asks `of`. What has to find the same sound again (film clips, where
//! a sample was cut out of) keeps its own `Hear` in the project.

use anyhow::{anyhow, bail, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Where a speaker is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ch {
    Left,
    Right,
    Centre,
    Lfe,
    /// Behind or beside, and above.
    BackLeft,
    BackRight,
    BackCentre,
    /// Between the front speakers and the centre, or outside them.
    WideLeft,
    WideRight,
    Other,
}

impl Ch {
    fn of(name: &str) -> Ch {
        match name {
            "FL" | "DL" => Ch::Left,
            "FR" | "DR" => Ch::Right,
            "FC" => Ch::Centre,
            "LFE" | "LFE2" => Ch::Lfe,
            "BL" | "SL" | "TFL" | "TBL" | "TSL" => Ch::BackLeft,
            "BR" | "SR" | "TFR" | "TBR" | "TSR" => Ch::BackRight,
            "BC" | "TC" | "TFC" | "TBC" => Ch::BackCentre,
            "FLC" | "WL" => Ch::WideLeft,
            "FRC" | "WR" => Ch::WideRight,
            _ => Ch::Other,
        }
    }
    /// How loud it is left and right in a stereo mix (ffmpeg's: the LFE is left out).
    fn gains(self) -> (f32, f32) {
        const H: f32 = std::f32::consts::FRAC_1_SQRT_2;
        match self {
            Ch::Left | Ch::WideLeft => (1.0, 0.0),
            Ch::Right | Ch::WideRight => (0.0, 1.0),
            Ch::Centre => (H, H),
            Ch::BackLeft => (H, 0.0),
            Ch::BackRight => (0.0, H),
            Ch::BackCentre => (0.5, 0.5),
            Ch::Lfe | Ch::Other => (0.0, 0.0),
        }
    }
}

/// The channels of a layout as ffmpeg names it; `n` of them, whatever it is called.
pub fn layout(name: &str, n: usize) -> Vec<Ch> {
    let base = name.split('(').next().unwrap_or("");
    let names = match (name, base) {
        (_, "mono") => "FC",
        (_, "stereo" | "downmix") => "FL FR",
        (_, "2.1") => "FL FR LFE",
        ("3.0(back)", _) => "FL FR BC",
        (_, "3.0") => "FL FR FC",
        (_, "3.1") => "FL FR FC LFE",
        (_, "4.0") => "FL FR FC BC",
        (_, "quad") => "FL FR BL BR",
        (_, "4.1") => "FL FR FC LFE BC",
        (_, "5.0") => "FL FR FC BL BR",
        (_, "5.1") => "FL FR FC LFE BL BR",
        ("6.0(front)", _) => "FL FR FLC FRC SL SR",
        (_, "6.0") => "FL FR FC BC SL SR",
        (_, "hexagonal") => "FL FR FC BL BR BC",
        ("6.1(front)", _) => "FL FR LFE FLC FRC SL SR",
        ("6.1(back)", _) => "FL FR FC LFE BL BR BC",
        (_, "6.1") => "FL FR FC LFE BC SL SR",
        ("7.0(front)", _) => "FL FR FC FLC FRC SL SR",
        (_, "7.0") => "FL FR FC BL BR SL SR",
        ("7.1(wide)", _) => "FL FR FC LFE BL BR FLC FRC",
        ("7.1(wide-side)", _) => "FL FR FC LFE FLC FRC SL SR",
        (_, "7.1") => "FL FR FC LFE BL BR SL SR",
        (_, "5.1.2") => "FL FR FC LFE BL BR TFL TFR",
        (_, "5.1.4") => "FL FR FC LFE BL BR TFL TFR TBL TBR",
        (_, "7.1.2") => "FL FR FC LFE BL BR SL SR TFL TFR",
        (_, "7.1.4") => "FL FR FC LFE BL BR SL SR TFL TFR TBL TBR",
        (_, l) => l,
    };
    let v: Vec<Ch> = names.split(['+', ' ']).map(Ch::of).collect();
    if v.len() == n && v.iter().any(|c| *c != Ch::Other) { v } else { usual(n) }
}

/// What `n` channels mostly are when a file doesn't say.
pub fn usual(n: usize) -> Vec<Ch> {
    use Ch::*;
    match n {
        1 => vec![Centre],
        2 => vec![Left, Right],
        3 => vec![Left, Right, Centre],
        4 => vec![Left, Right, BackLeft, BackRight],
        5 => vec![Left, Right, Centre, BackLeft, BackRight],
        6 => vec![Left, Right, Centre, Lfe, BackLeft, BackRight],
        7 => vec![Left, Right, Centre, Lfe, BackCentre, BackLeft, BackRight],
        8 => vec![Left, Right, Centre, Lfe, BackLeft, BackRight, BackLeft, BackRight],
        // (not speakers, but takes side by side: the first two, as if there were no others)
        _ => (0..n).map(|i| [Left, Right].get(i).copied().unwrap_or(Other)).collect(),
    }
}

/// More than two channels as stereo, the centre and the surround speakers in it. Turned down
/// as a whole if it would clip.
pub fn fold(channels: Vec<Vec<f32>>, at: &[Ch]) -> Vec<Vec<f32>> {
    if channels.len() <= 2 || at.len() != channels.len() {
        return channels;
    }
    let n = channels[0].len();
    let mut out = vec![vec![0.0f32; n]; 2];
    for (c, ch) in channels.iter().zip(at) {
        let (l, r) = ch.gains();
        for (o, g) in out.iter_mut().zip([l, r]).filter(|x| x.1 > 0.0) {
            o.iter_mut().zip(c).for_each(|(o, x)| *o += x * g);
        }
    }
    let was = channels.iter().flatten().fold(0.0f32, |m, x| m.max(x.abs()));
    let peak = out.iter().flatten().fold(0.0f32, |m, x| m.max(x.abs()));
    let most = was.max(1.0);
    if peak > most {
        out.iter_mut().flatten().for_each(|x| *x *= most / peak);
    }
    out
}

/// One of the sound tracks of a file.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    pub channels: Vec<Ch>,
    /// "5.1", "stereo"…
    pub layout: String,
    pub language: String,
    pub title: String,
    /// The file says it is the one to play.
    pub default: bool,
    /// Seconds from the start of the file to its first sound.
    pub offset: f64,
}

impl Track {
    /// What can be heard of it.
    pub fn parts(&self) -> Vec<Part> {
        Part::ALL.into_iter().filter(|p| self.has(*p)).collect()
    }
    fn has(&self, p: Part) -> bool {
        let any = |f: &[Ch]| self.channels.iter().any(|c| f.contains(c));
        match p {
            Part::All => true,
            _ if self.channels.len() < 3 => false,
            Part::Centre => any(&[Ch::Centre]),
            Part::Front => any(&[Ch::Left]) && any(&[Ch::Right]),
            Part::Surround => any(&[Ch::BackLeft, Ch::BackRight, Ch::BackCentre]),
            Part::Lfe => any(&[Ch::Lfe]),
        }
    }
    /// "English · 5.1 · Commentary"
    pub fn label(&self) -> String {
        let layout = self.layout.split('(').next().unwrap_or("").to_string();
        [self.language.clone(), layout, self.title.clone()].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ")
    }
}

/// Which speakers of a track.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    /// All of them, mixed to stereo.
    #[default]
    All,
    #[serde(alias = "center")]
    Centre,
    Front,
    Surround,
    Lfe,
}

impl Part {
    pub const ALL: [Part; 5] = [Part::All, Part::Centre, Part::Front, Part::Surround, Part::Lfe];
    pub fn label(self) -> &'static str {
        match self {
            Part::All => "Everything",
            Part::Centre => "Centre (dialogue)",
            Part::Front => "Front left and right",
            Part::Surround => "Surround speakers",
            Part::Lfe => "LFE (low effects)",
        }
    }
    pub fn hint(self) -> &'static str {
        match self {
            Part::All => "All speakers, mixed to stereo",
            Part::Centre => "Most films and shows keep speech here, away from most of the music and effects",
            Part::Front => "Without the centre: mostly music and effects",
            Part::Surround => "The speakers beside and behind: ambience, effects, some music",
            Part::Lfe => "Only the deep rumble and booms",
        }
    }
    fn what(self) -> &'static str {
        match self {
            Part::All => "sound",
            Part::Centre => "centre channel",
            Part::Front => "front channels beside others",
            Part::Surround => "surround channels",
            Part::Lfe => "LFE channel",
        }
    }
}

/// What to hear of a file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(default)]
pub struct Hear {
    /// Its sound track, from 1 (0: the one players take).
    pub track: u16,
    pub part: Part,
}

impl Hear {
    pub fn is_plain(&self) -> bool {
        *self == Self::default()
    }
    /// Its place in `tracks`.
    pub fn index(self, tracks: &[Track]) -> usize {
        match self.track {
            0 => main_track(tracks),
            k => k as usize - 1,
        }
    }
    pub fn of<'a>(self, tracks: &'a [Track]) -> Result<&'a Track> {
        let t = tracks.get(self.index(tracks)).ok_or_else(|| anyhow!("there is no sound track {} in it ({} in all)", self.track.max(1), tracks.len()))?;
        if !t.has(self.part) {
            bail!("there is no {} in it (it is {})", self.part.what(), if t.layout.is_empty() { "not surround sound" } else { &t.layout });
        }
        Ok(t)
    }
    /// ffmpeg's output arguments for it, before `-ac`.
    pub fn args(self, tracks: &[Track]) -> Result<Vec<String>> {
        if self.is_plain() {
            return Ok(vec![]);
        }
        let t = self.of(tracks)?;
        let mut v = vec!["-map".into(), format!("0:a:{}", self.index(tracks))];
        let sum = |which: &[(Ch, &str)]| {
            let s: Vec<String> = t.channels.iter().enumerate().filter_map(|(i, c)| which.iter().find(|w| w.0 == *c).map(|w| format!("{}c{i}", w.1))).collect();
            if s.is_empty() { "0*c0".to_string() } else { s.join("+") }
        };
        let (l, r) = match self.part {
            Part::All => return Ok(v),
            Part::Centre => (sum(&[(Ch::Centre, "")]), sum(&[(Ch::Centre, "")])),
            Part::Front => (sum(&[(Ch::Left, ""), (Ch::WideLeft, "")]), sum(&[(Ch::Right, ""), (Ch::WideRight, "")])),
            Part::Surround => (sum(&[(Ch::BackLeft, ""), (Ch::BackCentre, "0.707*")]), sum(&[(Ch::BackRight, ""), (Ch::BackCentre, "0.707*")])),
            Part::Lfe => (sum(&[(Ch::Lfe, "")]), sum(&[(Ch::Lfe, "")])),
        };
        v.extend(["-af".into(), format!("pan=stereo|c0={l}|c1={r}")]);
        Ok(v)
    }
    /// The arguments for a file nobody looked into yet.
    pub fn args_for(self, path: &Path) -> Result<Vec<String>> {
        if self.is_plain() { Ok(vec![]) } else { self.args(&super::media::probe(path)?.tracks) }
    }
}

/// The track ffmpeg takes by itself: the file's default one, else the one with most channels.
fn main_track(tracks: &[Track]) -> usize {
    (0..tracks.len()).rev().max_by_key(|i| (tracks[*i].default, tracks[*i].channels.len())).unwrap_or(0)
}

/// Is there anything to choose?
pub fn has_choice(tracks: &[Track]) -> bool {
    tracks.len() > 1 || tracks.iter().any(|t| t.parts().len() > 1)
}

static CHOSEN: parking_lot::Mutex<Option<HashMap<PathBuf, Hear>>> = parking_lot::Mutex::new(None);

/// What was chosen for a file (everything, if nothing was).
pub fn of(path: &Path) -> Hear {
    CHOSEN.lock().as_ref().and_then(|m| m.get(path).copied()).unwrap_or_default()
}

pub fn choose(path: &Path, h: Hear) {
    CHOSEN.lock().get_or_insert_default().insert(path.to_path_buf(), h);
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::video::media;

    /// A film whose sound tracks are a stereo one (50 Hz steps from 2000) and a 5.1 one, each
    /// speaker at a pitch of its own: 300 left, 400 right, 500 centre, 60 LFE, 700 and 800 behind.
    pub fn film(path: &Path, picture: bool) -> bool {
        let six = "aevalsrc=0.3*sin(2*PI*300*t)|0.3*sin(2*PI*400*t)|0.3*sin(2*PI*500*t)|0.3*sin(2*PI*60*t)|0.3*sin(2*PI*700*t)|0.3*sin(2*PI*800*t):c=5.1:s=48000:d=2";
        let two = "aevalsrc=0.3*sin(2*PI*2000*t)|0.3*sin(2*PI*2050*t):c=stereo:s=48000:d=2";
        let mut c = std::process::Command::new(crate::video::tool("ffmpeg"));
        c.args(["-v", "error", "-y", "-f", "lavfi", "-i", two, "-f", "lavfi", "-i", six]);
        if picture {
            c.args(["-f", "lavfi", "-i", "testsrc=s=64x64:r=25:d=2", "-map", "0", "-map", "1", "-map", "2", "-c:v", "mpeg4", "-disposition:a:0", "0", "-disposition:a:1", "0", "-metadata:s:a:0", "language=ger", "-metadata:s:a:1", "title=Main"]);
        } else {
            c.args(["-map", "1"]);
        }
        c.args(["-c:a", if picture { "flac" } else { "pcm_s16le" }]).arg(path).status().is_ok_and(|s| s.success())
    }

    /// How loud a pitch is in a channel.
    pub fn level(x: &[f32], sr: u32, hz: f64) -> f64 {
        let (mut a, mut b) = (0.0, 0.0);
        for (i, v) in x.iter().enumerate() {
            let p = std::f64::consts::TAU * hz * i as f64 / sr as f64;
            (a, b) = (a + *v as f64 * p.cos(), b + *v as f64 * p.sin());
        }
        2.0 * (a * a + b * b).sqrt() / x.len().max(1) as f64
    }

    const PITCHES: [f64; 7] = [300.0, 400.0, 500.0, 60.0, 700.0, 800.0, 2000.0];

    fn heard(b: &crate::audio::AudioBuf) -> [Vec<f64>; 2] {
        [0, 1].map(|c| PITCHES.into_iter().filter(|hz| level(&b.channels[c][4800..52_800], 48_000, *hz) > 0.05).collect())
    }

    #[test]
    fn speakers_of_a_film() {
        let d = crate::video::TempFile::new("karvus_hear", "mkv").unwrap();
        if !film(&d.0, true) {
            return;
        }
        let i = media::probe(&d.0).unwrap();
        assert_eq!(i.tracks.len(), 2);
        assert_eq!(i.tracks[1].channels, usual(6));
        assert_eq!((i.tracks[0].language.as_str(), i.tracks[1].title.as_str()), ("ger", "Main"));
        assert_eq!((i.tracks[0].parts().len(), i.tracks[1].parts().len()), (1, 5));
        let get = |track, part| media::extract_audio_range(&d.0, 0.0, 1.5, Hear { track, part }).map(|b| heard(&b));
        for (part, l, r) in [
            (Part::All, vec![300.0, 500.0, 700.0], vec![400.0, 500.0, 800.0]),
            (Part::Centre, vec![500.0], vec![500.0]),
            (Part::Front, vec![300.0], vec![400.0]),
            (Part::Surround, vec![700.0], vec![800.0]),
            (Part::Lfe, vec![60.0], vec![60.0]),
        ] {
            // (the one with most channels is what is played by itself)
            assert_eq!(get(2, part).unwrap(), [l.clone(), r.clone()], "{part:?}");
            assert_eq!(get(0, part).unwrap(), [l, r], "{part:?}");
        }
        assert_eq!(get(1, Part::All).unwrap()[0], [2000.0]);
        assert!(get(1, Part::Centre).unwrap_err().to_string().contains("centre"));
        assert!(get(3, Part::All).is_err() && get(u16::MAX, Part::All).is_err());
        // whole, at its own level
        let b = media::extract_audio(&d.0, Hear { track: 0, part: Part::Centre }, None).unwrap();
        assert!((level(&b.channels[0][..48_000], 48_000, 500.0) - 0.3).abs() < 0.01);
    }

    /// A surround sound file loses nobody, and its speakers can be picked too.
    #[test]
    fn surround_sound_files() {
        let d = crate::video::TempFile::new("karvus_hear", "wav").unwrap();
        if !film(&d.0, false) {
            return;
        }
        let (b, _) = crate::audio::load_file(&d.0).unwrap();
        assert_eq!(b.num_channels(), 2);
        assert_eq!(heard(&b), [vec![300.0, 500.0, 700.0], vec![400.0, 500.0, 800.0]]);
        assert!(b.peak() <= 1.0);
        let (b, _) = crate::audio::load_file_heard(&d.0, Hear { track: 0, part: Part::Centre }).unwrap();
        assert_eq!(heard(&b), [vec![500.0], vec![500.0]]);
        // AAC with more than stereo: only ffmpeg reads it
        let m = crate::video::TempFile::new("karvus_hear", "m4a").unwrap();
        assert!(std::process::Command::new(crate::video::tool("ffmpeg")).args(["-v", "error", "-y", "-i"]).arg(&d.0).args(["-c:a", "aac", "-b:a", "384k"]).arg(&m.0).status().unwrap().success());
        let (b, _) = crate::audio::load_file(&m.0).unwrap();
        assert_eq!(heard(&b), [vec![300.0, 500.0, 700.0], vec![400.0, 500.0, 800.0]]);
        std::fs::write(&m.0, b"no sound at all").unwrap();
        assert!(crate::audio::load_file(&m.0).is_err());
    }

    #[test]
    fn layouts_by_name() {
        assert_eq!(layout("5.1(side)", 6), usual(6));
        assert_eq!(layout("FL+FR+LFE", 3), [Ch::Left, Ch::Right, Ch::Lfe]);
        // what it says can't be: what it mostly is
        assert_eq!(layout("7.1", 6), usual(6));
        assert_eq!(layout("", 6), usual(6));
        assert_eq!(layout("unknown", 1), usual(1));
        for n in 0..40 {
            assert_eq!(layout("nonsense", n).len(), n);
        }
        let loud = fold(vec![vec![1.0; 4]; 6], &usual(6));
        assert!(loud.len() == 2 && loud[0].iter().all(|x| (x - 1.0).abs() < 1e-6));
        let h: Hear = serde_json::from_str(r#"{"part":"center"}"#).unwrap();
        assert_eq!(h, Hear { track: 0, part: Part::Centre });
    }

    #[test]
    fn the_track_players_take() {
        let t = |n: usize, default| Track { channels: usual(n), default, ..Default::default() };
        assert_eq!(main_track(&[t(2, false), t(6, false), t(6, false)]), 1);
        assert_eq!(main_track(&[t(2, true), t(6, false)]), 0);
        assert_eq!(main_track(&[]), 0);
    }
}
