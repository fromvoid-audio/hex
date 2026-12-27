//! Audio event editing, retained-root warp updates, and range placement/copy.
use super::*;

impl AudioEventEdit {
    /// Restart the clipboard at every target edge, including the clipboard's
    /// silent lead-in and tail. Bound expansion before allocating more events.
    pub fn fill_windows(
        windows: Vec<(u64, u64)>,
        span: u64,
        pattern: &[AudioEvent],
    ) -> Result<Self, Invalid> {
        if span == 0
            || pattern.is_empty()
            || pattern.len() > MAX_AUDIO_EVENTS
            || windows.len() > MAX_AUDIO_EVENTS
        {
            return Err(Invalid("invalid audio event fill"));
        }
        let mut previous = 0;
        for event in pattern {
            if event.start < previous || event.start >= event.end || event.end > span {
                return Err(Invalid("invalid audio event clipboard"));
            }
            previous = event.end;
        }
        let mut events = Vec::new();
        for &(start, end) in &windows {
            let mut cursor = start;
            while cursor < end {
                let remaining = end - cursor;
                for &event in pattern.iter().take_while(|event| event.start < remaining) {
                    if events.len() >= MAX_AUDIO_EVENTS {
                        return Err(Invalid("audio event fill exceeds the event limit"));
                    }
                    let mut read = event;
                    if event.end > remaining {
                        if let Some(fade) = event.fade {
                            read.fade = fade
                                .split_at_corners(
                                    event.source_start,
                                    event.length(),
                                    remaining - event.start,
                                )?
                                .0;
                        }
                        read.end = remaining;
                    }
                    read.start += cursor;
                    read.end += cursor;
                    events.push(read);
                }
                cursor += span.min(remaining);
            }
        }
        Ok(Self::ReplaceWindows { windows, events })
    }
}

impl Clip {
    /// Build the same source-anchored ramps as a split, on both corners of
    /// an explicitly selected event. Existing fades belong to the user.
    pub fn default_event_fade(
        &self,
        id: u64,
        milliseconds: u16,
        tempo: &crate::TempoMap,
    ) -> Result<Option<AudioEventFade>, Invalid> {
        let frames =
            crate::clip_fade_split::milliseconds_to_frames(milliseconds, tempo.sample_rate())?;
        let mut event = self
            .editable_audio_events_view()?
            .events
            .iter()
            .find(|e| e.id == id)
            .copied()
            .ok_or(Invalid("audio event no longer exists"))?;
        if event.fade.is_some() {
            return Ok(None);
        }
        event.fade_cut_edges(&self.audio_event_root(), tempo, frames, true, true)?;
        Ok(event.fade)
    }
}

impl AudioEvent {
    fn fade_cut_edges(
        &mut self,
        root: &AudioClipEdit,
        tempo: &crate::TempoMap,
        frames: u64,
        incoming: bool,
        outgoing: bool,
    ) -> Result<(), Invalid> {
        let start = root.root_frame_at(self.start, tempo)?;
        let end = root.root_frame_at(self.end, tempo)?;
        let available = end.saturating_sub(start);
        let duration = frames.min(if incoming && outgoing {
            available / 2
        } else {
            available
        });
        if duration == 0 {
            return Ok(());
        }
        let mut shape = match self.fade {
            Some(fade) => fade.shape(),
            None => crate::ClipFade::neutral(self.length())?,
        };
        // Each side of a tempo change can need a different beat distance.
        // Event fades are anchored to source_start but play at the destination.
        if incoming {
            let at = root.root_position_at(start + duration, tempo)?;
            shape =
                crate::clip_fade_split::with_cut_fade(shape, true, at.saturating_sub(self.start))?;
        }
        if outgoing {
            let at = root.root_position_at(end - duration, tempo)?;
            shape =
                crate::clip_fade_split::with_cut_fade(shape, false, self.end.saturating_sub(at))?;
        }
        if !shape.is_neutral() {
            self.fade = Some(AudioEventFade::new(self.source_start, shape)?);
        }
        Ok(())
    }
}

impl AudioEvents {
    /// Resolve a bounded set once in timeline order, rejecting stale and
    /// duplicate IDs before a placement can consume another member's source.
    pub(crate) fn selected_events(&self, ids: &[u64]) -> Result<Vec<AudioEvent>, Invalid> {
        if ids.is_empty() || ids.len() > MAX_AUDIO_EVENTS {
            return Err(Invalid("invalid audio event selection size"));
        }
        let selection = ids
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>();
        let events: Vec<_> = self
            .events
            .iter()
            .copied()
            .filter(|e| selection.contains(&e.id))
            .collect();
        if events.len() != ids.len() || selection.len() != ids.len() {
            return Err(Invalid("audio event selection changed"));
        }
        Ok(events)
    }

    pub fn edited(&self, operation: AudioEventEdit, length: u64) -> Result<Self, Invalid> {
        // Cropped views may add two virtual boundary fragments. Only the final
        // canonical result consumes the event limit, so reducing edits stay usable.
        if self.events.len() > MAX_AUDIO_EVENTS + 2 {
            return Err(Invalid("audio event view limit reached"));
        }
        if matches!(
            operation,
            AudioEventEdit::Place { .. }
                | AudioEventEdit::PlaceRange { .. }
                | AudioEventEdit::GroupRange { .. }
        ) {
            return Err(Invalid(
                "whole-clip audio event edit requires the clip container",
            ));
        }
        let next = self.edited_inner(operation, length)?;
        next.validate(length)?;
        Ok(next)
    }

    // Map each fragment back to its parent before the cut. This also covers
    // overlapping moves, where the destination can consume a source edge.
    pub(crate) fn fade_new_edges(
        &mut self,
        before: &Self,
        root: &AudioClipEdit,
        tempo: &crate::TempoMap,
        milliseconds: u16,
        original_position: impl Fn(u64) -> u64,
    ) -> Result<(), Invalid> {
        let frames =
            crate::clip_fade_split::milliseconds_to_frames(milliseconds, tempo.sample_rate())?;
        for event in &mut self.events {
            let at = original_position(event.start);
            let index = before.events.partition_point(|parent| parent.end <= at);
            let parent = before
                .events
                .get(index)
                .filter(|parent| parent.start <= at && event.length() <= parent.end - at)
                .ok_or(Invalid("audio event cut outside its source"))?;
            let incoming = at > parent.start;
            let outgoing = event.length() < parent.end - at;
            if incoming || outgoing {
                event.fade_cut_edges(root, tempo, frames, incoming, outgoing)?;
            }
        }
        self.validate(root.domain.clock.length())
    }

    pub(super) fn edited_in_root(
        &self,
        operation: AudioEventEdit,
        root: &AudioClipEdit,
        tempo: &crate::TempoMap,
    ) -> Result<Self, Invalid> {
        let length = root.domain.clock.length();
        match operation {
            AudioEventEdit::DefaultFades {
                events,
                milliseconds,
            } => {
                let frames = crate::clip_fade_split::milliseconds_to_frames(
                    milliseconds,
                    tempo.sample_rate(),
                )?;
                let selected = self.selected_events(&events)?;
                let mut selected = selected.iter().peekable();
                let mut next = self.clone();
                for event in &mut next.events {
                    if selected.next_if(|item| item.id == event.id).is_some()
                        && event.fade.is_none()
                    {
                        event.fade_cut_edges(root, tempo, frames, true, true)?;
                    }
                }
                next.validate(length)?;
                Ok(next)
            }
            AudioEventEdit::SplitWithAutoFade {
                start,
                end,
                milliseconds,
            } => {
                let split = match end {
                    Some(end) => AudioEventEdit::SplitRange { start, end },
                    None => AudioEventEdit::Split { at: start },
                };
                let mut next = self.edited(split, length)?;
                next.fade_new_edges(self, root, tempo, milliseconds, |at| at)?;
                Ok(next)
            }
            AudioEventEdit::MoveRange {
                start,
                end,
                destination,
                fade_ms: Some(ms),
            } => {
                let mut next = self.edited(
                    AudioEventEdit::MoveRange {
                        start,
                        end,
                        destination,
                        fade_ms: None,
                    },
                    length,
                )?;
                next.fade_new_edges(self, root, tempo, ms, |at| {
                    if (destination..destination + (end - start)).contains(&at) {
                        start + (at - destination)
                    } else {
                        at
                    }
                })?;
                Ok(next)
            }
            AudioEventEdit::SetRetainedWarp { event, settings } if self.sources.is_empty() => {
                let mut next = self.clone();
                next.set_split_warp(event, settings, root)?;
                next.validate(length)?;
                Ok(next)
            }
            operation => self.edited(operation, length),
        }
    }
    // Retained leaf metadata keeps its original processing/source custody. The
    // command owner validates the restored leaf against project media before commit.
    fn edit_retained(&mut self, source: u64, operation: AudioEventEdit) -> Result<(), Invalid> {
        let root = self
            .sources
            .iter_mut()
            .find(|root| root.id == source)
            .ok_or(Invalid("retained audio source no longer exists"))?;
        let mut edit = root.clip.audio_event_root();
        let original = root.clip.editable_audio_events_view()?;
        let changed = original.edited(operation, edit.domain.clock.length())?;
        if changed != *original {
            Arc::make_mut(&mut edit.domain).events = Some(Arc::new(changed));
            root.clip.edit = Some(Arc::new(edit));
        }
        Ok(())
    }
    fn set_retained_warp(&mut self, event: u64, settings: WarpSettings) -> Result<(), Invalid> {
        let index = self
            .events
            .iter()
            .position(|candidate| candidate.id == event && candidate.active)
            .ok_or(Invalid("active audio event no longer exists"))?;
        let source_id = self.events[index].source;
        let source_index = self
            .sources
            .iter()
            .position(|root| root.id == source_id)
            .ok_or(Invalid("audio event has no retained warp source"))?;
        let original = &self.sources[source_index];
        let mut edit = original.clip.audio_event_root();
        let current = edit
            .domain
            .warp
            .as_ref()
            .filter(|_| edit.domain.warp_enabled)
            .ok_or(Invalid(
                "enable warp on the retained source before editing markers",
            ))?;
        if original.clip.has_retained_audio_roots()
            || current.mode != settings.mode
            || current.markers.first() != settings.markers.first()
            || current.markers.last() != settings.markers.last()
        {
            return Err(Invalid(
                "grouped marker edits must keep the retained source bounds and mode",
            ));
        }
        if current == &settings {
            return Ok(());
        }
        Arc::make_mut(&mut edit.domain).warp = Some(settings);
        let mut clip = original.clip.clone();
        clip.edit = Some(Arc::new(edit));
        self.install_source(index, source_index, clip)
    }

    pub(super) fn install_source(
        &mut self,
        index: usize,
        source_index: usize,
        clip: Clip,
    ) -> Result<(), Invalid> {
        let original = &self.sources[source_index];
        let source_id = original.id;
        if self
            .events
            .iter()
            .enumerate()
            .any(|(other, event)| other != index && event.source == source_id)
        {
            if self.sources.len() >= MAX_AUDIO_EVENTS {
                return Err(Invalid("grouped audio source limit reached"));
            }
            let mut fork = original.clone();
            fork.id = self
                .sources
                .iter()
                .map(|root| root.id)
                .max()
                .unwrap_or(0)
                .checked_add(1)
                .ok_or(Invalid("retained audio source identity exhausted"))?;
            fork.clip = clip;
            self.events[index].source = fork.id;
            self.sources.push(fork);
        } else {
            self.sources[source_index].clip = clip;
        }
        Ok(())
    }

    fn set_split_warp(
        &mut self,
        event: u64,
        settings: WarpSettings,
        root: &AudioClipEdit,
    ) -> Result<(), Invalid> {
        let index = self
            .events
            .iter()
            .position(|candidate| candidate.id == event && candidate.active)
            .ok_or(Invalid("active audio event no longer exists"))?;
        let base = root
            .domain
            .warp
            .as_ref()
            .filter(|_| root.domain.warp_enabled)
            .ok_or(Invalid("enable warp before editing split event markers"))?;
        let source_id = self.events[index].source;
        let source_index = self
            .warp_sources
            .iter()
            .position(|source| source.id == source_id);
        let current = source_index
            .map(|index| self.warp_sources[index].markers.as_ref())
            .unwrap_or(&base.markers);
        if base.mode != settings.mode
            || current.first() != settings.markers.first()
            || current.last() != settings.markers.last()
        {
            return Err(Invalid(
                "event marker edits must keep the source bounds and mode",
            ));
        }
        if current == settings.markers.as_slice() {
            return Ok(());
        }
        let source_end = root
            .domain
            .source_offset
            .checked_add(root.domain.source_length)
            .ok_or(Invalid("audio domain source end overflow"))?;
        crate::audio_edit::validate_warp_markers(
            &settings.markers,
            root.domain.source_offset,
            source_end,
        )?;
        if let Some(source_index) = source_index
            && !self
                .events
                .iter()
                .enumerate()
                .any(|(other, event)| other != index && event.source == source_id)
        {
            self.warp_sources[source_index].markers = settings.markers.into();
        } else {
            if self.warp_sources.len() >= MAX_AUDIO_EVENTS {
                return Err(Invalid("event warp source limit reached"));
            }
            let id = self
                .warp_sources
                .iter()
                .map(|source| source.id)
                .max()
                .unwrap_or(0)
                .checked_add(1)
                .ok_or(Invalid("event warp source identity exhausted"))?;
            self.warp_sources.push(AudioEventWarpSource {
                id,
                markers: settings.markers.into(),
            });
            self.events[index].source = id;
        }
        Ok(())
    }

    pub(super) fn edited_inner(
        &self,
        operation: AudioEventEdit,
        length: u64,
    ) -> Result<Self, Invalid> {
        self.validate_geometry(length)?;
        let mut next = self.clone();
        match operation {
            AudioEventEdit::Place { .. }
            | AudioEventEdit::PlaceRange { .. }
            | AudioEventEdit::Transform(_)
            | AudioEventEdit::Reverse { .. }
            | AudioEventEdit::ReverseRange { .. }
            | AudioEventEdit::SetPitch { .. }
            | AudioEventEdit::SetWarpMode { .. }
            | AudioEventEdit::GroupRange { .. } => {
                return Err(Invalid(
                    "whole-clip audio event edit requires the clip container",
                ));
            }
            AudioEventEdit::SetRetainedPathActive {
                sources,
                events,
                active,
            } => {
                if sources.len() > crate::MAX_RETAINED_AUDIO_DEPTH {
                    return Err(Invalid("invalid retained audio source path"));
                }
                let Some((&source, rest)) = sources.split_first() else {
                    return Err(Invalid("invalid retained audio source path"));
                };
                let operation = if rest.is_empty() {
                    AudioEventEdit::SetActive { events, active }
                } else {
                    AudioEventEdit::SetRetainedPathActive {
                        sources: rest.to_vec(),
                        events,
                        active,
                    }
                };
                next.edit_retained(source, operation)?;
            }
            AudioEventEdit::SetRetainedActive {
                source,
                events,
                active,
            } => {
                next.edit_retained(source, AudioEventEdit::SetActive { events, active })?;
            }
            AudioEventEdit::SetRetainedGain {
                sources,
                event,
                gain,
            } => {
                if sources.len() > crate::MAX_RETAINED_AUDIO_DEPTH {
                    return Err(Invalid("invalid retained audio source path"));
                }
                let Some((&source, rest)) = sources.split_first() else {
                    return Err(Invalid("invalid retained audio source path"));
                };
                let operation = if rest.is_empty() {
                    AudioEventEdit::SetGain { event, gain }
                } else {
                    AudioEventEdit::SetRetainedGain {
                        sources: rest.to_vec(),
                        event,
                        gain,
                    }
                };
                next.edit_retained(source, operation)?;
            }
            AudioEventEdit::SetRetainedWarp { event, settings } => {
                next.set_retained_warp(event, settings)?;
            }
            AudioEventEdit::SetGain { event, gain } => {
                next.events
                    .iter_mut()
                    .find(|candidate| candidate.id == event)
                    .ok_or(Invalid("audio event no longer exists"))?
                    .gain = gain;
            }
            AudioEventEdit::SetGains { mut gains } => {
                if gains.is_empty() || gains.len() > next.events.len() {
                    return Err(Invalid("invalid audio event gain batch"));
                }
                gains.sort_unstable_by_key(|&(id, _)| id);
                if gains.windows(2).any(|pair| pair[0].0 == pair[1].0) {
                    return Err(Invalid("duplicate audio event identity"));
                }
                let mut matched = 0;
                for event in &mut next.events {
                    if let Ok(index) = gains.binary_search_by_key(&event.id, |&(id, _)| id) {
                        event.gain = gains[index].1;
                        matched += 1;
                    }
                }
                if matched != gains.len() {
                    return Err(Invalid("audio event no longer exists"));
                }
            }
            AudioEventEdit::SetActive { mut events, active } => {
                if events.is_empty() || events.len() > MAX_AUDIO_EVENTS {
                    return Err(Invalid("invalid audio event activation batch"));
                }
                events.sort_unstable();
                if events.windows(2).any(|pair| pair[0] == pair[1]) {
                    return Err(Invalid("duplicate audio event identity"));
                }
                let mut matched = 0;
                for event in &mut next.events {
                    if events.binary_search(&event.id).is_ok() {
                        event.active = active;
                        matched += 1;
                    }
                }
                if matched != events.len() {
                    return Err(Invalid("audio event no longer exists"));
                }
            }
            AudioEventEdit::SetRangeActive { start, end, active } => {
                if start >= end || end > length {
                    return Err(Invalid("invalid audio event activation range"));
                }
                let first = next.events.partition_point(|event| event.end <= start);
                let needs_change = next.events[first..]
                    .iter()
                    .take_while(|event| event.start < end)
                    .any(|event| event.active != active);
                if !needs_change {
                    return Ok(next);
                }
                if next.events.get(first).is_some_and(|event| {
                    event.start < start && event.end > start && event.active != active
                }) {
                    next.split_at(start)?;
                }
                let right_index = next.events.partition_point(|event| event.end <= end);
                if next.events.get(right_index).is_some_and(|event| {
                    event.start < end && event.end > end && event.active != active
                }) {
                    next.split_at(end)?;
                }
                let first = next.events.partition_point(|event| event.end <= start);
                for event in next.events[first..]
                    .iter_mut()
                    .take_while(|event| event.start < end)
                {
                    event.active = active;
                }
            }
            AudioEventEdit::SetFade { event, fade } => {
                let index = next
                    .events
                    .iter()
                    .position(|e| e.id == event)
                    .ok_or(Invalid("audio event no longer exists"))?;
                let target = next
                    .events
                    .get(index)
                    .ok_or(Invalid("audio event no longer exists"))?;
                let source_length = next
                    .source_length(target.source, length)
                    .ok_or(Invalid("audio event source is missing"))?;
                if let Some(fade) = fade {
                    fade.validate(source_length, target.source_start, target.length())?;
                }
                next.events
                    .get_mut(index)
                    .ok_or(Invalid("audio event no longer exists"))?
                    .fade = fade.filter(|fade| !fade.shape().is_neutral());
            }
            AudioEventEdit::SplitWithAutoFade { .. }
            | AudioEventEdit::DefaultFades { .. }
            | AudioEventEdit::MoveRange {
                fade_ms: Some(_), ..
            } => {
                return Err(Invalid("automatic event fades require the clip clock"));
            }
            AudioEventEdit::Split { at } => next.split_at(at)?,
            AudioEventEdit::SplitRange { start, end } => {
                if start >= end || end > length {
                    return Err(Invalid("invalid audio event split range"));
                }
                next.split_at(start)?;
                next.split_at(end)?;
            }
            AudioEventEdit::Insert {
                at,
                length: span,
                events,
            } => {
                if at > length || span == 0 {
                    return Err(Invalid("invalid audio event insert range"));
                }
                next.split_at(at)?;
                for event in &mut next.events {
                    if event.start >= at {
                        event.end = event
                            .end
                            .checked_add(span)
                            .filter(|end| *end <= length)
                            .ok_or(Invalid(
                                "audio event insert needs free time inside the clip",
                            ))?;
                        event.start = event
                            .start
                            .checked_add(span)
                            .ok_or(Invalid("audio event insert position overflow"))?;
                    }
                }
                next.paste(at, span, events, length)?;
            }
            AudioEventEdit::Duplicate { event, start } => {
                let source = next
                    .events
                    .iter()
                    .find(|item| item.id == event)
                    .copied()
                    .ok_or(Invalid("audio event no longer exists"))?;
                let start = u64::try_from(start)
                    .map_err(|_| Invalid("audio event duplicate precedes its container"))?;
                let end = start
                    .checked_add(source.length())
                    .filter(|end| *end <= length)
                    .ok_or(Invalid("audio event duplicate exceeds its container"))?;
                if start < source.end && source.start < end {
                    return Err(Invalid("audio event duplicate overlaps its source"));
                }
                next.carve(start, end)?;
                let id = next.id()?;
                next.events.push(AudioEvent {
                    id,
                    start,
                    end,
                    ..source
                });
            }
            AudioEventEdit::DuplicateRange {
                start,
                end,
                destination,
            } => {
                if start >= end || end > length {
                    return Err(Invalid("invalid audio event duplicate range"));
                }
                let span = end - start;
                let destination = u64::try_from(destination)
                    .map_err(|_| Invalid("audio event duplicate precedes its container"))?;
                let dest_end = destination
                    .checked_add(span)
                    .filter(|dest_end| *dest_end <= length)
                    .ok_or(Invalid("audio event duplicate exceeds its container"))?;
                if destination < end && start < dest_end {
                    return Err(Invalid("audio event duplicate overlaps its source"));
                }
                let copied = next.copy_range(start, end);
                if copied.is_empty() {
                    return Err(Invalid("selected range contains no audio events"));
                }
                next.paste(destination, span, copied, length)?;
            }
            AudioEventEdit::PlaceSelection {
                events,
                delta,
                duplicate,
            } => {
                let mut moved = next.selected_events(&events)?;
                if !duplicate {
                    let mut selected = moved.iter().peekable();
                    next.events
                        .retain(|e| selected.next_if(|item| item.id == e.id).is_none());
                }
                for item in &mut moved {
                    item.start = item
                        .start
                        .checked_add_signed(delta)
                        .ok_or(Invalid("audio event move precedes its container"))?;
                    item.end = item
                        .end
                        .checked_add_signed(delta)
                        .filter(|&end| end <= length)
                        .ok_or(Invalid("audio event move exceeds its container"))?;
                }
                if duplicate {
                    let mut copies = moved.iter().peekable();
                    for original in next.selected_events(&events)? {
                        while copies.next_if(|copy| copy.end <= original.start).is_some() {}
                        if copies.peek().is_some_and(|copy| copy.start < original.end) {
                            return Err(Invalid("audio event duplicate overlaps its source"));
                        }
                    }
                }
                for item in &mut moved {
                    next.carve(item.start, item.end)?;
                    if duplicate {
                        item.id = next.id()?;
                    }
                }
                next.events.extend(moved);
            }
            AudioEventEdit::Move { event, start } => {
                let index = next
                    .events
                    .iter()
                    .position(|e| e.id == event)
                    .ok_or(Invalid("audio event no longer exists"))?;
                if start == next.events[index].start {
                    return Ok(next);
                }
                let mut moved = next.events.remove(index);
                let end = start
                    .checked_add(moved.length())
                    .filter(|end| *end <= length)
                    .ok_or(Invalid("audio event move exceeds its container"))?;
                next.carve(start, end)?;
                moved.start = start;
                moved.end = end;
                next.events.push(moved);
            }
            AudioEventEdit::Trim { event, start, end }
            | AudioEventEdit::TrimFade { event, start, end } => {
                let index = next
                    .events
                    .iter()
                    .position(|e| e.id == event)
                    .ok_or(Invalid("audio event no longer exists"))?;
                let original = next.events[index];
                if (start, end) == (original.start, original.end) {
                    return Ok(next);
                }
                if start >= end || end > length {
                    return Err(Invalid("invalid audio event trim"));
                }
                let source_start = if start < original.start {
                    original.source_start.checked_sub(original.start - start)
                } else {
                    original.source_start.checked_add(start - original.start)
                }
                .ok_or(Invalid("audio event trim exceeds original source"))?;
                next.events.remove(index);
                next.carve(start, end)?;
                next.events.push(AudioEvent {
                    start,
                    end,
                    source_start,
                    fade: original
                        .fade
                        .map(|fade| {
                            let Some(fitted) =
                                fade.fit_to_corners(original.source_start, original.length())?
                            else {
                                return Ok(None);
                            };
                            if matches!(operation, AudioEventEdit::TrimFade { .. }) {
                                fitted.trim_lower_handles(source_start, end - start)
                            } else {
                                fitted.reanchor_to_corners(source_start, end - start)
                            }
                        })
                        .transpose()?
                        .flatten(),
                    ..original
                });
            }
            AudioEventEdit::MoveRange {
                start,
                end,
                destination,
                fade_ms: None,
            } => {
                if start >= end || end > length {
                    return Err(Invalid("invalid audio event time range"));
                }
                let span = end - start;
                if destination == start {
                    return Ok(next);
                }
                destination
                    .checked_add(span)
                    .filter(|end| *end <= length)
                    .ok_or(Invalid("audio event range move exceeds its container"))?;
                let copied = next.copy_range(start, end);
                next.carve(start, end)?;
                next.paste(destination, span, copied, length)?;
            }
            AudioEventEdit::Delete { start, end } => {
                if start >= end || end > length {
                    return Err(Invalid("invalid audio event time range"));
                }
                next.carve(start, end)?;
            }
            AudioEventEdit::ReplaceWindows { windows, events } => {
                if windows.is_empty()
                    || windows.len() > MAX_AUDIO_EVENTS
                    || events.len() > MAX_AUDIO_EVENTS
                {
                    return Err(Invalid("invalid audio event replacement size"));
                }
                let mut previous = 0;
                for &(start, end) in &windows {
                    if start < previous || start >= end || end > length {
                        return Err(Invalid("invalid audio event replacement range"));
                    }
                    next.carve(start, end)?;
                    previous = end;
                }
                for mut event in events {
                    let i = windows.partition_point(|&(_, end)| end <= event.start);
                    if !windows
                        .get(i)
                        .is_some_and(|&(start, end)| start <= event.start && event.end <= end)
                    {
                        return Err(Invalid("audio event outside replacement range"));
                    }
                    event.id = next.id()?;
                    next.events.push(event);
                }
            }
            AudioEventEdit::Paste {
                at,
                length: span,
                events,
            } => {
                next.paste(at, span, events, length)?;
            }
        }
        next.events.sort_by_key(|e| e.start);
        next.validate_geometry(length)?;
        Ok(next)
    }
    fn paste(
        &mut self,
        at: u64,
        span: u64,
        events: Vec<AudioEvent>,
        length: u64,
    ) -> Result<(), Invalid> {
        let end = at
            .checked_add(span)
            .filter(|end| *end <= length && span > 0)
            .ok_or(Invalid("audio event paste exceeds its container"))?;
        if events.len() > MAX_AUDIO_EVENTS {
            return Err(Invalid("audio event clipboard limit reached"));
        }
        // Validate untrusted clipboard geometry before carving anything.
        let mut prior = 0;
        for event in &events {
            if event.start < prior
                || event.start >= event.end
                || event.end > span
                || event
                    .source_start
                    .checked_add(event.length())
                    .is_none_or(|end| end > self.source_length(event.source, length).unwrap_or(0))
            {
                return Err(Invalid("invalid audio event clipboard"));
            }
            prior = event.end;
        }
        self.carve(at, end)?;
        for event in events {
            let id = self.id()?;
            self.events.push(AudioEvent {
                id,
                start: at + event.start,
                end: at + event.end,
                ..event
            });
        }
        Ok(())
    }

    /// Split at the clip's virtual view crop boundaries while keeping the
    /// authored source fade domain intact until an explicit inner edit runs.
    pub(super) fn split_virtual_view_bounds(
        &self,
        start: u64,
        end: u64,
        length: u64,
    ) -> Result<Self, Invalid> {
        self.validate_geometry(length)?;
        if start >= end || end > length {
            return Err(Invalid("invalid audio event split range"));
        }
        let mut next = self.clone();
        next.split_at_with_fade_mode(start, false)?;
        next.split_at_with_fade_mode(end, false)?;
        next.validate_geometry(length)?;
        Ok(next)
    }

    /// The caller has validated the ordered, non-overlapping event geometry.
    fn split_at(&mut self, at: u64) -> Result<(), Invalid> {
        self.split_at_with_fade_mode(at, true)
    }

    fn split_at_with_fade_mode(&mut self, at: u64, anchor_fades: bool) -> Result<(), Invalid> {
        let index = self.events.partition_point(|event| event.end <= at);
        let Some(&event) = self.events.get(index).filter(|event| event.start < at) else {
            return Ok(());
        };
        let cut = at - event.start;
        let (left_fade, right_fade) = match (anchor_fades, event.fade) {
            (true, Some(fade)) => fade.split_at_corners(event.source_start, event.length(), cut)?,
            (false, fade) => (fade, fade),
            (true, None) => (None, None),
        };
        let right = AudioEvent {
            id: self.id()?,
            start: at,
            source_start: event.source_start + cut,
            fade: right_fade,
            ..event
        };
        self.events[index].end = at;
        self.events[index].fade = left_fade;
        self.events.insert(index + 1, right);
        Ok(())
    }

    pub(crate) fn place_range(
        &self,
        start: u64,
        end: u64,
        destination: u64,
        length: u64,
    ) -> Result<Self, Invalid> {
        // Split before removing the selection so complete events and
        // untouched left fragments keep their original identities.
        let mut next = self.edited_inner(AudioEventEdit::SplitRange { start, end }, length)?;
        let first = next.events.partition_point(|event| event.start < start);
        let last = next.events.partition_point(|event| event.start < end);
        let moved: Vec<_> = next.events.drain(first..last).collect();
        next.carve(destination, destination + (end - start))?;
        next.events
            .extend(moved.into_iter().map(|event| AudioEvent {
                start: destination + (event.start - start),
                end: destination + (event.end - start),
                ..event
            }));
        next.events.sort_by_key(|event| event.start);
        next.validate(length)?;
        Ok(next)
    }
    /// Query whether any event intersecting `[start, end)` is active.
    /// Returns `None` when empty or no events intersect, `Some(true)` if at
    /// least one intersecting event is active, and `Some(false)` if all are inactive.
    pub fn range_has_active_events(&self, start: u64, end: u64) -> Option<bool> {
        if start >= end {
            return None;
        }
        let first = self.events.partition_point(|event| event.end <= start);
        let mut found = None;
        for event in self.events[first..]
            .iter()
            .take_while(|event| event.start < end)
        {
            found = Some(found.unwrap_or(false) || event.active);
        }
        found
    }

    pub fn copy_range(&self, start: u64, end: u64) -> Vec<AudioEvent> {
        if start >= end {
            return Vec::new();
        }
        let first = self.events.partition_point(|event| event.end <= start);
        self.events[first..]
            .iter()
            .take_while(|event| event.start < end)
            .map(|event| {
                let a = start.max(event.start);
                let b = end.min(event.end);
                let mut source_start = event.source_start;
                let mut length = event.length();
                let mut fade = event.fade;
                if a > event.start {
                    let cut = a - event.start;
                    fade = fade.and_then(|fade| {
                        fade.split_at_corners(source_start, length, cut)
                            .ok()
                            .and_then(|(_, right)| right)
                    });
                    source_start += cut;
                    length -= cut;
                }
                if b < event.end {
                    let cut = b - a;
                    fade = fade.and_then(|fade| {
                        fade.split_at_corners(source_start, length, cut)
                            .ok()
                            .and_then(|(left, _)| left)
                    });
                }
                AudioEvent {
                    start: a - start,
                    end: b - start,
                    source_start,
                    fade,
                    ..*event
                }
            })
            .collect()
    }
}
