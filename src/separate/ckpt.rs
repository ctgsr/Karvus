//! Reads PyTorch checkpoints (`.ckpt`, `.pth`): a zip with a pickle that describes the tensors
//! and one entry of raw numbers per storage.
//!
//! A pickle is a little program, and running one from the internet is how people get hacked.
//! Nothing is ever run here: this reader knows the few names a state dict needs (an ordered
//! dict, a tensor on a storage) and turns everything else into `Opaque`.

use anyhow::{Context, Result, anyhow, bail};
use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use std::rc::Rc;

/// Largest pickle (they are a few hundred kB) and largest tensor.
const MAX_PICKLE: u64 = 64 << 20;
const MAX_TENSOR: u64 = 2 << 30;
/// Most values on the stack, in the memo and in containers together.
const MAX_VALUES: usize = 4_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Num {
    F16,
    Bf16,
    F32,
    F64,
    /// Whole numbers and flags: buffers, never weights.
    Other,
}

impl Num {
    fn of(storage: &str) -> Num {
        match storage {
            "torch HalfStorage" => Num::F16,
            "torch BFloat16Storage" => Num::Bf16,
            "torch FloatStorage" => Num::F32,
            "torch DoubleStorage" => Num::F64,
            _ => Num::Other,
        }
    }
    fn size(self) -> usize {
        match self {
            Num::F16 | Num::Bf16 => 2,
            Num::F32 => 4,
            Num::F64 | Num::Other => 8,
        }
    }
}

/// Where a tensor's numbers are.
#[derive(Clone, Debug)]
pub struct Tensor {
    pub num: Num,
    storage: String,
    offset: usize,
    pub shape: Vec<usize>,
    stride: Vec<usize>,
}

impl Tensor {
    pub fn len(&self) -> usize {
        self.shape.iter().product()
    }
    /// In order, one number after the other.
    fn contiguous(&self) -> bool {
        let mut want = 1;
        for (n, s) in self.shape.iter().zip(&self.stride).rev() {
            if *n != 1 && *s != want {
                return false;
            }
            want *= n;
        }
        true
    }
}

#[derive(Clone, Debug)]
enum V {
    None,
    Bool,
    Int(i64),
    Str(Rc<str>),
    Tuple(Rc<Vec<V>>),
    /// Containers live in `Vm::boxes`, since a pickle fills them after storing them.
    List(usize),
    Dict(usize),
    Global(Rc<str>),
    Storage(Num, Rc<str>),
    Tensor(Rc<Tensor>),
    Opaque,
}

#[derive(Default)]
struct Vm {
    stack: Vec<V>,
    marks: Vec<usize>,
    memo: HashMap<u32, V>,
    /// Lists: (value, None); dicts: (key, value).
    boxes: Vec<Vec<(V, V)>>,
    values: usize,
}

struct Bytes<'a>(&'a [u8]);

impl<'a> Bytes<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.0.len() {
            bail!("the checkpoint is cut short");
        }
        let (a, b) = self.0.split_at(n);
        self.0 = b;
        Ok(a)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn u64(&mut self) -> Result<usize> {
        Ok(usize::try_from(u64::from_le_bytes(self.take(8)?.try_into()?))?)
    }
    fn text(&mut self, n: usize) -> Result<Rc<str>> {
        Ok(Rc::from(String::from_utf8_lossy(self.take(n)?).as_ref()))
    }
    fn line(&mut self) -> Result<&'a str> {
        let n = self.0.iter().position(|b| *b == b'\n').ok_or_else(|| anyhow!("the checkpoint is cut short"))?;
        let l = std::str::from_utf8(self.take(n)?)?;
        self.take(1)?;
        Ok(l)
    }
}

impl Vm {
    fn push(&mut self, v: V) -> Result<()> {
        self.values += 1;
        if self.values > MAX_VALUES {
            bail!("the checkpoint holds too many values");
        }
        self.stack.push(v);
        Ok(())
    }
    fn pop(&mut self) -> Result<V> {
        // (nothing below the last mark belongs to this value)
        if self.stack.len() <= self.marks.last().copied().unwrap_or(0) {
            bail!("the checkpoint is damaged");
        }
        Ok(self.stack.pop().expect("checked"))
    }
    fn to_mark(&mut self) -> Result<Vec<V>> {
        let m = self.marks.pop().ok_or_else(|| anyhow!("the checkpoint is damaged"))?;
        Ok(self.stack.split_off(m))
    }
    fn tuple(&mut self, n: usize) -> Result<()> {
        let mut v = (0..n).map(|_| self.pop()).collect::<Result<Vec<_>>>()?;
        v.reverse();
        self.push(V::Tuple(Rc::new(v)))
    }
    fn new_box(&mut self) -> usize {
        self.boxes.push(Vec::new());
        self.boxes.len() - 1
    }
    fn fill(&mut self, items: Vec<V>, pairs: bool) -> Result<()> {
        let at = match self.stack.last() {
            Some(V::Dict(i)) if pairs => *i,
            Some(V::List(i)) if !pairs => *i,
            Some(_) => return Ok(()),
            None => bail!("the checkpoint is damaged"),
        };
        let mut it = items.into_iter();
        while let Some(a) = it.next() {
            let b = if pairs { it.next().ok_or_else(|| anyhow!("the checkpoint is damaged"))? } else { V::None };
            self.boxes[at].push((a, b));
        }
        Ok(())
    }
    /// What calling `f` would give: only the few things a state dict is made of.
    fn call(&mut self, f: &V, args: &V) -> V {
        let (V::Global(name), V::Tuple(a)) = (f, args) else { return V::Opaque };
        match (&**name, a.as_slice()) {
            ("collections OrderedDict", _) => V::Dict(self.new_box()),
            ("torch._utils _rebuild_parameter", [t, ..]) => t.clone(),
            ("torch._utils _rebuild_tensor_v2" | "torch._utils _rebuild_tensor", [V::Storage(num, key), V::Int(off), V::Tuple(shape), V::Tuple(stride), ..]) => {
                let nums = |t: &[V]| t.iter().map(|v| if let V::Int(i) = v { usize::try_from(*i).ok() } else { None }).collect::<Option<Vec<_>>>();
                match (usize::try_from(*off), nums(shape), nums(stride)) {
                    (Ok(offset), Some(shape), Some(stride)) if shape.len() == stride.len() => V::Tensor(Rc::new(Tensor { num: *num, storage: key.to_string(), offset, shape, stride })),
                    _ => V::Opaque,
                }
            }
            _ => V::Opaque,
        }
    }

    fn run(&mut self, data: &[u8]) -> Result<V> {
        let mut b = Bytes(data);
        loop {
            match b.u8()? {
                0x80 => drop(b.u8()?),
                0x95 => drop(b.take(8)?),
                b'(' => self.marks.push(self.stack.len()),
                b'.' => return self.pop(),
                b'0' => drop(self.pop()?),
                b'1' => drop(self.to_mark()?),
                b'2' => {
                    let v = self.pop()?;
                    self.push(v.clone())?;
                    self.push(v)?;
                }
                b'N' => self.push(V::None)?,
                0x88 | 0x89 => self.push(V::Bool)?,
                b'J' => {
                    let v = b.u32()? as i32 as i64;
                    self.push(V::Int(v))?;
                }
                b'K' => {
                    let v = b.u8()? as i64;
                    self.push(V::Int(v))?;
                }
                b'M' => {
                    let v = u16::from_le_bytes(b.take(2)?.try_into()?) as i64;
                    self.push(V::Int(v))?;
                }
                0x8a => {
                    let n = b.u8()? as usize;
                    let raw = b.take(n)?;
                    let v = if n <= 8 {
                        let mut x = [if raw.last().is_some_and(|l| l & 0x80 != 0) { 0xff } else { 0 }; 8];
                        x[..n].copy_from_slice(raw);
                        V::Int(i64::from_le_bytes(x))
                    } else {
                        V::Opaque
                    };
                    self.push(v)?;
                }
                b'G' => {
                    b.take(8)?;
                    self.push(V::Opaque)?;
                }
                c @ (b'X' | b'T' | b'B') => {
                    let n = b.u32()? as usize;
                    let s = b.text(n)?;
                    self.push(if c == b'B' { V::Opaque } else { V::Str(s) })?;
                }
                c @ (0x8c | b'U' | b'C') => {
                    let n = b.u8()? as usize;
                    let s = b.text(n)?;
                    self.push(if c == b'C' { V::Opaque } else { V::Str(s) })?;
                }
                c @ (0x8d | 0x8e) => {
                    let n = b.u64()?;
                    let s = b.text(n)?;
                    self.push(if c == 0x8e { V::Opaque } else { V::Str(s) })?;
                }
                b')' => self.push(V::Tuple(Rc::new(Vec::new())))?,
                c @ 0x85..=0x87 => self.tuple((c - 0x84) as usize)?,
                b't' => {
                    let v = self.to_mark()?;
                    self.push(V::Tuple(Rc::new(v)))?;
                }
                b']' => {
                    let i = self.new_box();
                    self.push(V::List(i))?;
                }
                b'}' => {
                    let i = self.new_box();
                    self.push(V::Dict(i))?;
                }
                0x8f => self.push(V::Opaque)?,
                0x90 => drop(self.to_mark()?),
                0x91 => {
                    self.to_mark()?;
                    self.push(V::Opaque)?;
                }
                c @ (b'l' | b'd') => {
                    let v = self.to_mark()?;
                    let i = self.new_box();
                    self.push(if c == b'd' { V::Dict(i) } else { V::List(i) })?;
                    self.fill(v, c == b'd')?;
                }
                b'a' => {
                    let v = self.pop()?;
                    self.fill(vec![v], false)?;
                }
                b's' => {
                    let (v, k) = (self.pop()?, self.pop()?);
                    self.fill(vec![k, v], true)?;
                }
                c @ (b'e' | b'u') => {
                    let v = self.to_mark()?;
                    self.fill(v, c == b'u')?;
                }
                b'c' => {
                    let g = format!("{} {}", b.line()?, b.line()?);
                    self.push(V::Global(Rc::from(g)))?;
                }
                0x93 => {
                    let (n, m) = (self.pop()?, self.pop()?);
                    let g = if let (V::Str(m), V::Str(n)) = (m, n) { V::Global(Rc::from(format!("{m} {n}"))) } else { V::Opaque };
                    self.push(g)?;
                }
                b'R' => {
                    let (a, f) = (self.pop()?, self.pop()?);
                    let v = self.call(&f, &a);
                    self.push(v)?;
                }
                0x81 => {
                    self.pop()?;
                    self.pop()?;
                    self.push(V::Opaque)?;
                }
                // an object's own attributes: nothing a tensor needs
                b'b' => drop(self.pop()?),
                b'Q' => {
                    // ('storage', type, key, device, count)
                    let v = match self.pop()? {
                        V::Tuple(t) => match t.as_slice() {
                            [V::Str(s), V::Global(ty), V::Str(key), ..] if &**s == "storage" => V::Storage(Num::of(ty), key.clone()),
                            _ => V::Opaque,
                        },
                        _ => V::Opaque,
                    };
                    self.push(v)?;
                }
                c @ (b'q' | b'r' | 0x94) => {
                    let i = match c {
                        b'q' => b.u8()? as u32,
                        b'r' => b.u32()?,
                        _ => self.memo.len() as u32,
                    };
                    let v = self.stack.last().cloned().ok_or_else(|| anyhow!("the checkpoint is damaged"))?;
                    self.memo.insert(i, v);
                }
                c @ (b'h' | b'j') => {
                    let i = if c == b'h' { b.u8()? as u32 } else { b.u32()? };
                    let v = self.memo.get(&i).cloned().ok_or_else(|| anyhow!("the checkpoint is damaged"))?;
                    self.push(v)?;
                }
                op => bail!("this checkpoint uses something Karvus doesn't read (0x{op:02x})"),
            }
        }
    }

    fn get(&self, dict: usize, key: &str) -> Option<&V> {
        self.boxes[dict].iter().find(|(k, _)| matches!(k, V::Str(s) if &**s == key)).map(|x| &x.1)
    }
}

pub struct Checkpoint {
    zip: zip::ZipArchive<BufReader<File>>,
    /// The folder every entry is in.
    root: String,
    /// In the file's order.
    pub tensors: Vec<(String, Tensor)>,
}

impl Checkpoint {
    pub fn open(path: &Path) -> Result<Self> {
        let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let mut zip = zip::ZipArchive::new(BufReader::new(f)).map_err(|_| anyhow!("{} isn't a PyTorch checkpoint Karvus can read (older ones aren't zip files)", path.display()))?;
        let pkl = zip.file_names().flatten().find(|n| *n == "data.pkl" || n.ends_with("/data.pkl")).map(|n| n.into_owned()).ok_or_else(|| anyhow!("there is no model in {}", path.display()))?;
        let root = pkl.trim_end_matches("data.pkl").to_string();
        if let Ok(e) = zip.by_name(&format!("{root}byteorder")) {
            let mut s = String::new();
            e.take(16).read_to_string(&mut s)?;
            if s.trim() == "big" {
                bail!("the checkpoint was saved on a big-endian machine");
            }
        }
        let mut data = Vec::new();
        zip.by_name(&pkl)?.take(MAX_PICKLE + 1).read_to_end(&mut data)?;
        if data.len() as u64 > MAX_PICKLE {
            bail!("the checkpoint's index is too large");
        }
        let mut vm = Vm::default();
        let V::Dict(mut at) = vm.run(&data)? else { bail!("the checkpoint holds no weights") };
        // the weights themselves, or a training checkpoint around them
        for key in ["state_dict", "state", "model"] {
            if let Some(V::Dict(i)) = vm.get(at, key) {
                at = *i;
                break;
            }
        }
        let tensors = vm.boxes[at]
            .iter()
            .filter_map(|(k, v)| match (k, v) {
                (V::Str(k), V::Tensor(t)) => Some((k.strip_prefix("module.").unwrap_or(k).to_string(), (**t).clone())),
                _ => None,
            })
            .collect::<Vec<_>>();
        if tensors.is_empty() {
            bail!("the checkpoint holds no weights");
        }
        Ok(Self { zip, root, tensors })
    }

    /// A tensor's numbers as float32.
    pub fn read(&mut self, t: &Tensor) -> Result<Vec<f32>> {
        let size = t.num.size();
        if t.num == Num::Other {
            bail!("a weight isn't a floating point number");
        }
        let len = t.shape.iter().try_fold(1usize, |a, n| a.checked_mul(*n)).filter(|n| (*n as u64) * 4 <= MAX_TENSOR).ok_or_else(|| anyhow!("a tensor is too large"))?;
        // the last number it needs
        let last = t.shape.iter().zip(&t.stride).try_fold(t.offset, |a, (n, s)| a.checked_add(n.saturating_sub(1).checked_mul(*s)?)).ok_or_else(|| anyhow!("the checkpoint is damaged"))?;
        let e = self.zip.by_name(&format!("{}data/{}", self.root, t.storage)).with_context(|| "the checkpoint is damaged")?;
        if len > 0 && (last as u64 + 1).checked_mul(size as u64).is_none_or(|n| n > e.size()) || e.size() > MAX_TENSOR {
            bail!("the checkpoint is damaged");
        }
        let mut raw = Vec::with_capacity(e.size() as usize);
        e.take(MAX_TENSOR).read_to_end(&mut raw)?;
        if len > 0 && raw.len() < (last + 1) * size {
            bail!("the checkpoint is cut short");
        }
        let one = |i: usize| -> f32 {
            let b = &raw[i * size..(i + 1) * size];
            match t.num {
                Num::F16 => half::f16::from_le_bytes([b[0], b[1]]).to_f32(),
                Num::Bf16 => half::bf16::from_le_bytes([b[0], b[1]]).to_f32(),
                Num::F32 => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
                _ => f64::from_le_bytes(b.try_into().expect("8 bytes")) as f32,
            }
        };
        if t.contiguous() {
            return Ok((t.offset..t.offset + len).map(one).collect());
        }
        let mut out = Vec::with_capacity(len);
        let mut at = vec![0usize; t.shape.len()];
        for _ in 0..len {
            out.push(one(t.offset + at.iter().zip(&t.stride).map(|(a, s)| a * s).sum::<usize>()));
            for d in (0..at.len()).rev() {
                at[d] += 1;
                if at[d] < t.shape[d] {
                    break;
                }
                at[d] = 0;
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::io::Write;

    fn text(p: &mut Vec<u8>, s: &str) {
        p.push(b'X');
        p.extend((s.len() as u32).to_le_bytes());
        p.extend(s.as_bytes());
    }

    fn ints(p: &mut Vec<u8>, v: &[usize]) {
        p.push(b'(');
        for x in v {
            p.push(b'J');
            p.extend((*x as u32).to_le_bytes());
        }
        p.push(b't');
    }

    /// Writes a checkpoint as torch.save does (float32), for the tests here and next door.
    pub fn write(path: &Path, tensors: &[(&str, &[usize], Vec<f32>)], around: Option<&str>) {
        let mut p = vec![0x80, 2];
        if let Some(a) = around {
            p.push(b'}');
            text(&mut p, a);
        }
        p.extend(b"ccollections\nOrderedDict\n)R(");
        for (i, (name, shape, _)) in tensors.iter().enumerate() {
            text(&mut p, name);
            p.extend(b"ctorch._utils\n_rebuild_tensor_v2\n((");
            text(&mut p, "storage");
            p.extend(b"ctorch\nFloatStorage\n");
            text(&mut p, &i.to_string());
            text(&mut p, "cpu");
            p.extend(b"K\x01tQK\x00");
            ints(&mut p, shape);
            let stride: Vec<usize> = (0..shape.len()).map(|d| shape[d + 1..].iter().product()).collect();
            ints(&mut p, &stride);
            p.extend(b"\x89NtR");
        }
        p.push(b'u');
        if around.is_some() {
            p.push(b's');
        }
        p.push(b'.');
        let mut z = zip::ZipWriter::new(File::create(path).unwrap());
        let o = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        z.start_file("model/data.pkl", o).unwrap();
        z.write_all(&p).unwrap();
        for (i, (_, _, v)) in tensors.iter().enumerate() {
            z.start_file(format!("model/data/{i}"), o).unwrap();
            z.write_all(&v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>()).unwrap();
        }
        z.finish().unwrap();
    }

    #[test]
    fn reads_a_state_dict() {
        let f = crate::video::TempFile::new("karvus_ckpt", "ckpt").unwrap();
        for around in [None, Some("state_dict")] {
            write(&f.0, &[("module.a.weight", &[2, 3], vec![1.0, 2.0, 3.0, 4.0, 5.0, 6.0]), ("b", &[1], vec![-0.5])], around);
            let mut c = Checkpoint::open(&f.0).unwrap();
            assert_eq!(c.tensors.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(), ["a.weight", "b"]);
            let mut t = c.tensors[0].1.clone();
            assert_eq!(c.read(&t).unwrap(), [1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
            // the same storage seen turned on its side
            (t.shape, t.stride) = (vec![3, 2], vec![1, 3]);
            assert_eq!(c.read(&t).unwrap(), [1.0, 4.0, 2.0, 5.0, 3.0, 6.0]);
            // more than there is
            t.offset = 1;
            assert!(c.read(&t).is_err());
            (t.shape, t.stride) = (vec![usize::MAX, 2], vec![usize::MAX, 9]);
            assert!(c.read(&t).is_err());
        }
    }

    /// A pickle that would run a program when Python loads it does nothing, and damaged ones
    /// are errors.
    #[test]
    fn nothing_is_run() {
        let evil = b"\x80\x02}X\x01\x00\x00\x00acposix\nsystem\nX\x04\x00\x00\x00true\x85Rs.";
        let mut vm = Vm::default();
        let V::Dict(i) = vm.run(evil).unwrap() else { panic!() };
        assert!(matches!(vm.get(i, "a"), Some(V::Opaque)));
        for cut in 0..evil.len() {
            assert!(Vm::default().run(&evil[..cut]).is_err(), "cut at {cut}");
        }
        for bad in [&b"t."[..], b"u.", b"s.", b"R.", b"h\x05.", b"(0.", b"\x8d\xff\xff\xff\xff\xff\xff\xff\xffa.", b"}(NNNu."] {
            assert!(Vm::default().run(bad).is_err(), "{bad:?}");
        }
    }
}
