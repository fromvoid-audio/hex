//! # Purpose
//! Own canonical editing state, retained media, bounded workers and prepare-before-commit
//! coordination.
//!
//! # Dependencies
//! Uses hex-project, hex-engine, hex-media, hex-storage, hex-export, hex-preferences,
//! hex-tuning and neutral hex-lattice-contract. Uses hex-plugin-state's pure codec for captured
//! save envelope validation; native runtime/ABI custody remains outside this crate.
//!
//! # Does not own
//! Does not own GPUI, CPAL, page endpoints or callback DSP. Typed requests carry captured
//! identity; successful canonical preparation is distinct from actual native publication and
//! acknowledgment.
pub mod automation_pass;
pub mod capture_automation;
mod capture_history;
pub mod capture_midi;
pub mod gain_recording;
mod midi_overdub;
pub mod midi_recording;
pub mod session_performance;
pub mod showcase;

use hex_engine::{Audio, Project as PlaybackProject};
use hex_media::{
    DecodedAudio, ImportError as MediaInvalid, ResampleLimits,
    waveform::{self, Waveform},
};
use hex_project::{
    AssetId, Command, Created, Editor, Invalid as ProjectInvalid, MAX_ASSETS, Project,
    imported_clip_name,
};
use std::{
    collections::{BTreeMap, HashMap},
    error::Error,
    fmt, mem,
    path::PathBuf,
    sync::Arc,
};

mod arrangement_bounce;
mod bounce_path;
pub use arrangement_bounce::{StreamedBounceRequest, StreamedBouncer};
pub mod arrangement_seek;
mod audio_sources;
pub mod bounded_worker;
mod clip_conversion;
mod native_assets;
mod source_overview;
#[cfg(feature = "source-overview-test-support")]
pub use source_overview::test_support as source_overview_test_support;
pub use source_overview::{OriginalSourceOverview, OriginalSourceOverviews, SourceOverviewUsage};
mod media_relink;
mod resident_pcm;
pub use native_assets::ResidentNativeReservation;
mod verified_import;
use audio_sources::MediaBank;
pub use audio_sources::{
    AudioSourceBinding, DocumentAudioMode, MAX_STREAMED_FILE_BYTES, MAX_STREAMED_SOURCE_FRAMES,
    MAX_WAVEFORM_DETAIL_WINDOW_FRAMES, SourcePlanReservation, VerifiedAudioFile,
    WaveformDetailBinding, WaveformDetailIdentity,
};
mod comparison_transition;
mod device_comparison;
pub mod device_gesture;
mod device_snapshot;
pub mod drum_rack_drop;
mod export_error;
pub mod export_recovery;
pub mod matched_audition;
pub use export_recovery::{ExportRecoveryJournal, ExportRecoveryKind, ExportRecoveryNotice};
pub use hex_storage::factory_library;
pub mod import_batch;
pub mod import_batch_decode;
mod import_reuse;
pub mod package_ingress;
mod recovered_source;
pub mod remove_silence;
mod resident_import;
pub use recovered_source::{RecoveredSource, RecoverySourceError, recover_wav_to_new_source};
pub mod service;
mod session_commands;
mod session_constructors;
mod session_import;
mod session_prepare;
pub mod tuning_gesture;
mod vst3_presets;
pub use hex_media::waveform::{
    Overrange as CachedOverrange, Peak as CachedPeak, Waveform as CachedWaveform,
};
pub(crate) use session_prepare::{
    prepare_transition_with_waveforms, prepare_with_waveforms, prepare_with_waveforms_using,
    tuning_prepared_transition,
};

#[derive(Debug)]
pub enum SessionError {
    Invalid(&'static str),
    Project(ProjectInvalid),
    Media(MediaInvalid),
    Engine(hex_engine::Invalid),
    Allocation,
    NativeAudio(String),
    /// Resident publication refused before committing because a native source was unavailable.
    NativeSourceUnavailable(String),
    /// Exact hosted source loss, never a retained preview or restoration ACK.
    PluginSourceLost(String),
    /// A recorded terminal failed after its original SDK/final-output release
    /// or its confirmed unchanged terminal (no point was admitted). The caller
    /// must observe that exact terminal before returning this error. The
    /// source remains available; the completed preview cannot be retained.
    PluginRecordingReleased(String),
    NativeResource(hex_engine::native_device_resources::ResourcePreparationError),
    DeviceAssetClipUnsupported(AssetId),
}

impl fmt::Display for SessionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(message) => f.write_str(message),
            Self::NativeAudio(message) | Self::NativeSourceUnavailable(message) => {
                f.write_str(message)
            }
            Self::PluginSourceLost(message) => f.write_str(message),
            Self::PluginRecordingReleased(message) => f.write_str(message),
            Self::Project(error) => write!(f, "project edit failed: {error}"),
            Self::Media(error) => write!(f, "media preparation failed: {error}"),
            Self::Engine(error) => write!(f, "playback compile failed: {error}"),
            Self::NativeResource(reason) => write!(
                f,
                "native source admission refused: {}",
                format!("{reason:?}").to_lowercase()
            ),
            Self::DeviceAssetClipUnsupported(_) => {
                f.write_str("device-only source needs an accounted clip derivative")
            }
            Self::Allocation => f.write_str("could not reserve session media memory"),
        }
    }
}

impl Error for SessionError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        match self {
            Self::Project(error) => Some(error),
            Self::Media(error) => Some(error),
            Self::Engine(error) => Some(error),
            Self::Invalid(_)
            | Self::NativeAudio(_)
            | Self::NativeSourceUnavailable(_)
            | Self::PluginSourceLost(_)
            | Self::PluginRecordingReleased(_)
            | Self::Allocation
            | Self::NativeResource(_)
            | Self::DeviceAssetClipUnsupported(_) => None,
        }
    }
}

impl From<ProjectInvalid> for SessionError {
    fn from(error: ProjectInvalid) -> Self {
        Self::Project(error)
    }
}

impl From<hex_engine::Invalid> for SessionError {
    fn from(error: hex_engine::Invalid) -> Self {
        Self::Engine(error)
    }
}
impl From<MediaInvalid> for SessionError {
    fn from(error: MediaInvalid) -> Self {
        Self::Media(error)
    }
}

/// A validated WAV with its UI summary prepared before it enters session state.
pub struct PreparedImport {
    path: PathBuf,
    source_sample_rate: u32,
    source_frames: u64,
    conversion_version: u32,
    source_audio: Audio,
    audio: Audio,
    waveform: Arc<Waveform>,
    /// Identity of the decoded file, used by `import_reuse` to match re-imports.
    file_identity: Option<hex_media::SourceFileIdentity>,
}

impl PreparedImport {
    /// Prepare an identity import away from the UI and audio callback.
    pub fn new(decoded: DecodedAudio) -> Result<Self, SessionError> {
        let rate = decoded.sample_rate();
        let frames = decoded.frames();
        Self::at_rate(
            decoded,
            rate,
            ResampleLimits {
                max_source_frames: frames,
                max_output_frames: frames,
            },
        )
    }

    /// Convert and summarize a new import before committing any canonical
    /// state. Bounds are checked before allocating converted PCM; original
    /// source metadata stays intact. New imports use
    /// [`hex_project::import_conversion_version`].
    pub fn at_rate(
        decoded: DecodedAudio,
        project_rate: u32,
        limits: ResampleLimits,
    ) -> Result<Self, SessionError> {
        let version = hex_project::import_conversion_version(decoded.sample_rate(), project_rate);
        Self::for_conversion(decoded, project_rate, limits, version)
    }

    /// Reproduce an existing asset's derived audio with its saved conversion
    /// law, so reopened, recovered and relinked media render exactly as saved.
    /// Unknown versions and versions inconsistent with the rates refuse.
    pub fn for_conversion(
        decoded: DecodedAudio,
        project_rate: u32,
        limits: ResampleLimits,
        conversion_version: u32,
    ) -> Result<Self, SessionError> {
        Self::convert(
            decoded,
            project_rate,
            limits,
            conversion_version,
            &std::sync::atomic::AtomicBool::new(false),
            |_, _| {},
        )
    }

    fn convert(
        decoded: DecodedAudio,
        project_rate: u32,
        limits: ResampleLimits,
        conversion_version: u32,
        cancel: &std::sync::atomic::AtomicBool,
        progress: impl FnMut(usize, usize),
    ) -> Result<Self, SessionError> {
        let source_sample_rate = decoded.sample_rate();
        let source_frames = u64::try_from(decoded.frames())
            .map_err(|_| SessionError::Invalid("source frame count exceeds project range"))?;
        if (source_sample_rate == project_rate)
            != (conversion_version == hex_project::IDENTITY_CONVERSION)
        {
            return Err(SessionError::Invalid(
                "media conversion version differs from its sample rates",
            ));
        }
        let version = hex_media::ResampleVersion::for_conversion(conversion_version)?;
        let audio = hex_media::resample_with_progress(
            decoded.audio(),
            project_rate,
            limits,
            version,
            cancel,
            progress,
        )?;
        let waveform = Arc::new(waveform::summarize_cancellable(
            &audio,
            waveform::MAX_BINS,
            cancel,
        )?);
        Ok(Self {
            file_identity: decoded.file_identity(),
            path: decoded.path().to_path_buf(),
            source_sample_rate,
            source_frames,
            conversion_version,
            source_audio: decoded.into_audio(),
            audio,
            waveform,
        })
    }

    pub fn waveform(&self) -> &Waveform {
        &self.waveform
    }
}

/// Keep the filename on the clip. For a new track omit padded library
/// indices, preserving model numbers, note names and unpadded tempo values.
fn sample_track_name(project: &Project, path: Option<&std::path::Path>) -> String {
    let Some(stem) = path.and_then(hex_project::audio_file_stem) else {
        return project.next_default_track_name(0);
    };
    let separator = [' ', '_', '-'];
    let index = |part: &str| {
        part.len() >= 2 && part.starts_with('0') && part.bytes().all(|b| b.is_ascii_digit())
    };
    let mut name = stem.as_str();
    if let Some((prefix, rest)) = name.split_once(separator)
        && index(prefix)
    {
        name = rest.trim_start_matches(separator);
    }
    if let Some((rest, suffix)) = name.rsplit_once([' ', '_'])
        && index(suffix)
    {
        name = rest.trim_end_matches(separator);
    }
    let label = name
        .split('_')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    if label.trim().is_empty() { stem } else { label }
}

struct ResidentAsset {
    source_audio: Audio,
    audio: Audio,
    waveform: Arc<Waveform>,
    frames: u64,
    /// Identity of the decoded file, when known; in memory only, never saved.
    file_identity: Option<hex_media::SourceFileIdentity>,
}

#[derive(Clone, Copy)]
struct ResidentImportAccounting {
    total_frames: u64,
    total_waveform_bins: usize,
    total_waveform_bytes: usize,
}

/// Canonical project controller plus retained, bounded decoded assets.
pub struct Session {
    editor: Editor,
    audio_transforms: hex_engine::audio_transform::AudioTransformPreparation,
    audio_clip_waveforms:
        std::cell::RefCell<BTreeMap<hex_project::ClipId, service::AudioClipWaveform>>,
    shutdown: Arc<std::sync::atomic::AtomicBool>,
    wake_signal: Arc<service::WakeSignal>,
    sine_table: Arc<hex_devices::SineTable>,
    media: HashMap<AssetId, ResidentAsset>,
    native_assets: hex_engine::native_device_resources::ResidentDeviceAssets,
    native_reservation: Option<ResidentNativeReservation>,
    overview_budget: source_overview::OverviewBudget,
    source_overviews: OriginalSourceOverviews,
    verified_sources: BTreeMap<AssetId, VerifiedAudioFile>,
    group_window_cache: Arc<std::sync::Mutex<audio_sources::group_windows::GroupWindowCache>>,
    semantic_source_epoch: u64,
    // One detached Finder read or result may hold this document's working allowance.
    finder_read_busy: Arc<std::sync::atomic::AtomicBool>,
    audio_mode: DocumentAudioMode,
    source_reservation: Option<SourcePlanReservation>,
    resident_frames: u64,
    max_resident_frames: u64,
    resident_waveform_bins: usize,
    resident_waveform_bytes: usize,
    automation_record_tracks: Vec<hex_project::TrackId>,
}

/// Public and private editing paths share the same media-custody boundary.
/// These commands require an owned prepared import/bounce transaction instead.
fn validate_command_media(command: &Command) -> Result<(), SessionError> {
    use hex_project::{ClipCommand, DeviceCommand, TrackCommand};
    let requires_prepared_import = match command
        .unwrap_locked()
        .unwrap_auto_group_color()
        .unwrap_locked()
    {
        Command::Clip(clip) => matches!(
            clip.as_ref(),
            ClipCommand::AddAsset { .. }
                | ClipCommand::ImportAudioClipReplacement { .. }
                | ClipCommand::ImportAudioTrack { .. }
                | ClipCommand::ImportPreparedAudioTrack { .. }
                | ClipCommand::ImportPreparedAudioTrackAt { .. }
                | ClipCommand::ImportPreparedAudioClip { .. }
                | ClipCommand::ImportPreparedAudioClipWithOverwrite { .. }
                | ClipCommand::ImportPreparedSessionAudioClip { .. }
                | ClipCommand::CommitArrangementBounce { .. }
                | ClipCommand::ConvertMidiClipToAudio { .. }
        ),
        Command::Device(device) => matches!(
            device.as_ref(),
            DeviceCommand::ImportDeviceAsset { .. }
                | DeviceCommand::ImportDeviceAssetIntoNewInstrument { .. }
                | DeviceCommand::ImportDeviceAssetReplacingInstrument { .. }
                | DeviceCommand::ImportDeviceAssetForDeviceState { .. }
        ),
        Command::Track(track) => matches!(track.as_ref(), TrackCommand::FreezeTrack { .. }),
        Command::Midi(_) | Command::Section(_) | Command::Routing(_) | Command::Automation(_) => {
            false
        }
    };
    if requires_prepared_import {
        return Err(SessionError::Invalid(
            "audio media must be committed through a prepared import",
        ));
    }
    Ok(())
}

impl Session {
    /// Read-only worker-prepared summaries. A borrow conflict reports an error;
    /// it never replaces canonical metadata or the currently accepted audio.
    pub fn audio_clip_waveforms(
        &self,
    ) -> Result<BTreeMap<hex_project::ClipId, service::AudioClipWaveform>, SessionError> {
        self.audio_clip_waveforms
            .try_borrow()
            .map(|views| views.clone())
            .map_err(|_| SessionError::Invalid("audio waveform state is already borrowed"))
    }

    pub fn project(&self) -> &Project {
        self.editor.project()
    }

    pub(crate) fn automation_record_tracks(&self) -> &[hex_project::TrackId] {
        &self.automation_record_tracks
    }

    pub(crate) fn set_automation_record_tracks(
        &mut self,
        mut tracks: Vec<hex_project::TrackId>,
    ) -> bool {
        let project = self.editor.project();
        tracks.retain(|track| project.track(*track).is_some());
        tracks.sort_unstable();
        tracks.dedup();
        if self.automation_record_tracks == tracks {
            return false;
        }
        self.automation_record_tracks = tracks;
        true
    }

    /// A captured import or relink commonly retains the current immutable project.
    fn matches_captured_project(&self, expected: &Project) -> bool {
        let current = self.project();
        std::ptr::eq(current, expected) || current == expected
    }

    /// Immutable shared handle to the current canonical project without deep cloning.
    pub fn project_arc(&self) -> Arc<Project> {
        self.editor.project_arc()
    }

    /// Validate and stage one preview command without constructing a throwaway
    /// `Editor` or cloning `Project` on no-ops.
    pub(crate) fn stage_preview(&self, command: Command) -> Result<Arc<Project>, SessionError> {
        self.editor.stage_preview(command).map_err(Into::into)
    }

    /// Compare the current canonical project against a captured `before` handle,
    /// using an `O(1)` `Arc::ptr_eq` fast path before falling back to value equality.
    pub(crate) fn project_changed_since(&self, before: &Arc<Project>) -> bool {
        let after = self.project_arc();
        !Arc::ptr_eq(before, &after) && *after != **before
    }

    /// Monotonic history revision incremented on every committed edit, undo, or redo.
    pub fn history_revision(&self) -> u64 {
        self.editor.history_revision()
    }

    /// Resolve a canonical device's class from its actual owning slot. UI
    /// requests carry stable IDs, never authority to select a registry.
    pub(crate) fn native_device_class(
        &self,
        device: hex_project::DeviceId,
    ) -> Result<hex_engine::NativeDeviceClass, SessionError> {
        Self::native_device_class_for_project(self.project(), device)
    }
    /// Snapshot queries use the same actual owning-slot rule as live Session.
    /// Frontend parameter requests never choose a registry/class themselves.
    pub(crate) fn native_device_class_for_project(
        project: &Project,
        device: hex_project::DeviceId,
    ) -> Result<hex_engine::NativeDeviceClass, SessionError> {
        let location = project
            .device_location(device)
            .ok_or(SessionError::Invalid("device no longer exists"))?;
        Ok(match location.class {
            hex_project::DeviceUnitClass::MidiProcessor => {
                hex_engine::NativeDeviceClass::MidiProcessor
            }
            hex_project::DeviceUnitClass::Instrument => hex_engine::NativeDeviceClass::Instrument,
            hex_project::DeviceUnitClass::Effect => hex_engine::NativeDeviceClass::Effect,
        })
    }

    pub fn sine_table(&self) -> Arc<hex_devices::SineTable> {
        Arc::clone(&self.sine_table)
    }

    /// Unique retained PCM buffer capacity, including original-rate sources.
    pub const fn resident_frames(&self) -> u64 {
        self.resident_frames
    }

    pub const fn max_resident_frames(&self) -> u64 {
        self.max_resident_frames
    }

    fn reserve_waveform_accounting(
        &self,
        waveform: &Waveform,
    ) -> Result<(usize, usize), SessionError> {
        let bins = waveform.cached_bin_count();
        let bytes = waveform
            .summary_bytes()
            .ok_or(SessionError::Invalid("waveform memory count overflow"))?;
        let total_bins = self
            .resident_waveform_bins
            .checked_add(bins)
            .ok_or(SessionError::Invalid("waveform bin count overflow"))?;
        let total_bytes = self
            .resident_waveform_bytes
            .checked_add(bytes)
            .ok_or(SessionError::Invalid("waveform memory count overflow"))?;
        Ok((total_bins, total_bytes))
    }

    fn commit_resident_import(
        &mut self,
        id: AssetId,
        resident: ResidentAsset,
        accounting: ResidentImportAccounting,
    ) {
        self.media.insert(id, resident);
        self.resident_frames = accounting.total_frames;
        self.resident_waveform_bins = accounting.total_waveform_bins;
        self.resident_waveform_bytes = accounting.total_waveform_bytes;
    }

    /// Peak-only immutable original-source data, shared without copying rows.
    pub fn source_overviews(&self) -> OriginalSourceOverviews {
        self.source_overviews.clone()
    }
    pub fn source_overview_usage(&self) -> SourceOverviewUsage {
        self.overview_budget.usage()
    }
    pub const fn resident_waveform_bins(&self) -> usize {
        self.resident_waveform_bins
    }

    pub const fn resident_waveform_bytes(&self) -> usize {
        self.resident_waveform_bytes
    }

    pub fn can_undo(&self) -> bool {
        self.editor.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.editor.can_redo()
    }

    /// Bounded descriptions for every Undo (oldest to newest) and Redo
    /// (next redo first) step currently on the control history stacks.
    pub fn history_descriptions(&self) -> (Vec<String>, Vec<String>) {
        self.editor.history_descriptions()
    }

    pub fn audio(&self, asset: AssetId) -> Option<&Audio> {
        self.media.get(&asset).map(|resident| &resident.audio)
    }

    /// Original decoded source, borrowed on control; not a callback resource lease.
    pub fn source_audio(&self, asset: AssetId) -> Option<&Audio> {
        self.media
            .get(&asset)
            .map(|resident| &resident.source_audio)
    }

    pub fn waveform(&self, asset: AssetId) -> Option<Arc<Waveform>> {
        self.media
            .get(&asset)
            .map(|resident| Arc::clone(&resident.waveform))
            .or_else(|| {
                self.verified_sources
                    .get(&asset)
                    .and_then(|file| file.cached_waveform().cloned())
            })
    }

    /// Clone only the small asset map and its shared waveform handles.
    pub fn waveforms(&self) -> BTreeMap<AssetId, Arc<Waveform>> {
        self.media
            .iter()
            .map(|(id, resident)| (*id, Arc::clone(&resident.waveform)))
            .chain(self.verified_sources.iter().filter_map(|(id, file)| {
                file.cached_waveform()
                    .cloned()
                    .map(|waveform| (*id, waveform))
            }))
            .collect()
    }

    pub fn resident_asset_frames(&self, asset: AssetId) -> Option<u64> {
        self.media.get(&asset).map(|resident| resident.frames)
    }
}

#[cfg(test)]
mod audio_edit_tests;
#[cfg(test)]
pub(crate) mod test_temp;
/// Configure the process-wide zero-copy playback-cache snapshot descriptor
/// budget from the process's `RLIMIT_NOFILE` soft limit.
pub fn configure_playback_cache_for_nofile(nofile: Option<u64>) -> u64 {
    hex_storage::playback_cache::configure_snapshot_fd_limit_for_nofile(nofile)
}

#[cfg(test)]
pub(crate) mod test_wait;

#[cfg(test)]
pub(crate) fn write_mono_pcm16_wav(path: &std::path::Path, sample_rate: u32, frames: u32) {
    let bytes = frames * 2;
    let mut wav = Vec::with_capacity(44 + bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&sample_rate.to_le_bytes());
    wav.extend_from_slice(&(sample_rate * 2).to_le_bytes());
    wav.extend_from_slice(&2_u16.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&bytes.to_le_bytes());
    for _ in 0..frames {
        wav.extend_from_slice(&4096_i16.to_le_bytes());
    }
    std::fs::write(path, wav).unwrap();
}

#[cfg(test)]
mod import_naming_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn clip_and_track_names_sanitize_stems_without_imported_audio_label() {
        let project = Project::new(48_000).unwrap();
        assert_eq!(
            imported_clip_name(Path::new("/tmp/Kick Drum.WAV")),
            "Kick Drum"
        );
        assert_eq!(
            imported_clip_name(Path::new("/tmp/bad\n\tname.wav")),
            "badname"
        );
        assert_eq!(imported_clip_name(Path::new("/tmp/   .wav")), "clip");
        assert_eq!(imported_clip_name(Path::new("/")), "clip");

        assert_eq!(
            sample_track_name(&project, Some(Path::new("/tmp/Column.WAV"))),
            "Column"
        );
        assert_eq!(
            sample_track_name(&project, Some(Path::new("/tmp/   .wav"))),
            "track 1"
        );
        assert_eq!(sample_track_name(&project, None), "track 1");

        for (file, label) in [
            ("003 - Kick_Drum_01.wav", "Kick Drum"),
            ("TR-808_C4_120.wav", "TR-808 C4 120"),
            ("TR-08 _ rim.wav", "TR-08 rim"),
            ("01_声_02.wav", "声"),
            ("01.wav", "01"),
            ("___ .wav", "___"),
        ] {
            assert_eq!(sample_track_name(&project, Some(Path::new(file))), label);
        }
        let long_stem = "é".repeat(hex_project::MAX_NAME_BYTES);
        let long_path = std::path::PathBuf::from(format!("/tmp/{long_stem}.wav"));
        let bounded = imported_clip_name(&long_path);
        assert!(bounded.len() <= hex_project::MAX_NAME_BYTES);
        assert!(!bounded.is_empty());
    }
}
