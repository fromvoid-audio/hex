//! In-place relink of offline media as one prepared history edit.
//!
//! The caller decodes the found files on a control worker. This transaction
//! checks them against the saved asset metadata, prepares playback with the new
//! media before the edit commits, and only then publishes media and history.
//! Media stays resident after Undo (the asset is offline again, so its clips are
//! skipped at compile); Redo plays it at once. Relinking an asset again after an
//! Undo replaces its stale media entry and its accounted PCM and waveform budget.
use crate::{
    MAX_ASSETS, PreparedImport, ResidentAsset, Session, SessionError,
    import_batch::{Preparation, prepare_asset_free},
};
use hex_project::{AssetId, Command, Project};
use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

fn retained_pcm_frames<'a>(
    members: impl Iterator<Item = &'a ResidentAsset>,
) -> Result<u64, SessionError> {
    let mut frames = 0_u64;
    let mut seen: Vec<&hex_engine::Audio> = Vec::new();
    for audio in members.flat_map(|m| [&m.source_audio, &m.audio]) {
        if seen.iter().any(|known| audio.shares_pcm_with(known)) {
            continue;
        }
        seen.push(audio);
        frames =
            frames
                .checked_add(u64::try_from(audio.pcm_capacity_frames()).map_err(|_| {
                    SessionError::Invalid("resident pcm capacity exceeds frame range")
                })?)
                .ok_or(SessionError::Invalid("resident pcm capacity overflow"))?;
    }
    Ok(frames)
}

impl Session {
    /// Legacy session admission limits the resulting resident set. Undo keeps
    /// media for Redo, so a replacement frees only buffers no other asset owns.
    pub(crate) fn relink_frame_allowance(
        &self,
        replacements: &BTreeMap<AssetId, PathBuf>,
    ) -> Result<u64, SessionError> {
        for id in replacements.keys() {
            if self.project().asset(*id).is_none() {
                return Err(SessionError::Invalid("relinked media no longer exists"));
            }
            if !self.project().asset_offline(*id) {
                return Err(SessionError::Invalid("only missing media can be relinked"));
            }
        }
        let kept = if replacements.keys().any(|id| self.media.contains_key(id)) {
            retained_pcm_frames(
                self.media
                    .iter()
                    .filter(|(id, _)| !replacements.contains_key(id))
                    .map(|(_, asset)| asset),
            )?
        } else {
            self.resident_frames
        };
        let native = self
            .native_assets
            .capacity_frames()
            .map_err(|_| SessionError::Invalid("native asset capacity exceeds frame range"))?;
        Ok(self
            .max_resident_frames
            .saturating_sub(native)
            .saturating_sub(kept))
    }

    /// Relink offline assets to prepared media as one Undo step, preparing the
    /// playback revision with the fallback compiler.
    pub fn relink_offline_media_revision(
        &mut self,
        relinks: Vec<(AssetId, PreparedImport)>,
        expected_project: &Project,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<Arc<hex_engine::PreparedRevision>, SessionError> {
        self.relink_offline_media_revision_using(
            relinks,
            expected_project,
            previous,
            || Ok(()),
            prepare_asset_free,
        )
    }

    /// `prepare` owns the final admission boundary, as for prepared imports.
    pub(crate) fn relink_offline_media_revision_using(
        &mut self,
        relinks: Vec<(AssetId, PreparedImport)>,
        expected_project: &Project,
        previous: Option<&hex_engine::PreparedRevision>,
        mut admit: impl FnMut() -> Result<(), SessionError>,
        prepare: impl FnOnce(
            Preparation<'_>,
            &mut dyn FnMut() -> Result<(), SessionError>,
        ) -> Result<Arc<hex_engine::PreparedRevision>, SessionError>,
    ) -> Result<Arc<hex_engine::PreparedRevision>, SessionError> {
        admit()?;
        if !self.matches_captured_project(expected_project) {
            return Err(SessionError::Invalid("relink canceled · project changed"));
        }
        if relinks.is_empty() || relinks.len() > MAX_ASSETS {
            return Err(SessionError::Invalid("relink must contain 1..4096 files"));
        }
        let project = self.project();
        for (id, member) in &relinks {
            let asset = project
                .asset(*id)
                .ok_or(SessionError::Invalid("relinked media no longer exists"))?;
            if !project.asset_offline(*id) {
                return Err(SessionError::Invalid("only missing media can be relinked"));
            }
            let frames = u64::try_from(member.audio.frames().len())
                .map_err(|_| SessionError::Invalid("decoded frame count exceeds project range"))?;
            if member.audio.sample_rate() != project.sample_rate()
                || frames != asset.playback_frames()
                || member.source_sample_rate != asset.source_sample_rate()
                || member.source_frames != asset.source_frames()
                || member.conversion_version != asset.conversion_version()
            {
                return Err(SessionError::Invalid(
                    "relinked media rate or frame count differs from project metadata",
                ));
            }
        }
        let replaced = relinks
            .iter()
            .filter(|(id, _)| self.media.contains_key(id))
            .count();
        if self
            .media
            .len()
            .checked_add(relinks.len() - replaced)
            .is_none_or(|n| n > MAX_ASSETS)
        {
            return Err(SessionError::Invalid("resident asset limit reached"));
        }
        // Budget without stale entries that this relink replaces.
        let replacing = |id: &AssetId| relinks.iter().any(|(relinked, _)| relinked == id);
        let kept: Vec<&ResidentAsset> = self
            .media
            .iter()
            .filter(|(id, _)| !replacing(id))
            .map(|(_, resident)| resident)
            .collect();
        let (mut total_frames, mut total_bins, mut total_bytes) = if replaced == 0 {
            (
                self.resident_frames,
                self.resident_waveform_bins,
                self.resident_waveform_bytes,
            )
        } else {
            let frames = retained_pcm_frames(kept.iter().copied())?;
            let bins = kept
                .iter()
                .try_fold(0_usize, |n, m| n.checked_add(m.waveform.cached_bin_count()))
                .ok_or(SessionError::Invalid("waveform bin count overflow"))?;
            let bytes = kept
                .iter()
                .try_fold(0_usize, |n, m| n.checked_add(m.waveform.summary_bytes()?))
                .ok_or(SessionError::Invalid("waveform memory count overflow"))?;
            (frames, bins, bytes)
        };
        let mut residents: Vec<(AssetId, ResidentAsset)> = Vec::new();
        let mut paths = Vec::new();
        residents
            .try_reserve_exact(relinks.len())
            .map_err(|_| SessionError::Allocation)?;
        paths
            .try_reserve_exact(relinks.len())
            .map_err(|_| SessionError::Allocation)?;
        for (id, member) in relinks {
            total_frames = total_frames
                .checked_add(
                    member.additional_pcm_frames(
                        kept.iter()
                            .copied()
                            .chain(residents.iter().map(|(_, resident)| resident))
                            .flat_map(|m| [&m.source_audio, &m.audio]),
                    )?,
                )
                .filter(|total| {
                    self.native_assets
                        .capacity_frames()
                        .ok()
                        .and_then(|n| n.checked_add(*total))
                        .is_some_and(|n| n <= self.max_resident_frames)
                })
                .ok_or(SessionError::Invalid("resident audio frame limit reached"))?;
            let bins = member.waveform.cached_bin_count();
            total_bins = total_bins
                .checked_add(bins)
                .ok_or(SessionError::Invalid("waveform bin count overflow"))?;
            total_bytes = total_bytes
                .checked_add(
                    member
                        .waveform
                        .summary_bytes()
                        .ok_or(SessionError::Invalid("waveform memory count overflow"))?,
                )
                .ok_or(SessionError::Invalid("waveform memory count overflow"))?;
            let frames = u64::try_from(member.audio.frames().len())
                .map_err(|_| SessionError::Invalid("decoded frame count exceeds project range"))?;
            paths.push((id, member.path));
            residents.push((
                id,
                ResidentAsset {
                    source_audio: member.source_audio,
                    audio: member.audio,
                    waveform: member.waveform,
                    frames,
                    file_identity: member.file_identity,
                },
            ));
        }
        drop(kept);
        self.validate_native_legacy_budget(total_frames)?;
        let mut candidate_media = self.media_bank();
        for (id, resident) in &residents {
            candidate_media.insert(*id, resident.audio.clone());
        }
        // Keep waveform mutations private until the edit commits, as for imports.
        let candidate_waveforms = std::cell::RefCell::new(self.audio_clip_waveforms()?);
        let sine_table = self.sine_table();
        let native = &self.native_assets;
        let transforms = &self.audio_transforms;
        let automation_record_enabled = self.automation_record_enabled;
        let waveforms = &candidate_waveforms;
        let legacy = self
            .media
            .iter()
            .filter(|(id, _)| !residents.iter().any(|(relinked, _)| relinked == *id))
            .map(|(_, resident)| resident)
            .chain(residents.iter().map(|(_, resident)| resident))
            .flat_map(|resident| [&resident.source_audio, &resident.audio])
            .collect::<Vec<_>>();
        let limits = self.native_reservation;
        let max_frames = self.max_resident_frames;
        let shutdown = &self.shutdown;
        let wake = &self.wake_signal;
        let (_, revision) = self.editor.execute_prepared(
            Command::from(hex_project::ClipCommand::RelinkAssets(paths)),
            |candidate| {
                prepare(
                    Preparation {
                        project: candidate,
                        media: &candidate_media,
                        native,
                        table: sine_table,
                        transforms,
                        waveforms,
                        legacy: &legacy,
                        automation_record_enabled,
                        limits,
                        max_frames,
                        shutdown,
                        wake,
                        previous,
                    },
                    &mut admit,
                )
            },
        )?;
        // All fallible work is complete; publication is a sequence of moves.
        *self.audio_clip_waveforms.get_mut() = candidate_waveforms.into_inner();
        for (id, resident) in residents {
            self.media.insert(id, resident);
        }
        self.resident_frames = total_frames;
        self.resident_waveform_bins = total_bins;
        self.resident_waveform_bytes = total_bytes;
        Ok(revision)
    }
}
