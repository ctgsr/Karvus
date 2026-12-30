//! Draws a 3D scene on the GPU into a picture the compositor uses like any other. There is no
//! CPU version: without a graphics card the system's software adapter is tried (Windows has
//! one, on Linux it is Mesa's), and with none at all the clip shows nothing.

use super::mesh::{self, Vertex};
use super::{items, view, Item, Node, Now, SpaceSnap, View, What, M34, P3, V3};
use crate::video::model::Fit;
use crate::video::compose::{self, Frames, Later};
use crate::video::gpu::{self, Made};
use crate::video::media::Image;
use crate::video::snap::VideoSnap;
use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::{Arc, OnceLock};

const COLOR: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const SUM: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
const SAMPLES: u32 = 4;
/// Lights drawn at once: the strongest near the camera's target (see space.wgsl).
const LAMPS: usize = 32;
/// The most of them that are lights; the rest are screens.
const LIGHTS: usize = 16;
/// Width of the picture shadows are read from.
const SHADOW: u32 = 2048;
/// Pictures one is made of when things are smeared or out of focus.
const SMEARED: usize = 12;
const BLURRED: usize = 28;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Globals {
    vp: [[f32; 4]; 4],
    inv: [[f32; 4]; 4],
    sun_vp: [[f32; 4]; 4],
    eye: [f32; 4],
    top: [f32; 4],
    bottom: [f32; 4],
    sun: [f32; 4],
    sun_dir: [f32; 4],
    light: [f32; 4],
    floor_c: [f32; 4],
    grid_c: [f32; 4],
    lamp_at: [[f32; 4]; LAMPS],
    lamp_c: [[f32; 4]; LAMPS],
    lamps: [f32; 4],
    misc: [f32; 4],
    shadow: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Inst {
    m: [[f32; 4]; 3],
    tint: [f32; 4],
    edge: [f32; 4],
    misc: [f32; 4],
    fit: [f32; 4],
    pan: [f32; 4],
}

struct GpuMesh {
    buf: wgpu::Buffer,
    /// All of it, or the rest and the sides that are different (`mesh::Sided`).
    parts: Vec<Range<u32>>,
    spans: Vec<[V3; 2]>,
    mids: Vec<[V3; 2]>,
    /// Pictures of the model itself, for the parts after the sides.
    pics: Vec<Arc<Image>>,
    /// How far from its middle it reaches.
    size: f32,
    used: u64,
}

struct GpuPic {
    _img: Arc<Image>,
    bg: wgpu::BindGroup,
    used: u64,
}

struct Space3d {
    device: wgpu::Device,
    queue: wgpu::Queue,
    sky: wgpu::RenderPipeline,
    floor: wgpu::RenderPipeline,
    solid: wgpu::RenderPipeline,
    clear: wgpu::RenderPipeline,
    dark: wgpu::RenderPipeline,
    sum: wgpu::RenderPipeline,
    show: wgpu::RenderPipeline,
    halve: wgpu::RenderPipeline,
    plain: wgpu::RenderPipeline,
    /// On the compositor's device: its pictures can be used without a trip.
    shared: bool,
    lone: wgpu::BindGroupLayout,
    shadow: wgpu::TextureView,
    near: wgpu::Sampler,
    tiled: wgpu::Sampler,
    globals: wgpu::BindGroupLayout,
    pic: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    white: Arc<Image>,
    meshes: HashMap<String, Option<GpuMesh>>,
    pics: HashMap<usize, GpuPic>,
    frame: u64,
}

static SPACE: OnceLock<Option<Mutex<Space3d>>> = OnceLock::new();

/// Whether 3D scenes can be drawn on this computer.
pub fn works() -> bool {
    get().is_some()
}

fn get() -> Option<&'static Mutex<Space3d>> {
    SPACE
        .get_or_init(|| match Space3d::new() {
            Ok(s) => Some(Mutex::new(s)),
            Err(e) => {
                crate::log::say!("video", "3D scenes can't be drawn: {e:#}");
                None
            }
        })
        .as_ref()
}

/// The scene at song time `t`, `w` × `h`. `snap` has the notes its screens play. When the card
/// draws the frame, only the size comes back beside the picture there.
pub fn render<'f>(snap: &VideoSnap, s: &SpaceSnap, t: f64, w: u32, h: u32, frames: impl Into<Frames<'f>>) -> Option<(Arc<Image>, Option<Made>)> {
    let space = get()?;
    let frames: Frames = frames.into();
    let frames = if frames.card && !space.lock().shared { frames.on_cpu() } else { frames };
    let _p = crate::prof::scope("video: 3D scene");
    let (w, h) = (w.clamp(2, 8192), h.clamp(2, 8192));
    let beat = snap.tempo.beat(t);
    let now = Now { t, beat: beat - s.beat, spb: snap.tempo.dur(beat, beat + 1.0), onsets: &s.onsets };
    let list = items(&s.space, &now);
    let v = view(&s.space, &now);
    let smear = s.space.world_at(now.beat).motion_blur.clamp(0.0, 1.0) as f64 / snap.fps.max(1) as f64;
    // the pictures first: they come from the compositor, without holding the 3D device
    let pics = pictures(snap, s, &list, &v, t, h, frames);
    // what moves is drawn at several moments, what is out of focus from several places of the lens
    let n = if v.blur > 1e-4 { BLURRED } else if smear > 1e-6 { SMEARED } else { 1 };
    let shots: Vec<Moment> = (0..n).map(|i| {
        let k = (i as f64 + 0.5) / n as f64 - 0.5;
        let (now, list, mut v) = if smear > 1e-6 && n > 1 {
            // (the moments in another order than the places, so one doesn't draw the other's path)
            let t = t + ((i * 11 % n) as f64 / n as f64 - 0.5 + 0.5 / n as f64) * smear;
            let now = Now { t, beat: snap.tempo.beat(t) - s.beat, ..now };
            (now, items(&s.space, &now), view(&s.space, &now))
        } else {
            (now, if i == 0 { list.clone() } else { Vec::new() }, v)
        };
        // points of a round lens, evenly spread
        let (r, a) = ((k as f32 + 0.5).sqrt(), i as f32 * 2.399_963_2);
        let open = v.blur * 0.1 * v.focus * (v.fov.to_radians() * 0.5).tan();
        let lens = [r * a.cos() * open, r * a.sin() * open];
        v.eye = [0, 1, 2].map(|c| v.eye[c] + v.right[c] * lens[0] + v.up[c] * lens[1]);
        Moment { now, list, v, lens }
    }).collect();
    let r = space.lock().draw(s, &shots, &pics, w, h, frames.card);
    match r {
        Ok(Drawn::Here(i)) => Some((Arc::new(i), None)),
        Ok(Drawn::There(t)) => Some((compose::hollow(w, h), Some(Arc::new(t)))),
        Err(e) => {
            // (once, not for every frame)
            static SAID: std::sync::Once = std::sync::Once::new();
            SAID.call_once(|| crate::log::say!("video", "3D scene: {e:#}"));
            None
        }
    }
}

/// One of the moments (and places of the lens) a picture is made of.
struct Moment<'a> {
    now: Now<'a>,
    /// Empty: as in the first one.
    list: Vec<Item>,
    v: View,
    lens: [f32; 2],
}

enum Drawn {
    Here(Image),
    There(wgpu::Texture),
}

struct Shown {
    img: Option<Arc<Image>>,
    /// Made on the card (`img` is only its size).
    later: Option<Arc<Later>>,
    /// Its colour on the whole, for what it lights.
    mean: V3,
    /// Brightness (between its notes a screen is dimmer).
    lit: f32,
}

/// Object, which of its pictures (`Node::looks`), track.
type PicKey = (usize, usize, u64);

fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// What each screen shows, once for every object and track.
fn pictures(snap: &VideoSnap, s: &SpaceSnap, list: &[Item], v: &super::View, t: f64, h: u32, frames: Frames) -> HashMap<PicKey, Shown> {
    // how big it gets in the frame decides how fine it is drawn
    let mut need: HashMap<PicKey, f32> = HashMap::new();
    let zoom = h as f32 * 0.5 / (v.fov.to_radians() * 0.5).tan();
    for i in list {
        let n = &s.space.nodes[i.node];
        let d = mesh::sub(i.m.pos(), v.eye);
        let ahead = -dot(d, v.back);
        let long = |c: usize| (0..3).map(|r| i.m.0[r][c] * i.m.0[r][c]).sum::<f32>().sqrt();
        for (slot, w) in n.looks().filter(|(_, w)| w.is_screen() || matches!(w, What::Text(_))) {
            // (a side can be as high as the shape is deep)
            let tall = if slot == 0 { long(1) } else { long(0).max(long(1)).max(long(2)) };
            let px = if ahead < -tall * 2.0 { 0.0 } else { tall * zoom / ahead.max(tall * 0.4).max(0.05) };
            let e = need.entry((i.node, slot, w.track(i.copy).unwrap_or(0))).or_default();
            *e = e.max(px);
        }
    }
    let lights = s.space.world.screen_light > 0.0 || s.space.worlds.iter().any(|k| k.world.screen_light > 0.0);
    let sizes = [90u32, 180, 270, 360, 540, 720, 1080];
    let work: Vec<(PicKey, f32)> = need.into_iter().filter(|(_, px)| *px > 1.0).collect();
    let one = |&(key, px): &(PicKey, f32)| -> (PicKey, Shown) {
        let n = &s.space.nodes[key.0];
        let Some((_, w)) = n.looks().find(|l| l.0 == key.1) else { return (key, Shown { img: None, later: None, mean: [0.0; 3], lit: 1.0 }) };
        let mut shown = match w {
            What::Screens { voice, dim, .. } => {
                let ph = sizes.into_iter().find(|x| *x as f32 >= px).unwrap_or(1080);
                let w = (ph as f32 * mesh::SCREEN_W).round() as u32;
                let (img, later, lit) = snap.layer(key.2).and_then(|l| compose::cell_image(snap, l, *voice, t, (w, ph), frames)).map_or((None, None, 0.0), |(i, m, l)| (Some(i), m, l));
                Shown { img, later, mean: [0.0; 3], lit: dim + (1.0 - dim) * lit }
            }
            What::Picture { from, .. } => {
                let start = snap.tempo.secs(s.beat.max(0.0));
                let at = if s.beat < 0.0 { t + snap.tempo.dur(0.0, -s.beat) } else { t - start } + from;
                Shown { img: w.source().and_then(|p| frames.of(&p)?.frame_at(at.max(0.0))), later: None, mean: [0.0; 3], lit: 1.0 }
            }
            _ => Shown { img: w.source().and_then(|p| frames.of(&p)?.frame_at(0.0)), later: None, mean: [0.0; 3], lit: 1.0 },
        };
        if let Some(i) = shown.img.as_ref().filter(|_| lights && w.is_screen()) {
            shown.mean = match &shown.later {
                Some(l) => gpu::read_plain(l).map_or([0.0; 3], |i| mean(&i)),
                None => mean(i),
            };
        }
        (key, shown)
    };
    let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4).clamp(1, 12);
    std::thread::scope(|sc| {
        let one = &one;
        let hs: Vec<_> = work.chunks(work.len().div_ceil(threads).max(1)).map(|c| sc.spawn(move || c.iter().map(one).collect::<Vec<_>>())).collect();
        hs.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    })
}

/// The colour of a picture on the whole.
fn mean(i: &Image) -> V3 {
    let (mut sum, mut n) = ([0u32; 3], 0u32);
    for y in 0..12 {
        for x in 0..20 {
            let k = (((y * 2 + 1) * i.h / 24 * i.w + (x * 2 + 1) * i.w / 40) * 4) as usize;
            let Some(p) = i.px.get(k..k + 4) else { continue };
            (0..3).for_each(|c| sum[c] += p[c] as u32 * p[3] as u32 / 255);
            n += 1;
        }
    }
    sum.map(|v| v as f32 / (n.max(1) * 255) as f32)
}

type M4 = [[f32; 4]; 4];

/// Columns, as WGSL has them.
fn mul4(a: &M4, b: &M4) -> M4 {
    let mut m = [[0.0; 4]; 4];
    for c in 0..4 {
        for r in 0..4 {
            m[c][r] = (0..4).map(|k| a[k][r] * b[c][k]).sum();
        }
    }
    m
}

const NEAR: f32 = 0.05;
const FAR: f32 = 3000.0;

/// World to clip space, and back. `lens`: how far the eye is off the middle of the lens; what is
/// in focus stays where it is.
fn camera(v: &View, aspect: f32, lens: [f32; 2]) -> (M4, M4) {
    let f = 1.0 / (v.fov.to_radians() * 0.5).tan();
    let q = FAR / (NEAR - FAR);
    let p: M4 = [[f / aspect, 0.0, 0.0, 0.0], [0.0, f, 0.0, 0.0], [-f / aspect * lens[0] / v.focus, -f * lens[1] / v.focus, q, -1.0], [0.0, 0.0, q * NEAR, 0.0]];
    let (r, u, b, e) = (v.right, v.up, v.back, v.eye);
    let look: M4 = [[r[0], u[0], b[0], 0.0], [r[1], u[1], b[1], 0.0], [r[2], u[2], b[2], 0.0], [-dot(r, e), -dot(u, e), -dot(b, e), 1.0]];
    let ip: M4 = [[aspect / f, 0.0, 0.0, 0.0], [0.0, 1.0 / f, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0 / (q * NEAR)], [-lens[0] / v.focus, -lens[1] / v.focus, -1.0, 1.0 / NEAR]];
    let il: M4 = [[r[0], r[1], r[2], 0.0], [u[0], u[1], u[2], 0.0], [b[0], b[1], b[2], 0.0], [e[0], e[1], e[2], 1.0]];
    (mul4(&p, &look), mul4(&il, &ip))
}

fn rgb(c: [u8; 3], a: f32) -> [f32; 4] {
    [c[0] as f32 / 255.0, c[1] as f32 / 255.0, c[2] as f32 / 255.0, a]
}

/// How strong it is here, its place and reach, its colour and strength.
type Lamp = (f32, [f32; 4], [f32; 4]);

/// Copies drawn together: the same mesh with the same picture.
struct Batch {
    mesh: String,
    pic: usize,
    part: usize,
    from: u32,
    to: u32,
    solid: bool,
}

impl Space3d {
    /// A device of its own, where the compositor has none: a software one will do.
    fn device() -> Result<(wgpu::Device, wgpu::Queue)> {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = if cfg!(windows) { wgpu::Backends::PRIMARY } else { wgpu::Backends::PRIMARY | wgpu::Backends::GL };
        let instance = wgpu::Instance::new(desc);
        let ask = |force_fallback_adapter| pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions { power_preference: wgpu::PowerPreference::HighPerformance, force_fallback_adapter, ..Default::default() }));
        let adapter = ask(false).or_else(|_| ask(true)).map_err(|e| anyhow!("no GPU adapter: {e}"))?;
        let limits = wgpu::Limits { max_texture_dimension_2d: adapter.limits().max_texture_dimension_2d.min(16384), ..wgpu::Limits::downlevel_defaults() };
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("karvus-3d"), required_limits: limits, ..Default::default() })).map_err(|e| anyhow!("no GPU device: {e}"))?;
        device.on_uncaptured_error(Arc::new(|e| crate::log::say!("video", "GPU error (3D): {e}")));
        Ok((device, queue))
    }

    fn new() -> Result<Self> {
        let shared = gpu::get();
        let (device, queue) = match shared {
            Some(g) => (g.device.clone(), g.queue.clone()),
            None => Self::device()?,
        };
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("karvus-3d"), source: wgpu::ShaderSource::Wgsl(include_str!("space.wgsl").into()) });
        let uniform = wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::VERTEX_FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None };
        let globals = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("3d"),
            entries: &[
                uniform,
                wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Depth, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison), count: None },
            ],
        });
        // (while the shadows are drawn they can't be read)
        let lone = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("3d-shadow"), entries: &[uniform] });
        let pic = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("3d-picture"),
            entries: &[
                wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
            ],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("3d"), bind_group_layouts: &[Some(&globals), Some(&pic)], immediate_size: 0 });
        const V: [wgpu::VertexAttribute; 4] = wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2, 3 => Float32x4];
        const I: [wgpu::VertexAttribute; 8] = wgpu::vertex_attr_array![4 => Float32x4, 5 => Float32x4, 6 => Float32x4, 7 => Float32x4, 8 => Float32x4, 9 => Float32x4, 10 => Float32x4, 11 => Float32x4];
        let bufs = [
            Some(wgpu::VertexBufferLayout { array_stride: size_of::<Vertex>() as u64, step_mode: wgpu::VertexStepMode::Vertex, attributes: &V }),
            Some(wgpu::VertexBufferLayout { array_stride: size_of::<Inst>() as u64, step_mode: wgpu::VertexStepMode::Instance, attributes: &I }),
        ];
        // over an empty background too: colours weighted by their opacity
        let blend = wgpu::BlendState {
            color: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::SrcAlpha, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add },
            alpha: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add },
        };
        let pipe = |vs: &str, fs: &str, mesh: bool, write: bool, strip: bool| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(vs),
                layout: Some(&layout),
                vertex: wgpu::VertexState { module: &shader, entry_point: Some(vs), compilation_options: Default::default(), buffers: if mesh { &bufs } else { &[] } },
                primitive: wgpu::PrimitiveState { topology: if strip { wgpu::PrimitiveTopology::TriangleStrip } else { wgpu::PrimitiveTopology::TriangleList }, ..Default::default() },
                depth_stencil: Some(wgpu::DepthStencilState { format: DEPTH, depth_write_enabled: Some(write), depth_compare: Some(wgpu::CompareFunction::LessEqual), stencil: Default::default(), bias: Default::default() }),
                multisample: wgpu::MultisampleState { count: SAMPLES, ..Default::default() },
                fragment: Some(wgpu::FragmentState { module: &shader, entry_point: Some(fs), compilation_options: Default::default(), targets: &[Some(wgpu::ColorTargetState { format: COLOR, blend: Some(blend), write_mask: wgpu::ColorWrites::ALL })] }),
                multiview_mask: None,
                cache: None,
            })
        };
        let (sky, floor) = (pipe("sky_vs", "sky_fs", false, false, false), pipe("floor_vs", "floor_fs", false, false, true));
        let (solid, clear) = (pipe("vs", "fs", true, true, false), pipe("vs", "fs", true, false, false));
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor { label: Some("3d"), mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, mipmap_filter: wgpu::MipmapFilterMode::Linear, ..Default::default() });
        let tiled = device.create_sampler(&wgpu::SamplerDescriptor { label: Some("3d-tiled"), address_mode_u: wgpu::AddressMode::Repeat, address_mode_v: wgpu::AddressMode::Repeat, mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, mipmap_filter: wgpu::MipmapFilterMode::Linear, ..Default::default() });
        let near = device.create_sampler(&wgpu::SamplerDescriptor { label: Some("3d-shadow"), mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, compare: Some(wgpu::CompareFunction::LessEqual), ..Default::default() });
        let dark_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("3d-shadow"), bind_group_layouts: &[Some(&lone)], immediate_size: 0 });
        let dark = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("shadow"),
            layout: Some(&dark_layout),
            vertex: wgpu::VertexState { module: &shader, entry_point: Some("shadow_vs"), compilation_options: Default::default(), buffers: &bufs },
            primitive: Default::default(),
            depth_stencil: Some(wgpu::DepthStencilState { format: DEPTH, depth_write_enabled: Some(true), depth_compare: Some(wgpu::CompareFunction::LessEqual), stencil: Default::default(), bias: wgpu::DepthBiasState { constant: 2, slope_scale: 2.0, clamp: 0.0 } }),
            multisample: Default::default(),
            fragment: None,
            multiview_mask: None,
            cache: None,
        });
        // pictures added up, and what comes out
        let flat = |fs: &str, format: wgpu::TextureFormat, blend: Option<wgpu::BlendState>| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(fs),
                layout: Some(&layout),
                vertex: wgpu::VertexState { module: &shader, entry_point: Some("sky_vs"), compilation_options: Default::default(), buffers: &[] },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState { module: &shader, entry_point: Some(fs), compilation_options: Default::default(), targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL })] }),
                multiview_mask: None,
                cache: None,
            })
        };
        let part = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Constant, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add };
        let (sum, show) = (flat("copy_fs", SUM, Some(wgpu::BlendState { color: part, alpha: part })), flat("copy_fs", COLOR, None));
        let (halve, plain) = (flat("halve_fs", COLOR, None), flat("plain_fs", COLOR, None));
        let shadow = device.create_texture(&wgpu::TextureDescriptor { label: Some("3d-shadow"), size: wgpu::Extent3d { width: SHADOW, height: SHADOW, depth_or_array_layers: 1 }, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: DEPTH, usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING, view_formats: &[] }).create_view(&Default::default());
        let mut white = Image::new(1, 1);
        white.px.fill(255);
        Ok(Self { device, queue, sky, floor, solid, clear, dark, sum, show, halve, plain, shared: shared.is_some(), lone, shadow, near, tiled, globals, pic, sampler, white: Arc::new(white), meshes: HashMap::new(), pics: HashMap::new(), frame: 0 })
    }

    fn mesh(&mut self, key: &str, n: &Node) {
        if let Some(m) = self.meshes.get_mut(key) {
            if let Some(m) = m {
                m.used = self.frame;
            }
            return;
        }
        let made = if n.sides.is_empty() && !matches!(n.what, What::Model { .. }) {
            mesh::build(&n.what).map(|m| mesh::Sided { parts: vec![0..m.len() as u32], spans: vec![[[0.0; 3]; 2]], mids: vec![[[0.0; 3]; 2]], pics: vec![], mesh: m })
        } else {
            mesh::sided(&n.what, &n.sides)
        };
        let built = match made {
            Ok(m) if !m.mesh.is_empty() => Some(m),
            Ok(_) => None,
            Err(e) => {
                crate::log::say!("video", "3D model: {e:#}");
                None
            }
        };
        let gpu = built.map(|m| {
            let bytes: &[u8] = bytemuck::cast_slice(&m.mesh);
            let buf = self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("mesh"), size: bytes.len() as u64, usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
            self.queue.write_buffer(&buf, 0, bytes);
            let size = m.mesh.iter().map(|v| mesh::len(v.pos)).fold(0.0, f32::max);
            GpuMesh { buf, parts: m.parts, spans: m.spans, mids: m.mids, pics: m.pics, size, used: self.frame }
        });
        self.meshes.insert(key.to_string(), gpu);
    }

    /// A picture as a texture, with smaller versions of it for when it is far away.
    /// `tiled`: it goes on past its edges.
    fn picture(&mut self, img: &Arc<Image>, tiled: bool) -> usize {
        // (pictures are at even addresses)
        let key = Arc::as_ptr(img) as usize | tiled as usize;
        if let Some(p) = self.pics.get_mut(&key) {
            p.used = self.frame;
            return key;
        }
        let mut enc = self.device.create_command_encoder(&Default::default());
        let tex = self.with_smaller(&mut enc, img.w, img.h, |tex, _| {
            self.queue.write_texture(
                wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
                &img.px,
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(img.w * 4), rows_per_image: Some(img.h) },
                wgpu::Extent3d { width: img.w, height: img.h, depth_or_array_layers: 1 },
            );
        });
        self.queue.submit([enc.finish()]);
        self.keep(key, img, &tex, tiled);
        key
    }

    fn keep(&mut self, key: usize, img: &Arc<Image>, tex: &wgpu::Texture, tiled: bool) {
        let bg = self.bind(&tex.create_view(&Default::default()), if tiled { &self.tiled } else { &self.sampler });
        self.pics.insert(key, GpuPic { _img: img.clone(), bg, used: self.frame });
    }

    fn bind(&self, view: &wgpu::TextureView, sampler: &wgpu::Sampler) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("3d-picture"),
            layout: &self.pic,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) }, wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(sampler) }],
        })
    }

    /// A texture `fill` puts a picture into, and the smaller versions made of that.
    fn with_smaller(&self, enc: &mut wgpu::CommandEncoder, w: u32, h: u32, fill: impl FnOnce(&wgpu::Texture, &mut wgpu::CommandEncoder)) -> wgpu::Texture {
        let (w, h) = (w.max(1), h.max(1));
        let levels = (w.max(h).ilog2() + 1).min(6);
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("3d-picture"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: levels,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: COLOR,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        fill(&tex, enc);
        let level = |l: u32| tex.create_view(&wgpu::TextureViewDescriptor { base_mip_level: l, mip_level_count: Some(1), ..Default::default() });
        // (the layout has globals no one reads here)
        let globals = self.nothing();
        for l in 1..levels {
            let from = self.bind(&level(l - 1), &self.sampler);
            let mut pass = self.flat_pass(enc, &level(l), true);
            pass.set_pipeline(&self.halve);
            pass.set_bind_group(0, &globals, &[]);
            pass.set_bind_group(1, &from, &[]);
            pass.draw(0..3, 0..1);
        }
        tex
    }

    fn nothing(&self) -> wgpu::BindGroup {
        let b = self.buffer("3d", &[0; size_of::<Globals>()], wgpu::BufferUsages::UNIFORM);
        self.bind_globals(&b)
    }

    fn bind_globals(&self, b: &wgpu::Buffer) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("3d"),
            layout: &self.globals,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: b.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&self.shadow) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.near) },
            ],
        })
    }

    /// The screens the compositor draws, straight into textures here.
    fn screens(&mut self, enc: &mut wgpu::CommandEncoder, pics: &HashMap<PicKey, Shown>) {
        let Some(g) = gpu::get() else { return };
        for (img, l) in pics.values().filter_map(|p| p.img.as_ref().zip(p.later.as_ref())) {
            let from = g.recorder(enc).plain(l);
            let tex = self.with_smaller(enc, img.w, img.h, |to, enc| enc.copy_texture_to_texture(from.as_image_copy(), to.as_image_copy(), from.size()));
            self.keep(Arc::as_ptr(img) as usize, img, &tex, false);
        }
    }

    fn texture(&self, format: wgpu::TextureFormat, w: u32, h: u32, samples: u32) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("3d-target"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | if samples == 1 { wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::TEXTURE_BINDING } else { wgpu::TextureUsages::empty() },
            view_formats: &[],
        })
    }

    fn draw(&mut self, s: &SpaceSnap, shots: &[Moment], pics: &HashMap<PicKey, Shown>, w: u32, h: u32, stay: bool) -> Result<Drawn> {
        self.frame += 1;
        let scope = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let r = self.draw_inner(s, shots, pics, w, h, stay);
        let err = pollster::block_on(scope.pop());
        let keep = self.frame.saturating_sub(40);
        self.pics.retain(|_, p| p.used + 3 >= self.frame);
        // (a mesh that couldn't be made isn't tried again until the program restarts)
        self.meshes.retain(|_, m| m.as_ref().is_none_or(|m| m.used >= keep));
        match err {
            Some(e) => Err(anyhow!("GPU: {e}")),
            None => r,
        }
    }

    /// Everything to draw at a moment, in the order it is drawn.
    fn gather(&mut self, s: &SpaceSnap, keys: &[String], now: &Now, list: &[Item], v: &View, pics: &HashMap<PicKey, Shown>) -> (Vec<Batch>, Vec<Inst>) {
        // solid things in any order, see-through ones from the back
        let mut todo: Vec<(bool, f32, &str, usize, usize, Inst)> = Vec::with_capacity(list.len());
        for i in list {
            let n = &s.space.nodes[i.node];
            self.mesh(&keys[i.node], n);
            let Some(Some(gpu)) = self.meshes.get(&keys[i.node]) else { continue };
            let (spans, own_pics) = (gpu.spans.clone(), gpu.pics.clone());
            let screen = n.what.is_screen();
            let skin = n.what.is_solid() && n.skin.is_some();
            let late = i.copy as f64 * n.copies.late;
            let of = |c: V3, a: f32| [c[0], c[1], c[2], a];
            let body = What::tint(&n.place, n.color, now, late, i.track);
            let mut tint = of(body, i.opacity);
            let mut pic = self.white.clone();
            let mut ends = i.opacity < 0.999;
            if let (true, Some(p)) = (screen || skin || matches!(n.what, What::Text(_)), pics.get(&(i.node, 0, i.track.unwrap_or(0)))) {
                let lit = if p.img.is_some() { p.lit } else { 0.03 };
                tint = [tint[0] * lit, tint[1] * lit, tint[2] * lit, tint[3]];
                pic = p.img.clone().unwrap_or(pic);
            } else if screen {
                tint = [0.0, 0.0, 0.0, tint[3]];
            } else if matches!(n.what, What::Text(_)) {
                continue;
            }
            ends |= matches!(n.what, What::Text(_));
            let d = mesh::sub(i.m.pos(), v.eye);
            let len = |c: usize| (0..3).map(|r| i.m.0[r][c] * i.m.0[r][c]).sum::<f32>().sqrt();
            let aspect = mesh::SCREEN_W * len(0) / len(1).max(1e-6);
            let edge = rgb(n.edge_of(i.track), if screen { n.edge_width.max(0.0) } else { 0.0 });
            let pic = self.picture(&pic, false);
            let shine = n.shine.clamp(0.0, 0.99) * 0.5;
            // (a screen without its back only shows from the front)
            let thin = screen && n.sides.iter().any(|s| s.hide);
            let whole = Inst { m: i.m.0, tint, edge, misc: [i.glow, i.edge, if skin { 2.0 } else { screen as u8 as f32 } + shine, aspect], fit: [1.0, 0.0, if thin { 2.0 } else { 0.0 }, 0.0], pan: [0.0, 0.0, 1.0, 0.0] };
            todo.push((!ends, dot(d, d), &keys[i.node], 0, pic, whole));
            // the parts of a model with pictures of their own
            for (k, p) in own_pics.iter().enumerate() {
                let (mut inst, mut pic) = (whole, pic);
                if !skin {
                    pic = self.picture(p, true);
                    inst.misc[2] = 2.0 + shine;
                }
                todo.push((!ends, dot(d, d), &keys[i.node], 1 + n.sides.len() + k, pic, inst));
            }
            for (k, side) in n.sides.iter().enumerate().filter(|s| !s.1.hide) {
                let at = |p| now.at(&side.place, p, late, i.track);
                let moved = !side.place.is_empty();
                let opacity = i.opacity * if moved { at(P3::Opacity) } else { 1.0 };
                if opacity < 0.004 {
                    continue;
                }
                let shown = side.skin.as_ref().and_then(|w| Some((w, pics.get(&(i.node, k + 1, w.track(i.copy).unwrap_or(0)))?)));
                let color = match side.color {
                    None if !moved => of(body, opacity),
                    c => of(What::tint(&side.place, c.unwrap_or(n.color), now, late, i.track), opacity),
                };
                let (mut inst, mut pic) = (whole, self.white.clone());
                let mut ends = opacity < 0.999;
                inst.edge[3] = if side.skin.is_some() { edge[3] } else { 0.0 };
                if moved {
                    inst.misc[0] += at(P3::Glow);
                    inst.pan = [at(P3::X), at(P3::Y), at(P3::Size).max(1e-3), 1.0];
                }
                match (shown, &side.skin) {
                    (Some((w, p)), _) if p.img.is_some() || w.is_screen() => {
                        let lit = if p.img.is_some() { p.lit } else { 0.03 };
                        // (a colour of its own that moves tints the picture)
                        let c = if screen || side.place.has(P3::Bright) || P3::COLOR.iter().any(|p| side.place.has(*p)) { What::tint(&side.place, if screen { side.color.unwrap_or(n.color) } else { [255; 3] }, now, late, i.track) } else { [1.0; 3] };
                        inst.tint = [c[0] * lit, c[1] * lit, c[2] * lit, opacity];
                        pic = p.img.clone().unwrap_or(pic);
                        ends |= screen && matches!(w, What::Text(_));
                        // how wide the picture is against the side it is on
                        let [a, b] = spans.get(k + 1).copied().unwrap_or_default().map(|v| [0, 1, 2].map(|r| (0..3).map(|c| i.m.0[r][c] * v[c]).sum::<f32>()));
                        let (a, b) = (mesh::len(a), mesh::len(b));
                        let wide = if a > 1e-6 && b > 1e-6 && side.fit != Fit::Stretch { pic.w as f32 / pic.h.max(1) as f32 * b / a } else { 1.0 };
                        inst.fit = [wide, (side.fit == Fit::Contain) as u8 as f32, if side.through { 0.0 } else if thin { 2.0 } else { 1.0 }, side.lit as u8 as f32];
                        if !screen {
                            inst.edge = color;
                            inst.misc[2] = 3.0 + shine;
                        }
                    }
                    // screens without a track are dark, texts that aren't there yet nothing
                    (_, Some(w)) if w.is_screen() && screen => inst.tint = [0.0, 0.0, 0.0, opacity],
                    (_, Some(w)) if w.is_screen() => {
                        inst.tint = [0.02, 0.02, 0.02, opacity];
                        inst.misc[2] = shine;
                    }
                    (_, Some(_)) if screen => continue,
                    _ => {
                        inst.tint = color;
                        // (the plain back of a screen is like its rim)
                        inst.misc[2] = if screen && side.color.is_none() && !moved { 1.0 } else { 0.0 } + shine;
                    }
                }
                let pic = self.picture(&pic, false);
                todo.push((!ends, dot(d, d), &keys[i.node], k + 1, pic, inst));
            }
        }
        todo.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| if a.0 { a.2.cmp(b.2).then(a.3.cmp(&b.3)).then(a.4.cmp(&b.4)) } else { b.1.total_cmp(&a.1) }));
        let mut batches: Vec<Batch> = Vec::new();
        for (k, (solid, _, mesh, part, pic, _)) in todo.iter().enumerate() {
            let k = k as u32;
            match batches.last_mut().filter(|b| b.solid == *solid && b.mesh == *mesh && b.part == *part && b.pic == *pic) {
                Some(b) => b.to = k + 1,
                None => batches.push(Batch { mesh: mesh.to_string(), part: *part, pic: *pic, from: k, to: k + 1, solid: *solid }),
            }
        }
        (batches, todo.iter().map(|t| t.5).collect())
    }

    /// What lights the scene: the strongest lights, then the strongest screens.
    fn lamps(&self, s: &SpaceSnap, keys: &[String], list: &[Item], v: &View, now: &Now, pics: &HashMap<PicKey, Shown>, screens: f32) -> Vec<Lamp> {
        let near = |p: V3, reach: f32, k: f32| {
            let d = mesh::sub(p, v.eye);
            k / (1.0 + dot(d, d) / (reach * reach).max(1e-6))
        };
        let (mut lights, mut shown): (Vec<Lamp>, Vec<Lamp>) = (Vec::new(), Vec::new());
        for i in list {
            let n = &s.space.nodes[i.node];
            let len = |c: usize| (0..3).map(|r| i.m.0[r][c] * i.m.0[r][c]).sum::<f32>().sqrt();
            let late = i.copy as f64 * n.copies.late;
            if n.what == What::Light {
                let (p, reach, k) = (i.m.pos(), len(0) * 6.0, (1.0 + i.glow) * i.opacity);
                let c = What::tint(&n.place, n.color, now, late, i.track);
                lights.push((near(p, reach, k), [p[0], p[1], p[2], reach.max(1e-3)], [c[0], c[1], c[2], k]));
                continue;
            }
            if screens <= 0.0 {
                continue;
            }
            let mids = self.meshes.get(&keys[i.node]).and_then(|m| m.as_ref()).map(|m| &m.mids[..]).unwrap_or(&[]);
            for (slot, w) in n.looks().filter(|(slot, w)| w.is_screen() && (n.what.is_screen() || (*slot > 0 && n.sides[slot - 1].lit))) {
                let Some(p) = pics.get(&(i.node, slot, w.track(i.copy).unwrap_or(0))) else { continue };
                let glow = i.glow + slot.checked_sub(1).map_or(0.0, |k| now.at(&n.sides[k].place, P3::Glow, late, i.track));
                let k = screens * p.lit * i.opacity * (1.0 + glow) * 1.6;
                let bright = p.mean[0].max(p.mean[1]).max(p.mean[2]) * k;
                if bright < 0.01 {
                    continue;
                }
                let size = if slot == 0 || n.what.is_screen() { len(1) } else { len(0).max(len(1)).max(len(2)) };
                // a little in front of what shines
                let [mid, way] = if slot == 0 { [[0.0; 3], [0.0, 0.0, 1.0]] } else { mids.get(slot).copied().unwrap_or_default() };
                let to = mesh::sub(i.m.point([0, 1, 2].map(|c| mid[c] + way[c])), i.m.point(mid));
                let to = if way == [0.0; 3] { way } else { mesh::norm(to) };
                let at = i.m.point(mid);
                let at = [0, 1, 2].map(|c| at[c] + to[c] * size * 0.35);
                let reach = size * 5.0;
                shown.push((near(at, reach, bright), [at[0], at[1], at[2], reach.max(1e-3)], [p.mean[0], p.mean[1], p.mean[2], k]));
            }
        }
        for (l, most) in [(&mut lights, LIGHTS), (&mut shown, LAMPS - LIGHTS)] {
            l.sort_by(|a, b| b.0.total_cmp(&a.0));
            l.truncate(most);
        }
        lights.append(&mut shown);
        lights
    }

    /// The scene as the light sees it: world to the shadow picture, and the size of one of its
    /// points in the world.
    fn sun_view(&self, keys: &[String], list: &[Item], v: &View, turn: &M34) -> (M4, f32) {
        let axis = |c: usize| [turn.0[0][c], turn.0[1][c], turn.0[2][c]];
        let (r, u, b) = (axis(0), axis(1), axis(2));
        let mid = [0, 1, 2].map(|c| v.eye[c] - v.back[c] * v.focus);
        // round what is near what the camera looks at
        let most = (v.focus * 3.0).clamp(8.0, 120.0);
        let (mut lo, mut hi, mut deep) = ([f32::MAX; 3], [f32::MIN; 3], 1.0f32);
        for i in list {
            let Some(Some(m)) = self.meshes.get(&keys[i.node]) else { continue };
            let size = (0..3).map(|c| (0..3).map(|r| i.m.0[r][c] * i.m.0[r][c]).sum::<f32>().sqrt()).fold(0.0, f32::max) * m.size;
            let p = i.m.pos();
            let d = mesh::sub(p, mid);
            deep = deep.max(mesh::len(d).min(most * 4.0) + size.min(most));
            if mesh::len(d) - size < most {
                for (c, a) in [r, u, b].iter().enumerate() {
                    lo[c] = lo[c].min(dot(d, *a) - size);
                    hi[c] = hi[c].max(dot(d, *a) + size);
                }
            }
        }
        if lo[0] > hi[0] {
            (lo, hi) = ([-1.0; 3], [1.0; 3]);
        }
        let half = ((hi[0] - lo[0]).max(hi[1] - lo[1]) * 0.5).min(most);
        // (in steps, and on whole points of the picture, so edges don't crawl)
        let half = 1.2f32.powf((half.max(0.05).ln() / 1.2f32.ln()).ceil());
        let one = half * 2.0 / SHADOW as f32;
        let c = [0, 1].map(|k| {
            let m = ((lo[k] + hi[k]) * 0.5).clamp(-most, most);
            ((m + dot(mid, [r, u][k])) / one).round() * one
        });
        let deep = deep * 2.0;
        let z = dot(mid, b);
        ([[r[0] / half, u[0] / half, -b[0] / (2.0 * deep), 0.0], [r[1] / half, u[1] / half, -b[1] / (2.0 * deep), 0.0], [r[2] / half, u[2] / half, -b[2] / (2.0 * deep), 0.0], [-c[0] / half, -c[1] / half, 0.5 + z / (2.0 * deep), 1.0]], one)
    }

    fn flat_pass<'a>(&self, enc: &'a mut wgpu::CommandEncoder, to: &wgpu::TextureView, clear: bool) -> wgpu::RenderPass<'a> {
        enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("3d-sum"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: to, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: if clear { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) } else { wgpu::LoadOp::Load }, store: wgpu::StoreOp::Store } })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        })
    }

    fn buffer(&self, label: &str, bytes: &[u8], usage: wgpu::BufferUsages) -> wgpu::Buffer {
        let b = self.device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size: bytes.len() as u64, usage: usage | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        self.queue.write_buffer(&b, 0, bytes);
        b
    }

    fn draw_batches(&self, pass: &mut wgpu::RenderPass, batches: &[Batch], ib: &Option<wgpu::Buffer>, dark: bool) {
        let Some(ib) = ib else { return };
        pass.set_vertex_buffer(1, ib.slice(..));
        for b in batches {
            let Some(Some(m)) = self.meshes.get(&b.mesh) else { continue };
            if dark {
                // (texts are flat pictures with holes)
                if b.mesh == "text" {
                    continue;
                }
            } else {
                pass.set_pipeline(if b.solid { &self.solid } else { &self.clear });
                pass.set_bind_group(1, &self.pics[&b.pic].bg, &[]);
            }
            pass.set_vertex_buffer(0, m.buf.slice(..));
            if let Some(r) = m.parts.get(b.part).filter(|r| !r.is_empty()) {
                pass.draw(r.clone(), b.from..b.to);
            }
        }
    }

    fn draw_inner(&mut self, s: &SpaceSnap, shots: &[Moment], pics: &HashMap<PicKey, Shown>, w: u32, h: u32, stay: bool) -> Result<Drawn> {
        let keys: Vec<String> = s.space.nodes.iter().map(mesh_key).collect();
        let white = self.picture(&self.white.clone(), false);
        let wd = &s.space.world_at(shots[shots.len() / 2].now.beat);
        let l = M34::turn(wd.light_yaw, wd.light_pitch, 0.0);
        let light = [l.0[0][2], l.0[1][2], l.0[2][2]];
        let mirror = if wd.floor && !wd.floor_clear { wd.mirror.clamp(0.0, 1.0) } else { 0.0 };
        let view = |t: &wgpu::Texture| t.create_view(&Default::default());
        let (msaa, depth, out) = (self.texture(COLOR, w, h, SAMPLES), self.texture(DEPTH, w, h, SAMPLES), self.texture(COLOR, w, h, 1));
        let (mv, dv, ov) = (view(&msaa), view(&depth), view(&out));
        let sum = (shots.len() > 1).then(|| self.texture(SUM, w, h, 1));
        let mut enc = self.device.create_command_encoder(&Default::default());
        self.screens(&mut enc, pics);
        let read = |s: &Self, t: &wgpu::TextureView| {
            s.device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("3d-sum"), layout: &s.pic, entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(t) }, wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::Sampler(&s.sampler) }] })
        };
        let one = sum.as_ref().map(|_| read(self, &ov));
        let mut sun: Option<(M4, f32)> = None;
        let mut last: (Vec<Batch>, Option<wgpu::Buffer>, Vec<Lamp>) = Default::default();
        let mut first = None;
        for (n, shot) in shots.iter().enumerate() {
            let v = &shot.v;
            if n == 0 || !shot.list.is_empty() {
                let (batches, insts) = self.gather(s, &keys, &shot.now, &shot.list, v, pics);
                let ib = (!insts.is_empty()).then(|| self.buffer("copies", bytemuck::cast_slice(&insts), wgpu::BufferUsages::VERTEX));
                last = (batches, ib, self.lamps(s, &keys, &shot.list, v, &shot.now, pics, wd.screen_light.max(0.0)));
            }
            let (batches, ib, lamps) = &last;
            let fresh = sun.is_none();
            let (sun_vp, texel) = *sun.get_or_insert_with(|| if wd.shadows > 0.0 { self.sun_view(&keys, &shot.list, v, &l) } else { ([[0.0; 4]; 4], 0.0) });
            let lamp = |f: &dyn Fn(&Lamp) -> [f32; 4]| std::array::from_fn(|i| lamps.get(i).map(f).unwrap_or([0.0, 0.0, 0.0, 1.0]));
            let (vp, inv) = camera(v, w as f32 / h as f32, shot.lens);
            let main = Globals {
                vp,
                inv,
                sun_vp,
                eye: [v.eye[0], v.eye[1], v.eye[2], shot.now.t as f32],
                top: rgb(wd.top, wd.stars.max(0.0)),
                bottom: rgb(wd.bottom, if wd.sky { wd.fog.max(0.0) } else { 0.0 }),
                sun: rgb(wd.sun_color, wd.sun.max(0.0)),
                sun_dir: [light[0], light[1], light[2], 0.0],
                light: [light[0], light[1], light[2], wd.ambient.clamp(0.0, 1.0)],
                floor_c: if wd.floor_clear { [0.0; 4] } else { rgb(wd.floor_color, 1.0 - mirror) },
                grid_c: rgb(wd.grid_color, if wd.floor_clear { 0.0 } else { wd.grid.max(0.0) }),
                lamp_at: lamp(&|l| l.1),
                lamp_c: lamp(&|l| l.2),
                lamps: [lamps.len() as f32, 0.0, 0.0, 0.0],
                misc: [wd.floor_y, 0.0, 1.0, wd.sky as u8 as f32],
                shadow: [wd.shadows.clamp(0.0, 1.0), texel, 1.0 / SHADOW as f32, wd.floor_clear as u8 as f32],
            };
            let bind = |g: &Globals| {
                let b = self.buffer("3d", bytemuck::bytes_of(g), wgpu::BufferUsages::UNIFORM);
                (self.bind_globals(&b), b)
            };
            let ((g, gb), (gm, _)) = (bind(&main), bind(&Globals { misc: [wd.floor_y, 1.0, 0.85, main.misc[3]], ..main }));
            // the light doesn't move with the lens: one look at the shadows does for all
            if wd.shadows > 0.0 && fresh {
                let lone = self.device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("3d-shadow"), layout: &self.lone, entries: &[wgpu::BindGroupEntry { binding: 0, resource: gb.as_entire_binding() }] });
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("3d-shadow"),
                    color_attachments: &[],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment { view: &self.shadow, depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }), stencil_ops: None }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&self.dark);
                pass.set_bind_group(0, &lone, &[]);
                self.draw_batches(&mut pass, batches, ib, true);
            }
            {
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("3d"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &mv, depth_slice: None, resolve_target: Some(&ov), ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Discard } })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment { view: &dv, depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Discard }), stencil_ops: None }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_bind_group(0, &g, &[]);
                pass.set_bind_group(1, &self.pics[&white].bg, &[]);
                if wd.sky {
                    pass.set_pipeline(&self.sky);
                    pass.draw(0..3, 0..1);
                }
                let above = v.eye[1] >= wd.floor_y;
                if mirror > 0.0 && above {
                    pass.set_bind_group(0, &gm, &[]);
                    self.draw_batches(&mut pass, batches, ib, false);
                    pass.set_bind_group(0, &g, &[]);
                }
                if wd.floor && above {
                    pass.set_pipeline(&self.floor);
                    pass.set_bind_group(1, &self.pics[&white].bg, &[]);
                    pass.draw(0..4, 0..1);
                }
                self.draw_batches(&mut pass, batches, ib, false);
            }
            if let (Some(sum), Some(one)) = (&sum, &one) {
                let mut pass = self.flat_pass(&mut enc, &view(sum), n == 0);
                pass.set_pipeline(&self.sum);
                pass.set_blend_constant(wgpu::Color { r: 1.0 / shots.len() as f64, g: 1.0 / shots.len() as f64, b: 1.0 / shots.len() as f64, a: 1.0 / shots.len() as f64 });
                pass.set_bind_group(0, &g, &[]);
                pass.set_bind_group(1, one, &[]);
                pass.draw(0..3, 0..1);
            }
            first.get_or_insert(g);
        }
        if let (Some(sum), Some(g)) = (&sum, &first) {
            let all = read(self, &view(sum));
            let mut pass = self.flat_pass(&mut enc, &ov, true);
            pass.set_pipeline(&self.show);
            pass.set_bind_group(0, g, &[]);
            pass.set_bind_group(1, &all, &[]);
            pass.draw(0..3, 0..1);
        }
        let out = if wd.sky {
            out
        } else {
            let (to, from) = (self.texture(COLOR, w, h, 1), read(self, &ov));
            let mut pass = self.flat_pass(&mut enc, &view(&to), true);
            pass.set_pipeline(&self.plain);
            pass.set_bind_group(0, first.as_ref().ok_or_else(|| anyhow!("nothing to draw"))?, &[]);
            pass.set_bind_group(1, &from, &[]);
            pass.draw(0..3, 0..1);
            drop(pass);
            to
        };
        if stay {
            self.queue.submit([enc.finish()]);
            return Ok(Drawn::There(out));
        }
        gpu::read_texture(&self.device, &self.queue, enc, &out).map(Drawn::Here)
    }
}

/// What a mesh depends on.
fn mesh_key(n: &Node) -> String {
    let whole = match &n.what {
        What::Screens { .. } | What::Picture { .. } => "screen".into(),
        What::Text(_) => "text".into(),
        // (a model that was changed on disk is read again)
        What::Model { path } => format!("{}|{:?}", path.display(), crate::platform::stat(path).ok().and_then(|m| Some((m.modified().ok()?, m.len())))),
        w => format!("{w:?}"),
    };
    if n.sides.is_empty() {
        return whole;
    }
    let sides: Vec<_> = n.sides.iter().map(|s| (n.what.side(&s.side), s.turn, s.flip, s.hide, s.skin.is_some())).collect();
    format!("{whole}|{sides:?}")
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use super::super::{presets, Copies, Moves, Node, Shot, Space, World, P3};
    use super::*;
    use crate::daw::project::Project;

    fn empty(space: Space) -> (VideoSnap, SpaceSnap) {
        (VideoSnap::build(&Project::default()), SpaceSnap { space, onsets: HashMap::new(), beat: 0.0 })
    }

    fn px(i: &Image, x: f32, y: f32) -> [u8; 4] {
        let k = (((y * i.h as f32) as u32 * i.w + (x * i.w as f32) as u32) * 4) as usize;
        i.px[k..k + 4].try_into().unwrap()
    }

    /// A red cube on a mirror, nothing behind it; a picture on a screen the right way round.
    #[test]
    fn draws_solids_screens_and_mirrors() {
        if !works() {
            return;
        }
        let red = Node { color: [255, 0, 0], ..Node::new("c", What::Cube, Moves::of(&[(P3::Y, 1.0)])) };
        let world = World { sky: false, floor: true, floor_y: 0.0, mirror: 1.0, grid: 0.0, ambient: 1.0, ..Default::default() };
        let cam = Shot { place: Moves::of(&[(P3::Dist, 5.0), (P3::Pitch, 4.0)]), ..Default::default() };
        let (v, mut s) = empty(Space { world, nodes: vec![red], shots: vec![cam], ..Default::default() });
        let i = render(&v, &s, 0.0, 320, 180, &|_: &Path| None).unwrap().0;
        let (cube, below, side) = (px(&i, 0.5, 0.32), px(&i, 0.5, 0.7), px(&i, 0.05, 0.1));
        assert!(cube[0] > 200 && cube[1] < 60 && cube[3] == 255, "{cube:?}");
        assert!(below[0] > 100 && below[1] < 60, "its mirror image: {below:?}");
        assert_eq!(side[3], 0, "no sky: see-through");
        // farther things stay behind nearer ones, in whatever order they come
        let blue = Node { id: 2, color: [0, 0, 255], ..Node::new("b", What::Cube, Moves::of(&[(P3::Y, 1.0), (P3::Z, -2.0), (P3::Size, 1.2)])) };
        s.space.nodes.push(blue);
        let j = render(&v, &s, 0.0, 320, 180, &|_: &Path| None).unwrap().0;
        assert_eq!(px(&j, 0.5, 0.32), cube);

        let mut img = Image::new(64, 36);
        for (k, p) in img.px.chunks_exact_mut(4).enumerate() {
            let (x, y) = (k % 64, k / 64);
            p.copy_from_slice(&[if x < 32 { 255 } else { 0 }, if y < 18 { 255 } else { 0 }, 0, 255]);
        }
        let src = crate::video::media::Source::image(img, "a.png".into());
        s.space.nodes = vec![Node { edge_width: 0.0, copies: Copies::default(), ..Node::new("p", What::Picture { path: "a.png".into(), from: 0.0 }, Moves::default()) }];
        s.space.world.floor = false;
        s.space.shots[0].place = Moves::of(&[(P3::Dist, 1.5)]);
        let i = render(&v, &s, 0.0, 320, 180, &|_: &Path| Some(src.clone())).unwrap().0;
        let q = [px(&i, 0.3, 0.3), px(&i, 0.7, 0.3), px(&i, 0.3, 0.7), px(&i, 0.7, 0.7)].map(|p| [p[0] > 128, p[1] > 128]);
        assert_eq!(q, [[true, true], [false, true], [true, false], [false, false]]);

        // the same picture on a cube, the same way round; and a lamp lights a dark one
        s.space.world.ambient = 1.0;
        s.space.nodes = vec![Node { skin: Some(What::Picture { path: "a.png".into(), from: 0.0 }), ..Node::new("c", What::Cube, Moves::default()) }];
        s.space.shots[0].place = Moves::of(&[(P3::Dist, 2.0)]);
        let i = render(&v, &s, 0.0, 320, 180, &|_: &Path| Some(src.clone())).unwrap().0;
        let q = [px(&i, 0.42, 0.35), px(&i, 0.58, 0.35), px(&i, 0.42, 0.65), px(&i, 0.58, 0.65)].map(|p| [p[0] > 128, p[1] > 128]);
        assert_eq!(q, [[true, true], [false, true], [true, false], [false, false]]);
        s.space.world.ambient = 0.0;
        (s.space.world.light_yaw, s.space.nodes[0].skin) = (180.0, None);
        let dark = px(&render(&v, &s, 0.0, 320, 180, &|_: &Path| None).unwrap().0, 0.5, 0.5);
        s.space.nodes.push(Node { id: 2, color: [0, 255, 0], ..Node::new("l", What::Light, Moves::of(&[(P3::Z, 2.0)])) });
        let lit = px(&render(&v, &s, 0.0, 320, 180, &|_: &Path| None).unwrap().0, 0.5, 0.5);
        assert!(lit[1] > dark[1] + 80 && lit[0] < dark[0] + 20, "{dark:?} {lit:?}");
    }

    /// Each side of a cube with a picture of its own, upright as seen from there; a screen that
    /// only shows on its front.
    #[test]
    fn sides_by_themselves() {
        use super::super::Side;
        if !works() {
            return;
        }
        // red on the left half, green on the upper half
        let mut img = Image::new(64, 64);
        for (k, p) in img.px.chunks_exact_mut(4).enumerate() {
            p.copy_from_slice(&[if k % 64 < 32 { 255 } else { 0 }, if k / 64 < 32 { 255 } else { 0 }, 0, 255]);
        }
        let src = crate::video::media::Source::image(img, "a.png".into());
        let pic = || Some(What::Picture { path: "a.png".into(), from: 0.0 });
        let side = |name: &str| Side { side: name.into(), skin: pic(), ..Default::default() };
        let world = World { sky: false, floor: false, ambient: 1.0, ..Default::default() };
        let (v, mut s) = empty(Space { world, nodes: vec![Node { color: [0, 0, 255], ..Node::new("c", What::Cube, Moves::default()) }], shots: vec![Shot::default()], ..Default::default() });
        let mut look = |sides: Vec<Side>, yaw: f32, pitch: f32| {
            s.space.nodes[0].sides = sides;
            s.space.check().unwrap();
            s.space.shots[0].place = Moves::of(&[(P3::Dist, 2.0), (P3::Yaw, yaw), (P3::Pitch, pitch)]);
            let i = render(&v, &s, 0.0, 320, 180, &|_: &Path| Some(src.clone())).unwrap().0;
            [px(&i, 0.42, 0.35), px(&i, 0.58, 0.35), px(&i, 0.42, 0.65), px(&i, 0.58, 0.65)].map(|p| [p[0] > 128, p[1] > 128, p[2] > 128, p[3] > 128])
        };
        let upright = [[true, true, false, true], [false, true, false, true], [true, false, false, true], [false, false, false, true]];
        let blue = [[false, false, true, true]; 4];
        for (name, yaw, pitch) in [("front", 0.0, 0.0), ("right", 90.0, 0.0), ("back", 180.0, 0.0), ("left", 270.0, 0.0), ("top", 0.0, 90.0), ("bottom", 0.0, -90.0)] {
            assert_eq!(look(vec![side(name)], yaw, pitch), upright, "{name}");
            // no other side has it
            assert_eq!(look(vec![side(name)], yaw + 180.0, -pitch), if pitch == 0.0 { blue } else { look(vec![], 0.0, 0.0) }, "behind {name}");
        }
        let turned = look(vec![Side { turn: 90, ..side("front") }], 0.0, 0.0);
        assert_eq!(turned, [upright[2], upright[0], upright[3], upright[1]], "a quarter to the right");
        assert_eq!(look(vec![Side { flip: true, ..side("front") }], 0.0, 0.0), [upright[1], upright[0], upright[3], upright[2]]);
        // open at the front: the inner side of the back, plain or with its picture mirrored
        let open = Side { side: "front".into(), hide: true, ..Default::default() };
        assert_eq!(look(vec![open.clone(), side("back")], 0.0, 0.0), blue);
        assert_eq!(look(vec![open, Side { through: true, ..side("back") }], 0.0, 0.0), [upright[1], upright[0], upright[3], upright[2]]);
        // a screen: on both sides, only in front with a plain back, and thin
        s.space.nodes[0] = Node { edge: [0, 0, 100], ..Node::new("p", What::Picture { path: "a.png".into(), from: 0.0 }, Moves::default()) };
        let mut look = |back: Option<Side>, yaw: f32| {
            s.space.nodes[0].sides = back.into_iter().collect();
            s.space.shots[0].place = Moves::of(&[(P3::Dist, 1.5), (P3::Yaw, yaw)]);
            px(&render(&v, &s, 0.0, 320, 180, &|_: &Path| Some(src.clone())).unwrap().0, 0.4, 0.4)
        };
        let back = || Side { side: "back".into(), ..Default::default() };
        let yellow = |p: [u8; 4]| p[0] > 200 && p[1] > 200;
        assert!(yellow(look(None, 0.0)) && yellow(look(None, 180.0)));
        let b = look(Some(back()), 180.0);
        assert!(yellow(look(Some(back()), 0.0)) && !yellow(b) && b[0] < 60 && b[3] == 255, "{b:?}");
        let thin = Side { hide: true, ..back() };
        assert!(yellow(look(Some(thin.clone()), 0.0)));
        assert_eq!(look(Some(thin), 180.0)[3], 0);
    }

    /// Shadows fall away from the light, screens light the floor, a side opens and its picture
    /// moves over time, models bring their own pictures.
    #[test]
    fn light_and_moving_sides() {
        use super::super::Side;
        if !works() {
            return;
        }
        let world = World { sky: false, floor: true, floor_y: 0.0, mirror: 0.0, grid: 0.0, fog: 0.0, stars: 0.0, floor_color: [200; 3], ambient: 0.2, light_yaw: 90.0, light_pitch: 45.0, ..Default::default() };
        let cam = Shot { place: Moves::of(&[(P3::Dist, 9.0), (P3::Pitch, 70.0)]), ..Default::default() };
        let cube = Node { id: 1, ..Node::new("c", What::Cube, Moves::of(&[(P3::Y, 0.5)])) };
        let (v, mut s) = empty(Space { world, nodes: vec![cube], shots: vec![cam], ..Default::default() });
        let at = |s: &SpaceSnap, x: f32, y: f32| px(&render(&v, s, 0.0, 320, 180, &|_: &Path| None).unwrap().0, x, y);
        // the light comes from the right: the shadow is on the left
        let (l, r) = (at(&s, 0.4, 0.5), at(&s, 0.6, 0.5));
        assert!(l[0].abs_diff(r[0]) < 6, "none unless asked for: {l:?} {r:?}");
        s.space.world.shadows = 1.0;
        let (l2, r2) = (at(&s, 0.4, 0.5), at(&s, 0.6, 0.5));
        assert!(l2[0] + 40 < r2[0] && r2[0].abs_diff(r[0]) < 6, "{l2:?} {r2:?}");
        // on a floor that isn't there: only the shadow
        s.space.world.floor_clear = true;
        let (l2, r2) = (at(&s, 0.4, 0.5), at(&s, 0.6, 0.5));
        assert!(l2[3] > 60 && l2[0] < 20 && r2[3] == 0, "{l2:?} {r2:?}");

        // a green screen that faces a dark floor
        let mut img = Image::new(8, 8);
        img.px.chunks_exact_mut(4).for_each(|p| p.copy_from_slice(&[0, 255, 0, 255]));
        let green = crate::video::media::Source::image(img, "g.png".into());
        let pic = || What::Picture { path: "g.png".into(), from: 0.0 };
        s.space.world = World { floor_clear: false, shadows: 0.0, ambient: 0.0, ..s.space.world };
        s.space.nodes = vec![Node { id: 1, ..Node::new("p", pic(), Moves::of(&[(P3::Y, 1.0), (P3::Pitch, 90.0)])) }];
        s.space.shots[0].place = Moves::of(&[(P3::Dist, 5.0), (P3::Pitch, 8.0)]);
        let with = |s: &SpaceSnap, t: f64, x: f32, y: f32| px(&render(&v, s, t, 320, 180, &|_: &Path| Some(green.clone())).unwrap().0, x, y);
        let dark = with(&s, 0.0, 0.5, 0.62);
        s.space.world.screen_light = 2.0;
        let lit = with(&s, 0.0, 0.5, 0.62);
        assert!(lit[1] > dark[1] + 30 && lit[0] < dark[0] + 15, "{dark:?} {lit:?}");

        // the front opens on beat 2: then the inside is seen; before, its picture slides away
        let mut front = Side { side: "front".into(), skin: Some(pic()), color: Some([255, 0, 0]), ..Default::default() };
        front.place.key(P3::Opacity, 1.9, 1.0, Some(crate::video::model::Ease::Hold));
        front.place.key(P3::Opacity, 2.0, 0.0, None);
        front.place.key(P3::X, 0.0, 0.0, Some(crate::video::model::Ease::Linear));
        front.place.key(P3::X, 1.0, 1.5, None);
        s.space.world = World { sky: false, floor: false, ambient: 1.0, ..Default::default() };
        s.space.nodes = vec![Node { id: 1, color: [0, 0, 255], sides: vec![front], ..Node::new("c", What::Cube, Moves::default()) }];
        s.space.shots[0].place = Moves::of(&[(P3::Dist, 2.5)]);
        s.space.check().unwrap();
        let sec = |b: f64| v.tempo.secs(b);
        let seen = [0.0, 1.5, 2.5].map(|b| with(&s, sec(b), 0.5, 0.5)).map(|p| (0..3).max_by_key(|c| p[*c]).unwrap());
        assert_eq!(seen, [1, 0, 2], "the picture, the side's colour, the inside");

        let d = std::env::temp_dir().join(format!("karvus_model_{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        image::RgbaImage::from_pixel(2, 2, image::Rgba([0, 255, 0, 255])).save(d.join("a.png")).unwrap();
        std::fs::write(d.join("a.mtl"), "newmtl a\nKd 1 1 1\nmap_Kd a.png\nnewmtl b\nKd 0 0 1\n").unwrap();
        std::fs::write(d.join("a.obj"), "mtllib a.mtl\nv -1 0 0\nv 0 0 0\nv 0 1 0\nv -1 1 0\nv 1 0 0\nv 1 1 0\nvt 0 0\nvt 3 0\nvt 3 3\nusemtl a\nf 1/1 2/2 3/3\nf 1/1 3/3 4/2\nusemtl b\nf 2 5 6 3\n").unwrap();
        s.space.nodes = vec![Node { id: 1, color: [255; 3], ..Node::new("m", What::Model { path: d.join("a.obj") }, Moves::of(&[(P3::Size, 2.0), (P3::Y, -0.5)])) }];
        let two = |s: &SpaceSnap| [0.4, 0.6].map(|x| at(s, x, 0.5)).map(|p| (0..3).max_by_key(|c| p[*c]).unwrap());
        assert_eq!(two(&s), [1, 2]);
        s.space.nodes[0].sides = vec![Side { side: "A".into(), color: Some([255, 0, 0]), ..Default::default() }];
        s.space.check().unwrap();
        assert_eq!(two(&s), [0, 2]);
        std::fs::remove_dir_all(d).unwrap();
    }

    /// Out of focus and moving things get soft edges; what is sharp stays sharp.
    #[test]
    fn lens_and_shutter() {
        if !works() {
            return;
        }
        let world = World { sky: false, floor: false, ambient: 1.0, ..Default::default() };
        let cam = Shot { place: Moves::of(&[(P3::Dist, 4.0)]), ..Default::default() };
        let cube = |id, x: f32, z: f32| Node { id, color: [255; 3], ..Node::new("c", What::Cube, Moves::of(&[(P3::X, x), (P3::Z, z), (P3::D, 0.01)])) };
        let (v, mut s) = empty(Space { world, nodes: vec![cube(1, -0.8, 0.0), cube(2, 2.0, -4.0)], shots: vec![cam], ..Default::default() });
        // points of a row that are neither in nor out, on each half
        let soft = |s: &SpaceSnap| {
            let i = render(&v, s, 0.5, 640, 360, &|_: &Path| None).unwrap().0;
            let n = |a: usize, b: usize| (a..b).filter(|x| (20..235).contains(&i.px[(180 * 640 + x) * 4 + 3])).count();
            (n(0, 320), n(320, 640))
        };
        let sharp = soft(&s);
        assert!(sharp.0 <= 4 && sharp.1 <= 4, "{sharp:?}");
        s.space.shots[0].place.set(P3::Blur, 0.0, 0.6);
        let far = soft(&s);
        assert!(far.0 <= 6 && far.1 > 12, "{far:?}");
        // the far one instead
        s.space.shots[0].place.set(P3::Focus, 0.0, 4.0);
        let near = soft(&s);
        assert!(near.0 > 12 && near.1 <= 6, "{near:?}");
        s.space.shots[0].place.set(P3::Blur, 0.0, 0.0);
        s.space.world.motion_blur = 1.0;
        assert_eq!(soft(&s), sharp, "nothing moves");
        s.space.nodes[0].place.per_beat.insert(P3::X, 2.0);
        let moving = soft(&s);
        assert!(moving.0 + moving.1 > sharp.0 + sharp.1 + 8, "{moving:?}");
    }

    #[test]
    fn every_preset_draws() {
        if !works() {
            return;
        }
        for n in presets::NAMES {
            let (v, s) = empty(presets::make(n, &[1, 2, 3]).unwrap());
            let i = render(&v, &s, 1.0, 320, 180, &|_: &Path| None).unwrap().0;
            assert!(i.px.chunks_exact(4).all(|p| p[3] == 255), "{n}: the sky is everywhere");
            let seen: std::collections::HashSet<&[u8]> = i.px.chunks_exact(4).collect();
            assert!(seen.len() > 30, "{n}: {} colours", seen.len());
        }
    }
}
