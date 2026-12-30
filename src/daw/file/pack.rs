//! A project as one archive: the song with everything it names, in one folder, so that it opens
//! on another computer. Files from elsewhere go into `NAME_files/shared/media/N/`, where a song
//! finds them again wherever it is (`here`), however the archive was unpacked.

use super::*;
use crate::archive::{unpack, Out, Progress};
use crate::plugins::builtin::{sfplayer, state_with_data};
use std::collections::BTreeSet;

/// A project ready to be packed on any thread.
pub struct Pack {
    f: ProjectFile,
    sounds: Vec<(PathBuf, Arc<AudioBuf>)>,
    states: Vec<(String, Vec<u8>)>,
}

/// The project as it is now, saved or not.
pub fn prepare(d: &DawState) -> Result<Pack> {
    all_here(d)?;
    let mut w = Writer::new(Some(PathBuf::new()), false);
    (w.defer, w.mem) = (Some(Vec::new()), Some(Vec::new()));
    let f = build(d, &mut w)?;
    Ok(Pack { f, sounds: w.defer.unwrap_or_default(), states: w.mem.unwrap_or_default() })
}

/// May this file go into an archive? A project from someone else can name any file on this
/// computer, and the archive may go back to them: only what a song can use is packed.
fn is_media(p: &Path) -> bool {
    let e = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    crate::collab::blobs::is_shareable(p) || crate::video::is_video(p) || crate::video::is_image(p) || crate::soundfont::is_soundfont(p) || crate::video::space::model::EXT.contains(&e.as_str())
}

/// The same for a file that `main` (an SFZ instrument, a model) names.
fn is_part(main: &Path, p: &Path) -> bool {
    let e = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    is_media(p) || (["sfzh", "inc", "h", "txt", "mtl", "bin"].contains(&e.as_str()) && main.parent().is_some_and(|d| p.starts_with(d)))
}

/// `a/../b` as `b`, without asking the disk.
fn plain(p: &Path) -> PathBuf {
    use std::path::Component as C;
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            C::CurDir => {}
            C::ParentDir => {
                out.pop();
            }
            c => out.push(c),
        }
    }
    out
}

/// A path as archives write it; none for a name that not every system can have.
fn slashes(p: &Path) -> Option<String> {
    let parts: Option<Vec<&str>> = p.components().map(|c| c.as_os_str().to_str().filter(|s| !s.contains(['\\', ':']) && !s.contains(char::is_control))).collect();
    Some(parts?.join("/"))
}

#[derive(Default)]
struct Media {
    /// Where each file the song names is in the archive (none: it isn't).
    known: HashMap<PathBuf, Option<PathBuf>>,
    /// (its name in the archive, the file, its size)
    files: Vec<(String, PathBuf, u64)>,
    n: usize,
    missing: BTreeSet<String>,
    out: BTreeSet<String>,
}

impl Media {
    fn add(&mut self, p: &Path, dir: &str) -> Option<PathBuf> {
        if let Some(k) = self.known.get(p) {
            return k.clone();
        }
        let to = self.find(p, dir);
        self.known.insert(p.to_path_buf(), to.clone());
        to
    }

    fn find(&mut self, p: &Path, dir: &str) -> Option<PathBuf> {
        let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if !is_media(p) {
            self.out.insert(name);
            return None;
        }
        let Ok(real) = crate::video::media::local_file(p, u64::MAX) else {
            self.missing.insert(name);
            return None;
        };
        self.n += 1;
        let dir = format!("{dir}/{}/media/{:03}", crate::collab::kept::BESIDE, self.n);
        let e = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
        let parts = match e.as_str() {
            "sfz" => crate::soundfont::files(p),
            "obj" | "gltf" | "glb" => crate::video::space::model::files(p),
            _ => Vec::new(),
        };
        let size = |p: &Path| std::fs::metadata(p).map_or(0, |m| m.len());
        if parts.len() < 2 {
            let stem = p.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let to = format!("{dir}/{}.{e}", crate::collab::blobs::safe_stem(&stem, "file"));
            self.files.push((to.clone(), real.clone(), size(&real)));
            return Some(to.into());
        }
        // those it is made of stay where they are, seen from it
        let main = plain(p);
        let mut root = main.parent()?.to_path_buf();
        let parts: BTreeSet<PathBuf> = parts.iter().map(|p| plain(p)).collect();
        let parts: Vec<PathBuf> = parts.into_iter().filter(|q| {
            let ok = *q == main || is_part(&main, q);
            if !ok {
                self.out.insert(q.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
            }
            ok
        }).collect();
        while !parts.iter().all(|q| q.starts_with(&root)) && root.pop() {}
        let mut at = None;
        for q in parts {
            let label = q.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let (Ok(real), Some(rel)) = (crate::video::media::local_file(&q, u64::MAX), q.strip_prefix(&root).ok().and_then(slashes)) else {
                self.out.insert(label);
                continue;
            };
            let to = format!("{dir}/{rel}");
            if q == main {
                at = Some(PathBuf::from(&to));
            }
            self.files.push((to, real.clone(), size(&real)));
        }
        at
    }
}

fn listed(what: &str, l: BTreeSet<String>) -> Option<String> {
    let n = l.len();
    let first: Vec<String> = l.into_iter().take(5).collect();
    (n > 0).then(|| format!("{what}: {}{}", first.join(", "), if n > 5 { format!(" and {} more", n - 5) } else { String::new() }))
}

/// Pack the project into `to`, in a folder called after it. Says what isn't in it.
pub fn write(mut k: Pack, to: &Path, p: &Progress) -> Result<Vec<String>> {
    let ext = crate::archive::Format::of(to).ok_or_else(|| anyhow!("{} is not a .zip or .tar.gz file", to.display()))?.ext();
    let file = to.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    // (.tgz is shorter)
    let cut = if file.to_ascii_lowercase().ends_with(&format!(".{ext}")) { ext.len() + 1 } else { 4 };
    let name = crate::collab::blobs::safe_stem(&file[..file.len() - cut], "Song");
    let dir = format!("{name}_files");

    let mut m = Media::default();
    let mut states = std::mem::take(&mut k.states);
    each_file(&mut k.f, &mut |place, _| match place {
        Place::Path(p) => {
            if let Some(new) = m.add(p, &dir) {
                *p = new;
            }
        }
        Place::Audio(_) => {}
        // (a SoundFont is named in its device's settings)
        Place::Plugin(pf) => {
            let Some(s) = states.iter_mut().find(|s| Some(&s.0) == pf.state_file.as_ref()) else { return };
            let Some(c) = soundfont_in(pf, &s.1) else { return };
            if let Some(new) = m.add(&c.path, &dir).and_then(|path| state_with_data(&s.1, &sfplayer::Choice { path, ..c }.data())) {
                s.1 = new;
            }
        }
    });
    let json = serde_json::to_vec_pretty(&k.f)?;
    let bytes = |b: &AudioBuf| (b.len() * b.num_channels()) as u64 * 4;
    p.expect(json.len() as u64 + states.iter().map(|s| s.1.len() as u64).chain(k.sounds.iter().map(|s| bytes(&s.1))).chain(m.files.iter().map(|f| f.2)).sum::<u64>());

    let mut o = Out::create(to, p)?;
    o.bytes(&format!("{name}/{name}.karvus"), &json)?;
    for (n, b) in &states {
        o.bytes(&format!("{name}/{dir}/{n}"), b)?;
    }
    for (n, b) in &k.sounds {
        o.wav(&format!("{name}/{dir}/{}", n.display()), b, WavFormat::Float32, &SampleMeta::default(), true)?;
    }
    for (n, from, _) in &m.files {
        o.file(&format!("{name}/{n}"), from)?;
    }
    o.finish()?;
    Ok([listed("missing on this computer", m.missing), listed("left out", m.out)].into_iter().flatten().collect())
}

/// Unpack an archive into a new folder in `into`: the project in it.
pub fn open(archive: &Path, into: &Path, p: &Progress) -> Result<PathBuf> {
    let dir = unpack(archive, into, p)?;
    // the one highest up, and the one called like its folder first
    let mut level = vec![dir.clone()];
    for _ in 0..4 {
        let mut all: Vec<_> = level.iter().flat_map(|d| std::fs::read_dir(d).into_iter().flatten().flatten().map(|e| e.path())).collect();
        all.sort();
        let songs: Vec<&PathBuf> = all.iter().filter(|p| p.extension().is_some_and(|e| e == "karvus") && p.is_file()).collect();
        if let Some(s) = songs.iter().find(|s| s.file_stem() == s.parent().and_then(|d| d.file_name())).or(songs.first()) {
            return Ok(s.to_path_buf());
        }
        level = all.into_iter().filter(|p| p.is_dir()).collect();
    }
    // (just made, by us)
    let _ = std::fs::remove_dir_all(&dir);
    Err(anyhow!("there is no Karvus project in it"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::Format;
    use crate::plugins::builtin::plugin_ref;
    use crate::video::film::FilmKind;

    /// A song with files from all over, packed in both formats: it opens elsewhere when they are gone.
    #[test]
    fn opens_on_another_computer() {
        let root = super::super::shared::tests::scratch("pack");
        let own = root.join("own/deep");
        std::fs::create_dir_all(own.join("instr/inner")).unwrap();
        std::fs::create_dir_all(own.join("instr/samples")).unwrap();
        image::RgbaImage::from_pixel(4, 4, image::Rgba([9, 9, 9, 255])).save(own.join("still.png")).unwrap();
        for n in ["clip.mp4", "look.cube", "type.ttf", "loop: one.wav"] {
            std::fs::write(own.join(n), n).unwrap();
        }
        let mut d = DawState::new();
        let sr = d.engine.sample_rate();
        let tone = Arc::new(AudioBuf::from_channels(vec![(0..4000).map(|i| (i as f32 * 0.05).sin()).collect()], sr));
        // an instrument that has its sounds beside its folder
        save_wav(&own.join("instr/samples/A.wav"), &tone, WavFormat::Pcm16, &Default::default()).unwrap();
        std::fs::write(own.join("instr/inner/piano.sfz"), "#include \"more.inc\"\n<region> sample=../samples/a.wav key=60\n<region> sample=../../../secret.key key=61").unwrap();
        std::fs::write(own.join("instr/inner/more.inc"), "<global> volume=-3\n").unwrap();
        std::fs::write(root.join("own/secret.key"), "private").unwrap();
        std::fs::write(own.join("m.obj"), "mtllib m.mtl\nv 0 0 0\nv 1 0 0\nv 1 1 0\nusemtl Red\nf 1 2 3\n").unwrap();
        std::fs::write(own.join("m.mtl"), "newmtl Red\nKd 1 0 0\n").unwrap();

        let t = d.project.add_track(TrackKind::Audio, "Voice");
        d.add_audio_clip(Some(t), 0.0, tone.clone(), "Hello", None);
        let ClipData::Audio(a) = &mut d.project.track_mut(t).unwrap().clips[0].data else { panic!() };
        a.video = Some(own.join("clip.mp4"));
        let i = d.project.add_track(TrackKind::Instrument, "Keys");
        d.add_instrument_plugin(i, &plugin_ref(&&sfplayer::DESC)).unwrap();
        let font = |d: &DawState| match &d.project.tracks.iter().find(|t| t.name == "Keys").unwrap().instruments.last().unwrap().kind {
            InstKind::Plugin(p) => sfplayer::Choice::of(&p.builtin.as_ref().unwrap().data()).unwrap(),
            _ => panic!(),
        };
        if let InstKind::Plugin(p) = &d.project.track(i).unwrap().instruments.last().unwrap().kind {
            p.builtin.as_ref().unwrap().set_data(sfplayer::Choice { path: own.join("instr/inner/piano.sfz"), bank: 0, number: 0 }.data());
        }
        let words = crate::video::text::TextSpec { font: Some(own.join("type.ttf")), ..Default::default() };
        d.project.track_mut(i).unwrap().instruments.last_mut().unwrap().video = Some(crate::video::text::text_source(&words));
        for p in [own.join("loop: one.wav"), own.join("clip.mp4"), own.join("look.cube"), own.join("m.obj"), own.join("gone.wav"), root.join("own/secret.key")] {
            d.project.bin.push(BinItem { id: 0, name: "x".into(), path: p, folder: String::new() });
        }
        d.film_edit(&[serde_json::from_value(serde_json::json!({ "op": "add", "start": 0, "len": 4, "path": own.join("still.png") })).unwrap()]).unwrap();
        d.project.path = Some(root.join("never/saved.karvus"));
        d.mark_saved();

        let mut packed = Vec::new();
        for (f, name) in [(Format::Zip, "My Söng.v2.zip"), (Format::TarGz, "My Söng.v2.tgz")] {
            let to = root.join(name);
            assert_eq!(Format::of(&to), Some(f));
            let p = Progress::default();
            let w = write(prepare(&d).unwrap(), &to, &p).unwrap();
            assert!(p.fraction() == 1.0 && w == ["missing on this computer: gone.wav", "left out: secret.key"], "{w:?} {}", p.fraction());
            packed.push(to);
        }
        assert!(!d.unsaved() && d.project.path == Some(root.join("never/saved.karvus")), "the open song stays as it is");

        std::fs::rename(root.join("own"), root.join("elsewhere")).unwrap();
        for a in &packed {
            let into = root.join("new");
            std::fs::create_dir_all(&into).unwrap();
            let file = open(a, &into, &Progress::default()).unwrap();
            assert_eq!(file, into.join("My Söng.v2/My Söng.v2.karvus"));
            assert_eq!(missing(&file).unwrap().iter().map(|m| m.name()).collect::<Vec<_>>(), ["gone.wav", "secret.key"]);
            // it may move once more, with its folder
            let moved = root.join("moved");
            std::fs::rename(&into, &moved).unwrap();
            let file = moved.join("My Söng.v2/My Söng.v2.karvus");
            let mut e = DawState::new();
            let w = load(&mut e, &file).unwrap();
            assert!(w.is_empty(), "{w:?}");
            let its = |p: &Path| p.starts_with(files_dir(&file)) && p.is_file();
            let c = font(&e);
            assert!(its(&c.path), "{:?}", c.path);
            let bank = crate::soundfont::load(&c.path).unwrap();
            assert_eq!((bank.missing.len(), bank.programs[0].zones.len()), (1, 1), "{:?}", bank.missing);
            assert!(crate::soundfont::files(&c.path).iter().any(|p| p.ends_with("more.inc")));
            let voice = e.project.tracks.iter().find(|t| t.name == "Voice").unwrap();
            let ClipData::Audio(a) = &voice.clips[0].data else { panic!() };
            assert!(a.buf.channels == tone.channels && std::fs::read(a.video.as_ref().unwrap()).unwrap() == b"clip.mp4");
            assert!(e.project.bin[..4].iter().all(|b| its(&b.path)), "{:?}", e.project.bin);
            // (one file is packed once)
            assert_eq!(Some(&e.project.bin[1].path), a.video.as_ref());
            assert_eq!(crate::video::space::model::load(&e.project.bin[3].path).unwrap().mats[0].color, [1.0, 0.0, 0.0]);
            let p = e.project.video.film.all_clips().find_map(|c| if let FilmKind::Media(p) = &c.kind { Some(p) } else { None }).unwrap();
            assert!(its(p) && p.ends_with("still.png"), "{p:?}");
            let v = e.project.tracks.iter().find(|t| t.name == "Keys").unwrap().instruments.last().unwrap().video.clone().unwrap();
            assert!(its(&crate::video::text::source_text(&v).unwrap().font.unwrap()));

            // saved there, it still has them, moved too; and cleaning up leaves them
            save(&e, &file).unwrap();
            let again = root.join("again");
            std::fs::rename(&moved, &again).unwrap();
            let file = again.join("My Söng.v2/My Söng.v2.karvus");
            assert_eq!(missing(&file).unwrap().len(), 2);
            // (only a SoundFont left, which its device's settings name)
            e.project.bin.clear();
            e.project.video.film = Default::default();
            e.project.tracks.retain(|t| t.name == "Keys");
            e.project.tracks[0].instruments.last_mut().unwrap().video = None;
            save(&e, &file).unwrap();
            assert!(names_own_media(&file) && missing(&file).unwrap().is_empty());
            assert!(!crate::daw::cleanup::scan(Some(&file)).iter().any(|i| i.path.ends_with("shared")));
            std::fs::remove_dir_all(&again).unwrap();
        }
        // an archive of something else
        let a = root.join("other.zip");
        let p = Progress::default();
        let mut o = Out::create(&a, &p).unwrap();
        o.bytes("readme.txt", b"hi").unwrap();
        o.finish().unwrap();
        std::fs::create_dir_all(root.join("new")).unwrap();
        assert!(open(&a, &root.join("new"), &Progress::default()).is_err());
        assert_eq!(std::fs::read_dir(root.join("new")).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }
}
