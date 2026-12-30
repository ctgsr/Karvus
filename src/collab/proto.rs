//! What the people in a session say to each other. Everything here comes from someone else's
//! computer: sizes are limited, and texts are cleaned before they are shown.

use super::tree::{Node, Op};
use crate::nostr::Event;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub const VERSION: u32 = 4;
pub const MAX_CHAT: usize = 2000;
pub const KEEP_CHAT: usize = 200;
/// Largest message from a guest, and from the host (a whole song).
pub const MAX_UP: usize = 32 << 20;
pub const MAX_DOWN: usize = 128 << 20;
/// Before someone is let in, they may only say who they are.
pub const MAX_HELLO: usize = 16 << 10;
/// Most ops in one edit.
pub const MAX_OPS: usize = 200_000;
/// Most things in the shared bin, and entries of a folder shown at once.
pub const MAX_BIN: usize = 2000;
pub const MAX_ENTRIES: usize = 5000;
/// Names of files that are kept (what a file was called where it came from).
pub const MAX_NAMES: usize = 50_000;
/// Why a session is over for good: nobody gets back in with the same invitation.
pub const ENDED: &str = "The host ended the session";
pub const REMOVED: &str = "The host removed you from the session";
/// Most files in one message.
pub const MAX_BATCH: usize = 500;
/// Largest picture of someone (a JPEG or PNG), and its longest side.
pub const MAX_FACE: usize = 24 << 10;
pub const FACE_SIDE: u32 = 128;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Role {
    #[default]
    Editor,
    /// Looks, listens, talks and fetches files.
    Viewer,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Person {
    /// Their number in the session (the host is 0).
    pub id: u32,
    pub name: String,
    pub npub: String,
    pub role: Role,
}

/// Where someone is in the song.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Here {
    pub beat: f64,
    pub playing: bool,
    pub track: Option<u64>,
    pub clips: Vec<u64>,
    /// Their pointer over the arrangement: beat, track, and how far down its row (0 to 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<(f64, u64, f32)>,
    /// Writing in the chat.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub typing: bool,
}

impl Here {
    pub fn clean(mut self) -> Self {
        self.beat = if self.beat.is_finite() { self.beat.clamp(0.0, 1e9) } else { 0.0 };
        self.clips.truncate(64);
        self.at = self.at.filter(|a| a.0.is_finite() && a.2.is_finite()).map(|(b, t, y)| (b.clamp(0.0, 1e9), t, y.clamp(0.0, 1.0)));
        self
    }
}

/// What a line of the chat is about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum What {
    #[default]
    Said,
    /// They shared `files`.
    Files,
    Came,
    Went,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Line {
    /// Its number. One that comes again takes the place of the first.
    pub n: u64,
    pub what: What,
    /// Names in the shared bin.
    pub files: Vec<String>,
    pub who: u32,
    /// Their name then (they may be gone).
    pub name: String,
    /// Unix time.
    pub at: u64,
    pub text: String,
}

/// A file someone put in the session's bin.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BinFile {
    /// `blobs::is_name`.
    pub file: String,
    pub name: String,
    pub size: u64,
    pub who: u32,
}

/// How a track sounds, for those who don't have its plugins.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rendered {
    pub track: u64,
    /// `blobs::is_name`.
    pub file: String,
    pub who: u32,
}

/// A folder someone lets the others look into.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Folder {
    pub who: u32,
    pub id: u64,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub name: String,
    pub dir: bool,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum ToHost {
    Hello { version: u32, name: String, proof: Event },
    Edit { n: u64, ops: Vec<Op> },
    Here(Here),
    Say(String),
    /// Mine is different: send the whole song.
    Again,
    Bin(Vec<BinFile>),
    Unbin(String),
    /// What files of the song are called (file, name).
    Names(Vec<(String, String)>),
    /// What is installed on my computer (`common::numbers_of`).
    Plugins(Vec<u64>),
    /// My picture (base64 of a small JPEG or PNG; empty: none).
    Face(String),
    Rendered(Rendered),
    /// Every folder they share now.
    Folders(Vec<Folder>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum ToGuest {
    /// The host has yet to say yes.
    Wait,
    /// `last`: the last of your edits that was looked at.
    Welcome { you: u32, range: u64, title: String, seq: u64, song: Arc<Node>, chat: Vec<Line>, max_file: u64, last: u64 },
    /// Not let in, or put out.
    No(String),
    Edits { seq: u64, by: u32, n: u64, ops: Vec<Op> },
    Refused { n: u64, why: String },
    Song { seq: u64, song: Arc<Node> },
    Hash { seq: u64, hash: String },
    People(Vec<Person>),
    Here { who: u32, here: Here },
    Chat(Line),
    Bin(Vec<BinFile>),
    Names(Vec<(String, String)>),
    Plugins { who: u32, list: Vec<u64> },
    Face { who: u32, face: String },
    Folders(Vec<Folder>),
    Rendered(Vec<Rendered>),
}

/// A question on a stream of its own; the answer is an `Answer`, then the bytes of a file.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Ask {
    /// From this byte on (the rest is here already).
    File { file: String, from: u64 },
    /// What is in a folder of folder `id` of person `who` (names from the top down).
    Look { who: u32, id: u64, at: Vec<String> },
    Fetch { who: u32, id: u64, at: Vec<String> },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Answer {
    File { size: u64 },
    Entries(Vec<Entry>),
    No(String),
}

/// The picture in a `Face`, if it is one: small, and what it says.
pub fn face(b64: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    if b64.is_empty() || b64.len() > MAX_FACE * 4 / 3 + 4 {
        return None;
    }
    let b = base64::engine::general_purpose::STANDARD.decode(b64).ok()?;
    let kind = image::guess_format(&b).ok().filter(|k| matches!(k, image::ImageFormat::Jpeg | image::ImageFormat::Png))?;
    let (w, h) = image::ImageReader::with_format(std::io::Cursor::new(&b), kind).into_dimensions().ok()?;
    (w > 0 && h > 0 && w <= FACE_SIDE && h <= FACE_SIDE).then_some(b)
}

/// Text from someone else, safe to show: no control or direction characters, no longer than
/// `max` characters.
pub fn clean_text(s: &str, max: usize) -> String {
    let odd = |c: char| (c.is_control() && c != '\n') || matches!(c, '\u{200B}'..='\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2060}'..='\u{206F}' | '\u{FEFF}' | '\u{061C}' | '\u{FFF9}'..='\u{FFFB}' | '\u{E0000}'..='\u{E007F}');
    let s: String = s.chars().filter(|c| !odd(*c)).collect();
    s.trim().chars().take(max).collect()
}

/// A name in one line.
pub fn clean_name(s: &str) -> String {
    let n = clean_text(&s.replace('\n', " "), 40);
    if n.is_empty() { "Someone".into() } else { n }
}
