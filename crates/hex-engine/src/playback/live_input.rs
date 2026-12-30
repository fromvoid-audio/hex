//! Control-side live expression, computer keyboard, and paused monitor preparation on `Playback`.
use super::*;

impl Playback {
    /// Control-side attachment validated against the exact compiled instrument instance.
    pub fn live_expression_supported_on_control(&self, track: hex_project::TrackId) -> bool {
        self.runtime
            .session()
            .is_some_and(|runtime| runtime.live_expression_supported_on_control(track))
    }
    /// Control-side attachment validated against the exact compiled instrument instance.
    pub fn prepare_live_expression(
        &mut self,
        project: &hex_project::Project,
        input: Arc<crate::live_expression::LiveExpressionInput>,
    ) -> Result<(), Invalid> {
        let canonical = project
            .track(input.track)
            .and_then(hex_project::Track::instrument)
            .ok_or(Invalid("controller input instrument unavailable"))?;
        let compiled = self
            .project
            .tracks()
            .iter()
            .find(|track| track.canonical_track_id() == Some(input.track))
            .ok_or(Invalid("controller input track unavailable"))?;
        if project.sample_rate() != self.sample_rate()
            || canonical.id() != input.instrument
            || compiled.instrument_id != Some(input.instrument)
            || compiled.instrument_state.as_ref()
                != Some(&canonical.state().clone().without_host_gains())
            || compiled.instrument_bypassed != canonical.bypassed()
            || canonical.bypassed()
        {
            return Err(Invalid("controller input source does not match playback"));
        }
        let runtime = self
            .runtime
            .session_mut()
            .ok_or(Invalid("controller input requires prepared playback"))?;
        runtime.attach_live_expression(input)?;
        Ok(())
    }
    /// Mark a worker publication whose only purpose is redirecting live keys.
    /// The callback checks the actual predecessor before retaining its mixer.
    pub fn request_keyboard_selection(&mut self) {
        self.keyboard_selection = true;
    }

    /// Intent only. A recorder must still verify the installed revision and
    /// capture layout before following this input change.
    pub fn keyboard_selection_requested(&self) -> bool {
        self.keyboard_selection
    }

    pub(super) fn can_switch_keyboard_from(&self, previous: &Self) -> bool {
        self.keyboard_selection
            && self.tuning_audition.is_none()
            && previous.tuning_audition.is_none()
            && !previous.transport_fade.device_insert_held()
            && !self.can_rebind_keyboard_input(previous)
            && self
                .runtime
                .session()
                .zip(previous.runtime.session())
                .is_some_and(|(next, old)| next.can_switch_keyboard_from(old))
    }

    /// Control-side only: attach a selected instrument's bounded audition pool.
    /// The ordinary graph publication owns preparation, inheritance and retirement.
    pub fn prepare_computer_keyboard(
        &mut self,
        project: &hex_project::Project,
        track: hex_project::TrackId,
        input: Arc<crate::live_keyboard_runtime::ComputerKeyboardInput>,
    ) -> Result<(), Invalid> {
        self.prepare_computer_keyboard_impl(project, track, input, None)
    }

    /// Extra resident DATA for an independent paused source route. The
    /// ordinary candidate owns these bytes through callback return. Zero
    /// means the compiled graph uses the existing monitoring path.
    pub fn paused_source_monitor_allowance_on_control(
        revision: &PreparedRevision,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
    ) -> Result<usize, Invalid> {
        crate::PausedTrackMonitor::resident_allowance(revision, resources, &[])
            .map_err(|error| Invalid(error.diagnostic_message()))
    }

    /// Prepare independent pause processing under the candidate's existing
    /// pre-admitted DATA reservation. The same resident owns all note and
    /// keyboard history across both processing routes.
    pub fn prepare_resident_paused_source_monitor(
        &mut self,
        resources: Option<&crate::native_device_resources::PreparedDeviceResources>,
    ) -> Result<(), Invalid> {
        let revision = self.prepared_revision.as_ref().ok_or(Invalid(
            "paused source monitor requires a prepared revision",
        ))?;
        let allowance = Self::paused_source_monitor_allowance_on_control(revision, resources)?;
        if allowance == 0 {
            return Ok(());
        }
        // The monitor quote and from_runtime check its own graph limit.
        // The host reserves the sum before construction and through retirement.
        self.validate_candidate_runtime_storage(0)
            .map_err(|_| Invalid("resident playback exceeds graph storage budget"))?;
        let monitor = crate::PausedTrackMonitor::prepare_resident_graph(
            Arc::clone(revision),
            resources,
            &[],
            allowance,
        )
        .map_err(|error| Invalid(error.diagnostic_message()))?;
        let runtime = self
            .runtime
            .session_mut()
            .ok_or(Invalid("paused source monitor requires a session runtime"))?;
        runtime.live_input.paused_source_monitor = Some(Box::new(monitor));
        Ok(())
    }
    /// Reuse a checked tuning-only family and its exact physical lease. The
    /// caller prepares that family through PreparedRevision::prepare_tuning_from.
    pub fn prepare_computer_keyboard_for_tuning(
        &mut self,
        project: &hex_project::Project,
        track: hex_project::TrackId,
        input: Arc<crate::live_keyboard_runtime::ComputerKeyboardInput>,
        hint: &crate::live_keyboard_runtime::ComputerKeyboardTuningHint,
    ) -> Result<(), Invalid> {
        self.prepare_computer_keyboard_impl(project, track, input, Some(hint))
    }
    /// Controller-only publication retains the same checked lease promotion
    /// hint after a tuned Vector has returned to neutral through Undo.
    pub fn prepare_computer_keyboard_for_controller_activation_with_tuning_hint(
        &mut self,
        project: &hex_project::Project,
        track: hex_project::TrackId,
        input: Arc<crate::live_keyboard_runtime::ComputerKeyboardInput>,
        hint: &crate::live_keyboard_runtime::ComputerKeyboardTuningHint,
    ) -> Result<(), Invalid> {
        self.prepare_computer_keyboard_for_tuning(project, track, input, hint)
    }
    pub fn computer_keyboard_tuning_hint(
        &self,
    ) -> Option<crate::live_keyboard_runtime::ComputerKeyboardTuningHint> {
        self.runtime
            .session()?
            .live_input
            .computer_keyboard
            .as_ref()?
            .tuning_hint()
    }
    fn prepare_computer_keyboard_impl(
        &mut self,
        project: &hex_project::Project,
        track: hex_project::TrackId,
        input: Arc<crate::live_keyboard_runtime::ComputerKeyboardInput>,
        hint: Option<&crate::live_keyboard_runtime::ComputerKeyboardTuningHint>,
    ) -> Result<(), Invalid> {
        let owner = project
            .tracks()
            .iter()
            .find(|candidate| candidate.id() == track)
            .ok_or(Invalid("computer keyboard track is unavailable"))?;
        // A group has no notes of its own, but its instrument can be played live.
        if owner.retained_source_path() && !owner.is_group() {
            return Err(Invalid(
                "computer keyboard cannot target a retained source path",
            ));
        }
        let canonical = owner
            .instrument()
            .ok_or(Invalid("computer keyboard track is unavailable"))?;
        let contributor = self
            .project
            .tracks()
            .iter()
            .position(|candidate| candidate.canonical_track_id() == Some(track))
            .ok_or(Invalid("computer keyboard track is unavailable"))?;
        let receiver = self
            .prepared_revision
            .as_ref()
            .and_then(|revision| revision.source_routing().receiver_index(contributor));
        let compiled = self
            .project
            .tracks()
            .get(receiver.unwrap_or(contributor))
            .ok_or(Invalid("computer keyboard receiver is unavailable"))?;
        if project.sample_rate() != self.sample_rate()
            || compiled.instrument_id != Some(canonical.id())
            || compiled.instrument_state.as_ref() != Some(canonical.state())
            || compiled.instrument_bypassed != canonical.bypassed()
        {
            return Err(Invalid("computer keyboard source does not match playback"));
        }
        let runtime = self.runtime.session_mut().ok_or(Invalid(
            "computer keyboard requires prepared session playback",
        ))?;
        if compiled.foreign_instrument.is_some() {
            if hint.is_some() {
                return Err(Invalid(
                    "vst3 computer keyboard tuning hints are unsupported",
                ));
            }
            return runtime.prepare_foreign_keyboard(track, input);
        }
        let family = self
            .prepared_revision
            .as_ref()
            .ok_or(Invalid(
                "computer keyboard requires prepared revision provenance",
            ))?
            .tuning_family();
        if self.project.shared_contexts().tuning()
            != &project.tuning().table().map_err(|e| Invalid(e.0))?
        {
            return Err(Invalid("computer keyboard tuning does not match playback"));
        }
        let source_input = receiver.filter(|_| !runtime.current_sampler_console_available());
        let resources = if source_input.is_none() {
            runtime.device_resource_lease_on_control(track)?
        } else {
            None
        };
        let mut candidate = Box::new(if let Some(receiver) = source_input {
            let revision = self
                .prepared_revision
                .as_ref()
                .ok_or(Invalid("source provenance is unavailable"))?;
            let source = runtime.source_runtime_on_control(receiver);
            let authored = revision
                .source_routing()
                .contributors(receiver)
                .iter()
                .try_fold(0usize, |sum, &index| {
                    sum.checked_add(runtime.source_voice_envelope(usize::from(index)))
                        .ok_or(Invalid("shared live voice capacity overflow"))
                })?;
            let capacity = source.map_or(64usize.saturating_sub(authored), |source| {
                source.live_voice_capacity(authored)
            });
            let contexts = self.project.shared_contexts();
            let context = contexts
                .index_for_device(canonical.id())
                .and_then(|index| contexts.clone_owner(index));
            crate::live_keyboard_runtime::ComputerKeyboardRuntime::prepare_source_input(
                project, track, input, source, context, capacity,
            )?
        } else if let Some(resources) = resources {
            if hint.is_some() {
                return Err(Invalid("resource keyboard tuning hints are unsupported"));
            }
            let factory = self
                .prepared_revision
                .as_ref()
                .and_then(|revision| revision.session().mutable_instrument_factory(track))
                .ok_or(Invalid("resource keyboard mutable factory is unavailable"))?;
            let mut keyboard =
                crate::live_keyboard_runtime::ComputerKeyboardRuntime::prepare_resource_mutable(
                    track,
                    input,
                    project.sample_rate(),
                    factory,
                    resources,
                )?;
            keyboard.set_resource_identity(
                canonical.id(),
                project.tuning().table().map_err(|error| Invalid(error.0))?,
            );
            keyboard
        } else if let Some(hint) = hint {
            crate::live_keyboard_runtime::ComputerKeyboardRuntime::prepare_for_tuning(
                project, track, input, family, hint,
            )?
        } else {
            crate::live_keyboard_runtime::ComputerKeyboardRuntime::prepare(project, track, input)?
        });
        candidate.set_tuning_family(family);
        if candidate.is_source_input()
            && let Some(hint) = hint
        {
            candidate.validate_source_tuning_lease(family, hint)?;
        }
        let previous = runtime.live_input.computer_keyboard.replace(candidate);
        if runtime.validate_candidate_runtime_storage(0).is_err() {
            runtime.live_input.computer_keyboard = previous;
            return Err(Invalid("computer keyboard exceeds graph storage budget"));
        }
        if runtime
            .live_input
            .computer_keyboard
            .as_ref()
            .is_some_and(|keyboard| keyboard.is_source_input())
            && runtime.activate_source_monitor_on_control().is_err()
        {
            runtime.live_input.computer_keyboard = previous;
            return Err(Invalid("source monitoring could not release clip notes"));
        }
        if let Some(input) = previous
            .as_ref()
            .and_then(|keyboard| keyboard.source_input_id())
        {
            runtime.release_source_input_on_control(input);
        }
        Ok(())
    }

    /// Reprepare an existing same-revision keyboard lease for a controller-only
    /// publication. Ordinary project publications keep their cancellation policy.
    pub fn prepare_computer_keyboard_for_controller_activation(
        &mut self,
        project: &hex_project::Project,
        track: hex_project::TrackId,
        input: Arc<crate::live_keyboard_runtime::ComputerKeyboardInput>,
    ) -> Result<(), Invalid> {
        self.prepare_computer_keyboard(project, track, input)?;
        if let Some(keyboard) = self
            .runtime
            .session_mut()
            .and_then(|runtime| runtime.live_input.computer_keyboard.as_mut())
        {
            keyboard.request_controller_handoff_preservation();
        }
        Ok(())
    }

    pub fn cancel_computer_keyboard(&mut self) {
        if let Some(runtime) = self.runtime.session_mut() {
            runtime.cancel_current_sampler_keyboard();
            runtime.cancel_foreign_keyboard(None);
        }

        if let Some(keyboard) = self
            .runtime
            .session_mut()
            .and_then(|runtime| runtime.live_input.computer_keyboard.as_mut())
        {
            keyboard.cancel();
        }
    }
}
