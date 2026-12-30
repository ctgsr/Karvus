//! Models from files: Wavefront .obj (with its .mtl) and glTF (.gltf, .glb), with their
//! materials' colours and pictures. Files come from strangers: everything has a limit, and a
//! model only reads what is in its own folder.

use super::mesh::{self, Mesh, Vertex};
use super::{M34, V3};
use crate::video::media::Image;
use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

/// Triangles in one model at most, its file's size, and the size of one of its pictures.
const MAX_TRIS: usize = 2_000_000;
const MAX_FILE: u64 = 200 << 20;
const MAX_PIC: u32 = 8192;
const MAX_MATS: usize = 1000;

/// The endings of the files this reads.
pub const EXT: [&str; 3] = ["obj", "gltf", "glb"];

#[derive(Clone, Default)]
pub struct Mat {
    pub name: String,
    pub color: V3,
    pub pic: Option<Arc<Image>>,
}

#[derive(Clone, Default)]
pub struct Model {
    pub mesh: Mesh,
    /// The material of each triangle.
    pub of: Vec<usize>,
    pub mats: Vec<Mat>,
}

/// The model in a file, 1 unit big and standing on 0. The last few are kept.
pub fn load(path: &Path) -> Result<Arc<Model>> {
    type Kept = (PathBuf, Option<(std::time::SystemTime, u64)>, Result<Arc<Model>, String>);
    static KEPT: parking_lot::Mutex<Vec<Kept>> = parking_lot::Mutex::new(Vec::new());
    let stamp = crate::platform::stat(path).ok().and_then(|m| Some((m.modified().ok()?, m.len())));
    if let Some(k) = KEPT.lock().iter().find(|k| k.0 == path && k.1 == stamp) {
        return k.2.clone().map_err(|e| anyhow!(e));
    }
    let made = read(path, &Default::default()).map(Arc::new).map_err(|e| format!("{e:#}"));
    let mut k = KEPT.lock();
    k.retain(|k| k.0 != path);
    if k.len() >= 12 {
        drop(k.remove(0));
    }
    k.push((path.to_path_buf(), stamp, made.clone()));
    made.map_err(|e| anyhow!(e))
}

/// The files that were read for a model.
type Seen = RefCell<Vec<PathBuf>>;

/// The file and those it names that are there (materials, pictures, data).
pub fn files(path: &Path) -> Vec<PathBuf> {
    let seen = Seen::default();
    let _ = read(path, &seen);
    let mut v = seen.into_inner();
    v.retain(|p| p != path);
    v.sort();
    v.dedup();
    v.insert(0, path.to_path_buf());
    v
}

fn read(path: &Path, seen: &Seen) -> Result<Model> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let mut m = match ext.as_str() {
        "gltf" | "glb" => gltf(path, seen)?,
        _ => obj(path, seen)?,
    };
    if m.mesh.is_empty() {
        bail!("{} has no faces", path.display());
    }
    if m.mesh.iter().any(|v| !v.pos.iter().chain(&v.normal).chain(&v.uv).all(|x| x.is_finite())) {
        bail!("{} has a broken point", path.display());
    }
    let (lo, hi) = mesh::bounds(&m.mesh);
    let size = (0..3).map(|k| hi[k] - lo[k]).fold(1e-6, f32::max);
    for x in m.mesh.iter_mut() {
        x.pos = [(x.pos[0] - (lo[0] + hi[0]) * 0.5) / size, (x.pos[1] - lo[1]) / size, (x.pos[2] - (lo[2] + hi[2]) * 0.5) / size];
    }
    // every material has a name, and one of its own
    for i in 0..m.mats.len() {
        if m.mats[i].name.trim().is_empty() {
            m.mats[i].name = format!("Material {}", i + 1);
        }
        while m.mats[..i].iter().any(|o| o.name.eq_ignore_ascii_case(&m.mats[i].name)) {
            m.mats[i].name.push('\'');
        }
    }
    Ok(m)
}

fn bytes(p: &Path, seen: &Seen) -> Result<Vec<u8>> {
    let b = std::fs::read(crate::video::media::local_file(p, MAX_FILE)?)?;
    seen.borrow_mut().push(p.to_path_buf());
    Ok(b)
}

/// A file a model names: in the model's folder or below it.
fn near(model: &Path, name: &str) -> Option<PathBuf> {
    let name = name.replace('\\', "/");
    let p = Path::new(name.trim());
    if p.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir)) {
        let q = model.parent()?.join(p);
        if q.is_file() {
            return Some(q);
        }
    }
    // (where it was on the computer that made it: maybe it came along)
    Some(model.with_file_name(p.file_name()?))
}

fn picture(data: &[u8]) -> Option<Arc<Image>> {
    let mut r = image::ImageReader::new(std::io::Cursor::new(data)).with_guessed_format().ok()?;
    let mut l = image::Limits::default();
    (l.max_image_width, l.max_image_height, l.max_alloc) = (Some(MAX_PIC), Some(MAX_PIC), Some(512 << 20));
    r.limits(l);
    let mut i = r.decode().ok()?;
    if i.width().max(i.height()) > 2048 {
        i = i.resize(2048, 2048, image::imageops::FilterType::Triangle);
    }
    let i = i.to_rgba8();
    Some(Arc::new(Image { w: i.width(), h: i.height(), px: i.into_raw() }))
}

// ---------------------------------------------------------------- .obj

fn obj(path: &Path, seen: &Seen) -> Result<Model> {
    let text = String::from_utf8_lossy(&bytes(path, seen)?).into_owned();
    let mut lib: HashMap<String, Mat> = HashMap::new();
    let (mut v, mut vn, mut vt): (Vec<V3>, Vec<V3>, Vec<[f32; 2]>) = (Vec::new(), Vec::new(), Vec::new());
    let mut m = Model::default();
    let grey = |name: &str| Mat { name: name.into(), color: [0.8; 3], pic: None };
    let mut now: Option<usize> = None;
    let three = |w: &mut std::str::SplitWhitespace| -> Option<V3> {
        let mut n = || w.next()?.parse::<f32>().ok().filter(|x| x.is_finite());
        Some([n()?, n()?, n()?])
    };
    for line in text.lines() {
        let mut w = line.split_whitespace();
        match w.next() {
            Some("v") => v.push(three(&mut w).ok_or_else(|| anyhow!("a broken point"))?),
            Some("vn") => vn.push(three(&mut w).unwrap_or([0.0, 1.0, 0.0])),
            Some("vt") => {
                let mut n = || w.next().and_then(|x| x.parse::<f32>().ok()).filter(|x| x.is_finite()).unwrap_or(0.0);
                vt.push([n(), 1.0 - n()]);
            }
            Some("mtllib") => {
                let name = line.trim_start()[6..].trim();
                let Some(t) = near(path, name).and_then(|p| bytes(&p, seen).ok()) else { continue };
                let mut cur: Option<Mat> = None;
                for l in String::from_utf8_lossy(&t).lines() {
                    let mut w = l.split_whitespace();
                    match (w.next(), &mut cur) {
                        (Some("newmtl"), _) => {
                            lib.extend(cur.take().map(|m| (m.name.clone(), m)));
                            cur = Some(grey(&w.collect::<Vec<_>>().join(" ")));
                        }
                        (Some("Kd"), Some(m)) => m.color = three(&mut w).unwrap_or(m.color),
                        // (options such as -s come before the name)
                        (Some("map_Kd"), Some(m)) if lib.len() < MAX_MATS => {
                            let rest = l.trim_start()[6..].trim();
                            let last = rest.split_whitespace().last().unwrap_or("");
                            m.pic = [rest, last].iter().find_map(|n| picture(&bytes(&near(path, n)?, seen).ok()?));
                        }
                        _ => {}
                    }
                }
                lib.extend(cur.take().map(|m| (m.name.clone(), m)));
            }
            Some("usemtl") => {
                let name = w.collect::<Vec<_>>().join(" ");
                now = m.mats.iter().position(|x| x.name == name);
                if now.is_none() && m.mats.len() < MAX_MATS {
                    m.mats.push(lib.get(&name).cloned().unwrap_or_else(|| grey(&name)));
                    now = Some(m.mats.len() - 1);
                }
            }
            Some("f") => {
                let at = |s: Option<&str>, n: usize| -> Option<usize> {
                    let i = s?.parse::<i64>().ok()?;
                    let i = if i < 0 { n as i64 + i } else { i - 1 };
                    (0..n as i64).contains(&i).then_some(i as usize)
                };
                let mut f: Vec<(V3, Option<V3>, [f32; 2])> = Vec::new();
                for c in w {
                    let mut s = c.split('/');
                    let p = at(s.next(), v.len()).ok_or_else(|| anyhow!("a face without its points"))?;
                    let uv = at(s.next(), vt.len()).map(|n| vt[n]).unwrap_or_default();
                    f.push((v[p], at(s.next(), vn.len()).map(|n| vn[n]), uv));
                }
                let mat = match now {
                    Some(k) => k,
                    None => {
                        m.mats.push(grey("Material"));
                        now = Some(m.mats.len() - 1);
                        m.mats.len() - 1
                    }
                };
                for i in 1..f.len().saturating_sub(1) {
                    m.tri([f[0], f[i], f[i + 1]], mat)?;
                }
            }
            _ => {}
        }
    }
    if vt.is_empty() {
        mesh::flat_uv(&mut m.mesh);
    }
    Ok(m)
}

impl Model {
    /// A triangle: place, normal (none: flat), place on the picture.
    fn tri(&mut self, t: [(V3, Option<V3>, [f32; 2]); 3], mat: usize) -> Result<()> {
        if self.of.len() >= MAX_TRIS {
            bail!("more than {MAX_TRIS} triangles");
        }
        let flat = mesh::norm(mesh::cross(mesh::sub(t[1].0, t[0].0), mesh::sub(t[2].0, t[0].0)));
        let m = &self.mats[mat];
        // (a picture has the colours; the material's own one tints it)
        let c = m.color;
        self.mesh.extend(t.map(|(pos, n, uv)| Vertex { pos, normal: n.map(mesh::norm).unwrap_or(flat), uv, color: [c[0], c[1], c[2], 0.0] }));
        self.of.push(mat);
        Ok(())
    }
}

// ---------------------------------------------------------------- glTF

fn gltf(path: &Path, seen: &Seen) -> Result<Model> {
    let data = bytes(path, seen)?;
    let word = |at: usize| data.get(at..at + 4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let (doc, inside): (Value, Option<Vec<u8>>) = if data.starts_with(b"glTF") {
        let (mut at, mut json, mut bin) = (12, None, None);
        while let (Some(n), Some(kind)) = (word(at), word(at + 4)) {
            let Some(b) = data.get(at + 8..(at + 8).saturating_add(n)) else { bail!("the file is cut off") };
            match kind {
                0x4E4F_534A => json = json.or(Some(b)),
                0x004E_4942 => bin = bin.or(Some(b.to_vec())),
                _ => {}
            }
            at += 8 + n.div_ceil(4) * 4;
        }
        (serde_json::from_slice(json.ok_or_else(|| anyhow!("no scene in the file"))?)?, bin)
    } else {
        (serde_json::from_slice(&data)?, None)
    };
    let list = |k: &str| doc[k].as_array().map(|v| v.as_slice()).unwrap_or(&[]);
    if let Some(x) = list("extensionsRequired").iter().filter_map(|x| x.as_str()).find(|x| x.contains("draco") || x.contains("meshopt") || x.contains("basisu")) {
        bail!("this model is packed in a way that isn't read here ({x}): export it without compression");
    }
    // a file it names, or the data itself
    let fetch = |uri: &str| -> Result<Vec<u8>> {
        use base64::Engine;
        match uri.strip_prefix("data:") {
            Some(d) => {
                let (_, b) = d.split_once(";base64,").ok_or_else(|| anyhow!("data that can't be read"))?;
                Ok(base64::engine::general_purpose::STANDARD.decode(b.trim())?)
            }
            None => {
                let name = percent(uri);
                bytes(&near(path, &name).ok_or_else(|| anyhow!("{name}?"))?, seen).with_context(|| name)
            }
        }
    };
    let mut bufs = Vec::new();
    let mut total = 0;
    for (i, b) in list("buffers").iter().enumerate().take(64) {
        let b = match b["uri"].as_str() {
            Some(u) => fetch(u)?,
            None if i == 0 => inside.clone().unwrap_or_default(),
            None => Vec::new(),
        };
        total += b.len() as u64;
        if total > MAX_FILE {
            bail!("the model is too big");
        }
        bufs.push(b);
    }
    let num = |v: &Value, k: &str| v[k].as_u64().map(|v| v as usize);
    let views = list("bufferViews");
    let part = |i: usize| -> Option<(&[u8], usize)> {
        let v = views.get(i)?;
        let from = num(v, "byteOffset").unwrap_or(0);
        Some((bufs.get(num(v, "buffer")?)?.get(from..from.checked_add(num(v, "byteLength")?)?)?, num(v, "byteStride").unwrap_or(0)))
    };
    // the numbers of an accessor, `n` for each
    let numbers = |i: usize| -> Option<(Vec<f32>, usize)> {
        let a = list("accessors").get(i)?;
        let n = match a["type"].as_str()? {
            "SCALAR" => 1,
            "VEC2" => 2,
            "VEC3" => 3,
            "VEC4" => 4,
            _ => return None,
        };
        let count = num(a, "count")?;
        if count > MAX_TRIS * 3 {
            return None;
        }
        let kind = num(a, "componentType")?;
        let size = match kind {
            5120 | 5121 => 1,
            5122 | 5123 => 2,
            5125 | 5126 => 4,
            _ => return None,
        };
        let (b, stride) = part(num(a, "bufferView")?)?;
        let b = b.get(num(a, "byteOffset").unwrap_or(0)..)?;
        let step = if stride == 0 { n * size } else { stride };
        let part = a["normalized"].as_bool().unwrap_or(false);
        let mut out = Vec::with_capacity((count * n).min(b.len()));
        for k in 0..count {
            for c in 0..n {
                let p = b.get(k * step + c * size..k * step + (c + 1) * size)?;
                out.push(match kind {
                    5120 => p[0] as i8 as f32 / if part { 127.0 } else { 1.0 },
                    5121 => p[0] as f32 / if part { 255.0 } else { 1.0 },
                    5122 => i16::from_le_bytes([p[0], p[1]]) as f32 / if part { 32767.0 } else { 1.0 },
                    5123 => u16::from_le_bytes([p[0], p[1]]) as f32 / if part { 65535.0 } else { 1.0 },
                    5125 => u32::from_le_bytes([p[0], p[1], p[2], p[3]]) as f32,
                    _ => f32::from_le_bytes([p[0], p[1], p[2], p[3]]),
                });
            }
        }
        Some((out, n))
    };
    // (numbers above 16 million aren't whole as f32: points are read by their own way)
    let whole = |i: usize| -> Option<Vec<usize>> {
        let a = list("accessors").get(i)?;
        if num(a, "componentType")? != 5125 {
            return Some(numbers(i)?.0.into_iter().map(|v| v as usize).collect());
        }
        let (b, _) = part(num(a, "bufferView")?)?;
        let count = num(a, "count").filter(|c| *c <= MAX_TRIS * 3)?;
        Some(b.get(num(a, "byteOffset").unwrap_or(0)..)?.get(..count * 4)?.chunks_exact(4).map(|p| u32::from_le_bytes([p[0], p[1], p[2], p[3]]) as usize).collect())
    };

    let mut m = Model::default();
    let mut pics: HashMap<usize, Option<Arc<Image>>> = HashMap::new();
    let srgb = |v: f64| (if v <= 0.003_130_8 { v * 12.92 } else { 1.055 * v.powf(1.0 / 2.4) - 0.055 }).clamp(0.0, 1.0) as f32;
    for x in list("materials").iter().take(MAX_MATS) {
        let p = &x["pbrMetallicRoughness"];
        let color = p["baseColorFactor"].as_array().filter(|c| c.len() >= 3).map(|c| [0, 1, 2].map(|i| srgb(c[i].as_f64().unwrap_or(1.0)))).unwrap_or([1.0; 3]);
        let img = num(&p["baseColorTexture"], "index").and_then(|t| num(list("textures").get(t)?, "source"));
        let pic = img.and_then(|i| {
            pics.entry(i).or_insert_with(|| {
                let x = list("images").get(i)?;
                match x["uri"].as_str() {
                    Some(u) => picture(&fetch(u).ok()?),
                    None => picture(part(num(x, "bufferView")?)?.0),
                }
            }).clone()
        });
        m.mats.push(Mat { name: x["name"].as_str().unwrap_or("").chars().take(200).collect(), color, pic });
    }
    let plain = m.mats.len();
    m.mats.push(Mat { name: "Plain".into(), color: [0.8; 3], pic: None });

    // the nodes of the scene, each placed in the one above
    let nodes = list("nodes");
    let roots: Vec<usize> = match list("scenes").get(num(&doc, "scene").unwrap_or(0)) {
        Some(s) => s["nodes"].as_array().into_iter().flatten().filter_map(|v| Some(v.as_u64()? as usize)).collect(),
        None => (0..nodes.len()).collect(),
    };
    let mut todo: Vec<(usize, M34, u32)> = roots.into_iter().map(|i| (i, M34::ID, 0)).collect();
    let mut steps = 0;
    while let Some((i, above, deep)) = todo.pop() {
        steps += 1;
        if deep > 64 || steps > 100_000 {
            bail!("the model's parts hold each other");
        }
        let Some(n) = nodes.get(i) else { continue };
        let at = above.mul(&placed(n));
        todo.extend(n["children"].as_array().into_iter().flatten().filter_map(|v| Some((v.as_u64()? as usize, at, deep + 1))));
        let Some(mesh) = num(n, "mesh").and_then(|k| list("meshes").get(k)) else { continue };
        for p in mesh["primitives"].as_array().into_iter().flatten() {
            let mode = num(p, "mode").unwrap_or(4);
            let Some((pos, 3)) = num(&p["attributes"], "POSITION").and_then(numbers) else { continue };
            if !(4..=6).contains(&mode) {
                continue;
            }
            let count = pos.len() / 3;
            let of = |k: &str, want: usize| num(&p["attributes"], k).and_then(numbers).filter(|(v, n)| *n == want && v.len() / n >= count).map(|v| v.0);
            let (nor, uv) = (of("NORMAL", 3), of("TEXCOORD_0", 2));
            let order = match num(p, "indices") {
                Some(k) => whole(k).ok_or_else(|| anyhow!("faces that can't be read"))?,
                None => (0..count).collect(),
            };
            let mat = num(p, "material").filter(|k| *k < plain).unwrap_or(plain);
            let turned = turn_only(&at);
            // (a mirrored part would be inside out)
            let flip = mirrored(&at);
            let point = |i: usize| -> Option<(V3, Option<V3>, [f32; 2])> {
                let three = |v: &[f32]| Some([*v.get(i * 3)?, *v.get(i * 3 + 1)?, *v.get(i * 3 + 2)?]);
                let n = nor.as_ref().and_then(|v| three(v)).map(|n| [0, 1, 2].map(|r| (0..3).map(|c| turned[r][c] * n[c]).sum::<f32>()));
                Some((at.point(three(&pos)?), n, uv.as_ref().map_or([0.0; 2], |v| [v[i * 2], v[i * 2 + 1]])))
            };
            let tris: Vec<[usize; 3]> = match mode {
                4 => order.chunks_exact(3).map(|t| [t[0], t[1], t[2]]).collect(),
                5 => order.windows(3).enumerate().map(|(k, t)| if k % 2 == 0 { [t[0], t[1], t[2]] } else { [t[1], t[0], t[2]] }).collect(),
                _ => order.windows(2).skip(1).map(|t| [order[0], t[0], t[1]]).collect(),
            };
            for t in tris {
                let t = if flip { [t[0], t[2], t[1]] } else { t };
                let [Some(a), Some(b), Some(c)] = t.map(point) else { bail!("a face without its points") };
                m.tri([a, b, c], mat)?;
            }
        }
    }
    // materials nothing is made of only make the list long
    let used: std::collections::BTreeSet<usize> = m.of.iter().copied().collect();
    let to: HashMap<usize, usize> = used.iter().enumerate().map(|(n, o)| (*o, n)).collect();
    m.mats = used.iter().map(|i| m.mats[*i].clone()).collect();
    m.of.iter_mut().for_each(|o| *o = to[o]);
    Ok(m)
}

fn percent(s: &str) -> String {
    let b = s.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let hex = (b[i] == b'%').then(|| b.get(i + 1..i + 3)).flatten().and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        out.push(hex.unwrap_or(b[i]));
        i += if hex.is_some() { 3 } else { 1 };
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Where a node of a glTF is in its parent.
fn placed(n: &Value) -> M34 {
    let list = |k: &str, want: usize| n[k].as_array().filter(|v| v.len() == want).map(|v| v.iter().map(|x| x.as_f64().unwrap_or(0.0) as f32).collect::<Vec<_>>());
    if let Some(m) = list("matrix", 16) {
        return M34([0, 1, 2].map(|r| [m[r], m[4 + r], m[8 + r], m[12 + r]]));
    }
    let t = list("translation", 3).unwrap_or(vec![0.0; 3]);
    let s = list("scale", 3).unwrap_or(vec![1.0; 3]);
    let q = list("rotation", 4).unwrap_or(vec![0.0, 0.0, 0.0, 1.0]);
    let l = q.iter().map(|v| v * v).sum::<f32>().sqrt().max(1e-9);
    let (x, y, z, w) = (q[0] / l, q[1] / l, q[2] / l, q[3] / l);
    let r = [
        [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - z * w), 2.0 * (x * z + y * w)],
        [2.0 * (x * y + z * w), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z - x * w)],
        [2.0 * (x * z - y * w), 2.0 * (y * z + x * w), 1.0 - 2.0 * (x * x + y * y)],
    ];
    M34([0, 1, 2].map(|k| [r[k][0] * s[0], r[k][1] * s[1], r[k][2] * s[2], t[k]]))
}

/// How normals turn: the inverse transpose, up to its size.
fn turn_only(m: &M34) -> [V3; 3] {
    let col = |c: usize| [m.0[0][c], m.0[1][c], m.0[2][c]];
    let (a, b, c) = (col(0), col(1), col(2));
    let s = if mirrored(m) { -1.0 } else { 1.0 };
    let (x, y, z) = (mesh::cross(b, c), mesh::cross(c, a), mesh::cross(a, b));
    [0, 1, 2].map(|r| [x[r] * s, y[r] * s, z[r] * s])
}

fn mirrored(m: &M34) -> bool {
    let col = |c: usize| [m.0[0][c], m.0[1][c], m.0[2][c]];
    let (a, x) = (col(0), mesh::cross(col(1), col(2)));
    a[0] * x[0] + a[1] * x[1] + a[2] * x[2] < 0.0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder() -> PathBuf {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let d = std::env::temp_dir().join(format!("karvus_models_{}_{}", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn png(c: [u8; 4]) -> Vec<u8> {
        let mut v = Vec::new();
        image::RgbaImage::from_pixel(4, 4, image::Rgba(c)).write_to(&mut std::io::Cursor::new(&mut v), image::ImageFormat::Png).unwrap();
        v
    }

    #[test]
    fn materials_of_an_obj() {
        let d = folder();
        std::fs::write(d.join("a.png"), png([9, 200, 9, 255])).unwrap();
        std::fs::write(d.join("m.mtl"), "newmtl Red\nKd 1 0 0\nnewmtl Leaf\nKd 1 1 1\nmap_Kd -s 1 1 1 C:\\pics\\a.png\n").unwrap();
        std::fs::write(d.join("m.obj"), "mtllib m.mtl\nv 0 0 0\nv 1 0 0\nv 1 1 0\nv 0 1 0\nvt 0 0\nvt 1 0\nvt 1 1\nusemtl Red\nf 1 2 3\nusemtl Leaf\nf 1/1 3/2 4/3\n").unwrap();
        let m = load(&d.join("m.obj")).unwrap();
        assert_eq!(m.mats.iter().map(|m| (m.name.as_str(), m.pic.is_some())).collect::<Vec<_>>(), [("Red", false), ("Leaf", true)]);
        assert_eq!((m.of.clone(), m.mesh[0].color, m.mats[1].pic.as_ref().unwrap().px[1]), (vec![0, 1], [1.0, 0.0, 0.0, 0.0], 200));
        assert_eq!(files(&d.join("m.obj")), ["m.obj", "a.png", "m.mtl"].map(|n| d.join(n)));
        // nothing outside its folder is read
        assert_eq!(near(Path::new("/x/y/m.obj"), "../../etc/passwd"), Some("/x/y/passwd".into()));
        std::fs::create_dir(d.join("tex")).unwrap();
        std::fs::write(d.join("tex/b.png"), "").unwrap();
        assert_eq!(near(&d.join("m.obj"), "tex\\b.png"), Some(d.join("tex/b.png")));
        std::fs::remove_dir_all(d).unwrap();
    }

    #[test]
    fn a_gltf_with_its_picture() {
        use base64::Engine;
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let mut bin: Vec<u8> = [[0f32, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 1.0, 0.0]].iter().flatten().flat_map(|v| v.to_le_bytes()).collect();
        bin.extend([0u16, 1, 2, 0].iter().flat_map(|v| v.to_le_bytes()));
        let img = png([1, 2, 250, 255]);
        let at = bin.len();
        bin.extend(&img);
        let doc = |uri: Option<String>| {
            let mut buf = serde_json::json!({ "byteLength": bin.len() });
            if let Some(u) = uri {
                buf["uri"] = u.into();
            }
            serde_json::json!({
                "asset": { "version": "2.0" }, "scene": 0, "scenes": [{ "nodes": [0] }],
                "nodes": [{ "children": [1], "rotation": [0.0, 0.0, 0.70710678, 0.70710678] }, { "mesh": 0, "scale": [-1.0, 1.0, 1.0] }],
                "meshes": [{ "primitives": [{ "attributes": { "POSITION": 0 }, "indices": 1, "material": 1 }] }],
                "materials": [{ "name": "Unused" }, { "name": "Skin", "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } } }],
                "textures": [{ "source": 0 }], "images": [{ "bufferView": 2, "mimeType": "image/png" }],
                "accessors": [{ "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" }, { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" }],
                "bufferViews": [{ "buffer": 0, "byteLength": 36 }, { "buffer": 0, "byteOffset": 36, "byteLength": 6 }, { "buffer": 0, "byteOffset": at, "byteLength": img.len() }],
                "buffers": [buf],
            })
        };
        let d = folder();
        std::fs::write(d.join("a.gltf"), doc(Some(format!("data:application/octet-stream;base64,{}", b64(&bin)))).to_string()).unwrap();
        let mut json = doc(None).to_string().into_bytes();
        json.resize(json.len().div_ceil(4) * 4, b' ');
        let mut glb = b"glTF".to_vec();
        for (kind, b) in [(0x4E4F_534Au32, &json), (0x004E_4942, &bin)] {
            if kind == 0x4E4F_534A {
                glb.extend(2u32.to_le_bytes());
                glb.extend(0u32.to_le_bytes());
            }
            glb.extend((b.len() as u32).to_le_bytes());
            glb.extend(kind.to_le_bytes());
            glb.extend(b.iter());
            glb.resize(glb.len().div_ceil(4) * 4, 0);
        }
        std::fs::write(d.join("b.glb"), &glb).unwrap();
        for f in ["a.gltf", "b.glb"] {
            let m = load(&d.join(f)).unwrap();
            assert_eq!((m.mats.len(), m.mats[0].name.as_str(), m.mats[0].pic.as_ref().unwrap().px[2], m.of.len()), (1, "Skin", 250, 1), "{f}");
            // 2 wide, mirrored, then a quarter round: 2 down, and it still faces us
            let (lo, hi) = mesh::bounds(&m.mesh);
            assert!((hi[1] - lo[1] - 1.0).abs() < 1e-5 && (hi[0] - lo[0] - 0.5).abs() < 1e-5, "{lo:?} {hi:?}");
            assert!(m.mesh.iter().all(|v| v.normal[2].abs() > 0.99 && v.normal[2] == m.mesh[0].normal[2]));
        }
        // broken ones say so
        for bad in ["{}", "{\"nodes\":[{\"children\":[0]}]}", "glTF", "[1"] {
            std::fs::write(d.join("c.gltf"), bad).unwrap();
            assert!(read(&d.join("c.gltf"), &Default::default()).is_err(), "{bad}");
        }
        glb.truncate(60);
        std::fs::write(d.join("d.glb"), &glb).unwrap();
        assert!(read(&d.join("d.glb"), &Default::default()).is_err());
        std::fs::remove_dir_all(d).unwrap();
    }
}
