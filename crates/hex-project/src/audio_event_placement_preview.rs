//! Read-only, whole-clip event placement from the canonical transaction owner.
//! The display candidate carries the validated expanded root and unchanged clip
//! window. Cached processed peaks may be borrowed only through the mappings below:
//! source identity/window, activation, event gain/fade remain equal, and the
//! container has no position-dependent processing. For a retimed musical move,
//! only a sample-aligned accepted waveform still contains the original peaks.
//! This owns metadata only;
//! no media, decoder, graph, history revision or global identity is allocated here.
use crate::{AudioDomainClock, AudioEventEdit, Clip, ClipId, Invalid, Project};

#[derive(Clone, Debug)]
pub struct AudioEventPlacementPreview {
    clip: Clip,
    waveform: Vec<WaveformInterval>,
}
#[derive(Clone, Debug)]
struct WaveformInterval {
    id: u64,
    start: u64,
    end: u64,
    original_start: u64,
}
impl AudioEventPlacementPreview {
    pub fn clip(&self) -> &Clip {
        &self.clip
    }
    /// Translate a candidate event coordinate into the previous accepted root's
    /// coordinate, in the root clock units. None means the old peaks are not evidence for this
    /// placement; wait for the worker's newly prepared summary instead.
    pub fn original_waveform_position(&self, event: u64, position: u64) -> Option<u64> {
        let index = self.waveform.binary_search_by_key(&event, |m| m.id).ok()?;
        let mapping = self.waveform.get(index)?;
        if position < mapping.start || position > mapping.end {
            return None;
        }
        mapping.original_start.checked_add(position - mapping.start)
    }
    pub fn waveform_destination(&self, event: u64) -> Option<(u64, u64)> {
        let index = self.waveform.binary_search_by_key(&event, |m| m.id).ok()?;
        let mapping = self.waveform.get(index)?;
        Some((mapping.start, mapping.end))
    }
}
impl Project {
    /// Validate a signed placement without changing the project, Undo/Redo,
    /// source media or identity allocator. Reuses the canonical Place preparation.
    pub fn preview_audio_event_placement(
        &self,
        clip: ClipId,
        event: u64,
        start: i64,
    ) -> Result<AudioEventPlacementPreview, Invalid> {
        self.preview_audio_event_edit(clip, &AudioEventEdit::Place { event, start })
    }

    /// Preview a signed single-event, range placement, duplicate, or group edit in its exact canonical root.
    pub fn preview_audio_event_edit(
        &self,
        clip: ClipId,
        operation: &AudioEventEdit,
    ) -> Result<AudioEventPlacementPreview, Invalid> {
        let body = self.audio_event_preview_body(clip)?;
        let original = body.as_ref();
        let candidate = match *operation {
            AudioEventEdit::Transform(ref transform) => {
                crate::audio_events::prepare_transform(self, original, transform)?
            }
            AudioEventEdit::Reverse { .. } | AudioEventEdit::ReverseRange { .. } => {
                crate::audio_events::prepare_reverse(self, original, operation)?
            }
            AudioEventEdit::GroupRange { start, end } => {
                crate::audio_event_group::prepare(self, original, start, end)?
            }
            _ => crate::audio_event_timeline::prepare(self, original, operation)?,
        };
        let root = original.audio_event_root();
        let after_root = candidate.audio_event_root();
        let mut waveform = Vec::new();
        let musical = matches!(root.domain.clock, AudioDomainClock::Beats(_));
        let same_clock_kind = matches!(root.domain.clock, AudioDomainClock::Frames(_))
            == matches!(after_root.domain.clock, AudioDomainClock::Frames(_));
        let source_zero = root
            .domain
            .musical_event_source
            .map_or(0, |s| s.zero_in_destination);
        let destination_zero = after_root
            .domain
            .musical_event_source
            .map_or(0, |s| s.zero_in_destination);
        if root.domain.fade.is_neutral() && same_clock_kind {
            if matches!(
                operation,
                AudioEventEdit::GroupRange { .. }
                    | AudioEventEdit::Transform(_)
                    | AudioEventEdit::Reverse { .. }
                    | AudioEventEdit::ReverseRange { .. }
            ) {
                let after = candidate.audio_events();
                for target in &after.events {
                    // A transformed read may keep the same source ID and even the same
                    // offset. Its old forward peaks cannot represent the new read.
                    if match operation {
                        AudioEventEdit::Transform(transform) => transform.targets(*target),
                        AudioEventEdit::Reverse { events } => events.contains(&target.id),
                        AudioEventEdit::ReverseRange { start, end } => {
                            target.start < *end && *start < target.end
                        }
                        _ => false,
                    } {
                        continue;
                    }
                    waveform.push(WaveformInterval {
                        id: target.id,
                        start: target.start,
                        end: target.end,
                        original_start: target.start,
                    });
                }
                waveform.sort_unstable_by_key(|m| m.id);
                return Ok(AudioEventPlacementPreview {
                    clip: candidate,
                    waveform,
                });
            }
            let before = original.editable_audio_events()?;
            let after = candidate.audio_events();
            let converted = before.sources.is_empty() && !after.sources.is_empty();
            // Place preserves IDs except a possible new right-hand victim
            // fragment. Look up retained identities first; only that fragment
            // needs the bounded source-window fallback. Repaints use the sorted
            // result below, rather than repeating a sequence-wide search.
            let mut identities = before.events.iter().collect::<Vec<_>>();
            identities.sort_unstable_by_key(|event| event.id);
            for target in &after.events {
                let matches_source = |source: &crate::AudioEvent| {
                    let id = if converted { 1 } else { source.source };
                    id == target.source
                        && source.active == target.active
                        && source.gain == target.gain
                        && source.fade == target.fade
                        && target.source_start >= source.source_start
                        && target
                            .source_start
                            .checked_add(target.length())
                            .is_some_and(|end| {
                                source
                                    .source_start
                                    .checked_add(source.length())
                                    .is_some_and(|last| end <= last)
                            })
                };
                let source = identities
                    .binary_search_by_key(&target.id, |event| event.id)
                    .ok()
                    .and_then(|index| identities.get(index).copied())
                    .filter(|source| matches_source(source))
                    .or_else(|| before.events.iter().find(|source| matches_source(source)));
                let Some(source) = source else {
                    continue;
                };
                let Some(original_start) = source
                    .start
                    .checked_add(target.source_start - source.source_start)
                else {
                    continue;
                };
                // Peaks from a previously retimed event may have lost source
                // samples. They can still paint the same absolute beat span,
                // but cannot stand in for source media at another destination.
                if musical
                    && source.source_start.checked_add(source_zero) != Some(source.start)
                    && i128::from(original_start) - i128::from(source_zero)
                        != i128::from(target.start) - i128::from(destination_zero)
                {
                    continue;
                }
                waveform.push(WaveformInterval {
                    id: target.id,
                    start: target.start,
                    end: target.end,
                    original_start,
                });
            }
            waveform.sort_unstable_by_key(|m| m.id);
        }
        Ok(AudioEventPlacementPreview {
            clip: candidate,
            waveform,
        })
    }
    /// Signed raw destination limits for a captured nonempty event interval.
    /// The frame horizon remains bounded under both source clocks. Linked frame
    /// sources cannot prepend time because their peers share the same origin.
    pub fn audio_event_drag_bounds(
        &self,
        clip: ClipId,
        start: u64,
        end: u64,
    ) -> Result<(i64, i64), Invalid> {
        let clip = self.audio_event_preview_body(clip)?;
        let root = clip.audio_event_root();
        if matches!(root.domain.clock, AudioDomainClock::Frames(_)) {
            if self.clip_alias(clip.id()).is_some() {
                let (_, last) =
                    clip.frame_placement_bounds(start, end, crate::MAX_AUDIO_DOMAIN_FRAMES)?;
                return Ok((0, last));
            }
            return clip.audio_event_range_placement_bounds(start, end);
        }
        if root.content_view.is_some()
            || self.clip_alias(clip.id()).is_some()
            || start >= end
            || end > root.domain.clock.length()
        {
            return Err(Invalid(
                "musical event placement needs an unlinked direct root",
            ));
        }
        let (_, length, _, _) = root.projected_domain(self.tempo_map())?;
        let limit = crate::MAX_AUDIO_DOMAIN_FRAMES;
        let lead = limit
            .checked_sub(length)
            .ok_or(Invalid("audio event root exceeds placement limit"))?;
        let first = root.signed_root_position_at(-i128::from(lead), self.tempo_map())?;
        let last = root.signed_root_position_at(i128::from(limit), self.tempo_map())?
            - i128::from(end - start);
        let first = i64::try_from(first).map_err(|_| Invalid("audio event placement overflow"))?;
        let last = i64::try_from(last).map_err(|_| Invalid("audio event placement overflow"))?;
        if first > last {
            return Err(Invalid("audio event placement range is empty"));
        }
        Ok((first, last))
    }
}

impl Clip {
    /// Numerical root-frame limits for this captured event. This is a preview
    /// hint, not a processing reservation; the canonical command revalidates it.
    pub fn audio_event_placement_bounds(&self, event: u64) -> Result<(i64, i64), Invalid> {
        let events = self.editable_audio_events()?;
        let event = events
            .events
            .iter()
            .find(|e| e.id == event)
            .ok_or(Invalid("audio event no longer exists"))?;
        self.audio_event_range_placement_bounds(event.start, event.end)
    }

    /// Placement limits for a nonempty interval in the retained frame root.
    pub fn audio_event_range_placement_bounds(
        &self,
        start: u64,
        end: u64,
    ) -> Result<(i64, i64), Invalid> {
        let limit = self.audio_event_placement_limit().ok_or(Invalid(
            "free editor placement needs a fixed frame timeline",
        ))?;
        self.frame_placement_bounds(start, end, limit)
    }

    fn frame_placement_bounds(
        &self,
        start: u64,
        end: u64,
        limit: u64,
    ) -> Result<(i64, i64), Invalid> {
        let length = self.audio_event_root().domain.clock.length();
        if start >= end || end > length {
            return Err(Invalid("invalid audio event placement range"));
        }
        let lead = limit
            .checked_sub(length)
            .ok_or(Invalid("audio event root exceeds placement limit"))?;
        let last = limit
            .checked_sub(end - start)
            .ok_or(Invalid("audio event exceeds placement limit"))?;
        Ok((
            -i64::try_from(lead).map_err(|_| Invalid("audio event placement overflow"))?,
            i64::try_from(last).map_err(|_| Invalid("audio event placement overflow"))?,
        ))
    }
    /// Prove an authoring-origin translation in root clock units across Place or its
    /// history restoration. The Arrangement window and physical source window
    /// stay equal. Clock length and root-clock fades translate by the same
    /// amount. Outer fades stay on the unchanged Arrangement gate.
    /// Pure crop, source replacement, processing and other clock
    /// changes supply no such proof. This fact moves display coordinates only.
    pub fn audio_event_coordinate_shift_from(&self, previous: &Self) -> Option<i64> {
        if self.id() != previous.id()
            || self.asset() != previous.asset()
            || (self.start(), self.duration()) != (previous.start(), previous.duration())
        {
            return None;
        }
        let before = previous.audio_event_root();
        let after = self.audio_event_root();
        let musical = match (before.domain.clock, after.domain.clock) {
            (AudioDomainClock::Frames(_), AudioDomainClock::Frames(_))
                if self.audio_event_placement_limit().is_some()
                    && previous.audio_event_placement_limit().is_some() =>
            {
                false
            }
            (AudioDomainClock::Beats(_), AudioDomainClock::Beats(_))
                if before.timing == after.timing =>
            {
                true
            }
            _ => return None,
        };
        let shift =
            i128::from(after.domain.clock.length()) - i128::from(before.domain.clock.length());
        let fade_shift = match before.domain.fade_clock {
            crate::AudioClipFadeClock::LegacyRoot => shift,
            crate::AudioClipFadeClock::Outer => 0,
        };
        if after.domain.fade_clock != before.domain.fade_clock
            || fade_shift
                != i128::from(after.domain.fade_start) - i128::from(before.domain.fade_start)
            || after.domain.fade != before.domain.fade
            || after.domain.source_offset != before.domain.source_offset
            || after.domain.source_length != before.domain.source_length
            || after.domain.looping != before.domain.looping
            || after.domain.source_phase != before.domain.source_phase
            || after.domain.pitch_cents != before.domain.pitch_cents
            || after.domain.source_gain != before.domain.source_gain
            || after.domain.warp_resampler != before.domain.warp_resampler
            || after.placement != before.placement
            || i128::from(after.view_start) - i128::from(before.view_start) != shift
            || i128::from(after.view_end) - i128::from(before.view_end) != shift
        {
            return None;
        }
        if musical {
            let source = |edit: &crate::AudioClipEdit| {
                edit.domain
                    .musical_event_source
                    .map_or((0, edit.domain.clock.length()), |source| {
                        (source.zero_in_destination, source.length.raw())
                    })
            };
            let (before_zero, before_length) = source(&before);
            let (after_zero, after_length) = source(&after);
            if before_length != after_length
                || i128::from(after_zero) - i128::from(before_zero) != shift
                || before.domain.warp != after.domain.warp
                || before.domain.warp_enabled != after.domain.warp_enabled
            {
                return None;
            }
        }
        match (before.content_view, after.content_view) {
            (Some(mut previous), Some(current)) => {
                previous.base_view_start =
                    u64::try_from(i128::from(previous.base_view_start) + shift).ok()?;
                previous.base_view_end =
                    u64::try_from(i128::from(previous.base_view_end) + shift).ok()?;
                if previous != current {
                    return None;
                }
            }
            (None, None) => {}
            _ => return None,
        }
        i64::try_from(shift).ok()
    }
}

#[cfg(test)]
mod tests;
