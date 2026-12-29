//! Mutable-to-analytic class transitions, occurrence-proof validation, fresh-install classification, and keyboard continuity.
use super::super::super::*;
use super::timing_and_continuity::TimingAndContinuityPlan;
use crate::session_playback::handoff::continuation_plan::prefix::MutableCandidateSpan;

/// Velocity is consumed at NoteOn. On the same rendered receiver, keep sounding
/// voices and leave completed one-shots silent when the same gates span the cut.
/// Both queries use the same track and loop pass. Compare their indexed overlap
/// in order, falling back to normal chase checks on any gate mismatch.
fn same_past_gates(
    old: &crate::Track,
    cut: ArrangementQueryCut,
    candidates: &[Option<MutableCandidateSpan>],
) -> bool {
    let Some(end) = cut.frame.checked_add(1) else {
        return false;
    };
    let mut pending = candidates
        .iter()
        .flatten()
        .filter(|span| span.source_frame < cut.frame);
    let mut matches = true;
    let result = old.for_each_mutable_midi_span(cut.frame, end, |span| {
        if !matches
            || span.start >= cut.frame
            || cut
                .wrapped_loop_start
                .is_some_and(|start| span.gate_end <= start)
        {
            return;
        }
        matches = pending.next().is_some_and(|candidate| {
            let key = candidate.signature.key();
            let (onset, gate, pitch, channel, _) = candidate.signature.details();
            (key.clip, key.note, key.iteration) == (span.clip, span.note, span.iteration)
                && candidate.source_frame == span.start
                && onset == span.onset_beat
                && gate == span.gate_end_beat
                && pitch == span.pitch
                && channel == span.channel
        });
    });
    result.is_ok() && matches && pending.next().is_none()
}

#[derive(Clone, Copy)]
pub(super) enum OnsetPlan {
    Check,
    SuppressPast,
    CarryUnchanged,
}

pub(in super::super) struct MutableChasePlan {
    pub(super) onsets: [OnsetPlan; MAX_TRACKS],
    pub(super) unchanged_gates: [bool; MAX_TRACKS],
    pub(in super::super) newly_authored_notes: [bool; MAX_TRACKS],
    /// This plan skips the chase of a live note edit. If a later stage refuses,
    /// the edit still needs the restart that the chase refusal would select.
    pub(in super::super) skips_note_chase: bool,
    pub(in super::super) pending_shared_chase: Option<PendingSharedChase>,
    pub(in super::super) pending_shared_live: Option<PendingSharedLive>,
}

impl MutableChasePlan {
    pub(in super::super) fn empty() -> Self {
        Self {
            onsets: [OnsetPlan::Check; MAX_TRACKS],
            unchanged_gates: [false; MAX_TRACKS],
            newly_authored_notes: [false; MAX_TRACKS],
            skips_note_chase: false,
            pending_shared_chase: None,
            pending_shared_live: None,
        }
    }
}

impl SessionPlayback {
    #[inline(never)]
    pub(super) fn plan_mutable_chase_and_keyboard_into(
        &mut self,
        previous: &Self,
        timing: &mut TimingAndContinuityPlan,
        midi_layout_changed: bool,
        live: bool,
        out: &mut MutableChasePlan,
    ) -> Result<(), SessionPlaybackError> {
        let candidate_timing = timing.candidate_timing(&self.revision);
        let old_loop = timing.old_loop;
        let new_loop = timing.new_loop;
        let timing_changed = timing.timing_changed;
        let arrangement_cut = timing.arrangement_cut;
        let cut_arrangement_mutable_gates = timing.cut_arrangement_mutable_gates;
        let arrangement_query_cut = timing.arrangement_query_cut;
        let analytic_import_new_for_old = &timing.analytic_import_new_for_old;
        let source_handoff = &timing.source_handoff;
        let mutable_continuity_new_for_old = &mut timing.mutable_continuity_new_for_old;
        let mutable_retarget_new_for_old = &mut timing.mutable_retarget_new_for_old;
        // A retained Session source may already be sounding through a mutable
        // instrument. If the same instrument identity changes to the analytic
        // class, the candidate has no mutable runtime to inherit and an
        // analytic source query cannot reconstruct the old feedback state.
        // Keep the prior graph audible until that occurrence is quiescent.
        // Removed/replaced sources still use the detached-tail path below.
        for (new_index, new_route) in self.route_state.routes.iter().enumerate() {
            let Some(old_index) =
                super::matching_route(&previous.route_state.routes, new_index, new_route.id)
            else {
                continue;
            };
            let old_runtime_active = previous
                .mutable_instruments
                .get(old_index)
                .and_then(Option::as_ref)
                .is_some_and(|runtime| !runtime.committed_is_quiescent());
            if !old_runtime_active
                || self
                    .mutable_instruments
                    .get(new_index)
                    .is_some_and(Option::is_some)
            {
                continue;
            }
            let RouteOwner::Session { clip, .. } =
                effective_midi_route(&previous.revision, &previous.route_state.routes, old_index)?
                    .owner
            else {
                continue;
            };
            let Some(old_clip) = crate::session_inventory::EffectiveSessionMidi::new(
                previous.revision.session(),
                previous.midi_admission.as_ref(),
            )
            .midi_clip_for_track(clip, new_route.id) else {
                continue;
            };
            let Some(candidate_clip) = crate::session_inventory::EffectiveSessionMidi::new(
                self.revision.session(),
                self.midi_admission.as_ref(),
            )
            .midi_clip_for_track(clip, new_route.id) else {
                continue;
            };
            if candidate_clip.track == new_route.id
                && candidate_clip.instrument_enabled()
                && !old_clip.instrument_config_matches(&candidate_clip)
                && old_clip.instrument_identity_matches(&candidate_clip)
            {
                return Err(SessionPlaybackError::MutableInstrumentChase);
            }
        }

        // Analytic candidates retain their existing no-chase rule. Mutable
        // candidates are checked against owned dispatch proofs below.
        // The fixed tail bank is normally empty. Avoid scanning every slot per route.
        let tails = &previous.tails.mutable_instruments;
        let has_tails = tails.iter().any(Option::is_some);
        for (new_index, new_route) in self.route_state.routes.iter().enumerate() {
            let old_index =
                super::matching_route(&previous.route_state.routes, new_index, new_route.id);
            let active_old_mutable = old_index
                .and_then(|old_index| previous.mutable_instruments.get(old_index))
                .and_then(Option::as_ref)
                .is_some_and(|runtime| !runtime.committed_is_quiescent());
            let active_old_tail = has_tails
                && tails
                    .iter()
                    .flatten()
                    .any(|tail| tail.track_id == new_route.id && !tail.committed_is_quiescent());
            if !active_old_mutable && !active_old_tail {
                continue;
            }
            if !active_old_tail
                && old_index.is_some_and(|old_index| {
                    mutable_continuity_new_for_old.get(old_index) == Some(&new_index)
                        || mutable_retarget_new_for_old.get(old_index) == Some(&new_index)
                })
            {
                continue;
            }
            let new_track = self
                .revision
                .arrangement()
                .tracks()
                .get(new_index)
                .ok_or(SessionPlaybackError::UnknownTrack)?;
            if !new_track.instrument_slot_enabled() {
                continue;
            }
            if self
                .mutable_instruments
                .get(new_index)
                .is_some_and(Option::is_some)
            {
                continue;
            }

            let previous_owner = old_index
                .map(|index| {
                    effective_midi_route(&previous.revision, &previous.route_state.routes, index)
                        .map(|route| route.owner)
                })
                .transpose()?
                .unwrap_or(RouteOwner::Arrangement);
            let has_precut_candidate = match previous_owner {
                RouteOwner::Arrangement => {
                    let mut active = false;
                    new_track
                        .for_each_active_midi_span(arrangement_cut, None, |span, _| {
                            active |= span.start < arrangement_cut && span.end > arrangement_cut;
                        })
                        .map_err(|error| SessionPlaybackError::Arrangement(error.0))?;
                    active
                }
                RouteOwner::Session { clip, origin, .. } => {
                    let Some(prepared) = crate::session_inventory::EffectiveSessionMidi::new(
                        self.revision.session(),
                        self.midi_admission.as_ref(),
                    )
                    .midi_clip_for_track(clip, new_route.id) else {
                        continue;
                    };
                    if prepared.track != new_route.id
                        || !prepared.instrument_enabled()
                        || !prepared.instrument_template().is_event_source()
                    {
                        false
                    } else {
                        let frame = previous.clocks.performance_frame;
                        let end = frame
                            .checked_add(1)
                            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
                        prepared
                            .instrument_template()
                            .query_with_origin(
                                origin,
                                &candidate_timing,
                                frame,
                                end,
                                &mut self.spans,
                            )
                            .map_err(SessionPlaybackError::Midi)?;
                        self.spans
                            .spans()
                            .any(|span| span.start_frame < frame && span.end_frame > frame)
                    }
                }
                RouteOwner::SessionAudio { .. } | RouteOwner::Silence => false,
            };
            if has_precut_candidate {
                return Err(SessionPlaybackError::MutableInstrumentChase);
            }
        }

        // A genuinely fresh authored device suppresses pre-cut gates instead of chasing them.
        // Complete ordinary predecessor evidence distinguishes installation from a MIDI/history
        // edit. This one-shot eligibility is not runtime continuity or an occurrence proof.
        out.onsets.fill(OnsetPlan::Check);
        out.unchanged_gates.fill(false);
        let newly_authored_notes = &mut out.newly_authored_notes;
        newly_authored_notes.fill(false);
        let mut unmute_changes = None;
        let mut pending_shared_chase = None;
        // A mutable candidate may retain only occurrences proven to have been dispatched under
        // the old law. Suppression below never supplies a live occurrence proof.
        for (new_index, new_route) in self.route_state.routes.iter().enumerate() {
            let receiver = self
                .revision
                .source_routing()
                .receiver_index(new_index)
                .unwrap_or(new_index);
            let runtime = self
                .mutable_instruments
                .get(receiver)
                .and_then(Option::as_ref);
            if runtime.is_none() || analytic_import_new_for_old.contains(&receiver) {
                continue;
            }
            let source_carried = source_handoff.handles_new(receiver);
            let old_index =
                super::matching_route(&previous.route_state.routes, new_index, new_route.id);
            // A newly bound contributor supplies future onsets only. Existing
            // contributor edits still require the canonical occurrence proof.
            if source_carried
                && old_index.is_none_or(|old| {
                    previous.revision.source_routing().source(old)
                        != self.revision.source_routing().source(new_index)
                })
            {
                if previous.clocks.interactive_start_frame
                    == Some(previous.clocks.performance_frame)
                {
                    // A new binding is not part of the already admitted pending
                    // cursor chase. Retry after its first render instead.
                    return Err(SessionPlaybackError::MutableInstrumentChase);
                }
                continue;
            }
            if !source_carried
                && old_index.is_some_and(|old_index| {
                    mutable_continuity_new_for_old.get(old_index) == Some(&new_index)
                        || analytic_import_new_for_old.get(old_index) == Some(&new_index)
                        || mutable_retarget_new_for_old.get(old_index) == Some(&new_index)
                })
            {
                continue;
            }
            let old_route = old_index
                .map(|index| {
                    effective_midi_route(&previous.revision, &previous.route_state.routes, index)
                })
                .transpose()?;
            let candidate_owner = if let Some(old_route) = old_route {
                if old_route
                    .pending
                    .is_some_and(|pending| pending.frame > previous.clocks.performance_frame)
                {
                    return Err(SessionPlaybackError::MutableInstrumentRouteBoundary);
                }
                match old_route.owner {
                    RouteOwner::Arrangement => RouteOwner::Arrangement,
                    RouteOwner::Silence => RouteOwner::Silence,
                    RouteOwner::Session { clip, origin, .. } => {
                        if crate::session_inventory::EffectiveSessionMidi::new(
                            self.revision.session(),
                            self.midi_admission.as_ref(),
                        )
                        .midi_clip_for_track(clip, new_route.id)
                        .is_some_and(|prepared| prepared.track == new_route.id)
                        {
                            RouteOwner::Session {
                                clip,
                                origin,
                                note_chase: old_route.owner.note_chase(),
                            }
                        } else {
                            RouteOwner::Silence
                        }
                    }
                    RouteOwner::SessionAudio { clip, launch_frame } => {
                        if self
                            .revision
                            .session()
                            .audio_clip(clip)
                            .is_some_and(|prepared| prepared.track == new_route.id)
                        {
                            RouteOwner::SessionAudio { clip, launch_frame }
                        } else {
                            RouteOwner::Silence
                        }
                    }
                }
            } else {
                // New tracks start on Arrangement. Inspect that effective
                // candidate owner too: a pre-cut note cannot be chased merely
                // because there was no old route to match.
                new_route.owner
            };
            let mut session_notes_edited = false;
            let source_matches = match candidate_owner {
                RouteOwner::Arrangement => previous
                    .revision
                    .mutable_arrangement_sources_match(&self.revision, new_route.id),
                RouteOwner::Session { clip, .. } => {
                    crate::session_inventory::EffectiveSessionMidi::new(
                        previous.revision.session(),
                        previous.midi_admission.as_ref(),
                    )
                    .midi_clip_for_track(clip, new_route.id)
                    .zip(
                        crate::session_inventory::EffectiveSessionMidi::new(
                            self.revision.session(),
                            self.midi_admission.as_ref(),
                        )
                        .midi_clip_for_track(clip, new_route.id),
                    )
                    .is_some_and(|(old, new)| {
                        session_notes_edited =
                            new.track == new_route.id && new.edits_notes_of(&old);
                        old.track == new_route.id
                            && new.track == new_route.id
                            && old.scene == new.scene
                            && old.source_content_matches(&new)
                    })
                }
                RouteOwner::SessionAudio { .. } | RouteOwner::Silence => false,
            };
            let stable_timing = !timing_changed
                && old_loop == new_loop
                && !midi_layout_changed
                && new_route.pending.is_none();
            let fresh_install = stable_timing
                && previous
                    .revision
                    .fresh_mutable_device_install(&self.revision, new_route.id)
                && source_matches;
            // A new/restored stable authored identity may be suppressed, never chased. Keep
            // this separate from fresh device installation and from runtime/proof continuity.
            let stable_route =
                stable_timing && old_route.is_some_and(|route| route.pending.is_none());
            newly_authored_notes[new_index] = stable_route
                && matches!(
                    candidate_owner,
                    RouteOwner::Arrangement | RouteOwner::Session { .. }
                );
            // Contributor-only descriptors use a bounded Arrangement query.
            let same_midi = || {
                source_matches
                    || (matches!(candidate_owner, RouteOwner::Arrangement)
                        && previous.revision.bounded_mutable_arrangement_sources_match(
                            &self.revision,
                            new_route.id,
                            64,
                        ))
            };
            // A muted input can legitimately lack a dispatch proof. Preserve
            // the receiver without suppressing a later unmute of the held note.
            let remains_muted = source_carried
                && !self.revision.arrangement().tracks()[new_index].source_input_enabled()
                && old_index.is_some_and(|old| {
                    !previous.revision.arrangement().tracks()[old].source_input_enabled()
                })
                && ((stable_route && same_midi())
                    || previous
                        .live_input
                        .computer_keyboard
                        .as_ref()
                        .is_some_and(|keyboard| {
                            keyboard.track() == new_route.id && keyboard.has_muted_source_onset()
                        }));
            // A quiet block clears the dispatch proof of a finished one-shot.
            // Another note can already be sounding at this cut. Carry its exact
            // kernel and suppress past onsets, without requiring global silence.
            let rendered_receiver = source_carried
                && stable_route
                && self.revision.arrangement().tracks()[new_index].source_input_enabled()
                && old_index.is_some_and(|old| {
                    previous.revision.arrangement().tracks()[old].source_input_enabled()
                        && previous
                            .revision
                            .source_routing()
                            .receiver_index(old)
                            .is_some_and(|old_receiver| {
                                source_handoff.new_for_old[old_receiver] == receiver
                                    && previous.mutable_instruments[old_receiver]
                                        .as_ref()
                                        .is_some_and(|runtime| runtime.source_has_rendered())
                            })
                });
            let rendered_input =
                rendered_receiver && matches!(candidate_owner, RouteOwner::Arrangement);
            let unchanged_gates =
                stable_route && matches!(candidate_owner, RouteOwner::Arrangement) && same_midi();
            out.unchanged_gates[new_index] = unchanged_gates;
            let unchanged_input = rendered_input && unchanged_gates;
            if unchanged_input
                && previous.clocks.playing
                && !cut_arrangement_mutable_gates
                && previous.clocks.interactive_start_frame
                    != Some(previous.clocks.performance_frame)
            {
                // The exact receiver keeps its dispatched gates. With the same
                // source and clock the collector only admits future attacks,
                // so a mix or audio edit needs no per-note chase or suppression.
                out.onsets[new_index] = OnsetPlan::CarryUnchanged;
                continue;
            }
            let (candidates, candidate_count, source_frame) = Self::mutable_candidates_at_cut(
                super::super::super::continuation_plan::prefix::MutableCutQuery {
                    revision: &self.revision,
                    midi: crate::session_inventory::EffectiveSessionMidi::new(
                        self.revision.session(),
                        self.midi_admission.as_ref(),
                    ),
                    track_index: new_index,
                    track_id: new_route.id,
                    owner: candidate_owner,
                    unchanged_gates,
                    arrangement_cut: arrangement_query_cut,
                },
                previous,
                &candidate_timing,
                &mut self.spans,
            )?;
            // Check only the bounded candidate set. Scene insertion and Undo
            // can replace or move a placement behind the playhead.
            // Conflicting live gates still need dispatch proofs below.
            let can_skip_past_onsets = || {
                candidates[..candidate_count]
                    .iter()
                    .flatten()
                    .filter(|span| span.source_frame < source_frame)
                    .all(|span| {
                        previous
                            .revision
                            .can_suppress_arrangement_onset(&self.revision, span.signature.key())
                    })
            };
            let suppressible_input = unchanged_input || (rendered_input && can_skip_past_onsets());
            let retained_gates = rendered_input
                && !suppressible_input
                && old_index.is_some_and(|old| {
                    same_past_gates(
                        &previous.revision.arrangement().tracks()[old],
                        arrangement_query_cut,
                        &candidates[..candidate_count],
                    )
                });
            // Moving notes during playback must not restart the graph to chase
            // them. Skip their past attacks. Sounding voices keep their kernel
            // and end at their original gate, or earlier at the moved attack.
            let past_onset_edited = |span: &MutableCandidateSpan| {
                let key = span.signature.key();
                previous
                    .revision
                    .arrangement_notes_edited(&self.revision, key)
                    || previous
                        .revision
                        .can_suppress_arrangement_onset(&self.revision, key)
            };
            let edited_notes = live
                && previous.clocks.playing
                && !suppressible_input
                && !retained_gates
                && ((rendered_receiver && session_notes_edited)
                    || (rendered_input
                        && candidates[..candidate_count]
                            .iter()
                            .flatten()
                            .filter(|span| span.source_frame < source_frame)
                            .all(past_onset_edited)));
            out.skips_note_chase |= edited_notes
                && candidates[..candidate_count]
                    .iter()
                    .flatten()
                    .any(|span| span.source_frame < source_frame);
            let suppress_past =
                fresh_install || suppressible_input || retained_gates || edited_notes;
            if suppress_past {
                out.onsets[new_index] = OnsetPlan::SuppressPast;
            }
            let pending_start = source_carried
                && stable_timing
                && shared_sources::pending_unchanged_source_start(
                    previous,
                    &self.revision,
                    new_route.id,
                    candidate_owner,
                );
            let completed_source = !suppressible_input
                && !retained_gates
                && source_carried
                && shared_sources::completed_unchanged_source(
                    previous,
                    &self.revision,
                    new_route.id,
                    candidate_owner,
                );
            if cut_arrangement_mutable_gates && matches!(candidate_owner, RouteOwner::Arrangement) {
                // Every pre-cut onset is suppressed below; none is chased.
                continue;
            }
            for candidate in candidates[..candidate_count].iter().flatten().copied() {
                if retained_gates && candidate.source_frame < source_frame {
                    continue;
                }
                let exact = mutable_proof_deadline(previous, new_route.id, candidate.signature);
                let carried = previous.route_state.suppressions.iter().any(|entry| {
                    entry.mutable_signature() == Some(candidate.signature)
                        && entry.until_frame > previous.clocks.performance_frame
                });
                let shortening = (!timing_changed
                    && old_loop == new_loop
                    && !midi_layout_changed
                    && matches!(candidate_owner, RouteOwner::Arrangement))
                .then(|| {
                    mutable_prefix_shortening(
                        previous,
                        &self.revision,
                        candidate,
                        runtime.map_or(0, |runtime| runtime.max_release_tail_frames()),
                    )
                })
                .flatten();
                let restoration = !timing_changed
                    && old_loop == new_loop
                    && !midi_layout_changed
                    && new_route.pending.is_none()
                    && old_route.is_some_and(|route| route.pending.is_none())
                    && matches!(candidate_owner, RouteOwner::Arrangement)
                    && mutable_prefix_restoration(previous, &self.revision, candidate);
                let same_key =
                    mutable_key_has_live_proof(previous, new_route.id, candidate.signature.key())
                        || previous.route_state.suppressions.iter().any(|entry| {
                            // A long gate can outlive a wrap. An earlier pass
                            // cannot prove a conflicting onset on this pass.
                            entry.until_frame > previous.clocks.performance_frame
                                && entry.mutable_signature().is_some_and(|signature| {
                                    signature.key() == candidate.signature.key()
                                })
                        });
                if candidate.source_frame < source_frame
                    && exact.is_none()
                    && !carried
                    && shortening.is_none()
                    && !restoration
                    && !suppress_past
                    && !completed_source
                    && !pending_start
                    && !remains_muted
                    && !(newly_authored_notes[new_index]
                        && previous.revision.newly_authored_mutable_note(
                            &self.revision,
                            candidate.signature.key(),
                            matches!(candidate_owner, RouteOwner::Session { .. }),
                        ))
                {
                    let eligible = source_carried
                        && previous.clocks.playing
                        && previous.compensation.is_none()
                        && self.compensation.is_none()
                        && previous.clocks.interactive_start_frame.is_none()
                        && !timing_changed
                        && old_loop.is_none()
                        && new_loop.is_none()
                        && !midi_layout_changed
                        && new_route.pending.is_none()
                        && old_route.is_some_and(|route| route.pending.is_none())
                        && matches!(candidate_owner, RouteOwner::Arrangement)
                        && !same_key
                        && unmute_changes
                            .get_or_insert_with(|| {
                                shared_sources::contributor_mute_changes(previous, self)
                            })
                            .iter()
                            .flatten()
                            .any(|(track, muted)| *track == new_route.id && !muted)
                        && old_index
                            .and_then(|index| {
                                previous.revision.source_routing().receiver_index(index)
                            })
                            .and_then(|receiver| previous.mutable_instruments.get(receiver))
                            .and_then(Option::as_ref)
                            .is_some_and(|runtime| runtime.can_admit_contributor_chase());
                    if !eligible || pending_shared_chase.is_some() {
                        return Err(SessionPlaybackError::MutableInstrumentChase);
                    }
                    pending_shared_chase = Some(super::super::PendingSharedChase {
                        signature: candidate.signature,
                        frame: previous.clocks.performance_frame,
                    });
                }
                // A resized loop can reuse the same iteration key for a
                // different attack. Reconcile held gates at transfer and
                // leave an attack exactly at the cut for normal dispatch.
                if same_key
                    && exact.is_none()
                    && !carried
                    && shortening.is_none()
                    && !restoration
                    && !edited_notes
                    && !(rendered_input
                        && previous.revision.arrangement_loop_scope_changed(
                            &self.revision,
                            candidate.signature.key(),
                        ))
                {
                    return Err(SessionPlaybackError::MutableInstrumentChase);
                }
            }
        }

        if let (Some(old_keyboard), Some(_)) = (
            previous.live_input.computer_keyboard.as_ref(),
            self.live_input.computer_keyboard.as_ref(),
        ) && old_keyboard.has_muted_source_onset()
            && let Some(old_index) = previous
                .route_state
                .routes
                .iter()
                .position(|route| route.id == old_keyboard.track())
            && let Some(new_index) = self
                .route_state
                .routes
                .iter()
                .position(|route| route.id == old_keyboard.track())
            && !previous.revision.arrangement().tracks()[old_index].source_input_enabled()
            && !self.revision.arrangement().tracks()[new_index].source_input_enabled()
        {
            let same_source = previous
                .revision
                .source_routing()
                .source(old_index)
                .zip(self.revision.source_routing().source(new_index))
                .is_some_and(|(old, new)| {
                    old == new
                        && previous
                            .revision
                            .retained_source_identity_matches(&self.revision, old)
                        && previous
                            .revision
                            .retained_source_configuration_matches_on_callback(&self.revision, old)
                });
            let carried = self
                .revision
                .source_routing()
                .receiver_index(new_index)
                .is_some_and(|receiver| source_handoff.handles_new(receiver));
            if !same_source || !carried {
                return Err(SessionPlaybackError::InvalidCommand);
            }
        }
        let mut pending_shared_live = None;
        if let (Some(old_keyboard), Some(next_keyboard)) = (
            previous.live_input.computer_keyboard.as_ref(),
            self.live_input.computer_keyboard.as_ref(),
        ) && previous.clocks.playing
            && let Some(new_index) = self
                .route_state
                .routes
                .iter()
                .position(|route| route.id == old_keyboard.track())
            && let Some(old_index) = previous
                .route_state
                .routes
                .iter()
                .position(|route| route.id == old_keyboard.track())
            && !previous.revision.arrangement().tracks()[old_index].source_input_enabled()
            && self.revision.arrangement().tracks()[new_index].source_input_enabled()
        {
            let token = old_keyboard
                .single_muted_source_onset()
                .map_err(|_| SessionPlaybackError::InvalidCommand)?;
            if let Some(token) = token {
                let receiver = self
                    .revision
                    .source_routing()
                    .receiver_index(new_index)
                    .ok_or(SessionPlaybackError::InvalidCommand)?;
                let old_receiver = previous
                    .revision
                    .source_routing()
                    .receiver_index(old_index)
                    .ok_or(SessionPlaybackError::InvalidCommand)?;
                let authored_extra = pending_shared_chase.is_some_and(|pending| {
                    self.route_state
                        .routes
                        .iter()
                        .position(|route| route.id == pending.signature.key().track)
                        .and_then(|index| self.revision.source_routing().receiver_index(index))
                        == Some(receiver)
                });
                let eligible = previous.clocks.playing
                    && previous.compensation.is_none()
                    && self.compensation.is_none()
                    && previous.clocks.interactive_start_frame.is_none()
                    && !timing_changed
                    && old_loop.is_none()
                    && new_loop.is_none()
                    && !midi_layout_changed
                    && source_handoff.handles_new(receiver)
                    && next_keyboard.requests_preservation_from(old_keyboard)
                    && next_keyboard.can_preserve_from(old_keyboard)
                    && unmute_changes
                        .get_or_insert_with(|| {
                            shared_sources::contributor_mute_changes(previous, self)
                        })
                        .iter()
                        .flatten()
                        .any(|(track, muted)| *track == old_keyboard.track() && !muted)
                    && previous
                        .mutable_instruments
                        .get(old_receiver)
                        .and_then(Option::as_ref)
                        .is_some_and(|runtime| {
                            runtime.can_admit_contributor_chases(1 + usize::from(authored_extra))
                        });
                if !eligible {
                    return Err(SessionPlaybackError::InvalidCommand);
                }
                pending_shared_live = Some(super::super::PendingSharedLive {
                    input: old_keyboard
                        .source_input_id()
                        .ok_or(SessionPlaybackError::InvalidCommand)?,
                    token,
                    frame: previous.clocks.performance_frame,
                });
            }
        }
        out.pending_shared_chase = pending_shared_chase;
        out.pending_shared_live = pending_shared_live;
        Ok(())
    }
}
