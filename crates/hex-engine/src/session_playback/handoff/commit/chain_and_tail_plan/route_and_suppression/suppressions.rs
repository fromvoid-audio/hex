//! Suppression extension, powered-off receiver tracking, and MIDI release handoff planning.

use super::super::mutable_chase::OnsetPlan;
use super::*;

impl SessionPlayback {
    #[inline(never)]
    pub(super) fn plan_suppressions_and_releases_into(
        &mut self,
        previous: &Self,
        timing: &TimingAndContinuityPlan,
        chase: &MutableChasePlan,
        input: RouteAndSuppressionInput<'_>,
        out: &mut RouteAndSuppressionPlan,
    ) -> Result<(), SessionPlaybackError> {
        let source_changed = out.source_changed;
        let mut next_order = out.next_order;
        let RouteAndSuppressionInput {
            midi_layout_changed,
            ..
        } = input;
        let old_loop = timing.old_loop;
        let new_loop = timing.new_loop;
        let old_floor = timing.old_floor;
        let timing_changed = timing.timing_changed;
        let arrangement_cut = timing.arrangement_cut;
        let cut_arrangement_mutable_gates = timing.cut_arrangement_mutable_gates;
        let arrangement_query_cut = timing.arrangement_query_cut;
        let analytic_owner_matches = &timing.analytic_owner_matches;
        let source_handoff = &timing.source_handoff;
        let analytic_import_new_for_old = &timing.analytic_import_new_for_old;
        let newly_authored_notes = &chase.newly_authored_notes;
        let old_clock = previous.timing_view();
        let candidate_timing = timing.candidate_timing(&self.revision);
        let midi_route_changed = &mut out.midi_route_changed;
        let track_map = &mut out.track_map;
        let arrangement_instrument_changed = &mut out.arrangement_instrument_changed;
        // Previous suppressions are sorted by their occurrence key. Keep this
        // boundary: later tracks may append fresh entries before an existing
        // carried key is extended, so the full scratch vector is not sorted.
        let carried_suppression_count = self.scratch.suppressions.len();
        let powered_off_receivers = &mut out.powered_off_receivers;
        for (index, slot) in powered_off_receivers.iter_mut().enumerate() {
            let old = previous.revision.arrangement().tracks().get(index);
            let new = self.revision.arrangement().tracks().get(track_map[index]);
            *slot = old.zip(new).is_some_and(|(old, new)| {
                old.instrument_slot_enabled()
                    && new.instrument_id == old.instrument_id
                    && new.source_id() == old.source_id()
                    && new.instrument_bypassed
            });
        }
        let faded_chain_track = self
            .device_transitions
            .native_removal
            .and_then(|pending| pending.faded_chain_track(previous));
        let candidate_loop_end = self
            .active_loop_region_at(arrangement_cut)
            .map(hex_project::LoopRegion::end);
        handoff_arrangement_instrument_changes(
            ArrangementInstrumentHandoff {
                revision: &self.revision,
                releases: &mut self.scratch.releases,
                suppressions: &mut self.scratch.suppressions,
                capacity: self.route_state.release_capacity,
                arrangement_cut,
                candidate_loop_end,
                arrangement_instrument_changed,
                track_map,
                faded_chain_track,
                old_floor,
                carried_suppression_count,
                powered_off_receivers,
            },
            previous,
            &mut next_order,
        )?;
        if arrangement_cut != previous.clocks.arrangement_frame {
            let loop_end = self
                .active_loop_region_at(arrangement_cut)
                .map(hex_project::LoopRegion::end);
            cut_arrangement_voices_for_remap(
                previous,
                RemapCandidate {
                    revision: &self.revision,
                    releases: &mut self.scratch.releases,
                    suppressions: &mut self.scratch.suppressions,
                    capacity: self.route_state.release_capacity,
                    cut: arrangement_cut,
                    loop_end,
                },
                track_map,
                arrangement_instrument_changed,
                &mut next_order,
            )?;
        }
        for (new_index, plan) in chase
            .onsets
            .iter()
            .copied()
            .enumerate()
            .take(self.route_state.routes.len())
        {
            let suppress_past = match plan {
                // Existing suppressions were already copied with the routes.
                OnsetPlan::CarryUnchanged => continue,
                OnsetPlan::Check => false,
                OnsetPlan::SuppressPast => true,
            };
            let receiver = self
                .revision
                .source_routing()
                .receiver_index(new_index)
                .unwrap_or(new_index);
            if analytic_import_new_for_old.contains(&receiver) {
                continue;
            }
            if self
                .mutable_instruments
                .get(receiver)
                .is_none_or(Option::is_none)
            {
                continue;
            }
            let route = self
                .scratch
                .routes
                .get(new_index)
                .copied()
                .ok_or(SessionPlaybackError::UnknownTrack)?;
            let pending_start = source_handoff.handles_new(receiver)
                && !timing_changed
                && old_loop == new_loop
                && !midi_layout_changed
                && route.pending.is_none()
                && shared_sources::pending_unchanged_source_start(
                    previous,
                    &self.revision,
                    route.id,
                    route.owner,
                );
            let completed_source = !suppress_past
                && source_handoff.handles_new(receiver)
                && shared_sources::completed_unchanged_source(
                    previous,
                    &self.revision,
                    route.id,
                    route.owner,
                );
            let (candidates, candidate_count, source_frame) = Self::mutable_candidates_at_cut(
                super::super::super::continuation_plan::prefix::MutableCutQuery {
                    revision: &self.revision,
                    midi: crate::session_inventory::EffectiveSessionMidi::new(
                        self.revision.session(),
                        self.midi_admission.as_ref(),
                    ),
                    track_index: new_index,
                    track_id: route.id,
                    owner: route.owner,
                    unchanged_gates: chase.unchanged_gates[new_index],
                    arrangement_cut: arrangement_query_cut,
                },
                previous,
                &candidate_timing,
                &mut self.spans,
            )?;
            for candidate in candidates[..candidate_count].iter().flatten().copied() {
                if cut_arrangement_mutable_gates && matches!(route.owner, RouteOwner::Arrangement) {
                    // Its donor voice, if any, is released at the cut below.
                    if candidate.source_frame < source_frame {
                        add_or_extend_suppression(
                            &mut self.scratch.suppressions,
                            self.route_state.release_capacity,
                            MidiOccurrenceSuppression::mutable(
                                candidate.signature,
                                candidate.end_frame,
                            ),
                        )?;
                    }
                    continue;
                }
                if pending_start {
                    // Preserve the pending collector decision: active gates
                    // dispatch once; ended gates stay silent. No history exists
                    // to suppress or manufacture.
                    continue;
                }
                if !timing_changed
                    && old_loop == new_loop
                    && !midi_layout_changed
                    && route.pending.is_none()
                    && previous
                        .route_state
                        .routes
                        .iter()
                        .any(|old| old.id == route.id && old.pending.is_none())
                    && matches!(route.owner, RouteOwner::Arrangement)
                    && candidate.source_frame < source_frame
                    && mutable_prefix_restoration(previous, &self.revision, candidate)
                {
                    add_or_extend_suppression(
                        &mut self.scratch.suppressions,
                        self.route_state.release_capacity,
                        MidiOccurrenceSuppression::mutable(
                            candidate.signature,
                            candidate.end_frame,
                        ),
                    )?;
                    continue;
                }
                let shortening = (!timing_changed
                    && old_loop == new_loop
                    && !midi_layout_changed
                    && matches!(route.owner, RouteOwner::Arrangement))
                .then(|| {
                    mutable_prefix_shortening(
                        previous,
                        &self.revision,
                        candidate,
                        self.mutable_instruments[receiver]
                            .as_ref()
                            .map_or(0, |runtime| runtime.max_release_tail_frames()),
                    )
                })
                .flatten();
                if let Some(shortening) = shortening {
                    add_or_extend_suppression(
                        &mut self.scratch.suppressions,
                        self.route_state.release_capacity,
                        MidiOccurrenceSuppression::mutable_shortening(
                            candidate.signature,
                            candidate.end_frame,
                            shortening.deadline_frame,
                        ),
                    )?;
                    continue;
                }
                let proof_deadline =
                    mutable_proof_deadline(previous, route.id, candidate.signature);
                let carried_deadline = previous
                    .route_state
                    .suppressions
                    .iter()
                    .filter(|entry| {
                        entry.mutable_signature() == Some(candidate.signature)
                            && entry.until_frame > previous.clocks.performance_frame
                    })
                    .map(|entry| entry.until_frame)
                    .max();
                let new_note = newly_authored_notes[new_index]
                    && previous.revision.newly_authored_mutable_note(
                        &self.revision,
                        candidate.signature.key(),
                        matches!(route.owner, RouteOwner::Session { .. }),
                    );
                let fresh_deadline = ((suppress_past || new_note || completed_source)
                    && candidate.source_frame < source_frame)
                    .then_some(candidate.end_frame);
                let Some(old_deadline) = proof_deadline
                    .into_iter()
                    .chain(carried_deadline)
                    .chain(fresh_deadline)
                    .max()
                else {
                    continue;
                };
                add_or_extend_suppression(
                    &mut self.scratch.suppressions,
                    self.route_state.release_capacity,
                    MidiOccurrenceSuppression::mutable(
                        candidate.signature,
                        old_deadline.max(candidate.end_frame),
                    ),
                )?;
            }
        }
        for entry in &previous.route_state.releases {
            // Only the already-faded current route is cut. Detached suffixes
            // and every unrelated release retain their ordinary lifecycle.
            if (faded_chain_track == Some(entry.track_id) && entry.location.tail_group().is_none())
                || entry.end_frame() <= previous.clocks.performance_frame
            {
                continue;
            }
            if self.scratch.releases.len() >= self.route_state.release_capacity {
                return Err(SessionPlaybackError::ReleaseBankFull);
            }
            let contributor_index = previous
                .route_state
                .routes
                .iter()
                .position(|route| route.id == entry.track_id);
            let route_changed = contributor_index
                .and_then(|index| midi_route_changed.get(index))
                .copied()
                .unwrap_or(false);
            let arrangement_remapped = arrangement_cut != previous.clocks.arrangement_frame
                && entry.timeline == ReleaseTimeline::Arrangement;
            let remapped_gate = if route_changed && !arrangement_remapped {
                remap_release_gate(previous, self, entry, candidate_timing)?
            } else {
                None
            };
            let voice = if arrangement_remapped {
                // A retained release can have advanced while musical time was
                // paused; cut at its actual source age, not the raw clock.
                entry
                    .voice
                    .reconcile_at(entry.sample_frame(previous.clocks.performance_frame)?, None)
                    .map_err(|_| SessionPlaybackError::ArithmeticOverflow)?
            } else if route_changed && entry.continuation.is_some() {
                entry
                    .voice
                    .reconcile_at(previous.clocks.performance_frame, remapped_gate)
                    .map_err(|_| SessionPlaybackError::ArithmeticOverflow)?
            } else {
                Some(entry.voice)
            };
            let Some(voice) = voice else {
                continue;
            };
            let mut copied = *entry;
            copied.voice = if entry.timeline == ReleaseTimeline::Arrangement {
                let wrap = self
                    .active_loop_region_at(arrangement_cut)
                    .map(|region| {
                        region
                            .end()
                            .checked_sub(arrangement_cut)
                            .and_then(|remaining| {
                                previous.clocks.performance_frame.checked_add(remaining)
                            })
                            .ok_or(SessionPlaybackError::ArithmeticOverflow)
                    })
                    .transpose()?;
                if let Some(wrap) = wrap.filter(|wrap| entry.end_frame() > *wrap) {
                    voice.ending_by(entry.sample_frame(wrap)?)
                } else {
                    voice
                }
            } else {
                voice
            };
            if arrangement_remapped || (route_changed && remapped_gate.is_none()) {
                copied.continuation = None;
            }
            let old_index = contributor_index;
            let new_index = old_index
                .and_then(|index| track_map.get(index).copied())
                .filter(|index| *index != usize::MAX);
            // A captured suffix is an independent audio owner even when its
            // contributor still exists. Contributor identity only maps MIDI;
            // it must never move a retired group back into a current-track row.
            let audio_index = if copied.location.tail_group().is_some() {
                usize::MAX
            } else {
                new_index.unwrap_or(usize::MAX)
            };
            copied.location = ReleaseLocation::new(audio_index, copied.location.tail_group())?;
            self.scratch.releases.push(copied);
            if route_changed && let Some(continuation) = copied.continuation {
                add_or_extend_suppression(
                    &mut self.scratch.suppressions,
                    self.route_state.release_capacity,
                    MidiOccurrenceSuppression::analytic(
                        crate::mutable_instrument::MutableOccurrenceKey {
                            track: entry.track_id,
                            clip: continuation.key.clip,
                            note: continuation.key.note,
                            iteration: continuation.key.iteration,
                            loop_pass: 0,
                        },
                        voice.end_frame(),
                    ),
                )?;
            }
        }

        if source_changed || midi_route_changed.iter().any(|changed| *changed) {
            handoff_session_midi_route_changes(
                SessionMidiRouteHandoff {
                    revision: &self.revision,
                    midi_admission: self.midi_admission.as_ref(),
                    spans: &mut self.spans,
                    releases: &mut self.scratch.releases,
                    suppressions: &mut self.scratch.suppressions,
                    capacity: self.route_state.release_capacity,
                    midi_route_changed,
                    track_map,
                    powered_off_receivers,
                    analytic_owner_matches,
                },
                previous,
                &old_clock,
                &candidate_timing,
                &mut next_order,
            )?;
        }
        self.scratch.releases.sort_unstable_by_key(|entry| {
            (
                entry.location.track_index(),
                entry.location.tail_group(),
                entry.order,
            )
        });
        self.scratch.suppressions.sort_unstable_by_key(|entry| {
            (
                entry.track,
                entry.clip,
                entry.note,
                entry.iteration,
                entry.loop_pass,
                entry.mutable_signature(),
            )
        });
        out.source_changed = source_changed;
        out.next_order = next_order;
        out.faded_chain_track = faded_chain_track;
        Ok(())
    }
}
