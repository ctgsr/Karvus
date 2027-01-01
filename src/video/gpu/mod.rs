//! GPU compositor (wgpu): draws the same frames as the CPU compositor in `compose.rs`, from
//! the same plan (`compose::plan`) and the same prepared cells (`compose::ready`), with
//! the per-pixel work (`shade`, outline, shadow, transitions) in WGSL (`cell.wgsl`,
//! `tools.wgsl`, `post.wgsl`). Pictures inside pictures (masked clips, comps, screens of a 3D
//! scene) are made here too, when the frame needs them (`compose::Later`), and stay on the
//! card. Several frames can be drawn at once. The CPU compositor stays the reference and the fallback: `video::render`
//! picks this one when Settings allow it and a GPU adapter works.

use super::compose::{self, Cut, Far, Frames, How, Later, Op, Prepared, Ready};
use super::fx::BlendMode;
use super::media::Image;
use super::model::Transition;
use super::snap::VideoSnap;
use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

/// A picture made on the card.
pub type Made = Arc<wgpu::Texture>;

const TARGET: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
/// See-through pictures, colours weighted by their opacity.
const FINE: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const NUMBER: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;
/// Colour operations a cell can carry on the GPU (more are dropped; the effect table has far
/// fewer kinds than this).
const MAX_OPS: usize = 12;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct OpU {
    a: [f32; 4],
    b: [f32; 4],
    c: [f32; 4],
    d: [f32; 4],
}

/// `Cell` in cell.wgsl: keep the field order the same.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct CellU {
    clip: [f32; 4],
    inner: [f32; 4],
    xf: [f32; 4],
    sc: [f32; 4],
    src: [f32; 4],
    img: [f32; 4],
    misc: [f32; 4],
    cell: [f32; 4],
    cell2: [f32; 4],
    tv: [f32; 4],
    tv2: [f32; 4],
    swirl: [f32; 4],
    wave: [f32; 4],
    wave2: [f32; 4],
    mask: [f32; 4],
    mask2: [f32; 4],
    outline: [f32; 4],
    outline2: [f32; 4],
    shadow: [f32; 4],
    shadow2: [f32; 4],
    look1: [f32; 4],
    look2: [f32; 4],
    look3: [f32; 4],
    look4: [f32; 4],
    look5: [f32; 4],
    look6: [f32; 4],
    look7: [f32; 4],
    look8: [f32; 4],
    look9: [f32; 4],
    look10: [f32; 4],
    look11: [f32; 4],
    look12: [f32; 4],
    look13: [f32; 4],
    look14: [f32; 4],
    ops: [OpU; MAX_OPS],
}

fn op_u(op: &Op) -> OpU {
    let z = [0.0; 4];
    let mut o = OpU { a: z, b: z, c: z, d: z };
    match *op {
        Op::Matrix(m, off) => {
            o.a = [0.0, m[0], m[1], m[2]];
            o.b = [m[3], m[4], m[5], 0.0];
            o.c = [m[6], m[7], m[8], 0.0];
            o.d = [off[0], off[1], off[2], 0.0];
        }
        Op::Tint(t, amt) => {
            o.a = [1.0, t[0], t[1], t[2]];
            o.b = [amt, 0.0, 0.0, 0.0];
        }
        Op::Invert(amt) => o.a = [2.0, amt, 0.0, 0.0],
        Op::Posterize(l, dither, size) => o.a = [3.0, l, dither, size],
        Op::Scanlines(amt, sp) => o.a = [4.0, amt, sp, 0.0],
        Op::Lut(amt) => o.a = [7.0, amt, 0.0, 0.0],
        Op::Key { cb, cr, tol, soft, spill } => {
            o.a = [5.0, cb, cr, tol];
            o.b = [soft, spill, 0.0, 0.0];
        }
        Op::Gmap { dark, light, amt } => {
            o.a = [8.0, amt, 0.0, 0.0];
            o.b = [dark[0], dark[1], dark[2], 0.0];
            o.c = [light[0], light[1], light[2], 0.0];
        }
        Op::Pattern { kind, scale, phase, a, b, amt, mode } => {
            o.a = [9.0, kind, scale, phase];
            o.b = [a[0], a[1], a[2], amt];
            o.c = [b[0], b[1], b[2], mode];
        }
        Op::Halftone { size, cos, sin, amt, ink } => {
            o.a = [10.0, size, cos, sin];
            o.b = [amt, ink, 0.0, 0.0];
        }
        Op::Grade { exp, contrast, wb, sat, vib, lift, inv_gamma, gain } => {
            o.a = [6.0, exp, contrast, sat];
            o.b = [wb[0], wb[1], wb[2], vib];
            o.c = [lift, inv_gamma, gain, 0.0];
        }
    }
    o
}

fn cell_u(p: &Prepared, out_h: f32, blend: BlendMode) -> CellU {
    let r = |v: [i32; 4]| v.map(|x| x as f32);
    let z = [0.0; 4];
    let mut u = CellU {
        clip: r(p.clip),
        inner: r(p.inner),
        xf: [p.cx, p.cy, p.cos, p.sin],
        sc: [p.inv_sx, p.inv_sy, p.pix, p.alpha],
        src: [p.src[0], p.src[1], p.src[2].max(1.0), p.src[3].max(1.0)],
        img: [p.img.w as f32, p.img.h as f32, p.flip_h as u8 as f32, p.flip_v as u8 as f32],
        misc: [p.mirror.map(|m| m as f32).unwrap_or(-1.0), p.cell.is_some() as u8 as f32, p.ops.len().min(MAX_OPS) as f32, out_h],
        cell: z,
        cell2: z,
        tv: z,
        tv2: [0.0, 0.0, 0.0, -1.0],
        swirl: z,
        wave: z,
        wave2: z,
        mask: z,
        mask2: z,
        outline: z,
        outline2: z,
        shadow: z,
        shadow2: z,
        look1: [p.look.blur, p.look.sharpen, p.look.split[0], p.look.split[1]],
        look2: [p.look.glow[0], p.look.glow[1], p.look.glow[2], p.look.grain],
        look3: [p.look.vignette[0], p.look.vignette[1], p.look.vignette[2], p.look.frame as f32],
        look4: [p.look.kaleido[0], p.look.kaleido[1], p.look.half[0], p.look.half[1]],
        look5: p.look.mask,
        look6: [p.look.mask2[0], p.look.mask2[1], p.look.mask2[2], p.src_alpha as u8 as f32],
        look7: p.look.bulge,
        look8: p.look.ripple,
        look9: [p.look.ripple2, p.look.polar[0], p.look.polar[1], p.look.polar[2]],
        look10: [p.look.tile[0], p.look.tile[1], p.look.tile[2], 0.0],
        look11: p.look.glitch,
        look12: [p.look.zblur[0], p.look.zblur[1], p.look.zblur[2], 0.0],
        look13: [p.look.mblur[0], p.look.mblur[1], p.look.edges[0], p.look.edges[1]],
        look14: [p.look.edges[2], p.look.edge_c[0], p.look.edge_c[1], p.look.edge_c[2]],
        ops: [OpU { a: z, b: z, c: z, d: z }; MAX_OPS],
    };
    // compose::shade uses the source size of the crop, at least a pixel
    if let Some([ccx, ccy, c, s, hw, hh]) = p.cell {
        u.cell = [ccx, ccy, c, s];
        u.cell2 = [hw, hh, 0.0, 0.0];
    }
    u.cell2[2] = blend as u8 as f32;
    if let Some(tv) = &p.tv {
        u.tv = [tv.noise, tv.jitter, tv.bleed, tv.vignette];
        u.tv2 = [tv.roll, tv.frame as f32, tv.half[0], tv.half[1]];
    }
    if let Some(sw) = &p.swirl {
        u.swirl = [sw.angle, sw.radius, sw.c[0], sw.c[1]];
    }
    if let Some(w) = &p.wave {
        u.wave = [w.amp, w.freq, w.phase, w.smear];
        u.wave2 = [1.0, 0.0, 0.0, 0.0];
    }
    if let Some(m) = &p.mask {
        u.mask = [m.x0, m.y0, m.f, 1.0];
        u.mask2 = [m.w as f32, m.h as f32, m.outline.is_some() as u8 as f32, m.shadow.is_some() as u8 as f32];
        if let Some((c, th, soft, op)) = m.outline {
            u.outline = [c[0], c[1], c[2], op];
            u.outline2 = [th, soft, 0.0, 0.0];
        }
        if let Some((c, dx, dy, op)) = m.shadow {
            u.shadow = [c[0], c[1], c[2], op];
            u.shadow2 = [dx, dy, 0.0, 0.0];
        }
    }
    for (i, op) in p.ops.iter().take(MAX_OPS).enumerate() {
        u.ops[i] = op_u(op);
    }
    u
}

/// Something uploaded to the GPU, kept while it is in use.
struct Uploaded<T> {
    /// (its address stays its own as long as this is here)
    of: std::sync::Weak<T>,
    view: wgpu::TextureView,
    used: u64,
    bytes: u64,
}

/// Drops what wasn't drawn since `keep`, but for as much as fits in `room` of what may come again:
/// the last drawn of it.
fn forget<T>(kept: &Kept<T>, keep: u64, room: u64) {
    let mut kept = kept.lock();
    kept.retain(|_, u| u.used >= keep || (room > 0 && u.of.strong_count() > 0));
    let mut over = kept.values().map(|u| u.bytes).sum::<u64>().saturating_sub(room);
    if room == 0 || over == 0 {
        return;
    }
    let mut old: Vec<(u64, usize, u64)> = kept.iter().filter(|(_, u)| u.used < keep).map(|(k, u)| (u.used, *k, u.bytes)).collect();
    old.sort_unstable();
    for (_, k, bytes) in old {
        if over == 0 {
            break;
        }
        kept.remove(&k);
        over = over.saturating_sub(bytes);
    }
}

type Kept<T> = Mutex<HashMap<usize, Uploaded<T>>>;

/// Frames an uploaded picture stays after it was last drawn.
const KEEP: u64 = 6;
/// Bytes of buffers kept for uploads.
const MOST_READY: u64 = 128 << 20;

pub struct Gpu {
    pub(super) device: wgpu::Device,
    pub(super) queue: wgpu::Queue,
    /// One per `BlendMode`, in its order.
    cell_pipelines: Vec<wgpu::RenderPipeline>,
    /// A cell in a see-through picture.
    fine_pipeline: wgpu::RenderPipeline,
    /// How opaque a cell is, for its outline and shadow.
    alpha_pipeline: wgpu::RenderPipeline,
    post_pipeline: wgpu::RenderPipeline,
    tools: Tools,
    cell_bgl: wgpu::BindGroupLayout,
    vp_bgl: wgpu::BindGroupLayout,
    post_bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// 1 × 1 R32Float, for cells without an outline or shadow mask.
    dummy_mask: wgpu::TextureView,
    /// 1 × 1 × 1, for cells without a LUT.
    dummy_lut: wgpu::TextureView,
    /// LUTs uploaded as 3D textures, by table.
    luts: Mutex<HashMap<usize, (Arc<crate::video::lut::Lut>, wgpu::TextureView)>>,
    textures: Kept<Image>,
    covers: Kept<crate::video::mask::Cover>,
    /// Bytes of uploaded pictures to keep for when they come again (`set_room`).
    room: AtomicU64,
    /// Whether the card has memory of its own.
    own_memory: bool,
    /// Buffers frames are read back through.
    spare: Mutex<Vec<wgpu::Buffer>>,
    /// Buffers pictures go to the card through, open for writing.
    ready: Arc<Mutex<Vec<wgpu::Buffer>>>,
    /// Render calls so far (texture cache ageing).
    frame: AtomicU64,
    align: u64,
    /// Adapter name and backend, for Settings.
    pub name: String,
}

/// The passes of tools.wgsl.
struct Tools {
    dist: wgpu::RenderPipeline,
    blur: wgpu::RenderPipeline,
    fine: wgpu::RenderPipeline,
    plain: wgpu::RenderPipeline,
    merge: wgpu::RenderPipeline,
    /// Adds a part (the blend constant) of a picture to another.
    sum: wgpu::RenderPipeline,
    copy: wgpu::RenderPipeline,
    yuv: wgpu::RenderPipeline,
}

static GPU: OnceLock<Option<Gpu>> = OnceLock::new();

/// The GPU compositor, made on first use (None: no usable adapter).
pub fn get() -> Option<&'static Gpu> {
    GPU.get_or_init(|| match Gpu::new() {
        Ok(g) => Some(g),
        Err(e) => {
            crate::log::say!("video", "no GPU video compositor ({e:#}); using the CPU");
            None
        }
    })
    .as_ref()
}

/// The adapter in use, if the GPU compositor has started (or could).
pub fn adapter_name() -> Option<String> {
    get().map(|g| g.name.clone())
}

/// A picture made on the card and brought here, colours weighted by their opacity: for effects
/// that work on pixels. Nothing (and the CPU from the next frame on) when the card fails.
pub(super) fn read_fine(l: Later) -> effectcraft_effects::Image {
    let (w, h) = (l.w, l.h);
    let r = get().ok_or_else(|| anyhow!("no GPU")).and_then(|g| {
        g.checked(|| {
            let mut enc = g.device.create_command_encoder(&Default::default());
            let t = g.recorder(&mut enc).fine(&Arc::new(l));
            let mut out = effectcraft_effects::Image::new(w, h);
            let small = t.format() == TARGET;
            let table = halves();
            g.read(enc, &t, |y, row| {
                let to = &mut out.data[y * w as usize..(y + 1) * w as usize];
                if small {
                    to.iter_mut().zip(row.chunks_exact(4)).for_each(|(o, p)| *o = [0, 1, 2, 3].map(|c| p[c] as f32 / 255.0));
                } else {
                    to.iter_mut().zip(row.chunks_exact(8)).for_each(|(o, p)| *o = [0, 1, 2, 3].map(|c| table[u16::from_le_bytes([p[c * 2], p[c * 2 + 1]]) as usize]));
                }
            })?;
            Ok(out)
        })
    });
    r.unwrap_or_else(|e| {
        super::gpu_failed(&e);
        effectcraft_effects::Image::new(w, h)
    })
}

/// A picture made on the card as an ordinary one.
pub(super) fn read_plain(l: &Arc<Later>) -> Option<Image> {
    let g = get()?;
    let r = g.checked(|| {
        let mut enc = g.device.create_command_encoder(&Default::default());
        let t = g.recorder(&mut enc).plain(l);
        read_texture(&g.device, &g.queue, enc, &t)
    });
    r.map_err(|e| super::gpu_failed(&e)).ok()
}

/// Every half-precision number.
fn halves() -> &'static [f32] {
    static T: OnceLock<Vec<f32>> = OnceLock::new();
    T.get_or_init(|| {
        (0..=u16::MAX)
            .map(|v| {
                let (e, m) = ((v >> 10) & 31, (v & 1023) as f32);
                let x = match e {
                    0 => m * 2f32.powi(-24),
                    31 => 0.0,
                    e => (1.0 + m / 1024.0) * 2f32.powi(e as i32 - 15),
                };
                if v >> 15 == 1 { -x } else { x }
            })
            .collect()
    })
}

/// A LUT as an Rgba32Float 3D texture (read with exact trilinear maths in cell.wgsl).
fn lut_texture(device: &wgpu::Device, queue: &wgpu::Queue, n: u32, data: &[[f32; 3]]) -> wgpu::TextureView {
    let size = wgpu::Extent3d { width: n, height: n, depth_or_array_layers: n };
    let t = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("lut"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D3,
        format: wgpu::TextureFormat::Rgba32Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let rgba: Vec<f32> = data.iter().flat_map(|c| [c[0], c[1], c[2], 1.0]).collect();
    queue.write_texture(
        wgpu::TexelCopyTextureInfo { texture: &t, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        bytemuck::cast_slice(&rgba),
        wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(n * 16), rows_per_image: Some(n) },
        size,
    );
    t.create_view(&Default::default())
}

/// The fixed blending that finishes a blend mode (cell.wgsl shapes the colour for Multiply and
/// Darken). The frame's alpha stays 1.
fn blend_state(m: BlendMode) -> wgpu::BlendState {
    use wgpu::{BlendComponent as C, BlendFactor as F, BlendOperation as O};
    let c = |src_factor, dst_factor, operation| C { src_factor, dst_factor, operation };
    let keep_alpha = c(F::Zero, F::One, O::Add);
    let color = match m {
        BlendMode::Normal => return wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING,
        BlendMode::Add => c(F::One, F::One, O::Add),
        BlendMode::Screen => c(F::OneMinusDst, F::One, O::Add),
        BlendMode::Multiply => c(F::Zero, F::Src, O::Add),
        BlendMode::Subtract => c(F::One, F::One, O::ReverseSubtract),
        BlendMode::Lighten => c(F::One, F::One, O::Max),
        BlendMode::Darken => c(F::One, F::One, O::Min),
    };
    wgpu::BlendState { color, alpha: keep_alpha }
}

fn uniform_entry(binding: u32, vis: wgpu::ShaderStages) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry { binding, visibility: vis, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None }
}

fn tex_entry(binding: u32, filterable: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
        count: None,
    }
}

impl Gpu {
    fn new() -> Result<Self> {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = if cfg!(windows) { wgpu::Backends::PRIMARY } else { wgpu::Backends::PRIMARY | wgpu::Backends::GL };
        desc.flags = desc.flags.with_env();
        let instance = wgpu::Instance::new(desc);
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions { power_preference: wgpu::PowerPreference::HighPerformance, ..Default::default() })).map_err(|e| anyhow!("no GPU adapter: {e}"))?;
        let info = adapter.get_info();
        let limits = wgpu::Limits { max_texture_dimension_2d: adapter.limits().max_texture_dimension_2d.min(16384), ..wgpu::Limits::downlevel_defaults() };
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("karvus-video"), required_limits: limits, ..Default::default() })).map_err(|e| anyhow!("no GPU device: {e}"))?;
        // errors are caught per render (error scopes); anything else is logged, not a panic
        device.on_uncaptured_error(Arc::new(|e| crate::log::say!("video", "GPU error: {e}")));
        let cell_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("karvus-cell"), source: wgpu::ShaderSource::Wgsl(include_str!("cell.wgsl").into()) });
        let post_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("karvus-post"), source: wgpu::ShaderSource::Wgsl(include_str!("post.wgsl").into()) });
        let cell_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("cell"),
            entries: &[
                uniform_entry(0, wgpu::ShaderStages::VERTEX_FRAGMENT),
                tex_entry(1, true),
                wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
                tex_entry(3, false),
                tex_entry(4, false),
                wgpu::BindGroupLayoutEntry {
                    binding: 5,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D3, multisampled: false },
                    count: None,
                },
            ],
        });
        let vp_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("viewport"), entries: &[uniform_entry(0, wgpu::ShaderStages::VERTEX)] });
        let post_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor { label: Some("post"), entries: &[uniform_entry(0, wgpu::ShaderStages::FRAGMENT), tex_entry(1, false), tex_entry(2, false)] });
        let target = |blend: Option<wgpu::BlendState>| [Some(wgpu::ColorTargetState { format: TARGET, blend, write_mask: wgpu::ColorWrites::ALL })];
        let cell_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("cell"), bind_group_layouts: &[Some(&cell_bgl), Some(&vp_bgl)], immediate_size: 0 });
        let cell_pipelines = BlendMode::ALL
            .iter()
            .map(|m| {
                let cell_targets = target(Some(blend_state(*m)));
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: Some("cell"),
                    layout: Some(&cell_layout),
                    vertex: wgpu::VertexState { module: &cell_shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                    primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
                    depth_stencil: None,
                    multisample: wgpu::MultisampleState::default(),
                    fragment: Some(wgpu::FragmentState { module: &cell_shader, entry_point: Some("fs"), compilation_options: Default::default(), targets: &cell_targets }),
                    multiview_mask: None,
                    cache: None,
                })
            })
            .collect();
        let single = |vs: &str, fs: &str, format: wgpu::TextureFormat, blend: Option<wgpu::BlendState>, topology: wgpu::PrimitiveTopology| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(fs),
                layout: Some(&cell_layout),
                vertex: wgpu::VertexState { module: &cell_shader, entry_point: Some(vs), compilation_options: Default::default(), buffers: &[] },
                primitive: wgpu::PrimitiveState { topology, ..Default::default() },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                fragment: Some(wgpu::FragmentState { module: &cell_shader, entry_point: Some(fs), compilation_options: Default::default(), targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL })] }),
                multiview_mask: None,
                cache: None,
            })
        };
        let fine_pipeline = single("vs", "fs", FINE, Some(blend_state(BlendMode::Normal)), wgpu::PrimitiveTopology::TriangleStrip);
        let alpha_pipeline = single("vs_all", "fs_alpha", NUMBER, None, wgpu::PrimitiveTopology::TriangleList);
        let post_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("post"), bind_group_layouts: &[Some(&post_bgl)], immediate_size: 0 });
        let post_targets = target(None);
        let post_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("post"),
            layout: Some(&post_layout),
            vertex: wgpu::VertexState { module: &post_shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            fragment: Some(wgpu::FragmentState { module: &post_shader, entry_point: Some("fs"), compilation_options: Default::default(), targets: &post_targets }),
            multiview_mask: None,
            cache: None,
        });
        let tools_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("karvus-tools"), source: wgpu::ShaderSource::Wgsl(include_str!("tools.wgsl").into()) });
        let tool = |fs: &str, format: wgpu::TextureFormat, blend: Option<wgpu::BlendState>| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(fs),
                layout: Some(&post_layout),
                vertex: wgpu::VertexState { module: &tools_shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState { module: &tools_shader, entry_point: Some(fs), compilation_options: Default::default(), targets: &[Some(wgpu::ColorTargetState { format, blend, write_mask: wgpu::ColorWrites::ALL })] }),
                multiview_mask: None,
                cache: None,
            })
        };
        let part = wgpu::BlendComponent { src_factor: wgpu::BlendFactor::Constant, dst_factor: wgpu::BlendFactor::One, operation: wgpu::BlendOperation::Add };
        let tools = Tools {
            dist: tool("dist", NUMBER, None),
            blur: tool("blur", NUMBER, None),
            fine: tool("fine", FINE, None),
            plain: tool("plain", TARGET, None),
            merge: tool("merge", FINE, None),
            sum: tool("copy", FINE, Some(wgpu::BlendState { color: part, alpha: part })),
            copy: tool("copy", TARGET, None),
            yuv: tool("yuv", wgpu::TextureFormat::R8Unorm, None),
        };
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("picture"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let dummy = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("no-mask"),
            size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let dummy_lut = lut_texture(&device, &queue, 1, &[[0.0; 3]]);
        let align = device.limits().min_uniform_buffer_offset_alignment.max(256) as u64;
        let name = format!("{} ({:?})", info.name, info.backend);
        Ok(Self {
            dummy_mask: dummy.create_view(&Default::default()),
            dummy_lut,
            luts: Default::default(),
            device,
            queue,
            cell_pipelines,
            fine_pipeline,
            alpha_pipeline,
            post_pipeline,
            tools,
            cell_bgl,
            vp_bgl,
            post_bgl,
            sampler,
            textures: Default::default(),
            covers: Default::default(),
            room: AtomicU64::new(0),
            own_memory: info.device_type == wgpu::DeviceType::DiscreteGpu,
            spare: Default::default(),
            ready: Default::default(),
            frame: AtomicU64::new(0),
            align,
            name,
        })
    }

    fn texture(&self, format: wgpu::TextureFormat, w: u32, h: u32, usage: wgpu::TextureUsages) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("picture"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: usage | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
    }

    /// One to draw into, then to read.
    fn target(&self, format: wgpu::TextureFormat, w: u32, h: u32) -> wgpu::Texture {
        self.texture(format, w.max(1), h.max(1), wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC)
    }

    /// `of` as a texture, uploaded unless it is there already.
    fn uploaded<T>(&self, kept: &Kept<T>, of: &Arc<T>, format: wgpu::TextureFormat, (w, h): (u32, u32), bytes: &[u8]) -> wgpu::TextureView {
        let key = Arc::as_ptr(of) as usize;
        let now = self.frame.load(Ordering::Relaxed);
        if let Some(u) = kept.lock().get_mut(&key) {
            u.used = now;
            return u.view.clone();
        }
        let _p = crate::prof::scope("video: upload");
        let (w, h) = (w.max(1), h.max(1));
        let t = self.texture(format, w, h, wgpu::TextureUsages::COPY_DST);
        self.fill(&t, bytes);
        let view = t.create_view(&Default::default());
        kept.lock().insert(key, Uploaded { of: Arc::downgrade(of), view: view.clone(), used: now, bytes: read_size(&t) });
        view
    }

    /// Rows of pixels into a texture made for them. (`Queue::write_texture` copies them while it holds
    /// the queue, so frames drawn side by side would wait for each other's.)
    fn fill(&self, t: &wgpu::Texture, bytes: &[u8]) {
        let ((rw, row), need) = (row_bytes(t), read_size(t));
        let ready = {
            let mut ready = self.ready.lock();
            ready.iter().position(|b| (need..=need * 4).contains(&b.size())).map(|i| ready.swap_remove(i))
        };
        let new = || self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("upload"), size: need.next_power_of_two(), usage: wgpu::BufferUsages::COPY_SRC | wgpu::BufferUsages::MAP_WRITE, mapped_at_creation: true });
        let buf = ready.unwrap_or_else(new);
        if let Ok(mut to) = buf.slice(..).get_mapped_range_mut() {
            for (y, from) in bytes.chunks_exact(rw as usize).take(t.height() as usize).enumerate() {
                let at = y * row as usize;
                to.slice(at..at + from.len()).copy_from_slice(from);
            }
        }
        buf.unmap();
        let mut enc = self.device.create_command_encoder(&Default::default());
        enc.copy_buffer_to_texture(
            wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(t.height()) } },
            wgpu::TexelCopyTextureInfo { texture: t, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            t.size(),
        );
        // (at once: another frame may find the texture and draw with it before this one is done)
        self.queue.submit([enc.finish()]);
        // ready again when the card has read it (new ones cost more than what is put in them)
        let (again, ready) = (buf.clone(), self.ready.clone());
        buf.map_async(wgpu::MapMode::Write, .., move |r| {
            let mut ready = ready.lock();
            if r.is_ok() && ready.iter().map(|b| b.size()).sum::<u64>() + again.size() <= MOST_READY {
                ready.push(again);
            }
        });
    }

    fn uniform(&self, bytes: &[u8]) -> wgpu::Buffer {
        let b = self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("video"), size: bytes.len() as u64, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        self.queue.write_buffer(&b, 0, bytes);
        b
    }

    pub(super) fn recorder<'a>(&'a self, enc: &'a mut wgpu::CommandEncoder) -> Recorder<'a> {
        Recorder { g: self, enc, plain: HashMap::new(), fine: HashMap::new() }
    }

    /// `f`, with what the card complains about as an error.
    fn checked<T>(&self, f: impl FnOnce() -> Result<T>) -> Result<T> {
        let scope = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let memory = self.device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let r = f();
        let memory = pollster::block_on(memory.pop());
        match memory.or(pollster::block_on(scope.pop())) {
            Some(e) => Err(anyhow!("GPU: {e}")),
            None => r,
        }
    }

    /// Run `enc` and hand over the rows of a texture.
    fn read(&self, enc: wgpu::CommandEncoder, tex: &wgpu::Texture, row: impl FnMut(usize, &[u8])) -> Result<()> {
        let need = read_size(tex);
        let buf = {
            let mut spare = self.spare.lock();
            spare.iter().position(|b| b.size() == need).map(|i| spare.swap_remove(i))
        };
        let buf = buf.unwrap_or_else(|| read_buffer(&self.device, need));
        read_rows(&self.device, &self.queue, enc, tex, &buf, row)?;
        let mut spare = self.spare.lock();
        spare.push(buf);
        if spare.len() > 6 {
            spare.remove(0);
        }
        Ok(())
    }

    /// `compose::render` on the GPU: the frame at song time `t` into `out` (its size).
    pub fn render<'a>(&self, snap: &VideoSnap, t: f64, out: &mut Image, frames: impl Into<Frames<'a>>) -> Result<()> {
        let (w, h) = (out.w.max(1), out.h.max(1));
        if out.px.len() != (w * h * 4) as usize {
            *out = Image::new(w, h);
        }
        self.render_as(snap, t, (w, h), &mut out.px, false, frames.into())
    }

    /// Keep up to `bytes` of uploaded pictures (less on a card that shares the computer's memory);
    /// 0: only the ones being drawn.
    pub fn set_room(&self, bytes: u64) {
        self.room.store(if self.own_memory { bytes } else { bytes.min(256 << 20) }, Ordering::Relaxed);
        if bytes == 0 {
            forget(&self.textures, self.frame.load(Ordering::Relaxed).saturating_sub(KEEP), 0);
            self.ready.lock().clear();
        }
    }

    /// Whether `render_yuv` can make frames of this size.
    pub fn takes_yuv(&self, (w, h): (u32, u32)) -> bool {
        w % 2 == 0 && h % 2 == 0 && w > 0 && h > 0 && h / 2 * 3 <= self.device.limits().max_texture_dimension_2d
    }

    /// `render` for a video file: `yuv::from_rgba` of the frame, made on the card.
    pub fn render_yuv<'a>(&self, snap: &VideoSnap, t: f64, size: (u32, u32), out: &mut Vec<u8>, frames: impl Into<Frames<'a>>) -> Result<()> {
        out.resize(crate::video::yuv::size(size.0, size.1), 0);
        self.render_as(snap, t, size, out, true, frames.into())
    }

    fn render_as(&self, snap: &VideoSnap, t: f64, size: (u32, u32), out: &mut [u8], yuv: bool, frames: Frames) -> Result<()> {
        let frames = frames.on_card();
        let now = self.frame.fetch_add(1, Ordering::Relaxed) + 1;
        let mut r = self.checked(|| self.render_inner(snap, t, size, out, yuv, frames));
        if r.is_err() && self.room.swap(0, Ordering::Relaxed) > 0 {
            // (it may have been too much for the card)
            forget(&self.textures, u64::MAX, 0);
            r = self.checked(|| self.render_inner(snap, t, size, out, yuv, frames));
        }
        // pictures not drawn for a while are dropped
        let keep = now.saturating_sub(KEEP);
        forget(&self.textures, keep, self.room.load(Ordering::Relaxed));
        forget(&self.covers, keep, 0);
        // tables the loader dropped (their file changed)
        self.luts.lock().retain(|_, (l, _)| Arc::strong_count(l) > 1);
        r
    }

    fn render_inner(&self, snap: &VideoSnap, t: f64, (w, h): (u32, u32), out: &mut [u8], yuv: bool, frames: Frames) -> Result<()> {
        let mut enc = self.device.create_command_encoder(&Default::default());
        let one = |t: f64, enc: &mut wgpu::CommandEncoder| {
            let p = crate::prof::scope("video: all pictures and cells");
            let (main, over) = compose::ready(snap, t, w, h, frames);
            drop(p);
            let _p = crate::prof::scope("video: record");
            let mut rec = self.recorder(enc);
            let target = rec.frame(&main, w, h);
            if !over.is_empty() {
                rec.draw(&target, wgpu::LoadOp::Load, &over);
            }
            target
        };
        let (n, span) = snap.blur;
        let tex = if n < 2 || span <= 0.0 {
            one(t, &mut enc)
        } else {
            // motion blur: the average of several moments, as the CPU makes it
            let sum = self.target(FINE, w, h);
            for i in 0..n {
                let ti = t - span * (n - 1 - i) as f64 / (n - 1) as f64;
                let tex = one(ti.max(0.0), &mut enc);
                let load = if i == 0 { wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT) } else { wgpu::LoadOp::Load };
                self.recorder(&mut enc).pass(&self.tools.sum, &sum, load, [1.0 / n as f32, 0.0, 0.0, 0.0], &tex, None);
            }
            self.recorder(&mut enc).tool(&self.tools.copy, TARGET, (w, h), [0.0; 4], &sum, None)
        };
        let tex = if yuv { self.recorder(&mut enc).tool(&self.tools.yuv, wgpu::TextureFormat::R8Unorm, (w, h / 2 * 3), [0.0; 4], &tex, None) } else { tex };
        let _p = crate::prof::scope("video: card and readback");
        self.read(enc, &tex, |y, row| out[y * row.len()..][..row.len()].copy_from_slice(row))
    }
}

/// Draws into textures; what is asked for twice is made once.
pub(super) struct Recorder<'a> {
    g: &'a Gpu,
    enc: &'a mut wgpu::CommandEncoder,
    plain: HashMap<usize, (Arc<Later>, wgpu::Texture)>,
    fine: HashMap<usize, (Arc<Later>, wgpu::Texture)>,
}

impl Recorder<'_> {
    /// A picture as cells take it: plain colours beside their opacity.
    pub(super) fn plain(&mut self, l: &Arc<Later>) -> wgpu::Texture {
        let key = Arc::as_ptr(l) as usize;
        if let Some(t) = self.plain.get(&key) {
            return t.1.clone();
        }
        let t = match &l.how {
            How::Cells(None, cells) => {
                let from = self.cells(cells, l.w, l.h);
                self.cut(&self.g.tools.plain, TARGET, l, &from)
            }
            _ => self.fine(l),
        };
        self.plain.insert(key, (l.clone(), t.clone()));
        t
    }

    /// A picture with colours weighted by their opacity (one that hides all is the same).
    fn fine(&mut self, l: &Arc<Later>) -> wgpu::Texture {
        let key = Arc::as_ptr(l) as usize;
        if let Some(t) = self.fine.get(&key) {
            return t.1.clone();
        }
        let t = match &l.how {
            How::Frame(f) => self.frame(f, l.w, l.h),
            How::Cells(Some(bg), cells) => {
                let t = self.g.target(TARGET, l.w, l.h);
                self.draw(&t, clear(*bg), cells);
                t
            }
            How::Cells(None, cells) => {
                let t = self.cells(cells, l.w, l.h);
                if l.cut.is_some() { self.cut(&self.g.tools.fine, FINE, l, &t) } else { t }
            }
        };
        self.fine.insert(key, (l.clone(), t.clone()));
        t
    }

    fn cut(&mut self, pipe: &wgpu::RenderPipeline, format: wgpu::TextureFormat, l: &Later, from: &wgpu::Texture) -> wgpu::Texture {
        let (p, by) = match &l.cut {
            None => ([0.0; 4], None),
            Some(Cut::Cover(c)) => ([1.0, 0.0, 0.0, 0.0], Some(self.g.uploaded(&self.g.covers, c, wgpu::TextureFormat::R8Unorm, (c.w as u32, c.h as u32), &c.v))),
            Some(Cut::Matte { by, luma, invert }) => ([2.0 + *luma as u8 as f32, *invert as u8 as f32, 0.0, 0.0], Some(self.fine(by).create_view(&Default::default()))),
        };
        self.tool(pipe, format, (l.w, l.h), p, from, by.as_ref())
    }

    /// Cells over nothing.
    fn cells(&mut self, cells: &[Prepared], w: u32, h: u32) -> wgpu::Texture {
        let mut t = self.g.target(FINE, w, h);
        let empty = wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT);
        let mut from = 0;
        let mut load = empty;
        // (the first one has nothing to mix with)
        for (i, p) in cells.iter().enumerate().filter(|(i, p)| *i > 0 && p.blend != BlendMode::Normal) {
            self.draw(&t, load, &cells[from..i]);
            load = wgpu::LoadOp::Load;
            from = i + 1;
            let alone = self.g.target(FINE, w, h);
            self.draw(&alone, empty, std::slice::from_ref(p));
            t = self.tool(&self.g.tools.merge, FINE, (w, h), [p.blend as u8 as f32, 0.0, 0.0, 0.0], &t, Some(&alone.create_view(&Default::default())));
        }
        self.draw(&t, load, &cells[from..]);
        t
    }

    /// A pass of tools.wgsl into a new texture.
    fn tool(&mut self, pipe: &wgpu::RenderPipeline, format: wgpu::TextureFormat, (w, h): (u32, u32), p: [f32; 4], a: &wgpu::Texture, b: Option<&wgpu::TextureView>) -> wgpu::Texture {
        let to = self.g.target(format, w, h);
        self.pass(pipe, &to, wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), p, a, b);
        to
    }

    fn pass(&mut self, pipe: &wgpu::RenderPipeline, to: &wgpu::Texture, load: wgpu::LoadOp<wgpu::Color>, p: [f32; 4], a: &wgpu::Texture, b: Option<&wgpu::TextureView>) {
        let ub = self.g.uniform(bytemuck::cast_slice(&p));
        let bg = self.g.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("post"),
            layout: &self.g.post_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ub.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&a.create_view(&Default::default())) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(b.unwrap_or(&self.g.dummy_mask)) },
            ],
        });
        let mut pass = begin(self.enc, to, load);
        pass.set_pipeline(pipe);
        // (for `Tools::sum`)
        pass.set_blend_constant(wgpu::Color { r: p[0] as f64, g: p[0] as f64, b: p[0] as f64, a: p[0] as f64 });
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..3, 0..1);
    }

    /// The distance field and the blurred shape of a cell's outline and shadow
    /// (`compose::build_mask`).
    fn mask(&mut self, m: &compose::Mask, u: &wgpu::Buffer, offset: u64, pic: &wgpu::TextureView, lut: &wgpu::TextureView) -> [wgpu::TextureView; 2] {
        let g = self.g;
        let size = (m.w as u32, m.h as u32);
        let base = g.target(NUMBER, size.0, size.1);
        let none = &g.dummy_mask;
        let bind = g.bind_cell(u, offset, pic, none, none, lut);
        let vp = g.viewport(size.0, size.1);
        {
            let mut pass = begin(self.enc, &base, wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT));
            pass.set_pipeline(&g.alpha_pipeline);
            pass.set_bind_group(0, &bind, &[]);
            pass.set_bind_group(1, &vp, &[]);
            pass.draw(0..3, 0..1);
        }
        let (mut dist, mut soft) = (none.clone(), none.clone());
        if let Some((_, thick, _, _)) = m.outline {
            let mut t = self.tool(&g.tools.dist, NUMBER, size, [0.0; 4], &base, None);
            // as far as the line reaches (further out only has to be far); each step twice, so
            // a way can go both straight and across
            let reach = (((thick + 0.5) / m.f).ceil() as u32 + 3).min(size.0.max(size.1));
            let mut step = reach.next_power_of_two();
            while step > 0 {
                for _ in 0..2 {
                    t = self.tool(&g.tools.dist, NUMBER, size, [1.0, step as f32, 0.0, 0.0], &t, None);
                }
                step /= 2;
            }
            dist = self.tool(&g.tools.dist, NUMBER, size, [2.0, m.f, 0.0, 0.0], &t, None).create_view(&Default::default());
        }
        if m.shadow.is_some() {
            let mut t = base;
            for i in 0..if m.blur > 0 { 6 } else { 0 } {
                t = self.tool(&g.tools.blur, NUMBER, size, [m.blur as f32, (i % 2) as f32, 0.0, 0.0], &t, None);
            }
            soft = t.create_view(&Default::default());
        }
        [dist, soft]
    }

    /// Draw `cells` over `target`.
    fn draw(&mut self, target: &wgpu::Texture, load: wgpu::LoadOp<wgpu::Color>, cells: &[Prepared]) {
        let g = self.g;
        let (w, h) = (target.width(), target.height());
        let fine = target.format() == FINE;
        let stride = (std::mem::size_of::<CellU>() as u64).div_ceil(g.align) * g.align;
        // nothing to draw on screen
        let seen = |p: &&Prepared| p.clip[2] > p.clip[0] && p.clip[3] > p.clip[1] && p.clip[0] < w as i32 && p.clip[1] < h as i32;
        let cells: Vec<&Prepared> = cells.iter().filter(seen).collect();
        let mut all = vec![0u8; stride as usize * cells.len().max(1)];
        for (p, to) in cells.iter().zip(all.chunks_exact_mut(stride as usize)) {
            let u = cell_u(p, h as f32, if fine { BlendMode::Normal } else { p.blend });
            to[..std::mem::size_of::<CellU>()].copy_from_slice(bytemuck::bytes_of(&u));
        }
        let ubuf = g.uniform(&all);
        let vp = g.viewport(w, h);
        let mut groups = Vec::with_capacity(cells.len());
        for (i, p) in cells.iter().enumerate() {
            let offset = i as u64 * stride;
            let pic = match &p.far {
                Some(Far::Later(l)) => self.plain(l).create_view(&Default::default()),
                Some(Far::Made(t)) => t.create_view(&Default::default()),
                None => g.uploaded(&g.textures, &p.img, TARGET, (p.img.w, p.img.h), &p.img.px),
            };
            let lut = p.lut.as_ref().map_or_else(|| g.dummy_lut.clone(), |l| {
                let new = || (l.clone(), lut_texture(&g.device, &g.queue, l.size as u32, &l.data));
                g.luts.lock().entry(Arc::as_ptr(l) as usize).or_insert_with(new).1.clone()
            });
            let [dist, soft] = match &p.mask {
                Some(m) => self.mask(m, &ubuf, offset, &pic, &lut),
                None => [g.dummy_mask.clone(), g.dummy_mask.clone()],
            };
            groups.push((g.bind_cell(&ubuf, offset, &pic, &dist, &soft, &lut), p.blend));
        }
        let mut pass = begin(self.enc, target, load);
        pass.set_bind_group(1, &vp, &[]);
        let mut mode = None;
        for (b, m) in &groups {
            if fine && mode.is_none() {
                pass.set_pipeline(&g.fine_pipeline);
            } else if !fine && mode != Some(*m) {
                pass.set_pipeline(&g.cell_pipelines[*m as usize]);
            }
            mode = Some(*m);
            pass.set_bind_group(0, b, &[]);
            pass.draw(0..4, 0..1);
        }
    }

    /// What a plan shows.
    fn frame(&mut self, r: &Ready, w: u32, h: u32) -> wgpu::Texture {
        let mut scene = |(bg, cells): &compose::Drawn| {
            let t = self.g.target(TARGET, w, h);
            self.draw(&t, clear(*bg), cells);
            t
        };
        match r {
            Ready::One(d, flash) => {
                let t = scene(d);
                if *flash > 0.0 { self.post(4.0, *flash, 0.0, &t, &t) } else { t }
            }
            Ready::Two(a, b, tr, e) => {
                let (a, b, e) = (scene(a), scene(b), *e);
                let (mode, shift) = match tr {
                    Transition::Crossfade => (0.0, 0.0),
                    Transition::Wipe => (1.0, (e * w as f32) as usize as f32),
                    Transition::PushLeft => (2.0, (e * w as f32) as usize as f32),
                    Transition::PushUp => (3.0, (e * h as f32) as usize as f32),
                    Transition::Zoom => (5.0, 0.0),
                    Transition::Iris => (6.0, 0.0),
                    Transition::Clock => (7.0, 0.0),
                    Transition::Blinds => (8.0, 0.0),
                    Transition::Dissolve => (9.0, 0.0),
                    Transition::Glitch => (10.0, 0.0),
                    _ => (11.0, 0.0),
                };
                self.post(mode, e, shift, &a, &b)
            }
        }
    }

    /// A post pass: `mode` as in post.wgsl.
    fn post(&mut self, mode: f32, amount: f32, shift: f32, prev: &wgpu::Texture, cur: &wgpu::Texture) -> wgpu::Texture {
        let view = cur.create_view(&Default::default());
        self.tool(&self.g.post_pipeline, TARGET, (cur.width(), cur.height()), [mode, amount, shift, 0.0], prev, Some(&view))
    }
}

impl Gpu {
    fn viewport(&self, w: u32, h: u32) -> wgpu::BindGroup {
        let vp = self.uniform(bytemuck::cast_slice(&[w as f32, h as f32, 0.0, 0.0]));
        self.device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("viewport"), layout: &self.vp_bgl, entries: &[wgpu::BindGroupEntry { binding: 0, resource: vp.as_entire_binding() }] })
    }

    fn bind_cell(&self, u: &wgpu::Buffer, offset: u64, pic: &wgpu::TextureView, dist: &wgpu::TextureView, soft: &wgpu::TextureView, lut: &wgpu::TextureView) -> wgpu::BindGroup {
        let size = std::num::NonZeroU64::new(std::mem::size_of::<CellU>() as u64);
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("cell"),
            layout: &self.cell_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: u, offset, size }) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(pic) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(dist) },
                wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(soft) },
                wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(lut) },
            ],
        })
    }
}

fn clear(bg: [u8; 3]) -> wgpu::LoadOp<wgpu::Color> {
    wgpu::LoadOp::Clear(wgpu::Color { r: bg[0] as f64 / 255.0, g: bg[1] as f64 / 255.0, b: bg[2] as f64 / 255.0, a: 1.0 })
}

fn begin<'a>(enc: &'a mut wgpu::CommandEncoder, to: &wgpu::Texture, load: wgpu::LoadOp<wgpu::Color>) -> wgpu::RenderPass<'a> {
    enc.begin_render_pass(&wgpu::RenderPassDescriptor {
        label: Some("video"),
        color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &to.create_view(&Default::default()), depth_slice: None, resolve_target: None, ops: wgpu::Operations { load, store: wgpu::StoreOp::Store } })],
        depth_stencil_attachment: None,
        timestamp_writes: None,
        occlusion_query_set: None,
        multiview_mask: None,
    })
}

/// Bytes a row of a texture takes, and with the room buffers need after it.
fn row_bytes(tex: &wgpu::Texture) -> (u32, u32) {
    let row = tex.width() * tex.format().block_copy_size(None).unwrap_or(4);
    (row, row.div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
}

fn read_size(tex: &wgpu::Texture) -> u64 {
    row_bytes(tex).1 as u64 * tex.height() as u64
}

fn read_buffer(device: &wgpu::Device, size: u64) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor { label: Some("readback"), size, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false })
}

/// Run `enc` and hand over the rows of a texture, copied through `buf`.
fn read_rows(device: &wgpu::Device, queue: &wgpu::Queue, mut enc: wgpu::CommandEncoder, tex: &wgpu::Texture, buf: &wgpu::Buffer, mut each: impl FnMut(usize, &[u8])) -> Result<()> {
    let (w, h) = (tex.width(), tex.height());
    let (rw, row) = row_bytes(tex);
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        wgpu::TexelCopyBufferInfo { buffer: buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) } },
        wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
    );
    let sub = queue.submit([enc.finish()]);
    let slice = buf.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(wgpu::MapMode::Read, move |r| {
        let _ = tx.send(r);
    });
    let timeout = std::time::Duration::from_secs(10);
    device.poll(wgpu::PollType::Wait { submission_index: Some(sub), timeout: Some(timeout) }).map_err(|e| anyhow!("GPU didn't finish: {e}"))?;
    rx.recv_timeout(timeout).map_err(|_| anyhow!("GPU readback timed out"))?.map_err(|e| anyhow!("GPU readback: {e}"))?;
    {
        let data = slice.get_mapped_range().map_err(|e| anyhow!("GPU readback: {e:?}"))?;
        data.chunks_exact(row as usize).enumerate().for_each(|(y, r)| each(y, &r[..rw as usize]));
    }
    buf.unmap();
    Ok(())
}

/// Run `enc` and copy a texture out of it.
pub(super) fn read_texture(device: &wgpu::Device, queue: &wgpu::Queue, enc: wgpu::CommandEncoder, tex: &wgpu::Texture) -> Result<Image> {
    let mut out = Image::new(tex.width(), tex.height());
    let rw = tex.width() as usize * 4;
    read_rows(device, queue, enc, tex, &read_buffer(device, read_size(tex)), |y, row| out.px[y * rw..(y + 1) * rw].copy_from_slice(row))?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::video::fx::{VideoFx, VideoFxType};
    use crate::video::media::Source;
    use crate::video::model::{Fit, Grid, NoteEnd, Scene, Slot, SubScene};
    use crate::video::snap::{assign_voices, CueSnap, Event, Layer};
    use std::path::{Path, PathBuf};

    fn ev(start: f64, end: f64, index: u32) -> Event {
        Event { start, end, index, steps: [0, 0], key: 60, vel: 100, source: 0, src_start: 0.0, rate: 1.0, src_lo: 0.0, src_hi: 1.0, flip: (false, false), own_flip: None, voice: 1, mods: None, fx: None, shade: Default::default() }
    }

    fn layer(track: u64, fx: Vec<VideoFx>) -> Layer {
        let mut events = vec![ev(0.0, 1.7, 0), ev(1.7, 10.0, 1)];
        let voices = assign_voices(&mut events);
        Layer { track, fit: Fit::Cover, end: NoteEnd::Hold, fx, sources: vec![PathBuf::from("pic")], events: Arc::new(events), voices: Arc::new(voices), hold_gap: 0.0 }
    }

    fn fx(kind: VideoFxType, set: &[(usize, f32)]) -> VideoFx {
        let mut f = VideoFx::new(kind);
        for (i, v) in set {
            f.params[*i] = *v;
        }
        f
    }

    /// A picture with detail: gradients and a checker, so sampling and filtering show.
    fn picture() -> Arc<Source> {
        let (w, h) = (64u32, 48u32);
        let mut img = Image::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 4) as usize;
                let check = ((x / 8 + y / 8) % 2) as u8 * 60;
                img.px[i..i + 4].copy_from_slice(&[(x * 4) as u8, (y * 5) as u8, 120u8.wrapping_add(check), 255]);
            }
        }
        Source::image(img, PathBuf::new())
    }

    fn snap(scenes: Vec<Scene>, layers: Vec<Layer>, cues: Vec<CueSnap>) -> VideoSnap {
        VideoSnap { width: 320, height: 180, fps: 30, scenes, cues, layers, end_secs: 10.0, spb: 0.5, tempo: Arc::new(crate::daw::tempo::Tempo::new(120.0, 4, &Default::default())), auto: None, blur: (0, 0.0), film: None, sound: None }
    }

    /// Every effect on some cell, a turned and cropped cell, a lens, a sub-scene over it all.
    fn busy() -> (Vec<Scene>, Vec<Layer>) {
        let layers = vec![
            layer(1, vec![fx(VideoFxType::Color, &[(0, 0.1), (1, 1.2), (2, 0.6), (3, 40.0)]), fx(VideoFxType::Outline, &[(0, 4.0)]), fx(VideoFxType::Shadow, &[(0, 6.0), (3, 0.8)])]),
            layer(2, vec![fx(VideoFxType::Tint, &[(0, 200.0), (1, 0.6)]), fx(VideoFxType::Scanlines, &[]), fx(VideoFxType::Pixelate, &[(0, 6.0)]), fx(VideoFxType::Mirror, &[])]),
            layer(3, vec![fx(VideoFxType::Grade, &[(0, 0.5), (4, 1.4), (6, 0.1)]), fx(VideoFxType::Posterize, &[(0, 5.0), (1, 0.8), (2, 2.0)]), fx(VideoFxType::Invert, &[(0, 0.3)]), fx(VideoFxType::Tv, &[(0, 0.5), (1, 0.3), (2, 2.0), (3, 0.8), (4, 0.2)])]),
            layer(4, vec![fx(VideoFxType::Swirl, &[(0, 1.0), (1, 1.0), (3, 0.25)]), fx(VideoFxType::Wave, &[(0, 1.0), (1, 0.2), (2, 2.0), (3, 0.5)]), fx(VideoFxType::ChromaKey, &[(0, 0.0), (1, 0.2)]), fx(VideoFxType::Opacity, &[(0, 0.8)])]),
        ];
        let mut slots = vec![Slot::new(1, 0, 0, 1, 1), Slot::new(2, 1, 0, 1, 1), Slot::new(3, 0, 1, 1, 1), Slot::new(4, 1, 1, 1, 1)];
        slots[1].roam.rotate = 17.0;
        slots[1].roam.crop = [0.1, 0.05, 0.2, 0.1];
        slots[2].lens.zoom = 1.6;
        slots[2].lens.x = 0.1;
        slots[2].lens.flip_v = true;
        let sub = SubScene { id: 9, name: "L".into(), grid: Grid { cols: 3, rows: 3, gap: 0.0, gap_each: true, sub: 1, slots: vec![Slot::new(2, 1, 1, 1, 1)] }, area: [0.0, 0.0, 1.0, 1.0], opacity: 0.7, visible: true, bg: None };
        let a = Scene { id: 1, name: "A".into(), grid: Grid { cols: 2, rows: 2, gap: 0.02, gap_each: true, sub: 1, slots }, bg: [20, 30, 40], layers: vec![sub] };
        let b = Scene { id: 2, name: "B".into(), grid: Grid { cols: 1, rows: 1, gap: 0.0, gap_each: true, sub: 1, slots: vec![Slot::new(1, 0, 0, 1, 1)] }, bg: [90, 10, 10], layers: vec![] };
        (vec![a, b], layers)
    }

    /// (mean absolute difference, share of channel values more than 8 apart)
    fn diff(a: &Image, b: &Image) -> (f64, f64) {
        assert_eq!((a.w, a.h), (b.w, b.h));
        let (mut sum, mut far) = (0u64, 0usize);
        let mut n = 0usize;
        for (pa, pb) in a.px.chunks_exact(4).zip(b.px.chunks_exact(4)) {
            for k in 0..3 {
                let d = (pa[k] as i32 - pb[k] as i32).unsigned_abs();
                sum += d as u64;
                far += (d > 8) as usize;
                n += 1;
            }
        }
        (sum as f64 / n as f64, far as f64 / n as f64)
    }

    fn both(s: &VideoSnap, t: f64) -> Option<(Image, Image)> {
        let g = get()?;
        let src = picture();
        let frames = move |_: &Path| Some(src.clone());
        let mut cpu = Image::new(s.width, s.height);
        compose::render(s, t, &mut cpu, &frames);
        let mut gpu = Image::new(s.width, s.height);
        g.render(s, t, &mut gpu, &frames).expect("GPU render");
        Some((cpu, gpu))
    }

    /// The GPU draws what the CPU draws: every effect, roam, lens, sub-scenes, and each
    /// transition between two scenes. Skipped without a GPU adapter.
    #[test]
    fn gpu_matches_cpu() {
        if get().is_none() {
            eprintln!("no GPU adapter: skipped");
            return;
        }
        eprintln!("GPU: {}", adapter_name().unwrap_or_default());
        let (scenes, layers) = busy();
        let s = snap(scenes.clone(), layers.clone(), vec![]);
        for t in [0.5, 1.0, 2.3] {
            let (cpu, gpu) = both(&s, t).unwrap();
            let (mean, far) = diff(&cpu, &gpu);
            eprintln!("t {t}: mean {mean:.3}, far {:.3}%", far * 100.0);
            assert!(mean < 1.5 && far < 0.01, "t {t}: mean {mean:.3}, far {:.2}%", far * 100.0);
            // something was drawn
            assert!(cpu.px.chunks_exact(4).filter(|p| p[0] != 20 || p[1] != 30).count() > 1000);
        }
        use crate::video::model::Ease;
        for (tr, ease) in Transition::ALL.iter().map(|t| (*t, Ease::Auto)).chain([(Transition::Wipe, Ease::Bounce), (Transition::Morph, Ease::Back), (Transition::Iris, Ease::Elastic), (Transition::Crossfade, Ease::Steps)]) {
            let cues = vec![CueSnap { start: 0.0, len: 0.0, scene: 0, transition: Transition::Cut, ease: Default::default() }, CueSnap { start: 1.0, len: 2.0, scene: 1, transition: tr, ease }];
            let s = snap(scenes.clone(), layers.clone(), cues);
            let (cpu, gpu) = both(&s, 1.7).unwrap();
            let (mean, far) = diff(&cpu, &gpu);
            eprintln!("{tr:?}: mean {mean:.3}, far {:.3}%", far * 100.0);
            assert!(mean < 1.5 && far < 0.01, "{tr:?}: mean {mean:.3}, far {:.2}%", far * 100.0);
        }
        // every blend mode, half see-through, over a busy scene
        for m in BlendMode::ALL {
            let (mut sc, mut ls) = (scenes.clone(), layers.clone());
            ls[1].fx.push(fx(VideoFxType::Blend, &[(0, m as u8 as f32)]));
            ls[1].fx.push(fx(VideoFxType::Opacity, &[(0, 0.6)]));
            sc[0].layers[0].grid.slots[0].lens.zoom = 1.2;
            let s = snap(sc, ls, vec![]);
            let (cpu, gpu) = both(&s, 1.0).unwrap();
            let (mean, far) = diff(&cpu, &gpu);
            eprintln!("{m:?}: mean {mean:.3}, far {:.3}%", far * 100.0);
            assert!(mean < 1.5 && far < 0.01, "{m:?}: mean {mean:.3}, far {:.2}%", far * 100.0);
        }
        // a film: a clip under the song's picture and a blended one over it, also while the
        // scene changes, and clips alone
        for (name, song, tr) in [("film", true, Transition::Cut), ("film, crossfade", true, Transition::Crossfade), ("film, morph", true, Transition::Morph), ("film, wipe", true, Transition::Wipe), ("film alone", false, Transition::Cut)] {
            use crate::video::film::{FilmClip, FilmItem, FilmSnap, Pic};
            use crate::video::motion::Motion;
            let item = |pic: Pic, opacity: f32, scale: f32, rotate: f32| {
                let c = FilmClip { opacity, scale, rotate, ..Default::default() };
                let fit = if let Pic::Own(l) = &pic { l.fit } else { Fit::Cover };
                FilmItem { clip: 0, start: 0.0, end: 10.0, pic, fit, flip: (false, false), roam: Default::default(), motion: Motion::of(&c, Default::default(), &mut |_| None), fade: (0.0, 0.0), track: 0, shown: true, fx: vec![], formulas: vec![], masks: vec![], matte: None, needs: vec![] }
            };
            let mut over = layers[1].clone();
            over.fx.push(fx(VideoFxType::Blend, &[(0, 2.0)]));
            let mut items = vec![item(Pic::Own(layers[0].clone()), 1.0, 1.0, 0.0)];
            if song {
                items.push(item(Pic::Song, 1.0, 1.0, 0.0));
            }
            items.push(item(Pic::Own(over), 0.7, 0.6, 20.0));
            // a note layer with an effect of its own
            items.push(FilmItem { fx: vec![fx(VideoFxType::Vignette, &[])], ..item(Pic::Notes { track: layers[1].track, voice: 0, delay: 0.5 }, 0.9, 0.4, -10.0) });
            let cues = vec![CueSnap { start: 0.0, len: 0.0, scene: 0, transition: Transition::Cut, ease: Default::default() }, CueSnap { start: 1.0, len: 2.0, scene: 1, transition: tr, ease: Ease::Auto }];
            let mut s = snap(scenes.clone(), layers.clone(), cues);
            let (plain, _) = both(&s, 1.7).unwrap();
            s.film = Some(Arc::new(FilmSnap { bg: [10, 20, 30], items }));
            let (cpu, gpu) = both(&s, 1.7).unwrap();
            let (mean, far) = diff(&cpu, &gpu);
            eprintln!("{name}: mean {mean:.3}, far {:.3}%", far * 100.0);
            assert!(mean < 1.5 && far < 0.01, "{name}: mean {mean:.3}, far {:.2}%", far * 100.0);
            assert!(diff(&plain, &cpu).0 > 2.0, "{name}: the film shows");
        }
        // what needs whole pictures: library effects, masks, a matte, an adjustment layer over
        // all of it, and a film inside the film
        for song in [true, false] {
            use crate::video::film::{FilmClip, FilmItem, FilmSnap, Matte, Pic};
            use crate::video::fxlib::LibId;
            use crate::video::mask::PathMask;
            use crate::video::motion::Motion;
            let lib = |id: &str| VideoFx::new(VideoFxType::Lib(LibId::find(id).unwrap()));
            let item = |track: u64, pic: Pic, scale: f32, rotate: f32| {
                let c = FilmClip { scale, rotate, ..Default::default() };
                FilmItem { clip: 0, start: 0.0, end: 10.0, pic, fit: Fit::Cover, flip: (false, false), roam: Default::default(), motion: Motion::of(&c, Default::default(), &mut |_| None), fade: (0.0, 0.0), track, shown: true, fx: vec![], formulas: vec![], masks: vec![], matte: None, needs: vec![] }
            };
            let bare = |i: usize| Pic::Own(crate::video::snap::Layer { fx: vec![], ..layers[i].clone() });
            let inner = FilmSnap { bg: [0; 3], items: vec![FilmItem { masks: vec![PathMask::ellipse(1.7)], ..item(9, bare(2), 0.8, 0.0) }] };
            let mut items = vec![item(1, bare(0), 1.0, 0.0)];
            if song {
                items.push(item(2, Pic::Song, 1.0, 0.0));
            }
            items.push(FilmItem { fx: vec![lib("ec.blur.gaussian"), fx(VideoFxType::Tint, &[(0, 30.0), (1, 0.5)]), fx(VideoFxType::Blend, &[(0, 2.0)])], ..item(3, bare(1), 0.6, 25.0) });
            let mut moved = item(8, bare(1), 0.4, 10.0);
            let f = |s: &str| crate::video::formula::Formula::new(s, &Default::default(), None).unwrap().bind(crate::video::formula::Span { len: 10.0, ..Default::default() }, 3, &mut |_: u64| None::<crate::video::motion::Onsets>).unwrap();
            moved.motion.formulas = vec![(crate::video::motion::Prop::X, f("value + sin(t) * 0.2 + wiggle(2, 0.1)")), (crate::video::motion::Prop::Rotate, f("value + b * 30"))];
            moved.fx = vec![fx(VideoFxType::Tint, &[(0, 30.0), (1, 0.5)])];
            moved.formulas = vec![(0, 0, f("value + t * 90"))];
            items.push(moved);
            items.push(FilmItem { shown: false, ..item(4, bare(3), 0.5, 0.0) });
            items.push(FilmItem { matte: Some(Matte { track: 4, luma: false, invert: false, show: false }), ..item(5, bare(2), 1.0, 0.0) });
            items.push(item(6, Pic::Comp(layers[0].clone(), Arc::new(inner), 0.0), 0.5, -15.0));
            items.push(FilmItem { fx: vec![lib("ec.blur.gaussian")], masks: vec![PathMask::rect()], ..item(7, Pic::Adjust(layers[0].clone()), 1.0, 0.0) });
            let mut s = snap(scenes.clone(), layers.clone(), vec![CueSnap { start: 0.0, len: 0.0, scene: 0, transition: Transition::Cut, ease: Default::default() }]);
            for l in s.layers.iter_mut() {
                l.fx.clear();
            }
            s.film = Some(Arc::new(FilmSnap { bg: [10, 20, 30], items }));
            let (cpu, gpu) = both(&s, 1.7).unwrap();
            let (mean, far) = diff(&cpu, &gpu);
            eprintln!("whole pictures, song {song}: mean {mean:.3}, far {:.3}%", far * 100.0);
            let seen: std::collections::HashSet<&[u8]> = cpu.px.chunks_exact(4).collect();
            assert!(seen.len() > 200, "only {} colours", seen.len());
            assert!(mean < 1.5 && far < 0.01, "whole pictures: mean {mean:.3}, far {:.2}%", far * 100.0);
        }
        // what the card makes by itself: masked clips between pixels, blended, turned, with
        // outlines and shadows (also of a clip inside the film's film), brightness as a matte
        for (k, scale) in [0.613f32, 0.47, 0.35].into_iter().enumerate() {
            use crate::video::film::{FilmClip, FilmItem, FilmSnap, Matte, Pic};
            use crate::video::mask::PathMask;
            use crate::video::motion::Motion;
            let item = |track: u64, pic: Pic, scale: f32, rotate: f32| {
                let c = FilmClip { scale, rotate, ..Default::default() };
                FilmItem { clip: 0, start: 0.0, end: 10.0, pic, fit: Fit::Cover, flip: (false, false), roam: Default::default(), motion: Motion::of(&c, Default::default(), &mut |_| None), fade: (0.0, 0.0), track, shown: true, fx: vec![], formulas: vec![], masks: vec![], matte: None, needs: vec![] }
            };
            let bare = |i: usize| Pic::Own(crate::video::snap::Layer { fx: vec![], ..layers[i].clone() });
            let edge = || vec![fx(VideoFxType::Outline, &[]), fx(VideoFxType::Shadow, &[])];
            let soft = |m: PathMask| PathMask { feather: 0.02, ..m };
            let screen = fx(VideoFxType::Blend, &[(0, BlendMode::Screen as u8 as f32)]);
            let inner = FilmSnap { bg: [0; 3], items: vec![FilmItem { masks: vec![PathMask::rect()], fx: edge(), ..item(9, bare(2), 0.8, 5.0) }, FilmItem { fx: vec![screen.clone()], ..item(10, bare(1), scale, 0.0) }] };
            let items = vec![
                item(1, bare(0), 1.0, 0.0),
                FilmItem { masks: vec![soft(PathMask::ellipse(1.7))], fx: edge(), ..item(2, bare(1), scale, 0.0) },
                FilmItem { masks: vec![soft(PathMask::rect())], fx: vec![screen], ..item(3, bare(2), scale, 20.0) },
                FilmItem { shown: false, ..item(4, bare(3), 0.7, 0.0) },
                FilmItem { matte: Some(Matte { track: 4, luma: true, invert: k == 1, show: false }), ..item(5, bare(2), 1.0, 0.0) },
                FilmItem { fx: edge(), ..item(6, Pic::Comp(layers[0].clone(), Arc::new(inner), 0.0), scale, -15.0) },
            ];
            let mut s = snap(scenes.clone(), layers.clone(), vec![CueSnap { start: 0.0, len: 0.0, scene: 0, transition: Transition::Cut, ease: Default::default() }]);
            s.film = Some(Arc::new(FilmSnap { bg: [10, 20, 30], items }));
            if k == 2 {
                s.blur = (4, 0.1);
            }
            let (cpu, gpu) = both(&s, 1.7).unwrap();
            let (mean, far) = diff(&cpu, &gpu);
            eprintln!("on the card {scale}: mean {mean:.3}, far {:.3}%", far * 100.0);
            assert!(mean < 1.0 && far < 0.01, "on the card {scale}: mean {mean:.3}, far {:.2}%", far * 100.0);
        }
        // the look effects, on a cell each, turned and zoomed too
        let look: [&[VideoFx]; 4] = [
            &[fx(VideoFxType::Blur, &[(0, 8.0)]), fx(VideoFxType::Vignette, &[]), fx(VideoFxType::Mask, &[(0, 1.0), (3, 1.4), (5, 0.3)])],
            &[fx(VideoFxType::Glow, &[(1, 1.5), (2, 0.4)]), fx(VideoFxType::RgbSplit, &[(0, 9.0), (1, 30.0)])],
            &[fx(VideoFxType::Sharpen, &[(0, 2.0)]), fx(VideoFxType::Grain, &[(0, 0.5)])],
            &[fx(VideoFxType::Kaleidoscope, &[(0, 5.0), (1, 20.0)]), fx(VideoFxType::Mask, &[(0, 2.0), (1, 0.2), (5, 0.5), (6, 1.0)])],
        ];
        let mut ls = layers.clone();
        for (l, f) in ls.iter_mut().zip(look) {
            l.fx = f.to_vec();
        }
        let s = snap(scenes.clone(), ls, vec![]);
        for t in [1.0, 2.2] {
            let (cpu, gpu) = both(&s, t).unwrap();
            let (mean, far) = diff(&cpu, &gpu);
            eprintln!("look {t}: mean {mean:.3}, far {:.3}%", far * 100.0);
            assert!(mean < 1.5 && far < 0.01, "look: mean {mean:.3}, far {:.2}%", far * 100.0);
        }
        // the warps, blurs, looks and patterns, a round of four cells at a time
        let more: [[&[VideoFx]; 4]; 5] = [
            [
                &[fx(VideoFxType::Bulge, &[(0, 0.8), (2, 0.4)])],
                &[fx(VideoFxType::Ripple, &[(0, 0.05)]), fx(VideoFxType::MotionBlur, &[(0, 20.0), (1, 30.0)])],
                &[fx(VideoFxType::Polar, &[])],
                &[fx(VideoFxType::Tile, &[(0, 3.0), (1, 2.0)]), fx(VideoFxType::ZoomBlur, &[(0, 0.5), (1, 0.3)])],
            ],
            [
                &[fx(VideoFxType::Polar, &[(0, 1.0), (2, 40.0)])],
                &[fx(VideoFxType::Edges, &[(0, 0.0), (2, 3.0)])],
                &[fx(VideoFxType::Edges, &[(0, 2.0), (4, 1.0)]), fx(VideoFxType::GradientMap, &[(5, 0.7)])],
                &[fx(VideoFxType::Glitch, &[(0, 0.8)])],
            ],
            [
                &[fx(VideoFxType::Pattern, &[])],
                &[fx(VideoFxType::Pattern, &[(0, 4.0), (7, 1.0)])],
                &[fx(VideoFxType::Pattern, &[(0, 5.0), (7, 3.0), (6, 0.6)]), fx(VideoFxType::Halftone, &[(3, 1.0)])],
                &[fx(VideoFxType::Pattern, &[(0, 6.0), (7, 2.0)]), fx(VideoFxType::Halftone, &[(0, 6.0)])],
            ],
            // the Rhythm looks (start steps so the stepped ones show)
            [
                &[fx(VideoFxType::Rhythm, &[(0, 2.0), (4, 2.0)]), fx(VideoFxType::Rhythm, &[(0, 11.0), (4, 1.0)])],
                &[fx(VideoFxType::Rhythm, &[(0, 4.0), (4, 1.0)]), fx(VideoFxType::Rhythm, &[(0, 14.0), (4, 1.0)])],
                &[fx(VideoFxType::Rhythm, &[(0, 9.0), (4, 3.0)]), fx(VideoFxType::Rhythm, &[(0, 10.0), (4, 1.0)])],
                &[fx(VideoFxType::Rhythm, &[(0, 13.0), (4, 2.0)]), fx(VideoFxType::Rhythm, &[(0, 15.0), (4, 1.0)])],
            ],
            [
                &[fx(VideoFxType::Rhythm, &[(0, 20.0), (3, 0.8)])],
                &[fx(VideoFxType::Rhythm, &[(0, 22.0), (4, 1.0)]), fx(VideoFxType::Rhythm, &[(0, 16.0), (4, 1.0)])],
                &[fx(VideoFxType::Rhythm, &[(0, 23.0), (3, 0.7)]), fx(VideoFxType::Rhythm, &[(0, 24.0)])],
                &[fx(VideoFxType::Rhythm, &[(0, 25.0)]), fx(VideoFxType::Rhythm, &[(0, 26.0)])],
            ],
        ];
        for (round, look) in more.into_iter().enumerate() {
            let mut ls = layers.clone();
            for (l, f) in ls.iter_mut().zip(look) {
                l.fx = f.to_vec();
            }
            let s = snap(scenes.clone(), ls, vec![]);
            for t in [1.0, 2.2] {
                let (cpu, gpu) = both(&s, t).unwrap();
                let (mean, far) = diff(&cpu, &gpu);
                eprintln!("more {round} {t}: mean {mean:.3}, far {:.3}%", far * 100.0);
                assert!(mean < 1.5 && far < 0.01, "more {round} at {t}: mean {mean:.3}, far {:.2}%", far * 100.0);
            }
        }
        // a LUT (a warm look that isn't symmetric, so the axes must be right)
        let cube = crate::video::TempFile::new("karvus_lut_gpu", "cube").unwrap();
        let mut text = "LUT_3D_SIZE 17\n".to_string();
        for b in 0..17 {
            for g in 0..17 {
                for r in 0..17 {
                    let (r, g, b) = (r as f32 / 16.0, g as f32 / 16.0, b as f32 / 16.0);
                    text += &format!("{} {} {}\n", (r * 1.1 + 0.05).min(1.0), g * g, (b * 0.7 + r * 0.2).min(1.0));
                }
            }
        }
        std::fs::write(&cube.0, text).unwrap();
        let mut ls = layers.clone();
        let mut l = fx(VideoFxType::Lut, &[(0, 0.8)]);
        l.file = Some(cube.0.clone());
        ls[0].fx.push(l.clone());
        ls[2].fx.insert(0, l);
        let s = snap(scenes.clone(), ls, vec![]);
        let (cpu, gpu) = both(&s, 1.0).unwrap();
        let (mean, far) = diff(&cpu, &gpu);
        eprintln!("LUT: mean {mean:.3}, far {:.3}%", far * 100.0);
        assert!(mean < 1.5 && far < 0.01, "LUT: mean {mean:.3}, far {:.2}%", far * 100.0);
        // a text cell over the scene (its picture's alpha)
        {
            use crate::video::text::{render, text_source, TextSpec};
            let spec = TextSpec { text: "Karvus\nvideo".into(), size: 0.3, ..Default::default() };
            let path = text_source(&spec);
            let txt = Source::image(render(&spec, 180), path.clone());
            let pic = picture();
            let frames = move |p: &Path| if crate::video::text::is_text(p) { Some(txt.clone()) } else { Some(pic.clone()) };
            let mut ls = layers.clone();
            ls[1].sources = vec![path];
            let s = snap(scenes.clone(), ls, vec![]);
            let mut cpu = Image::new(s.width, s.height);
            compose::render(&s, 1.0, &mut cpu, &frames);
            let mut gpu = Image::new(s.width, s.height);
            get().unwrap().render(&s, 1.0, &mut gpu, &frames).unwrap();
            let (mean, far) = diff(&cpu, &gpu);
            eprintln!("text: mean {mean:.3}, far {:.3}%", far * 100.0);
            assert!(mean < 1.5 && far < 0.01, "text: mean {mean:.3}, far {:.2}%", far * 100.0);
        }
        // motion blur averages the same moments
        let mut s = snap(scenes, layers, vec![]);
        s.blur = (4, 0.05);
        let (cpu, gpu) = both(&s, 1.69).unwrap();
        let (mean, far) = diff(&cpu, &gpu);
        assert!(mean < 1.5 && far < 0.01, "blur: mean {mean:.3}, far {:.2}%", far * 100.0);
    }

    /// Uploaded pictures stay while there is room and somebody has them, the last drawn first.
    #[test]
    fn uploads_stay_in_their_room() {
        let Some(g) = get() else { return };
        let of: Vec<Arc<u8>> = (0..10).map(Arc::new).collect();
        let fill = || {
            let view = g.dummy_mask.clone();
            Mutex::new(of.iter().enumerate().map(|(i, a)| (i, Uploaded { of: Arc::downgrade(a), view: view.clone(), used: i as u64, bytes: 100 })).collect::<HashMap<_, _>>())
        };
        let left = |k: &Kept<u8>| {
            let mut v: Vec<usize> = k.lock().keys().copied().collect();
            v.sort_unstable();
            v
        };
        let k = fill();
        forget(&k, 8, 0);
        assert_eq!(left(&k), [8, 9]);
        let k = fill();
        forget(&k, 8, 450);
        assert_eq!(left(&k), [6, 7, 8, 9]);
        forget(&k, 8, 100);
        assert_eq!(left(&k), [8, 9], "what is being drawn stays anyway");
        let k = fill();
        drop(of);
        forget(&k, 8, 5000);
        assert_eq!(left(&k), [8, 9], "nobody has the others");
    }

    /// Frames for a video file: the card's are the processor's, also where a colour plane ends in
    /// the middle of a row.
    #[test]
    fn yuv_matches_cpu() {
        let Some(g) = get() else { return };
        let (scenes, layers) = busy();
        let mut s = snap(scenes, layers, vec![]);
        let src = picture();
        let frames = move |_: &Path| Some(src.clone());
        for size in [(320, 180), (322, 182), (64, 2)] {
            (s.width, s.height) = size;
            assert!(g.takes_yuv(size));
            let mut img = Image::new(size.0, size.1);
            g.render(&s, 1.0, &mut img, &frames).unwrap();
            let (mut want, mut got) = (Vec::new(), Vec::new());
            crate::video::yuv::from_rgba(&img, &mut want);
            g.render_yuv(&s, 1.0, size, &mut got, &frames).unwrap();
            assert_eq!(want.len(), got.len());
            let worst = want.iter().zip(&got).map(|(a, b)| a.abs_diff(*b)).max().unwrap();
            assert!(worst <= 1, "{size:?}: {worst} levels apart");
        }
        assert!(!g.takes_yuv((321, 180)));
    }

    /// Frame times at 1080p, CPU against GPU (`cargo test --release gpu_speed -- --ignored --nocapture`).
    #[test]
    #[ignore]
    fn gpu_speed() {
        let Some(g) = get() else { return };
        let (scenes, layers) = busy();
        let mut s = snap(scenes, layers, vec![]);
        (s.width, s.height) = (1920, 1080);
        let src = picture();
        let frames = move |_: &Path| Some(src.clone());
        let mut img = Image::new(1920, 1080);
        let n = 30;
        let t0 = std::time::Instant::now();
        for i in 0..n {
            compose::render(&s, 1.0 + i as f64 / 30.0, &mut img, &frames);
        }
        let cpu = t0.elapsed().as_secs_f64() * 1000.0 / n as f64;
        g.render(&s, 1.0, &mut img, &frames).unwrap();
        let t0 = std::time::Instant::now();
        for i in 0..n {
            g.render(&s, 1.0 + i as f64 / 30.0, &mut img, &frames).unwrap();
        }
        let gpu = t0.elapsed().as_secs_f64() * 1000.0 / n as f64;
        eprintln!("1080p busy scene: CPU {cpu:.1} ms, GPU {gpu:.1} ms per frame ({:.1}x)", cpu / gpu);
    }
}
