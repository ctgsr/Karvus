// The 3D scene: sky, floor and instanced meshes (screens show pictures).

struct Globals {
    vp: mat4x4<f32>,
    // clip space back to the world, for the sky
    inv: mat4x4<f32>,
    // the world as the light from the sky sees it
    sun_vp: mat4x4<f32>,
    eye: vec4<f32>,       // xyz, seconds
    top: vec4<f32>,       // rgb, stars
    bottom: vec4<f32>,    // rgb, fog
    sun: vec4<f32>,       // rgb, strength
    sun_dir: vec4<f32>,
    light: vec4<f32>,     // direction to the light, ambient
    floor_c: vec4<f32>,   // rgb, opacity
    grid_c: vec4<f32>,    // rgb, cell size (0: none)
    // lamps: place and reach, colour and strength; how many
    lamp_at: array<vec4<f32>, 32>,
    lamp_c: array<vec4<f32>, 32>,
    lamps: vec4<f32>,
    misc: vec4<f32>,      // floor height, mirrored (1), brightness of the mirrored, sky shown (1)
    shadow: vec4<f32>,    // how dark, size of one of its points in the world and in its picture, floor only shows shadows (1)
};
@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var dark: texture_depth_2d;
@group(0) @binding(2) var dark_smp: sampler_comparison;
@group(1) @binding(0) var pic: texture_2d<f32>;
@group(1) @binding(1) var smp: sampler;

fn hash3(p: vec3<f32>) -> f32 {
    var q = bitcast<vec3<u32>>(vec3<i32>(p)) * vec3<u32>(1597334673u, 3812015801u, 2798796415u);
    let n = (q.x ^ q.y ^ q.z) * 1597334673u;
    return f32(n >> 8u) / 16777216.0;
}

fn sky(d: vec3<f32>) -> vec3<f32> {
    let u = clamp(d.y * 1.6 + 0.12, 0.0, 1.0);
    var c = mix(g.bottom.rgb, g.top.rgb, sqrt(u));
    let s = max(dot(d, g.sun_dir.xyz), 0.0);
    c += g.sun.rgb * g.sun.w * (0.55 * pow(s, 6.0) + 0.9 * pow(s, 90.0));
    if (g.top.w > 0.0) {
        let q = d * 70.0;
        let id = floor(q);
        let h = hash3(id);
        if (h > 0.985) {
            let r = length(fract(q) - 0.5);
            let tw = 0.7 + 0.3 * sin(g.eye.w * 2.0 + h * 900.0);
            c += vec3<f32>(g.top.w * tw * smoothstep(0.16, 0.0, r));
        }
    }
    return c;
}

fn fogged(c: vec3<f32>, world: vec3<f32>) -> vec3<f32> {
    let v = world - g.eye.xyz;
    let f = length(v) * g.bottom.w;
    let d = normalize(v);
    return mix(sky(normalize(vec3<f32>(d.x, max(d.y, 0.0), d.z))), c, exp(-f * f));
}

// How much of the light from the sky gets to a place (n: the way its surface looks).
fn sunlit(w: vec3<f32>, n: vec3<f32>) -> f32 {
    if (g.shadow.x <= 0.0) { return 1.0; }
    let p = g.sun_vp * vec4<f32>(w + n * g.shadow.y * 2.0, 1.0);
    let at = vec2<f32>(p.x, -p.y) * 0.5 + 0.5;
    if (any(at < vec2<f32>(0.0)) || any(at > vec2<f32>(1.0)) || p.z > 1.0) { return 1.0; }
    var s = 0.0;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            s += textureSampleCompareLevel(dark, dark_smp, at + vec2<f32>(f32(x), f32(y)) * g.shadow.z * 1.3, p.z - 0.0004);
        }
    }
    return mix(1.0, s / 9.0, g.shadow.x);
}

// Light of the lamps on a surface (n: 0 for one that is lit from every side alike).
fn lamps(w: vec3<f32>, n: vec3<f32>, v: vec3<f32>, shine: f32) -> vec3<f32> {
    var o = vec3<f32>(0.0);
    for (var i = 0; i < i32(g.lamps.x); i++) {
        let d = g.lamp_at[i].xyz - w;
        let l = length(d);
        let f = clamp(1.0 - l / g.lamp_at[i].w, 0.0, 1.0);
        let dir = d / max(l, 1e-4);
        let h = pow(max(dot(n, normalize(dir + v)), 0.0), 40.0) * shine * 1.5;
        o += g.lamp_c[i].rgb * g.lamp_c[i].w * f * f * (max(dot(n, dir), 0.0) + h);
    }
    return o;
}

struct SkyOut { @builtin(position) pos: vec4<f32>, @location(0) xy: vec2<f32> };

@vertex fn sky_vs(@builtin(vertex_index) i: u32) -> SkyOut {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u)) * 2.0 - 1.0;
    var o: SkyOut;
    o.pos = vec4<f32>(p, 1.0, 1.0);
    o.xy = p;
    return o;
}
@fragment fn sky_fs(i: SkyOut) -> @location(0) vec4<f32> {
    let w = g.inv * vec4<f32>(i.xy, 1.0, 1.0);
    return vec4<f32>(sky(normalize(w.xyz / w.w - g.eye.xyz)), 1.0);
}

struct FloorOut { @builtin(position) pos: vec4<f32>, @location(0) world: vec3<f32> };

@vertex fn floor_vs(@builtin(vertex_index) i: u32) -> FloorOut {
    let p = vec2<f32>(f32(i & 1u), f32(i >> 1u)) * 2.0 - 1.0;
    var o: FloorOut;
    o.world = vec3<f32>(g.eye.x + p.x * 900.0, g.misc.x, g.eye.z + p.y * 900.0);
    o.pos = g.vp * vec4<f32>(o.world, 1.0);
    return o;
}
@fragment fn floor_fs(i: FloorOut) -> @location(0) vec4<f32> {
    var c = g.floor_c.rgb;
    var a = g.floor_c.a;
    let size = g.grid_c.w;
    if (size > 0.0) {
        let q = i.world.xz / size;
        let w = max(fwidth(q), vec2<f32>(1e-4));
        let l = abs(fract(q - 0.5) - 0.5) / w;
        // lines thinner than a pixel fade instead of flickering
        let line = (1.0 - min(min(l.x, l.y) / 1.4, 1.0)) * clamp(1.0 - max(w.x, w.y) * 1.5, 0.0, 1.0);
        c = mix(c, g.grid_c.rgb, line);
        a = max(a, line * 0.9);
    }
    let sh = sunlit(i.world, vec3<f32>(0.0, 1.0, 0.0));
    c *= mix(sh, 1.0, g.light.w * 0.6);
    a = max(a, (1.0 - sh) * (1.0 - g.light.w * 0.6) * 0.8);
    if (g.shadow.w > 0.5) { return vec4<f32>(0.0, 0.0, 0.0, a); }
    c += (c * 0.8 + 0.06) * lamps(i.world, vec3<f32>(0.0, 1.0, 0.0), normalize(g.eye.xyz - i.world), 0.5);
    let f = length(i.world - g.eye.xyz) * max(g.bottom.w, 0.004);
    let k = exp(-f * f);
    let o = fogged(c, i.world);
    if (g.misc.w > 0.5) { return vec4<f32>(o, mix(1.0, a, k)); }
    return vec4<f32>(c, a * k);
}

struct In {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,   // rgb, shows the picture (1)
    @location(4) m0: vec4<f32>,
    @location(5) m1: vec4<f32>,
    @location(6) m2: vec4<f32>,
    @location(7) tint: vec4<f32>,    // rgb, opacity
    @location(8) edge: vec4<f32>,    // rgb, width
    @location(9) misc: vec4<f32>,    // glow, edge light, kind (0 solid, 1 screen, 2 picture on a solid, 3 on one side of it: its colour is edge) + shine / 2, picture's width / height
    @location(10) fit: vec4<f32>,    // picture's shape against its side's, whole of it (1) or filling it (0), from behind: shows (0) / plain (1) / nothing (2), shines by itself (1)
    @location(11) pan: vec4<f32>,    // where the picture is on its side, its zoom, placed by hand (1)
};
struct Out {
    @builtin(position) pos: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    @location(3) color: vec4<f32>,
    @location(4) @interpolate(flat) tint: vec4<f32>,
    @location(5) @interpolate(flat) edge: vec4<f32>,
    @location(6) @interpolate(flat) misc: vec4<f32>,
    @location(7) @interpolate(flat) fit: vec4<f32>,
    @location(8) @interpolate(flat) pan: vec4<f32>,
};

@vertex fn shadow_vs(v: In) -> @builtin(position) vec4<f32> {
    let p = vec4<f32>(v.pos, 1.0);
    return g.sun_vp * vec4<f32>(dot(v.m0, p), dot(v.m1, p), dot(v.m2, p), 1.0);
}

// Half as big: the next smaller version of a picture.
@fragment fn halve_fs(i: SkyOut) -> @location(0) vec4<f32> {
    let at = vec2<i32>(i.pos.xy) * 2;
    let most = vec2<i32>(textureDimensions(pic)) - 1;
    return (textureLoad(pic, min(at, most), 0) + textureLoad(pic, min(at + vec2<i32>(1, 0), most), 0) + textureLoad(pic, min(at + vec2<i32>(0, 1), most), 0) + textureLoad(pic, min(at + 1, most), 0)) * 0.25;
}

// The compositor takes plain colours beside their opacity.
@fragment fn plain_fs(i: SkyOut) -> @location(0) vec4<f32> {
    let c = textureLoad(pic, vec2<i32>(i.pos.xy), 0);
    return vec4<f32>(c.rgb / select(c.a, 1.0, c.a <= 0.0), c.a);
}

@fragment fn copy_fs(i: SkyOut) -> @location(0) vec4<f32> {
    return textureLoad(pic, vec2<i32>(i.pos.xy), 0);
}

@vertex fn vs(v: In) -> Out {
    var o: Out;
    let p = vec4<f32>(v.pos, 1.0);
    let w = vec3<f32>(dot(v.m0, p), dot(v.m1, p), dot(v.m2, p));
    // the inverse transpose, up to scale: right for uneven sizes too
    let a = vec3<f32>(v.m0.x, v.m1.x, v.m2.x);
    let b = vec3<f32>(v.m0.y, v.m1.y, v.m2.y);
    let c = vec3<f32>(v.m0.z, v.m1.z, v.m2.z);
    o.normal = cross(b, c) * v.normal.x + cross(c, a) * v.normal.y + cross(a, b) * v.normal.z;
    o.world = w;
    // the mirror image: the same scene upside down under the floor
    var at = w;
    if (g.misc.y > 0.5) { at.y = 2.0 * g.misc.x - w.y; }
    o.pos = g.vp * vec4<f32>(at, 1.0);
    o.uv = v.uv;
    o.color = v.color;
    o.tint = v.tint;
    o.edge = v.edge;
    o.misc = v.misc;
    o.fit = v.fit;
    o.pan = v.pan;
    return o;
}

@fragment fn fs(i: Out) -> @location(0) vec4<f32> {
    // (sampled before anything can leave: derivatives need every pixel)
    var uv = (i.uv - 0.5 - vec2<f32>(i.pan.x, -i.pan.y)) / i.pan.z;
    if ((i.fit.x > 1.0) == (i.fit.y < 0.5)) { uv.x /= i.fit.x; } else { uv.y *= i.fit.x; }
    var t = textureSample(pic, smp, uv + 0.5);
    if ((i.fit.y > 0.5 || i.pan.w > 0.5) && max(abs(uv.x), abs(uv.y)) > 0.5001) { t = vec4<f32>(0.0, 0.0, 0.0, i.color.a); }
    var eye = g.eye.xyz;
    if (g.misc.y > 0.5) { eye.y = 2.0 * g.misc.x - eye.y; }
    let behind = dot(i.normal, eye - i.world) < 0.0;
    if (behind && i.fit.z > 1.5) { discard; }
    if (g.misc.y > 0.5 && i.world.y < g.misc.x) { discard; }
    var c: vec3<f32>;
    var a = i.tint.a;
    let kind = floor(i.misc.z);
    if (i.color.a > 0.5) {
        c = t.rgb * i.tint.rgb * (1.0 + i.misc.x);
        a *= t.a;
        let d = min(min(i.uv.x, 1.0 - i.uv.x) * i.misc.w, min(i.uv.y, 1.0 - i.uv.y));
        let e = 1.0 - smoothstep(i.edge.w * 0.86, i.edge.w, d);
        if (i.edge.w > 0.0) {
            c = mix(c, i.edge.rgb * (0.7 + i.misc.y), e);
            a = max(a, e * i.tint.a);
        }
    } else {
        let n = normalize(i.normal);
        let l = g.light.xyz;
        let sh = sunlit(i.world, n);
        let k = g.light.w + (1.0 - g.light.w) * (0.75 * max(dot(n, l), 0.0) * sh + 0.25 * (0.5 + 0.5 * n.y));
        let v = normalize(g.eye.xyz - i.world);
        let rim = pow(1.0 - abs(dot(n, v)), 4.0) * 0.12;
        var base = select(i.color.rgb * i.tint.rgb, i.edge.rgb * (0.45 + i.misc.y), kind == 1.0);
        if (kind == 3.0) { base = i.edge.rgb; }
        let shine = fract(i.misc.z) * 2.0;
        var skin = base;
        if (kind == 2.0) {
            // see-through parts of the picture show the solid's colour
            skin = mix(base, t.rgb * i.tint.rgb, t.a);
        }
        var screen = 0.0;
        if (kind == 3.0 && !(behind && i.fit.z > 0.5)) {
            screen = t.a * i.fit.w;
            skin = mix(base, t.rgb * i.tint.rgb, t.a);
        }
        // turned to the eye, so thin shapes are lit from both sides
        let m = select(n, -n, dot(n, v) < 0.0);
        c = skin * (k + i.misc.x + lamps(i.world, m, v, 0.0)) + rim * k;
        c = mix(c, t.rgb * i.tint.rgb * (1.0 + i.misc.x), screen);
        let r = reflect(-v, m);
        c += shine * (pow(max(dot(r, l), 0.0), 40.0) * 0.9 * sh + sky(r) * (0.15 + 0.5 * pow(1.0 - abs(dot(n, v)), 3.0)));
        c += shine * lamps(i.world, m, v, 1.0) * 0.4;
    }
    if (a < 0.004) { discard; }
    if (g.misc.y > 0.5) { c *= g.misc.z; }
    return vec4<f32>(fogged(c, i.world), a);
}
