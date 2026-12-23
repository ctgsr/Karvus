//! Turns a RoFormer checkpoint into the GGUF file the helper reads (`third_party/bsroformer`,
//! whose `convert_to_gguf.py` this follows, MIT License). It takes a second or two, so it is
//! done into a temporary file for each separation and nothing is kept twice on disk.

use super::ckpt::Checkpoint;
use super::config::Config;
use anyhow::{Context, Result, anyhow, bail};
use std::collections::{HashMap, HashSet};
use std::io::{BufWriter, Write};
use std::path::Path;

/// The weights' names in the GGUF file. None: not a part of the plain networks.
fn name(key: &str) -> Option<String> {
    let p: Vec<&str> = key.split('.').collect();
    let suffix = match *p.last()? {
        "gamma" | "weight" => "weight",
        "beta" | "bias" => "bias",
        _ => return None,
    };
    let num = |s: &str| s.parse::<u32>().ok();
    match p.as_slice() {
        ["layers", l, t @ ("0" | "1"), rest @ ..] => {
            let (l, t) = (num(l)?, if *t == "0" { "time" } else { "freq" });
            let what = match rest {
                ["norm", _] => "norm",
                ["layers", "0", "0", "norm", _] => "attn_norm",
                ["layers", "0", "0", "to_qkv", _] => "attn_qkv",
                ["layers", "0", "0", "to_out", "0", _] => "attn_out",
                ["layers", "0", "0", "to_gates", _] => "attn_gate",
                ["layers", "0", "1", "net", "0", _] => "ff_norm",
                ["layers", "0", "1", "net", "1", _] => "ff_in",
                ["layers", "0", "1", "net", "4", _] => "ff_out",
                _ => return None,
            };
            Some(format!("blk.{l}.{t}_{what}.{suffix}"))
        }
        ["band_split", "to_features", b, w @ ("0" | "1"), _] => Some(format!("band_split.{}.{}.{suffix}", num(b)?, if *w == "0" { "norm" } else { "linear" })),
        ["mask_estimators", e, "to_freqs", f, "0", l, _] => Some(format!("mask_est.{}.freq.{}.mlp.{}.{suffix}", num(e)?, num(f)?, num(l)?)),
        ["final_norm", _] => Some(format!("final_norm.{suffix}")),
        _ => None,
    }
}

/// Which STFT bins each band covers.
struct Bands {
    /// Bins of both channels (2f, 2f + 1), band after band.
    indices: Vec<i32>,
    per_band: Vec<i32>,
    per_freq: Vec<i32>,
}

/// The mel bands as librosa's (Slaney's) filter bank has them: a bin belongs to a band where
/// its triangle is above zero.
fn mel_bands(n_mels: usize, n_fft: usize) -> Result<Bands> {
    let (sr, bins) = (44100.0f64, n_fft / 2 + 1);
    let step = 200.0 / 3.0;
    let log = (6.4f64).ln() / 27.0;
    let to_hz = |m: f64| if m >= 15.0 { 1000.0 * (log * (m - 15.0)).exp() } else { step * m };
    let top = 15.0 + (sr / 2.0 / 1000.0).ln() / log;
    let f: Vec<f64> = (0..n_mels + 2).map(|i| to_hz(top * i as f64 / (n_mels + 1) as f64)).collect();
    let mut b = Bands { indices: Vec::new(), per_band: Vec::new(), per_freq: vec![0; bins] };
    for m in 0..n_mels {
        let mut n = 0;
        for k in 0..bins {
            let hz = k as f64 * sr / n_fft as f64;
            let w = ((hz - f[m]) / (f[m + 1] - f[m])).min((f[m + 2] - hz) / (f[m + 2] - f[m + 1]));
            // (the first and last bin always count)
            if w > 0.0 && (w * 2.0 / (f[m + 2] - f[m])) as f32 > 0.0 || (m, k) == (0, 0) || (m, k) == (n_mels - 1, bins - 1) {
                b.indices.extend([2 * k as i32, 2 * k as i32 + 1]);
                b.per_freq[k] += 1;
                n += 1;
            }
        }
        b.per_band.push(n);
    }
    if b.per_freq.contains(&0) || b.per_band.contains(&0) {
        bail!("the model's bands don't cover every frequency");
    }
    Ok(b)
}

fn bands(c: &Config) -> Result<Bands> {
    let n_fft = c.net.stft_n_fft as usize;
    match (&c.net.freqs_per_bands, c.net.num_bands) {
        (Some(f), _) => Ok(Bands { indices: (0..2 * (n_fft / 2 + 1) as i32).collect(), per_band: f.iter().map(|x| *x as i32).collect(), per_freq: vec![1; n_fft / 2 + 1] }),
        (None, Some(n)) => mel_bands(n as usize, n_fft),
        (None, None) => bail!("the model has no bands"),
    }
}

const F32: u32 = 0;
const F16: u32 = 1;
const I32: u32 = 26;

#[derive(Default)]
struct Head {
    kv: Vec<u8>,
    n: u64,
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    out.extend((s.len() as u64).to_le_bytes());
    out.extend(s.as_bytes());
}

impl Head {
    fn put(&mut self, key: &str, ty: u32, v: &[u8]) {
        put_str(&mut self.kv, key);
        self.kv.extend(ty.to_le_bytes());
        self.kv.extend(v);
        self.n += 1;
    }
    fn u32(&mut self, key: &str, v: u32) {
        self.put(key, 4, &v.to_le_bytes());
    }
    fn bool(&mut self, key: &str, v: bool) {
        self.put(key, 7, &[v as u8]);
    }
}

fn pad(n: u64) -> u64 {
    n.next_multiple_of(32)
}

/// The shapes the network must have (as PyTorch writes them), so a file that doesn't match
/// its config is an error here and not a crash in the helper.
fn wanted(c: &Config, per_band: &[i32], mask_layers: u32) -> HashMap<String, Vec<usize>> {
    let n = &c.net;
    let (dim, heads, inner) = (n.dim as usize, n.heads as usize, (n.heads * n.dim_head) as usize);
    let mut w = HashMap::new();
    for l in 0..n.depth {
        for t in ["time", "freq"] {
            let p = format!("blk.{l}.{t}");
            w.insert(format!("{p}_attn_norm.weight"), vec![dim]);
            w.insert(format!("{p}_attn_qkv.weight"), vec![inner * 3, dim]);
            w.insert(format!("{p}_attn_gate.weight"), vec![heads, dim]);
            w.insert(format!("{p}_attn_gate.bias"), vec![heads]);
            w.insert(format!("{p}_attn_out.weight"), vec![dim, inner]);
            w.insert(format!("{p}_ff_norm.weight"), vec![dim]);
            w.insert(format!("{p}_ff_in.weight"), vec![dim * 4, dim]);
            w.insert(format!("{p}_ff_in.bias"), vec![dim * 4]);
            w.insert(format!("{p}_ff_out.weight"), vec![dim, dim * 4]);
            w.insert(format!("{p}_ff_out.bias"), vec![dim]);
        }
    }
    for (b, f) in per_band.iter().enumerate() {
        // stereo, and complex numbers
        let io = *f as usize * 4;
        w.insert(format!("band_split.{b}.norm.weight"), vec![io]);
        w.insert(format!("band_split.{b}.linear.weight"), vec![dim, io]);
        w.insert(format!("band_split.{b}.linear.bias"), vec![dim]);
        // the masks: layers `mlp` wide with a tanh between them, then twice the output for a gate
        let mlp = dim * n.mlp_expansion_factor as usize;
        for s in 0..n.num_stems {
            for d in 0..mask_layers {
                let i = if d == 0 { dim } else { mlp };
                let o = if d + 1 == mask_layers { io * 2 } else { mlp };
                w.insert(format!("mask_est.{s}.freq.{b}.mlp.{}.weight", d * 2), vec![o, i]);
                w.insert(format!("mask_est.{s}.freq.{b}.mlp.{}.bias", d * 2), vec![o]);
            }
        }
    }
    w
}

/// Write `ckpt` as a GGUF file. `keep_on(done)` is told how far it is (0..1); false stops.
pub fn convert(ckpt: &Path, c: &Config, out: &Path, keep_on: &dyn Fn(f32) -> bool) -> Result<()> {
    let bands = bands(c)?;
    let mut ck = Checkpoint::open(ckpt)?;
    // (BS-RoFormers have as many mask layers as their config says, Mel-Band ones one more)
    let deep = c.net.mask_estimator_depth;
    let layers = (1..=deep + 1).rev().find(|l| ck.tensors.iter().any(|t| t.0 == format!("mask_estimators.0.to_freqs.0.0.{}.weight", (l - 1) * 2))).filter(|l| *l >= deep).ok_or_else(|| anyhow!("the model doesn't match its config (its masks)"))?;
    let mut want = wanted(c, &bands.per_band, layers);
    // what goes in: (name, tensor)
    let mut list = Vec::new();
    let mut seen = HashSet::new();
    for (key, t) in ck.tensors.clone() {
        if ["freq_indices", "num_bands_per_freq", "num_freqs_per_band", "freqs_per_band"].iter().any(|b| key.ends_with(b)) {
            continue;
        }
        if key.ends_with("rotary_embed.freqs") {
            // the engine has the usual ones built in
            let half = t.len();
            let v = ck.read(&t)?;
            if half * 2 != c.net.dim_head as usize || v.iter().enumerate().any(|(i, f)| (f - 10000f32.powf(-(i as f32) / half as f32)).abs() > 1e-3) {
                bail!("this kind of RoFormer (its own rotary frequencies) doesn't run in Karvus");
            }
            continue;
        }
        let n = name(&key).ok_or_else(|| anyhow!("this kind of RoFormer ({key}) doesn't run in Karvus"))?;
        match want.remove(&n) {
            Some(s) if s != t.shape => bail!("the model doesn't match its config ({key} is {:?}, not {s:?})", t.shape),
            Some(_) => {}
            // (some have a norm after each transformer or at the end, some don't)
            None if (n.ends_with("_norm.weight") && t.shape == [c.net.dim as usize]) || seen.contains(&n) => {}
            None => bail!("the model doesn't match its config ({key})"),
        }
        if seen.insert(n.clone()) {
            list.push((n, t));
        }
    }
    if let Some(k) = want.keys().min() {
        bail!("the model doesn't match its config ({k} is missing)");
    }
    let arch = if c.net.freqs_per_bands.is_some() { "bs_roformer" } else { "mel_band_roformer" };
    let mut h = Head::default();
    let mut s = Vec::new();
    put_str(&mut s, arch);
    h.put("general.architecture", 8, &s);
    let k = |x: &str| format!("{arch}.{x}");
    let n = &c.net;
    h.u32(&k("dim"), n.dim);
    h.u32(&k("depth"), n.depth);
    h.u32(&k("num_bands"), bands.per_band.len() as u32);
    h.u32(&k("num_stems"), n.num_stems);
    h.u32(&k("dim_head"), n.dim_head);
    h.u32(&k("heads"), n.heads);
    h.u32(&k("sample_rate"), 44100);
    h.u32(&k("stft_n_fft"), n.stft_n_fft);
    h.u32(&k("stft_hop_length"), n.stft_hop_length);
    h.u32(&k("stft_win_length"), n.stft_win_length);
    h.bool(&k("stft_normalized"), n.stft_normalized);
    h.bool(&k("zero_dc"), n.zero_dc);
    h.bool(&k("stereo"), true);
    h.bool(&k("skip_connection"), n.skip_connection);
    h.u32(&k("mask_estimator_depth"), n.mask_estimator_depth);
    h.u32(&k("mlp_expansion_factor"), n.mlp_expansion_factor);
    h.u32(&k("linear_transformer_depth"), 0);
    h.u32(&k("default_chunk_size"), c.chunk);
    h.u32(&k("default_num_overlap"), c.overlap.clamp(1, 8));

    let ints = [("buffer_freq_indices", &bands.indices), ("buffer_num_bands_per_freq", &bands.per_freq), ("buffer_num_freqs_per_band", &bands.per_band)];
    let mut info = Vec::new();
    let mut at = 0u64;
    let mut entry = |name: &str, shape: &[usize], ty: u32, bytes: u64| {
        put_str(&mut info, name);
        info.extend((shape.len() as u32).to_le_bytes());
        // ggml counts dimensions from the inside
        for d in shape.iter().rev() {
            info.extend((*d as u64).to_le_bytes());
        }
        info.extend(ty.to_le_bytes());
        info.extend(at.to_le_bytes());
        at = pad(at + bytes);
    };
    for (n, v) in ints {
        entry(n, &[v.len()], I32, v.len() as u64 * 4);
    }
    // matrices as 16-bit floats, norms and biases in full
    let small = |shape: &[usize]| shape.len() < 2;
    for (n, t) in &list {
        let (ty, w) = if small(&t.shape) { (F32, 4) } else { (F16, 2) };
        entry(n, &t.shape, ty, t.len() as u64 * w);
    }
    let mut head = Vec::from(*b"GGUF");
    head.extend(3u32.to_le_bytes());
    head.extend(((ints.len() + list.len()) as u64).to_le_bytes());
    head.extend(h.n.to_le_bytes());
    head.extend(h.kv);
    head.extend(info);
    head.resize(pad(head.len() as u64) as usize, 0);

    let mut f = BufWriter::with_capacity(1 << 20, std::fs::File::create(out)?);
    let full = || "writing the model for the separation (is the disk full?)";
    f.write_all(&head).with_context(full)?;
    let mut write = |mut raw: Vec<u8>| {
        raw.resize(pad(raw.len() as u64) as usize, 0);
        f.write_all(&raw).with_context(full)
    };
    for (_, v) in ints {
        write(v.iter().flat_map(|x| x.to_le_bytes()).collect())?;
    }
    for (i, (_, t)) in list.iter().enumerate() {
        if !keep_on(i as f32 / list.len() as f32) {
            bail!("cancelled");
        }
        let v = ck.read(t)?;
        write(if small(&t.shape) { v.iter().flat_map(|x| x.to_le_bytes()).collect() } else { v.iter().flat_map(|x| half::f16::from_f32(*x).to_le_bytes()).collect() })?;
    }
    f.flush().with_context(full)?;
    Ok(())
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// A tiny network that matches `config`: every weight zero.
    pub fn tiny() -> (Config, Vec<(String, Vec<usize>)>) {
        let c = Config::parse("tiny.yaml", "audio:\n  chunk_size: 44100\nmodel:\n  dim: 8\n  depth: 1\n  stereo: true\n  num_stems: 1\n  freqs_per_bands: [100, 28, 1]\n  dim_head: 4\n  heads: 2\n  stft_n_fft: 256\n  stft_win_length: 256\n  stft_hop_length: 128\n  mask_estimator_depth: 1\n  mlp_expansion_factor: 2\ntraining:\n  instruments: [vocals, other]\n  target_instrument: vocals\n").unwrap();
        let mut t = Vec::new();
        for l in ["0", "1"] {
            let p = format!("layers.0.{l}.layers.0");
            for (k, s) in [("0.norm.gamma", vec![8]), ("0.to_qkv.weight", vec![24, 8]), ("0.to_gates.weight", vec![2, 8]), ("0.to_gates.bias", vec![2]), ("0.to_out.0.weight", vec![8, 8]), ("1.net.0.gamma", vec![8]), ("1.net.1.weight", vec![32, 8]), ("1.net.1.bias", vec![32]), ("1.net.4.weight", vec![8, 32]), ("1.net.4.bias", vec![8])] {
                t.push((format!("{p}.{k}"), s));
            }
        }
        for (b, f) in [100, 28, 1].into_iter().enumerate() {
            let io = f * 4;
            for (k, s) in [("0.gamma", vec![io]), ("1.weight", vec![8, io]), ("1.bias", vec![8])] {
                t.push((format!("band_split.to_features.{b}.{k}"), s));
            }
            for (k, s) in [("0.weight", vec![16, 8]), ("0.bias", vec![16]), ("2.weight", vec![io * 2, 16]), ("2.bias", vec![io * 2])] {
                t.push((format!("mask_estimators.0.to_freqs.{b}.0.{k}"), s));
            }
        }
        (c, t)
    }

    pub fn write(path: &Path, t: &[(String, Vec<usize>)]) {
        let v: Vec<(&str, &[usize], Vec<f32>)> = t.iter().map(|(n, s)| (n.as_str(), s.as_slice(), vec![0.0; s.iter().product()])).collect();
        super::super::ckpt::tests::write(path, &v, None);
    }

    #[test]
    fn converts_and_refuses() {
        let (c, mut t) = tiny();
        let ck = crate::video::TempFile::new("karvus_conv", "ckpt").unwrap();
        let out = crate::video::TempFile::new("karvus_conv", "gguf").unwrap();
        write(&ck.0, &t);
        convert(&ck.0, &c, &out.0, &|_| true).unwrap();
        let g = std::fs::read(&out.0).unwrap();
        assert_eq!((&g[..4], g.len() % 32), (&b"GGUF"[..], 0));
        assert!(convert(&ck.0, &c, &out.0, &|_| false).is_err(), "stops when told");
        // a layer the engine doesn't know, one missing, and one of another size
        let fails = |t: &[(String, Vec<usize>)]| {
            write(&ck.0, t);
            convert(&ck.0, &c, &out.0, &|_| true).unwrap_err().to_string()
        };
        t.push(("layers.0.0.layers.0.0.pope.weight".into(), vec![4]));
        assert!(fails(&t).contains("pope"));
        t.pop();
        let last = t.pop().unwrap();
        assert!(fails(&t).contains("missing"));
        t.push((last.0, vec![3]));
        assert!(fails(&t).contains("doesn't match"));
    }

    #[test]
    fn mel_bands_cover_everything() {
        let b = mel_bands(60, 2048).unwrap();
        assert_eq!(b.per_band.len(), 60);
        assert_eq!(b.indices.len(), 2 * b.per_band.iter().sum::<i32>() as usize);
        assert!(b.per_freq.iter().all(|n| (1..=2).contains(n)));
    }
}
