//! LADSPA host. A library holds several plugins, told apart by their label (`sub_id`). They
//! have no editor and no state of their own: only control ports, saved by name. A plugin
//! with one input and one output runs twice, once per side.

use super::ports::{self, Range};
use super::{Format, MidiEvent, ParamInfo, Plugin, PluginRef};
use anyhow::{anyhow, Result};
use std::ffi::{c_char, c_int, c_ulong, c_void, CStr};
use std::path::Path;

#[repr(C)]
struct RangeHint {
    hint: c_int,
    lower: f32,
    upper: f32,
}

#[repr(C)]
struct Descriptor {
    unique_id: c_ulong,
    label: *const c_char,
    properties: c_int,
    name: *const c_char,
    maker: *const c_char,
    copyright: *const c_char,
    port_count: c_ulong,
    port_descriptors: *const c_int,
    port_names: *const *const c_char,
    port_hints: *const RangeHint,
    implementation: *mut c_void,
    instantiate: Option<unsafe extern "C" fn(*const Descriptor, c_ulong) -> *mut c_void>,
    connect_port: Option<unsafe extern "C" fn(*mut c_void, c_ulong, *mut f32)>,
    activate: Option<unsafe extern "C" fn(*mut c_void)>,
    run: Option<unsafe extern "C" fn(*mut c_void, c_ulong)>,
    run_adding: Option<unsafe extern "C" fn(*mut c_void, c_ulong)>,
    set_run_adding_gain: Option<unsafe extern "C" fn(*mut c_void, f32)>,
    deactivate: Option<unsafe extern "C" fn(*mut c_void)>,
    cleanup: Option<unsafe extern "C" fn(*mut c_void)>,
}

type DescriptorFn = unsafe extern "C" fn(c_ulong) -> *const Descriptor;

const PORT_INPUT: c_int = 1;
const PORT_CONTROL: c_int = 4;
const PORT_AUDIO: c_int = 8;

fn text(p: *const c_char) -> String {
    if p.is_null() { String::new() } else { unsafe { CStr::from_ptr(p) }.to_string_lossy().trim().to_string() }
}

/// A plugin's descriptor and its ports, read once.
struct Info {
    d: *const Descriptor,
    /// (descriptor bits, name, hint)
    ports: Vec<(c_int, String, c_int, f32, f32)>,
}

impl Info {
    /// None when it lacks something every plugin must have.
    unsafe fn read(d: *const Descriptor) -> Option<Info> {
        unsafe {
            let r = d.as_ref()?;
            r.instantiate?;
            r.connect_port?;
            r.run?;
            let n = r.port_count as usize;
            if r.label.is_null() || n > 4096 || (n > 0 && (r.port_descriptors.is_null() || r.port_names.is_null() || r.port_hints.is_null())) {
                return None;
            }
            let ports = (0..n)
                .map(|i| {
                    let h = &*r.port_hints.add(i);
                    (*r.port_descriptors.add(i), text(*r.port_names.add(i)), h.hint, h.lower, h.upper)
                })
                .collect();
            Some(Info { d, ports })
        }
    }
    fn count(&self, bits: c_int, input: bool) -> usize {
        self.ports.iter().filter(|p| p.0 & bits != 0 && (p.0 & PORT_INPUT != 0) == input).count()
    }
}

/// The range a port's hints describe at sample rate `sr`.
fn range(hint: c_int, lower: f32, upper: f32, sr: f64) -> Range {
    let k = if hint & 8 != 0 { sr as f32 } else { 1.0 };
    let (below, above) = (hint & 1 != 0, hint & 2 != 0);
    let min = if below { lower * k } else if above && upper * k <= 0.0 { upper * k - 1.0 } else { 0.0 };
    let max = if above { upper * k } else { min + 1.0f32.max(min.abs()) };
    let log = hint & 16 != 0;
    let mid = |t: f32| if log && min > 0.0 && max > 0.0 { (min.ln() * (1.0 - t) + max.ln() * t).exp() } else { min * (1.0 - t) + max * t };
    let default = match hint & 0x3C0 {
        0x40 => min,
        0x80 => mid(0.25),
        0xC0 => mid(0.5),
        0x100 => mid(0.75),
        0x140 => max,
        0x200 => 0.0,
        0x240 => 1.0,
        0x280 => 100.0,
        0x2C0 => 440.0,
        _ => if min <= 0.0 && max >= 0.0 { 0.0 } else { min },
    };
    Range { min, max, default, log, integer: hint & 32 != 0, toggled: hint & 4 != 0, ..Default::default() }.fixed()
}

struct Control {
    port: usize,
    name: String,
    range: Range,
}

pub struct LadspaPlugin {
    _lib: std::mem::ManuallyDrop<libloading::Library>,
    info: Info,
    name: String,
    /// One per side for a mono plugin.
    handles: Vec<*mut c_void>,
    dual: bool,
    sample_rate: f64,
    max_block: usize,
    active: bool,
    controls: Vec<Control>,
    /// Every port's control value (the plugin holds pointers into it: never resized).
    values: Box<[f32]>,
    /// Output controls of the second instance.
    values2: Box<[f32]>,
    in_ports: Vec<usize>,
    out_ports: Vec<usize>,
    ins: Vec<Vec<f32>>,
    outs: Vec<Vec<f32>>,
    latency_port: Option<usize>,
}

// Only touched while holding the plugin's mutex.
unsafe impl Send for LadspaPlugin {}

unsafe fn open(path: &Path) -> Result<(libloading::Library, Vec<Info>)> {
    unsafe {
        let lib = libloading::Library::new(path).map_err(|e| anyhow!("loading {}: {e}", path.display()))?;
        let f: libloading::Symbol<DescriptorFn> = lib.get(b"ladspa_descriptor\0").map_err(|_| anyhow!("not a LADSPA library"))?;
        let mut v = Vec::new();
        for i in 0..10_000 {
            let d = f(i);
            if d.is_null() {
                break;
            }
            v.extend(Info::read(d));
        }
        if v.is_empty() {
            return Err(anyhow!("no usable plugins in this library"));
        }
        Ok((lib, v))
    }
}

/// The plugins of a library that have an audio output.
pub fn describe(path: &Path) -> Result<Vec<super::db::Entry>> {
    let (lib, infos) = unsafe { open(path)? };
    let v = infos
        .iter()
        .filter(|i| i.count(PORT_AUDIO, false) > 0)
        .map(|i| {
            let d = unsafe { &*i.d };
            let label = text(d.label);
            let name = Some(text(d.name)).filter(|n| !n.is_empty()).unwrap_or_else(|| label.clone());
            super::db::Entry {
                r: PluginRef { format: Format::Ladspa, path: path.to_path_buf(), sub_id: Some(label), name },
                vendor: text(d.maker).split(['<', '(']).next().unwrap_or("").trim().to_string(),
                category: "effect".into(),
                // no notes in LADSPA: what has no input is a signal source, still an effect here
                instrument: Some(false),
            }
        })
        .collect();
    std::mem::forget(lib);
    Ok(v)
}

pub fn enumerate(path: &Path) -> Result<Vec<PluginRef>> {
    Ok(describe(path)?.into_iter().map(|e| e.r).collect())
}

impl LadspaPlugin {
    pub fn load(path: &Path, label: Option<&str>, sample_rate: f64) -> Result<Self> {
        let (lib, infos) = unsafe { open(path)? };
        let info = match label {
            Some(l) => infos.into_iter().find(|i| text(unsafe { &*i.d }.label) == l).ok_or_else(|| anyhow!("no plugin called '{l}' in {}", path.display()))?,
            None => infos.into_iter().find(|i| i.count(PORT_AUDIO, false) > 0).ok_or_else(|| anyhow!("no plugin with an audio output"))?,
        };
        let n = info.ports.len();
        let audio = |input: bool| -> Vec<usize> { (0..n).filter(|&i| info.ports[i].0 & PORT_AUDIO != 0 && (info.ports[i].0 & PORT_INPUT != 0) == input).collect() };
        let (in_ports, out_ports) = (audio(true), audio(false));
        let d = unsafe { &*info.d };
        let name = Some(text(d.name)).filter(|s| !s.is_empty()).unwrap_or_else(|| text(d.label));
        let latency_port = (0..n).find(|&i| {
            let p = &info.ports[i];
            p.0 & PORT_CONTROL != 0 && p.0 & PORT_INPUT == 0 && matches!(p.1.to_lowercase().as_str(), "latency" | "_latency")
        });
        let mut p = Self {
            _lib: std::mem::ManuallyDrop::new(lib),
            name,
            handles: Vec::new(),
            dual: in_ports.len() == 1 && out_ports.len() == 1,
            sample_rate,
            max_block: 0,
            active: false,
            controls: Vec::new(),
            values: vec![0.0; n].into(),
            values2: vec![0.0; n].into(),
            in_ports,
            out_ports,
            ins: Vec::new(),
            outs: Vec::new(),
            latency_port,
            info,
        };
        p.read_controls();
        for c in &p.controls {
            p.values[c.port] = c.range.default;
        }
        Ok(p)
    }

    /// Ranges may depend on the sample rate.
    fn read_controls(&mut self) {
        let sr = self.sample_rate;
        self.controls = self
            .info
            .ports
            .iter()
            .enumerate()
            .filter(|(_, p)| p.0 & PORT_CONTROL != 0 && p.0 & PORT_INPUT != 0)
            .map(|(port, p)| Control { port, name: p.1.clone(), range: range(p.2, p.3, p.4, sr) })
            .collect();
    }

    fn free(&mut self) {
        self.deactivate();
        let d = unsafe { &*self.info.d };
        for h in self.handles.drain(..) {
            if let Some(f) = d.cleanup {
                unsafe { f(h) };
            }
        }
    }
}

impl Plugin for LadspaPlugin {
    fn name(&self) -> String {
        self.name.clone()
    }
    fn format(&self) -> Format {
        Format::Ladspa
    }
    fn param_count(&mut self) -> usize {
        self.controls.len()
    }
    fn param_info(&mut self, index: usize) -> Option<ParamInfo> {
        let c = self.controls.get(index)?;
        Some(ParamInfo { name: c.name.clone(), value: c.range.to_norm(self.values[c.port]), default: c.range.to_norm(c.range.default), steps: c.range.steps() })
    }
    fn set_param(&mut self, index: usize, normalized: f64) {
        if let Some(c) = self.controls.get(index) {
            self.values[c.port] = c.range.from_norm(normalized);
        }
    }
    fn param_text(&mut self, index: usize) -> String {
        self.controls.get(index).map(|c| c.range.text(self.values[c.port])).unwrap_or_default()
    }
    fn main_channels(&mut self) -> (usize, usize) {
        if self.dual { (2, 2) } else { (self.in_ports.len(), self.out_ports.len()) }
    }
    fn is_instrument(&mut self) -> bool {
        false
    }
    fn is_active(&self) -> bool {
        self.active
    }

    fn activate(&mut self, sample_rate: f64, max_block: usize) -> Result<()> {
        if self.active && (self.sample_rate - sample_rate).abs() < 0.5 && self.max_block >= max_block {
            return Ok(());
        }
        self.free();
        // a range in Hz follows the rate: keep the values, within the new limits
        self.sample_rate = sample_rate;
        self.read_controls();
        for c in &self.controls {
            self.values[c.port] = self.values[c.port].clamp(c.range.min, c.range.max);
        }
        self.max_block = max_block;
        self.ins = vec![vec![0.0; max_block]; if self.dual { 2 } else { self.in_ports.len() }];
        self.outs = vec![vec![0.0; max_block]; if self.dual { 2 } else { self.out_ports.len() }];
        let d = unsafe { &*self.info.d };
        let (Some(make), Some(connect)) = (d.instantiate, d.connect_port) else { return Err(anyhow!("incomplete plugin")) };
        for k in 0..if self.dual { 2 } else { 1 } {
            unsafe {
                let h = make(self.info.d, sample_rate.round() as c_ulong);
                if h.is_null() {
                    self.free();
                    return Err(anyhow!("the plugin could not be created"));
                }
                self.handles.push(h);
                for (i, p) in self.info.ports.iter().enumerate() {
                    let ptr = if p.0 & PORT_AUDIO != 0 {
                        let input = p.0 & PORT_INPUT != 0;
                        let list = if input { &self.in_ports } else { &self.out_ports };
                        let at = if self.dual { k } else { list.iter().position(|x| *x == i).unwrap_or(0) };
                        if input { self.ins[at].as_mut_ptr() } else { self.outs[at].as_mut_ptr() }
                    } else if p.0 & PORT_INPUT == 0 && k == 1 {
                        &mut self.values2[i]
                    } else {
                        &mut self.values[i]
                    };
                    connect(h, i as c_ulong, ptr);
                }
                if let Some(f) = d.activate {
                    f(h);
                }
            }
        }
        self.active = true;
        if self.latency_port.is_some() {
            // the latency is only known after a run
            for b in self.ins.iter_mut() {
                b.fill(0.0);
            }
            if let Some(run) = d.run {
                self.handles.iter().for_each(|h| unsafe { run(*h, max_block.min(64) as c_ulong) });
            }
        }
        Ok(())
    }

    fn clear(&mut self) {
        if self.active {
            let d = unsafe { &*self.info.d };
            for &h in &self.handles {
                for f in [d.deactivate, d.activate].into_iter().flatten() {
                    unsafe { f(h) };
                }
            }
        }
    }
    fn deactivate(&mut self) {
        if self.active {
            if let Some(f) = unsafe { &*self.info.d }.deactivate {
                self.handles.iter().for_each(|h| unsafe { f(*h) });
            }
            self.active = false;
        }
    }

    fn process_block(&mut self, input: [&[f32]; 2], output: [&mut [f32]; 2], _events: &[MidiEvent]) {
        let frames = output[0].len().min(self.max_block);
        if !self.active || frames == 0 {
            output[0].fill(0.0);
            output[1].fill(0.0);
            return;
        }
        super::fill_inputs(input, &mut self.ins, frames);
        if let Some(run) = unsafe { &*self.info.d }.run {
            for h in &self.handles {
                unsafe { run(*h, frames as c_ulong) };
            }
        }
        super::copy_outputs(&self.outs, output, frames);
    }

    fn latency(&mut self) -> usize {
        self.latency_port.map(|i| self.values[i]).filter(|v| v.is_finite() && *v > 0.0).map(|v| v.min(1e6) as usize).unwrap_or(0)
    }
    fn has_editor(&mut self) -> bool {
        false
    }
    fn open_editor(&mut self) -> Result<()> {
        Err(anyhow!("LADSPA plugins have no editor"))
    }
    fn close_editor(&mut self) {}
    fn editor_open(&self) -> bool {
        false
    }
    fn idle(&mut self) {}
    fn save_state(&mut self) -> Option<Vec<u8>> {
        Some(ports::save(self.controls.iter().map(|c| (c.name.clone(), self.values[c.port]))))
    }
    fn load_state(&mut self, data: &[u8]) -> bool {
        let Some(m) = ports::load(data) else { return false };
        for c in &self.controls {
            if let Some(v) = m.get(&c.name) {
                self.values[c.port] = v.clamp(c.range.min, c.range.max);
            }
        }
        true
    }
}

impl Drop for LadspaPlugin {
    fn drop(&mut self) {
        self.free();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hints_make_ranges() {
        // 0..0.5 of the sample rate, logarithmic, default in the middle
        let r = range(1 | 2 | 8 | 16 | 0xC0, 0.001, 0.45, 48_000.0);
        assert!((r.min - 48.0).abs() < 0.01 && (r.max - 21_600.0).abs() < 1.0 && r.log);
        assert!((r.default - (48.0f32 * 21_600.0).sqrt()).abs() < 1.0, "{}", r.default);
        let t = range(4 | 0x240, 0.0, 0.0, 48_000.0);
        assert!(t.toggled && t.default == 1.0);
        // no bounds at all
        let r = range(0, 0.0, 0.0, 48_000.0);
        assert!(r.max > r.min && r.default == 0.0);
    }

    /// With LADSPA plugins installed (`swh` or the SDK's), one loads and passes sound.
    #[test]
    fn installed_plugins_run() {
        let Some(path) = super::super::search_paths(Format::Ladspa).iter().filter_map(|d| std::fs::read_dir(d).ok()).flatten().flatten().map(|e| e.path()).find(|p| p.file_name().is_some_and(|n| n == "amp_1181.so" || n == "amp.so")) else { return };
        let r = enumerate(&path).unwrap().remove(0);
        let mut p = LadspaPlugin::load(&path, r.sub_id.as_deref(), 48_000.0).unwrap();
        let x = crate::audio::AudioBuf::from_channels(vec![vec![0.25; 4800], vec![-0.5; 4800]], 48_000);
        let i = (0..p.param_count()).find(|&i| p.param_info(i).unwrap().name.to_lowercase().contains("gain")).unwrap();
        let state = p.save_state().unwrap();
        let y = p.process(&x, 0.0).unwrap();
        let k = y.channels[0][4000] / 0.25;
        assert!(k > 0.0 && (y.channels[1][4000] / -0.5 - k).abs() < 1e-4, "both sides by themselves: {k}");
        p.set_param(i, 0.9);
        assert!((p.param_info(i).unwrap().value - 0.9).abs() < 1e-3);
        assert!(p.load_state(&state) && p.process(&x, 0.0).unwrap().channels[0][4000] == y.channels[0][4000]);
    }
}
