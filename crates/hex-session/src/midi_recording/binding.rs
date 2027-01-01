//! Canonical target binding, loop/quantization capture, and validation for MIDI takes.

use super::*;

/// Complete inputs for [`MidiTakeBinding::capture_session_clip_with`].
pub struct SessionClipCapture<'a> {
    pub project: &'a Project,
    pub track: TrackId,
    pub clip: ClipId,
    pub origin: hex_engine::SessionMidiOrigin,
    pub clock_anchor: Option<hex_engine::SessionClockAnchor>,
    pub current_performance_frame: u64,
    pub input_grid: hex_project::ResolvedInputGrid,
    pub overdub: bool,
}

// Track recording chooses a clip by position, without explicit permission
// to edit the other placements of a shared source.
fn require_unique_target(project: &Project, clip: ClipId) -> Result<(), &'static str> {
    if project.clip_alias(clip).is_some() {
        return Err("midi recording overlaps a linked clip · make it unique and retry");
    }
    Ok(())
}

fn require_empty_cell(
    project: &Project,
    track: TrackId,
    scene: SceneId,
) -> Result<(), &'static str> {
    if !project.scenes().iter().any(|item| item.id() == scene) {
        return Err("recording scene no longer exists");
    }
    if project.session_cell(track, scene).is_some() {
        return Err("midi recording requires an empty console cell");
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
            loop_region: project.loop_region(),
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
        let loop_region = project.loop_region().filter(|region| region.enabled());
        // Track recording can wrap before this placement. Explicit clip
        // recording remains confined to the selected clip's extent.
        let first_frame = if extend {
            loop_region.map_or(first_frame, |region| first_frame.min(region.start()))
        } else {
            first_frame
        };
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
            loop_region: project.loop_region(),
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
    /// inactive clips, exhausted passes and repeated tempo changes that
    /// cannot be represented by the project's single performance map.
    pub fn capture_session_clip_with_grid(
        project: &Project,
        track: TrackId,
        clip: ClipId,
        origin: hex_engine::SessionMidiOrigin,
        clock_anchor: Option<hex_engine::SessionClockAnchor>,
        current_performance_frame: u64,
        input_grid: hex_project::ResolvedInputGrid,
    ) -> Result<Self, &'static str> {
        Self::capture_session_clip_with(SessionClipCapture {
            project,
            track,
            clip,
            origin,
            clock_anchor,
            current_performance_frame,
            input_grid,
            overdub: true,
        })
    }

    /// Capture one finite Console (Session) MIDI clip recording binding with
    /// explicit overdub/overwrite semantics.
    pub fn capture_session_clip_with(
        capture: SessionClipCapture<'_>,
    ) -> Result<Self, &'static str> {
        let SessionClipCapture {
            project,
            track,
            clip,
            origin,
            clock_anchor,
            current_performance_frame,
            input_grid,
            overdub,
        } = capture;
        let owner = project
            .track(track)
            .ok_or("recording track no longer exists")?;
        let instrument = owner
            .instrument()
            .filter(|device| !device.bypassed())
            .ok_or("midi recording requires an enabled instrument")?;
        require_console_clock(project)?;
        let (session_clip, scene) = project
            .session_cells()
            .iter()
            .find_map(|cell| {
                (cell.track() == track).then_some(cell.content()).and_then(
                    |content| match content {
                        hex_project::SessionCellContent::Midi(item) if item.id() == clip => {
                            Some((item, cell.scene()))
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
                scene,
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
    /// Bind an open-ended take for the empty Console cell at `track` and `scene`.
    /// It runs on the performance clock, so the Arrangement loop does not matter.
    pub fn capture_session_cell(
        project: &Project,
        track: TrackId,
        scene: SceneId,
        clock_anchor: Option<hex_engine::SessionClockAnchor>,
        performance_frame: u64,
        input_grid: hex_project::ResolvedInputGrid,
    ) -> Result<Self, &'static str> {
        let instrument = project
            .track(track)
            .ok_or("recording track no longer exists")?
            .instrument()
            .filter(|device| !device.bypassed())
            .ok_or("midi recording requires an enabled instrument")?;
        require_empty_cell(project, track, scene)?;
        let tempo = project.tempo_map();
        require_console_clock(project)?;
        let now = anchored_frame_to_beat(tempo, clock_anchor, performance_frame)?;
        // Start on the beat line, so the loop keeps its place in the bar. The
        // clock may not reach back that far right after a tempo change.
        let floor = BeatTime::from_raw(now.raw() - now.raw() % BeatTime::ONE.raw());
        let (start, first_frame) = anchored_beat_to_frame(tempo, clock_anchor, floor)
            .map_or((now, performance_frame), |frame| {
                (floor, frame.min(performance_frame))
            });
        Ok(Self {
            track,
            instrument: instrument.id(),
            sample_rate: project.sample_rate(),
            tempo: tempo.clone(),
            first_frame,
            end_frame: hex_engine::midi_capture::OPEN_ENDED_CAPTURE_END_FRAME,
            loop_region: None,
            input_grid,
            target: MidiTakeTarget::NewSession {
                scene,
                cuts: Vec::new(),
                scheduled_end: None,
                clock_anchor,
                start,
            },
        })
    }

    /// Unquantized source frames and the exclusive edge of the clip display.
    /// Use the same beat anchors as the edit. A held key ends at its attack
    /// pass's edge, while a new onset on that frame belongs to the next pass.
    pub fn overdub_preview(&self, first: u64, last: u64) -> Option<(std::ops::Range<u64>, u64)> {
        let MidiTakeTarget::ExistingSession {
            clock_anchor,
            loop_start,
            loop_end,
            anchor_perf_beat,
            anchor_source_beat,
            pass_end_perf_beat,
            looping: true,
            overdub: true,
            ..
        } = &self.target
        else {
            return None;
        };
        let beat = |frame| {
            anchored_frame_to_beat(&self.tempo, *clock_anchor, frame)
                .ok()
                .map(BeatTime::raw)
        };
        let at = beat(first)?;
        let (origin, source) = if first < self.end_frame {
            (anchor_perf_beat.raw(), anchor_source_beat.raw())
        } else {
            let width = loop_end.raw().checked_sub(loop_start.raw())?;
            let elapsed = at.saturating_sub(pass_end_perf_beat.raw());
            let mut start = pass_end_perf_beat
                .raw()
                .checked_add(elapsed.checked_div(width)? * width)?;
            // A rounded frame can land just before its exact beat.
            if let Some(next) = start.checked_add(width)
                && anchored_beat_to_frame(&self.tempo, *clock_anchor, BeatTime::from_raw(next))
                    .is_ok_and(|edge| first >= edge)
            {
                start = next;
            }
            (start, loop_start.raw())
        };
        let frame = |pos| self.tempo.beat_to_frame(BeatTime::from_raw(pos)).ok();
        let limit = frame(loop_end.raw())?;
        let start =
            frame(source.checked_add(at.saturating_sub(origin))?)?.min(limit.saturating_sub(1));
        let end = frame(
            source
                .checked_add(beat(last)?.saturating_sub(origin))?
                .min(loop_end.raw()),
        )?;
        Some((start..end.max(start.saturating_add(1)).min(limit), limit))
    }

    /// Reserve live playback on the same clock and frozen input grid as
    /// the editor. Only an empty cell or a looping overdub can use this.
    pub fn prepare_console_replay(
        &self,
    ) -> Result<hex_engine::midi_capture::replay::Replay, &'static str> {
        use hex_engine::midi_capture::replay::{MAX_PASSES, OverdubLoop, Replay};
        let (anchor, span) = match &self.target {
            MidiTakeTarget::NewSession { clock_anchor, .. } => (*clock_anchor, None),
            MidiTakeTarget::ExistingSession {
                clock_anchor,
                loop_start,
                loop_end,
                anchor_perf_beat,
                anchor_source_beat,
                looping: true,
                overdub: true,
                ..
            } => (
                *clock_anchor,
                Some(OverdubLoop {
                    performance: *anchor_perf_beat,
                    source: *anchor_source_beat,
                    loop_start: *loop_start,
                    loop_end: *loop_end,
                    passes: MAX_PASSES,
                }),
            ),
            _ => return Err("midi take does not target a recordable console loop"),
        };
        let replay = Replay::prepare(self.tempo.clone(), anchor, self.input_grid.clone())
            .map_err(|_| "could not reserve console midi events")?;
        match span {
            Some(span) => replay
                .with_overdub(span)
                .map_err(|_| "could not prepare console overdub passes"),
            None => Ok(replay),
        }
    }

    /// Replace the provisional input binding with the exact half-open
    /// start acknowledged after graph and input preparation.
    pub fn set_session_start(&mut self, frame: u64, beat: BeatTime) -> Result<(), &'static str> {
        let MidiTakeTarget::NewSession {
            start,
            scheduled_end,
            cuts,
            clock_anchor,
            ..
        } = &mut self.target
        else {
            return Err("midi take does not target an empty console cell");
        };
        if !cuts.is_empty()
            || scheduled_end.is_some()
            || frame < self.first_frame
            || frame >= self.end_frame
            || anchored_beat_to_frame(&self.tempo, *clock_anchor, beat)?.abs_diff(frame) > 1
        {
            return Err("console punch does not match the capture clock");
        }
        *start = beat;
        self.first_frame = frame;
        Ok(())
    }

    /// Advance to a scene on the original input track after a confirmed cut.
    /// Keep the original clock and first frame for the continuous input stream.
    pub fn advance_session_cell(
        &mut self,
        scene: SceneId,
        frame: u64,
        beat: BeatTime,
    ) -> Result<(), &'static str> {
        self.append_cut(ConsoleMidiCut {
            track: self.track,
            instrument: self.instrument,
            scene,
            frame,
            beat,
        })
    }

    /// Keep the input clock pinned while recording the next confirmed interval
    /// onto another armed instrument. Verify its identity again at commit.
    pub fn advance_session_destination(
        &mut self,
        project: &Project,
        track: TrackId,
        scene: SceneId,
        frame: u64,
        beat: BeatTime,
    ) -> Result<(), &'static str> {
        require_empty_cell(project, track, scene)?;
        let instrument = project
            .track(track)
            .and_then(|t| t.instrument())
            .filter(|device| !device.bypassed())
            .ok_or("choose a track with an active instrument")?
            .id();
        self.append_cut(ConsoleMidiCut {
            track,
            instrument,
            scene,
            frame,
            beat,
        })
    }

    fn append_cut(&mut self, cut: ConsoleMidiCut) -> Result<(), &'static str> {
        let ConsoleMidiCut {
            track,
            scene,
            frame,
            beat,
            ..
        } = cut;
        let MidiTakeTarget::NewSession {
            scene: first,
            start,
            cuts,
            scheduled_end,
            clock_anchor,
        } = &mut self.target
        else {
            return Err("midi take does not target an empty console cell");
        };
        let (previous_frame, previous_beat) = cuts
            .last()
            .map_or((self.first_frame, *start), |cut| (cut.frame, cut.beat));
        if frame <= previous_frame
            || beat <= previous_beat
            || scheduled_end.is_some_and(|end| beat >= end)
            || anchored_beat_to_frame(&self.tempo, *clock_anchor, beat)? != frame
        {
            return Err("console recording cut does not match the performance clock");
        }
        if cuts.len() >= hex_project::MAX_SCENES - 1
            || (self.track, *first) == (track, scene)
            || cuts.iter().any(|c| (c.track, c.scene) == (track, scene))
        {
            return Err("console recording destination already reserved");
        }
        cuts.try_reserve(1)
            .map_err(|_| "could not reserve another midi cell")?;
        cuts.push(cut);
        Ok(())
    }

    /// Preserve the callback's exact global launch position, including triplets.
    /// The capture binding itself stays open until the delivery is confirmed.
    pub fn set_session_end(&mut self, end: BeatTime) -> Result<(), &'static str> {
        let MidiTakeTarget::NewSession {
            start,
            cuts,
            scheduled_end,
            ..
        } = &mut self.target
        else {
            return Err("midi take does not target an empty console cell");
        };
        if end <= cuts.last().map_or(*start, |cut| cut.beat) {
            return Err("recorded clip must have positive length");
        }
        *scheduled_end = Some(end);
        Ok(())
    }

    /// The current Console cell, including the last confirmed switch.
    pub fn new_session_cell(&self) -> Option<(TrackId, SceneId)> {
        match &self.target {
            MidiTakeTarget::NewSession { scene, cuts, .. } => Some(
                cuts.last()
                    .map_or((self.track, *scene), |cut| (cut.track, cut.scene)),
            ),
            _ => None,
        }
    }

    /// The same Console cell take, punched in at a later point. Preparing the
    /// input can replace the audio revision and with it the clock anchor.
    pub fn repunch_session_cell(
        &self,
        project: &Project,
        clock_anchor: Option<hex_engine::SessionClockAnchor>,
        performance_frame: u64,
    ) -> Result<Self, &'static str> {
        if matches!(&self.target, MidiTakeTarget::NewSession { cuts, .. } if !cuts.is_empty()) {
            return Err("cannot repunch a run of recorded cells");
        }
        let (track, scene) = self
            .new_session_cell()
            .ok_or("midi take does not target an empty console cell")?;
        self.validate(project)?;
        Self::capture_session_cell(
            project,
            track,
            scene,
            clock_anchor,
            performance_frame,
            self.input_grid.clone(),
        )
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
            MidiTakeTarget::NewSession { clock_anchor, .. } => {
                hex_engine::midi_capture::MidiCaptureRoute::SessionCell {
                    clock_anchor: *clock_anchor,
                }
            }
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
            MidiTakeTarget::AutoCreateClip { .. } | MidiTakeTarget::NewSession { .. } => None,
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
            .filter(|region| region.enabled())
            .map(|region| (region.start(), region.end()))
    }
    /// Bounds fixed at arm time, including a loop initially switched off.
    pub fn loop_bounds(&self) -> Option<(u64, u64)> {
        self.loop_region
            .map(|region| (region.start(), region.end()))
    }
    /// Only the enabled flag of a saved region may change during capture.
    /// A finite Console pass has its own unwrapped performance window.
    pub fn permits_loop_toggle(&self) -> bool {
        match self.target {
            MidiTakeTarget::ExistingSession { .. } => self.tempo.points().len() == 1,
            _ => self.is_open_ended() && self.loop_bounds().is_some(),
        }
    }

    pub fn is_open_ended(&self) -> bool {
        matches!(
            self.target,
            MidiTakeTarget::AutoCreateClip { .. }
                | MidiTakeTarget::NewSession { .. }
                | MidiTakeTarget::ExistingClip { extend: true, .. }
        )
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
            || match self.target {
                MidiTakeTarget::ExistingSession { .. } | MidiTakeTarget::NewSession { .. } => {
                    require_console_clock(project).is_err()
                }
                // Open-ended track takes follow transport on/off changes.
                // A fixed clip pass keeps its exact original timing contract.
                _ if self.is_open_ended() => {
                    project.loop_region().map(|r| (r.start(), r.end())) != self.loop_bounds()
                }
                _ => project.loop_region() != self.loop_region,
            }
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
                scene,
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
                        (cell.track() == self.track && cell.scene() == *scene)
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
            MidiTakeTarget::NewSession { scene, cuts, .. } => {
                require_empty_cell(project, self.track, *scene)?;
                for cut in cuts {
                    if project
                        .track(cut.track)
                        .and_then(|t| t.instrument())
                        .is_none_or(|d| d.bypassed() || d.id() != cut.instrument)
                    {
                        return Err("a recorded instrument changed before the take could be saved");
                    }
                    require_empty_cell(project, cut.track, cut.scene)?;
                }
            }
            MidiTakeTarget::AutoCreateClip { .. } => {}
        }
        Ok(())
    }
}

// A loop repeats tempo changes on the performance clock. The project
// tempo map alone cannot describe that periodic conversion.
fn require_console_clock(project: &Project) -> Result<(), &'static str> {
    if project.tempo_map().points().len() > 1 && project.loop_region().is_some_and(|r| r.enabled())
    {
        Err("turn the arrangement loop off to record with tempo changes")
    } else {
        Ok(())
    }
}
