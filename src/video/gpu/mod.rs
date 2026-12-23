//! GPU compositor (wgpu): draws the same frames as the CPU compositor in `compose.rs`, from
//! the same plan (`compose::plan`) and the same prepared cells (`compose::prepare_list`), with
//! the per-pixel work (`shade`, outline, shadow, transitions) in WGSL (`cell.wgsl`,
//! `post.wgsl`). The CPU compositor stays the reference and the fallback: `video::render`
//! picks this one when Settings allow it and a GPU adapter works.

use super::compose::{self, Frames, Op, Plan, Prepared};
use super::fx::BlendMode;
use super::media::Image;
use super::model::Transition;
use super::snap::VideoSnap;
use anyhow::{anyhow, Result};
use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

const TARGET: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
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

fn cell_u(p: &Prepared, out_h: f32) -> CellU {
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
    u.cell2[2] = p.blend as u8 as f32;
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

/// A picture uploaded to the GPU, kept while its image is in use.
struct Uploaded {
    _img: Arc<Image>,
    view: wgpu::TextureView,
    used: u64,
}

pub struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    /// One per `BlendMode`, in its order.
    cell_pipelines: Vec<wgpu::RenderPipeline>,
    post_pipeline: wgpu::RenderPipeline,
    cell_bgl: wgpu::BindGroupLayout,
    vp_bgl: wgpu::BindGroupLayout,
    post_bgl: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// 1 × 1 R32Float, for cells without an outline or shadow mask.
    dummy_mask: wgpu::TextureView,
    /// 1 × 1 × 1, for cells without a LUT.
    dummy_lut: wgpu::TextureView,
    /// LUTs uploaded as 3D textures, by table.
    luts: HashMap<usize, (Arc<crate::video::lut::Lut>, wgpu::TextureView)>,
    textures: HashMap<usize, Uploaded>,
    /// Render calls so far (texture cache ageing).
    frame: u64,
    align: u64,
    /// Adapter name and backend, for Settings.
    pub name: String,
}

static GPU: OnceLock<Option<Mutex<Gpu>>> = OnceLock::new();

/// The GPU compositor, made on first use (None: no usable adapter).
pub fn get() -> Option<&'static Mutex<Gpu>> {
    GPU.get_or_init(|| match Gpu::new() {
        Ok(g) => Some(Mutex::new(g)),
        Err(e) => {
            eprintln!("karvus: no GPU video compositor ({e:#}); using the CPU");
            None
        }
    })
    .as_ref()
}

/// The adapter in use, if the GPU compositor has started (or could).
pub fn adapter_name() -> Option<String> {
    get().map(|g| g.lock().name.clone())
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
        device.on_uncaptured_error(Arc::new(|e| eprintln!("karvus: GPU error: {e}")));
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
        Ok(Self { dummy_mask: dummy.create_view(&Default::default()), dummy_lut, luts: HashMap::new(), device, queue, cell_pipelines, post_pipeline, cell_bgl, vp_bgl, post_bgl, sampler, textures: HashMap::new(), frame: 0, align, name })
    }

    fn target(&self, w: u32, h: u32) -> wgpu::Texture {
        self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("frame"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: TARGET,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    }

    fn picture(&mut self, img: &Arc<Image>) -> wgpu::TextureView {
        let key = Arc::as_ptr(img) as usize;
        if let Some(u) = self.textures.get_mut(&key) {
            u.used = self.frame;
            return u.view.clone();
        }
        let (w, h) = (img.w.max(1), img.h.max(1));
        let t = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("picture"),
            size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &t, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            &img.px,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) },
            wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
        );
        let view = t.create_view(&Default::default());
        self.textures.insert(key, Uploaded { _img: img.clone(), view: view.clone(), used: self.frame });
        view
    }

    fn mask_tex(&self, v: &[f32], w: usize, h: usize) -> wgpu::TextureView {
        if v.len() != w * h || v.is_empty() {
            return self.dummy_mask.clone();
        }
        let t = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mask"),
            size: wgpu::Extent3d { width: w as u32, height: h as u32, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R32Float,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo { texture: &t, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
            bytemuck::cast_slice(v),
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w as u32 * 4), rows_per_image: Some(h as u32) },
            wgpu::Extent3d { width: w as u32, height: h as u32, depth_or_array_layers: 1 },
        );
        t.create_view(&Default::default())
    }

    /// Draw `cells` over `target`, cleared first to `bg` (None: over what is there).
    fn draw(&mut self, enc: &mut wgpu::CommandEncoder, target: &wgpu::Texture, bg: Option<[u8; 3]>, cells: &[Prepared]) {
        let (w, h) = (target.width(), target.height());
        let stride = (std::mem::size_of::<CellU>() as u64).div_ceil(self.align) * self.align;
        let ubuf = self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("cells"), size: (stride * cells.len().max(1) as u64).max(stride), usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let vp = self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("viewport"), size: 16, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        self.queue.write_buffer(&vp, 0, bytemuck::cast_slice(&[w as f32, h as f32, 0.0, 0.0]));
        let vp_bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor { label: Some("viewport"), layout: &self.vp_bgl, entries: &[wgpu::BindGroupEntry { binding: 0, resource: vp.as_entire_binding() }] });
        let mut groups = Vec::with_capacity(cells.len());
        for (i, p) in cells.iter().enumerate() {
            // nothing to draw on screen
            if p.clip[2] <= p.clip[0] || p.clip[3] <= p.clip[1] || p.clip[0] >= w as i32 || p.clip[1] >= h as i32 {
                continue;
            }
            let u = cell_u(p, h as f32);
            self.queue.write_buffer(&ubuf, i as u64 * stride, bytemuck::bytes_of(&u));
            let pic = self.picture(&p.img);
            let (dist, soft) = match &p.mask {
                Some(m) => (self.mask_tex(&m.dist, m.w, m.h), self.mask_tex(&m.soft, m.w, m.h)),
                None => (self.dummy_mask.clone(), self.dummy_mask.clone()),
            };
            let lut = match &p.lut {
                Some(l) => {
                    let key = Arc::as_ptr(l) as usize;
                    if !self.luts.contains_key(&key) {
                        let v = lut_texture(&self.device, &self.queue, l.size as u32, &l.data);
                        self.luts.insert(key, (l.clone(), v));
                    }
                    self.luts[&key].1.clone()
                }
                None => self.dummy_lut.clone(),
            };
            let size = std::num::NonZeroU64::new(std::mem::size_of::<CellU>() as u64);
            groups.push((self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("cell"),
                layout: &self.cell_bgl,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &ubuf, offset: i as u64 * stride, size }) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&pic) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&self.sampler) },
                    wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::TextureView(&dist) },
                    wgpu::BindGroupEntry { binding: 4, resource: wgpu::BindingResource::TextureView(&soft) },
                    wgpu::BindGroupEntry { binding: 5, resource: wgpu::BindingResource::TextureView(&lut) },
                ],
            }), p.blend));
        }
        let view = target.create_view(&Default::default());
        let load = match bg {
            Some(bg) => wgpu::LoadOp::Clear(wgpu::Color { r: bg[0] as f64 / 255.0, g: bg[1] as f64 / 255.0, b: bg[2] as f64 / 255.0, a: 1.0 }),
            None => wgpu::LoadOp::Load,
        };
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("cells"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &view, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load, store: wgpu::StoreOp::Store } })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(1, &vp_bg, &[]);
        let mut mode = None;
        for (g, m) in &groups {
            if mode != Some(*m) {
                pass.set_pipeline(&self.cell_pipelines[*m as usize]);
                mode = Some(*m);
            }
            pass.set_bind_group(0, g, &[]);
            pass.draw(0..4, 0..1);
        }
    }

    fn scene(&mut self, enc: &mut wgpu::CommandEncoder, snap: &VideoSnap, sc: usize, t: f64, w: u32, h: u32, k: f32, frames: Frames) -> wgpu::Texture {
        let (bg, list) = compose::scene_list(snap, sc, t, w as f32, h as f32, k, frames);
        let cells = compose::prepare_list(&list, t, k, frames);
        let target = self.target(w, h);
        self.draw(enc, &target, Some(bg), &cells);
        target
    }

    /// A post pass: `mode` as in post.wgsl.
    fn post(&self, enc: &mut wgpu::CommandEncoder, mode: f32, amount: f32, shift: f32, prev: &wgpu::Texture, cur: &wgpu::Texture) -> wgpu::Texture {
        let out = self.target(cur.width(), cur.height());
        let ub = self.device.create_buffer(&wgpu::BufferDescriptor { label: Some("post"), size: 16, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        self.queue.write_buffer(&ub, 0, bytemuck::cast_slice(&[mode, amount, shift, 0.0]));
        let (pv, cv) = (prev.create_view(&Default::default()), cur.create_view(&Default::default()));
        let bg = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("post"),
            layout: &self.post_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: ub.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&pv) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&cv) },
            ],
        });
        let view = out.create_view(&Default::default());
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("post"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &view, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store } })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_pipeline(&self.post_pipeline);
        pass.set_bind_group(0, &bg, &[]);
        pass.draw(0..3, 0..1);
        drop(pass);
        out
    }

    /// One moment (no motion blur), into a texture.
    fn render_at(&mut self, enc: &mut wgpu::CommandEncoder, snap: &VideoSnap, t: f64, w: u32, h: u32, frames: Frames) -> wgpu::Texture {
        let snap = &*snap.at(t);
        let k = h as f32 / snap.height.max(1) as f32;
        let target = self.draw_plan(enc, snap, t, w, h, k, frames);
        let over = compose::over_scene(snap, t, w as f32, h as f32, k, frames);
        if !over.is_empty() {
            let cells = compose::prepare_list(&over, t, k, frames);
            self.draw(enc, &target, None, &cells);
        }
        target
    }

    fn draw_plan(&mut self, enc: &mut wgpu::CommandEncoder, snap: &VideoSnap, t: f64, w: u32, h: u32, k: f32, frames: Frames) -> wgpu::Texture {
        match compose::plan(snap, t, w as f32, h as f32, k, frames) {
            Plan::Scene(sc) => self.scene(enc, snap, sc, t, w, h, k, frames),
            Plan::Flash(sc, a) => {
                let s = self.scene(enc, snap, sc, t, w, h, k, frames);
                self.post(enc, 4.0, a, 0.0, &s, &s)
            }
            Plan::Cells(bg, list) => {
                let cells = compose::prepare_list(&list, t, k, frames);
                let target = self.target(w, h);
                self.draw(enc, &target, Some(bg), &cells);
                target
            }
            Plan::Two(prev, cur, tr, e) => {
                let a = self.scene(enc, snap, prev, t, w, h, k, frames);
                let b = self.scene(enc, snap, cur, t, w, h, k, frames);
                let e = e as f32;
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
                self.post(enc, mode, e, shift, &a, &b)
            }
        }
    }

    fn read(&self, enc: wgpu::CommandEncoder, tex: &wgpu::Texture, out: &mut Image) -> Result<()> {
        read_into(&self.device, &self.queue, enc, tex, out)
    }

    /// `compose::render` on the GPU: the frame at song time `t` into `out` (its size).
    pub fn render(&mut self, snap: &VideoSnap, t: f64, out: &mut Image, frames: Frames) -> Result<()> {
        self.frame += 1;
        let scope = self.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let r = self.render_inner(snap, t, out, frames);
        let err = pollster::block_on(scope.pop());
        // pictures not drawn for a while are dropped
        let keep = self.frame.saturating_sub(4);
        self.textures.retain(|_, u| u.used >= keep);
        // tables the loader dropped (their file changed)
        self.luts.retain(|_, (l, _)| Arc::strong_count(l) > 1);
        if let Some(e) = err {
            return Err(anyhow!("GPU: {e}"));
        }
        r
    }

    fn render_inner(&mut self, snap: &VideoSnap, t: f64, out: &mut Image, frames: Frames) -> Result<()> {
        let (w, h) = (out.w.max(1), out.h.max(1));
        let (n, span) = snap.blur;
        if n < 2 || span <= 0.0 {
            let mut enc = self.device.create_command_encoder(&Default::default());
            let tex = self.render_at(&mut enc, snap, t, w, h, frames);
            return self.read(enc, &tex, out);
        }
        // motion blur: the moments are averaged as the CPU does
        let mut acc = vec![0u32; out.px.len()];
        let mut tmp = Image::new(w, h);
        for i in 0..n {
            let ti = t - span * (n - 1 - i) as f64 / (n - 1) as f64;
            let mut enc = self.device.create_command_encoder(&Default::default());
            let tex = self.render_at(&mut enc, snap, ti.max(0.0), w, h, frames);
            self.read(enc, &tex, &mut tmp)?;
            for (a, p) in acc.iter_mut().zip(&tmp.px) {
                *a += *p as u32;
            }
        }
        for (o, a) in out.px.iter_mut().zip(&acc) {
            *o = ((*a + n / 2) / n) as u8;
        }
        Ok(())
    }
}

/// Run `enc` and copy a frame texture into `out`.
fn read_into(device: &wgpu::Device, queue: &wgpu::Queue, enc: wgpu::CommandEncoder, tex: &wgpu::Texture, out: &mut Image) -> Result<()> {
    let mut enc = enc;
    let (w, h) = (tex.width(), tex.height());
    let row = (w * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT) * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let buf = device.create_buffer(&wgpu::BufferDescriptor { label: Some("readback"), size: row as u64 * h as u64, usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ, mapped_at_creation: false });
    enc.copy_texture_to_buffer(
        wgpu::TexelCopyTextureInfo { texture: tex, mip_level: 0, origin: wgpu::Origin3d::ZERO, aspect: wgpu::TextureAspect::All },
        wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) } },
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
        let rw = (w * 4) as usize;
        if out.w != w || out.h != h {
            *out = Image::new(w, h);
        }
        for y in 0..h as usize {
            out.px[y * rw..(y + 1) * rw].copy_from_slice(&data[y * row as usize..y * row as usize + rw]);
        }
    }
    buf.unmap();
    Ok(())
}

/// Run `enc` and copy a texture out of it.
pub(super) fn read_texture(device: &wgpu::Device, queue: &wgpu::Queue, enc: wgpu::CommandEncoder, tex: &wgpu::Texture) -> Result<Image> {
    let mut out = Image::new(tex.width(), tex.height());
    read_into(device, queue, enc, tex, &mut out)?;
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
        Event { start, end, index, steps: [0, 0], key: 60, vel: 100, source: 0, src_start: 0.0, rate: 1.0, src_lo: 0.0, src_hi: 1.0, flip: (false, false), voice: 1, mods: None, fx: None }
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
        let sub = SubScene { id: 9, name: "L".into(), grid: Grid { cols: 3, rows: 3, gap: 0.0, slots: vec![Slot::new(2, 1, 1, 1, 1)] }, area: [0.0, 0.0, 1.0, 1.0], opacity: 0.7, visible: true, bg: None };
        let a = Scene { id: 1, name: "A".into(), grid: Grid { cols: 2, rows: 2, gap: 0.02, slots }, bg: [20, 30, 40], layers: vec![sub] };
        let b = Scene { id: 2, name: "B".into(), grid: Grid { cols: 1, rows: 1, gap: 0.0, slots: vec![Slot::new(1, 0, 0, 1, 1)] }, bg: [90, 10, 10], layers: vec![] };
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
        g.lock().render(s, t, &mut gpu, &frames).expect("GPU render");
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
            get().unwrap().lock().render(&s, 1.0, &mut gpu, &frames).unwrap();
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
        g.lock().render(&s, 1.0, &mut img, &frames).unwrap();
        let t0 = std::time::Instant::now();
        for i in 0..n {
            g.lock().render(&s, 1.0 + i as f64 / 30.0, &mut img, &frames).unwrap();
        }
        let gpu = t0.elapsed().as_secs_f64() * 1000.0 / n as f64;
        eprintln!("1080p busy scene: CPU {cpu:.1} ms, GPU {gpu:.1} ms per frame ({:.1}x)", cpu / gpu);
    }
}
