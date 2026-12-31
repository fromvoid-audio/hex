//! Prepared audio import transactions for Arrangement tracks/clips and Session audio slots.
use crate::session_prepare::prepare_with_waveforms;
use crate::*;

/// Complete inputs for [`Session::import_prepared_audio_clip_with`].
pub(crate) struct PreparedAudioClipImport<'a> {
    pub(crate) prepared: PreparedImport,
    pub(crate) track: hex_project::TrackId,
    pub(crate) start: u64,
    pub(crate) previous: Option<&'a hex_engine::PreparedRevision>,
    pub(crate) overwrite: bool,
    pub(crate) bounce: Option<hex_project::ClipId>,
}

pub(crate) fn new_import_asset(
    original: &hex_project::Project,
    candidate: &hex_project::Project,
    media: &crate::audio_sources::MediaBank,
) -> Result<AssetId, SessionError> {
    let mut added = candidate
        .assets()
        // Device originals may be introduced by the default in this same edit.
        .filter(|asset| asset.original_source().is_none())
        .map(|asset| asset.id())
        .filter(|id| original.asset(*id).is_none() && !media.contains_key(id));
    let id = added
        .next()
        .ok_or(SessionError::Invalid("import candidate has no new asset"))?;
    if added.next().is_some() {
        return Err(SessionError::Invalid(
            "import candidate contains multiple new assets",
        ));
    }
    Ok(id)
}

impl PreparedImport {
    fn playback_frame_count(&self) -> Result<u64, SessionError> {
        u64::try_from(self.waveform.source_frames())
            .map_err(|_| SessionError::Invalid("decoded frame count exceeds project range"))
    }

    pub(crate) fn replacement_command(
        &self,
        clip: hex_project::ClipId,
        event: Option<hex_project::AudioEventSampleTarget>,
        expected_asset: AssetId,
    ) -> Result<Command, SessionError> {
        Ok(Command::from(
            hex_project::ClipCommand::ImportAudioClipReplacement {
                clip,
                event,
                expected_asset,
                path: self.path.clone(),
                source_sample_rate: self.source_sample_rate,
                source_frames: self.source_frames,
                playback_frames: self.playback_frame_count()?,
                conversion_version: self.conversion_version,
            },
        ))
    }
}

impl Session {
    /// Commit one prepared import. All resource checks and fallible reservations
    /// happen before the canonical project edit, so the commit cannot orphan it.
    pub fn import(&mut self, prepared: PreparedImport) -> Result<Created, SessionError> {
        self.import_with_midi_preview(prepared)
            .map(|(created, _, _)| created)
    }

    /// Prepare the candidate playback graph and MIDI preview before committing
    /// imported metadata or adding the decoded asset to resident session state.
    pub fn import_with_midi_preview(
        &mut self,
        prepared: PreparedImport,
    ) -> Result<
        (
            Created,
            PlaybackProject,
            Arc<hex_engine::MidiArrangementPreview>,
        ),
        SessionError,
    > {
        let (created, revision) = self.import_prepared_revision(prepared, None)?;
        Ok((
            created,
            revision.arrangement().as_ref().clone(),
            Arc::clone(revision.midi_preview()),
        ))
    }

    pub fn import_prepared_revision(
        &mut self,
        prepared: PreparedImport,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), SessionError> {
        self.import_prepared_audio_track_at_revision(prepared, None, 0, previous)
    }

    /// Insert a new hybrid track before `before_track`, or append it when absent,
    /// and import the prepared audio at `start` as one history operation.
    pub fn import_prepared_audio_track_at_revision(
        &mut self,
        prepared: PreparedImport,
        before_track: Option<hex_project::TrackId>,
        start: u64,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), SessionError> {
        self.import_prepared_audio_track_at_revision_with_auto_group_color(
            prepared,
            before_track,
            start,
            previous,
            false,
        )
    }

    pub(crate) fn import_prepared_audio_track_at_revision_with_auto_group_color(
        &mut self,
        prepared: PreparedImport,
        before_track: Option<hex_project::TrackId>,
        start: u64,
        previous: Option<&hex_engine::PreparedRevision>,
        auto_color_group_tracks: bool,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), SessionError> {
        if prepared.audio.sample_rate() != self.project().sample_rate() {
            return Err(SessionError::Invalid(
                "prepared audio sample rate differs from project",
            ));
        }
        if let Some(asset) = self.reusable_import_asset(&prepared) {
            return self.import_existing_revision_with_auto_group_color_using(
                asset,
                hex_project::ExistingAudioPlacement::NewTrack {
                    name: sample_track_name(self.project(), Some(&prepared.path)),
                    before_track,
                    start,
                },
                previous,
                auto_color_group_tracks,
                import_reuse::prepare_resident_revision,
            );
        }
        let file_identity = prepared.file_identity;
        if self.media.len() >= MAX_ASSETS {
            return Err(SessionError::Invalid("resident asset limit reached"));
        }
        let frames = prepared.playback_frame_count()?;
        let new_resident_frames = self
            .resident_frames
            .checked_add(
                prepared.additional_pcm_frames(
                    self.media
                        .values()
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
        self.validate_native_legacy_budget(new_resident_frames)?;
        if self.media.try_reserve(1).is_err() {
            return Err(SessionError::Allocation);
        }
        let bins = prepared.waveform.cached_bin_count();
        let waveform_bytes = prepared
            .waveform
            .summary_bytes()
            .ok_or(SessionError::Invalid("waveform memory count overflow"))?;
        let new_resident_bins = self
            .resident_waveform_bins
            .checked_add(bins)
            .ok_or(SessionError::Invalid("waveform bin count overflow"))?;
        let new_resident_waveform_bytes = self
            .resident_waveform_bytes
            .checked_add(waveform_bytes)
            .ok_or(SessionError::Invalid("waveform memory count overflow"))?;
        let original = self.editor.project_arc();
        let mut candidate_media = self.media_bank();
        let staged_audio = prepared.audio.clone();
        let staged_asset = prepared.audio.clone();
        let sine_table = self.sine_table();
        let track_name = sample_track_name(self.project(), Some(&prepared.path));
        let stage = self.track_import(new_resident_frames);
        let (result, (asset_id, revision)) = self.editor.execute_prepared(
            Command::from(hex_project::ClipCommand::ImportPreparedAudioTrackAt {
                name: track_name,
                before_track,
                start,
                path: prepared.path,
                source_sample_rate: prepared.source_sample_rate,
                source_frames: prepared.source_frames,
                playback_frames: frames,
                conversion_version: prepared.conversion_version,
            })
            .with_auto_group_color(auto_color_group_tracks),
            |candidate| {
                let asset_id = new_import_asset(&original, candidate, &candidate_media)?;
                candidate_media.insert(asset_id, staged_asset.clone());
                let revision = stage.prepare(
                    candidate,
                    &mut self.native_assets,
                    &mut self.source_overviews,
                    |_| {
                        prepare_with_waveforms(
                            candidate,
                            &candidate_media,
                            Arc::clone(&sine_table),
                            previous.map(|artifact| artifact.session().as_ref()),
                            &self.audio_transforms,
                            &self.audio_clip_waveforms,
                        )
                        .map(Arc::new)
                        .map_err(SessionError::from)
                    },
                )?;
                Ok::<_, SessionError>((asset_id, revision))
            },
        )?;
        let resident = ResidentAsset {
            source_audio: prepared.source_audio,
            audio: staged_audio,
            waveform: prepared.waveform,
            frames,
            file_identity,
        };
        self.media.insert(asset_id, resident);
        self.resident_frames = new_resident_frames;
        self.resident_waveform_bins = new_resident_bins;
        self.resident_waveform_bytes = new_resident_waveform_bytes;
        Ok((result, revision))
    }

    /// Import a full-length source clip onto an existing hybrid track as one
    /// history edit, preparing media and playback before publishing metadata.
    pub fn import_prepared_audio_clip_revision(
        &mut self,
        prepared: PreparedImport,
        track: hex_project::TrackId,
        start: u64,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), SessionError> {
        self.import_prepared_audio_clip_revision_mode(prepared, track, start, previous, false, None)
    }

    /// Import prepared media onto a hybrid track, cutting its destination
    /// interval from overlapping Arrangement clips as one history edit.
    pub fn import_prepared_audio_clip_with_overwrite_revision(
        &mut self,
        prepared: PreparedImport,
        track: hex_project::TrackId,
        start: u64,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), SessionError> {
        self.import_prepared_audio_clip_revision_mode(prepared, track, start, previous, true, None)
    }

    pub(crate) fn import_prepared_audio_clip_revision_mode(
        &mut self,
        prepared: PreparedImport,
        track: hex_project::TrackId,
        start: u64,
        previous: Option<&hex_engine::PreparedRevision>,
        overwrite: bool,
        bounce: Option<hex_project::ClipId>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), SessionError> {
        self.import_prepared_audio_clip_with(
            PreparedAudioClipImport {
                prepared,
                track,
                start,
                previous,
                overwrite,
                bounce,
            },
            |input| {
                prepare_with_waveforms(
                    input.project,
                    input.media,
                    input.table,
                    input.previous.map(|artifact| artifact.session().as_ref()),
                    input.transforms,
                    input.waveforms,
                )
                .map(Arc::new)
                .map_err(SessionError::from)
            },
        )
    }

    /// All media/history capacity is reserved before this final preparation hook. It may
    /// enqueue only as its last fallible step; success is followed solely by fixed commit moves.
    pub(crate) fn import_prepared_audio_clip_with<T>(
        &mut self,
        import: PreparedAudioClipImport<'_>,
        prepare: impl FnOnce(import_batch::Preparation<'_>) -> Result<T, SessionError>,
    ) -> Result<(Created, T), SessionError> {
        let PreparedAudioClipImport {
            mut prepared,
            track,
            start,
            previous,
            overwrite,
            bounce,
        } = import;
        if prepared.audio.sample_rate() != self.project().sample_rate() {
            return Err(SessionError::Invalid(
                "prepared audio sample rate differs from project",
            ));
        }
        // A bounce always commits its own rendered asset.
        if bounce.is_none()
            && let Some(asset) = self.reusable_import_asset(&prepared)
        {
            return self.import_existing_revision_using(
                asset,
                hex_project::ExistingAudioPlacement::Clip {
                    track,
                    start,
                    overwrite,
                },
                previous,
                prepare,
            );
        }
        let frames = prepared.playback_frame_count()?;
        let path = std::mem::take(&mut prepared.path);
        let command = if let Some(clip) = bounce {
            Command::from(hex_project::ClipCommand::ConvertMidiClipToAudio { clip, path, frames })
        } else if overwrite {
            Command::from(
                hex_project::ClipCommand::ImportPreparedAudioClipWithOverwrite {
                    track,
                    start,
                    path,
                    source_sample_rate: prepared.source_sample_rate,
                    source_frames: prepared.source_frames,
                    playback_frames: frames,
                    conversion_version: prepared.conversion_version,
                },
            )
        } else {
            Command::from(hex_project::ClipCommand::ImportPreparedAudioClip {
                track,
                start,
                path,
                source_sample_rate: prepared.source_sample_rate,
                source_frames: prepared.source_frames,
                playback_frames: frames,
                conversion_version: prepared.conversion_version,
            })
        };
        self.prepare_new_clip_media(prepared, command, previous, prepare)
    }

    /// Prepare a replacement using a decoded file. A matching resident file
    /// keeps its existing asset. The returned graph and edit share a candidate.
    pub fn replace_prepared_audio_clip_revision(
        &mut self,
        prepared: PreparedImport,
        clip: hex_project::ClipId,
        expected_asset: AssetId,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), SessionError> {
        self.replace_prepared_audio_clip_with(
            prepared,
            clip,
            None,
            expected_asset,
            previous,
            crate::import_reuse::prepare_resident_revision,
        )
    }

    pub(crate) fn replace_prepared_audio_clip_with<T>(
        &mut self,
        prepared: PreparedImport,
        clip: hex_project::ClipId,
        event: Option<hex_project::AudioEventSampleTarget>,
        expected_asset: AssetId,
        previous: Option<&hex_engine::PreparedRevision>,
        prepare: impl FnOnce(import_batch::Preparation<'_>) -> Result<T, SessionError>,
    ) -> Result<(Created, T), SessionError> {
        if prepared.audio.sample_rate() != self.project().sample_rate() {
            return Err(SessionError::Invalid(
                "prepared audio sample rate differs from project",
            ));
        }
        if let Some(asset) = self.reusable_import_asset(&prepared) {
            let command = Command::from(hex_project::ClipCommand::ReplaceAudioClipAsset {
                clip,
                event,
                expected_asset,
                asset,
            });
            return self.prepare_existing_media_edit(command, previous, prepare);
        }
        let command = prepared.replacement_command(clip, event, expected_asset)?;
        self.prepare_new_clip_media(prepared, command, previous, prepare)
    }

    fn prepare_new_clip_media<T>(
        &mut self,
        prepared: PreparedImport,
        command: Command,
        previous: Option<&hex_engine::PreparedRevision>,
        prepare: impl FnOnce(import_batch::Preparation<'_>) -> Result<T, SessionError>,
    ) -> Result<(Created, T), SessionError> {
        let file_identity = prepared.file_identity;
        if self.media.len() >= MAX_ASSETS {
            return Err(SessionError::Invalid("resident asset limit reached"));
        }
        let frames = prepared.playback_frame_count()?;
        let new_resident_frames = self
            .resident_frames
            .checked_add(
                prepared.additional_pcm_frames(
                    self.media
                        .values()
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
        self.validate_native_legacy_budget(new_resident_frames)?;
        self.media
            .try_reserve(1)
            .map_err(|_| SessionError::Allocation)?;
        let (new_resident_bins, new_resident_waveform_bytes) =
            self.reserve_waveform_accounting(&prepared.waveform)?;
        let staged_waveform = prepared.waveform;
        let original = self.editor.project_arc();
        let mut candidate_media = self.media_bank();
        let staged_audio = prepared.audio.clone();
        let staged_asset = prepared.audio.clone();
        let sine_table = self.sine_table();
        let legacy = self
            .media
            .values()
            .flat_map(|media| [&media.source_audio, &media.audio])
            .chain([&prepared.source_audio, &prepared.audio])
            .collect::<Vec<_>>();
        let (created, (asset_id, revision)) =
            self.editor.execute_prepared(command, |candidate| {
                let asset_id = new_import_asset(&original, candidate, &candidate_media)?;
                candidate_media.insert(asset_id, staged_asset.clone());
                let revision = prepare(import_batch::Preparation {
                    project: candidate,
                    media: &candidate_media,
                    native: crate::service::NativeSamplerSources::Committed(&self.native_assets),
                    table: sine_table,
                    transforms: &self.audio_transforms,
                    waveforms: &self.audio_clip_waveforms,
                    legacy: &legacy,
                    limits: self.native_reservation,
                    max_frames: self.max_resident_frames,
                    shutdown: &self.shutdown,
                    wake: &self.wake_signal,
                    previous,
                })?;
                Ok::<_, SessionError>((asset_id, revision))
            })?;
        self.media.insert(
            asset_id,
            ResidentAsset {
                source_audio: prepared.source_audio,
                audio: staged_audio,
                waveform: staged_waveform,
                frames,
                file_identity,
            },
        );
        self.resident_frames = new_resident_frames;
        self.resident_waveform_bins = new_resident_bins;
        self.resident_waveform_bytes = new_resident_waveform_bytes;
        Ok((created, revision))
    }

    /// Import media and create a one-shot Session cell as one history edit.
    /// Decoding, resampling and waveform preparation are already complete before
    /// this method commits either metadata or resident PCM.
    pub fn import_session_audio_clip_revision(
        &mut self,
        prepared: PreparedImport,
        track: hex_project::TrackId,
        scene: hex_project::SceneId,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), SessionError> {
        if prepared.audio.sample_rate() != self.project().sample_rate() {
            return Err(SessionError::Invalid(
                "prepared audio sample rate differs from project",
            ));
        }
        if let Some(asset) = self.reusable_import_asset(&prepared) {
            let source_end = u64::try_from(prepared.audio.frames().len())
                .map_err(|_| SessionError::Invalid("prepared frame count exceeds project range"))?;
            return self.import_existing_revision_using(
                asset,
                hex_project::ExistingAudioPlacement::Session {
                    track,
                    scene,
                    name: imported_clip_name(&prepared.path),
                    source_start: 0,
                    source_end,
                },
                previous,
                import_reuse::prepare_resident_revision,
            );
        }
        let file_identity = prepared.file_identity;
        if self.media.len() >= MAX_ASSETS {
            return Err(SessionError::Invalid("resident asset limit reached"));
        }
        let frames = prepared.playback_frame_count()?;
        let new_resident_frames = self
            .resident_frames
            .checked_add(
                prepared.additional_pcm_frames(
                    self.media
                        .values()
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
        self.validate_native_legacy_budget(new_resident_frames)?;
        self.media
            .try_reserve(1)
            .map_err(|_| SessionError::Allocation)?;
        let (new_resident_bins, new_resident_waveform_bytes) =
            self.reserve_waveform_accounting(&prepared.waveform)?;
        let original = self.editor.project_arc();
        let mut candidate_media = self.media_bank();
        let staged_audio = prepared.audio.clone();
        let staged_asset = prepared.audio.clone();
        let sine_table = self.sine_table();
        let source_end = u64::try_from(prepared.audio.frames().len())
            .map_err(|_| SessionError::Invalid("prepared frame count exceeds project range"))?;
        let (result, (asset_id, revision)) = self.editor.execute_prepared(
            Command::from(hex_project::ClipCommand::ImportPreparedSessionAudioClip {
                track,
                scene,
                name: imported_clip_name(&prepared.path),
                path: prepared.path,
                source_sample_rate: prepared.source_sample_rate,
                source_frames: prepared.source_frames,
                playback_frames: frames,
                conversion_version: prepared.conversion_version,
                source_start: 0,
                source_end,
                repeat: hex_project::SessionAudioRepeat::Once,
            }),
            |candidate| {
                let asset_id = new_import_asset(&original, candidate, &candidate_media)?;
                candidate_media.insert(asset_id, staged_asset.clone());
                let revision = prepare_with_waveforms(
                    candidate,
                    &candidate_media,
                    Arc::clone(&sine_table),
                    previous.map(|artifact| artifact.session().as_ref()),
                    &self.audio_transforms,
                    &self.audio_clip_waveforms,
                )
                .map(Arc::new)
                .map_err(SessionError::from)?;
                Ok::<_, SessionError>((asset_id, revision))
            },
        )?;
        self.commit_resident_import(
            asset_id,
            ResidentAsset {
                source_audio: prepared.source_audio,
                audio: staged_audio,
                waveform: prepared.waveform,
                frames,
                file_identity,
            },
            ResidentImportAccounting {
                total_frames: new_resident_frames,
                total_waveform_bins: new_resident_bins,
                total_waveform_bytes: new_resident_waveform_bytes,
            },
        );
        Ok((result, revision))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prepared(path: &std::path::Path) -> PreparedImport {
        let decoded =
            hex_media::decode_wav_file(path, hex_media::Limits::new(1 << 20, 1024)).unwrap();
        PreparedImport::new(decoded).unwrap()
    }

    #[test]
    fn new_and_reused_imports_allocate_unique_track_names_and_keep_clip_labels() {
        let dir = crate::test_temp::TempDir::new("session-import-name");
        let path = dir.path().join("take.wav");
        crate::write_mono_pcm16_wav(&path, 48_000, 8);
        let mut session = Session::new(48_000, 8, 1024).unwrap();

        let (Created::Imported { track: first, .. }, _) = session
            .import_prepared_audio_track_at_revision(prepared(&path), None, 0, None)
            .unwrap()
        else {
            panic!("expected first track import");
        };
        assert_eq!(session.project().track(first).unwrap().name(), "take");

        let (Created::Imported { track: second, .. }, _) = session
            .import_prepared_audio_track_at_revision(prepared(&path), None, 0, None)
            .unwrap()
        else {
            panic!("expected reused track import");
        };
        assert_eq!(session.project().track(second).unwrap().name(), "take 2");
        assert_eq!(session.project().assets().count(), 1);
        for track in [first, second] {
            assert_eq!(
                session.project().track(track).unwrap().clips()[0].name(),
                "take"
            );
        }
    }
}
