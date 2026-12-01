//! Solo selection and per-track stereo mix projection.

use crate::{Frame, Invalid};

/// Bounded solo projection for one immutable canonical track inventory. Group
/// ancestors remain audible, and a soloed group includes its descendants.
/// Shared-source receiver ancestors are admitted without enabling receiver-local
/// content. No authored mute or solo flags are changed.
pub(crate) struct TrackSoloSelection {
    pub(crate) any: bool,
    pub(crate) selected: [bool; hex_project::MAX_TRACKS],
}
impl TrackSoloSelection {
    pub(crate) fn prepare(project: &hex_project::Project) -> Self {
        let tracks = project.tracks();
        let any = tracks.iter().any(|track| track.soloed());
        let mut selected = [false; hex_project::MAX_TRACKS];
        if !any {
            return Self { any, selected };
        }
        // Canonical tracks are bounded and their parent IDs have already been
        // validated. Resolve indices once before walking at most the inventory.
        let mut parents = [None; hex_project::MAX_TRACKS];
        for (index, track) in tracks.iter().enumerate() {
            parents[index] = track
                .parent_group()
                .and_then(|id| tracks.iter().position(|candidate| candidate.id() == id));
        }
        for (index, track) in tracks.iter().enumerate() {
            let mut cursor = Some(index);
            for _ in 0..tracks.len() {
                let Some(current) = cursor else {
                    break;
                };
                if tracks[current].soloed() {
                    selected[index] = true;
                }
                if track.soloed() {
                    selected[current] = true;
                }
                cursor = parents[current];
            }
        }
        // Source contributors are ordinary tracks. Their own selected flags
        // remain unchanged when admitting the receiver's group path.
        for (index, track) in tracks.iter().enumerate() {
            if !selected[index] {
                continue;
            }
            let Some(source) = track.source_id() else {
                continue;
            };
            let Some(receiver) = project
                .native_source(source)
                .and_then(|source| source.receiver())
            else {
                continue;
            };
            let Some(receiver_index) = tracks
                .iter()
                .position(|candidate| candidate.id() == receiver)
            else {
                continue;
            };
            let mut cursor = parents[receiver_index];
            for _ in 0..tracks.len() {
                let Some(current) = cursor else {
                    break;
                };
                selected[current] = true;
                cursor = parents[current];
            }
        }
        Self { any, selected }
    }
    pub(crate) fn selected(&self, index: usize) -> Result<bool, Invalid> {
        self.selected
            .get(index)
            .copied()
            .ok_or(Invalid("solo projection track is missing"))
    }
    pub(crate) fn muted(&self, index: usize, track: &hex_project::Track) -> Result<bool, Invalid> {
        let selected = self.selected(index)?;
        Ok(!track.soloed() && (track.muted() || (self.any && !selected)))
    }
    pub(crate) fn source_selected(
        &self,
        project: &hex_project::Project,
        source: hex_project::SourceId,
    ) -> Result<bool, Invalid> {
        for (index, contributor) in project.tracks().iter().enumerate() {
            if contributor.source_id() == Some(source) && self.selected(index)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

/// Validated per-track stereo coefficients shared by independent source paths.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreparedTrackMix {
    pub(crate) channel_gain: Frame,
    pub(crate) effects: Option<hex_lattice::StereoMatrix>,
    pub(crate) muted: bool,
}
impl PreparedTrackMix {
    pub(crate) const fn identity() -> Self {
        Self {
            channel_gain: [1.0, 1.0],
            effects: None,
            muted: false,
        }
    }
    pub fn new(gain: f32, balance: f32, muted: bool) -> Result<Self, Invalid> {
        Self::with_effects(gain, balance, muted, None)
    }

    pub(crate) fn with_effects(
        gain: f32,
        balance: f32,
        muted: bool,
        effects: Option<hex_lattice::StereoMatrix>,
    ) -> Result<Self, Invalid> {
        if !gain.is_finite() || gain < 0.0 {
            return Err(Invalid("gain must be finite and nonnegative"));
        }
        if !balance.is_finite() || !(-1.0..=1.0).contains(&balance) {
            return Err(Invalid("balance must be finite and within -1..1"));
        }
        Ok(Self {
            channel_gain: [
                gain * (1.0 - balance.max(0.0)),
                gain * (1.0 + balance.min(0.0)),
            ],
            effects: effects.filter(|matrix| matrix.coefficients() != [[1.0, 0.0], [0.0, 1.0]]),
            muted,
        })
    }

    pub fn channel_gain(self) -> Frame {
        self.channel_gain
    }

    pub(crate) fn with_channel_gain(mut self, gain: Frame) -> Self {
        self.channel_gain = gain;
        self
    }

    pub fn muted(self) -> bool {
        self.muted
    }

    /// Add one source frame with the prepared per-channel coefficients.
    #[inline]
    pub fn add_frame(self, destination: &mut Frame, source: Frame) {
        let processed = self.apply_frame(source);
        destination[0] += processed[0];
        destination[1] += processed[1];
    }

    #[inline]
    pub(crate) fn direct_channel_gains(self) -> Option<[f32; 2]> {
        (!self.muted && self.effects.is_none()).then_some(self.channel_gain)
    }

    /// Return this track's post-fader contribution for routing to sends.
    #[inline]
    pub(crate) fn apply_frame(self, source: Frame) -> Frame {
        if self.muted {
            return [0.0; 2];
        }
        let source = self.effects.map_or(source, |matrix| matrix.apply(source));
        [
            source[0] * self.channel_gain[0],
            source[1] * self.channel_gain[1],
        ]
    }

    pub(crate) fn apply_block(self, frames: &mut [Frame]) {
        if self.muted {
            frames.fill([0.0; 2]);
            return;
        }
        if let Some(matrix) = self.effects {
            matrix.apply_block(frames);
        }
        let [gl, gr] = self.channel_gain;
        if gl != 1.0 || gr != 1.0 {
            for frame in frames.iter_mut() {
                frame[0] *= gl;
                frame[1] *= gr;
            }
        }
    }

    pub(crate) fn with_absolute_gain(mut self, gain: f32) -> Self {
        self.channel_gain[0] *= gain;
        self.channel_gain[1] *= gain;
        self
    }

    pub(crate) fn add_captured(
        self,
        destination: &mut Frame,
        source: Frame,
        capture: Option<&mut Frame>,
    ) {
        let source = self.apply_frame(source);
        destination[0] += source[0];
        destination[1] += source[1];
        if let Some(capture) = capture {
            capture[0] += source[0];
            capture[1] += source[1];
        }
    }

    pub(crate) fn without_effects(self) -> Self {
        Self {
            effects: None,
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Audio, Clip, Track};

    #[test]
    fn prepared_track_mix_validates_gain_pan_and_mute() {
        assert!(PreparedTrackMix::new(f32::NAN, 0.0, false).is_err());
        assert!(PreparedTrackMix::new(1.0, 2.0, false).is_err());
        let muted = PreparedTrackMix::new(1.0, 0.0, true).unwrap();
        let mut frame = [0.0, 0.0];
        muted.add_frame(&mut frame, [1.0, -1.0]);
        assert_eq!(frame, [0.0, 0.0]);

        let audio = Audio::new(48_000, vec![[0.5, -0.5]]).unwrap();
        let clip = Clip::new(audio, 0, 1, false).unwrap();
        let track = Track::new(vec![clip], 0.5, false).unwrap();
        assert_eq!(track.clips.len(), 1);
        assert_eq!(track.mix.channel_gain(), [0.5, 0.5]);
    }

    #[test]
    fn prepared_track_mix_balance_block_and_solo_selection_behave_deterministically() {
        let hard_left = PreparedTrackMix::new(0.8, -1.0, false).unwrap();
        let mut block = [[1.0, 1.0], [0.5, -0.5]];
        hard_left.apply_block(&mut block);
        assert_eq!(block[0][0], 0.8);
        assert_eq!(block[0][1], 0.0);
        assert_eq!(block[1][0], 0.4);
        assert_eq!(block[1][1], 0.0);

        let project = hex_project::Project::new(48_000).unwrap();
        let solo = TrackSoloSelection::prepare(&project);
        assert!(!solo.any);
        assert!(solo.selected(hex_project::MAX_TRACKS).is_err());
    }
}
