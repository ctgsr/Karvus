//! The few things that differ between Linux and Windows: where our files go, how the
//! process ends, file locks and whether another Karvus is running.
//!
//! The XDG variables (`XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_CACHE_HOME`) are honoured on
//! every system, so tests and screenshots can point Karvus at a scratch folder anywhere.

use std::path::{Path, PathBuf};

/// The user's home folder (`$HOME`, or `%USERPROFILE%` on Windows).
pub fn home() -> PathBuf {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    var("HOME").or_else(|| if cfg!(windows) { var("USERPROFILE") } else { None }).unwrap_or_default()
}

fn xdg(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute())
}

#[cfg(windows)]
fn win_dir(var: &str) -> Option<PathBuf> {
    std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute())
}

/// Where the tests keep settings, data and caches: never the user's own folders, whatever the
/// environment says (saving a setting there writes a whole file of defaults over theirs).
fn test_base(what: &str) -> PathBuf {
    std::env::temp_dir().join(format!("karvus-test-home-{}", std::process::id())).join(what)
}

/// Base folder for settings: `$XDG_CONFIG_HOME`, `~/.config`, or `%APPDATA%` on Windows.
pub fn config_base() -> PathBuf {
    if cfg!(test) {
        return test_base("config");
    }
    #[cfg(windows)]
    let sys = win_dir("APPDATA");
    #[cfg(not(windows))]
    let sys = None;
    xdg("XDG_CONFIG_HOME").or(sys).unwrap_or_else(|| fallback(".config"))
}

/// Base folder for data: `$XDG_DATA_HOME`, `~/.local/share`, or `%APPDATA%` on Windows.
pub fn data_base() -> PathBuf {
    if cfg!(test) {
        return test_base("data");
    }
    #[cfg(windows)]
    let sys = win_dir("APPDATA");
    #[cfg(not(windows))]
    let sys = None;
    xdg("XDG_DATA_HOME").or(sys).unwrap_or_else(|| fallback(".local/share"))
}

/// Base folder for caches: `$XDG_CACHE_HOME`, `~/.cache`, or `%LOCALAPPDATA%` on Windows.
pub fn cache_base() -> PathBuf {
    if cfg!(test) {
        return test_base("cache");
    }
    #[cfg(windows)]
    let sys = win_dir("LOCALAPPDATA");
    #[cfg(not(windows))]
    let sys = None;
    xdg("XDG_CACHE_HOME").or(sys).unwrap_or_else(|| fallback(".cache"))
}

fn fallback(rel: &str) -> PathBuf {
    let h = home();
    if h.as_os_str().is_empty() { std::env::temp_dir() } else { h.join(rel) }
}

/// A program's file name: `name.exe` on Windows.
pub fn exe_name(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}

/// Bytes of memory programs can still take without others losing theirs, where the system says so.
pub fn free_memory() -> Option<u64> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let info = std::fs::read_to_string("/proc/meminfo").ok()?;
    let kb = info.lines().find_map(|l| l.strip_prefix("MemAvailable:"))?.trim().trim_end_matches("kB").trim().parse::<u64>().ok()?;
    Some(kb << 10)
}

/// This thread's work can wait for the sound's and the window's (threads it starts too on Linux).
pub fn low_priority() {
    #[cfg(target_os = "linux")]
    unsafe {
        // (0: the calling thread)
        libc::setpriority(libc::PRIO_PROCESS, 0, 10);
    }
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL};
        SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
    }
}

/// Set up the main thread: on Windows, COM in a single-threaded apartment, which many
/// plugins expect of the thread that loads them (the GUI's event loop agrees with it, and
/// the CLIs and the `--describe-plugin` child get it too). Also takes the current folder
/// out of the DLL search, so a DLL planted next to a project (a double-clicked file makes
/// its folder the current one) is never loaded by a bare name such as `rubberband.dll`.
pub fn init_thread() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
        use windows_sys::Win32::System::LibraryLoader::SetDllDirectoryW;
        SetDllDirectoryW([0u16].as_ptr());
        CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
    }
}

/// Exit without running library destructors: some plugins (e.g. Cardinal) crash in their
/// static destructors at process exit. Everything of ours is already saved / flushed here.
pub fn quick_exit(code: i32) -> ! {
    use std::io::Write;
    let _ = std::io::stdout().flush();
    let _ = std::io::stderr().flush();
    #[cfg(unix)]
    unsafe {
        libc::_exit(code)
    }
    #[cfg(windows)]
    unsafe {
        // ExitProcess would still run every DLL's detach code; this does not.
        use windows_sys::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        TerminateProcess(GetCurrentProcess(), code as u32);
        std::process::exit(code)
    }
}

/// The running program, to start again as a helper. On Linux the file may have been replaced
/// or deleted since (an update or a rebuild while Karvus is open): then it is started from the
/// kernel's own handle on it.
pub fn self_exe() -> std::io::Result<std::path::PathBuf> {
    let p = std::env::current_exe()?;
    if cfg!(target_os = "linux") && !p.is_file() {
        return Ok("/proc/self/exe".into());
    }
    Ok(p)
}

/// Is a Karvus process with this id running?
pub fn karvus_running(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::read_to_string(format!("/proc/{pid}/comm")).map(|c| c.trim() == "karvus").unwrap_or(false)
    }
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::Foundation::{CloseHandle, STILL_ACTIVE};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return false;
        }
        let mut code = 0u32;
        let alive = GetExitCodeProcess(h, &mut code) != 0 && code == STILL_ACTIVE as u32;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let named = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len) != 0 && {
            let p = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
            p.file_stem().map(|s| s.eq_ignore_ascii_case("karvus")).unwrap_or(false)
        };
        CloseHandle(h);
        alive && named
    }
    #[cfg(not(any(target_os = "linux", windows)))]
    {
        // no cheap way to check: only signal 0 (exists, of any program)
        unsafe { libc::kill(pid as i32, 0) == 0 }
    }
}

/// An exclusive lock on a file, held while the returned `File` is open. None if another
/// process holds it.
pub fn try_lock_file(path: &Path) -> Option<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.create(true).truncate(false).write(true);
    #[cfg(windows)]
    {
        // no sharing: a second open fails while this one is held
        use std::os::windows::fs::OpenOptionsExt;
        o.share_mode(0);
        o.open(path).ok()
    }
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        let f = o.open(path).ok()?;
        (unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0).then_some(f)
    }
}

/// Create `path` new (never an existing file or a link), readable only by us on Unix.
/// (On Windows the temp folder is already private to the user.)
pub fn create_private(path: &Path) -> std::io::Result<std::fs::File> {
    let mut o = std::fs::OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.mode(0o600);
    }
    o.open(path)
}

/// A folder only this user can use, for files other programs of theirs look for (the MCP
/// link): `XDG_RUNTIME_DIR` when set, else `karvus/run` in the cache, made 0700 on Unix (on
/// Windows the local app-data folder is the user's own). Never the shared temp folder.
pub fn private_runtime_dir() -> std::io::Result<PathBuf> {
    // (a test's live link must not take the place of an open Karvus's)
    if let Some(d) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| !cfg!(test) && d.is_absolute() && is_own_private_dir(d)) {
        return Ok(d);
    }
    let d = cache_base().join("karvus").join("run");
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        if !d.is_dir() {
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&d)?;
        }
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    std::fs::create_dir_all(&d)?;
    if !is_own_private_dir(&d) {
        return Err(std::io::Error::other(format!("{} is not a private folder", d.display())));
    }
    Ok(d)
}

/// Is `path` a real folder (not a link) of ours that nobody else can list or write? (Always
/// true for a folder on Windows, where the ones used are the user's own.)
pub fn is_own_private_dir(path: &Path) -> bool {
    let Ok(m) = std::fs::symlink_metadata(path) else { return false };
    if !m.file_type().is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        m.uid() == unsafe { libc::getuid() } && m.mode() & 0o077 == 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

/// The contents of `path` (at most `cap` bytes) if it is a plain file of ours that nobody
/// else can read or write. The checks are made on the opened file, which is opened without
/// following a link, so the file can't be swapped between the check and the read.
pub fn read_own_private_file(path: &Path, cap: u64) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut o = std::fs::OpenOptions::new();
    o.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let f = o.open(path).ok()?;
    let m = f.metadata().ok()?;
    if !m.file_type().is_file() || m.len() > cap {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if m.uid() != unsafe { libc::getuid() } || m.mode() & 0o077 != 0 {
            return None;
        }
    }
    let mut buf = Vec::new();
    f.take(cap).read_to_end(&mut buf).ok()?;
    Some(buf)
}

/// `std::fs::canonicalize`, without the `\\?\` prefix Windows adds to drive paths (which
/// external programs such as ffmpeg don't all expect).
pub fn canonicalize(path: &Path) -> std::io::Result<PathBuf> {
    let p = std::fs::canonicalize(path)?;
    #[cfg(windows)]
    {
        let s = p.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\") {
            if rest.as_bytes().get(1) == Some(&b':') {
                return Ok(PathBuf::from(rest));
            }
        }
    }
    Ok(p)
}

/// Is this a network path (`\\host\share`, `//host/share`, `\\?\UNC\…`)? Touching one makes
/// Windows connect to that host (and offer the user's credentials), so paths from untrusted
/// files are refused before any file call. Always false outside Windows.
pub fn is_network_path(path: &Path) -> bool {
    cfg!(windows) && names_network(&path.to_string_lossy())
}

/// `std::fs::metadata` for a path that came out of a project: a network path is an error and
/// isn't touched. Use it (or `is_project_file`) instead of `metadata`, `is_file` and `exists`.
pub fn stat(path: &Path) -> std::io::Result<std::fs::Metadata> {
    if is_network_path(path) {
        return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "a network path"));
    }
    std::fs::metadata(path)
}

/// Is there a file at this path of a project? (See `stat`.)
pub fn is_project_file(path: &Path) -> bool {
    stat(path).is_ok_and(|m| m.is_file())
}

/// `is_network_path` by the text alone. Of the device paths (`\\?\`, `\\.\`, `\??\`) only those of
/// a drive or volume are local for certain: `\\?\GLOBALROOT\Device\Mup\host` is a share too.
fn names_network(path: &str) -> bool {
    let s = path.replace('/', "\\");
    if let Some(rest) = s.strip_prefix("\\\\?\\") {
        let b = rest.as_bytes();
        let drive = b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':';
        return !drive && !rest.to_ascii_lowercase().starts_with("volume{");
    }
    s.starts_with("\\\\") || s.starts_with("\\??\\")
}

/// A bigger pipe to a program that takes whole pictures: fewer turns for each.
pub fn widen_pipe(to: &std::process::ChildStdin) {
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        // (what it can't have it does without)
        unsafe { libc::fcntl(to.as_raw_fd(), libc::F_SETPIPE_SZ, 1 << 20) };
    }
    #[cfg(not(target_os = "linux"))]
    let _ = to;
}

#[cfg(test)]
mod network_tests {
    #[test]
    fn network_paths_by_their_text() {
        for p in [r"\\host\share\a.wav", "//host/share/a.wav", r"\/host\a", r"\\?\UNC\host\a", "//?/unc/host/a", r"\\.\UNC\host\a", r"\\?\GLOBALROOT\Device\Mup\host\a", r"\??\UNC\host\a"] {
            assert!(super::names_network(p), "{p}");
        }
        for p in [r"C:\a.wav", "C:/a.wav", r"\\?\C:\a.wav", r"\\?\Volume{12}\a.wav", "a/b.wav", "/a.wav", ""] {
            assert!(!super::names_network(p), "{p}");
        }
    }
}

/// Is this directory entry hidden by the system (Windows' hidden / system attributes,
/// e.g. the old "Application Data" links in the home folder)? Dot files are checked apart.
pub fn is_hidden(e: &std::fs::DirEntry) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM
        e.metadata().map(|m| m.file_attributes() & 0x6 != 0).unwrap_or(false)
    }
    #[cfg(not(windows))]
    {
        let _ = e;
        false
    }
}

/// Show `path` in the system's file manager: a folder opened, a file in its folder (selected
/// where the file manager can do that).
pub fn show_in_file_manager(path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    {
        let mut c = std::process::Command::new("explorer");
        if path.is_dir() {
            c.arg(path);
        } else {
            let mut a = std::ffi::OsString::from("/select,");
            a.push(path);
            c.arg(a);
        }
        c.spawn().map(|_| ())
    }
    #[cfg(target_os = "android")]
    {
        let _ = path;
        Err(std::io::Error::other("open it in your phone's Files app: Documents, then Karvus"))
    }
    #[cfg(not(any(windows, target_os = "android")))]
    {
        let dir = if path.is_dir() { path } else { path.parent().unwrap_or(path) };
        std::process::Command::new("xdg-open").arg(dir).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().map(|_| ())
    }
}

/// The folder for private temporary files: `$XDG_RUNTIME_DIR` when there is one.
pub fn runtime_dir() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from).filter(|d| d.is_dir()).unwrap_or_else(std::env::temp_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bases_are_absolute_and_lock_is_exclusive() {
        for p in [config_base(), data_base(), cache_base()] {
            assert!(p.is_absolute(), "{}", p.display());
            // saving in a test must never reach the user's settings
            assert!(p.starts_with(test_base("")), "{}", p.display());
        }
        assert!(crate::settings::path().starts_with(test_base("")));
        let dir = std::env::temp_dir().join(format!("karvus_lock_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("x.lock");
        let a = try_lock_file(&f);
        assert!(a.is_some());
        assert!(try_lock_file(&f).is_none());
        drop(a);
        assert!(try_lock_file(&f).is_some());
        let _ = std::fs::remove_dir_all(&dir);
        // the test binary is called karvus-<hash>, so it doesn't count
        assert!(!karvus_running(std::process::id()));
    }
}

/// Take stdout for a protocol (MCP): returns a writer to the real stdout and, on Unix, points
/// file descriptor 1 at stderr, so anything else that prints (plugins, libraries) can't mix
/// into the protocol stream. Call once, before other threads print.
pub fn take_stdout() -> Box<dyn std::io::Write + Send> {
    #[cfg(unix)]
    {
        use std::os::fd::FromRawFd;
        // SAFETY: dup / dup2 on the process's own standard descriptors; the new descriptor is
        // owned by the returned File alone.
        unsafe {
            let fd = libc::dup(1);
            if fd >= 0 && libc::dup2(2, 1) >= 0 {
                return Box::new(std::fs::File::from_raw_fd(fd));
            }
        }
    }
    Box::new(std::io::stdout())
}
