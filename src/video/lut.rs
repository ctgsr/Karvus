//! 3D colour look-up tables from `.cube` files (the Adobe / Resolve text format), for the LUT
//! video effect. Loaded once per file (and again when it changes on disk).

use anyhow::{bail, Context, Result};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::SystemTime;

/// Largest table accepted (65³ is the usual maximum).
const MAX_SIZE: usize = 129;
/// Largest file read, in bytes.
pub const MAX_FILE: u64 = 64 << 20;

pub struct Lut {
    /// Entries per axis.
    pub size: usize,
    /// Red changes fastest, then green, then blue (as in the file), in 0..1.
    pub data: Vec<[f32; 3]>,
}

impl Lut {
    pub fn parse(text: &str) -> Result<Lut> {
        let mut size = 0usize;
        let (mut lo, mut hi) = ([0.0f32; 3], [1.0f32; 3]);
        let mut data = Vec::new();
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut it = line.split_whitespace();
            let first = it.next().unwrap_or_default();
            let nums = |it: std::str::SplitWhitespace| -> Result<[f32; 3]> {
                let v: Vec<f32> = it.take(3).map(|s| s.parse::<f32>()).collect::<Result<_, _>>().context("a number")?;
                if v.len() != 3 {
                    bail!("expected three numbers in \"{line}\"");
                }
                Ok([v[0], v[1], v[2]])
            };
            match first {
                "TITLE" => {}
                "LUT_1D_SIZE" => bail!("1D LUTs aren't supported, only 3D"),
                "LUT_3D_SIZE" => {
                    size = it.next().and_then(|s| s.parse().ok()).context("LUT_3D_SIZE")?;
                    if !(2..=MAX_SIZE).contains(&size) {
                        bail!("LUT size {size} (2 to {MAX_SIZE})");
                    }
                    data.reserve(size * size * size);
                }
                "DOMAIN_MIN" => lo = nums(it)?,
                "DOMAIN_MAX" => hi = nums(it)?,
                s if s.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '.') => {
                    let mut v = nums(line.split_whitespace())?;
                    for k in 0..3 {
                        v[k] = ((v[k] - lo[k]) / (hi[k] - lo[k]).max(1e-6)).clamp(0.0, 1.0);
                    }
                    data.push(v);
                }
                // other keywords (LUT_IN_VIDEO_RANGE…) don't change the table
                _ => {}
            }
        }
        if size == 0 {
            bail!("no LUT_3D_SIZE");
        }
        if data.len() != size * size * size {
            bail!("{} entries, expected {}", data.len(), size * size * size);
        }
        Ok(Lut { size, data })
    }

    fn at(&self, r: usize, g: usize, b: usize) -> [f32; 3] {
        self.data[(b * self.size + g) * self.size + r]
    }

    /// `c` (0..1, clamped) through the table, trilinear (as `lut_apply` in cell.wgsl).
    pub fn apply(&self, c: [f32; 3]) -> [f32; 3] {
        let n = (self.size - 1) as f32;
        let f = c.map(|v| v.clamp(0.0, 1.0) * n);
        let i0 = f.map(|v| (v.floor() as usize).min(self.size - 2));
        let t = [f[0] - i0[0] as f32, f[1] - i0[1] as f32, f[2] - i0[2] as f32];
        let mut o = [0.0f32; 3];
        for corner in 0..8 {
            let d = [corner & 1, (corner >> 1) & 1, (corner >> 2) & 1];
            let w = (0..3).map(|k| if d[k] == 1 { t[k] } else { 1.0 - t[k] }).product::<f32>();
            let v = self.at(i0[0] + d[0], i0[1] + d[1], i0[2] + d[2]);
            for k in 0..3 {
                o[k] += v[k] * w;
            }
        }
        o
    }
}

type Cache = Mutex<HashMap<PathBuf, (Option<SystemTime>, Result<Arc<Lut>, String>)>>;

fn cache() -> &'static Cache {
    static C: OnceLock<Cache> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// The table in `path` (read once, again after the file changes), or why not.
pub fn load(path: &Path) -> Result<Arc<Lut>, String> {
    let file = super::media::local_file(path, MAX_FILE).map_err(|e| format!("{e:#}"))?;
    let mtime = std::fs::metadata(&file).and_then(|m| m.modified()).ok();
    if let Some((t, r)) = cache().lock().get(path) {
        if *t == mtime {
            return r.clone();
        }
    }
    let r = std::fs::read_to_string(&file).map_err(|e| format!("{e}")).and_then(|s| Lut::parse(&s).map(Arc::new).map_err(|e| format!("{e:#}")));
    cache().lock().insert(path.to_path_buf(), (mtime, r.clone()));
    r
}

#[cfg(test)]
pub(crate) fn invert_cube(size: usize) -> String {
    let mut s = format!("TITLE \"invert\"\nLUT_3D_SIZE {size}\n");
    let n = (size - 1) as f32;
    for b in 0..size {
        for g in 0..size {
            for r in 0..size {
                s += &format!("{} {} {}\n", 1.0 - r as f32 / n, 1.0 - g as f32 / n, 1.0 - b as f32 / n);
            }
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only ordinary files of a sensible size are read (a project can name anything).
    #[test]
    fn odd_files_are_refused() {
        let dir = std::env::temp_dir().join(format!("karvus-lut-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(load(&dir).is_err(), "a folder");
        let big = dir.join("big.cube");
        std::fs::File::create(&big).unwrap().set_len(MAX_FILE + 1).unwrap();
        assert!(load(&big).is_err_and(|e| e.contains("too big")));
        #[cfg(unix)]
        assert!(load(Path::new("/dev/zero")).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn cube_files() {
        let l = Lut::parse(&invert_cube(5)).unwrap();
        let o = l.apply([0.2, 0.5, 0.9]);
        assert!((o[0] - 0.8).abs() < 1e-5 && (o[1] - 0.5).abs() < 1e-5 && (o[2] - 0.1).abs() < 1e-5, "{o:?}");
        // red changes fastest: a table that only keeps red
        let mut s = "LUT_3D_SIZE 2\n".to_string();
        for _b in 0..2 {
            for _g in 0..2 {
                for r in 0..2 {
                    s += &format!("{r} 0 0\n");
                }
            }
        }
        assert_eq!(Lut::parse(&s).unwrap().apply([1.0, 1.0, 1.0]), [1.0, 0.0, 0.0]);
        // a domain other than 0..1
        let d = Lut::parse("LUT_3D_SIZE 2\nDOMAIN_MIN 0 0 0\nDOMAIN_MAX 2 2 2\n0 0 0\n2 0 0\n0 2 0\n2 2 0\n0 0 2\n2 0 2\n0 2 2\n2 2 2\n").unwrap();
        assert!((d.apply([0.3, 0.6, 0.9])[1] - 0.6).abs() < 1e-5);
        assert!(Lut::parse("LUT_3D_SIZE 3\n0 0 0\n").is_err(), "too few entries");
        assert!(Lut::parse("LUT_1D_SIZE 16\n").is_err());
    }
}
