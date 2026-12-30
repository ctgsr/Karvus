//! Whole projects: written and read back, and hand-written ones of other programs.

use super::*;
use crate::daw::automation::vol_to_norm;
use crate::daw::project::{Marker, TrackSend};
use crate::daw::sampler::LoopMode;
use crate::daw::session::FollowAction;
use crate::daw::tempo::{SigPoint, TempoPoint};
use std::io::Write;

fn dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("karvus_exchange_{name}_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn tone(hz: f32, secs: f32, sr: u32) -> AudioBuf {
    let c: Vec<f32> = (0..(secs * sr as f32) as usize).map(|i| (i as f32 * hz * std::f32::consts::TAU / sr as f32).sin() * 0.5).collect();
    AudioBuf::from_channels(vec![c], sr)
}

fn wav(p: &Path, b: &AudioBuf) {
    crate::audio::save_wav(p, b, crate::audio::WavFormat::Float32, &Default::default()).unwrap();
}

fn hz(b: &AudioBuf) -> f32 {
    let st = crate::dsp::pitch_detect::DetectSettings::default();
    crate::dsp::pitch_detect::analyze(&b.mono(), b.sample_rate, &st).summary(crate::dsp::pitch_detect::Summary::Median).unwrap()
}

fn render(d: &DawState) -> AudioBuf {
    let len = (d.beat_to_sample(d.project.song_end())) as u64;
    d.engine.shared.render_offline(&d.project.snapshot(), len, &|_| {})
}

fn track<'a>(d: &'a DawState, name: &str) -> &'a crate::daw::project::Track {
    d.project.tracks.iter().find(|t| t.name == name).unwrap_or_else(|| panic!("no track {name}"))
}

fn midi(c: &Clip) -> &Vec<Note> {
    match &c.data {
        ClipData::Midi(n) => n,
        _ => panic!("not a note clip"),
    }
}
fn audio(c: &Clip) -> &AudioClip {
    match &c.data {
        ClipData::Audio(a) => a,
        _ => panic!("not an audio clip"),
    }
}

/// Everything the format holds comes back the same, and sounds the same.
/// What the format has no place for is said.
#[test]
fn tuned_notes_are_written() {
    let mut d = DawState::new();
    let t = d.project.tracks.iter().find(|t| t.kind == TrackKind::Instrument).unwrap().id;
    let c = d.add_midi_clip(t, 0.0, 4.0).unwrap();
    let plain = Note { len: 1.0, key: 60, vel: 100, ..Default::default() };
    let bent = Note { tune: 20.0, bend: super::super::bend::shape(super::super::bend::Shape::Fall, &plain, None), ..plain };
    d.project.clip_mut(c).unwrap().data = ClipData::Midi(vec![bent]);
    let ClipData::Midi(ns) = &mut d.project.clip_mut(c).unwrap().data else { panic!() };
    let line = vec![crate::daw::bend::Point { t: 0.0, semis: -2.0, curve: 0.5 }, crate::daw::bend::Point { t: 1.0, semis: 1.0, curve: 0.0 }];
    let mut n = Note { start: 2.0, rel: 20, bend: crate::daw::bend::with_line(&ns[0], line), ..ns[0].clone() };
    n.bend = crate::daw::bend::with_curve(&n, crate::plugins::Expr::Pan, vec![crate::daw::bend::Point { t: 0.5, semis: -1.0, curve: 0.0 }]);
    ns.push(n);
    let was = ns.clone();
    let tmp = dir("tuned");
    let file = tmp.join("tuned.dawproject");
    super::write::write(super::write::package(&d), &file, &|_| {}).unwrap();
    let mut e = DawState::new();
    let w = open(&mut e, &file, None).unwrap();
    assert!(!w.iter().any(|w| w.contains("note")), "{w:?}");
    let back = e.project.tracks.iter().flat_map(|t| &t.clips).find_map(|c| if let ClipData::Midi(n) = &c.data { Some(n.clone()) } else { None }).unwrap();
    assert_eq!((back.len(), back[1].rel), (2, 20));
    for (a, b) in was.iter().zip(&back) {
        for i in 0..=20 {
            let t = i as f64 / 20.0;
            let p = |n: &Note| n.pitch() + n.bend.as_ref().map_or(0.0, |b| b.at(t, 0.0));
            assert!((p(a) - p(b)).abs() < 0.03, "{t}: {} {}", p(a), p(b));
        }
    }
    assert_eq!(back[1].bend.as_ref().unwrap().pan[0].semis, -1.0);
    let _ = std::fs::remove_dir_all(&tmp);
    // (DAWproject keeps them, MIDI files say what they lose)
    let w = super::write::package(&d).warnings.join("; ");
    assert!(!w.contains("tuning") && !w.contains("curves"), "{w}");
}

#[test]
fn dawproject_round_trip() {
    let tmp = dir("round_trip");
    let mut d = DawState::new();
    let sr = d.engine.sample_rate();
    let old = std::mem::take(&mut d.project);
    d.bury_project(old);
    let p = &mut d.project;
    p.name = "A & B <\"song\">".into();
    p.bpm = 100.0;
    p.tempo_map.points = vec![TempoPoint { beat: 8.0, bpm: 150.0, ramp: false }, TempoPoint { beat: 12.0, bpm: 90.0, ramp: true }];
    p.tempo_map.sigs = vec![SigPoint { beat: 8.0, num: 3, den: 4 }];
    let bus = p.add_track(TrackKind::Group, "Bus");
    let room = p.add_track(TrackKind::Group, "Room");
    let a = p.add_track(TrackKind::Audio, "Tone");
    let m = p.add_track(TrackKind::Instrument, "Notes");
    let k = p.add_track(TrackKind::Instrument, "Karvus synth");
    p.set_parent(a, Some(bus));
    p.markers.push(Marker { id: 900, beat: 4.0, name: "Drop".into() });
    let buf = Arc::new(tone(330.0, 6.0, sr));
    let send = TrackSend { id: p.new_id(), to: room, amount: 0.25, pre: true, enabled: true };
    let clip = |id, start: f64, offset| Clip {
        id,
        name: "clip".into(),
        start,
        len: 2.0,
        data: ClipData::Audio(AudioClip { buf: buf.clone(), offset, gain: 0.5, path: None, video: None, moves: Default::default(), shift: Default::default(), video_at: Default::default(), fade_in: Fade { len: 0.5, curve: 0.0 }, fade_out: Default::default() }),
        ..Default::default()
    };
    let t = p.track_mut(a).unwrap();
    (t.volume, t.pan, t.sends) = (0.7, -0.5, vec![send]);
    t.clips = vec![clip(901, 1.0, 0), clip(902, 9.0, sr as usize)];
    let notes = vec![Note { start: 0.0, len: 1.0, key: 60, vel: 100, ..Default::default() }, Note { start: 1.5, len: 0.25, key: 67, vel: 1, ..Default::default() }];
    let t = p.track_mut(m).unwrap();
    t.mute = true;
    t.clips = vec![Clip { id: 903, start: 0.0, len: 4.0, pattern: 77, data: ClipData::Midi(notes.clone()), ..Default::default() }, Clip { id: 904, start: 4.0, len: 2.0, offset: 1.0, pattern: 77, muted: true, data: ClipData::Midi(notes.clone()), ..Default::default() }];
    p.track_mut(k).unwrap().clips = vec![Clip { id: 905, start: 2.0, len: 4.0, pattern: 78, data: ClipData::Midi(notes.clone()), ..Default::default() }];
    p.session.scenes.truncate(2);
    p.session.scenes[1].name = "Verse".into();
    d.fit_slots();
    d.project.track_mut(m).unwrap().slots[1] = Some(SlotClip { clip: Clip { id: 906, len: 2.0, pattern: 79, data: ClipData::Midi(notes.clone()), ..Default::default() }, s: Default::default(), auto: Vec::new() });
    let synth = builtin::find("karvus.trio").unwrap();
    d.add_instrument_plugin(k, &builtin::plugin_ref(&synth)).unwrap();
    let eq = d.load_plugin(&builtin::plugin_ref(&builtin::find("karvus.eq").unwrap())).unwrap();
    let eq_id = eq.id;
    let sh = eq.builtin.clone().unwrap();
    for (name, v) in [("2 On", 1.0), ("2 Type", 1.0), ("2 Freq", 300.0), ("2 Gain", 9.0), ("Output", -3.0)] {
        sh.set(param_index(sh.desc, name).unwrap(), v);
    }
    d.project.track_mut(a).unwrap().fx.push(eq);
    let gain = param_index(sh.desc, "Output").unwrap() as u32;
    let point = |beat, value| Point { beat, value, curve: 0.0, ease: Default::default() };
    for (target, pts) in [(Target::TrackVolume(a), vec![point(0.0, vol_to_norm(1.0)), point(8.0, vol_to_norm(0.5))]), (Target::Param { track: Some(a), plugin: eq_id, index: gain }, vec![point(0.0, 0.5), point(10.0, 0.25)])] {
        let id = d.project.automation.new_id();
        d.project.automation.lanes.push(Lane { id, target, enabled: true, clips: Vec::new(), points: pts });
    }
    let before = render(&d);
    let file = tmp.join("song.dawproject");
    let pack = write::package(&d);
    assert!(pack.warnings.iter().any(|w| w.contains("1 track is rendered")), "{:?}", pack.warnings);
    write::write(pack, &file, &|_| {}).unwrap();

    let mut e = DawState::new();
    let w = open(&mut e, &file, None).unwrap();
    assert!(w.is_empty(), "{w:?}");
    let p = &e.project;
    assert_eq!((p.bpm, p.beats_per_bar, &p.tempo_map), (100.0, 4, &d.project.tempo_map));
    assert_eq!(p.markers.iter().map(|m| (m.beat, m.name.as_str())).collect::<Vec<_>>(), [(4.0, "Drop")]);
    let (bus, room, a, m) = (track(&e, "Bus"), track(&e, "Room"), track(&e, "Tone"), track(&e, "Notes"));
    assert_eq!((bus.kind, room.kind, a.parent), (TrackKind::Group, TrackKind::Group, Some(bus.id)));
    assert!((a.volume - 0.7).abs() < 1e-5 && (a.pan + 0.5).abs() < 1e-5 && m.mute);
    assert!(a.sends.len() == 1 && a.sends[0].to == room.id && a.sends[0].pre && a.sends[0].amount == 0.25);
    let c = audio(&a.clips[1]);
    assert_eq!((a.clips[1].start, c.offset, c.gain, c.fade_in.len), (9.0, sr as usize, 0.5, 0.5));
    assert!(Arc::ptr_eq(&c.buf, &audio(&a.clips[0]).buf));
    assert_eq!(midi(&m.clips[0]), &notes);
    assert_eq!((m.clips[1].offset, m.clips[1].len, m.clips[1].muted), (1.0, 2.0, true));
    let slot = m.slots[1].as_ref().unwrap();
    assert_eq!((slot.clip.len, midi(&slot.clip), slot.s.follow_a), (2.0, &notes, FollowAction::None));
    assert_eq!(p.session.scenes[1].name, "Verse");
    let sh = a.fx[0].builtin.clone().unwrap();
    // (only the bands that are on are written)
    assert_eq!((sh.get(param_index(sh.desc, "1 Freq").unwrap()), sh.get(param_index(sh.desc, "1 Gain").unwrap())), (300.0, 9.0));
    assert_eq!(p.automation.lanes.len(), 2);
    // the synth is its sound now, its notes are beside it
    assert!(track(&e, "Karvus synth").kind == TrackKind::Audio && track(&e, "Karvus synth (notes)").mute);
    let after = render(&e);
    let n = before.len().min(after.len());
    let (mut diff, mut all) = (0.0f64, 0.0f64);
    for i in 0..n {
        diff += (before.channels[0][i] - after.channels[0][i]).powi(2) as f64;
        all += before.channels[0][i].powi(2) as f64;
    }
    assert!(all > 1.0 && diff / all < 1e-3, "{diff} of {all}");
    let _ = std::fs::remove_dir_all(&tmp);
}

fn zip_of(p: &Path, xml: &str, files: &[(&str, Vec<u8>)]) {
    let mut z = zip::ZipWriter::new(std::fs::File::create(p).unwrap());
    let o = zip::write::SimpleFileOptions::default();
    z.start_file("project.xml", o).unwrap();
    z.write_all(xml.as_bytes()).unwrap();
    for (n, b) in files {
        z.start_file(*n, o).unwrap();
        z.write_all(b).unwrap();
    }
    z.finish().unwrap();
}

/// A project as Bitwig Studio writes them: clips inside clips, warps, loops, times in seconds.
#[test]
fn dawproject_nested_clips_and_warps() {
    let tmp = dir("nested");
    let s = tmp.join("a.wav");
    wav(&s, &tone(440.0, 2.0, 48_000));
    let xml = r##"<?xml version="1.0" encoding="UTF-8"?><Project version="1.0"><Application name="x" version="1"/>
<Transport><Tempo unit="bpm" value="120" id="tp"/><TimeSignature numerator="6" denominator="8" id="ts"/></Transport>
<Structure>
 <Track contentType="audio" id="t1" name="Loop" color="#ff0000"><Channel role="regular" id="c1" destination="cm"><Pan unit="linear" min="-1" max="1" value="1" id="pn"/><Volume unit="decibel" value="-6.0206" id="v1"/></Channel></Track>
 <Track contentType="notes" id="t2" name="Keys"><Channel role="regular" id="c2" destination="cs"><Devices><ClapPlugin deviceID="org.none" deviceName="Nothing" deviceRole="instrument"><State path="plugins/x"/></ClapPlugin></Devices><Volume unit="linear" value="1"/></Channel></Track>
 <Channel role="submix" id="cs" name="Sub" destination="cm"/>
 <Track contentType="audio notes" id="tm" name="Master"><Channel role="master" id="cm"><Volume unit="linear" value="0.5" id="vm"/></Channel></Track>
</Structure>
<Arrangement><Lanes timeUnit="beats">
 <Lanes track="t1"><Clips><Clip time="0" duration="16" playStart="0" loopStart="0" loopEnd="8"><Clips>
   <Clip time="0" duration="8" contentTimeUnit="beats" playStart="0"><Warps timeUnit="beats" contentTimeUnit="seconds"><Audio algorithm="stretch" channels="1" duration="2" sampleRate="48000"><File path="audio/a.wav"/></Audio><Warp time="0" contentTime="0"/><Warp time="8" contentTime="2"/></Warps></Clip>
 </Clips></Clip></Clips>
 <Points unit="decibel"><Target parameter="v1"/><RealPoint time="0" value="0" interpolation="linear"/><RealPoint time="4" value="-6.0206"/></Points></Lanes>
 <Lanes track="t2" timeUnit="seconds"><Clips><Clip time="1" duration="2" contentTimeUnit="beats" playStart="1" loopStart="0" loopEnd="2"><Notes><Note time="0" duration="0.5" channel="0" key="60" vel="0.5"/><Note time="1" duration="0.5" channel="0" key="64"/></Notes></Clip></Clips></Lanes>
</Lanes></Arrangement></Project>"##;
    let f = tmp.join("n.dawproject");
    zip_of(&f, xml, &[("audio/a.wav", std::fs::read(&s).unwrap())]);
    let mut d = DawState::new();
    let w = open(&mut d, &f, None).unwrap();
    assert!(w.iter().any(|w| w.contains("Nothing (not installed)")), "{w:?}");
    assert_eq!(d.project.tempo_map.sigs, [SigPoint { beat: 0.0, num: 6, den: 8 }]);
    assert_eq!(d.project.master_volume, 0.5);
    let l = track(&d, "Loop");
    assert!((l.volume - 0.5).abs() < 1e-3 && l.pan == 1.0);
    // two passes of the loop, both of one stretched sound (2 s over 8 beats: twice as long)
    assert_eq!(l.clips.iter().map(|c| (c.start, c.len.round())).collect::<Vec<_>>(), [(0.0, 8.0), (8.0, 8.0)]);
    let b = &audio(&l.clips[0]).buf;
    assert!(Arc::ptr_eq(b, &audio(&l.clips[1]).buf));
    assert!((b.duration_secs() - 4.0).abs() < 0.3 && (hz(b) - 440.0).abs() < 3.0, "{} s, {} Hz", b.duration_secs(), hz(b));
    // from 1 s = beat 2 to beat 6, from the middle of a two-beat loop
    let k = track(&d, "Keys");
    assert_eq!(k.clips.iter().map(|c| (c.start, c.len, c.offset)).collect::<Vec<_>>(), [(2.0, 1.0, 1.0), (3.0, 2.0, 0.0), (5.0, 1.0, 0.0)]);
    assert!(k.clips.iter().all(|c| c.pattern == k.clips[0].pattern));
    assert_eq!((midi(&k.clips[0])[0].vel, k.parent), (64, Some(track(&d, "Sub").id)));
    let lane = &d.project.automation.lanes[0];
    assert_eq!(lane.target, Target::TrackVolume(l.id));
    assert!((lane.points[1].value - vol_to_norm(0.5)).abs() < 1e-3);
    let _ = std::fs::remove_dir_all(&tmp);
}

/// Damaged and hostile files are refused, and the open project stays.
#[test]
fn bad_files_leave_the_project_alone() {
    let tmp = dir("bad");
    let mut d = DawState::new();
    d.project.name = "mine".into();
    let bomb = r#"<?xml version="1.0"?><!DOCTYPE x [<!ENTITY a "aaaaaaaaaa"><!ENTITY b "&a;&a;&a;&a;">]><Project>&b;</Project>"#;
    let f = tmp.join("x.dawproject");
    for xml in [bomb, "<Project", "<Other/>", ""] {
        zip_of(&f, xml, &[]);
        assert!(open(&mut d, &f, None).is_err());
    }
    std::fs::write(&f, b"PK not a zip").unwrap();
    assert!(open(&mut d, &f, None).is_err());
    let g = tmp.join("x.als");
    for b in [&b"\x1f\x8b broken"[..], b"<Ableton/>", b"<Ableton><LiveSet/></Ableton>", b"\xff\xfe"] {
        std::fs::write(&g, b).unwrap();
        assert!(open(&mut d, &g, None).is_err());
    }
    assert_eq!(d.project.name, "mine");
    // numbers that make no sense, loops without end, clips that hold themselves
    let mut deep = String::new();
    (0..200).for_each(|i| deep += &format!(r#"<Clips><Clip time="0" duration="1e300" playStart="0" loopStart="0" loopEnd="0.001" name="{i}">"#));
    deep += r#"<Notes><Note time="nan" duration="-1" channel="0" key="999"/></Notes>"#;
    (0..200).for_each(|_| deep += "</Clip></Clips>");
    let xml = format!(r#"<Project><Transport><Tempo value="1e99"/></Transport><Structure><Track id="t" contentType="notes"><Channel id="c" destination="c"><Pan min="1" max="1" value="NaN"/><Volume value="inf"/><Sends><Send destination="c"><Volume value="1"/></Send></Sends></Channel></Track></Structure>
<Arrangement><Lanes timeUnit="beats"><Lanes track="t"><Clips><Clip time="0" duration="4" reference="me" id="me"/><Clip time="-1e18" duration="1e18"><Audio><File path="../../etc/passwd"/></Audio></Clip></Clips>{deep}</Lanes></Lanes></Arrangement></Project>"#);
    zip_of(&f, &xml, &[]);
    let t = std::time::Instant::now();
    open(&mut d, &f, None).unwrap();
    assert!(t.elapsed().as_secs() < 20, "{:?}", t.elapsed());
    assert!(d.project.bpm <= 999.0 && d.project.tracks[0].volume.is_finite());
    d.project.snapshot();
    let _ = std::fs::remove_dir_all(&tmp);
}

fn auto(name: &str, v: impl std::fmt::Display, id: u32) -> String {
    format!(r#"<{name}><Manual Value="{v}"/><AutomationTarget Id="{id}"/></{name}>"#)
}
fn mixer(vol: f64, sends: &str, id: u32) -> String {
    format!(r#"<Mixer><Sends>{sends}</Sends><Speaker><Manual Value="true"/></Speaker><SoloSink Value="false"/>{}{}</Mixer>"#, auto("Pan", 0, id), auto("Volume", vol, id + 1))
}
fn live_track(kind: &str, id: u32, name: &str, group: i32, mix: &str, seq: &str, devices: &str, env: &str) -> String {
    format!(r#"<{kind} Id="{id}"><Name><EffectiveName Value="{name}"/><UserName Value=""/></Name><Color Value="14"/><TrackGroupId Value="{group}"/><AutomationEnvelopes><Envelopes>{env}</Envelopes></AutomationEnvelopes><DeviceChain>{mix}<MainSequencer>{seq}</MainSequencer><DeviceChain><Devices>{devices}</Devices></DeviceChain></DeviceChain></{kind}>"#)
}
fn looped(a: f64, b: f64, rel: f64, on: bool) -> String {
    format!(r#"<Loop><LoopStart Value="{a}"/><LoopEnd Value="{b}"/><StartRelative Value="{rel}"/><LoopOn Value="{on}"/><OutMarker Value="{b}"/></Loop>"#)
}
fn midi_clip(start: f64, end: f64, lp: &str, notes: &[(u8, f64)]) -> String {
    let keys: String = notes.iter().map(|(k, t)| format!(r#"<KeyTrack Id="0"><Notes><MidiNoteEvent Time="{t}" Duration="0.5" Velocity="90" OffVelocity="64" IsEnabled="true" NoteId="1"/><MidiNoteEvent Time="{t}" Duration="0.5" Velocity="90" IsEnabled="false"/></Notes><MidiKey Value="{k}"/></KeyTrack>"#)).collect();
    format!(r#"<MidiClip Id="0" Time="{start}"><CurrentStart Value="{start}"/><CurrentEnd Value="{end}"/>{lp}<Name Value="part"/><Disabled Value="false"/><Notes><KeyTracks>{keys}</KeyTracks></Notes></MidiClip>"#)
}
fn sample_ref(file: &str, frames: usize) -> String {
    format!(r#"<SampleRef><FileRef><RelativePath Value="Samples/{file}"/><Path Value="C:\Somewhere\Else\{file}"/></FileRef><DefaultDuration Value="{frames}"/><DefaultSampleRate Value="48000"/></SampleRef>"#)
}
fn simpler(part: &str, more: &str) -> String {
    format!(r#"<OriginalSimpler Id="0"><On><Manual Value="true"/></On><Player><MultiSampleMap><SampleParts><MultiSamplePart Id="0">{part}</MultiSamplePart></SampleParts></MultiSampleMap></Player>{more}</OriginalSimpler>"#)
}

/// A Live 12 set, hand-written: no set saved by Live is part of the tests.
#[test]
fn live_set() {
    let tmp = dir("live");
    std::fs::create_dir_all(tmp.join("Samples")).unwrap();
    wav(&tmp.join("Samples/tone.wav"), &tone(440.0, 2.0, 48_000));
    let frames = 96_000;
    let s = sample_ref("tone.wav", frames);
    let events = |t: &str, id: u32, ev: &str| format!(r#"<AutomationEnvelope Id="0"><EnvelopeTarget><PointeeId Value="{id}"/></EnvelopeTarget><Automation><Events>{}</Events></Automation></AutomationEnvelope>"#, ev.replace('@', t));
    let arr = |x: &str, kind: &str| format!("<{kind}><ArrangerAutomation><Events>{x}</Events></ArrangerAutomation></{kind}>");
    let audio_clip = |start: f64, end: f64, lp: &str, more: &str| format!(r#"<AudioClip Id="0" Time="{start}"><CurrentStart Value="{start}"/><CurrentEnd Value="{end}"/>{lp}<Name Value="a"/>{s}<SampleVolume Value="0.5"/>{more}</AudioClip>"#);
    // 2 s of sound over 8 beats at 120 bpm: half speed; then unwarped and an octave up
    let warps = r#"<IsWarped Value="true"/><WarpMode Value="4"/><WarpMarkers><WarpMarker Id="0" SecTime="0" BeatTime="0"/><WarpMarker Id="1" SecTime="2" BeatTime="8"/></WarpMarkers>"#;
    let clips = audio_clip(0.0, 16.0, &looped(0.0, 8.0, 4.0, true), warps) + &audio_clip(20.0, 22.0, &looped(0.0, 2.0, 0.0, false), r#"<IsWarped Value="false"/><PitchCoarse Value="12"/>"#);
    let slot = format!(r#"<ClipSlotList><ClipSlot Id="0"><ClipSlot><Value/></ClipSlot></ClipSlot><ClipSlot Id="1"><ClipSlot><Value>{}</Value></ClipSlot></ClipSlot></ClipSlotList>"#, midi_clip(0.0, 4.0, &looped(0.0, 4.0, 0.0, true), &[(60, 0.0)]));
    let env = r#"<VolumeAndPan><Envelope><AttackTime><Manual Value="5"/></AttackTime><SustainLevel><Manual Value="0.5"/></SustainLevel><ReleaseTime><Manual Value="80"/></ReleaseTime></Envelope><Volume><Manual Value="-12"/></Volume></VolumeAndPan>"#;
    let keys = simpler(&format!(r#"{s}<RootKey Value="69"/><SampleStart Value="0"/><SampleEnd Value="48000"/><KeyRange><Min Value="0"/><Max Value="127"/></KeyRange>"#), env);
    let pad = |key: u8| format!(r#"<DrumBranch Id="0"><DeviceChain><MidiToAudioDeviceChain Id="0"><Devices>{}</Devices></MidiToAudioDeviceChain></DeviceChain><BranchInfo><ReceivingNote Value="{}"/><SendingNote Value="60"/></BranchInfo><MixerDevice><Volume><Manual Value="0.5"/></Volume></MixerDevice></DrumBranch>"#, simpler(&format!(r#"{s}<RootKey Value="60"/>"#), ""), 128 - key as i32);
    let drums = format!(r#"<DrumGroupDevice Id="0"><On><Manual Value="true"/></On><Branches>{}{}</Branches></DrumGroupDevice>"#, pad(36), pad(38));
    let slices = simpler(&format!(r#"{s}<RootKey Value="60"/><SlicingStyle Value="0"/><SlicePoints><SlicePoint TimeInSeconds="0"/><SlicePoint TimeInSeconds="1"/></SlicePoints>"#), r#"<Globals><PlaybackMode Value="2"/></Globals>"#);
    let eq = format!(r#"<Eq8 Id="0"><On><Manual Value="true"/></On><Bands.0><ParameterA><IsOn><Manual Value="true"/></IsOn><Mode><Manual Value="3"/></Mode>{}<Gain><Manual Value="6"/></Gain><Q><Manual Value="1"/></Q></ParameterA></Bands.0></Eq8><Operator/>"#, auto("Freq", 500, 40));
    let send = r#"<TrackSendHolder Id="0"><Send><Manual Value="0.25"/></Send></TrackSendHolder>"#;
    let tracks = [
        live_track("GroupTrack", 1, "Band", -1, &mixer(1.0, "", 10), "", "", ""),
        live_track("MidiTrack", 2, "Keys", 1, &mixer(0.5, send, 12), &(arr(&midi_clip(4.0, 13.0, &looped(0.0, 4.0, 1.0, true), &[(69, 1.0), (72, 3.0)]), "ClipTimeable") + &slot), &keys, &events("FloatEvent", 13, r#"<@ Id="0" Time="-63072000" Value="0.5"/><@ Id="1" Time="4" Value="0.5"/><@ Id="2" Time="8" Value="1" CurveControl1X="0.2" CurveControl1Y="0.1" CurveControl2X="0.5" CurveControl2Y="0.9"/><@ Id="3" Time="9" Value="0"/>"#)),
        live_track("AudioTrack", 3, "Tones", -1, &mixer(1.0, "", 14), &arr(&clips, "Sample"), &eq, &events("FloatEvent", 40, r#"<@ Time="-63072000" Value="500"/><@ Time="4" Value="5000"/>"#)),
        live_track("MidiTrack", 4, "Drums", -1, &mixer(1.0, "", 16), &arr(&midi_clip(0.0, 4.0, &looped(0.0, 4.0, 0.0, false), &[(36, 0.0), (38, 1.0)]), "ClipTimeable"), &drums, ""),
        live_track("MidiTrack", 5, "Slices", -1, &mixer(1.0, "", 18), &arr(&midi_clip(0.0, 4.0, &looped(0.0, 4.0, 0.0, false), &[(36, 0.0), (37, 1.0)]), "ClipTimeable"), &slices, ""),
        live_track("ReturnTrack", 6, "Room", -1, &mixer(1.0, "", 20), "", "", ""),
    ]
    .concat();
    let main = format!(r#"<MainTrack><AutomationEnvelopes><Envelopes>{}</Envelopes></AutomationEnvelopes><DeviceChain><Mixer>{}{}<Volume><Manual Value="0.8"/></Volume></Mixer></DeviceChain></MainTrack>"#, events("FloatEvent", 31, r#"<@ Time="-63072000" Value="120"/><@ Time="32" Value="120"/><@ Time="32" Value="90"/>"#), auto("Tempo", 120, 31), auto("TimeSignature", 200, 32));
    let xml = format!(r#"<?xml version="1.0" encoding="UTF-8"?><Ableton MajorVersion="5" MinorVersion="12.0_12000"><LiveSet><Tracks>{tracks}</Tracks>{main}<SendsPre><SendPreBool Id="0" Value="true"/></SendsPre><Scenes><Scene Id="0"><Name Value="Intro"/></Scene><Scene Id="1"><Name Value=""/></Scene></Scenes><Locators><Locators><Locator Id="0"><Time Value="8"/><Name Value="Chorus"/></Locator></Locators></Locators><Transport><LoopOn Value="true"/><LoopStart Value="8"/><LoopLength Value="4"/></Transport></LiveSet></Ableton>"#);
    let f = tmp.join("Set.als");
    let mut gz = flate2::write::GzEncoder::new(std::fs::File::create(&f).unwrap(), Default::default());
    gz.write_all(xml.as_bytes()).unwrap();
    gz.finish().unwrap();

    let mut d = DawState::new();
    let w = open(&mut d, &f, None).unwrap();
    assert_eq!(w, ["not brought over: Operator"]);
    let p = &d.project;
    assert_eq!((p.bpm, p.beats_per_bar, p.master_volume), (120.0, 3, 0.8));
    let t = p.tempo();
    assert_eq!((t.bpm(31.9), t.bpm(33.0)), (120.0, 90.0));
    assert_eq!((p.markers[0].beat, p.markers[0].name.as_str(), p.loop_on, p.loop_start, p.loop_end), (8.0, "Chorus", true, 8.0, 12.0));
    let keys = track(&d, "Keys");
    assert_eq!((keys.parent, keys.volume), (Some(track(&d, "Band").id), 0.5));
    assert!(keys.sends.len() == 1 && keys.sends[0].to == track(&d, "Room").id && keys.sends[0].pre);
    assert_eq!(keys.clips.iter().map(|c| (c.start, c.len, c.offset)).collect::<Vec<_>>(), [(4.0, 3.0, 1.0), (7.0, 4.0, 0.0), (11.0, 2.0, 0.0)]);
    // (a note that is switched off stays out)
    assert_eq!(midi(&keys.clips[0]).iter().map(|n| (n.key, n.start, n.vel)).collect::<Vec<_>>(), [(69, 1.0, 90), (72, 3.0, 90)]);
    assert!(keys.slots[1].is_some() && p.session.scenes[0].name == "Intro" && p.session.scenes[1].name == "Scene 2");
    let s = &keys.instruments[0].sampler().unwrap().settings;
    assert_eq!((s.root, s.end, s.attack_ms, s.sustain, s.release_ms, s.loop_mode), (69.0, 0.5, 5.0, 0.5, 80.0, LoopMode::Off));
    assert!((s.volume_db + 12.0).abs() < 1e-6);
    let tones = track(&d, "Tones");
    let at: Vec<(f64, f64)> = tones.clips.iter().map(|c| (c.start, (c.len * 100.0).round() / 100.0)).collect();
    assert_eq!(at, [(0.0, 4.0), (4.0, 8.0), (12.0, 4.0), (20.0, 2.0)]);
    let (a, b) = (audio(&tones.clips[1]), audio(&tones.clips[3]));
    assert!((hz(&a.buf) - 440.0).abs() < 3.0 && (hz(&b.buf) - 880.0).abs() < 5.0, "{} {}", hz(&a.buf), hz(&b.buf));
    assert!((a.buf.duration_secs() - 4.0).abs() < 0.3 && a.gain == 0.5);
    let sh = tones.fx[0].builtin.clone().unwrap();
    assert_eq!((sh.get(param_index(sh.desc, "1 Freq").unwrap()), sh.get(param_index(sh.desc, "1 Gain").unwrap())), (500.0, 6.0));
    let lane = |t: Target| p.automation.lanes.iter().find(|l| l.target == t).unwrap();
    let v = lane(Target::TrackVolume(keys.id));
    assert_eq!(v.points.iter().map(|p| p.beat).collect::<Vec<_>>(), [0.0, 4.0, 8.0, 9.0]);
    assert_eq!(v.points[2].ease, crate::video::model::Ease::Curve([200, 100, 500, 900]));
    let i = param_index(sh.desc, "1 Freq").unwrap();
    let e = lane(Target::Param { track: Some(tones.id), plugin: tones.fx[0].id, index: i as u32 });
    assert!((builtin::from_norm(&sh.desc.params[i], e.points[1].value as f64) - 5000.0).abs() < 5.0);
    let drums = track(&d, "Drums");
    assert_eq!(drums.instruments.iter().map(|s| (s.key_lo, s.key_hi, s.transpose, s.volume)).collect::<Vec<_>>(), [(36, 36, 24, 0.5), (38, 38, 22, 0.5)]);
    let sl = track(&d, "Slices");
    assert_eq!(sl.instruments[0].sampler().unwrap().settings.syllables.len(), 2);
    assert_eq!(midi(&sl.clips[0]).iter().map(|n| (n.key, n.syl)).collect::<Vec<_>>(), [(60, 1), (60, 2)]);
    // it plays: both pads and both slices
    let out = render(&d);
    assert!(out.channels[0].iter().any(|v| v.abs() > 0.05) && out.channels[0].iter().all(|v| v.is_finite()));
    let _ = std::fs::remove_dir_all(&tmp);
}

/// An effect of an XLETH project with its settings.
fn xleth_effect(id: i64, kind: &str, instance: &str, set: &[(&str, f64)]) -> serde_json::Value {
    use base64::Engine;
    let xml = format!("<STATE>{}</STATE>", set.iter().map(|(k, v)| format!("<PARAM id=\"{k}\" value=\"{v}\"/>")).collect::<String>());
    let mut d = b"VC2!".to_vec();
    d.extend((xml.len() as u32).to_le_bytes());
    d.extend(xml.as_bytes());
    d.push(0);
    serde_json::json!({ "nodeId": id, "pluginId": kind, "effectInstanceId": instance, "bypassed": false, "state": base64::engine::general_purpose::STANDARD.encode(d) })
}

fn xleth_song() -> serde_json::Value {
    let slot = |root: i64| serde_json::json!({ "rootNote": root, "pitchEngine": 0, "volume": 1.0 });
    let look = |a: &str, b: &str| serde_json::json!({ "enabled": true, "states": [{ "orientation": a }, { "orientation": b }], "modifier": { "type": "every-note" }, "startStateIndex": 1 });
    serde_json::json!({
        "xleth_version": 11, "project_name": "Small", "bpm": 120, "time_signature": [3, 4], "sample_rate": 48000,
        "video_width": 1280, "video_height": 720, "video_fps": 30,
        "sources": [{ "id": 1, "filePath": "C:\\somewhere\\else\\film.wav", "hasVideo": false }],
        "regions": [
            // a second of 440 Hz, then a second of 660 Hz
            { "id": 1, "name": "low", "sourceId": 1, "startTime": 0.0, "endTime": 1.0, "slots": [slot(69)], "crossfadeEnabled": true },
            { "id": 2, "name": "high", "sourceId": 1, "startTime": 1.0, "endTime": 2.0, "slots": [slot(76), slot(76)] },
        ],
        "tracks": [
            { "id": 1, "name": "cuts", "type": "Clip", "order": 0, "volume": 1.0, "pan": 0.0, "videoFlipConfig": look("none", "horizontal"), "outputRoute": { "targetTrackId": 3 },
              "sidechainRoutes": [{ "targetTrackId": 2, "targetEffectInstanceId": "comp", "gain": 1.0, "enabled": true }] },
            { "id": 2, "name": "tune", "type": "Pattern", "order": 1, "volume": 0.5, "pan": -1.0, "stereoSpread": 0.5, "sends": [{ "targetTrackId": 3, "gain": 0.25, "preFader": true }] },
            { "id": 3, "name": "bus", "type": "Clip", "order": 2, "videoHidden": true },
            { "id": 4, "name": "tune again", "type": "Pattern", "order": 3, "cloneOf": 2, "cloneKind": "Voice" },
        ],
        "clips": [
            { "trackId": 1, "regionId": 1, "positionTicks": 0, "durationTicks": 960, "velocity": 1.0 },
            { "trackId": 1, "regionId": 1, "positionTicks": 1920, "durationTicks": 960, "velocity": 0.5, "stretchRatio": 2.0 },
            { "trackId": 1, "regionId": 2, "positionTicks": 3840, "durationTicks": 960, "velocity": 1.0, "pitchOffset": -12, "reversed": true, "regionOffsetTicks": 480 },
            { "trackId": 1, "regionId": 99, "positionTicks": 0, "durationTicks": 960 },
        ],
        "patterns": [
            { "id": 1, "name": "a", "regionId": 1, "lengthTicks": 1920, "notes": [
                { "positionTicks": 0, "durationTicks": 960, "pitch": 69, "velocity": 1.0 },
                { "positionTicks": 960, "durationTicks": 480, "pitch": 81, "velocity": 0.5 },
                { "positionTicks": 0, "durationTicks": 960, "pitch": 70, "isSlide": true } ] },
            { "id": 2, "name": "b", "regionId": 2, "lengthTicks": 960, "notes": [{ "positionTicks": 0, "durationTicks": 960, "pitch": 76, "velocity": 1.0 }] },
        ],
        "patternBlocks": [
            { "trackId": 2, "patternId": 1, "positionTicks": 0, "durationTicks": 3840, "offsetTicks": 0, "loopEnabled": true },
            { "trackId": 2, "patternId": 2, "positionTicks": 5760, "durationTicks": 960, "offsetTicks": 0 },
        ],
        "effectChains": {
            "1": { "nodes": [xleth_effect(4, "limiter", "lim", &[("ceiling", -3.0)]), xleth_effect(3, "xletheq", "eq", &[("b0_type", 4.0), ("b0_freq", 100.0), ("b0_enabled", 1.0), ("b1_freq", 3000.0), ("b1_gain", 6.0), ("b1_enabled", 1.0), ("b2_freq", 50.0), ("b2_enabled", 0.0)])],
                   "connections": [{ "source": 1, "dest": 3 }, { "source": 3, "dest": 4 }, { "source": 4, "dest": 2 }] },
            "2": { "nodes": [xleth_effect(3, "compressor", "comp", &[("threshold", -30.0), ("sc_external", 1.0)]), xleth_effect(4, "no such thing", "x", &[])],
                   "connections": [{ "source": 1, "dest": 3 }, { "source": 3, "dest": 4 }, { "source": 4, "dest": 2 }] },
        },
        "gridLayout": { "activeSnapshotId": "one", "defaultSnapshotId": "one", "snapshots": [
            { "id": "two", "name": "Other", "columns": 1, "rows": 1, "fullscreenLayers": [{ "trackId": 1, "placement": "front" }] },
            { "id": "one", "name": "First", "columns": 2, "rows": 2, "gapScale": 0.1, "slots": [{ "trackId": 1, "gridX": 8, "gridY": 0, "spanX": 8, "spanY": 8 }],
              "fullscreenLayers": [{ "trackId": 4, "placement": "front", "box": [0.0, 0.5, 0.5, 0.5], "opacity": 0.5 }, { "trackId": 2, "placement": "behind" }, { "trackId": 3, "placement": "front" }] },
        ], "cues": [{ "tick": 2880, "snapshotId": "two", "transition": { "enabled": true, "type": "dissolve", "startOffsetTicks": -480, "endOffsetTicks": 0 } }] },
    })
}

fn xleth_open(name: &str, j: &serde_json::Value) -> (PathBuf, DawState, Vec<String>) {
    let tmp = dir(name);
    std::fs::create_dir_all(tmp.join("media")).unwrap();
    let (mut a, b) = (tone(440.0, 1.0, 48_000), tone(660.0, 1.0, 48_000));
    a.channels[0].extend(&b.channels[0]);
    wav(&tmp.join("media/film.wav"), &a);
    let file = tmp.join("project.json");
    std::fs::write(&file, serde_json::to_string(j).unwrap()).unwrap();
    assert!(kind(&file).is_some());
    let mut d = DawState::new();
    let w = open(&mut d, &file, None).unwrap();
    (tmp, d, w)
}

/// Only what the project says flips a picture: nothing by itself, never two things at once.
#[test]
fn xleth_flips_once() {
    use crate::video::model::FlipMode;
    let flips = |enabled: bool, start: i64, modifier: serde_json::Value| {
        let mut j = xleth_song();
        j["tracks"][0]["videoFlipConfig"] = serde_json::json!({ "enabled": enabled, "states": [{ "orientation": "none" }, { "orientation": "horizontal" }], "modifier": modifier, "startStateIndex": start });
        let (tmp, d, w) = xleth_open("xleth_flips", &j);
        let _ = std::fs::remove_dir_all(&tmp);
        // (a track that says nothing of flips has none)
        assert_eq!(track(&d, "tune").video.flip, FlipMode::Off);
        let v = &track(&d, "cuts").video;
        let look = v.fx.iter().find(|f| f.kind == crate::video::fx::VideoFxType::Rhythm).map(|f| (f.p(0), f.p(1), f.p(4)));
        (v.flip, look, w.iter().any(|w| w.contains("a track's flips")))
    };
    let on = |kind: &str| serde_json::json!({ "type": kind, "config": {} });
    let beats = |n: i64, unit: &str| serde_json::json!({ "type": "every-n-beats", "config": { "n": n, "subdivision": unit } });
    assert_eq!(flips(false, 0, on("every-note")), (FlipMode::Off, None, false));
    assert_eq!(flips(true, 0, on("every-note")), (FlipMode::Off, Some((0.0, 0.0, 0.0)), false));
    assert_eq!(flips(true, 1, on("new-note")), (FlipMode::Off, Some((0.0, 1.0, 1.0)), false));
    // (a start past the last one is the last one)
    assert_eq!(flips(true, 2, on("every-note")), (FlipMode::Off, Some((0.0, 0.0, 1.0)), false));
    assert_eq!(flips(true, 0, beats(1, "beat")), (FlipMode::ByBeat, None, false));
    assert_eq!(flips(true, 0, beats(1, "bar")), (FlipMode::ByBar, None, false));
    // what there is nothing for is said, not guessed
    assert_eq!(flips(true, 0, beats(2, "beat")), (FlipMode::Off, None, true));
}

/// A hand-written XLETH project: its sound, routing, effects and picture.
#[test]
fn xleth_project() {
    let (tmp, mut d, w) = xleth_open("xleth", &xleth_song());
    let w = w.join("; ");
    for said in ["a clip without its region", "a slide note", "no such thing"] {
        assert!(w.contains(said), "{said}: {w}");
    }
    let p = &d.project;
    assert_eq!((p.name.as_str(), p.bpm, p.beats_per_bar), ("Small", 120.0, 3));
    let (cuts, tune, bus) = (track(&d, "cuts"), track(&d, "tune"), track(&d, "bus"));
    assert_eq!((p.tracks.len(), bus.kind, cuts.parent), (3, TrackKind::Group, Some(bus.id)));

    // ---- clips: each has its own part of the source, stretched, turned round, in its place
    assert_eq!(cuts.clips.iter().map(|c| (c.start, c.len)).collect::<Vec<_>>(), [(0.0, 1.0), (2.0, 1.0), (4.0, 1.0)]);
    let heard = |c: &Clip| {
        let a = audio(c);
        let n = (d.engine.sample_rate() as f64 * 0.5) as usize;
        let part = a.buf.channels[0][a.offset..(a.offset + n).min(a.buf.len())].to_vec();
        hz(&AudioBuf::from_channels(vec![part], a.buf.sample_rate))
    };
    let near = |a: f32, b: f32| assert!((a / b).log2().abs() * 1200.0 < 15.0, "{a} {b}");
    near(heard(&cuts.clips[0]), 440.0);
    near(heard(&cuts.clips[1]), 440.0);
    near(heard(&cuts.clips[2]), 330.0);
    assert!((audio(&cuts.clips[1]).buf.len() as f64 / audio(&cuts.clips[1]).buf.sample_rate as f64 - 2.0).abs() < 0.05);
    assert_eq!(audio(&cuts.clips[1]).gain, 0.5);
    // half a beat (0.25 s) of the region cut off, 0.5 s played, backwards: 0.25 s from the end
    let a = audio(&cuts.clips[2]);
    assert!((a.offset as f64 / a.buf.sample_rate as f64 - 0.25).abs() < 0.01, "{}", a.offset);

    // ---- patterns: one instrument for two regions, passes of a loop linked
    let notes: Vec<(f64, u8, u8)> = tune.clips.iter().flat_map(|c| c.played_notes().iter().map(|n| (c.start + n.start, n.key, n.sub)).collect::<Vec<_>>()).collect();
    assert_eq!(notes, [(0.0, 69, 0), (1.0, 81, 0), (2.0, 69, 0), (3.0, 81, 0), (6.0, 76, 1)]);
    assert!(tune.clips[0].pattern != 0 && tune.clips[0].pattern == tune.clips[1].pattern);

    // one region stops with its notes, the other plays to its end
    let main = tune.instruments[0].sampler().unwrap();
    assert_eq!([0, 1].map(|u| main.unit(u).unwrap().settings.one_shot), [false, true]);

    // ---- routing
    assert_eq!((tune.sends.len(), tune.sends[0].to, tune.sends[0].amount, tune.sends[0].pre), (1, bus.id, 0.25, true));
    assert_eq!(tune.pan, -1.0);
    assert!((cuts.volume - std::f32::consts::FRAC_1_SQRT_2).abs() < 1e-4 && (tune.volume - 0.5).abs() < 1e-4);

    // ---- effects: in the order they are wired
    let names = |t: &crate::daw::project::Track| t.fx.iter().map(|f| f.r.sub_id.clone().unwrap_or_default()).collect::<Vec<_>>();
    assert_eq!(names(cuts), ["karvus.eq", "karvus.limiter"]);
    assert_eq!(names(tune), ["karvus.compressor", "karvus.utility"]);
    assert_eq!(tune.fx[0].sidechain, Some(cuts.id));
    assert!(cuts.fx.iter().all(|f| f.sidechain.is_none()), "a mark is left");
    let set = |f: &PluginSlot, name: &str| {
        let s = f.builtin.as_ref().unwrap();
        s.get(param_index(s.desc, name).unwrap())
    };
    assert_eq!([set(&cuts.fx[0], "1 Type"), set(&cuts.fx[0], "1 Freq"), set(&cuts.fx[0], "2 Gain"), set(&cuts.fx[0], "3 On")].map(|v| v.round()), [3.0, 100.0, 6.0, 0.0]);
    assert_eq!(set(&cuts.fx[1], "Ceiling"), -3.0);

    // ---- picture: the layout in use first, layers from the back to the front
    let v = &p.video;
    assert_eq!((v.width, v.height, v.fps), (1280, 720, 30));
    assert_eq!(v.scenes.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["First", "Other"]);
    let cells = v.scenes[0].cells(1280.0, 720.0);
    let shown: Vec<(u64, u32)> = cells.iter().map(|c| c.slot.map(|s| (s.track, s.voice)).unwrap()).collect();
    assert_eq!(shown, [(tune.id, 1), (cuts.id, 0), (tune.id, 2)]);
    let right = |c: usize, want: [f32; 4]| cells[c].rect.iter().zip(want).for_each(|(a, b)| assert!((a - b).abs() < 0.6, "{:?} {want:?}", cells[c].rect));
    right(0, [0.0, 0.0, 1280.0, 720.0]);
    right(1, [672.0, 18.0, 1248.0, 342.0]);
    right(2, [0.0, 360.0, 640.0, 720.0]);
    assert_eq!(cells[2].alpha, 0.5);
    let c = &v.cues[0];
    assert_eq!((v.cues.len(), c.beat, c.scene, c.len, c.lead), (1, 3.0, v.scenes[1].id, 0.5, true));
    assert_eq!(c.transition, crate::video::model::Transition::Dissolve);
    assert!(v.film.tracks.is_empty());
    assert_eq!(cuts.video.fx.len(), 1);

    // ---- it sounds, the tune on the left
    let ids = (tune.id, cuts.id);
    d.settle();
    let out = render(&d);
    let sum = |c: usize| out.channels[c].iter().map(|v| v * v).sum::<f32>();
    assert!(sum(0) > 10.0 && sum(0) > sum(1) * 1.01, "{} {} in {} s", sum(0), sum(1), out.len() as f32 / out.sample_rate as f32);
    // the tune alone: its own notes, and one of the other region
    d.project.track_mut(ids.1).unwrap().mute = true;
    let out = render(&d);
    let heard = |beat: f64| {
        let (a, n) = (d.beat_to_sample(beat + 0.05) as usize, d.beat_to_sample(0.4) as usize);
        hz(&AudioBuf::from_channels(vec![out.channels[0][a..a + n].to_vec()], out.sample_rate))
    };
    near(heard(0.0), 440.0);
    near(heard(1.0), 880.0);
    near(heard(6.0), 660.0);
    d.project.track_mut(ids.1).unwrap().mute = false;
    // and it can be saved and opened
    let k = tmp.join("small.karvus");
    crate::daw::file::save(&d, &k).unwrap();
    let mut e = DawState::new();
    crate::daw::file::load(&mut e, &k).unwrap();
    assert_eq!(audio(&track(&e, "cuts").clips[2]).video_at, audio(&track(&d, "cuts").clips[2]).video_at);
    assert_eq!(e.project.video.scenes.len(), 2);
    let _ = std::fs::remove_dir_all(&tmp);
}

/// Its regions are samples in the project bin, by category, and what plays one stays with it.
#[test]
fn xleth_samples_in_the_bin() {
    let mut j = xleth_song();
    let r = j["regions"].as_array_mut().unwrap();
    r[0]["label"] = "HiHat".into();
    r[1]["label"] = "Pitch".into();
    let extra = |id: i64, name: &str, from: f64, to: f64, own: &str| serde_json::json!({ "id": id, "name": name, "sourceId": 1, "startTime": from, "endTime": to, "label": "Custom", "customLabelName": own });
    // nothing plays these: one is there all the same, one is gone, one is the first again
    r.push(extra(3, "", 0.5, 0.9, "Horn"));
    r.push(serde_json::json!({ "id": 4, "name": "lost", "label": "Kick", "sourceId": 9, "startTime": 0.0, "endTime": 1.0 }));
    r.push(extra(5, "again", 0.0, 1.0, "Horn"));
    let (tmp, mut d, w) = xleth_open("xleth_bin", &j);
    assert!(!w.join("; ").contains("lost"), "{w:?}");
    let s = d.project.samples.clone();
    assert_eq!(s.iter().map(|s| (s.name.as_str(), s.label.as_str(), s.root.map(|r| r.0))).collect::<Vec<_>>(), [("low", "Hi-hat", None), ("high", "Pitch", Some(76)), ("Horn 1", "Horn", None)]);
    assert_eq!(s[1].from.as_ref().map(|f| (f.start, f.len)), Some((1.0, 1.0)));
    // the clip and the sampler that play the first one change with it
    assert_eq!(d.project.uses_of(&s[0].buf), 2);
    let new = std::sync::Arc::new(tone(200.0, 1.0, d.engine.sample_rate()));
    assert_eq!(d.change_sample(s[0].id, new.clone(), None), Some(2));
    assert!((hz(&audio(&track(&d, "cuts").clips[0]).buf) - 200.0).abs() < 3.0);
    let _ = std::fs::remove_dir_all(&tmp);
}

/// Layers that move become clips of the film, with their keyframes.
#[test]
fn xleth_layers_move() {
    use crate::video::film::FilmKind;
    use crate::video::motion::Prop;
    let mut j = xleth_song();
    j["tracks"][1]["roam"] = serde_json::json!({ "base": { "offsetX": 0.1, "offsetY": 0.0, "scale": 2.0, "scaleLinked": true, "opacity": 1.0 },
        "keys": [{ "channel": "offsetX", "pos": 960, "value": 0.25, "interp": "Linear" }, { "channel": "offsetX", "pos": 0, "value": 0.0, "interp": "Hold" }, { "channel": "scale", "pos": 3840, "value": 1.0, "interp": "Bezier", "bez": [0.2, 0.0, 0.8, 1.0] }, { "channel": "cropLeft", "pos": 0, "value": 0.5 }] });
    let (tmp, d, w) = xleth_open("xleth_moves", &j);
    assert!(w.join("; ").contains("a keyframe of a crop"), "{w:?}");
    let tune = track(&d, "tune").id;
    let film = &d.project.video.film;
    assert_eq!(film.tracks.len(), 3);
    let c = &film.tracks[0].clips[0];
    assert!(matches!(c.kind, FilmKind::Notes { track, voice: 1, .. } if track == tune));
    // it shows until the other scene comes; its whole width is two screens, its middle a tenth to the right
    assert_eq!((c.start, c.len, c.place.w, c.place.h), (0.0, 3.0, 2.0, 2.0));
    assert!((c.x - 0.1).abs() < 1e-5 && c.y.abs() < 1e-5);
    let x: Vec<(f64, f32)> = c.keys[&Prop::X].iter().map(|k| (k.at, (k.v * 1000.0).round() / 1000.0)).collect();
    assert_eq!(x, [(0.0, 0.0), (1.0, 0.25)]);
    // half of the size it has
    assert_eq!(c.keys[&Prop::Scale][0].v, 0.5);
    assert_eq!(film.tracks[0].clips[1].start, 3.0);
    let _ = std::fs::remove_dir_all(&tmp);
}

/// Damaged projects and wild numbers do no harm; paths lead nowhere they shouldn't.
#[test]
fn xleth_bad_files() {
    use serde_json::{json, Value};
    let tmp = dir("xleth_bad");
    let file = tmp.join("project.json");
    let mut d = DawState::new();
    let before = crate::daw::file::fingerprint(&d);
    let good = serde_json::to_string(&xleth_song()).unwrap();
    for bad in ["{\"xleth_version\"", "{\"xleth_version\": 11}", "[\"xleth_version\"]", "{\"xleth_version\": 11, \"tracks\": 5}", &good[..good.len() / 2]] {
        std::fs::write(&file, bad).unwrap();
        assert!(open(&mut d, &file, None).is_err(), "{bad:.40}");
    }
    assert_eq!(crate::daw::file::fingerprint(&d), before);
    std::fs::write(&file, "{\"tracks\": []}").unwrap();
    assert!(kind(&file).is_none(), "any JSON file is taken");
    // every number wild in turn, then every value of the wrong kind
    fn change(v: &mut Value, to: &Value, numbers: bool) {
        match v {
            Value::Object(o) => o.iter_mut().filter(|(k, _)| !k.to_lowercase().ends_with("id") && *k != "xleth_version").for_each(|(_, v)| change(v, to, numbers)),
            Value::Array(a) => a.iter_mut().for_each(|v| change(v, to, numbers)),
            Value::Number(_) if numbers => *v = to.clone(),
            Value::String(_) | Value::Bool(_) if !numbers => *v = to.clone(),
            _ => {}
        }
    }
    for (to, numbers) in [(json!(-1e300), true), (json!(1e300), true), (json!(-1), true), (json!(0), true), (json!(1e9), true), (json!("x"), true), (json!(null), false), (json!([[]]), false), (json!("../../../etc/passwd"), false)] {
        let mut j = xleth_song();
        change(&mut j, &to, numbers);
        std::fs::write(&file, serde_json::to_string(&j).unwrap()).unwrap();
        let mut d = DawState::new();
        if open(&mut d, &file, None).is_ok() {
            assert!(d.project.song_end().is_finite() && d.project.bpm.is_finite(), "{to}");
            let _ = d.project.snapshot();
        }
    }
    // tracks that play into each other
    let mut j = xleth_song();
    j["tracks"][2]["outputRoute"] = json!({ "targetTrackId": 1 });
    std::fs::write(&file, serde_json::to_string(&j).unwrap()).unwrap();
    let mut d = DawState::new();
    let w = open(&mut d, &file, None).unwrap().join("; ");
    assert!(w.contains("a track's output"), "{w}");
    let _ = std::fs::remove_dir_all(&tmp);
}
