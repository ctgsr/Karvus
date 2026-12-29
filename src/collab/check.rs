//! `--multiplayer-test host|join DIR [PROJECT]`: two processes of Karvus in one session, on
//! this computer only (no relays: the invitation goes through files in DIR).

use super::live::{self, Config, Live};
use super::net::Relays;
use super::proto::Role;
use crate::daw::DawState;
use crate::nostr::Keys;
use anyhow::{bail, ensure, Context, Result};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const NAME: &str = "Renamed by the guest";

fn config(name: &str) -> Config {
    Config { common_plugins: true, name: name.into(), relays: Relays::None, nostr: Vec::new(), max_file: 1 << 30, room: 1 << 32, ask_above: 1 << 28, face: String::new(), plugins: Default::default(), to_bin: true, pointer: true, wake: Arc::new(|| {}) }
}

/// Host the project, ask in whoever left their key in `dir`, and open the door.
pub fn host(d: &mut DawState, dir: &Path) {
    if d.collab.is_none() {
        let l = Keys::generate().and_then(|k| Live::host(d, Arc::new(k), config("Host"), dir.join("host/s")));
        match l {
            Ok(l) => d.collab = Some(Box::new(l)),
            Err(e) => eprintln!("can't host: {e:#}"),
        }
        return;
    }
    let Some(c) = d.collab.as_mut().filter(|c| c.is_host()) else { return };
    if c.guestlist.is_empty() {
        if let Ok(npub) = std::fs::read_to_string(dir.join("npub")) {
            let _ = c.invite(&npub, Role::Editor);
        }
    }
    if let Some(code) = c.guestlist.first().map(|g| g.code.clone()).filter(|g| !g.is_empty() && !dir.join("code").exists()) {
        let _ = std::fs::write(dir.join("code.new"), code).and_then(|()| std::fs::rename(dir.join("code.new"), dir.join("code")));
    }
    if let Some(k) = c.knocks.first().map(|k| k.npub.clone()) {
        let _ = c.answer(&k, true);
    }
}

fn wait(d: &mut DawState, what: &str, mut f: impl FnMut(&mut DawState) -> bool) -> Result<()> {
    let t = Instant::now();
    while !f(d) {
        d.collab_tick(false);
        ensure!(t.elapsed().as_secs() < 60, "{what}: nothing after a minute ({:?})", d.status);
        std::thread::sleep(Duration::from_millis(5));
    }
    println!("{what}: {:.1} s", t.elapsed().as_secs_f32());
    Ok(())
}

pub fn run(args: &[String]) -> Result<()> {
    let at = args.iter().position(|a| a == "--multiplayer-test").context("usage")?;
    let (Some(side), Some(dir)) = (args.get(at + 1), args.get(at + 2)) else { bail!("usage: --multiplayer-test host|join DIR [PROJECT]") };
    let dir = std::path::absolute(dir)?;
    std::fs::create_dir_all(&dir)?;
    let mut d = DawState::new();
    let said = |d: &DawState, t: &str| d.collab.as_ref().is_some_and(|c| c.chat.iter().any(|l| l.text == t));
    if side == "host" {
        if let Some(p) = args.get(at + 3) {
            crate::daw::file::load(&mut d, Path::new(p))?;
        }
        wait(&mut d, "someone's edit, words and file", |d| {
            host(d, &dir);
            said(d, "hello") && d.project.tracks.first().is_some_and(|t| t.name == NAME) && d.collab.as_ref().is_some_and(|c| c.bin.first().is_some_and(|b| c.store.file(&b.file).is_some()))
        })?;
        // into the guest's folder, and a file out of it
        let at = d.collab.as_ref().and_then(|c| c.folders.first().map(|f| (f.who, f.id))).context("no folder is shared")?;
        let (top, sub, file) = ((at.0, at.1, vec![]), (at.0, at.1, vec!["drums".to_string()]), (at.0, at.1, vec!["drums".to_string(), "kick.wav".into()]));
        for (spot, want) in [(&top, "drums"), (&sub, "kick.wav")] {
            d.collab.as_mut().context("it ended")?.look(spot.clone());
            wait(&mut d, "a look into the folder", |d| d.collab.as_ref().is_some_and(|c| c.listings.get(spot).is_some_and(|l| l.entries.is_some())))?;
            let l = d.collab.as_ref().and_then(|c| c.listings.get(spot)?.entries.clone()).context("no answer")?.map_err(|e| anyhow::anyhow!(e))?;
            let names: Vec<&str> = l.iter().map(|e| e.name.as_str()).collect();
            ensure!(names == [want], "the folder shows {names:?}");
        }
        for (spot, ok) in [(file, true), ((at.0, at.1, vec!["..".into(), "from the guest.wav".into()]), false), ((at.0, at.1, vec!["notes.txt".into()]), false)] {
            d.collab.as_mut().context("it ended")?.fetch(spot.clone());
            wait(&mut d, "a file of the folder", |d| d.collab.as_ref().is_some_and(|c| c.fetched.contains_key(&spot)))?;
            let r = d.collab.as_ref().and_then(|c| c.fetched.get(&spot).cloned()).context("no answer")?;
            println!("{:?}: {r:?}", spot.2);
            ensure!(r.is_ok() == ok, "that should {}have worked", if ok { "" } else { "not " });
        }
        if let Some(c) = &mut d.collab {
            c.say("got it");
        }
        return wait(&mut d, "they left", |d| d.collab.as_ref().is_none_or(|c| c.people.len() < 2));
    }
    let keys = Arc::new(Keys::generate()?);
    std::fs::write(dir.join("npub"), keys.npub())?;
    let mut code = String::new();
    wait(&mut d, "an invitation", |_| {
        code = std::fs::read_to_string(dir.join("code")).unwrap_or_default();
        !code.is_empty()
    })?;
    let inv = live::open_invite(&keys, &live::read_code(&code)?)?.1;
    d.collab = Some(Box::new(Live::join(inv, keys, config("Mika"), dir.join("guest/s"))?));
    wait(&mut d, "let in", |d| d.in_session())?;
    wait(&mut d, "every sound", |d| d.collab.as_ref().is_some_and(|c| c.waiting(d) == 0))?;
    println!("the song has {} tracks and {} clips", d.project.tracks.len(), d.project.tracks.iter().map(|t| t.clips.len()).sum::<usize>());
    d.project.tracks.first_mut().context("a song without tracks")?.name = NAME.into();
    let wav = dir.join("from the guest.wav");
    crate::audio::save_wav(&wav, &crate::audio::AudioBuf::new(1, 44100, 44100), crate::audio::WavFormat::Pcm16, &Default::default())?;
    let shared = dir.join("Shared samples");
    std::fs::create_dir_all(shared.join("drums"))?;
    std::fs::copy(&wav, shared.join("drums/kick.wav"))?;
    std::fs::write(shared.join("notes.txt"), "private")?;
    if let Some(c) = &mut d.collab {
        c.share_folder(&shared)?;
        c.share_file(&wav)?;
        c.say("hello");
    }
    // (somewhere to be seen)
    d.selected_track = d.project.tracks.get(1).map(|t| t.id);
    d.selected_clip = d.project.tracks.iter().flat_map(|t| &t.clips).nth(1).map(|c| c.id);
    if std::env::var_os("KARVUS_STAY").is_some() {
        println!("staying until stopped");
        d.seek_beat(9.0);
        if let Some(c) = &mut d.collab {
            c.say("the drop at @3.2 needs more kick");
            // (someone without any plugins but Karvus's own)
            c.tell(super::proto::ToHost::Plugins(Vec::new()));
            c.typing = Some(Instant::now());
        }
        loop {
            let at = d.selected_track.map(|t| (6.0, t, 0.4));
            if let Some(c) = &mut d.collab {
                c.pointer = at;
            }
            d.collab_tick(false);
            std::thread::sleep(Duration::from_millis(5));
            ensure!(d.collab.is_some(), "{:?}", d.status);
        }
    }
    wait(&mut d, "an answer", |d| said(d, "got it"))?;
    d.quit_session();
    println!("OK");
    Ok(())
}
