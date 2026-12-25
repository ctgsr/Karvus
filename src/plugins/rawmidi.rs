//! Tunings and expression for plugins without a pitch for single notes (VST2, LV2, most VST3):
//! pitch bend and controllers for all notes together, or MPE, a channel for each note.

use super::{Expr, MidiEvent};

/// Semitones of a note's pitch bend in MPE (the standard's own default).
const MPE_RANGE: f64 = 48.0;
/// Samples the switch to MPE takes.
const SETUP: u32 = 8;
/// The channels of notes: 2 to 16. The first is for what goes to all.
const NOTES: usize = 15;

/// Bend, pressure, slide and pan as they were last sent on a channel.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Sent {
    bend: f64,
    expr: [u8; 3],
}

impl Default for Sent {
    fn default() -> Self {
        Self { bend: 0.0, expr: Expr::ALL.map(midi_default) }
    }
}

fn midi_default(e: Expr) -> u8 {
    match e {
        Expr::Pressure => 0,
        Expr::Slide | Expr::Pan => 64,
    }
}

fn midi_value(e: Expr, v: f64) -> u8 {
    let v = if e == Expr::Pan { v * 0.5 + 0.5 } else { v };
    (v.clamp(0.0, 1.0) * 127.0).round() as u8
}

#[derive(Clone, Copy, Debug, Default)]
struct Chan {
    key: Option<u8>,
    /// When it was last given to a note or let go.
    age: u64,
    sent: Sent,
}

/// What one plugin was told last.
#[derive(Debug, Default)]
pub struct RawMidi {
    all: Sent,
    mpe: Option<[Chan; NOTES]>,
    age: u64,
}

fn midi(offset: u32, status: u8, d1: u8, d2: u8) -> MidiEvent {
    MidiEvent { offset, status, d1, d2, tuning: 0 }
}

fn control(out: &mut Vec<MidiEvent>, offset: u32, ch: u8, e: Expr, v: u8) {
    out.push(match e {
        // (a channel's pressure: in MPE a channel is a note)
        Expr::Pressure => midi(offset, 0xD0 | ch, v, 0),
        Expr::Slide => midi(offset, 0xB0 | ch, 74, v),
        Expr::Pan => midi(offset, 0xB0 | ch, 10, v),
    });
}

fn bend_on(offset: u32, ch: u8, amount: f64) -> MidiEvent {
    let e = MidiEvent::pitch_bend(offset, amount);
    MidiEvent { status: e.status | ch, ..e }
}

impl RawMidi {
    /// Turn the tunings and expression in `ev` into MIDI. `range`: the plugin's own pitch
    /// bend range in semitones.
    pub fn convert(&mut self, ev: &mut Vec<MidiEvent>, range: f64, mpe: bool) {
        if mpe != self.mpe.is_some() {
            self.switch(ev, mpe);
        }
        if mpe {
            return self.to_channels(ev);
        }
        let news = |e: &MidiEvent| e.is_tuning() || e.is_expr() || (e.is_note_on() && self.all != Sent::default());
        if !ev.iter().any(news) {
            return;
        }
        let mut out = Vec::with_capacity(ev.len() + 4);
        for e in ev.iter() {
            if e.is_tuning() {
                let v = (e.semitones() / range).clamp(-1.0, 1.0);
                if (v - self.all.bend).abs() > 1e-5 {
                    self.all.bend = v;
                    out.push(MidiEvent::pitch_bend(e.offset, v));
                }
            } else if let Some((x, v)) = e.expr_info() {
                let v = midi_value(x, v);
                if x == Expr::Pressure {
                    // (of this key; it starts at none again with the next note)
                    out.push(midi(e.offset, 0xA0, e.d1, v));
                } else if self.all.expr[x as usize] != v {
                    self.all.expr[x as usize] = v;
                    control(&mut out, e.offset, 0, x, v);
                }
            } else {
                if e.is_note_on() {
                    if self.all.bend != 0.0 {
                        self.all.bend = 0.0;
                        out.push(MidiEvent::pitch_bend(e.offset, 0.0));
                    }
                    for x in [Expr::Slide, Expr::Pan] {
                        if self.all.expr[x as usize] != midi_default(x) {
                            self.all.expr[x as usize] = midi_default(x);
                            control(&mut out, e.offset, 0, x, midi_default(x));
                        }
                    }
                }
                out.push(*e);
            }
        }
        *ev = out;
    }

    /// The plugin gets its notes in its own format again.
    pub fn leave(&mut self, ev: &mut Vec<MidiEvent>) {
        if self.mpe.is_some() {
            self.switch(ev, false);
        }
    }

    /// Into or out of MPE: the notes of the old way end, and the plugin is told.
    fn switch(&mut self, ev: &mut Vec<MidiEvent>, mpe: bool) {
        let mut first: Vec<MidiEvent> = Vec::new();
        if self.mpe.is_some() {
            first.extend((1..=NOTES as u8).map(|ch| midi(0, 0xB0 | ch, 123, 0)));
        } else {
            first.push(MidiEvent::all_notes_off(0));
            if self.all.bend != 0.0 {
                first.push(MidiEvent::pitch_bend(0, 0.0));
            }
        }
        // the zone: how many channels notes have (registered parameter 6)
        // A sample apart: VST3 takes each controller by itself, and what comes at one sample in
        // any order.
        for (i, (c, v)) in [(101, 0), (100, 6), (6, if mpe { NOTES as u8 } else { 0 })].into_iter().enumerate() {
            first.push(midi(1 + i as u32, 0xB0, c, v));
        }
        if mpe {
            for (i, (c, v)) in [(101, 0), (100, 0), (6, MPE_RANGE as u8), (38, 0)].into_iter().enumerate() {
                first.extend((1..=NOTES as u8).map(|ch| midi(4 + i as u32, 0xB0 | ch, c, v)));
            }
        }
        // the notes wait for it, this once
        first.extend(ev.iter().map(|e| MidiEvent { offset: e.offset.max(SETUP), ..*e }));
        *ev = first;
        *self = Self { mpe: mpe.then(Default::default), ..Default::default() };
    }

    fn to_channels(&mut self, ev: &mut Vec<MidiEvent>) {
        let Some(chans) = &mut self.mpe else { return };
        let mut out = Vec::with_capacity(ev.len() + 8);
        // the newest channel a key sounds on
        let of = |chans: &[Chan; NOTES], key: u8| (0..NOTES).filter(|&i| chans[i].key == Some(key)).max_by_key(|&i| chans[i].age);
        for (i, e) in ev.iter().enumerate() {
            if e.is_note_on() {
                // the channel free for longest (its last note may still ring), else the oldest note's
                let c = (0..NOTES).min_by_key(|&c| (chans[c].key.is_some(), chans[c].age)).unwrap_or(0);
                let ch = c as u8 + 1;
                if let Some(k) = chans[c].key {
                    out.push(midi(e.offset, 0x80 | ch, k, 64));
                }
                self.age += 1;
                (chans[c].key, chans[c].age) = (Some(e.d1), self.age);
                // how the note starts comes before it
                let mut start = Sent::default();
                for x in ev[i + 1..].iter().take_while(|x| x.offset == e.offset).filter(|x| x.d1 == e.d1) {
                    if x.is_tuning() {
                        start.bend = (x.semitones() / MPE_RANGE).clamp(-1.0, 1.0);
                    } else if let Some((k, v)) = x.expr_info() {
                        start.expr[k as usize] = midi_value(k, v);
                    }
                }
                tell(&mut out, e.offset, ch, &mut chans[c].sent, start);
                out.push(midi(e.offset, 0x90 | ch, e.d1, e.d2));
            } else if e.is_note_off() {
                // (the oldest: notes of one key end in the order they began)
                match (0..NOTES).filter(|&c| chans[c].key == Some(e.d1)).min_by_key(|&c| chans[c].age) {
                    Some(c) => {
                        self.age += 1;
                        (chans[c].key, chans[c].age) = (None, self.age);
                        out.push(midi(e.offset, 0x80 | (c as u8 + 1), e.d1, e.d2));
                    }
                    None => out.push(*e),
                }
            } else if e.is_tuning() || e.is_expr() {
                if let Some(c) = of(chans, e.d1) {
                    let mut to = chans[c].sent;
                    match e.expr_info() {
                        Some((k, v)) => to.expr[k as usize] = midi_value(k, v),
                        None => to.bend = (e.semitones() / MPE_RANGE).clamp(-1.0, 1.0),
                    }
                    tell(&mut out, e.offset, c as u8 + 1, &mut chans[c].sent, to);
                }
            } else {
                out.push(*e);
                if e.status & 0xF0 == 0xB0 && (e.d1 == 123 || e.d1 == 120) {
                    for (c, chan) in chans.iter_mut().enumerate() {
                        chan.key = None;
                        out.push(midi(e.offset, 0xB0 | (c as u8 + 1), e.d1, 0));
                    }
                }
            }
        }
        *ev = out;
    }
}

/// Send what is new on a channel.
fn tell(out: &mut Vec<MidiEvent>, offset: u32, ch: u8, sent: &mut Sent, to: Sent) {
    if (to.bend - sent.bend).abs() > 1e-5 {
        out.push(bend_on(offset, ch, to.bend));
    }
    for x in Expr::ALL {
        if to.expr[x as usize] != sent.expr[x as usize] {
            control(out, offset, ch, x, to.expr[x as usize]);
        }
    }
    *sent = to;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(m: &mut RawMidi, mut ev: Vec<MidiEvent>, mpe: bool) -> Vec<(u32, u8, u8, u8)> {
        m.convert(&mut ev, 2.0, mpe);
        assert!(ev.iter().all(|e| e.status < 0xF0), "only real MIDI goes out");
        ev.iter().map(|e| (e.offset, e.status, e.d1, e.d2)).collect()
    }

    #[test]
    fn plain_midi_and_expression() {
        let mut m = RawMidi::default();
        // plain notes stay as they are
        assert_eq!(run(&mut m, vec![MidiEvent::note_on(3, 60, 100)], false), [(3, 0x90, 60, 100)]);
        let e = vec![MidiEvent::note_on(0, 60, 100), MidiEvent::expr(0, 60, Expr::Slide, 1.0), MidiEvent::expr(0, 60, Expr::Pan, -1.0), MidiEvent::expr(9, 60, Expr::Pressure, 0.5), MidiEvent::expr(9, 60, Expr::Pan, -1.0)];
        assert_eq!(run(&mut m, e, false), [(0, 0x90, 60, 100), (0, 0xB0, 74, 127), (0, 0xB0, 10, 0), (9, 0xA0, 60, 64)]);
        // the next note starts at the middle again
        assert_eq!(run(&mut m, vec![MidiEvent::note_on(5, 62, 90)], false), [(5, 0xB0, 74, 64), (5, 0xB0, 10, 64), (5, 0x90, 62, 90)]);
        assert_eq!(run(&mut m, vec![MidiEvent::note_on(5, 62, 90)], false).len(), 1);
    }

    #[test]
    fn a_channel_for_each_note() {
        let mut m = RawMidi::default();
        let first = run(&mut m, vec![], true);
        assert!(first.contains(&(3, 0xB0, 6, 15)) && first.contains(&(6, 0xBF, 6, 48)), "{first:?}");
        assert!(first.windows(2).all(|w| w[0].0 <= w[1].0), "in order");
        assert_eq!(run(&mut RawMidi::default(), vec![MidiEvent::note_on(0, 60, 100)], true).last(), Some(&(8, 0x91, 60, 100)), "a note waits for it");
        assert!(run(&mut m, vec![], true).is_empty(), "told once");
        // two notes bent apart; the bend comes before its note
        let e = vec![MidiEvent::note_on(0, 60, 100), MidiEvent::note_on(0, 64, 100), MidiEvent::tuning(0, 60, 0.0), MidiEvent::tuning(0, 64, 12.0), MidiEvent::expr(8, 60, Expr::Pressure, 1.0)];
        let b = MidiEvent::pitch_bend(0, 0.25);
        assert_eq!(run(&mut m, e, true), [(0, 0x91, 60, 100), (0, 0xE2, b.d1, b.d2), (0, 0x92, 64, 100), (8, 0xD1, 127, 0)]);
        assert_eq!(run(&mut m, vec![MidiEvent::note_off(1, 64)], true), [(1, 0x82, 64, 64)]);
        // the channel just left rings on: the next note takes another
        assert_eq!(run(&mut m, vec![MidiEvent::note_on(2, 64, 80)], true), [(2, 0x93, 64, 80)]);
        // more notes than channels: every one ends that began
        let on: Vec<_> = (0..40).map(|k| MidiEvent::note_on(0, 20 + k, 80)).collect();
        let off: Vec<_> = (0..40).map(|k| MidiEvent::note_off(1, 20 + k)).collect();
        let mut all = run(&mut m, on, true);
        all.extend(run(&mut m, off, true));
        for ch in 1..16u8 {
            let mut held: Vec<u8> = Vec::new();
            for e in all.iter().filter(|e| e.1 & 0x0F == ch) {
                match e.1 & 0xF0 {
                    0x90 => held.push(e.2),
                    0x80 => held.retain(|k| *k != e.2),
                    _ => {}
                }
            }
            assert!(held.is_empty(), "channel {ch}: {held:?}");
        }
        // back to one channel: nothing hangs
        assert!(run(&mut m, vec![], false).iter().any(|e| e.1 == 0xB1 && e.2 == 123));
    }
}
