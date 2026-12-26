//! Pure next-chunk planning adapted from published177 8d444c06.
//! No route application, owner handoff, transport commit or DSP work.
use super::*;
use crate::{Invalid, StreamChunkWindow, StreamResourceExtent, compile::PreparedAudioSource};

mod visit;

pub(super) struct HandoffDemand<'a> {
    /// Next frame of the rendered donor, before any speculative fade projection.
    pub donor_performance_frame: u64,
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
    pub(super) pending_scene_follow: Option<PendingSceneFollow>,
    pub(super) anchor: Option<SessionClockAnchor>,
    pub(super) performance_frame: u64,
    pub(super) arrangement_frame: u64,
    pub(super) route_generation: u64,
    pub(super) loop_pass: u64,
    pub(super) playing: bool,
    pub(super) maximum_frames: usize,
}

#[derive(Clone, Copy)]
pub(crate) struct HandoffPreviewSpec<'a> {
    pub(crate) maximum_frames: usize,
    pub(crate) playing: Option<bool>,
    pub(crate) ordinary: bool,
    pub(crate) fenced_restart: bool,
    pub(crate) continuation: Option<&'a hex_lattice::ForeignConfigurationContinuation<'a>>,
    pub(crate) anchor: Option<&'a handoff::PreparedTempoAnchor>,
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
        if self.handoff_policy.linear_arrangement_export
            || previous.handoff_policy.linear_arrangement_export
            || self.handoff_policy.current_sampler_console
            || previous.handoff_policy.current_sampler_console
            || self.midi_capture_active()
            || previous.midi_capture_active()
            || (!ordinary
                && (!self.supports_closed_stream_demand()
                    || !previous.supports_closed_stream_demand()))
            || previous.clocks.playing != (fade_remaining != 0)
            || previous.route_state.pending_scene_follow.is_some()
            || previous
                .route_state
                .routes
                .iter()
                .any(|route| route.pending.is_some())
            || previous
                .next_clip_follow(
                    &previous.route_state.routes,
                    previous.clocks.performance_frame,
                    previous.clocks.anchor,
                )
                .is_some_and(|next| {
                    next.saturating_sub(previous.clocks.performance_frame)
                        <= u64::from(fade_remaining)
                })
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
            donor_performance_frame: checkpoint.0,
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
        self.live_input.computer_keyboard.is_none()
            && self.compensation.as_ref().is_none_or(|runtime| {
                let graph = &runtime.graph;
                let independent = graph.independent_main_routes();
                if graph.supports_closed_group_stream()
                    || (independent
                        // Fader mute intervals change output, never the source
                        // frontier. Only latency and printed branches need
                        // additional planning on independent Main routes.
                        && graph.main_latency() == 0
                        && graph.tracks.iter().all(|track| track.printed_merge.is_none())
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
            HandoffPreviewSpec {
                maximum_frames,
                playing,
                ordinary,
                fenced_restart,
                continuation: None,
                anchor: None,
            },
            visit,
        )
    }

    pub(crate) fn preview_stream_handoff_with_continuation_and_report(
        &mut self,
        previous: &mut Self,
        spec: HandoffPreviewSpec<'_>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<(StreamChunkWindow, SessionHandoffReport), SessionPlaybackError> {
        self.preview_stream_handoff_plan(previous, spec, visit)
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
        if self.handoff_policy.linear_arrangement_export
            || previous.handoff_policy.linear_arrangement_export
            || (!ordinary
                && (!self.supports_closed_stream_demand()
                    || !previous.supports_closed_stream_demand()))
        {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        self.require_fresh_candidate()?;
        let mut demand = HandoffDemand {
            donor_performance_frame: previous.clocks.performance_frame,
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
                handoff::preflight::AnchorHandoffOptions {
                    live: true,
                    fenced_restart,
                    continuation,
                    anchor,
                    confirmed_insert: false,
                },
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
        // Browser audition follows the performance clock independently of
        // scalar delay history, including on an uncompensated graph.
        if !fenced_restart && window.frames != 0 {
            self.visit_audition_pages(&window, Some(previous), visit)
                .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
        }
        Ok((window, report))
    }

    pub(crate) fn preview_keyboard_selection(
        &self,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<(StreamChunkWindow, SessionHandoffReport), SessionPlaybackError> {
        let window = self
            .visit_ordinary_stream_chunk(maximum_frames, playing, visit)
            .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
        Ok((
            window,
            SessionHandoffReport {
                cancelled_pending: [None; MAX_TRACKS],
                cancelled_pending_len: 0,
                running_audio_restart: false,
                restarted_midi_chase: false,
                tail_cuts: TailCuts::default(),
            },
        ))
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
            self.handoff_policy.linear_arrangement_export,
            StreamChunkQuery {
                routes: &self.route_state.routes,
                pending_scene_follow: self.route_state.pending_scene_follow,
                anchor: self.clocks.anchor,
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
                pending_scene_follow: self.route_state.pending_scene_follow,
                anchor: self.clocks.anchor,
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
}
