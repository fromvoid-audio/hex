//! Resource-book configuration, output-transport worker setup, and storage quotes.

use super::super::*;
use super::PublicationControl;

impl PublicationControl {
    /// Reserve the ordinary registered-resource subtree before any publication/client exposure.
    /// Configure this capability even for an initially resource-free project so a later sampler
    /// does not reopen the output. Limits grant no custody or complete graph provenance. Legacy
    /// clip PCM uses exact control-owned backing records shared across publications. Each record
    /// releases after its matching graph is destroyed on control. Runtime leases may migrate into tails and
    /// retain their source obligations across returns of the publication which introduced them.
    /// Graph publication for this entire output is permanently worker-owned. Client transport,
    /// Stop and observation remain available; its legacy raw graph-forwarding bridge refuses.
    /// Consumers must route every canonical graph edit, including the resource-free initial graph,
    /// through the worker sink before enabling this capability, as the native resident adapter does.
    pub fn configure_device_resource_publication_on_control(
        &mut self,
        reservation: hex_engine::AudioStorageLedgerReservation,
    ) -> Result<(), &'static str> {
        self.configure_device_resource_publication(reservation, false)
    }

    /// Reserve both resource books on a fresh native output. The verified
    /// constructor owns the shared source root and domain reservation; the
    /// ordinary book is separate and does not include that root. `combined`
    /// must cover both declared limits, with checked arithmetic. These are
    /// caller limits, not an RSS or allocator bound. The combined ceiling
    /// includes one ordinary demand workspace for every permitted graph.
    /// The exposed client retains its verified publication policy until an
    /// explicit `publish_ordinary_handoff_from_verified_on_control` commits
    /// one-way ordinary ownership on the callback.
    /// If construction fails after configuring the
    /// verified root, the output is closed and must be discarded rather than
    /// exposed.
    pub fn configure_combined_publication_on_control(
        &mut self,
        verified: crate::AudioCandidatePublicationReservation,
        ordinary: hex_engine::AudioStorageLedgerReservation,
        ordinary_extents: usize,
        ordinary_metadata_bytes: usize,
        combined: hex_engine::AudioStorageLedgerReservation,
    ) -> Result<(), &'static str> {
        let fits =
            |a: usize, b: usize, limit: usize| a.checked_add(b).is_some_and(|sum| sum <= limit);
        let graph_count = self
            .publications
            .buffer()
            .capacity()
            .checked_add(RETIRED)
            .and_then(|count| count.checked_add(5))
            .ok_or("combined audio reservation exceeded")?;
        let workspace_bytes = ordinary_metadata_bytes
            .checked_mul(graph_count)
            .ok_or("combined audio reservation exceeded")?;
        // One boxed ordinary stream owner plus four extent vectors per graph.
        let workspace_rows = graph_count
            .checked_mul(5)
            .ok_or("combined audio reservation exceeded")?;
        let ordinary_data_rows = ordinary
            .data_rows
            .checked_add(workspace_rows)
            .ok_or("combined audio reservation exceeded")?;
        let ordinary_retained = ordinary
            .max_retained_bytes
            .checked_add(workspace_bytes)
            .ok_or("combined audio reservation exceeded")?;
        let ordinary_peak = ordinary
            .max_construction_peak_bytes
            .checked_add(workspace_bytes)
            .ok_or("combined audio reservation exceeded")?;
        if combined.max_construction_peak_bytes < combined.max_retained_bytes
            || !fits(verified.data_rows, ordinary_data_rows, combined.data_rows)
            || !fits(
                verified.handle_rows,
                ordinary.handle_rows,
                combined.handle_rows,
            )
            || !fits(1, ordinary.root_rows, combined.root_rows)
            || !fits(
                verified.max_retained_data_bytes,
                ordinary_retained,
                combined.max_retained_bytes,
            )
            || !fits(
                verified.max_construction_peak_data_bytes,
                ordinary_peak,
                combined.max_construction_peak_bytes,
            )
        {
            return Err("combined audio reservation exceeded");
        }
        if let Some(bridge) = self.resident_forwarding.as_ref() {
            bridge.begin_combined_configuration(&self.status)?;
        } else {
            return Err("combined reservation requires paired native worker endpoints");
        }
        let result = match self.configure_audio_candidate_publication(verified) {
            Err(error) => Err(error),
            Ok(()) => match self
                .configure_device_resource_publication(ordinary, true)
                .and_then(|()| {
                    self.candidate_root.configure_combined_ordinary_streams(
                        ordinary_extents,
                        ordinary_metadata_bytes,
                    )
                }) {
                Ok(()) => Ok(()),
                Err(error) => {
                    self.request_shutdown();
                    Err(error)
                }
            },
        };
        if let Some(bridge) = self.resident_forwarding.as_ref() {
            bridge.finish_combined_configuration();
        }
        result
    }

    pub(in crate::prepared) fn configure_device_resource_publication(
        &mut self,
        reservation: hex_engine::AudioStorageLedgerReservation,
        shared_verified_root: bool,
    ) -> Result<(), &'static str> {
        if self.device_resources.is_some()
            || self.revision != 0
            || self.status.client_exposed.load(Acquire)
            || self.status.closing.load(Acquire)
            || self.status.publication_pending.load(Acquire)
            || (self.candidate_root.domains_configured() && !shared_verified_root)
            || (shared_verified_root && !self.status.constructor_mode.load(Acquire))
        {
            return Err("device resource publication requires a vacant unexposed ordinary output");
        }
        // One queue, active, deferred, callback-held, control-held and construction owner, plus
        // the existing retirement queue. Each Playback's track/tail/keyboard bound is unchanged.
        let max_graphs = self
            .publications
            .buffer()
            .capacity()
            .checked_add(RETIRED)
            .and_then(|n| n.checked_add(5))
            .ok_or("device resource publication capacity overflow")?;
        let max_obligations = max_graphs
            .checked_mul(hex_engine::native_device_resources::MAX_PLAYBACK_DEVICE_RESOURCE_LEASES)
            .ok_or("device resource publication capacity overflow")?;
        let resources =
            hex_engine::native_device_resources::DeviceResourcePublication::reserve_on_control(
                reservation,
                max_obligations,
                max_graphs,
            )
            .map_err(|_| "device resource publication reservation refused")?;
        let bridge = self
            .resident_forwarding
            .as_ref()
            .map(Arc::clone)
            .unwrap_or_else(resident_forwarding::ResidentForwarding::new);
        if !shared_verified_root {
            bridge.claim_worker_publication_on_control(&self.status)?;
        }
        self.resident_forwarding = Some(bridge);
        self.device_resources = Some(resources);
        Ok(())
    }

    /// Synchronous worker-side inventory of the active resource book. Select this actual root
    /// once in a control union; a prospective publication view already includes the same book.
    pub fn device_resource_admission_on_control(
        &self,
    ) -> Option<hex_engine::native_device_resources::DeviceResourceAdmission<'_>> {
        self.device_resources
            .as_ref()
            .map(|book| book.admission_on_control())
    }

    /// Freeze all graph publication and move the actual resource book into the caller's one
    /// retirement hold before dropping its output. Actual runtimes still own their leases.
    /// Retain this book and the separate legacy allowance until a fresh output acquires the
    /// existing exclusive native lease; endpoint destruction alone does not prove that frontier.
    pub fn take_device_resource_publication_on_shutdown(
        &mut self,
    ) -> Option<hex_engine::native_device_resources::DeviceResourcePublication> {
        self.request_shutdown();
        self.reclaim();
        self.device_resources.take()
    }

    /// Actual accepted ordinary graph owners still requiring control destruction. Resource-free
    /// graphs count too; a migrated original-source lease can outlive its introducing graph.
    pub fn unreturned_resident_graphs_on_control(&self) -> Option<usize> {
        self.device_resources
            .as_ref()
            .map(|book| book.unreturned_graphs_on_control())
    }

    pub fn outstanding_device_resource_leases(&self) -> usize {
        self.device_resources
            .as_ref()
            .map_or(0, |resources| resources.outstanding_leases())
    }

    /// Original whole-output exchange, with its actual joining worker retained
    /// by this existing control owner. Native device/graph admission remains
    /// unavailable until device insertion and delayed delivery clocks exist.
    /// `process` runs only on the worker and must bound its own IPC/supervision;
    /// it must never load native plugin ABI into Hex.
    pub fn prepare_output_transport_worker_on_control(
        &mut self,
        callback: &mut Callback,
        binding: hex_lattice_contract::ForeignProcessorBinding,
        quantum: u16,
        process: impl FnMut(
            hex_plugin_host::transport::Block,
        ) -> Result<
            hex_plugin_host::transport::Block,
            hex_plugin_host::transport::Fault,
        > + Send
        + 'static,
    ) -> Result<(), Invalid> {
        if self.native_custody
            || self.output_transport_reaper.is_some()
            || binding.root != self.candidate_root.root_id()
            || !callback.belongs_to_candidate_root(&self.candidate_root)
            || !callback.matches_native_status(&self.status)
        {
            return Err(Invalid(
                "output transport owner mismatch or already exposed",
            ));
        }
        let (control, worker) = callback.prepare_output_transport_on_control(
            binding.instance,
            binding.graph,
            binding.epoch,
            quantum,
        )?;
        match crate::plugin_worker::spawn(control, worker, process) {
            Ok(reaper) => {
                self.output_transport_reaper = Some(reaper);
                Ok(())
            }
            Err(_) => {
                // Spawn failed before exposure/dispatch; all endpoint disposal
                // is still on this constructing control lane.
                callback.plugins.set_output_transport(None);
                Err(Invalid("output transport worker could not start"))
            }
        }
    }

    /// Diagnostic/control-fixture observation, never readiness or custody proof.
    pub fn output_transport_completed_blocks_on_control(&self) -> Option<u64> {
        self.output_transport_reaper
            .as_ref()
            .map(crate::plugin_worker::Reaper::completed_blocks)
    }
}

/// Known channel payload/capacity quote for the pinned worker factory.
pub(crate) fn worker_boundary_storage_quote() -> Option<usize> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let editor_bytes = crate::foreign_parameter_delivery::editor::constructor_storage_quote()?;
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    let editor_bytes = 0;
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let paused_note_bytes = input_monitor::constructor_storage_quote()?;
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    let paused_note_bytes = 0;
    std::mem::size_of::<Status>()
        .checked_add(action_outcomes::storage_bytes())?
        .checked_add(SESSION_ROUTE_CAPACITY.checked_mul(std::mem::size_of::<AtomicRouteSlot>())?)?
        .checked_add(crate::sample_preview::constructor_storage_quote()?)?
        .checked_add(scene_metronome::constructor_storage_quote()?)?
        .checked_add(crate::reference_player::constructor_storage_quote()?)?
        .checked_add(crate::sample_recording::storage_quote()?)?
        .checked_add(crate::rolling_recorder::storage_quote()?)?
        .checked_add(input_monitor::constructor_storage_quote()?)?
        .checked_add(paused_note_bytes)?
        .checked_add(crate::gain_recording::constructor_storage_quote()?)?
        .checked_add(crate::native_parameter_input::constructor_storage_quote()?)?
        .checked_add(crate::live_parameter_preview::constructor_storage_quote()?)?
        .checked_add(crate::foreign_parameter_delivery::constructor_storage_quote()?)?
        .checked_add(editor_bytes)?
        .checked_add(crate::midi_recording::constructor_storage_quote()?)?
        .checked_add(route_transitions::constructor_storage_quote()?)?
        .checked_add(spectrum_target::constructor_storage_quote()?)?
        .checked_add(processor_audition::constructor_storage_quote()?)?
        .checked_add(endpoints::constructor_endpoint_storage_quote()?)?
        .checked_add(SpectrumStages::storage_quote()?)
}

pub(crate) fn worker_publication_queue_storage_quote() -> Option<usize> {
    use crate::native_callback_owner::ChannelStorage;
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let native_endpoint_queue_bytes = ChannelStorage::ring_bytes::<
        crate::candidate_custody::NativeEndpointEnvelope,
    >(NATIVE_ENDPOINT_QUEUE_CAPACITY)?
    .checked_mul(2)?;
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    let native_endpoint_queue_bytes = 0;
    ChannelStorage::ring_bytes::<QueuedPublication>(1)?
        .checked_add(ChannelStorage::ring_bytes::<ReturnedPublication>(RETIRED)?)?
        .checked_add(native_endpoint_queue_bytes)?
        .checked_add(ChannelStorage::ring_bytes::<QueuedCommand>(COMMANDS)?)?
        .checked_add(ChannelStorage::ring_bytes::<TapMessage>(1)?)?
        .checked_add(ChannelStorage::ring_bytes::<LiveWindow>(1)?)?
        .checked_add(ChannelStorage::ring_bytes::<AudioDiagnosticEvent>(
            audio_diagnostics::TRACE_CAPACITY,
        )?)?
        .checked_add(crate::native_callback_owner::worker_boundary_storage_quote()?)
}
