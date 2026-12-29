//! Folders someone lets the others look into. A request names a folder by its number and an
//! entry by the names on the way down, never by a path. Everything is opened step by step
//! without following links, so nothing outside the folder can be reached.

use super::blobs;
use super::proto::{Entry, MAX_ENTRIES};
use anyhow::{bail, Context, Result};
use std::fs::File;
use std::path::{Path, PathBuf};

const MAX_DEPTH: usize = 24;

/// Folders that would give away too much.
pub fn may_share(p: &Path) -> Result<PathBuf> {
    if crate::platform::is_network_path(p) {
        bail!("Folders on other computers can't be shared");
    }
    let p = crate::platform::canonicalize(p).context("That folder can't be opened")?;
    if !crate::platform::stat(&p)?.is_dir() {
        bail!("Choose a folder");
    }
    let real = |p: PathBuf| crate::platform::canonicalize(&p).unwrap_or(p);
    let home = real(crate::platform::home());
    if p.parent().is_none() || home.starts_with(&p) {
        bail!("That would share your whole home folder or drive. Choose a folder inside it");
    }
    let own = [crate::platform::config_base(), crate::platform::data_base(), crate::platform::cache_base(), crate::platform::runtime_dir()].map(real);
    if own.iter().any(|o| p.starts_with(o) || o.starts_with(&p)) {
        bail!("Settings folders can't be shared: keys and passwords can be in them");
    }
    let from = if p.starts_with(&home) { p.strip_prefix(&home).unwrap_or(&p) } else { &p };
    if from.components().any(|c| c.as_os_str().to_string_lossy().starts_with('.')) {
        bail!("Hidden folders can't be shared: keys and passwords can be in them");
    }
    #[cfg(unix)]
    if ["/etc", "/proc", "/sys", "/dev", "/run", "/boot", "/root", "/var/lib"].iter().any(|s| p.starts_with(s)) {
        bail!("System folders can't be shared");
    }
    #[cfg(windows)]
    for v in ["SystemRoot", "ProgramFiles", "ProgramFiles(x86)", "ProgramData"] {
        if std::env::var_os(v).is_some_and(|s| p.starts_with(real(PathBuf::from(s)))) {
            bail!("System folders can't be shared");
        }
    }
    Ok(p)
}

/// A single name: nothing that means another place, on any system.
fn is_plain(n: &str) -> bool {
    let stem = n.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || (stem.chars().count() == 4 && (stem.starts_with("COM") || stem.starts_with("LPT")));
    !(n.is_empty() || n.len() > 255 || n.starts_with('.') || n.ends_with(['.', ' ']) || n.contains(['/', '\\', ':', '\0']) || n.chars().any(char::is_control) || device)
}

fn check(at: &[String]) -> Result<()> {
    if at.len() > MAX_DEPTH || !at.iter().all(|n| is_plain(n)) {
        bail!("no such file");
    }
    Ok(())
}

#[cfg(unix)]
mod os {
    use super::*;
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::OpenOptionsExt;

    /// Open what `at` names below `root`, one step at a time, no step being a link.
    pub fn open(root: &Path, at: &[String]) -> std::io::Result<File> {
        let dir = libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        let mut f = std::fs::OpenOptions::new().read(true).custom_flags(dir).open(root)?;
        for (i, n) in at.iter().enumerate() {
            let c = CString::new(n.as_str())?;
            let last = i + 1 == at.len();
            // (not waiting for the other end of a pipe)
            let flags = if last { libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK } else { libc::O_RDONLY | dir };
            // SAFETY: `f` is open, `c` ends in 0, and the new descriptor is owned by one `File`.
            let fd = unsafe { libc::openat(f.as_raw_fd(), c.as_ptr(), flags) };
            if fd < 0 {
                return Err(std::io::Error::last_os_error());
            }
            f = unsafe { File::from_raw_fd(fd) };
        }
        Ok(f)
    }

    /// Where an open folder can be listed.
    pub fn list_path(f: &File, _: &Path) -> PathBuf {
        #[cfg(target_os = "linux")]
        return PathBuf::from(format!("/proc/self/fd/{}", f.as_raw_fd()));
        #[cfg(not(target_os = "linux"))]
        return PathBuf::from(format!("/dev/fd/{}", f.as_raw_fd()));
    }

    pub fn is_link(_: &std::fs::Metadata) -> bool {
        false
    }
}

#[cfg(windows)]
mod os {
    use super::*;
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{GetFinalPathNameByHandleW, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT};

    /// Where an open file really is.
    fn place(f: &File) -> std::io::Result<PathBuf> {
        use std::os::windows::ffi::OsStringExt;
        let mut b = vec![0u16; 33000];
        // SAFETY: the handle is open and the buffer is as long as said.
        let n = unsafe { GetFinalPathNameByHandleW(f.as_raw_handle() as _, b.as_mut_ptr(), b.len() as u32, 0) } as usize;
        if n == 0 || n >= b.len() {
            return Err(std::io::Error::last_os_error());
        }
        Ok(PathBuf::from(std::ffi::OsString::from_wide(&b[..n])))
    }

    fn one(p: &Path) -> std::io::Result<File> {
        let f = std::fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).open(p)?;
        if is_link(&f.metadata()?) {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        Ok(f)
    }

    /// Open what `at` names below `root`, and make sure that is where it is.
    pub fn open(root: &Path, at: &[String]) -> std::io::Result<File> {
        let base = place(&one(root)?)?;
        let mut p = root.to_path_buf();
        let mut f = one(&p)?;
        for n in at {
            p.push(n);
            f = one(&p)?;
        }
        if !place(&f)?.starts_with(&base) {
            return Err(std::io::ErrorKind::PermissionDenied.into());
        }
        Ok(f)
    }

    pub fn list_path(_: &File, p: &Path) -> PathBuf {
        p.to_path_buf()
    }

    pub fn is_link(m: &std::fs::Metadata) -> bool {
        m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
}

/// What others see in a folder: folders and media files, without links and hidden ones.
pub fn look(root: &Path, at: &[String]) -> Result<Vec<Entry>> {
    check(at)?;
    let f = os::open(root, at).ok().filter(|f| f.metadata().is_ok_and(|m| m.is_dir())).context("no such folder")?;
    let path = at.iter().fold(root.to_path_buf(), |p, n| p.join(n));
    let mut v = Vec::new();
    for e in std::fs::read_dir(os::list_path(&f, &path))?.flatten().take(MAX_ENTRIES * 4) {
        let Ok(name) = e.file_name().into_string() else { continue };
        // (of the entry itself, not of what a link points at)
        let Ok(m) = e.metadata() else { continue };
        if !is_plain(&name) || crate::platform::is_hidden(&e) || m.file_type().is_symlink() || os::is_link(&m) {
            continue;
        }
        if m.is_dir() || (m.is_file() && blobs::is_shareable(Path::new(&name))) {
            v.push(Entry { name, dir: m.is_dir(), size: if m.is_dir() { 0 } else { m.len() } });
        }
        if v.len() >= MAX_ENTRIES {
            break;
        }
    }
    v.sort_by(|a, b| b.dir.cmp(&a.dir).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    Ok(v)
}

/// Open a file for someone else, and its size.
pub fn fetch(root: &Path, at: &[String], max: u64) -> Result<(File, u64)> {
    use std::io::{Read, Seek};
    check(at)?;
    let name = at.last().context("no such file")?;
    let p = Path::new(name);
    if !blobs::is_shareable(p) {
        bail!("no such file");
    }
    let mut f = os::open(root, at).ok().context("no such file")?;
    let m = f.metadata()?;
    if !m.is_file() || m.len() > max {
        bail!("{}", if m.is_file() { "the file is too big" } else { "no such file" });
    }
    let mut head = Vec::new();
    (&mut f).take(512).read_to_end(&mut head)?;
    f.rewind()?;
    if !blobs::is_what_it_says(&p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase(), &head) {
        bail!("no such file");
    }
    Ok((f, m.len()))
}

/// How many files others will see (up to `most`), for the question before sharing.
pub fn count(root: &Path, most: usize) -> usize {
    let (mut n, mut todo) = (0, vec![Vec::<String>::new()]);
    while let Some(at) = todo.pop() {
        for e in look(root, &at).unwrap_or_default() {
            if e.dir {
                let mut a = at.clone();
                a.push(e.name);
                todo.push(a);
            } else {
                n += 1;
            }
            if n >= most || todo.len() > 20_000 {
                return n;
            }
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(at: &[&str]) -> Vec<String> {
        at.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn only_media_below_the_folder() {
        let dir = std::env::temp_dir().join(format!("karvus_folders_{}", std::process::id()));
        let root = dir.join("samples");
        std::fs::create_dir_all(root.join("drums/deep")).unwrap();
        std::fs::create_dir_all(root.join(".git")).unwrap();
        let wav = b"RIFF\x04\0\0\0WAVEfmt ";
        for f in ["samples/kick.wav", "samples/drums/snare.WAV", "samples/.hidden.wav", "secret.wav", "samples/drums/deep/x.wav"] {
            std::fs::write(dir.join(f), wav).unwrap();
        }
        std::fs::write(root.join("notes.txt"), "hi").unwrap();
        std::fs::write(root.join("fake.wav"), "-----BEGIN PRIVATE KEY-----").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(dir.join("secret.wav"), root.join("link.wav")).unwrap();
            symlink(&dir, root.join("up")).unwrap();
        }
        let names: Vec<String> = look(&root, &[]).unwrap().into_iter().map(|e| e.name).collect();
        assert_eq!(names, ["drums", "fake.wav", "kick.wav"]);
        assert_eq!(count(&root, 100), 4);
        assert!(fetch(&root, &s(&["kick.wav"]), 1000).is_ok());
        assert!(fetch(&root, &s(&["drums", "snare.WAV"]), 1000).is_ok());
        for bad in [&["..", "secret.wav"][..], &["../secret.wav"], &["link.wav"], &["up", "secret.wav"], &["up", "samples", "kick.wav"], &[".hidden.wav"], &["notes.txt"], &["fake.wav"], &["drums"], &[], &["/etc/passwd"], &["kick.wav", "x.wav"], &["C:kick.wav"], &["kick.wav::$DATA"], &["CON.wav"], &["com1.wav"], &["kick.wav."], &["a\0b.wav"], &["."], &[""]] {
            assert!(fetch(&root, &s(bad), 1000).is_err(), "{bad:?}");
        }
        for bad in [&[".."][..], &["up"], &[".git"], &["kick.wav"], &["drums", ".."], &["drums/deep"]] {
            assert!(look(&root, &s(bad)).is_err(), "{bad:?}");
        }
        assert!(fetch(&root, &s(&["kick.wav"]), 3).is_err(), "too big");
        // a pipe doesn't hang it
        #[cfg(unix)]
        {
            let c = std::ffi::CString::new(root.join("pipe.wav").to_str().unwrap()).unwrap();
            assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
            assert!(fetch(&root, &s(&["pipe.wav"]), 1000).is_err());
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn some_folders_are_never_shared() {
        let h = crate::platform::home();
        for bad in [PathBuf::from("/"), h.clone(), h.join(".."), crate::platform::config_base(), PathBuf::from("/nowhere/at/all"), PathBuf::from("/etc")] {
            assert!(may_share(&bad).is_err(), "{}", bad.display());
        }
        #[cfg(unix)]
        assert!(may_share(Path::new("/etc/ssl")).is_err());
    }
}
