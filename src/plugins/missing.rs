//! Stands in for a plugin that isn't installed here, in a song shared with someone who has it:
//! it keeps the settings and lets the sound through (an instrument is silent).

use super::*;

/// The end of a slot's name while its plugin isn't here.
pub const SUFFIX: &str = " (not installed)";
/// ... or while the user hasn't said yes to the settings someone else sent for it.
pub const WAITS: &str = " (not loaded)";

pub struct Missing {
    r: PluginRef,
    pub state: Option<Vec<u8>>,
    pub values: Vec<f64>,
    instrument: bool,
}

impl Missing {
    pub fn new(r: PluginRef, instrument: bool) -> Self {
        Self { r, state: None, values: Vec::new(), instrument }
    }
}

impl Plugin for Missing {
    fn name(&self) -> String {
        self.r.name.clone()
    }
    fn format(&self) -> Format {
        self.r.format
    }
    fn param_count(&mut self) -> usize {
        self.values.len()
    }
    fn param_info(&mut self, index: usize) -> Option<ParamInfo> {
        self.values.get(index).map(|v| ParamInfo { name: format!("Parameter {}", index + 1), value: *v, default: 0.0, steps: 0 })
    }
    fn set_param(&mut self, index: usize, v: f64) {
        if index < 4096 && index >= self.values.len() {
            self.values.resize(index + 1, 0.0);
        }
        if let Some(x) = self.values.get_mut(index) {
            *x = v;
        }
    }
    fn param_text(&mut self, _: usize) -> String {
        String::new()
    }
    fn main_channels(&mut self) -> (usize, usize) {
        (2, 2)
    }
    fn is_instrument(&mut self) -> bool {
        self.instrument
    }
    fn activate(&mut self, _: f64, _: usize) -> Result<()> {
        Ok(())
    }
    fn deactivate(&mut self) {}
    fn is_active(&self) -> bool {
        true
    }
    fn process_block(&mut self, input: [&[f32]; 2], output: [&mut [f32]; 2], _: &[MidiEvent]) {
        for (i, o) in input.into_iter().zip(output) {
            if self.instrument || i.len() != o.len() { o.fill(0.0) } else { o.copy_from_slice(i) }
        }
    }
    fn latency(&mut self) -> usize {
        0
    }
    fn has_editor(&mut self) -> bool {
        false
    }
    fn open_editor(&mut self) -> Result<()> {
        Err(anyhow::anyhow!("{} isn't installed here", self.r.name))
    }
    fn close_editor(&mut self) {}
    fn editor_open(&self) -> bool {
        false
    }
    fn idle(&mut self) {}
    fn save_state(&mut self) -> Option<Vec<u8>> {
        self.state.clone()
    }
    fn load_state(&mut self, data: &[u8]) -> bool {
        self.state = Some(data.to_vec());
        true
    }
}
