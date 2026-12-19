//! Control-side admission of original PCM referenced by newly instantiated
//! default tracks. Only assets actually introduced in the candidate qualify.
use super::*;
use crate::service::NativeSamplerSources;
use hex_engine::native_device_resources::ResidentDeviceAssets;

use hex_project::{PortableDeviceAsset, TrackTemplate};

fn decode_missing(
    template: &TrackTemplate,
    before: &Project,
    candidate: &Project,
    available: u64,
    cancel: &AtomicBool,
    pending: &[(AssetId, DecodedAudio)],
) -> Result<Vec<(AssetId, DecodedAudio)>, SessionError> {
    let mut remaining = available;
    let mut decoded = Vec::new();
    for asset in candidate.assets() {
        let Some(facts) = asset.original_source() else {
            continue;
        };
        if before.asset(asset.id()).is_some()
            || template.original_path(facts) != Some(asset.path())
            || pending.iter().any(|(id, _)| *id == asset.id())
        {
            continue;
        }
        let expected = PortableDeviceAsset {
            source_rate: asset.source_sample_rate(),
            source_frames: asset.source_frames(),
            facts,
        };
        let audio = service::preset::originals::OriginalStore::load_bound(
            asset.path(),
            expected,
            remaining,
            cancel,
        )
        .map_err(|error| {
            SessionError::NativeAudio(format!("default track sample unavailable · {error}"))
        })?;
        remaining = remaining
            .checked_sub(audio.audio().pcm_capacity_frames() as u64)
            .ok_or(SessionError::Invalid(
                "default track exceeds resident audio limit",
            ))?;
        decoded.push((asset.id(), audio));
    }
    Ok(decoded)
}

impl Session {
    /// Preview only track creators, using the exact project allocator and
    /// override rules used by the subsequently admitted command.
    pub(crate) fn append_track_originals(
        &self,
        command: &Command,
        originals: &mut Vec<(AssetId, DecodedAudio)>,
    ) -> Result<(), SessionError> {
        use hex_project::{ClipCommand as C, DeviceCommand, MidiCommand as M, TrackCommand as T};
        let Some(template) = self.editor.default_track_with_originals() else {
            return Ok(());
        };
        let mut inner = command.unwrap_auto_group_color();
        if let Some(DeviceCommand::InitializeDevice(init)) = inner.as_device() {
            inner = init.command().unwrap_auto_group_color();
        }
        if !matches!(
            inner.as_track(),
            Some(
                T::InsertDefaultTrack { .. }
                    | T::InsertDefaultTrackWithGain { .. }
                    | T::AddTrack { .. }
                    | T::InsertTrack { .. }
                    | T::InsertTrackWithDevice { .. }
                    | T::InsertDefaultTrackWithDevice { .. }
                    | T::InsertDefaultTrackWithDeviceAndGain { .. }
            )
        ) && !matches!(
            inner.as_midi(),
            Some(
                M::AddMidiTrack { .. }
                    | M::MoveMidiClipToNewTrack { .. }
                    | M::CopyMidiClipToNewTrack { .. }
            )
        ) && !matches!(
            inner.as_clip(),
            Some(
                C::DuplicateAliasClipToNewTrack { .. }
                    | C::DuplicateAliasClipsToNewTracks { .. }
                    | C::MoveTimeRangeToNewTracks { .. }
                    | C::CopyTimeRangeToNewTracks { .. }
                    | C::MoveClipsToNewTracks { .. }
                    | C::MoveClipToNewTrack { .. }
                    | C::CopyClipToNewTrack { .. }
            )
        ) {
            return Ok(());
        }
        let candidate = self.editor.stage_preview(command.clone())?;
        let mut available = self
            .max_resident_frames
            .saturating_sub(self.resident_frames)
            .saturating_sub(
                self.native_assets
                    .capacity_frames()
                    .map_err(ResourcePreparationError::from)?,
            );
        for (_, audio) in originals.iter() {
            available = available.saturating_sub(audio.audio().pcm_capacity_frames() as u64);
        }
        let added = decode_missing(
            template,
            self.project(),
            &candidate,
            available,
            &self.shutdown,
            originals,
        )?;
        originals.extend(added);
        Ok(())
    }
}

/// Split the session's immutable admission inputs from the two stores that
/// must stay private until the import and audio graph have both been accepted.
pub(crate) struct TrackImport {
    before: Arc<Project>,
    template: Option<Arc<TrackTemplate>>,
    limits: Option<ResidentNativeReservation>,
    max_frames: u64,
    legacy_frames: u64,
    budget: crate::source_overview::OverviewBudget,
    cancel: Arc<AtomicBool>,
}

impl Session {
    pub(crate) fn track_import(&self, legacy_frames: u64) -> TrackImport {
        TrackImport {
            before: self.project_arc(),
            template: self.editor.default_track_with_originals().cloned(),
            limits: self.native_reservation,
            max_frames: self.max_resident_frames,
            legacy_frames,
            budget: self.overview_budget.clone(),
            cancel: Arc::clone(&self.shutdown),
        }
    }
}

impl TrackImport {
    pub(crate) fn prepare<T>(
        self,
        candidate: &Project,
        assets: &mut ResidentDeviceAssets,
        overviews: &mut OriginalSourceOverviews,
        finish: impl FnOnce(NativeSamplerSources<'_>) -> Result<T, SessionError>,
    ) -> Result<T, SessionError> {
        let Some(template) = self
            .template
            .filter(|_| candidate.tracks().len() > self.before.tracks().len())
        else {
            return finish(NativeSamplerSources::Committed(assets));
        };
        let available = self
            .max_frames
            .saturating_sub(self.legacy_frames)
            .saturating_sub(
                assets
                    .capacity_frames()
                    .map_err(ResourcePreparationError::from)?,
            );
        let decoded = decode_missing(
            &template,
            &self.before,
            candidate,
            available,
            &self.cancel,
            &[],
        )?;
        if decoded.is_empty() {
            return finish(NativeSamplerSources::Committed(assets));
        }
        let limits = self.limits.ok_or(SessionError::Invalid(
            "default track samples require a resident audio reservation",
        ))?;
        let mut sources = Vec::with_capacity(decoded.len());
        let mut ids = Vec::with_capacity(decoded.len());
        for (id, audio) in decoded {
            let (_, source) =
                decoded_into_native_source_on_control(audio, limits.max_scan_frames, &self.cancel)?;
            sources.push((id, source));
            ids.push(id);
        }
        let ((result, views), _) = assets.insert_many_checked_on_control(
            sources.into_iter(),
            pcm_bytes(self.legacy_frames)?,
            limits.storage,
            limits.max_scan_frames,
            &self.cancel,
            |stage| {
                let views = super::stage_overviews(stage, &ids, overviews, &self.budget, || {
                    self.cancel.load(Ordering::Acquire)
                })?;
                let result = finish(NativeSamplerSources::Staged(stage))?;
                Ok::<_, SessionError>((result, views))
            },
        )?;
        *overviews = views;
        Ok(result)
    }
}
