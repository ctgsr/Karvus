//! The public profile of an account (kind 0, NIP-01 and NIP-24): name, picture, a few words.
//! What other apps wrote into it stays: only the fields that were changed here are changed.
//! Nothing is asked for or sent before the user clicks.

use super::{account_key_path, now, relay, upload, Event, Keys};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;
use std::time::Duration;

/// Fields that can be changed here: name, label, what for, longest.
pub const FIELDS: [(&str, &str, &str, usize); 6] = [
    ("name", "Name", "What people call you: short, without spaces in most apps", 60),
    ("display_name", "Shown as", "A longer name some apps show instead", 80),
    ("about", "About", "A few words about you", 1000),
    ("website", "Website", "https://…", 300),
    ("nip05", "Address", "you@example.com: a name your own website confirms (NIP-05)", 200),
    ("lud16", "Lightning", "A Lightning address for tips (you@wallet.example)", 200),
];
/// Side of the picture that is uploaded, and of the one people in a session get.
const SIDE: u32 = 400;
const SMALL: u32 = 96;
/// Largest picture taken from the web.
const MAX_GET: u64 = 8 << 20;

/// A profile as it was last seen on the relays.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    /// When it was made (0: there is none yet).
    pub at: u64,
    pub fields: Map<String, Value>,
}

impl Profile {
    pub fn get(&self, k: &str) -> &str {
        self.fields.get(k).and_then(Value::as_str).unwrap_or("")
    }

    fn of(ev: &Event) -> Option<Profile> {
        match serde_json::from_str(&ev.content) {
            Ok(Value::Object(fields)) => Some(Profile { at: ev.created_at, fields }),
            _ => None,
        }
    }

    /// With `changes` made (an empty text takes a field out).
    fn with(&self, changes: &Map<String, Value>) -> Map<String, Value> {
        let mut f = self.fields.clone();
        for (k, v) in changes {
            if v.as_str().is_some_and(|s| s.trim().is_empty()) { f.remove(k) } else { f.insert(k.clone(), v.clone()) };
        }
        f
    }
}

fn beside_key(id: &str, end: &str) -> Option<PathBuf> {
    Some(account_key_path(id)?.with_extension(end))
}

/// The profile of an account as it is remembered here.
pub fn saved(id: &str) -> Profile {
    beside_key(id, "profile.json").and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save(id: &str, p: &Profile) -> Result<()> {
    write(&beside_key(id, "profile.json").context("no such account")?, &serde_json::to_vec(p)?)
}

fn write(p: &Path, b: &[u8]) -> Result<()> {
    std::fs::create_dir_all(p.parent().context("no folder")?)?;
    let tmp = p.with_extension("new");
    std::fs::write(&tmp, b)?;
    std::fs::rename(&tmp, p)?;
    Ok(())
}

/// The account's picture here (a square JPEG).
pub fn picture(id: &str) -> Option<Vec<u8>> {
    std::fs::read(beside_key(id, "picture.jpg")?).ok()
}

pub fn set_picture(id: &str, jpeg: Option<&[u8]>) -> Result<()> {
    let p = beside_key(id, "picture.jpg").context("no such account")?;
    match jpeg {
        Some(b) => write(&p, b),
        None if p.exists() => Ok(std::fs::remove_file(p)?),
        None => Ok(()),
    }
}

/// Forget what belongs to an account that is removed.
pub fn forget(id: &str) {
    for e in ["profile.json", "picture.jpg"] {
        if let Some(p) = beside_key(id, e) {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// The small picture for people in a session, as base64.
pub fn face(id: &str) -> Option<String> {
    use base64::Engine as _;
    let small = square(&picture(id)?, SMALL).ok()?;
    let b = base64::engine::general_purpose::STANDARD.encode(small);
    crate::collab::proto::face(&b).map(|_| b)
}

/// The middle of a picture as a square JPEG: nothing else that was in the file (where it was
/// taken, with what) is in it.
pub fn square(bytes: &[u8], side: u32) -> Result<Vec<u8>> {
    let mut r = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format()?;
    let mut l = image::Limits::default();
    (l.max_image_width, l.max_image_height, l.max_alloc) = (Some(12_000), Some(12_000), Some(600 << 20));
    r.limits(l);
    let mut d = r.into_decoder().context("That isn't a picture Karvus can read (PNG, JPEG or WebP)")?;
    // (phones save them lying on their side, with a note)
    let turn = image::ImageDecoder::orientation(&mut d).unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = image::DynamicImage::from_decoder(d).context("That isn't a picture Karvus can read (PNG, JPEG or WebP)")?;
    img.apply_orientation(turn);
    let img = img.resize_to_fill(side, side, image::imageops::FilterType::Lanczos3).to_rgba8();
    // what shows through becomes white
    let rgb = image::RgbImage::from_fn(side, side, |x, y| {
        let [r, g, b, a] = img.get_pixel(x, y).0;
        let on = |c: u8| ((c as u32 * a as u32 + 255 * (255 - a as u32)) / 255) as u8;
        image::Rgb([on(r), on(g), on(b)])
    });
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 86).encode_image(&rgb)?;
    Ok(out)
}

/// Read a picture file for `picture`.
pub fn read_picture(p: &Path) -> Result<Vec<u8>> {
    let m = crate::platform::stat(p)?;
    if !m.is_file() || m.len() > 64 << 20 {
        bail!("That picture is too large");
    }
    square(&std::fs::read(p)?, SIDE)
}

/// What a job ended with.
pub struct Done {
    pub profile: Profile,
    /// The picture, if a new one was found.
    pub picture: Option<Vec<u8>>,
    /// In words.
    pub said: String,
    /// What went wrong on the way, though it ended well.
    pub notes: Vec<String>,
}

pub struct Job {
    /// The account it is for.
    pub id: String,
    pub stage: Arc<parking_lot::Mutex<String>>,
    pub rx: Receiver<Result<Done, String>>,
    /// It publishes (else it only looks).
    pub publishes: bool,
}

/// The newest profile on the relays (None: they have none). Err: no relay answered.
fn find(who: &str, keys: &Keys, relays: &[String]) -> Result<Option<Profile>> {
    let all: Vec<Result<Option<Event>>> = std::thread::scope(|s| {
        let h: Vec<_> = relays.iter().take(10).map(|r| s.spawn(|| relay::newest(r, who, 0, keys))).collect();
        h.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(anyhow!("failed")))).collect()
    });
    if !all.iter().any(|r| r.is_ok()) {
        bail!("no relay answered{}", all.into_iter().find_map(|r| r.err()).map(|e| format!(" ({e:#})")).unwrap_or_default());
    }
    Ok(all.into_iter().flatten().flatten().filter_map(|e| Profile::of(&e)).max_by_key(|p| p.at))
}

/// Ask the relays for the profile of someone else (hex). `keys`: to sign in where a relay
/// wants that.
pub fn look(who: &str, keys: Option<Arc<Keys>>, relays: Vec<String>) -> Receiver<Result<Option<Profile>, String>> {
    let (tx, rx) = channel();
    let who = who.to_string();
    std::thread::spawn(move || {
        let go = || {
            if relays.is_empty() {
                bail!("There are no relays to ask: add one in Settings, on the Nostr page");
            }
            let keys = keys.map_or_else(|| Keys::generate().map(Arc::new), Ok)?;
            find(&who, &keys, &relays)
        };
        let _ = tx.send(go().map_err(|e| format!("{e:#}")));
    });
    rx
}

/// Get a picture from the web: one that this account's own profile names.
fn download(url: &str) -> Result<Vec<u8>> {
    if !url.starts_with("https://") {
        bail!("its address isn't https");
    }
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(30))).max_redirects(3).https_only(true).build().into();
    let b = agent.get(url).call()?.into_body().into_with_config().limit(MAX_GET).read_to_vec()?;
    square(&b, SIDE)
}

/// Look for the account's profile on the relays.
pub fn get(id: &str, keys: Arc<Keys>, relays: Vec<String>) -> Job {
    run(id, false, move |id, stage| {
        *stage.lock() = "Asking the relays".into();
        let Some(p) = find(&keys.pubkey_hex(), &keys, &relays)? else {
            return Ok(Done { profile: Profile::default(), picture: None, said: "This account has no profile on these relays yet".into(), notes: Vec::new() });
        };
        save(id, &p)?;
        let mut notes = Vec::new();
        let picture = match p.get("picture") {
            "" => None,
            url => {
                *stage.lock() = "Getting the picture".into();
                download(url).map_err(|e| notes.push(format!("The picture couldn't be read: {e:#}"))).ok()
            }
        };
        if let Some(b) = &picture {
            set_picture(id, Some(b))?;
        }
        Ok(Done { profile: p, picture, said: "This is what the relays have".into(), notes })
    })
}

/// Publish `changes` to the profile. `new_picture`: upload this one first.
pub fn publish(id: &str, keys: Arc<Keys>, mut changes: Map<String, Value>, new_picture: Option<Vec<u8>>, servers: Vec<String>, relays: Vec<String>) -> Job {
    run(id, true, move |id, stage| {
        if relays.is_empty() {
            bail!("add a relay first");
        }
        // what is there now: other apps may have changed it, and none of that may get lost
        *stage.lock() = "Looking at the profile there is".into();
        let known = saved(id);
        let now_there = find(&keys.pubkey_hex(), &keys, &relays).context("Nothing was changed, since the profile that is there couldn't be read")?;
        let old = now_there.filter(|p| p.at >= known.at).unwrap_or(known);
        let mut notes = Vec::new();
        if let Some(b) = &new_picture {
            let mut url = None;
            for s in &servers {
                *stage.lock() = format!("Uploading the picture to {s}");
                match upload(s, b, "image/jpeg", &keys) {
                    Ok(x) => {
                        url = Some(x.url);
                        break;
                    }
                    Err(e) => notes.push(format!("{e:#}")),
                }
            }
            let url = url.ok_or_else(|| anyhow!("Nothing was changed, since no server took the picture: {}", if notes.is_empty() { "add a media server".into() } else { notes.join("; ") }))?;
            changes.insert("picture".into(), url.into());
        }
        *stage.lock() = "Publishing".into();
        let fields = old.with(&changes);
        let ev = keys.sign(0, Vec::new(), serde_json::to_string(&fields)?, now().max(old.at + 1))?;
        let took: Vec<Result<()>> = std::thread::scope(|s| {
            let h: Vec<_> = relays.iter().map(|r| s.spawn(|| relay::publish(r, &ev, Some(&keys)))).collect();
            h.into_iter().map(|h| h.join().unwrap_or_else(|_| Err(anyhow!("failed")))).collect()
        });
        let ok = took.iter().filter(|r| r.is_ok()).count();
        notes.extend(took.into_iter().filter_map(|r| r.err()).map(|e| format!("{e:#}")));
        if ok == 0 {
            bail!("No relay took it: {}", notes.join("; "));
        }
        let p = Profile { at: ev.created_at, fields };
        save(id, &p)?;
        Ok(Done { profile: p, picture: None, said: format!("Published to {ok} of {} relays", relays.len()), notes })
    })
}

fn run(id: &str, publishes: bool, f: impl FnOnce(&str, &parking_lot::Mutex<String>) -> Result<Done> + Send + 'static) -> Job {
    let stage = Arc::new(parking_lot::Mutex::new(String::new()));
    let (tx, rx) = channel();
    let (st, me) = (stage.clone(), id.to_string());
    std::thread::spawn(move || {
        let _ = tx.send(f(&me, &st).map_err(|e| format!("{e:#}")));
    });
    Job { id: id.into(), stage, rx, publishes }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = Vec::new();
        let img = image::RgbaImage::from_fn(w, h, |x, _| if x < w / 4 { image::Rgba([0, 0, 0, 0]) } else { image::Rgba([200, 30, 40, 255]) });
        image::DynamicImage::from(img).write_to(&mut Cursor::new(&mut b), image::ImageFormat::Png).unwrap();
        b
    }

    #[test]
    fn pictures_become_small_squares() {
        let b = square(&png(300, 100), 96).unwrap();
        let i = image::load_from_memory(&b).unwrap().to_rgb8();
        assert_eq!(i.dimensions(), (96, 96));
        assert!(i.get_pixel(48, 48).0[0] > 180 && i.get_pixel(48, 48).0[1] < 60);
        // see-through is white, not black
        let i = image::load_from_memory(&square(&png(100, 100), 96).unwrap()).unwrap().to_rgb8();
        assert!(i.get_pixel(4, 50).0.iter().all(|c| *c > 240));
        assert!(square(b"GIF89a nope", 96).is_err());
        // what a session takes from others
        use base64::Engine as _;
        let enc = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        assert!(crate::collab::proto::face(&enc(&b)).is_some());
        assert!(crate::collab::proto::face(&enc(&png(300, 300))).is_none(), "too large");
        assert!(crate::collab::proto::face(&enc(b"<svg/>")).is_none() && crate::collab::proto::face("%%").is_none());
    }

    /// Get, change and publish against a relay on this computer.
    #[test]
    fn what_other_apps_wrote_stays() {
        let r = vec![relay::tests::local_relay()];
        let k = Arc::new(Keys::generate().unwrap());
        assert!(find(&k.pubkey_hex(), &k, &r).unwrap().is_none());
        let first = k.sign(0, Vec::new(), json!({ "name": "old", "bot": false, "about": "hi", "picture": "" }).to_string(), 100).unwrap();
        relay::publish(&r[0], &first, Some(&k)).unwrap();
        // someone else's profile isn't mine
        let eve = Keys::generate().unwrap();
        relay::publish(&r[0], &eve.sign(0, Vec::new(), json!({ "name": "eve" }).to_string(), 200).unwrap(), Some(&eve)).unwrap();
        let p = find(&k.pubkey_hex(), &k, &r).unwrap().unwrap();
        assert_eq!((p.at, p.get("name")), (100, "old"));
        let id = super::super::new_account_id().unwrap();
        let ch = json!({ "name": "Mika", "about": "" }).as_object().unwrap().clone();
        let d = publish(&id, k.clone(), ch, None, Vec::new(), r.clone()).rx.recv().unwrap().map_err(|e| panic!("{e}")).unwrap();
        assert_eq!(Value::Object(d.profile.fields), json!({ "name": "Mika", "bot": false, "picture": "" }));
        assert_eq!(find(&k.pubkey_hex(), &k, &r).unwrap().unwrap().get("name"), "Mika");
        assert_eq!(saved(&id).get("name"), "Mika");
        // no relay: nothing is published over a profile nobody has seen
        let e = publish(&id, k, Map::new(), None, Vec::new(), vec!["ws://127.0.0.1:9".into()]).rx.recv().unwrap().err().unwrap();
        assert!(e.contains("Nothing was changed"), "{e}");
        forget(&id);
        assert_eq!(saved(&id), Profile::default());
    }
}
