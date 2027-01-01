//! Relays that are listened to: messages for me, until the `Inbox` is dropped.

use super::{check_relay, crypt, now, tls, Event, Keys};
use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::net::{IpAddr, Ipv4Addr, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{client::IntoClientRequest, Message, WebSocket};

type Ws = WebSocket<MaybeTlsStream<TcpStream>>;

/// Largest message taken from a relay.
const MAX_MESSAGE: usize = 1 << 20;

/// An address out on the net: not this computer's, nor one in its own network.
fn is_outside(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(a) => {
            let [x, y, z, _] = a.octets();
            !(a.is_private()
                || a.is_loopback()
                || a.is_link_local()
                || a.is_documentation()
                || x == 0
                || x >= 224
                || (x == 100 && y & 0xc0 == 64)
                || (x == 192 && y == 0 && z == 0)
                || (x == 198 && y & 0xfe == 18))
        }
        IpAddr::V6(a) => {
            let s = a.segments();
            let v4 = |hi: u16, lo: u16| is_outside(IpAddr::V4(Ipv4Addr::from((hi as u32) << 16 | lo as u32)));
            match s {
                // ones that stand for an IPv4 address: written in IPv6, NAT64, 6to4
                [0, 0, 0, 0, 0, 0xffff, hi, lo] | [0x64, 0xff9b, 0, 0, 0, 0, hi, lo] => v4(hi, lo),
                [0x2002, hi, lo, ..] => v4(hi, lo),
                // (Teredo, examples)
                [0x2001, 0 | 0xdb8, ..] => false,
                _ => s[0] & 0xe000 == 0x2000,
            }
        }
    }
}

/// May this relay be in one's own network? Only one from Settings; `ws://` is always this computer
/// (`check_relay`) and never taken from others. A name that someone else wrote can lead anywhere.
fn may_be_near(relay: &str, own: &[String]) -> bool {
    let bare = |r: &str| r.trim().trim_end_matches('/').to_string();
    relay.starts_with("ws://") || own.iter().any(|o| bare(o) == bare(relay))
}

pub(super) fn connect(relay: &str, patience: Duration) -> Result<Ws> {
    check_relay(relay)?;
    let req = relay.into_client_request().map_err(|e| anyhow!("{relay}: {e}"))?;
    let u = req.uri();
    let host = u.host().unwrap_or("").trim_matches(|c| c == '[' || c == ']').to_string();
    let port = u.port_u16().unwrap_or(if u.scheme_str() == Some("wss") { 443 } else { 80 });
    let mut addrs: Vec<_> = (host.as_str(), port).to_socket_addrs().with_context(|| format!("{relay}: can't find the server"))?.collect();
    // (the very addresses that are connected to below, so the name can't change its mind in between)
    if !may_be_near(relay, &crate::settings::get().nostr.relays) {
        addrs.retain(|a| is_outside(a.ip()));
        if addrs.is_empty() {
            bail!("{relay}: it is in a private network, and not one of your relays in Settings");
        }
    }
    let stream = addrs.iter().find_map(|a| TcpStream::connect_timeout(a, Duration::from_secs(10)).ok()).ok_or_else(|| anyhow!("{relay}: can't connect"))?;
    stream.set_read_timeout(Some(Duration::from_secs(15)))?;
    stream.set_write_timeout(Some(Duration::from_secs(15)))?;
    let cfg = tungstenite::protocol::WebSocketConfig::default().max_message_size(Some(MAX_MESSAGE)).max_frame_size(Some(MAX_MESSAGE));
    let (ws, _) = tungstenite::client_tls_with_config(req, stream, Some(cfg), Some(tungstenite::Connector::Rustls(tls()?))).map_err(|e| anyhow!("{relay}: {e}"))?;
    match ws.get_ref() {
        MaybeTlsStream::Plain(s) => s.set_read_timeout(Some(patience))?,
        MaybeTlsStream::Rustls(s) => s.sock.set_read_timeout(Some(patience))?,
        _ => {}
    }
    Ok(ws)
}

fn send(ws: &mut Ws, v: &Value) -> Result<()> {
    ws.send(Message::Text(v.to_string().into())).map_err(|e| anyhow!("{e}"))
}

/// Next message. None: nothing yet.
fn read(ws: &mut Ws) -> Result<Option<Value>> {
    match ws.read() {
        Ok(Message::Text(t)) => Ok(Some(serde_json::from_str(t.as_str()).unwrap_or_default())),
        Ok(Message::Close(_)) => bail!("closed the connection"),
        Ok(_) => Ok(None),
        Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => Ok(None),
        Err(e) => bail!("{e}"),
    }
}

/// Say who I am to a relay that wants to know (NIP-42).
fn auth(ws: &mut Ws, relay: &str, challenge: &str, keys: &Keys) -> Result<()> {
    let tags = vec![vec!["relay".into(), relay.into()], vec!["challenge".into(), challenge.chars().take(500).collect()]];
    let ev = keys.sign(22242, tags, String::new(), now())?;
    send(ws, &json!(["AUTH", ev]))
}

/// Hand an event to a relay. With `keys`: signing in if it asks for that.
pub fn publish(relay: &str, ev: &Event, keys: Option<&Keys>) -> Result<()> {
    publish_all(relay, std::slice::from_ref(ev), keys)
}

/// Several, over one connection. Err: what went wrong with the first that it didn't take.
pub fn publish_all(relay: &str, evs: &[Event], keys: Option<&Keys>) -> Result<()> {
    let mut ws = connect(relay, Duration::from_secs(1))?;
    let mut signed_in = false;
    let mut go = |ev: &Event| -> Result<Option<String>> {
        let deadline = Instant::now() + Duration::from_secs(15);
        send(&mut ws, &json!(["EVENT", ev]))?;
        loop {
            if Instant::now() > deadline {
                bail!("no answer");
            }
            let Some(v) = read(&mut ws)? else { continue };
            if let (Some("AUTH"), Some(c), Some(k), false) = (v[0].as_str(), v[1].as_str(), keys, signed_in) {
                signed_in = true;
                auth(&mut ws, relay, c, k)?;
                send(&mut ws, &json!(["EVENT", ev]))?;
            } else if v[0] == "OK" && v[1] == ev.id.as_str() {
                let why = v[3].as_str().unwrap_or("");
                match v[2] == true {
                    true => return Ok(None),
                    // (its question comes along with the refusal)
                    false if why.starts_with("auth-required") && keys.is_some() => {}
                    false => return Ok(Some(format!("refused it: {why}"))),
                }
            }
        }
    };
    let mut bad = None;
    for ev in evs {
        match go(ev) {
            Ok(r) => bad = bad.or(r),
            Err(e) => {
                bad = bad.or(Some(e.to_string()));
                break;
            }
        }
    }
    let _ = ws.close(None);
    bad.map_or(Ok(()), |e| Err(anyhow!("{relay}: {e}")))
}

/// The newest event of a kind by `author` that a relay has.
pub fn newest(relay: &str, author: &str, kind: u16, keys: &Keys) -> Result<Option<Event>> {
    let mut ws = connect(relay, Duration::from_secs(1))?;
    let deadline = Instant::now() + Duration::from_secs(12);
    let ask = json!(["REQ", "karvus", { "kinds": [kind], "authors": [author], "limit": 1 }]);
    let mut go = || -> Result<Option<Event>> {
        send(&mut ws, &ask)?;
        let (mut signed_in, mut best) = (false, None::<Event>);
        loop {
            if Instant::now() > deadline {
                bail!("no answer");
            }
            let Some(mut v) = read(&mut ws)? else { continue };
            match v[0].as_str() {
                Some("AUTH") if !signed_in => {
                    signed_in = true;
                    auth(&mut ws, relay, v[1].as_str().unwrap_or(""), keys)?;
                    send(&mut ws, &ask)?;
                }
                Some("EVENT") if v[1] == "karvus" => {
                    let Ok(ev) = serde_json::from_value::<Event>(v[2].take()) else { continue };
                    // (a relay may say anything: only what they signed counts)
                    if ev.pubkey == author && ev.kind == kind && best.as_ref().is_none_or(|b| b.created_at < ev.created_at) && ev.verify().is_ok() {
                        best = Some(ev);
                    }
                }
                Some("EOSE") if v[1] == "karvus" => return Ok(best),
                Some("CLOSED") if v[1] == "karvus" && !v[2].as_str().unwrap_or("").starts_with("auth-required") => bail!("refused to look: {}", v[2].as_str().unwrap_or("")),
                _ => {}
            }
        }
    };
    let r = go().map_err(|e| anyhow!("{relay}: {e}"));
    let _ = ws.close(None);
    r
}

/// Wrapped messages for me, from several relays, each once.
pub struct Inbox {
    pub rx: Receiver<Event>,
    /// Relays that are connected.
    pub up: Arc<parking_lot::Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
}

impl Drop for Inbox {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

/// Sends over the connections an `Inbox` listens on, at once.
pub struct Outbox {
    out: Vec<Sender<Event>>,
}

impl Outbox {
    /// Messages of one kind, to me and from me.
    pub fn start(keys: Arc<Keys>, relays: &[String], kind: u16) -> (Outbox, Inbox) {
        let ask = json!({ "kinds": [kind], "#p": [keys.pubkey_hex()], "limit": 1 });
        let (out, queues): (Vec<_>, Vec<_>) = relays.iter().take(10).map(|_| channel()).unzip();
        (Outbox { out }, Inbox::open(keys, relays, ask, Duration::from_millis(60), queues.into_iter().map(Some).collect()))
    }

    /// Over every relay (what one of them loses, another may have).
    pub fn send(&self, ev: Event) {
        for o in &self.out {
            let _ = o.send(ev.clone());
        }
    }
}

impl Inbox {
    pub fn start(keys: Arc<Keys>, relays: &[String]) -> Inbox {
        let ask = json!({ "kinds": [crypt::WRAP], "#p": [keys.pubkey_hex()], "since": now().saturating_sub(crypt::BACKDATED + 3600), "limit": 200 });
        Self::open(keys, relays, ask, Duration::from_millis(500), Vec::new())
    }

    fn open(keys: Arc<Keys>, relays: &[String], ask: Value, patience: Duration, mut queues: Vec<Option<Receiver<Event>>>) -> Inbox {
        queues.resize_with(relays.len().max(queues.len()), || None);
        let ask = Arc::new(json!(["REQ", "karvus", ask]));
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let up = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let seen = Arc::new(parking_lot::Mutex::new(std::collections::HashSet::new()));
        for (r, queue) in relays.iter().take(10).cloned().zip(queues) {
            let ask = ask.clone();
            let (keys, tx, stop, up, seen) = (keys.clone(), tx.clone(), stop.clone(), up.clone(), seen.clone());
            let _ = std::thread::Builder::new().name("nostr inbox".into()).spawn(move || {
                let mut wait = 2;
                while !stop.load(Ordering::Relaxed) {
                    let t = Instant::now();
                    let _ = listen(&r, &keys, &tx, &stop, &up, &seen, &ask, patience, queue.as_ref());
                    up.lock().retain(|u| *u != r);
                    wait = if t.elapsed().as_secs() > 60 { 2 } else { (wait * 2).min(120) };
                    for _ in 0..wait * 4 {
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(250));
                    }
                }
            });
        }
        Inbox { rx, up, stop }
    }
}

type Seen = parking_lot::Mutex<std::collections::HashSet<String>>;

#[allow(clippy::too_many_arguments)]
fn listen(relay: &str, keys: &Keys, tx: &Sender<Event>, stop: &AtomicBool, up: &parking_lot::Mutex<Vec<String>>, seen: &Seen, ask: &Value, patience: Duration, queue: Option<&Receiver<Event>>) -> Result<()> {
    let mut ws = connect(relay, patience)?;
    send(&mut ws, ask)?;
    up.lock().push(relay.into());
    let mut signed_in = false;
    let mut ping = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        if ping.elapsed().as_secs() > 30 {
            ping = Instant::now();
            ws.send(Message::Ping(Default::default())).map_err(|e| anyhow!("{e}"))?;
        }
        for ev in queue.iter().flat_map(|q| q.try_iter().take(20)) {
            send(&mut ws, &json!(["EVENT", ev]))?;
        }
        let Some(mut v) = read(&mut ws)? else { continue };
        match v[0].as_str() {
            Some("AUTH") if !signed_in => {
                signed_in = true;
                auth(&mut ws, relay, v[1].as_str().unwrap_or(""), keys)?;
                send(&mut ws, ask)?;
            }
            Some("EVENT") if v[1] == "karvus" => {
                let Ok(ev) = serde_json::from_value::<Event>(v[2].take()) else { continue };
                // (a relay may say anything: a forgery that counted as seen would hide the real
                // message, which another relay has)
                if seen.lock().contains(&ev.id) || ev.verify().is_err() {
                    continue;
                }
                let mut s = seen.lock();
                if s.len() > 100_000 {
                    s.clear();
                }
                if s.insert(ev.id.clone()) && tx.send(ev).is_err() {
                    return Ok(());
                }
            }
            _ => {}
        }
    }
    let _ = ws.close(None);
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::net::TcpListener;

    /// Names of others that lead into one's own network are left alone.
    #[test]
    fn relays_near_by_only_if_ones_own() {
        for no in ["127.0.0.1", "10.1.2.3", "172.16.0.1", "192.168.1.1", "169.254.169.254", "100.64.0.1", "0.0.0.0", "198.18.0.1", "224.0.0.1", "255.255.255.255", "::", "::1", "fe80::1", "fd00::1", "ff02::1", "::ffff:192.168.1.1", "::127.0.0.1", "64:ff9b::a00:1", "2002:c0a8:101::1"] {
            assert!(!is_outside(no.parse().unwrap()), "{no}");
        }
        for ok in ["1.1.1.1", "100.128.0.1", "172.32.0.1", "2606:4700::1111", "::ffff:1.1.1.1", "64:ff9b::101:101"] {
            assert!(is_outside(ok.parse().unwrap()), "{ok}");
        }
        let own = ["wss://nas.lan/".to_string()];
        assert!(may_be_near("wss://nas.lan", &own) && !may_be_near("wss://nas.lan.evil.com", &own));
        // (refused before anything is sent: nothing listens there either way)
        let e = connect("wss://127.0.0.1:9", Duration::from_secs(1)).unwrap_err().to_string();
        assert!(e.contains("private network"), "{e}");
    }

    /// A relay on this computer that keeps wraps, and gives them only to whom they're for.
    pub fn local_relay() -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://127.0.0.1:{}", l.local_addr().unwrap().port());
        let kept: Arc<parking_lot::Mutex<Vec<Event>>> = Default::default();
        let me = url.clone();
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let (kept, me) = (kept.clone(), me.clone());
                std::thread::spawn(move || -> Option<()> {
                    s.set_read_timeout(Some(Duration::from_millis(50))).ok()?;
                    s.set_nodelay(true).ok()?;
                    let mut ws = tungstenite::accept(s).ok()?;
                    let out = |ws: &mut WebSocket<TcpStream>, v: Value| ws.send(Message::Text(v.to_string().into())).ok();
                    let (mut who, mut sent, mut asked) = (None::<String>, 0, false);
                    loop {
                        let new: Vec<Event> = kept.lock().iter().skip(sent).cloned().collect();
                        if let (Some(w), true) = (&who, asked) {
                            sent += new.len();
                            for e in new.into_iter().filter(|e| e.tags.iter().any(|t| t[0] == "p" && t[1] == *w)) {
                                out(&mut ws, json!(["EVENT", "karvus", e]))?;
                            }
                        }
                        let v: Value = match ws.read() {
                            Ok(Message::Text(t)) => serde_json::from_str(t.as_str()).ok()?,
                            Ok(Message::Close(_)) => return None,
                            Ok(_) => continue,
                            Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
                            Err(_) => return None,
                        };
                        match v[0].as_str()? {
                            "EVENT" => {
                                let e: Event = serde_json::from_value(v[1].clone()).ok()?;
                                e.verify().ok()?;
                                let id = e.id.clone();
                                if who.is_none() {
                                    out(&mut ws, json!(["AUTH", "who"]))?;
                                    out(&mut ws, json!(["OK", id, false, "auth-required: say who"]))?;
                                } else {
                                    kept.lock().push(e);
                                    out(&mut ws, json!(["OK", id, true, ""]))?;
                                }
                            }
                            "REQ" if v[2]["authors"].is_array() && who.is_some() => {
                                let by = v[2]["authors"][0].as_str()?;
                                let all: Vec<Event> = kept.lock().iter().filter(|e| e.pubkey == by && v[2]["kinds"][0] == e.kind).cloned().collect();
                                for e in all {
                                    out(&mut ws, json!(["EVENT", "karvus", e]))?;
                                }
                                out(&mut ws, json!(["EOSE", "karvus"]))?;
                            }
                            "REQ" => {
                                asked = who.is_some();
                                if !asked {
                                    out(&mut ws, json!(["AUTH", "who"]))?;
                                }
                            }
                            "AUTH" => {
                                let e: Event = serde_json::from_value(v[1].clone()).ok()?;
                                e.verify().ok()?;
                                assert!(e.kind == 22242 && e.tags == [["relay", me.as_str()], ["challenge", "who"]]);
                                who = Some(e.pubkey);
                            }
                            _ => {}
                        }
                    }
                });
            }
        });
        url
    }

    /// A relay that says whatever it likes: `evs`, to anyone who asks.
    fn lying_relay(evs: Vec<Event>) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("ws://127.0.0.1:{}", l.local_addr().unwrap().port());
        std::thread::spawn(move || {
            for s in l.incoming().flatten() {
                let Ok(mut ws) = tungstenite::accept(s) else { continue };
                for e in &evs {
                    let _ = ws.send(Message::Text(json!(["EVENT", "karvus", e]).to_string().into()));
                }
                std::thread::spawn(move || while ws.read().is_ok() {});
            }
        });
        url
    }

    /// One bad relay can't keep a message from getting here over another.
    #[test]
    fn a_forged_message_hides_nothing() {
        let (a, b) = (Keys::generate().unwrap(), Arc::new(Keys::generate().unwrap()));
        let w = crypt::wrap(&a, &b.pubkey_hex(), 7, "hi".into(), now() + 60).unwrap();
        let empty = Event { content: "nothing".into(), ..w.clone() };
        let unsigned = Event { sig: "0".repeat(128), ..w.clone() };
        let bad = lying_relay(vec![empty, unsigned]);
        let good = local_relay();
        let inbox = Inbox::start(b.clone(), &[bad, good.clone()]);
        assert!(inbox.rx.recv_timeout(Duration::from_millis(1500)).is_err(), "a forgery was passed on");
        publish(&good, &w, Some(&a)).unwrap();
        let e = inbox.rx.recv_timeout(Duration::from_secs(10)).expect("the real one is hidden");
        assert_eq!(crypt::unwrap(&b, &e, 7).unwrap().2, "hi");
    }

    #[test]
    fn a_message_finds_its_way() {
        let r = local_relay();
        let (a, b, c) = (Keys::generate().unwrap(), Arc::new(Keys::generate().unwrap()), Arc::new(Keys::generate().unwrap()));
        let inbox = Inbox::start(b.clone(), &[r.clone(), r.clone()]);
        let other = Inbox::start(c, std::slice::from_ref(&r));
        let w = crypt::wrap(&a, &b.pubkey_hex(), 7, "hi".into(), now() + 60).unwrap();
        publish(&r, &w, Some(&a)).unwrap();
        let e = inbox.rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(crypt::unwrap(&b, &e, 7).unwrap().2, "hi");
        assert!(inbox.rx.recv_timeout(Duration::from_millis(400)).is_err(), "only once");
        assert!(other.rx.try_recv().is_err());
        assert!(publish(&r, &w, None).is_err(), "it wants to know who");
    }
}
