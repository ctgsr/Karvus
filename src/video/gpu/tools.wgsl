// SPDX-License-Identifier: AGPL-3.0-or-later
// Small passes over whole pictures: what `build_mask`, `to_plain` and `blend_into` in
// compose.rs do on the CPU.

struct Tool {
    // see each entry point
    p: vec4<f32>,
}

@group(0) @binding(0) var<uniform> tool: Tool;
@group(0) @binding(1) var a: texture_2d<f32>;
@group(0) @binding(2) var b: texture_2d<f32>;

@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
}

// The distance field: p = (0) a cell's alpha to 0 inside and far outside; (1, step) a step
// nearer in all eight directions; (2, size) mask pixels to screen pixels.
@fragment
fn dist(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(pos.xy);
    let v = textureLoad(a, at, 0).r;
    let mode = i32(tool.p.x);
    if (mode == 0) {
        return vec4<f32>(select(1e6, 0.0, v > 0.5), 0.0, 0.0, 1.0);
    }
    if (mode == 2) {
        return vec4<f32>(v * tool.p.y, 0.0, 0.0, 1.0);
    }
    let size = vec2<i32>(textureDimensions(a));
    let s = i32(tool.p.y);
    var d = v;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let q = at + vec2<i32>(x, y) * s;
            if ((x == 0 && y == 0) || any(q < vec2<i32>(0)) || any(q >= size)) {
                continue;
            }
            d = min(d, textureLoad(a, q, 0).r + f32(s) * select(1.0, 1.41421356, x != 0 && y != 0));
        }
    }
    return vec4<f32>(d, 0.0, 0.0, 1.0);
}

// A box blur `p.x` to each side, across (p.y = 0) or down (1).
@fragment
fn blur(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(pos.xy);
    let size = vec2<i32>(textureDimensions(a));
    let r = i32(tool.p.x);
    let down = tool.p.y > 0.5;
    let c = select(at.x, at.y, down);
    let lo = max(c - r, 0);
    let hi = min(c + r, select(size.x, size.y, down) - 1);
    var sum = 0.0;
    for (var i = lo; i <= hi; i++) {
        sum += textureLoad(a, select(vec2<i32>(i, at.y), vec2<i32>(at.x, i), down), 0).r;
    }
    return vec4<f32>(sum / f32(hi - lo + 1), 0.0, 0.0, 1.0);
}

// What is left of a pixel of `a` by what cuts it: p.x = 0 nothing, 1 the cover in `b`,
// 2 how opaque `b` is, 3 how bright; p.y: turned round.
fn cut(at: vec2<i32>) -> vec4<f32> {
    let v = textureLoad(a, at, 0);
    let how = i32(tool.p.x);
    if (how == 0) {
        return v;
    }
    let m = textureLoad(b, at, 0);
    var k = m.r;
    if (how == 2) {
        k = m.a;
    } else if (how == 3) {
        k = 0.2126 * m.r + 0.7152 * m.g + 0.0722 * m.b;
    }
    if (how > 1) {
        k = clamp(k, 0.0, 1.0);
        if (tool.p.y > 0.5) {
            k = 1.0 - k;
        }
    }
    return v * k;
}

@fragment
fn fine(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return cut(vec2<i32>(pos.xy));
}

// Plain colours beside their opacity; the colour of the edge goes on into what is see-through.
@fragment
fn plain(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(pos.xy);
    let v = cut(at);
    if (v.a > 0.0) {
        let k = min(v.a, 1.0);
        return vec4<f32>(v.rgb / k, k);
    }
    var near = array<vec2<i32>, 8>(vec2<i32>(-1, 0), vec2<i32>(1, 0), vec2<i32>(0, -1), vec2<i32>(0, 1), vec2<i32>(-1, -1), vec2<i32>(1, 1), vec2<i32>(-1, 1), vec2<i32>(1, -1));
    let size = vec2<i32>(textureDimensions(a));
    for (var i = 0; i < 8; i++) {
        let q = at + near[i];
        if (any(q < vec2<i32>(0)) || any(q >= size)) {
            continue;
        }
        let n = cut(q);
        if (n.a > 0.0) {
            return vec4<f32>(n.rgb / n.a, 0.0);
        }
    }
    return vec4<f32>(0.0);
}

// BlendMode::apply
fn mixed(mode: i32, d: vec3<f32>, c: vec3<f32>, k: f32) -> vec3<f32> {
    switch mode {
        case 1: { return d + c; }
        case 2: { return d + c * (1.0 - d); }
        case 3: { return d * (1.0 - k + c); }
        case 4: { return d - c; }
        case 5: { return max(d, c); }
        case 6: { return min(d, c + 1.0 - k); }
        default: { return d * (1.0 - k) + c; }
    }
}

// The cell in `b` over the see-through picture in `a` by blend mode p.x.
@fragment
fn merge(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(pos.xy);
    let d = textureLoad(a, at, 0);
    let o = textureLoad(b, at, 0);
    if (o.a <= 0.0) {
        return d;
    }
    if (d.a <= 0.0) {
        return o;
    }
    let c = d.a * clamp(mixed(i32(tool.p.x), d.rgb / d.a, o.rgb, o.a), vec3<f32>(0.0), vec3<f32>(1.0)) + (1.0 - d.a) * o.rgb;
    return vec4<f32>(c, o.a + d.a * (1.0 - o.a));
}

@fragment
fn copy(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    return textureLoad(a, vec2<i32>(pos.xy), 0);
}

// A picture as video files keep it (`yuv::from_rgba`): the brightness of every pixel, below it the
// two colour planes at half the size, each going on where the last row ended.
@fragment
fn yuv(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let at = vec2<i32>(pos.xy);
    let size = vec2<i32>(textureDimensions(a));
    if (at.y < size.y) {
        let c = textureLoad(a, at, 0).rgb;
        return vec4<f32>((16.0 + dot(c, vec3<f32>(65.481, 128.553, 24.966))) / 255.0, 0.0, 0.0, 1.0);
    }
    let half = size / 2;
    let i = (at.y - size.y) * size.x + at.x;
    let n = half.x * half.y;
    let q = vec2<i32>((i % n) % half.x, (i % n) / half.x) * 2;
    let c = (textureLoad(a, q, 0).rgb + textureLoad(a, q + vec2<i32>(1, 0), 0).rgb + textureLoad(a, q + vec2<i32>(0, 1), 0).rgb + textureLoad(a, q + vec2<i32>(1, 1), 0).rgb) / 4.0;
    let to = select(vec3<f32>(112.0, -93.786, -18.214), vec3<f32>(-37.797, -74.203, 112.0), i < n);
    return vec4<f32>((128.0 + dot(c, to)) / 255.0, 0.0, 0.0, 1.0);
}
