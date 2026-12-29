//! Faders and automation. A lane that is on decides a target's value, so a fader under one has
//! to show that value, and moving it by hand has to win: the lane is turned off (nothing of it
//! is lost) until it is turned on again.

use super::DawState;
use super::automation::{Target, norm_to_pan, norm_to_vol};

impl DawState {
    /// The value (0..1) a lane gives a target at the playhead; None while its own value counts.
    pub fn automated(&self, t: Target) -> Option<f32> {
        let a = &self.project.automation;
        a.lanes.iter().find(|l| l.enabled && l.target == t).and_then(|l| a.curve(l).at(self.position_beats()))
    }
    /// The same as a gain and as a pan.
    pub fn automated_vol(&self, t: Target) -> Option<f32> {
        self.automated(t).map(norm_to_vol)
    }
    pub fn automated_pan(&self, t: Target) -> Option<f32> {
        self.automated(t).map(norm_to_pan)
    }

    /// Whether any of these has a lane, and one that is on.
    pub fn lanes_on(&self, of: &[Target]) -> Option<bool> {
        let mut l = self.project.automation.lanes.iter().filter(|l| of.contains(&l.target)).peekable();
        l.peek()?;
        Some(l.any(|l| l.enabled))
    }

    pub fn set_lanes_on(&mut self, of: &[Target], on: bool) {
        self.project.automation.lanes.iter_mut().filter(|l| of.contains(&l.target)).for_each(|l| l.enabled = on);
        self.snap_dirty = true;
    }

    /// A target was set by hand: from now on that counts, not its lane. True if one was on.
    pub fn take_over(&mut self, t: Target) -> bool {
        self.snap_dirty = true;
        if self.lanes_on(&[t]) != Some(true) {
            return false;
        }
        self.set_lanes_on(&[t], false);
        let name = crate::ui::daw::automation::target_label(&self.project, t);
        self.status = Some(format!("{name}: automation turned off, as you moved it by hand. Turn it on again with A in the mixer, or On in its lane"));
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::daw::automation::AutoSnap;
    use crate::daw::project::TrackKind;

    /// A fader with a lane shows what the lane does, and moving it is heard.
    #[test]
    fn a_fader_wins_over_its_lane() {
        let mut d = DawState::new();
        let id = d.project.add_track(TrackKind::Audio, "A");
        let t = Target::TrackVolume(id);
        let heard = |d: &DawState| {
            let s = AutoSnap::build(&d.project.automation, Default::default(), |t| d.project.target_base(t), |_| true);
            norm_to_vol(s.index(t).map_or(d.project.target_base(t).unwrap(), |i| s.value_with(i, 0.0, &[])))
        };
        assert_eq!((d.lanes_on(&[t]), d.automated(t)), (None, None));
        assert!(!d.take_over(t));
        d.project.track_mut(id).unwrap().volume = 0.6;
        crate::ui::daw::automation::add_lane(&mut d, t);
        d.project.track_mut(id).unwrap().volume = 0.2;
        assert!((heard(&d) - 0.6).abs() < 1e-5, "the lane decides");
        assert!((d.automated_vol(t).unwrap() - 0.6).abs() < 1e-5, "and the fader shows it");
        assert!(d.take_over(t));
        assert!((heard(&d) - 0.2).abs() < 1e-5, "moved by hand");
        assert_eq!((d.lanes_on(&[t]), d.automated(t), d.project.automation.lanes[0].points.len()), (Some(false), None, 1));
        d.set_lanes_on(&[t], true);
        assert!((heard(&d) - 0.6).abs() < 1e-5, "back to the lane");
        // a MIDI controller picks the value up where the lane has it, then wins as well
        d.learning = Some(t);
        d.midi_cc(0, 7, 0.9);
        d.midi_cc(0, 7, 0.2);
        assert_eq!(d.lanes_on(&[t]), Some(false));
        assert!((heard(&d) - 0.3).abs() < 1e-5);
    }
}
