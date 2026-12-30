//! Timing/loop remapping, analytic shared-context continuity, and mutable/shared-source continuity.
use super::super::super::*;
use crate::session_playback::instrument_move::InstrumentTrackMove;

pub(super) struct TimingAndContinuityInput<'a> {
    pub(super) same_base_timing: bool,
    pub(super) live: bool,
    pub(super) compatible_instrument_loop_edit: bool,
    pub(super) carried_cut: Option<(u64, u64)>,
    pub(super) foreign_handoff: &'a foreign_arrangement::Handoff,
}

pub(in super::super) struct TimingAndContinuityPlan {
    pub(in super::super) old_loop: Option<hex_project::LoopRegion>,
    pub(in super::super) new_loop: Option<hex_project::LoopRegion>,
    pub(in super::super) candidate_periodic:
        Option<crate::prepared_tempo::PreparedPeriodicSessionTempo>,
    pub(in super::super) old_frame: u64,
    pub(in super::super) old_floor: Option<crate::midi_compile::InteractiveOnsetFloor>,
    pub(in super::super) old_beat: BeatTime,
    pub(in super::super) arrangement_loop_cut: bool,
    pub(in super::super) timing_changed: bool,
    pub(in super::super) arrangement_cut: u64,
    pub(in super::super) arrangement_cut_pass: u64,
    pub(in super::super) cut_arrangement_mutable_gates: bool,
    pub(in super::super) arrangement_query_cut: ArrangementQueryCut,
    pub(in super::super) analytic_new_for_old: [Option<u16>; MAX_TRACKS],
    pub(in super::super) analytic_owner_matches: [bool; MAX_TRACKS],
    pub(in super::super) reenabled_release_receivers: [Option<usize>; SESSION_TAIL_GROUP_CAPACITY],
    pub(in super::super) instrument_move: Option<InstrumentTrackMove>,
    pub(in super::super) source_handoff: SharedSourceHandoff,
    pub(in super::super) mutable_continuity_new_for_old: [usize; MAX_TRACKS],
    pub(in super::super) mutable_retarget_new_for_old: [usize; MAX_TRACKS],
    pub(in super::super) preserved_loop_gates: [bool; MAX_TRACKS],
    pub(in super::super) candidate_anchor: Option<SessionClockAnchor>,
    pub(in super::super) candidate_floor: Option<BeatTime>,
    pub(in super::super) harmonic_import_old: [bool; MAX_TRACKS],
    pub(in super::super) analytic_imported_old: [bool; MAX_TRACKS],
    pub(in super::super) analytic_import_new_for_old: [usize; MAX_TRACKS],
}

impl TimingAndContinuityPlan {
    pub(in super::super) fn empty() -> Self {
        Self {
            old_loop: None,
            new_loop: None,
            candidate_periodic: None,
            old_frame: 0,
            old_floor: None,
            old_beat: BeatTime::ZERO,
            arrangement_loop_cut: false,
            timing_changed: false,
            arrangement_cut: 0,
            arrangement_cut_pass: 0,
            cut_arrangement_mutable_gates: false,
            arrangement_query_cut: ArrangementQueryCut {
                frame: 0,
                loop_pass: 0,
                wrapped_loop_start: None,
            },
            analytic_new_for_old: [None; MAX_TRACKS],
            analytic_owner_matches: [false; MAX_TRACKS],
            reenabled_release_receivers: [None; SESSION_TAIL_GROUP_CAPACITY],
            instrument_move: None,
            source_handoff: SharedSourceHandoff::empty(),
            mutable_continuity_new_for_old: [usize::MAX; MAX_TRACKS],
            mutable_retarget_new_for_old: [usize::MAX; MAX_TRACKS],
            preserved_loop_gates: [false; MAX_TRACKS],
            candidate_anchor: None,
            candidate_floor: None,
            harmonic_import_old: [false; MAX_TRACKS],
            analytic_imported_old: [false; MAX_TRACKS],
            analytic_import_new_for_old: [usize::MAX; MAX_TRACKS],
        }
    }

    pub(super) fn candidate_timing<'a>(
        &self,
        revision: &'a PreparedRevision,
    ) -> SessionTimingView<'a> {
        let candidate_base_view = base_timing_for(revision.session(), self.candidate_periodic);
        self.candidate_anchor.map_or_else(
            || SessionTimingView::from_base(candidate_base_view),
            |anchor| {
                SessionTimingView::Anchored(AnchoredSessionTempoView::new(
                    candidate_base_view,
                    anchor,
                ))
            },
        )
    }
}

impl SessionPlayback {
    #[inline(never)]
    pub(super) fn plan_timing_and_continuity_into(
        &mut self,
        previous: &Self,
        input: TimingAndContinuityInput<'_>,
        out: &mut TimingAndContinuityPlan,
    ) -> Result<(), SessionPlaybackError> {
        let TimingAndContinuityInput {
            same_base_timing,
            live,
            compatible_instrument_loop_edit,
            carried_cut,
            foreign_handoff,
        } = input;
        let old_loop = previous.loop_region().filter(|region| region.enabled());
        let new_loop = self.loop_region().filter(|region| region.enabled());
        let same_base = same_base_timing;
        let candidate_periodic = self.periodic_tempo_at(
            carried_cut.map_or(previous.clocks.arrangement_frame, |(frame, _)| frame),
        );
        let same_periodic = previous.periodic_tempo() == candidate_periodic;
        let old_clock = previous.timing_view();
        let old_frame = previous.clocks.arrangement_frame;
        let old_floor = previous.interactive_note_onset_floor();
        let old_beat = old_clock
            .frame_to_beat(previous.clocks.performance_frame)
            .map_err(|_| SessionPlaybackError::TempoConversion)?;
        let new_base_view = base_timing_for(self.revision.session(), candidate_periodic);
        // Keep the original canonical beat bucket. Candidate frame rounding
        // must not turn a previously rejected onset into an admitted boundary.
        let new_beat = new_base_view
            .frame_to_beat(previous.clocks.performance_frame)
            .map_err(|_| SessionPlaybackError::TempoConversion)?;
        let linear_first_pass = previous.clocks.anchor.is_none()
            && previous.clocks.arrangement_loop_pass == 0
            && previous.clocks.performance_frame == previous.clocks.arrangement_frame
            && old_beat == new_beat;
        let running_at_cursor = previous.clocks.playing && carried_cut.is_none();
        let live_scope_move = live && running_at_cursor && old_loop.is_some() && new_loop.is_some();
        let arrangement_loop_continuity = same_base
            && old_loop != new_loop
            && (linear_first_pass || live_scope_move)
            && arrangement_voices_finish_before_loop_edit_wrap(self, previous);
        // A running toggle or a continuous foreign clock can cut unmatched
        // gates individually. A native scope move must retain the source of
        // each held note so a simultaneous MIDI replacement still gets chased.
        let may_cut_unmatched = live
            && ((running_at_cursor && old_loop.is_some() != new_loop.is_some())
                || (foreign_handoff.requires_clock_continuity && compatible_instrument_loop_edit));
        // Retiming at the cursor preserves queued compensation when an
        // enabled scope moves across a held note's release deadline.
        let arrangement_loop_cut = same_base
            && old_loop != new_loop
            && !arrangement_loop_continuity
            && (may_cut_unmatched || live_scope_move);
        // An edited base map cuts every held mutable Arrangement gate at the
        // donor's cut (`arrangement_tempo_remap` below), so a retimed loop
        // has no active gate deadline left to prove.
        if same_base
            && !arrangement_loop_continuity
            && !may_cut_unmatched
            && old_loop != new_loop
            && previous
                .route_state
                .routes
                .iter()
                .enumerate()
                .any(|(index, route)| {
                    effective_midi_route(&previous.revision, &previous.route_state.routes, index)
                        .is_ok_and(|route| matches!(route.owner, RouteOwner::Arrangement))
                        && previous
                            .mutable_instruments
                            .get(index)
                            .and_then(Option::as_ref)
                            .is_some_and(|runtime| {
                                runtime.proofs().any(|proof| !proof.note_off_sent)
                            })
                        && (!live_scope_move
                            || !previous
                                .revision
                                .mutable_arrangement_track_matches(&self.revision, route.id))
                })
        {
            return Err(SessionPlaybackError::MutableInstrumentLoopBoundsActive);
        }
        let timing_changed = !same_base || !same_periodic;
        // Arrangement content is beat-anchored, so an edited base tempo map
        // keeps the cursor's beat, not its frame (Pulse #3935). Old-revision
        // queries keep `previous.arrangement_frame`; candidate queries and the
        // installed cursor use this cut. An unchanged map keeps the same frame.
        let (arrangement_cut, arrangement_cut_pass) = if let Some(cut) = carried_cut {
            cut
        } else if same_base {
            (
                previous.clocks.arrangement_frame,
                previous.clocks.arrangement_loop_pass,
            )
        } else {
            candidate_arrangement_cut(previous, &new_base_view, self.loop_region())?
        };
        // The defined discontinuity for native mutable Arrangement
        // instruments under an edited base map (Pulse #4117): every held gate
        // is cut at the donor's cut (NoteOff at the first candidate frame),
        // and candidate spans whose onset precedes the remapped cut are
        // suppressed until they end, so nothing is chased or retriggered.
        // Released proofs keep their sample-timed tails.
        let arrangement_tempo_remap = !same_base;
        let cut_arrangement_mutable_gates = arrangement_tempo_remap || arrangement_loop_cut;
        let arrangement_query_cut = if cut_arrangement_mutable_gates {
            ArrangementQueryCut {
                frame: arrangement_cut,
                loop_pass: arrangement_cut_pass,
                wrapped_loop_start: new_loop
                    .filter(|region| arrangement_cut_pass > 0 && arrangement_cut >= region.start())
                    .map(hex_project::LoopRegion::start),
            }
        } else {
            ArrangementQueryCut {
                frame: previous.clocks.arrangement_frame,
                loop_pass: previous.clocks.arrangement_loop_pass,
                wrapped_loop_start: old_loop
                    .filter(|_| previous.clocks.arrangement_loop_pass > 0)
                    .map(hex_project::LoopRegion::start),
            }
        };
        if !same_base
            && carried_cut.is_none()
            && (self.revision.arrangement().main_latency_frames() > 0
                || previous.revision.arrangement().main_latency_frames() > 0)
            && (previous.clocks.playing
                || previous.clocks.performance_frame != 0
                || previous.clocks.arrangement_frame != 0)
        {
            return Err(SessionPlaybackError::Arrangement(
                COMPENSATED_TIMING_CHANGED,
            ));
        }
        if timing_changed
            && !arrangement_loop_continuity
            && !cut_arrangement_mutable_gates
            && old_loop.is_some()
            && previous
                .route_state
                .routes
                .iter()
                .enumerate()
                .any(|(index, _)| {
                    effective_midi_route(&previous.revision, &previous.route_state.routes, index)
                        .is_ok_and(|route| matches!(route.owner, RouteOwner::Arrangement))
                        && previous
                            .mutable_instruments
                            .get(index)
                            .and_then(Option::as_ref)
                            .is_some_and(|runtime| {
                                runtime.proofs().any(|proof| !proof.note_off_sent)
                            })
                })
        {
            // A tempo-map edit changes the frame deadline represented by an
            // active loop gate. Keep the old graph audible until a later
            // handoff can prove its remaining gate under the new timing map.
            return Err(SessionPlaybackError::MutableInstrumentActive);
        }
        // Pure preflight against the actual applied revision and absolute
        // boundary. Scratch changes are never committed on refusal.
        self.scratch.analytic_continuations.fill(None);
        let analytic_new_for_old = &mut out.analytic_new_for_old;
        analytic_new_for_old.fill(None);
        let analytic_owner_matches = &mut out.analytic_owner_matches;
        analytic_owner_matches.fill(false);
        for (new_context_index, target) in self.revision.arrangement().shared_contexts().owners() {
            let old_contexts = previous.revision.arrangement().shared_contexts();
            let Some(old_context_index) = old_contexts.index_for_device(target.device_id()) else {
                continue;
            };
            let source = old_contexts
                .owner(old_context_index)
                .ok_or(SessionPlaybackError::SharedAnalyticContext)?;
            let prior = previous
                .analytic_state
                .analytic_continuations
                .get(usize::from(old_context_index))
                .copied()
                .flatten();
            // Stop resets the performance clock and all voices/transitions.
            // There is no audible boundary to continue at that endpoint. A
            // paused, previously rendered runtime still needs its frozen ramp.
            let transition = if previous.clocks.playing || previous.clocks.performance_frame != 0 {
                target
                    .continue_from(source, prior, previous.clocks.performance_frame)
                    .map_err(|_| SessionPlaybackError::SharedAnalyticContext)?
            } else {
                None
            };
            self.scratch.analytic_continuations[usize::from(new_context_index)] = transition;
            let same_opted_in_configuration = target.same_configuration(source)
                && target
                    .context()
                    .analytic_continuation()
                    .zip(source.context().analytic_continuation())
                    .is_some_and(|(target, source)| target.format() == source.format());
            analytic_owner_matches[usize::from(old_context_index)] =
                source.id() == target.id() || transition.is_some() || same_opted_in_configuration;
            if source.id() != target.id() && (transition.is_some() || same_opted_in_configuration) {
                analytic_new_for_old[usize::from(old_context_index)] = Some(new_context_index);
                // Compact note compatibility is checked before any publication
                // or retained-owner mutation, including inactive bank entries.
                for track in previous.revision.arrangement().tracks() {
                    if let Some(instrument) = &track.instrument
                        && instrument
                            .bank
                            .context_matches(Some((old_context_index, source)))
                    {
                        instrument
                            .bank
                            .validate_continuation_notes(target)
                            .map_err(|_| SessionPlaybackError::SharedAnalyticContext)?;
                    }
                }
                for index in 0..previous.route_state.routes.len() {
                    let route = effective_midi_route(
                        &previous.revision,
                        &previous.route_state.routes,
                        index,
                    )?;
                    if let RouteOwner::Session { clip, .. } = route.owner
                        && let Some(clip) = crate::session_inventory::EffectiveSessionMidi::new(
                            previous.revision.session(),
                            previous.midi_admission.as_ref(),
                        )
                        .midi_clip_for_track(clip, route.id)
                    {
                        let bank = clip.instrument_template().note_bank();
                        if bank.context_matches(Some((old_context_index, source))) {
                            bank.validate_continuation_notes(target)
                                .map_err(|_| SessionPlaybackError::SharedAnalyticContext)?;
                        }
                    }
                }
            }
        }
        shared_sources::reenabled_release_receivers_into(
            self,
            previous,
            timing_changed || old_loop != new_loop,
            &mut out.reenabled_release_receivers,
        )?;
        let instrument_move = self
            .device_transitions
            .native_removal
            .and_then(|pending| pending.instrument_track_move());
        let retiring_mutable_source = instrument_move
            .filter(|movement| matches!(movement.kind, InstrumentMoveKind::Mutable { .. }))
            .map(|movement| movement.source);
        SharedSourceHandoff::prepare_into(
            super::super::super::shared_sources::SharedSourcePrepareInput {
                revision: &self.revision,
                runtimes: &self.mutable_instruments,
                routes: &self.route_state.routes,
                admission: self.midi_admission.as_ref(),
                source_voice_envelopes: &self.route_state.source_voice_envelopes,
                looping: self.loop_region().is_some(),
                previous,
                timing_changed,
                arrangement_tempo_remap: cut_arrangement_mutable_gates,
                arrangement_loop_continuity,
                retiring_source: retiring_mutable_source,
            },
            &mut self.spans,
            &mut out.source_handoff,
        )?;
        let source_handoff = &out.source_handoff;
        let mutable_continuity_new_for_old = &mut out.mutable_continuity_new_for_old;
        mutable_continuity_new_for_old.copy_from_slice(&source_handoff.new_for_old);
        let mutable_retarget_new_for_old = &mut out.mutable_retarget_new_for_old;
        mutable_retarget_new_for_old.copy_from_slice(&source_handoff.retarget_for_old);
        // An edited base map or continuous loop cut keeps only Arrangement
        // mutable runtimes: their held gates are cut at the cut, so no stale
        // frame deadline survives.
        if !timing_changed || cut_arrangement_mutable_gates || arrangement_loop_continuity {
            for (old_index, _) in previous.route_state.routes.iter().enumerate() {
                if source_handoff.handles_old(old_index) {
                    continue;
                }
                let old_route = effective_midi_route(
                    &previous.revision,
                    &previous.route_state.routes,
                    old_index,
                )?;
                if timing_changed && old_route.owner != RouteOwner::Arrangement {
                    continue;
                }
                let Some(old_runtime) = previous
                    .mutable_instruments
                    .get(old_index)
                    .and_then(Option::as_ref)
                else {
                    continue;
                };
                if old_route.pending.is_some() {
                    continue;
                }
                let Some(new_index) = self
                    .route_state
                    .routes
                    .iter()
                    .position(|route| route.id == old_route.id)
                else {
                    continue;
                };
                if self
                    .route_state
                    .routes
                    .get(new_index)
                    .is_none_or(|route| route.pending.is_some())
                {
                    continue;
                }
                let Some(new_runtime) = self
                    .mutable_instruments
                    .get(new_index)
                    .and_then(Option::as_ref)
                else {
                    continue;
                };
                let exact_source_matches = match old_route.owner {
                    RouteOwner::Arrangement if timing_changed => {
                        self.route_state
                            .routes
                            .get(new_index)
                            .is_some_and(|route| route.owner == RouteOwner::Arrangement)
                            && arrangement_only_proofs(previous, old_runtime)
                            && previous.revision.mutable_arrangement_track_matches_retimed(
                                &self.revision,
                                old_route.id,
                            )
                    }
                    RouteOwner::Arrangement => previous
                        .revision
                        .mutable_arrangement_track_matches(&self.revision, old_route.id),
                    RouteOwner::Session { clip, .. } => {
                        previous
                            .revision
                            .mutable_track_topology_matches(&self.revision, old_route.id)
                            && mutable_session_clip_matches(
                                EffectiveSessionMidi::new(
                                    previous.revision.session(),
                                    previous.midi_admission.as_ref(),
                                ),
                                EffectiveSessionMidi::new(
                                    self.revision.session(),
                                    self.midi_admission.as_ref(),
                                ),
                                old_route.id,
                                clip,
                            )
                    }
                    RouteOwner::SessionAudio { .. } | RouteOwner::Silence => false,
                } && new_runtime.midi_processor_matches(old_runtime)
                    && !new_runtime.replaces_sampler_original(old_runtime);
                let retarget_proof = self
                    .revision
                    .session()
                    .mutable_history_retarget(old_route.id);
                let retarget_owner_matches = match old_route.owner {
                    RouteOwner::Arrangement => previous
                        .revision
                        .mutable_arrangement_retarget_matches(&self.revision, old_route.id),
                    RouteOwner::Session { clip, .. } => {
                        let old = crate::session_inventory::EffectiveSessionMidi::new(
                            previous.revision.session(),
                            previous.midi_admission.as_ref(),
                        )
                        .midi_clip_for_track(clip, old_route.id);
                        let new = crate::session_inventory::EffectiveSessionMidi::new(
                            self.revision.session(),
                            self.midi_admission.as_ref(),
                        )
                        .midi_clip_for_track(clip, old_route.id);
                        previous
                            .revision
                            .mutable_track_retarget_topology_matches(&self.revision, old_route.id)
                            && old.zip(new).is_some_and(|(old, new)| {
                                old.id == new.id
                                    && old.track == old_route.id
                                    && new.track == old_route.id
                                    && old.scene == new.scene
                                    && old.source_content_matches(&new)
                                    && old.instrument_retarget_compatible(&new)
                            })
                    }
                    RouteOwner::SessionAudio { .. } | RouteOwner::Silence => false,
                } && new_runtime.midi_processor_matches(old_runtime);
                let retarget_source_matches =
                    !exact_source_matches && retarget_proof.is_some() && retarget_owner_matches;
                let requires_quiescence = self
                    .revision
                    .session()
                    .mutable_history_retarget_requires_quiescence(old_route.id)
                    && retarget_owner_matches;
                if !exact_source_matches && !retarget_source_matches {
                    if requires_quiescence && !old_runtime.committed_is_quiescent() {
                        return Err(SessionPlaybackError::DeviceRuntime);
                    }
                    continue;
                }
                // The general chain preflight above can exclude a live
                // mutable owner's suffix because that suffix may remain with
                // an outgoing tail. Exact carry keeps the owner in the new
                // graph, so it will inherit the full chain below. Preflight
                // that full copy here before any runtime or route is mutated.
                let new_chain = self
                    .device_chains
                    .get(new_index)
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                let old_chain = previous
                    .device_chains
                    .get(old_index)
                    .ok_or(SessionPlaybackError::DeviceRuntime)?;
                if !new_chain.can_inherit_from(old_chain) {
                    return Err(SessionPlaybackError::DeviceRuntime);
                }
                if exact_source_matches {
                    if !new_runtime.can_inherit_from(old_runtime) {
                        return Err(SessionPlaybackError::DeviceRuntime);
                    }
                } else if !new_runtime.can_retarget_from(
                    old_runtime,
                    retarget_proof.ok_or(SessionPlaybackError::DeviceRuntime)?,
                ) {
                    // A target-bound proof may be valid for the candidate yet
                    // incompatible with the actual applied source law. That
                    // is a fresh install only after all committed voices and
                    // tails are quiescent; active history refuses atomically.
                    if !old_runtime.committed_is_quiescent() {
                        return Err(SessionPlaybackError::DeviceRuntime);
                    }
                    continue;
                }
                let continuity_map = if exact_source_matches {
                    &mut *mutable_continuity_new_for_old
                } else {
                    &mut *mutable_retarget_new_for_old
                };
                if let Some(target) = continuity_map.get_mut(old_index) {
                    *target = new_index;
                } else {
                    return Err(SessionPlaybackError::RevisionTrackMismatch);
                }
            }
        }
        // Only independently proven native sources escape the mixed loop cut.
        out.preserved_loop_gates.fill(false);
        let candidate_anchor = if timing_changed {
            Some(SessionClockAnchor {
                cut_frame: previous.clocks.performance_frame,
                old_beat,
                new_beat,
            })
        } else {
            previous.clocks.anchor
        };
        let candidate_floor = if timing_changed {
            Some(old_beat)
        } else {
            previous.clocks.historical_floor
        };
        self.plan_analytic_and_harmonic_imports_into(
            previous,
            super::super::analytic_import::AnalyticImportTiming {
                timing_changed,
                old_loop,
                new_loop,
                old_clock: &old_clock,
            },
            super::super::analytic_import::AnalyticImportOutputs {
                harmonic_import_old: &mut out.harmonic_import_old,
                analytic_imported_old: &mut out.analytic_imported_old,
                analytic_import_new_for_old: &mut out.analytic_import_new_for_old,
            },
        )?;
        out.old_loop = old_loop;
        out.new_loop = new_loop;
        out.candidate_periodic = candidate_periodic;
        out.old_frame = old_frame;
        out.old_floor = old_floor;
        out.old_beat = old_beat;
        out.arrangement_loop_cut = arrangement_loop_cut;
        out.timing_changed = timing_changed;
        out.arrangement_cut = arrangement_cut;
        out.arrangement_cut_pass = arrangement_cut_pass;
        out.cut_arrangement_mutable_gates = cut_arrangement_mutable_gates;
        out.arrangement_query_cut = arrangement_query_cut;
        out.instrument_move = instrument_move;
        out.candidate_anchor = candidate_anchor;
        out.candidate_floor = candidate_floor;
        Ok(())
    }
}
