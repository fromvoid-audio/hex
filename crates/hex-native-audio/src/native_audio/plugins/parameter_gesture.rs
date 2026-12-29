//! Keyed live VST3 gestures on the exact original output and source. The caller
//! keeps canonical history and the actual native source stays in Root.
mod execution;
use super::*;
pub(super) use execution::SequencedCandidateQuery;
use execution::{
    GestureApplyContext, observed_row_matches_origin, poll_input, source_gone,
    validate_current_parameter,
};
use hex_audio::{
    plugin_effects::ManualBaseCapture,
    plugin_worker::{
        NativeParameterHold, NativeWorkerCapture, NativeWorkerCaptureProgress,
        NativeWorkerParameterChange, NativeWorkerParameterProgress,
        NativeWorkerSequencedCaptureProgress, NativeWorkerStateAfterParameter,
    },
    prepared::{AppliedAudioSource, NativeControlError, PublicationControl},
};
use hex_session::{
    device_gesture::{
        GestureKey, GestureSnapshot, GestureTarget, PluginGesturePreparation,
        PluginParameterOrigin, PluginParameterValue,
    },
    service::{
        PluginParameterCapture, PluginParameterGestureError as Error, PluginParameterGestureInput,
        PluginParameterGestureResult as Prepared, PluginParameterOverride, RequestCancellation,
    },
};
use std::sync::atomic::Ordering::Acquire;
use std::time::{Duration, Instant};

mod delivery;
mod manual_override;
pub(super) mod metadata;
use manual_override::LiveOverride;

struct PendingPoint {
    token: NativeWorkerParameterChange,
    value: PluginParameterValue,
    sequence: u64,
    opening_hold: bool,
    delivery: Option<delivery::PendingDelivery>,
    processed: bool,
    sdk_finished: bool,
    #[cfg(all(test, feature = "allocation-probe"))]
    hold_sdk_ack: bool,
}

pub(super) struct Gesture {
    key: GestureKey,
    origin: PluginParameterOrigin,
    pub(super) binding: Binding,
    output: u64,
    steps: u32,
    last: PluginParameterValue,
    sequence: u64,
    pending: Option<PendingPoint>,
    live: Option<LiveOverride>,
    capture: Option<NativeWorkerCapture>,
    capture_sequenced: bool,
    last_input: Option<NativeWorkerParameterChange>,
    last_input_idle: bool,
    sequenced_capture: Option<NativeWorkerStateAfterParameter>,
    prepared_previous: Option<NativeDeviceState>,
    before: Option<NativeDeviceState>,
    pub(super) commit: Option<(AudioSourceContext, u64)>,
    pub(super) next_program: Option<std::num::NonZeroU64>,
    commit_accepted: bool,
    capture_class: Option<[u8; 16]>,
    deliveries: Vec<hex_session::service::PluginParameterObservation>,
    retired_delivery: Option<hex_audio::foreign_parameter_delivery::Retired>,
    recording: bool,
    recording_base: Option<PluginParameterValue>,
    recorded_release: bool,
    recording_context: Option<delivery::Context>,
    recording_closed: bool,
    recording_interrupted: bool,
}

impl Gesture {
    pub(super) fn can_park(&self) -> bool {
        self.recording
            && self.pending.is_none()
            && self.commit.is_none()
            && !self.recorded_release
            && !self.recording_closed
            && !self.recording_interrupted
            && self.live.as_ref().is_some_and(|live| !live.invalidated)
    }
}

fn refused(reason: impl Into<String>) -> Error {
    Error::Refused(reason.into())
}
fn lost() -> Error {
    Error::SourceLost("vst3 parameter source changed".into())
}

/// Stopped unlaned instruments retain full-state capture only while their live
/// worker has no armed authored targets. Running instruments—and paused
/// instruments whose live worker was already extended with authored targets
/// during playback—need isolation so commits use `ManualBaseCapture` rather
/// than unlaned continuation (which requires `node.automation.is_empty()`).
/// Explicitly recorded effects also isolate their live worker.
/// Saved identity chooses the mode; SDK/Root still admit the target.
fn resolve_isolation_class(
    isolated_class: Option<[u8; 16]>,
    is_instrument: bool,
    records_touch: bool,
    playing: bool,
    source_has_authored: bool,
    saved_class: impl FnOnce() -> Result<[u8; 16], Error>,
) -> Result<Option<[u8; 16]>, Error> {
    if let Some(class) = isolated_class {
        Ok(Some(class))
    } else if (is_instrument && (playing || source_has_authored)) || (records_touch && playing) {
        saved_class().map(Some)
    } else {
        Ok(None)
    }
}

fn isolation_class(
    input: &PluginParameterGestureInput<'_>,
    playing: bool,
    source_has_authored: bool,
) -> Result<Option<[u8; 16]>, Error> {
    resolve_isolation_class(
        input.isolated_class(),
        input.is_instrument(),
        input.records_touch(),
        playing,
        source_has_authored,
        || {
            Hosting::saved_identity_on_control(input.canonical_state())
                .map(|identity| identity.class.bytes())
                .map_err(refused)
        },
    )
}

fn admit<T>(
    control: &mut PublicationControl,
    mut begin: impl FnMut(&mut PublicationControl) -> Result<T, NativeControlError>,
) -> Result<T, Error> {
    let deadline = Instant::now() + Duration::from_millis(150);
    loop {
        match begin(control) {
            Err(
                NativeControlError::PreparationBusy
                | NativeControlError::ParameterMailboxBusy
                | NativeControlError::CaptureMailboxBusy
                | NativeControlError::ControllerMailboxBusy
                | NativeControlError::SourceBusy,
            ) if Instant::now() < deadline => edits::poll_control_fast(control),
            Err(NativeControlError::ControllerQueryPending) if Instant::now() < deadline => {
                edits::poll_control_fast(control)
            }
            Err(reason) if source_gone(&reason) => return Err(lost()),
            result => return result.map_err(|error| refused(error.to_string())),
        }
    }
}

impl Plugins {
    /// Borrow the pending gesture and the still-canonical predecessor for one
    /// prospective publication. Neither borrowed state transfers source custody.
    pub(in crate::native_audio) fn sequenced_publication_request<'a>(
        &'a self,
        control: Option<&PublicationControl>,
        desired: Option<&'a CanonicalAudioSourceSnapshot>,
        successor: AudioSourceContext,
        playback: &hex_engine::playback::Playback,
    ) -> Result<Option<hex_audio::prepared::NativeParameterContinuationRequest<'a>>, String> {
        if let Some(replay) = self.retiring_replay_capture.as_ref() {
            if replay.isolated_source(successor).is_some()
                && !self.replay_editor_is_held(replay.binding)
            {
                return Err("vst3 isolated replay lost its successor editor hold".into());
            }
            return replay.publication_request(control, desired, successor, playback);
        }
        let Some(gesture) = self.parameter_gesture.as_ref() else {
            return Ok(None);
        };
        let Some((predecessor, sequence)) = gesture.commit else {
            return Ok(None);
        };
        let Some(fact) = gesture.sequenced_capture.as_ref() else {
            return Ok(None);
        };
        if gesture.live.is_some()
            || gesture.recording
            || sequence != gesture.sequence
            || successor.project_generation != predecessor.project_generation
            || predecessor.editor_revision.checked_add(1) != Some(successor.editor_revision)
        {
            return Ok(None);
        }
        let Some(node) = playback.foreign_nodes_on_control().find(|node| {
            node.device_id == gesture.origin.device.value()
                && node.automation.is_empty()
                && node.modulation.is_none()
                && node.configuration.as_deref().is_some_and(|state| {
                    state.shares_payload_storage_with(fact.state()) && *state == *fact.state()
                })
        }) else {
            return Ok(None);
        };
        if !playback.has_foreign_binding_on_control(node.owner, node.device_id, gesture.binding) {
            return Ok(None);
        }
        let desired = desired
            .filter(|snapshot| snapshot.context() == predecessor)
            .ok_or("vst3 continuation predecessor is unavailable")?;
        let mut previous = None;
        desired
            .effect_preparation()
            .visit_plugin_devices(|destination, device, state| {
                if destination.owner() == node.owner && device == node.device_id {
                    previous = Some(state);
                }
                Ok(())
            })?;
        let previous = previous.ok_or("vst3 continuation predecessor differs")?;
        let previous = match gesture.prepared_previous.as_ref() {
            Some(prepared) if prepared == previous => prepared,
            Some(_) => return Err("vst3 continuation predecessor changed".into()),
            None => previous,
        };
        let control = control.ok_or("vst3 continuation output unavailable")?;
        let playing = control.status.playing.load(Acquire);
        let (source, transport_epoch) = control
            .status
            .native_parameter_source(playing)
            .filter(|(source, _)| {
                source.context == predecessor && source.output_identity == gesture.output
            })
            .ok_or("vst3 continuation source changed")?;
        let identity =
            hex_audio::prepared::NativeProcessorIdentity::new(node.owner, node.device_id)
                .map_err(|_| "vst3 continuation identity differs")?;
        Ok(Some(
            hex_audio::prepared::NativeParameterContinuationRequest {
                source,
                transport_epoch,
                playing,
                successor,
                identity,
                binding: gesture.binding,
                previous_state: previous,
                capture: hex_audio::prepared::NativeParameterContinuationCapture::Point {
                    fact,
                    parameter: gesture.origin.parameter,
                    normalized: gesture.sdk_value(gesture.last),
                },
            },
        ))
    }

    pub(in crate::native_audio) fn parameter_requires_restore(
        &mut self,
        control: &mut PublicationControl,
        context: AudioSourceContext,
        device: u64,
    ) -> Result<bool, String> {
        if self
            .restore
            .as_ref()
            .is_some_and(super::restore::Restore::submitted)
        {
            self.poll_restore(control, Some(context));
        }
        if self.restore.is_some() {
            return Err("wait for stopped vst3 restoration".into());
        }
        if control
            .status
            .playing
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Ok(false);
        }
        let source = self
            .sources
            .iter()
            .rev()
            .find(|source| {
                source.accepted
                    && !source.retiring
                    && source.project_generation == context.project_generation
                    && source.device == device
            })
            .ok_or("vst3 parameter source changed")?;
        if control
            .status
            .recording_source()
            .is_none_or(|source| source.context != context)
        {
            return Err("vst3 parameter source changed".into());
        }
        Ok(control
            .native_source_endpoint_status(source.binding)
            .is_some_and(|(_, live)| !live))
    }
    // Only control-side recording holds may yield focus. Polling still owns
    // invalidated loans until the output has retired each delivery.
    pub(super) fn for_each_parameter(&mut self, mut visit: impl FnMut(&mut Self)) {
        visit(self);
        let current = self.parameter_gesture.take();
        let mut held = std::mem::take(&mut self.held_parameters);
        for i in (0..held.len()).rev() {
            self.parameter_gesture = Some(held.swap_remove(i));
            visit(self);
            held.extend(self.parameter_gesture.take());
        }
        self.parameter_gesture = current;
        self.held_parameters = held;
    }
    pub(in crate::native_audio) fn parameter_gesture(
        &mut self,
        control: &mut PublicationControl,
        input: PluginParameterGestureInput<'_>,
        cancellation: Option<&RequestCancellation>,
        clock: Option<(u32, hex_session::service::ResidentRuntimeLoop)>,
    ) -> Result<Prepared, Error> {
        if input.requires_delivery_confirmation() {
            self.confirmed_parameters
                .try_reserve(2)
                .map_err(|_| refused("could not reserve confirmed vst3 observations"))?;
        }
        if !self.confirmed_parameters.is_empty()
            && !matches!(input.operation(), PluginGesturePreparation::Restore { .. })
        {
            return Err(refused("retain confirmed vst3 points before another input"));
        }
        if let PluginGesturePreparation::Begin {
            origin, snapshot, ..
        } = input.operation()
        {
            let restored_revision = self
                .restore
                .as_ref()
                .and_then(super::restore::Restore::submitted_revision);
            let deadline = Instant::now() + Duration::from_secs(3);
            while self
                .restore
                .as_ref()
                .is_some_and(super::restore::Restore::submitted)
            {
                self.poll_restore(control, Some(input.context()));
                if self.restore.is_none() {
                    break;
                }
                if Instant::now() >= deadline {
                    return Err(refused("stopped vst3 restoration has not been installed"));
                }
                edits::poll_control(control);
            }
            if restored_revision.is_some_and(|revision| {
                control
                    .status
                    .applied_revision
                    .load(std::sync::atomic::Ordering::Acquire)
                    != revision
            }) {
                return Err(refused("stopped vst3 restoration was refused"));
            }
            self.release_accepted_commit(control, input.context());
            if !self.held_parameters.is_empty() || self.parameter_gesture.is_some() {
                let mut all = self.parameter_gesture.iter().chain(&self.held_parameters);
                if !input.records_touch()
                    || all.clone().count() >= hex_engine::MAX_CONCURRENT_NATIVE_OVERRIDES
                    || all.any(|g| {
                        !g.can_park()
                            || g.origin.context != origin.context
                            || g.key == snapshot.key
                            || (g.origin.device == origin.device
                                && g.origin.parameter == origin.parameter)
                    })
                {
                    return Err(refused("vst3 controller is busy"));
                }
                self.held_parameters.extend(self.parameter_gesture.take());
            }
            if self.restore.is_some() {
                return Err(refused("vst3 controller is busy"));
            }
            self.yield_parameters_to_control(control, input.context(), cancellation)
                .map_err(refused)?;
            self.drain_parameter_conversion_for_control(control, input.context(), cancellation)
                .map_err(refused)?;
            let inventory = self
                .observed_parameters
                .iter()
                .find(|inventory| {
                    inventory.query.context == origin.context
                        && inventory.query.device == origin.device
                        && control.output_identity() == Some(inventory.query.output_identity)
                })
                .ok_or_else(|| refused("refresh the vst3 parameter list"))?;
            let row = inventory
                .rows
                .iter()
                .find(|row| observed_row_matches_origin(row, origin, input.records_touch()))
                .ok_or_else(|| refused("vst3 parameter metadata changed · refresh the list"))?;
            let source = self
                .sources
                .iter()
                .rev()
                .find(|source| {
                    source.accepted
                        && !source.retiring
                        && source.project_generation == origin.context.project_generation
                        && source.device == origin.device.value()
                })
                .ok_or_else(lost)?;
            if source
                .authored
                .as_ref()
                .and_then(AuthoredSelection::dense_parameter)
                == Some(origin.parameter)
            {
                return Err(refused("vst3 parameter is owned by its modulation lane"));
            }
            let binding = source.binding;
            let original =
                edits::original_state(control, binding, cancellation).map_err(refused)?;
            if !original.processing_eq(input.canonical_state())
                && !edits::captured_state_approved(
                    control,
                    binding,
                    input.canonical_state(),
                    cancellation,
                )
                .map_err(refused)?
            {
                return Err(lost());
            }
            let cached = self
                .cached_canonical_bases
                .iter()
                .find(|entry| entry.binding() == binding)
                .map(|entry| entry.facts().canonical_state());
            let prepared_previous =
                prepared_predecessor(input.canonical_state(), original, cached)?;
            let steps = row.steps;
            let automation_class = row.automation_class;
            let output = inventory.query.output_identity;
            if binding.root != inventory.binding.root
                || binding.instance != inventory.binding.instance
                || binding.graph != inventory.binding.graph
            {
                return Err(lost());
            }
            self.drain_editor_queries_for_control(control, binding, input.context(), cancellation)
                .map_err(refused)?;
            // Revalidate capability on the actual original SDK source,
            // including after renewal. One fresh target page is independent
            // of PCM value revisions and the total inventory size.
            let (current_value, _) = validate_current_parameter(
                control,
                binding,
                origin,
                steps,
                input.reading_class().is_some() || input.records_touch(),
            )?;
            let mut uses_hold = self
                .sources
                .iter()
                .find(|source| source.binding == binding)
                .and_then(|source| source.authored.as_ref())
                .is_some_and(|armed| {
                    automation_class.is_some_and(|class| armed.contains(class, origin.parameter))
                });
            let source_has_authored = self.source_has_authored(binding);
            let playing = control.status.playing.load(Acquire);
            let isolated_class = isolation_class(&input, playing, source_has_authored)?;
            if (input.is_instrument() || input.records_touch()) && playing && !uses_hold {
                let class = isolated_class
                    .filter(|class| automation_class == Some(*class))
                    .ok_or_else(|| refused("create an automation lane for this parameter before editing during playback"))?;
                let selection = metadata::extend(
                    metadata::ExtendContext {
                        host: self
                            .host
                            .as_ref()
                            .ok_or_else(|| refused("qualified vst3 helper unavailable"))?,
                        observed: &self.observed_parameters,
                        constructor_cache: &mut self.cached_constructor_bases,
                        cancellation,
                    },
                    control,
                    binding,
                    class,
                    origin,
                    steps,
                    input.records_touch(),
                )?;
                self.sources
                    .iter_mut()
                    .find(|source| source.binding == binding)
                    .ok_or_else(lost)?
                    .authored = Some(selection);
                uses_hold = true;
            }
            let live = if let Some(class) = isolated_class {
                let (source, transport_epoch) = control
                    .status
                    .native_parameter_source(playing)
                    .filter(|(source, _)| source.context == input.context())
                    .filter(|_| input.reading_class().is_none() || automation_class == Some(class))
                    .ok_or_else(|| refused("vst3 parameter source is not ready"))?;
                Some(LiveOverride::new(
                    source,
                    transport_epoch,
                    class,
                    input.reading_class().is_some(),
                    uses_hold,
                    playing,
                ))
            } else {
                None
            };
            let mut origin = origin;
            if live
                .as_ref()
                .is_some_and(|live| live.reading && !live.playing)
            {
                // A list can predate playback. Cancel must restore the actual
                // stopped worker value observed at Begin, including after a
                // moving authored envelope changed it beneath that list.
                origin.initial = current_value;
            }
            let mut gesture = Gesture {
                key: snapshot.key,
                origin,
                binding,
                output,
                steps,
                last: origin.initial,
                sequence: 0,
                pending: None,
                live,
                capture: None,
                capture_sequenced: false,
                last_input: None,
                last_input_idle: false,
                sequenced_capture: None,
                prepared_previous: (!prepared_previous
                    .shares_payload_storage_with(input.canonical_state()))
                .then_some(prepared_previous),
                before: None,
                commit: None,
                next_program: None,
                commit_accepted: false,
                capture_class: automation_class,
                deliveries: Vec::new(),
                retired_delivery: None,
                recording: input.records_touch(),
                recording_base: None,
                recorded_release: false,
                recording_context: None,
                recording_closed: false,
                recording_interrupted: false,
            };
            if !gesture.current(self, control, input.context()) {
                return Err(lost());
            }
            if gesture.recording {
                let live = gesture
                    .live
                    .as_ref()
                    .filter(|live| live.playing && live.uses_hold)
                    .ok_or_else(|| refused("recording requires the eligible live vst3 target"))?;
                if !live.reading {
                    let metadata =
                        edits::source_metadata(control, binding, cancellation).map_err(refused)?;
                    if Some(metadata.selection().cid) != automation_class {
                        return Err(lost());
                    }
                    let normalized = metadata
                        .authored_base_values()
                        .find_map(|(id, base)| (id == origin.parameter).then_some(base))
                        .ok_or_else(|| refused("vst3 recording target has no verified base"))?;
                    gesture.recording_base =
                        Some(PluginParameterValue::new(normalized).map_err(refused)?);
                }
                let capture = delivery::Context::new(&gesture, control, input.context(), clock)?;
                gesture.recording_context = Some(capture);
                self.confirmed_parameters.push_back(capture.ready(&gesture));
            }
            self.parameter_gesture = Some(gesture);
            return Ok(Prepared::Applied);
        }
        let snapshot = match input.operation() {
            PluginGesturePreparation::Preview(snapshot)
            | PluginGesturePreparation::Restore { snapshot, .. }
            | PluginGesturePreparation::Commit(snapshot) => snapshot,
            PluginGesturePreparation::Begin { .. } => {
                return Err(refused("vst3 gesture already began"));
            }
        };
        if let Some(index) = self
            .held_parameters
            .iter()
            .position(|g| g.matches(snapshot))
        {
            let other = self.held_parameters.swap_remove(index);
            self.held_parameters
                .extend(self.parameter_gesture.replace(other));
        }
        let mut gesture = self.parameter_gesture.take().ok_or_else(lost)?;
        let source_has_authored = self.source_has_authored(gesture.binding);
        let result = if !gesture.current(self, control, input.context()) {
            Err(lost())
        } else {
            gesture.observe_parameter_loop(control);
            gesture.apply(
                GestureApplyContext {
                    control,
                    host: self.host.as_ref(),
                    diagnostics: self.diagnostics.as_ref(),
                    cancellation,
                },
                &input,
                source_has_authored,
                clock,
            )
        };
        self.confirmed_parameters
            .extend(gesture.deliveries.drain(..));
        let source_lost = matches!(&result, Err(Error::SourceLost(_)));
        let restored =
            result.is_ok() && matches!(input.operation(), PluginGesturePreparation::Restore { .. });
        if source_lost && let Some(live) = gesture.live.as_mut() {
            live.invalidated = true;
            live.discard = true;
        }
        // Live refusal can still own a queued input, scratch or hold. Keep it
        // on this worker's regular poll path until its actual terminal.
        if !restored && (!source_lost || gesture.live.is_some()) {
            self.parameter_gesture = Some(gesture);
        }
        result
    }

    fn source_has_authored(&self, binding: Binding) -> bool {
        self.sources
            .iter()
            .find(|source| source.binding == binding)
            .is_some_and(|source| source.authored.is_some())
    }

    /// Release a completed accepted commit override before checking controller
    /// availability for the next gesture, metadata refresh, or conversion.
    pub(super) fn release_accepted_commit(
        &mut self,
        control: &mut PublicationControl,
        context: AudioSourceContext,
    ) {
        if self
            .parameter_gesture
            .as_ref()
            .is_some_and(|gesture| gesture.commit_accepted)
        {
            self.poll_parameter_override(control, Some(context));
        }
    }

    pub(in crate::native_audio) fn finish_parameter_gesture(
        &mut self,
        context: AudioSourceContext,
        key: GestureKey,
        sequence: u64,
        accepted: bool,
    ) {
        if let Some(gesture) = self.parameter_gesture.as_mut()
            && gesture.key == key
            && gesture.commit == Some((context, sequence))
        {
            if accepted {
                self.observed_parameters.clear();
                if gesture.next_program.is_some()
                    && gesture
                        .live
                        .as_ref()
                        .is_some_and(|live| live.hold.is_some())
                {
                    gesture.commit_accepted = true;
                } else {
                    self.parameter_gesture = None;
                }
            } else if gesture.recording && gesture.recorded_release {
                // An actual recorded restoration already ended the hold.
                // Failed take publication must not retain a dead controller
                // gesture or prevent the next Begin on this live source.
                self.parameter_gesture = None;
            } else {
                // A retained refusal still owns its acknowledged preview.
                // Cancel/source loss releases it; rejected publication does not.
                gesture.commit = None;
                gesture.next_program = None;
            }
        }
    }
}

/// Match NativeEffectDefinition::prepare_instance_state before the next
/// compile replaces the cached bases. The callback compares payload identity,
/// so a new capture of the same bytes cannot stand in for the installed state.
/// This is comparison data only. Undo still uses the worker's live capture.
fn prepared_predecessor(
    canonical: &NativeDeviceState,
    original: NativeDeviceState,
    cached: Option<&NativeDeviceState>,
) -> Result<NativeDeviceState, Error> {
    let prepared = if original.processing_eq(canonical) {
        original
    } else if let Some(state) = cached.filter(|state| state.processing_eq(canonical)) {
        state.clone()
    } else {
        return Ok(canonical.clone());
    };
    prepared
        .with_host_metadata_from(canonical)
        .map_err(|_| refused("vst3 predecessor metadata differs"))
}

#[cfg(test)]
mod predecessor_tests {
    use super::*;

    #[test]
    fn revisiting_a_value_keeps_the_prepared_payload_for_the_next_edit() {
        let state = |value| {
            NativeDeviceState::new(
                hex_engine::DeviceTypeId::from_static("hex.vst3"),
                1,
                vec![value],
            )
            .unwrap()
        };
        let original = state(0);
        let cached = state(127);
        for (value, installed) in [(0, &original), (127, &cached)] {
            let capture = state(value).with_input_gain_db(-3.0).unwrap();
            assert!(!capture.shares_payload_storage_with(installed));
            let previous = prepared_predecessor(&capture, original.clone(), Some(&cached)).unwrap();
            assert_eq!(previous, capture);
            assert!(previous.shares_payload_storage_with(installed));
        }
        let other = state(33);
        let previous = prepared_predecessor(&other, original, Some(&cached)).unwrap();
        assert!(previous.shares_payload_storage_with(&other));
    }
}
