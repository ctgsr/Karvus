//! FL Studio's native plugins in imported projects: which Karvus device plays each one and
//! the parameter values read from the plugin's saved state. The devices themselves live in
//! `plugins::builtin::fl`; each takes FL's own controls, in FL's order and range, so a saved
//! state maps onto them one to one.

use super::parse::Slot;

/// A native effect Karvus can play: the built-in device id and its parameter values (plain
/// units, in the device's parameter order).
pub struct Native {
    pub id: &'static str,
    pub params: Vec<f32>,
    /// The device's data block (FL's saved state, for devices that need more than parameters).
    pub data: Vec<u8>,
}

/// The Karvus device for a mixer slot's FL effect, if there is one.
pub fn effect(slot: &Slot) -> Option<Native> {
    let fl = crate::plugins::builtin::fl::from_state(&slot.plugin, &slot.state)?;
    Some(Native { id: fl.0, params: fl.1, data: crate::plugins::builtin::fl::data_from_state(&slot.plugin, &slot.state) })
}
