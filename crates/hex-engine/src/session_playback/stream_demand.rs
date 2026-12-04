//! Pure next-chunk planning adapted from published177 8d444c06.
//! No route application, owner handoff, transport commit or DSP work.
use super::*;
use crate::{Invalid, StreamChunkWindow, StreamResourceExtent, compile::PreparedAudioSource};

pub(super) struct HandoffDemand<'a> {
    pub ordinary: bool,
    pub maximum_frames: usize,
    pub playing: Option<bool>,
    pub visit: &'a mut dyn FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    pub window: Option<StreamChunkWindow>,
}

/// Pure stream-demand query coordinates for one chunk planning pass.
#[derive(Clone, Copy)]
pub(super) struct StreamChunkQuery<'a> {
    pub(super) routes: &'a [TrackRoute],
    pub(super) performance_frame: u64,
    pub(super) arrangement_frame: u64,
    pub(super) route_generation: u64,
    pub(super) loop_pass: u64,
    pub(super) playing: bool,
    pub(super) maximum_frames: usize,
}

#[derive(Clone, Copy)]
struct HandoffPreviewSpec<'a> {
    maximum_frames: usize,
    playing: Option<bool>,
    ordinary: bool,
    fenced_restart: bool,
    continuation: Option<&'a hex_lattice::ForeignConfigurationContinuation<'a>>,
    anchor: Option<&'a handoff::PreparedTempoAnchor>,
}

/// The history that will own the planned render frontier. A seek and a fresh
/// compensation epoch start empty; a copy/swap handoff reads the donor history.
#[derive(Clone, Copy)]
pub(super) enum ScalarOriginHistory<'a> {
    Current(&'a SessionPlayback),
    Empty,
}

impl SessionPlayback {
    /// Plan the first running chunk after a confirmed insert. A nonzero
    /// offset speculates at the end of the fade, with no scheduled route
    /// changes allowed. The callback must repeat this at the actual held cut
    /// because DSP history can evolve during the fade.
    pub(crate) fn preview_stream_device_insert(
        &mut self,
        previous: &mut Self,
        fade_remaining: u32,
        maximum_frames: usize,
        ordinary: bool,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<StreamChunkWindow, SessionPlaybackError> {
        if self.linear_arrangement_export
            || previous.linear_arrangement_export
            || self.current_sampler_console
            || previous.current_sampler_console
            || self.midi_capture_active()
            || previous.midi_capture_active()
            || (!ordinary
                && (!self.supports_closed_stream_demand()
                    || !previous.supports_closed_stream_demand()))
            || previous.clocks.playing != (fade_remaining != 0)
            || previous
                .route_state
                .routes
                .iter()
                .any(|route| route.pending.is_some())
        {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        self.require_fresh_candidate()?;
        let performance = previous
            .clocks
            .performance_frame
            .checked_add(u64::from(fade_remaining))
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        let (arrangement, pass) = previous
            .project_stream_arrangement(performance)
            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
        // Only scalar coordinates are projected. The shared planner's demand
        // branch may use scratch but commits no render history or route.
        let checkpoint = (
            previous.clocks.performance_frame,
            previous.clocks.arrangement_frame,
            previous.clocks.arrangement_loop_pass,
            previous.clocks.playing,
        );
        (
            previous.clocks.performance_frame,
            previous.clocks.arrangement_frame,
            previous.clocks.arrangement_loop_pass,
            previous.clocks.playing,
        ) = (performance, arrangement, pass, false);
        let mut demand = HandoffDemand {
            ordinary,
            maximum_frames,
            playing: Some(true),
            visit,
            window: None,
        };
        let plan = self.inherit_state_at_device_insert_cut(previous, None, Some(&mut demand));
        (
            previous.clocks.performance_frame,
            previous.clocks.arrangement_frame,
            previous.clocks.arrangement_loop_pass,
            previous.clocks.playing,
        ) = checkpoint;
        plan?;
        demand
            .window
            .ok_or(SessionPlaybackError::ArithmeticOverflow)
    }

    /// This is derived from the retained runtime graph, not a caller-declared
    /// readiness mode. Serial Main-only latency reads the ordinary source
    /// frontier for Arrangement and Session audio. Flat audio-only tracks and
    /// grouped audio, track feeds and Return feeds may use upstream
    /// compensation with closed native effects. Flat Track, Main and Return
    /// routes also admit bound effect nodes: their sends, feeds and bridge
    /// latency carry already rendered PCM, while pages are read at the local
    /// source frontier. Root separately owns and validates the actual endpoint.
    pub(super) fn supports_closed_stream_demand(&self) -> bool {
        self.computer_keyboard.is_none()
            && self.compensation.as_ref().is_none_or(|runtime| {
                let graph = &runtime.graph;
                let independent = graph.independent_main_routes();
                if graph.supports_closed_group_stream()
                    || (independent
                        && !graph.needs_upstream_frame_routing()
                        && self.revision.session().audio_clips().is_empty())
                {
                    return true;
                }
                let returns = graph.supports_closed_compensated_audio_returns();
                let flat_alignment = independent
                    && graph
                        .tracks
                        .iter()
                        .enumerate()
                        .all(|(index, _)| graph.resident_main_alignment(index).is_some());
                if !(returns
                    || flat_alignment
                    || graph.supports_closed_compensated_audio_groups()
                    || graph.supports_closed_compensated_track_feeds())
                {
                    return false;
                }
                let arrangement = self.revision.arrangement();
                let bound_effects = flat_alignment || (returns && !graph.has_group_outputs());
                self.revision.session().midi_clips().is_empty()
                    && arrangement.tracks().iter().all(|track| {
                        track.instrument_id.is_none()
                            && track.instrument.is_none()
                            && track.foreign_instrument.is_none()
                            && track.midi_source_index.is_none()
                    })
                    && arrangement
                        .tracks()
                        .iter()
                        .flat_map(|track| track.device_chain.iter())
                        .chain(
                            arrangement
                                .return_buses()
                                .iter()
                                .flat_map(|bus| bus.device_chain.iter()),
                        )
                        .chain(arrangement.main_device_chain.iter())
                        .all(|device| match &device.definition {
                            Some(hex_lattice::PreparedProcessorFactory::Foreign(effect)) => {
                                bound_effects
                                    && !effect.is_instrument_profile()
                                    && effect.binding().is_some()
                            }
                            _ => crate::native_effect_storage::is_closed_type(device.device_type),
                        })
            })
    }

    /// Repeat the actual handoff's pure planning and enumerate its next chunk.
    /// Does not consume candidate admission or transfer any owner. A later
    /// commit must revalidate against the actual current predecessor.
    pub fn preview_stream_handoff(
        &mut self,
        previous: &mut Self,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<StreamChunkWindow, SessionPlaybackError> {
        self.preview_stream_handoff_with_scope(previous, maximum_frames, playing, visit, false)
    }

    /// Preview the next stream chunk and the handoff selected for this exact
    /// predecessor. The report is observational: the eventual handoff must
    /// revalidate after any intervening transport, route, or source change.
    pub fn preview_stream_handoff_with_report(
        &mut self,
        previous: &mut Self,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<(StreamChunkWindow, SessionHandoffReport), SessionPlaybackError> {
        self.preview_stream_handoff_with_policy_and_report(
            previous,
            maximum_frames,
            playing,
            visit,
            false,
            false,
        )
    }
    pub(crate) fn preview_stream_handoff_with_scope(
        &mut self,
        previous: &mut Self,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
        ordinary: bool,
    ) -> Result<StreamChunkWindow, SessionPlaybackError> {
        self.preview_stream_handoff_with_policy(
            previous,
            maximum_frames,
            playing,
            visit,
            ordinary,
            false,
        )
    }

    pub(crate) fn preview_stream_handoff_with_policy(
        &mut self,
        previous: &mut Self,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
        ordinary: bool,
        fenced_restart: bool,
    ) -> Result<StreamChunkWindow, SessionPlaybackError> {
        self.preview_stream_handoff_with_policy_and_report(
            previous,
            maximum_frames,
            playing,
            visit,
            ordinary,
            fenced_restart,
        )
        .map(|(window, _)| window)
    }

    pub(crate) fn preview_stream_handoff_with_policy_and_report(
        &mut self,
        previous: &mut Self,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
        ordinary: bool,
        fenced_restart: bool,
    ) -> Result<(StreamChunkWindow, SessionHandoffReport), SessionPlaybackError> {
        self.preview_stream_handoff_with_continuation_and_report(
            previous,
            maximum_frames,
            playing,
            visit,
            ordinary,
            fenced_restart,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn preview_stream_handoff_with_continuation_and_report(
        &mut self,
        previous: &mut Self,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
        ordinary: bool,
        fenced_restart: bool,
        continuation: Option<&hex_lattice::ForeignConfigurationContinuation<'_>>,
    ) -> Result<(StreamChunkWindow, SessionHandoffReport), SessionPlaybackError> {
        self.preview_stream_handoff_plan(
            previous,
            HandoffPreviewSpec {
                maximum_frames,
                playing,
                ordinary,
                fenced_restart,
                continuation,
                anchor: None,
            },
            visit,
        )
    }

    pub(crate) fn preview_tempo_cut(
        &mut self,
        previous: &mut Self,
        maximum_frames: usize,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
        anchor: &handoff::PreparedTempoAnchor,
        claimed: Option<handoff::ClaimedTempoPair>,
    ) -> Result<StreamChunkWindow, SessionPlaybackError> {
        self.validate_tempo_cut(previous, anchor, claimed)?;
        self.preview_stream_handoff_plan(
            previous,
            HandoffPreviewSpec {
                maximum_frames,
                playing: None,
                ordinary: claimed.is_none(),
                fenced_restart: false,
                continuation: None,
                anchor: Some(anchor),
            },
            visit,
        )
        .map(|(window, _)| window)
    }

    fn preview_stream_handoff_plan(
        &mut self,
        previous: &mut Self,
        spec: HandoffPreviewSpec<'_>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<(StreamChunkWindow, SessionHandoffReport), SessionPlaybackError> {
        let HandoffPreviewSpec {
            maximum_frames,
            playing,
            ordinary,
            fenced_restart,
            continuation,
            anchor,
        } = spec;
        if self.linear_arrangement_export
            || previous.linear_arrangement_export
            || (!ordinary
                && (!self.supports_closed_stream_demand()
                    || !previous.supports_closed_stream_demand()))
        {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        self.require_fresh_candidate()?;
        let mut demand = HandoffDemand {
            ordinary,
            maximum_frames,
            playing,
            visit,
            window: None,
        };
        let report = self
            .inherit_state_planned_with_anchor(
                previous,
                None,
                Some(&mut demand),
                true,
                fenced_restart,
                continuation,
                anchor,
                false,
            )
            .map_err(|error| {
                // Keep a draining endpoint retryable. A frozen predecessor
                // cannot clear ownership without a new transport action.
                if error == SessionPlaybackError::ForeignTailSourceBusy
                    && previous.renders_no_device_chains()
                {
                    SessionPlaybackError::ForeignTailSourcePaused
                } else {
                    error
                }
            })?;
        let window = demand
            .window
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        Ok((window, report))
    }

    /// Enumerate the next chunk's streamed page coverage without mutation.
    /// Visitors borrow metadata only and must use preallocated storage on audio.
    /// A visitor refusal leaves this runtime unchanged; partial visitor storage
    /// is speculative and must be discarded. Paused/empty demand has width zero.
    /// Linear offline runtimes include compensated paths; interactive closed
    /// demand retains its existing restricted admission.
    pub fn visit_next_stream_chunk(
        &self,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<StreamChunkWindow, Invalid> {
        self.visit_stream_chunk_in_scope(
            self.linear_arrangement_export,
            StreamChunkQuery {
                routes: &self.route_state.routes,
                performance_frame: self.clocks.performance_frame,
                arrangement_frame: self.clocks.arrangement_frame,
                route_generation: self.route_state.generation,
                loop_pass: self.clocks.arrangement_loop_pass,
                playing: playing.unwrap_or(self.clocks.playing),
                maximum_frames,
            },
            visit,
        )
    }

    pub(super) fn visit_stream_chunk_in_scope(
        &self,
        ordinary: bool,
        query: StreamChunkQuery<'_>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<StreamChunkWindow, Invalid> {
        self.visit_stream_chunk_with_history(
            ordinary,
            query,
            visit,
            ScalarOriginHistory::Current(self),
        )
    }

    pub(super) fn visit_stream_chunk_with_history(
        &self,
        ordinary: bool,
        query: StreamChunkQuery<'_>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
        history: ScalarOriginHistory<'_>,
    ) -> Result<StreamChunkWindow, Invalid> {
        if !ordinary && !self.supports_closed_stream_demand() {
            return Err(Invalid("stream demand requires a closed audio runtime"));
        }
        self.visit_stream_chunk_sources_with_history(query, visit, history)
    }
    /// Ordinary prepared playback retains its existing keyboard and compensated
    /// render owners. Paused monitoring reads no clip pages. Running playback
    /// reports a bounded source window while compensated routing remains per-frame.
    /// Control consumers may inspect the same exact ordinary source quantum.
    /// This pure metadata visit establishes no native page/readiness authority.
    pub fn visit_ordinary_stream_chunk(
        &self,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<StreamChunkWindow, Invalid> {
        self.visit_stream_chunk_sources_at(
            StreamChunkQuery {
                routes: &self.route_state.routes,
                performance_frame: self.clocks.performance_frame,
                arrangement_frame: self.clocks.arrangement_frame,
                route_generation: self.route_state.generation,
                loop_pass: self.clocks.arrangement_loop_pass,
                playing: playing.unwrap_or(self.clocks.playing),
                maximum_frames,
            },
            visit,
        )
    }
    pub(super) fn visit_stream_chunk_sources_at(
        &self,
        query: StreamChunkQuery<'_>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<StreamChunkWindow, Invalid> {
        self.visit_stream_chunk_sources_with_history(
            query,
            visit,
            ScalarOriginHistory::Current(self),
        )
    }

    fn visit_stream_chunk_sources_with_history(
        &self,
        query: StreamChunkQuery<'_>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
        history: ScalarOriginHistory<'_>,
    ) -> Result<StreamChunkWindow, Invalid> {
        let StreamChunkQuery {
            routes,
            performance_frame,
            arrangement_frame,
            route_generation,
            loop_pass,
            playing,
            maximum_frames,
        } = query;
        let mut window = StreamChunkWindow {
            performance_frame,
            arrangement_frame,
            route_generation,
            frames: if playing { maximum_frames.min(256) } else { 0 },
        };
        if window.frames == 0 {
            return Ok(window);
        }
        let region = self.active_loop_region_at(arrangement_frame);
        if let Some(region) = region {
            (window.arrangement_frame, _) =
                render::normalize_loop_cursor(window.arrangement_frame, region, loop_pass)
                    .map_err(|error| Invalid(error.diagnostic_message()))?;
            let until = if window.arrangement_frame < region.start() {
                region.start() - window.arrangement_frame
            } else {
                region.end() - window.arrangement_frame
            };
            window.frames = window
                .frames
                .min(usize::try_from(until).unwrap_or(usize::MAX));
        }
        if let Some(next) = routes
            .iter()
            .filter_map(|route| route.pending)
            .filter(|pending| pending.frame > performance_frame)
            .map(|pending| pending.frame)
            .min()
        {
            window.frames = window
                .frames
                .min(usize::try_from(next - performance_frame).unwrap_or(usize::MAX));
        }
        performance_frame
            .checked_add(window.frames as u64)
            .ok_or(Invalid("stream demand performance clock overflow"))?;
        window
            .arrangement_frame
            .checked_add(window.frames as u64)
            .ok_or(Invalid("stream demand arrangement clock overflow"))?;
        let raw_audio = self
            .compensation
            .as_ref()
            .is_some_and(|runtime| runtime.graph.needs_upstream_frame_routing());
        for (index, route) in routes.iter().enumerate() {
            // The per-frame audio stage exits before reading either Arrangement
            // or Session pages when this retained track disables local content.
            if raw_audio
                && !self
                    .revision
                    .arrangement()
                    .tracks()
                    .get(index)
                    .ok_or(Invalid("stream demand track missing"))?
                    .audio_content_enabled()
            {
                continue;
            }
            let owner = if let Some(pending) = route
                .pending
                .filter(|pending| pending.frame <= performance_frame)
            {
                let next = self
                    .owner_for_target(
                        pending.target,
                        pending.beat,
                        performance_frame,
                        pending.note_chase,
                    )
                    .map_err(|error| Invalid(error.diagnostic_message()))?;
                // The owner left at this frame fades out over the window.
                if let RouteOwner::SessionAudio { clip, launch_frame } = route.owner
                    && next != route.owner
                {
                    let fade = usize::try_from(self.audio_release_fade()).unwrap_or(usize::MAX);
                    self.visit_session_audio_demand(
                        clip,
                        launch_frame,
                        performance_frame,
                        window.frames.min(fade),
                        visit,
                    )?;
                }
                next
            } else {
                route.owner
            };
            if let Some(release) = route
                .audio_release
                .filter(|release| release.active_at(performance_frame))
            {
                let remaining =
                    usize::try_from(release.end_frame() - performance_frame).unwrap_or(usize::MAX);
                self.visit_session_audio_demand(
                    release.clip,
                    release.launch_frame,
                    performance_frame,
                    window.frames.min(remaining),
                    visit,
                )?;
            }
            match owner {
                RouteOwner::Arrangement => {
                    let track = self
                        .revision
                        .arrangement()
                        .tracks()
                        .get(index)
                        .ok_or(Invalid("stream demand track missing"))?;
                    if self.arrangement_track_demands_audio(index, track, raw_audio) {
                        track.visit_stream_demand(
                            window.arrangement_frame,
                            window.frames,
                            &mut |extent| visit(extent.into()),
                        )?;
                    }
                }
                RouteOwner::SessionAudio { clip, launch_frame } => {
                    self.visit_session_audio_demand(
                        clip,
                        launch_frame,
                        performance_frame,
                        window.frames,
                        visit,
                    )?;
                }
                RouteOwner::Session { .. } | RouteOwner::Silence => {}
            }
        }
        for binding in self
            .revision
            .scalar_automation
            .as_deref()
            .unwrap_or_default()
        {
            let delay = binding.arrival_frames;
            if delay == 0 {
                crate::stream_demand::visit_scalar_page_range(
                    &binding.request.source,
                    window.arrangement_frame,
                    window.frames,
                    &mut *visit,
                )?;
                continue;
            }
            let (owner, lead) = match history {
                ScalarOriginHistory::Current(owner) => (
                    Some(owner),
                    performance_frame
                        .checked_sub(owner.clocks.performance_frame)
                        .ok_or(Invalid("scalar origin frontier is after demand"))?,
                ),
                ScalarOriginHistory::Empty => (None, 0),
            };
            crate::scalar_automation::visit_origin_runs(
                window.frames,
                |offset| {
                    let position = lead
                        .checked_add(offset as u64)
                        .ok_or(Invalid("scalar origin offset overflow"))?;
                    let history = owner
                        .and_then(|owner| owner.compensation.as_ref())
                        .map(|compensation| &compensation.delays);
                    crate::compensation::CompensationRuntime::preview_stage_frame(
                        history,
                        delay,
                        position,
                        |source| {
                            if source >= lead {
                                return window
                                    .arrangement_frame
                                    .checked_add(source - lead)
                                    .map(Some)
                                    .ok_or(Invalid("scalar origin frame overflow"));
                            }
                            let owner =
                                owner.ok_or(Invalid("scalar projection owner is unavailable"))?;
                            let projected = owner
                                .clocks
                                .performance_frame
                                .checked_add(source)
                                .ok_or(Invalid("scalar origin performance overflow"))?;
                            Ok(Some(owner.project_stream_arrangement(projected)?.0))
                        },
                    )
                },
                |_, frame, len| {
                    crate::stream_demand::visit_scalar_page_range(
                        &binding.request.source,
                        frame,
                        len,
                        &mut *visit,
                    )
                },
            )?;
        }
        Ok(window)
    }

    /// Pages one streamed Session audio clip reads for `frames` frames from
    /// `performance_frame` on its launch clock. Resident and inactive clips
    /// demand nothing.
    fn visit_session_audio_demand(
        &self,
        clip: ClipId,
        launch_frame: u64,
        performance_frame: u64,
        frames: usize,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<(), Invalid> {
        let clip = self
            .revision
            .session()
            .audio_clip(clip)
            .ok_or(Invalid("stream demand clip missing"))?;
        if !clip.active {
            return Ok(());
        }
        let PreparedAudioSource::Streamed(source) = clip.source() else {
            return Ok(());
        };
        let Some(elapsed) = performance_frame.checked_sub(launch_frame) else {
            return Ok(());
        };
        let Some(start) = clip.source_frame(elapsed) else {
            return Ok(());
        };
        let count = frames.min(usize::try_from(clip.playback_end() - start).unwrap_or(usize::MAX));
        crate::stream_demand::visit_page_range(source, start, count, &mut |extent| {
            visit(extent.into())
        })?;
        // Later complete cycles demand the same pages. One suffix and one
        // cycle prefix cover the union, independent of block length or cycle
        // density.
        if let Some(range) = clip.loop_range {
            let rest = (frames - count)
                .min(usize::try_from(range.end() - range.start()).unwrap_or(usize::MAX));
            if rest > 0 {
                crate::stream_demand::visit_page_range(
                    source,
                    range.start(),
                    rest,
                    &mut |extent| visit(extent.into()),
                )?;
            }
        }
        Ok(())
    }

    /// Shared predicate matching [`Self::visit_stream_chunk_sources_with_history`]
    /// so timeline-horizon lookahead prefetches the exact set of Arrangement
    /// tracks whose streamed pages will be demanded.
    fn arrangement_track_demands_audio(
        &self,
        index: usize,
        track: &crate::Track,
        raw_audio: bool,
    ) -> bool {
        // Buffered/ordered paths read raw audio even when postmix is muted.
        let power_off_slot = self.tails.receiver_power_off_slots[index]
            .map(usize::from)
            .is_some_and(|slot| {
                self.tails.mutable_instruments[slot]
                    .as_ref()
                    .is_some_and(|tail| !tail.committed_is_quiescent())
            });
        let buffered = raw_audio
            || self.source_effects.has_chain(index)
            || power_off_slot
            || self.revision.source_routing().is_shared(index)
            || self
                .route_state
                .track_faders
                .get(index)
                .is_some_and(|fader| fader.active())
            || self
                .device_chains
                .get(index)
                .is_some_and(|chain| !chain.is_empty())
            || self
                .mutable_instruments
                .get(index)
                .and_then(Option::as_ref)
                .is_some_and(|runtime| !runtime.committed_is_quiescent())
            || !track.sends().is_empty()
            || track.has_gain_automation()
            || (self.device_metering && track.instrument_id.is_some());
        buffered || track.requires_ordered_processing() || !track.source_mix().muted()
    }

    /// Bounded, zero-allocation timeline-horizon lookahead invoked after a
    /// playing block commits. Prefetches pages in strict chronological order
    /// across:
    /// - active Arrangement stems,
    /// - upcoming Arrangement clips entering within the lookahead horizon,
    /// - Arrangement loop wraps (`region.end() -> region.start()`),
    /// - clip-level loop wraps and reversed clips,
    /// - active Session audio clips (including `clip.loop_range` wraps), and
    /// - streamed scalar automation lanes.
    pub(super) fn prefetch_upcoming_stream_pages<P: crate::MediaPages + ?Sized>(
        &self,
        pages: &mut P,
    ) {
        if !self.clocks.playing {
            return;
        }
        let depth = pages.prefetch_lookahead_pages();
        if depth == 0 {
            return;
        }
        let horizon = (depth as u64).saturating_mul(crate::STREAM_PAGE_FRAMES as u64);
        if horizon == 0 {
            return;
        }
        let mut segments: [Option<(u64, u64)>; 2] = [None, None];
        let start = self.clocks.arrangement_frame;
        if let Some(region) = self.active_loop_region_at(start)
            && start < region.end()
        {
            let first_end = start.saturating_add(horizon).min(region.end());
            if first_end > start {
                segments[0] = Some((start, first_end));
            }
            let remaining = horizon.saturating_sub(first_end - start);
            if remaining > 0 {
                let wrap_start = region.start();
                let wrap_end = wrap_start.saturating_add(remaining).min(region.end());
                if wrap_end > wrap_start {
                    segments[1] = Some((wrap_start, wrap_end));
                }
            }
        } else {
            let end = start.saturating_add(horizon);
            if end > start {
                segments[0] = Some((start, end));
            }
        }

        let raw_audio = self
            .compensation
            .as_ref()
            .is_some_and(|runtime| runtime.graph.needs_upstream_frame_routing());
        let tracks = self.revision.arrangement().tracks();

        // Visit Segment 1 across all Arrangement tracks before Segment 2 so
        // pre-wrap pages always take priority over post-wrap pages. Bound total
        // span visits per callback so pathological micro-clip density stays
        // well inside the real-time deadline.
        let mut span_budget = 2048_usize;
        for (seg_start, seg_end) in segments.into_iter().flatten() {
            if span_budget == 0 {
                break;
            }
            for (index, route) in self.route_state.routes.iter().enumerate() {
                if span_budget == 0 {
                    break;
                }
                if !matches!(route.owner, RouteOwner::Arrangement) {
                    continue;
                }
                let Some(track) = tracks.get(index) else {
                    continue;
                };
                if !track.has_streamed_clips {
                    continue;
                }
                if raw_audio && !track.audio_content_enabled() {
                    continue;
                }
                if !self.arrangement_track_demands_audio(index, track, raw_audio) {
                    continue;
                }
                track.prefetch_stream_range(seg_start, seg_end, &mut span_budget, pages);
            }
        }

        let session_horizon = usize::try_from(horizon).unwrap_or(usize::MAX);
        for (index, route) in self.route_state.routes.iter().enumerate() {
            let RouteOwner::SessionAudio { clip, launch_frame } = route.owner else {
                continue;
            };
            if raw_audio
                && !tracks
                    .get(index)
                    .is_some_and(crate::Track::audio_content_enabled)
            {
                continue;
            }
            let _ = self.visit_session_audio_demand(
                clip,
                launch_frame,
                self.clocks.performance_frame,
                session_horizon,
                &mut |extent| {
                    if let crate::StreamResourceKey::Audio(source) = extent.source {
                        pages.prefetch_exact_page(source, extent.page_index);
                    }
                    Ok(())
                },
            );
        }

        let scalar_bindings = self
            .revision
            .scalar_automation
            .as_deref()
            .unwrap_or_default();
        if !scalar_bindings.is_empty() {
            let mut scalar_budget =
                (depth.min(2) as u64).saturating_mul(crate::STREAM_PAGE_FRAMES as u64);
            for (seg_start, seg_end) in segments.into_iter().flatten() {
                if scalar_budget == 0 {
                    break;
                }
                let seg_frames =
                    usize::try_from((seg_end - seg_start).min(scalar_budget)).unwrap_or(usize::MAX);
                if seg_frames == 0 {
                    continue;
                }
                for binding in scalar_bindings {
                    let _ = crate::stream_demand::visit_scalar_page_range(
                        &binding.request.source,
                        seg_start,
                        seg_frames,
                        |extent| {
                            if let crate::StreamResourceKey::Scalar(source) = extent.source {
                                pages.prefetch_scalar_page(source, extent.page_index);
                            }
                            Ok(())
                        },
                    );
                }
                scalar_budget = scalar_budget.saturating_sub(seg_frames as u64);
            }
        }
    }
}
