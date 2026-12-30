//! Lays a chorus pattern (`chorus::Song`) out from the clips on number keys: into the
//! arrangement (`DawState::build_chorus`), or as a loop to listen to that leaves the project
//! alone (`DawState::chorus_loop`).

use super::chorus::{self, Rhythm, Token};
use super::project::{self, AudioClip, Clip, ClipData, VideoAt};
use super::DawState;
use crate::audio::AudioBuf;
use crate::dsp::pitch::{shift_constant, PitchAlgo, PitchParams};
use crate::plugins;
use crate::video::fx::{VideoFx, VideoFxType};
use std::collections::HashMap;
use std::sync::Arc;

/// A chorus ready to go in: each copy with its track, and where it ends (beats).
struct Laid {
    clips: Vec<(u64, Clip)>,
    end: f64,
    /// Vibrato was asked for on MIDI clips, which have no effects of their own.
    no_vibrato: bool,
}

/// What a listening loop needs from the UI thread: `render` runs on another one.
pub struct ChorusLoop {
    pub render: Box<dyn FnOnce() -> AudioBuf + Send>,
    pub beats: f64,
}

/// Samples of ramp at a cut edge of a reversed or shifted step.
const EDGE_SECS: f64 = 0.004;

/// `len` samples of the clip from its start, shifted by `pitch` semitones and / or backwards,
/// as a clip of its own that still knows its place in the video.
fn worked(a: &AudioClip, len: usize, back: bool, pitch: i8) -> AudioClip {
    let sr = a.buf.sample_rate.max(1);
    let from = a.offset.min(a.buf.len());
    let to = from.saturating_add(len).min(a.buf.len());
    if from >= to {
        return a.clone();
    }
    let mut buf = if pitch == 0 {
        a.buf.slice(from, to)
    } else {
        // with some of the sound around it, so the shifter's edges fall outside
        let pad = 4096;
        let (lo, hi) = (from.saturating_sub(pad), (to + pad).min(a.buf.len()));
        let p = PitchParams { algo: PitchAlgo::RubberBand, ..Default::default() };
        let mut b = shift_constant(&a.buf.slice(lo, hi), 2f64.powf(pitch as f64 / 12.0), &p);
        b.resize(hi - lo);
        b.slice(from - lo, to - lo)
    };
    let ramp = ((EDGE_SECS * sr as f64) as usize).min(buf.len() / 2);
    for c in buf.channels.iter_mut() {
        let n = c.len();
        for i in 0..ramp {
            let g = i as f32 / ramp as f32;
            if from > 0 {
                c[i] *= g;
            }
            if to < a.buf.len() {
                c[n - 1 - i] *= g;
            }
        }
        if back {
            c.reverse();
        }
    }
    let secs = |s: usize| s as f64 / sr as f64;
    let video_at = if back { VideoAt { secs: a.video_at.time(secs(to)), back: !a.video_at.back, ..a.video_at } } else { VideoAt { secs: a.video_at.time(secs(from)), ..a.video_at } };
    let (fade_in, fade_out) = if back { (a.fade_out, a.fade_in) } else { (a.fade_in, a.fade_out) };
    AudioClip { buf: Arc::new(buf), offset: 0, gain: a.gain, path: None, video: a.video.clone(), video_at, moves: a.moves.clone(), shift: Default::default(), fade_in, fade_out }
}

impl DawState {
    /// The copies a pattern makes from `at` (beats). Nothing goes into the project yet.
    fn lay_chorus(&mut self, parts: &[Vec<Token>], rhythm: Rhythm, at: f64) -> Result<Laid, String> {
        let keys = chorus::keys(&parts.concat());
        if keys.is_empty() {
            return Err("The pattern plays no clips".into());
        }
        let missing: Vec<String> = keys.iter().filter(|k| self.clip_on_key(**k).is_none()).map(|k| k.to_string()).collect();
        if !missing.is_empty() {
            return Err(format!("No clip on number key {}: give a clip that key first (Alt+number, or the clip menu)", missing.join(", ")));
        }
        let vib = plugins::builtin::plugin_ref(&&plugins::builtin::modfx::CHORUS);
        let tempo = self.project.tempo();
        let mut out = Laid { clips: Vec::new(), end: at, no_vibrato: false };
        // steps that sound the same share their audio, or their pattern
        let mut audio: HashMap<(u8, usize, bool, i8), AudioClip> = HashMap::new();
        let mut patterns: HashMap<(u8, u64, bool, i8, u32), u64> = HashMap::new();
        for tokens in parts {
            for (t, (start, len)) in tokens.iter().zip(chorus::layout(tokens, rhythm)) {
                out.end = out.end.max(at + start + len);
                if t.is_rest() {
                    continue;
                }
                let Some((track, src)) = self.clip_on_key(t.clip).map(|(tr, c)| (tr, c.clone())) else { continue };
                let mut c = self.fresh_clip(&src);
                c.id = self.project.new_id();
                c.start = at + start;
                c.len = len;
                c.muted = false;
                let level = t.level.clamp(0.0, 1.0);
                match &mut c.data {
                    ClipData::Audio(a) => {
                        if t.back || t.pitch != 0 {
                            let n = (tempo.dur(c.start, c.start + len) * a.buf.sample_rate as f64).round() as usize;
                            *a = audio.entry((t.clip, n, t.back, t.pitch)).or_insert_with(|| worked(a, n, t.back, t.pitch)).clone();
                        }
                        a.gain *= level;
                        a.fade_in.len = a.fade_in.len.min(len / 2.0);
                        a.fade_out.len = a.fade_out.len.min(len / 2.0);
                    }
                    ClipData::Midi(notes) => {
                        // the steps play the clip's start: notes past the step go
                        let was = std::mem::take(notes);
                        *notes = project::window_notes(&was, src.offset, if src.offset == 0.0 { len } else { src.len.min(len) });
                        for n in notes.iter_mut() {
                            n.selected = false;
                            n.trim(n.len.min(len - n.start));
                            if t.back {
                                n.start = (len - n.start - n.len).max(0.0);
                            }
                            n.key = (n.key as i32 + t.pitch as i32).clamp(0, 127) as u8;
                            if level < 1.0 {
                                n.vel = ((n.vel as f32 * level).round() as u8).max(1);
                            }
                        }
                        c.offset = 0.0;
                        // cut or changed notes are a pattern of their own: linked to the
                        // numbered clip, they would cut it too
                        let kept = src.offset == 0.0 && notes.len() == was.len() && notes.iter().zip(&was).all(|(a, b)| (a.start, a.len, a.key, a.vel) == (b.start, b.len, b.key, b.vel));
                        if !kept {
                            c.pattern = match patterns.get(&(t.clip, len.to_bits(), t.back, t.pitch, level.to_bits())) {
                                Some(p) => *p,
                                None => {
                                    let p = self.project.new_id();
                                    patterns.insert((t.clip, len.to_bits(), t.back, t.pitch, level.to_bits()), p);
                                    p
                                }
                            };
                        }
                    }
                }
                let mut look = |kind, v: f32| {
                    let mut fx = VideoFx::new(kind);
                    fx.id = crate::collab::ids::after(c.video_fx.iter().map(|f| f.id).max().unwrap_or(0));
                    fx.params[0] = v;
                    c.video_fx.push(fx);
                };
                if level < 1.0 {
                    look(VideoFxType::Opacity, level);
                }
                if t.flip {
                    look(VideoFxType::Flip, 0.0);
                }
                if t.vibrato {
                    if c.is_midi() {
                        out.no_vibrato = true;
                    } else if let Ok(slot) = self.load_plugin(&vib) {
                        if let Some(b) = slot.builtin.as_ref() {
                            b.set(0, 2.0); // Vibrato
                            b.set(1, 5.5); // Hz
                            b.set(3, 50.0); // amount
                        }
                        c.fx.push(slot);
                    }
                }
                out.clips.push((track, c));
            }
        }
        Ok(out)
    }

    /// Lay out a chorus from `at` (beats): each note is a copy of the clip on its number key,
    /// on that clip's track, trimmed to its step; the parts play together. A level under
    /// 100 % lowers the copy's gain (MIDI: velocities) and adds an Opacity video effect;
    /// vibrato adds a Chorus in Vibrato mode to an audio copy's own effects. With `replace`,
    /// earlier copies of the same clips that start inside the new chorus go first. One undo
    /// step. Returns how many clips went in and where the chorus ends.
    pub fn build_chorus(&mut self, parts: &[Vec<Token>], rhythm: Rhythm, at: f64, replace: bool) -> Result<(usize, f64), String> {
        self.finish_clips();
        // before the undo step: a refused pattern changes nothing
        let laid = self.lay_chorus(parts, rhythm, at)?;
        self.push_undo();
        let mut old = 0;
        if replace {
            let names: Vec<(u64, String, bool)> = chorus::keys(&parts.concat()).into_iter().filter_map(|k| self.clip_on_key(k)).map(|(t, c)| (t, c.name.clone(), c.is_midi())).collect();
            let mut gone = Vec::new();
            for t in self.project.tracks.iter_mut() {
                let id = t.id;
                t.clips.retain(|c| {
                    let ours = c.key == 0 && c.start > at - 1e-6 && c.start < laid.end - 1e-6 && names.iter().any(|(t, n, m)| *t == id && *n == c.name && *m == c.is_midi());
                    if ours {
                        old += 1;
                        gone.extend(c.fx.iter().map(|f| f.plugin.clone()));
                    }
                    !ours
                });
            }
            for p in gone {
                self.bury(p);
            }
        }
        let ids: Vec<u64> = laid.clips.iter().map(|(_, c)| c.id).collect();
        for (track, c) in laid.clips {
            if let Some(t) = self.project.track_mut(track) {
                t.clips.push(c);
            }
        }
        let n = ids.len();
        self.select_clips(ids);
        self.snap_dirty = true;
        self.playhead_after(laid.end);
        let mut s = format!("Chorus: {n} clips");
        if old > 0 {
            s += &format!(", {old} old ones replaced");
        }
        if laid.no_vibrato {
            s += " (vibrato only works on audio clips: skipped on MIDI ones)";
        }
        self.status = Some(s);
        Ok((n, laid.end))
    }

    /// The chorus on its own through its tracks and the master, as a loop to listen to.
    /// Stops the song; the project stays as it is.
    pub fn chorus_loop(&mut self, parts: &[Vec<Token>], rhythm: Rhythm, at: f64) -> Result<ChorusLoop, String> {
        self.finish_clips();
        if self.freeze.is_some() || self.bounce.is_some() || self.render.is_some() || self.export.is_some() {
            return Err("Wait for the render that's running".into());
        }
        let laid = self.lay_chorus(parts, rhythm, at)?;
        let mut p = self.project.clone();
        for t in p.tracks.iter_mut() {
            t.clips.clear();
            t.slots.clear();
            t.frozen = None;
            t.solo = false;
        }
        for (track, c) in laid.clips {
            // the copies' effects are destroyed here once the render has let go of them
            self.graveyard.extend(c.fx.iter().map(|f| f.plugin.clone()));
            if let Some(t) = p.track_mut(track) {
                t.mute = false;
                t.clips.push(c);
            }
        }
        p.loop_on = false;
        p.metronome = false;
        let snap = p.snapshot();
        let (from, to) = (self.beat_to_sample(at).round(), self.beat_to_sample(laid.end).round());
        let shared = self.engine.shared.clone();
        shared.stop();
        Ok(ChorusLoop { render: Box::new(move || shared.render_offline_from(&snap, from as u64, (to - from).max(1.0) as u64, &|_| {})), beats: laid.end - at })
    }
}
