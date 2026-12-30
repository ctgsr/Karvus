//! What the Improve tab works on: the sound in the editor measured and rendered in the background
//! whenever it or a setting changes. The editor's sample is only changed by Apply.

use super::measure::{measure, shape_of, Report, Shape};
use super::search::Search;
use super::*;
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

pub type Range = Option<(usize, usize)>;

pub struct Reference {
    pub name: String,
    pub shape: Shape,
}

/// The sound being improved.
pub struct Input {
    /// The editor's sound and the part of it this is.
    pub key: (u64, Range),
    pub buf: Arc<AudioBuf>,
    pub report: Arc<Report>,
}

/// A finished render.
pub struct Output {
    /// The settings it was made with.
    key: u64,
    pub buf: Arc<AudioBuf>,
    pub shape: Shape,
    /// The part of the input it shows.
    pub cut: (usize, usize),
}

enum Work {
    Measure((u64, Range), Receiver<Result<Input, String>>),
    Render(Receiver<Output>),
}

pub struct Studio {
    pub settings: Settings,
    pub reference: Option<Reference>,
    pub picking: Option<crate::ui::dialog::Pending<Option<PathBuf>>>,
    pub loading: Option<Receiver<Result<Reference, String>>>,
    pub input: Option<Input>,
    pub output: Option<Output>,
    work: Option<Work>,
    pub search: Option<Search>,
    /// What there is to say: why nothing happens, or what a search found.
    pub note: Option<String>,
    failed: Option<(u64, Range)>,
    /// Play each new result.
    pub hear: bool,
    /// Play the next result.
    pub play_next: bool,
    /// The editor's sound is a result of this already: wait to be asked.
    pub applied: Option<u64>,
    /// Steps whose finer controls show.
    pub open: [bool; 9],
    pub preset_name: String,
}

impl Default for Studio {
    fn default() -> Self {
        Self { settings: Default::default(), reference: None, picking: None, loading: None, input: None, output: None, work: None, search: None, note: None, failed: None, hear: true, play_next: false, applied: None, open: [false; 9], preset_name: String::new() }
    }
}

impl Studio {
    pub fn plan(&self) -> Option<Plan> {
        self.input.as_ref().map(|i| plan(&i.report, &self.settings, self.reference.as_ref().map(|r| &r.shape)))
    }

    pub fn busy(&self) -> bool {
        self.work.is_some() || self.loading.is_some()
    }

    /// The result is that of the settings and the sound as they are.
    pub fn is_current(&self) -> bool {
        self.output.as_ref().is_some_and(|o| Some(o.key) == self.want())
    }

    fn want(&self) -> Option<u64> {
        use std::hash::{Hash, Hasher};
        let i = self.input.as_ref()?;
        let p = self.plan()?;
        let mut h = std::collections::hash_map::DefaultHasher::new();
        (i.key, p.kind).hash(&mut h);
        p.values.iter().for_each(|v| v.to_bits().hash(&mut h));
        if let Some(r) = &self.reference {
            r.shape.curve.iter().chain(r.shape.env.iter().flatten()).for_each(|v| v.to_bits().hash(&mut h));
        }
        Some(h.finish())
    }

    /// Call every frame the tab shows. `generation` names the state of `buf`; while `held` (a drag
    /// is on) nothing new is measured. True when a new result has come.
    pub fn tick(&mut self, buf: &Arc<AudioBuf>, generation: u64, range: Range, held: bool) -> bool {
        let mut new = false;
        match &self.work {
            Some(Work::Measure(key, rx)) => match rx.try_recv() {
                Ok(Ok(i)) => {
                    (self.note, self.input, self.output) = (None, Some(i), None);
                    self.work = None;
                }
                Ok(Err(e)) => {
                    (self.note, self.failed) = (Some(e), Some(*key));
                    self.work = None;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    (self.note, self.failed) = (Some("This sound could not be measured.".into()), Some(*key));
                    self.work = None;
                }
                _ => {}
            },
            Some(Work::Render(rx)) => match rx.try_recv() {
                Ok(o) => {
                    self.output = Some(o);
                    self.work = None;
                    new = true;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.note = Some("The render failed.".into());
                    self.failed = Some((generation, range));
                    self.work = None;
                }
                _ => {}
            },
            None => {}
        }
        if let Some(r) = self.loading.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.loading = None;
            match r {
                Ok(r) => (self.reference, self.note, self.play_next) = (Some(r), None, true),
                Err(e) => self.note = Some(e),
            }
        }
        if let Some(f) = self.search.as_ref().and_then(|s| s.poll()) {
            self.search = None;
            if let Some(f) = f {
                f.values.iter().for_each(|(i, v)| self.settings.set(*i, *v));
                self.note = Some(format!("Closer to the target: {:.1} away before, {:.1} now. The controls below show what changed.", f.before, f.after));
                self.play_next = true;
            }
        }
        let key = (generation, range);
        if self.applied == Some(generation) {
            // (a search on the sound before Apply is of no use)
            self.search = None;
            return false;
        }
        if self.input.as_ref().is_some_and(|i| i.key != key) && !held {
            (self.input, self.output, self.search) = (None, None, None);
            // where to cut belongs to the sound it was set for
            for i in OF_THE_SOUND {
                self.settings.own.remove(PARAMS[i].0);
            }
        }
        if self.work.is_some() || self.failed == Some(key) || buf.is_empty() {
            return new;
        }
        if self.input.is_none() {
            if held {
                return new;
            }
            let (tx, rx) = channel();
            let buf = buf.clone();
            std::thread::spawn(move || {
                let (s, e) = range.unwrap_or((0, buf.len()));
                let part = if (s, e) == (0, buf.len()) { buf } else { Arc::new(AudioBuf { channels: buf.channels.iter().map(|c| c[s.min(c.len())..e.min(c.len()).max(s.min(c.len()))].to_vec()).collect(), sample_rate: buf.sample_rate }) };
                let r = check(&part).and_then(|_| measure(&part).ok_or_else(|| "There is nothing to hear in this sound.".into()));
                let _ = tx.send(r.map(|r| Input { key, buf: part, report: Arc::new(r) }));
            });
            self.work = Some(Work::Measure(key, rx));
        } else if let (Some(want), Some(p), Some(i)) = (self.want(), self.plan(), &self.input) {
            if self.output.as_ref().is_none_or(|o| o.key != want) && self.search.is_none() {
                let (tx, rx) = channel();
                let (buf, r, to) = (i.buf.clone(), i.report.clone(), self.reference.as_ref().map(|r| r.shape.clone()));
                std::thread::spawn(move || {
                    let out = render(&buf, &r, &p, to.as_ref());
                    let on = onset(&r, &p).min(out.len().saturating_sub(64));
                    let shape = shape_of(&out.mono()[on..], out.sample_rate);
                    let _ = tx.send(Output { key: want, buf: Arc::new(out), shape, cut: cut(&p, buf.len(), buf.sample_rate) });
                });
                self.work = Some(Work::Render(rx));
            }
        }
        new
    }

    /// Measure and render again (after Apply, or a failure).
    pub fn again(&mut self) {
        (self.applied, self.failed, self.input, self.output, self.note) = (None, None, None, None, None);
        for i in OF_THE_SOUND {
            self.settings.own.remove(PARAMS[i].0);
        }
        self.play_next = true;
    }

    pub fn load_reference(&mut self, path: PathBuf) {
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            let name = path.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            let r = crate::audio::load_file(&path).map_err(|e| format!("Couldn't open {name}: {e:#}")).and_then(|(b, _)| super::reference(&b).ok_or_else(|| format!("{name} is silent or too long for a reference.")));
            let _ = tx.send(r.map(|shape| Reference { name, shape }));
        });
        self.loading = Some(rx);
    }

    /// There is something to search toward: a voice or an effect has no usual shape.
    pub fn can_search(&self) -> bool {
        self.reference.is_some() || self.plan().is_some_and(|p| p.kind.is_drum())
    }

    pub fn start_search(&mut self) {
        if let (Some(i), Some(p)) = (&self.input, self.plan()) {
            self.search = Some(Search::start(i.buf.clone(), i.report.clone(), p, self.reference.as_ref().map(|r| r.shape.clone())));
        }
    }
}

/// Where in its video the improved part `range` of a sound is, once cut to `cut`.
pub fn picture(map: &crate::video::timemap::TimeMap, range: (usize, usize), cut: (usize, usize)) -> crate::video::timemap::TimeMap {
    map.slice(range.0, range.1).slice(cut.0, cut.1)
}
