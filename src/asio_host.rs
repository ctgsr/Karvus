//! ASIO drivers in a process of their own. A driver is a DLL of the sound card's maker that
//! runs inside the program using it, so a bug in it would take that program down. Karvus
//! starts itself as `--asio-host`, which loads the driver; sound goes both ways through shared
//! memory. When the driver crashes or hangs, only that process is lost.
//!
//! For each block the driver's callback counts up `Map::asked` and waits; a thread in Karvus
//! renders, writes `Map::out` and sets `answered` to that count. A block that comes too late
//! is left out. Commands go through the helper's stdin (closing it ends the helper), what it
//! has to say comes as lines on stdout.

use crate::audio_dev::{self, AudioSettings};
use anyhow::{anyhow, Context, Result};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0};
use windows_sys::Win32::System::Memory::{CreateFileMappingW, MapViewOfFile, OpenFileMappingW, UnmapViewOfFile, FILE_MAP_ALL_ACCESS, MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE};
use windows_sys::Win32::System::Threading::{CreateEventW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_ALL_ACCESS};

pub const ARG: &str = "--asio-host";
/// Before each line the helper means for Karvus: drivers may print things of their own.
const MARK: &str = "KARVUS_ASIO:";
/// Frames of one exchange; bigger driver buffers are done in parts.
const FRAMES: usize = 4096;
/// Frames of recorded sound kept for Karvus to fetch (a power of two).
const RING: usize = 1 << 16;
const OPEN_TIME: Duration = Duration::from_secs(15);
const CLOSE_TIME: Duration = Duration::from_secs(3);

/// The shared memory. Samples are f32 bits, stereo and interleaved. All of it is atomic: the
/// other side may write at any time, and nothing read here is trusted as a size.
#[repr(C)]
struct Map {
    asked: AtomicU32,
    answered: AtomicU32,
    frames: AtomicU32,
    /// Frames recorded so far (wraps).
    in_head: AtomicU32,
    out: [AtomicU32; FRAMES * 2],
    input: [AtomicU32; RING * 2],
}

struct Link {
    map: *const Map,
    mapping: HANDLE,
    ask: HANDLE,
    done: HANDLE,
}

// SAFETY: `Map` is made of atomics, and handles may be used from any thread.
unsafe impl Send for Link {}
unsafe impl Sync for Link {}

impl Link {
    /// Make (`new`) or open the shared memory and events named by `key`.
    fn open(key: &str, new: bool) -> Result<Self> {
        let name = |what: &str| -> Vec<u16> { format!("Local\\karvus-asio-{key}-{what}").encode_utf16().chain([0]).collect() };
        let size = std::mem::size_of::<Map>();
        // SAFETY: plain Win32 calls with NUL-ended names; `Drop` closes what was opened. New
        // shared memory is all zeros, a valid `Map`.
        unsafe {
            let mut l = if new {
                Link {
                    map: std::ptr::null(),
                    mapping: CreateFileMappingW(INVALID_HANDLE_VALUE, std::ptr::null(), PAGE_READWRITE, 0, size as u32, name("map").as_ptr()),
                    ask: CreateEventW(std::ptr::null(), 0, 0, name("ask").as_ptr()),
                    done: CreateEventW(std::ptr::null(), 0, 0, name("done").as_ptr()),
                }
            } else {
                Link {
                    map: std::ptr::null(),
                    mapping: OpenFileMappingW(FILE_MAP_ALL_ACCESS, 0, name("map").as_ptr()),
                    ask: OpenEventW(EVENT_ALL_ACCESS, 0, name("ask").as_ptr()),
                    done: OpenEventW(EVENT_ALL_ACCESS, 0, name("done").as_ptr()),
                }
            };
            if !l.mapping.is_null() {
                l.map = MapViewOfFile(l.mapping, FILE_MAP_ALL_ACCESS, 0, 0, size).Value as *const Map;
            }
            if l.map.is_null() || l.ask.is_null() || l.done.is_null() {
                return Err(std::io::Error::last_os_error()).context("no shared memory for ASIO");
            }
            Ok(l)
        }
    }

    fn map(&self) -> &Map {
        // SAFETY: mapped in `open` (never null after it) and until `drop`.
        unsafe { &*self.map }
    }

    fn signal(&self, e: HANDLE) {
        // SAFETY: an event of this link.
        unsafe { SetEvent(e) };
    }

    fn wait(&self, e: HANDLE, t: Duration) -> bool {
        let ms = t.as_micros().div_ceil(1000) as u32;
        // SAFETY: an event of this link.
        unsafe { WaitForSingleObject(e, ms) == WAIT_OBJECT_0 }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        // SAFETY: each was opened in `open` and is closed once.
        unsafe {
            if !self.map.is_null() {
                UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.map as *mut _ });
            }
            for h in [self.mapping, self.ask, self.done] {
                if !h.is_null() {
                    CloseHandle(h);
                }
            }
        }
    }
}

/// What the helper says.
#[derive(Serialize, Deserialize)]
enum Say {
    Ready { name: String, rate: u32, buffer: u32 },
    /// The driver could not be opened.
    Failed(String),
    /// The answer to `input`: why not, if so.
    Input(Option<String>),
    /// The driver wants its streams opened again.
    Reset,
    /// The driver's window could not be opened.
    NoPanel(String),
}

// ---- Karvus's side

type OutFn = Box<dyn FnMut(&mut [f32], usize) + Send>;
type InFn = Box<dyn FnMut(&[f32], usize) + Send>;

struct Core {
    link: Link,
    outs: Mutex<Vec<(u64, OutFn)>>,
    ins: Mutex<Vec<(u64, InFn)>>,
    /// Karvus is closing it.
    quit: AtomicBool,
    dead: AtomicBool,
}

/// An open driver. The last one to let go of it closes it.
pub struct Driver {
    core: Arc<Core>,
    child: Mutex<Child>,
    stdin: Mutex<Option<ChildStdin>>,
    said: Mutex<Receiver<Say>>,
    audio: Option<std::thread::JoinHandle<()>>,
    next: AtomicU64,
    input: AtomicBool,
    pub name: String,
    pub rate: u32,
    /// Frames per callback when a fixed size was given (0: the driver's own).
    pub buffer: u32,
}

/// Keeps one sound (or one recording) going.
pub struct Stream {
    driver: Arc<Driver>,
    id: u64,
}

impl Drop for Stream {
    fn drop(&mut self) {
        // (freed after the locks: the audio thread waits for them)
        let id = self.id;
        let out = { let mut v = self.driver.core.outs.lock(); v.iter().position(|x| x.0 == id).map(|i| v.remove(i)) };
        let inp = { let mut v = self.driver.core.ins.lock(); v.iter().position(|x| x.0 == id).map(|i| v.remove(i)) };
        drop((out, inp));
    }
}

/// Load a driver ("" = the first that works) in a new helper.
pub fn open(s: &AudioSettings, rate: Option<u32>) -> Result<Arc<Driver>> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let what = if s.output.is_empty() { "the ASIO driver".to_string() } else { format!("the ASIO driver {}", s.output) };
    if audio_dev::crashes().stopped() {
        return Err(anyhow!("{what} keeps crashing and was left closed. Choose another in Settings, or press Apply there to try it again"));
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    let key = format!("{}-{}-{now:x}", std::process::id(), COUNT.fetch_add(1, Ordering::Relaxed));
    let core = Arc::new(Core { link: Link::open(&key, true)?, outs: Mutex::default(), ins: Mutex::default(), quit: AtomicBool::new(false), dead: AtomicBool::new(false) });
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, HIGH_PRIORITY_CLASS};
    let mut child = Command::new(crate::platform::self_exe()?)
        .arg(ARG)
        .args([&s.output, &rate.unwrap_or(0).to_string(), &s.buffer.to_string(), &key])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW | HIGH_PRIORITY_CLASS)
        .spawn()
        .context("starting the ASIO helper")?;
    let (stdin, stdout) = (child.stdin.take(), child.stdout.take());
    let (tx, said) = channel();
    let (c, w) = (core.clone(), what.clone());
    // set once the driver is open: before that `open` itself reports what goes wrong
    let opened = Arc::new(AtomicBool::new(false));
    let is_open = opened.clone();
    std::thread::spawn(move || {
        let mut r = BufReader::new(stdout.expect("piped"));
        let mut line = Vec::new();
        while r.read_until(b'\n', &mut line).is_ok_and(|n| n > 0) {
            let text = String::from_utf8_lossy(&line);
            match text.find(MARK).and_then(|i| serde_json::from_str(text[i + MARK.len()..].trim()).ok()) {
                Some(Say::Reset) if !c.quit.load(Ordering::Relaxed) => audio_dev::lost("the driver's settings changed".into()),
                Some(Say::Reset) => {}
                Some(Say::NoPanel(e)) => audio_dev::note(format!("the driver has no settings window ({e})")),
                Some(m) => _ = tx.send(m),
                None => {}
            }
            line.clear();
        }
        c.dead.store(true, Ordering::Relaxed);
        if !c.quit.load(Ordering::Relaxed) && is_open.load(Ordering::Relaxed) {
            audio_dev::crashes().add(Instant::now());
            audio_dev::lost(format!("{w} crashed"));
        }
    });
    let first = said.recv_timeout(OPEN_TIME);
    let (name, rate, buffer) = match first {
        Ok(Say::Ready { name, rate, buffer }) if rate > 0 => (name, rate, buffer),
        other => {
            core.quit.store(true, Ordering::Relaxed);
            let _ = child.kill();
            let _ = child.wait();
            return Err(match other {
                Ok(Say::Failed(e)) => anyhow!("{e}"),
                Err(RecvTimeoutError::Timeout) => {
                    audio_dev::crashes().stop();
                    anyhow!("{what} doesn't answer")
                }
                _ => {
                    audio_dev::crashes().add(Instant::now());
                    anyhow!("{what} crashed while it was opened")
                }
            });
        }
    };
    opened.store(true, Ordering::Relaxed);
    if core.dead.load(Ordering::Relaxed) {
        // gone between the two: nobody has told yet, or twice does no harm
        audio_dev::lost(format!("{what} crashed"));
    }
    let c = core.clone();
    let audio = std::thread::Builder::new().name("asio".into()).spawn(move || serve(&c))?;
    Ok(Arc::new(Driver { core, child: Mutex::new(child), stdin: Mutex::new(stdin), said: Mutex::new(said), audio: Some(audio), next: AtomicU64::new(0), input: AtomicBool::new(false), name, rate, buffer }))
}

/// Karvus's audio thread for the driver: renders each block it asks for.
fn serve(c: &Core) {
    // SAFETY: a plain call; the class ends with the thread.
    unsafe {
        let task: Vec<u16> = "Pro Audio\0".encode_utf16().collect();
        windows_sys::Win32::System::Threading::AvSetMmThreadCharacteristicsW(task.as_ptr(), &mut 0);
    }
    let m = c.link.map();
    let mut mix = vec![0.0f32; FRAMES * 2];
    let mut one = vec![0.0f32; FRAMES * 2];
    let mut rec = vec![0.0f32; RING * 2];
    let (mut last, mut tail) = (0u32, m.in_head.load(Ordering::Acquire));
    while !c.quit.load(Ordering::Relaxed) {
        c.link.wait(c.link.ask, Duration::from_millis(200));
        let asked = m.asked.load(Ordering::Acquire);
        if asked == last {
            continue;
        }
        last = asked;
        // what was recorded since
        let head = m.in_head.load(Ordering::Acquire);
        let n = (head.wrapping_sub(tail) as usize).min(RING / 2);
        let from = head.wrapping_sub(n as u32) as usize;
        for i in 0..n {
            let k = (from.wrapping_add(i) % RING) * 2;
            rec[i * 2] = f32::from_bits(m.input[k].load(Ordering::Relaxed));
            rec[i * 2 + 1] = f32::from_bits(m.input[k + 1].load(Ordering::Relaxed));
        }
        tail = head;
        if n > 0 {
            for (_, f) in c.ins.lock().iter_mut() {
                f(&rec[..n * 2], 2);
            }
        }
        let len = (m.frames.load(Ordering::Relaxed) as usize).min(FRAMES) * 2;
        mix[..len].fill(0.0);
        for (_, f) in c.outs.lock().iter_mut() {
            one[..len].fill(0.0);
            f(&mut one[..len], 2);
            mix[..len].iter_mut().zip(&one[..len]).for_each(|(a, b)| *a += b);
        }
        for (o, v) in m.out.iter().zip(&mix[..len]) {
            o.store(v.to_bits(), Ordering::Relaxed);
        }
        m.answered.store(asked, Ordering::Release);
        c.link.signal(c.link.done);
    }
}

impl Driver {
    pub fn alive(&self) -> bool {
        !self.core.dead.load(Ordering::Relaxed)
    }

    fn tell(&self, line: &str) -> Result<()> {
        let mut g = self.stdin.lock();
        let w = g.as_mut().ok_or_else(|| anyhow!("the ASIO driver is closed"))?;
        writeln!(w, "{line}").and_then(|_| w.flush()).map_err(|_| anyhow!("the ASIO driver isn't running"))
    }

    pub fn play(self: Arc<Self>, f: OutFn) -> Stream {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.core.outs.lock().push((id, f));
        Stream { driver: self, id }
    }

    /// Have the driver record too (once for as long as it is open).
    pub fn open_input(&self) -> Result<()> {
        if self.input.load(Ordering::Relaxed) {
            return Ok(());
        }
        self.tell("input")?;
        match self.said.lock().recv_timeout(Duration::from_secs(5)) {
            Ok(Say::Input(None)) => {
                self.input.store(true, Ordering::Relaxed);
                Ok(())
            }
            Ok(Say::Input(Some(e))) => Err(anyhow!("{e}")),
            _ => Err(anyhow!("the ASIO driver's inputs could not be opened")),
        }
    }

    pub fn record(self: Arc<Self>, f: InFn) -> Stream {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        self.core.ins.lock().push((id, f));
        Stream { driver: self, id }
    }

    /// Open the driver's settings window.
    pub fn panel(&self) -> Result<()> {
        // SAFETY: a plain call: lets the helper's window come to the front.
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(self.child.lock().id()) };
        self.tell("panel")
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.core.quit.store(true, Ordering::Relaxed);
        self.core.link.signal(self.core.link.ask);
        if let Some(t) = self.audio.take() {
            let _ = t.join();
        }
        // let the driver close properly (another program may want the card), but not forever
        *self.stdin.lock() = None;
        let mut child = self.child.lock();
        let t0 = Instant::now();
        while matches!(child.try_wait(), Ok(None)) {
            if t0.elapsed() > CLOSE_TIME {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

// ---- the helper's side

fn say(m: &Say) {
    let mut o = std::io::stdout().lock();
    // (on a line of its own, whatever the driver printed before)
    let _ = writeln!(o, "\n{MARK}{}", serde_json::to_string(m).unwrap_or_default());
    let _ = o.flush();
}

/// The driver's window is open and holds the main thread: a wish to be opened again waits
/// until it is closed, or it would vanish under the user's hands.
static IN_PANEL: AtomicBool = AtomicBool::new(false);
static RESET: AtomicBool = AtomicBool::new(false);

fn on_error(e: cpal::Error) {
    eprintln!("ASIO: {e}");
    if e.kind() == cpal::ErrorKind::StreamInvalidated {
        if IN_PANEL.load(Ordering::SeqCst) {
            RESET.store(true, Ordering::SeqCst);
        } else {
            say(&Say::Reset);
        }
    }
}

/// One driver callback: ask Karvus for `data` (`ch` channels), silence when it is late.
fn fetch(l: &Link, data: &mut [f32], ch: usize, rate: u32) {
    let m = l.map();
    for part in data.chunks_mut(FRAMES * ch) {
        let n = part.len() / ch;
        let limit = Duration::from_secs_f64(n as f64 / rate as f64 * 0.9);
        let t0 = Instant::now();
        m.frames.store(n as u32, Ordering::Relaxed);
        let id = m.asked.load(Ordering::Relaxed).wrapping_add(1);
        m.asked.store(id, Ordering::Release);
        l.signal(l.ask);
        // (the event may still be from a late block before)
        while m.answered.load(Ordering::Acquire) != id {
            let left = limit.saturating_sub(t0.elapsed());
            if left.is_zero() || !l.wait(l.done, left) {
                break;
            }
        }
        let ok = m.answered.load(Ordering::Acquire) == id;
        for (i, f) in part.chunks_mut(ch).enumerate() {
            for (c, v) in f.iter_mut().enumerate() {
                *v = if ok && c < 2 { f32::from_bits(m.out[i * 2 + c].load(Ordering::Relaxed)).clamp(-1.0, 1.0) } else { 0.0 };
            }
        }
    }
}

/// `--asio-host DRIVER RATE BUFFER KEY`: hold the driver until stdin closes.
pub fn main(args: &[String]) -> i32 {
    let arg = |i: usize| args.get(i).cloned().unwrap_or_default();
    // SAFETY: a plain call: a crash ends this process at once, without a window about it.
    unsafe {
        use windows_sys::Win32::System::Diagnostics::Debug::{SetErrorMode, SEM_FAILCRITICALERRORS, SEM_NOGPFAULTERRORBOX};
        SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
    }
    let s = AudioSettings { host: audio_dev::ASIO.into(), output: arg(0), buffer: arg(2).parse().unwrap_or(0), ..Default::default() };
    let rate = arg(1).parse().ok().filter(|r| *r > 0);
    let (tx, cmds) = channel::<String>();
    std::thread::spawn(move || {
        for l in std::io::stdin().lock().lines().map_while(|l| l.ok()) {
            let _ = tx.send(l);
        }
        // Karvus closed it or is gone: end even if the driver holds the main thread
        drop(tx);
        std::thread::sleep(CLOSE_TIME);
        crate::platform::quick_exit(1);
    });
    let opened = Link::open(&arg(3), false).and_then(|l| {
        let l = Arc::new(l);
        let (device, cfg, format) = audio_dev::asio_configure(&s, rate)?;
        let (rate, l2) = (cfg.sample_rate, l.clone());
        let out = audio_dev::play_on(&device, cfg, format, move |d, ch| fetch(&l2, d, ch, rate), on_error)?;
        Ok((l, device, cfg, out))
    });
    let (l, device, cfg, out) = match opened {
        Ok(x) => x,
        Err(e) => {
            say(&Say::Failed(format!("{e:#}")));
            return 1;
        }
    };
    let buffer = match cfg.buffer_size {
        cpal::BufferSize::Fixed(n) => n,
        cpal::BufferSize::Default => 0,
    };
    say(&Say::Ready { name: audio_dev::device_name(&device), rate: cfg.sample_rate, buffer });
    let mut input = None;
    loop {
        // the driver's windows live on this thread
        crate::plugins::editor::pump_messages();
        match cmds.recv_timeout(Duration::from_millis(10)) {
            Ok(c) if c == "input" => {
                let l = l.clone();
                let r = audio_dev::asio_record(&device, cfg.sample_rate, move |d, ch| {
                    let m = l.map();
                    let mut head = m.in_head.load(Ordering::Relaxed);
                    for f in d.chunks(ch.max(1)) {
                        let k = (head as usize % RING) * 2;
                        m.input[k].store(f[0].to_bits(), Ordering::Relaxed);
                        m.input[k + 1].store(f[if ch > 1 { 1 } else { 0 }].to_bits(), Ordering::Relaxed);
                        head = head.wrapping_add(1);
                    }
                    m.in_head.store(head, Ordering::Release);
                }, on_error);
                say(&Say::Input(r.as_ref().err().map(|e| format!("{e:#}"))));
                input = r.ok();
            }
            Ok(c) if c == "panel" => {
                IN_PANEL.store(true, Ordering::SeqCst);
                let r = asio_sys::control_panel();
                IN_PANEL.store(false, Ordering::SeqCst);
                if let Err(e) = r {
                    say(&Say::NoPanel(e.to_string()));
                }
                if RESET.swap(false, Ordering::SeqCst) {
                    say(&Say::Reset);
                }
            }
            Ok(_) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    drop((input, out, device));
    0
}
