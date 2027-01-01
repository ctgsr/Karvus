//! Who is meant by what someone typed or pasted: `npub1…` and `nprofile1…` (NIP-19), with
//! `nostr:` before it (NIP-21), a key in hex, or a name like `mika@example.com` (NIP-05).

use super::{bech32_decode, check_relay, hex, unhex};
use anyhow::{anyhow, bail, Context, Result};
use bech32::primitives::{checksum::Checksum, decode::CheckedHrpstring};
use k256::schnorr::VerifyingKey;
use serde_json::Value;
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

/// How many relays are taken from someone's address.
const MAX_RELAYS: usize = 4;

#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    /// Public key (hex).
    pub key: String,
    /// Relays where they are said to be found (wss only).
    pub relays: Vec<String>,
}

/// Bech32 as long as NIP-19 allows it (the crate stops at 1023 letters).
enum Long {}

impl Checksum for Long {
    type MidstateRepr = u32;
    type CorrectionField = <bech32::Bech32 as Checksum>::CorrectionField;
    const ROOT_GENERATOR: Self::CorrectionField = <bech32::Bech32 as Checksum>::ROOT_GENERATOR;
    const ROOT_EXPONENTS: std::ops::RangeInclusive<usize> = <bech32::Bech32 as Checksum>::ROOT_EXPONENTS;
    const CODE_LENGTH: usize = 5000;
    const CHECKSUM_LENGTH: usize = <bech32::Bech32 as Checksum>::CHECKSUM_LENGTH;
    const GENERATOR_SH: [u32; 5] = <bech32::Bech32 as Checksum>::GENERATOR_SH;
    const TARGET_RESIDUE: u32 = <bech32::Bech32 as Checksum>::TARGET_RESIDUE;
}

/// A relay out on the net, by its name. (Addresses in numbers are left out, and names that only mean
/// something at home: whoever wrote it could have this computer knock on doors in its own network.)
fn is_public(url: &str) -> bool {
    let Some(Ok(u)) = check_relay(url).is_ok().then(|| url.parse::<tungstenite::http::Uri>()) else { return false };
    let host = u.host().unwrap_or("").trim_end_matches('.').to_ascii_lowercase();
    let last = host.rsplit('.').next().unwrap_or("");
    u.scheme_str() == Some("wss") && host.contains('.') && last.starts_with(|c: char| c.is_ascii_alphabetic()) && !["localhost", "local", "internal", "lan", "home", "arpa"].contains(&last)
}

fn person(key: &[u8], relays: impl IntoIterator<Item = String>) -> Result<Person> {
    VerifyingKey::from_slice(key).map_err(|_| anyhow!("not a valid public key"))?;
    let mut l: Vec<String> = Vec::new();
    // (written by anyone: never one on this computer)
    for r in relays {
        let r = r.trim().trim_end_matches('/').to_string();
        if l.len() < MAX_RELAYS && r.len() <= 200 && is_public(&r) && !l.contains(&r) {
            l.push(r);
        }
    }
    Ok(Person { key: hex(key), relays: l })
}

/// Read a key in any of its forms. (For names: `is_name`, `find`.)
pub fn read(s: &str) -> Result<Person> {
    let s = s.trim();
    let s = match s.get(..6) {
        Some(p) if p.eq_ignore_ascii_case("nostr:") => &s[6..],
        _ => s,
    };
    let low = s.to_ascii_lowercase();
    if low.starts_with("nsec1") {
        bail!("That is a secret key (nsec): never give it to anyone. Their public key starts with npub1");
    }
    if low.starts_with("nprofile1") {
        let c = CheckedHrpstring::new::<Long>(s).map_err(|e| anyhow!("not a valid nprofile: {e}"))?;
        return profile(&c.byte_iter().collect::<Vec<u8>>());
    }
    if s.len() == 64 {
        if let Some(b) = unhex(s) {
            return person(&b, []);
        }
    }
    if !low.starts_with("npub1") {
        bail!("Enter their npub1…, nprofile1… or a name like mika@example.com");
    }
    person(&bech32_decode("npub", s)?, [])
}

/// What is in an nprofile: type, length, value, over and over.
fn profile(mut b: &[u8]) -> Result<Person> {
    let (mut key, mut relays) = (None, Vec::new());
    while let [t, n, rest @ ..] = b {
        let v = rest.get(..*n as usize).context("The nprofile isn't whole")?;
        b = &rest[*n as usize..];
        match t {
            0 if key.is_none() => key = Some(v),
            1 => relays.extend(String::from_utf8(v.to_vec()).ok()),
            // (others are to be left alone)
            _ => {}
        }
    }
    person(key.context("The nprofile names nobody")?, relays)
}

/// The two halves of `mika@example.com`. A domain alone stands for `_@example.com`.
fn halves(s: &str) -> Option<(String, String)> {
    let s = s.trim().to_ascii_lowercase();
    let (name, domain) = s.split_once('@').unwrap_or(("_", &s));
    let ok = |s: &str, more: &str| !s.is_empty() && s.len() <= 253 && s.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || more.contains(c));
    let labels = domain.split('.').count() > 1 && domain.split('.').all(|l| !l.is_empty());
    (ok(name, "-_.") && ok(domain, "-.") && labels).then(|| (name.to_string(), domain.to_string()))
}

/// It is a name that has to be looked up (NIP-05).
pub fn is_name(s: &str) -> bool {
    halves(s).is_some()
}

/// What to call someone with that name.
pub fn nick(s: &str) -> String {
    halves(s).map(|(n, d)| if n == "_" { d } else { n }).unwrap_or_default()
}

/// Ask the server of a name whose it is. `done` is called when there is an answer.
pub fn find(s: &str, done: impl FnOnce() + Send + 'static) -> Receiver<Result<Person, String>> {
    let (tx, rx) = channel();
    let s = s.to_string();
    std::thread::spawn(move || {
        let _ = tx.send(ask(&s).map_err(|e| format!("{}: {e:#}", s.trim())));
        done();
    });
    rx
}

fn ask(s: &str) -> Result<Person> {
    let (name, domain) = halves(s).context("not a name like mika@example.com")?;
    // (NIP-05: redirects must not be followed)
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(15))).max_redirects(0).http_status_as_error(false).https_only(true).build().into();
    let r = agent.get(format!("https://{domain}/.well-known/nostr.json?name={name}")).call().with_context(|| format!("{domain} can't be reached"))?;
    if r.status().as_u16() != 200 {
        bail!("{domain} has no list of names (it said {})", r.status().as_u16());
    }
    let b = r.into_body().into_with_config().limit(1 << 20).read_to_vec()?;
    answer(&serde_json::from_slice(&b).with_context(|| format!("{domain} has no list of names"))?, &name)
}

/// Whose name it is, by the server's list.
fn answer(v: &Value, name: &str) -> Result<Person> {
    let key = v["names"][name].as_str().context("nobody has that name there")?;
    let b = unhex(key).filter(|b| b.len() == 32).context("the server gave a key that isn't one")?;
    let relays = v["relays"][key].as_array().into_iter().flatten().filter_map(|r| r.as_str().map(String::from));
    person(&b, relays)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const KEY: &str = "3bf0c63fcb93463407af97a5e5ee64fa883d107ef9e558472c4eb9aaaefa459d";
    /// NIP-19's example.
    const NPROFILE: &str = "nprofile1qqsrhuxx8l9ex335q7he0f09aej04zpazpl0ne2cgukyawd24mayt8gpp4mhxue69uhhytnc9e3k7mgpz4mhxue69uhkg6nzv9ejuumpv34kytnrdaksjlyr9p";

    /// Relays named by others are out on the net, never in someone's own network.
    #[test]
    fn relays_of_strangers() {
        for ok in ["wss://relay.damus.io", "wss://nos.lol:443/x"] {
            assert!(is_public(ok), "{ok}");
        }
        for no in ["wss://localhost", "wss://127.0.0.1", "wss://127.1", "wss://2130706433", "wss://0x7f.0.0.0x1", "wss://[::1]", "wss://[fd00::1]:7", "wss://192.168.1.1", "wss://router.local", "wss://a.localhost.", "wss://printer", "ws://localhost", "ws://relay.damus.io"] {
            assert!(!is_public(no), "{no}");
        }
    }

    fn encode(b: &[u8]) -> String {
        bech32::encode::<Long>(bech32::Hrp::parse_unchecked("nprofile"), b).unwrap()
    }

    #[test]
    fn keys_in_every_form() {
        let p = read(NPROFILE).unwrap();
        assert_eq!((p.key.as_str(), p.relays), (KEY, vec!["wss://r.x.com".to_string(), "wss://djbas.sadkb.com".into()]));
        let npub = super::super::npub_of(KEY);
        for s in [format!(" nostr:{NPROFILE}\n"), npub.clone(), format!("NOSTR:{npub}"), npub.to_uppercase(), KEY.into(), KEY.to_uppercase()] {
            assert_eq!(read(&s).unwrap().key, KEY, "{s}");
        }
        let nsec = "nsec1vl029mgpspedva04g90vltkh6fvh240zqtv9k0t9af8935ke9laqsnlfe5";
        assert!(read(nsec).unwrap_err().to_string().contains("secret"));
        for s in ["", "hello", "nostr:", "é€é€", "npub1xyz", &NPROFILE[..80], &NPROFILE.replace("qqsr", "qqsq"), &"f".repeat(64)] {
            assert!(read(s).is_err(), "{s}");
        }
    }

    #[test]
    fn strange_nprofiles() {
        let key = unhex(KEY).unwrap();
        let tlv = |l: &[(u8, &[u8])]| l.iter().flat_map(|(t, v)| [&[*t, v.len() as u8], *v].concat()).collect::<Vec<u8>>();
        // unknown parts are passed over, and only a few sound relays are taken
        let many: Vec<String> = (0..20).map(|i| format!("wss://relay{i}.example.com/a/rather/long/path/to/make/it/grow")).collect();
        let mut l: Vec<(u8, &[u8])> = vec![(9, b"?"), (1, b"ws://127.0.0.1:80"), (1, b"https://x.com"), (1, &[0xff, 0xfe]), (0, &key)];
        l.extend(many.iter().map(|r| (1, r.as_bytes())));
        let s = encode(&tlv(&l));
        assert!(s.len() > 1023, "longer than Bitcoin's");
        let p = read(&s).unwrap();
        assert_eq!((p.key.as_str(), p.relays.as_slice()), (KEY, &many[..MAX_RELAYS]));
        for bad in [tlv(&[]), tlv(&[(1, b"wss://x.com")]), tlv(&[(0, &key[..31])]), vec![0, 32, 1, 2], tlv(&[(0, &[0xff; 32])])] {
            assert!(read(&encode(&bad)).is_err());
        }
    }

    /// Over the network: `KARVUS_NIP05=name@domain`.
    #[test]
    #[ignore]
    fn a_real_name() {
        let p = find(&std::env::var("KARVUS_NIP05").unwrap(), || {}).recv().unwrap();
        println!("{p:?}");
    }

    #[test]
    fn names_at_a_domain() {
        for (s, n) in [("mika@example.com", "mika"), (" Mika@Example.com ", "mika"), ("_@example.com", "example.com"), ("example.com", "example.com"), ("a-b_c.d@x.co.uk", "a-b_c.d")] {
            assert!(is_name(s), "{s}");
            assert_eq!(nick(s), n);
        }
        for s in ["", "mika", "mika@", "@example.com", "a@b@c.com", "mika@localhost", "mika@x.com/y", "mika@x.com:80", "a b@x.com", "mika@x..com", "mika&x=1@x.com", "ü@x.com", NPROFILE, KEY] {
            assert!(!is_name(s), "{s}");
        }
        let v = json!({ "names": { "mika": KEY, "bad": "npub1xyz", "short": "ab" }, "relays": { KEY: ["wss://relay.example.com/", 5, "ws://localhost"] } });
        assert_eq!(answer(&v, "mika").unwrap(), Person { key: KEY.into(), relays: vec!["wss://relay.example.com".into()] });
        assert!(answer(&json!({ "names": { "mika": KEY } }), "mika").unwrap().relays.is_empty());
        for (v, n) in [(&v, "kim"), (&v, "bad"), (&v, "short"), (&json!([]), "mika"), (&json!({ "names": [KEY] }), "mika")] {
            assert!(answer(v, n).is_err(), "{n}");
        }
    }
}
