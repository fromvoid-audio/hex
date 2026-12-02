//! Streamed granular and repitch root metadata, warp-mode mapping, and requirements.
use super::*;

pub(super) fn render_mode(domain: &AudioClipDomain) -> Result<hex_warp::Mode, Invalid> {
    Ok(if domain.warp_enabled {
        match domain
            .warp
            .as_ref()
            .ok_or(Invalid("warp settings missing"))?
            .mode
        {
            WarpMode::RePitch => hex_warp::Mode::RePitch,
            WarpMode::Beats { tail, decay, .. } => hex_warp::Mode::Beats {
                division_frames: None,
                tail: match tail {
                    BeatsTail::Off => hex_warp::Tail::Off,
                    BeatsTail::Forward => hex_warp::Tail::Forward,
                    BeatsTail::Alternating => hex_warp::Tail::Alternating,
                },
                decay,
            },
            WarpMode::Tones { grain_ms } => hex_warp::Mode::Tones { grain_ms },
            WarpMode::Texture {
                grain_ms,
                fluctuation,
                seed,
            } => hex_warp::Mode::Texture {
                grain_ms,
                fluctuation,
                seed,
            },
            WarpMode::Complex => hex_warp::Mode::Complex,
            WarpMode::ComplexPro { formants, envelope } => {
                hex_warp::Mode::ComplexPro { formants, envelope }
            }
        }
    } else {
        hex_warp::Mode::Resample
    })
}

/// Saved reconstruction law of the root pitch/warp render. The cache key holds
/// the whole domain, so a law change never reuses another law's output.
pub(super) fn render_resampler(domain: &AudioClipDomain) -> hex_warp::Resampler {
    warp_law(domain.warp_resampler)
}

pub(super) fn warp_law(law: WarpResampler) -> hex_warp::Resampler {
    match law {
        WarpResampler::V1 => hex_warp::Resampler::V1,
        WarpResampler::V2 => hex_warp::Resampler::V2,
    }
}

/// Check the existing renderer's projected stretch capability without PCM or
/// preparation/cache ownership. Supported streamed roots use their bounded map
/// extent. Map allocation (at most 8192 segments and 1024 explicit attacks) and
/// ratio checks run on control, before any file, page or render admission.
pub fn validate_clip_warp_preview(
    clip: &hex_project::Clip,
    tempo: &hex_project::TempoMap,
) -> Result<(), Invalid> {
    let Some(edit) = clip.audio_edit() else {
        return Ok(());
    };
    let cancel = AtomicBool::new(false);
    let (map, _) = if edit.is_streamed_repitch_root() || edit.is_streamed_granular_root() {
        mapping::prepare_streamed_map(edit, tempo, &cancel)?
    } else {
        mapping::prepare_map(edit, tempo, &cancel)?
    };
    map.validate_stretch(render_mode(&edit.domain)?, edit.domain.pitch_cents)
        .map_err(warp_error)
}

/// Project a validated canonical Re-Pitch root for a bounded streaming worker.
/// The returned map covers the full processed root; view cropping is applied by
/// the consumer. It owns no audio and does not establish file or page custody.
/// Unsupported source processing is refused rather than silently omitted.
pub fn streamed_repitch_map(
    edit: &AudioClipEdit,
    tempo: &hex_project::TempoMap,
    source_frames: u64,
    cancel: &AtomicBool,
) -> Result<(hex_warp::TimeMap, hex_warp::Resampler), Invalid> {
    let domain = &edit.domain;
    if !edit.is_streamed_repitch_root() || domain.source_length != source_frames {
        return Err(Invalid(
            "streamed repitch requires an unlooped neutral full-source warp root",
        ));
    }
    let (map, attacks) = mapping::prepare_streamed_map(edit, tempo, cancel)?;
    if !attacks.is_empty() {
        return Err(Invalid("streamed repitch cannot use beat attacks"));
    }
    map.validate_stretch(hex_warp::Mode::RePitch, 0)
        .map_err(warp_error)?;
    Ok((map, render_resampler(domain)))
}

/// Canonical granular root inputs, not a file owner, worker or page lease.
/// The worker must bind the raw asset/generation to the verified reader
/// and retain the existing aggregate memory and source invalidation contracts.
pub struct StreamedGranularRoot {
    pub(super) metadata: crate::StreamedSourceMetadata,
    pub(super) region: hex_warp::SourceRegion,
    pub(super) map: hex_warp::TimeMap,
    pub(super) mode: hex_warp::Mode,
    pub(super) pitch_cents: i16,
    pub(super) law: hex_warp::Resampler,
    pub(super) attacks: Vec<u64>,
}
impl StreamedGranularRoot {
    /// Construct a validated streamed warp root for Tones, Texture, Beats, Complex, or ComplexPro.
    pub fn new_warped(
        raw: &crate::StreamedSourceMetadata,
        region: hex_warp::SourceRegion,
        map: hex_warp::TimeMap,
        mode: hex_warp::Mode,
        pitch_cents: i16,
        law: hex_warp::Resampler,
        attacks: Vec<u64>,
    ) -> Result<Self, Invalid> {
        let metadata = raw.with_warped(&region, &map, mode, pitch_cents, law, &attacks)?;
        Ok(Self {
            metadata,
            region,
            map,
            mode,
            pitch_cents,
            law,
            attacks,
        })
    }
    pub fn metadata(&self) -> &crate::StreamedSourceMetadata {
        &self.metadata
    }
    pub fn attacks(&self) -> &[u64] {
        &self.attacks
    }
    /// Actual retained map, envelope, and attack payload, excluding this inline value.
    pub fn backing_bytes(&self) -> Option<usize> {
        self.region
            .backing_bytes()?
            .checked_add(self.map.backing_bytes()?)?
            .checked_add(
                self.attacks
                    .capacity()
                    .checked_mul(std::mem::size_of::<u64>())?,
            )
    }
    /// Move the exact projected inputs to their eventual control-side owner.
    pub fn into_parts(
        self,
    ) -> (
        crate::StreamedSourceMetadata,
        hex_warp::SourceRegion,
        hex_warp::TimeMap,
        hex_warp::Mode,
        i16,
        hex_warp::Resampler,
    ) {
        (
            self.metadata,
            self.region,
            self.map,
            self.mode,
            self.pitch_cents,
            self.law,
        )
    }
    /// Move all projected warp inputs including optional explicit beat attacks.
    pub fn into_warped_parts(
        self,
    ) -> (
        crate::StreamedSourceMetadata,
        hex_warp::SourceRegion,
        hex_warp::TimeMap,
        hex_warp::Mode,
        i16,
        hex_warp::Resampler,
        Vec<u64>,
    ) {
        (
            self.metadata,
            self.region,
            self.map,
            self.mode,
            self.pitch_cents,
            self.law,
            self.attacks,
        )
    }
}

/// Project a validated canonical Tones/Texture root for a streamed worker.
/// The caller validates the edit and binds its asset to `raw`; this operation
/// only derives bounded metadata and grants no source or playback admission.
/// The map covers the full processing root; consumers apply view cropping.
/// Output fades and composed/directed placements are refused until their
/// consumers implement them. Warped phase belongs in the map, so the source
/// region has zero phase just like resident root preparation.
pub fn streamed_granular_root(
    raw: &crate::StreamedSourceMetadata,
    edit: &AudioClipEdit,
    tempo: &hex_project::TempoMap,
    cancel: &AtomicBool,
) -> Result<StreamedGranularRoot, Invalid> {
    let domain = &edit.domain;
    if cancel.load(Ordering::Acquire) {
        return Err(Invalid("audio preparation cancelled"));
    }
    if !raw.key().is_raw()
        || raw.project_rate() != tempo.sample_rate()
        || !edit.is_streamed_granular_root()
        || domain.source_gain.len() > hex_warp::MAX_POINTS
    {
        return Err(Invalid("unsupported streamed granular root"));
    }
    let mode = render_mode(domain)?;
    if !matches!(
        mode,
        hex_warp::Mode::Tones { .. } | hex_warp::Mode::Texture { .. }
    ) {
        return Err(Invalid("unsupported streamed granular mode"));
    }
    let (map, attacks) = mapping::prepare_streamed_map(edit, tempo, cancel)?;
    if !attacks.is_empty() {
        return Err(Invalid("streamed granular root has beat attacks"));
    }
    let mut envelope = Vec::new();
    envelope
        .try_reserve_exact(domain.source_gain.len())
        .map_err(|_| Invalid("source envelope allocation failed"))?;
    envelope.extend(domain.source_gain.iter().map(|point| hex_warp::GainPoint {
        source_frame: point.frame,
        gain_q16: point.gain_q16,
    }));
    let region = hex_warp::SourceRegion::new(
        raw.playback_frames(),
        domain.source_offset,
        domain.source_length,
        0,
        domain.looping,
        envelope,
    )
    .map_err(warp_error)?;
    let law = render_resampler(domain);
    let metadata = raw.with_granular(&region, &map, mode, domain.pitch_cents, law)?;
    if cancel.load(Ordering::Acquire) {
        return Err(Invalid("audio preparation cancelled"));
    }
    Ok(StreamedGranularRoot {
        metadata,
        region,
        map,
        mode,
        pitch_cents: domain.pitch_cents,
        law,
        attacks: Vec::new(),
    })
}

/// Immutable control-side file facts and canonical map for one streamed
/// Re-Pitch source. This is not a worker, page lease or publication authority.
#[derive(Clone)]
pub struct StreamedRepitchRequirement {
    inner: Arc<StreamedRepitchRequirementInner>,
}
struct StreamedRepitchRequirementInner {
    raw: crate::StreamedSourceMetadata,
    map: hex_warp::TimeMap,
    law: hex_warp::Resampler,
}
impl StreamedRepitchRequirement {
    pub fn new(
        raw: &crate::StreamedSourceMetadata,
        edit: &AudioClipEdit,
        tempo: &hex_project::TempoMap,
        cancel: &AtomicBool,
    ) -> Result<Self, Invalid> {
        if !raw.key().is_raw() || raw.project_rate() != tempo.sample_rate() {
            return Err(Invalid(
                "repitch requirement needs a raw source at the project rate",
            ));
        }
        let (map, law) = streamed_repitch_map(edit, tempo, raw.playback_frames(), cancel)?;
        Ok(Self {
            inner: Arc::new(StreamedRepitchRequirementInner {
                raw: raw.clone(),
                map,
                law,
            }),
        })
    }
    /// Derive a catalog-specific key only for the same verified file facts.
    pub fn metadata_for(
        &self,
        raw: &crate::StreamedSourceMetadata,
    ) -> Result<crate::StreamedSourceMetadata, Invalid> {
        let expected = &self.inner.raw;
        if !raw.key().is_raw()
            || raw.key().asset() != expected.key().asset()
            || raw.source_rate() != expected.source_rate()
            || raw.project_rate() != expected.project_rate()
            || raw.source_frames() != expected.source_frames()
            || raw.playback_frames() != expected.playback_frames()
            || raw.conversion_version() != expected.conversion_version()
            || raw.fingerprint() != expected.fingerprint()
        {
            return Err(Invalid("repitch requirement source facts differ"));
        }
        raw.with_repitch(&self.inner.map, self.inner.law)
    }
    pub fn asset(&self) -> hex_project::AssetId {
        self.inner.raw.key().asset()
    }
    pub fn map(&self) -> &hex_warp::TimeMap {
        &self.inner.map
    }
    /// Copy the bounded map for an independent worker without infallible allocation.
    pub fn try_owned_map(&self) -> Result<hex_warp::TimeMap, Invalid> {
        let source = self.inner.map.segments();
        let end = source
            .last()
            .ok_or(Invalid("empty repitch map"))?
            .output_end;
        let mut segments = Vec::new();
        segments
            .try_reserve_exact(source.len())
            .map_err(|_| Invalid("repitch map reservation failed"))?;
        segments.extend_from_slice(source);
        hex_warp::TimeMap::new_streamed(segments, end).map_err(warp_error)
    }
    pub fn law(&self) -> hex_warp::Resampler {
        self.inner.law
    }
    /// Bytes retained by the shared map owner, excluding the caller's handle/vector.
    pub fn retained_bytes(&self) -> Option<usize> {
        std::mem::size_of::<StreamedRepitchRequirementInner>()
            .checked_add(2 * std::mem::size_of::<usize>())?
            .checked_add(self.inner.map.backing_bytes()?)
    }
}

/// Immutable control-owned handles to Re-Pitch source requirements.
/// The set is factual metadata, not a worker, page lease or publication owner.
#[derive(Clone, Default)]
pub struct StreamedRepitchRequirements {
    requirements: Vec<StreamedRepitchRequirement>,
}
impl StreamedRepitchRequirements {
    pub fn new(requirements: Vec<StreamedRepitchRequirement>) -> Result<Self, Invalid> {
        if requirements.len() > hex_project::MAX_CLIPS
            || requirements.capacity() > hex_project::MAX_CLIPS
        {
            return Err(Invalid("repitch requirement count exceeded"));
        }
        Ok(Self { requirements })
    }
    pub fn try_push(&mut self, requirement: StreamedRepitchRequirement) -> Result<(), Invalid> {
        if self.requirements.len() >= hex_project::MAX_CLIPS {
            return Err(Invalid("repitch requirement count exceeded"));
        }
        self.requirements
            .try_reserve_exact(1)
            .map_err(|_| Invalid("repitch requirement reservation failed"))?;
        if self.requirements.capacity() > hex_project::MAX_CLIPS {
            return Err(Invalid("repitch requirement capacity exceeded"));
        }
        self.requirements.push(requirement);
        Ok(())
    }
    pub fn handle_capacity_bytes(&self) -> Option<usize> {
        self.requirements
            .capacity()
            .checked_mul(std::mem::size_of::<StreamedRepitchRequirement>())
    }
    pub fn requirements(&self) -> &[StreamedRepitchRequirement] {
        &self.requirements
    }
    pub(crate) fn visit<'a>(
        &'a self,
        ledger: &mut crate::AudioRootStorageLedger<'a>,
    ) -> Result<(), crate::AudioStorageError> {
        use crate::audio_storage::{Location, Owner};
        ledger.bytes(
            Owner::exclusive(self),
            Location("repitch-requirement-set", 0),
            std::mem::size_of::<Self>(),
        )?;
        ledger.vec(&self.requirements)?;
        for requirement in &self.requirements {
            ledger.bytes(
                Owner::shared(&requirement.inner),
                Location("repitch-requirement-map", 0),
                requirement
                    .retained_bytes()
                    .ok_or(crate::AudioStorageError::Overflow)?,
            )?;
        }
        Ok(())
    }
}
