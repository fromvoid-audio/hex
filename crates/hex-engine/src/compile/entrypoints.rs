//! Public and crate-internal compilation entrypoints and audio source
//! resolvers.

use super::{builtin_native_instrument_registry, builtin_native_registry, compile_project_inner};
use crate::{Audio, Invalid, Project, StreamedSourceMetadata};
use hex_project::{Asset, AssetId};
use std::{collections::BTreeMap, sync::Arc};

/// One prepared Arrangement audio dependency. Streamed entries must come from
/// the caller's verified catalog for the requested project-open generation.
/// Asset-keyed bindings describe the original source, not derived pitch pages.
#[derive(Clone, Debug)]
pub enum PreparedAudioSource {
    Resident(Audio),
    Streamed(Arc<StreamedSourceMetadata>),
}

/// Control-only source resolver shared by full ordinary resource preparation.
/// This borrows metadata/PCM; it grants neither a page loan nor native custody.
#[derive(Clone, Copy)]
pub(crate) enum SourceBank<'a> {
    Resident(&'a BTreeMap<AssetId, Audio>),
    Mixed(&'a BTreeMap<AssetId, PreparedAudioSource>, u64),
    MixedWithPitch(
        &'a BTreeMap<AssetId, PreparedAudioSource>,
        &'a BTreeMap<crate::StreamSourceKey, Arc<StreamedSourceMetadata>>,
        u64,
    ),
}
impl<'a> SourceBank<'a> {
    pub(crate) fn resolve(
        self,
        asset: &'a Asset,
        rate: u32,
    ) -> Result<PreparedAudioSourceRef<'a>, Invalid> {
        match self {
            Self::Resident(media) => resolve_resident(asset, rate, media),
            Self::Mixed(sources, generation) => resolve_prepared(asset, rate, sources, generation),
            Self::MixedWithPitch(sources, pitched, generation) => {
                match resolve_prepared(asset, rate, sources, generation)? {
                    PreparedAudioSourceRef::Streamed(raw) => {
                        Ok(PreparedAudioSourceRef::StreamedWithPitch(raw, pitched))
                    }
                    resident => Ok(resident),
                }
            }
        }
    }
}

/// A decoded media bank is separate from editable metadata and undo history.
/// Every referenced asset must resolve with project-rate prepared PCM and the
/// persisted playback frame count. Source-rate conversion happens before compile.
/// Extra unused decoded assets are permitted.
pub fn project(
    snapshot: &hex_project::Project,
    media: &BTreeMap<AssetId, Audio>,
) -> Result<Project, Invalid> {
    let registry = builtin_native_registry()?;
    project_with_registry(snapshot, media, registry)
}

/// Borrowed control-side compilation registries, caches, and input targets.
pub(crate) struct CompileOptions<'a, 'd> {
    pub(crate) sine_table: Option<Arc<hex_devices::SineTable>>,
    pub(crate) registry: &'a hex_lattice::NativeDeviceRegistry<'d>,
    pub(crate) instrument_registry: &'a hex_lattice::NativeInstrumentRegistry<'d>,
    pub(crate) shared_contexts: Option<Arc<crate::shared_analytic::SharedAnalyticContextTable>>,
    pub(crate) preprepared_instruments:
        Option<&'a mut crate::shared_analytic::PrePreparedInstruments>,
    pub(crate) gain_envelope_validated: bool,
    pub(crate) transforms: Option<&'a crate::audio_transform::AudioTransformPreparation>,
    pub(crate) samplers:
        Option<&'a dyn crate::native_device_resources::InstrumentResourcePreparation>,
    pub(crate) native_input: Option<crate::device_automation::NativeParameterInputTarget>,
    pub(crate) external_inputs: &'a [crate::device_automation::NativeParameterInputTarget],
}

impl<'a, 'd> CompileOptions<'a, 'd> {
    pub(crate) fn new(
        registry: &'a hex_lattice::NativeDeviceRegistry<'d>,
        instrument_registry: &'a hex_lattice::NativeInstrumentRegistry<'d>,
    ) -> Self {
        Self {
            sine_table: None,
            registry,
            instrument_registry,
            shared_contexts: None,
            preprepared_instruments: None,
            gain_envelope_validated: false,
            transforms: None,
            samplers: None,
            native_input: None,
            external_inputs: &[],
        }
    }
}

pub fn project_with_registry(
    snapshot: &hex_project::Project,
    media: &BTreeMap<AssetId, Audio>,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
) -> Result<Project, Invalid> {
    let instruments = builtin_native_instrument_registry()?;
    compile_project(
        snapshot,
        |asset, project_rate| resolve_resident(asset, project_rate, media),
        None,
        CompileOptions::new(registry, instruments),
    )
    .map(|(project, _)| project)
}

/// Compile Arrangement audio and MIDI through a caller-provided analytic
/// instrument catalog. Unknown instrument slots refuse publication.
pub fn project_with_instrument_registry(
    snapshot: &hex_project::Project,
    media: &BTreeMap<AssetId, Audio>,
    instruments: &hex_lattice::NativeInstrumentRegistry<'_>,
) -> Result<Project, Invalid> {
    let effects = builtin_native_registry()?;
    compile_project(
        snapshot,
        |asset, project_rate| resolve_resident(asset, project_rate, media),
        None,
        CompileOptions::new(effects, instruments),
    )
    .map(|(project, _)| project)
}

/// Compile Arrangement playback from a mixed prepared-source map. The caller
/// supplies only streamed metadata whose fingerprint was verified by its media
/// owner; the engine performs no file or fingerprint I/O. Bindings are checked
/// against canonical project asset metadata and this nonzero runtime generation.
/// Unreferenced entries in the map are permitted.
pub fn project_with_prepared_audio_sources(
    snapshot: &hex_project::Project,
    sources: &BTreeMap<AssetId, PreparedAudioSource>,
    generation: u64,
) -> Result<Project, Invalid> {
    if generation == 0 {
        return Err(Invalid("stream source generation must be positive"));
    }
    let registry = builtin_native_registry()?;
    let instruments = builtin_native_instrument_registry()?;
    compile_project(
        snapshot,
        |asset, project_rate| resolve_prepared(asset, project_rate, sources, generation),
        None,
        CompileOptions::new(registry, instruments),
    )
    .map(|(project, _)| project)
}

/// Compile Arrangement with separately admitted full-source pitch streams.
/// The caller supplies metadata from its verified worker catalog; this does not
/// itself admit pages or establish their lifetime. Raw asset bindings remain
/// separate and are used by unpitched clips.
pub fn project_with_prepared_pitch_sources(
    snapshot: &hex_project::Project,
    sources: &BTreeMap<AssetId, PreparedAudioSource>,
    pitched: &BTreeMap<crate::StreamSourceKey, Arc<StreamedSourceMetadata>>,
    generation: u64,
) -> Result<Project, Invalid> {
    if generation == 0 {
        return Err(Invalid("stream source generation must be positive"));
    }
    let registry = builtin_native_registry()?;
    let instruments = builtin_native_instrument_registry()?;
    compile_project(
        snapshot,
        |asset, rate| SourceBank::MixedWithPitch(sources, pitched, generation).resolve(asset, rate),
        None,
        CompileOptions::new(registry, instruments),
    )
    .map(|(project, _)| project)
}

/// Compile Arrangement playback and MIDI preview from one mixed source map,
/// retaining the caller's immutable instrument table when supplied.
pub fn project_with_prepared_audio_sources_and_midi_preview_and_table(
    snapshot: &hex_project::Project,
    sources: &BTreeMap<AssetId, PreparedAudioSource>,
    generation: u64,
    sine_table: Option<Arc<hex_devices::SineTable>>,
) -> Result<(Project, crate::MidiArrangementPreview), Invalid> {
    project_with_prepared_audio_sources_and_midi_preview_and_contexts(
        snapshot, sources, generation, sine_table, None, None,
    )
}

fn project_with_prepared_audio_sources_and_midi_preview_and_contexts(
    snapshot: &hex_project::Project,
    sources: &BTreeMap<AssetId, PreparedAudioSource>,
    generation: u64,
    sine_table: Option<Arc<hex_devices::SineTable>>,
    shared_contexts: Option<Arc<crate::shared_analytic::SharedAnalyticContextTable>>,
    transforms: Option<&crate::audio_transform::AudioTransformPreparation>,
) -> Result<(Project, crate::MidiArrangementPreview), Invalid> {
    project_with_pitch_sources_and_midi_preview_and_contexts(
        snapshot,
        sources,
        &BTreeMap::new(),
        generation,
        sine_table,
        shared_contexts,
        transforms,
    )
}

fn project_with_pitch_sources_and_midi_preview_and_contexts(
    snapshot: &hex_project::Project,
    sources: &BTreeMap<AssetId, PreparedAudioSource>,
    pitched: &BTreeMap<crate::StreamSourceKey, Arc<StreamedSourceMetadata>>,
    generation: u64,
    sine_table: Option<Arc<hex_devices::SineTable>>,
    shared_contexts: Option<Arc<crate::shared_analytic::SharedAnalyticContextTable>>,
    transforms: Option<&crate::audio_transform::AudioTransformPreparation>,
) -> Result<(Project, crate::MidiArrangementPreview), Invalid> {
    let registry = builtin_native_registry()?;
    project_with_pitch_sources_and_effects(
        snapshot,
        SourceBank::MixedWithPitch(sources, pitched, generation),
        CompileOptions {
            sine_table,
            shared_contexts,
            transforms,
            ..CompileOptions::new(registry, builtin_native_instrument_registry()?)
        },
    )
}

pub(crate) fn project_with_pitch_sources_and_effects<'a>(
    snapshot: &'a hex_project::Project,
    sources: SourceBank<'a>,
    options: CompileOptions<'_, '_>,
) -> Result<(Project, crate::MidiArrangementPreview), Invalid> {
    let generation = match sources {
        SourceBank::Resident(_) => 1,
        SourceBank::Mixed(_, generation) | SourceBank::MixedWithPitch(_, _, generation) => {
            generation
        }
    };
    if generation == 0 {
        return Err(Invalid("stream source generation must be positive"));
    }
    compile_with_midi_preview_and_instruments_scoped(
        snapshot,
        |asset, project_rate| sources.resolve(asset, project_rate),
        options,
    )
    .map(|(project, preview, _)| (project, preview))
}

/// Compile playback and its bounded Arrangement MIDI preview in one control-side
/// pass. The preview is derived from the same admitted note occurrences as the
/// compiled instrument spans; painting never scans source notes.
pub fn project_with_midi_preview(
    snapshot: &hex_project::Project,
    media: &BTreeMap<AssetId, Audio>,
) -> Result<(Project, crate::MidiArrangementPreview), Invalid> {
    project_with_midi_preview_and_table(snapshot, media, None)
}

/// Compile Arrangement playback and its preview using a controller-owned table.
/// This keeps the same immutable instrument kernel available to prepared Session
/// inventory across worker revisions.
pub fn project_with_midi_preview_and_table(
    snapshot: &hex_project::Project,
    media: &BTreeMap<AssetId, Audio>,
    sine_table: Option<Arc<hex_devices::SineTable>>,
) -> Result<(Project, crate::MidiArrangementPreview), Invalid> {
    let registry = builtin_native_registry()?;
    let instruments = builtin_native_instrument_registry()?;
    project_with_midi_preview_and_table_and_instrument_registry(
        snapshot,
        media,
        sine_table,
        registry,
        instruments,
    )
}

pub(crate) fn project_with_midi_preview_and_table_and_instrument_registry(
    snapshot: &hex_project::Project,
    media: &BTreeMap<AssetId, Audio>,
    sine_table: Option<Arc<hex_devices::SineTable>>,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
    instruments: &hex_lattice::NativeInstrumentRegistry<'_>,
) -> Result<(Project, crate::MidiArrangementPreview), Invalid> {
    project_with_midi_preview_and_table_and_instrument_contexts(
        snapshot,
        media,
        sine_table,
        registry,
        instruments,
        None,
        None,
    )
}

fn project_with_midi_preview_and_table_and_instrument_contexts(
    snapshot: &hex_project::Project,
    media: &BTreeMap<AssetId, Audio>,
    sine_table: Option<Arc<hex_devices::SineTable>>,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
    instruments: &hex_lattice::NativeInstrumentRegistry<'_>,
    shared_contexts: Option<Arc<crate::shared_analytic::SharedAnalyticContextTable>>,
    transforms: Option<&crate::audio_transform::AudioTransformPreparation>,
) -> Result<(Project, crate::MidiArrangementPreview), Invalid> {
    compile_with_midi_preview_and_instruments_scoped(
        snapshot,
        |asset, project_rate| resolve_resident(asset, project_rate, media),
        CompileOptions {
            sine_table,
            shared_contexts,
            transforms,
            ..CompileOptions::new(registry, instruments)
        },
    )
    .map(|(project, preview, _)| (project, preview))
}

fn compile_with_midi_preview_and_instruments_scoped<'a>(
    snapshot: &'a hex_project::Project,
    resolver: impl FnMut(&'a Asset, u32) -> Result<PreparedAudioSourceRef<'a>, Invalid>,
    options: CompileOptions<'_, '_>,
) -> Result<
    (
        Project,
        crate::MidiArrangementPreview,
        super::PreparedSourceInstruments,
    ),
    Invalid,
> {
    let mut previews = Vec::new();
    let clip_count = snapshot
        .tracks()
        .iter()
        .map(|track| track.midi_clips().len())
        .try_fold(0_usize, |total, count| {
            total
                .checked_add(count)
                .ok_or(Invalid("midi preview clip count overflow"))
        })?;
    previews
        .try_reserve_exact(clip_count)
        .map_err(|_| Invalid("could not reserve midi preview index"))?;
    let (project, mut compiled_previews, source_instruments) =
        compile_project_scoped(snapshot, resolver, Some(&mut previews), options)?;
    compiled_previews.sort_unstable_by_key(|clip| clip.clip_id);
    Ok((
        project,
        crate::MidiArrangementPreview::from_sorted_clips(compiled_previews),
        source_instruments,
    ))
}

fn compile_project<'a>(
    snapshot: &'a hex_project::Project,
    resolve_source: impl FnMut(&'a Asset, u32) -> Result<PreparedAudioSourceRef<'a>, Invalid>,
    previews: Option<&mut Vec<crate::MidiClipPreview>>,
    options: CompileOptions<'_, '_>,
) -> Result<(Project, Vec<crate::MidiClipPreview>), Invalid> {
    compile_project_scoped(snapshot, resolve_source, previews, options)
        .map(|(project, previews, _)| (project, previews))
}

fn compile_project_scoped<'a>(
    snapshot: &'a hex_project::Project,
    resolve_source: impl FnMut(&'a Asset, u32) -> Result<PreparedAudioSourceRef<'a>, Invalid>,
    previews: Option<&mut Vec<crate::MidiClipPreview>>,
    options: CompileOptions<'_, '_>,
) -> Result<
    (
        Project,
        Vec<crate::MidiClipPreview>,
        super::PreparedSourceInstruments,
    ),
    Invalid,
> {
    let fallback = crate::audio_transform::AudioTransformPreparation::default();
    let transforms = options.transforms.unwrap_or(&fallback);
    transforms.compile_transaction(|| {
        compile_project_inner(snapshot, resolve_source, previews, options, transforms)
    })
}

#[derive(Clone, Copy)]
pub(crate) enum PreparedAudioSourceRef<'a> {
    Resident(&'a Audio),
    Streamed(&'a Arc<StreamedSourceMetadata>),
    StreamedWithPitch(
        &'a Arc<StreamedSourceMetadata>,
        &'a BTreeMap<crate::StreamSourceKey, Arc<StreamedSourceMetadata>>,
    ),
}

pub(crate) fn resolve_resident<'a>(
    asset: &'a Asset,
    project_rate: u32,
    resident_media: &'a BTreeMap<AssetId, Audio>,
) -> Result<PreparedAudioSourceRef<'a>, Invalid> {
    let audio = resident_media
        .get(&asset.id())
        .ok_or(Invalid("decoded media missing"))?;
    validate_resident(asset, project_rate, audio)?;
    Ok(PreparedAudioSourceRef::Resident(audio))
}

pub(crate) fn resolve_prepared<'a>(
    asset: &'a Asset,
    project_rate: u32,
    sources: &'a BTreeMap<AssetId, PreparedAudioSource>,
    generation: u64,
) -> Result<PreparedAudioSourceRef<'a>, Invalid> {
    match sources
        .get(&asset.id())
        .ok_or(Invalid("decoded media missing"))?
    {
        PreparedAudioSource::Resident(audio) => {
            validate_resident(asset, project_rate, audio)?;
            Ok(PreparedAudioSourceRef::Resident(audio))
        }
        PreparedAudioSource::Streamed(source) => {
            if !source.key().is_raw()
                || source.key().generation() != generation
                || source.key().asset() != asset.id()
                || source.source_rate() != asset.source_sample_rate()
                || source.source_frames() != asset.source_frames()
                || source.project_rate() != project_rate
                || source.playback_frames() != asset.playback_frames()
                || source.conversion_version() != asset.conversion_version()
            {
                return Err(Invalid("streamed media metadata differs from project"));
            }
            Ok(PreparedAudioSourceRef::Streamed(source))
        }
    }
}

fn validate_resident(asset: &Asset, project_rate: u32, audio: &Audio) -> Result<(), Invalid> {
    if audio.sample_rate() != project_rate || audio.frames().len() as u64 != asset.playback_frames()
    {
        return Err(Invalid("decoded media metadata differs from project"));
    }
    Ok(())
}

#[cfg(test)]
pub(crate) fn project_with_source_bank<'a>(
    snapshot: &'a hex_project::Project,
    sources: SourceBank<'a>,
    options: CompileOptions<'_, '_>,
) -> Result<(Project, crate::MidiArrangementPreview), Invalid> {
    compile_with_midi_preview_and_instruments_scoped(
        snapshot,
        |asset, rate| sources.resolve(asset, rate),
        options,
    )
    .map(|(project, preview, _)| (project, preview))
}

pub(crate) fn project_with_source_bank_and_instruments<'a>(
    snapshot: &'a hex_project::Project,
    sources: SourceBank<'a>,
    options: CompileOptions<'_, '_>,
) -> Result<
    (
        Project,
        crate::MidiArrangementPreview,
        super::PreparedSourceInstruments,
    ),
    Invalid,
> {
    compile_with_midi_preview_and_instruments_scoped(
        snapshot,
        |asset, rate| sources.resolve(asset, rate),
        options,
    )
}
