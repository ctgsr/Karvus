//! Separated stems in the song: what to separate, and the tracks they land on.

use super::DawState;
use super::project::{AudioClip, Clip, ClipData, TrackKind, VideoAt};
use crate::audio::AudioBuf;
use std::path::PathBuf;
use std::sync::Arc;

/// What is separated: the part of a clip that plays, or a whole sample.
#[derive(Clone)]
pub struct StemSource {
    pub name: String,
    pub buf: Arc<AudioBuf>,
    pub start: usize,
    pub end: usize,
    /// The clip it comes from; without one the stems land at `beat`.
    pub clip: Option<u64>,
    pub beat: f64,
}

/// Quieter than this (-60 dB peak) a stem isn't there.
const SILENT: f32 = 0.001;

impl StemSource {
    pub fn of_clip(d: &DawState, id: u64) -> Option<Self> {
        let (_, c) = d.project.clip(id)?;
        let ClipData::Audio(a) = &c.data else { return None };
        let secs = d.project.tempo().dur(c.start, c.end());
        let end = (a.offset + (secs * a.buf.sample_rate as f64).ceil() as usize).min(a.buf.len());
        (end > a.offset).then(|| Self { name: c.name.clone(), buf: a.buf.clone(), start: a.offset, end, clip: Some(id), beat: c.start })
    }
    pub fn secs(&self) -> f64 {
        (self.end - self.start) as f64 / self.buf.sample_rate.max(1) as f64
    }
    pub fn audio(&self) -> AudioBuf {
        self.buf.slice(self.start, self.end)
    }
}

/// What became of the stems.
#[derive(Default)]
pub struct Placed {
    pub tracks: Vec<(u64, String)>,
    /// Stems with nothing in them: left out.
    pub silent: Vec<String>,
}

impl DawState {
    /// Put stems on new audio tracks under the clip's track, where the clip is now, at its
    /// gain and with its fades; `mute` mutes the clip. The picture of its video goes with the
    /// first stem then (a muted clip shows none).
    pub fn place_stems(&mut self, src: &StemSource, stems: Vec<(String, AudioBuf)>, mute: bool) -> Placed {
        let mut out = Placed::default();
        let (stems, silent): (Vec<_>, Vec<_>) = stems.into_iter().partition(|s| s.1.peak() >= SILENT);
        out.silent = silent.into_iter().map(|s| s.0).collect();
        if stems.is_empty() {
            return out;
        }
        self.push_undo();
        // the clip may have moved, changed or gone while the stems were made
        let from = src.clip.and_then(|id| {
            let t = self.project.tracks.iter().find(|t| t.clips.iter().any(|c| c.id == id))?;
            let c = t.clips.iter().find(|c| c.id == id)?;
            let ClipData::Audio(a) = &c.data else { return None };
            (Arc::ptr_eq(&a.buf, &src.buf) && a.offset == src.start).then(|| (t.id, t.parent, t.volume, t.pan, c.start, c.len, a.clone()))
        });
        let tempo = self.project.tempo();
        let whole = tempo.add_secs(src.beat, src.secs()) - src.beat;
        let mut after = from.as_ref().map(|f| f.0);
        let mut picture = from.as_ref().filter(|_| mute).and_then(|f| f.6.video.clone().map(|v| (v, f.6.video_at)));
        for (stem, buf) in stems {
            let name = format!("{} – {stem}", src.name);
            let id = self.project.add_track(TrackKind::Audio, &name);
            let clip = self.project.new_id();
            let secs = src.start as f64 / src.buf.sample_rate.max(1) as f64;
            let (video, video_at) = match picture.take() {
                Some((v, at)) => (Some(v), VideoAt { secs: at.time(secs), ..at }),
                None => (None::<PathBuf>, VideoAt::default()),
            };
            let a = AudioClip {
                shift: Default::default(),
                buf: Arc::new(buf),
                offset: 0,
                gain: from.as_ref().map_or(1.0, |f| f.6.gain),
                path: None,
                video,
                video_at,
                moves: from.as_ref().map_or_else(Default::default, |f| f.6.moves.clone()),
                fade_in: from.as_ref().map_or_else(Default::default, |f| f.6.fade_in),
                fade_out: from.as_ref().map_or_else(Default::default, |f| f.6.fade_out),
            };
            let (start, len) = from.as_ref().map_or((src.beat, whole), |f| (f.4, f.5));
            if let Some(t) = self.project.track_mut(id) {
                if let Some(f) = &from {
                    (t.parent, t.volume, t.pan) = (f.1, f.2, f.3);
                }
                t.clips.push(Clip { id: clip, name, start, len, data: ClipData::Audio(a), ..Default::default() });
            }
            if let Some(a) = after {
                self.move_track(id, a, true);
            }
            after = Some(id);
            out.tracks.push((id, stem));
        }
        if let (true, Some(id)) = (mute && from.is_some(), src.clip) {
            if let Some((t, i)) = self.project.find_clip_mut(id) {
                t.clips[i].muted = true;
            }
        }
        self.fit_slots();
        self.selected_track = out.tracks.first().map(|t| t.0);
        self.snap_dirty = true;
        self.invalidate_video();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stems of a trimmed clip in a group: on tracks under it, lined up with it, one undo step.
    #[test]
    fn stems_land_under_their_clip() {
        let mut d = DawState::new();
        d.project.tracks.clear();
        let g = d.add_track(TrackKind::Group);
        let t = d.add_track(TrackKind::Audio);
        let last = d.add_track(TrackKind::Audio);
        let sr = 48_000;
        let buf = Arc::new(AudioBuf::from_channels(vec![vec![0.5; sr as usize * 4]; 2], sr));
        let c = d.project.new_id();
        {
            let tr = d.project.track_mut(t).unwrap();
            (tr.parent, tr.volume) = (Some(g), 0.7);
            let data = ClipData::Audio(AudioClip { buf: buf.clone(), offset: sr as usize, gain: 0.8, path: None, video: Some("v.mp4".into()), moves: Default::default(), shift: Default::default(), video_at: Default::default(), fade_in: Default::default(), fade_out: Default::default() });
            tr.clips.push(Clip { id: c, name: "Song".into(), start: 4.0, len: 4.0, data, ..Default::default() });
        }
        d.project.bpm = 120.0;
        let src = StemSource::of_clip(&d, c).unwrap();
        assert_eq!((src.start, src.end), (sr as usize, sr as usize * 3), "4 beats are 2 s");
        let one = |v: f32| AudioBuf::from_channels(vec![vec![v; src.end - src.start]; 2], sr);
        let r = d.place_stems(&src, vec![("Vocals".into(), one(0.2)), ("Guitar".into(), one(0.0)), ("Rest".into(), one(0.3))], true);
        assert_eq!((r.tracks.len(), r.silent.as_slice()), (2, &["Guitar".to_string()][..]));
        let order: Vec<u64> = d.project.tracks.iter().map(|t| t.id).collect();
        assert_eq!(order, [g, t, r.tracks[0].0, r.tracks[1].0, last]);
        let tr = d.project.track(r.tracks[0].0).unwrap();
        let k = &tr.clips[0];
        let ClipData::Audio(a) = &k.data else { panic!() };
        assert_eq!((tr.parent, tr.volume, k.start, k.len, a.gain, k.name.as_str()), (Some(g), 0.7, 4.0, 4.0, 0.8, "Song – Vocals"));
        assert_eq!((a.video.is_some(), a.video_at.secs), (true, 1.0), "the picture goes on from the same place");
        assert!(d.project.clip(c).unwrap().1.muted);
        d.checkpoint();
        d.undo();
        assert_eq!(d.project.tracks.len(), 3);
        assert!(!d.project.clip(c).unwrap().1.muted);
        // a clip that is gone: at its old beat
        d.project.track_mut(t).unwrap().clips.clear();
        let r = d.place_stems(&src, vec![("Vocals".into(), one(0.2))], true);
        let k = &d.project.track(r.tracks[0].0).unwrap().clips[0];
        assert!((k.start, (k.len - 4.0).abs() < 1e-6) == (4.0, true));
    }
}
