//! MCP: the multiplayer session that is open (`crate::collab`). Only to look at: inviting
//! people, letting them in and sharing files is the user's to do.

use super::tools::*;
use crate::collab::proto::Role;
use anyhow::Result;
use serde_json::{Value, json};

pub fn session(c: &mut Ctx, _: &Value) -> Result<Value> {
    let Some(l) = &c.daw.collab else { return Ok(json!({ "in_session": false })) };
    let me = l.me();
    let people: Vec<Value> = l.people.iter().map(|p| {
        let h = l.here.get(&p.id);
        json!({ "id": p.id, "name": p.name, "you": p.id == me, "host": p.id == 0, "role": if p.role == Role::Viewer { "viewer" } else { "editor" }, "beat": h.map(|h| h.beat), "track": h.and_then(|h| h.track), "clips": h.map(|h| &h.clips) })
    }).collect();
    Ok(json!({
        "in_session": c.daw.in_session(),
        "title": l.title,
        "you_host": l.is_host(),
        "state": l.state,
        "sounds_on_the_way": l.waiting(c.daw),
        "people": people,
        "waiting_at_the_door": l.knocks.iter().map(|k| &k.name).collect::<Vec<_>>(),
        "bin": l.bin.iter().map(|b| json!({ "name": b.name, "bytes": b.size, "from": b.who, "file": l.store.file(&b.file) })).collect::<Vec<_>>(),
        "folders": l.folders.iter().map(|f| json!({ "name": f.name, "from": f.who })).collect::<Vec<_>>(),
        "chat": l.chat.iter().map(|m| json!({ "from": m.name, "what": format!("{:?}", m.what).to_lowercase(), "files": m.files.iter().filter_map(|f| l.bin.iter().find(|b| b.file == *f)).map(|b| &b.name).collect::<Vec<_>>(), "text": m.text, "time": m.at })).collect::<Vec<_>>(),
    }))
}
