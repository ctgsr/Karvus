//! What most effects share: they work sample by sample, and their Mix, Output, the delay of the
//! dry sound and the wait for notes are done here.

use super::{Cx, Dsp};
use crate::dsp::effects::ParamDesc;
use crate::dsp::rt::{db_to_gain, DelayLine, Rest, Smoother};
use crate::plugins::MidiEvent;

pub(super) trait Fx: Default + Send + 'static {
    /// Longest tail that can hide while nothing is heard, in seconds: after that much silence
    /// the effect rests. 0: it always runs (noises of its own).
    const REST: f32 = 0.0;
    /// Room made, for a new sample rate (`self` is new).
    fn reset(&mut self, sr: f32);
    /// The parameters, before each block.
    fn prep(&mut self, cx: &Cx);
    fn note(&mut self, _e: &MidiEvent) {}
    /// Sample `i` of the block.
    fn next(&mut self, x: [f32; 2], i: usize, cx: &Cx) -> [f32; 2];
    /// What Mix mixes in: the sound as it came, with the phase of the crossovers if there are any
    /// (else the two would cancel each other around them).
    fn dry(&mut self, x: [f32; 2]) -> [f32; 2] {
        x
    }
    /// After each block: meters.
    fn end(&mut self, _cx: &Cx) {}
    fn latency(&self, _p: &[f32]) -> usize {
        0
    }
    /// See `Dsp::take`.
    fn take(&mut self, _mail: &mut Option<Box<dyn std::any::Any + Send>>) {}
    /// The longest delay `latency` can tell.
    fn most_latency(&self) -> usize {
        0
    }
}

pub(super) struct Each<T> {
    fx: T,
    sr: f32,
    /// Where "Mix" and "Output" are.
    mix: Option<usize>,
    out: Option<usize>,
    wet: Smoother,
    gain: Smoother,
    dry: [DelayLine; 2],
    rest: Rest,
}

impl<T: Fx> Each<T> {
    pub fn boxed(params: &'static [ParamDesc]) -> Box<dyn Dsp> {
        let at = |n: &str| params.iter().position(|p| p.name == n);
        Box::new(Self { fx: T::default(), sr: 48_000.0, mix: at("Mix"), out: at("Output"), wet: Default::default(), gain: Default::default(), dry: Default::default(), rest: Rest::default() })
    }
}

impl<T: Fx> Dsp for Each<T> {
    fn reset(&mut self, sr: f32) {
        self.fx = T::default();
        self.fx.reset(sr);
        self.sr = sr;
        self.wet.reset(sr, 8.0);
        self.gain.reset(sr, 8.0);
        let most = self.fx.most_latency();
        self.dry.iter_mut().for_each(|d| d.resize(most + 4));
        self.rest = Rest::default();
    }

    fn latency(&self, p: &[f32]) -> usize {
        self.fx.latency(p)
    }

    fn take(&mut self, mail: &mut Option<Box<dyn std::any::Any + Send>>) {
        self.fx.take(mail);
    }

    fn process(&mut self, cx: &Cx, input: [&[f32]; 2], output: [&mut [f32]; 2], events: &[MidiEvent]) {
        let [ol, or] = output;
        if T::REST > 0.0 && events.is_empty() && self.rest.now(input, (T::REST * self.sr) as usize) {
            ol.fill(0.0);
            or.fill(0.0);
            return;
        }
        let wet = self.mix.map_or(1.0, |i| cx.p[i] / 100.0);
        let gain = self.out.map_or(1.0, |i| db_to_gain(cx.p[i]));
        self.fx.prep(cx);
        let late = self.fx.latency(cx.p) as f32;
        let mut ev = events.iter().peekable();
        for i in 0..ol.len() {
            while let Some(e) = ev.next_if(|e| e.offset as usize <= i) {
                self.fx.note(e);
            }
            let x = [input[0][i], input[1][i]];
            let y = self.fx.next(x, i, cx);
            let (w, g) = (self.wet.next(wet), self.gain.next(gain));
            let x = self.fx.dry(x);
            let dry = if late > 0.0 {
                [0, 1].map(|c| {
                    self.dry[c].write(x[c]);
                    self.dry[c].read(late + 1.0)
                })
            } else {
                x
            };
            let o = [0, 1].map(|c| {
                let v = dry[c] + (y[c] * g - dry[c]) * w;
                if v.is_finite() { v } else { 0.0 }
            });
            (ol[i], or[i]) = (o[0], o[1]);
        }
        self.fx.end(cx);
        self.rest.heard([ol, or]);
    }
}

/// `effect!(NAME: Type, params, "id", "Name", "Category", meters, "help")`: the `Desc` of an `Fx`.
macro_rules! effect {
    ($name:ident: $ty:ident, $p:expr, $id:literal, $title:literal, $cat:literal, $meters:literal, $help:literal) => {
        pub static $name: super::Desc = super::Desc { id: $id, name: $title, category: $cat, instrument: false, help: $help, params: $p, meters: $meters, scope: 0, new: || super::each::Each::<$ty>::boxed($p) };
    };
}
pub(super) use effect;
