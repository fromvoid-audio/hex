//! Encapsulated sub-owners for [`super::Callback`]:
//! - [`PublicationCustody`]: active/deferred publication slots, retirement rings, stream pins & fades.
//! - [`NativePluginBank`]: native endpoint banks, output transport, and parameter/editor delivery.
//! - [`CaptureAndPreview`]: sample preview/recording, rolling recorder, monitor, gain/MIDI/spectrum capture, audition.
//! - [`TransportAndDiagnostics`]: commands, status, clock, fault latches, diagnostics, wave pool.
//! - [`CallbackTestHooks`]: test-only barriers and instrumentation hooks (`#[cfg(test)]`).
use crate::prepared::*;

pub(in crate::prepared) struct PublicationCustody {
    pub(in crate::prepared) active: Option<ActivePublication>,
    pub(in crate::prepared) deferred: Option<DeferredPublication>,
    pub(in crate::prepared) publications: Consumer<QueuedPublication>,
    pub(in crate::prepared) retired: Producer<ReturnedPublication>,
    // Defensive retention if a push unexpectedly fails; never drop graph ownership.
    pub(in crate::prepared) held_retirement: Option<ReturnedPublication>,
    pub(in crate::prepared) candidate_root: crate::candidate_custody::CandidateRoot,
    pub(in crate::prepared) domain_pages: [Option<crate::candidate_custody::DomainEnvelope>; 2],
    pub(in crate::prepared) terminal_disposal_pending: bool,
    pub(in crate::prepared) published_route_key:
        Option<(u64, u64, Option<hex_engine::SessionClockAnchor>)>,
    pub(in crate::prepared) stream_pending_play: Option<u64>,
    // Credits remain reserved until publication, so no more than the ledger
    // capacity can accumulate before this callback publishes and flushes them.
    pub(in crate::prepared) stream_outcomes:
        [Option<(u64, action_outcomes::Outcome)>; ACTION_OUTCOME_CAPACITY],
    pub(in crate::prepared) stream_outcome_count: usize,
    pub(in crate::prepared) transport_fade: Option<transport_fade::PendingFade>,
    pub(in crate::prepared) yield_stream_successor_once: bool,
    pub(in crate::prepared) current_quantum_pins: Option<crate::candidate_custody::QuantumPins>,
    pub(in crate::prepared) device_insert_fade_pins: Option<crate::candidate_custody::QuantumPins>,
    pub(in crate::prepared) cold_device_fade: Option<device_insert_consent::ColdDeviceFade>,
    pub(in crate::prepared) stream_prefix: u64,
}

pub(in crate::prepared) struct NativePluginBank {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(in crate::prepared) native_sources: crate::candidate_custody::NativeEndpointBank,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(in crate::prepared) paused_native_sources: crate::candidate_custody::NativeEndpointBank,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(in crate::prepared) paused_monitor_host_frames: Option<usize>,
    pub(in crate::prepared) plugin_callback_quantum: Option<u16>,
    pub(in crate::prepared) output_transport: Option<Box<hex_plugin_host::transport::Callback>>,
    pub(in crate::prepared) output_transport_cancelled: bool,
    pub(in crate::prepared) transport_setup_open: bool,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(in crate::prepared) native_endpoint_loans:
        Consumer<crate::candidate_custody::NativeEndpointEnvelope>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(in crate::prepared) native_endpoint_returns:
        Producer<crate::candidate_custody::NativeEndpointEnvelope>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(in crate::prepared) held_native_return:
        Option<crate::candidate_custody::NativeEndpointEnvelope>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(in crate::prepared) paused_notes: input_monitor::Callback,
    pub(in crate::prepared) native_parameter_input: Box<crate::native_parameter_input::Callback>,
    pub(in crate::prepared) foreign_parameter_delivery: crate::foreign_parameter_delivery::Callback,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(in crate::prepared) foreign_editor_delivery:
        crate::foreign_parameter_delivery::editor::Callback,
}

pub(in crate::prepared) struct CaptureAndPreview {
    pub(in crate::prepared) sample_preview: crate::sample_preview::Callback,
    pub(in crate::prepared) sample_recording: crate::sample_recording::Callback,
    pub(in crate::prepared) rolling_recorder: crate::rolling_recorder::Callback,
    pub(in crate::prepared) input_monitor: input_monitor::Callback,
    pub(in crate::prepared) gain_recording: crate::gain_recording::Callback,
    pub(in crate::prepared) midi_recording: crate::midi_recording::Callback,
    pub(in crate::prepared) spectrum_target: spectrum_target::SpectrumTargetCallback,
    pub(in crate::prepared) spectrum_capture: Option<SpectrumCapture>,
    pub(in crate::prepared) spectrum_stages: SpectrumStages,
    pub(in crate::prepared) processor_audition: processor_audition::ProcessorAuditionTargetCallback,
    pub(in crate::prepared) processor_audition_lease:
        Option<processor_audition::ProcessorAuditionTarget>,
    pub(in crate::prepared) processor_audition_rejected_epoch: u64,
}

pub(in crate::prepared) struct TransportAndDiagnostics {
    pub(in crate::prepared) host_callback_entry: Option<Instant>,
    pub(in crate::prepared) diagnostics: audio_diagnostics::TraceWriter,
    pub(in crate::prepared) action_writer: Option<action_outcomes::Writer>,
    pub(in crate::prepared) commands: Consumer<QueuedCommand>,
    pub(in crate::prepared) status: Arc<Status>,
    pub(in crate::prepared) audible_clock: audible_clock::AudibleClock,
    pub(in crate::prepared) recovery_position_frozen: bool,
    pub(in crate::prepared) recovery_seek_pending: Option<u64>,
    pub(in crate::prepared) device_fault_stopped: bool,
    pub(in crate::prepared) device_fault_fenced_in_block: bool,
    pub(in crate::prepared) rate: u32,
    pub(in crate::prepared) route_transitions: route_transitions::RouteTransitionCallback,
    pub(in crate::prepared) wave_pool: Option<crate::worker_pool::AudioWorkerPool>,
}

#[cfg(test)]
#[derive(Default)]
pub(in crate::prepared) struct CallbackTestHooks {
    pub(in crate::prepared) route_slot_visits: usize,
    pub(in crate::prepared) test_transient_handoff_refusals: usize,
    #[cfg(feature = "allocation-probe")]
    pub(in crate::prepared) test_eligible_transfer_allowance: Option<usize>,
    pub(in crate::prepared) test_after_fresh_fence_validation:
        Option<std::sync::Arc<std::sync::Barrier>>,
    pub(in crate::prepared) test_before_fresh_runtime_apply:
        Option<std::sync::Arc<std::sync::Barrier>>,
    pub(in crate::prepared) test_after_fresh_runtime_apply_decision:
        Option<std::sync::Arc<std::sync::Barrier>>,
    pub(in crate::prepared) test_after_spectrum_target_boundary:
        Option<std::sync::Arc<std::sync::Barrier>>,
    pub(in crate::prepared) test_before_action_outcome_status:
        Option<std::sync::Arc<std::sync::Barrier>>,
}
