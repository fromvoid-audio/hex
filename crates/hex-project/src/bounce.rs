//! Arrangement bounce intent and atomic adoption. Render post-device/pre-mixer;
//! mixer automation, sends, Returns and Main stay live. One Arrangement output
//! per source track spans selected clips (including gaps and release tails).
//! A merged range instead prints selected track mixers to one unity-gain root
//! track. Selected groups contribute their subtrees once, without Main or Returns.
//! Whole-track bakes additionally print each Console source independently. Explicit ranges
//! have priority in the UI and adopt exactly their half-open frame interval.
//! In-place baking is restricted to complete tracks; clip and range targets
//! only render to new tracks. Audio grouping retains its separate pre-device
//! contract. Whole-track intent covers all active Arrangement clips and every
//! Console cell on an ordinary track (grouped or ungrouped), independent of
//! selection; deactivated Arrangement clips are excluded from rendered audio
//! and removed along with printed devices (including when a track only has
//! deactivated clips). Group ranges print the selected subtree at its
//! post-device tap and adopt one ordinary sibling. Whole groups use the same
//! tap over the Arrangement extent, then collapse the group row in place into
//! a single ordinary track containing the bounced clip, removing all
//! descendants (and their Console cells) while keeping the group's mixer,
//! automation, sends, parent group and identity live.
//! Clip and whole-track bakes retain the bounded release-tail policy. New-track
//! clip bounces keep the selected span as the clip view; the tail stays in the
//! rendered file beyond the view end.
use crate::{ClipId, Command, Created, Invalid, Project, SessionCellContent, TimeRange, TrackId};
use std::path::PathBuf;

/// Maximum frames for a single arrangement bounce output (float32 stereo RIFF
/// WAV stays below 4 GiB with headroom for release tails and latency drain:
/// >3 hours at 48 kHz, >3.3 hours at 44.1 kHz).
pub const MAX_ARRANGEMENT_BOUNCE_FRAMES: u64 = 536_000_000;
mod commit;
mod console;
mod plan;
#[cfg(test)]
mod tests;

pub(crate) use commit::commit;
pub use plan::MergeIntoPlan;
/// Source material dragged into an existing ordinary target track for a
/// merge-into bounce.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BounceMergeSource {
    /// Selected Arrangement clips dragged with `anchor` dropped at `position`.
    Clips {
        clips: Vec<ClipId>,
        anchor: ClipId,
        position: crate::ClipGroupPosition,
    },
    /// Selected Arrangement time range dragged so its start lands at `start`.
    Range {
        range: TimeRange,
        expand_groups: bool,
        start: u64,
    },
}
/// Captured Arrangement clipboard material rendered into one stereo bounced
/// audio clip and pasted onto an existing ordinary target track (`Shift+V`).
#[derive(Clone, Debug)]
pub enum BouncePasteSource {
    Clips(std::sync::Arc<crate::ClipClipboard>),
    Range(std::sync::Arc<crate::RangeClipboard>),
}
impl BouncePasteSource {
    pub fn source_tracks(&self) -> &[TrackId] {
        match self {
            Self::Clips(clipboard) => clipboard.source_tracks(),
            Self::Range(clipboard) => clipboard.source_tracks(),
        }
    }
    pub fn bounce_span(&self, project: &Project, start: u64) -> Result<u64, Invalid> {
        match self {
            Self::Clips(clipboard) => clipboard.bounce_span(project, start),
            Self::Range(clipboard) => clipboard.bounce_span(project, start),
        }
    }
    pub fn materialize_for_bounce(
        &self,
        isolated: &mut Project,
        start: u64,
    ) -> Result<(), Invalid> {
        match self {
            Self::Clips(clipboard) => clipboard.materialize_for_bounce(isolated, start),
            Self::Range(clipboard) => clipboard.materialize_for_bounce(isolated, start),
        }
    }
}
/// Stable output identity; Console cycles refer to the rendered file's frames,
/// not to the original source clock. Outputs are adopted in captured plan order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BounceSource {
    Arrangement,
    Console {
        clip: ClipId,
        loop_range: Option<crate::SessionAudioLoop>,
    },
}
#[derive(Clone, Debug)]
pub enum BounceTarget {
    /// Finite playback media before track effects. Source placements stay intact.
    ConsoleScene {
        section: crate::SectionId,
        before: Option<crate::SceneId>,
        range: TimeRange,
    },
    Clips(Vec<ClipId>),
    /// Complete Arrangement/Console track bake. Requires in-place adoption; never
    /// derives its extent from a current clip or time selection. Groups print
    /// their Arrangement submix and collapse in place into a single ordinary
    /// track, removing all descendants and their Console cells.
    Track(TrackId),
    /// Complete Arrangement/Console track bake across multiple selected tracks
    /// in one atomic history step. Requires in-place adoption; descendants
    /// already covered by a selected ancestor group are collapsed into that
    /// group, empty tracks and silent groups are skipped, and ordinary tracks
    /// with only deactivated Arrangement clips are cleared without rendering.
    Tracks(Vec<TrackId>),
    /// Two or more complete tracks mixed into one, which takes the place of
    /// the last of them. It is a whole-group bounce of a group made for the
    /// occasion, so mixers, automation, tails and Undo follow [`Self::Track`].
    /// Requires in-place adoption.
    MergedTracks(Vec<TrackId>),
    Range(TimeRange),
    /// One mixed output for the exact selected Arrangement interval.
    /// When `expand_groups` is true, selected group rows expand to their full
    /// canonical subtrees; when false, only the listed tracks are mixed and
    /// muted so filtered views can retain a group bus without pulling in hidden
    /// children.
    MergedRange {
        range: TimeRange,
        expand_groups: bool,
    },
    /// Finite pre-device audio grouping, not a track/device bake. The range
    /// variant retains exterior fragments; the clip variant requires two clips.
    AudioGroup {
        clips: Vec<ClipId>,
        range: Option<TimeRange>,
    },
    /// Consolidate in place before track devices. Continuous audio loops reuse
    /// their source. Identical frame-based copies with repeating processing
    /// need only one rendered cycle. Other selections render the complete
    /// span per track, including gaps and muted sources as silence.
    Consolidate {
        clips: Vec<ClipId>,
        range: Option<TimeRange>,
    },
    /// Merge dragged Arrangement clips or a dragged time range into an existing
    /// ordinary target track: renders dragged sources post-device (shifted to
    /// their drop position) mixed with the target track's own post-device
    /// Arrangement material, bakes the target track in place (removing its
    /// devices, instrument, MIDI processor, and freeze, and baking any Console
    /// cells). Cross-track merges bake each mixer before summing and reset
    /// the printed target stages. Same-track copies share the live mixer.
    /// Sends and parent routing remain live. External sources are deactivated
    /// and unshifted target material is counted once in one history step.
    MergeInto {
        source: BounceMergeSource,
        target: TrackId,
    },
    /// Render captured Arrangement clipboard material through its source
    /// track(s) (merging multi-track sources into one stereo WAV) and paste
    /// the bounced audio clip onto an existing ordinary target track at
    /// `start`, overwriting `[start, start + span)` while keeping the target
    /// track's devices, mixer, automation, and exterior clips intact.
    PasteClipboard {
        source: BouncePasteSource,
        track: TrackId,
        start: u64,
    },
}
impl BounceTarget {
    pub fn is_audio_group(&self) -> bool {
        matches!(self, Self::AudioGroup { .. })
    }
    pub fn is_consolidate(&self) -> bool {
        matches!(self, Self::Consolidate { .. })
    }
    /// True for pre-effect clip and scene renders.
    pub fn is_clip_render(&self) -> bool {
        self.is_audio_group() || self.is_consolidate() || matches!(self, Self::ConsoleScene { .. })
    }
    /// True for merge-into-existing-track bounces.
    pub fn is_merge_into(&self) -> bool {
        matches!(self, Self::MergeInto { .. })
    }
    /// True for clipboard paste-bounce onto an existing track (`Shift+V`).
    pub fn is_paste_clipboard(&self) -> bool {
        matches!(self, Self::PasteClipboard { .. })
    }
    /// Clip, whole-track, merge-into, and clip-clipboard paste bakes include
    /// releases; explicit ranges and grouping do not.
    pub fn includes_tails(&self) -> bool {
        matches!(
            self,
            Self::Clips(_)
                | Self::Track(_)
                | Self::Tracks(_)
                | Self::MergedTracks(_)
                | Self::MergeInto { .. }
                | Self::PasteClipboard {
                    source: BouncePasteSource::Clips(_),
                    ..
                }
        )
    }
    /// True for single- or multi-track whole-track in-place bakes.
    pub fn is_whole_track(&self) -> bool {
        matches!(
            self,
            Self::Track(_) | Self::Tracks(_) | Self::MergedTracks(_)
        )
    }
    /// Only a device bake replaces live voices and needs the stopped fence.
    pub fn bakes_devices(&self, in_place: bool) -> bool {
        in_place && !self.is_clip_render()
    }
}
/// Where a new (not in-place) bounce lands and what happens to its sources.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BounceAdoption {
    /// One new track below each source track; sources stay unchanged.
    NewTracks,
    /// As `NewTracks`, then deactivate the bounced sources (contextual `c`/`0`).
    NewTracksMutingSources,
    /// Held-`b` clip drop: outputs keep their offsets from the dragged anchor and
    /// overwrite their destination span; sources stay unchanged. Clips only.
    Drop(BounceDrop),
}
/// Captured drop of a dragged anchor clip, in the drag's own clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BounceDrop {
    pub anchor: ClipId,
    pub track: TrackId,
    pub position: crate::ClipGroupPosition,
}
#[derive(Clone, Debug)]
pub struct BounceTrack {
    pub source: BounceSource,
    pub track: TrackId,
    pub start: u64,
    pub end: u64,
    pub clips: Vec<ClipId>,
}
#[derive(Clone, Debug)]
pub struct BounceFile {
    pub source: BounceSource,
    pub track: TrackId,
    pub start: u64,
    pub frames: u64,
    pub path: PathBuf,
}

fn group_range_owner(project: &Project, range: &TimeRange) -> Option<TrackId> {
    range
        .tracks()
        .iter()
        .copied()
        .find(|&id| project.track(id).is_some_and(crate::Track::is_group))
}

fn midi_frames(project: &Project, clip: &crate::MidiClip) -> Result<(u64, u64), Invalid> {
    let end = clip
        .start()
        .raw()
        .checked_add(clip.length().raw())
        .ok_or(Invalid("midi bounce interval overflows"))?;
    Ok((
        project.tempo_map().beat_to_frame(clip.start())?,
        project
            .tempo_map()
            .beat_to_frame(crate::BeatTime::from_raw(end))?,
    ))
}
