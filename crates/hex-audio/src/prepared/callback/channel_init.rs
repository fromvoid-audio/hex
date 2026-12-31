//! `Callback` struct definition, storage quotes, channel constructors, and output transport setup.
#[cfg(test)]
use super::CallbackTestHooks;
use super::{
    CaptureAndPreview, CaptureAndPreviewInit, NativePluginBank, PublicationCustody,
    TransportAndDiagnostics,
};
use crate::prepared::*;

/// Real-time audio callback owner decomposed into cohesive sub-owners for
/// publication custody, native plugin bank, capture/preview engines, and
/// transport/diagnostics.
pub struct Callback {
    pub(super) taps: Consumer<TapMessage>,
    pub(super) return_tap: Producer<LiveWindow>,
    pub(in crate::prepared) custody: PublicationCustody,
    pub(in crate::prepared) plugins: NativePluginBank,
    pub(in crate::prepared) capture: CaptureAndPreview,
    pub(in crate::prepared) transport: TransportAndDiagnostics,
    pub(in crate::prepared) scene_metronome: scene_metronome::Callback,
    pub(super) recording_start: super::recording_start::Start,
    pub(super) monitor_ceiling: super::monitor_ceiling::MonitorCeiling,
    pub(in crate::prepared) audition_stop: transport_fade::AuditionStop,
    #[cfg(test)]
    pub(in crate::prepared) test_hooks: CallbackTestHooks,
}

pub(crate) fn native_endpoint_bank_storage_quote() -> Option<usize> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        crate::candidate_custody::NativeEndpointBank::data_quote()?.checked_mul(2)
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        Some(0)
    }
}

/// Allocate channels/telemetry on the control side. Initial graph must be
/// published before playback; an empty provider emits silence.
pub fn channel(rate: u32) -> Result<(Control, Callback), Invalid> {
    channel_with_spectrum(rate, None)
}

/// Construct the prepared callback with an optional prebuilt bounded spectrum
/// producer. The worker and queue are created off the audio thread.
pub fn channel_with_spectrum(
    rate: u32,
    capture: Option<SpectrumCapture>,
) -> Result<(Control, Callback), Invalid> {
    channel_with_interface_and_buffer(rate, capture, None, None)
}

/// Construct the prepared callback with a preallocated lock-free DSP wave worker pool.
pub fn channel_with_worker_pool(
    rate: u32,
    worker_count: usize,
) -> Result<(Control, Callback), Invalid> {
    let (control, mut callback) = channel(rate)?;
    let pool = crate::worker_pool::AudioWorkerPool::new(worker_count, rate)?;
    callback.attach_worker_pool_on_control(pool);
    Ok((control, callback))
}

#[cfg(test)]
pub(crate) fn channel_with_interface(
    rate: u32,
    capture: Option<SpectrumCapture>,
    interface_sample_rate: Option<u32>,
) -> Result<(Control, Callback), Invalid> {
    channel_with_interface_and_buffer(rate, capture, interface_sample_rate, None)
}

pub(crate) fn channel_with_interface_and_buffer(
    rate: u32,
    capture: Option<SpectrumCapture>,
    interface_sample_rate: Option<u32>,
    buffer_size_frames: Option<u32>,
) -> Result<(Control, Callback), Invalid> {
    if !hex_lattice_contract::is_supported_device_sample_rate(rate) {
        return Err(Invalid("unsupported playback sample rate"));
    }
    let (input_monitor, callback_input_monitor) = input_monitor::channel(rate);
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let (paused_notes, callback_paused_notes) = input_monitor::channel(rate);
    let (mut sample_preview, callback_preview) = crate::sample_preview::channel(rate);
    let (scene_metronome, callback_scene) = scene_metronome::channel(rate);
    let (mut reference_player, callback_reference_player) = crate::reference_player::channel(rate);
    let (sample_recording, callback_recording) = crate::sample_recording::channel(rate);
    let (rolling_recorder, callback_rolling_recorder) = crate::rolling_recorder::channel(rate);
    let (publications, incoming) = RingBuffer::new(1);
    let (returning, retired) = RingBuffer::new(RETIRED);
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let (native_endpoint_loans, incoming_native_endpoints) =
        RingBuffer::new(NATIVE_ENDPOINT_QUEUE_CAPACITY);
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let (returning_native_endpoints, native_endpoint_returns) =
        RingBuffer::new(NATIVE_ENDPOINT_QUEUE_CAPACITY);
    let (send, live_taps) = RingBuffer::new(1);
    let (return_tap, retired_taps) = RingBuffer::new(1);
    let taps = TapSender {
        send,
        retired: retired_taps,
    };
    let (commands, events) = RingBuffer::new(COMMANDS);
    let (trace_writer, trace_reader) = audio_diagnostics::channel();
    let mut status = Status::try_new()?;
    status.interface_sample_rate = interface_sample_rate;
    status.buffer_size_frames = buffer_size_frames;
    let status = Arc::new(status);
    let (spectrum_target, callback_target) = spectrum_target::channel();
    let (processor_audition, callback_audition) = processor_audition::channel();
    let (mut gain_recording, callback_gain_recording) = crate::gain_recording::channel();
    let (mut native_parameter_input, callback_native_parameter_input) =
        crate::native_parameter_input::channel();
    let (mut live_parameter_preview, callback_live_parameter_preview) =
        crate::live_parameter_preview::channel();
    let (foreign_parameter_delivery, callback_foreign_parameter_delivery) =
        crate::foreign_parameter_delivery::channel();
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let (foreign_editor_delivery, callback_foreign_editor_delivery) =
        crate::foreign_parameter_delivery::editor::channel();
    let (mut midi_recording, callback_midi_recording) = crate::midi_recording::channel();
    let (route_transitions, callback_route_transitions) = route_transitions::channel();
    sample_preview.bind_status(status.clone());
    reference_player.bind_status(status.clone());
    gain_recording.bind_status(status.clone());
    native_parameter_input.bind_status(status.clone());
    live_parameter_preview.bind_status(status.clone());
    midi_recording.bind_status(status.clone());
    let candidate_root = crate::candidate_custody::CandidateRoot::new(RETIRED).map_err(Invalid)?;
    let command_storage_bytes = commands
        .buffer()
        .capacity()
        .checked_mul(std::mem::size_of::<QueuedCommand>())
        .and_then(|n| n.checked_add(std::mem::size_of_val(commands.buffer())))
        .and_then(|n| {
            n.checked_add(crate::native_callback_owner::ChannelStorage::ring_bytes::<
                TapMessage,
            >(1)?)?
                .checked_add(crate::native_callback_owner::ChannelStorage::ring_bytes::<
                    LiveWindow,
                >(1)?)
        })
        .and_then(|n| n.checked_add(trace_writer.storage_bytes()?))
        .ok_or(Invalid("command queue storage overflow"))?;
    Ok((
        Control {
            diagnostics: trace_reader,
            action_admission: None,
            sample_preview,
            scene_metronome,
            reference_player,
            sample_recording,
            rolling_recorder,
            input_monitor,
            taps,
            commands,
            spectrum_target,
            processor_audition,
            gain_recording,
            native_parameter_input,
            midi_recording,
            route_transitions,
            command_ticket: 0,
            publication: PublicationControl {
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                paused_notes,
                live_parameter_preview,
                foreign_parameter_delivery: Some(foreign_parameter_delivery),
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                foreign_editor_delivery: Some(foreign_editor_delivery),
                plugin_callback_quantum: None,
                output_transport_reaper: None,
                candidate_root: candidate_root.clone(),
                native_custody: false,
                held_control_return: None,
                publications,
                retired: Some(retired),
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                native_endpoint_loans,
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                native_endpoint_returns: Some(native_endpoint_returns),
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                held_native_return: None,
                status: status.clone(),
                rate,
                revision: 0,
                command_storage_bytes,
                legacy_pcm_frames: 0,
                device_resources: None,
                resident_forwarding: None,
                #[cfg(all(test, feature = "allocation-probe"))]
                endpoint_probe: None,
                latest_fresh_runtime_cancellation: None,
            },
        },
        Callback {
            taps: live_taps,
            return_tap,
            scene_metronome: callback_scene,
            recording_start: Default::default(),
            monitor_ceiling: super::monitor_ceiling::MonitorCeiling::new(rate),
            audition_stop: transport_fade::AuditionStop::default(),
            custody: PublicationCustody::new(incoming, returning, candidate_root),
            plugins: NativePluginBank::new(
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                incoming_native_endpoints,
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                returning_native_endpoints,
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                callback_paused_notes,
                callback_native_parameter_input,
                callback_live_parameter_preview,
                callback_foreign_parameter_delivery,
                #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                callback_foreign_editor_delivery,
            )?,
            capture: CaptureAndPreview::new(CaptureAndPreviewInit {
                sample_preview: callback_preview,
                reference_player: callback_reference_player,
                sample_recording: callback_recording,
                rolling_recorder: callback_rolling_recorder,
                input_monitor: callback_input_monitor,
                gain_recording: callback_gain_recording,
                midi_recording: callback_midi_recording,
                spectrum_target: callback_target,
                spectrum_capture: capture,
                processor_audition: callback_audition,
            })?,
            transport: TransportAndDiagnostics::new(
                trace_writer,
                events,
                status,
                rate,
                callback_route_transitions,
            ),
            #[cfg(test)]
            test_hooks: CallbackTestHooks::default(),
        },
    ))
}

impl Callback {
    /// Attach a control-created lock-free DSP wave worker pool before callback exposure.
    pub fn attach_worker_pool_on_control(&mut self, pool: crate::worker_pool::AudioWorkerPool) {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        self.plugins
            .native_sources_mut()
            .attach_callback_wave(pool.callback_wave.clone());
        self.transport.set_wave_pool(Some(pool));
    }

    pub(crate) fn begin_worker_timing(
        &mut self,
        clock: Option<crate::callback_clock::CallbackClock>,
    ) {
        if let Some(pool) = self.transport.wave_pool_mut() {
            pool.begin_callback_timing(clock);
        }
    }

    pub(crate) fn worker_timing(&self) -> Option<crate::audio_diagnostics::WorkerTiming> {
        self.transport.wave_pool()?.callback_timing()
    }

    #[cfg(all(
        test,
        feature = "allocation-probe",
        target_os = "macos",
        target_arch = "aarch64"
    ))]
    pub(crate) fn native_sources_for_test(
        &mut self,
    ) -> &mut crate::candidate_custody::NativeEndpointBank {
        self.plugins.native_sources_mut()
    }

    #[cfg(test)]
    pub(crate) fn wave_pool_waves_executed(&self) -> usize {
        self.transport
            .wave_pool()
            .map_or(0, crate::worker_pool::AudioWorkerPool::waves_executed)
    }

    #[cfg(test)]
    pub(crate) fn wait_for_wave_acknowledgements(&mut self) {
        if let Some(pool) = self.transport.wave_pool_mut() {
            pool.wait_for_acknowledgements();
        }
    }

    pub(in crate::prepared) fn reject_paused_monitors(
        &mut self,
        reason: input_monitor::MonitorStatus,
    ) {
        self.capture.input_monitor_mut().reject_paused(reason);
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        self.plugins.paused_notes_mut().reject_paused(reason);
    }
    /// Construct an original whole-output transport profile before callback
    /// exposure. This does not admit a device, graph node or native worker.
    /// Native resource admission remains unavailable until device insertion
    /// and delayed delivery clocks exist. Spectrum/gain capture and native
    /// parameter input are unsupported in this original whole-output profile;
    /// ordinary output is unchanged.
    pub(crate) fn prepare_output_transport_on_control(
        &mut self,
        instance: u64,
        graph_revision: u64,
        epoch: u64,
        quantum: u16,
    ) -> Result<
        (
            hex_plugin_host::transport::Control,
            hex_plugin_host::transport::Worker,
        ),
        Invalid,
    > {
        if self.plugins.output_transport().is_some()
            || !self.plugins.transport_setup_open()
            || self.custody.active().is_some()
            || self.capture.spectrum_capture().is_some()
            || self.transport.status().client_exposed.load(Acquire)
            || self.transport.status().closing.load(Acquire)
            || epoch != self.transport.status().transport_epoch.load(Acquire)
        {
            return Err(Invalid(
                "output transport requires an unexposed empty callback",
            ));
        }
        let binding = hex_lattice_contract::ForeignProcessorBinding {
            root: self.custody.candidate_root().root_id(),
            instance,
            graph: graph_revision,
            epoch,
        };
        let (control, callback, worker) = hex_plugin_host::transport::channel(binding, quantum)
            .map_err(|_| Invalid("invalid output transport configuration"))?;
        self.monitor_ceiling
            .prepare_delay(callback.latency_frames());
        self.plugins.set_output_transport(Some(Box::new(callback)));
        Ok((control, worker))
    }

    pub(crate) fn output_transport_quantum(&self) -> Option<usize> {
        self.plugins
            .output_transport()
            .map(|transport| transport.quantum_frames())
    }

    pub(crate) fn revoke_output_transport(&mut self) {
        self.revoke_native_effects();
        self.revoke_forwarded_output_transport();
    }

    pub(crate) fn revoke_output_transport_for_stop(&mut self) {
        self.revoke_native_effects_for_stop();
        self.revoke_forwarded_output_transport();
    }

    pub(in crate::prepared) fn revoke_forwarded_output_transport(&mut self) {
        self.plugins.revoke_forwarded_output_transport();
    }

    pub(crate) fn stage_output_transport(&mut self, frames: &mut [hex_engine::Frame]) -> bool {
        if self.transport.status().closing.load(Acquire) {
            self.revoke_output_transport();
        }
        if self.plugins.output_transport_cancelled() {
            frames.fill([0.0; 2]);
            if self.transport.status().playing.load(Relaxed) {
                if let Some(transport) = self.plugins.output_transport_mut() {
                    transport.reject(hex_plugin_host::transport::Fault::Revoked);
                }
                return false;
            }
            return true;
        }
        let has_native_param_input = self.plugins.native_parameter_input().has_input();
        let Some(transport) = self.plugins.output_transport_mut() else {
            return true;
        };
        if transport.binding().graph != self.transport.status().applied_revision.load(Acquire)
            || transport.binding().epoch != self.transport.status().transport_epoch.load(Acquire)
        {
            transport.reject(hex_plugin_host::transport::Fault::Identity);
            return false;
        }
        if self.capture.gain_recording().has_take()
            || has_native_param_input
            || frames.len() > hex_plugin_host::transport::MAX_FRAMES
        {
            transport.reject(hex_plugin_host::transport::Fault::Protocol);
            return false;
        }
        let mut input = [[0.0; 2]; hex_plugin_host::transport::MAX_FRAMES];
        input[..frames.len()].copy_from_slice(frames);
        // This finite stereo-output profile has no MIDI destination. Refuse
        // output events rather than silently claiming they reached a device.
        let staged = transport
            .stage(&input[..frames.len()], &[], frames)
            .is_ok_and(|events| events.as_slice().is_empty());
        if staged {
            // The output processor replaces the mix prepared by render().
            self.monitor_ceiling.process(frames);
        }
        staged
    }

    pub(crate) fn finish_output_transport(&mut self, accepted: bool) -> OutputTransportDelivery {
        use OutputTransportDelivery::{Accepted, Cancelled, Refused};
        let Some(transport) = self.plugins.output_transport() else {
            return Accepted;
        };
        if transport
            .fault()
            .is_some_and(|fault| fault != hex_plugin_host::transport::Fault::Revoked)
        {
            return Refused;
        }
        // Control may cancel after staging/conversion. Recheck its real owner
        // signals at the last boundary before any request can reach the worker.
        if self.transport.status().closing.load(Acquire) {
            self.revoke_output_transport();
            return Cancelled;
        }
        if self.transport.status().pending_stop_marker.load(Acquire) != 0 {
            self.revoke_output_transport_for_stop();
            return Cancelled;
        }
        if self.plugins.output_transport_cancelled() {
            return if self.transport.status().playing.load(Relaxed) {
                Refused
            } else {
                Cancelled
            };
        }
        match self.plugins.output_transport_mut() {
            Some(transport) => {
                if transport.finish(accepted).is_ok() {
                    Accepted
                } else {
                    Refused
                }
            }
            _ => Refused,
        }
    }
    pub(crate) fn output_transport_error(&self) -> Option<Invalid> {
        self.plugins
            .output_transport()
            .and_then(|transport| transport.fault())
            .map(|fault| Invalid(fault.message()))
            .or_else(|| {
                self.native_effects_revoked()
                    .then_some(Invalid("native effect callback refused"))
            })
    }

    pub(crate) fn native_spectrum_receipt(
        &self,
    ) -> Option<Option<crate::spectrum_worker::NativeSpectrumReceipt>> {
        self.capture
            .spectrum_capture()
            .map_or(Some(None), |capture| capture.native_receipt().map(Some))
    }
    pub(crate) fn constructor_channel_storage(
        &self,
    ) -> Option<crate::native_callback_owner::ChannelStorage> {
        // Worker endpoints retire through the existing guards/control owner.
        // Ring custody still does not grant native graph/device admission or
        // supply the delayed delivery clocks required for real device insertion.
        if self.plugins.output_transport().is_some() {
            return None;
        }
        let outcome_storage = if self.transport.action_writer().is_some() {
            crate::native_callback_owner::ChannelStorage {
                data_bytes: action_outcomes::storage_bytes(),
                shared_groups: 1,
                shared_handles: 3,
            }
        } else {
            crate::native_callback_owner::ChannelStorage::default()
        };
        let storage = self
            .capture
            .sample_preview()
            .constructor_channel_storage()?
            .plus(
                self.capture
                    .reference_player()
                    .constructor_channel_storage()?,
            )?
            .plus(crate::sample_recording::Control::callback_storage(
                self.capture.sample_recording(),
            )?)?
            .plus(crate::rolling_recorder::Control::callback_storage(
                self.capture.rolling_recorder(),
            )?)?
            .plus(self.scene_metronome.constructor_channel_storage()?)?
            .plus(self.capture.input_monitor().constructor_channel_storage()?)?
            .plus(
                self.capture
                    .gain_recording()
                    .constructor_channel_storage()?,
            )?
            .plus(
                self.plugins
                    .native_parameter_input()
                    .constructor_channel_storage()?,
            )?
            .plus(
                self.plugins
                    .foreign_parameter_delivery()
                    .constructor_channel_storage()?,
            )?
            .plus(
                self.capture
                    .midi_recording()
                    .constructor_channel_storage()?,
            )?
            .plus(
                self.transport
                    .route_transitions()
                    .constructor_channel_storage()?,
            )?
            .plus(
                self.capture
                    .spectrum_target()
                    .constructor_channel_storage()?,
            )?
            .plus(
                self.capture
                    .processor_audition()
                    .constructor_channel_storage()?,
            )?
            .plus(outcome_storage)?
            .plus(crate::native_callback_owner::ChannelStorage {
                data_bytes: self.capture.spectrum_stages().heap_data_bytes()?,
                shared_groups: 0,
                shared_handles: 0,
            })?;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let storage = storage
            .plus(
                self.plugins
                    .foreign_editor_delivery()
                    .constructor_channel_storage()?,
            )?
            .plus(self.plugins.paused_notes().constructor_channel_storage()?)?;
        Some(storage)
    }
}
