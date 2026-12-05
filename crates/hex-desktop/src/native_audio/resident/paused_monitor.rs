use super::*;

impl NativeAudioSink {
    pub(in super::super) fn prepare_resident_paused_monitor(
        &mut self,
        request: hex_session::service::PausedInputMonitorRequest,
        revision: &Arc<hex_engine::PreparedRevision>,
        resources: &PreparedDeviceResources,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) -> Result<hex_engine::PausedTrackMonitor, String> {
        self.reap_resident_control_owners();
        if self.resident.paused_monitor.is_some() {
            return Err("paused input monitor is still retained".into());
        }
        self.check_paused_input_source(request)?;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            self.resident.pending_paused_notes = None;
        }
        let metadata = self
            .policy
            .as_ref()
            .map_err(Clone::clone)?
            .ordinary_graph_metadata_bytes;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let preparation =
            plugins::PausedMonitorPreparation::new(request, self.request_cancellation.as_ref());
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let bindings = self.plugins.prepare_paused_monitor_effects(
            self.output
                .as_mut()
                .and_then(|output| output.publication.control())
                .ok_or("paused input monitor output is unavailable")?,
            &preparation,
            revision,
        )?;
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let bindings = [];
        let charge = |candidate: DeviceResourceAdmission<'_>| {
            let [current, retired, pending] = self.resident_inventory();
            admit(&[current, retired, pending, candidate])
        };
        let (monitor, hold) = if bindings.is_empty() {
            hex_engine::PausedTrackMonitor::prepare_admitted_resident_on_control(
                Arc::clone(revision),
                resources,
                request.track,
                metadata,
                charge,
            )
        } else {
            hex_engine::PausedTrackMonitor::prepare_admitted_with_foreign_effects_on_control(
                Arc::clone(revision),
                Some(resources),
                request.track,
                &bindings,
                metadata,
                charge,
            )
        }
        .map_err(|error| match error {
            hex_engine::PausedMonitorAdmissionError::Admission(reason) => reason,
            hex_engine::PausedMonitorAdmissionError::Preparation(reason) => reason.to_string(),
        })?;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if !bindings.is_empty() {
            self.plugins.install_paused_monitor_effects(
                self.output
                    .as_mut()
                    .and_then(|output| output.publication.control())
                    .ok_or("paused input monitor output is unavailable")?,
                &preparation,
            )?;
            if self
                .request_cancellation
                .as_ref()
                .is_some_and(hex_session::service::RequestCancellation::is_cancelled)
            {
                return Err("paused vst3 monitor source changed".into());
            }
        }
        self.check_paused_input_source(request)?;
        self.resident.paused_monitor = Some(hold);
        Ok(monitor)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(in super::super) fn poll_resident_paused_notes(
        &mut self,
        graph: Option<hex_session::service::PausedNoteGraph<'_>>,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) -> bool {
        let previous = self.resident.pending_paused_notes.take();
        let Some(graph) = graph.filter(|graph| !graph.cancellation.is_cancelled()) else {
            return false;
        };
        let Some((source, epoch)) = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
            .and_then(|control| control.status.paused_note_source())
        else {
            return false;
        };
        if source.context != graph.source.context
            || source.audio_revision != graph.source.audio_revision
            || source.output_identity != graph.source.output_identity
            || self.resident.last_paused_notes == Some((source, epoch))
            || self.resident.paused_monitor.is_some()
            || !graph
                .source
                .matches_applied(self.resident_publication_readiness())
            || self
                .resident
                .applied_loop
                .is_some_and(|applied| applied.section_loop.is_some())
        {
            return false;
        }
        let scope = (source, epoch);
        let mut pending = match previous.filter(|previous| previous.scope == scope) {
            Some(pending) => pending,
            None if hex_engine::PausedSourceMonitor::supports_revision_on_control(
                graph.revision,
            ) =>
            {
                PendingPausedNotes {
                    scope,
                    deadline: Instant::now() + plugins::PREPARATION_TIMEOUT,
                    effects: None,
                }
            }
            None => {
                self.resident.last_paused_notes = Some(scope);
                return false;
            }
        };
        match self.advance_resident_paused_notes(&mut pending, graph, admit) {
            Ok(Some(hold)) => self.resident.paused_monitor = Some(hold),
            Ok(None) => {
                self.resident.pending_paused_notes = Some(pending);
                return true;
            }
            Err(error) if plugins::paused_monitor_busy(&error) => {
                self.resident.pending_paused_notes = Some(pending);
                return true;
            }
            Err(error) => self
                .plugins
                .report_paused_note_refusal(scope, error.to_string()),
        }
        self.resident.last_paused_notes = Some(scope);
        false
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn advance_resident_paused_notes(
        &mut self,
        pending: &mut PendingPausedNotes,
        graph: hex_session::service::PausedNoteGraph<'_>,
        admit: &mut dyn FnMut(&[DeviceResourceAdmission<'_>]) -> Result<(), String>,
    ) -> Result<Option<hex_engine::PausedMonitorStorageHold>, hex_audio::prepared::NativeControlError>
    {
        use hex_audio::prepared::NativeControlError;
        if Instant::now() >= pending.deadline {
            return Err(NativeControlError::failed(
                "paused vst3 monitor preparation timed out",
            ));
        }
        let output_unavailable = "paused note monitor output is unavailable";
        let control = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
            .ok_or_else(|| NativeControlError::failed(output_unavailable))?;
        if pending.effects.is_none() {
            pending.effects = Some(self.plugins.begin_paused_effects(control, graph.revision)?);
        }
        let effects = pending
            .effects
            .as_mut()
            .ok_or_else(|| NativeControlError::failed("paused note effects unavailable"))?;
        if !effects.poll(&mut self.plugins, control, graph.revision, pending.scope)? {
            return Ok(None);
        }
        let metadata = self
            .policy
            .as_ref()
            .map_err(|error| NativeControlError::failed(error.clone()))?
            .ordinary_graph_metadata_bytes;
        let (monitor, hold) = hex_engine::PausedSourceMonitor::prepare_admitted_on_control(
            Arc::clone(graph.revision),
            Some(graph.resources),
            effects.bindings(),
            metadata,
            |candidate| {
                let [current, retired, pending] = self.resident_inventory();
                admit(&[current, retired, pending, candidate])
            },
        )
        .map_err(|error| match error {
            hex_engine::PausedMonitorAdmissionError::Admission(reason) => {
                NativeControlError::failed(reason)
            }
            hex_engine::PausedMonitorAdmissionError::Preparation(reason) => {
                NativeControlError::failed(reason.to_string())
            }
        })?;
        if graph.cancellation.is_cancelled() {
            return Err(NativeControlError::failed("paused note graph changed"));
        }
        let control = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
            .ok_or_else(|| NativeControlError::failed(output_unavailable))?;
        let (source, epoch) = pending.scope;
        control
            .publish_paused_note_monitor(monitor, source, epoch)
            .map_err(|_| {
                NativeControlError::failed("paused vst3 note monitor publication refused")
            })?;
        Ok(Some(hold))
    }

    fn check_paused_input_source(
        &mut self,
        request: hex_session::service::PausedInputMonitorRequest,
    ) -> Result<(), String> {
        let readiness = self.resident_publication_readiness();
        if !request.source.matches_applied(readiness)
            || self
                .resident
                .applied_loop
                .is_some_and(|active| active.section_loop.is_some())
        {
            return Err("paused input monitor source changed".into());
        }
        let control = self
            .output
            .as_mut()
            .and_then(|output| output.publication.control())
            .ok_or("paused input monitor output is unavailable")?;
        let expected = hex_audio::prepared::AppliedAudioSource {
            context: request.source.context,
            audio_revision: request.source.audio_revision,
            output_identity: request.source.output_identity,
        };
        if control.status.paused_input_source() != Some((expected, request.transport_epoch)) {
            return Err("paused input monitor transport changed".into());
        }
        Ok(())
    }
}
