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

pub mod tools;

use anyhow::{anyhow, Context as _, Result};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};

/// The MCP revision spoken (older clients get their own back if it is one we know).
pub const PROTOCOL: &str = "2025-06-18";
const KNOWN: [&str; 3] = ["2025-06-18", "2025-03-26", "2024-11-05"];

const INSTRUCTIONS: &str = "Karvus is a DAW and sample editor for YTPMV and sample-based music. Start with get_project to see the tracks, clips and devices (and their ids). Beats are quarter notes from the song start. Middle C is C5 in Karvus's default note naming (FL Studio's). Every change is one undo step in Karvus.";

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
                    Ok(v) => json!({ "content": [{ "type": "text", "text": text_of(&v) }], "structuredContent": wrap(v), "isError": false }),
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
    eprintln!("karvus --mcp: headless{}", project.as_ref().map(|p| format!(" on {}", p.display())).unwrap_or_default());
    let stdin = std::io::stdin();
    for line in stdin.lock().lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let reply = match serde_json::from_str::<Value>(&line) {
            Ok(msg) => handle(&msg, &mut |name, args| {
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

/// Where a running Karvus says how to reach it.
pub fn link_path() -> PathBuf {
    crate::platform::private_runtime_dir().unwrap_or_else(|_| crate::platform::cache_base().join("karvus")).join("karvus-mcp.json")
}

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
        let path = link_path();
        if !crate::platform::is_own_private_file(&path) {
            return None;
        }
        let l: Link = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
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
        Self::start_at(link_path(), wake)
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
                if pending.fetch_add(1, std::sync::atomic::Ordering::SeqCst) >= MAX_PENDING {
                    pending.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                    continue;
                }
                let (tx, token, wake, pending) = (tx.clone(), token.clone(), wake.clone(), pending.clone());
                std::thread::spawn(move || {
                    let _ = serve_conn(conn, &token, &tx, &*wake, &pending);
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

fn serve_conn(conn: std::net::TcpStream, token: &str, tx: &Sender<Request>, wake: &(dyn Fn() + Send + Sync), pending: &std::sync::atomic::AtomicUsize) -> Result<()> {
    let mut out = conn.try_clone()?;
    // the token must come at once, on one short line
    conn.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    let mut r = BufReader::new(conn);
    let first = read_line_capped(&mut r, MAX_TOKEN_LINE);
    pending.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    let first = first?.ok_or_else(|| anyhow!("closed"))?;
    if !same(first.trim().as_bytes(), token.as_bytes()) {
        return Err(anyhow!("wrong token"));
    }
    r.get_ref().set_read_timeout(None)?;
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
        assert!(crate::platform::is_own_private_file(f.0.as_path()), "a private file of ours");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(f.0.as_path(), std::fs::Permissions::from_mode(0o644)).unwrap();
            assert!(!crate::platform::is_own_private_file(f.0.as_path()), "others can read it");
            let link = f.0.as_path().with_extension("lnk");
            let _ = std::fs::remove_file(&link);
            std::os::unix::fs::symlink(f.0.as_path(), &link).unwrap();
            assert!(!crate::platform::is_own_private_file(&link), "a link");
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
