//! Stream worker catalog validation, memory-bound accounting, and finite-source verification.
use super::{
    reader_pool::{MAX_OPEN_STREAM_READERS, ReaderPool},
    render::{map_import_error, map_pitch_error},
    scalar::ScalarJob,
};
use crate::endpoint::PageBuffer;
use crate::types::{
    CatalogFootprint, ScalarSourceDefinition, SourceDefinition, StreamConfig, StreamFailure,
    StreamFailureKind, VerifiedCatalog,
};
use hex_engine::StreamedSourceMetadata;
use hex_media::{ResampleKernel, ResamplePlan, ResampleVersion, VerifiedWavReader};
use hex_warp::{PitchWindow, RepitchWindow, Resampler};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

pub(super) struct Source {
    pub(super) playback_window: hex_storage::playback_cache::PlaybackWindow,
    pub(super) definition: SourceDefinition,
    pub(super) asset_index: usize,
    pub(super) plan: ResamplePlan,
    pub(super) pitch: Option<PitchWindow>,
    pub(super) repitch: Option<RepitchWindow>,
}

// 4096 output frames at the maximum 16x pitch plus the 512-tap halo.
pub(super) const PITCH_SCRATCH_FRAMES: usize = 66_048;

pub(super) fn pitch_law(law: hex_project::WarpResampler) -> Resampler {
    match law {
        hex_project::WarpResampler::V1 => Resampler::V1,
        hex_project::WarpResampler::V2 => Resampler::V2,
    }
}

fn playback_window_bytes(config: StreamConfig, definitions: &[SourceDefinition]) -> usize {
    if definitions.len() < 48 {
        return 0;
    }
    let n = definitions
        .iter()
        .filter(|d| d.playback_cache.is_some())
        .count();
    let readers =
        definitions.len().min(super::MAX_OPEN_STREAM_READERS) * hex_media::VERIFIED_WAV_PAGE_BYTES;
    let page = hex_engine::STREAM_PAGE_FRAMES * std::mem::size_of::<hex_engine::Frame>();
    let affordable = config.max_reader_scratch_bytes.saturating_sub(readers) / n.max(1) / page;
    match affordable {
        0 | 1 => 0,
        2 | 3 => 2 * page,
        4..=7 => 4 * page,
        _ => 8 * page,
    }
}

pub(crate) fn preparation_data_bound(
    config: StreamConfig,
    definitions: &[SourceDefinition],
    definition_capacity: usize,
) -> Option<(usize, usize)> {
    let count = definitions.len();
    let paths = definitions
        .iter()
        .try_fold(0usize, |n, d| n.checked_add(d.path.capacity()))?;
    if paths > config.max_catalog_path_bytes {
        return None;
    }
    let mut manifests = 0usize;
    let mut kernel_count = 0usize;
    let mut table_reservation = 0usize;
    for (index, definition) in definitions.iter().enumerate() {
        if let Some((_, law)) = definition.key.pitch() {
            table_reservation = table_reservation
                .checked_add(PitchWindow::filter_reservation_bytes(pitch_law(law)))?;
        }
        if let Some((_, map, law)) = &definition.repitch {
            table_reservation =
                table_reservation.checked_add(RepitchWindow::filter_reservation_bytes(*law))?;
            table_reservation = table_reservation.checked_add(map.backing_bytes()?)?;
        }
        let pages = definition
            .reader_limits
            .reader
            .max_file_bytes
            .checked_add(hex_media::VERIFIED_WAV_PAGE_BYTES as u64 - 1)?
            / hex_media::VERIFIED_WAV_PAGE_BYTES as u64;
        let manifest = usize::try_from(pages)
            .ok()?
            .checked_mul(32)?
            .min(definition.reader_limits.max_manifest_bytes);
        manifests = manifests.checked_add(manifest)?;
        let pair = (
            definition.metadata.source_rate(),
            definition.metadata.project_rate(),
            definition.metadata.conversion_version(),
        );
        if !definitions[..index].iter().any(|d| {
            (
                d.metadata.source_rate(),
                d.metadata.project_rate(),
                d.metadata.conversion_version(),
            ) == pair
        }) {
            kernel_count = kernel_count.checked_add(1)?;
            if pair.0 != pair.1 {
                table_reservation = table_reservation.checked_add(
                    ResampleKernel::table_reservation_bytes(
                        pair.0,
                        pair.1,
                        ResampleVersion::for_conversion(pair.2).ok()?,
                    )
                    .ok()?,
                )?;
            }
        }
    }
    if table_reservation > config.max_kernel_table_bytes {
        return None;
    }
    let data = crate::footprint::sum([
        definitions
            .iter()
            .filter(|d| d.playback_cache.is_some())
            .count()
            .checked_mul(
                hex_storage::playback_cache::PlaybackCache::owner_payload_bytes()
                    .checked_add(playback_window_bytes(config, definitions))?,
            )?,
        count.checked_mul(std::mem::size_of::<Source>())?,
        paths,
        paths,
        manifests.min(config.max_manifest_bytes),
        count.checked_mul(hex_media::VerifiedWavManifest::owner_payload_bytes())?,
        kernel_count.checked_mul(ResampleKernel::owner_payload_bytes())?,
        table_reservation,
        config
            .source_scratch_frames
            .checked_mul(std::mem::size_of::<hex_engine::Frame>())?,
        if definitions
            .iter()
            .any(|d| d.key.pitch().is_some() || d.repitch.is_some())
        {
            PITCH_SCRATCH_FRAMES.checked_mul(std::mem::size_of::<hex_engine::Frame>())?
        } else {
            0
        },
        config
            .page_buffers
            .checked_mul(2)?
            .checked_mul(std::mem::size_of::<Box<PageBuffer>>())?,
        config
            .request_capacity
            .checked_mul(2)?
            .checked_mul(std::mem::size_of::<StreamFailure>())?,
        count.checked_mul(std::mem::size_of::<StreamedSourceMetadata>())?,
        std::mem::size_of::<VerifiedCatalog>(),
    ])?;
    let extra = definition_capacity
        .checked_mul(std::mem::size_of::<SourceDefinition>())?
        .checked_add(count.checked_mul(std::mem::size_of::<(u32, u32, ResampleKernel)>())?)?;
    Some((data, data.checked_add(extra)?))
}

/// The prepared readers/maps already exist before this quote. Their original
/// full decode/checkpoint peak belongs to control preparation, not this worker.
pub(crate) fn preparation_data_bound_with_scalar_sources(
    config: StreamConfig,
    definitions: &[SourceDefinition],
    definition_capacity: usize,
    scalar_definitions: &[ScalarSourceDefinition],
    scalar_capacity: usize,
) -> Option<(usize, usize)> {
    let (base, peak) = preparation_data_bound(config, definitions, definition_capacity)?;
    if scalar_capacity < scalar_definitions.len() {
        return None;
    }
    let mut extra = scalar_capacity
        .checked_mul(std::mem::size_of::<ScalarSourceDefinition>())?
        .checked_add(scalar_definitions.len().checked_mul(
            std::mem::size_of::<hex_engine::ScalarSourceMetadata>()
                + std::mem::size_of::<crate::ScalarSharedData>(),
        )?)?;
    if !scalar_definitions.is_empty() {
        extra = extra
            .checked_add(std::mem::size_of::<Option<ScalarJob>>())?
            .checked_add(
                config
                    .request_capacity
                    .checked_mul(std::mem::size_of::<crate::ResourcePageKey>())?,
            )?
            .checked_add(std::mem::size_of::<VecDeque<crate::ResourcePageKey>>())?;
    }
    let mut paths = definitions
        .iter()
        .try_fold(0usize, |n, d| n.checked_add(d.path.capacity()))?;
    for (index, definition) in scalar_definitions.iter().enumerate() {
        if scalar_definitions[..index]
            .iter()
            .any(|old| old.metadata().key() == definition.metadata().key())
        {
            return None;
        }
        let layout = definition.source.data_layout();
        paths = paths.checked_add(layout.path_capacity_bytes())?;
        extra = extra
            .checked_add(layout.path_capacity_bytes())?
            .checked_add(layout.captured_tempo().checked_backing_bytes()?)?;
        if !scalar_definitions[..index]
            .iter()
            .any(|old| Arc::ptr_eq(&old.projection, &definition.projection))
        {
            extra = extra
                .checked_add(std::mem::size_of::<hex_project::TempoMap>())?
                .checked_add(
                    definition
                        .projection
                        .owned_allocation_layout()
                        .checked_backing_bytes()?,
                )?;
        }
    }
    if paths > config.max_catalog_path_bytes {
        return None;
    }
    Some((base.checked_add(extra)?, peak.checked_add(extra)?))
}

pub(super) fn verified_membership(
    sources: &[Source],
    scalar_sources: &[ScalarSourceDefinition],
    granular_sources: &[StreamedSourceMetadata],
    mut footprint: CatalogFootprint,
    mut data: crate::WorkerData,
) -> Result<VerifiedCatalog, StreamFailureKind> {
    let mut members = Vec::new();
    members
        .try_reserve_exact(
            sources
                .len()
                .checked_add(granular_sources.len())
                .ok_or(StreamFailureKind::CapacityExhausted)?,
        )
        .map_err(|_| StreamFailureKind::CapacityExhausted)?;
    members.extend(
        sources
            .iter()
            .map(|source| source.definition.metadata.clone()),
    );
    members.extend_from_slice(granular_sources);
    members.sort_unstable_by_key(StreamedSourceMetadata::key);
    data.membership = crate::AllocationData::of::<StreamedSourceMetadata>(members.capacity());
    data.catalog_object = std::mem::size_of::<VerifiedCatalog>();
    let mut scalar_members = Vec::new();
    scalar_members
        .try_reserve_exact(scalar_sources.len())
        .map_err(|_| StreamFailureKind::CapacityExhausted)?;
    scalar_members.extend(
        scalar_sources
            .iter()
            .map(|source| source.metadata().clone()),
    );
    data.scalar_membership =
        crate::AllocationData::of::<hex_engine::ScalarSourceMetadata>(scalar_members.capacity());
    data.scalar_job_data = if scalar_sources.is_empty() {
        0
    } else {
        std::mem::size_of::<Option<ScalarJob>>()
    };
    let mut shared_rows = Vec::new();
    shared_rows
        .try_reserve_exact(scalar_sources.len())
        .map_err(|_| StreamFailureKind::CapacityExhausted)?;
    for (index, source) in scalar_sources.iter().enumerate() {
        let layout = source.source.data_layout();
        shared_rows.push(crate::ScalarSharedData {
            source_identity: layout.source_owner().identity(),
            projection_identity: Arc::as_ptr(&source.projection) as usize,
            projection_data_bytes: std::mem::size_of::<hex_project::TempoMap>()
                .checked_add(
                    source
                        .projection
                        .owned_allocation_layout()
                        .checked_backing_bytes()
                        .ok_or(StreamFailureKind::CapacityExhausted)?,
                )
                .ok_or(StreamFailureKind::CapacityExhausted)?,
            source_handles: 1,
            projection_handles: 1,
        });
        data.scalar_source_backings = data
            .scalar_source_backings
            .checked_add(layout.path_capacity_bytes())
            .and_then(|n| n.checked_add(layout.captured_tempo().checked_backing_bytes()?))
            .ok_or(StreamFailureKind::CapacityExhausted)?;
        footprint.catalog_path_bytes = footprint
            .catalog_path_bytes
            .checked_add(layout.path_capacity_bytes())
            .ok_or(StreamFailureKind::CapacityExhausted)?;
        if !scalar_sources[..index]
            .iter()
            .any(|old| Arc::ptr_eq(&old.projection, &source.projection))
        {
            data.scalar_projection_data = data
                .scalar_projection_data
                .checked_add(std::mem::size_of::<hex_project::TempoMap>())
                .and_then(|n| {
                    n.checked_add(
                        source
                            .projection
                            .owned_allocation_layout()
                            .checked_backing_bytes()?,
                    )
                })
                .ok_or(StreamFailureKind::CapacityExhausted)?;
            data.scalar_projection_groups += 1;
        }
    }
    data.scalar_shared_rows =
        crate::AllocationData::of::<crate::ScalarSharedData>(shared_rows.capacity());
    data.scalar_source_handles = scalar_sources.len();
    // One in-flight cursor holds one additional source and projection handle.
    data.scalar_cursor_handle_bound = if scalar_sources.is_empty() { 0 } else { 2 };
    footprint.sources += scalar_sources.len();
    Ok(VerifiedCatalog {
        scalar_sources: scalar_members,
        scalar_shared_data: shared_rows,
        data,
        footprint,
        sources: members,
    })
}

#[cfg(test)]
pub(super) fn build_catalog(
    config: &StreamConfig,
    definitions: Vec<SourceDefinition>,
    source_scratch: &mut Vec<[f32; 2]>,
    pitch_scratch_capacity: usize,
    stop: &AtomicBool,
) -> Result<(Vec<Source>, ReaderPool, CatalogFootprint, crate::WorkerData), StreamFailureKind> {
    build_catalog_with_progress(
        config,
        definitions,
        source_scratch,
        pitch_scratch_capacity,
        stop,
        || {},
    )
}

pub(super) fn build_catalog_with_progress(
    config: &StreamConfig,
    mut definitions: Vec<SourceDefinition>,
    source_scratch: &mut Vec<[f32; 2]>,
    pitch_scratch_capacity: usize,
    stop: &AtomicBool,
    mut checked: impl FnMut(),
) -> Result<(Vec<Source>, ReaderPool, CatalogFootprint, crate::WorkerData), StreamFailureKind> {
    if definitions
        .iter()
        .any(|d| d.key.pitch().is_some() || d.repitch.is_some())
        && pitch_scratch_capacity < PITCH_SCRATCH_FRAMES
    {
        return Err(StreamFailureKind::CapacityExhausted);
    }
    if definitions.len() > config.max_sources {
        return Err(StreamFailureKind::CapacityExhausted);
    }
    let window_bytes = playback_window_bytes(*config, &definitions);
    let max_open_readers = (config.max_reader_scratch_bytes / hex_media::VERIFIED_WAV_PAGE_BYTES)
        .clamp(1, MAX_OPEN_STREAM_READERS);
    let mut catalog_path_bytes = 0_usize;
    for definition in &definitions {
        catalog_path_bytes = catalog_path_bytes
            .checked_add(definition.path.as_os_str().len())
            .ok_or(StreamFailureKind::CapacityExhausted)?;
        if catalog_path_bytes > config.max_catalog_path_bytes {
            return Err(StreamFailureKind::CapacityExhausted);
        }
    }
    let mut data = crate::WorkerData {
        construction_definition_slots: crate::AllocationData::of::<SourceDefinition>(
            definitions.capacity(),
        ),
        source_scratch: crate::AllocationData::of::<[f32; 2]>(source_scratch.capacity()),
        pitch_scratch: crate::AllocationData::of::<[f32; 2]>(pitch_scratch_capacity),
        ..Default::default()
    };
    definitions.sort_unstable_by_key(|definition| definition.key);
    for pair in definitions.windows(2) {
        if pair[0].key == pair[1].key {
            return Err(StreamFailureKind::UnknownSource);
        }
    }
    let mut sources = Vec::new();
    sources
        .try_reserve_exact(definitions.len())
        .map_err(|_| StreamFailureKind::DecodeFailed)?;
    let mut reader_pool = ReaderPool::with_capacity(max_open_readers, definitions.len())?;
    let mut kernels: Vec<(u32, u32, ResampleKernel)> = Vec::new();
    // Its finite maximum is known before any reader/kernel construction; avoid
    // repeated old backing overlap while a pending Root owns this constructor.
    kernels
        .try_reserve_exact(definitions.len())
        .map_err(|_| StreamFailureKind::CapacityExhausted)?;
    let mut manifest_bytes = 0_usize;
    let mut kernel_bytes = 0_usize;
    let mut kernel_budget_reserved = definitions
        .iter()
        .try_fold(0usize, |sum, d| {
            let reservation = d.key.pitch().map_or(0, |(_, law)| {
                PitchWindow::filter_reservation_bytes(pitch_law(law))
            });
            let repitch = if let Some((_, map, law)) = &d.repitch {
                RepitchWindow::filter_reservation_bytes(*law).checked_add(map.backing_bytes()?)?
            } else {
                0
            };
            sum.checked_add(reservation)?.checked_add(repitch)
        })
        .ok_or(StreamFailureKind::CapacityExhausted)?;
    if kernel_budget_reserved > config.max_kernel_table_bytes {
        return Err(StreamFailureKind::CapacityExhausted);
    }
    for mut definition in definitions {
        if stop.load(Ordering::Acquire) {
            return Err(StreamFailureKind::Cancelled);
        }
        if definition.key != definition.metadata.key()
            || match &definition.repitch {
                Some((raw, map, law)) => {
                    raw.with_repitch(map, *law).ok().as_ref() != Some(&definition.metadata)
                }
                None => !definition.key.is_raw() && definition.key.pitch().is_none(),
            }
        {
            return Err(StreamFailureKind::UnknownSource);
        }
        let remaining_manifest = config.max_manifest_bytes.saturating_sub(manifest_bytes);
        let mut reader_limits = definition.reader_limits;
        reader_limits.max_manifest_bytes = reader_limits.max_manifest_bytes.min(remaining_manifest);
        let fingerprint = definition.metadata.fingerprint();
        let asset_index = if let Some(existing) =
            reader_pool.find_matching(&definition.path, &fingerprint, definition.reader_limits)
        {
            // Derived sources (pitched/repitched clips of the same verified
            // asset) share the underlying asset entry and open FD slot.
            let _ = definition.verified_manifest.take();
            let entry = reader_pool.asset(existing);
            let reader_manifest = entry.manifest.manifest_bytes();
            if reader_manifest > reader_limits.max_manifest_bytes {
                return Err(StreamFailureKind::CapacityExhausted);
            }
            manifest_bytes = manifest_bytes
                .checked_add(reader_manifest)
                .ok_or(StreamFailureKind::CapacityExhausted)?;
            if manifest_bytes > config.max_manifest_bytes {
                return Err(StreamFailureKind::CapacityExhausted);
            }
            if entry.source_rate != definition.metadata.source_rate()
                || entry.source_frames != definition.metadata.source_frames()
            {
                return Err(StreamFailureKind::SourceChanged);
            }
            existing
        } else {
            reader_pool.evict_if_full();
            let cancelled = || stop.load(Ordering::Acquire);
            // A caller-captured manifest avoids re-hashing a file whose length and
            // mtime are unchanged; every page served later is still digest-verified.
            // If that identity changed, re-hash in full: the fingerprint check below
            // then accepts a touched-but-identical file and refuses a changed one.
            // Move the supplied handle into the reader. A failed identity reuse
            // must not retain an unused old manifest beside the replacement reader.
            let reused = definition.verified_manifest.take().map(|manifest| {
                VerifiedWavReader::open_verified_with_cancel(
                    &definition.path,
                    reader_limits,
                    manifest,
                    cancelled,
                )
            });
            let mut reader = match reused {
                Some(Ok(reader)) => reader,
                None | Some(Err(hex_media::ImportError::SourceChanged)) => {
                    VerifiedWavReader::open_verifying_finite_with_progress(
                        &definition.path,
                        reader_limits,
                        cancelled,
                        |_, _| checked(),
                    )
                    .map_err(map_import_error)?
                }
                Some(Err(error)) => return Err(map_import_error(error)),
            };
            let reader_manifest = reader.page_manifest_bytes();
            manifest_bytes = manifest_bytes
                .checked_add(reader_manifest)
                .ok_or(StreamFailureKind::CapacityExhausted)?;
            if manifest_bytes > config.max_manifest_bytes {
                return Err(StreamFailureKind::CapacityExhausted);
            }
            if reader.sample_rate() != definition.metadata.source_rate()
                || reader.source_frames() != definition.metadata.source_frames()
                || *reader.fingerprint() != fingerprint
            {
                return Err(StreamFailureKind::SourceChanged);
            }
            if reader.encoding() == 3 && !reader.manifest().has_finite_samples() {
                validate_finite_with_progress(&mut reader, source_scratch, stop, &mut checked)?;
            }
            reader_pool.insert_open(definition.path.clone(), definition.reader_limits, reader)?
        };
        let entry = reader_pool.asset(asset_index);
        let source_rate = entry.source_rate;
        let source_frames = entry.source_frames;
        let max_window_frames = entry.max_window_frames;
        // The asset's saved conversion version selects the law; v1 media stays v1.
        let version = ResampleVersion::for_conversion(definition.metadata.conversion_version())
            .map_err(map_import_error)?;
        let kernel_index = kernels
            .iter()
            .position(|(cached_source_rate, target_rate, kernel)| {
                *cached_source_rate == source_rate
                    && *target_rate == definition.metadata.project_rate()
                    && kernel.version() == version
            });
        let kernel = if let Some(index) = kernel_index {
            kernels[index].2.clone()
        } else {
            // Reserve the same shape as preflight before constructing this
            // distinct rate/law pair. Retain the actual-capacity guard below.
            let reserved = ResampleKernel::table_reservation_bytes(
                source_rate,
                definition.metadata.project_rate(),
                version,
            )
            .map_err(map_import_error)?;
            kernel_budget_reserved = kernel_budget_reserved
                .checked_add(reserved)
                .ok_or(StreamFailureKind::CapacityExhausted)?;
            if kernel_budget_reserved > config.max_kernel_table_bytes {
                return Err(StreamFailureKind::CapacityExhausted);
            }
            let kernel = ResampleKernel::with_version(
                source_rate,
                definition.metadata.project_rate(),
                version,
            )
            .map_err(map_import_error)?;
            kernel_bytes = kernel_bytes
                .checked_add(kernel.table_payload_bytes())
                .ok_or(StreamFailureKind::CapacityExhausted)?;
            if kernel_bytes > config.max_kernel_table_bytes {
                return Err(StreamFailureKind::CapacityExhausted);
            }
            let old_capacity = kernels.capacity();
            if kernels.len() == old_capacity {
                data.construction_cache_old_backings = data
                    .construction_cache_old_backings
                    .checked_add(
                        old_capacity
                            .checked_mul(std::mem::size_of::<(u32, u32, ResampleKernel)>())
                            .ok_or(StreamFailureKind::CapacityExhausted)?,
                    )
                    .ok_or(StreamFailureKind::CapacityExhausted)?;
            }
            kernels
                .try_reserve(1)
                .map_err(|_| StreamFailureKind::DecodeFailed)?;
            kernels.push((
                source_rate,
                definition.metadata.project_rate(),
                kernel.clone(),
            ));
            kernel
        };
        let plan = ResamplePlan::with_kernel(
            kernel,
            source_frames,
            source_frames,
            definition.metadata.source_playback_frames(),
            hex_engine::STREAM_PAGE_FRAMES,
        )
        .map_err(map_import_error)?;
        if plan.output_frames() != definition.metadata.source_playback_frames() {
            return Err(StreamFailureKind::DecodeFailed);
        }
        let window_bound = max_source_window(
            source_rate,
            definition.metadata.project_rate(),
            source_frames,
            plan.kernel_support_radius(),
        )?;
        if window_bound > source_scratch.len() || window_bound > max_window_frames {
            return Err(StreamFailureKind::CapacityExhausted);
        }
        let pitch = if let Some((cents, law)) = definition.key.pitch() {
            let law = pitch_law(law);
            let pitch = PitchWindow::new(
                definition.metadata.playback_frames(),
                cents,
                law,
                &mut || stop.load(Ordering::Acquire),
            )
            .map_err(map_pitch_error)?;
            let bytes = pitch
                .filter_backing_bytes()
                .ok_or(StreamFailureKind::CapacityExhausted)?;
            if bytes > PitchWindow::filter_reservation_bytes(law) {
                return Err(StreamFailureKind::CapacityExhausted);
            }
            kernel_bytes = kernel_bytes
                .checked_add(bytes)
                .ok_or(StreamFailureKind::CapacityExhausted)?;
            data.pitch_filter_weights = data
                .pitch_filter_weights
                .checked_add(bytes)
                .ok_or(StreamFailureKind::CapacityExhausted)?;
            Some(pitch)
        } else {
            None
        };
        let repitch = if let Some((_, map, law)) = definition.repitch.take() {
            let window = RepitchWindow::new(
                definition.metadata.source_playback_frames(),
                map,
                law,
                &mut || stop.load(Ordering::Acquire),
            )
            .map_err(map_pitch_error)?;
            let filter_bytes = window
                .filter_backing_bytes()
                .ok_or(StreamFailureKind::CapacityExhausted)?;
            if filter_bytes > RepitchWindow::filter_reservation_bytes(law) {
                return Err(StreamFailureKind::CapacityExhausted);
            }
            let bytes = filter_bytes
                .checked_add(
                    window
                        .map_backing_bytes()
                        .ok_or(StreamFailureKind::CapacityExhausted)?,
                )
                .ok_or(StreamFailureKind::CapacityExhausted)?;
            kernel_bytes = kernel_bytes
                .checked_add(bytes)
                .ok_or(StreamFailureKind::CapacityExhausted)?;
            if kernel_bytes > config.max_kernel_table_bytes {
                return Err(StreamFailureKind::CapacityExhausted);
            }
            data.pitch_filter_weights = data
                .pitch_filter_weights
                .checked_add(bytes)
                .ok_or(StreamFailureKind::CapacityExhausted)?;
            Some(window)
        } else {
            None
        };
        checked();
        let playback_window = hex_storage::playback_cache::PlaybackWindow::new(
            if definition.playback_cache.is_some() {
                window_bytes
            } else {
                0
            },
        )
        .map_err(|_| StreamFailureKind::CapacityExhausted)?;
        data.playback_windows = data
            .playback_windows
            .checked_add(playback_window.backing_bytes())
            .ok_or(StreamFailureKind::CapacityExhausted)?;
        sources.push(Source {
            playback_window,
            definition,
            asset_index,
            plan,
            pitch,
            repitch,
        });
    }
    let verified_reader_scratch_bytes = reader_pool
        .assets
        .len()
        .min(max_open_readers)
        .checked_mul(hex_media::VERIFIED_WAV_PAGE_BYTES)
        .ok_or(StreamFailureKind::CapacityExhausted)?;
    if verified_reader_scratch_bytes > config.max_reader_scratch_bytes {
        return Err(StreamFailureKind::CapacityExhausted);
    }
    let scratch_bytes = source_scratch
        .capacity()
        .checked_mul(std::mem::size_of::<hex_engine::Frame>())
        .ok_or(StreamFailureKind::CapacityExhausted)?;
    data.source_slots = crate::AllocationData::of::<Source>(sources.capacity());
    data.construction_kernel_cache =
        crate::AllocationData::of::<(u32, u32, ResampleKernel)>(kernels.capacity());
    data.kernel_handles = sources.len();
    data.manifest_handles = sources.len();
    let mut kernel_coverage_known = true;
    for source in &sources {
        let Source {
            definition,
            asset_index,
            plan,
            pitch: _,
            repitch: _,
            playback_window: _,
        } = source;
        if !kernels
            .iter()
            .any(|(_, _, kernel)| plan.uses_kernel_allocation(kernel))
        {
            kernel_coverage_known = false;
        }
        let SourceDefinition {
            key: _,
            path,
            metadata: _,
            reader_limits: _,
            verified_manifest: _,
            playback_cache,
            repitch: _,
        } = definition;
        let layout = reader_pool.asset(*asset_index).data_layout;
        data.definition_paths = data
            .definition_paths
            .checked_add(path.capacity())
            .ok_or(StreamFailureKind::CapacityExhausted)?;
        data.reader_paths = data
            .reader_paths
            .checked_add(layout.path_capacity)
            .ok_or(StreamFailureKind::CapacityExhausted)?;
        if playback_cache.is_some() {
            data.manifests = data
                .manifests
                .checked_add(hex_storage::playback_cache::PlaybackCache::owner_payload_bytes())
                .ok_or(StreamFailureKind::CapacityExhausted)?;
        }
        data.manifests = data
            .manifests
            .checked_add(layout.manifest_owner_payload_bytes)
            .and_then(|bytes| {
                bytes.checked_add(
                    layout
                        .manifest_capacity
                        .checked_mul(layout.manifest_element_bytes)?,
                )
            })
            .ok_or(StreamFailureKind::CapacityExhausted)?;
    }
    for (index, (_, _, kernel)) in kernels.iter().enumerate() {
        if kernels[..index]
            .iter()
            .any(|(_, _, old)| old.shares_allocation_with(kernel))
        {
            continue;
        }
        let layout = kernel.control_data_layout();
        data.kernel_objects = data
            .kernel_objects
            .checked_add(layout.owner_payload_bytes)
            .ok_or(StreamFailureKind::CapacityExhausted)?;
        data.kernel_weights = data
            .kernel_weights
            .checked_add(
                layout
                    .weight_capacity
                    .checked_mul(layout.weight_element_bytes)
                    .ok_or(StreamFailureKind::CapacityExhausted)?,
            )
            .ok_or(StreamFailureKind::CapacityExhausted)?;
    }
    data.constructor_complete = kernel_coverage_known;
    let source_count = sources.len();
    Ok((
        sources,
        reader_pool,
        CatalogFootprint {
            granular_data_bytes: 0,
            sources: source_count,
            catalog_path_bytes,
            manifest_bytes,
            kernel_table_bytes: kernel_bytes,
            kernel_peak_bound_bytes: kernel_budget_reserved,
            verified_reader_scratch_bytes,
            source_scratch_bytes: scratch_bytes,
            pitch_scratch_bytes: data
                .pitch_scratch
                .bytes()
                .ok_or(StreamFailureKind::CapacityExhausted)?,
        },
        data,
    ))
}

fn max_source_window(
    source_rate: u32,
    target_rate: u32,
    source_frames: u64,
    support_radius: usize,
) -> Result<usize, StreamFailureKind> {
    if source_rate == target_rate {
        return usize::try_from(source_frames.min(hex_engine::STREAM_PAGE_FRAMES as u64))
            .map_err(|_| StreamFailureKind::CapacityExhausted);
    }
    let output_span = ((hex_engine::STREAM_PAGE_FRAMES - 1) as u128)
        .checked_mul(u128::from(source_rate))
        .ok_or(StreamFailureKind::CapacityExhausted)?
        .div_ceil(u128::from(target_rate));
    let radius =
        u128::try_from(support_radius).map_err(|_| StreamFailureKind::CapacityExhausted)?;
    let span = output_span
        .checked_add(
            radius
                .checked_mul(2)
                .ok_or(StreamFailureKind::CapacityExhausted)?,
        )
        .and_then(|value| value.checked_add(2))
        .ok_or(StreamFailureKind::CapacityExhausted)?;
    usize::try_from(span.min(u128::from(source_frames)))
        .map_err(|_| StreamFailureKind::CapacityExhausted)
}

pub(crate) fn validate_finite_source(
    reader: &mut VerifiedWavReader,
    scratch: &mut [[f32; 2]],
    stop: &AtomicBool,
) -> Result<(), StreamFailureKind> {
    validate_finite_with_progress(reader, scratch, stop, || {})
}

fn validate_finite_with_progress(
    reader: &mut VerifiedWavReader,
    scratch: &mut [[f32; 2]],
    stop: &AtomicBool,
    mut checked: impl FnMut(),
) -> Result<(), StreamFailureKind> {
    let limit = reader.max_window_frames().min(scratch.len()).min(16_384);
    if limit == 0 {
        return Err(StreamFailureKind::DecodeFailed);
    }
    let mut start = 0_u64;
    while start < reader.source_frames() {
        if stop.load(Ordering::Acquire) {
            return Err(StreamFailureKind::Cancelled);
        }
        let count = usize::try_from((reader.source_frames() - start).min(limit as u64))
            .map_err(|_| StreamFailureKind::DecodeFailed)?;
        reader
            .read_frames_into_with_cancel(start, &mut scratch[..count], || {
                stop.load(Ordering::Acquire)
            })
            .map_err(map_import_error)?;
        if scratch[..count]
            .iter()
            .flatten()
            .any(|sample| !sample.is_finite())
        {
            return Err(StreamFailureKind::DecodeFailed);
        }
        checked();
        start = start
            .checked_add(count as u64)
            .ok_or(StreamFailureKind::DecodeFailed)?;
    }
    Ok(())
}
