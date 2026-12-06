//! Preparation memory-bound accounting and verified catalog membership construction.

use super::super::scalar::ScalarJob;
use super::{PITCH_SCRATCH_FRAMES, Source, pitch_law};
use crate::endpoint::PageBuffer;
use crate::types::{
    CatalogFootprint, ScalarSourceDefinition, SourceDefinition, StreamConfig, StreamFailure,
    StreamFailureKind, VerifiedCatalog,
};
use hex_engine::StreamedSourceMetadata;
use hex_media::{ResampleKernel, ResampleVersion};
use hex_warp::{PitchWindow, RepitchWindow};
use std::{collections::VecDeque, sync::Arc};

pub(super) fn playback_window_bytes(
    config: StreamConfig,
    definitions: &[SourceDefinition],
) -> usize {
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

pub(in crate::worker) fn verified_membership(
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
