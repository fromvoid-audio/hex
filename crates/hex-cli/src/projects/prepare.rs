//! Project loading, streamed/resident timeline source preparation, native
//! device resource admission, and [`PreparedRevision`] compilation for `hex-cli`.

use super::pages::{CliExportPages, CliStreamSource};
use super::paths::{
    STREAM_MAX_SOURCE_FRAMES, project_base_dir, resolve_asset_path, stream_reader_limits,
};
use hex_engine::{
    AudioStorageLedgerReservation, OwnedAudioSource, PreparedRevision, STREAM_PAGE_FRAMES,
    StreamSourceKey, StreamedSourceMetadata,
    audio_transform::AudioTransformPreparation,
    compile::PreparedAudioSource,
    native_device_resources::{PreparedDeviceResources, ResidentDeviceAssets},
};
use hex_media::{
    Limits, ResampleKernel, ResampleLimits, ResamplePlan, ResampleVersion, VerifiedWavReader,
    decode_audio_file, resample_with_version,
};
use hex_project::{AssetId, Project};
use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    io,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

/// Bounded limits for resident device assets (e.g. Sampler) and transformed clips.
const MAX_RESIDENT_MEDIA_FILE_BYTES: usize = 256 * 1024 * 1024;
const MAX_RESIDENT_DECODED_FRAMES: u64 = 32_000_000;
const DEVICE_RESOURCE_METADATA_BYTES: usize = 16 * 1024 * 1024;
const DEVICE_RESOURCE_LEDGER_BYTES: usize = 512 * 1024 * 1024;

const STREAM_GENERATION: u64 = 1;

pub(super) struct PreparedCliProject {
    pub(super) project: Project,
    pub(super) revision: Arc<PreparedRevision>,
    _resident_device_assets: ResidentDeviceAssets,
    pub(super) device_resources: PreparedDeviceResources,
    pub(super) pages: CliExportPages,
}

pub(super) fn load_and_prepare_project(
    input: &Path,
    cancel: &AtomicBool,
) -> Result<PreparedCliProject, Box<dyn Error>> {
    if cancel.load(Ordering::Acquire) {
        return Err(Box::new(hex_export::ExportError::Cancelled));
    }
    let project = hex_storage::load(input)?;
    let project = hex_engine::eq8_conversion::project_with_eq(&project)?
        .map_or(project, |(converted, _)| converted);
    let project = match hex_engine::removed_devices::project_without_removed(&project)? {
        Some((remaining, removed)) => {
            eprintln!(
                "{} removed from {} · no longer part of hex",
                removed.names.join(", "),
                removed.tracks.join(", ")
            );
            remaining
        }
        None => project,
    };
    let project = project.with_parameter_reader(hex_engine::read_offset_parameter)?;
    let project_dir = project_base_dir(input);

    // 1. Collect timeline audio assets and note which ones require resident
    // transforms (warp/pitch) vs. ordinary verified streaming.
    let mut timeline_assets = BTreeSet::new();
    let mut transformed_assets = BTreeSet::new();
    for track in project.tracks() {
        if let Some(frozen) = track.frozen() {
            timeline_assets.insert(frozen.asset);
        }
    }
    for clip in project
        .tracks()
        .iter()
        .flat_map(|t| t.clips())
        .chain(project.session_audio_placements())
    {
        let clip_assets = clip.referenced_assets();
        let needs_resident =
            hex_engine::audio_transform::AudioTransformPreparation::clip_requires_resident_source(
                clip,
            );
        for asset_id in clip_assets {
            timeline_assets.insert(asset_id);
            if needs_resident {
                transformed_assets.insert(asset_id);
            }
        }
    }
    for cell in project.session_cells() {
        if let hex_project::SessionCellContent::Audio(clip) = cell.content()
            && clip.placement().is_none()
        {
            timeline_assets.insert(clip.asset());
        }
    }

    // 2. Collect device-referenced audio assets (e.g. Sampler instruments).
    let mut device_asset_ids = BTreeSet::new();
    for device in project.devices() {
        for state in device.authored_states() {
            for reference in state.asset_references() {
                let raw_id = reference.asset.value();
                let found = project
                    .assets()
                    .find(|asset| asset.id().value() == raw_id)
                    .ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            "device-referenced media asset is missing from project",
                        )
                    })?;
                device_asset_ids.insert(found.id());
            }
        }
    }

    // 3. Prepare timeline sources: stream ordinary clips via VerifiedWavReader
    // + CliExportPages (no 8M-frame resident cap), and keep transformed clips resident.
    let mut prepared_sources: BTreeMap<AssetId, PreparedAudioSource> = BTreeMap::new();
    let mut stream_sources: Vec<CliStreamSource> = Vec::new();
    let mut resident_frames = 0_u64;

    for asset_id in timeline_assets {
        if cancel.load(Ordering::Acquire) {
            return Err(Box::new(hex_export::ExportError::Cancelled));
        }
        let asset = project.asset(asset_id).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "project media reference is missing",
            )
        })?;
        let source_path = resolve_asset_path(project_dir, asset.path());

        if transformed_assets.contains(&asset_id) {
            let remaining = MAX_RESIDENT_DECODED_FRAMES
                .checked_sub(resident_frames)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "transformed media exceeds decode limit",
                    )
                })?;
            let media = decode_audio_file(
                &source_path,
                Limits::new(
                    MAX_RESIDENT_MEDIA_FILE_BYTES,
                    MAX_RESIDENT_DECODED_FRAMES as usize,
                ),
            )?;
            let media_frames = u64::try_from(media.frames())?;
            if media.sample_rate() != asset.source_sample_rate()
                || media_frames != asset.source_frames()
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "referenced media rate or frame count differs from project metadata",
                )
                .into());
            }
            let prepared = resample_with_version(
                media.audio(),
                project.sample_rate(),
                ResampleLimits {
                    max_source_frames: MAX_RESIDENT_DECODED_FRAMES as usize,
                    max_output_frames: usize::try_from(remaining)?,
                },
                ResampleVersion::for_conversion(asset.conversion_version())?,
            )?;
            let playback_frames = u64::try_from(prepared.frames().len())?;
            if playback_frames != asset.playback_frames() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "prepared media length differs from project metadata",
                )
                .into());
            }
            resident_frames = resident_frames
                .checked_add(playback_frames)
                .filter(|total| *total <= MAX_RESIDENT_DECODED_FRAMES)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "transformed media exceeds decode limit",
                    )
                })?;
            prepared_sources.insert(asset_id, PreparedAudioSource::Resident(prepared));
        } else {
            let reader = VerifiedWavReader::open(&source_path, stream_reader_limits())?;
            if reader.sample_rate() != asset.source_sample_rate()
                || reader.source_frames() != asset.source_frames()
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "referenced media rate or frame count differs from project metadata",
                )
                .into());
            }
            let key = StreamSourceKey::new(STREAM_GENERATION, asset_id);
            let metadata = StreamedSourceMetadata::new(
                key,
                asset.source_sample_rate(),
                project.sample_rate(),
                asset.source_frames(),
                asset.playback_frames(),
                asset.conversion_version(),
                *reader.manifest().fingerprint(),
            )?;
            let plan = if asset.source_sample_rate() != project.sample_rate() {
                let version = ResampleVersion::for_conversion(asset.conversion_version())?;
                let kernel = ResampleKernel::with_version(
                    asset.source_sample_rate(),
                    project.sample_rate(),
                    version,
                )?;
                let plan = ResamplePlan::with_kernel(
                    kernel,
                    asset.source_frames(),
                    STREAM_MAX_SOURCE_FRAMES,
                    STREAM_MAX_SOURCE_FRAMES,
                    STREAM_PAGE_FRAMES,
                )?;
                if plan.output_frames() != asset.playback_frames() {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "prepared media length differs from project metadata",
                    )
                    .into());
                }
                Some(plan)
            } else {
                None
            };
            prepared_sources.insert(asset_id, PreparedAudioSource::Streamed(Arc::new(metadata)));
            stream_sources.push(CliStreamSource {
                key,
                reader,
                plan,
                playback_frames: asset.playback_frames(),
                source_scratch: Vec::new(),
            });
        }
    }

    // 4. Decode and admit device-referenced audio assets into ResidentDeviceAssets
    // and prepare PreparedDeviceResources for Sampler and other native devices.
    let mut resident_device_assets = ResidentDeviceAssets::default();
    let mut total_device_scan_frames = 0_u64;
    if !device_asset_ids.is_empty() {
        let mut owned_sources = Vec::with_capacity(device_asset_ids.len());
        for asset_id in device_asset_ids {
            if cancel.load(Ordering::Acquire) {
                return Err(Box::new(hex_export::ExportError::Cancelled));
            }
            let asset = project.asset(asset_id).ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "device-referenced media asset is missing from project",
                )
            })?;
            let source_path = resolve_asset_path(project_dir, asset.path());
            let media = decode_audio_file(
                &source_path,
                Limits::new(
                    MAX_RESIDENT_MEDIA_FILE_BYTES,
                    MAX_RESIDENT_DECODED_FRAMES as usize,
                ),
            )?;
            let media_frames = u64::try_from(media.frames())?;
            if media.sample_rate() != asset.source_sample_rate()
                || media_frames != asset.source_frames()
            {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "device-referenced media rate or frame count differs from project metadata",
                )
                .into());
            }
            total_device_scan_frames = total_device_scan_frames
                .checked_add(media_frames)
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        "device media scan frames overflow",
                    )
                })?;
            let owned = OwnedAudioSource::try_resident(
                media.sample_rate(),
                media.audio().frames().to_vec(),
            )
            .map_err(|refused| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("could not stage device asset: {:?}", refused.reason),
                )
            })?;
            owned_sources.push((asset_id, owned));
        }
        let reservation = AudioStorageLedgerReservation {
            data_rows: 1024,
            handle_rows: 512,
            root_rows: 256,
            max_retained_bytes: DEVICE_RESOURCE_LEDGER_BYTES,
            max_construction_peak_bytes: DEVICE_RESOURCE_LEDGER_BYTES,
        };
        resident_device_assets
            .insert_many_checked_on_control(
                owned_sources.into_iter(),
                0,
                reservation,
                total_device_scan_frames.max(1),
                cancel,
                |_| Ok::<_, hex_engine::native_device_resources::ResourcePreparationError>(()),
            )
            .map_err(|err| {
                if cancel.load(Ordering::Acquire) {
                    Box::new(hex_export::ExportError::Cancelled) as Box<dyn Error>
                } else {
                    io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!("could not admit device-referenced media assets: {err:?}"),
                    )
                    .into()
                }
            })?;
    }

    let device_resources = PreparedDeviceResources::prepare_on_control(
        &resident_device_assets,
        &project,
        DEVICE_RESOURCE_METADATA_BYTES,
        cancel,
    )
    .map_err(|err| {
        if cancel.load(Ordering::Acquire) {
            Box::new(hex_export::ExportError::Cancelled) as Box<dyn Error>
        } else {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("could not prepare device resources: {err:?}"),
            )
            .into()
        }
    })?;

    // Compiler preparation scans each device's referenced sources across
    // shared-analytic, Arrangement, and Session passes (2x frames per pass).
    let device_reference_count = project
        .devices()
        .flat_map(|device| device.authored_states())
        .map(|state| state.asset_references().len() as u64)
        .sum::<u64>()
        .max(1);
    let compiler_scan_frames = total_device_scan_frames
        .saturating_mul(device_reference_count)
        .saturating_mul(8);
    let transforms = AudioTransformPreparation::default();
    let revision = Arc::new(
        PreparedRevision::prepare_with_prepared_audio_sources_and_device_resources(
            &project,
            &prepared_sources,
            STREAM_GENERATION,
            hex_engine::PreparedDeviceResourcesInputs {
                sine_table: Arc::new(hex_devices::SineTable::new()),
                previous_session: None,
                transforms: &transforms,
                resources: &device_resources,
                max_scan_frames: compiler_scan_frames,
                cancel,
            },
        )
        .map_err(|err| {
            if cancel.load(Ordering::Acquire) {
                Box::new(hex_export::ExportError::Cancelled) as Box<dyn Error>
            } else {
                Box::new(err) as Box<dyn Error>
            }
        })?,
    );

    Ok(PreparedCliProject {
        project,
        revision,
        _resident_device_assets: resident_device_assets,
        device_resources,
        pages: CliExportPages::new(stream_sources),
    })
}
