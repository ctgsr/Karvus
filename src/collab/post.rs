//! When no connection to the host can be made at all: messages over Nostr relays instead,
//! between two keys made for this session only (so relays can't tell who is talking), each
//! packet encrypted with NIP-44. Relays may lose, repeat, reorder and keep packets, so they
//! are numbered, acknowledged and sent again. Files don't go this way.

use crate::nostr::{crypt, Event, Keys};
use anyhow::{bail, Context, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, VecDeque};
use std::io::{Read, Write};
use std::time::{Duration, Instant};

/// Of the range relays pass on without keeping.
pub const KIND: u16 = 24245;
/// Bytes in a packet, so that it is below what relays take once it was encoded twice.
const PIECE: usize = 22_000;
/// Packets under way.
const WINDOW: usize = 6;
/// Silent for this long: gone.
const LOST: Duration = Duration::from_secs(50);
const PING: Duration = Duration::from_secs(15);
const AGAIN: Duration = Duration::from_secs(4);

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Packet {
    /// The sender's number for this connection (random), and the receiver's. A relay that
    /// plays back an old connection can't know the new number.
    from: u64,
    to: u64,
    /// Place of `data`, from 1 (0: none).
    n: u64,
    /// Everything up to here has come.
    ack: u64,
    data: String,
    /// `data` is the last piece of a batch.
    end: bool,
    bye: Option<String>,
}

/// One end of a connection. Knows nothing of relays: packets go in and out.
pub struct Wire {
    keys: Keys,
    other: String,
    conv: [u8; 32],
    mine: u64,
    theirs: u64,
    todo: VecDeque<(String, bool)>,
    n: u64,
    under_way: BTreeMap<u64, (Packet, Instant, u32)>,
    came: u64,
    early: BTreeMap<u64, Packet>,
    part: Vec<u8>,
    ack_due: bool,
    heard: Instant,
    spoke: Option<Instant>,
}

impl Wire {
    /// `keys`: made for this session; `other`: the other end's (hex).
    pub fn new(keys: Keys, other: &str) -> Result<Wire> {
        let conv = crypt::conversation(&keys, other)?;
        let mine = u64::from_le_bytes(crate::nostr::random()?) | 1;
        Ok(Wire { keys, other: other.into(), conv, mine, theirs: 0, todo: VecDeque::new(), n: 0, under_way: BTreeMap::new(), came: 0, early: BTreeMap::new(), part: Vec::new(), ack_due: false, heard: Instant::now(), spoke: None })
    }

    /// Both ends have heard each other.
    pub fn open(&self) -> bool {
        self.theirs != 0
    }

    pub fn idle(&self) -> bool {
        self.todo.is_empty() && self.under_way.is_empty()
    }

    /// Bytes to be sent, together.
    pub fn push(&mut self, batch: &[u8]) -> Result<()> {
        let mut z = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        z.write_all(batch)?;
        let z = z.finish()?;
        let last = z.chunks(PIECE).count().saturating_sub(1);
        self.todo.extend(z.chunks(PIECE).enumerate().map(|(i, c)| (B64.encode(c), i == last)));
        Ok(())
    }

    fn seal(&mut self, p: &Packet) -> Result<Event> {
        self.spoke = Some(Instant::now());
        self.ack_due = false;
        let text = crypt::encrypt(&self.conv, &serde_json::to_string(p)?)?;
        self.keys.sign(KIND, vec![vec!["p".into(), self.other.clone()]], text, crate::nostr::now())
    }

    fn blank(&self) -> Packet {
        Packet { from: self.mine, to: self.theirs, ack: self.came, ..Default::default() }
    }

    /// What is to be sent now.
    pub fn due(&mut self, now: Instant) -> Result<Vec<Event>> {
        let mut out = Vec::new();
        if self.open() {
            let late: Vec<u64> = self.under_way.iter().filter(|(_, (_, at, tries))| now.duration_since(*at) > AGAIN * (*tries).min(4)).map(|(n, _)| *n).collect();
            for n in late {
                let ack = self.came;
                let Some((p, at, tries)) = self.under_way.get_mut(&n) else { continue };
                (p.ack, *at, *tries) = (ack, now, *tries + 1);
                let p = p.clone();
                out.push(self.seal(&p)?);
            }
            while self.under_way.len() < WINDOW {
                let Some((data, end)) = self.todo.pop_front() else { break };
                self.n += 1;
                let p = Packet { n: self.n, data, end, ..self.blank() };
                self.under_way.insert(self.n, (p.clone(), now, 1));
                out.push(self.seal(&p)?);
            }
        }
        // (while there is no answer yet: a knock now and then)
        let quiet = if self.open() { PING } else { Duration::from_secs(3) };
        if out.is_empty() && (self.ack_due || self.spoke.is_none_or(|t| now.duration_since(t) > quiet)) {
            let p = self.blank();
            out.push(self.seal(&p)?);
        }
        Ok(out)
    }

    pub fn bye(&mut self, why: &str) -> Result<Event> {
        let p = Packet { bye: Some(why.into()), ..self.blank() };
        self.seal(&p)
    }

    pub fn lost(&self, now: Instant) -> bool {
        now.duration_since(self.heard) > LOST
    }

    /// What came from the other end: the batches that are complete, each at most `max` bytes.
    /// Err: it is over; `Bye` when they said so.
    pub fn take(&mut self, ev: &Event, max: usize) -> Result<Vec<Vec<u8>>> {
        // (only the two of us can have written what this opens)
        let Some(p) = open(&self.conv, ev) else { return Ok(Vec::new()) };
        // (a relay can send me my own words back: they open with the same key)
        if p.from == 0 || p.from == self.mine || (p.to != 0 && p.to != self.mine) || (self.theirs != 0 && p.from != self.theirs) {
            return Ok(Vec::new());
        }
        if p.to == 0 {
            // a knock, new or played back: it says nothing but that
            self.theirs = p.from;
            self.ack_due = true;
            return Ok(Vec::new());
        }
        self.theirs = p.from;
        self.heard = Instant::now();
        if let Some(why) = p.bye {
            bail!(Bye(why));
        }
        self.under_way.retain(|n, _| *n > p.ack);
        if p.n == 0 {
            return Ok(Vec::new());
        }
        self.ack_due = true;
        if p.n > self.came && p.n <= self.came + 2 * WINDOW as u64 {
            self.early.insert(p.n, p);
        }
        let mut out = Vec::new();
        while let Some(p) = self.early.remove(&(self.came + 1)) {
            self.came += 1;
            self.part.extend(B64.decode(&p.data).ok().context("damaged")?);
            if self.part.len() > max {
                bail!("a message is too long");
            }
            if p.end {
                let mut b = Vec::new();
                flate2::read::DeflateDecoder::new(&std::mem::take(&mut self.part)[..]).take(max as u64 + 1).read_to_end(&mut b).context("damaged")?;
                if b.len() > max {
                    bail!("a message is too long");
                }
                out.push(b);
            }
        }
        Ok(out)
    }
}

fn open(conv: &[u8; 32], ev: &Event) -> Option<Packet> {
    (ev.kind == KIND).then(|| crypt::decrypt(conv, &ev.content).ok()).flatten().and_then(|t| serde_json::from_str(&t).ok())
}

/// The other end has ended it, and says why.
#[derive(Debug)]
pub struct Bye(pub String);
impl std::fmt::Display for Bye {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Bye {}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair() -> (Wire, Wire) {
        let (a, b) = (Keys::generate().unwrap(), Keys::generate().unwrap());
        let (pa, pb) = (a.pubkey_hex(), b.pubkey_hex());
        (Wire::new(a, &pb).unwrap(), Wire::new(b, &pa).unwrap())
    }

    /// Everything arrives, once and in order, over a relay that loses, repeats and shuffles.
    #[test]
    fn through_a_bad_relay() {
        let (mut a, mut b) = pair();
        let mut x = 7u64;
        let mut dice = move |n: u64| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (x >> 33) % n
        };
        let noise: Vec<u8> = (0..200_000).map(|_| dice(256) as u8).collect();
        let sent: Vec<Vec<u8>> = vec![b"hello".to_vec(), noise, vec![0; 900_000], b"bye".to_vec()];
        sent.iter().for_each(|m| a.push(m).unwrap());
        b.push(b"and back").unwrap();
        let (mut got, mut back) = (Vec::new(), Vec::new());
        let mut now = Instant::now();
        let mut air: Vec<(bool, Event)> = Vec::new();
        for _ in 0..400 {
            now += Duration::from_millis(1500);
            air.extend(a.due(now).unwrap().into_iter().map(|e| (true, e)));
            air.extend(b.due(now).unwrap().into_iter().map(|e| (false, e)));
            for _ in 0..air.len() {
                let i = dice(air.len() as u64) as usize;
                let (to_b, e) = match dice(4) {
                    0 => { air.swap_remove(i); continue }
                    1 => air[i].clone(),
                    _ => air.swap_remove(i),
                };
                if to_b { got.extend(b.take(&e, 1 << 20).unwrap()) } else { back.extend(a.take(&e, 1 << 20).unwrap()) }
            }
            air.truncate(40);
        }
        assert!(got == sent, "{:?}", got.iter().map(|g| g.len()).collect::<Vec<_>>());
        assert_eq!(back, [b"and back".to_vec()]);
        assert!(a.idle() && b.idle());
    }

    #[test]
    fn played_back_and_made_up() {
        let (mut a, mut b) = pair();
        let t = Instant::now();
        let mut tape = Vec::new();
        a.push(b"delete it all").unwrap();
        for i in 1..5 {
            let t = t + Duration::from_secs(4 * i);
            for e in a.due(t).unwrap() {
                tape.push(e.clone());
                b.take(&e, 100).unwrap();
            }
            for e in b.due(t).unwrap() {
                a.take(&e, 100).unwrap();
            }
        }
        assert!(a.idle());
        // the same host, a new connection: the old packets say nothing to it
        let keys = |w: &Wire| w.keys.duplicate();
        let mut again = Wire::new(keys(&b), &a.other_of()).unwrap();
        for e in &tape {
            assert!(again.take(e, 100).unwrap().is_empty());
        }
        // someone else's, and too much of it
        let (mut c, _) = pair();
        let e = c.due(t).unwrap().remove(0);
        assert!(b.take(&e, 100).unwrap().is_empty());
        a.push(&vec![0; 5000]).unwrap();
        let e = a.due(t + Duration::from_secs(60)).unwrap().remove(0);
        assert!(b.take(&e, 100).is_err());
        let e = a.bye("done").unwrap();
        let (_, mut fresh) = (0, b);
        assert_eq!(fresh.take(&e, 100).unwrap_err().downcast_ref::<Bye>().unwrap().0, "done");
    }

    /// A relay that sends someone their own words back can't pass for the other end.
    #[test]
    fn an_echo_is_nobody() {
        let (mut a, mut b) = pair();
        let t = Instant::now();
        for e in a.due(t).unwrap() {
            a.take(&e, 100).unwrap();
        }
        assert!(!a.open(), "talking to itself");
        a.push(b"hi").unwrap();
        let mut got = Vec::new();
        for i in 1..5 {
            let t = t + Duration::from_secs(4 * i);
            a.due(t).unwrap().iter().for_each(|e| got.extend(b.take(e, 100).unwrap()));
            b.due(t).unwrap().iter().for_each(|e| drop(a.take(e, 100).unwrap()));
        }
        assert_eq!(got, [b"hi".to_vec()]);
    }

    impl Wire {
        fn other_of(&self) -> String {
            self.keys.pubkey_hex()
        }
    }
}
