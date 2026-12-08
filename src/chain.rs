//! Effects chain: built-in effects and hosted plugins in any order.

use crate::audio::AudioBuf;
use crate::dsp::effects::EffectType;
use crate::plugins::Plugin;
use anyhow::Result;

pub enum SlotKind {
    Builtin { ty: EffectType, values: Vec<f32> },
    Plugin { plugin: Box<dyn Plugin>, tail: f32, filter: String },
}

pub struct Slot {
    pub id: u64,
    pub kind: SlotKind,
    pub enabled: bool,
    /// Dry/wet mix 0..1.
    pub mix: f32,
    pub expanded: bool,
}

impl Slot {
    pub fn name(&self) -> String {
        match &self.kind {
            SlotKind::Builtin { ty, .. } => ty.name().to_string(),
            SlotKind::Plugin { plugin, .. } => format!("{} [{}]", plugin.name(), plugin.format().label()),
        }
    }
    pub fn is_plugin(&self) -> bool {
        matches!(self.kind, SlotKind::Plugin { .. })
    }
}

/// Mix dry and wet signals that may differ in length/channels.
pub fn mix(dry: &AudioBuf, wet: AudioBuf, amount: f32) -> AudioBuf {
    if amount >= 0.999 {
        return wet;
    }
    let nch = dry.num_channels().max(wet.num_channels());
    let len = dry.len().max(wet.len());
    let d = dry.with_channels(nch);
    let w = wet.with_channels(nch);
    let mut out = AudioBuf::new(nch, len, dry.sample_rate);
    for c in 0..nch {
        for i in 0..len {
            let a = d.channels[c].get(i).copied().unwrap_or(0.0);
            let b = w.channels[c].get(i).copied().unwrap_or(0.0);
            out.channels[c][i] = a * (1.0 - amount) + b * amount;
        }
    }
    out
}

/// A thread-safe snapshot of a chain containing only built-in effects.
pub type BuiltinChain = Vec<(EffectType, Vec<f32>, f32)>;

pub fn builtin_snapshot(chain: &[Slot]) -> Option<BuiltinChain> {
    let mut v = Vec::new();
    for s in chain.iter().filter(|s| s.enabled) {
        match &s.kind {
            SlotKind::Builtin { ty, values } => v.push((*ty, values.clone(), s.mix)),
            SlotKind::Plugin { .. } => return None,
        }
    }
    Some(v)
}

pub fn render_builtin(chain: &BuiltinChain, input: &AudioBuf) -> AudioBuf {
    let mut cur = input.clone();
    for (ty, vals, m) in chain {
        let wet = ty.process(vals, &cur);
        cur = mix(&cur, wet, *m);
    }
    cur
}

/// Render on the calling (UI) thread; needed whenever plugins are involved.
pub fn render(chain: &mut [Slot], input: &AudioBuf) -> Result<AudioBuf> {
    let mut cur = input.clone();
    for s in chain.iter_mut().filter(|s| s.enabled) {
        let wet = match &mut s.kind {
            SlotKind::Builtin { ty, values } => ty.process(values, &cur),
            SlotKind::Plugin { plugin, tail, .. } => crate::plugins::render(plugin.as_mut(), &cur, *tail)?,
        };
        cur = mix(&cur, wet, s.mix);
    }
    Ok(cur)
}
