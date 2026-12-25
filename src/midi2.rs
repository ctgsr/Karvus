//! MIDI 2.0: Universal MIDI Packets as Karvus's own messages, and on Linux the devices that
//! speak them (`/dev/snd/umpC*D*`). Other inputs come through midir as MIDI 1.0.

#[cfg(any(target_os = "linux", test))]
use crate::{midi_in::{MidiMsg, What}, plugins::Expr};

/// Puts packets together from 32-bit words and reads them.
#[derive(Default)]
#[cfg(any(target_os = "linux", test))]
pub struct Reader {
    have: Vec<u32>,
    /// Semitones of a full per-note bend, for each channel (registered controller 7).
    range: Option<[f32; 16]>,
}

/// How many words a packet of each type has.
#[cfg(any(target_os = "linux", test))]
const WORDS: [usize; 16] = [1, 1, 1, 2, 2, 4, 1, 1, 2, 2, 2, 3, 3, 4, 4, 4];

#[cfg(any(target_os = "linux", test))]
impl Reader {
    pub fn word(&mut self, w: u32, out: &mut Vec<MidiMsg>) {
        self.have.push(w);
        if self.have.len() < WORDS[(self.have[0] >> 28) as usize] {
            return;
        }
        let p = std::mem::take(&mut self.have);
        let b = p[0].to_be_bytes();
        match p[0] >> 28 {
            // MIDI 1.0 in a packet
            2 => out.extend(crate::midi_in::parse(&b[1..])),
            4 => self.voice(b, p[1], out),
            _ => {}
        }
    }

    fn voice(&mut self, b: [u8; 4], v: u32, out: &mut Vec<MidiMsg>) {
        let (ch, key) = (b[1] & 15, b[2] & 127);
        let part = v as f64 / u32::MAX as f64;
        let range = self.range.get_or_insert([48.0; 16]);
        let note = |what, value: f64| MidiMsg::Note { ch, key, what, value: value as f32 };
        let about = |i: u8| match i {
            10 => Some(note(What::Expr(Expr::Pan), part * 2.0 - 1.0)),
            74 => Some(note(What::Expr(Expr::Slide), part)),
            _ => None,
        };
        match b[1] >> 4 {
            // (velocity 0 is a note here, a very soft one)
            9 => {
                out.push(MidiMsg::NoteOn { ch, key, vel: ((v >> 25) as u8).max(1) });
                if b[3] == 3 {
                    // the note comes with its exact pitch
                    out.push(note(What::Pitch, (v & 0xFFFF) as f64 / 512.0 - key as f64));
                }
            }
            8 => out.push(MidiMsg::NoteOff { ch, key, vel: (v >> 25) as u8 }),
            10 => out.push(note(What::Expr(Expr::Pressure), part)),
            0 if b[3] == 3 => out.push(note(What::Pitch, v as f64 / (1u32 << 25) as f64 - key as f64)),
            0 => out.extend(about(b[3])),
            6 => out.push(note(What::Pitch, (v as f64 / (1u64 << 31) as f64 - 1.0) * range[ch as usize] as f64)),
            2 if (b[2], b[3]) == (0, 7) => range[ch as usize] = (v as f64 / (1u32 << 25) as f64).clamp(0.0, 96.0) as f32,
            11 => out.push(MidiMsg::Cc { ch, cc: key, value: (v >> 25) as u8 }),
            13 => out.push(MidiMsg::Pressure { ch, value: (v >> 25) as u8 }),
            14 => out.push(MidiMsg::Bend { ch, value: (v >> 18) as u16 }),
            _ => {}
        }
    }
}

/// What such an input is called in the list. They are never opened by "All inputs": the same
/// device is there as MIDI 1.0 too, and would play twice.
const MARK: &str = " (MIDI 2.0)";
pub fn is_port(name: &str) -> bool {
    name.ends_with(MARK)
}

#[cfg(target_os = "linux")]
mod device {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    fn found() -> Vec<(String, std::path::PathBuf)> {
        let Ok(dir) = std::fs::read_dir("/dev/snd") else { return Vec::new() };
        let mut v: Vec<(String, std::path::PathBuf)> = dir
            .flatten()
            .filter_map(|e| {
                let n = e.file_name().into_string().ok()?;
                let (card, dev) = n.strip_prefix("umpC")?.split_once('D')?;
                let (card, dev): (u32, u32) = (card.parse().ok()?, dev.parse().ok()?);
                let id = std::fs::read_to_string(format!("/proc/asound/card{card}/id")).unwrap_or_default();
                Some((format!("{} {card}:{dev}{MARK}", id.trim()), e.path()))
            })
            .collect();
        v.sort();
        v
    }

    pub fn ports() -> Vec<String> {
        found().into_iter().map(|p| p.0).collect()
    }

    /// Stops its thread when dropped.
    pub struct Open(Arc<AtomicBool>);
    impl Drop for Open {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }

    pub fn open(name: &str, mut f: impl FnMut(MidiMsg) + Send + 'static) -> Option<Open> {
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        let path = found().into_iter().find(|p| p.0 == name)?.1;
        let mut file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK).open(path).ok()?;
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        std::thread::spawn(move || {
            let (mut r, mut buf, mut out) = (Reader::default(), [0u8; 256], Vec::new());
            while !done.load(Ordering::Relaxed) {
                let mut p = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLIN, revents: 0 };
                // SAFETY: one valid pollfd; the file is open for as long
                if unsafe { libc::poll(&mut p, 1, 100) } <= 0 {
                    continue;
                }
                match file.read(&mut buf) {
                    Ok(n) if n > 0 => buf[..n].chunks_exact(4).for_each(|w| r.word(u32::from_ne_bytes([w[0], w[1], w[2], w[3]]), &mut out)),
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {}
                    // unplugged
                    _ => return,
                }
                out.drain(..).for_each(&mut f);
            }
        });
        Some(Open(stop))
    }
}
#[cfg(target_os = "linux")]
pub use device::{open, ports};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets() {
        let mut r = Reader::default();
        let mut read = |w: &[u32]| {
            let mut out = Vec::new();
            w.iter().for_each(|w| r.word(*w, &mut out));
            out
        };
        assert_eq!(read(&[0x2091_3C64]), [MidiMsg::NoteOn { ch: 1, key: 60, vel: 100 }], "MIDI 1.0 in a packet");
        assert_eq!(read(&[0x4092_3C00, 0xFFFF_0000]), [MidiMsg::NoteOn { ch: 2, key: 60, vel: 127 }]);
        // with a pitch of its own: 60.5
        assert_eq!(read(&[0x4090_3C03, 0x8000_7900]), [MidiMsg::NoteOn { ch: 0, key: 60, vel: 64 }, MidiMsg::Note { ch: 0, key: 60, what: What::Pitch, value: 0.5 }]);
        let one = |v: Vec<MidiMsg>| if let [MidiMsg::Note { what, value, .. }] = v[..] { (what, (value * 1000.0).round() / 1000.0) } else { panic!("{v:?}") };
        assert_eq!(one(read(&[0x4060_3C00, 0xC000_0000])), (What::Pitch, 24.0));
        assert!(read(&[0x4020_0007, 2 << 25]).is_empty());
        assert_eq!(one(read(&[0x4060_3C00, 0xC000_0000])), (What::Pitch, 1.0), "another range");
        assert_eq!(one(read(&[0x40A0_3C00, u32::MAX])), (What::Expr(Expr::Pressure), 1.0));
        assert_eq!(one(read(&[0x4000_3C4A, 0])), (What::Expr(Expr::Slide), 0.0));
        // other packets are stepped over whole
        assert!(read(&[0x5000_0000, 0x4090_3C00, 0x4090_3C00, 1, 0xF000_0000, 0, 0, 0, 0x1000_0000]).is_empty());
        assert_eq!(read(&[0x4080_3C00, 0]), [MidiMsg::NoteOff { ch: 0, key: 60, vel: 0 }]);
    }
}
