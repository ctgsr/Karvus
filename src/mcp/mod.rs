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

mod song;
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

    /// The timeline, clips, routing, racks, automation, freeze / bounce and parts of renders.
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
            ("set_automation", json!({ "target": { "kind": "param", "device": a, "param": "nope" }, "points": [{ "beat": 0, "value": 0 }] })),
            ("set_modulator", json!({ "settings": { "wobble": 1 } })),
            ("render", json!({ "path": "a.wav", "from": 3, "to": 1 })),
            ("render", json!({ "path": "a.mp4", "stems": "mix" })),
        ] {
            let (err, v) = tool(&mut daw, &mut db, name, args.clone());
            assert!(err, "{name} {args}: {v}");
        }
        assert_eq!(crate::daw::file::edit_fingerprint(&daw), same);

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

        if let Some(cache) = crate::finder::cache_file(&wav, &crate::settings::get().finder_detect) {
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
