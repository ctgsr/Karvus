//! Model Context Protocol: lets an assistant (Claude Code, Claude Desktop…) work on a Karvus
//! project through the tools in `tools.rs`.
//!
//! `karvus --mcp [PROJECT]` speaks MCP (JSON-RPC 2.0, one message per line) on stdin / stdout.
//! When a Karvus window is running with "Allow assistants (MCP)" on in Settings, it passes the
//! messages to that window, so the changes happen in the open project, live, and undo there.
//! Otherwise it works headless on PROJECT (or a new project) and `save` writes it.
//!
//! The live link is a TCP socket on 127.0.0.1 with a random token; its port and token are in a
//! private file (`link_path`) only the user can read.

mod graph;
mod pitch;
mod song;
mod collab;
mod audikus;
mod improve;
mod stems;
pub mod tools;

use anyhow::{anyhow, Context as _, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};

/// The MCP revision spoken (older clients get their own back if it is one we know).
pub const PROTOCOL: &str = "2025-06-18";
const KNOWN: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "Karvus is a DAW and sample editor for YTPMV and sample-based music. Start with get_project to see the tracks, clips and devices (and their ids). Beats are quarter notes from the song start. Middle C is C5 in Karvus's default note naming (FL Studio's). The video has two parts: the song's picture (get_video: scenes and note-driven cells) and the film (get_film / edit_film: footage, text and the song's picture on a timeline, like a video editor). Look at the result with video_frame. Every change is one undo step in Karvus.";

/// The key of a tool result that holds a picture (base64 JPEG): sent as image content.
const IMAGE: &str = "_image";

/// Answer one JSON-RPC message (None for notifications). `exec` runs a tool.
pub fn handle(msg: &Value, exec: &mut dyn FnMut(&str, &Value) -> Result<Value>) -> Option<Value> {
    let id = msg.get("id").cloned();
    let method = msg.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    let id = id?; // notifications (initialized, cancelled…) need no answer
    let result = match method {
        "initialize" => {
            let asked = params.get("protocolVersion").and_then(|v| v.as_str()).unwrap_or(PROTOCOL);
            let version = if KNOWN.contains(&asked) { asked } else { PROTOCOL };
            Ok(json!({
                "protocolVersion": version,
                "capabilities": { "tools": { "listChanged": false } },
                "serverInfo": { "name": "karvus", "title": "Karvus", "version": env!("CARGO_PKG_VERSION") },
                "instructions": INSTRUCTIONS,
            }))
        }
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({ "tools": tools::all().iter().map(|t| json!({ "name": t.name, "description": t.description, "inputSchema": (t.schema)() })).collect::<Vec<_>>() })),
        "tools/call" => {
            let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or(json!({}));
            if tools::find(name).is_none() {
                Err((-32602, format!("unknown tool {name}")))
            } else {
                // a failing tool is a result the model reads, not a protocol error
                Ok(match exec(name, &args) {
                    Ok(mut v) => {
                        let img = v.as_object_mut().and_then(|o| o.remove(IMAGE));
                        let mut content = vec![json!({ "type": "text", "text": text_of(&v) })];
                        if let Some(data) = img {
                            content.push(json!({ "type": "image", "data": data, "mimeType": "image/jpeg" }));
                        }
                        json!({ "content": content, "structuredContent": wrap(v), "isError": false })
                    }
                    Err(e) => json!({ "content": [{ "type": "text", "text": format!("{e:#}") }], "isError": true }),
                })
            }
        }
        "resources/list" => Ok(json!({ "resources": [] })),
        "prompts/list" => Ok(json!({ "prompts": [] })),
        _ => Err((-32601, format!("no method {method}"))),
    };
    Some(match result {
        Ok(r) => json!({ "jsonrpc": "2.0", "id": id, "result": r }),
        Err((code, m)) => json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": m } }),
    })
}

fn text_of(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        _ => serde_json::to_string_pretty(v).unwrap_or_default(),
    }
}

/// structuredContent must be an object.
fn wrap(v: Value) -> Value {
    if v.is_object() {
        v
    } else {
        json!({ "result": v })
    }
}

/// A malformed line gets a JSON-RPC parse error.
fn parse_error() -> Value {
    json!({ "jsonrpc": "2.0", "id": null, "error": { "code": -32700, "message": "parse error" } })
}

/// Serve MCP on stdin / stdout until stdin closes: through a running Karvus if there is one
/// that allows it, else headless on `project`.
pub fn run_stdio(project: Option<PathBuf>) -> Result<()> {
    let mut out = crate::platform::take_stdout();
    if project.is_none() {
        if let Some(link) = Link::read() {
            if let Ok(conn) = link.connect() {
                eprintln!("karvus --mcp: working on the project open in Karvus (pid {})", link.pid);
                return proxy(conn, out);
            }
        }
    }
    let mut daw = crate::daw::DawState::new();
    if let Some(p) = &project {
        if p.exists() {
            let warnings = crate::daw::file::load(&mut daw, p).with_context(|| format!("opening {}", p.display()))?;
            for w in warnings {
                eprintln!("karvus --mcp: {w}");
            }
        } else {
            // a new project that `save` will write there
            daw.project.path = Some(p.clone());
            daw.project.name = p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        }
        daw.mark_saved();
    }
    let mut db = crate::plugins::db::PluginDb::new();
    // (known plugins come from the cache: only new ones take time)
    db.rescan(Vec::new(), false);
    eprintln!("karvus --mcp: headless{}", project.as_ref().map(|p| format!(" on {}", p.display())).unwrap_or_default());
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => handle(&msg, &mut |name, args| {
                while ["list_plugins", "add_instrument", "add_effect"].contains(&name) && db.progress().2 {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
                let r = tools::call(&mut tools::Ctx { daw: &mut daw, db: &mut db, headless: true }, name, args);
                daw.update(false);
                r
            }),
            Err(_) => Some(parse_error()),
        };
        if let Some(r) = reply {
            writeln!(out, "{r}")?;
            out.flush()?;
        }
    }
    Ok(())
}

/// Copy stdin to the running Karvus and its answers to stdout.
fn proxy(conn: std::net::TcpStream, mut out: Box<dyn Write + Send>) -> Result<()> {
    let mut to_app = conn.try_clone()?;
    let from_app = BufReader::new(conn);
    let reader = std::thread::spawn(move || -> Result<()> {
        for line in from_app.lines() {
            writeln!(out, "{}", line?)?;
            out.flush()?;
        }
        Ok(())
    });
    for line in std::io::stdin().lock().lines() {
        writeln!(to_app, "{}", line?)?;
    }
    let _ = to_app.shutdown(std::net::Shutdown::Write);
    let _ = reader.join();
    Ok(())
}

// ---- the live link

/// Where a running Karvus says how to reach it: only ever in a private folder of ours (no
/// link without one).
pub fn link_path() -> Result<PathBuf> {
    Ok(crate::platform::private_runtime_dir().context("no private folder for the live link")?.join("karvus-mcp.json"))
}

/// Seconds a new connection has, in all, to send its token.
const TOKEN_SECS: u64 = 5;

/// Longest token line (the token is 48 characters).
const MAX_TOKEN_LINE: u64 = 256;
/// Longest message after the token.
const MAX_MESSAGE: u64 = 64 << 20;
/// Connections still sending their token, at most.
const MAX_PENDING: usize = 8;

/// One line of at most `cap` bytes (None at the end of the stream); longer is an error.
fn read_line_capped<R: BufRead>(r: &mut R, cap: u64) -> Result<Option<String>> {
    let mut buf = Vec::new();
    let n = std::io::Read::take(&mut *r, cap + 1).read_until(b'\n', &mut buf)?;
    if n == 0 {
        return Ok(None);
    }
    if buf.last() != Some(&b'\n') && n as u64 > cap {
        return Err(anyhow!("line too long"));
    }
    Ok(Some(String::from_utf8(buf).map_err(|_| anyhow!("not UTF-8"))?))
}

/// A socket that must deliver by `until`: each read waits only for the time left, so a slow
/// trickle can't stretch the deadline. `until: None` waits as long as it takes.
struct Deadline {
    s: std::net::TcpStream,
    until: Option<std::time::Instant>,
}

impl std::io::Read for Deadline {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if let Some(until) = self.until {
            let left = until.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return Err(std::io::ErrorKind::TimedOut.into());
            }
            self.s.set_read_timeout(Some(left))?;
        }
        self.s.read(buf)
    }
}

/// A connection counted as still sending its token, until this is dropped.
struct PendingSlot(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Drop for PendingSlot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Link {
    port: u16,
    token: String,
    pid: u32,
}

impl Link {
    fn read() -> Option<Link> {
        // only a file this user made and nobody else can touch (else another account could
        // point us at its own port and collect the token)
        let bytes = crate::platform::read_own_private_file(&link_path().ok()?, 64 << 10)?;
        let l: Link = serde_json::from_slice(&bytes).ok()?;
        crate::platform::karvus_running(l.pid).then_some(l)
    }

    fn connect(&self) -> Result<std::net::TcpStream> {
        let mut s = std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], self.port).into(), std::time::Duration::from_secs(2))?;
        writeln!(s, "{}", self.token)?;
        Ok(s)
    }
}

/// One message from an assistant, waiting for the UI thread.
pub struct Request {
    pub msg: Value,
    pub reply: Sender<Option<Value>>,
}

/// The running app's end: a listener thread on 127.0.0.1 hands each message to the UI thread
/// (`poll`), which answers it with the open project.
pub struct LiveServer {
    rx: Receiver<Request>,
    path: PathBuf,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl LiveServer {
    /// Start listening; `wake` asks the UI for a frame when a message comes in.
    pub fn start(wake: impl Fn() + Send + Sync + 'static) -> Result<Self> {
        Self::start_at(link_path()?, wake)
    }

    /// `start`, with the link file at `path`.
    fn start_at(path: PathBuf, wake: impl Fn() + Send + Sync + 'static) -> Result<Self> {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let token = random_token();
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let _ = std::fs::remove_file(&path);
        let mut f = crate::platform::create_private(&path).with_context(|| format!("writing {}", path.display()))?;
        f.write_all(serde_json::to_string(&Link { port, token: token.clone(), pid: std::process::id() })?.as_bytes())?;
        let (tx, rx) = channel::<Request>();
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let wake = std::sync::Arc::new(wake);
        let stop2 = stop.clone();
        let pending = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        std::thread::Builder::new().name("karvus-mcp".into()).spawn(move || {
            for conn in listener.incoming() {
                if stop2.load(std::sync::atomic::Ordering::Relaxed) {
                    break;
                }
                let Ok(conn) = conn else { continue };
                // a few connections at a time may still be sending their token
                let n = pending.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let slot = PendingSlot(pending.clone());
                if n >= MAX_PENDING {
                    continue;
                }
                let (tx, token, wake) = (tx.clone(), token.clone(), wake.clone());
                std::thread::spawn(move || {
                    let _ = serve_conn(conn, &token, &tx, &*wake, slot);
                });
            }
        })?;
        Ok(Self { rx, path, stop })
    }

    /// Messages waiting to be answered (call every frame).
    pub fn poll(&self) -> Vec<Request> {
        self.rx.try_iter().collect()
    }
}

impl Drop for LiveServer {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let ours = std::fs::read(&self.path).ok().and_then(|b| serde_json::from_slice::<Link>(&b).ok()).is_some_and(|l| l.pid == std::process::id());
        if ours {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

fn serve_conn(conn: std::net::TcpStream, token: &str, tx: &Sender<Request>, wake: &(dyn Fn() + Send + Sync), slot: PendingSlot) -> Result<()> {
    let mut out = conn.try_clone()?;
    // the token must come at once, on one short line, within TOKEN_SECS in all
    let until = std::time::Instant::now() + std::time::Duration::from_secs(TOKEN_SECS);
    let mut r = BufReader::new(Deadline { s: conn, until: Some(until) });
    let first = read_line_capped(&mut r, MAX_TOKEN_LINE);
    drop(slot);
    let first = first?.ok_or_else(|| anyhow!("closed"))?;
    if !same(first.trim().as_bytes(), token.as_bytes()) {
        return Err(anyhow!("wrong token"));
    }
    r.get_mut().until = None;
    r.get_ref().s.set_read_timeout(None)?;
    while let Some(line) = read_line_capped(&mut r, MAX_MESSAGE)? {
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => {
                let (rtx, rrx) = channel();
                tx.send(Request { msg, reply: rtx }).map_err(|_| anyhow!("Karvus closed"))?;
                wake();
                rrx.recv().map_err(|_| anyhow!("Karvus closed"))?
            }
            Err(_) => Some(parse_error()),
        };
        if let Some(r) = reply {
            writeln!(out, "{r}")?;
        }
    }
    Ok(())
}

/// Compare without stopping at the first difference.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn random_token() -> String {
    let mut b = [0u8; 24];
    getrandom::fill(&mut b).expect("random token");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

#[cfg(test)]
mod tests {
    /// A client that trickles bytes still runs out of time at the deadline, and pending
    /// slots come back however the connection ends.
    #[test]
    fn token_deadline_is_total() {
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = l.local_addr().unwrap().port();
        let writer = std::thread::spawn(move || {
            let mut c = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
            for _ in 0..40 {
                if c.write_all(b"a").is_err() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        });
        let (conn, _) = l.accept().unwrap();
        let t0 = std::time::Instant::now();
        let mut r = BufReader::new(Deadline { s: conn, until: Some(t0 + std::time::Duration::from_millis(250)) });
        assert!(read_line_capped(&mut r, MAX_TOKEN_LINE).is_err());
        let took = t0.elapsed();
        assert!(took < std::time::Duration::from_millis(600), "{took:?}");
        drop(r);
        let _ = writer.join();
        let n = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(3));
        drop(PendingSlot(n.clone()));
        assert_eq!(n.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    /// Over-long lines are refused (the token line before anything else), and the link file
    /// is only trusted when it is ours alone.
    #[test]
    fn link_limits_and_file_checks() {
        let mut r = std::io::Cursor::new(b"abc\nxyz".to_vec());
        assert_eq!(read_line_capped(&mut r, 8).unwrap().as_deref(), Some("abc\n"));
        assert_eq!(read_line_capped(&mut r, 8).unwrap().as_deref(), Some("xyz"));
        assert!(read_line_capped(&mut r, 8).unwrap().is_none());
        let mut long = std::io::Cursor::new(vec![b'a'; 1000]);
        assert!(read_line_capped(&mut long, MAX_TOKEN_LINE).is_err());
        let f = crate::video::TempFile::new("karvus_link_check", "json").unwrap();
        std::fs::write(&f.0, b"{}").unwrap();
        let read = |p: &std::path::Path| crate::platform::read_own_private_file(p, 1024);
        assert_eq!(read(f.0.as_path()).as_deref(), Some(&b"{}"[..]), "a private file of ours");
        assert!(read(f.0.as_path()).is_some());
        assert!(crate::platform::read_own_private_file(f.0.as_path(), 1).is_none(), "too big");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(f.0.as_path(), std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(read(f.0.as_path()).is_none(), "others can read it");
            std::fs::set_permissions(f.0.as_path(), std::fs::Permissions::from_mode(0o600)).unwrap();
            let link = f.0.as_path().with_extension("lnk");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(f.0.as_path(), &link).unwrap();
            assert!(read(&link).is_none(), "a link");
            let dir = f.0.with_extension("d");
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
            assert!(!crate::platform::is_own_private_dir(&dir), "a shared folder");
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
            assert!(crate::platform::is_own_private_dir(&dir));
            let _ = std::fs::remove_dir(&dir);
            let _ = std::fs::remove_file(&link);
        }
    }

    use super::*;
    use crate::daw::project::ClipData;

    fn call(daw: &mut crate::daw::DawState, db: &mut crate::plugins::db::PluginDb, id: u64, method: &str, params: Value) -> Value {
        let msg = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
        handle(&msg, &mut |name, args| tools::call(&mut tools::Ctx { daw, db, headless: true }, name, args)).expect("a reply")
    }

    fn tool(daw: &mut crate::daw::DawState, db: &mut crate::plugins::db::PluginDb, name: &str, args: Value) -> (bool, Value) {
        let r = call(daw, db, 9, "tools/call", json!({ "name": name, "arguments": args }));
        let r = &r["result"];
        (r["isError"].as_bool().unwrap(), r.get("structuredContent").cloned().unwrap_or_else(|| r["content"][0]["text"].clone()))
    }

    /// The film: a batch by track name is one undo step, a bad one changes nothing, and the
    /// finished frame comes back as a picture.
    #[test]
    fn scenes_of_ones_own() {
        let mut daw = crate::daw::DawState::new();
        let mut db = crate::plugins::db::PluginDb::new();
        let (_, t) = tool(&mut daw, &mut db, "add_track", json!({ "kind": "instrument", "name": "Lead" }));
        let (err, v) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": [{ "op": "add", "start": 0, "space": { "nodes": [
            { "name": "Arm", "what": "group", "move": { "per_beat": { "yaw": 10 }, "hits": [{ "track": "lead", "prop": "yaw", "amount": 5 }] } },
            { "name": "Hand", "parent": "arm", "what": { "mesh": { "points": [[0, 0, 0], [1, 0, 0], [0, 1, 0]], "faces": [[0, 1, 2]] } }, "skin": { "screens": { "tracks": ["Lead"] } } }] } }] }));
        assert!(!err, "{v}");
        let clip = v["ids"][0][0].as_u64().unwrap();
        let (err, v) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": [{ "op": "add_node", "clip": clip, "node": { "name": "Lamp", "what": "light", "parent": "Hand" } }, { "op": "set_node", "clip": clip, "node": "Lamp", "set": { "color": [255, 0, 0] } }] }));
        assert!(!err, "{v}");
        let (_, f) = tool(&mut daw, &mut db, "get_film", json!({}));
        let c = f["tracks"].as_array().unwrap().iter().flat_map(|t| t["clips"].as_array().unwrap()).find(|c| c["clip"] == clip).unwrap();
        let n = &c["space"]["nodes"];
        assert_eq!((&n[1]["parent"], &n[2]["parent"], &n[2]["color"][0], &n[0]["move"]["hits"][0]["track"], &n[1]["skin"]["screens"]["tracks"][0]), (&n[0]["id"], &n[1]["id"], &json!(255), &t["track"], &t["track"]), "{c}");
        let (err, _) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": [{ "op": "set_node", "clip": clip, "node": "Arm", "set": { "parent": "Lamp" } }] }));
        assert!(err, "a loop");
        // a cube with a screen on one side, tracks by name
        let (err, v) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": [{ "op": "add_node", "clip": clip, "node": { "name": "Box", "what": "cube", "sides": [{ "side": "front", "skin": { "screens": { "tracks": ["lead"] } } }, { "side": "back", "hide": true }] } }] }));
        assert!(!err, "{v}");
        assert_eq!(daw.project.video.film.clip(clip).unwrap().space().unwrap().tracks(), [t["track"].as_u64().unwrap()]);
        let (err, v) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": [{ "op": "set_node", "clip": clip, "node": "Box", "set": { "sides": [{ "side": "inside" }] } }] }));
        assert!(err && v.to_string().contains("front"), "{v}");
        // one keyframe at a time, by name
        let key = |at: f64, v: f64| json!({ "op": "set_scene_key", "clip": clip, "node": "arm", "prop": "yaw", "at": at, "value": v });
        let (err, v) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": [key(0.0, 0.0), key(2.0, 90.0), { "op": "remove_scene_key", "clip": clip, "node": "Arm", "prop": "yaw", "at": 0 }] }));
        assert!(!err, "{v}");
        let keys = |daw: &crate::daw::DawState| daw.project.video.film.clip(clip).unwrap().space().unwrap().nodes[0].place.keys.values().flatten().map(|k| (k.at, k.v)).collect::<Vec<_>>();
        assert_eq!(keys(&daw), [(2.0, 90.0)]);
        let (err, _) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": [{ "op": "set_scene_key", "clip": clip, "shot": 7, "prop": "yaw", "at": 0 }] }));
        assert!(err, "no such shot");
        // a side over time, and shapes worked on, with others by name
        let (err, v) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": [
            { "op": "set_scene_key", "clip": clip, "node": "Box", "side": "Top", "prop": "opacity", "at": 1, "value": 0 },
            { "op": "add_node", "clip": clip, "node": { "name": "Peg", "what": { "cylinder": { "top": 1, "sides": 12 } }, "move": { "at": { "y": -1, "size": 0.5, "h": 4 } } } },
            { "op": "shape", "clip": clip, "node": "Box", "edit": { "bevel": { "width": 0.1 } } },
        ] }));
        assert!(!err, "{v}");
        let (err, v) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": [{ "op": "shape", "clip": clip, "node": "box", "edit": { "cut_out": "peg" } }] }));
        assert!(!err, "{v}");
        let s = daw.project.video.film.clip(clip).unwrap().space().unwrap();
        assert!(s.nodes.iter().all(|n| n.name != "Peg") && s.nodes.iter().any(|n| n.name == "Box" && matches!(&n.what, crate::video::space::What::Mesh { faces, .. } if faces.len() > 26)));
        let (err, v) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": [{ "op": "shape", "clip": clip, "node": "Lamp", "edit": "own" }] }));
        assert!(err && v.to_string().contains("solid"), "{v}");
    }

    #[test]
    fn film_edits_and_frames() {
        let mut daw = crate::daw::DawState::new();
        let mut db = crate::plugins::db::PluginDb::new();
        let (err, v) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": [{ "op": "add_track", "name": "Back" }] }));
        assert!(!err, "{v}");
        let (err, v) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": [
            { "op": "add_track", "name": "Titles" },
            { "op": "add", "color": [255, 0, 0], "track": "back", "start": 0, "len": 8 },
            { "op": "add", "color": [0, 0, 255], "track": "Titles", "start": 4, "len": 4, "set": { "scale": 0.5, "blend": "Add" } }
        ] }));
        assert!(!err, "{v}");
        let red = v["ids"][1][0].as_u64().unwrap();
        let (err, v) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": [{ "op": "add_fx", "clip": red, "kind": "blur" }, { "op": "split", "at": 2, "clips": [red] }] }));
        assert!(!err, "{v}");
        let (_, f) = tool(&mut daw, &mut db, "get_film", json!({}));
        assert_eq!(f["tracks"][0]["clips"].as_array().unwrap().len(), 2, "{f}");
        assert_eq!((&f["tracks"][0]["clips"][0]["effects"][0]["kind"], &f["tracks"][1]["clips"][0]["blend"]), (&json!("Blur"), &json!("Add")));
        for bad in [json!([{ "op": "delete", "clips": [red] }, { "op": "trim", "clip": 9999, "edge": "end", "to": 3 }]), json!([{ "op": "add", "path": "/no/such.mp4", "start": 0 }]), json!([{ "op": "add", "text": "x", "start": 0, "track": "Nope" }]), json!([])] {
            let (err, _) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": bad }));
            assert!(err, "{bad}");
        }
        assert_eq!(daw.project.video.film.clips().count(), 3);
        let r = call(&mut daw, &mut db, 5, "tools/call", json!({ "name": "video_frame", "arguments": { "beat": 6, "width": 160 } }));
        let c = &r["result"]["content"];
        assert_eq!((&c[1]["type"], &c[1]["mimeType"]), (&json!("image"), &json!("image/jpeg")), "{r}");
        use base64::Engine as _;
        let jpg = base64::engine::general_purpose::STANDARD.decode(c[1]["data"].as_str().unwrap()).unwrap();
        let img = image::load_from_memory(&jpg).unwrap().to_rgb8();
        let (mid, corner) = (img.get_pixel(80, 45).0, img.get_pixel(4, 4).0);
        assert!(mid[0] > 200 && mid[2] > 200 && corner[0] > 200 && corner[2] < 60, "{mid:?} {corner:?}");
        assert!(r["result"]["structuredContent"].get("_image").is_none());
        tool(&mut daw, &mut db, "undo", json!({}));
        assert_eq!(daw.project.video.film.clips().count(), 2);
        let (err, v) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": [{ "op": "set_formula", "clip": red, "prop": "x", "formula": "value + p" }] }));
        assert!(!err, "{v}");
        let (_, f) = tool(&mut daw, &mut db, "get_film", json!({}));
        assert_eq!(f["tracks"][0]["clips"][0]["formulas"]["x"], json!("value + p"), "{f}");
        let (err, v) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": [{ "op": "set_formula", "clip": red, "prop": "x", "formula": "hit(\"Nope\")" }] }));
        assert!(err && v.to_string().contains("no track"), "{v}");
        tool(&mut daw, &mut db, "undo", json!({}));
        tool(&mut daw, &mut db, "undo", json!({}));
        assert_eq!((daw.project.video.film.clips().count(), daw.project.video.film.tracks.len()), (0, 1));
        // a track of the song as a layer, by its name, moving to its own notes
        let t = daw.project.add_track(crate::daw::project::TrackKind::Instrument, "Lead");
        let (err, v) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": [{ "op": "add", "notes": "lead", "start": 0, "set": { "w": 0.5, "hits": [{ "track": "Lead", "prop": "scale", "amount": 0.2 }] } }] }));
        assert!(!err, "{v}");
        let id = v["ids"][0][0].clone();
        let (err, v) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": [{ "op": "set_key", "clip": id, "prop": "x", "at": 2, "value": 0.25, "ease": "Back" }] }));
        assert!(!err, "{v}");
        let (_, f) = tool(&mut daw, &mut db, "get_film", json!({}));
        let c = f["tracks"].as_array().unwrap().iter().flat_map(|t| t["clips"].as_array().unwrap()).find(|c| c["clip"] == id).unwrap();
        assert_eq!((&c["source"], &c["notes"]["track"], &c["keys"]["x"][0]["ease"], &c["hits"][0]["track"]), (&json!("notes"), &json!(t), &json!("Back"), &json!(t)), "{c}");
    }

    /// A session: initialize, list, then build a track with notes, an effect and a parameter;
    /// bad arguments come back as tool errors; each change is one undo step.
    #[test]
    fn mcp_session_edits_the_project() {
        let mut daw = crate::daw::DawState::new();
        let mut db = crate::plugins::db::PluginDb::new();
        let init = call(&mut daw, &mut db, 1, "initialize", json!({ "protocolVersion": "2025-03-26" }));
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26", "a known older revision is answered in kind");
        assert!(handle(&json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }), &mut |_, _| Ok(Value::Null)).is_none());
        let list = call(&mut daw, &mut db, 2, "tools/list", json!({}));
        let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert!(names.contains(&"add_midi_clip") && names.contains(&"render"));
        for t in list["result"]["tools"].as_array().unwrap() {
            assert_eq!(t["inputSchema"]["type"], "object", "{}", t["name"]);
        }
        assert_eq!(call(&mut daw, &mut db, 3, "nope", json!({}))["error"]["code"], -32601);

        let (err, v) = tool(&mut daw, &mut db, "add_track", json!({ "kind": "instrument", "name": "Lead" }));
        assert!(!err);
        let tid = v["track"].as_u64().unwrap();
        let (err, _) = tool(&mut daw, &mut db, "add_instrument", json!({ "track": "Lead", "plugin": "builtin:karvus.trio" }));
        assert!(!err);
        let (err, v) = tool(&mut daw, &mut db, "add_midi_clip", json!({ "track": tid, "start": 4, "length": 4, "notes": [
            { "key": "C5", "start": 0, "length": 1 }, { "key": "F#4", "start": 1, "length": 0.5, "velocity": 70 }, { "key": 72, "start": 2, "length": 1 } ] }));
        assert!(!err, "{v}");
        let cid = v["clip"].as_u64().unwrap();
        let c = daw.project.clip(cid).unwrap().1;
        assert_eq!(c.start, 4.0);
        let ClipData::Midi(n) = &c.data else { panic!() };
        assert_eq!(n.iter().map(|n| n.key).collect::<Vec<_>>(), vec![60, 54, 72], "C5 is middle C, F#4 below it");
        assert_eq!(n[1].vel, 70);
        let (err, v) = tool(&mut daw, &mut db, "set_notes", json!({ "clip": cid, "notes": [{ "key": "Bb5", "start": 3, "length": 1 }], "append": true }));
        assert!(!err && v["notes"] == 4, "{v}");
        // a note's sub (which sample of a sampler plays it) goes in and comes back out
        let (err, v) = tool(&mut daw, &mut db, "set_notes", json!({ "clip": cid, "notes": [{ "key": 60, "start": 3.5, "length": 0.5, "sub": 2 }], "append": true }));
        assert!(!err, "{v}");
        let (_, v) = tool(&mut daw, &mut db, "get_notes", json!({ "clip": cid }));
        assert_eq!(v["result"].as_array().unwrap().iter().map(|n| n["sub"].as_u64().unwrap()).collect::<Vec<_>>(), vec![0, 0, 0, 0, 2]);
        let (err, _) = tool(&mut daw, &mut db, "set_notes", json!({ "clip": cid, "notes": [{ "key": 60, "start": 0, "length": 1, "sub": 99 }], "append": true }));
        assert!(err, "a sub past the last sub-sampler slot is refused");
        tool(&mut daw, &mut db, "undo", json!({}));
        let (_, v) = tool(&mut daw, &mut db, "get_project", json!({}));
        let sampler = v["tracks"].as_array().unwrap().iter().flat_map(|t| t["instruments"].as_array().unwrap()).find(|i| i.get("samples").is_some());
        assert!(sampler.is_some_and(|s| s["samples"][0]["sub"] == 0), "samplers list their samples: {v}");

        let (err, v) = tool(&mut daw, &mut db, "add_effect", json!({ "track": "lead", "plugin": "builtin:karvus.reverb" }));
        assert!(!err, "{v}");
        let fx = v["effect"].as_u64().unwrap();
        let (err, v) = tool(&mut daw, &mut db, "set_param", json!({ "device": fx, "param": "mix", "value": 0.25 }));
        assert!(!err && v["text"].as_str().unwrap().contains("25"), "{v}");
        let (_, v) = tool(&mut daw, &mut db, "get_params", json!({ "device": fx, "filter": "mix" }));
        assert!((v["params"][0]["value"].as_f64().unwrap() - 0.25).abs() < 1e-6);

        // errors the model can read
        for (name, args) in [("add_track", json!({ "kind": "weird" })), ("add_midi_clip", json!({ "track": "Nobody", "start": 0, "length": 1 })), ("add_midi_clip", json!({ "track": tid, "start": 0, "length": 1, "notes": [{ "key": "H2", "start": 0, "length": 1 }] })), ("render", json!({ "path": "out.xyz" })), ("save", json!({ "path": "x.txt" }))] {
            let (err, v) = tool(&mut daw, &mut db, name, args);
            assert!(err, "{name} should fail: {v}");
        }

        // one undo step per change (failed calls leave none): the parameter, the reverb, then
        // the appended note
        tool(&mut daw, &mut db, "undo", json!({}));
        let fx_slot = daw.project.track(tid).unwrap().fx[0].builtin.clone().unwrap();
        let mix = fx_slot.desc.params.iter().position(|p| p.name == "Mix").unwrap();
        assert!((fx_slot.norm(mix) - 0.25).abs() > 1e-3, "the parameter change is undone");
        tool(&mut daw, &mut db, "undo", json!({}));
        assert!(daw.project.track(tid).unwrap().fx.is_empty(), "the reverb is undone");
        tool(&mut daw, &mut db, "undo", json!({}));
        let (_, v) = tool(&mut daw, &mut db, "get_notes", json!({ "clip": cid }));
        assert_eq!(v["result"].as_array().unwrap().len(), 3, "and the appended note");

        // note tools: choices by label, half the length (the clip shrinks), errors for bad names
        let (err, v) = tool(&mut daw, &mut db, "transform_notes", json!({ "clips": [cid], "tool": "change scale", "params": { "To key": "A", "to scale": "Natural minor" } }));
        assert!(!err, "{v}");
        let (err, _) = tool(&mut daw, &mut db, "transform_notes", json!({ "clips": [cid], "tool": "Oscillator", "params": { "octave": "high" } }));
        assert!(err);
        let (err, v) = tool(&mut daw, &mut db, "transform_notes", json!({ "clips": [cid], "tool": "Stretch", "params": { "amount": 50 } }));
        assert!(!err && v["clips"][0]["length"] == 2.0, "{v}");
        let (_, v) = tool(&mut daw, &mut db, "get_notes", json!({ "clip": cid }));
        let got: Vec<(f64, u64)> = v["result"].as_array().unwrap().iter().map(|n| (n["start"].as_f64().unwrap(), n["key"].as_u64().unwrap())).collect();
        assert_eq!(got, vec![(0.0, 57), (0.5, 51), (1.0, 69)]);
        for args in [json!({ "clips": [cid], "tool": "nope" }), json!({ "clips": [cid], "tool": "Swing", "params": { "depth": 3 } }), json!({ "clips": [cid], "tool": "Meter", "params": { "to": "13/8" } })] {
            let (err, v) = tool(&mut daw, &mut db, "transform_notes", args);
            assert!(err, "{v}");
        }
        tool(&mut daw, &mut db, "undo", json!({}));
        assert_eq!(daw.project.clip(cid).unwrap().1.len, 4.0, "one undo step per call");
    }

    /// Effect graphs, saved chains, an own cabinet, vibrato and scratch on a clip, live voices.
    #[test]
    fn graphs_chains_and_clip_moves() {
        let dir = std::env::temp_dir().join(format!("karvus-mcp-graph-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("tone.wav");
        let ch: Vec<f32> = (0..44100).map(|i| (i as f32 * 0.05).sin() * 0.4).collect();
        crate::audio::save_wav(&wav, &crate::audio::AudioBuf::from_channels(vec![ch], 44100), crate::audio::WavFormat::Pcm16, &Default::default()).unwrap();
        let mut daw = crate::daw::DawState::new();
        let mut db = crate::plugins::db::PluginDb::new();
        let mut call = |name: &str, args: Value| tool(&mut daw, &mut db, name, args);
        let ok = |(err, v): (bool, Value)| {
            assert!(!err, "{v}");
            v
        };
        ok(call("add_track", json!({ "kind": "audio", "name": "A" })));
        let clip = ok(call("add_audio_clip", json!({ "track": "A", "path": wav, "start": 0 })))["clip"].clone();
        let g = ok(call("add_effect", json!({ "track": "A", "plugin": "builtin:karvus.graph" })))["effect"].clone();
        let v = ok(call("effect_graph", json!({ "effect": g, "ops": [
            { "op": "add", "split": "bands", "as": "split", "between": ["in", "out"] },
            { "op": "add", "plugin": "builtin:karvus.utility", "as": "low" },
            { "op": "disconnect", "from": "split", "from_port": "Low", "to": "out" },
            { "op": "connect", "from": "split", "from_port": "low", "to": "low" },
            { "op": "connect", "from": "low", "to": "out", "level": 0.5 },
            { "op": "set", "node": "split", "low": 300 },
            { "op": "set", "node": "low", "params": { "Gain": 0.25 } },
            { "op": "name_macro", "macro": 1, "name": "Boom" },
            { "op": "link", "macro": 1, "node": "low", "param": "Gain", "amount": 0.5 },
            { "op": "modulator", "kind": "lfo", "as": "wob", "sync": "1/8", "shape": "Square" },
            { "op": "link", "modulator": "wob", "node": "low", "param": "Gain", "amount": -0.1 },
        ] })));
        assert_eq!((v["nodes"].as_array().unwrap().len(), v["wires"].as_array().unwrap().len(), v["links"].as_array().unwrap().len()), (4, 5, 2), "{v}");
        assert_eq!((&v["modulators"][0]["sync"], &v["macros"][0]["name"]), (&json!("1/8"), &json!("Boom")));
        assert!((v["nodes"][3]["params"]["Gain"]["value"].as_f64().unwrap() - 0.25).abs() < 1e-3, "{v}");
        // a loop, and anything else wrong, changes nothing
        for bad in [json!({ "op": "connect", "from": "Utility", "to": "Utility" }), json!({ "op": "link", "macro": 9, "node": "Utility", "param": 0, "amount": 1 }), json!({ "op": "add", "plugin": "builtin:karvus.graph" }), json!({ "op": "set", "node": "Utility", "gain": 1 })] {
            assert!(call("effect_graph", json!({ "effect": g, "ops": [{ "op": "remove", "node": "Utility" }, bad] })).0, "{bad}");
        }
        assert_eq!(ok(call("effect_graph", json!({ "effect": g }))), v);
        ok(call("effect_graph", json!({ "effect": g, "ops": [{ "op": "remove", "node": "Utility" }] })));
        ok(call("undo", json!({})));
        assert_eq!(ok(call("effect_graph", json!({ "effect": g })))["nodes"].as_array().unwrap().len(), 4);
        ok(call("set_param", json!({ "device": g, "param": "Macro 1", "value": 0.8 })));

        // a cabinet of one's own
        let amp = ok(call("add_effect", json!({ "track": "A", "plugin": "builtin:karvus.amp" })))["effect"].clone();
        assert_eq!(ok(call("set_effect", json!({ "effect": amp, "cabinet": wav })))["cabinet"], json!("tone"));
        assert!(call("set_effect", json!({ "effect": g, "cabinet": wav })).0);
        // Karvus's own chains
        let chains = ok(call("effect_chains", json!({})));
        let name = chains[0]["name"].clone();
        ok(call("effect_chains", json!({ "track": "A", "load": name })));
        assert!(call("effect_chains", json!({ "track": "A", "load": "no such thing" })).0);
        // an effect to the front of its chain and back
        assert_eq!(ok(call("move_effect", json!({ "track": "A", "effect": amp, "position": 1 })))["chain"][0]["id"], amp);
        assert_eq!(ok(call("move_effect", json!({ "track": "A", "effect": amp, "position": 2 })))["chain"][1]["id"], amp);
        assert!(call("move_effect", json!({ "track": "A", "effect": amp, "position": 99 })).0);
        assert!(call("move_effect", json!({ "effect": amp, "position": 1 })).0, "not in the master's chain");
        // vibrato and scratch on a clip
        ok(call("set_clip", json!({ "clip": clip, "vibrato": { "on": true, "depth_cents": 80.0 }, "scratch": { "on": true } })));
        assert!(call("set_clip", json!({ "clip": clip, "vibrato": { "deep": 1 } })).0);
        // pitch and stretch
        let len = |v: &Value| v["tracks"].as_array().unwrap().iter().flat_map(|t| t["clips"].as_array().unwrap()).find(|c| c["id"] == clip).unwrap().clone();
        let was = len(&ok(call("get_project", json!({}))))["length"].as_f64().unwrap();
        ok(call("set_clip", json!({ "clip": clip, "pitch": -2.5, "stretch": 1.5, "engine": "Vocoder" })));
        let c = len(&ok(call("get_project", json!({}))));
        assert!((c["length"].as_f64().unwrap() / was - 1.5).abs() < 1e-6 && c["pitch"] == -2.5 && c["engine"] == "Vocoder", "{c}");
        ok(call("set_clip", json!({ "clip": clip, "reverse": true })));
        assert_eq!(len(&ok(call("get_project", json!({}))))["reverse"], true);
        ok(call("set_clip", json!({ "clip": clip, "reverse": false })));
        assert!(len(&ok(call("get_project", json!({})))).get("reverse").is_none());
        ok(call("set_clip", json!({ "clip": clip, "flip": "AlwaysH" })));
        assert_eq!(len(&ok(call("get_project", json!({}))))["flip"], "AlwaysH");
        ok(call("set_clip", json!({ "clip": clip, "flip": "Track" })));
        assert!(call("set_clip", json!({ "clip": clip, "flip": "Sideways" })).0 && len(&ok(call("get_project", json!({})))).get("flip").is_none());
        // a sample of its own, once something else plays the same one
        assert!(call("make_unique", json!({ "clips": [clip] })).0 && call("make_unique", json!({ "clips": [999_999] })).0);
        let s = ok(call("add_sample", json!({ "label": "Kick", "clip": clip })));
        ok(call("use_sample", json!({ "sample": s["id"], "beat": 60.0 })));
        assert_eq!(ok(call("make_unique", json!({ "clips": [clip] })))["unlinked"], 1);
        for bad in [json!({ "clip": clip, "stretch": 50 }), json!({ "clip": clip, "engine": "Best" }), json!({ "clip": clip, "engine": "Tape", "pitch": 1, "stretch": 2 })] {
            assert!(call("set_clip", bad).0);
        }
        // a live voice with warped notes
        ok(call("add_track", json!({ "kind": "instrument", "name": "V" })));
        let s = ok(call("load_sample", json!({ "track": "V", "path": wav })))["instrument"].clone();
        ok(call("set_sampler", json!({ "track": "V", "instrument": s, "settings": { "pitch": { "algo": "LiveGrains" }, "warp": { "fm": 1.0, "shape": "Fold", "wave": "Reverse", "wave_amount": 0.5, "ring_wave": "Saw" } } })));
        assert!(call("set_sampler", json!({ "track": "V", "instrument": s, "settings": { "warp": { "fmm": 1.0 } } })).0);
        let p = dir.join("p.karvus");
        ok(call("save", json!({ "path": p })));
        let mut daw = crate::daw::DawState::new();
        crate::daw::file::load(&mut daw, &p).unwrap();
        daw.mark_saved();
        let t: Vec<_> = daw.project.tracks.iter().filter(|t| t.name == "A").collect();
        assert!(t[0].clips[0].fx.is_empty() && matches!(&t[0].clips[0].data, crate::daw::project::ClipData::Audio(a) if a.moves.vibrato.on && a.moves.scratch.on));
        let sh = t[0].fx[0].builtin.clone().unwrap();
        let g = sh.graph().unwrap();
        assert_eq!((g.nodes.len(), g.links.len(), g.names[0].as_str()), (4, 2, "Boom"));
        assert!((sh.norm(0) - 0.8).abs() < 1e-3);
        assert_eq!(crate::plugins::builtin::amp::cabinet_name(&t[0].fx[1].builtin.as_ref().unwrap().data()).as_deref(), Some("tone"));
        daw.settle();
        assert!(!daw.unsaved(), "what was opened is what was saved");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The timeline, clips, routing, racks, automation, freeze / bounce and parts of renders.
    #[test]
    fn pitch_curves_and_tuning() {
        let mut daw = crate::daw::DawState::new();
        let mut db = crate::plugins::db::PluginDb::new();
        let mut run = |name: &str, args: Value| tool(&mut daw, &mut db, name, args);
        let track = run("add_track", json!({ "kind": "instrument", "name": "Lead" })).1["track"].clone();
        let clip = run("add_midi_clip", json!({ "track": track, "start": 0, "length": 4 })).1["clip"].clone();
        let curve = json!([{ "at": 0.0, "semitones": -2.0, "bend": 0.5 }, { "at": 1.0, "semitones": 0.0 }]);
        let (err, v) = run("set_notes", json!({ "clip": clip, "notes": [
            { "pitch": 60.25, "start": 0, "length": 2, "curve": curve, "vibrato": { "depth": 50, "synced": true } },
            { "key": "E5", "tune": -14, "start": 2, "length": 1 },
        ] }));
        assert!(!err, "{v}");
        let n = run("get_notes", json!({ "clip": clip })).1["result"].clone();
        assert_eq!((&n[0]["key"], &n[0]["tune"], &n[0]["curve"]), (&json!(60), &json!(25.0), &curve), "{n}");
        assert_eq!((&n[0]["vibrato"]["depth"], &n[0]["vibrato"]["synced"], &n[1]["key"]), (&json!(50.0), &json!(true), &json!(64)));
        assert!(n[1].get("curve").is_none());
        // scales by name, of this tuning and others
        let (err, v) = run("list_scales", json!({ "search": "porcupine", "edo": 22 }));
        assert!(!err && v["found"].as_u64() > Some(3) && v["scales"][0]["edo"] == 22, "{v}");
        assert!(!run("set_project", json!({ "scale": "Phrygian dominant", "key": "D" })).0);
        assert_eq!(run("get_project", json!({})).1["scale"], "Phrygian dominant");
        assert!(!run("set_project", json!({ "scale": "Maqam Rast" })).0);
        let p = run("get_project", json!({})).1;
        assert_eq!((&p["scale"], &p["edo"]), (&json!("Maqam Rast"), &json!(24)));
        assert!(run("set_project", json!({ "scale": "Nonsense" })).0);
        assert!(!run("set_project", json!({ "edo": 12, "scale": "Chromatic", "key": "C" })).0);
        // a SoundFont and its instruments
        let dir = std::env::temp_dir().join(format!("karvus_mcp_sf_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("small.sf2");
        std::fs::write(&file, crate::soundfont::tests::small(44_100)).unwrap();
        let sf = run("add_instrument", json!({ "track": track, "plugin": "builtin:karvus.soundfont" })).1["instrument"].clone();
        assert!(run("set_soundfont", json!({ "track": track, "instrument": sf })).0, "no file yet");
        let (err, v) = run("set_soundfont", json!({ "track": track, "instrument": sf, "path": file, "program": "low" }));
        assert!(!err && v["plays"] == "0:6 Low" && v["in_all"] == 2, "{v}");
        assert_eq!(run("set_soundfont", json!({ "track": track, "instrument": sf, "program": "0:5" })).1["plays"], "0:5 Tone");
        assert!(run("set_soundfont", json!({ "track": track, "instrument": sf, "program": "Tuba" })).0);
        assert!(run("set_instrument", json!({ "track": track, "instrument": sf, "copies": 4 })).0, "Karvus's own need none");
        assert!(!run("remove_instrument", json!({ "track": track, "instrument": sf })).0);
        let _ = std::fs::remove_dir_all(&dir);
        // formulas, triggers, versions
        let (err, v) = run("make_notes", json!({ "clip": clip, "formula": "slider(\"N\", 0, 9, 1) + [0, 2][n]", "grid": 1, "add": true, "sliders": { "N": 2 } }));
        assert!(!err && v["notes_made"] == 4, "{v}");
        assert!(run("make_notes", json!({ "clip": clip, "script": "note(" })).0);
        let (err, v) = run("set_triggers", json!({ "clip": clip, "on": true, "sync": 1, "triggers": [{ "key": "C3", "len": 2 }] }));
        assert!(!err && v["triggers"][0]["key"] == 36 && v["mode"]["sync"] == 1.0, "{v}");
        assert!(run("set_triggers", json!({ "clip": clip, "triggers": [{ "key": 1, "len": -2 }] })).0);
        assert!(!run("set_automation", json!({ "target": { "kind": "track_version", "track": "Lead" }, "points": [{ "beat": 0, "value": 1 }] })).0);
        assert!(!run("set_notes", json!({ "clip": clip, "notes": n })).0);
        // what get_notes gives can be set again
        assert!(!run("set_notes", json!({ "clip": clip, "notes": n })).0);
        assert_eq!(run("get_notes", json!({ "clip": clip })).1["result"].clone(), n);
        // expression, the same way round
        let pan = json!([{ "at": 0.0, "value": -1.0 }, { "at": 1.0, "value": 1.0, "bend": 0.5 }]);
        assert!(!run("set_notes", json!({ "clip": clip, "append": true, "notes": [{ "key": 72, "start": 3, "length": 1, "pan": pan, "pressure": [{ "at": 0, "value": 0.5 }] }] })).0);
        let x = run("get_notes", json!({ "clip": clip })).1["result"].clone();
        assert_eq!((&x[2]["pan"], &x[2]["pressure"][0]["value"]), (&pan, &json!(0.5)), "{x}");
        assert!(x[2].get("curve").is_none() && x[2].get("slide").is_none());
        assert!(run("set_notes", json!({ "clip": clip, "notes": [{ "key": 72, "start": 3, "length": 1, "slide": [{ "at": 0, "value": -0.5 }] }] })).0);
        let (err, v) = run("transform_notes", json!({ "clips": [clip], "tool": "Lfo", "params": { "On": "Slide", "Waves a beat": 1 } }));
        assert!(!err, "{v}");
        assert!(run("get_notes", json!({ "clip": clip })).1["result"][2]["slide"].as_array().unwrap().len() > 4);
        assert!(!run("set_notes", json!({ "clip": clip, "notes": n })).0);
        // chords
        let k = run("add_midi_clip", json!({ "track": track, "start": 8, "length": 8 })).1["clip"].clone();
        for (at, ch) in [(0, "C"), (1, "Am7"), (2, "F"), (3, "G/B")] {
            let (err, v) = run("place_chord", json!({ "clip": k, "chord": ch, "start": at, "length": 1 }));
            assert!(!err, "{v}");
        }
        assert!(run("place_chord", json!({ "clip": k, "chord": "Xy", "start": 0, "length": 1 })).0);
        let v = run("find_chords", json!({ "clip": k })).1;
        assert_eq!(v["chords"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect::<Vec<_>>(), ["C", "Am7", "F", "G/B"], "{v}");
        assert_eq!((&v["keys"][0]["key"], &v["next"][0]["chord"]), (&json!("C"), &json!("C")), "{v}");
        // what the rows sound at
        let v = run("retune", json!({ "a4": 432, "just": 7, "over": "key" })).1;
        assert_eq!((&v["a4"], &v["just"], &v["over"]), (&json!(432.0), &json!(7), &json!("key")), "{v}");
        assert!(run("retune", json!({ "just": 6 })).0 && run("retune", json!({ "scl": "/nowhere.scl" })).0);
        assert!(!run("retune", json!({ "a4": 440, "just": "off" })).0);
        // lanes, key switches and versions
        assert!(!run("set_lane", json!({ "clip": clip, "lane": "wheel", "points": [{ "at": 0, "value": 1 }] })).0);
        assert!(run("set_lane", json!({ "clip": clip, "lane": 128, "points": [] })).0 && run("set_lane", json!({ "clip": clip, "lane": 1, "points": [{ "at": 0, "value": 2 }] })).0);
        assert!(!run("set_articulations", json!({ "track": track, "articulations": [{ "name": "Short", "key": "C1" }, { "name": "Long", "cc": 32, "value": 1 }] })).0);
        assert!(run("set_articulations", json!({ "track": track, "articulations": [{ "name": "Short" }] })).0);
        assert_eq!(run("save_point", json!({ "clip": clip, "point": "b", "action": "save" })).1["saved"], json!(["B"]));
        assert!(run("save_point", json!({ "clip": clip, "point": "A", "action": "play" })).0);
        assert_eq!(run("save_point", json!({ "clip": clip, "point": "B", "action": "play" })).1["plays"], json!("B"));
        assert!(!run("save_point", json!({ "clip": clip, "action": "play" })).0);
        // nonsense is refused and changes nothing
        for bad in [
            json!({ "key": 60, "tune": 300 }), json!({ "pitch": "high" }), json!({ "key": 60, "curve": [{ "at": 9, "semitones": 0 }] }), json!({ "key": 60, "curve": [{ "at": 0, "semitones": 99 }] }),
            json!({ "key": 60, "curve": [{ "at": 1, "semitones": 0 }, { "at": 0, "semitones": 0 }] }), json!({ "key": 60, "vibrato": { "rate": -1 } }), json!({ "key": 60, "vibrato": 3 }),
        ] {
            let mut bad = bad;
            (bad["start"], bad["length"]) = (json!(0), json!(2));
            assert!(run("set_notes", json!({ "clip": clip, "notes": [bad] })).0, "{bad}");
        }
        assert_eq!(run("get_notes", json!({ "clip": clip })).1["result"].clone(), n);
        // the tuning
        let (err, v) = run("set_project", json!({ "edo": 31, "key": "D+", "scale_steps": [5, 4, 4, 5, 4, 5, 4] }));
        assert!(!err, "{v}");
        let p = run("get_project", json!({})).1;
        assert_eq!((&p["edo"], &p["key"], &p["scale_steps"]), (&json!(31), &json!("D+"), &json!([5, 4, 4, 5, 4, 5, 4])));
        for bad in [json!({ "edo": 4 }), json!({ "edo": 31.5 }), json!({ "scale_steps": [5, 5] }), json!({ "scale_steps": [0, 31] }), json!({ "key": 31 }), json!({ "key": "H" })] {
            assert!(run("set_project", bad.clone()).0, "{bad}");
        }
        assert_eq!(run("fit_to_tuning", json!({ "clips": [clip] })).1["moved"], 2);
        assert!(run("fit_to_tuning", json!({ "clips": [999_999] })).0);
        let n = run("get_notes", json!({ "clip": clip })).1["result"].clone();
        assert!((n[0]["pitch"].as_f64().unwrap() * 31.0 / 12.0 - 156.0).abs() < 1e-3, "{n}");
        assert_eq!(run("shape_notes", json!({ "clip": clip, "shape": "glide to next", "notes": [0] })).1["shaped"], 1);
        let g = run("get_notes", json!({ "clip": clip })).1["result"].clone();
        let last = g[0]["curve"].as_array().unwrap().last().unwrap()["semitones"].as_f64().unwrap();
        assert!((last - (n[1]["pitch"].as_f64().unwrap() - n[0]["pitch"].as_f64().unwrap())).abs() < 1e-3, "{g}");
        assert!(run("shape_notes", json!({ "clip": clip, "shape": "Scoop", "notes": [7] })).0 && run("shape_notes", json!({ "clip": clip, "shape": "Wiggle" })).0);
        // each of those was one undo step
        daw.undo();
        daw.undo();
        let mut run = |name: &str, args: Value| tool(&mut daw, &mut db, name, args);
        let u = run("get_notes", json!({ "clip": clip })).1["result"].clone();
        assert_eq!(u[0]["tune"], 25.0, "{u}");
        // a voice: A5 for a second
        let dir = std::env::temp_dir().join(format!("karvus_trace_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("voice.wav");
        let x: Vec<f32> = (0..48_000).map(|i| 0.4 * (std::f32::consts::TAU * 440.0 * i as f32 / 48_000.0).sin()).collect();
        crate::audio::save_wav(&wav, &crate::audio::AudioBuf { channels: vec![x], sample_rate: 48_000 }, crate::audio::WavFormat::Float32, &Default::default()).unwrap();
        let v = run("add_audio_clip", json!({ "path": wav.display().to_string(), "start": 4 })).1;
        let (err, t) = run("trace_pitch", json!({ "clip": v["clip"], "track": "Lead" }));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!err && t["status"] == "done" && t["notes"] == 1, "{v} {t}");
        assert_eq!(run("get_notes", json!({ "clip": t["clip"] })).1["result"][0]["key"], 69);
        assert!(run("trace_pitch", json!({ "clip": clip })).0, "not a sound");
    }

    #[test]
    fn mcp_reaches_the_rest_of_the_song() {
        let mut daw = crate::daw::DawState::new();
        let mut db = crate::plugins::db::PluginDb::new();
        let mut ok = |name: &str, args: Value| {
            let (err, v) = tool(&mut daw, &mut db, name, args.clone());
            assert!(!err, "{name} {args}: {v}");
            v
        };
        let lead = ok("add_track", json!({ "kind": "instrument", "name": "Lead" }))["track"].clone();
        let bus = ok("add_track", json!({ "kind": "group", "name": "Bus" }))["track"].clone();
        let inst = ok("add_instrument", json!({ "track": "Lead", "plugin": "builtin:karvus.trio" }))["instrument"].clone();
        let clip = ok("add_midi_clip", json!({ "track": "Lead", "start": 0, "length": 4, "notes": [{ "key": 60, "start": 0, "length": 1 }, { "key": 64, "start": 2, "length": 1 }] }))["clip"].clone();
        ok("set_loop", json!({ "start": 1, "end": 3 }));
        ok("set_markers", json!({ "markers": [{ "beat": 8, "name": "Drop" }, { "beat": 0 }] }));
        ok("set_tempo", json!({ "bpm": 120, "changes": [{ "beat": 4, "bpm": 180, "ramp": true }], "signatures": [{ "beat": 0, "num": 6, "den": 8 }] }));
        ok("set_project", json!({ "master_volume": 0.5, "key": "F#", "scale": "dorian" }));
        ok("set_track", json!({ "track": "Lead", "after": "Bus", "comment": "hi", "invert": true }));
        let halves = ok("split_clip", json!({ "clip": clip, "at": 2 }))["clips"].clone();
        let copies = ok("duplicate_clips", json!({ "clips": halves, "times": 2, "linked": false }))["clips"].clone();
        assert_eq!(copies.as_array().unwrap().len(), 4);
        ok("set_clip", json!({ "clip": copies[0], "name": "Copy", "key": 3 }));
        ok("set_send", json!({ "track": "Lead", "to": "Bus", "amount": 0.25, "pre": true }));
        ok("set_instrument", json!({ "track": "Lead", "instrument": inst, "transpose": -12, "key_low": "C4", "volume": 0.5 }));
        let a = ok("add_effect", json!({ "track": "Lead", "plugin": "builtin:karvus.reverb" }))["effect"].clone();
        let b = ok("add_effect", json!({ "track": "Lead", "plugin": "builtin:karvus.compressor" }))["effect"].clone();
        let v = ok("set_effect", json!({ "effect": b, "position": 0, "mix": 0.5, "on": false, "sidechain": "Bus" }));
        assert_eq!((&v["chain"][0]["id"], &v["chain"][1]["id"]), (&b, &a));
        ok("set_automation", json!({ "target": { "kind": "track_volume", "track": "Lead" }, "real": true, "points": [{ "beat": 4, "value": 0.0 }, { "beat": 0, "value": 1.0, "ease": "InOut" }] }));
        ok("set_automation", json!({ "target": { "kind": "param", "device": a, "param": "mix" }, "points": [{ "beat": 0, "value": 0.2 }] }));
        let vol = json!({ "kind": "track_pan", "track": "Lead" });
        let k = ok("set_automation_clip", json!({ "target": vol, "start": 4, "len": 4, "pattern_len": 2, "name": "Wah", "points": [{ "beat": 2, "value": 1 }, { "beat": 0, "value": 0 }], "times": 1 }));
        assert_eq!((k["is"]["len"].as_f64(), k["copies"].as_array().unwrap().len()), (Some(4.0), 1), "{k}");
        ok("set_automation_clip", json!({ "clip": k["copies"][0], "unique": true, "points": [{ "beat": 0, "value": 0.5 }] }));
        let v = ok("get_automation", json!({}));
        assert_eq!((v["patterns"].as_array().unwrap().len(), v["patterns"][0]["points"].as_array().unwrap().len(), v["lanes"][2]["clips"][1]["start"].as_f64()), (2, 2, Some(8.0)), "{v}");
        ok("set_automation_clip", json!({ "clip": k["copies"][0], "remove": true }));
        ok("set_automation_clip", json!({ "clip": k["clip"], "to_points": true }));
        assert_eq!(ok("get_automation", json!({}))["patterns"], json!([]));
        ok("set_automation", json!({ "target": vol, "remove": true }));
        let m = ok("set_modulator", json!({ "settings": { "name": "Wob", "shape": "SawUp", "beats": 0.5, "source": "Lead" }, "routes": [{ "target": { "kind": "track_pan", "track": lead }, "amount": 0.3 }] }))["modulator"].clone();
        ok("set_modulator", json!({ "modulator": m, "settings": { "kind": "Steps" } }));
        let v = ok("get_automation", json!({}));
        assert_eq!(v["lanes"][0]["target"], json!({ "kind": "track_volume", "track": lead }));
        assert_eq!((v["lanes"][0]["points"][0]["beat"].as_f64(), v["lanes"][0]["points"][0]["ease"].as_str(), v["lanes"][1]["target"]["param"].as_str()), (Some(0.0), Some("InOut"), Some("Mix")), "{v}");
        assert_eq!((&v["modulators"][0]["kind"], &v["modulators"][0]["shape"], &v["modulators"][0]["routes"][0]["target"]["kind"]), (&json!("Steps"), &json!("SawUp"), &json!("track_pan")), "{v}");
        let v = ok("get_project", json!({}));
        assert_eq!((&v["loop"], &v["markers"][1]["name"], &v["key"], &v["scale"]), (&json!({ "start": 1.0, "end": 3.0, "on": true }), &json!("Drop"), &json!("F#"), &json!("Dorian")), "{v}");
        assert_eq!((v["tempo_changes"][0]["bpm"].as_f64(), v["signatures"][0]["den"].as_u64()), (Some(180.0), Some(8)));
        let t = v["tracks"].as_array().unwrap().iter().find(|t| t["id"] == lead).unwrap();
        assert_eq!((&t["sends"][0]["to"], &t["sends"][0]["pre"], &t["invert"], &t["instruments"][0]["transpose"], &t["effects"][0]["sidechain"]), (&bus, &json!(true), &json!(true), &json!(-12), &bus), "{t}");

        // what can't be is refused and changes nothing
        let same = crate::daw::file::edit_fingerprint(&daw);
        for (name, args) in [
            ("set_loop", json!({ "start": 5, "end": 2 })),
            ("set_tempo", json!({ "bpm": 90, "changes": [{ "beat": 4, "bpm": 5 }] })),
            ("split_clip", json!({ "clip": halves[0], "at": 99 })),
            ("set_clip", json!({ "clip": halves[0], "gain": 2 })),
            ("set_send", json!({ "track": "Bus", "to": "Bus" })),
            ("set_send", json!({ "track": "Bus", "to": "Lead" })),
            ("set_effect", json!({ "effect": a, "mix": 0.1, "sidechain": "Bus" })),
            ("set_automation", json!({ "target": { "kind": "track_pan", "track": "Lead" }, "points": [{ "beat": 0, "value": 3 }] })),
            ("set_automation_clip", json!({ "target": { "kind": "track_pan", "track": "Lead" }, "len": 4 })),
            ("set_automation_clip", json!({ "target": { "kind": "track_pan", "track": "Lead" }, "start": 0, "pattern": 9999 })),
            ("separate_stems", json!({ "clip": 999_999 })),
            ("separation_models", json!({ "download": "everything" })),
            ("improve_sample", json!({})),
            ("improve_sample", json!({ "path": "/nowhere/at/all.wav" })),
            ("audikus", json!({ "wave": "saw" })),
            ("audikus", json!({ "clip": 999_999, "wave": "saw" })),
            ("audikus", json!({ "clip": clip, "wave": "kazoo" })),
            ("audikus", json!({ "clip": clip, "wave": "saw", "settings": { "wobble": 1 } })),
            ("audikus", json!({ "clip": clip, "wave": "saw", "zones": [{ "wave": "sine", "lo": 200, "hi": 100 }] })),
            ("set_automation", json!({ "target": { "kind": "param", "device": a, "param": "nope" }, "points": [{ "beat": 0, "value": 0 }] })),
            ("set_modulator", json!({ "settings": { "wobble": 1 } })),
            ("render", json!({ "path": "a.wav", "from": 3, "to": 1 })),
            ("render", json!({ "path": "a.mp4", "stems": "mix" })),
        ] {
            let (err, v) = tool(&mut daw, &mut db, name, args.clone());
            assert!(err, "{name} {args}: {v}");
        }
        assert_eq!(crate::daw::file::edit_fingerprint(&daw), same);

        // notes as clips, and those as notes again
        let (err, v) = tool(&mut daw, &mut db, "add_track", json!({ "kind": "instrument", "name": "Cut" }));
        let cut = v["track"].as_u64().unwrap();
        assert!(!err);
        let sound = std::sync::Arc::new(crate::audio::AudioBuf::from_channels(vec![(0..24_000).map(|i| (i as f32 * 0.05).sin() * 0.5).collect()], 48_000));
        daw.load_sample_into(cut, None, sound, "hm", None, Some((60, 0.0)));
        tool(&mut daw, &mut db, "add_midi_clip", json!({ "track": cut, "start": 0, "length": 4, "notes": [{ "key": 60, "start": 0, "length": 0.5 }, { "key": 64, "start": 2, "length": 0.5 }] }));
        let (err, v) = tool(&mut daw, &mut db, "turn_clips", json!({ "track": cut, "to": "clips" }));
        assert!(!err && v["made"] == 2, "{v}");
        let (err, w) = tool(&mut daw, &mut db, "turn_clips", json!({ "track": v["tracks"][0], "to": "notes" }));
        assert!(!err && w["made"] == 2, "{w}");
        assert!(tool(&mut daw, &mut db, "turn_clips", json!({ "track": cut, "to": "notes" })).0, "no audio on it");
        assert!(tool(&mut daw, &mut db, "turn_clips", json!({ "clips": [999_999], "to": "notes" })).0);

        // a freeze and a bounce are done when the call returns, and make sound
        tool(&mut daw, &mut db, "set_automation", json!({ "target": { "kind": "track_volume", "track": "Lead" }, "remove": true }));
        let (err, v) = tool(&mut daw, &mut db, "bounce_track", json!({ "track": "Lead" }));
        assert!(!err, "{v}");
        assert!(daw.project.track(v["track"].as_u64().unwrap()).unwrap().clips[0].len > 1.0);
        let (err, v) = tool(&mut daw, &mut db, "freeze_track", json!({ "track": "Lead" }));
        assert!(!err && daw.project.track(lead.as_u64().unwrap()).unwrap().frozen.is_some(), "{v}");
    }

    /// A project opened headless plays its samplers in a render that comes first, before
    /// anything else made them ready; a part of the song leaves the loop alone.
    #[test]
    fn first_render_has_sound() {
        let sr = 48_000;
        let mut daw = crate::daw::DawState::new();
        let t = daw.add_track(crate::daw::project::TrackKind::Instrument);
        let mut buf = crate::audio::AudioBuf::new(1, sr as usize, sr);
        buf.channels[0].iter_mut().enumerate().for_each(|(i, v)| *v = (i as f32 * 0.05).sin() * 0.5);
        let slot = daw.load_sample_into(t, None, std::sync::Arc::new(buf), "sine", None, None).unwrap();
        let s = daw.project.track_mut(t).unwrap().instruments.iter_mut().find(|s| s.id == slot).unwrap().sampler_mut().unwrap();
        // (made on a thread of its own)
        s.settings.flatten = true;
        let mut db = crate::plugins::db::PluginDb::new();
        tool(&mut daw, &mut db, "add_midi_clip", json!({ "track": t, "start": 0, "length": 4, "notes": [{ "key": 60, "start": 0, "length": 1 }, { "key": 62, "start": 2, "length": 1 }] }));
        let dir = std::env::temp_dir().join(format!("karvus_first_render_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("p.karvus");
        crate::daw::file::save(&mut daw, &file).unwrap();
        let mut daw = crate::daw::DawState::new();
        crate::daw::file::load(&mut daw, &file).unwrap();
        let (a, b) = (daw.project.loop_start, daw.project.loop_end);
        let out = dir.join("part.wav");
        let (err, v) = tool(&mut daw, &mut db, "render", json!({ "path": out, "from": 0, "to": 3, "bits": 16 }));
        assert!(!err, "{v}");
        let (got, _) = crate::daw::DawState::load_audio(&out, sr).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(got.channels[0].iter().any(|v| v.abs() > 0.05), "silent");
        let secs = got.len() as f64 / got.sample_rate as f64;
        assert!((secs - daw.project.beats_to_secs(3.0)).abs() < 0.05, "{secs}");
        assert_eq!((daw.project.loop_start, daw.project.loop_end), (a, b));
    }

    /// Video through MCP: scenes with gaps and slots by track name, a sub-scene, cues by scene
    /// name with transitions, a track's flip and a video effect set by parameter name; bad
    /// references are errors and the whole set is one undo step.
    #[test]
    fn video_scenes_cues_and_effects() {
        use crate::video::model::{FlipMode, Transition};
        let mut daw = crate::daw::DawState::new();
        let mut db = crate::plugins::db::PluginDb::new();
        let (_, v) = tool(&mut daw, &mut db, "add_track", json!({ "kind": "instrument", "name": "Bass" }));
        let bass = v["track"].as_u64().unwrap();
        let (_, v) = tool(&mut daw, &mut db, "add_track", json!({ "kind": "instrument", "name": "Kick" }));
        let kick = v["track"].as_u64().unwrap();
        let (err, v) = tool(&mut daw, &mut db, "set_video", json!({ "width": 1920, "height": 1080, "scenes": [
            { "name": "Intro", "cols": 3, "rows": 3, "gap": 0.1, "slots": [{ "track": "Bass", "col": 2, "row": 0 }, { "track": kick, "col": 0, "row": 2, "w": 3 }] },
            { "name": "Drop", "cols": 2, "rows": 2, "slots": [{ "track": "Kick", "col": 0, "row": 1, "w": 2 }],
              "layers": [{ "area": [0.5, 0.0, 1.0, 0.5], "slots": [{ "track": "Bass" }] }] }
        ], "cues": [{ "beat": 16, "scene": "Drop", "transition": "Morph", "len": 1, "ease": "Back" }, { "beat": 0, "scene": "intro" }] }));
        assert!(!err, "{v}");
        let vs = &daw.project.video;
        assert_eq!((vs.width, vs.height, vs.scenes.len(), vs.cues.len()), (1920, 1080, 2, 2));
        let intro = &vs.scenes[0];
        assert!((intro.grid.gap - 0.1).abs() < 1e-6 && intro.grid.slots[0].track == bass && intro.grid.slots[1].w == 3 && intro.grid.slots[0].w == 1);
        assert_eq!(vs.scenes[1].layers[0].grid.slots[0].track, bass);
        assert_eq!(vs.cues[0].beat, 0.0, "cues are sorted");
        assert_eq!((vs.cues[1].scene, vs.cues[1].transition), (vs.scenes[1].id, Transition::Morph));
        let (_, g) = tool(&mut daw, &mut db, "get_video", json!({}));
        assert_eq!(g["scenes"][0]["name"], "Intro", "{g}");
        assert!(g["tracks"].as_array().unwrap().iter().any(|t| t["track"] == bass));
        for bad in [json!({ "scenes": [{ "slots": [{ "track": "Nobody" }] }] }), json!({ "cues": [{ "beat": 0, "scene": "Outro" }] }), json!({ "cues": [{ "beat": 0, "scene": "Drop", "transition": "Teleport" }] })] {
            let (err, _) = tool(&mut daw, &mut db, "set_video", bad);
            assert!(err, "a bad reference is an error");
        }
        assert_eq!(daw.project.video.cues.len(), 2, "a failed call changes nothing");

        let (err, _) = tool(&mut daw, &mut db, "set_track_video", json!({ "track": "Bass", "settings": { "flip": "ByBeat", "end": "Hide" } }));
        assert!(!err);
        assert_eq!(daw.project.track(bass).unwrap().video.flip, FlipMode::ByBeat);
        let (_, list) = tool(&mut daw, &mut db, "list_video_fx", json!({}));
        assert!(list["With the notes"].as_array().unwrap().iter().any(|k| k == "Hit zoom") && list.as_object().unwrap().len() > 10, "{list}");
        let (_, list) = tool(&mut daw, &mut db, "list_video_fx", json!({ "find": "lens flare" }));
        assert!(list["result"].as_array().unwrap().iter().any(|k| k["name"] == "Lens Flare" && k["params"].as_array().is_some_and(|p| !p.is_empty())), "{list}");
        let (err, v) = tool(&mut daw, &mut db, "add_video_fx", json!({ "track": kick, "kind": "Hit", "params": { "curve": "Swell", "Amount": 0.6 } }));
        assert!(!err, "{v}");
        let fx = &daw.project.track(kick).unwrap().video.fx[0];
        assert_eq!((fx.p(0), fx.p(1)), (2.0, 0.6));
        let (err, _) = tool(&mut daw, &mut db, "add_video_fx", json!({ "track": kick, "kind": "Hit", "params": { "Wobble": 1 } }));
        assert!(err);
        let (err, _) = tool(&mut daw, &mut db, "add_video_fx", json!({ "track": kick, "remove": v["effect"] }));
        assert!(!err && daw.project.track(kick).unwrap().video.fx.is_empty());

        // undo steps back through the effect, the flip, then the scenes and cues
        for _ in 0..3 {
            tool(&mut daw, &mut db, "undo", json!({}));
        }
        assert_eq!(daw.project.track(bass).unwrap().video.flip, crate::video::model::TrackVideo::default().flip);
        tool(&mut daw, &mut db, "undo", json!({}));
        assert!(daw.project.video.scenes.is_empty() && daw.project.video.cues.is_empty());
    }

    /// Find sounds through MCP: a scan of the finder's test film lists its kick, and a found
    /// sound goes into a new sub-sampler and onto an audio track.
    /// A raw hit: what would be done, then done, matched, saved and put into the song.
    #[test]
    fn improve_a_sample() {
        let dir = std::env::temp_dir().join(format!("karvus_mcp_improve_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (wav, out) = (dir.join("hit.wav"), dir.join("better.wav"));
        let raw = crate::improve::tests::raw_hit();
        crate::audio::save_wav(&wav, &raw, crate::audio::WavFormat::Float32, &Default::default()).unwrap();
        let mut daw = crate::daw::DawState::new();
        let mut db = crate::plugins::db::PluginDb::new();
        let (err, v) = tool(&mut daw, &mut db, "improve_sample", json!({ "path": wav, "type": "snare", "values": { "punch_db": 6 } }));
        assert!(!err && v["status"] == "done" && v["type"] == "Snare" && v["values"]["punch_db"] == 6.0, "{v}");
        assert!(v["set_by_hand"] == json!(["punch_db"]) && v["steps"]["Rumble cut"]["why"].as_str().is_some_and(|w| w.contains("Hz")), "{v}");
        assert!(v.get("track").is_none());
        let (err, v) = tool(&mut daw, &mut db, "improve_sample", json!({ "path": wav, "preset": "hard hitting", "match": true, "save": out, "as": "sampler", "name": "Better" }));
        assert!(!err && v["distance_after"].as_f64() < v["distance_before"].as_f64(), "{v}");
        let (saved, _) = crate::audio::load_file(&out).unwrap();
        assert!(saved.len() < raw.len());
        let t = daw.project.track(v["track"].as_u64().unwrap()).unwrap();
        let s = t.instruments[0].sampler().unwrap();
        assert_eq!((s.sample_name.as_str(), s.sample.as_ref().unwrap().duration_secs() > 0.1), ("Better", true));
        for bad in [json!({ "type": "gong" }), json!({ "values": { "wobble": 1 } }), json!({ "preset": "nope" }), json!({ "amount": "much" }), json!({ "as": "poem" })] {
            let mut a = bad.clone();
            a["path"] = json!(wav);
            assert!(tool(&mut daw, &mut db, "improve_sample", a).0, "{bad}");
        }
        // only a new sound is written, never over the one it came from or another kind of file
        let (script, before) = (dir.join("run.sh"), std::fs::read(&wav).unwrap());
        std::fs::write(&script, "mine").unwrap();
        for bad in [&script, &wav, &dir.join("no/such.wav")] {
            assert!(tool(&mut daw, &mut db, "improve_sample", json!({ "path": wav, "save": bad })).0, "{bad:?}");
        }
        assert!(std::fs::read(&script).unwrap() == b"mine" && std::fs::read(&wav).unwrap() == before);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Audikus on a clip: a new track under it, its notes, and files.
    #[test]
    fn audikus_rebuilds_a_clip() {
        let dir = std::env::temp_dir().join(format!("karvus_mcp_audikus_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("tone.wav");
        let x: Vec<f32> = (0..44100).map(|i| (i as f32 * 0.0627).sin() * 0.3).collect();
        crate::audio::save_wav(&wav, &crate::audio::AudioBuf::from_channels(vec![x], 44100), crate::audio::WavFormat::Float32, &Default::default()).unwrap();
        let mut daw = crate::daw::DawState::new();
        let mut db = crate::plugins::db::PluginDb::new();
        let out = dir.join("out.v2");
        let (err, v) = tool(&mut daw, &mut db, "audikus", json!({ "path": wav, "wave": "saw", "preset": "balanced", "settings": { "stems": true, "bits": 24, "noise": 50 }, "midi": true, "save": out }));
        assert!(!err && v["status"] == "done", "{v}");
        assert_eq!((v["files"].as_array().unwrap().len(), v["midi"]["notes"].as_u64()), (3, Some(1)), "{v}");
        assert!(dir.join("out.v2 (noise).wav").is_file());
        // never over what it is made from, by a stem's name either
        let own = dir.join("x (noise).wav");
        std::fs::copy(&wav, &own).unwrap();
        for (path, save) in [(&wav, &wav), (&own, &dir.join("x")), (&wav, &dir.join("no/such.wav"))] {
            let before = std::fs::read(path).unwrap();
            assert!(tool(&mut daw, &mut db, "audikus", json!({ "path": path, "wave": "saw", "settings": { "stems": true, "noise": 50 }, "place": false, "save": save })).0, "{save:?}");
            assert!(std::fs::read(path).unwrap() == before);
        }
        assert!(!dir.join("x.wav").exists());
        let t = v["track"].as_u64().unwrap();
        let clip = daw.project.track(t).unwrap().clips[0].id;
        // nor over a sound the song uses, named by its clip alone
        let used = dir.join("used.wav");
        std::fs::copy(&wav, &used).unwrap();
        let at = daw.project.tracks.iter().position(|x| x.id == t).unwrap();
        if let crate::daw::project::ClipData::Audio(x) = &mut daw.project.tracks[at].clips[0].data {
            x.path = Some(used.clone());
        }
        let before = std::fs::read(&used).unwrap();
        let (err, v) = tool(&mut daw, &mut db, "audikus", json!({ "clip": clip, "wave": "saw", "place": false, "save": used }));
        assert!(err && v.to_string().contains("the song uses"), "{v}");
        assert!(std::fs::read(&used).unwrap() == before);
        // nor through a link, also one that leads nowhere yet
        #[cfg(unix)]
        for to in ["run.sh", "nothing.sh"] {
            let (link, to) = (dir.join("link.wav"), dir.join(to));
            if to.ends_with("run.sh") {
                std::fs::write(&to, "mine").unwrap();
            }
            std::os::unix::fs::symlink(&to, &link).unwrap();
            for name in ["audikus", "improve_sample"] {
                assert!(tool(&mut daw, &mut db, name, json!({ "path": wav, "wave": "saw", "place": false, "save": link })).0, "{name}");
            }
            assert!(std::fs::read(&to).map_or(true, |b| b == b"mine"));
            std::fs::remove_file(&link).unwrap();
        }
        assert!(!dir.join("nothing.sh").exists());
        // the result again, out of the target itself, with half of it replaced
        let (err, v) = tool(&mut daw, &mut db, "audikus", json!({ "clip": clip, "wave_path": wav, "mode": "loop", "from": 0.5, "zones": [{ "wave": "sine", "lo": 20, "hi": 200 }] }));
        assert!(!err && v["spectral_match_percent"].as_f64().is_some_and(|m| m > 20.0), "{v}");
        let parts = &daw.project.track(t).unwrap().clips;
        assert_eq!(parts.iter().map(|c| c.muted).collect::<Vec<_>>(), [false, true]);
        assert_eq!(daw.project.track(v["track"].as_u64().unwrap()).unwrap().clips[0].start, parts[1].start);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Surround sound: the centre alone for a clip, a sample, a cut, the finder and a film clip;
    /// what a file hasn't got is an error, and the choice is saved.
    #[test]
    fn speakers_and_tracks_of_a_film() {
        use crate::daw::project::ClipData;
        use crate::video::hear::{self, tests::level, Hear, Part};
        let dir = std::env::temp_dir().join(format!("karvus_mcp_hear_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let film = dir.join("film.mkv");
        if !hear::tests::film(&film, true) {
            return;
        }
        let (mut daw, mut db) = (crate::daw::DawState::new(), crate::plugins::db::PluginDb::new());
        // is it the centre (500 Hz), and nothing of the left (300 Hz)?
        let speech = |b: &crate::audio::AudioBuf| {
            let (a, n) = (b.len() / 8, b.len() / 2);
            let x = &b.channels[0][a..a + n];
            (level(x, b.sample_rate, 500.0) > 0.1, level(x, b.sample_rate, 300.0) > 0.05)
        };
        let sound = |d: &crate::daw::DawState, id: u64| match &d.project.clip(id).unwrap().1.data {
            ClipData::Audio(a) => speech(a.original()),
            _ => panic!("no sound"),
        };
        let (err, v) = tool(&mut daw, &mut db, "media_info", json!({ "path": film }));
        assert!(!err && v["audio_tracks"][0]["language"] == "ger" && v["audio_tracks"][1]["hear"][1] == "centre", "{v}");
        let (_, v) = tool(&mut daw, &mut db, "add_audio_clip", json!({ "path": film }));
        let clip = v["clip"].as_u64().unwrap();
        assert_eq!(sound(&daw, clip), (true, true));
        // the clip's menu
        daw.hear_clip(clip, Hear { track: 2, part: Part::Centre }).unwrap();
        assert_eq!(sound(&daw, clip), (true, false));
        assert!(daw.hear_clip(clip, Hear { track: 1, part: Part::Centre }).is_err());
        assert_eq!(sound(&daw, clip), (true, false), "it keeps what it has");
        daw.undo();
        assert_eq!(sound(&daw, clip), (true, true));

        for (args, good) in [(json!({ "hear": "centre" }), true), (json!({ "hear": "center", "audio_track": 2 }), true), (json!({ "hear": "centre", "audio_track": 1 }), false), (json!({ "audio_track": 7 }), false), (json!({ "hear": "left" }), false)] {
            let mut a = json!({ "path": film, "start": 0, "length": 1.5, "as": "clip" });
            a.as_object_mut().unwrap().extend(args.as_object().unwrap().clone());
            let (err, v) = tool(&mut daw, &mut db, "use_sound", a);
            assert_eq!(err, !good, "{args} {v}");
            if good {
                assert_eq!(sound(&daw, v["clip"].as_u64().unwrap()), (true, false));
            }
        }
        let (err, s) = tool(&mut daw, &mut db, "add_sample", json!({ "label": "Quote", "path": film, "start": 0, "length": 1 }));
        assert!(!err, "{s}");
        let (err, s) = tool(&mut daw, &mut db, "change_sample", json!({ "sample": s["id"], "hear": "centre" }));
        assert!(!err && s["from"]["hear"] == "centre", "{s}");
        // another part of it: still the centre
        let (err, s) = tool(&mut daw, &mut db, "change_sample", json!({ "sample": s["id"], "start": 0.5, "length": 1 }));
        assert!(!err && s["from"]["hear"] == "centre", "{s}");
        assert_eq!(speech(&daw.project.samples[0].buf), (true, false));
        for h in ["all", "centre"] {
            let (err, v) = tool(&mut daw, &mut db, "find_sounds", json!({ "path": film, "hear": h }));
            assert!(!err && v["status"] == "done", "{v}");
        }

        let (err, v) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": [{ "op": "add", "path": film, "start": 0 }] }));
        assert!(!err, "{v}");
        let of_film = |d: &crate::daw::DawState| d.project.video.film.all_clips().find(|c| c.path().is_some()).cloned().unwrap();
        let c = of_film(&daw);
        assert_eq!(sound(&daw, c.sound.unwrap().clip), (true, true));
        let (err, v) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": [{ "op": "set", "clip": c.id, "set": { "hear": { "part": "centre" } } }] }));
        assert!(!err, "{v}");
        let c = of_film(&daw);
        assert_eq!(sound(&daw, c.sound.unwrap().clip), (true, false));
        // both halves of a cut one, also at another speed
        let (err, v) = tool(&mut daw, &mut db, "edit_film", json!({ "edits": [{ "op": "split", "at": c.start + c.len / 2.0 }] }));
        assert!(!err, "{v}");
        for c in daw.project.video.film.all_clips().filter(|c| c.path().is_some()) {
            assert!(c.hear.part == Part::Centre);
            assert_eq!(sound(&daw, c.sound.unwrap().clip), (true, false));
        }
        let song = dir.join("song.karvus");
        assert!(!tool(&mut daw, &mut db, "save", json!({ "path": song })).0);
        crate::daw::file::load(&mut daw, &song).unwrap();
        assert_eq!(of_film(&daw).hear.part, Part::Centre);
        assert_eq!(daw.project.samples[0].from.as_ref().unwrap().hear.part, Part::Centre);
        let d = crate::settings::get().finder_detect;
        for h in [Hear::default(), Hear { track: 0, part: Part::Centre }] {
            crate::finder::cache_file(&film, &d, h).map(std::fs::remove_file);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_cut_picture_is_saved() {
        let dir = std::env::temp_dir().join(format!("karvus_mcp_cut_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let film = dir.join("film.mp4");
        let ok = std::process::Command::new(crate::video::tool("ffmpeg")).args(["-v", "error", "-y", "-f", "lavfi", "-i", "testsrc=s=160x90:r=25:d=3", "-f", "lavfi", "-i", "sine=440:d=3", "-shortest"]).arg(&film).status().unwrap();
        assert!(ok.success());
        let (mut daw, mut db) = (crate::daw::DawState::new(), crate::plugins::db::PluginDb::new());
        let (err, v) = tool(&mut daw, &mut db, "add_sample", json!({ "label": "Quote", "path": film, "start": 1, "length": 1 }));
        assert!(!err, "{v}");
        // (from the very start of the film: a part of it all the same)
        let (err, v) = tool(&mut daw, &mut db, "add_sample", json!({ "label": "Kick", "path": film, "start": 0, "length": 1 }));
        assert!(!err, "{v}");
        let song = dir.join("song.karvus");
        let (err, v) = tool(&mut daw, &mut db, "save", json!({ "path": song }));
        assert!(!err, "{v}");
        let mut back = crate::daw::DawState::new();
        crate::daw::file::load(&mut back, &song).unwrap();
        assert!(back.project.samples[0].video.is_some(), "saved before its picture was cut");
        let cut = back.project.samples[1].video.clone().unwrap();
        assert!(cut != film && crate::video::media::probe(&cut).unwrap().duration < 1.5, "{cut:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_and_use_sounds() {
        let (x, _) = crate::finder::tests::film();
        let dir = std::env::temp_dir().join(format!("karvus_mcp_finder_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("film.wav");
        let buf = crate::audio::AudioBuf { channels: vec![x], sample_rate: crate::finder::SR };
        crate::audio::save_wav(&wav, &buf, crate::audio::WavFormat::Float32, &Default::default()).unwrap();
        let mut daw = crate::daw::DawState::new();
        let mut db = crate::plugins::db::PluginDb::new();
        let (err, v) = tool(&mut daw, &mut db, "find_sounds", json!({ "path": wav, "categories": ["Kick", "Held note"], "count": 2 }));
        assert!(!err && v["status"] == "done", "{v}");
        let kick = &v["sounds"]["Kick"][0];
        assert!(kick["start"].as_f64().is_some_and(|t| t > 0.0) && kick["length"].as_f64().is_some_and(|l| l > 0.0), "{v}");
        assert!(v["sounds"].get("Hat").is_none(), "only the categories asked for");
        let (err, _) = tool(&mut daw, &mut db, "find_sounds", json!({ "path": wav, "categories": ["Kazoo"] }));
        assert!(err, "an unknown category is an error");

        let (_, v) = tool(&mut daw, &mut db, "add_track", json!({ "kind": "instrument", "name": "Kit" }));
        let tid = v["track"].as_u64().unwrap();
        let args = |extra: Value| {
            let mut a = json!({ "path": wav, "start": kick["start"], "length": kick["length"], "track": tid });
            a.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            a
        };
        let (err, v) = tool(&mut daw, &mut db, "use_sound", args(json!({})));
        assert!(!err && v["sub"] == 0, "{v}");
        let (err, v) = tool(&mut daw, &mut db, "use_sound", args(json!({ "sub": "new", "root": 48.5 })));
        assert!(!err && v["sub"] == 1, "{v}");
        let s = daw.project.track(tid).unwrap().instruments[0].sampler().unwrap();
        assert_eq!(s.subs.len(), 1);
        assert!(s.sample.is_some() && s.subs[0].s.sample.is_some());
        assert!((s.subs[0].s.settings.root - 48.5).abs() < 1e-3, "the root key is set");
        // sampler settings: a ping-pong loop and flatten on every unit, nested fields merge
        let (err, v) = tool(&mut daw, &mut db, "set_sampler", json!({ "track": tid, "sub": "all", "settings": { "loop_mode": "PingPong", "loop_start": 0.2, "loop_end": 0.9, "flatten": true, "filter": { "reso": 0.5 } } }));
        assert!(!err, "{v}");
        let s = daw.project.track(tid).unwrap().instruments[0].sampler().unwrap();
        for u in [&s.settings, &s.subs[0].s.settings] {
            assert!(u.loop_mode == crate::daw::sampler::LoopMode::PingPong && u.flatten && (u.loop_end - 0.9).abs() < 1e-9);
        }
        assert!((s.subs[0].s.settings.root - 48.5).abs() < 1e-3, "untouched settings stay");
        assert!((s.settings.filter.reso - 0.5).abs() < 1e-9 && s.settings.filter.cutoff_hz > 1000.0, "a nested field merges");
        let (_, v) = tool(&mut daw, &mut db, "get_sampler", json!({ "track": tid, "sub": 1 }));
        assert_eq!(v["settings"]["loop_mode"], "PingPong", "{v}");
        // a preset, changed: the unit keeps its root
        let (err, v) = tool(&mut daw, &mut db, "set_sampler", json!({ "track": tid, "sub": 1, "preset": "Voice: clear words", "settings": { "stretch": { "mode": "Beats", "beats": 2.0 }, "glide_mode": "Always" } }));
        assert!(!err, "{v}");
        let u = daw.project.track(tid).unwrap().instruments[0].sampler().unwrap().subs[0].s.settings.clone();
        assert!((u.root - 48.5).abs() < 1e-3 && u.glide_mode == crate::daw::voicing::GlideMode::Always && !u.flatten);
        assert_eq!((u.pitch.algo, u.stretch.engine.algo, u.stretch.beats), (crate::dsp::pitch::PitchAlgo::VoiceClear, crate::dsp::stretch::StretchAlgo::VoiceSpeech, 2.0));
        let (err, v) = tool(&mut daw, &mut db, "set_sampler", json!({ "track": tid, "preset": "nope" }));
        assert!(err && v.to_string().contains("Wide pad"), "{v}");
        for bad in [json!({ "loopmode": "Forward" }), json!({ "loop_mode": "Sideways" }), json!({ "filter": { "mix": 0.5 } })] {
            let (err, _) = tool(&mut daw, &mut db, "set_sampler", json!({ "track": tid, "settings": bad }));
            assert!(err, "a wrong setting is an error");
        }
        let (err, _) = tool(&mut daw, &mut db, "set_sampler", json!({ "track": tid, "sub": 5, "settings": { "flatten": false } }));
        assert!(err, "a missing sub-sampler is an error");
        let (err, v) = tool(&mut daw, &mut db, "use_sound", json!({ "path": wav, "start": 1.0, "length": 0.5, "as": "clip", "beat": 2 }));
        assert!(!err, "{v}");
        let c = daw.project.clip(v["clip"].as_u64().unwrap()).unwrap().1;
        assert_eq!(c.start, 2.0);

        // samples of the bin: every place changes with them
        let (err, s) = tool(&mut daw, &mut db, "add_sample", json!({ "label": "Kick", "path": wav, "start": kick["start"], "length": kick["length"] }));
        assert!(!err && s["name"] == "Kick 1" && s["uses"] == 0, "{s}");
        for beat in [8, 12] {
            assert!(!tool(&mut daw, &mut db, "use_sample", json!({ "sample": s["id"], "beat": beat })).0);
        }
        let was = daw.project.samples[0].buf.clone();
        let (err, s) = tool(&mut daw, &mut db, "change_sample", json!({ "sample": s["id"], "label": "Drum", "start": 1.0, "length": 1.0 }));
        assert!(!err && s["uses"] == 2 && s["label"] == "Drum" && daw.project.uses_of(&was) == 0, "{s}");
        assert_eq!(tool(&mut daw, &mut db, "list_samples", json!({})).1["samples"].as_array().unwrap().len(), 1);
        assert!(tool(&mut daw, &mut db, "change_sample", json!({ "sample": 999_999, "name": "x" })).0);
        // downloaded: one, or several in an archive; never over the source
        let cut = json!([{ "start": kick["start"], "length": kick["length"], "root": 48.5, "name": "kick" }, { "start": 1.0, "length": 0.5 }]);
        for to in ["s.zip", "s.tar.gz", ""] {
            let (err, v) = tool(&mut daw, &mut db, "download_sounds", json!({ "path": wav, "to": dir.join(to), "sounds": cut }));
            assert!(!err && v["sounds"] == 2, "{v}");
        }
        assert!(dir.join("s.zip").is_file() && dir.join("s.tar.gz").is_file() && dir.join("001 kick.wav").is_file());
        for (to, sounds) in [("film.wav", json!([cut[0]])), ("two.wav", cut.clone()), ("nowhere/s.zip", cut.clone()), ("no folder", cut.clone()), ("s.zip", json!([]))] {
            assert!(tool(&mut daw, &mut db, "download_sounds", json!({ "path": wav, "to": dir.join(to), "sounds": sounds })).0, "{to}");
        }
        // (a recording has no video to save)
        assert!(tool(&mut daw, &mut db, "download_sounds", json!({ "path": wav, "to": dir.join("v.zip"), "sounds": cut, "video": true })).0 && !dir.join("v.zip").exists());
        // the song as an archive: a copy
        let before = daw.project.path.clone();
        let (err, v) = tool(&mut daw, &mut db, "save", json!({ "path": dir.join("Song.tar.gz") }));
        assert!(!err && daw.project.path == before, "{v}");
        let song = crate::daw::file::pack::open(&dir.join("Song.tar.gz"), &dir, &Default::default()).unwrap();
        assert!(crate::daw::file::missing(&song).unwrap().is_empty());

        if let Some(cache) = crate::finder::cache_file(&wav, &crate::settings::get().finder_detect, Default::default()) {
            let _ = std::fs::remove_file(cache);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The live link: a client with the token reaches the UI side, one without is refused.
    #[test]
    fn live_link_needs_the_token() {
        let dir = std::env::temp_dir().join(format!("karvus-mcp-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("link.json");
        let server = LiveServer::start_at(path.clone(), || {}).unwrap();
        let link: Link = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        // the UI side: answer pings until told to stop
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop2 = stop.clone();
        let ui = std::thread::spawn(move || {
            while !stop2.load(std::sync::atomic::Ordering::Relaxed) {
                for r in server.poll() {
                    let _ = r.reply.send(handle(&r.msg, &mut |_, _| Ok(Value::Null)));
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            drop(server);
        });
        let mut ok = link.connect().unwrap();
        writeln!(ok, "{}", json!({ "jsonrpc": "2.0", "id": 7, "method": "ping" })).unwrap();
        let mut line = String::new();
        BufReader::new(ok.try_clone().unwrap()).read_line(&mut line).unwrap();
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap()["id"], 7);

        let bad = Link { port: link.port, token: "0".repeat(48), pid: link.pid };
        // the server hangs up on a wrong token, so any step here may fail: that's a refusal too
        if let Ok(mut c) = bad.connect() {
            if writeln!(c, "{}", json!({ "jsonrpc": "2.0", "id": 8, "method": "ping" })).is_ok() {
                c.set_read_timeout(Some(std::time::Duration::from_secs(5))).unwrap();
                let mut line = String::new();
                let n = BufReader::new(c).read_line(&mut line).unwrap_or(0);
                assert_eq!(n, 0, "no answer without the token: {line}");
            }
        }

        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        ui.join().unwrap();
        assert!(!path.exists(), "the link file goes with the server");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
