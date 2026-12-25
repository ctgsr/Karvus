//! Stretching and pitching made for voices: the WORLD vocoder (natural formants), speech time
//! that keeps consonants short, a source + filter model (linear prediction), and pitch shifts
//! that leave the consonants alone.

use super::fft::hann;
use super::memo::{self, Key, Memo};
use super::pitch_detect::{analyze_kept, DetectSettings, PitchTrack};
use super::stretch::{phase_vocoder, wsola_map, PvMode};
use super::world as w;
use crate::audio::AudioBuf;

/// Pitch range voices are looked for in (sung and cartoon voices too).
const FLOOR: f64 = 55.0;
const CEIL: f64 = 900.0;

fn track(buf: &AudioBuf) -> std::sync::Arc<PitchTrack> {
    analyze_kept(&buf.mono(), buf.sample_rate, &DetectSettings { min_hz: FLOOR as f32, max_hz: CEIL as f32, ..Default::default() })
}

/// How a voice is resynthesised.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Shape {
    /// Formants moved, in semitones (0: where they were).
    pub formant: f32,
    /// Breath kept: 0 none, 1 as it was, 2 twice.
    pub breath: f32,
    /// Harmonics and noise added up instead of WORLD's pulses.
    pub harmonics: bool,
}

/// What WORLD finds out about a voice: the same for every key and length.
struct Voice {
    f0: Vec<f64>,
    /// Envelopes and aperiodicity of each channel, shaped (`Shape`).
    parts: Vec<(Vec<Vec<f64>>, Vec<Vec<f64>>)>,
}

static VOICES: Memo<Option<Voice>> = Memo::new(256 << 20);
static THROATS: Memo<Throat> = Memo::new(64 << 20);

/// Lets go of the analyses kept for the next key (nothing was rendered for a while).
pub fn forget() {
    VOICES.clear();
    THROATS.clear();
}

fn voice(buf: &AudioBuf, s: Shape) -> std::sync::Arc<Option<Voice>> {
    let fs = buf.sample_rate;
    let key = Key::new("world").num(s.formant.to_bits() as u64).num(s.breath.to_bits() as u64).buf(buf);
    let bytes = |v: &Option<Voice>| v.as_ref().map_or(64, |v| v.parts.iter().flat_map(|p| p.0.iter().chain(&p.1)).map(|r| r.len() * 8 + 24).sum::<usize>() + v.f0.len() * 8);
    VOICES.get_rendering(key, bytes, || {
        let mono: Vec<f64> = buf.mono().iter().map(|v| *v as f64).collect();
        let (f0, times) = w::pitch(&mono, fs, FLOOR, CEIL);
        if !f0.iter().any(|f| *f > 0.0) {
            return None;
        }
        let formant = 2f64.powf(s.formant.clamp(-36.0, 36.0) as f64 / 12.0);
        let parts = memo::channels(&buf.channels, |c| {
            let x: Vec<f64> = c.iter().map(|v| *v as f64).collect();
            let (mut sp, mut ap, _) = w::envelopes(&x, fs, &f0, &times);
            if (formant - 1.0).abs() > 1e-6 {
                for row in sp.iter_mut() {
                    *row = w::shift_envelope(row, formant);
                }
            }
            w::shape_aperiodicity(&mut ap, fs, s.breath as f64, 0.0);
            (sp, ap)
        });
        Some(Voice { f0, parts })
    })
}

/// WORLD resynthesis `factor` times as long, at `ratio_at(input sample)` times the pitch. None
/// when there is no voice to work on (too short, or nothing pitched).
pub fn world(buf: &AudioBuf, factor: f64, ratio_at: &(dyn Fn(usize) -> f64 + Sync), s: Shape) -> Option<AudioBuf> {
    let (n, fs) = (buf.len(), buf.sample_rate);
    if (n as f64) < 0.05 * fs as f64 || fs < w::MIN_RATE {
        return None;
    }
    let voice = voice(buf, s);
    let Voice { f0, parts } = voice.as_ref().as_ref()?;
    let out_len = (n as f64 * factor).round().max(1.0) as usize;
    let hop = fs as f64 * w::FRAME_MS / 1000.0;
    let frames = ((out_len as f64 / hop) as usize + 1).max(2);
    let at: Vec<f64> = (0..frames).map(|i| (i as f64 / factor).min((f0.len() - 1) as f64)).collect();
    let near: Vec<usize> = at.iter().map(|a| a.round() as usize).collect();
    let fft = w::fft_size(fs);
    // (a pulse further away than one FFT frame would run past WORLD's buffers)
    let (lo, hi) = (fs as f64 / fft as f64 * 1.3, fs as f64 / 6.0);
    let f_out: Vec<f64> = at
        .iter()
        .zip(&near)
        .map(|(a, &k)| {
            if f0[k] <= 0.0 {
                return 0.0;
            }
            let i = (a.floor() as usize).min(f0.len() - 1);
            let (p, q) = (f0[i], f0[(i + 1).min(f0.len() - 1)]);
            let t = a - i as f64;
            let hz = if p > 0.0 && q > 0.0 { p + (q - p) * t } else { f0[k] };
            let r = ratio_at(((a * hop) as usize).min(n - 1));
            (hz * if r.is_finite() { r } else { 1.0 }).clamp(lo, hi)
        })
        .collect();
    let made = memo::each(parts.len(), n, |i| {
        let (sp, ap) = &parts[i];
        let mut y = if s.harmonics && (factor - 1.0).abs() < 1e-9 {
            // its frames start where they should be centred
            let mut y = w::hnm_synthesize(&f_out[..f0.len().min(frames)], sp, ap, fs, out_len + fft / 2, 0x5EED);
            y.drain(..fft / 2);
            let x: Vec<f64> = buf.channels[i].iter().map(|v| *v as f64).collect();
            w::match_rms(&x, &y, 512, 128, 4.0, 2.0)
        } else {
            w::synthesize_at(&f_out, &near, sp, ap, fft, fs, out_len)
        };
        y.resize(out_len, 0.0);
        y.into_iter().map(|v| if v.is_finite() { v.clamp(-4.0, 4.0) as f32 } else { 0.0 }).collect::<Vec<f32>>()
    });
    Some(AudioBuf::from_channels(made, fs))
}

/// How much each 5 ms of a voice may give: 1 for held vowels, little for consonants and
/// for the first moment of a word.
fn give(buf: &AudioBuf) -> Vec<f64> {
    let t = track(buf);
    let hop = (buf.sample_rate as usize / 200).max(1);
    let n = buf.len().div_ceil(hop).max(1);
    let raw: Vec<f64> = (0..n)
        .map(|i| {
            let hz = |k: usize| t.hz_at(k * hop);
            let held = hz(i).is_some() && hz(i.saturating_sub(4)).is_some() && hz(i + 3).is_some();
            if held { 1.0 } else { 0.1 }
        })
        .collect();
    (0..n)
        .map(|i| {
            let (a, b) = (i.saturating_sub(3), (i + 4).min(n));
            raw[a..b].iter().sum::<f64>() / (b - a) as f64
        })
        .collect()
}

/// Input position (samples) for each 5 ms of output, `factor` times as long in all, with the
/// time put into (or taken out of) the parts that give.
fn time_map(give: &[f64], hop: usize, factor: f64) -> Vec<f64> {
    let n = give.len() as f64;
    let total = |p: f64| give.iter().map(|g| factor.powf(g * p)).sum::<f64>();
    // vowels take more of the change than their share, within reason
    let (mut a, mut b) = (0.0f64, 3.0f64);
    for _ in 0..40 {
        let m = 0.5 * (a + b);
        if (total(m) < n * factor) == (factor > 1.0) { a = m } else { b = m }
    }
    let p = 0.5 * (a + b);
    let k = n * factor / total(p);
    let mut ends = Vec::with_capacity(give.len());
    let mut acc = 0.0;
    for g in give {
        acc += factor.powf(g * p) * k;
        ends.push(acc);
    }
    let mut j = 0;
    (0..(n * factor).ceil() as usize + 1)
        .map(|i| {
            let t = i as f64;
            while j + 1 < ends.len() && ends[j] < t {
                j += 1;
            }
            let from = if j == 0 { 0.0 } else { ends[j - 1] };
            (j as f64 + ((t - from) / (ends[j] - from).max(1e-9)).clamp(0.0, 1.0)) * hop as f64
        })
        .collect()
}

/// Speech slower or faster by its vowels: consonants keep nearly their own length, as when a
/// person speaks slowly.
pub fn keep_consonants(buf: &AudioBuf, factor: f64, window: usize, search: usize, out_len: usize) -> AudioBuf {
    let hop = (buf.sample_rate as usize / 200).max(1);
    let map = time_map(&give(buf), hop, factor);
    let at = |out: usize| -> f64 {
        let i = out as f64 / hop as f64;
        let k = (i as usize).min(map.len() - 1);
        let next = map[(k + 1).min(map.len() - 1)];
        map[k] + (next - map[k]) * (i - k as f64).clamp(0.0, 1.0)
    };
    wsola_map(buf, &at, window, search, out_len)
}

/// `shifted` where the voice has a pitch and `buf` where it hasn't (s, t, breath), crossfaded.
pub fn only_voiced(buf: &AudioBuf, shifted: AudioBuf) -> AudioBuf {
    let t = track(buf);
    let hop = (buf.sample_rate as usize / 200).max(1);
    let n = buf.len().div_ceil(hop).max(1) + 1;
    let raw: Vec<f32> = (0..n).map(|i| t.hz_at(i * hop).is_some() as u8 as f32).collect();
    let m: Vec<f32> = (0..n)
        .map(|i| {
            let (a, b) = (i.saturating_sub(1), (i + 2).min(n));
            raw[a..b].iter().sum::<f32>() / (b - a) as f32
        })
        .collect();
    let mut out = shifted;
    out.resize(buf.len());
    for (o, x) in out.channels.iter_mut().zip(&buf.channels) {
        for (i, (y, x)) in o.iter_mut().zip(x).enumerate() {
            let p = i as f32 / hop as f32;
            let k = p as usize;
            let g = m[k] + (m[(k + 1).min(n - 1)] - m[k]) * (p - k as f32);
            *y = *y * g + *x * (1.0 - g);
        }
    }
    out
}

/// Levinson-Durbin: the prediction filter (1, a1, a2 …) for autocorrelation `r`.
fn levinson(r: &[f64]) -> Vec<f64> {
    let p = r.len() - 1;
    let mut a = vec![0.0; p + 1];
    a[0] = 1.0;
    let mut e = r[0];
    for i in 1..=p {
        if e <= 1e-20 {
            break;
        }
        let acc: f64 = (0..i).map(|j| a[j] * r[i - j]).sum();
        let k = (-acc / e).clamp(-0.9999, 0.9999);
        let old = a.clone();
        for j in 1..=i {
            a[j] = old[j] + k * old[i - j];
        }
        e *= 1.0 - k * k;
    }
    a
}

/// A voice taken apart by `throat`.
struct Throat {
    /// The buzz without the throat.
    source: Vec<f32>,
    /// The throat, one filter per hop.
    filters: Vec<Vec<f64>>,
}

/// Source + filter: the voice's buzz is taken out of the throat (linear prediction), moved to
/// the new pitch, and spoken through the same throat again (or one `formant` semitones smaller).
pub fn source_filter(x: &[f32], sr: u32, ratio_at: &(dyn Fn(usize) -> f64 + Sync), formant: f32) -> Vec<f32> {
    let len = x.len();
    let hop = (sr as usize / 86).max(64); // ~12 ms
    let n = 2 * hop;
    if len < n {
        return super::pitch::spectral_shift(x, 1024, ratio_at, true, formant);
    }
    let order = (sr as usize / 1000 + 4).clamp(12, 52);
    let win = hann(n);
    let warp = 2f64.powf(formant.clamp(-24.0, 24.0) as f64 / 12.0);
    let at = |i: isize| if i < 0 || i as usize >= len { 0.0 } else { x[i as usize] as f64 };
    let key = Key::new("throat").num(sr as u64).num(warp.to_bits()).sound(x);
    let kept = THROATS.get_rendering(key, |t| t.source.len() * 4 + t.filters.len() * (order + 4) * 8, || {
        let mut source = vec![0.0f32; len];
        let mut filters = Vec::new();
        let mut start = -(hop as isize);
        while start < len as isize {
            let fr: Vec<f64> = (0..n).map(|i| at(start + i as isize) * win[i] as f64).collect();
            let lags = ((order as f64 * warp.max(1.0)).ceil() as usize + 2).min(n - 1);
            let r: Vec<f64> = (0..=lags).map(|l| fr[l..].iter().zip(&fr).map(|(a, b)| a * b).sum()).collect();
            // (a little white noise keeps the filter stable on pure tones)
            let solve = |step: f64| -> Vec<f64> {
                let mut v: Vec<f64> = (0..=order)
                    .map(|k| {
                        let p = k as f64 * step;
                        let i = (p as usize).min(lags - 1);
                        r[i] + (r[i + 1] - r[i]) * (p - i as f64).clamp(0.0, 1.0)
                    })
                    .collect();
                v[0] = v[0] * 1.0001 + 1e-9;
                levinson(&v)
            };
            let a = solve(1.0);
            for i in 0..n {
                let t = start + i as isize;
                if t >= 0 && (t as usize) < len {
                    let e: f64 = a.iter().enumerate().map(|(k, c)| c * at(t - k as isize)).sum();
                    source[t as usize] += e as f32 * win[i];
                }
            }
            filters.push(if (warp - 1.0).abs() > 1e-6 { solve(warp) } else { a });
            start += hop as isize;
        }
        Throat { source, filters }
    });
    let Throat { source, filters } = &*kept;
    // (each harmonic moved whole: shifting bins one by one leaves partials between them on low voices)
    let moved = super::harmonic::harmonic_shift_as(source, &super::harmonic::track_for(x, sr), sr, ratio_at, false);
    let mut out = vec![0.0f64; len + 4 * n];
    for (f, a) in filters.iter().enumerate() {
        let start = f as isize * hop as isize - hop as isize;
        let mut y = vec![0.0f64; n + 2 * n];
        for i in 0..y.len() {
            let t = start + i as isize;
            let e = if i < n && t >= 0 && (t as usize) < len { moved[t as usize] as f64 * win[i] as f64 } else { 0.0 };
            let past: f64 = (1..=order.min(i)).map(|k| a[k] * y[i - k]).sum();
            y[i] = (e - past).clamp(-64.0, 64.0);
            if t >= 0 && (t as usize) < out.len() {
                // the ringing after the frame dies away
                let g = if i < n { 1.0 } else { 1.0 - (i - n) as f64 / (2 * n) as f64 };
                out[t as usize] += y[i] * g;
            }
        }
    }
    let rms = |e: f64| (e / len as f64).sqrt();
    let (a, b) = (rms(x.iter().map(|v| (*v as f64).powi(2)).sum()), rms(out[..len].iter().map(|v| v * v).sum()));
    let g = if b > 1e-9 { (a / b).min(8.0) } else { 0.0 };
    out.truncate(len);
    out.into_iter().map(|v| (v * g).clamp(-4.0, 4.0) as f32).collect()
}

/// What `world` falls back to without a voice.
pub fn plain_stretch(buf: &AudioBuf, factor: f64, out_len: usize) -> AudioBuf {
    buf.map_channels(|_, c| phase_vocoder(c, factor, 2048, 4, PvMode::Locked, out_len))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dsp::pitch_detect::{detect_hz, Summary};

    /// "s-aaa-s-aaa": noise, then a buzzy vowel with a formant near 800 Hz.
    fn speech(sr: u32) -> Vec<f32> {
        let mut rng = crate::dsp::stretch::Rng(7);
        let mut y = [0.0f32; 2];
        (0..sr as usize)
            .map(|i| {
                let t = (i % (sr as usize / 2)) as f32 / sr as f32;
                if t < 0.1 {
                    return rng.bi() * 0.15;
                }
                let ph = (i as f32 * 160.0 / sr as f32).fract();
                let e = if ph < 160.0 / sr as f32 { 1.0 } else { 0.0 };
                let (r, w) = (0.985f32, std::f32::consts::TAU * 800.0 / sr as f32);
                let v = e + 2.0 * r * w.cos() * y[0] - r * r * y[1];
                y = [v, y[0]];
                v * 0.2
            })
            .collect()
    }

    /// The strongest frequency's neighbourhood (a formant) by a coarse spectrum.
    fn formant(x: &[f32], sr: u32) -> f32 {
        let fr = crate::dsp::shape::stft(x, 512, 256);
        let mut m = vec![0.0f32; 257];
        fr.iter().for_each(|f| f.iter().zip(&mut m).for_each(|(c, m)| *m += c.norm()));
        let (mut num, mut den) = (0.0, 0.0);
        for (i, v) in m.iter().enumerate().skip(1) {
            let hz = i as f32 * sr as f32 / 512.0;
            if (300.0..2000.0).contains(&hz) {
                num += hz * v * v;
                den += v * v;
            }
        }
        num / den
    }

    #[test]
    fn formants_stay_when_the_pitch_moves() {
        let sr = 44100;
        let x = speech(sr);
        let vowel = &x[6000..20000];
        let b = AudioBuf::from_channels(vec![vowel.to_vec()], sr);
        let f = formant(vowel, sr);
        let up = 1.5;
        let made = [
            ("world", world(&b, 1.0, &|_| up, Shape { formant: 0.0, breath: 1.0, harmonics: false }).unwrap()),
            ("harmonics", world(&b, 1.0, &|_| up, Shape { formant: 0.0, breath: 1.0, harmonics: true }).unwrap()),
            ("filter", AudioBuf::from_channels(vec![source_filter(vowel, sr, &|_| up, 0.0)], sr)),
        ];
        for (name, y) in made {
            let y = &y.channels[0][2000..12000];
            let hz = detect_hz(y, sr, &Default::default(), Summary::Median).unwrap_or(0.0);
            assert!((hz / 240.0 - 1.0).abs() < 0.02, "{name}: {hz} Hz");
            let g = formant(y, sr);
            assert!((g / f - 1.0).abs() < 0.15, "{name}: formant {f} -> {g}");
        }
    }

    /// A low voice moved far up has no partials between its harmonics.
    #[test]
    fn a_low_voice_far_up_stays_clean() {
        let sr = 44100;
        let mut ph = 0.0f64;
        let x: Vec<f32> = (0..30000)
            .map(|i| {
                ph += (139.0 + 2.0 * (i as f64 / 4000.0).sin()) / sr as f64;
                (1..30).map(|h| (h as f64 * ph * std::f64::consts::TAU).sin() / (1.0 + ((h as f64 * 139.0 - 700.0) / 200.0).powi(2))).sum::<f64>() as f32 * 0.2
            })
            .collect();
        for up in [1.9, 2.37, 2.82] {
            let y = source_filter(&x, sr, &|_| up, 0.0);
            let y = &y[8000..8000 + 16384];
            let level = |hz: f64| {
                let (mut a, mut b) = (0.0, 0.0);
                for (i, v) in y.iter().enumerate() {
                    let w = 0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / 16384.0).cos();
                    let p = std::f64::consts::TAU * hz * i as f64 / sr as f64;
                    a += *v as f64 * w * p.cos();
                    b += *v as f64 * w * p.sin();
                }
                a.hypot(b)
            };
            let f0 = 139.0 * up;
            let most = |k: f64| (-12..=12).map(|d| level(f0 * k * (1.0 + d as f64 * 0.0025))).fold(0.0, f64::max);
            let loud = (1..=4).map(|k| most(k as f64)).fold(0.0, f64::max);
            for k in [0.5, 0.75, 1.25, 1.5] {
                let db = 20.0 * (most(k) / loud).log10();
                assert!(db < -20.0, "x{up}: a partial at {k} of the pitch, {db:.0} dB");
            }
        }
    }

    /// Twice as long: the vowels take it, the "s" stays short.
    /// A stretch down to less than one frame.
    #[test]
    fn a_tiny_stretch_is_safe() {
        let buf = AudioBuf::from_channels(vec![speech(44100)], 44100);
        for factor in [0.00001, 0.001, 0.004, 0.006] {
            for harmonics in [false, true] {
                let o = world(&buf, factor, &|_| 1.0, Shape { formant: 0.0, breath: 1.0, harmonics }).unwrap();
                assert_eq!(o.len(), (44100.0 * factor).round().max(1.0) as usize);
                assert!(o.channels[0].iter().all(|v| v.is_finite()));
            }
        }
    }

    #[test]
    fn consonants_keep_their_length() {
        let sr = 44100;
        let b = AudioBuf::from_channels(vec![speech(sr)], sr);
        let map = time_map(&give(&b), 220, 2.0);
        // output time at which the second half's vowel starts: input 0.6 s
        let at = |secs: f64| map.iter().position(|p| *p >= secs * sr as f64).unwrap() as f64 * 220.0 / sr as f64;
        let s = at(0.59) - at(0.51);
        let a = at(0.45) - at(0.2);
        assert!(s < 0.08 * 1.6, "the consonant became {s} s");
        assert!(a > 0.25 * 2.0, "the vowel became {a} s");
        let end = *map.last().unwrap();
        assert!((end / sr as f64 - 1.0).abs() < 0.02, "{end}");
    }

    #[test]
    fn consonants_are_not_pitched() {
        let sr = 44100;
        let b = AudioBuf::from_channels(vec![speech(sr)], sr);
        let quiet = AudioBuf::from_channels(vec![vec![0.0; b.len()]], sr);
        let o = only_voiced(&b, quiet);
        let rms = |x: &[f32]| (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt();
        assert!(rms(&o.channels[0][1500..3000]) > 0.9 * rms(&b.channels[0][1500..3000]));
        assert!(rms(&o.channels[0][9000..18000]) < 1e-3);
    }
}
