// SPDX-License-Identifier: AGPL-3.0-or-later
// Scene transitions on the GPU, as `render_at` in compose.rs does them on the CPU:
// `prev` is the outgoing scene, `cur` the incoming one.

struct Post {
    // mode (0 crossfade, 1 wipe, 2 push left, 3 push up, 4 flash, 5 zoom, 6 iris, 7 clock,
    // 8 blinds, 9 dissolve, 10 glitch, 11 diagonal), amount, shift (pixels), _
    p: vec4<f32>,
}

@group(0) @binding(0) var<uniform> post: Post;
@group(0) @binding(1) var prev: texture_2d<f32>;
@group(0) @binding(2) var cur: texture_2d<f32>;

struct VOut {
    @builtin(position) pos: vec4<f32>,
}

@vertex
fn vs(@builtin(vertex_index) i: u32) -> VOut {
    // one triangle over the whole target
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: VOut;
    o.pos = vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
    return o;
}

// compose::noise: hash noise in -1..1
fn noise(a: u32, b: u32) -> f32 {
    var x = (a * 0x9E3779B9u) ^ (b * 0x85EBCA6Bu);
    x = x ^ (x >> 15u);
    x = x * 0x2C1B3C6Du;
    x = x ^ (x >> 12u);
    return f32(x & 0xFFFFu) / 32767.5 - 1.0;
}

// compose::pick: (new scene?, source x, source y) for the per-pixel transitions
fn pick(mode: i32, e: f32, x: i32, y: i32, w: i32, h: i32) -> vec3<i32> {
    let fx = f32(x) + 0.5;
    let fy = f32(y) + 0.5;
    let cx = f32(w) * 0.5;
    let cy = f32(h) * 0.5;
    let dx = fx - cx;
    let dy = fy - cy;
    if (mode == 5) {
        if (abs(dx) < cx * e && abs(dy) < cy * e) {
            let s = max(e, 1e-4);
            return vec3<i32>(1, clamp(i32(cx + dx / s), 0, w - 1), clamp(i32(cy + dy / s), 0, h - 1));
        }
        return vec3<i32>(0, x, y);
    }
    var cur = false;
    var sx = x;
    if (mode == 6) {
        cur = sqrt(dx * dx + dy * dy) < e * 0.5 * sqrt(f32(w * w + h * h));
    } else if (mode == 7) {
        var a = atan2(dx, -dy);
        if (a < 0.0) {
            a += 6.2831855;
        }
        cur = a / 6.2831855 < e;
    } else if (mode == 8) {
        let slat = max(f32(w) / 10.0, 1.0);
        cur = (fx - floor(fx / slat) * slat) / slat < e;
    } else if (mode == 9) {
        cur = (noise(u32(x), u32(y)) + 1.0) * 0.5 < e;
    } else if (mode == 10) {
        let step = u32(floor(e * 24.0));
        let band = u32(y / 10);
        let amp = sin(3.1415927 * e) * 0.12 * f32(w);
        let off = noise(band, step) * amp;
        sx = clamp(i32(fx + off), 0, w - 1);
        cur = e >= 0.5 + noise(band, step + 97u) * 0.15;
    } else {
        cur = (fx / f32(w) + fy / f32(h)) * 0.5 < e;
    }
    return vec3<i32>(select(0, 1, cur), sx, y);
}

@fragment
fn fs(in: VOut) -> @location(0) vec4<f32> {
    let size = vec2<i32>(textureDimensions(cur));
    let x = i32(floor(in.pos.x));
    let y = i32(floor(in.pos.y));
    let mode = i32(post.p.x);
    let e = post.p.y;
    let sh = i32(post.p.z);
    if (mode == 0) {
        let a = textureLoad(prev, vec2<i32>(x, y), 0);
        let b = textureLoad(cur, vec2<i32>(x, y), 0);
        return a + (b - a) * e;
    }
    if (mode == 1) {
        if (x >= sh) {
            return textureLoad(prev, vec2<i32>(x, y), 0);
        }
        return textureLoad(cur, vec2<i32>(x, y), 0);
    }
    if (mode == 2) {
        if (x < size.x - sh) {
            return textureLoad(prev, vec2<i32>(x + sh, y), 0);
        }
        return textureLoad(cur, vec2<i32>(x - (size.x - sh), y), 0);
    }
    if (mode == 3) {
        if (y < size.y - sh) {
            return textureLoad(prev, vec2<i32>(x, y + sh), 0);
        }
        return textureLoad(cur, vec2<i32>(x, y - (size.y - sh)), 0);
    }
    if (mode >= 5) {
        let p = pick(mode, e, x, y, size.x, size.y);
        if (p.x == 1) {
            return textureLoad(cur, p.yz, 0);
        }
        return textureLoad(prev, p.yz, 0);
    }
    // flash: towards white
    let c = textureLoad(cur, vec2<i32>(x, y), 0);
    return vec4<f32>(c.rgb + (vec3<f32>(1.0) - c.rgb) * e, 1.0);
}
