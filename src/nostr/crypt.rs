//! Messages only one person can read: NIP-44 (version 2) and gift wraps (NIP-59), which also
//! hide from the relays who wrote them.

use super::{hex, now, random, unhex, Event, Keys};
use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use chacha20::cipher::{KeyIvInit, StreamCipher};
use hmac::{Hmac, KeyInit, Mac};
use k256::elliptic_curve::point::AffineCoordinates;
use k256::schnorr::VerifyingKey;
use k256::sha2::Sha256;
use serde::{Deserialize, Serialize};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;
const MAX_TEXT: usize = 65535;
const SEAL: u16 = 13;
pub const WRAP: u16 = 1059;
/// Wraps carry a time up to this long ago, so it says nothing.
pub const BACKDATED: u64 = 2 * 24 * 3600;

fn mac(key: &[u8], parts: &[&[u8]]) -> Hmac<Sha256> {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("any length is a key");
    parts.iter().for_each(|p| m.update(p));
    m
}

/// The key two people share.
pub fn conversation(keys: &Keys, other: &str) -> Result<[u8; 32]> {
    let other = VerifyingKey::from_slice(&unhex(other).unwrap_or_default()).map_err(|_| anyhow!("bad public key"))?;
    let p = k256::ProjectivePoint::from(*other.as_affine()) * **keys.sk.as_nonzero_scalar();
    Ok(mac(b"nip44-v2", &[&p.to_affine().x()]).finalize().into_bytes().into())
}

fn message_keys(conv: &[u8; 32], nonce: &[u8; 32]) -> [u8; 96] {
    let mut out = [0u8; 96];
    let mut last: Vec<u8> = Vec::new();
    for i in 0..3u8 {
        last = mac(conv, &[&last, nonce, &[i + 1]]).finalize().into_bytes().to_vec();
        out[i as usize * 32..][..32].copy_from_slice(&last);
    }
    out
}

fn padded(len: usize) -> usize {
    if len <= 32 {
        return 32;
    }
    let next = len.next_power_of_two();
    let chunk = if next <= 256 { 32 } else { next / 8 };
    len.div_ceil(chunk) * chunk
}

fn cipher(k: &[u8; 96], data: &mut [u8]) -> Result<()> {
    chacha20::ChaCha20::new_from_slices(&k[..32], &k[32..44]).map_err(|_| anyhow!("bad key"))?.try_apply_keystream(data).map_err(|_| anyhow!("too long"))
}

fn encrypt_with(conv: &[u8; 32], nonce: &[u8; 32], text: &str) -> Result<String> {
    if text.is_empty() || text.len() > MAX_TEXT {
        bail!("a message has 1 to {MAX_TEXT} bytes");
    }
    let k = message_keys(conv, nonce);
    let mut data = (text.len() as u16).to_be_bytes().to_vec();
    data.extend(text.as_bytes());
    data.resize(2 + padded(text.len()), 0);
    cipher(&k, &mut data)?;
    let tag = mac(&k[44..76], &[nonce, &data]).finalize().into_bytes();
    Ok(B64.encode([&[2u8][..], nonce, &data, &tag].concat()))
}

pub fn encrypt(conv: &[u8; 32], text: &str) -> Result<String> {
    encrypt_with(conv, &random()?, text)
}

pub fn decrypt(conv: &[u8; 32], payload: &str) -> Result<String> {
    if !(132..=87472).contains(&payload.len()) {
        bail!("not an encrypted message");
    }
    let b = B64.decode(payload).map_err(|_| anyhow!("not an encrypted message"))?;
    if b.len() < 99 || b[0] != 2 {
        bail!("not an encrypted message this version knows");
    }
    let nonce: [u8; 32] = b[1..33].try_into()?;
    let (data, tag) = b[33..].split_at(b.len() - 65);
    let k = message_keys(conv, &nonce);
    mac(&k[44..76], &[&nonce, data]).verify_slice(tag).map_err(|_| anyhow!("the message was changed, or isn't for this key"))?;
    let mut data = data.to_vec();
    cipher(&k, &mut data)?;
    let n = u16::from_be_bytes([data[0], data[1]]) as usize;
    if n == 0 || data.len() != 2 + padded(n) {
        bail!("bad padding");
    }
    String::from_utf8(data[2..2 + n].to_vec()).context("not text")
}

/// What a wrap holds: an event without a signature, so it can't be shown around as proof.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Rumor {
    id: String,
    pubkey: String,
    created_at: u64,
    kind: u16,
    tags: Vec<Vec<String>>,
    content: String,
}

fn some_time_ago() -> Result<u64> {
    Ok(now().saturating_sub(u64::from_le_bytes(random()?) % BACKDATED))
}

/// `content` for the person `to` (hex), to be forgotten by the relays at `until`.
pub fn wrap(keys: &Keys, to: &str, kind: u16, content: String, until: u64) -> Result<Event> {
    let (pubkey, at) = (keys.pubkey_hex(), now());
    let tags = vec![vec!["p".to_string(), to.to_string()]];
    let id = hex(&Event::hash(&pubkey, at, kind, &tags, &content));
    let rumor = serde_json::to_string(&Rumor { id, pubkey, created_at: at, kind, tags, content })?;
    let seal = keys.sign(SEAL, Vec::new(), encrypt(&conversation(keys, to)?, &rumor)?, some_time_ago()?)?;
    let once = Keys::generate()?;
    let tags = vec![vec!["p".to_string(), to.to_string()], vec!["expiration".into(), until.to_string()]];
    once.sign(WRAP, tags, encrypt(&conversation(&once, to)?, &seal.json())?, some_time_ago()?)
}

/// Open a wrap for me: who wrote it (hex, proven), when, and what.
pub fn unwrap(keys: &Keys, ev: &Event, kind: u16) -> Result<(String, u64, String)> {
    if ev.kind != WRAP {
        bail!("not a wrapped message");
    }
    ev.verify()?;
    let seal: Event = serde_json::from_str(&decrypt(&conversation(keys, &ev.pubkey)?, &ev.content)?)?;
    if seal.kind != SEAL {
        bail!("not a wrapped message");
    }
    seal.verify()?;
    let r: Rumor = serde_json::from_str(&decrypt(&conversation(keys, &seal.pubkey)?, &seal.content)?)?;
    // (else someone could pass on what another wrote as if it were for me, or as another)
    if r.pubkey != seal.pubkey || r.kind != kind || !r.tags.iter().any(|t| t.len() > 1 && t[0] == "p" && t[1] == keys.pubkey_hex()) {
        bail!("the message isn't by who signed it");
    }
    Ok((seal.pubkey, r.created_at, r.content))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn b32(v: &Value) -> [u8; 32] {
        unhex(v.as_str().unwrap()).unwrap().try_into().unwrap()
    }

    /// The official vectors (github.com/paulmillr/nip44).
    #[test]
    fn nip44_vectors() {
        let v: Value = serde_json::from_str(include_str!("nip44.vectors.json")).unwrap();
        let (ok, bad) = (&v["v2"]["valid"], &v["v2"]["invalid"]);
        let keys = |v: &Value| Keys::from_secret(v.as_str().unwrap());
        for t in ok["get_conversation_key"].as_array().unwrap() {
            assert_eq!(conversation(&keys(&t["sec1"]).unwrap(), t["pub2"].as_str().unwrap()).unwrap(), b32(&t["conversation_key"]));
        }
        for t in ok["calc_padded_len"].as_array().unwrap() {
            assert_eq!(padded(t[0].as_u64().unwrap() as usize) as u64, t[1].as_u64().unwrap());
        }
        for t in ok["encrypt_decrypt"].as_array().unwrap() {
            let c = conversation(&keys(&t["sec1"]).unwrap(), &keys(&t["sec2"]).unwrap().pubkey_hex()).unwrap();
            assert_eq!(c, b32(&t["conversation_key"]));
            assert_eq!(encrypt_with(&c, &b32(&t["nonce"]), t["plaintext"].as_str().unwrap()).unwrap(), t["payload"]);
            assert_eq!(decrypt(&c, t["payload"].as_str().unwrap()).unwrap(), t["plaintext"]);
        }
        for t in bad["get_conversation_key"].as_array().unwrap() {
            assert!(keys(&t["sec1"]).and_then(|k| conversation(&k, t["pub2"].as_str().unwrap())).is_err(), "{t}");
        }
        for t in bad["decrypt"].as_array().unwrap() {
            assert!(decrypt(&b32(&t["conversation_key"]), t["payload"].as_str().unwrap()).is_err(), "{t}");
        }
        assert!(encrypt(&[1; 32], "").is_err() && encrypt(&[1; 32], &"x".repeat(MAX_TEXT + 1)).is_err());
    }

    #[test]
    fn wraps_are_for_one_and_by_one() {
        let (a, b, c) = (Keys::generate().unwrap(), Keys::generate().unwrap(), Keys::generate().unwrap());
        let w = wrap(&a, &b.pubkey_hex(), 7, "come in".into(), now() + 60).unwrap();
        // nothing on the outside says who it's from
        assert!(!w.json().contains(&a.pubkey_hex()) && w.created_at <= now());
        let (who, _, text) = unwrap(&b, &w, 7).unwrap();
        assert_eq!((who, text.as_str()), (a.pubkey_hex(), "come in"));
        assert!(unwrap(&c, &w, 7).is_err() && unwrap(&b, &w, 8).is_err());
        // c passes on something as if a had written it
        let rumor = Rumor { id: String::new(), pubkey: a.pubkey_hex(), created_at: 0, kind: 7, tags: vec![vec!["p".into(), b.pubkey_hex()]], content: "x".into() };
        let seal = c.sign(SEAL, vec![], encrypt(&conversation(&c, &b.pubkey_hex()).unwrap(), &serde_json::to_string(&rumor).unwrap()).unwrap(), 0).unwrap();
        let fake = c.sign(WRAP, vec![], encrypt(&conversation(&c, &b.pubkey_hex()).unwrap(), &seal.json()).unwrap(), 0).unwrap();
        assert!(unwrap(&b, &fake, 7).is_err());
    }
}
