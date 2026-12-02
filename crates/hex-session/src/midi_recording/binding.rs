//! Canonical target binding, loop/quantization capture, and validation for MIDI takes.

use super::*;

// Track recording chooses a clip by position, without explicit permission
// to edit the other placements of a shared source.
fn require_unique_target(project: &Project, clip: ClipId) -> Result<(), &'static str> {
    if project.clip_alias(clip).is_some() {
        return Err("midi recording overlaps a linked clip · make it unique and retry");
    }
    Ok(())
}

impl MidiTakeBinding {
    pub fn capture(project: &Project, track: TrackId, clip: ClipId) -> Result<Self, &'static str> {
        Self::capture_existing(
            project,
            track,
            clip,
            hex_project::ResolvedInputGrid::off(),
            false,
        )
    }
    /// Capture the policy resolved at Record invocation, before input preparation.
    /// This transient snapshot never changes monitoring or the saved schema.
    pub fn capture_with_grid(
        project: &Project,
        track: TrackId,
        clip: ClipId,
        input_grid: hex_project::ResolvedInputGrid,
    ) -> Result<Self, &'static str> {
        Self::capture_existing(project, track, clip, input_grid, false)
    }
    /// Capture an armed Arrangement track at `start_frame`. If an active forward
    /// non-looping MIDI clip already covers `start_frame`, recording targets it
    /// and extends it atomically if playback continues past its end; otherwise,
    /// finishing a non-empty take auto-creates a new Arrangement MIDI clip on
    /// the track in one atomic history step.
    pub fn capture_track(
        project: &Project,
        track: TrackId,
        start_frame: u64,
        input_grid: hex_project::ResolvedInputGrid,
    ) -> Result<Self, &'static str> {
        Self::capture_track_with_overdub(project, track, start_frame, input_grid, true)
    }

    /// Bind an Arrangement MIDI take on `track` starting at `start_frame`.
    /// When `overdub` is `true`, recording over an active non-looping clip
    /// merges into (and extends) that clip; when `overdub` is `false`, a fresh
    /// clip is authored over the recorded span, replacing any overlapping range.
    pub fn capture_track_with_overdub(
        project: &Project,
        track: TrackId,
        start_frame: u64,
        input_grid: hex_project::ResolvedInputGrid,
        overdub: bool,
    ) -> Result<Self, &'static str> {
        let owner = project
            .track(track)
            .ok_or("recording track no longer exists")?;
        let instrument = owner
            .instrument()
            .filter(|device| !device.bypassed())
            .ok_or("midi recording requires an enabled instrument")?;
        let loop_region = project.loop_region().filter(|region| region.enabled());
        if let Some(region) = loop_region
            && start_frame >= region.end()
        {
            return Err("midi recording start is past the arrangement loop end");
        }
        if overdub {
            // Prefer an existing active forward non-looping clip covering start_frame.
            for candidate in owner.midi_clips() {
                if !candidate.active() || candidate.content_view().is_some() || candidate.looping()
                {
                    continue;
                }
                let Some(end_beat) = candidate
                    .start()
                    .raw()
                    .checked_add(candidate.length().raw())
                    .map(BeatTime::from_raw)
                else {
                    continue;
                };
                let Ok(first) = project.tempo_map().beat_to_frame(candidate.start()) else {
                    continue;
                };
                let Ok(end) = project.tempo_map().beat_to_frame(end_beat) else {
                    continue;
                };
                if first < end && (first..end).contains(&start_frame) {
                    require_unique_target(project, candidate.id())?;
                    return Self::capture_existing(
                        project,
                        track,
                        candidate.id(),
                        input_grid,
                        true,
                    );
                }
            }
        }
        let clip_start_frame =
            loop_region.map_or(start_frame, |region| start_frame.min(region.start()));
        let start = project
            .tempo_map()
            .frame_to_beat(clip_start_frame)
            .map_err(|_| "midi recording start cannot be projected")?;
        let first_frame = project
            .tempo_map()
            .beat_to_frame(start)
            .map_err(|_| "midi recording start cannot be projected")?;
        if first_frame >= hex_engine::midi_capture::OPEN_ENDED_CAPTURE_END_FRAME {
            return Err("midi recording start exceeds supported frame range");
        }
        Ok(Self {
            track,
            instrument: instrument.id(),
            sample_rate: project.sample_rate(),
            tempo: project.tempo_map().clone(),
            first_frame,
            end_frame: hex_engine::midi_capture::OPEN_ENDED_CAPTURE_END_FRAME,
            loop_region,
            input_grid,
            target: MidiTakeTarget::AutoCreateClip { start, overdub },
        })
    }
    fn capture_existing(
        project: &Project,
        track: TrackId,
        clip: ClipId,
        input_grid: hex_project::ResolvedInputGrid,
        extend: bool,
    ) -> Result<Self, &'static str> {
        let owner = project
            .track(track)
            .ok_or("recording track no longer exists")?;
        let instrument = owner
            .instrument()
            .filter(|device| !device.bypassed())
            .ok_or("midi recording requires an enabled instrument")?;
        let clip = owner
            .midi_clips()
            .iter()
            .find(|candidate| candidate.id() == clip)
            .ok_or("midi recording requires an arrangement clip on the armed track")?;
        if clip.content_view().is_some() {
            return Err("midi recording into a directed clip is not available; use a forward clip");
        }
        if !clip.active() {
            return Err("midi recording requires an active clip");
        }
        if clip.looping() {
            return Err("loop recording into a looping clip is not available; use a linear clip");
        }
        if clip
            .source_start()
            .raw()
            .checked_add(clip.playback_offset().raw())
            .and_then(|start| start.checked_add(clip.length().raw()))
            .is_none_or(|end| end > clip.source().effective_end().raw())
        {
            return Err("midi recording requires the clip to fit its audible source extent");
        }
        let end = clip
            .start()
            .raw()
            .checked_add(clip.length().raw())
            .map(BeatTime::from_raw)
            .ok_or("midi recording clip end overflow")?;
        let first_frame = project
            .tempo_map()
            .beat_to_frame(clip.start())
            .map_err(|_| "midi recording start cannot be projected")?;
        let clip_end_frame = project
            .tempo_map()
            .beat_to_frame(end)
            .map_err(|_| "midi recording end cannot be projected")?;
        if first_frame >= clip_end_frame {
            return Err("midi recording clip must span a positive output interval");
        }
        let end_frame = if extend {
            hex_engine::midi_capture::OPEN_ENDED_CAPTURE_END_FRAME
        } else {
            clip_end_frame
        };
        Ok(Self {
            track,
            instrument: instrument.id(),
            sample_rate: project.sample_rate(),
            tempo: project.tempo_map().clone(),
            first_frame,
            end_frame,
            loop_region: project.loop_region().filter(|region| region.enabled()),
            input_grid,
            target: MidiTakeTarget::ExistingClip {
                clip: clip.id(),
                source: clip.source_identity(),
                start: clip.start(),
                length: clip.length(),
                source_start: clip.source_start(),
                playback_offset: clip.playback_offset(),
                audible_end: clip.source().effective_end(),
                clip_end_frame,
                extend,
            },
        })
    }
    /// Capture one explicitly supported finite pass on an existing active
    /// Console (Session) MIDI clip without input quantization.
    pub fn capture_session_clip(
        project: &Project,
        track: TrackId,
        clip: ClipId,
        origin: hex_engine::SessionMidiOrigin,
        clock_anchor: Option<hex_engine::SessionClockAnchor>,
        current_performance_frame: u64,
    ) -> Result<Self, &'static str> {
        Self::capture_session_clip_with_grid(
            project,
            track,
            clip,
            origin,
            clock_anchor,
            current_performance_frame,
            hex_project::ResolvedInputGrid::off(),
        )
    }
    /// Capture one explicitly supported finite pass on an existing active
    /// Console (Session) MIDI clip using its active `SessionMidiOrigin` and
    /// `SessionClockAnchor`. Overdubs via canonical same-pitch overwrite,
    /// closes held notes cleanly at the finite pass end (`effective_end` for
    /// linear clips or `loop_end` for one pass of a looping clip), and refuses
    /// unsupported states (enabled Arrangement loop, inactive clip, exhausted
    /// one-shot, play-start past loop end) rather than reusing Arrangement
    /// frame coordinates.
    pub fn capture_session_clip_with_grid(
        project: &Project,
        track: TrackId,
        clip: ClipId,
        origin: hex_engine::SessionMidiOrigin,
        clock_anchor: Option<hex_engine::SessionClockAnchor>,
        current_performance_frame: u64,
        input_grid: hex_project::ResolvedInputGrid,
    ) -> Result<Self, &'static str> {
        Self::capture_session_clip_with_overdub(
            project,
            track,
            clip,
            origin,
            clock_anchor,
            current_performance_frame,
            input_grid,
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn capture_session_clip_with_overdub(
        project: &Project,
        track: TrackId,
        clip: ClipId,
        origin: hex_engine::SessionMidiOrigin,
        clock_anchor: Option<hex_engine::SessionClockAnchor>,
        current_performance_frame: u64,
        input_grid: hex_project::ResolvedInputGrid,
        overdub: bool,
    ) -> Result<Self, &'static str> {
        let owner = project
            .track(track)
            .ok_or("recording track no longer exists")?;
        let instrument = owner
            .instrument()
            .filter(|device| !device.bypassed())
            .ok_or("midi recording requires an enabled instrument")?;
        if project.loop_region().is_some_and(|region| region.enabled()) {
            return Err("console midi recording requires arrangement loop to be off");
        }
        let session_clip = project
            .session_cells()
            .iter()
            .find_map(|cell| {
                (cell.track() == track).then_some(cell.content()).and_then(
                    |content| match content {
                        hex_project::SessionCellContent::Midi(item) if item.id() == clip => {
                            Some(item)
                        }
                        _ => None,
                    },
                )
            })
            .ok_or("midi recording requires an existing console midi clip on the armed track")?;
        if !session_clip.active() {
            return Err("midi recording requires an active console clip");
        }
        let source = session_clip.source();
        let source_start = source.source_start();
        let playback_offset = session_clip.playback_offset();
        let audible_end = source.effective_end();
        let initial_source_raw = source_start
            .raw()
            .checked_add(playback_offset.raw())
            .filter(|pos| *pos < audible_end.raw())
            .ok_or("console midi clip play start is outside its audible source extent")?;
        let current_perf_beat =
            anchored_frame_to_beat(project.tempo_map(), clock_anchor, current_performance_frame)?;
        let current_elapsed = origin
            .elapsed_at(current_perf_beat)
            .ok_or("console midi clip has not started at the current performance clock")?;
        let (anchor_perf_beat, pass_end_perf_beat, anchor_source_beat, pass_source_end) =
            if !source.looping() {
                let pass_duration = audible_end.raw() - initial_source_raw;
                if current_elapsed.raw() >= pass_duration {
                    return Err("console midi clip has already finished its pass");
                }
                let anchor_source_raw = initial_source_raw
                    .checked_add(origin.elapsed_at_anchor.raw())
                    .filter(|pos| *pos < audible_end.raw())
                    .ok_or("console midi clip origin exceeds its audible extent")?;
                let remaining = pass_duration - current_elapsed.raw();
                let pass_end_perf_raw = current_perf_beat
                    .raw()
                    .checked_add(remaining)
                    .ok_or("console midi clip pass end overflow")?;
                (
                    origin.performance_anchor,
                    BeatTime::from_raw(pass_end_perf_raw),
                    BeatTime::from_raw(anchor_source_raw),
                    audible_end,
                )
            } else {
                let loop_start = source.loop_start();
                let loop_end = source.loop_end();
                if loop_start.raw() >= loop_end.raw() || loop_end.raw() > audible_end.raw() {
                    return Err("console midi clip loop range is invalid");
                }
                if initial_source_raw >= loop_end.raw() {
                    return Err("console midi clip play start is past loop end");
                }
                let first_span = loop_end.raw() - initial_source_raw;
                let loop_width = loop_end.raw() - loop_start.raw();
                if current_elapsed.raw() < first_span {
                    let anchor_source_raw = initial_source_raw
                        .checked_add(origin.elapsed_at_anchor.raw())
                        .filter(|pos| *pos < loop_end.raw())
                        .ok_or("console midi clip origin exceeds loop end")?;
                    let remaining = first_span - current_elapsed.raw();
                    let pass_end_perf_raw = current_perf_beat
                        .raw()
                        .checked_add(remaining)
                        .ok_or("console midi clip loop pass end overflow")?;
                    (
                        origin.performance_anchor,
                        BeatTime::from_raw(pass_end_perf_raw),
                        BeatTime::from_raw(anchor_source_raw),
                        loop_end,
                    )
                } else {
                    let after_first = current_elapsed.raw() - first_span;
                    let into_loop = after_first % loop_width;
                    let remaining = loop_width - into_loop;
                    let since_anchor = current_perf_beat.raw() - origin.performance_anchor.raw();
                    let (anchor_perf_raw, anchor_source_raw) = if since_anchor >= into_loop {
                        (current_perf_beat.raw() - into_loop, loop_start.raw())
                    } else {
                        (
                            origin.performance_anchor.raw(),
                            loop_start.raw() + (into_loop - since_anchor),
                        )
                    };
                    let pass_end_perf_raw = current_perf_beat
                        .raw()
                        .checked_add(remaining)
                        .ok_or("console midi clip loop pass end overflow")?;
                    (
                        BeatTime::from_raw(anchor_perf_raw),
                        BeatTime::from_raw(pass_end_perf_raw),
                        BeatTime::from_raw(anchor_source_raw),
                        loop_end,
                    )
                }
            };
        let first_frame =
            anchored_beat_to_frame(project.tempo_map(), clock_anchor, anchor_perf_beat)?;
        let end_frame =
            anchored_beat_to_frame(project.tempo_map(), clock_anchor, pass_end_perf_beat)?;
        if first_frame >= end_frame
            || current_performance_frame < first_frame
            || current_performance_frame >= end_frame
        {
            return Err("console midi clip pass has no valid performance frame window");
        }
        Ok(Self {
            track,
            instrument: instrument.id(),
            sample_rate: project.sample_rate(),
            tempo: project.tempo_map().clone(),
            first_frame,
            end_frame,
            loop_region: None,
            input_grid,
            target: MidiTakeTarget::ExistingSession {
                clip,
                source: session_clip.source_identity(),
                origin,
                clock_anchor,
                source_start,
                playback_offset,
                loop_start: source.loop_start(),
                loop_end: source.loop_end(),
                looping: source.looping(),
                audible_end,
                anchor_perf_beat,
                pass_end_perf_beat,
                anchor_source_beat,
                pass_source_end,
                overdub,
            },
        })
    }
    pub fn capture_route(&self) -> hex_engine::midi_capture::MidiCaptureRoute {
        match &self.target {
            MidiTakeTarget::ExistingSession {
                clip,
                origin,
                clock_anchor,
                ..
            } => hex_engine::midi_capture::MidiCaptureRoute::SessionMidi {
                clip: *clip,
                origin: *origin,
                clock_anchor: *clock_anchor,
            },
            MidiTakeTarget::ExistingClip { .. } | MidiTakeTarget::AutoCreateClip { .. } => {
                hex_engine::midi_capture::MidiCaptureRoute::Arrangement
            }
        }
    }
    pub fn track(&self) -> TrackId {
        self.track
    }
    pub fn clip(&self) -> Option<ClipId> {
        match &self.target {
            MidiTakeTarget::ExistingClip { clip, .. }
            | MidiTakeTarget::ExistingSession { clip, .. } => Some(*clip),
            MidiTakeTarget::AutoCreateClip { .. } => None,
        }
    }
    pub fn instrument(&self) -> DeviceId {
        self.instrument
    }
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }
    pub fn first_frame(&self) -> u64 {
        self.first_frame
    }
    pub fn end_frame(&self) -> u64 {
        self.end_frame
    }
    pub fn loop_region(&self) -> Option<(u64, u64)> {
        self.loop_region
            .map(|region| (region.start(), region.end()))
    }
    pub fn is_open_ended(&self) -> bool {
        matches!(
            self.target,
            MidiTakeTarget::AutoCreateClip { .. }
                | MidiTakeTarget::ExistingClip { extend: true, .. }
        )
    }

    pub(super) fn latest_grid_onset(
        &self,
        clip_start: BeatTime,
        clip_end: u64,
        effective_end_frame: u64,
    ) -> Result<Option<u64>, &'static str> {
        if self.input_grid.is_off() {
            return Ok(None);
        }
        // A nearest landmark at the exclusive edge must leave a valid final
        // output frame. The clip's validated extent guarantees nonzero bounds.
        let latest = self
            .tempo
            .frame_to_beat(effective_end_frame - 1)
            .map_err(|_| "midi input grid cannot project the clip edge")?
            .raw()
            .max(clip_start.raw())
            .min(clip_end - 1);
        Ok(Some(latest))
    }

    pub(super) fn quantize_span(
        &self,
        first: BeatTime,
        last: BeatTime,
        clip_start: BeatTime,
        clip_end: u64,
        effective_end_frame: u64,
        latest: Option<u64>,
    ) -> Result<(BeatTime, BeatTime), &'static str> {
        let Some(latest) = latest else {
            return Ok((first, last));
        };
        let first = first.raw().clamp(clip_start.raw(), clip_end);
        let last = last.raw().clamp(clip_start.raw(), clip_end);
        let duration = last
            .checked_sub(first)
            .filter(|duration| *duration > 0)
            .ok_or("recorded midi note has no positive audible duration")?;
        let snapped = self
            .input_grid
            .snap_beat(&self.tempo, BeatTime::from_raw(first))
            .map_err(|_| "midi input grid cannot project this note")?;
        let start = snapped.raw().clamp(clip_start.raw(), latest);
        let mut end = start
            .checked_add(duration)
            .map_or(clip_end, |end| end.min(clip_end));
        let start_frame = self
            .tempo
            .beat_to_frame(BeatTime::from_raw(start))
            .map_err(|_| "quantized midi onset exceeds frame range")?;
        if self
            .tempo
            .beat_to_frame(BeatTime::from_raw(end))
            .map_err(|_| "quantized midi end exceeds frame range")?
            <= start_frame
        {
            // Moving across a faster tempo seam can shrink a positive musical
            // duration below one frame. Extend only that otherwise invalid gate.
            let next = start_frame
                .checked_add(1)
                .filter(|frame| *frame <= effective_end_frame)
                .ok_or("quantized midi note has no output frame inside the clip")?;
            end = self
                .tempo
                .frame_to_beat(next)
                .map_err(|_| "quantized midi duration cannot be projected")?
                .raw()
                .min(clip_end);
            if end <= start
                || self
                    .tempo
                    .beat_to_frame(BeatTime::from_raw(end))
                    .map_err(|_| "quantized midi end exceeds frame range")?
                    <= start_frame
            {
                return Err("quantized midi note has no positive output duration");
            }
        }
        Ok((BeatTime::from_raw(start), BeatTime::from_raw(end)))
    }

    pub(super) fn validate(&self, project: &Project) -> Result<(), &'static str> {
        let owner = project
            .track(self.track)
            .ok_or("recording track no longer exists")?;
        if owner
            .instrument()
            .is_none_or(|device| device.id() != self.instrument || device.bypassed())
            || project.sample_rate() != self.sample_rate
            || project.tempo_map() != &self.tempo
            || project.loop_region().filter(|region| region.enabled()) != self.loop_region
        {
            return Err("midi recording source or timing changed; retain the take before retrying");
        }
        match &self.target {
            MidiTakeTarget::ExistingClip {
                clip: clip_id,
                source,
                start,
                length,
                source_start,
                playback_offset,
                audible_end,
                extend,
                ..
            } => {
                if *extend {
                    require_unique_target(project, *clip_id)?;
                }
                let clip = owner
                    .midi_clips()
                    .iter()
                    .find(|clip| clip.id() == *clip_id)
                    .ok_or("recording clip no longer exists")?;
                if clip.source_identity() != *source
                    || clip.content_view().is_some()
                    || clip.start() != *start
                    || clip.length() != *length
                    || !clip.active()
                    || clip.looping()
                    || clip.source_start() != *source_start
                    || clip.playback_offset() != *playback_offset
                    || clip.source().effective_end() != *audible_end
                {
                    return Err(
                        "midi recording source or timing changed; retain the take before retrying",
                    );
                }
            }
            MidiTakeTarget::ExistingSession {
                clip: clip_id,
                source,
                source_start,
                playback_offset,
                loop_start,
                loop_end,
                looping,
                audible_end,
                ..
            } => {
                let clip = project
                    .session_cells()
                    .iter()
                    .find_map(|cell| {
                        (cell.track() == self.track)
                            .then_some(cell.content())
                            .and_then(|content| match content {
                                hex_project::SessionCellContent::Midi(item)
                                    if item.id() == *clip_id =>
                                {
                                    Some(item)
                                }
                                _ => None,
                            })
                    })
                    .ok_or("recording console clip no longer exists")?;
                if clip.source_identity() != *source
                    || !clip.active()
                    || clip.source().source_start() != *source_start
                    || clip.playback_offset() != *playback_offset
                    || clip.source().loop_start() != *loop_start
                    || clip.source().loop_end() != *loop_end
                    || clip.source().looping() != *looping
                    || clip.source().effective_end() != *audible_end
                {
                    return Err(
                        "midi recording source or timing changed; retain the take before retrying",
                    );
                }
            }
            MidiTakeTarget::AutoCreateClip { .. } => {}
        }
        Ok(())
    }
}
