//! Reserved atomic project/media/history adoption for rendered bounce outputs.
use super::PreparedBounceMedia;
use crate::{
    Command, Created, ResidentAsset, Session, SessionError, VerifiedAudioFile, import_batch,
};
use hex_project::{BounceFile, BounceTarget};

/// Complete adoption intent for one rendered Arrangement bounce batch.
pub(crate) struct BounceAdoptionInput<'a> {
    pub(crate) target: BounceTarget,
    pub(crate) in_place: bool,
    pub(crate) adoption: hex_project::BounceAdoption,
    pub(crate) files: Vec<BounceFile>,
    pub(crate) prepared: Vec<PreparedBounceMedia>,
    pub(crate) previous: Option<&'a hex_engine::PreparedRevision>,
    pub(crate) auto_color_group_tracks: bool,
}

impl Session {
    /// Reserved complete media adoption. Accepts resident PCM outputs,
    /// content-verified streamed outputs, or a mix of both in plan order.
    /// The caller's last preparation hook rechecks cancellation and
    /// seals/enqueues only as its last fallible action.
    pub(crate) fn adopt_arrangement_bounce_with<T>(
        &mut self,
        input: BounceAdoptionInput<'_>,
        prepare: impl FnOnce(import_batch::Preparation<'_>) -> Result<T, SessionError>,
    ) -> Result<(Created, T), SessionError> {
        let BounceAdoptionInput {
            target,
            in_place,
            adoption,
            files,
            prepared,
            previous,
            auto_color_group_tracks,
        } = input;
        if prepared.is_empty()
            && !(in_place && (target.is_whole_track() || target.is_consolidate()))
        {
            return Err(SessionError::Invalid("bounce media count differs"));
        }
        self.adopt_rendered_media_with(
            Command::from(hex_project::ClipCommand::CommitArrangementBounce {
                target,
                in_place,
                adoption,
                files,
            })
            .with_auto_group_color(auto_color_group_tracks),
            prepared,
            previous,
            prepare,
        )
    }

    /// Check the exact file order before binding the new asset IDs in allocation order.
    pub(super) fn adopt_rendered_media_with<T>(
        &mut self,
        command: Command,
        prepared: Vec<PreparedBounceMedia>,
        previous: Option<&hex_engine::PreparedRevision>,
        prepare: impl FnOnce(import_batch::Preparation<'_>) -> Result<T, SessionError>,
    ) -> Result<(Created, T), SessionError> {
        enum AdoptedEntry {
            Resident(ResidentAsset),
            Verified(VerifiedAudioFile),
        }
        let files: Vec<_> = match command.unwrap_auto_group_color().as_clip() {
            Some(hex_project::ClipCommand::CommitArrangementBounce { files, .. }) => {
                files.iter().map(|f| (f.path.as_path(), f.frames)).collect()
            }
            Some(hex_project::ClipCommand::CommitNormalizedAudio(files)) => {
                files.iter().map(|f| (f.path.as_path(), f.frames)).collect()
            }
            _ => return Err(SessionError::Invalid("expected a rendered media edit")),
        };
        if files.len() != prepared.len() {
            return Err(SessionError::Invalid("bounce media count differs"));
        }
        let resident_count = prepared
            .iter()
            .filter(|m| matches!(m, PreparedBounceMedia::Resident(_)))
            .count();
        self.media
            .try_reserve(resident_count)
            .map_err(|_| SessionError::Allocation)?;
        let mut entries = Vec::new();
        entries
            .try_reserve_exact(prepared.len())
            .map_err(|_| SessionError::Allocation)?;
        let mut pending_verified = Vec::new();
        let mut total_frames = self.resident_frames;
        let mut total_bins = self.resident_waveform_bins;
        let mut total_bytes = self.resident_waveform_bytes;
        for (member, (path, frames)) in prepared.into_iter().zip(files) {
            match member {
                PreparedBounceMedia::Resident(member) => {
                    if member.audio.sample_rate() != self.project().sample_rate()
                        || member.waveform.source_frames() as u64 != frames
                        || member.path != path
                    {
                        return Err(SessionError::Invalid(
                            "bounce decoded media differs from output",
                        ));
                    }
                    let prior_residents = entries.iter().filter_map(|e| match e {
                        AdoptedEntry::Resident(r) => Some(r),
                        AdoptedEntry::Verified(_) => None,
                    });
                    total_frames = total_frames
                        .checked_add(
                            member.additional_pcm_frames(
                                self.media
                                    .values()
                                    .chain(prior_residents)
                                    .flat_map(|r: &ResidentAsset| [&r.source_audio, &r.audio]),
                            )?,
                        )
                        .filter(|n| {
                            self.native_assets
                                .capacity_frames()
                                .ok()
                                .and_then(|a| a.checked_add(*n))
                                .is_some_and(|n| n <= self.max_resident_frames)
                        })
                        .ok_or(SessionError::Invalid("bounce resident frame limit reached"))?;
                    self.validate_native_legacy_budget(total_frames)?;
                    let bins = member.waveform.cached_bin_count();
                    total_bins = total_bins
                        .checked_add(bins)
                        .ok_or(SessionError::Invalid("bounce waveform count overflows"))?;
                    total_bytes = total_bytes
                        .checked_add(
                            member
                                .waveform
                                .summary_bytes()
                                .ok_or(SessionError::Allocation)?,
                        )
                        .ok_or(SessionError::Allocation)?;
                    entries.push(AdoptedEntry::Resident(ResidentAsset {
                        source_audio: member.source_audio,
                        audio: member.audio,
                        waveform: member.waveform,
                        frames,
                        file_identity: member.file_identity,
                    }));
                }
                PreparedBounceMedia::Verified(source) => {
                    if !source.matches_asset_format(self.project().sample_rate())
                        || source.source_frames() != frames
                        || source.path() != path
                    {
                        return Err(SessionError::Invalid(
                            "bounce verified media differs from output",
                        ));
                    }
                    let limits = self.remaining_source_reservation(
                        source.path_data_bytes(),
                        &pending_verified,
                    )?;
                    if source.manifest_bytes() > limits.max_manifest_bytes {
                        return Err(SessionError::Invalid(
                            "source manifest metadata limit reached",
                        ));
                    }
                    pending_verified.push(source.clone());
                    entries.push(AdoptedEntry::Verified(source));
                }
            }
        }
        let has_verified = !pending_verified.is_empty();
        drop(pending_verified);
        let mut media = self.media_bank();
        if has_verified {
            media.epoch = crate::audio_sources::fresh_source_epoch()?;
        }
        let epoch = media.epoch;
        let waveforms = std::cell::RefCell::new(self.audio_clip_waveforms()?);
        let legacy = self
            .media
            .values()
            .chain(entries.iter().filter_map(|e| match e {
                AdoptedEntry::Resident(r) => Some(r),
                AdoptedEntry::Verified(_) => None,
            }))
            .flat_map(|r| [&r.source_audio, &r.audio])
            .collect::<Vec<_>>();
        let table = self.sine_table();
        let native = &self.native_assets;
        let transforms = &self.audio_transforms;
        let limits = self.native_reservation;
        let max_frames = self.max_resident_frames;
        let shutdown = &self.shutdown;
        let wake = &self.wake_signal;
        // Unloaded project assets are absent from the media bank, but still predate the bounce.
        let original = self.editor.project_arc();
        let (created, (ids, artifact)) = self.editor.execute_prepared(command, |candidate| {
            let mut ids = candidate
                .assets()
                .filter(|a| original.asset(a.id()).is_none() && !media.contains_key(&a.id()))
                .map(|a| a.id())
                .collect::<Vec<_>>();
            ids.sort();
            if ids.len() != entries.len() {
                return Err(SessionError::Invalid(
                    "bounce candidate asset count differs",
                ));
            }
            for (id, entry) in ids.iter().zip(&entries) {
                match entry {
                    AdoptedEntry::Resident(r) => {
                        media.insert(*id, r.audio.clone());
                    }
                    AdoptedEntry::Verified(v) => {
                        media.verified.insert(*id, v.clone());
                    }
                }
            }
            let artifact = prepare(import_batch::Preparation {
                project: candidate,
                media: &media,
                native: crate::service::NativeSamplerSources::Committed(native),
                table,
                transforms,
                waveforms: &waveforms,
                legacy: &legacy,
                limits,
                max_frames,
                shutdown,
                wake,
                previous,
            })?;
            Ok::<_, SessionError>((ids, artifact))
        })?;
        *self.audio_clip_waveforms.get_mut() = waveforms.into_inner();
        for (id, entry) in ids.into_iter().zip(entries) {
            match entry {
                AdoptedEntry::Resident(r) => {
                    self.media.insert(id, r);
                }
                AdoptedEntry::Verified(v) => {
                    self.verified_sources.insert(id, v);
                }
            }
        }
        self.resident_frames = total_frames;
        self.resident_waveform_bins = total_bins;
        self.resident_waveform_bytes = total_bytes;
        if has_verified {
            self.semantic_source_epoch = epoch;
        }
        Ok((created, artifact))
    }
}
