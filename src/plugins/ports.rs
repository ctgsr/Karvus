//! Control ports of LADSPA and LV2 plugins: plain floats with a range, shown and automated
//! as 0..1 like every other plugin parameter.

#[derive(Clone, Debug, PartialEq)]
pub struct Range {
    pub min: f32,
    pub max: f32,
    pub default: f32,
    pub log: bool,
    pub integer: bool,
    pub toggled: bool,
    /// Named values (LV2 scale points); with `choices` only these are allowed.
    pub points: Vec<(f32, String)>,
    pub choices: bool,
    pub unit: String,
}

impl Default for Range {
    fn default() -> Self {
        Self { min: 0.0, max: 1.0, default: 0.0, log: false, integer: false, toggled: false, points: Vec::new(), choices: false, unit: String::new() }
    }
}

impl Range {
    /// Make the numbers usable whatever the plugin says.
    pub fn fixed(mut self) -> Self {
        if !self.min.is_finite() {
            self.min = 0.0;
        }
        if !self.max.is_finite() {
            self.max = self.min + 1.0;
        }
        if self.max < self.min {
            std::mem::swap(&mut self.min, &mut self.max);
        }
        if self.max == self.min {
            self.max = self.min + 1.0;
        }
        if self.log && self.min * self.max <= 0.0 {
            self.log = false;
        }
        if !self.default.is_finite() {
            self.default = self.min;
        }
        self.default = self.default.clamp(self.min, self.max);
        self.points.retain(|p| p.0.is_finite());
        self.points.sort_by(|a, b| a.0.total_cmp(&b.0));
        self.choices &= self.points.len() > 1;
        self
    }
    pub fn steps(&self) -> u32 {
        if self.toggled {
            1
        } else if self.choices {
            self.points.len() as u32 - 1
        } else if self.integer {
            (self.max - self.min).round().clamp(1.0, 100_000.0) as u32
        } else {
            0
        }
    }
    pub fn to_norm(&self, v: f32) -> f64 {
        if self.choices {
            let i = self.nearest(v);
            return i as f64 / (self.points.len() - 1) as f64;
        }
        let (v, a, b) = (v.clamp(self.min, self.max) as f64, self.min as f64, self.max as f64);
        if self.log { (v / a).ln() / (b / a).ln() } else { (v - a) / (b - a) }
    }
    pub fn from_norm(&self, n: f64) -> f32 {
        let n = if n.is_finite() { n.clamp(0.0, 1.0) } else { 0.0 };
        if self.toggled {
            return if n >= 0.5 { self.max } else { self.min };
        }
        if self.choices {
            return self.points[(n * (self.points.len() - 1) as f64).round() as usize].0;
        }
        let (a, b) = (self.min as f64, self.max as f64);
        let v = if self.log { a * (b / a).powf(n) } else { a + (b - a) * n };
        (if self.integer { v.round() } else { v } as f32).clamp(self.min, self.max)
    }
    fn nearest(&self, v: f32) -> usize {
        (0..self.points.len()).min_by(|&a, &b| (self.points[a].0 - v).abs().total_cmp(&(self.points[b].0 - v).abs())).unwrap_or(0)
    }
    pub fn text(&self, v: f32) -> String {
        if let Some(p) = self.points.iter().find(|p| (p.0 - v).abs() < 1e-4 * (self.max - self.min).abs().max(1e-3)) {
            return p.1.clone();
        }
        if self.toggled {
            return if v > (self.min + self.max) * 0.5 { "On" } else { "Off" }.into();
        }
        let n = if self.integer {
            format!("{v:.0}")
        } else if v.abs() >= 100.0 {
            format!("{v:.1}")
        } else if v.abs() >= 1.0 {
            format!("{v:.2}")
        } else {
            format!("{v:.3}")
        };
        if self.unit.is_empty() { n } else { format!("{n} {}", self.unit) }
    }
}

/// Values by port name / symbol, as these formats save their state.
pub fn save(values: impl Iterator<Item = (String, f32)>) -> Vec<u8> {
    let m: std::collections::BTreeMap<String, f32> = values.filter(|v| v.1.is_finite()).collect();
    serde_json::to_vec(&m).unwrap_or_default()
}

pub fn load(data: &[u8]) -> Option<std::collections::BTreeMap<String, f32>> {
    serde_json::from_slice(data).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_map_both_ways() {
        let log = Range { min: 20.0, max: 20_000.0, default: 1000.0, log: true, ..Default::default() }.fixed();
        assert!((log.from_norm(0.5) - 632.45).abs() < 0.1);
        assert!((log.to_norm(log.from_norm(0.3)) - 0.3).abs() < 1e-5);
        let int = Range { min: 1.0, max: 5.0, integer: true, ..Default::default() }.fixed();
        assert_eq!((int.from_norm(0.4), int.steps()), (3.0, 4));
        let on = Range { toggled: true, ..Default::default() }.fixed();
        assert_eq!((on.from_norm(0.6), on.text(1.0).as_str()), (1.0, "On"));
        let pick = Range { min: 0.0, max: 9.0, points: vec![(9.0, "Saw".into()), (0.0, "Sine".into()), (3.0, "Square".into())], choices: true, ..Default::default() }.fixed();
        assert_eq!((pick.from_norm(0.5), pick.to_norm(3.0), pick.text(9.0).as_str()), (3.0, 0.5, "Saw"));
        // nonsense from a plugin
        let bad = Range { min: f32::NAN, max: f32::INFINITY, default: 7.0, log: true, ..Default::default() }.fixed();
        assert!(bad.from_norm(0.5).is_finite() && bad.from_norm(f64::NAN).is_finite() && bad.default <= bad.max);
    }
}
