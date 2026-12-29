//! GPUI owns one pointer gesture and a bounded delivery batch. Session owns
//! the draft and history. The callback owns actual application and restoration.
//! Refused submissions leave the original batch and any unread endpoint or
//! retired receipts with this recorder. Cancel stops new input; neither a
//! callback terminal nor an unavailable worker resolves that recovery custody.
use super::EditorView;
use hex_audio::{
    native_parameter_input::{
        AbortReason, MAX_PENDING_RECEIPTS, MAX_PENDING_VALUE_RECEIPTS, Receipt, Target,
    },
    prepared::{Client, RetiredScalarReceiptBatch, RetiredScalarReceipts, ScalarReceipt},
};
use hex_engine::{NativeParameterApplication, NativeTransientValue};
use hex_lattice_contract::{DeviceAutomationTarget, HostGain, ParameterValue};
use hex_project::DeviceId;
use hex_session::{
    device_gesture::{
        GestureClient, GestureKey, GesturePhase, GestureTarget, PluginParameterOrigin,
    },
    service::{
        DeviceAutomationTakeAction as Action, DeviceAutomationTakeProgress as Progress,
        DeviceAutomationTakeScope, Event, MAX_NATIVE_RECOVERY_CONTINUATION_EVENTS,
        NativeRecoveryContinuation, NativeRecoveryTerminal, Request,
        automation_draft::{DraftProvenance, EVENTS_PER_BATCH},
    },
};
use hex_widgets::NumericEventPhase;
use std::sync::{Arc, atomic::Ordering::Acquire};
mod editor_input;
mod plugin_latch;
use editor_input::{EditorArm, EditorCapture, EditorGroupSelection};
mod preview;
pub(in crate::editor) use preview::History;
use preview::{DeferredTake, Trace};
mod latch;
mod loop_switch;
mod view;

// A refused writer batch can coexist with an entire endpoint window. Reserve
// room to read the terminal even when both sets of applied values are full.
const RETAINED_BATCH_CAPACITY: usize = EVENTS_PER_BATCH + MAX_PENDING_RECEIPTS;
const _: () = assert!(
    EVENTS_PER_BATCH + MAX_PENDING_VALUE_RECEIPTS <= MAX_NATIVE_RECOVERY_CONTINUATION_EVENTS
);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Arm {
    generation: u64,
    revision: u64,
    target: ArmTarget,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ArmTarget {
    Native {
        device: DeviceId,
        kind: DeviceAutomationTarget,
    },
    Vst3 {
        device: DeviceId,
        class: [u8; 16],
        parameter: u32,
    },
}

#[derive(Default)]
pub(super) struct Recorder {
    arm: Option<Arm>,
    touch: Option<Touch>,
    held: Vec<Touch>,
    next: Option<NextTouch>,
    pub(super) edit: Option<Box<super::device_gesture::LatchEdit>>,
    deferred_takes: std::collections::VecDeque<DeferredTake>,
    deferred_in_flight: Option<u64>,
    serial: u64,
    request: u64,
    plugins: Vec<plugin_latch::PluginLatch>,
    ending_plugins: bool,
    plugin_take: Option<(GestureKey, Arm)>,
    plugin_history: preview::History,
    editor_arm: Option<EditorArm>,
    editor_group: Option<EditorGroupSelection>,
    editor_take: Option<EditorCapture>,
}

impl Recorder {
    pub(in crate::editor) fn service_disconnected(&mut self) -> bool {
        let had = self.has_deferred_or_busy()
            || self.arm.is_some()
            || self.plugin_take.is_some()
            || self.editor_arm.is_some()
            || self.editor_group.is_some()
            || self.editor_take.is_some();
        self.arm = None;
        self.touch = None;
        self.held.clear();
        self.next = None;
        self.edit = None;
        self.deferred_takes.clear();
        self.deferred_in_flight = None;
        self.plugins.clear();
        self.ending_plugins = false;
        self.plugin_take = None;
        self.editor_arm = None;
        self.editor_group = None;
        self.editor_take = None;
        had
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Starting,
    Delivering,
    Sealing,
    Orphaned,
    Retained,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Submission {
    Begin,
    Append,
    Terminal,
    Poll,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum End {
    Release,
    Cancel,
}

/// While the preceding lane drains its final batch, retain the new control's latest
/// intent and lease. Only callback receipts become recorded automation.
struct NextTouch {
    gesture: GestureTarget,
    key: GestureKey,
    latest: ParameterValue,
    end: Option<End>,
    stamp: DraftProvenance,
}

struct Touch {
    latch: bool,
    switching: bool,
    gesture: GestureTarget,
    // The target and draft remain keyed to Begin for every delivery.
    audio: Target,
    loop_source: Option<hex_audio::prepared::AppliedAudioSource>,
    pending_loop_revision: Option<u64>,
    scope: DeviceAutomationTakeScope,
    phase: Phase,
    latest: ParameterValue,
    pending: Option<NativeTransientValue>,
    end: Option<End>,
    end_sent: Option<End>,
    issued_sequence: u64,
    delivered_sequence: u64,
    in_flight: Option<(u64, Submission)>,
    batch: Vec<(u64, NativeParameterApplication)>,
    trace: Trace,
    terminal: Option<Action>,
    retired: Option<RetiredScalarReceipts>,
    retired_batch: Option<Box<RetiredScalarReceiptBatch>>,
    retired_read: usize,
}

impl Touch {
    fn key(&self) -> GestureKey {
        GestureKey {
            generation: self.scope.stamp.project_generation,
            token: self.audio.gesture_serial,
        }
    }

    fn receipt(&mut self, receipt: Receipt) {
        if receipt.target() != self.audio {
            return;
        }
        match receipt {
            Receipt::Applied {
                sequence,
                application,
                ..
            } => {
                self.delivered_sequence = self.delivered_sequence.max(sequence);
                self.trace.applied(application);
                self.batch.push((sequence, application));
            }
            Receipt::Superseded { .. } => {}
            Receipt::Finished { application, .. } => {
                self.trace.finish(application);
                self.terminal = Some(Action::Finish(application))
            }
            Receipt::Aborted { reason, .. } => {
                self.trace.discard();
                self.terminal = Some(Action::Abort(abort_reason(reason)))
            }
        }
    }

    /// Drain one bounded source window. Return true only if the source had
    /// no further receipt before the current work or storage limit.
    fn drain_receipts(
        &mut self,
        held: &mut [Touch],
        mut next: impl FnMut() -> Option<ScalarReceipt>,
    ) -> bool {
        let (capacity, steps) = if self.phase == Phase::Orphaned {
            (RETAINED_BATCH_CAPACITY, MAX_PENDING_RECEIPTS)
        } else {
            (EVENTS_PER_BATCH, EVENTS_PER_BATCH)
        };
        for _ in 0..steps {
            if self.batch.len() >= capacity || self.terminal.is_some() {
                break;
            }
            match next() {
                Some(ScalarReceipt::NativeParameter(receipt)) => {
                    if let Some(lane) = held.iter_mut().find(|t| t.audio == receipt.target()) {
                        lane.receipt(receipt);
                    } else {
                        self.receipt(receipt);
                    }
                }
                Some(ScalarReceipt::Gain(_)) => {}
                None => return true,
            }
        }
        false
    }

    fn drain(&mut self, client: Option<&mut Client>, held: &mut [Touch]) {
        if self.terminal.is_some()
            || self
                .in_flight
                .is_some_and(|(_, kind)| kind == Submission::Append)
        {
            return;
        }
        if let Some(client) = client {
            self.drain_receipts(held, || {
                client
                    .native_parameter_receipt()
                    .map(ScalarReceipt::NativeParameter)
            });
            return;
        }
        if self.retired_batch.is_none()
            && let Some(result) = self
                .retired
                .as_mut()
                .and_then(RetiredScalarReceipts::try_take)
        {
            self.retired = None;
            match result {
                Ok(batch) => self.retired_batch = Some(Box::new(batch)),
                Err(_) => self.terminal = Some(Action::Interrupt),
            }
        }
        if let Some(batch) = self.retired_batch.take() {
            let mut read = 0;
            let exhausted = {
                let mut receipts = batch.receipts().skip(self.retired_read);
                self.drain_receipts(held, || {
                    let receipt = receipts.next()?;
                    read += 1;
                    Some(receipt)
                })
            };
            self.retired_read += read;
            if exhausted && self.terminal.is_none() {
                self.terminal = Some(Action::Interrupt);
            }
            if self.terminal.is_none() {
                self.retired_batch = Some(batch);
            }
        } else if self.retired.is_none() && self.terminal.is_none() {
            self.terminal = Some(Action::Interrupt);
        }
    }

    fn next_submission(&self) -> Option<(Submission, Action)> {
        if self.in_flight.is_some() {
            return None;
        }
        match self.phase {
            Phase::Starting | Phase::Orphaned | Phase::Retained => None,
            Phase::Delivering if !self.batch.is_empty() => Some((
                Submission::Append,
                Action::Append(Arc::from(self.batch.as_slice())),
            )),
            Phase::Delivering => self.terminal.as_ref().map(|terminal| {
                (
                    Submission::Terminal,
                    match *terminal {
                        Action::Finish(application) => Action::Finish(application),
                        Action::Abort(reason) => Action::Abort(reason),
                        _ => Action::Interrupt,
                    },
                )
            }),
            Phase::Sealing => Some((Submission::Poll, Action::Poll)),
        }
    }

    fn retain_after_refusal(&mut self) {
        self.phase = if self.terminal.is_some() {
            Phase::Retained
        } else {
            Phase::Orphaned
        };
        self.end = Some(End::Cancel);
        self.in_flight = None;
    }

    fn release_ready(&self) -> bool {
        self.end == Some(End::Release)
            && self.end_sent.is_none()
            && self.issued_sequence != 0
            && self.delivered_sequence == self.issued_sequence
    }

    fn drive_audio(&mut self, client: &mut Client) -> Result<(), &'static str> {
        if self.terminal.is_some() {
            return Ok(());
        }
        if self.end == Some(End::Cancel) {
            if self.end_sent != Some(End::Cancel) {
                client.native_parameter_cancel_for(self.audio)?;
                self.end_sent = Some(End::Cancel);
            }
            return Ok(());
        }
        if let Some(value) = self.pending {
            match client.native_parameter_change_for(self.audio, value) {
                Ok(()) => {
                    self.issued_sequence = self
                        .issued_sequence
                        .checked_add(1)
                        .ok_or("automation input sequence limit reached")?;
                    self.pending = None;
                }
                Err(
                    "native parameter input is applying; retry the value"
                    | "native parameter input command queue is full",
                ) => return Ok(()),
                Err(error) => return Err(error),
            }
        }
        // A Clear admitted in the same callback as the final Set would
        // supersede it before the processor ever hears the intended value.
        if self.switching
            && self.delivered_sequence == self.issued_sequence
            && self.pending.is_none()
        {
            client.native_parameter_flush_all()?;
            self.end_sent = Some(End::Release);
        } else if self.release_ready() {
            client.native_parameter_release_for(self.audio)?;
            self.end_sent = Some(End::Release);
        }
        Ok(())
    }
}

pub(super) fn automation_target(
    parameter: hex_lattice_contract::ParameterId,
) -> DeviceAutomationTarget {
    if parameter == hex_engine::DEVICE_INPUT_GAIN.id {
        DeviceAutomationTarget::HostInputGain
    } else if parameter == hex_engine::DEVICE_OUTPUT_GAIN.id {
        DeviceAutomationTarget::HostOutputGain
    } else {
        DeviceAutomationTarget::Parameter(parameter)
    }
}

fn input_value(
    kind: DeviceAutomationTarget,
    value: ParameterValue,
) -> Result<NativeTransientValue, &'static str> {
    match (kind, value) {
        (DeviceAutomationTarget::Parameter(id), value) => {
            Ok(NativeTransientValue::Parameter { id, value })
        }
        (DeviceAutomationTarget::HostInputGain, ParameterValue::Float(db)) => HostGain::from_db(db)
            .map(NativeTransientValue::HostInputGain)
            .map_err(|_| "invalid input gain"),
        (DeviceAutomationTarget::HostOutputGain, ParameterValue::Float(db)) => {
            HostGain::from_db(db)
                .map(NativeTransientValue::HostOutputGain)
                .map_err(|_| "invalid output gain")
        }
        _ => Err("unsupported native automation control"),
    }
}

fn abort_reason(reason: AbortReason) -> hex_session::service::automation_draft::DraftAbortReason {
    use hex_session::service::automation_draft::DraftAbortReason as Draft;
    match reason {
        AbortReason::SourceChanged => Draft::SourceChanged,
        AbortReason::TargetUnavailable => Draft::TargetUnavailable,
        AbortReason::TransportChanged => Draft::TransportChanged,
        AbortReason::OutputFailed => Draft::OutputFailed,
        AbortReason::UnsupportedOutput => Draft::UnsupportedOutput,
        AbortReason::Cancelled => Draft::Cancelled,
        AbortReason::ClockExhausted => Draft::ClockExhausted,
    }
}

impl Recorder {
    pub(super) fn reserve_request(&mut self) -> Result<u64, &'static str> {
        self.request = self
            .request
            .checked_add(1)
            .ok_or("automation request limit reached")?;
        Ok(self.request)
    }
    pub(super) fn preview_active(&self) -> bool {
        self.touch
            .as_ref()
            .is_some_and(|t| t.phase == Phase::Delivering)
            || self.plugin_take.is_some()
            || !self.plugins.is_empty()
            || self.editor_take.is_some()
    }

    pub(super) fn busy(&self) -> bool {
        !self.plugins.is_empty() || self.native_busy()
    }
    fn native_busy(&self) -> bool {
        self.touch.is_some()
            || !self.held.is_empty()
            || self.next.is_some()
            || self.edit.is_some()
            || self.editor_take.is_some()
    }

    #[cfg(all(test, not(feature = "ui-test-support")))]
    fn begin_plugin(
        &mut self,
        client: &mut GestureClient,
        origin: PluginParameterOrigin,
        class: Option<[u8; 16]>,
        playing: bool,
        desired_playing: bool,
    ) -> Result<GestureKey, &'static str> {
        self.begin_plugin_for_mode(client, origin, class, playing, desired_playing, false)
    }

    pub(super) fn begin_plugin_for_mode(
        &mut self,
        client: &mut GestureClient,
        origin: PluginParameterOrigin,
        class: Option<[u8; 16]>,
        playing: bool,
        desired_playing: bool,
        global_record_enabled: bool,
    ) -> Result<GestureKey, &'static str> {
        let explicit_arm = self.arm.filter(|arm| {
            arm.generation == origin.context.project_generation
                && class.is_some_and(|class| {
                    arm.target
                        == ArmTarget::Vst3 {
                            device: origin.device,
                            class,
                            parameter: origin.parameter,
                        }
                })
        });
        let arm = explicit_arm.or_else(|| {
            if !global_record_enabled {
                return None;
            }
            let class = class?;
            Some(Arm {
                generation: origin.context.project_generation,
                revision: origin.context.editor_revision,
                target: ArmTarget::Vst3 {
                    device: origin.device,
                    class,
                    parameter: origin.parameter,
                },
            })
        });
        let Some(arm) = arm else {
            return client.begin_plugin(origin);
        };
        if playing != desired_playing {
            return Err("wait for playback to settle before recording automation");
        }
        if !playing {
            return client.begin_plugin(origin);
        }
        if arm.revision != origin.context.editor_revision {
            return Err("automation arm changed · arm this parameter again");
        }
        let key = client.begin_plugin_recording(origin)?;
        self.plugin_history = preview::History::default();
        self.plugin_take = Some((key, arm));
        Ok(key)
    }

    pub(super) fn has_deferred(&self) -> bool {
        !self.deferred_takes.is_empty() || self.deferred_in_flight.is_some()
    }

    pub(super) fn has_deferred_or_busy(&self) -> bool {
        self.busy() || self.has_deferred()
    }

    pub(super) fn owns(&self, target: GestureTarget, key: Option<GestureKey>) -> bool {
        if let Some(next) = &self.next {
            return next.gesture == target && Some(next.key) == key && next.end.is_none();
        }
        self.touch.as_ref().is_some_and(|touch| {
            touch.gesture == target && Some(touch.key()) == key && touch.end.is_none()
        })
    }

    pub(super) fn value(&self, target: GestureTarget) -> Option<ParameterValue> {
        if let Some(next) = &self.next
            && next.gesture == target
        {
            return Some(next.latest);
        }
        self.touch
            .iter()
            .chain(&self.held)
            .find(|touch| {
                touch.gesture == target && touch.phase != Phase::Sealing && touch.terminal.is_none()
            })
            .map(|touch| touch.latest)
    }
}

#[cfg(test)]
use hex_audio::prepared::AppliedAudioSource;
#[cfg(test)]
use hex_engine::{AudioSourceContext, NativeTransientOperation};
#[cfg(test)]
use hex_lattice_contract::DeviceTypeId;
#[cfg(test)]
use hex_project::{Command, Created, Editor, Project};

#[cfg(test)]
fn touch() -> Touch {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
    let state =
        hex_engine::default_native_device_state(DeviceTypeId::from_static("hex.utility")).unwrap();
    let Created::Device(device) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertMainDevice {
                before: None,
                state,
            },
        ))
        .unwrap()
    else {
        panic!("utility fixture did not create a device");
    };
    let kind = DeviceAutomationTarget::HostOutputGain;
    let input = hex_engine::native_parameter_input_target(editor.project(), device, kind).unwrap();
    let audio = Target {
        input,
        source: AppliedAudioSource {
            context: AudioSourceContext {
                project_generation: 1,
                editor_revision: 1,
            },
            audio_revision: 2,
            output_identity: 4,
        },
        transport_epoch: 3,
        gesture_serial: 5,
    };
    Touch {
        latch: false,
        switching: false,
        gesture: GestureTarget::DeviceParameter {
            device,
            parameter: hex_engine::DEVICE_OUTPUT_GAIN.id,
        },
        audio,
        loop_source: None,
        pending_loop_revision: None,
        scope: DeviceAutomationTakeScope {
            target: input.into(),
            stamp: DraftProvenance {
                sample_rate: 48_000,
                output_identity: 4,
                project_generation: 1,
                editor_revision: 1,
                audio_revision: 2,
                transport_epoch: 3,
                gesture_serial: 5,
            },
        },
        phase: Phase::Starting,
        latest: ParameterValue::Float(-6.0),
        pending: None,
        end: None,
        end_sent: None,
        issued_sequence: 0,
        delivered_sequence: 0,
        in_flight: Some((1, Submission::Begin)),
        batch: Vec::with_capacity(RETAINED_BATCH_CAPACITY),
        trace: Trace::new(editor.project(), input),
        terminal: None,
        retired: None,
        retired_batch: None,
        retired_read: 0,
    }
}

#[cfg(all(test, not(feature = "ui-test-support")))]
#[path = "native_automation_recording/unit_tests.rs"]
mod unit_tests;

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use gpui::{AnyWindowHandle, AppContext, Empty};
    use hex_session::service::{DeviceAutomationTakeCompletion, Service};

    fn service_and_event() -> (Service, Event) {
        let service = Service::new(48_000, 32, 8_000_000).unwrap();
        let deadline = crate::test_wait::hang_deadline();
        loop {
            if let Ok(event) = service.try_event() {
                return (service, event);
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    }

    #[gpui::test]
    fn delivered_native_automation_paints_through_exact_commit(cx: &mut gpui::TestAppContext) {
        use super::super::device_automation::host_tests::{Slot, header_assign, window_with_gain};
        let (mut visual, editor, owner, track, device) =
            window_with_gain(cx, "hex.utility", Slot::Track, false, None);
        let kind = DeviceAutomationTarget::HostOutputGain;
        header_assign(&mut visual, &editor, owner, kind);
        let selector: &'static str = Box::leak(
            format!("automation-plot-{}-host-output-false", device.value()).into_boxed_str(),
        );
        let recording = gpui::Background::from(gpui::rgb(crate::theme::color_in(
            &visual,
            crate::theme::PaletteRole::Recording,
        )));
        let plate: &'static str =
            Box::leak(format!("track-name-plate-{}", track.value()).into_boxed_str());
        let red_header = |visual: &mut gpui::VisualTestContext| {
            assert!(visual.debug_bounds(plate).is_some());
            visual
                .rendered_filled_quads(plate)
                .iter()
                .any(|(_, background)| *background == recording)
        };
        assert!(!red_header(&mut visual));
        let red = gpui::solid_background(gpui::rgb(
            crate::theme::element_colors(&visual, hex_project::ElementColor::Red).accent,
        ));
        let mark = "device-automation-indicator";
        assert!(visual.debug_bounds(mark).is_none());
        let overlay: &'static str =
            Box::leak(format!("automation-write-{}", track.value()).into_boxed_str());
        let shows_trace = |visual: &mut gpui::VisualTestContext| {
            assert!(visual.debug_bounds(selector).is_some());
            visual
                .rendered_filled_quads(selector)
                .iter()
                .any(|(_, background)| *background == gpui::Background::from(gpui::rgb(0xffffff)))
        };
        editor.update(&mut visual, |view, cx| {
            let state = view.state.as_ref().unwrap();
            let input =
                hex_engine::native_parameter_input_target(&state.project, device, kind).unwrap();
            let mut capture = touch();
            capture.audio.input = input;
            capture.scope.target = input.into();
            capture.scope.stamp.project_generation = view.project_generation;
            capture.scope.stamp.editor_revision = state.revision;
            capture.trace = Trace::new(&state.project, input);
            capture.phase = Phase::Delivering;
            capture.in_flight = Some((2, Submission::Append));
            for (sequence, frame, db) in [(1, 4_800, -12.0), (2, 9_600, -4.0)] {
                capture.receipt(Receipt::Applied {
                    target: capture.audio,
                    sequence,
                    application: NativeParameterApplication {
                        identity: input.identity(),
                        operation: NativeTransientOperation::Set(
                            NativeTransientValue::HostOutputGain(HostGain::from_db(db).unwrap()),
                        ),
                        arrangement_frame: frame,
                        performance_frame: frame,
                        loop_pass: 0,
                        remaining_latency_frames: 0,
                    },
                });
            }
            view.recording.native_automation.touch = Some(capture);
            view.viewport = Some(super::super::viewport::Viewport::fit(48_000));
            cx.notify();
        });
        visual.run_until_parked();
        assert!(
            shows_trace(&mut visual),
            "confirmed values should be visible"
        );
        assert!(!red_header(&mut visual));
        assert!(visual.debug_bounds(overlay).is_some());
        assert_eq!(visual.rendered_background(mark), Some(red));
        editor.update(&mut visual, |view, cx| {
            let mut completion = super::super::arrangement_main_track_ui_test::completed_event(
                view.state.as_ref().unwrap(),
            );
            completion.device_automation_take_complete = Some(DeviceAutomationTakeCompletion {
                request_id: 2,
                progress: Progress::Appended,
            });
            view.native_automation_take_completion(&completion);
            let recorder = &mut view.recording.native_automation;
            let capture = recorder.touch.as_mut().unwrap();
            assert!(capture.batch.is_empty());
            capture.phase = Phase::Sealing;
            capture.in_flight = Some((3, Submission::Poll));
            completion.device_automation_take_complete = Some(DeviceAutomationTakeCompletion {
                request_id: 99,
                progress: Progress::Committed,
            });
            view.native_automation_take_completion(&completion);
            cx.notify();
        });
        visual.run_until_parked();
        assert!(
            shows_trace(&mut visual),
            "append or unrelated completion retired the trace"
        );
        assert!(!red_header(&mut visual));
        assert!(visual.debug_bounds(overlay).is_none());
        assert_eq!(visual.rendered_background(mark), Some(red));
        editor.update(&mut visual, |view, cx| {
            let state = view.state.as_ref().unwrap();
            let tempo = state.project.tempo_map();
            let start = tempo.frame_to_beat(4_800).unwrap();
            let end = tempo.frame_to_beat(12_000).unwrap();
            view.service
                .submit(Request::Edit(Command::from(
                    hex_project::AutomationCommand::SpliceDeviceAutomationTouch {
                        vst3_class: None,
                        device,
                        target: kind,
                        spans: vec![hex_project::DeviceAutomationTouchSpan {
                            start,
                            end,
                            steps: vec![hex_project::DeviceAutomationTouchStep {
                                beat: start,
                                value: hex_project::AutomationValue::new(0.5).unwrap(),
                            }],
                        }],
                    },
                )))
                .unwrap();
            let deadline = crate::test_wait::hang_deadline();
            let mut completion = loop {
                if let Ok(event) = view.service.try_event() {
                    break event;
                }
                assert!(std::time::Instant::now() < deadline);
                std::thread::yield_now();
            };
            assert!(completion.error.is_none());
            completion.device_automation_take_complete = Some(DeviceAutomationTakeCompletion {
                request_id: 3,
                progress: Progress::Committed,
            });
            view.receive(completion);
            assert!(
                view.state
                    .as_ref()
                    .unwrap()
                    .project
                    .device(device)
                    .unwrap()
                    .automation_target(kind)
                    .is_some()
            );
            cx.notify();
        });
        visual.run_until_parked();
        assert!(
            !shows_trace(&mut visual),
            "the red trace outlived canonical install"
        );
        assert_eq!(visual.rendered_background(mark), Some(red));
    }

    #[gpui::test]
    fn retained_plugin_editor_take_displays_the_exact_recovery_path(cx: &mut gpui::TestAppContext) {
        let (service, mut event) = service_and_event();
        let path = std::path::PathBuf::from("/Sessions/Kit A/Lead.Take");
        let device = touch().audio.input.device();
        let window = cx.add_window(|_, _| Empty);
        cx.update_window(*window, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(window, cx, service, Err("offline fixture".into()))
            });
            editor.update(cx, |view, _| {
                for progress in [
                    Progress::Retained(path.clone()),
                    Progress::CommittedWithRetainedCustody(path.clone()),
                ] {
                    view.error = None;
                    view.recording.native_automation.set_test_busy(device, true);
                    event.device_automation_take_complete = Some(DeviceAutomationTakeCompletion {
                        request_id: 1,
                        progress,
                    });
                    view.native_automation_take_completion(&event);
                    assert_eq!(
                        view.error.as_ref().unwrap().display_text().as_ref(),
                        "automation take retained at /Sessions/Kit A/Lead.Take"
                    );
                }
            });
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui::test]
    fn refused_and_lost_submissions_keep_delivered_receipts_until_recovery(
        cx: &mut gpui::TestAppContext,
    ) {
        let (service, mut event) = service_and_event();
        event.device_automation_take_complete = Some(DeviceAutomationTakeCompletion {
            request_id: 2,
            progress: Progress::Refused,
        });
        let visual = cx.add_window(|_, _| Empty);
        let handle: AnyWindowHandle = *visual;
        cx.update_window(handle, |_, window, cx| {
            let editor = window.replace_root(cx, |window, cx| {
                EditorView::new(window, cx, service, Err("offline fixture".into()))
            });
            for worker_closed in [false, true] {
                editor.update(cx, |view, cx| {
                    let mut capture = touch();
                    let application = NativeParameterApplication {
                        identity: capture.audio.input.identity(),
                        operation: NativeTransientOperation::Set(
                            NativeTransientValue::HostOutputGain(HostGain::ZERO),
                        ),
                        arrangement_frame: 19,
                        performance_frame: 23,
                        loop_pass: 0,
                        remaining_latency_frames: 4,
                    };
                    capture.phase = Phase::Delivering;
                    capture.in_flight = Some((2, Submission::Append));
                    capture.receipt(Receipt::Applied {
                        target: capture.audio,
                        sequence: 1,
                        application,
                    });
                    view.recording.native_automation.touch = Some(capture);
                    if worker_closed {
                        let capture = view.recording.native_automation.touch.as_ref().unwrap();
                        let request = Request::DeviceAutomationTake {
                            request_id: 2,
                            scope: capture.scope,
                            action: Action::Append(Arc::from(capture.batch.as_slice())),
                        };
                        view.native_automation_request_not_submitted(&request, false);
                        let capture = view.recording.native_automation.touch.as_mut().unwrap();
                        let Some((Submission::Append, Action::Append(retry))) =
                            capture.next_submission()
                        else {
                            panic!("temporary pressure must retry the original batch");
                        };
                        assert_eq!(retry.as_ref(), &[(1, application)]);
                        capture.in_flight = Some((2, Submission::Append));
                        view.native_automation_request_not_submitted(&request, true);
                    } else {
                        view.native_automation_take_completion(&event);
                    }
                    let capture = view.recording.native_automation.touch.as_mut().unwrap();
                    assert_eq!(capture.batch, [(1, application)]);
                    assert!(capture.end == Some(End::Cancel));
                    let late = NativeParameterApplication {
                        arrangement_frame: 27,
                        performance_frame: 31,
                        ..application
                    };
                    capture.receipt(Receipt::Applied {
                        target: capture.audio,
                        sequence: 2,
                        application: late,
                    });
                    assert_eq!(capture.batch, [(1, application), (2, late)]);
                    capture.receipt(Receipt::Aborted {
                        target: capture.audio,
                        reason: AbortReason::Cancelled,
                    });
                    view.tick_native_automation_recording();
                    assert!(view.recording.native_automation.busy());
                    let capture = view.recording.native_automation.touch.as_ref().unwrap();
                    assert_eq!(capture.batch.len(), 2);
                    assert!(capture.terminal.is_some());
                    assert!(capture.next_submission().is_none());
                    let (gesture, latest) = (capture.gesture, capture.latest);
                    assert!(view.begin_native_automation_touch(gesture, latest).is_err());
                    view.request_window_close(window, cx);
                    assert!(view.error.as_ref().unwrap().contains("recover"));
                });
            }
            editor.update(cx, |view, _| {
                let mut capture = touch();
                let terminal = Action::Abort(
                    hex_session::service::automation_draft::DraftAbortReason::Cancelled,
                );
                capture.phase = Phase::Delivering;
                capture.in_flight = Some((2, Submission::Terminal));
                capture.terminal = Some(terminal);
                view.recording.native_automation.touch = Some(capture);
                view.native_automation_take_completion(&event);
                assert!(view.recording.native_automation.busy());
                let capture = view.recording.native_automation.touch.as_ref().unwrap();
                assert!(matches!(capture.terminal, Some(Action::Abort(_))));
                assert!(capture.next_submission().is_none());
            });
            editor.update(cx, |view, _| {
                let mut capture = touch();
                let scope = capture.scope;
                capture.phase = Phase::Sealing;
                capture.in_flight = Some((3, Submission::Poll));
                view.recording.native_automation.touch = Some(capture);
                event.device_automation_take_complete = Some(DeviceAutomationTakeCompletion {
                    request_id: 4,
                    progress: Progress::NativeWriterRetained {
                        path: "/fixture/original.hex-automation-draft".into(),
                        reason: "writer refused".into(),
                    },
                });
                view.native_automation_take_completion(&event);
                let capture = view.recording.native_automation.touch.as_ref().unwrap();
                assert!(capture.phase == Phase::Sealing && capture.in_flight.is_some());
                event
                    .device_automation_take_complete
                    .as_mut()
                    .unwrap()
                    .request_id = 3;
                view.native_automation_take_completion(&event);
                let capture = view.recording.native_automation.touch.as_ref().unwrap();
                assert_eq!(capture.scope, scope);
                assert!(capture.phase == Phase::Retained);
                assert!(capture.in_flight.is_none());
                assert!(view.recording.native_automation.busy());
                assert!(view.error.as_ref().unwrap().contains("writer refused"));
            });
            window.remove_window();
        })
        .unwrap();
    }

    #[gpui::test]
    fn concurrent_audio_recording_uses_deferred_poll_and_frees_touch_for_next_gesture(
        cx: &mut gpui::TestAppContext,
    ) {
        let mut editor_model = Editor::new(Project::new(48_000).unwrap(), 4).unwrap();
        let Created::Track(audio_track) = editor_model
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "audio".into(),
            }))
            .unwrap()
        else {
            panic!("audio track");
        };
        let (_, editor) = crate::editor::rendered_test_fixture::editor_window(
            cx,
            editor_model.project().clone(),
            Arc::default(),
        );
        let service = Service::new(48_000, 8, 8_000_000).unwrap();
        let deadline = crate::test_wait::hang_deadline();
        let mut event = loop {
            if let Ok(event) = service.try_event() {
                break event;
            }
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        };
        editor.update(cx, |view, _| {
            view.recording
                .audio
                .set_test_blocks_edits(audio_track, true);
            assert!(view.recording.audio.capture_active_on_audio());

            let mut capture = touch();
            capture.scope.stamp.project_generation = view.project_generation;
            capture.phase = Phase::Sealing;
            capture.in_flight = None;
            let scope = capture.scope;
            view.recording.native_automation.touch = Some(capture);

            // While audio capture is active, Sealing must submit PollDeferred (not immediate Poll).
            assert!(view.tick_native_automation_recording());
            let (poll_req_id, kind) = view
                .recording
                .native_automation
                .touch
                .as_ref()
                .unwrap()
                .in_flight
                .unwrap();
            assert_eq!(kind, Submission::Poll);
            let queued = view.pending_requests.back();
            assert!(
                queued.is_none()
                    || matches!(
                        queued,
                        Some(Request::DeviceAutomationTake {
                            action: Action::PollDeferred,
                            ..
                        })
                    ),
                "concurrent audio recording must defer automation commit via PollDeferred"
            );

            // Receiving Progress::Deferred frees `touch` so a 2nd automation touch can start
            // immediately without "finish the current automation touch first".
            event.device_automation_take_complete = Some(DeviceAutomationTakeCompletion {
                request_id: poll_req_id,
                progress: Progress::Deferred,
            });
            view.native_automation_take_completion(&event);
            assert!(
                !view.recording.native_automation.busy(),
                "deferred touch must clear active touch slot"
            );
            assert!(view.recording.native_automation.has_deferred());
            assert_eq!(
                view.recording
                    .native_automation
                    .deferred_takes
                    .front()
                    .map(|take| take.scope),
                Some(scope)
            );

            // Once audio capture ends and pending requests clear, CommitDeferred is submitted
            // even while MIDI recording is in Mode::Ready waiting for deferred automation
            // commits to flush first (must not deadlock on edit_pending()).
            view.recording
                .audio
                .set_test_blocks_edits(audio_track, false);
            view.midi_editor.recorder.set_test_ready_deferred();
            assert!(view.midi_editor.recorder.blocks_edits());
            assert!(!view.midi_editor.recorder.capture_active_on_audio());
            view.worker_requests_pending = 0;
            view.pending_requests.clear();
            assert!(view.tick_native_automation_recording());
            assert!(
                view.recording
                    .native_automation
                    .deferred_in_flight
                    .is_some(),
                "CommitDeferred must submit while MIDI take waits in Mode::Ready"
            );
            assert!(
                view.error.is_none(),
                "CommitDeferred must not be rejected by MIDI take fence: {:?}",
                view.error
            );
        });
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod latch_tests;

#[cfg(all(test, feature = "ui-test-support"))]
mod loop_switch_tests;
