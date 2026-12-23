// SPDX-License-Identifier: AGPL-3.0-or-later
// One cell of a scene: the GPU version of `shade` and `raster` in compose.rs (keep the two
// in step: the CPU compositor is the reference the tests compare with). Each cell is a
// quad over its clip rectangle; the fragment shader works out the drop shadow, the outline
// and the picture at that pixel and composites them (premultiplied, blended One /
// OneMinusSrcAlpha), as the CPU blends them one after the other.

struct Op {
    a: vec4<f32>,
    b: vec4<f32>,
    c: vec4<f32>,
    d: vec4<f32>,
}

struct Cell {
    // x0, y0, x1, y1 of the quad (pixels)
    clip: vec4<f32>,
    // the cell's own rectangle: the picture stays inside it
    inner: vec4<f32>,
    // centre x, y, cos, sin of the picture's turn
    xf: vec4<f32>,
    // 1 / scale x, 1 / scale y, pixelate size, alpha
    sc: vec4<f32>,
    // source region drawn: x, y, w, h (source pixels)
    src: vec4<f32>,
    // source image width, height, flip h, flip v
    img: vec4<f32>,
    // mirror mode (-1: none), turned cell (0 / 1), number of ops, output height
    misc: vec4<f32>,
    // turned cell: centre x, y, cos, sin
    cell: vec4<f32>,
    // turned cell: half width, half height
    cell2: vec4<f32>,
    // TV: noise, jitter, bleed, vignette (tv2.w < 0: no TV)
    tv: vec4<f32>,
    // TV: roll, frame, half width, half height
    tv2: vec4<f32>,
    // swirl: angle, radius (0: none), centre x, y
    swirl: vec4<f32>,
    // wave: amp, freq, phase, smear (wave2.x = 0: none)
    wave: vec4<f32>,
    wave2: vec4<f32>,
    // mask: x0, y0, pixels per mask pixel, has mask
    mask: vec4<f32>,
    // mask width, height, has outline, has shadow
    mask2: vec4<f32>,
    // outline colour, opacity
    outline: vec4<f32>,
    // outline thickness, softness
    outline2: vec4<f32>,
    // shadow colour, opacity
    shadow: vec4<f32>,
    // shadow offset x, y
    shadow2: vec4<f32>,
    // compose::Look: blur, sharpen, split x, split y
    look1: vec4<f32>,
    // glow radius, amount, threshold; grain
    look2: vec4<f32>,
    // vignette amount, size, softness; frame
    look3: vec4<f32>,
    // kaleidoscope slices (0: off), turn; half width, half height
    look4: vec4<f32>,
    // mask: shape + 1 (0: none), centre x, y, invert
    look5: vec4<f32>,
    // mask: half width, half height, feather; the picture's alpha is used (text)
    look6: vec4<f32>,
    // bulge: exponent change (0: off), radius, centre x, y
    look7: vec4<f32>,
    // ripple: amplitude (0: off), radians per px, phase, centre x
    look8: vec4<f32>,
    // ripple centre y; polar: mode (0 off, 1 wrap, 2 unwrap), amount, turn
    look9: vec4<f32>,
    // tile: across (0: off), down, mirror
    look10: vec4<f32>,
    // glitch: amount (0: off), band height, frame, colour shift
    look11: vec4<f32>,
    // zoom blur: amount (0: off), centre x, y (fractions of the picture)
    look12: vec4<f32>,
    // motion blur x, y; edges: look + 1 (0: off), amount
    look13: vec4<f32>,
    // edges: thickness, colour
    look14: vec4<f32>,
    ops: array<Op, 12>,
}

@group(0) @binding(0) var<uniform> c: Cell;
@group(0) @binding(1) var pic: texture_2d<f32>;
@group(0) @binding(2) var lin: sampler;
@group(0) @binding(3) var dist_tex: texture_2d<f32>;
@group(0) @binding(4) var soft_tex: texture_2d<f32>;
@group(0) @binding(5) var lut_tex: texture_3d<f32>;

struct Viewport {
    size: vec4<f32>,
}
@group(1) @binding(0) var<uniform> vp: Viewport;

struct VOut {
    @builtin(position) pos: vec4<f32>,
}

@vertex
fn vs(@builtin(vertex_index) i: u32) -> VOut {
    let corner = vec2<f32>(f32(i & 1u), f32((i >> 1u) & 1u));
    let p = mix(c.clip.xy, c.clip.zw, corner);
    let ndc = vec2<f32>(p.x / vp.size.x * 2.0 - 1.0, 1.0 - p.y / vp.size.y * 2.0);
    var o: VOut;
    o.pos = vec4<f32>(ndc, 0.0, 1.0);
    return o;
}

fn sstep(e0: f32, e1: f32, x: f32) -> f32 {
    if (e1 <= e0) {
        return select(1.0, 0.0, x < e0);
    }
    let t = clamp((x - e0) / (e1 - e0), 0.0, 1.0);
    return t * t * (3.0 - 2.0 * t);
}

// compose::noise: hash noise in -1..1
fn noise(a: u32, b: u32) -> f32 {
    var x = (a * 0x9E3779B9u) ^ (b * 0x85EBCA6Bu);
    x = x ^ (x >> 15u);
    x = x * 0x2C1B3C6Du;
    x = x ^ (x >> 12u);
    return f32(x & 0xFFFFu) / 32767.5 - 1.0;
}

fn cbcr(c: vec3<f32>) -> vec2<f32> {
    return vec2<f32>(-0.1687 * c.r - 0.3313 * c.g + 0.5 * c.b, 0.5 * c.r - 0.4187 * c.g - 0.0813 * c.b);
}

// Bilinear, like compose::sample (texel centres at +0.5, clamped at the edges).
fn sample_px(u: f32, v: f32) -> vec3<f32> {
    let uv = vec2<f32>(u, v) / c.img.xy;
    return textureSampleLevel(pic, lin, uv, 0.0).rgb;
}

// compose::gauss: 5 × 5 Gaussian around (u, v), r output pixels wide
fn gauss(u: f32, v: f32, r: f32) -> vec3<f32> {
    let w = array<f32, 5>(1.0, 4.0, 6.0, 4.0, 1.0);
    let sw = c.src.z;
    let sh = c.src.w;
    let rx = r * abs(c.sc.x) * 0.5;
    let ry = r * abs(c.sc.y) * 0.5;
    var acc = vec3<f32>(0.0);
    for (var j = 0; j < 5; j++) {
        for (var i = 0; i < 5; i++) {
            let ww = w[i] * w[j] / 256.0;
            acc += sample_px(clamp(u + (f32(i) - 2.0) * rx, 0.0, sw - 0.01) + c.src.x, clamp(v + (f32(j) - 2.0) * ry, 0.0, sh - 0.01) + c.src.y) * ww;
        }
    }
    return acc;
}

// Lut::apply: trilinear through the table (red fastest = x, green = y, blue = z)
fn lut_apply(col: vec3<f32>) -> vec3<f32> {
    let size = i32(textureDimensions(lut_tex).x);
    if (size < 2) {
        return col;
    }
    let f = clamp(col, vec3<f32>(0.0), vec3<f32>(1.0)) * f32(size - 1);
    let i0 = min(vec3<i32>(floor(f)), vec3<i32>(size - 2));
    let t = f - vec3<f32>(i0);
    var o = vec3<f32>(0.0);
    for (var k = 0; k < 8; k++) {
        let d = vec3<i32>(k & 1, (k >> 1u) & 1, (k >> 2u) & 1);
        let w = select(1.0 - t.x, t.x, d.x == 1) * select(1.0 - t.y, t.y, d.y == 1) * select(1.0 - t.z, t.z, d.z == 1);
        o += textureLoad(lut_tex, i0 + d, 0).rgb * w;
    }
    return o;
}

// compose::mask_cover
fn mask_cover(vx: f32, vy: f32) -> f32 {
    let nx = (vx / c.look4.z - c.look5.y) / max(c.look6.x, 1e-4);
    let ny = (vy / c.look4.w - c.look5.z) / max(c.look6.y, 1e-4);
    let shape = i32(c.look5.x);
    var d = abs(nx) + abs(ny);
    if (shape == 1) {
        d = max(abs(nx), abs(ny));
    } else if (shape == 2) {
        d = sqrt(nx * nx + ny * ny);
    }
    let m = 1.0 - sstep(1.0 - c.look6.z, 1.0, d);
    return select(m, 1.0 - m, c.look5.w > 0.5);
}

// Mask::at: bilinear over the coarse mask, `outside` beyond it.
fn mask_at(which: u32, x: f32, y: f32, outside: f32) -> f32 {
    let fx = (x - c.mask.x) / c.mask.z - 0.5;
    let fy = (y - c.mask.y) / c.mask.z - 0.5;
    let w = c.mask2.x;
    let h = c.mask2.y;
    if (fx < -1.0 || fy < -1.0 || fx > w || fy > h) {
        return outside;
    }
    let x0 = floor(fx);
    let y0 = floor(fy);
    let ax = fx - x0;
    let ay = fy - y0;
    var g: array<f32, 4>;
    for (var k = 0; k < 4; k++) {
        let xx = x0 + f32(k & 1);
        let yy = y0 + f32(k >> 1u);
        if (xx < 0.0 || yy < 0.0 || xx >= w || yy >= h) {
            g[k] = outside;
        } else if (which == 0u) {
            g[k] = textureLoad(dist_tex, vec2<i32>(i32(xx), i32(yy)), 0).r;
        } else {
            g[k] = textureLoad(soft_tex, vec2<i32>(i32(xx), i32(yy)), 0).r;
        }
    }
    let top = g[0] + (g[1] - g[0]) * ax;
    let bot = g[2] + (g[3] - g[2]) * ax;
    return top + (bot - top) * ay;
}

fn sample_cl(u: f32, v: f32) -> vec3<f32> {
    return sample_px(clamp(u, 0.0, c.src.z - 0.01) + c.src.x, clamp(v, 0.0, c.src.w - 0.01) + c.src.y);
}

fn luma(x: vec3<f32>) -> f32 {
    return 0.2126 * x.r + 0.7152 * x.g + 0.0722 * x.b;
}

fn tile_fold(x: f32, n: f32, size: f32) -> f32 {
    let t = x / size * n;
    let i = floor(t);
    var f = t - i;
    let ii = i32(i);
    if (c.look10.z > 0.5 && ((ii % 2) + 2) % 2 == 1) {
        f = 1.0 - f;
    }
    return min(f * size, size - 0.01);
}

// compose::pattern
fn pattern(kind: i32, px: f32, py: f32, ph: f32) -> f32 {
    let r = sqrt(px * px + py * py);
    if (kind == 0) {
        let v = sin(px * 3.0 + ph) + sin(py * 3.7 - ph * 1.3) + sin((px + py) * 2.3 + ph * 0.7) + sin(r * 4.0 - ph * 1.6);
        return 0.5 + 0.5 * sin(v * 3.14159265 * 0.5);
    } else if (kind == 1) {
        return 0.5 + 0.5 * sin(r * 8.0 - ph * 2.0);
    } else if (kind == 2) {
        return 0.5 + 0.5 * sin((px + py * 0.3) * 8.0 - ph * 2.0);
    } else if (kind == 3) {
        let i = floor(px * 4.0 + ph) + floor(py * 4.0);
        if (i - floor(i / 2.0) * 2.0 < 0.5) {
            return 0.0;
        }
        return 1.0;
    } else if (kind == 4) {
        let a = atan2(py, px);
        return 0.5 + 0.5 * sin(a * 6.0 + ph) * sin(4.0 / max(r, 0.05) - ph * 2.0);
    } else if (kind == 5) {
        let a = atan2(py, px);
        return 0.5 + 0.5 * sin(a * 3.0 + r * 10.0 - ph * 2.0);
    }
    return clamp(0.5 - py * 0.5 + 0.15 * sin(ph + px * 1.5), 0.0, 1.0);
}

// compose::shade: colour (rgb) and alpha (a; 0 = nothing) at pixel (x, y).
fn shade(x: i32, y: i32, fx: f32, fy: f32) -> vec4<f32> {
    let none = vec4<f32>(0.0);
    let turned = c.misc.y > 0.5;
    if (!turned && (f32(x) < c.inner.x || f32(y) < c.inner.y || f32(x) >= c.inner.z || f32(y) >= c.inner.w)) {
        return none;
    }
    let sw = c.src.z;
    let sh = c.src.w;
    if (turned) {
        let dx = fx - c.cell.x;
        let dy = fy - c.cell.y;
        if (abs(c.cell.z * dx + c.cell.w * dy) > c.cell2.x || abs(-c.cell.w * dx + c.cell.z * dy) > c.cell2.y) {
            return none;
        }
    }
    var lx = fx - c.xf.x;
    var ly = fy - c.xf.y;
    let vx = lx;
    let vy = ly;
    let has_tv = c.tv2.w >= 0.0;
    let frame = u32(c.tv2.y);
    if (has_tv && c.tv.y > 0.0) {
        let line = u32(y) / 2u;
        var tear = 1.0;
        if (noise(frame, line / 24u) > 0.85) {
            tear = 4.0;
        }
        lx += c.tv.y * tear * noise(frame * 7919u, line);
    }
    var gshift = 0.0;
    if (c.look11.x > 0.0) {
        let band = u32(floor(f32(y) / c.look11.y));
        let gf = u32(c.look11.z);
        if (noise(gf, band) > 1.0 - 1.6 * c.look11.x) {
            let n = noise(gf * 7u + 3u, band);
            lx += n * c.look11.x * c.look4.z * 0.5;
            gshift = select(c.look11.w, -c.look11.w, n < 0.0);
        }
    }
    if (c.swirl.y > 0.0) {
        let dx = lx - c.swirl.z;
        let dy = ly - c.swirl.w;
        let r = sqrt(dx * dx + dy * dy);
        if (r < c.swirl.y) {
            let f = 1.0 - r / c.swirl.y;
            let ang = c.swirl.x * f * f * (3.0 - 2.0 * f);
            let s = sin(ang);
            let co = cos(ang);
            lx = c.swirl.z + co * dx - s * dy;
            ly = c.swirl.w + s * dx + co * dy;
        }
    }
    if (c.look7.y > 0.0) {
        let dx = lx - c.look7.z;
        let dy = ly - c.look7.w;
        let r = sqrt(dx * dx + dy * dy);
        if (r < c.look7.y && r > 1e-4) {
            let f = pow(r / c.look7.y, 1.0 + c.look7.x) * c.look7.y / r;
            lx = c.look7.z + dx * f;
            ly = c.look7.w + dy * f;
        }
    }
    if (c.look8.x > 0.0) {
        let dx = lx - c.look8.w;
        let dy = ly - c.look9.x;
        let r = max(sqrt(dx * dx + dy * dy), 1e-4);
        let o = c.look8.x * sin(r * c.look8.y - c.look8.z);
        lx += dx / r * o;
        ly += dy / r * o;
    }
    if (c.look9.y > 0.0) {
        let hw = c.look4.z;
        let hh = c.look4.w;
        var nx: f32;
        var ny: f32;
        if (c.look9.y < 1.5) {
            let rr = sqrt(hw * hw + hh * hh);
            let a0 = atan2(ly, lx) - c.look9.w;
            let a = (a0 - floor(a0 / 6.2831855) * 6.2831855) / 6.2831855;
            let r = sqrt(lx * lx + ly * ly) / rr;
            nx = (a - 0.5) * 2.0 * hw;
            ny = (1.0 - r) * 2.0 * hh - hh;
        } else {
            let rr = min(hw, hh);
            let a = (lx / hw + 1.0) * 0.5 * 6.2831855 + c.look9.w;
            let r = (ly / hh + 1.0) * 0.5 * rr;
            nx = r * cos(a);
            ny = r * sin(a);
        }
        lx += (nx - lx) * c.look9.z;
        ly += (ny - ly) * c.look9.z;
    }
    if (c.look4.x > 0.0) {
        let seg = 6.2831855 / c.look4.x;
        let turn = c.look4.y;
        let r = sqrt(lx * lx + ly * ly);
        let a0 = atan2(ly, lx) - turn;
        var a = a0 - floor(a0 / seg) * seg;
        if (a > seg * 0.5) {
            a = seg - a;
        }
        lx = r * cos(a + turn);
        ly = r * sin(a + turn);
    }
    let pix = c.sc.z;
    if (pix > 1.0) {
        lx = (floor(lx / pix) + 0.5) * pix;
        ly = (floor(ly / pix) + 0.5) * pix;
    }
    let rx = c.xf.z * lx + c.xf.w * ly;
    let ry = -c.xf.w * lx + c.xf.z * ly;
    var u = rx * c.sc.x + sw * 0.5;
    var v = ry * c.sc.y + sh * 0.5;
    var smear = 0.0;
    if (c.wave2.x > 0.5) {
        u += sin(6.2831855 * (v / max(sh, 1.0)) * c.wave.y + c.wave.z) * c.wave.x;
        smear = c.wave.w * 0.25 * sw;
    }
    if (c.look10.x > 0.0) {
        u = tile_fold(u, c.look10.x, sw);
        v = tile_fold(v, c.look10.y, sh);
    }
    if (c.img.z > 0.5) {
        u = sw - u;
    }
    if (c.img.w > 0.5) {
        v = sh - v;
    }
    let m = i32(c.misc.x);
    if (m >= 0) {
        if ((m == 0 || m == 4) && u > sw * 0.5) {
            u = sw - u;
        }
        if (m == 1 && u < sw * 0.5) {
            u = sw - u;
        }
        if ((m == 2 || m == 4) && v > sh * 0.5) {
            v = sh - v;
        }
        if (m == 3 && v < sh * 0.5) {
            v = sh - v;
        }
    }
    if (u < 0.0 || v < 0.0 || u >= sw || v >= sh) {
        return none;
    }
    var col: vec3<f32>;
    if (has_tv) {
        var vv = v;
        if (c.tv2.x > 0.0) {
            vv = (v + c.tv2.x * sh) - floor((v + c.tv2.x * sh) / sh) * sh;
        }
        col = sample_px(u + c.src.x, vv + c.src.y);
        if (c.tv.z > 0.0) {
            let b = c.tv.z * c.sc.x;
            col.r = sample_px(clamp(u + b, 0.0, sw - 0.01) + c.src.x, vv + c.src.y).r;
            col.b = sample_px(clamp(u - b, 0.0, sw - 0.01) + c.src.x, vv + c.src.y).b;
        }
        if (c.tv.x > 0.0) {
            let n = noise(frame * 31u + u32(x), u32(y)) * 0.35 * c.tv.x;
            col += vec3<f32>(n);
        }
        if (c.tv.w > 0.0) {
            let d = (vx / c.tv2.z) * (vx / c.tv2.z) + (vy / c.tv2.w) * (vy / c.tv2.w);
            col *= max(1.0 - c.tv.w * d * 0.6, 0.0);
        }
    } else if (smear != 0.0) {
        var acc = vec3<f32>(0.0);
        for (var k = 0; k < 5; k++) {
            let kk = f32(k) * 0.5 - 1.0;
            acc += sample_px(clamp(u + smear * kk, 0.0, sw - 0.01) + c.src.x, v + c.src.y) * 0.2;
        }
        col = acc;
    } else {
        col = sample_px(u + c.src.x, v + c.src.y);
    }
    if (c.look12.x > 0.0) {
        let cu = c.look12.y * sw;
        let cv = c.look12.z * sh;
        var acc = vec3<f32>(0.0);
        for (var i = 0; i < 12; i++) {
            let f = f32(i) / 11.0 * c.look12.x * 0.5;
            acc += sample_cl(u + (cu - u) * f, v + (cv - v) * f) / 12.0;
        }
        col = acc;
    }
    if (c.look13.x != 0.0 || c.look13.y != 0.0) {
        let dx = c.look13.x * c.sc.x;
        let dy = c.look13.y * c.sc.y;
        var acc = vec3<f32>(0.0);
        for (var i = 0; i < 12; i++) {
            let f = f32(i) / 11.0 - 0.5;
            acc += sample_cl(u + dx * f, v + dy * f) / 12.0;
        }
        col = acc;
    }
    if (gshift != 0.0) {
        let d = gshift * c.sc.x;
        col.r = sample_cl(u + d, v).r;
        col.b = sample_cl(u - d, v).b;
    }
    if (c.look1.x > 0.0) {
        col = gauss(u, v, c.look1.x);
    }
    if (c.look1.z != 0.0 || c.look1.w != 0.0) {
        let dx = c.look1.z * c.sc.x;
        let dy = c.look1.w * c.sc.y;
        col.r = sample_px(clamp(u + dx, 0.0, sw - 0.01) + c.src.x, clamp(v + dy, 0.0, sh - 0.01) + c.src.y).r;
        col.b = sample_px(clamp(u - dx, 0.0, sw - 0.01) + c.src.x, clamp(v - dy, 0.0, sh - 0.01) + c.src.y).b;
    }
    if (c.look1.y > 0.0) {
        let b = gauss(u, v, 1.5);
        col += c.look1.y * (col - b);
    }
    if (c.look2.y > 0.0) {
        let b = gauss(u, v, c.look2.x);
        col += max(b - vec3<f32>(c.look2.z), vec3<f32>(0.0)) / (1.0 - c.look2.z) * c.look2.y;
    }
    if (c.look13.z > 0.0) {
        let tx = c.look14.x * c.sc.x;
        let ty = c.look14.x * c.sc.y;
        let tl = luma(sample_cl(u - tx, v - ty));
        let tc = luma(sample_cl(u, v - ty));
        let tr = luma(sample_cl(u + tx, v - ty));
        let ml = luma(sample_cl(u - tx, v));
        let mr = luma(sample_cl(u + tx, v));
        let bl = luma(sample_cl(u - tx, v + ty));
        let bc = luma(sample_cl(u, v + ty));
        let br = luma(sample_cl(u + tx, v + ty));
        let gx = (tr + 2.0 * mr + br) - (tl + 2.0 * ml + bl);
        let gy = (bl + 2.0 * bc + br) - (tl + 2.0 * tc + tr);
        let e = sqrt(gx * gx + gy * gy) * 0.25;
        let amt = c.look13.w;
        let mode = i32(c.look13.z);
        if (mode == 1) {
            col *= 1.0 - min(amt * sstep(0.08, 0.25, e), 1.0);
        } else if (mode == 2) {
            col = c.look14.yzw * clamp(e * amt * 3.0, 0.0, 1.0);
        } else {
            let g = clamp(e * 3.0, 0.0, 1.0) * amt * 1.5;
            col = col * (1.0 - min(amt * 0.7, 1.0)) + c.look14.yzw * g;
        }
    }
    if (c.look3.x > 0.0) {
        let d = sqrt((vx / c.look4.z) * (vx / c.look4.z) + (vy / c.look4.w) * (vy / c.look4.w));
        col *= 1.0 - c.look3.x * sstep(c.look3.y * (1.0 - c.look3.z), c.look3.y + c.look3.z * 0.5, d);
    }
    if (c.look2.w > 0.0) {
        let f = u32(c.look3.w);
        col += vec3<f32>(noise(f * 131u + u32(x), u32(y) ^ (f * 17u)) * 0.3 * c.look2.w);
    }
    var a = c.sc.w;
    if (c.look6.w > 0.5) {
        a *= textureSampleLevel(pic, lin, vec2<f32>(u + c.src.x, v + c.src.y) / c.img.xy, 0.0).a;
    }
    let n = i32(c.misc.z);
    for (var i = 0; i < n; i++) {
        let op = c.ops[i];
        let kind = i32(op.a.x);
        if (kind == 0) {
            // matrix: a.yzw, b.xyz rows; c.xyz third row; d.xyz offset
            col = vec3<f32>(
                op.a.y * col.r + op.a.z * col.g + op.a.w * col.b + op.d.x,
                op.b.x * col.r + op.b.y * col.g + op.b.z * col.b + op.d.y,
                op.c.x * col.r + op.c.y * col.g + op.c.z * col.b + op.d.z,
            );
        } else if (kind == 1) {
            let l = 0.2126 * col.r + 0.7152 * col.g + 0.0722 * col.b;
            col += (l * op.a.yzw - col) * op.b.x;
        } else if (kind == 2) {
            col += (1.0 - 2.0 * col) * op.a.y;
        } else if (kind == 3) {
            let l = op.a.y;
            var d = 0.0;
            if (op.a.z > 0.0) {
                let qx = u32(f32(x) / op.a.w);
                let qy = u32(f32(y) / op.a.w);
                let qa = qx ^ qy;
                let v = ((qa & 1u) << 3u) | ((qy & 1u) << 2u) | (qa & 2u) | ((qy >> 1u) & 1u);
                d = ((f32(v) + 0.5) / 16.0 - 0.5) * op.a.z;
            }
            col = clamp(round(clamp(col, vec3<f32>(0.0), vec3<f32>(1.0)) * (l - 1.0) + d) / (l - 1.0), vec3<f32>(0.0), vec3<f32>(1.0));
        } else if (kind == 4) {
            let sp = op.a.z;
            let yy = f32(y);
            if (yy - floor(yy / sp) * sp < sp * 0.5) {
                col *= 1.0 - op.a.y;
            }
        } else if (kind == 5) {
            // chroma key: a = (5, cb, cr, tol), b = (soft, spill)
            let p = cbcr(col);
            let d = min(sqrt((p.x - op.a.y) * (p.x - op.a.y) + (p.y - op.a.z) * (p.y - op.a.z)) / 0.7, 1.0);
            a *= sstep(op.a.w, op.a.w + op.b.x, d);
            let near = 1.0 - sstep(op.a.w, op.a.w + op.b.x + 0.25, d);
            if (op.b.y > 0.0 && near > 0.0) {
                let l = 0.2126 * col.r + 0.7152 * col.g + 0.0722 * col.b;
                col += (vec3<f32>(l) - col) * op.b.y * near;
            }
        } else if (kind == 8) {
            // gradient map: a.y amount, b dark, c light
            let l = clamp(luma(col), 0.0, 1.0);
            col += (op.b.xyz + (op.c.xyz - op.b.xyz) * l - col) * op.a.y;
        } else if (kind == 9) {
            // pattern: a = (9, kind, scale, phase), b = (colour a, amount), c = (colour b, mode)
            let m = max(min(c.look4.z, c.look4.w), 1.0) / op.a.z;
            let f = pattern(i32(op.a.y), vx / m, vy / m, op.a.w);
            let pc = op.b.xyz + (op.c.xyz - op.b.xyz) * f;
            let mode = i32(op.c.w);
            var o = pc;
            if (mode == 1) {
                o = col * pc;
            } else if (mode == 2) {
                o = col + pc;
            } else if (mode == 3) {
                o = vec3<f32>(1.0) - (vec3<f32>(1.0) - clamp(col, vec3<f32>(0.0), vec3<f32>(1.0))) * (vec3<f32>(1.0) - pc);
            }
            col += (o - col) * op.b.w;
        } else if (kind == 10) {
            // halftone: a = (10, size, cos, sin), b = (amount, ink)
            let qx = f32(x) + 0.5;
            let qy = f32(y) + 0.5;
            let rx = (op.a.z * qx + op.a.w * qy) / op.a.y;
            let ry = (-op.a.w * qx + op.a.z * qy) / op.a.y;
            let dx = rx - floor(rx) - 0.5;
            let dy = ry - floor(ry) - 0.5;
            let d = sqrt(dx * dx + dy * dy) * 2.0;
            let l = clamp(luma(col), 0.0, 1.0);
            let rad = sqrt(1.0 - l);
            let dot = 1.0 - sstep(rad - 0.12, rad + 0.12, d);
            var o = vec3<f32>(1.0 - dot);
            if (op.b.y > 0.5) {
                o = vec3<f32>(1.0) + (clamp(col, vec3<f32>(0.0), vec3<f32>(1.0)) - vec3<f32>(1.0)) * dot;
            }
            col += (o - col) * op.b.x;
        } else if (kind == 7) {
            // LUT, mixed by a.y
            let cc = clamp(col, vec3<f32>(0.0), vec3<f32>(1.0));
            col = cc + (lut_apply(col) - cc) * op.a.y;
        } else if (kind == 6) {
            // grade: a = (6, exp, contrast, sat), b = (wb rgb, vib), c = (lift, 1 / gamma, gain)
            col = max((col * op.a.y * op.b.xyz - 0.18) * op.a.z + 0.18, vec3<f32>(0.0));
            let l = 0.2126 * col.r + 0.7152 * col.g + 0.0722 * col.b;
            let mx = max(col.r, max(col.g, col.b));
            let mn = min(col.r, min(col.g, col.b));
            let s = op.a.w * (1.0 + op.b.w * (1.0 - clamp(mx - mn, 0.0, 1.0)));
            var o = max(vec3<f32>(l) + (col - vec3<f32>(l)) * s, vec3<f32>(0.0));
            o = clamp(o * op.c.z + op.c.x * (1.0 - o), vec3<f32>(0.0), vec3<f32>(1.0));
            col = pow(o, vec3<f32>(op.c.y));
        }
    }
    if (c.look5.x > 0.0) {
        a *= mask_cover(vx, vy);
    }
    if (a <= 0.0) {
        return none;
    }
    return vec4<f32>(col, a);
}

// one layer over a premultiplied result
fn over(dst: vec4<f32>, col: vec3<f32>, a: f32) -> vec4<f32> {
    let s = clamp(col, vec3<f32>(0.0), vec3<f32>(1.0));
    return vec4<f32>(s * a + dst.rgb * (1.0 - a), a + dst.a * (1.0 - a));
}

// How opaque the cell is at the points of its coarse mask (compose::build_mask).
@vertex
fn vs_all(@builtin(vertex_index) i: u32) -> VOut {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: VOut;
    o.pos = vec4<f32>(uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), 0.0, 1.0);
    return o;
}

@fragment
fn fs_alpha(in: VOut) -> @location(0) vec4<f32> {
    let p = c.mask.xy + (floor(in.pos.xy) + 0.5) * c.mask.z;
    return vec4<f32>(shade(i32(p.x), i32(p.y), p.x, p.y).a, 0.0, 0.0, 1.0);
}

@fragment
fn fs(in: VOut) -> @location(0) vec4<f32> {
    let x = i32(floor(in.pos.x));
    let y = i32(floor(in.pos.y));
    let fx = f32(x) + 0.5;
    let fy = f32(y) + 0.5;
    var o = vec4<f32>(0.0);
    if (c.mask.w > 0.5) {
        if (c.mask2.w > 0.5) {
            let a = mask_at(1u, fx - c.shadow2.x, fy - c.shadow2.y, 0.0) * c.shadow.w * c.sc.w;
            if (a > 0.002) {
                o = over(o, c.shadow.rgb, a);
            }
        }
        if (c.mask2.z > 0.5) {
            let d = mask_at(0u, fx, fy, 1e6);
            let a = (1.0 - sstep(c.outline2.x * (1.0 - c.outline2.y), c.outline2.x + 0.5, d)) * c.outline.w * c.sc.w;
            if (a > 0.002) {
                o = over(o, c.outline.rgb, a);
            }
        }
    }
    let p = shade(x, y, fx, fy);
    if (p.a > 0.0) {
        o = over(o, p.rgb, p.a);
    }
    if (o.a <= 0.0) {
        discard;
    }
    // blend modes (cell2.z): each pipeline's fixed blending finishes what this starts, as
    // BlendMode::apply in fx.rs
    let mode = i32(c.cell2.z);
    if (mode == 3) {
        // multiply: dst * (1 - a + a s)
        return vec4<f32>(vec3<f32>(1.0 - o.a) + o.rgb, 1.0);
    }
    if (mode == 6) {
        // darken: min(dst, a s + 1 - a)
        return vec4<f32>(o.rgb + vec3<f32>(1.0 - o.a), 1.0);
    }
    return o;
}
