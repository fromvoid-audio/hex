//! Active parameter gesture state machine, input polling, capture, and parameter validation.
use super::*;

pub(in crate::native_audio::plugins) struct SequencedCandidateQuery<'a> {
    pub successor: AudioSourceContext,
    pub predecessor: Option<AudioSourceContext>,
    pub binding: Binding,
    pub device: u64,
    pub state: &'a NativeDeviceState,
    pub cancellation: Option<&'a RequestCancellation>,
}

pub(super) struct GestureApplyContext<'a> {
    pub(super) control: &'a mut PublicationControl,
    pub(super) host: Option<&'a Hosting>,
    pub(super) diagnostics: Option<&'a hex_diagnostics::DiagnosticsHandle>,
    pub(super) cancellation: Option<&'a RequestCancellation>,
}

// Contention is not evidence that the worker stopped. Use the same bounded
// control-side retry as capture admission before selecting either path.
fn endpoint_live(control: &mut PublicationControl, binding: Binding) -> Result<bool, Error> {
    admit(control, |control| {
        control
            .try_native_source_endpoint_status(binding)
            .map(|(_, live)| live)
    })
}

fn allows_unsequenced_replacement(
    playing: bool,
    has_input: bool,
    endpoint_live: Option<bool>,
) -> bool {
    !playing && (!has_input || endpoint_live == Some(false))
}

impl Gesture {
    pub(in crate::native_audio::plugins) fn allows_read_only_format(
        &self,
        source: Binding,
        parameter: u32,
    ) -> bool {
        self.binding == source && self.origin.parameter == parameter && self.commit.is_none()
    }

    #[cfg(test)]
    pub(in crate::native_audio::plugins) fn test_active(
        origin: PluginParameterOrigin,
        binding: Binding,
        output: u64,
        commit: Option<(AudioSourceContext, u64)>,
    ) -> Self {
        Self {
            key: GestureKey {
                generation: origin.context.project_generation,
                token: 1,
            },
            origin,
            binding,
            output,
            steps: 0,
            last: origin.initial,
            sequence: 0,
            pending: None,
            live: None,
            capture: None,
            capture_sequenced: false,
            last_input: None,
            last_input_idle: false,
            sequenced_capture: None,
            prepared_previous: None,
            before: None,
            commit,
            next_program: None,
            commit_accepted: false,
            capture_class: None,
            deliveries: Vec::new(),
            retired_delivery: None,
            recording: false,
            recording_base: None,
            recorded_release: false,
            recording_context: None,
            recording_closed: false,
            recording_interrupted: false,
        }
    }

    pub(in crate::native_audio::plugins) fn is_live_override_commit(
        &self,
        successor: AudioSourceContext,
        device: u64,
        binding: Binding,
    ) -> bool {
        self.live.is_some()
            && self.binding == binding
            && self.origin.device.value() == device
            && self.commit.is_some_and(|(predecessor, _)| {
                predecessor.project_generation == successor.project_generation
                    && predecessor.editor_revision.checked_add(1) == Some(successor.editor_revision)
            })
    }

    /// A capture fact only selects the existing source for this exact pending
    /// canonical edit; the audio owner independently authenticates publication.
    pub(in crate::native_audio::plugins) fn sequenced_candidate_source(
        &self,
        control: &mut PublicationControl,
        query: SequencedCandidateQuery<'_>,
    ) -> Result<bool, String> {
        let SequencedCandidateQuery {
            successor,
            predecessor,
            binding,
            device,
            state,
            cancellation,
        } = query;
        let Some((committed, sequence)) = self.commit else {
            return Ok(false);
        };
        if self.live.is_some()
            || self.recording
            || self.binding != binding
            || self.origin.device.value() != device
        {
            return Ok(false);
        }
        let Some(fact) = self.sequenced_capture.as_ref() else {
            // Stop can revoke transport after a point was processed. The worker
            // then returns a full state without a sequence fact. Use that state
            // for a fresh worker, never as authority to reuse the old binding.
            let live = self
                .last_input
                .as_ref()
                .and_then(|_| endpoint_live(control, binding).ok());
            return if allows_unsequenced_replacement(
                control.status.playing.load(Acquire),
                self.last_input.is_some(),
                live,
            ) {
                Ok(false)
            } else {
                Err("vst3 continuation capture is unavailable".into())
            };
        };
        if self.sequence != sequence
            || predecessor != Some(committed)
            || successor.project_generation != committed.project_generation
            || committed.editor_revision.checked_add(1) != Some(successor.editor_revision)
            || fact.parameter() != self.origin.parameter
            || fact.normalized_input().to_bits() != self.sdk_value(self.last).to_bits()
            || !state.shares_payload_storage_with(fact.state())
            || *state != *fact.state()
        {
            return Err("vst3 continuation capture or context changed".into());
        }
        let playing = control.status.playing.load(Acquire);
        if control
            .status
            .native_parameter_source(playing)
            .is_none_or(|(source, _)| {
                source.context != committed || source.output_identity != self.output
            })
        {
            return Err("vst3 continuation source changed".into());
        }
        let deadline = Instant::now() + Duration::from_millis(150);
        loop {
            edits::check_cancel(cancellation)?;
            match control.native_sequenced_capture_is_current_on_control(binding, fact) {
                Ok(true) => return Ok(true),
                Ok(false) => return Err("vst3 continuation input changed".into()),
                Err(
                    NativeControlError::PreparationBusy
                    | NativeControlError::SourceBusy
                    | NativeControlError::CaptureMailboxBusy,
                ) if Instant::now() < deadline => edits::poll_control_fast(control),
                Err(reason) => return Err(reason.to_string()),
            }
        }
    }

    pub(super) fn current(
        &self,
        plugins: &Plugins,
        control: &PublicationControl,
        context: AudioSourceContext,
    ) -> bool {
        control.output_identity() == Some(self.output)
            && context.project_generation == self.origin.context.project_generation
            && plugins
                .sources
                .iter()
                .rev()
                .find(|source| {
                    source.accepted
                        && !source.retiring
                        && source.project_generation == context.project_generation
                        && source.device == self.origin.device.value()
                })
                .is_some_and(|source| source.binding == self.binding)
    }

    pub(super) fn apply(
        &mut self,
        ctx: GestureApplyContext<'_>,
        input: &PluginParameterGestureInput<'_>,
        source_has_authored: bool,
        clock: Option<(u32, hex_session::service::ResidentRuntimeLoop)>,
    ) -> Result<Prepared, Error> {
        let GestureApplyContext {
            control,
            host,
            diagnostics,
            cancellation,
        } = ctx;
        let context = input.context();
        if self.recording != input.records_touch() {
            return Err(refused("vst3 gesture recording mode changed"));
        }
        let (snapshot, value, restore, commit) = match input.operation() {
            PluginGesturePreparation::Preview(snapshot) => {
                (snapshot, snapshot.plugin_value, false, false)
            }
            PluginGesturePreparation::Restore { snapshot, initial } => {
                (snapshot, Some(initial), true, false)
            }
            PluginGesturePreparation::Commit(snapshot) => {
                (snapshot, snapshot.plugin_value, false, true)
            }
            PluginGesturePreparation::Begin { .. } => {
                return Err(refused("vst3 gesture already began"));
            }
        };
        let value = value.ok_or_else(|| refused("vst3 gesture has no value"))?;
        if !self.matches(snapshot) || (!restore && snapshot.sequence < self.sequence) {
            return Err(refused("vst3 parameter gesture changed"));
        }
        if self.live.is_some() {
            if restore {
                if self.recording {
                    return self.release_recorded(control, context, clock);
                }
                return self.restore_override(control);
            }
            let live = self.live.as_ref().ok_or_else(lost)?;
            if live.invalidated
                || isolation_class(input, live.playing, source_has_authored)? != Some(live.class)
                || input.reading_class().is_some() != live.reading
                || control.status.native_parameter_source(live.playing)
                    != Some((live.source, live.transport_epoch))
            {
                return Err(lost());
            }
        }
        if self.capture.is_some() && !commit {
            self.capture(control)?;
        }
        self.drain_point(control)?;
        if commit {
            if snapshot.sequence != self.sequence || value != self.last {
                return Err(refused("vst3 final point has not been processed"));
            }
            if self.recording {
                let result = self.release_recorded(control, context, clock);
                if result.is_ok() {
                    self.commit = Some((context, snapshot.sequence));
                }
                return result;
            }
            if self.live.is_some() {
                self.commit = Some((context, snapshot.sequence));
                return self.capture_override(
                    control,
                    host.ok_or_else(|| refused("qualified vst3 helper unavailable"))?,
                    diagnostics,
                    input.canonical_state(),
                    cancellation,
                );
            }
            let before = self
                .before
                .clone()
                .ok_or_else(|| refused("vst3 has no original capture"))?;
            let capture_started = Instant::now();
            let after_result = self.capture_after_input(control);
            if let Some(log) = diagnostics {
                let _ = log.record_typed(
                    hex_diagnostics::Level::Debug,
                    hex_diagnostics::Category::Audio,
                    &format!(
                        "vst3_gesture v=1 kind=capture_after_input idle={} ok={} elapsed_us={}",
                        self.last_input_idle,
                        after_result.is_ok(),
                        capture_started.elapsed().as_micros(),
                    ),
                );
            }
            let after = after_result?;
            self.commit = Some((context, snapshot.sequence));
            return Ok(Prepared::Captured(Box::new(PluginParameterCapture {
                before,
                after,
            })));
        }
        // An original-editor Perform may already be visible in the SDK
        // inventory. Its first recording point still has to open the hold.
        let first_recorded_point = self.recording && self.sequence == 0 && snapshot.sequence > 0;
        if value != self.last || first_recorded_point {
            if self.live.is_none() && self.before.is_none() {
                // The prepared state identifies the worker, but its editor
                // can change values without updating the project. Capture
                // the Undo baseline before sending the first host point.
                self.before = Some(self.capture(control)?);
            }
            let actual = self.sdk_value(value);
            let source = if input.requires_delivery_confirmation() {
                self.deliveries
                    .try_reserve(2)
                    .map_err(|_| refused("could not reserve vst3 delivery observations"))?;
                Some(delivery::Context::new(self, control, context, clock)?)
            } else {
                None
            };
            let (token, opening_hold, delivery) = if let Some(live) = self
                .live
                .as_ref()
                .filter(|live| live.uses_hold && live.playing)
            {
                let command = live.hold.as_ref().map_or(
                    NativeParameterHold::Begin {
                        id: self.origin.parameter,
                        normalized: actual,
                    },
                    |hold| NativeParameterHold::Change {
                        hold,
                        normalized: actual,
                    },
                );
                let (token, delivery) = if let Some(source) = source {
                    let (token, delivery) = admit(control, |control| {
                        control.native_source_parameter_hold_with_delivery_on_control(
                            source.applied,
                            self.binding,
                            command,
                        )
                    })?;
                    (
                        token,
                        Some(delivery::PendingDelivery {
                            target: delivery,
                            context: source,
                            receipt: None,
                            kind: delivery::Kind::Point,
                        }),
                    )
                } else {
                    (
                        admit(control, |control| {
                            control.native_source_parameter_hold_on_control(
                                live.source,
                                self.binding,
                                command,
                            )
                        })?,
                        None,
                    )
                };
                (token, live.hold.is_none(), delivery)
            } else {
                let (token, delivery) = if let Some(source) = source {
                    let (token, delivery) = admit(control, |control| {
                        control.begin_native_source_parameter_change_with_delivery_on_control(
                            source.applied,
                            self.binding,
                            self.origin.parameter,
                            actual,
                        )
                    })?;
                    (
                        token,
                        Some(delivery::PendingDelivery {
                            target: delivery,
                            context: source,
                            receipt: None,
                            kind: delivery::Kind::Point,
                        }),
                    )
                } else {
                    (
                        admit(control, |control| {
                            control.begin_native_source_parameter_change_on_control(
                                self.binding,
                                self.origin.parameter,
                                actual,
                            )
                        })?,
                        None,
                    )
                };
                (token, false, delivery)
            };
            self.pending = Some(PendingPoint {
                token,
                value,
                sequence: snapshot.sequence,
                opening_hold,
                delivery,
                processed: false,
                sdk_finished: false,
                #[cfg(all(test, feature = "allocation-probe"))]
                hold_sdk_ack: matches!(
                    std::env::var("HEX_DESKTOP_INSTRUMENT_TAKEOVER_CASE").as_deref(),
                    Ok("delivery_retire" | "touch_close_pending" | "touch_close_queued")
                ),
            });
            self.drain_point(control)?;
        }
        self.sequence = snapshot.sequence;
        Ok(Prepared::Applied)
    }

    pub(super) fn matches(&self, snapshot: GestureSnapshot) -> bool {
        snapshot.key == self.key
            && snapshot.target
                == GestureTarget::PluginParameter {
                    device: self.origin.device,
                    parameter: self.origin.parameter,
                }
    }

    pub(super) fn sdk_value(&self, value: PluginParameterValue) -> f64 {
        if self.steps == 0 {
            value.normalized()
        } else {
            let steps = f64::from(self.steps);
            (value.normalized() * steps).round() / steps
        }
    }

    pub(super) fn poll_point(&mut self, control: &mut PublicationControl) -> Result<bool, Error> {
        if self
            .pending
            .as_ref()
            .is_some_and(|pending| pending.delivery.is_some())
        {
            return self.poll_delivered_point(control);
        }
        let Some(pending) = self.pending.as_ref() else {
            return Ok(true);
        };
        match poll_input(control, self.binding, &pending.token) {
            Ok(
                progress @ (NativeWorkerParameterProgress::Processed(_)
                | NativeWorkerParameterProgress::Flushed),
            ) => {
                if let Some(pending) = self.pending.take() {
                    self.last = pending.value;
                    self.sequence = pending.sequence;
                    if pending.opening_hold
                        && let Some(live) = self.live.as_mut()
                    {
                        live.hold = Some(pending.token);
                    } else if self.live.is_none() {
                        self.last_input_idle =
                            matches!(progress, NativeWorkerParameterProgress::Flushed);
                        self.last_input = Some(pending.token);
                    }
                }
                Ok(true)
            }
            Ok(NativeWorkerParameterProgress::Pending)
            | Err(NativeControlError::PreparationBusy) => Ok(false),
            Ok(NativeWorkerParameterProgress::Failed) => {
                self.pending = None;
                Err(lost())
            }
            Ok(
                NativeWorkerParameterProgress::Refused
                | NativeWorkerParameterProgress::Withdrawn
                | NativeWorkerParameterProgress::Released { .. },
            ) => {
                self.pending = None;
                Err(refused("vst3 input was not applied"))
            }
            Err(reason) if source_gone(&reason) => {
                self.pending = None;
                Err(lost())
            }
            Err(reason) => Err(refused(reason.to_string())),
        }
    }

    pub(super) fn drain_point(&mut self, control: &mut PublicationControl) -> Result<(), Error> {
        let deadline = Instant::now() + Duration::from_millis(150);
        loop {
            if self.poll_point(control)? {
                return Ok(());
            }
            if Instant::now() >= deadline {
                if let Some(pending) = self.pending.as_ref()
                    && control.withdraw_native_source_parameter_change_on_control(
                        self.binding,
                        &pending.token,
                    ) == Ok(true)
                {
                    continue;
                }
                return Err(refused("vst3 parameter input is still pending"));
            }
            edits::poll_control_fast(control);
        }
    }

    pub(super) fn capture(
        &mut self,
        control: &mut PublicationControl,
    ) -> Result<NativeDeviceState, Error> {
        self.capture_inner(control, false)
    }

    pub(super) fn capture_after_input(
        &mut self,
        control: &mut PublicationControl,
    ) -> Result<NativeDeviceState, Error> {
        self.capture_inner(control, true)
    }

    fn capture_inner(
        &mut self,
        control: &mut PublicationControl,
        after_input: bool,
    ) -> Result<NativeDeviceState, Error> {
        if self.capture.is_none() {
            self.sequenced_capture = None;
            self.capture_sequenced =
                after_input && self.last_input.is_some() && endpoint_live(control, self.binding)?;
            self.capture = Some(if self.capture_sequenced {
                let input = self.last_input.as_ref().ok_or_else(lost)?;
                admit(control, |control| {
                    if self.last_input_idle {
                        control.begin_native_capture_after_idle_parameter_on_control(
                            self.binding,
                            input,
                        )
                    } else {
                        control.begin_native_capture_after_parameter_on_control(self.binding, input)
                    }
                })?
            } else {
                admit(control, |control| {
                    control.begin_native_source_state_capture_on_control(self.binding)
                })?
            });
        }
        let request = self
            .capture
            .as_ref()
            .ok_or_else(|| refused("vst3 capture unavailable"))?;
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let result = if self.capture_sequenced {
                control
                    .poll_native_capture_after_parameter_on_control(self.binding, request)
                    .map(|progress| match progress {
                        NativeWorkerSequencedCaptureProgress::Pending => {
                            NativeWorkerCaptureProgress::Pending
                        }
                        NativeWorkerSequencedCaptureProgress::Failed => {
                            NativeWorkerCaptureProgress::Failed
                        }
                        NativeWorkerSequencedCaptureProgress::Refused(reason) => {
                            NativeWorkerCaptureProgress::Refused(reason)
                        }
                        NativeWorkerSequencedCaptureProgress::Captured(fact) => {
                            let state = fact.state().clone();
                            self.sequenced_capture = Some(fact);
                            NativeWorkerCaptureProgress::Captured(state)
                        }
                    })
            } else {
                control.poll_native_source_state_capture_on_control(self.binding, request)
            };
            match result {
                Ok(NativeWorkerCaptureProgress::Captured(state)) => {
                    self.capture = None;
                    self.capture_sequenced = false;
                    if let Some(fact) = self.sequenced_capture.as_ref()
                        && (fact.parameter() != self.origin.parameter
                            || fact.normalized_input().to_bits()
                                != self.sdk_value(self.last).to_bits()
                            || !admit(control, |control| {
                                control.native_sequenced_capture_is_current_on_control(
                                    self.binding,
                                    fact,
                                )
                            })?)
                    {
                        self.sequenced_capture = None;
                        return Err(refused("vst3 input changed during capture"));
                    }
                    let state = if let Some(fact) = self.sequenced_capture.as_ref() {
                        admit(control, |control| {
                            control.approve_native_sequenced_capture_on_control(self.binding, fact)
                        })?
                    } else {
                        state
                    };
                    return Ok(state);
                }
                Ok(NativeWorkerCaptureProgress::Pending)
                | Err(NativeControlError::PreparationBusy) => {}
                Ok(NativeWorkerCaptureProgress::Refused(reason)) => {
                    self.capture = None;
                    self.capture_sequenced = false;
                    return Err(refused(reason.to_string()));
                }
                Ok(NativeWorkerCaptureProgress::Failed) => {
                    self.capture = None;
                    self.capture_sequenced = false;
                    return Err(lost());
                }
                Err(NativeControlError::CaptureOutputClosing) => {
                    self.capture = None;
                    self.capture_sequenced = false;
                    return Err(lost());
                }
                Err(NativeControlError::SequencedCaptureSuperseded) => {
                    self.capture = None;
                    self.capture_sequenced = false;
                    return Err(refused("vst3 input changed during capture"));
                }
                Err(reason) => return Err(refused(reason.to_string())),
            }
            if Instant::now() >= deadline {
                return Err(refused("vst3 state capture is still settling"));
            }
            edits::poll_control_fast(control);
        }
    }
}

pub(super) fn poll_input(
    control: &mut PublicationControl,
    binding: Binding,
    token: &NativeWorkerParameterChange,
) -> Result<NativeWorkerParameterProgress, NativeControlError> {
    match control.poll_native_source_parameter_change_on_control(binding, token) {
        Ok(NativeWorkerParameterProgress::Failed) => {
            control.drain_stopped_native_source_parameter_change_on_control(binding, token)
        }
        other => other,
    }
}

pub(super) fn source_gone(reason: &NativeControlError) -> bool {
    reason.is_source_gone()
}

/// Revalidate only the bounded target page on the actual original source. The
/// native worker owns query deadlines and every admitted token is drained.
pub(super) fn validate_current_parameter(
    control: &mut PublicationControl,
    binding: Binding,
    origin: PluginParameterOrigin,
    steps: u32,
    reading: bool,
) -> Result<(PluginParameterValue, u64), Error> {
    use hex_audio::plugin_worker::{ControllerRequest, NativeWorkerControllerProgress};
    let token = admit(control, |control| {
        control.begin_native_source_controller_query_on_control(
            binding,
            ControllerRequest::SelectedParameters {
                first: origin.page_first,
            },
        )
    })?;
    let page = loop {
        match control.poll_native_source_controller_query_on_control(binding, &token) {
            Ok(NativeWorkerControllerProgress::Pending)
            | Err(NativeControlError::PreparationBusy) => edits::poll_control_fast(control),
            Ok(NativeWorkerControllerProgress::Page(page)) => break page,
            _ => {
                return Err(refused(
                    "vst3 parameter metadata changed · refresh the list",
                ));
            }
        }
    };
    if page.first != origin.page_first {
        return Err(refused(
            "vst3 parameter metadata changed · refresh the list",
        ));
    }
    let parameter = page
        .as_slice()
        .iter()
        .find(|parameter| parameter.id == origin.parameter)
        .ok_or_else(|| refused("vst3 parameter metadata changed · refresh the list"))?;
    if !parameter.is_editable()
        || parameter.step_count != steps
        || (reading && !parameter.supports_authored_automation())
        || (!reading && parameter.normalized != origin.initial.normalized())
    {
        return Err(refused(
            "vst3 parameter metadata changed · refresh the list",
        ));
    }
    PluginParameterValue::new(parameter.normalized)
        .map(|value| (value, page.revision))
        .map_err(refused)
}

pub(super) fn observed_row_matches_origin(
    row: &hex_session::service::PluginParameterRow,
    origin: PluginParameterOrigin,
    recording: bool,
) -> bool {
    origin.metadata_revision != 0
        && row.id == origin.parameter
        && row.editable
        && row.page_first == origin.page_first
        && row.metadata_revision >= origin.metadata_revision
        // A Perform and the inventory refresh can arrive in either order.
        && (row.normalized == origin.initial.normalized()
            || (recording && row.editor_sequence != 0 && row.automation_class.is_some()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_session::service::PluginParameterRow;

    #[test]
    fn stopped_commit_after_input_can_replace_only_a_quiescent_worker() {
        let after_input = |playing, live| allows_unsequenced_replacement(playing, true, live);
        assert!(after_input(false, Some(false)));
        assert!(!after_input(false, Some(true)));
        assert!(!after_input(false, None));
        assert!(!after_input(true, Some(false)));

        // No point was submitted, so a stopped commit needs no endpoint proof.
        assert!(allows_unsequenced_replacement(false, false, None));
        assert!(!allows_unsequenced_replacement(true, false, None));
    }

    #[test]
    fn observed_row_matches_origin_allows_monotonic_playback_revision_advance() {
        let mut project =
            hex_project::Editor::new(hex_project::Project::new(48_000).unwrap(), 4).unwrap();
        let hex_project::Created::Device(device) = project
            .execute(hex_project::Command::from(
                hex_project::DeviceCommand::InsertMainDevice {
                    before: None,
                    state: hex_engine::default_native_device_state(
                        hex_engine::DeviceTypeId::from_static("hex.utility"),
                    )
                    .unwrap(),
                },
            ))
            .unwrap()
        else {
            panic!("device expected");
        };
        let row = PluginParameterRow {
            id: 11,
            name: "enable".into(),
            value: "off".into(),
            normalized: 0.0,
            default_normalized: 0.0,
            steps: 1,
            editable: true,
            automation_class: None,
            page_first: 0,
            metadata_revision: 5355,
            editor_sequence: 0,
        };
        let origin = PluginParameterOrigin {
            context: AudioSourceContext {
                project_generation: 1,
                editor_revision: 4,
            },
            device,
            parameter: 11,
            page_first: 0,
            metadata_revision: 5251,
            initial: PluginParameterValue::new(0.0).unwrap(),
        };

        // Background playback poll advanced metadata_revision -> still valid.
        assert!(observed_row_matches_origin(&row, origin, false));
        let performed = PluginParameterRow {
            normalized: 1.0,
            editor_sequence: 2,
            automation_class: Some([7; 16]),
            ..row.clone()
        };
        assert!(observed_row_matches_origin(&performed, origin, true));
        assert!(!observed_row_matches_origin(&performed, origin, false));
        // Exact revision match -> valid.
        assert!(observed_row_matches_origin(
            &PluginParameterRow {
                metadata_revision: 5251,
                ..row.clone()
            },
            origin,
            false,
        ));
        // Regressed revision, zero placeholder origin, non-editable, or moved value -> refused.
        assert!(!observed_row_matches_origin(
            &PluginParameterRow {
                metadata_revision: 5250,
                ..row.clone()
            },
            origin,
            false,
        ));
        assert!(!observed_row_matches_origin(
            &row,
            PluginParameterOrigin {
                metadata_revision: 0,
                ..origin
            },
            false,
        ));
        assert!(!observed_row_matches_origin(
            &PluginParameterRow {
                editable: false,
                ..row.clone()
            },
            origin,
            false,
        ));
        assert!(!observed_row_matches_origin(
            &PluginParameterRow {
                normalized: 1.0,
                ..row.clone()
            },
            origin,
            false,
        ));
        assert!(!observed_row_matches_origin(
            &PluginParameterRow {
                page_first: 64,
                ..row
            },
            origin,
            false,
        ));
    }

    #[test]
    fn isolation_class_keeps_paused_armed_instruments_on_isolated_override() {
        let class = [7u8; 16];
        let project_class = [9u8; 16];
        let saved = || Ok(class);
        let unexpected = || -> Result<[u8; 16], Error> { panic!("saved_class should not run") };

        // Paused instrument whose live worker was already armed during playback
        // must stay on isolated manual base capture instead of unlaned continuation.
        assert_eq!(
            resolve_isolation_class(None, true, false, false, true, saved).unwrap(),
            Some(class),
        );
        // Stopped instrument with no armed worker targets keeps ordinary stopped capture.
        assert_eq!(
            resolve_isolation_class(None, true, false, false, false, unexpected).unwrap(),
            None,
        );
        // Playing unlaned instrument isolates via saved identity.
        assert_eq!(
            resolve_isolation_class(None, true, false, true, false, saved).unwrap(),
            Some(class),
        );
        // Project-level isolated_class takes precedence in all transport states.
        assert_eq!(
            resolve_isolation_class(Some(project_class), true, false, false, true, unexpected)
                .unwrap(),
            Some(project_class),
        );
        // Stopped unlaned effect does not force instrument-only isolation.
        assert_eq!(
            resolve_isolation_class(None, false, false, false, true, unexpected).unwrap(),
            None,
        );
        // Playing recorded effect isolates via saved identity.
        assert_eq!(
            resolve_isolation_class(None, false, true, true, false, saved).unwrap(),
            Some(class),
        );
    }
}
