//! DAWproject export: tracks, buses, sends, clips, notes, sounds, plugins with their states,
//! automation, tempo, markers and the session, for other DAWs to open. Element order and
//! attributes follow the format's schema (https://github.com/bitwig/dawproject).
//!
//! Karvus's own instruments don't exist elsewhere, so a track that plays one is written twice:
//! rendered (its instruments and inserts), and its notes on a muted track.

use super::preset;
use super::*;
use crate::audio::{save_wav, SampleMeta, WavFormat};
use crate::daw::automation::{envelope, norm_to_pan, norm_to_vol};
use crate::daw::project::{TapPoint, Track};
use crate::daw::render::safe_name;
use crate::daw::session::FollowAction;
use crate::dsp::effects::ParamDesc;
use crate::video::model::Ease;
use std::collections::{BTreeSet, HashSet};
use std::fmt::Write as _;
use std::io::Write as _;

type Render = Box<dyn FnOnce(&dyn Fn(f32)) -> AudioBuf + Send>;

enum Content {
    Bytes(Vec<u8>),
    Audio(Arc<AudioBuf>),
    Render(Render),
}

/// Everything that goes into the archive, ready to be written on another thread.
pub struct Package {
    files: Vec<(String, Content)>,
    pub warnings: Vec<String>,
}

fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\n' => o.push_str("&#10;"),
            '\t' => o.push(' '),
            // (not allowed in XML at all)
            c if c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}') => {}
            c => o.push(c),
        }
    }
    o
}

/// A number, as short as it can be.
fn n(v: f64) -> String {
    let s = format!("{:.9}", if v.is_finite() { v } else { 0.0 });
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s == "-0" || s.is_empty() { "0".into() } else { s.into() }
}

fn hex(c: egui::Color32) -> String {
    format!("#{:02x}{:02x}{:02x}", c.r(), c.g(), c.b())
}

struct Writer<'a> {
    d: &'a DawState,
    x: String,
    files: Vec<(String, Content)>,
    /// Sounds written already, by their buffer.
    sounds: HashMap<usize, String>,
    /// Automation targets that have an XML id, and how their values are written.
    params: Vec<(Target, String, Scale)>,
    rendered: HashSet<u64>,
    lost: BTreeSet<String>,
    ids: usize,
}

#[derive(Clone, Copy)]
enum Scale {
    Gain,
    Pan,
    Norm,
    Plain(&'static ParamDesc),
}

impl Scale {
    fn value(self, v: f32) -> f64 {
        match self {
            Scale::Gain => norm_to_vol(v) as f64,
            Scale::Pan => (norm_to_pan(v) as f64 + 1.0) / 2.0,
            Scale::Norm => v as f64,
            Scale::Plain(d) => builtin::from_norm(d, v as f64) as f64,
        }
    }
    fn unit(self) -> &'static str {
        match self {
            Scale::Gain => "linear",
            Scale::Pan | Scale::Norm => "normalized",
            Scale::Plain(d) => plain_unit(d),
        }
    }
}

fn plain_unit(d: &ParamDesc) -> &'static str {
    use crate::dsp::effects::PK;
    match d.kind {
        PK::Lin("dB") | PK::Log("dB") => "decibel",
        PK::Lin("Hz") | PK::Log("Hz") => "hertz",
        PK::Lin("ms") | PK::Log("ms") => "seconds",
        _ => "linear",
    }
}
/// (times are written in seconds)
fn plain_value(d: &ParamDesc, v: f64) -> f64 {
    if plain_unit(d) == "seconds" { v / 1000.0 } else { v }
}

/// Lay out the project for `write`.
pub fn package(d: &DawState) -> Package {
    let mut w = Writer { d, x: String::new(), files: Vec::new(), sounds: HashMap::new(), params: Vec::new(), rendered: HashSet::new(), lost: BTreeSet::new(), ids: 0 };
    w.project();
    let mut files = vec![
        ("project.xml".to_string(), Content::Bytes(std::mem::take(&mut w.x).into_bytes())),
        ("metadata.xml".to_string(), Content::Bytes(format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<MetaData>\n  <Title>{}</Title>\n</MetaData>\n", esc(&d.project.name)).into_bytes())),
    ];
    files.append(&mut w.files);
    let mut warnings = Vec::new();
    if !w.rendered.is_empty() {
        warnings.push(format!("{} rendered to audio (they play Karvus's own instruments), with their notes on muted tracks", if w.rendered.len() == 1 { "1 track is".into() } else { format!("{} tracks are", w.rendered.len()) }));
    }
    if !w.lost.is_empty() {
        warnings.push(format!("left out: {}", w.lost.into_iter().collect::<Vec<_>>().join(", ")));
    }
    Package { files, warnings }
}

/// Write the archive to `out` (through a temporary file beside it).
pub fn write(p: Package, out: &Path, progress: &dyn Fn(f32)) -> Result<()> {
    let name = out.file_name().context("no file name")?.to_string_lossy().to_string();
    let part = out.with_file_name(format!(".{name}.{}.part", std::process::id()));
    let r = (|| {
        let f = std::fs::File::create(&part).with_context(|| format!("writing {}", part.display()))?;
        let mut z = zip::ZipWriter::new(std::io::BufWriter::new(f));
        let total = p.files.len().max(1) as f32;
        for (i, (name, c)) in p.files.into_iter().enumerate() {
            let audio = !matches!(c, Content::Bytes(_));
            // (sound at the fastest level: little is won but for the silence in it, which is a lot)
            let o = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            z.start_file(name, o.compression_level(audio.then_some(1)).large_file(audio))?;
            let at = i as f32 / total;
            let buf = match c {
                Content::Bytes(b) => {
                    z.write_all(&b)?;
                    continue;
                }
                Content::Audio(a) => a,
                Content::Render(r) => Arc::new(r(&|x| progress(at + x / total))),
            };
            let tmp = crate::video::TempFile::new("karvus_export", "wav")?;
            save_wav(&tmp.0, &buf, WavFormat::Float32, &SampleMeta::default())?;
            std::io::copy(&mut std::fs::File::open(&tmp.0)?, &mut z)?;
            progress((i + 1) as f32 / total);
        }
        z.finish()?.flush()?;
        std::fs::rename(&part, out).with_context(|| format!("writing {}", out.display()))
    })();
    if r.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    r
}

impl Writer<'_> {
    fn id(&mut self) -> String {
        self.ids += 1;
        format!("x{}", self.ids)
    }

    fn project(&mut self) {
        let p = &self.d.project;
        let (num, den) = p.tempo().sig(0.0);
        let _ = write!(
            self.x,
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Project version=\"1.0\">\n<Application name=\"Karvus\" version=\"{}\"/>\n<Transport>\n<Tempo unit=\"bpm\" min=\"10\" max=\"999\" value=\"{}\" id=\"tempo\" name=\"Tempo\"/>\n<TimeSignature numerator=\"{num}\" denominator=\"{den}\" id=\"signature\"/>\n</Transport>\n<Structure>\n",
            env!("CARGO_PKG_VERSION"),
            n(p.bpm)
        );
        for t in p.tracks.iter().filter(|t| t.kind == TrackKind::Instrument && plays_karvus(t)) {
            self.rendered.insert(t.id);
        }
        if p.automation.lfos.iter().any(|l| l.enabled) {
            self.lost.insert("LFOs and other modulators".into());
        }
        self.tracks(None, 0);
        self.x += "<Track contentType=\"audio notes\" loaded=\"true\" id=\"master\" name=\"Master\">\n<Channel role=\"master\" audioChannels=\"2\" solo=\"false\" id=\"master-channel\">\n";
        self.devices(None, &[], &p.master_fx);
        self.mixer(None, p.master_volume, 0.0, false, &[]);
        self.x += "</Channel>\n</Track>\n</Structure>\n<Arrangement id=\"arrangement\">\n<Lanes timeUnit=\"beats\" id=\"lanes\">\n";
        for t in &p.tracks {
            self.arrangement(t);
        }
        self.automation();
        self.x += "</Lanes>\n";
        if !p.markers.is_empty() {
            self.x += "<Markers timeUnit=\"beats\" id=\"markers\">\n";
            for m in &p.markers {
                let _ = writeln!(self.x, "<Marker time=\"{}\" name=\"{}\"/>", n(m.beat), esc(&m.name));
            }
            self.x += "</Markers>\n";
        }
        let points = &p.tempo_map.points;
        if !points.is_empty() {
            self.x += "<TempoAutomation timeUnit=\"beats\" unit=\"bpm\" id=\"tempo-points\">\n<Target parameter=\"tempo\"/>\n";
            let all: Vec<(f64, f64, bool)> = std::iter::once((0.0, p.bpm, false)).chain(points.iter().map(|p| (p.beat, p.bpm, p.ramp))).collect();
            for (i, (beat, v, _)) in all.iter().enumerate() {
                let line = all.get(i + 1).is_some_and(|n| n.2);
                let _ = writeln!(self.x, "<RealPoint time=\"{}\" value=\"{}\" interpolation=\"{}\"/>", n(*beat), n(*v), if line { "linear" } else { "hold" });
            }
            self.x += "</TempoAutomation>\n";
        }
        if p.tempo_map.sigs.iter().any(|s| s.beat > 0.0) {
            let _ = write!(self.x, "<TimeSignatureAutomation timeUnit=\"beats\" id=\"signature-points\">\n<Target parameter=\"signature\"/>\n<TimeSignaturePoint time=\"0\" numerator=\"{num}\" denominator=\"{den}\"/>\n");
            for s in p.tempo_map.sigs.iter().filter(|s| s.beat > 0.0) {
                let _ = writeln!(self.x, "<TimeSignaturePoint time=\"{}\" numerator=\"{}\" denominator=\"{}\"/>", n(s.beat), s.num, s.den);
            }
            self.x += "</TimeSignatureAutomation>\n";
        }
        self.x += "</Arrangement>\n";
        self.scenes();
        self.x += "</Project>\n";
    }

    /// The tracks inside `parent`, with what is inside them.
    fn tracks(&mut self, parent: Option<u64>, depth: usize) {
        let d = self.d;
        for t in d.project.tracks.iter().filter(|t| d.project.parent_of(t.id) == parent) {
            let color = hex(crate::ui::daw::track_color(t.color));
            let id = t.id;
            if t.kind == TrackKind::Group {
                let filled = d.project.tracks.iter().any(|x| d.project.parent_of(x.id) == Some(id));
                let (content, role) = if filled { ("tracks", "submix") } else { ("audio", "effect") };
                self.open_track(t, &format!("t{id}"), &t.name, content, role, &color);
                self.devices(Some(id), &[], &t.fx);
                self.mixer(Some(id), t.volume, t.pan, t.mute, &t.sends);
                self.x += "</Channel>\n";
                if depth < 64 {
                    self.tracks(Some(id), depth + 1);
                }
                self.x += "</Track>\n";
                continue;
            }
            let rendered = self.rendered.contains(&id);
            let content = if t.kind == TrackKind::Audio || rendered { "audio" } else { "notes" };
            self.open_track(t, &format!("t{id}"), &t.name, content, "regular", &color);
            if !rendered {
                self.devices(Some(id), &t.instruments, &t.fx);
            }
            self.mixer(Some(id), t.volume, t.pan, t.mute, &t.sends);
            self.x += "</Channel>\n</Track>\n";
            if rendered {
                self.open_track(t, &format!("n{id}"), &format!("{} (notes)", t.name), "notes", "regular", &color);
                self.x += "<Mute value=\"true\"/>\n<Volume unit=\"linear\" min=\"0\" max=\"2\" value=\"1\"/>\n</Channel>\n</Track>\n";
            }
        }
    }

    fn open_track(&mut self, t: &Track, id: &str, name: &str, content: &str, role: &str, color: &str) {
        let to = self.d.project.parent_of(t.id).map_or("master-channel".to_string(), |p| format!("t{p}-channel"));
        let comment = if t.comment.is_empty() { String::new() } else { format!(" comment=\"{}\"", esc(&t.comment)) };
        let solo = t.solo && !id.starts_with('n');
        let _ = write!(self.x, "<Track contentType=\"{content}\" loaded=\"true\" id=\"{id}\" name=\"{}\" color=\"{color}\"{comment}>\n<Channel role=\"{role}\" audioChannels=\"2\" solo=\"{solo}\" destination=\"{to}\" id=\"{id}-channel\">\n", esc(name));
    }

    /// Mute, pan, sends and volume.
    fn mixer(&mut self, id: Option<u64>, volume: f32, pan: f32, mute: bool, sends: &[crate::daw::project::TrackSend]) {
        let key = id.map_or("master".to_string(), |i| format!("t{i}"));
        let _ = write!(self.x, "<Mute value=\"{mute}\" id=\"{key}-mute\" name=\"Mute\"/>\n<Pan unit=\"normalized\" min=\"0\" max=\"1\" value=\"{}\" id=\"{key}-pan\" name=\"Pan\"/>\n", n((pan as f64 + 1.0) / 2.0));
        let sends: Vec<_> = sends.iter().filter(|s| self.d.project.track(s.to).is_some()).collect();
        if !sends.is_empty() {
            self.x += "<Sends>\n";
            for s in sends {
                let (sid, kind) = (self.id(), if s.pre { "pre" } else { "post" });
                let _ = writeln!(self.x, "<Send destination=\"t{}-channel\" type=\"{kind}\" id=\"{sid}\"><Enable value=\"{}\"/><Volume unit=\"linear\" min=\"0\" max=\"2\" value=\"{}\"/></Send>", s.to, s.enabled, n(s.amount as f64));
            }
            self.x += "</Sends>\n";
        }
        let _ = writeln!(self.x, "<Volume unit=\"linear\" min=\"0\" max=\"2\" value=\"{}\" id=\"{key}-volume\" name=\"Volume\"/>", n(volume as f64));
        self.params.push((id.map_or(Target::MasterVolume, Target::TrackVolume), format!("{key}-volume"), Scale::Gain));
        if let Some(i) = id {
            self.params.push((Target::TrackPan(i), format!("{key}-pan"), Scale::Pan));
        }
    }

    fn devices(&mut self, track: Option<u64>, rack: &[InstSlot], fx: &[PluginSlot]) {
        let mut any = false;
        let slots = rack.iter().filter_map(|s| match &s.kind {
            InstKind::Plugin(p) => Some((p, s.id, s.enabled, "instrument")),
            InstKind::Sampler(_) => None,
        });
        if rack.iter().any(|s| s.transpose != 0 || s.key_lo > 0 || s.key_hi < 127 || (s.volume - 1.0).abs() > 1e-3 || s.pan.abs() > 1e-3) {
            self.lost.insert("volumes, transposing and key ranges inside instrument racks".into());
        }
        for (p, id, enabled, role) in slots.chain(fx.iter().map(|p| (p, p.id, p.enabled, "audioFX"))) {
            if !any {
                self.x += "<Devices>\n";
                any = true;
            }
            if role == "audioFX" && p.mix < 0.999 {
                self.lost.insert("the dry / wet mix of effect slots".into());
            }
            if p.sidechain.is_some() {
                self.lost.insert("sidechains".into());
            }
            match &p.builtin {
                Some(b) => self.own_device(p, b, track, id, enabled),
                None => self.plugin(p, track, id, enabled, role),
            }
        }
        if any {
            self.x += "</Devices>\n";
        }
    }

    fn plugin(&mut self, p: &PluginSlot, track: Option<u64>, id: u64, enabled: bool, role: &str) {
        // (the format only knows these)
        if !matches!(p.r.format, Format::Vst2 | Format::Vst3 | Format::Clap) {
            self.lost.insert(format!("{} ({} plugins have no place in the format)", p.name, p.r.format.label()));
            return;
        }
        // (which parameters need an id)
        let lanes: Vec<u32> = self.d.project.automation.lanes.iter().filter_map(|l| match l.target {
            Target::Param { track: t, plugin, index } if t == track && plugin == id => Some(index),
            _ => None,
        }).collect();
        let (state, vst2, params) = {
            let mut g = p.plugin.lock();
            let params: Vec<(u32, u32, String, f64)> = lanes.iter().filter_map(|i| {
                let pid = g.param_id(*i as usize)?;
                let info = g.param_info(*i as usize)?;
                Some((*i, pid, info.name, info.value))
            }).collect();
            (g.save_state(), g.vst2_id(), params)
        };
        let sub = p.r.sub_id.clone().unwrap_or_default();
        let (tag, dev, ext, data) = match p.r.format {
            Format::Vst3 => {
                let cid = preset::vst3_id(&sub).to_uppercase();
                // Karvus keeps the component's state with its length first, then the controller's
                let data = state.filter(|s| s.len() >= 4).and_then(|s| {
                    let len = u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize;
                    Some(preset::write_vstpreset(&cid, s.get(4..4 + len)?, s.get(4 + len..)?))
                });
                ("Vst3Plugin", cid, "vstpreset", data)
            }
            Format::Clap => ("ClapPlugin", sub.clone(), "clap-preset", state.map(|s| preset::write_clap(&sub, &s))),
            _ => {
                let (uid, version) = vst2.unwrap_or_default();
                ("Vst2Plugin", uid.to_string(), "fxb", state.map(|s| preset::write_fxb(uid, version, &s)))
            }
        };
        let name = esc(&p.r.name);
        let _ = writeln!(self.x, "<{tag} deviceID=\"{}\" deviceName=\"{name}\" deviceRole=\"{role}\" loaded=\"true\" name=\"{}\" id=\"p{id}\">", esc(&dev), esc(&p.name));
        if !params.is_empty() {
            self.x += "<Parameters>\n";
            for (i, pid, name, v) in params {
                let xid = format!("p{id}-{i}");
                let _ = writeln!(self.x, "<RealParameter parameterID=\"{}\" unit=\"normalized\" min=\"0\" max=\"1\" value=\"{}\" id=\"{xid}\" name=\"{}\"/>", pid as i32, n(v), esc(&name));
                self.params.push((Target::Param { track, plugin: id, index: i }, xid, Scale::Norm));
            }
            self.x += "</Parameters>\n";
        }
        let _ = writeln!(self.x, "<Enabled value=\"{enabled}\" id=\"p{id}-on\" name=\"On/Off\"/>");
        if let Some(d) = data {
            let path = format!("plugins/{id}.{ext}");
            let _ = writeln!(self.x, "<State path=\"{path}\"/>");
            self.files.push((path, Content::Bytes(d)));
        }
        let _ = writeln!(self.x, "</{tag}>");
    }

    /// Karvus's equalizer and dynamics, as the format's generic devices.
    fn own_device(&mut self, p: &PluginSlot, b: &builtin::Shared, track: Option<u64>, id: u64, enabled: bool) {
        let tag = match b.desc.id {
            "karvus.eq" => "Equalizer",
            "karvus.compressor" => "Compressor",
            "karvus.gate" => "NoiseGate",
            "karvus.limiter" => "Limiter",
            _ => {
                self.lost.insert(p.name.clone());
                return;
            }
        };
        let _ = writeln!(self.x, "<{tag} deviceName=\"{tag}\" deviceRole=\"audioFX\" loaded=\"true\" name=\"{}\" id=\"p{id}\">\n<Enabled value=\"{enabled}\"/>", esc(&p.name));
        if tag == "Equalizer" {
            for k in 1..=builtin::eq::BANDS {
                let get = |s: &str| param_index(b.desc, &format!("{k} {s}")).map_or(0.0, |i| b.get(i));
                let on = get("On") > 0.5;
                if !on {
                    continue;
                }
                let kind = ["bell", "lowShelf", "highShelf", "highPass", "lowPass", "notch", "bandPass"].get(get("Type") as usize).copied().unwrap_or("bell");
                let _ = writeln!(self.x, "<Band type=\"{kind}\" order=\"{}\">", (get("Slope") as i32 + 1) * 2);
                for s in ["Freq", "Gain", "Q"] {
                    self.own_param(b, track, id, &format!("{k} {s}"), s);
                }
                self.x += "<Enabled value=\"true\"/>\n</Band>\n";
            }
            self.own_param(b, track, id, "Output", "OutputGain");
        } else {
            // (in the schema's order)
            let list: &[(&str, &str)] = match tag {
                "Compressor" => &[("Attack", "Attack"), ("Auto makeup", "AutoMakeup"), ("Makeup", "OutputGain"), ("Ratio", "Ratio"), ("Release", "Release"), ("Threshold", "Threshold")],
                "NoiseGate" => &[("Attack", "Attack"), ("Range", "Range"), ("Release", "Release"), ("Threshold", "Threshold")],
                _ => &[("Input", "InputGain"), ("Release", "Release"), ("Ceiling", "Threshold")],
            };
            for (name, tag) in list {
                self.own_param(b, track, id, name, tag);
            }
        }
        let _ = writeln!(self.x, "</{tag}>");
    }

    fn own_param(&mut self, b: &builtin::Shared, track: Option<u64>, id: u64, name: &str, tag: &str) {
        let Some(i) = param_index(b.desc, name) else { return };
        let d = &b.desc.params[i];
        let v = b.get(i);
        if tag == "AutoMakeup" {
            let _ = writeln!(self.x, "<{tag} value=\"{}\"/>", v > 0.5);
            return;
        }
        let xid = format!("p{id}-{i}");
        let _ = writeln!(self.x, "<{tag} unit=\"{}\" min=\"{}\" max=\"{}\" value=\"{}\" id=\"{xid}\" name=\"{}\"/>", plain_unit(d), n(plain_value(d, d.min as f64)), n(plain_value(d, d.max as f64)), n(plain_value(d, v as f64)), esc(name));
        self.params.push((Target::Param { track, plugin: id, index: i as u32 }, xid, Scale::Plain(d)));
    }

    /// The archive's name for a sound.
    fn sound(&mut self, buf: &Arc<AudioBuf>, name: &str) -> String {
        if let Some(p) = self.sounds.get(&(Arc::as_ptr(buf) as usize)) {
            return p.clone();
        }
        let path = self.sound_name(name);
        self.sounds.insert(Arc::as_ptr(buf) as usize, path.clone());
        self.files.push((path.clone(), Content::Audio(buf.clone())));
        path
    }
    fn sound_name(&self, name: &str) -> String {
        let k = self.files.iter().filter(|f| f.0.starts_with("audio/")).count() + 1;
        let name = name.rsplit(['/', '\\']).next().unwrap_or(name);
        let stem = name.rsplit_once('.').filter(|x| x.1.len() <= 4).map_or(name, |x| x.0);
        let plain: String = safe_name(stem).chars().map(|c| if c.is_control() || r#"\:*?"<>|"#.contains(c) { '_' } else { c }).take(80).collect();
        format!("audio/{k:03} {}.wav", plain.trim())
    }

    fn arrangement(&mut self, t: &Track) {
        let id = t.id;
        if t.kind == TrackKind::Group {
            return;
        }
        if self.rendered.contains(&id) {
            let (secs, sr) = (self.d.project.tempo().secs(self.d.project.song_end()) + 2.0, self.d.engine.sample_rate());
            if t.clips.iter().any(|c| !c.muted) {
                let mut p = self.d.project.clone();
                if let Some(t) = p.track_mut(id) {
                    t.mute = false;
                }
                let mut snap = p.snapshot();
                snap.tap = Some((id, TapPoint::PreFader));
                let (shared, len) = (self.d.engine.shared.clone(), (secs * sr as f64) as u64);
                let path = self.sound_name(&t.name);
                self.files.push((path.clone(), Content::Render(Box::new(move |pr| shared.render_offline_from(&snap, 0, len, pr)))));
                let beats = self.d.project.tempo().beat(secs);
                let (a, b) = (self.id(), self.id());
                let _ = write!(self.x, "<Lanes track=\"t{id}\" id=\"{a}\">\n<Clips id=\"{b}\">\n<Clip time=\"0\" duration=\"{}\" contentTimeUnit=\"seconds\" playStart=\"0\" name=\"{}\">\n", n(beats), esc(&t.name));
                self.audio(&path, 2, sr, secs);
                self.x += "</Clip>\n</Clips>\n</Lanes>\n";
            }
        }
        if t.clips.is_empty() {
            return;
        }
        let key = if self.rendered.contains(&id) { "n" } else { "t" };
        let (a, b) = (self.id(), self.id());
        let _ = write!(self.x, "<Lanes track=\"{key}{id}\" id=\"{a}\">\n<Clips id=\"{b}\">\n");
        let versions = self.d.project.versions();
        for c in &t.clips {
            self.clip(&crate::daw::trigger::versioned(c, versions.get(&id)), false, true);
        }
        self.x += "</Clips>\n</Lanes>\n";
    }

    fn audio(&mut self, path: &str, channels: usize, sr: u32, secs: f64) {
        let id = self.id();
        let _ = writeln!(self.x, "<Audio algorithm=\"raw\" channels=\"{channels}\" sampleRate=\"{sr}\" duration=\"{}\" timeUnit=\"seconds\" id=\"{id}\">\n<File path=\"{}\"/>\n</Audio>", n(secs), esc(path));
    }

    /// A clip: in the arrangement, or in a session slot (with its loop, unless it plays once).
    fn clip(&mut self, c: &Clip, session: bool, looped: bool) {
        let (time, name) = (if session { 0.0 } else { c.start }, esc(&c.name));
        let off = if c.muted { " enable=\"false\"" } else { "" };
        if !c.fx.is_empty() {
            self.lost.insert("effects on single clips".into());
        }
        match &c.data {
            ClipData::Midi(notes) => {
                // (room before the pattern's start has no place in the format)
                let (mut notes, offset) = if c.offset >= 0.0 && c.plays == 0 { (notes.clone(), c.offset) } else { (c.played_notes(), 0.0) };
                // (as they sound: the format has no tunings)
                if let Some((r, ks)) = self.d.project.tuned() {
                    notes = r.notes(notes, &ks);
                }
                let lp = if session && looped { format!(" loopStart=\"{}\" loopEnd=\"{}\"", n(offset), n(offset + c.len)) } else { String::new() };
                let id = self.id();
                let _ = write!(self.x, "<Clip time=\"{}\" duration=\"{}\" contentTimeUnit=\"beats\" playStart=\"{}\"{lp}{off} name=\"{name}\">\n<Notes id=\"{id}\">\n", n(time), n(c.len), n(offset));
                let bps = self.d.project.tempo().bpm(c.start) / 60.0;
                for k in &notes {
                    if k.mute {
                        self.lost.insert("muted notes".into());
                        continue;
                    }
                    if k.slide {
                        self.lost.insert("slide notes".into());
                        continue;
                    }
                    let (v, rel) = (n((k.vel as f64 / 127.0 * 1e6).round() / 1e6), if k.rel > 0 { k.rel } else { k.vel });
                    let rel = n((rel as f64 / 127.0 * 1e6).round() / 1e6);
                    let _ = write!(self.x, "<Note time=\"{}\" duration=\"{}\" channel=\"0\" key=\"{}\" vel=\"{v}\" rel=\"{rel}\"", n(k.start), n(k.len), k.key);
                    if !k.is_bent() {
                        self.x += "/>\n";
                        continue;
                    }
                    self.note_curves(k, bps);
                    self.x += "</Note>\n";
                }
                self.x += "</Notes>\n</Clip>\n";
            }
            ClipData::Audio(a) => {
                if a.moves.active() {
                    self.lost.insert("clip vibrato and scratch".into());
                }
                let sr = a.buf.sample_rate.max(1);
                let from = a.offset as f64 / sr as f64;
                let lp = if session && looped { format!(" loopStart=\"{}\" loopEnd=\"{}\"", n(from), n(from + self.d.project.tempo().dur(0.0, c.len))) } else { String::new() };
                let _ = writeln!(self.x, "<Clip time=\"{}\" duration=\"{}\" contentTimeUnit=\"seconds\" playStart=\"{}\"{lp} fadeTimeUnit=\"beats\" fadeInTime=\"{}\" fadeOutTime=\"{}\"{off} name=\"{name}\">", n(time), n(c.len), n(from), n(a.fade_in.len), n(a.fade_out.len));
                let path = self.sound(&a.buf, &c.name);
                let loud = (a.gain - 1.0).abs() > 1e-4;
                if loud {
                    let id = self.id();
                    let _ = writeln!(self.x, "<Lanes id=\"{id}\">");
                }
                self.audio(&path, a.buf.num_channels(), sr, a.buf.len() as f64 / sr as f64);
                if loud {
                    let id = self.id();
                    let _ = writeln!(self.x, "<Points unit=\"linear\" id=\"{id}\">\n<Target expression=\"gain\"/>\n<RealPoint time=\"0\" value=\"{}\" interpolation=\"hold\"/>\n</Points>\n</Lanes>", n(a.gain as f64));
                }
                self.x += "</Clip>\n";
            }
        }
    }

    /// A note's exact pitch, line, vibrato and expression, as the format's note expressions.
    fn note_curves(&mut self, k: &Note, bps: f64) {
        use crate::daw::bend::{self, Point};
        use crate::plugins::Expr;
        let mut k = k.clone();
        crate::daw::noteshape::bake_vibrato(&mut k, bps);
        let b = k.bend.as_deref().cloned().unwrap_or_default();
        let tune = k.tune / 100.0;
        let line = if b.points.is_empty() { vec![Point::default()] } else { b.points.clone() };
        let curves = [("transpose", "semitones", line, tune, 1.0), ("pressure", "normalized", b.curve(Expr::Pressure).clone(), 0.0, 1.0), ("timbre", "normalized", b.curve(Expr::Slide).clone(), 0.0, 1.0), ("pan", "normalized", b.curve(Expr::Pan).clone(), 0.5, 0.5)];
        let id = self.id();
        let _ = write!(self.x, ">\n<Lanes id=\"{id}\" timeUnit=\"beats\">\n");
        for (what, unit, points, add, by) in curves {
            if points.is_empty() || (what == "transpose" && add == 0.0 && b.points.is_empty()) {
                continue;
            }
            let id = self.id();
            let _ = write!(self.x, "<Points unit=\"{unit}\" id=\"{id}\">\n<Target expression=\"{what}\"/>\n");
            for p in bend::straight(&points) {
                let _ = writeln!(self.x, "<RealPoint time=\"{}\" value=\"{}\" interpolation=\"linear\"/>", n(p.t), n((p.semis * by + add) as f64));
            }
            self.x += "</Points>\n";
        }
        self.x += "</Lanes>\n";
    }

    fn automation(&mut self) {
        let d = self.d;
        for l in d.project.automation.lanes.iter().filter(|l| l.enabled) {
            // (versions are written out as the notes they play)
            if l.target.is_video() || matches!(l.target, Target::Version(_)) {
                continue;
            }
            // clips are written out as points
            let points = if l.clips.is_empty() {
                l.points.clone()
            } else {
                let to = l.clips.iter().map(|c| c.end()).chain(l.points.last().map(|p| p.beat)).fold(0.0, f64::max);
                d.project.automation.curve(l).flat(0.0, to)
            };
            if points.is_empty() {
                continue;
            }
            let Some((_, id, scale)) = self.params.iter().find(|p| p.0 == l.target).cloned() else {
                if !l.target.track().is_some_and(|t| self.rendered.contains(&t)) {
                    self.lost.insert("automation of Karvus's own devices".into());
                }
                continue;
            };
            let (track, pid) = (l.target.track().map_or("master".to_string(), |t| format!("t{t}")), self.id());
            let lid = self.id();
            let _ = write!(self.x, "<Lanes track=\"{track}\" id=\"{lid}\">\n<Points unit=\"{}\" id=\"{pid}\">\n<Target parameter=\"{id}\"/>\n", scale.unit());
            let value = |v: f32| match scale {
                Scale::Plain(d) => plain_value(d, scale.value(v)),
                _ => scale.value(v),
            };
            let mut point = |beat: f64, v: f32, hold: bool| {
                let _ = writeln!(self.x, "<RealPoint time=\"{}\" value=\"{}\" interpolation=\"{}\"/>", n(beat), n(value(v)), if hold { "hold" } else { "linear" });
            };
            for (i, p) in points.iter().enumerate() {
                point(p.beat, p.value, p.ease == Ease::Hold);
                let Some(next) = points.get(i + 1) else { continue };
                // (a straight line on a frequency's scale is a curve in hertz)
                let bent = matches!(scale, Scale::Plain(d) if matches!(d.kind, crate::dsp::effects::PK::Log(_)));
                let straight = matches!(p.ease, Ease::Hold | Ease::Linear) || (p.ease == Ease::Auto && p.curve == 0.0);
                if (straight && !bent) || p.ease == Ease::Hold || next.beat - p.beat < 0.05 || p.value == next.value {
                    continue;
                }
                // curves, as short lines
                for k in 1..16 {
                    let b = p.beat + (next.beat - p.beat) * k as f64 / 16.0;
                    point(b, envelope(&points, b).unwrap_or(p.value), false);
                }
            }
            self.x += "</Points>\n</Lanes>\n";
        }
    }

    fn scenes(&mut self) {
        let d = self.d;
        let used = d.project.tracks.iter().filter_map(|t| t.slots.iter().rposition(|s| s.is_some())).max();
        let Some(last) = used else { return };
        self.x += "<Scenes>\n";
        for (i, s) in d.project.session.scenes.iter().enumerate().take(last + 1) {
            let (a, b) = (self.id(), self.id());
            let _ = write!(self.x, "<Scene id=\"{a}\" name=\"{}\">\n<Lanes timeUnit=\"beats\" id=\"{b}\">\n", esc(&s.name));
            for t in &d.project.tracks {
                let Some(Some(c)) = t.slots.get(i) else { continue };
                let (key, id) = (if self.rendered.contains(&t.id) { "n" } else { "t" }, self.id());
                let _ = writeln!(self.x, "<ClipSlot track=\"{key}{}\" hasStop=\"true\" id=\"{id}\">", t.id);
                self.clip(&c.clip, true, !(c.s.follow_a == FollowAction::Stop && c.s.follow_beats == 0.0));
                self.x += "</ClipSlot>\n";
            }
            self.x += "</Lanes>\n</Scene>\n";
        }
        self.x += "</Scenes>\n";
    }
}

/// Does a track sound through a Karvus instrument (or frozen, whatever it plays)?
fn plays_karvus(t: &Track) -> bool {
    t.instruments.iter().any(|s| {
        s.enabled
            && match &s.kind {
                InstKind::Sampler(s) => s.sample.is_some(),
                InstKind::Plugin(p) => p.builtin.is_some(),
            }
    })
}

/// A project being written in the background.
pub struct SaveJob {
    pub path: PathBuf,
    pub progress: Arc<AtomicU64>,
    pub warnings: Vec<String>,
    rx: std::sync::mpsc::Receiver<Result<()>>,
}

impl SaveJob {
    pub fn start(d: &DawState, path: &Path) -> Self {
        d.engine.shared.stop();
        let mut pack = package(d);
        let warnings = std::mem::take(&mut pack.warnings);
        let (tx, rx) = std::sync::mpsc::channel();
        let progress = Arc::new(AtomicU64::new(0));
        let (p, pr) = (path.to_path_buf(), progress.clone());
        std::thread::spawn(move || {
            let _ = tx.send(write(pack, &p, &|x| pr.store((x * 1000.0) as u64, Ordering::Relaxed)));
        });
        Self { path: path.to_path_buf(), progress, warnings, rx }
    }
    pub fn poll(&self) -> Option<Result<()>> {
        match self.rx.try_recv() {
            Ok(r) => Some(r),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(_) => Some(Err(anyhow!("the export stopped"))),
        }
    }
}
