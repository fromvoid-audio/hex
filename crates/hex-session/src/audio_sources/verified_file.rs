//! Verified immutable audio-file binding, inspection, and metadata projection.
use super::*;

/// Complete immutable binding captured by verification on the Session worker.
/// It retains the verified page manifest, already charged as
/// [`Self::manifest_bytes`] against the document's source reservation. Native
/// workers reopen under it ([`Self::verified_manifest`]) and re-verify each page
/// they read. A changed length or mtime falls back to a full re-hash.
#[derive(Clone, Debug)]
pub struct VerifiedAudioFile {
    pub(super) analysis_identity: Option<hex_media::SourceFileIdentity>,
    pub(super) analysis_restored: bool,
    pub(super) playback_cache_restored: bool,
    pub(super) facts: Arc<VerifiedAudioFileFacts>,
    // Derived display cache is deliberately excluded from complete file-fact
    // equality. It cannot refresh a fingerprint or confer source authority.
    pub(super) waveform: Option<Arc<hex_media::waveform::Waveform>>,
    pub(super) playback_cache: Arc<
        std::sync::OnceLock<(
            hex_media::SourceFileIdentity,
            hex_storage::playback_cache::PlaybackCache,
        )>,
    >,
}

impl PartialEq for VerifiedAudioFile {
    fn eq(&self, other: &Self) -> bool {
        self.facts == other.facts
    }
}

impl Eq for VerifiedAudioFile {}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct VerifiedAudioFileFacts {
    pub(super) path: PathBuf,
    pub(super) manifest: hex_media::VerifiedWavManifest,
    pub(super) source_rate: u32,
    pub(super) project_rate: u32,
    pub(super) source_frames: u64,
    pub(super) playback_frames: u64,
    pub(super) conversion: u32,
    pub(super) limits: VerifiedWavReaderLimits,
}

/// Options for [`VerifiedAudioFile::inspect_with_waveform_inner`] and
/// [`VerifiedAudioFile::inspect_with_waveform_and_peaks`].
pub(crate) struct VerifiedAudioInspectOptions {
    pub(crate) project_rate: u32,
    pub(crate) conversion: Option<u32>,
    pub(crate) limits: VerifiedWavReaderLimits,
    pub(crate) prepare_waveform: bool,
    pub(crate) dense: bool,
}

impl VerifiedAudioFile {
    /// Verify a file for a new import, recording the current import law.
    pub fn inspect(
        path: PathBuf,
        project_rate: u32,
        limits: VerifiedWavReaderLimits,
        cancelled: impl FnMut() -> bool,
    ) -> Result<Self, SessionError> {
        Self::inspect_inner(path, project_rate, None, limits, cancelled, |_, _| {})
    }

    /// Verify a file for an existing asset, binding its saved conversion law.
    pub fn inspect_for_conversion(
        path: PathBuf,
        project_rate: u32,
        conversion_version: u32,
        limits: VerifiedWavReaderLimits,
        cancelled: impl FnMut() -> bool,
    ) -> Result<Self, SessionError> {
        Self::inspect_inner(
            path,
            project_rate,
            Some(conversion_version),
            limits,
            cancelled,
            |_, _| {},
        )
    }

    pub(crate) fn inspect_inner(
        path: PathBuf,
        project_rate: u32,
        conversion: Option<u32>,
        limits: VerifiedWavReaderLimits,
        cancelled: impl FnMut() -> bool,
        progress: impl FnMut(usize, usize),
    ) -> Result<Self, SessionError> {
        Self::inspect_with_waveform_inner(
            path,
            VerifiedAudioInspectOptions {
                project_rate,
                conversion,
                limits,
                prepare_waveform: false,
                dense: false,
            },
            cancelled,
            progress,
        )
    }

    pub(crate) fn inspect_with_waveform_inner(
        path: PathBuf,
        options: VerifiedAudioInspectOptions,
        cancelled: impl FnMut() -> bool,
        progress: impl FnMut(usize, usize),
    ) -> Result<Self, SessionError> {
        Self::inspect_with_waveform_and_peaks(path, options, cancelled, progress, |_| {})
    }

    pub(crate) fn inspect_with_waveform_and_peaks(
        path: PathBuf,
        options: VerifiedAudioInspectOptions,
        mut cancelled: impl FnMut() -> bool,
        progress: impl FnMut(usize, usize),
        mut on_peaks: impl FnMut(&hex_media::waveform::PeakBuilder),
    ) -> Result<Self, SessionError> {
        let VerifiedAudioInspectOptions {
            project_rate,
            conversion,
            limits,
            prepare_waveform,
            dense,
        } = options;
        if !path.is_absolute() {
            return Err(SessionError::Invalid(
                "verified source path must be absolute",
            ));
        }
        if let Some(dir) = hex_storage::wav_analysis::cache_directory()
            && let Some(source) = Self::load_analysis(
                &dir,
                &path,
                project_rate,
                conversion,
                limits,
                &mut cancelled,
            )
        {
            return Ok(source);
        }
        let identity = hex_media::SourceFileIdentity::observe(&path)?;
        let needs_cache = dense || file_waveform::separate_volume(&path);
        if !prepare_waveform && !needs_cache {
            let reader = VerifiedWavReader::open_verifying_finite_with_progress(
                &path, limits, cancelled, progress,
            )?;
            return Self::from_reader(path, project_rate, conversion, limits, identity, reader);
        }
        let cache_identity = identity.filter(|_| needs_cache);
        let (reader, visitor, visited_complete) =
            VerifiedWavReader::open_verifying_finite_with_wav_frames(
                &path,
                limits,
                cancelled,
                progress,
                |source_rate, source_frames| {
                    let law = conversion.unwrap_or_else(|| {
                        hex_project::import_conversion_version(source_rate, project_rate)
                    });
                    if source_rate == project_rate && law == hex_project::IDENTITY_CONVERSION {
                        file_waveform::SinglePassWaveform::new(
                            source_frames,
                            project_rate,
                            law,
                            cache_identity,
                        )
                    } else {
                        Ok(None)
                    }
                },
                |state, frames| state.observe(frames, &mut on_peaks),
            )?;
        let mut source =
            Self::from_reader(path, project_rate, conversion, limits, identity, reader)?;
        if visited_complete && let Some(state) = visitor {
            let output = state.finish(source.path(), *source.fingerprint())?;
            if prepare_waveform {
                source.waveform = Some(output.waveform);
            }
            if let Some(cache) = output.playback_cache {
                let _ = source.playback_cache.set(cache);
            }
        }
        Ok(source)
    }

    pub(super) fn from_reader(
        path: PathBuf,
        project_rate: u32,
        conversion: Option<u32>,
        limits: VerifiedWavReaderLimits,
        identity: Option<hex_media::SourceFileIdentity>,
        reader: VerifiedWavReader,
    ) -> Result<Self, SessionError> {
        if identity != hex_media::SourceFileIdentity::observe(&path)? {
            return Err(hex_media::ImportError::SourceChanged.into());
        }
        let source_rate = reader.sample_rate();
        let source_frames = reader.source_frames();
        let playback_frames =
            hex_project::converted_frame_count(source_frames, source_rate, project_rate)?;
        let conversion = conversion
            .unwrap_or_else(|| hex_project::import_conversion_version(source_rate, project_rate));
        hex_project::validate_conversion_metadata(
            source_frames,
            source_rate,
            playback_frames,
            project_rate,
            conversion,
        )?;
        Ok(Self {
            analysis_identity: identity,
            analysis_restored: false,
            playback_cache_restored: false,
            facts: Arc::new(VerifiedAudioFileFacts {
                path,
                manifest: reader.manifest().clone(),
                source_rate,
                project_rate,
                source_frames,
                playback_frames,
                conversion,
                limits,
            }),
            waveform: None,
            playback_cache: Arc::new(std::sync::OnceLock::new()),
        })
    }

    pub fn path(&self) -> &Path {
        &self.facts.path
    }

    /// For interactive playback only. Served pages still require their captured digests.
    pub fn has_unchanged_source_stamp(&self) -> bool {
        self.analysis_identity.is_some_and(|identity| {
            identity.analysis_stamp().is_some()
                && hex_media::SourceFileIdentity::observe(self.path())
                    .ok()
                    .flatten()
                    == Some(identity)
        })
    }

    /// True when the file resides on a local volume whose inode and high-resolution
    /// change-time metadata detects both in-place edits and atomic replacements
    /// (APFS on macOS) and its current on-disk identity still matches the captured
    /// stamp. Used alongside per-page SHA-256 verification during offline bounces.
    pub fn has_unchanged_durable_source_stamp(&self) -> bool {
        hex_storage::wav_analysis::permits_metadata_reuse(self.path())
            && self.has_unchanged_source_stamp()
    }

    /// Whether a successful interactive stamp check on `other` covers this clone.
    pub fn shares_captured_source_stamp(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.facts, &other.facts)
            && self.analysis_identity.is_some()
            && self.analysis_identity == other.analysis_identity
    }

    pub(crate) fn path_data_bytes(&self) -> usize {
        self.facts.path.capacity()
    }

    pub fn fingerprint(&self) -> &[u8; 32] {
        self.facts.manifest.fingerprint()
    }

    /// The page manifest captured at verification, shared rather than copied.
    pub fn verified_manifest(&self) -> &hex_media::VerifiedWavManifest {
        &self.facts.manifest
    }

    /// Optional immutable project-rate pages from the complete verified waveform pass.
    pub fn playback_cache(
        &self,
    ) -> Option<(
        hex_media::SourceFileIdentity,
        hex_storage::playback_cache::PlaybackCache,
    )> {
        self.playback_cache.get().cloned()
    }

    pub(crate) fn was_analysis_restored(&self) -> bool {
        self.analysis_restored
    }

    /// True when `.hex-analysis` sidecar or a freshly built `PlaybackCache`
    /// still needs to be persisted on disk.
    pub(crate) fn needs_analysis_publish(&self) -> bool {
        !self.analysis_restored
            || (self.playback_cache.get().is_some() && !self.playback_cache_restored)
    }

    /// True when `.hex-analysis` restored the verified manifest and waveform,
    /// `prepared-v1` missed, and playback would benefit from warming a local cache.
    pub(crate) fn needs_background_playback_cache(&self, dense: bool) -> bool {
        self.analysis_restored
            && self.playback_cache.get().is_none()
            && (dense
                || self.source_rate() != self.project_rate()
                || file_waveform::separate_volume(self.path()))
    }

    pub fn source_rate(&self) -> u32 {
        self.facts.source_rate
    }

    pub fn project_rate(&self) -> u32 {
        self.facts.project_rate
    }

    pub fn source_frames(&self) -> u64 {
        self.facts.source_frames
    }

    pub fn playback_frames(&self) -> u64 {
        self.facts.playback_frames
    }

    pub fn conversion_version(&self) -> u32 {
        self.facts.conversion
    }

    pub fn reader_limits(&self) -> VerifiedWavReaderLimits {
        self.facts.limits
    }

    pub fn manifest_bytes(&self) -> usize {
        self.facts.manifest.manifest_bytes()
    }

    pub(crate) fn matches_asset_format(&self, rate: u32) -> bool {
        self.facts.project_rate == rate
    }

    pub(crate) fn matches_asset(&self, asset: &hex_project::Asset, rate: u32) -> bool {
        self.facts.project_rate == rate
            && self.facts.source_rate == asset.source_sample_rate()
            && self.facts.source_frames == asset.source_frames()
            && self.facts.playback_frames == asset.playback_frames()
            && self.facts.conversion == asset.conversion_version()
    }

    pub fn source_metadata(
        &self,
        asset: AssetId,
        catalog_generation: u64,
    ) -> Result<hex_engine::StreamedSourceMetadata, hex_engine::Invalid> {
        hex_engine::StreamedSourceMetadata::new(
            hex_engine::StreamSourceKey::new(catalog_generation, asset),
            self.facts.source_rate,
            self.facts.project_rate,
            self.facts.source_frames,
            self.facts.playback_frames,
            self.facts.conversion,
            *self.facts.manifest.fingerprint(),
        )
    }
}
