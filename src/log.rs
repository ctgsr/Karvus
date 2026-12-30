//! What Karvus has to say about its own working: the last lines are always kept in memory, for
//! Settings > Debug, and go to a file when that is wanted. Never put a secret key, an
//! invitation or a chat message in here: people send logs to each other. (`clean` takes out
//! the name of the home folder, and Nostr keys should one get here.)

use parking_lot::Mutex;
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

/// Lines kept in memory, the length of one, and the size of a file.
const LINES: usize = 3000;
const LENGTH: usize = 4000;
const FILE_BYTES: u64 = 8 << 20;
/// Log files kept.
const FILES: usize = 5;

#[derive(Clone, Debug, PartialEq)]
pub struct Line {
    /// Seconds since 1970.
    pub at: u64,
    pub area: &'static str,
    pub text: String,
    /// The same one after another counts here.
    pub times: u32,
}

impl Line {
    pub fn show(&self) -> String {
        let more = if self.times > 1 { format!(" (×{})", self.times) } else { String::new() };
        format!("{} [{}] {}{more}", time(self.at), self.area, self.text)
    }
}

struct File {
    to: std::fs::File,
    path: PathBuf,
    bytes: u64,
}

#[derive(Default)]
struct Log {
    lines: VecDeque<Line>,
    /// Goes up with every change.
    version: u64,
    file: Option<File>,
}

static LOG: Mutex<Option<Log>> = Mutex::new(None);
static DETAILED: AtomicBool = AtomicBool::new(false);

fn with<R>(f: impl FnOnce(&mut Log) -> R) -> R {
    f(LOG.lock().get_or_insert_default())
}

/// `say!("gpu", "it failed: {e}")`: to the log and the terminal.
macro_rules! say {
    ($area:expr, $($t:tt)*) => { $crate::log::add($area, format!($($t)*)) };
}
/// The same, only while the detailed log is on.
macro_rules! detail {
    ($area:expr, $($t:tt)*) => { if $crate::log::detailed() { $crate::log::add($area, format!($($t)*)) } };
}
pub(crate) use {detail, say};

pub fn detailed() -> bool {
    DETAILED.load(Ordering::Relaxed)
}

pub fn set_detailed(on: bool) {
    DETAILED.store(on, Ordering::Relaxed);
}

pub fn add(area: &'static str, text: String) {
    eprintln!("[{area}] {text}");
    keep(area, &text);
}

/// Into the log, not to the terminal.
pub fn keep(area: &'static str, text: &str) {
    let text = clean(text);
    with(|l| l.add(Line { at: now(), area, text, times: 1 }));
}

impl Log {
    fn add(&mut self, new: Line) {
        self.version += 1;
        if let Some(last) = self.lines.back_mut().filter(|b| b.area == new.area && b.text == new.text) {
            last.times = last.times.saturating_add(1);
            return;
        }
        if let Some(f) = &mut self.file {
            let mut s = new.show() + "\n";
            f.bytes += s.len() as u64;
            if f.bytes > FILE_BYTES {
                s = "(this file is full)\n".into();
            }
            // (a full disk isn't worth a word: that would come back here)
            let _ = f.to.write_all(s.as_bytes());
            if f.bytes > FILE_BYTES {
                self.file = None;
            }
        }
        self.lines.push_back(new);
        if self.lines.len() > LINES {
            self.lines.pop_front();
        }
    }
}

/// Changes whenever the lines do.
pub fn version() -> u64 {
    with(|l| l.version)
}

/// The lines with `filter` in them (any case).
pub fn lines(filter: &str) -> Vec<Line> {
    let f = filter.trim().to_lowercase();
    with(|l| l.lines.iter().filter(|x| f.is_empty() || x.area.contains(&f) || x.text.to_lowercase().contains(&f)).cloned().collect())
}

pub fn clear() {
    with(|l| {
        l.lines.clear();
        l.version += 1;
    });
}

pub fn dir() -> PathBuf {
    crate::platform::data_base().join("karvus/logs")
}

/// The file being written to.
pub fn file() -> Option<PathBuf> {
    with(|l| l.file.as_ref().map(|f| f.path.clone()))
}

/// Write to a file of this run from now on (with what is in memory first), or stop.
pub fn to_file(on: bool) -> std::io::Result<()> {
    if on == file().is_some() {
        return Ok(());
    }
    if !on {
        with(|l| l.file = None);
        return Ok(());
    }
    let dir = dir();
    std::fs::create_dir_all(&dir)?;
    let stamp = time(now()).replace(':', "-").replace(' ', "_");
    let path = (0..100).map(|n| dir.join(format!("karvus-{stamp}{}.log", if n > 0 { format!("-{n}") } else { String::new() }))).find(|p| !p.exists()).ok_or(std::io::ErrorKind::AlreadyExists)?;
    let mut to = crate::platform::create_private(&path)?;
    writeln!(to, "{}", crate::ui::about::build_line())?;
    with(|l| {
        let mut bytes = 0;
        for x in &l.lines {
            let s = x.show() + "\n";
            bytes += s.len() as u64;
            to.write_all(s.as_bytes())?;
        }
        l.file = Some(File { to, path, bytes });
        std::io::Result::Ok(())
    })?;
    tidy(&dir);
    Ok(())
}

/// Only the newest log files stay.
fn tidy(dir: &Path) {
    let mut all: Vec<PathBuf> = std::fs::read_dir(dir).into_iter().flatten().flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_file())).map(|e| e.path()).filter(|p| p.file_name().and_then(|n| n.to_str()).is_some_and(|n| n.starts_with("karvus-") && n.ends_with(".log"))).collect();
    all.sort();
    for p in all.iter().rev().skip(FILES) {
        let _ = std::fs::remove_file(p);
    }
}

/// What the last internal error left behind.
pub fn crash_file() -> PathBuf {
    dir().join("last-error.txt")
}

/// Keep what is known about an internal error (a panic): where, how it got there, and the last
/// lines before it.
pub fn catch_panics() {
    let before = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let what = format!("internal error in thread {}: {info}", thread.name().unwrap_or("?"));
        // (the log may be what this thread was busy with: never wait for it here)
        let mut tail = Vec::new();
        if let Some(mut l) = LOG.try_lock() {
            let l = l.get_or_insert_default();
            tail = l.lines.iter().rev().take(60).map(|l| l.show()).collect();
            l.add(Line { at: now(), area: "error", text: clean(&what), times: 1 });
        }
        tail.reverse();
        let trace = std::backtrace::Backtrace::force_capture();
        let text = format!("{}\n{} UTC\n{}\n\nBefore it:\n{}\n\n{}\n", crate::ui::about::build_line(), time(now()), clean(&what), tail.join("\n"), clean_long(&trace.to_string()));
        let _ = std::fs::create_dir_all(dir());
        let _ = std::fs::remove_file(crash_file());
        if let Ok(mut f) = crate::platform::create_private(&crash_file()) {
            let _ = f.write_all(text.as_bytes());
        }
        before(info);
    }));
}

/// A line anyone may read: without the home folder's name and Nostr keys, and not endless.
pub fn clean(s: &str) -> String {
    let mut s = clean_long(s);
    if s.len() > LENGTH {
        let end = (0..=LENGTH).rev().find(|i| s.is_char_boundary(*i)).unwrap_or(0);
        s.truncate(end);
        s.push('…');
    }
    s
}

fn clean_long(s: &str) -> String {
    let home = crate::platform::home();
    let home = home.to_string_lossy();
    let mut s = if home.len() > 3 { s.replace(&*home, "~") } else { s.to_string() };
    for key in ["ncryptsec1", "nsec1"] {
        let mut from = 0;
        while let Some(i) = s[from..].find(key).map(|i| i + from + key.len()) {
            let n = s[i..].find(|c: char| !c.is_ascii_alphanumeric()).unwrap_or(s.len() - i);
            s.replace_range(i..i + n, "…");
            from = i + '…'.len_utf8();
        }
    }
    s
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// "2026-01-31 23:59:59" (UTC).
pub fn time(secs: u64) -> String {
    // days to a date: Howard Hinnant's civil_from_days
    let z = (secs / 86400) as i64 + 719468;
    let era = z.div_euclid(146097);
    let doe = z.rem_euclid(146097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let (d, m) = (doy - (153 * mp + 2) / 5 + 1, if mp < 10 { mp + 3 } else { mp - 9 });
    let y = yoe + era * 400 + i64::from(m <= 2);
    let s = secs % 86400;
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_private_things() {
        assert_eq!(time(0), "1970-01-01 00:00:00");
        assert_eq!(time(1_709_210_096), "2024-02-29 12:34:56");
        assert_eq!(time(1_798_761_599), "2026-12-31 23:59:59");
        let home = crate::platform::home().join("songs/a.wav");
        assert!(clean(&home.to_string_lossy()).starts_with('~'));
        assert_eq!(clean("a nsec1abc9, ncryptsec1xyz! nsec1"), "a nsec1…, ncryptsec1…! nsec1…");
        assert!(clean(&"é".repeat(LENGTH)).len() < LENGTH + 8);
    }

    #[test]
    fn repeats_and_room() {
        let mut l = Log::default();
        for i in 0..LINES + 10 {
            for _ in 0..2 {
                l.add(Line { at: 0, area: "test", text: format!("line {i}"), times: 1 });
            }
        }
        assert_eq!((l.lines.len(), l.lines[0].text.as_str(), l.lines[0].times), (LINES, "line 10", 2));
        assert!(l.lines[0].show().ends_with("[test] line 10 (×2)"));
    }

    /// An internal error leaves a file that says where it was and what came before.
    #[test]
    fn an_error_leaves_a_note() {
        say!("test", "just before it");
        catch_panics();
        // (other tests panic on purpose, and may write theirs over it)
        let found = (0..20).any(|_| {
            let _ = std::thread::Builder::new().name("worker".into()).spawn(|| panic!("on purpose")).unwrap().join();
            std::fs::read_to_string(crash_file()).is_ok_and(|t| t.starts_with("Karvus ") && t.contains("thread worker") && t.contains("on purpose") && t.contains("just before it") && t.contains("log.rs"))
        });
        let _ = std::panic::take_hook();
        assert!(found);
    }

    /// The file has what was said before and after it was opened; only the newest ones stay,
    /// and nothing else in the folder is touched.
    #[test]
    fn into_a_file() {
        std::fs::create_dir_all(dir()).unwrap();
        for i in 0..8 {
            std::fs::write(dir().join(format!("karvus-2020-01-0{}_00-00-00.log", i + 1)), "old").unwrap();
        }
        std::fs::write(dir().join("notes.txt"), "mine").unwrap();
        say!("test", "before the file");
        to_file(true).unwrap();
        say!("test", "after it was opened");
        let p = file().unwrap();
        to_file(false).unwrap();
        say!("test", "when it was closed");
        let t = std::fs::read_to_string(&p).unwrap();
        assert!(t.starts_with("Karvus ") && t.contains("before the file") && t.contains("after it was opened") && !t.contains("when it was closed"));
        let logs = std::fs::read_dir(dir()).unwrap().flatten().filter(|e| e.path().extension().is_some_and(|x| x == "log")).count();
        assert_eq!(logs, FILES);
        assert!(dir().join("notes.txt").exists() && lines("CLOSED").iter().any(|l| l.text == "when it was closed"));
    }
}
