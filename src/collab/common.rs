//! Which plugins everyone in a session has. Each Karvus says what is installed on its computer
//! as numbers made of a plugin's format and id or name: whoever has a plugin too can tell, the
//! rest of the list stays unreadable. Karvus's own devices are everywhere and aren't in it.

use crate::daw::project::{InstKind, PluginSlot, Project};
use crate::plugins::{db, Format, PluginRef};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};

/// Most numbers from one person.
pub const MAX_PLUGINS: usize = 40_000;

fn number(f: Format, kind: &str, what: &str) -> u64 {
    let h = Sha256::digest(format!("karvus plugin|{}|{kind}|{what}", f.label()));
    u64::from_le_bytes(h[..8].try_into().unwrap())
}

/// A plugin counts as the same by its id or by its name, as when a song is opened.
fn numbers(r: &PluginRef) -> impl Iterator<Item = u64> + '_ {
    let id = r.sub_id.as_ref().map(|i| number(r.format, "id", i));
    id.into_iter().chain([number(r.format, "name", &r.name.to_ascii_lowercase())])
}

/// The numbers of what is installed here (it looks at every file: not for the UI thread).
pub fn numbers_of(known: &[db::Entry]) -> Vec<u64> {
    let mut l: Vec<u64> = known.iter().map(|e| &e.r).filter(|r| r.format != Format::Builtin && crate::plugins::is_trusted(r)).flat_map(numbers).collect();
    l.sort_unstable();
    l.dedup();
    l.truncate(MAX_PLUGINS);
    l
}

#[cfg(test)]
pub fn numbers_for_test(l: &[db::Entry]) -> HashSet<u64> {
    l.iter().flat_map(|e| numbers(&e.r)).collect()
}

/// What the others have.
#[derive(Clone, Default)]
pub struct Common {
    /// Name, and their plugins (None: they haven't said yet).
    pub people: BTreeMap<u32, (String, Option<HashSet<u64>>)>,
    /// Plugins that someone lacks aren't added.
    pub strict: bool,
}

impl Common {
    /// Who doesn't have a plugin.
    pub fn lacking(&self, r: &PluginRef) -> Vec<&str> {
        if r.format == Format::Builtin {
            return Vec::new();
        }
        let of: Vec<u64> = numbers(r).collect();
        self.people.values().filter(|(_, l)| l.as_ref().is_some_and(|l| !of.iter().any(|n| l.contains(n)))).map(|(n, _)| n.as_str()).collect()
    }

    /// Why a plugin can't be added. None: it can.
    pub fn refuses(&self, r: &PluginRef) -> Option<String> {
        Some(why(&self.lacking(r))).filter(|w| self.strict && !w.is_empty())
    }
}

/// "Mika and 3 others don't have it" (empty: everyone does).
pub fn why(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [a] => format!("{a} doesn't have it"),
        [a, b] => format!("{a} and {b} don't have it"),
        [a, rest @ ..] => format!("{a} and {} others don't have it", rest.len()),
    }
}

/// Every plugin of a song that isn't Karvus's own, once, with those inside effect graphs.
pub fn plugins_of(p: &Project) -> Vec<PluginRef> {
    let mut out: Vec<PluginRef> = Vec::new();
    let mut add = |r: &PluginRef| {
        if r.format != Format::Builtin && !out.iter().any(|x| x.format == r.format && x.sub_id == r.sub_id && x.name == r.name) {
            out.push(r.clone());
        }
    };
    let mut slot = |s: &PluginSlot| {
        add(&s.r);
        s.builtin.iter().flat_map(|b| b.inner_refs()).for_each(|r| add(&r));
    };
    p.master_fx.iter().for_each(&mut slot);
    for t in &p.tracks {
        t.fx.iter().for_each(&mut slot);
        t.clips.iter().chain(t.slots.iter().flatten().map(|s| &s.clip)).flat_map(|c| &c.fx).for_each(&mut slot);
        t.instruments.iter().for_each(|i| {
            if let InstKind::Plugin(s) = &i.kind {
                slot(s);
            }
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin(f: Format, id: Option<&str>, name: &str) -> PluginRef {
        PluginRef { format: f, path: Default::default(), sub_id: id.map(Into::into), name: name.into() }
    }

    #[test]
    fn who_lacks_a_plugin() {
        let has = |l: &[PluginRef]| Some(l.iter().flat_map(numbers).collect::<HashSet<u64>>());
        let synth = plugin(Format::Clap, Some("com.x.synth"), "Synth");
        let old = plugin(Format::Vst2, None, "Old Verb");
        let mut c = Common { strict: true, ..Default::default() };
        assert!(c.lacking(&synth).is_empty(), "alone");
        c.people.insert(1, ("Mika".into(), has(&[synth.clone(), old.clone()])));
        c.people.insert(2, ("Kim".into(), has(&[plugin(Format::Clap, Some("com.x.synth"), "Synth 2"), plugin(Format::Vst2, None, "old verb")])));
        // by id under another name, or by name; another format is another plugin
        assert!(c.refuses(&synth).is_none() && c.refuses(&old).is_none());
        assert_eq!(c.refuses(&plugin(Format::Vst3, Some("com.x.synth"), "Synth")).unwrap(), "Mika and Kim don't have it");
        c.people.insert(3, ("Eve".into(), has(&[])));
        assert_eq!(c.refuses(&synth).unwrap(), "Eve doesn't have it");
        // who hasn't said yet doesn't stand in the way
        c.people.insert(3, ("Eve".into(), None));
        assert!(c.refuses(&synth).is_none());
        // Karvus's own are everywhere
        c.people.insert(3, ("Eve".into(), has(&[])));
        assert!(c.lacking(&crate::plugins::builtin::plugin_ref(&crate::plugins::builtin::find("karvus.eq").unwrap())).is_empty());
        c.strict = false;
        assert!(c.refuses(&synth).is_none() && c.lacking(&synth) == ["Eve"]);
        assert_eq!(why(&["A", "B", "C"]), "A and 2 others don't have it");
    }
}
