//! Finite caller reservations for this native document pipeline, not RSS limits.
//! Three cells mean one active, one queued successor and one construction. N2
//! remains the actual shared source-domain occupancy, including failed archives.
use hex_audio::AudioCandidatePublicationReservation;
use hex_session::SourcePlanReservation;

#[derive(Clone, Copy)]
pub(super) struct AudioPolicy {
    pub(super) plugins: PluginPolicy,
    pub(super) stream: hex_stream::StreamConfig,
    pub(super) granular: GranularPolicy,
    pub(super) readiness: hex_stream::StreamReadinessReservation,
    pub(super) publication: AudioCandidatePublicationReservation,
    pub(super) resident_native: hex_session::ResidentNativeReservation,
    pub(super) resident_publication: AudioCandidatePublicationReservation,
    pub(super) control_backing_quote: usize,
    pub(super) legacy_hold_bytes: usize,
    pub(super) ordinary_graph_metadata_bytes: usize,
    pub(super) ordinary_stream_metadata_bytes: usize,
    pub(super) ordinary_domains: hex_audio::AudioCandidateDomainReservation,
}
/// Per-domain control construction and retained bank DATA; no source-duration PCM.
/// At most two domains coexist. Root separately admits actual runtime backing,
/// handles/readers/workers; opaque allocator/Arc/OS/thread costs are not bytes here.
#[derive(Clone, Copy)]
pub(crate) struct GranularPolicy {
    pub max_bank_bytes: usize,
    pub max_construction_bytes: usize,
}
impl GranularPolicy {
    pub const fn initial() -> Self {
        Self {
            max_bank_bytes: 512 * 1024 * 1024,
            max_construction_bytes: 640 * 1024 * 1024,
        }
    }
    // The host re-quotes actual complete runtime DATA before starting workers.
    // This allowance includes the bank and bounded queues/metadata/loan rows;
    // exceeding it refuses there, rather than silently enlarging the pool.
    pub const fn runtime_allowance(self) -> usize {
        self.max_bank_bytes + 16 * 1024 * 1024
    }
}
/// Finite native source/history custody, independent of PCM/ordinary graph caps.
/// Active/retiring `Plugins.sources` occupancy is capped at `active_capacity`,
/// while Root reserves `pool_capacity = active_capacity + scratch_capacity` so
/// transient control-side captures (project save canonical bases, parameter
/// gesture scratch, retiring replay) retain dedicated headroom even at full
/// active VST3 occupancy. Actual Root construction validates this reserved pool
/// before client exposure.
#[derive(Clone, Copy)]
pub(super) struct PluginPolicy {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub active_capacity: usize,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub scratch_capacity: usize,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub pool_capacity: usize,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub source: hex_audio::NativeSourceDataReservation,
    /// Control records and helper metadata outlive the native worker pool.
    pub control_bytes: usize,
    pub shared_handles: usize,
    pub retained: usize,
    pub peak: usize,
}
// Fixed allowance for helper provenance, catalogue paths and control
// scratch. Slot records and the pending capture response are separate.
const PLUGIN_CONTROL_METADATA_BYTES: usize = 512 * 1024;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn plugin_active_capacity() -> usize {
    // Scale record slots with the graph envelope. The 256-cell native pool
    // also needs scratch and retirement headroom. DSP is admitted separately.
    (hex_engine::runtime_storage_limit_bytes() / (4 << 20)).clamp(64, 224)
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(super) const PLUGIN_SCRATCH_CAPACITY: usize = 4;
// Conservative per-cell shared-handle allowance covering hex-audio's
// constructor-derived PoolResources bound (42 handles per cell).
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const PLUGIN_SHARED_HANDLES_PER_CELL: usize = 64;
impl PluginPolicy {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn control_reservation(active: usize) -> Option<usize> {
        crate::native_audio::plugin_control_record_bytes(active)?
            .checked_add(hex_audio::plugin_effects::Hosting::CAPTURE_RESPONSE_DATA_BYTES)?
            .checked_add(PLUGIN_CONTROL_METADATA_BYTES)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn new() -> Result<Self, String> {
        let active_capacity = plugin_active_capacity();
        let scratch_capacity = PLUGIN_SCRATCH_CAPACITY;
        let pool_capacity = active_capacity
            .checked_add(scratch_capacity)
            .ok_or("native pool capacity overflow")?;
        let shared_handles = pool_capacity
            .checked_mul(PLUGIN_SHARED_HANDLES_PER_CELL)
            .ok_or("native pool handle quote overflow")?;
        let source = hex_audio::plugin_effects::Hosting::source_data_reservation()?;
        let (retained, peak) = source
            .pool_data_bytes(pool_capacity)
            .ok_or("native pool quote overflow")?;
        Ok(Self {
            control_bytes: Self::control_reservation(active_capacity)
                .ok_or("vst3 control reservation overflow")?,
            active_capacity,
            scratch_capacity,
            pool_capacity,
            source,
            shared_handles,
            retained,
            peak,
        })
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    fn new() -> Result<Self, String> {
        // No native source bank exists on this target. Ordinary graph/source
        // reservations retain their existing owners and limits.
        Ok(Self {
            control_bytes: PLUGIN_CONTROL_METADATA_BYTES,
            shared_handles: 0,
            retained: 0,
            peak: 0,
        })
    }
    pub fn domains(
        self,
        base: hex_audio::AudioCandidateDomainReservation,
    ) -> Result<hex_audio::AudioCandidateDomainReservation, String> {
        Ok(hex_audio::AudioCandidateDomainReservation {
            max_retained_data_bytes: base
                .max_retained_data_bytes
                .checked_add(self.retained)
                .ok_or("native pool DATA overflow")?,
            max_construction_peak_data_bytes: base
                .max_construction_peak_data_bytes
                .checked_add(self.peak)
                .ok_or("native pool peak overflow")?,
        })
    }
}
pub(super) const RUNTIME_CELLS: usize = 3;

/// Until callback return each resident cell may own both the Arrangement
/// and an independent paused source graph. The exporter only owns one.
pub(super) fn resident_runtime_bytes() -> usize {
    2 * hex_engine::runtime_storage_limit_bytes()
}
const MAX_SOURCE_FRAMES: u64 = 8_000_000;
// Preserve the original allowance for source PCM and graph transitions
// alongside the machine-specific derived PCM limit. No up-front allocation.
pub(super) fn max_resident_frames() -> u64 {
    let extra = hex_engine::audio_transform::retained_audio_limit_bytes() - (1 << 30);
    256_000_000 + (extra / std::mem::size_of::<hex_engine::Frame>()) as u64
}
impl AudioPolicy {
    pub(super) fn source_reservation() -> SourcePlanReservation {
        let stream = hex_stream::StreamConfig::initial();
        SourcePlanReservation {
            reader: hex_media::VerifiedWavReaderLimits::new(
                // Streamed originals are not resident PCM: their bound is the
                // session's streaming contract, not the 64 MiB / 8M resident cap.
                hex_media::WavReaderLimits::new(
                    hex_session::MAX_STREAMED_FILE_BYTES,
                    hex_session::MAX_STREAMED_SOURCE_FRAMES,
                    // Match hex-media's resident header ceiling so valid files with
                    // many metadata chunks stream instead of falling back to resident PCM.
                    4_096,
                    // Output pages are not source windows: downsampling also
                    // needs the resampler halo. The worker already reserves
                    // and accounts this bounded source scratch before decode.
                    stream.source_scratch_frames,
                ),
                stream.max_manifest_bytes,
            ),
            max_retained_sources: stream.max_sources,
            max_path_bytes: stream.max_catalog_path_bytes,
            max_manifest_bytes: stream.max_manifest_bytes,
        }
    }
    pub(super) fn new() -> Result<Self, String> {
        hex_engine::configure_device_memory_on_control();
        let plugins = PluginPolicy::new()?;
        let granular = GranularPolicy::initial();
        let stream = hex_stream::StreamConfig::initial();
        let readiness = hex_stream::StreamReadinessReservation {
            extents_per_role: stream
                .page_buffers
                .checked_sub(1)
                .ok_or("invalid page capacity")?,
        };
        // Demand and quantum extent lists for two domains plus conservative private backing. The
        // host boundary checks actual capacities against this before admission.
        let ordinary_stream_metadata_bytes = readiness
            .extents_per_role
            .checked_mul(4)
            .and_then(|n| n.checked_mul(std::mem::size_of::<hex_stream::StreamResourceExtent>()))
            .and_then(|n| n.checked_add(4096))
            .ok_or("ordinary stream metadata overflow")?;
        let sources = Self::source_reservation();
        sources.validate().map_err(|e| e.to_string())?;
        let quote =
            hex_engine::AudioCandidateReservationQuote::for_supported_limits(stream.max_sources)
                .map_err(|e| format!("audio reservation refused: {e:?}"))?;
        let input = usize::try_from(max_resident_frames())
            .ok()
            .and_then(|n| n.checked_mul(std::mem::size_of::<hex_engine::Frame>()))
            .ok_or("resident reservation overflow")?;
        let graph = quote
            .storage_reservation(input)
            .map_err(|e| format!("audio reservation refused: {e:?}"))?;
        // Reuse the actual no-owner constructor quote for transport/disposal and
        // fixed worker backing, then reserve the existing variable source caps.
        // Actual definitions are quoted again by Root BEFORE any worker start.
        let fixed = hex_stream::PendingStreamDomain::preparation_bound(
            stream,
            &[],
            stream.max_sources,
            Some(readiness),
        )
        .map_err(|e| format!("source reservation refused: {e:?}"))?;
        let variable = [
            stream.max_catalog_path_bytes,
            stream.max_manifest_bytes,
            stream.max_kernel_table_bytes,
            stream.max_reader_scratch_bytes,
            // Each physical reader owns a fixed page in addition to the reader object.
            stream
                .max_sources
                .checked_mul(
                    std::mem::size_of::<hex_media::VerifiedWavReader>()
                        + hex_media::VERIFIED_WAV_PAGE_BYTES,
                )
                .ok_or("reader reservation overflow")?,
        ]
        .into_iter()
        .try_fold(0usize, |n, b| n.checked_add(b))
        .ok_or("source reservation overflow")?;
        let domain_data = fixed
            .retained_data_bytes
            .checked_add(variable)
            .and_then(|n| n.checked_add(granular.runtime_allowance()))
            .ok_or("source reservation overflow")?;
        let domain_peak = fixed
            .construction_peak_data_bytes
            .checked_add(variable)
            .and_then(|n| n.checked_add(granular.runtime_allowance()))
            .ok_or("source reservation overflow")?;
        let retained = graph
            .max_prepared_data_bytes
            .checked_mul(RUNTIME_CELLS)
            .and_then(|n| n.checked_add(domain_data.checked_mul(2)?))
            .and_then(|n| n.checked_add(plugins.retained))
            .ok_or("audio reservation overflow")?;
        let peak = graph
            .max_construction_data_bytes
            .checked_mul(RUNTIME_CELLS)
            .and_then(|n| n.checked_add(domain_peak.checked_mul(2)?))
            .and_then(|n| n.checked_add(plugins.peak))
            .ok_or("audio reservation overflow")?;
        let handles = quote
            .handle_rows
            .checked_mul(RUNTIME_CELLS)
            .and_then(|n| {
                n.checked_add(
                    stream
                        .max_sources
                        .checked_add(fixed.shared_handle_bound)?
                        .checked_mul(2)?,
                )
            })
            // An additional supported-constructor ceiling conservatively
            // reserves the native root's private channel/carrier handles. This
            // is deliberately not an exact fixed-handle count: actual closure
            // and multiplicity still require the native constructor witness.
            .and_then(|n| {
                n.checked_add(
                    hex_engine::AudioCandidateReservationQuote::for_supported_limits(0)
                        .ok()?
                        .handle_rows,
                )
            })
            .ok_or("audio handle reservation overflow")?;
        let handles = handles
            .checked_add((8 + 2 * stream.max_sources) * 2)
            .and_then(|n| n.checked_add(plugins.shared_handles))
            .ok_or("granular handle reservation overflow")?;
        let publication = AudioCandidatePublicationReservation {
            runtime_slots: RUNTIME_CELLS,
            archive_slots: RUNTIME_CELLS,
            receipt_rows: RUNTIME_CELLS,
            member_rows: quote
                .member_rows
                .checked_mul(RUNTIME_CELLS)
                .ok_or("audio member overflow")?,
            transfer_rows: quote
                .transfer_rows
                .checked_mul(RUNTIME_CELLS)
                .ok_or("audio transfer overflow")?,
            data_rows: quote.data_rows,
            handle_rows: handles,
            max_retained_data_bytes: retained,
            max_construction_peak_data_bytes: peak,
        };
        let native_quote =
            hex_engine::AudioCandidateReservationQuote::for_supported_resident_limits()
                .map_err(|e| format!("resident constructor quote refused: {e:?}"))?;
        let native_graph = native_quote
            .storage_reservation(input)
            .map_err(|e| format!("resident constructor reservation refused: {e:?}"))?;
        let resident_publication = AudioCandidatePublicationReservation {
            runtime_slots: RUNTIME_CELLS,
            archive_slots: RUNTIME_CELLS,
            receipt_rows: RUNTIME_CELLS,
            member_rows: native_quote
                .member_rows
                .checked_mul(RUNTIME_CELLS)
                .ok_or("resident member overflow")?,
            transfer_rows: native_quote
                .transfer_rows
                .checked_mul(RUNTIME_CELLS)
                .ok_or("resident transfer overflow")?,
            data_rows: native_quote.data_rows,
            handle_rows: native_quote
                .handle_rows
                .checked_mul(RUNTIME_CELLS + 1)
                .ok_or("resident handles overflow")?,
            max_retained_data_bytes: native_graph
                .max_prepared_data_bytes
                .checked_mul(RUNTIME_CELLS)
                .ok_or("resident DATA overflow")?,
            max_construction_peak_data_bytes: native_graph
                .max_construction_data_bytes
                .checked_mul(RUNTIME_CELLS)
                .ok_or("resident peak overflow")?,
        };
        let control_backing_quote = resident_publication
            .worker_control_storage_quote()
            .ok_or("native control storage quote overflow")?;
        let legacy_hold_bytes = native_quote
            .metadata_data_bytes
            .checked_add(hex_engine::runtime_storage_limit_bytes())
            .and_then(|n| n.checked_add(control_backing_quote))
            .ok_or("legacy native hold overflow")?;
        // One physical PCM allowance is shared by Session/staged/export/native
        // owners. Immutable metadata covers three native roles plus the three
        // Service current/staged/export selections. PCM uses the bounded
        // source-plus-publication-role envelope above; source read/scan limits stay8M.
        let immutable_roles = RUNTIME_CELLS.checked_mul(2).ok_or("native role overflow")?;
        let source_programs =
            hex_engine::PreparedSessionInventory::instrument_automation_reservation();
        let runtime_bytes = resident_runtime_bytes()
            .checked_mul(RUNTIME_CELLS)
            .and_then(|bytes| bytes.checked_add(hex_engine::runtime_storage_limit_bytes()))
            .ok_or("native runtime overflow")?;
        let native_retained = input
            .checked_add(
                ordinary_stream_metadata_bytes
                    .checked_mul(RUNTIME_CELLS)
                    .ok_or("ordinary stream role overflow")?,
            )
            .ok_or("ordinary stream retained overflow")?
            .checked_add(
                native_quote
                    .metadata_data_bytes
                    .checked_mul(immutable_roles)
                    .ok_or("native metadata overflow")?,
            )
            .and_then(|n| n.checked_add(runtime_bytes))
            .and_then(|n| {
                n.checked_add(
                    source_programs
                        .max_retained_bytes
                        .checked_mul(immutable_roles)?,
                )
            })
            .and_then(|n| n.checked_add(control_backing_quote.checked_mul(RUNTIME_CELLS)?))
            .ok_or("native retained reservation overflow")?;
        let native_peak = native_retained
            .checked_add(native_quote.compiler_workspace_bytes)
            .and_then(|n| n.checked_add(native_quote.metadata_data_bytes))
            .and_then(|n| n.checked_add(source_programs.max_construction_peak_bytes))
            .ok_or("native construction reservation overflow")?;
        let resident_native = hex_session::ResidentNativeReservation {
            max_scan_frames: MAX_SOURCE_FRAMES,
            storage: hex_engine::AudioStorageLedgerReservation {
                data_rows: native_quote
                    .data_rows
                    .checked_add(source_programs.data_rows)
                    .and_then(|rows| rows.checked_mul(immutable_roles))
                    .ok_or("native DATA rows overflow")?,
                handle_rows: native_quote
                    .handle_rows
                    .checked_mul(immutable_roles)
                    .ok_or("native handle rows overflow")?,
                root_rows: native_quote
                    .source_capacity
                    .checked_add(source_programs.root_rows)
                    .and_then(|rows| rows.checked_mul(immutable_roles))
                    .and_then(|n| n.checked_add(RUNTIME_CELLS))
                    .ok_or("native root rows overflow")?,
                max_retained_bytes: native_retained
                    .checked_add(plugins.retained)
                    .and_then(|n| n.checked_add(plugins.control_bytes))
                    .ok_or("native pool retained overflow")?,
                max_construction_peak_bytes: native_peak
                    .checked_add(plugins.peak)
                    .and_then(|n| n.checked_add(plugins.control_bytes))
                    .ok_or("native pool peak overflow")?,
            },
        };
        Ok(Self {
            plugins,
            stream,
            granular,
            readiness,
            publication,
            resident_native,
            resident_publication,
            control_backing_quote,
            legacy_hold_bytes,
            ordinary_graph_metadata_bytes: native_quote
                .metadata_data_bytes
                .checked_add(ordinary_stream_metadata_bytes)
                .and_then(|bytes| bytes.checked_add(source_programs.max_retained_bytes))
                .ok_or("ordinary metadata overflow")?,
            ordinary_stream_metadata_bytes,
            ordinary_domains: hex_audio::AudioCandidateDomainReservation {
                max_retained_data_bytes: domain_data
                    .checked_mul(2)
                    .ok_or("ordinary domain retained overflow")?,
                max_construction_peak_data_bytes: domain_peak
                    .checked_mul(2)
                    .ok_or("ordinary domain peak overflow")?,
            },
        })
    }
    pub(super) fn configure(
        self,
        control: &mut hex_audio::prepared::PublicationControl,
    ) -> Result<(), String> {
        // Reserve both verified constructor custody and ordinary device-resource
        // publication under one checked combined ceiling so a verified output
        // can hand off continuously to mixed ordinary ownership without teardown.
        const WORKSPACE_GRAPHS: usize = 16;
        let workspace_rows = WORKSPACE_GRAPHS
            .checked_mul(5)
            .ok_or("combined audio reservation overflow")?;
        let workspace_bytes = WORKSPACE_GRAPHS
            .checked_mul(self.ordinary_stream_metadata_bytes)
            .ok_or("combined audio reservation overflow")?;
        let combined = hex_engine::AudioStorageLedgerReservation {
            data_rows: self
                .publication
                .data_rows
                .checked_add(self.resident_native.storage.data_rows)
                .and_then(|n| n.checked_add(workspace_rows))
                .ok_or("combined data rows overflow")?,
            handle_rows: self
                .publication
                .handle_rows
                .checked_add(self.resident_native.storage.handle_rows)
                .ok_or("combined handle rows overflow")?,
            root_rows: self
                .resident_native
                .storage
                .root_rows
                .checked_add(1)
                .ok_or("combined root rows overflow")?,
            max_retained_bytes: self
                .publication
                .max_retained_data_bytes
                .checked_add(self.resident_native.storage.max_retained_bytes)
                .and_then(|n| n.checked_add(workspace_bytes))
                .ok_or("combined retained bytes overflow")?,
            max_construction_peak_bytes: self
                .publication
                .max_construction_peak_data_bytes
                .checked_add(self.resident_native.storage.max_construction_peak_bytes)
                .and_then(|n| n.checked_add(workspace_bytes))
                .ok_or("combined peak bytes overflow")?,
        };
        control.configure_combined_publication_on_control(
            self.publication,
            self.resident_native.storage,
            self.readiness.extents_per_role,
            self.ordinary_stream_metadata_bytes,
            combined,
        )?;
        control.configure_audio_candidate_streaming(self.readiness.extents_per_role)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verified_source_reservation_accepts_long_wav_without_raising_resident_budget() {
        let reservation = AudioPolicy::source_reservation().validate().unwrap();
        assert!(reservation.reader.reader.max_source_frames > 8_000_000);
        assert!(reservation.reader.reader.max_file_bytes > 64 * 1024 * 1024);
        assert_eq!(
            reservation.reader.reader.max_source_frames,
            hex_session::MAX_STREAMED_SOURCE_FRAMES
        );
        assert_eq!(
            reservation.reader.reader.max_file_bytes,
            hex_session::MAX_STREAMED_FILE_BYTES
        );
        assert_eq!(MAX_SOURCE_FRAMES, 8_000_000);
        assert!(reservation.reader.reader.max_header_count >= 4_096);
    }

    #[test]
    fn resident_frame_ceiling_covers_engine_derived_budget_and_concurrent_graphs() {
        let policy = AudioPolicy::new().unwrap();
        let envelope_bytes = usize::try_from(max_resident_frames())
            .unwrap()
            .checked_mul(std::mem::size_of::<hex_engine::Frame>())
            .unwrap();
        assert!(
            envelope_bytes > hex_engine::audio_transform::retained_audio_limit_bytes(),
            "resident admission envelope ({envelope_bytes} B) must exceed engine derived PCM budget ({} B)",
            hex_engine::audio_transform::retained_audio_limit_bytes()
        );
        assert_eq!(policy.resident_native.max_scan_frames, MAX_SOURCE_FRAMES);
        assert!(policy.resident_native.storage.max_retained_bytes >= envelope_bytes);
        assert!(
            policy.resident_native.storage.max_construction_peak_bytes
                >= policy.resident_native.storage.max_retained_bytes
        );
    }

    #[test]
    fn source_reservation_streams_wav_with_many_metadata_chunks() {
        let dir =
            std::env::temp_dir().join(format!("hex-audio-policy-chunks-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let path = dir.join("many-chunks.wav");
        let mut body = Vec::from(*b"WAVEfmt ");
        body.extend_from_slice(&16_u32.to_le_bytes());
        body.extend_from_slice(&1_u16.to_le_bytes());
        body.extend_from_slice(&2_u16.to_le_bytes());
        body.extend_from_slice(&48_000_u32.to_le_bytes());
        body.extend_from_slice(&(48_000_u32 * 4).to_le_bytes());
        body.extend_from_slice(&4_u16.to_le_bytes());
        body.extend_from_slice(&16_u16.to_le_bytes());
        for _ in 0..40 {
            body.extend_from_slice(b"JUNK");
            body.extend_from_slice(&2_u32.to_le_bytes());
            body.extend_from_slice(&[0_u8; 2]);
        }
        body.extend_from_slice(b"data");
        body.extend_from_slice(&16_u32.to_le_bytes());
        body.extend_from_slice(&[0_u8; 16]);
        let mut bytes = Vec::from(*b"RIFF");
        bytes.extend_from_slice(&(body.len() as u32).to_le_bytes());
        bytes.extend_from_slice(&body);
        std::fs::write(&path, bytes).unwrap();
        let limits = AudioPolicy::source_reservation().reader.reader;
        let reader = hex_media::WavFrameReader::open(&path, limits).unwrap();
        assert_eq!(reader.source_frames(), 4);
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn ordinary_program_allowance_covers_all_immutable_roles_without_widening_closed_publication() {
        let policy = AudioPolicy::new().unwrap();
        let programs = hex_engine::PreparedSessionInventory::instrument_automation_reservation();
        let roles = RUNTIME_CELLS * 2;
        let native =
            hex_engine::AudioCandidateReservationQuote::for_supported_resident_limits().unwrap();
        assert_eq!(
            policy.resident_native.storage.data_rows,
            (native.data_rows + programs.data_rows) * roles
        );
        assert_eq!(
            policy.resident_native.storage.root_rows,
            (native.source_capacity + programs.root_rows) * roles + RUNTIME_CELLS
        );
        assert_eq!(
            policy.resident_native.storage.handle_rows,
            native.handle_rows * roles
        );
        assert!(
            policy.resident_native.storage.max_retained_bytes
                >= programs.max_retained_bytes * roles
        );
        assert!(
            policy.resident_native.storage.max_construction_peak_bytes
                >= programs.max_retained_bytes * roles + programs.max_construction_peak_bytes
        );
        assert!(policy.ordinary_graph_metadata_bytes >= programs.max_retained_bytes);
        // Closed constructors keep their own source-only reservation.
        assert_eq!(policy.resident_publication.data_rows, native.data_rows);
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn plugin_policy_separates_active_and_scratch_capacities() {
        let policy = AudioPolicy::new().unwrap();
        assert!(policy.plugins.active_capacity >= 64);
        if hex_engine::runtime_storage_limit_bytes() >= 1 << 30 {
            assert!(policy.plugins.active_capacity >= hex_project::MAX_DEVICES_PER_TRACK);
        }
        assert!(policy.plugins.scratch_capacity >= 2);
        assert_eq!(
            policy.plugins.pool_capacity,
            policy.plugins.active_capacity + policy.plugins.scratch_capacity
        );
        assert!(
            policy
                .plugins
                .source
                .pool_data_bytes(policy.plugins.pool_capacity)
                .is_some()
        );
    }

    #[cfg(all(
        target_os = "macos",
        target_arch = "aarch64",
        feature = "allocation-probe"
    ))]
    #[test]
    fn plugin_policy_reserves_scratch_headroom_and_configures_both_audio_modes() {
        let policy = AudioPolicy::new().unwrap();
        let _serial = hex_audio::worker_fixture::serial_output();
        // VerifiedStreaming mode: publication data + handle rows must admit the full pool.
        {
            let (mut output, backend) =
                hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
            let control = output.publication.control().unwrap();
            policy.configure(control).unwrap();
            control
                .configure_native_source_preparation(
                    policy.plugins.pool_capacity,
                    policy.plugins.source,
                )
                .unwrap();
            assert!(
                control.has_vacant_native_source_slots_on_control(policy.plugins.pool_capacity),
                "verified streaming pool must expose active + scratch slots"
            );
            assert!(
                !control
                    .has_vacant_native_source_slots_on_control(policy.plugins.pool_capacity + 1),
                "pool must not exceed policy.pool_capacity"
            );
            drop(backend);
            output.publication.close();
        }
        // Resident mode: resident_native + ordinary_domains must admit the full pool.
        {
            let (mut output, backend) =
                hex_audio::worker_fixture::open_after_retirement(48_000, false).unwrap();
            let control = output.publication.control().unwrap();
            control
                .configure_device_resource_publication_on_control(policy.resident_native.storage)
                .unwrap();
            let domains = policy.plugins.domains(policy.ordinary_domains).unwrap();
            control
                .configure_ordinary_streaming_on_control(
                    domains,
                    policy.readiness.extents_per_role,
                    policy.ordinary_stream_metadata_bytes,
                )
                .unwrap();
            control
                .configure_native_source_preparation(
                    policy.plugins.pool_capacity,
                    policy.plugins.source,
                )
                .unwrap();
            assert!(
                control.has_vacant_native_source_slots_on_control(policy.plugins.pool_capacity),
                "resident pool must expose active + scratch slots"
            );
            assert!(
                !control
                    .has_vacant_native_source_slots_on_control(policy.plugins.pool_capacity + 1),
                "resident pool must not exceed policy.pool_capacity"
            );
            drop(backend);
            output.publication.close();
        }
    }
}
