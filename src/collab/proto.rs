//! What the people in a session say to each other. Everything here comes from someone else's
//! computer: sizes are limited, and texts are cleaned before they are shown.

use super::tree::{Node, Op};
use crate::nostr::Event;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

pub const VERSION: u32 = 1;
pub const MAX_PEOPLE: usize = 8;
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
}

impl Here {
    pub fn clean(mut self) -> Self {
        self.beat = if self.beat.is_finite() { self.beat.clamp(0.0, 1e9) } else { 0.0 };
        self.clips.truncate(64);
        self
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Line {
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
    Bin(BinFile),
    Unbin(String),
    Rendered(Rendered),
    /// Every folder they share now.
    Folders(Vec<Folder>),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum ToGuest {
    /// The host has yet to say yes.
    Wait,
    Welcome { you: u32, range: u64, title: String, seq: u64, song: Arc<Node>, chat: Vec<Line>, max_file: u64 },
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
    Folders(Vec<Folder>),
    Rendered(Vec<Rendered>),
}

/// A question on a stream of its own; the answer is an `Answer`, then the bytes of a file.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub enum Ask {
    File(String),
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
