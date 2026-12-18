//! Analytic-to-mutable harmonic and voice-seed import planning across a
//! constant-timing publication boundary.
use super::super::*;

pub(super) struct AnalyticImportTiming<'a> {
    pub(super) timing_changed: bool,
    pub(super) old_loop: Option<hex_project::LoopRegion>,
    pub(super) new_loop: Option<hex_project::LoopRegion>,
    pub(super) old_clock: &'a SessionTimingView<'a>,
}

pub(super) struct AnalyticImportOutputs<'a> {
    pub(super) harmonic_import_old: &'a mut [bool; MAX_TRACKS],
    pub(super) analytic_imported_old: &'a mut [bool; MAX_TRACKS],
    pub(super) analytic_import_new_for_old: &'a mut [usize; MAX_TRACKS],
}

impl SessionPlayback {
    /// Preflight opt-in harmonic-law and analytic voice-seed adoption from
    /// analytic donor tracks into mutable candidate instruments without
    /// mutating either playback runtime.
    pub(super) fn plan_analytic_and_harmonic_imports_into(
        &mut self,
        previous: &Self,
        timing: AnalyticImportTiming<'_>,
        outputs: AnalyticImportOutputs<'_>,
    ) -> Result<(), SessionPlaybackError> {
        let AnalyticImportTiming {
            timing_changed,
            old_loop,
            new_loop,
            old_clock,
        } = timing;
        let AnalyticImportOutputs {
            harmonic_import_old,
            analytic_imported_old,
            analytic_import_new_for_old,
        } = outputs;
        // Opt-in analytic-to-mutable adoption copies the actual committed
        // source law and phases into an inactive, fully charged candidate.
        // The graph identity/source checks remain independent of provider checks.
        harmonic_import_old.fill(false);
        analytic_imported_old.fill(false);
        analytic_import_new_for_old.fill(usize::MAX);
        if !timing_changed && old_loop == new_loop {
            for (new_index, new_route) in self.route_state.routes.iter().enumerate() {
                let Some(target) = self
                    .mutable_instruments
                    .get(new_index)
                    .and_then(Option::as_ref)
                else {
                    continue;
                };
                let source = self.revision.source_routing().source(new_index);
                let old_index = source
                    .and_then(|source| {
                        previous
                            .route_state
                            .routes
                            .iter()
                            .enumerate()
                            .find_map(|(index, _)| {
                                (previous.revision.source_routing().source(index) == Some(source)
                                    && previous.revision.source_routing().receiver_index(index)
                                        == Some(index))
                                .then_some(index)
                            })
                    })
                    .or_else(|| {
                        previous
                            .route_state
                            .routes
                            .iter()
                            .position(|old| old.id == new_route.id)
                    });
                let Some(old_index) = old_index else {
                    continue;
                };
                let old_route = effective_midi_route(
                    &previous.revision,
                    &previous.route_state.routes,
                    old_index,
                )?;
                if previous
                    .mutable_instruments
                    .get(old_index)
                    .is_some_and(Option::is_some)
                    || old_route.pending.is_some()
                    || previous
                        .revision
                        .analytic_context_for_track(old_route.id)
                        .is_none()
                {
                    continue;
                }
                let shared = previous.revision.source_routing().is_shared(old_index)
                    || self.revision.source_routing().is_shared(new_index);
                let same_source = if shared {
                    shared_sources::analytic_import_sources_match(
                        self, previous, old_index, new_index,
                    )?
                } else {
                    match old_route.owner {
                        RouteOwner::Arrangement => previous
                            .revision
                            .mutable_arrangement_retarget_matches(&self.revision, new_route.id),
                        RouteOwner::Session { clip, .. } => {
                            previous.revision.mutable_track_retarget_topology_matches(
                                &self.revision,
                                new_route.id,
                            ) && crate::session_inventory::EffectiveSessionMidi::new(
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
                                old.track == new_route.id
                                    && new.track == new_route.id
                                    && old.scene == new.scene
                                    && old.source_content_matches(&new)
                                    && old.instrument_identity_matches(&new)
                                    && old.instrument_enabled()
                                    && new.instrument_enabled()
                            })
                        }
                        RouteOwner::Silence => previous
                            .revision
                            .mutable_track_retarget_topology_matches(&self.revision, new_route.id),
                        RouteOwner::SessionAudio { .. } => false,
                    }
                };
                if !same_source {
                    if shared
                        && super::super::harmonic_import::has_active_history(
                            previous,
                            old_index,
                            &mut self.spans,
                        )?
                    {
                        return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                            "shared source history adoption requires unchanged contributor content",
                        ));
                    }
                    continue;
                }
                if super::super::harmonic_import::preflight(
                    previous,
                    old_index,
                    &mut self.spans,
                    target,
                )? {
                    let new_chain = self
                        .device_chains
                        .get(new_index)
                        .ok_or(SessionPlaybackError::DeviceRuntime)?;
                    let old_chain = previous
                        .device_chains
                        .get(old_index)
                        .ok_or(SessionPlaybackError::DeviceRuntime)?;
                    if !shared && !new_chain.can_inherit_from(old_chain) {
                        return Err(SessionPlaybackError::DeviceRuntime);
                    }
                    analytic_import_new_for_old[old_index] = new_index;
                    harmonic_import_old[old_index] = true;
                    analytic_imported_old[old_index] = true;
                    if shared {
                        for &contributor in
                            previous.revision.source_routing().contributors(old_index)
                        {
                            analytic_imported_old[usize::from(contributor)] = true;
                        }
                    }
                }
            }
        }

        if !timing_changed {
            for (old_index, _) in previous.route_state.routes.iter().enumerate() {
                if analytic_import_new_for_old[old_index] != usize::MAX {
                    continue;
                }
                let old_route = effective_midi_route(
                    &previous.revision,
                    &previous.route_state.routes,
                    old_index,
                )?;
                let Some(new_index) = super::chain_and_tail_plan::matching_route(
                    &self.route_state.routes,
                    old_index,
                    old_route.id,
                )
                .filter(|&index| self.route_state.routes[index].pending.is_none()) else {
                    continue;
                };
                let Some(runtime) = self
                    .mutable_instruments
                    .get(new_index)
                    .and_then(Option::as_ref)
                else {
                    continue;
                };
                if Self::analytic_import_plan(
                    previous,
                    old_index,
                    &self.revision,
                    new_index,
                    old_clock,
                    &mut self.spans,
                    &mut self.analytic_state.analytic_import,
                )? {
                    let plan = &self.analytic_state.analytic_import;
                    if runtime.can_import_analytic(&plan.seeds[..plan.len]) {
                        analytic_import_new_for_old[old_index] = new_index;
                        analytic_imported_old[old_index] = true;
                    }
                }
            }
        }

        Ok(())
    }
}
