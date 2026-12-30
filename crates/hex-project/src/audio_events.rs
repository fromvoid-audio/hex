//! Non-destructive intervals within an ordinary processing root or a frame-fixed
//! container of independently retained complete roots.
//! IDs are local to this sequence; callers scope references to clip/revision.
use crate::{AudioClipEdit, AudioEventFade, Clip, ClipId, Invalid, Project, WarpSettings};
use std::sync::Arc;

mod apply;
mod edit;
mod processing;
mod transform;

pub use transform::AudioEventTransform;
pub(crate) use transform::prepare as prepare_transform;
#[cfg(test)]
mod tests;

pub(crate) use apply::apply;
pub(crate) use processing::{prepare_reverse, promote_sources};
/// Ordinary event editor capacity. A full, ordered consolidation can
/// retain multiple batches of independently faded sections.
pub const MAX_AUDIO_EVENTS: usize = 1_024;
/// Bound allocations for explicit section metadata independently of live
/// clips. A retained clip, tempo and event use at least 512 bytes in the
/// 512 MiB project manifest. Virtual repeat cycles consume no rows.
pub const MAX_AUDIO_SECTIONS: usize = 1_048_576;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioEvent {
    /// Inactive events retain their source and geometry but contribute silence.
    pub active: bool,
    /// Independent saved amplitude after the source read/event fade and before
    /// the container fade/outer clip gain. Unity preserves the original samples.
    pub gain: crate::ClipGain,
    /// Zero reads the original root. A marker fork stays in its live beat
    /// clock. A grouped source reads its independently retained finite frames.
    pub source: u64,
    pub id: u64,
    /// Half-open positions in the retained root's clock.
    pub start: u64,
    pub end: u64,
    /// Original root coordinate played at `start`; for a retained source this
    /// is its finite prepared output frame, never a mutable/media-file offset.
    pub source_start: u64,
    /// Independent source-window envelope; absent is exact unity.
    pub fade: Option<AudioEventFade>,
}
impl AudioEvent {
    pub fn length(self) -> u64 {
        self.end.saturating_sub(self.start)
    }
}

/// Immutable full processing/source custody for one grouped event source.
/// The captured tempo preserves the original warp/fade projection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RetainedAudioRoot {
    pub id: u64,
    pub clip: Clip,
    pub tempo: Arc<crate::TempoMap>,
}

/// A marker fork of the same live musical source, sharing its media, mode,
/// source origin and tempo projection with the original processing root.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioEventWarpSource {
    pub id: u64,
    pub markers: Arc<[crate::WarpMarker]>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioEvents {
    pub sources: Vec<RetainedAudioRoot>,
    pub warp_sources: Vec<AudioEventWarpSource>,
    pub next_id: u64,
    pub events: Vec<AudioEvent>,
}

// Writers typically assign contiguous IDs. Check the hint before using
// it so restored or pruned inventories can keep arbitrary source IDs.
fn source_by_id<T>(sources: &[T], id: u64, key: impl Fn(&T) -> u64) -> Option<&T> {
    id.checked_sub(1)
        .and_then(|index| usize::try_from(index).ok())
        .and_then(|index| sources.get(index))
        .filter(|source| key(source) == id)
        .or_else(|| sources.iter().find(|source| key(source) == id))
}

/// Sample assignment within one audio clip. Positions use the signed
/// placement clock visible in the event editor, never the project playhead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AudioEventSampleTarget {
    Replace(u64),
    Place { start: i64 },
}

/// Inner edits of an Arrangement clip's retained processing root. Console
/// source-window one-shots have no such root and refuse these edits explicitly.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AudioEventEdit {
    Transform(AudioEventTransform),
    /// Reverse each selected read in place, retaining its envelope and identity.
    Reverse {
        events: Vec<u64>,
    },
    /// Reverse the selected time, including gaps and partial events.
    ReverseRange {
        start: u64,
        end: u64,
    },
    SetGain {
        event: u64,
        gain: crate::ClipGain,
    },
    /// Apply distinct authored gains in one edit. Each event must exist exactly once.
    SetGains {
        gains: Vec<(u64, crate::ClipGain)>,
    },
    SetRetainedGain {
        sources: Vec<u64>,
        event: u64,
        gain: crate::ClipGain,
    },
    /// Set the activation of existing event identities atomically.
    SetActive {
        events: Vec<u64>,
        active: bool,
    },
    /// Split intersecting boundary events when activation changes and set activation for `[start, end)`.
    SetRangeActive {
        start: u64,
        end: u64,
        active: bool,
    },
    /// Set activation within one retained source without flattening its processing.
    SetRetainedActive {
        source: u64,
        events: Vec<u64>,
        active: bool,
    },
    /// Set activation inside a bounded path of retained source identities.
    SetRetainedPathActive {
        sources: Vec<u64>,
        events: Vec<u64>,
        active: bool,
    },
    /// Local event IDs from the outer event down to the selected read.
    /// Isolate shared sources along this path before changing processing.
    SetPitch {
        path: Vec<u64>,
        cents: i16,
    },
    /// None bypasses warp without discarding the authored marker map.
    SetWarpMode {
        path: Vec<u64>,
        mode: Option<crate::WarpMode>,
    },
    /// Edit markers in one event without changing its clock or sibling reads.
    SetRetainedWarp {
        event: u64,
        settings: WarpSettings,
    },
    /// Add missing source-anchored ramps in one checked clock projection.
    DefaultFades {
        events: Vec<u64>,
        milliseconds: u16,
    },
    SetFade {
        event: u64,
        fade: Option<AudioEventFade>,
    },
    Split {
        at: u64,
    },
    SplitRange {
        start: u64,
        end: u64,
    },
    /// Cut at the cursor or both range boundaries. Only newly created
    /// corners receive fades, projected using the clip's processing clock.
    SplitWithAutoFade {
        start: u64,
        end: Option<u64>,
        milliseconds: u16,
    },
    Move {
        event: u64,
        start: u64,
    },
    /// Translate whole objects together in the root clock. Only their occupied
    /// destinations overwrite audio. Copies receive independent identities.
    PlaceSelection {
        events: Vec<u64>,
        delta: i64,
        duplicate: bool,
    },
    /// Copy one event to a signed root-clock position with a fresh identity.
    /// The destination may overwrite other events but must leave the source intact.
    Duplicate {
        event: u64,
        start: i64,
    },
    /// Copy a half-open selection to a signed root-clock position with fresh
    /// identities, growing the retained container when needed while leaving
    /// the source span intact.
    DuplicateRange {
        start: u64,
        end: u64,
        destination: i64,
    },
    /// Consolidate all events intersecting `[start, end)` into one `AudioEvent`
    /// inside the same clip, preserving gaps, gains, fades and nested sources.
    GroupRange {
        start: u64,
        end: u64,
    },
    MoveRange {
        start: u64,
        end: u64,
        destination: u64,
        fade_ms: Option<u16>,
    },
    /// Trim from a lower fade handle, keeping active upper knots in source time.
    TrimFade {
        event: u64,
        start: u64,
        end: u64,
    },
    Trim {
        event: u64,
        start: u64,
        end: u64,
    },
    Delete {
        start: u64,
        end: u64,
    },
    /// Clipboard coordinates are relative to its selected range; sources refer
    /// to this same retained root. Cross-root paste needs explicit source custody.
    Insert {
        at: u64,
        length: u64,
        events: Vec<AudioEvent>,
    },
    /// Replace disjoint, ordered intervals in one operation. Read positions
    /// are absolute in the root clock. Empty reads delete only these windows.
    ReplaceWindows {
        windows: Vec<(u64, u64)>,
        events: Vec<AudioEvent>,
    },
    Paste {
        at: u64,
        length: u64,
        events: Vec<AudioEvent>,
    },
    /// Place one event anywhere on its clip's free event timeline. `start` is a
    /// signed root-clock position relative to the current root origin; a frame
    /// one-shot root first becomes a grouped timeline. A raw source loop keeps
    /// its source phase. The destination grows within the processing budget.
    Place {
        event: u64,
        start: i64,
    },
    /// Move a half-open selection to a signed root coordinate. Complete
    /// events keep their IDs. A split gives the right fragment a fresh ID.
    PlaceRange {
        start: u64,
        end: u64,
        destination: i64,
        fade_ms: Option<u16>,
    },
}
impl AudioEvents {
    /// Re-express frame events in Q32.32 beats using the retained root origin.
    /// Both source endpoints must retain the destination span to within one
    /// raw beat tick of independent rounding. Unequal tempo segments may need
    /// a non-affine source program which this interval format cannot represent;
    /// refuse those atomically rather than trim or reinterpret source content.
    pub(crate) fn reproject_to_beats(
        &self,
        length: u64,
        mut position: impl FnMut(u64) -> Result<u64, Invalid>,
    ) -> Result<Self, Invalid> {
        if !self.sources.is_empty() {
            return Err(Invalid(
                "grouped audio uses a fixed frame clock; musical reprojection is unsupported",
            ));
        }
        if self.events.len() > MAX_AUDIO_EVENTS {
            return Err(Invalid("audio event timing projection exceeds event limit"));
        }
        let mut events = Vec::new();
        events
            .try_reserve_exact(self.events.len())
            .map_err(|_| Invalid("audio event timing projection allocation failed"))?;
        for event in &self.events {
            let mut projected = AudioEvent {
                active: event.active,
                gain: event.gain,
                source: event.source,
                id: event.id,
                start: position(event.start)?,
                end: position(event.end)?,
                source_start: position(event.source_start)?,
                fade: event
                    .fade
                    .map(|fade| fade.reproject(&mut position))
                    .transpose()?,
            };
            let source_end = position(
                event
                    .source_start
                    .checked_add(event.length())
                    .ok_or(Invalid("audio event source interval overflow"))?,
            )?;
            let span = projected
                .end
                .checked_sub(projected.start)
                .ok_or(Invalid("audio event timing projection is reversed"))?;
            let projected_end = projected
                .source_start
                .checked_add(span)
                .ok_or(Invalid("audio event source projection overflow"))?;
            if projected_end.abs_diff(source_end) > 1 {
                return Err(Invalid(
                    "audio event timing crosses unequal tempo segments; set one global tempo before enabling warp",
                ));
            }
            // One Q32.32 beat tick is smaller than a prepared sample at every
            // supported rate/tempo. Normalize only an endpoint rounding overrun;
            // the projected source start still resolves to its original frame.
            if projected_end > length && projected_end - length == 1 {
                projected.source_start = projected
                    .source_start
                    .checked_sub(1)
                    .ok_or(Invalid("audio event source projection precedes its root"))?;
            }
            events.push(projected);
        }
        let projected = Self {
            sources: Vec::new(),
            warp_sources: Vec::new(),
            next_id: self.next_id,
            events,
        };
        projected.validate(length)?;
        Ok(projected)
    }
    pub fn identity(length: u64) -> Self {
        Self {
            sources: Vec::new(),
            warp_sources: Vec::new(),
            next_id: 2,
            events: vec![AudioEvent {
                active: true,
                gain: crate::ClipGain::UNITY,
                source: 0,
                id: 1,
                start: 0,
                end: length,
                source_start: 0,
                fade: None,
            }],
        }
    }

    /// One gain can represent the sequence only with uninterrupted reads
    /// of the complete original root.
    pub(crate) fn original_frame_gain(&self, length: u64) -> Option<crate::ClipGain> {
        self.contiguous_frame_gain(length, false)
    }

    pub(crate) fn contiguous_frame_gain(
        &self,
        length: u64,
        allow_fades: bool,
    ) -> Option<crate::ClipGain> {
        let gain = self.events.first()?.gain;
        if !self.sources.is_empty() || !self.warp_sources.is_empty() {
            return None;
        }
        let mut cursor = 0;
        for event in &self.events {
            if !event.active
                || event.gain != gain
                || (!allow_fades && event.fade.is_some())
                || event.source != 0
                || event.start != cursor
                || event.source_start != cursor
            {
                return None;
            }
            cursor = event.end;
        }
        (cursor == length).then_some(gain)
    }

    pub fn validate(&self, length: u64) -> Result<(), Invalid> {
        // A dense source table keeps lookup constant time during validation.
        if self.events.len() > MAX_AUDIO_EVENTS || self.sources.len() > MAX_AUDIO_EVENTS {
            if self.events.len() > MAX_AUDIO_SECTIONS || self.events.len() != self.sources.len() {
                return Err(Invalid("invalid audio section count"));
            }
            for (index, (event, source)) in self.events.iter().zip(&self.sources).enumerate() {
                if source.id != index as u64 + 1 || event.source != source.id {
                    return Err(Invalid("audio sections require ordered sources"));
                }
            }
        }
        if self.warp_sources.len() > MAX_AUDIO_EVENTS
            || (!self.sources.is_empty() && !self.warp_sources.is_empty())
            || self.next_id == 0
        {
            return Err(Invalid("audio event limit or identity is invalid"));
        }
        let mut ids = std::collections::BTreeSet::new();
        for source in &self.sources {
            if source.id == 0 || !ids.insert(source.id) {
                return Err(Invalid("invalid retained audio root identity"));
            }
        }
        for source in &self.warp_sources {
            if source.id == 0 || !ids.insert(source.id) {
                return Err(Invalid("invalid event warp source identity"));
            }
        }
        self.validate_geometry(length)
    }
    fn validate_geometry(&self, length: u64) -> Result<(), Invalid> {
        if self.next_id == 0 {
            return Err(Invalid("audio event identity is invalid"));
        }
        // Chronological authoring often leaves even sparse IDs in ascending order.
        // That ordering proves uniqueness; moved and restored events can have any order.
        let ordered_ids = self.events.windows(2).all(|pair| pair[0].id < pair[1].id);
        let mut ids = std::collections::BTreeSet::new();
        let mut previous_end = 0;
        for event in &self.events {
            let source_length = self.source_length(event.source, length).unwrap_or(0);
            if event.id == 0
                || event.id >= self.next_id
                || (!ordered_ids && !ids.insert(event.id))
                || event.start < previous_end
                || event.start >= event.end
                || event.end > length
                || event
                    .source_start
                    .checked_add(event.length())
                    .is_none_or(|end| end > source_length)
            {
                return Err(Invalid(
                    "audio events must have unique identities and bounded nonoverlapping intervals",
                ));
            }
            if let Some(fade) = event.fade {
                fade.validate(source_length, event.source_start, event.length())?;
            }
            previous_end = event.end;
        }
        Ok(())
    }
    pub(crate) fn source_length(&self, source: u64, own_length: u64) -> Option<u64> {
        if source == 0 {
            self.sources.is_empty().then_some(own_length)
        } else if self.warp_source(source).is_some() {
            Some(own_length)
        } else {
            self.retained_source(source)
                .map(|root| root.clip.duration())
        }
    }
    /// Find a retained clip by its source ID, including sparse restored inventories.
    pub fn retained_source(&self, source: u64) -> Option<&RetainedAudioRoot> {
        source_by_id(&self.sources, source, |root| root.id)
    }

    pub fn warp_source(&self, id: u64) -> Option<&AudioEventWarpSource> {
        source_by_id(&self.warp_sources, id, |source| source.id)
    }
    pub(super) fn id(&mut self) -> Result<u64, Invalid> {
        let id = self.next_id;
        self.next_id = id
            .checked_add(1)
            .ok_or(Invalid("audio event identity exhausted"))?;
        Ok(id)
    }
    pub(super) fn carve(&mut self, start: u64, end: u64) -> Result<(), Invalid> {
        let first = self.events.partition_point(|event| event.end <= start);
        let count = self.events[first..].partition_point(|event| event.start < end);
        if count == 0 {
            return Ok(());
        }
        let first_event = self.events[first];
        let last_event = self.events[first + count - 1];
        // At most the two boundary fragments survive an overwrite. Preserve the
        // left identity and issue the right fragment's ID before changing the table.
        let left = if first_event.start < start {
            let cut = start - first_event.start;
            let fade = first_event
                .fade
                .map(|fade| {
                    fade.split_at_corners(first_event.source_start, first_event.length(), cut)
                })
                .transpose()?
                .and_then(|(left, _)| left);
            Some(AudioEvent {
                end: start,
                fade,
                ..first_event
            })
        } else {
            None
        };
        let right = if last_event.end > end {
            let cut = end - last_event.start;
            let fade = last_event
                .fade
                .map(|fade| {
                    fade.split_at_corners(last_event.source_start, last_event.length(), cut)
                })
                .transpose()?
                .and_then(|(_, right)| right);
            Some(AudioEvent {
                id: self.id()?,
                start: end,
                source_start: last_event.source_start + cut,
                fade,
                ..last_event
            })
        } else {
            None
        };
        self.events
            .splice(first..first + count, left.into_iter().chain(right));
        Ok(())
    }
}
