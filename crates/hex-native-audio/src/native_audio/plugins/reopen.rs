//! Fresh-output restore pairs the canonical snapshot with any live state captured
//! before an explicit output restart. Source, child, worker
//! and endpoint custody remain in that output's existing Root. At most one
//! source advances per poll; no old-output binding or default instance is reused.
use super::*;

pub(super) struct Reopen {
    pub(super) context: AudioSourceContext,
    output: Option<u64>,
    next: usize,
    current: Option<Binding>,
    pub(super) ready: bool,
    cleanup: bool,
}

#[cfg(test)]
impl Reopen {
    pub(super) fn restoring_for_test(context: AudioSourceContext, output: u64) -> Self {
        Self {
            output: Some(output),
            ..Self::pending_for_test(context)
        }
    }

    pub(super) fn pending_for_test(context: AudioSourceContext) -> Self {
        Self {
            context,
            output: None,
            next: 0,
            current: None,
            ready: false,
            cleanup: false,
        }
    }
}

impl Source {
    fn is_reopening_for(&self, generation: u64) -> bool {
        self.project_generation == generation && self.operation.is_reopen()
    }
}

impl NativeAudioSink {
    pub(in crate::native_audio) fn preserve_restart_states(
        &mut self,
        snapshot: &CanonicalAudioSourceSnapshot,
    ) -> Result<(), String> {
        let context = snapshot.context();
        if self.output.is_none()
            || self.plugins.hold_reopen(context)
            || !self.plugins.sources.iter().any(|s| {
                s.accepted && s.project_generation == context.project_generation && !s.retiring
            })
        {
            return Ok(());
        }
        let cancellation = self
            .request_cancellation
            .clone()
            .ok_or("missing audio restart request")?
            .for_audio_restart();
        let captured =
            self.capture_current_plugin_states(snapshot.restart_plugin_capture(&cancellation));
        self.finish_current_plugin_state_save(context, false);
        let mut captured = captured?;
        edits::check_cancel(Some(&cancellation))?;
        captured.retain(|entry| !entry.expected.processing_eq(&entry.captured));
        self.plugins.restart_states =
            (!captured.is_empty()).then_some((context.project_generation, captured));
        Ok(())
    }
}

impl Plugins {
    pub(super) fn restart_capture(
        &self,
        generation: u64,
        owner: ProcessorChainOwner,
        device: u64,
        state: &NativeDeviceState,
    ) -> Option<&hex_session::service::PluginStateCapture> {
        let (saved_generation, captures) = self.restart_states.as_ref()?;
        if *saved_generation != generation {
            return None;
        }
        captures.iter().find(|entry| {
            entry.owner == owner && entry.device_id == device && entry.expected.processing_eq(state)
        })
    }

    pub(super) fn saved_catalog_selection(
        &self,
        state: &NativeDeviceState,
        destination: PluginEffectDestination,
    ) -> Result<hex_plugin_catalog::PluginSelection, String> {
        let identity = Hosting::saved_identity_on_control(state)?;
        let catalog = hex_plugin_catalog::Catalog::load(
            self.catalog.as_deref().ok_or("vst3 catalog unavailable")?,
        )?;
        catalog.resolve_plugin(
            identity.class.bytes(),
            identity.binary.executable_sha256,
            identity.binary.info_sha256,
            if destination.is_instrument() {
                hex_plugin_catalog::PluginRole::Instrument
            } else {
                hex_plugin_catalog::PluginRole::Effect
            },
        )
    }

    pub(in crate::native_audio) fn prepare_saved_verified_effects(
        &self,
        input: ResidentEffectPreparation<'_>,
        prepare: &mut dyn FnMut(
            &hex_engine::AudioCandidateEffects<'_, '_>,
        ) -> Result<PreparedRevision, hex_engine::Invalid>,
    ) -> Result<PreparedRevision, String> {
        let mut effects = Vec::new();
        input.visit_plugin_devices(|destination, device, state| {
            if destination.is_instrument() {
                return Err("verified vst3 instrument restoration is unavailable".into());
            }
            effects
                .try_reserve(1)
                .map_err(|_| "saved vst3 metadata allocation refused")?;
            effects.push(hex_audio::plugin_effects::UnavailableEffect {
                owner: destination.owner(),
                device_id: device,
                state,
            });
            Ok(())
        })?;
        Hosting::prepare_unavailable_on_control(&effects, prepare)
    }

    pub(in crate::native_audio) fn request_reopen(
        &mut self,
        snapshot: &CanonicalAudioSourceSnapshot,
    ) {
        if self
            .restart_states
            .as_ref()
            .is_some_and(|(generation, _)| *generation != snapshot.context().project_generation)
        {
            self.restart_states = None;
        }
        let input = snapshot.effect_preparation();
        self.saved_off_document = input
            .powered_off_main()
            .map(|(device, _)| (ProcessorChainOwner::Main, device))
            .or_else(|| {
                if snapshot.audio_mode() != DocumentAudioMode::Resident {
                    return None;
                }
                input
                    .powered_off_return()
                    .map(|(owner, device, _)| (owner, device))
            })
            .and_then(|(owner, device)| NativeProcessorIdentity::new(owner, device).ok())
            .map(|identity| (input.context().project_generation, identity));
        if self.saved_off_document.is_some() {
            self.reopen = None;
            return;
        }
        #[cfg(all(test, feature = "allocation-probe"))]
        if let Some(observed) = &self.progress
            && let Ok(mut observed) = observed.try_lock()
        {
            observed.restore_refused = false;
        }
        let mut has_effects = false;
        let visited = input.visit_plugin_devices(|_, _, _| {
            has_effects = true;
            Ok(())
        });
        self.reopen =
            (visited.is_ok() && has_effects && self.host.is_some() && self.catalog.is_some())
                .then_some(Reopen {
                    context: input.context(),
                    output: None,
                    next: 0,
                    current: None,
                    ready: false,
                    cleanup: false,
                });
    }

    /// Once the output fails to open or is relinquished it can no longer
    /// drive poll_reopen. A plan may still be waiting for its first poll.
    /// Keep restart_states for Save and retry, and retain editor receipts.
    pub(in crate::native_audio) fn abandon_restore(
        &mut self,
        generation: u64,
        output: Option<u64>,
    ) {
        if self.reopen.as_ref().is_some_and(|restore| {
            restore.context.project_generation == generation
                && (restore.output.is_none() || restore.output == output)
        }) {
            self.reopen = None;
            self.retire_document_sources(generation);
        }
    }

    pub(in crate::native_audio) fn reopen_ready(&self) -> Option<AudioSourceContext> {
        self.reopen
            .as_ref()
            .filter(|restore| restore.ready)
            .map(|restore| restore.context)
    }
    pub(in crate::native_audio) fn hold_reopen(&self, context: AudioSourceContext) -> bool {
        self.reopen
            .as_ref()
            .is_some_and(|restore| restore.context.project_generation == context.project_generation)
    }
    pub(in crate::native_audio) fn check_reopen_publication(
        &self,
        context: AudioSourceContext,
        restoring: bool,
    ) -> Result<(), String> {
        if (self.hold_reopen(context) || restoring)
            && (!restoring || self.reopen_ready() != Some(context))
        {
            return Err("vst3 state restoration owns publication".into());
        }
        Ok(())
    }
    pub(in crate::native_audio) fn finish_reopen(
        &mut self,
        context: AudioSourceContext,
        accepted: bool,
    ) -> bool {
        let Some(restore) = self
            .reopen
            .as_mut()
            .filter(|restore| restore.context == context && (!accepted || restore.ready))
        else {
            return false;
        };
        if accepted {
            if let Some((generation, captures)) = &mut self.restart_states {
                captures.retain(|capture| {
                    !self.sources.iter().any(|source| {
                        source.is_reopening_for(*generation)
                            && source.accepted
                            && !source.retiring
                            && source.owner == capture.owner
                            && source.device == capture.device_id
                    })
                });
                if captures.is_empty() {
                    self.restart_states = None;
                }
            }
            self.reopen = None;
            self.installed_removals_checked = None;
        } else {
            restore.ready = false;
            restore.cleanup = true;
            for source in &mut self.sources {
                if source.is_reopening_for(context.project_generation) {
                    source.retiring = true;
                }
            }
        }
        true
    }
    pub(in crate::native_audio) fn poll_reopen(
        &mut self,
        output: &mut WorkerPreparedOutput,
        snapshot: Option<&CanonicalAudioSourceSnapshot>,
    ) {
        let Some(mut restore) = self.reopen.take() else {
            return;
        };
        let generation = restore.context.project_generation;
        let Some(snapshot) = snapshot.filter(|snapshot| snapshot.context() == restore.context)
        else {
            for source in &mut self.sources {
                if source.is_reopening_for(generation) {
                    source.retiring = true;
                }
            }
            return;
        };
        if restore.ready {
            self.reopen = Some(restore);
            return;
        }
        let Some(control) = output.publication.control() else {
            self.reopen = Some(restore);
            return;
        };
        let Some(identity) = control.output_identity() else {
            self.reopen = Some(restore);
            return;
        };
        if restore.output.is_some_and(|old| old != identity) {
            restore.cleanup = true;
        }
        restore.output = Some(identity);
        if restore.cleanup {
            for source in &mut self.sources {
                if source.is_reopening_for(generation) {
                    source.retiring = true;
                }
            }
            if self
                .sources
                .iter()
                .any(|source| source.is_reopening_for(generation))
            {
                self.reopen = Some(restore);
            }
            return;
        }
        let input = snapshot.effect_preparation();
        let mut next = None;
        let mut index = 0;
        let visited = input.visit_plugin_devices(|owner, device, state| {
            if index == restore.next {
                next = Some((owner, device, state));
            }
            index += 1;
            Ok(())
        });
        if visited.is_err() {
            restore.cleanup = true;
            self.reopen = Some(restore);
            return;
        }
        let Some((destination, device, state)) = next else {
            // Refused sources must reach their actual return before the
            // admitted unavailable graph can be installed instead.
            if self
                .sources
                .iter()
                .any(|source| source.retiring && source.is_reopening_for(generation))
            {
                self.reopen = Some(restore);
            } else {
                // A restart has no previous output to replay. Recompile from
                // canonical state even when every plug-in is unavailable.
                restore.ready = true;
                self.reopen = Some(restore);
            }
            return;
        };
        let owner = destination.owner();
        if let Some(binding) = restore.current {
            let Some(source) = self
                .sources
                .iter_mut()
                .find(|source| source.binding == binding)
            else {
                restore.cleanup = true;
                self.reopen = Some(restore);
                return;
            };
            #[cfg(not(all(test, feature = "allocation-probe")))]
            let presentation = None;
            #[cfg(all(test, feature = "allocation-probe"))]
            let presentation = self.presentation;
            let result = self
                .host
                .as_ref()
                .ok_or_else(|| "qualified vst3 helper unavailable".to_owned())
                .and_then(|host| advance_source(host, presentation, control, source));
            match result {
                Ok(Some(restored)) if restored.processing_eq(state) => {
                    source.accepted = true;
                    source.editor_retirement.ever_accepted = true;
                    restore.current = None;
                    restore.next += 1;
                }
                Ok(None) => {}
                Ok(Some(_)) => {
                    source.retiring = true;
                    restore.current = None;
                    restore.next += 1;
                }
                Err(error) => {
                    #[cfg(all(test, feature = "allocation-probe"))]
                    if let Some(observed) = &self.progress
                        && let Ok(mut observed) = observed.try_lock()
                    {
                        observed.restore_refused = true;
                    }
                    if let Some(log) = &self.diagnostics {
                        let _ = log.record_typed(
                            hex_diagnostics::Level::Warn,
                            hex_diagnostics::Category::Audio,
                            &format!(
                                "vst3_reopen v=1 stage=restore_refused binding={binding:?} reason={error}"
                            ),
                        );
                    }
                    source.retiring = true;
                    restore.current = None;
                    restore.next += 1;
                }
            }
            self.reopen = Some(restore);
            return;
        }
        if !self.configured {
            restore.next += 1;
            self.reopen = Some(restore);
            return;
        }
        if self.sources.len() >= self.sources.capacity() {
            self.reclaim_retired_sources(control, Some(snapshot), true);
            if self.sources.len() >= self.sources.capacity() {
                if !self.has_reclaimable_retiring_source() {
                    restore.next += 1;
                }
                self.reopen = Some(restore);
                return;
            }
        }
        // Catalog results are copied choices only. Drop the bounded catalog
        // before Host inspects files and starts its original restore protocol.
        let binding = if state.type_id() == hex_audio::plugin_effects::clap_state::TYPE_ID {
            self.load_catalog_cached()
                .and_then(|catalog| clap::saved(&catalog, state))
                .map_err(hex_audio::prepared::NativeControlError::failed)
                .and_then(|selection| {
                    clap::begin(
                        control,
                        &selection,
                        owner,
                        device,
                        restore.context.editor_revision.max(1),
                        Some(hex_audio::plugin_effects::ClapRestore {
                            canonical: state,
                            live: self
                                .restart_capture(generation, owner, device, state)
                                .map(|entry| &entry.captured),
                        }),
                    )
                })
                .map(|binding| (binding, None))
        } else {
            let selected = self
                .saved_catalog_selection(state, destination)
                .map_err(hex_audio::prepared::NativeControlError::failed);
            selected.and_then(|selected| {
                let authored = edits::requested_selection(&input, device)
                    .map_err(hex_audio::prepared::NativeControlError::failed)?;

                let live = self
                    .restart_capture(generation, owner, device, state)
                    .map(|entry| entry.captured.clone());
                let (restore_state, canonical) = edits::select_edit_restore_states(state, live);
                self.host
                    .as_ref()
                    .ok_or_else(|| {
                        hex_audio::prepared::NativeControlError::failed(
                            "qualified vst3 helper unavailable",
                        )
                    })?
                    .begin_with_canonical_state_on_control(
                        control,
                        hex_audio::plugin_effects::BeginEffectRequest {
                            selection: catalog_selection(&selected),
                            owner,
                            device_id: device,
                            graph: restore.context.editor_revision.max(1),
                            sample_rate: output.sample_rate,
                            profile: hosting_profile(destination),
                            restore: Some(restore_state),
                            timings: None,
                        },
                        canonical,
                    )
                    .map(|binding| (binding, authored))
            })
        };
        match binding {
            Ok((binding, authored)) => {
                self.sources.push(Source {
                    binding,
                    owner,
                    device,
                    project_generation: restore.context.project_generation,
                    operation: SourceOperation::Reopen,
                    authored,
                    accepted: false,
                    retiring: false,
                    queued: false,
                    observes_latency: false,
                    editor_open: false,
                    editor_transfer: false,
                    editor_open_on_insert: false,
                    edit_backlog: false,
                    edit_recovery: None,
                    open_editor_group: None,
                    provider: None,
                    editor_retirement: Default::default(),
                    pending_touch: None,
                    #[cfg(all(test, feature = "allocation-probe"))]
                    observed_latency_receipt: false,
                    #[cfg(all(test, feature = "allocation-probe"))]
                    attempts: 0,
                });
                restore.current = Some(binding);
            }
            // Work contention allocated no slot or native owner. Retry this
            // same saved device; it is not a missing-source terminal.
            Err(hex_audio::prepared::NativeControlError::PreparationBusy) => {}
            Err(hex_audio::prepared::NativeControlError::PreparationCellsFull) => {
                let reclaimed = self.reclaim_retired_sources(control, Some(snapshot), true);
                if reclaimed == 0 && !self.has_reclaimable_retiring_source() {
                    restore.next += 1;
                }
            }
            Err(_) => restore.next += 1,
        }
        self.reopen = Some(restore);
    }
}

pub(super) fn catalog_selection(
    selected: &hex_plugin_catalog::PluginSelection,
) -> EffectSelection<'_> {
    EffectSelection {
        module: &selected.module,
        executable: &selected.executable_relative_path,
        cid: selected.cid,
        executable_sha256: &selected.executable_sha256,
        info_sha256: &selected.info_sha256,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_open_cannot_abandon_another_document_or_a_live_restore() {
        let context = AudioSourceContext {
            project_generation: 3,
            editor_revision: 10,
        };
        let mut plugins = Plugins {
            reopen: Some(Reopen::pending_for_test(context)),
            ..Default::default()
        };
        plugins.abandon_restore(2, None);
        assert!(plugins.hold_reopen(context));

        plugins.reopen = Some(Reopen::restoring_for_test(context, 7));
        plugins.abandon_restore(3, None);
        assert!(plugins.hold_reopen(context));
        plugins.abandon_restore(3, Some(8));
        assert!(plugins.hold_reopen(context));
        plugins.abandon_restore(2, Some(7));
        assert!(plugins.hold_reopen(context));
    }
}
