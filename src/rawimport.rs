//! Raw and ROM import: headerless sample data (EPROM / mask-ROM dumps of drum machines,
//! samplers and wave synths, game sound banks…) decoded as audio. The user picks the file and
//! the format; `guess` tries the common encodings and keeps the smoothest. Dumps of 16-bit
//! sound ROMs often come as two 8-bit chips (one with the low bytes, one with the high
//! bytes, or alternate samples): `Combine` puts them back together.

use crate::audio::AudioBuf;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

/// Biggest file read (ROMs are a few MB at most).
pub const MAX_BYTES: u64 = 256 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Encoding {
    U8,
    S8,
    MuLaw,
    ALaw,
    S16Le,
    S16Be,
    /// IMA ADPCM, two 4-bit codes per byte, low nibble first.
    Adpcm4,
    /// Signed 4-bit linear, two per byte, low nibble first.
    S4,
}

impl Encoding {
    pub const ALL: [Encoding; 8] = [Encoding::U8, Encoding::S8, Encoding::MuLaw, Encoding::ALaw, Encoding::S16Le, Encoding::S16Be, Encoding::Adpcm4, Encoding::S4];
    pub fn label(self) -> &'static str {
        match self {
            Encoding::U8 => "8-bit unsigned",
            Encoding::S8 => "8-bit signed",
            Encoding::MuLaw => "8-bit µ-law",
            Encoding::ALaw => "8-bit A-law",
            Encoding::S16Le => "16-bit little-endian",
            Encoding::S16Be => "16-bit big-endian",
            Encoding::Adpcm4 => "4-bit IMA ADPCM",
            Encoding::S4 => "4-bit linear",
        }
    }
}

/// How a second file joins the first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Combine {
    /// One file only.
    None,
    /// First file: low bytes, second: high bytes (two 8-bit chips holding 16-bit words).
    LowHigh,
    /// First file: high bytes, second: low bytes.
    HighLow,
    /// Alternate bytes: first, second, first, second…
    Alternate,
    /// The second file follows the first.
    Append,
}

impl Combine {
    pub const ALL: [Combine; 5] = [Combine::None, Combine::LowHigh, Combine::HighLow, Combine::Alternate, Combine::Append];
    pub fn label(self) -> &'static str {
        match self {
            Combine::None => "One file",
            Combine::LowHigh => "Two chips: low bytes, high bytes",
            Combine::HighLow => "Two chips: high bytes, low bytes",
            Combine::Alternate => "Two chips: alternate bytes",
            Combine::Append => "Two files, one after the other",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct RawFormat {
    pub encoding: Encoding,
    pub combine: Combine,
    pub channels: usize,
    pub rate: u32,
    /// Bytes skipped at the start (after combining).
    pub offset: usize,
    /// Bytes used (0: to the end).
    pub length: usize,
    /// Reverse the bits of each byte (dumps read with the data lines the other way round).
    pub bit_reverse: bool,
    pub invert: bool,
}

impl Default for RawFormat {
    fn default() -> Self {
        Self { encoding: Encoding::S8, combine: Combine::None, channels: 1, rate: 22050, offset: 0, length: 0, bit_reverse: false, invert: false }
    }
}

/// Rates common on old sample chips.
pub const RATES: [u32; 12] = [8000, 10000, 11025, 16000, 20000, 22050, 25000, 26040, 30000, 31250, 32000, 44100];

pub fn read(path: &Path) -> Result<Vec<u8>> {
    let len = std::fs::metadata(path).with_context(|| format!("reading {}", path.display()))?.len();
    if len > MAX_BYTES {
        bail!("{} is {} MB: raw imports are limited to {} MB", path.display(), len >> 20, MAX_BYTES >> 20);
    }
    Ok(std::fs::read(path)?)
}

/// Join two chip dumps into one byte stream.
pub fn combine(a: &[u8], b: Option<&[u8]>, how: Combine) -> Vec<u8> {
    let Some(b) = b.filter(|_| how != Combine::None) else { return a.to_vec() };
    let n = a.len().min(b.len());
    match how {
        Combine::LowHigh | Combine::Alternate => a[..n].iter().zip(&b[..n]).flat_map(|(x, y)| [*x, *y]).collect(),
        Combine::HighLow => a[..n].iter().zip(&b[..n]).flat_map(|(x, y)| [*y, *x]).collect(),
        Combine::Append => [a, b].concat(),
        Combine::None => a.to_vec(),
    }
}

/// G.711 µ-law byte to -1..1.
pub fn mu_law(b: u8) -> f32 {
    let u = !b;
    let sign = u & 0x80;
    let exp = (u >> 4) & 7;
    let man = (u & 0x0F) as i32;
    let mag = (((man << 3) + 0x84) << exp) - 0x84;
    (if sign != 0 { -mag } else { mag }) as f32 / 32768.0
}

/// G.711 A-law byte to -1..1.
pub fn a_law(b: u8) -> f32 {
    let a = b ^ 0x55;
    let sign = a & 0x80;
    let exp = ((a >> 4) & 7) as i32;
    let man = (a & 0x0F) as i32;
    let mag = if exp == 0 { (man << 4) + 8 } else { ((man << 4) + 0x108) << (exp - 1) };
    // in G.711 a set sign bit means positive
    (if sign != 0 { mag } else { -mag }) as f32 / 32768.0
}

/// Decode `bytes` (already combined) as audio.
pub fn decode(bytes: &[u8], f: &RawFormat) -> AudioBuf {
    let start = f.offset.min(bytes.len());
    let end = if f.length == 0 { bytes.len() } else { (start + f.length).min(bytes.len()) };
    let data = &bytes[start..end];
    let byte = |b: u8| if f.bit_reverse { b.reverse_bits() } else { b };
    let mut s: Vec<f32> = match f.encoding {
        Encoding::U8 => data.iter().map(|&b| (byte(b) as f32 - 128.0) / 128.0).collect(),
        Encoding::S8 => data.iter().map(|&b| byte(b) as i8 as f32 / 128.0).collect(),
        Encoding::MuLaw => data.iter().map(|&b| mu_law(byte(b))).collect(),
        Encoding::ALaw => data.iter().map(|&b| a_law(byte(b))).collect(),
        Encoding::S16Le => data.chunks_exact(2).map(|c| i16::from_le_bytes([byte(c[0]), byte(c[1])]) as f32 / 32768.0).collect(),
        Encoding::S16Be => data.chunks_exact(2).map(|c| i16::from_be_bytes([byte(c[0]), byte(c[1])]) as f32 / 32768.0).collect(),
        Encoding::Adpcm4 => {
            let mut d = AdpcmDecoder::default();
            data.iter().flat_map(|&b| [byte(b) & 15, byte(b) >> 4]).map(|n| d.next(n)).collect()
        }
        Encoding::S4 => data.iter().flat_map(|&b| [byte(b) & 15, byte(b) >> 4]).map(|n| ((n as i8) << 4 >> 4) as f32 / 8.0).collect(),
    };
    if f.invert {
        for x in s.iter_mut() {
            *x = -*x;
        }
    }
    let ch = f.channels.clamp(1, 2);
    let mut chans = vec![Vec::with_capacity(s.len() / ch); ch];
    for frame in s.chunks_exact(ch) {
        for (c, x) in frame.iter().enumerate() {
            chans[c].push(*x);
        }
    }
    AudioBuf::from_channels(chans, f.rate.clamp(1000, 192000))
}

/// IMA ADPCM decoder (the encoder in `pcm::Adpcm` plays the same steps).
#[derive(Default)]
struct AdpcmDecoder {
    pred: i32,
    index: i32,
}

impl AdpcmDecoder {
    fn next(&mut self, nib: u8) -> f32 {
        const STEPS: [i32; 89] = [
            7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66, 73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371,
            408, 449, 494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272, 2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845,
            8630, 9493, 10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
        ];
        const INDEX: [i32; 8] = [-1, -1, -1, -1, 2, 4, 6, 8];
        let step = STEPS[self.index as usize];
        let mut delta = step >> 3;
        if nib & 4 != 0 {
            delta += step;
        }
        if nib & 2 != 0 {
            delta += step >> 1;
        }
        if nib & 1 != 0 {
            delta += step >> 2;
        }
        self.pred = if nib & 8 != 0 { self.pred - delta } else { self.pred + delta }.clamp(-32768, 32767);
        self.index = (self.index + INDEX[(nib & 7) as usize]).clamp(0, 88);
        self.pred as f32 / 32768.0
    }
}

/// How rough a decode looks: the mean step between samples against the signal level. Real
/// recordings are smooth at their own rate, a wrong encoding looks like noise.
pub fn roughness(b: &AudioBuf) -> f32 {
    let x = &b.channels[0];
    if x.len() < 64 {
        return f32::MAX;
    }
    let (mut d, mut e, mut n) = (0f64, 0f64, 0usize);
    for w in x.windows(2) {
        // skip silence and constant fill (erased EPROM bytes)
        if w[0].abs() < 1e-3 && w[1].abs() < 1e-3 {
            continue;
        }
        d += (w[1] - w[0]).abs() as f64;
        e += w[0].abs() as f64;
        n += 1;
    }
    if n < 32 || e <= 0.0 {
        return f32::MAX;
    }
    (d / e) as f32
}

/// The encoding (and byte order) that decodes `bytes` most smoothly, the other settings kept.
pub fn guess(bytes: &[u8], f: &RawFormat) -> Encoding {
    // a few hundred KB is plenty to judge
    let probe = &bytes[..bytes.len().min(f.offset + (512 << 10))];
    Encoding::ALL
        .iter()
        .copied()
        .filter(|e| !matches!(e, Encoding::Adpcm4 | Encoding::S4))
        .map(|e| (e, roughness(&decode(probe, &RawFormat { encoding: e, channels: 1, ..f.clone() }))))
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(e, _)| e)
        .unwrap_or(f.encoding)
}

/// Sounds separated by at least `gap` seconds below `thresh_db`: (start, end) frames. ROMs
/// keep their samples one after another, usually with silence (or erased fill) between.
pub fn split(b: &AudioBuf, thresh_db: f32, gap: f32, min_len: f32) -> Vec<(usize, usize)> {
    let t = 10f32.powf(thresh_db / 20.0);
    let gap = ((gap * b.sample_rate as f32) as usize).max(1);
    let min_len = (min_len * b.sample_rate as f32) as usize;
    let len = b.len();
    let loud = |i: usize| b.channels.iter().any(|c| c[i].abs() > t);
    let mut out = Vec::new();
    let mut i = 0;
    while i < len {
        if !loud(i) {
            i += 1;
            continue;
        }
        let start = i;
        let mut last = i;
        while i < len && i - last <= gap {
            if loud(i) {
                last = i;
            }
            i += 1;
        }
        if last + 1 - start >= min_len {
            out.push((start, last + 1));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugins::builtin::pcm::Adpcm;

    fn sine(n: usize) -> Vec<f32> {
        (0..n).map(|i| 0.6 * (i as f32 * 0.05).sin()).collect()
    }

    #[test]
    fn companding_tables_match_g711() {
        // the standard's end points and zero codes
        assert_eq!(mu_law(0xFF), 0.0);
        assert_eq!(mu_law(0x7F), 0.0);
        assert!((mu_law(0x80) - 32124.0 / 32768.0).abs() < 1e-6);
        assert!((mu_law(0x00) + 32124.0 / 32768.0).abs() < 1e-6);
        assert!((a_law(0xD5) - 8.0 / 32768.0).abs() < 1e-6);
        assert!((a_law(0x55) + 8.0 / 32768.0).abs() < 1e-6);
        assert!((a_law(0xAA) - 32256.0 / 32768.0).abs() < 1e-6);
    }

    #[test]
    fn decodes_and_guesses_formats() {
        let s = sine(20000);
        let s8: Vec<u8> = s.iter().map(|x| (x * 127.0) as i8 as u8).collect();
        let u8s: Vec<u8> = s.iter().map(|x| ((x * 127.0) as i32 + 128) as u8).collect();
        let le: Vec<u8> = s.iter().flat_map(|x| ((x * 32767.0) as i16).to_le_bytes()).collect();
        let be: Vec<u8> = s.iter().flat_map(|x| ((x * 32767.0) as i16).to_be_bytes()).collect();
        let f = RawFormat::default();
        for (bytes, want) in [(&s8, Encoding::S8), (&u8s, Encoding::U8), (&le, Encoding::S16Le), (&be, Encoding::S16Be)] {
            assert_eq!(guess(bytes, &f), want);
            let b = decode(bytes, &RawFormat { encoding: want, ..f.clone() });
            assert_eq!(b.len(), s.len());
            let err = b.channels[0].iter().zip(&s).fold(0f32, |m, (a, b)| m.max((a - b).abs()));
            assert!(err < 0.02, "{want:?}: {err}");
        }
    }

    #[test]
    fn two_chips_make_16_bit_words() {
        let s = sine(5000);
        let words: Vec<i16> = s.iter().map(|x| (x * 32767.0) as i16).collect();
        let lo: Vec<u8> = words.iter().map(|w| *w as u16 as u8).collect();
        let hi: Vec<u8> = words.iter().map(|w| (*w as u16 >> 8) as u8).collect();
        let f = RawFormat { encoding: Encoding::S16Le, ..Default::default() };
        let joined = combine(&lo, Some(&hi), Combine::LowHigh);
        let b = decode(&joined, &f);
        assert_eq!(b.channels[0][123], words[123] as f32 / 32768.0);
        assert_eq!(decode(&combine(&hi, Some(&lo), Combine::HighLow), &f).channels[0][77], words[77] as f32 / 32768.0);
        // offset and length in bytes, stereo de-interleave
        let st = decode(&joined, &RawFormat { offset: 4, length: 400, channels: 2, ..f });
        assert_eq!((st.channels.len(), st.len()), (2, 100));
        assert_eq!(st.channels[1][0], words[3] as f32 / 32768.0);
    }

    #[test]
    fn adpcm_decoder_matches_the_encoder() {
        let mut enc = Adpcm::default();
        let mut dec = AdpcmDecoder::default();
        for x in sine(4000) {
            let (nib, y) = enc.encode(x);
            assert_eq!(dec.next(nib), y);
        }
    }

    #[test]
    fn splits_at_silence() {
        let mut x = vec![0f32; 30000];
        for i in 1000..5000 {
            x[i] = 0.5 * (i as f32 * 0.1).sin();
        }
        for i in 12000..20000 {
            x[i] = 0.5 * (i as f32 * 0.1).sin();
        }
        x[25000] = 0.9; // a click: too short to keep
        let b = AudioBuf::from_channels(vec![x], 10000);
        let r = split(&b, -40.0, 0.05, 0.01);
        assert_eq!(r.len(), 2, "{r:?}");
        assert!(r[0].0 >= 1000 && r[0].0 < 1010 && r[0].1 > 4990 && r[0].1 <= 5000, "{r:?}");
    }
}
