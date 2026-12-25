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
        data: ClipData::Audio(AudioClip { buf: buf.clone(), offset, gain: 0.5, path: None, video: None, moves: Default::default(), video_at: Default::default(), fade_in: Fade { len: 0.5, curve: 0.0 }, fade_out: Default::default() }),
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
