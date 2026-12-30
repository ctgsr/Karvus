//! One synth as several: each note goes to the copy that rested longest, so each has a pitch
//! bend, pressure and slide of its own. For synths that bend all their notes together and know
//! no MPE. The first copy is the one with the window; the others follow it.

use super::rawmidi::RawMidi;
use super::{Format, MidiEvent, ParamInfo, Plugin, Transport};
use anyhow::Result;

pub const MOST: u8 = 16;
/// Parameters looked at in one frame while the window is open.
const LOOK: usize = 96;
/// Seconds of nothing after which a copy without notes rests.
const REST: f64 = 4.0;

struct Copy {
    p: Box<dyn Plugin>,
    raw: RawMidi,
    ev: Vec<MidiEvent>,
    key: Option<u8>,
    /// When it last got a note or let one go.
    age: u64,
    quiet: usize,
}

#[derive(Default)]
pub struct Copies {
    all: Vec<Copy>,
    range: u8,
    age: u64,
    sr: f64,
    buf: [Vec<f32>; 2],
    /// The first one's parameters as the others have them, and where the look at them goes on.
    known: Vec<f64>,
    next: usize,
    /// Its window was open: the others get its whole state once it closes.
    opened: bool,
}

impl Copies {
    fn wrap(p: Box<dyn Plugin>) -> Copy {
        Copy { p, raw: RawMidi::default(), ev: Vec::with_capacity(256), key: None, age: 0, quiet: usize::MAX }
    }
    /// The number of copies there are.
    pub fn count(&self) -> u8 {
        self.all.len() as u8
    }
    pub fn range(&self) -> u8 {
        self.range
    }

    /// Main thread. Set how many `slot` is (1: the plugin alone again); `make` loads and
    /// activates one more. Those no longer used are given back, to be dropped here and not
    /// while the sound waits.
    pub fn set(slot: &super::SharedPlugin, count: u8, range: u8, sr: f64, mut make: impl FnMut() -> Result<Box<dyn Plugin>>) -> Result<Vec<Box<dyn Plugin>>> {
        let count = count.clamp(1, MOST) as usize;
        let (have, state) = {
            let mut g = slot.lock();
            let have = g.copies().map_or(1, |c| c.all.len());
            (have, if count > have { g.save_state() } else { None })
        };
        let mut new = Vec::new();
        for _ in have..count {
            let mut p = make()?;
            if let Some(s) = &state {
                p.load_state(s);
            }
            new.push(Self::wrap(p));
        }
        let mut gone = Vec::new();
        let mut g = slot.lock();
        if count == 1 {
            let last = g.copies().map(|c| std::mem::take(&mut c.all));
            if let Some(mut all) = last.filter(|a| !a.is_empty()) {
                let first = all.remove(0);
                gone.extend(all.into_iter().map(|c| c.p));
                *g = first.p;
            }
        } else {
            if g.copies().is_none() {
                let first = std::mem::replace(&mut *g, Box::new(Copies { sr, buf: [vec![0.0; super::BLOCK], vec![0.0; super::BLOCK]], ..Default::default() }));
                if let Some(c) = g.copies() {
                    c.all.push(Self::wrap(first));
                }
            }
            if let Some(c) = g.copies() {
                c.all.append(&mut new);
                gone.extend(c.all.drain(count..).map(|c| c.p));
                c.range = range.max(1);
                c.learn();
            }
        }
        drop(g);
        super::forget_caps(slot);
        Ok(gone)
    }

    fn first(&mut self) -> &mut dyn Plugin {
        &mut *self.all[0].p
    }
    fn learn(&mut self) {
        let n = self.first().param_count().min(20_000);
        self.known = (0..n).map(|i| self.first().param_info(i).map_or(0.0, |p| p.value)).collect();
        self.next = 0;
    }
    /// The others take over all of the first one's state.
    fn follow(&mut self) {
        if let Some(s) = self.first().save_state() {
            for c in &mut self.all[1..] {
                c.p.load_state(&s);
            }
        }
        self.learn();
    }

    /// Who gets which event.
    fn share_out(&mut self, events: &[MidiEvent]) {
        let of = |all: &[Copy], key: u8| all.iter().enumerate().filter(|c| c.1.key == Some(key)).max_by_key(|c| c.1.age).map(|c| c.0);
        for e in events {
            if e.is_note_on() {
                let i = (0..self.all.len()).min_by_key(|&i| (self.all[i].key.is_some(), self.all[i].age)).unwrap_or(0);
                self.age += 1;
                let c = &mut self.all[i];
                if let Some(k) = c.key {
                    c.ev.push(MidiEvent { offset: e.offset, status: 0x80, d1: k, d2: 64, tuning: 0 });
                }
                (c.key, c.age) = (Some(e.d1), self.age);
                c.ev.push(*e);
            } else if e.is_note_off() || e.is_tuning() || e.is_expr() || e.status & 0xF0 == 0xA0 {
                if let Some(i) = of(&self.all, e.d1) {
                    self.all[i].ev.push(*e);
                    if e.is_note_off() {
                        self.age += 1;
                        (self.all[i].key, self.all[i].age) = (None, self.age);
                    }
                }
            } else {
                let end = e.status & 0xF0 == 0xB0 && matches!(e.d1, 120 | 123);
                for c in &mut self.all {
                    c.ev.push(*e);
                    if end {
                        c.key = None;
                    }
                }
            }
        }
    }
}

impl Plugin for Copies {
    fn copies(&mut self) -> Option<&mut Copies> {
        Some(self)
    }
    fn note_pitch(&mut self) -> bool {
        true
    }
    fn name(&self) -> String {
        self.all[0].p.name()
    }
    fn format(&self) -> Format {
        self.all[0].p.format()
    }
    fn param_count(&mut self) -> usize {
        self.first().param_count()
    }
    fn param_info(&mut self, index: usize) -> Option<ParamInfo> {
        self.first().param_info(index)
    }
    fn set_param(&mut self, index: usize, normalized: f64) {
        for c in &mut self.all {
            c.p.set_param(index, normalized);
        }
        if let Some(k) = self.known.get_mut(index) {
            *k = normalized;
        }
    }
    fn param_text(&mut self, index: usize) -> String {
        self.first().param_text(index)
    }
    fn main_channels(&mut self) -> (usize, usize) {
        self.first().main_channels()
    }
    fn is_instrument(&mut self) -> bool {
        self.first().is_instrument()
    }
    fn activate(&mut self, sample_rate: f64, max_block: usize) -> Result<()> {
        self.sr = sample_rate;
        self.buf.iter_mut().for_each(|b| b.resize(max_block, 0.0));
        self.all.iter_mut().try_for_each(|c| c.p.activate(sample_rate, max_block))
    }
    fn deactivate(&mut self) {
        for c in &mut self.all {
            c.p.deactivate();
            (c.raw, c.key, c.quiet) = (RawMidi::default(), None, usize::MAX);
        }
    }
    fn clear(&mut self) {
        for c in &mut self.all {
            c.p.clear();
            (c.raw, c.key, c.quiet) = (RawMidi::default(), None, usize::MAX);
        }
    }
    fn is_active(&self) -> bool {
        self.all[0].p.is_active()
    }
    fn process_block(&mut self, input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        let [l, r] = output;
        let n = l.len();
        self.share_out(events);
        let rest = (self.sr * REST) as usize;
        let [bl, br] = &mut self.buf;
        for (i, c) in self.all.iter_mut().enumerate() {
            c.raw.convert(&mut c.ev, self.range as f64, false);
            if i == 0 {
                c.p.process_block(input, [&mut *l, &mut *r], &c.ev);
                c.ev.clear();
                continue;
            }
            if c.key.is_none() && c.ev.is_empty() && c.quiet > rest {
                continue;
            }
            let (bl, br) = (&mut bl[..n], &mut br[..n]);
            bl.fill(0.0);
            br.fill(0.0);
            c.p.process_block(input, [&mut *bl, &mut *br], &c.ev);
            c.ev.clear();
            let mut top = 0.0f32;
            for k in 0..n {
                l[k] += bl[k];
                r[k] += br[k];
                top = top.max(bl[k].abs()).max(br[k].abs());
            }
            c.quiet = if top > 1e-5 || c.key.is_some() { 0 } else { c.quiet.saturating_add(n) };
        }
    }
    fn latency(&mut self) -> usize {
        self.first().latency()
    }
    fn has_editor(&mut self) -> bool {
        self.first().has_editor()
    }
    fn open_editor(&mut self) -> Result<()> {
        self.first().open_editor()?;
        self.opened = true;
        Ok(())
    }
    fn close_editor(&mut self) {
        self.first().close_editor();
        if std::mem::take(&mut self.opened) {
            self.follow();
        }
    }
    fn editor_open(&self) -> bool {
        self.opened || self.all[0].p.editor_open()
    }
    fn idle(&mut self) {
        self.first().idle();
        if self.opened && !self.first().editor_open() {
            self.opened = false;
            return self.follow();
        }
        // what is turned in the window reaches the others
        for _ in 0..LOOK.min(self.known.len()) {
            let i = self.next;
            self.next = (i + 1) % self.known.len();
            let Some(v) = self.first().param_info(i).map(|p| p.value) else { continue };
            if (v - self.known[i]).abs() > 1e-7 {
                self.known[i] = v;
                self.all[1..].iter_mut().for_each(|c| c.p.set_param(i, v));
            }
        }
    }
    fn save_state(&mut self) -> Option<Vec<u8>> {
        self.first().save_state()
    }
    fn load_state(&mut self, data: &[u8]) -> bool {
        let ok = self.all.iter_mut().fold(true, |ok, c| c.p.load_state(data) && ok);
        self.learn();
        ok
    }
    fn load_program(&mut self, data: &[u8]) -> bool {
        let ok = self.all.iter_mut().fold(true, |ok, c| c.p.load_program(data) && ok);
        self.learn();
        ok
    }
    fn param_id(&mut self, index: usize) -> Option<u32> {
        self.first().param_id(index)
    }
    fn vst2_id(&self) -> Option<(i32, i32)> {
        self.all[0].p.vst2_id()
    }
    fn made_notes(&mut self, out: &mut Vec<MidiEvent>) {
        self.all.iter_mut().for_each(|c| c.p.made_notes(out));
    }
    fn set_transport(&mut self, t: &Transport) {
        self.all.iter_mut().for_each(|c| c.p.set_transport(t));
    }
    fn takes_sidechain(&self) -> bool {
        self.all[0].p.takes_sidechain()
    }
    fn set_sidechain(&mut self, key: Option<[&[f32]; 2]>) {
        self.all.iter_mut().for_each(|c| c.p.set_sidechain(key));
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::plugins::share;

    /// A synth with one pitch bend for all its notes (2 semitones), and one parameter: its level.
    #[derive(Default)]
    pub struct Plain {
        notes: Vec<(u8, f64)>,
        bend: f64,
        level: f64,
        sr: f64,
        pub open: bool,
    }

    impl Plugin for Plain {
        fn name(&self) -> String {
            "Plain".into()
        }
        fn format(&self) -> Format {
            Format::Vst2
        }
        fn param_count(&mut self) -> usize {
            1
        }
        fn param_info(&mut self, _: usize) -> Option<ParamInfo> {
            Some(ParamInfo { name: "Level".into(), value: self.level, default: 0.0, steps: 0 })
        }
        fn set_param(&mut self, _: usize, v: f64) {
            self.level = v;
        }
        fn param_text(&mut self, _: usize) -> String {
            String::new()
        }
        fn main_channels(&mut self) -> (usize, usize) {
            (0, 2)
        }
        fn is_instrument(&mut self) -> bool {
            true
        }
        fn activate(&mut self, sr: f64, _: usize) -> Result<()> {
            self.sr = sr;
            Ok(())
        }
        fn deactivate(&mut self) {}
        fn is_active(&self) -> bool {
            true
        }
        fn process_block(&mut self, _: [&[f32]; 2], out: [&mut [f32]; 2], events: &[MidiEvent]) {
            let [l, r] = out;
            for i in 0..l.len() {
                for e in events.iter().filter(|e| e.offset as usize == i) {
                    match e.status & 0xF0 {
                        0x90 => self.notes.push((e.d1, 0.0)),
                        0x80 => self.notes.retain(|n| n.0 != e.d1),
                        0xE0 => self.bend = ((e.d2 as f64 * 128.0 + e.d1 as f64) - 8192.0) / 8192.0 * 2.0,
                        _ => assert!(e.status < 0xF0),
                    }
                }
                let mut v = 0.0;
                for n in &mut self.notes {
                    n.1 += 440.0 * 2f64.powf((n.0 as f64 + self.bend - 69.0) / 12.0) / self.sr;
                    v += (n.1 * std::f64::consts::TAU).sin() * 0.1 * self.level;
                }
                (l[i], r[i]) = (v as f32, v as f32);
            }
        }
        fn latency(&mut self) -> usize {
            0
        }
        fn has_editor(&mut self) -> bool {
            true
        }
        fn open_editor(&mut self) -> Result<()> {
            self.open = true;
            Ok(())
        }
        fn close_editor(&mut self) {
            self.open = false;
        }
        fn editor_open(&self) -> bool {
            self.open
        }
        fn idle(&mut self) {}
        fn save_state(&mut self) -> Option<Vec<u8>> {
            Some(self.level.to_le_bytes().to_vec())
        }
        fn load_state(&mut self, d: &[u8]) -> bool {
            self.level = f64::from_le_bytes(d.try_into().unwrap());
            true
        }
    }

    pub fn plain(level: f64) -> Box<dyn Plugin> {
        Box::new(Plain { level, sr: 48_000.0, ..Default::default() })
    }

    /// How strong a pitch (a key, with a fraction) is in a sound.
    fn strength(x: &[f32], key: f64) -> f64 {
        let w = 440.0 * 2f64.powf((key - 69.0) / 12.0) * std::f64::consts::TAU / 48_000.0;
        let (mut a, mut b) = (0.0, 0.0);
        for (i, v) in x.iter().enumerate() {
            a += *v as f64 * (w * i as f64).cos();
            b += *v as f64 * (w * i as f64).sin();
        }
        a.hypot(b) * 2.0 / x.len() as f64
    }

    fn play(p: &super::super::SharedPlugin, ev: &[MidiEvent]) -> Vec<f32> {
        let z = [0.0f32; 512];
        let mut out = Vec::new();
        for b in 0..60 {
            let (mut l, mut r) = ([0.0f32; 512], [0.0f32; 512]);
            p.lock().process_block([&z, &z], [&mut l, &mut r], if b == 0 { ev } else { &[] });
            out.extend(l);
        }
        out
    }

    #[test]
    fn a_copy_for_each_note() {
        let p = share(plain(0.5));
        assert!(!crate::plugins::caps(&p).note_pitch);
        assert!(Copies::set(&p, 4, 2, 48_000.0, || Ok(plain(0.0))).unwrap().is_empty());
        let caps = crate::plugins::caps(&p);
        assert_eq!((caps.note_pitch, caps.copies), (true, (4, 2)));
        let on = |k| MidiEvent { offset: 0, status: 0x90, d1: k, d2: 100, tuning: 0 };
        // three notes, each off its key by an amount of its own
        let out = play(&p, &[on(60), MidiEvent::tuning(0, 60, 0.5), on(64), MidiEvent::tuning(0, 64, -0.3), on(67)]);
        for (key, there) in [(60.5, true), (63.7, true), (67.0, true), (60.0, false), (64.0, false), (67.5, false)] {
            let s = strength(&out, key);
            assert_eq!(s > 0.04, there, "{key}: {s}");
        }
        // turned in the window of the first: all follow, also what only its state says
        p.lock().open_editor().unwrap();
        p.lock().copies().unwrap().all[0].p.set_param(0, 1.0);
        p.lock().idle();
        let levels = |p: &super::super::SharedPlugin| p.lock().copies().unwrap().all.iter_mut().map(|c| c.p.param_info(0).unwrap().value).collect::<Vec<_>>();
        assert_eq!(levels(&p), [1.0; 4]);
        p.lock().copies().unwrap().all[0].p.set_param(0, 0.25);
        p.lock().close_editor();
        assert_eq!(levels(&p), [0.25; 4]);
        p.lock().set_param(0, 0.75);
        assert_eq!(levels(&p), [0.75; 4]);
        // fewer, and back to one: the same plugin
        assert_eq!(Copies::set(&p, 2, 2, 48_000.0, || unreachable!()).unwrap().len(), 2);
        assert_eq!(Copies::set(&p, 1, 2, 48_000.0, || unreachable!()).unwrap().len(), 1);
        assert!(p.lock().copies().is_none() && !crate::plugins::caps(&p).note_pitch);
        assert_eq!(p.lock().param_info(0).unwrap().value, 0.75);
        // one that can't be loaded: nothing changes
        assert!(Copies::set(&p, 3, 2, 48_000.0, || anyhow::bail!("gone")).is_err());
        assert!(p.lock().copies().is_none());
    }

    #[test]
    fn more_notes_than_copies() {
        let p = share(plain(0.5));
        Copies::set(&p, 2, 2, 48_000.0, || Ok(plain(0.5))).unwrap();
        let e = |status, k| MidiEvent { offset: 0, status, d1: k, d2: 100, tuning: 0 };
        let out = play(&p, &[e(0x90, 60), e(0x90, 64), e(0x90, 67)]);
        assert!(strength(&out, 60.0) < 0.005 && strength(&out, 64.0) > 0.04 && strength(&out, 67.0) > 0.04, "the oldest gives way");
        let out = play(&p, &[e(0x80, 60), e(0x80, 64), e(0x80, 67)]);
        assert!(out.iter().all(|v| *v == 0.0), "nothing hangs");
        play(&p, &[e(0x90, 60), e(0x90, 64)]);
        let out = play(&p, &[e(0xB0, 123), e(0x80, 60), e(0x80, 64)]);
        assert!(p.lock().copies().unwrap().all.iter().all(|c| c.key.is_none()));
        drop(out);
    }
}
