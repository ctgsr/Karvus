//! Archives, .zip and .tar.gz: writing one (whole or not at all), and unpacking one that may
//! come from anyone. What goes into a project's is in `daw::file::pack`.

use crate::audio::{save_wav, AudioBuf, SampleMeta, WavFormat};
use crate::collab::blobs::unique;
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Arc;

/// Files in one archive that is unpacked, and how deep its folders go.
const MAX_FILES: usize = 200_000;
const MAX_DEPTH: usize = 32;
/// An archive may always unpack to this much, and to more only up to `MAX_RATIO` times its size.
const FREE_BYTES: u64 = 8 << 30;
const MAX_RATIO: u64 = 100;
/// The most a .tar.gz may unpack to between two files: headers and long names, which the
/// reader keeps in memory.
const MAX_BETWEEN: u64 = 1 << 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Format {
    #[default]
    Zip,
    TarGz,
}

impl Format {
    pub const ALL: [Format; 2] = [Format::Zip, Format::TarGz];
    pub fn label(self) -> &'static str {
        match self {
            Format::Zip => "ZIP (.zip)",
            Format::TarGz => "tar.gz (.tar.gz)",
        }
    }
    pub fn ext(self) -> &'static str {
        match self {
            Format::Zip => "zip",
            Format::TarGz => "tar.gz",
        }
    }
    /// The endings a file dialog looks for.
    pub fn endings(self) -> &'static [&'static str] {
        match self {
            Format::Zip => &["zip"],
            Format::TarGz => &["tar.gz", "tgz"],
        }
    }
    /// What a file is by its name, and the name without that ending.
    fn split(p: &Path) -> Option<(Format, String)> {
        let n = p.file_name()?.to_str()?;
        Self::ALL.into_iter().find_map(|f| {
            f.endings().iter().find_map(|e| {
                let at = n.len().checked_sub(e.len() + 1).filter(|i| *i > 0)?;
                let end = n.get(at..)?.strip_prefix('.')?;
                end.eq_ignore_ascii_case(e).then(|| (f, n[..at].to_string()))
            })
        })
    }
    pub fn of(p: &Path) -> Option<Format> {
        Some(Self::split(p)?.0)
    }
}

/// Ask where to save an archive; the format of the settings comes first, the ending decides.
pub fn ask(title: &str, name: &str, then: impl FnOnce(&mut crate::app::App, PathBuf) + 'static) {
    let first = crate::settings::get().archive;
    let mut d = crate::ui::dialog::FileDialog::new().set_title(title).set_file_name(format!("{name}.{}", first.ext()));
    for f in [first].into_iter().chain(Format::ALL.into_iter().filter(|f| *f != first)) {
        d = d.add_filter(f.label(), f.endings());
    }
    d.save_then(move |app, p| then(app, named(p, first)));
}

/// `p` if it is named like an archive, else with the ending of `f` (a name nobody was asked
/// about is a new one).
fn named(p: PathBuf, f: Format) -> PathBuf {
    if Format::of(&p).is_some() {
        return p;
    }
    let stem = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    (1..).map(|i| p.with_file_name(if i == 1 { format!("{stem}.{}", f.ext()) } else { format!("{stem} ({i}).{}", f.ext()) })).find(|p| !p.exists()).unwrap()
}

/// How far some work is, and whether it should stop.
#[derive(Default)]
pub struct Progress {
    done: AtomicU64,
    total: AtomicU64,
    stop: AtomicBool,
}

impl Progress {
    pub fn expect(&self, total: u64) {
        self.total.store(total, Ordering::Relaxed);
    }
    pub fn step(&self, n: u64) -> Result<()> {
        self.done.fetch_add(n, Ordering::Relaxed);
        if self.stop.load(Ordering::Relaxed) {
            bail!("cancelled");
        }
        Ok(())
    }
    pub fn fraction(&self) -> f32 {
        let t = self.total.load(Ordering::Relaxed).max(1);
        (self.done.load(Ordering::Relaxed) as f64 / t as f64).min(1.0) as f32
    }
    pub fn cancel(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Work on a thread. Dropped, it stops.
pub struct Job<T> {
    pub path: PathBuf,
    pub progress: Arc<Progress>,
    rx: Receiver<Result<T>>,
}

impl<T: Send + 'static> Job<T> {
    pub fn start(path: &Path, work: impl FnOnce(&Progress) -> Result<T> + Send + 'static) -> Self {
        let (tx, rx) = std::sync::mpsc::channel();
        let progress = Arc::new(Progress::default());
        let p = progress.clone();
        std::thread::spawn(move || {
            let _ = tx.send(work(&p));
        });
        Self { path: path.to_path_buf(), progress, rx }
    }
    /// The result, once it is there.
    pub fn poll(&self) -> Option<Result<T>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(anyhow!("the work stopped"))),
        }
    }
}

impl<T> Drop for Job<T> {
    fn drop(&mut self) {
        self.progress.cancel();
    }
}

/// Counts what goes through, and ends when the work is cancelled.
struct Watched<'a, R> {
    r: R,
    n: u64,
    /// Count it as progress.
    counts: bool,
    p: &'a Progress,
}

impl<R: Read> Read for Watched<'_, R> {
    fn read(&mut self, b: &mut [u8]) -> std::io::Result<usize> {
        let n = self.r.read(b)?;
        self.n += n as u64;
        self.p.step(if self.counts { n as u64 } else { 0 }).map_err(std::io::Error::other)?;
        Ok(n)
    }
}

enum Kind {
    Zip(zip::ZipWriter<BufWriter<File>>),
    TarGz(tar::Builder<flate2::write::GzEncoder<BufWriter<File>>>),
}

/// An archive being written: under another name until `finish`, so that what was there before
/// stays until the new one is whole.
pub struct Out<'a> {
    kind: Option<Kind>,
    part: PathBuf,
    to: PathBuf,
    p: &'a Progress,
}

/// (sound, pictures and video are packed already: trying again only takes time)
fn is_dense(name: &str) -> bool {
    let e = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    ["mp3", "flac", "ogg", "opus", "m4a", "mp4", "mkv", "webm", "mov", "avi", "m4v", "flv", "wmv", "mpg", "mpeg", "png", "jpg", "jpeg", "webp", "gif", "sf3"].contains(&e.as_str())
}

impl<'a> Out<'a> {
    pub fn create(to: &Path, p: &'a Progress) -> Result<Self> {
        let f = Format::of(to).ok_or_else(|| anyhow!("{} is not a .zip or .tar.gz file", to.display()))?;
        crate::video::local_output(to)?;
        if to.is_dir() {
            bail!("{} is a folder", to.display());
        }
        let name = to.file_name().context("no file name")?.to_string_lossy();
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_nanos());
        let part = to.with_file_name(format!(".{:.80}.{}-{nanos:x}.part", name, std::process::id()));
        let w = BufWriter::new(File::create_new(&part).with_context(|| format!("writing {}", to.display()))?);
        let kind = match f {
            Format::Zip => Kind::Zip(zip::ZipWriter::new(w)),
            Format::TarGz => Kind::TarGz(tar::Builder::new(flate2::write::GzEncoder::new(w, flate2::Compression::fast()))),
        };
        Ok(Self { kind: Some(kind), part, to: to.to_path_buf(), p })
    }

    fn put(&mut self, name: &str, r: impl Read, size: u64, counts: bool) -> Result<()> {
        let mut r = Watched { r: r.take(size), n: 0, counts, p: self.p };
        match self.kind.as_mut().context("the archive is closed")? {
            Kind::Zip(z) => {
                let o = zip::write::SimpleFileOptions::default().large_file(size > 3 << 30);
                let o = if is_dense(name) { o.compression_method(zip::CompressionMethod::Stored) } else { o.compression_method(zip::CompressionMethod::Deflated).compression_level(Some(1)) };
                z.start_file(name, o)?;
                std::io::copy(&mut r, z)?;
            }
            Kind::TarGz(t) => {
                let mut h = tar::Header::new_gnu();
                h.set_size(size);
                h.set_mode(0o644);
                h.set_mtime(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_secs()));
                t.append_data(&mut h, name, &mut r)?;
            }
        }
        if r.n != size {
            bail!("{name} changed while it was read");
        }
        Ok(())
    }

    pub fn bytes(&mut self, name: &str, b: &[u8]) -> Result<()> {
        self.put(name, b, b.len() as u64, true)
    }

    pub fn file(&mut self, name: &str, from: &Path) -> Result<()> {
        let f = File::open(from).with_context(|| format!("reading {}", from.display()))?;
        let size = f.metadata()?.len();
        self.put(name, f, size, true).with_context(|| format!("packing {}", from.display()))
    }

    /// The same for a caller with a measure of its own.
    pub fn file_uncounted(&mut self, name: &str, from: &Path) -> Result<()> {
        let f = File::open(from).with_context(|| format!("reading {}", from.display()))?;
        let size = f.metadata()?.len();
        self.put(name, f, size, false)
    }

    /// `counts`: its bytes are progress (else the caller has a measure of its own).
    pub fn wav(&mut self, name: &str, buf: &AudioBuf, fmt: WavFormat, meta: &SampleMeta, counts: bool) -> Result<()> {
        self.p.step(0)?;
        let tmp = crate::video::TempFile::new("karvus_archive", "wav")?;
        save_wav(&tmp.0, buf, fmt, meta)?;
        let f = File::open(&tmp.0)?;
        let size = f.metadata()?.len();
        self.put(name, f, size, counts)
    }

    pub fn finish(mut self) -> Result<()> {
        self.p.step(0)?;
        let f = match self.kind.take().context("the archive is closed")? {
            Kind::Zip(z) => z.finish()?,
            Kind::TarGz(t) => t.into_inner()?.finish()?,
        };
        f.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        std::fs::rename(&self.part, &self.to).with_context(|| format!("writing {}", self.to.display()))
    }
}

impl Drop for Out<'_> {
    fn drop(&mut self) {
        // (closed first: Windows doesn't delete open files. Nothing is there after `finish`)
        self.kind = None;
        let _ = std::fs::remove_file(&self.part);
    }
}

/// Where a file of an archive goes, below the folder it is unpacked into.
fn inside(name: &str) -> Option<PathBuf> {
    let bad = |c: char| c == '\\' || c == ':' || c.is_control();
    if name.starts_with('/') || name.contains(bad) {
        return None;
    }
    let parts: Vec<&str> = name.split('/').filter(|p| !p.is_empty() && *p != ".").collect();
    (!parts.is_empty() && parts.len() <= MAX_DEPTH && !parts.contains(&"..")).then(|| parts.iter().collect())
}

/// A folder being unpacked into, deleted unless all went well.
struct Room {
    dir: PathBuf,
    files: usize,
    bytes: u64,
    most: u64,
}

impl Room {
    fn put(&mut self, name: &str, r: impl Read, p: &Progress, counts: bool) -> Result<()> {
        let to = self.dir.join(inside(name).ok_or_else(|| anyhow!("it has a file with a name that isn't allowed: {name:?}"))?);
        self.files += 1;
        if self.files > MAX_FILES {
            bail!("it has too many files");
        }
        std::fs::create_dir_all(to.parent().context("no folder")?)?;
        // (new: two files of one name, or a name that is a folder, are an error)
        let mut f = File::create_new(&to).with_context(|| format!("writing {name}"))?;
        let left = self.most - self.bytes;
        let mut r = Watched { r: r.take(left + 1), n: 0, counts, p };
        std::io::copy(&mut r, &mut f)?;
        if r.n > left {
            bail!("it unpacks to far more than an archive of its size should");
        }
        self.bytes += r.n;
        f.flush()?;
        Ok(())
    }
}

impl Drop for Room {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Gives no more than `left` bytes, then an error.
struct Rationed<R> {
    r: R,
    left: std::rc::Rc<std::cell::Cell<u64>>,
}

impl<R: Read> Read for Rationed<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let most = (buf.len() as u64).min(self.left.get()) as usize;
        if most == 0 && !buf.is_empty() {
            return Err(std::io::Error::other("too much in it that is not a file"));
        }
        let n = self.r.read(&mut buf[..most])?;
        self.left.set(self.left.get() - n as u64);
        Ok(n)
    }
}

/// Unpack `path` into a new folder in `into`, and say which. Nothing is left when it fails.
pub fn unpack(path: &Path, into: &Path, p: &Progress) -> Result<PathBuf> {
    let (format, stem) = Format::split(path).ok_or_else(|| anyhow!("{} is not a .zip or .tar.gz file", path.display()))?;
    let f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let size = f.metadata()?.len();
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t| t.as_nanos());
    let dir = into.join(format!(".karvus-{}-{nanos:x}.unpacking", std::process::id()));
    std::fs::create_dir(&dir).with_context(|| format!("writing to {}", into.display()))?;
    let mut room = Room { dir, files: 0, bytes: 0, most: FREE_BYTES.max(size.saturating_mul(MAX_RATIO)) };
    match format {
        Format::Zip => {
            let mut z = zip::ZipArchive::new(BufReader::new(f)).context("not a ZIP archive, or a damaged one")?;
            let mut total = 0u64;
            for i in 0..z.len() {
                total = total.saturating_add(z.by_index_raw(i)?.size());
            }
            p.expect(total);
            for i in 0..z.len() {
                let e = z.by_index(i)?;
                if e.is_dir() {
                    continue;
                }
                if e.is_symlink() {
                    bail!("it has links in it");
                }
                let name = e.name().context("a file name that can't be read")?.to_string();
                room.put(&name, e, p, true)?;
            }
        }
        Format::TarGz => {
            p.expect(size);
            let r = Watched { r: BufReader::new(f), n: 0, counts: true, p };
            let left = std::rc::Rc::new(std::cell::Cell::new(0));
            let mut t = tar::Archive::new(Rationed { r: flate2::read::MultiGzDecoder::new(r), left: left.clone() });
            let mut all = t.entries()?;
            let mut count = 0;
            loop {
                left.set(MAX_BETWEEN);
                let Some(e) = all.next() else { break };
                let e = e.context("not a tar.gz archive, or a damaged one")?;
                count += 1;
                if count > MAX_FILES {
                    bail!("it has too many files in it");
                }
                use tar::EntryType as T;
                match e.header().entry_type() {
                    T::Regular | T::Continuous | T::GNUSparse => {}
                    T::Directory | T::XGlobalHeader => continue,
                    _ => bail!("it has links or devices in it"),
                }
                let name = std::str::from_utf8(&e.path_bytes()).context("a file name that can't be read")?.to_string();
                // the file itself: `Room` counts it
                left.set(u64::MAX);
                room.put(&name, e, p, false)?;
            }
        }
    }
    p.step(0)?;
    // a folder around everything is the one wanted
    let mut top = std::fs::read_dir(&room.dir)?.flatten();
    let (from, name) = match (top.next(), top.next()) {
        (None, _) => bail!("it is empty"),
        (Some(e), None) if e.file_type()?.is_dir() => (e.path(), e.file_name().to_string_lossy().into_owned()),
        _ => (room.dir.clone(), stem),
    };
    let to = (1..).map(|i| into.join(if i == 1 { name.clone() } else { format!("{name} ({i})") })).find(|p| std::fs::symlink_metadata(p).is_err()).unwrap();
    std::fs::rename(&from, &to).with_context(|| format!("writing {}", to.display()))?;
    Ok(to)
}

/// A free name in `dir` for a file that would be called `name`.
pub fn free(dir: &Path, name: &str) -> PathBuf {
    dir.join(unique(name, |n| std::fs::symlink_metadata(dir.join(n)).is_ok()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("karvus_archive_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("out")).unwrap();
        d
    }
    fn names(d: &Path) -> Vec<String> {
        let mut v: Vec<_> = std::fs::read_dir(d).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn formats_by_name() {
        for (n, f) in [("a.zip", Some(Format::Zip)), ("A.ZIP", Some(Format::Zip)), ("my.song.tar.gz", Some(Format::TarGz)), ("x.tgz", Some(Format::TarGz)), ("x.gz", None), (".zip", None), ("zip", None), ("é.zip", Some(Format::Zip)), ("日本", None)] {
            assert_eq!(Format::of(Path::new(n)), f, "{n}");
        }
        assert_eq!(named("/none/my.song".into(), Format::TarGz), Path::new("/none/my.song.tar.gz"));
        assert_eq!(named("/none/x.zip".into(), Format::TarGz), Path::new("/none/x.zip"));
        let d = scratch("named");
        std::fs::write(d.join("a.zip"), b"mine").unwrap();
        assert_eq!(named(d.join("a"), Format::Zip), d.join("a (2).zip"));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn there_and_back() {
        let d = scratch("round");
        let long = format!("Söng/{}/{}.bin", "f".repeat(120), "n".repeat(120));
        let big: Vec<u8> = (0..300_000u32).map(|i| (i * i >> 7) as u8).collect();
        std::fs::write(d.join("v.mp4"), &big).unwrap();
        for f in Format::ALL {
            let a = d.join(format!("Pack.{}", f.ext()));
            std::fs::write(&a, b"the old one").unwrap();
            let p = Progress::default();
            p.expect(5 + big.len() as u64);
            let mut o = Out::create(&a, &p).unwrap();
            o.bytes("Söng/a.txt", b"hello").unwrap();
            o.file(&long, &d.join("v.mp4")).unwrap();
            o.wav("Söng/t.wav", &AudioBuf::from_channels(vec![vec![0.5; 100]], 44_100), WavFormat::Pcm24, &Default::default(), false).unwrap();
            assert_eq!(std::fs::read(&a).unwrap(), b"the old one", "until it is whole");
            o.finish().unwrap();
            assert_eq!(p.fraction(), 1.0);
            let one = unpack(&a, &d.join("out"), &Progress::default()).unwrap();
            assert_eq!(std::fs::read(one.join("a.txt")).unwrap(), b"hello");
            assert_eq!(std::fs::read(d.join("out").join(&long)).unwrap(), big);
            assert_eq!(crate::audio::load_file(&one.join("t.wav")).unwrap().0.len(), 100);
            // again: beside the first
            let two = unpack(&a, &d.join("out"), &Progress::default()).unwrap();
            assert_eq!((one.file_name().unwrap().to_str(), two.file_name().unwrap().to_str()), (Some("Söng"), Some("Söng (2)")));
            assert_eq!(names(&d.join("out")).len(), 2);
            std::fs::remove_dir_all(d.join("out")).unwrap();
            std::fs::create_dir(d.join("out")).unwrap();
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn nothing_half_done() {
        let d = scratch("half");
        for f in Format::ALL {
            let a = d.join(format!("a.{}", f.ext()));
            let p = Progress::default();
            let mut o = Out::create(&a, &p).unwrap();
            o.bytes("x/a", b"a").unwrap();
            p.cancel();
            assert!(o.bytes("x/b", b"b").is_err());
            drop(o);
            assert_eq!(names(&d), ["out"]);
            // unpacking, cancelled or damaged
            let p = Progress::default();
            let mut o = Out::create(&a, &p).unwrap();
            o.bytes("x/a", &[7; 9000]).unwrap();
            o.finish().unwrap();
            let c = Progress::default();
            c.cancel();
            assert!(unpack(&a, &d.join("out"), &c).is_err());
            let b = std::fs::read(&a).unwrap();
            std::fs::write(&a, &b[..b.len() / 2]).unwrap();
            assert!(unpack(&a, &d.join("out"), &Progress::default()).is_err());
            assert!(names(&d.join("out")).is_empty());
            std::fs::remove_file(&a).unwrap();
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Archives come from anyone: nothing gets out of the folder.
    #[test]
    fn nothing_leaves_the_folder() {
        for n in ["../x", "a/../../x", "/etc/x", "C:/x", "a\\..\\x", "", "..", "a\nb"] {
            assert_eq!(inside(n), None, "{n:?}");
        }
        assert_eq!(inside("./a//b.wav"), Some(PathBuf::from("a/b.wav")));
        let d = scratch("out_of");
        let into = d.join("out");
        // zip: a name that climbs, the same name twice in another way
        for list in [&["ok", "../evil"][..], &["a/b", "a//b"]] {
            let a = d.join("e.zip");
            let mut z = zip::ZipWriter::new(File::create(&a).unwrap());
            for n in list {
                z.start_file(*n, zip::write::SimpleFileOptions::default()).unwrap();
                z.write_all(b"x").unwrap();
            }
            z.finish().unwrap();
            assert!(unpack(&a, &into, &Progress::default()).is_err(), "{list:?}");
        }
        let a = d.join("l.zip");
        let mut z = zip::ZipWriter::new(File::create(&a).unwrap());
        z.add_symlink("in", "..", zip::write::SimpleFileOptions::default()).unwrap();
        z.finish().unwrap();
        assert!(unpack(&a, &into, &Progress::default()).is_err());
        // tar: a link, then a file through it
        let a = d.join("e.tar.gz");
        let mut t = tar::Builder::new(flate2::write::GzEncoder::new(File::create(&a).unwrap(), Default::default()));
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        t.append_link(&mut h, "in", "..").unwrap();
        let mut h = tar::Header::new_gnu();
        h.set_size(1);
        t.append_data(&mut h, "in/evil", &b"x"[..]).unwrap();
        t.into_inner().unwrap().finish().unwrap();
        assert!(unpack(&a, &into, &Progress::default()).is_err());
        assert!(names(&into).is_empty() && !d.join("evil").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn bombs_are_noticed() {
        let d = scratch("bomb");
        let mut r = Room { dir: d.join("out"), files: 0, bytes: 0, most: 100 };
        r.put("a", std::io::repeat(0).take(60), &Progress::default(), true).unwrap();
        assert!(r.put("b", std::io::repeat(0), &Progress::default(), true).is_err());
        drop(r);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Long names, extended headers and folders that unpack to far more than they should.
    #[test]
    fn bombs_between_files_are_noticed() {
        use tar::EntryType as T;
        let d = scratch("between");
        let a = d.join("a.tar.gz");
        for (kind, size, ok) in [(T::GNULongName, 300, true), (T::GNULongName, 8 << 20, false), (T::XHeader, 8 << 20, false), (T::XGlobalHeader, 8 << 20, false), (T::Directory, 8 << 20, false)] {
            let gz = flate2::write::GzEncoder::new(File::create(&a).unwrap(), flate2::Compression::fast());
            let mut b = tar::Builder::new(gz);
            for (kind, name, size) in [(kind, "x", size), (T::Regular, "f", 4)] {
                let mut h = tar::Header::new_gnu();
                h.set_entry_type(kind);
                h.set_path(name).unwrap();
                h.set_size(size);
                h.set_cksum();
                b.append(&h, std::io::repeat(b'n').take(size)).unwrap();
            }
            b.into_inner().unwrap().finish().unwrap();
            // the long name is one no file system takes, so only what is said tells them apart
            let said = format!("{:#}", unpack(&a, &d.join("out"), &Progress::default()).err().unwrap_or_else(|| anyhow!("fine")));
            assert_eq!(said.contains("not a file"), !ok, "{kind:?} {size}: {said}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }
}
