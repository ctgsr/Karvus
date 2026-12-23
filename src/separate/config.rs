//! What a separation model looks like: read from the `.yaml` that comes with it, or from the
//! table of known models (`assets/separate/roformers.json`, made from the model data of
//! Ultimate Vocal Remover, MIT License, © 2022 Ultimate Vocal Remover).

use anyhow::{Result, anyhow, bail};
use serde::Deserialize;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(default)]
pub struct Net {
    pub dim: u32,
    pub depth: u32,
    pub num_stems: u32,
    /// Mel-Band RoFormer: bands on the mel scale. BS-RoFormer: `freqs_per_bands`.
    pub num_bands: Option<u32>,
    pub freqs_per_bands: Option<Vec<u32>>,
    pub dim_head: u32,
    pub heads: u32,
    pub stft_n_fft: u32,
    pub stft_hop_length: u32,
    pub stft_win_length: u32,
    pub stft_normalized: bool,
    pub mask_estimator_depth: u32,
    pub mlp_expansion_factor: u32,
    pub zero_dc: bool,
    pub skip_connection: bool,
}

impl Default for Net {
    fn default() -> Self {
        Self { dim: 0, depth: 0, num_stems: 1, num_bands: None, freqs_per_bands: None, dim_head: 64, heads: 8, stft_n_fft: 2048, stft_hop_length: 441, stft_win_length: 2048, stft_normalized: false, mask_estimator_depth: 1, mlp_expansion_factor: 4, zero_dc: true, skip_connection: false }
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Config {
    /// The config file's name.
    #[serde(default)]
    pub yaml: String,
    #[serde(rename = "model")]
    pub net: Net,
    /// Samples worked on at a time, and how many times each one is covered.
    pub chunk: u32,
    pub overlap: u32,
    /// What the model tells apart. With a `target`, it only makes that one and the other is
    /// the rest of the mix.
    pub stems: Vec<String>,
    pub target: Option<String>,
}

#[derive(Clone, Debug)]
enum Y {
    One(String),
    Many(Vec<String>),
}

impl Y {
    fn one(&self) -> Option<&str> {
        match self {
            Y::One(s) if !s.is_empty() && s != "null" && s != "~" => Some(s),
            _ => None,
        }
    }
}

fn plain(s: &str) -> String {
    let s = s.trim();
    let s = if s.starts_with("!!") { s.split_once(' ').map_or("", |x| x.1).trim() } else { s };
    s.trim_matches(|c| c == '"' || c == '\'').to_string()
}

/// The part of YAML these files use: sections of `key: value`, with lists.
fn yaml(text: &str) -> HashMap<String, HashMap<String, Y>> {
    let mut out: HashMap<String, HashMap<String, Y>> = HashMap::new();
    let (mut section, mut key) = (String::new(), String::new());
    for line in text.lines() {
        let line = line.split_once(" #").map_or(line, |x| x.0).trim_end();
        let s = line.trim_start();
        if s.is_empty() || s.starts_with('#') {
            continue;
        }
        if let Some(item) = s.strip_prefix("- ") {
            if let Some(v) = out.get_mut(&section).and_then(|m| m.get_mut(&key)) {
                match v {
                    Y::Many(l) => l.push(plain(item)),
                    Y::One(_) => *v = Y::Many(vec![plain(item)]),
                }
            }
            continue;
        }
        let Some((k, v)) = s.split_once(':') else { continue };
        if line.len() == s.len() {
            section = k.to_string();
            key.clear();
            out.entry(section.clone()).or_default();
            continue;
        }
        key = k.trim().to_string();
        let v = plain(v);
        let v = match v.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
            Some(l) => Y::Many(l.split(',').map(plain).filter(|s| !s.is_empty()).collect()),
            None => Y::One(v),
        };
        out.entry(section.clone()).or_default().insert(key.clone(), v);
    }
    out
}

impl Config {
    /// Read a config file; an error says why the model can't run here.
    pub fn parse(name: &str, text: &str) -> Result<Config> {
        let y = yaml(text);
        let m = y.get("model").ok_or_else(|| anyhow!("{name} doesn't describe a model"))?;
        if !m.contains_key("freqs_per_bands") && !m.contains_key("num_bands") {
            bail!("only RoFormer models run in Karvus");
        }
        let get = |s: &str, k: &str| y.get(s).and_then(|m| m.get(k)).and_then(Y::one);
        let int = |s: &str, k: &str, d: u32| -> Result<u32> { get(s, k).map_or(Ok(d), |v| v.parse().map_err(|_| anyhow!("{name}: {k} isn't a number"))) };
        let flag = |k: &str, d: bool| get("model", k).map_or(d, |v| v.eq_ignore_ascii_case("true"));
        // anything else in the network changes what it computes
        const KNOWN: [&str; 26] = [
            "dim", "depth", "stereo", "num_stems", "time_transformer_depth", "freq_transformer_depth", "linear_transformer_depth", "freqs_per_bands", "num_bands", "dim_head", "heads", "attn_dropout", "ff_dropout", "flash_attn", "dim_freqs_in", "sample_rate", "stft_n_fft", "stft_hop_length",
            "stft_win_length", "stft_normalized", "stft_window_fn", "zero_dc", "mask_estimator_depth", "mlp_expansion_factor", "use_torch_checkpoint", "skip_connection",
        ];
        if let Some(k) = m.iter().filter(|(k, v)| !KNOWN.contains(&k.as_str()) && !k.starts_with("multi_stft") && v.one().is_none_or(|v| !v.eq_ignore_ascii_case("false"))).map(|x| x.0).min() {
            bail!("this kind of RoFormer ({k}) doesn't run in Karvus");
        }
        if !flag("stereo", false) {
            bail!("it isn't a stereo model");
        }
        if int("audio", "sample_rate", 44100)? != 44100 || int("model", "sample_rate", 44100)? != 44100 || get("inference", "resample").is_some_and(|v| v.eq_ignore_ascii_case("true")) {
            bail!("it doesn't work at 44.1 kHz");
        }
        if int("model", "time_transformer_depth", 1)? != 1 || int("model", "freq_transformer_depth", 1)? != 1 || int("model", "linear_transformer_depth", 0)? != 0 {
            bail!("this kind of RoFormer doesn't run in Karvus");
        }
        let list = |s: &str, k: &str| match y.get(s).and_then(|m| m.get(k)) {
            Some(Y::Many(v)) => v.clone(),
            _ => Vec::new(),
        };
        let bands = list("model", "freqs_per_bands").iter().map(|v| v.parse()).collect::<Result<Vec<u32>, _>>().map_err(|_| anyhow!("{name}: freqs_per_bands isn't a list of numbers"))?;
        let c = Config {
            yaml: name.to_string(),
            net: Net {
                dim: int("model", "dim", 0)?,
                depth: int("model", "depth", 0)?,
                num_stems: int("model", "num_stems", 1)?,
                num_bands: m.contains_key("num_bands").then(|| int("model", "num_bands", 60)).transpose()?,
                freqs_per_bands: (!bands.is_empty()).then_some(bands),
                dim_head: int("model", "dim_head", 64)?,
                heads: int("model", "heads", 8)?,
                stft_n_fft: int("model", "stft_n_fft", 2048)?,
                stft_hop_length: int("model", "stft_hop_length", 441)?,
                stft_win_length: int("model", "stft_win_length", 2048)?,
                stft_normalized: flag("stft_normalized", false),
                mask_estimator_depth: int("model", "mask_estimator_depth", 1)?,
                mlp_expansion_factor: int("model", "mlp_expansion_factor", 4)?,
                zero_dc: flag("zero_dc", true),
                skip_connection: flag("skip_connection", false),
            },
            chunk: int("audio", "chunk_size", 352_800)?,
            overlap: int("inference", "num_overlap", 2)?,
            stems: list("training", "instruments"),
            target: get("training", "target_instrument").map(str::to_string),
        };
        c.check()?;
        Ok(c)
    }

    /// Sizes that make sense (config files come from anywhere).
    fn check(&self) -> Result<()> {
        let n = &self.net;
        let bins = n.stft_n_fft / 2 + 1;
        let ok = (1..=4096).contains(&n.dim)
            && (1..=64).contains(&n.depth)
            && (1..=16).contains(&n.num_stems)
            && (1..=64).contains(&n.heads)
            && (2..=512).contains(&n.dim_head)
            && (256..=16384).contains(&n.stft_n_fft)
            && (16..=n.stft_n_fft).contains(&n.stft_hop_length)
            && (16..=n.stft_n_fft).contains(&n.stft_win_length)
            && (n.stft_n_fft * 4..=44100 * 60).contains(&self.chunk)
            && n.mask_estimator_depth <= 8
            && n.mlp_expansion_factor <= 16
            && match (&n.freqs_per_bands, n.num_bands) {
                (Some(f), _) => f.len() <= 512 && f.iter().all(|b| *b <= bins) && f.iter().sum::<u32>() == bins,
                (None, Some(b)) => (4..=256).contains(&b),
                (None, None) => false,
            };
        if !ok {
            bail!("{} describes a model Karvus can't run", self.yaml);
        }
        if n.num_stems > 1 && self.stems.len() != n.num_stems as usize {
            bail!("{} doesn't name each stem", self.yaml);
        }
        Ok(())
    }

    /// The stems a separation gives, as shown: (names of what the model writes, the name of
    /// what is left of the mix, for models that only make one).
    pub fn names(&self) -> (Vec<String>, Option<String>) {
        let nice = |s: &str| {
            let s = s.replace('_', " ");
            let mut c = s.chars();
            match s.to_ascii_lowercase().as_str() {
                "instrument" => "Instrumental".to_string(),
                _ => c.next().map_or_else(String::new, |f| f.to_uppercase().collect::<String>() + c.as_str()),
            }
        };
        if self.net.num_stems > 1 {
            return (self.stems.iter().map(|s| nice(s)).collect(), None);
        }
        let main = self.target.clone().or_else(|| self.stems.first().cloned()).unwrap_or_else(|| "Vocals".into());
        let rest = self.stems.iter().find(|s| !s.eq_ignore_ascii_case(&main)).map(String::as_str).unwrap_or("Rest");
        // "other" next to vocals is the whole backing
        let vocal = |s: &str| s.eq_ignore_ascii_case("vocals");
        let other = |s: &str| s.eq_ignore_ascii_case("other");
        let main_name = if other(&main) && vocal(rest) { "Instrumental".into() } else { nice(&main) };
        let rest_name = if other(rest) && vocal(&main) { "Instrumental".into() } else { nice(rest) };
        (vec![main_name], Some(rest_name))
    }
}

fn table() -> &'static HashMap<String, Config> {
    static TABLE: std::sync::OnceLock<HashMap<String, Config>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t: HashMap<String, Config> = serde_json::from_str(include_str!("../../assets/separate/roformers.json")).expect("checked by a test");
        t.insert(super::SIX_MD5.into(), Config::parse(super::SIX_YAML, super::SIX_CONFIG).expect("checked by a test"));
        t
    })
}

/// The known models, by the MD5 of the last 10,000 KiB of their file (as UVR names them).
pub fn known(md5: &str) -> Option<Config> {
    table().get(md5).cloned()
}

/// A known config by its file name.
pub fn known_yaml(name: &str) -> Option<Config> {
    table().values().find(|c| c.yaml == name).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_models() {
        let t: HashMap<String, Config> = serde_json::from_str(include_str!("../../assets/separate/roformers.json")).unwrap();
        assert!(t.len() > 30);
        for (h, c) in &t {
            assert_eq!(h.len(), 32);
            c.check().unwrap_or_else(|e| panic!("{}: {e}", c.yaml));
            let (made, rest) = c.names();
            assert_eq!(made.len(), c.net.num_stems as usize, "{}", c.yaml);
            assert_eq!(rest.is_some(), c.net.num_stems == 1);
        }
        let six = known(super::super::SIX_MD5).unwrap();
        assert_eq!(six.names().0, ["Bass", "Drums", "Other", "Vocals", "Guitar", "Piano"]);
        assert_eq!((six.chunk, six.net.freqs_per_bands.unwrap().len()), (588_800, 62));
    }

    #[test]
    fn configs_and_reasons() {
        let good = "audio:\n  chunk_size: 352800\nmodel:\n  dim: 256\n  depth: 12\n  stereo: true\n  num_bands: 60 # mel\n  multi_stft_resolutions_window_sizes: !!python/tuple\n  - 4096\n  - 2048\n  use_pope: false\ntraining:\n  instruments:\n  - vocals\n  - other\n  target_instrument: vocals\ninference:\n  num_overlap: 4\n";
        let c = Config::parse("a.yaml", good).unwrap();
        assert_eq!((c.net.num_bands, c.chunk, c.overlap), (Some(60), 352_800, 4));
        assert_eq!(c.names(), (vec!["Vocals".to_string()], Some("Instrumental".to_string())));
        for (from, to, why) in [("use_pope: false", "use_pope: true", "use_pope"), ("stereo: true", "stereo: false", "stereo"), ("num_bands: 60 # mel", "n_mels: 60", "RoFormer"), ("dim: 256", "dim: 256000", "can't run"), ("dim: 256", "dim: x", "number")] {
            let e = Config::parse("a.yaml", &good.replace(from, to)).unwrap_err().to_string();
            assert!(e.contains(why), "{e}");
        }
        assert!(Config::parse("a.yaml", "").is_err());
    }
}
