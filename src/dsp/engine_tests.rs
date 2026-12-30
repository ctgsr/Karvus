//! What an engine that stretches and shifts at once must do.

use crate::audio::AudioBuf;
use crate::dsp::rt::track::tests::voice;

type Engine<'a> = &'a dyn Fn(&AudioBuf, f64, &(dyn Fn(usize) -> f64 + Sync)) -> AudioBuf;

fn cents(x: &[f32], sr: u32, want: f64) -> f64 {
    let st = crate::dsp::pitch_detect::DetectSettings { min_hz: 40.0, max_hz: 2000.0, ..Default::default() };
    let hz = crate::dsp::pitch_detect::detect_hz(x, sr, &st, crate::dsp::pitch_detect::Summary::Median).unwrap_or(1.0);
    1200.0 * (hz as f64 / want).log2()
}

pub fn check(f: Engine, within: f64) {
    let rms = |x: &[f32]| (x.iter().map(|v| v * v).sum::<f32>() / x.len() as f32).sqrt();
    let v = voice(48_000.0, 48_000, |_| 220.0);
    let x = AudioBuf::from_channels(vec![v.clone(), v], 48_000);
    for (stretch, ratio) in [(1.0, 1.5), (1.0, 0.5), (2.0, 1.0), (0.5, 1.0), (3.0, 1.25)] {
        let y = f(&x, stretch, &|_| ratio);
        assert_eq!(y.len(), (48_000.0 * stretch) as usize);
        let mid = &y.channels[0][y.len() / 5..y.len() * 4 / 5];
        let c = cents(mid, 48_000, 220.0 * ratio);
        assert!(c.abs() < within, "{stretch} x, {ratio}: {c} cents");
        let level = rms(mid) / rms(&x.channels[0]);
        assert!((0.6..1.6).contains(&level), "{stretch} x, {ratio}: level {level}");
        assert!(y.channels[0].iter().zip(&y.channels[1]).all(|(a, b)| (a - b).abs() < 1e-3), "both sides alike");
        assert_eq!(f(&x, stretch, &|_| ratio).channels, y.channels, "the same every time");
    }
    // a curve: up a fourth halfway, in the right place
    let y = f(&x, 1.0, &|i| if i < 24_000 { 1.0 } else { 4.0 / 3.0 });
    for (part, want) in [(4_000..19_000, 220.0), (29_000..44_000, 220.0 * 4.0 / 3.0)] {
        let c = cents(&y.channels[0][part], 48_000, want);
        assert!(c.abs() < within * 1.5, "{want}: {c} cents");
    }
    // a hit stays where it is
    let mut hit = AudioBuf::new(1, 24_000, 48_000);
    for i in 0..400 {
        hit.channels[0][12_000 + i] = ((i * 7919) % 200) as f32 / 100.0 - 1.0;
    }
    for stretch in [1.0, 2.0] {
        let y = f(&hit, stretch, &|_| 1.2);
        let (mut sum, mut at) = (0.0f64, 0.0f64);
        for (i, v) in y.channels[0].iter().enumerate() {
            sum += (v * v) as f64;
            at += (v * v) as f64 * i as f64;
        }
        assert!((at / sum - 12_200.0 * stretch).abs() < 900.0 * stretch, "{stretch}: {}", at / sum);
    }
    // odd lengths
    for n in [1usize, 2, 100, 3000] {
        for s in [0.25, 1.0, 5.0] {
            let y = f(&AudioBuf::from_channels(vec![vec![0.5; n]], 44_100), s, &|_| 2.0);
            assert_eq!(y.len(), ((n as f64 * s).round() as usize).max(1));
            assert!(y.channels[0].iter().all(|v| v.is_finite() && v.abs() < 8.0));
        }
    }
    assert!(f(&AudioBuf::new(1, 0, 44_100), 2.0, &|_| 1.0).is_empty());
    // a file may claim any sample rate
    for rate in [0, 1, 60, 3000, 8000, 192_000, 768_000, 50_000_000, 1 << 31, u32::MAX] {
        for ratio in [0.1, 1.0, 10.0] {
            let y = f(&AudioBuf::from_channels(vec![x.channels[0][..6000].to_vec()], rate), 1.5, &|_| ratio);
            assert_eq!((y.len(), y.sample_rate), (9000, rate));
            assert!(y.channels[0].iter().all(|v| v.is_finite() && v.abs() < 8.0), "{rate} Hz");
        }
    }
}
