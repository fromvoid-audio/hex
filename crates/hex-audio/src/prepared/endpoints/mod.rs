//! One constructor-owned client bundle and one publication bundle. Their guards
//! transfer whole endpoint Boxes to lifecycle custody; closing a client never
//! destroys a ring, preview PCM, or a native stream on the caller's thread.
use super::*;
use crate::native_callback_owner::{Guard, Terminal, reserve};

pub struct Client {
    pub(in crate::prepared) endpoints: Guard<ClientEndpoints>,
    pub(in crate::prepared) retired_receipts: Option<Arc<retired_scalar_receipts::Mailbox>>,
    action_outcomes: Option<ActionOutcomeReader>,
    worker_owned_publication: bool,
    project_generation: Option<u64>,
}
pub struct WorkerControl {
    endpoint: Guard<PublicationControl>,
}
pub(crate) struct ClientEndpoints {
    diagnostics: audio_diagnostics::TraceReader,
    action_admission: Option<action_outcomes::Admission>,
    pub(in crate::prepared) output_identity: u64,
    pub(in crate::prepared) sample_preview: crate::sample_preview::Control,
    pub(in crate::prepared) scene_metronome: scene_metronome::Control,
    pub(in crate::prepared) reference_player: crate::reference_player::Control,
    sample_recording: crate::sample_recording::Control,
    rolling_recorder: crate::rolling_recorder::Control,
    input_monitor: input_monitor::Control,
    pub(in crate::prepared) resident_forwarding: Arc<resident_forwarding::ResidentForwarding>,
    spectrum_reader: Option<crate::spectrum_worker::SpectrumReader>,
    taps: TapSender,
    commands: Producer<QueuedCommand>,
    spectrum_target: spectrum_target::SpectrumTargetControl,
    processor_audition: processor_audition::ProcessorAuditionTargetControl,
    pub(in crate::prepared) gain_recording: crate::gain_recording::Control,
    pub(in crate::prepared) native_parameter_input: crate::native_parameter_input::Control,
    pub(crate) retained_receipt_target: Option<ScalarReceiptTarget>,
    midi_recording: crate::midi_recording::Control,
    route_transitions: route_transitions::RouteTransitionControl,
    pub(in crate::prepared) status: Arc<Status>,
    pub(in crate::prepared) stream_idle: crate::candidate_custody::StreamIdleHandle,
    command_ticket: u64,
    #[cfg(all(test, feature = "allocation-probe"))]
    probe: Option<crate::native_callback_owner::DropProbe>,
}
pub(crate) struct EndpointTerminals {
    pub(crate) receipts: retired_scalar_receipts::ReceiptPublisher,
    pub(crate) action_failure: Option<action_outcomes::FailureSignal>,
    pub(crate) client: Terminal<ClientEndpoints>,
    pub(crate) publication: Terminal<PublicationControl>,
}
impl Control {
    pub(crate) fn reserve_worker_endpoints(
        self,
        spectrum_reader: Option<crate::spectrum_worker::SpectrumReader>,
    ) -> (Client, WorkerControl, EndpointTerminals) {
        let Self {
            diagnostics,
            action_admission,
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
            command_ticket,
            mut publication,
        } = self;
        publication.status.split_endpoints.store(true, Release);
        let output_identity = publication.candidate_root.root_id();
        let stream_idle = publication.candidate_root.stream_idle_handle();
        let status = Arc::clone(&publication.status);
        let resident_forwarding = publication
            .resident_forwarding
            .as_ref()
            .map(Arc::clone)
            .unwrap_or_else(resident_forwarding::ResidentForwarding::new);
        publication.resident_forwarding = Some(Arc::clone(&resident_forwarding));
        let (retired_receipts, receipts) = retired_scalar_receipts::channel();
        let action_failure = action_admission
            .as_ref()
            .map(action_outcomes::Admission::failure_signal);
        let client_endpoints = ClientEndpoints {
            diagnostics,
            action_admission,
            output_identity,
            sample_preview,
            scene_metronome,
            reference_player,
            sample_recording,
            rolling_recorder,
            input_monitor,
            resident_forwarding,
            spectrum_reader,
            taps,
            commands,
            spectrum_target,
            processor_audition,
            gain_recording,
            native_parameter_input,
            midi_recording,
            route_transitions,
            status,
            stream_idle,
            command_ticket,
            retained_receipt_target: None,
            #[cfg(all(test, feature = "allocation-probe"))]
            probe: None,
        };
        client_endpoints.sync_spectrum_worker_active();
        let (endpoints, client) = reserve(client_endpoints);
        let (endpoint, publication) = reserve(publication);
        (
            Client {
                endpoints,
                retired_receipts: Some(retired_receipts),
                action_outcomes: None,
                worker_owned_publication: false,
                project_generation: None,
            },
            WorkerControl { endpoint },
            EndpointTerminals {
                receipts,
                action_failure,
                client,
                publication,
            },
        )
    }
}
impl WorkerControl {
    #[cfg(all(test, feature = "allocation-probe"))]
    pub(crate) fn test_drop_probe(&mut self, probe: impl FnMut() + Send + 'static) {
        if let Some(control) = self.endpoint.owner_mut() {
            control.endpoint_probe = Some(crate::native_callback_owner::DropProbe(Box::new(probe)));
        }
    }

    /// Worker-side access only. The UI receives Client, never this endpoint.
    pub fn control(&mut self) -> Option<&mut PublicationControl> {
        self.endpoint.owner_mut()
    }
    /// Borrow active ordinary resource obligations without projecting the output, source owners
    /// or publication endpoint into a consumer. Used synchronously on its owning worker only.
    pub fn device_resource_admission_on_control(
        &self,
    ) -> Option<hex_engine::native_device_resources::DeviceResourceAdmission<'_>> {
        self.endpoint
            .owner_ref()?
            .device_resource_admission_on_control()
    }
    pub fn unreturned_resident_graphs_on_control(&self) -> Option<usize> {
        self.endpoint
            .owner_ref()?
            .unreturned_resident_graphs_on_control()
    }
    pub fn close(&mut self) {
        if let Some(control) = self.endpoint.owner_mut() {
            control.request_shutdown();
        }
        self.endpoint.close();
    }
    pub(crate) fn owner_ref(&self) -> Option<&PublicationControl> {
        self.endpoint.owner_ref()
    }
    pub(crate) fn guard(&self) -> &Guard<PublicationControl> {
        &self.endpoint
    }
}
impl Drop for WorkerControl {
    fn drop(&mut self) {
        self.close();
    }
}
mod client;
mod client_capture;
mod enqueue;

pub(in crate::prepared) use enqueue::{constructor_endpoint_storage_quote, ordinary_enqueue};
