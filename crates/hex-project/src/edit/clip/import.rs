//! Audio-import batch preparation, asset registration, relinking, and removal.
use super::geometry::interval_valid;
use crate::edit::{ClipCommand, Command, Created, insert_track_before};
use crate::{
    Asset, AssetId, Clip, ClipFade, ClipId, IDENTITY_CONVERSION, Invalid, MAX_ASSETS, Project,
    Track, TrackId, converted_frame_count, validate_conversion_metadata,
};
use std::path::PathBuf;

fn apply_inherited_group_color(
    project: &mut Project,
    track: TrackId,
    enabled: bool,
) -> Result<(), Invalid> {
    if enabled
        && let Some(group_color) = project
            .track(track)
            .and_then(Track::parent_group)
            .and_then(|group| project.track(group).map(Track::color))
    {
        project.track_mut(track)?.color = group_color;
    }
    Ok(())
}

impl Project {
    /// A group is a drop target but never an audio owner. Allocate the child
    /// inside the candidate so failed media preparation cannot leave a row.
    pub(crate) fn audio_import_owner(
        &mut self,
        track: TrackId,
        asset: AssetId,
        gain: Option<f32>,
        auto_color: bool,
    ) -> Result<TrackId, Invalid> {
        if !self
            .track(track)
            .ok_or(Invalid("track no longer exists"))?
            .is_group()
        {
            return Ok(track);
        }
        let index = self.track_hierarchy()?.insertion(crate::TrackDestination {
            parent_group: Some(track),
            before: None,
        })?;
        let name = crate::sample_track_name(self, self.asset(asset).map(|a| a.path()));
        let mut row = crate::edit::new_track(self, name, crate::TrackKind::Ordinary, Some(track))?;
        let child = row.id();
        if let Some(gain) = gain {
            row.gain = gain;
        }
        self.tracks.insert(index, row);
        apply_inherited_group_color(self, child, auto_color)?;
        Ok(child)
    }

    pub(super) fn replace_audio_clip_asset(
        &mut self,
        id: ClipId,
        event: Option<crate::AudioEventSampleTarget>,
        expected_asset: AssetId,
        asset: AssetId,
    ) -> Result<Created, Invalid> {
        let mut clip = self
            .clip(id)
            .cloned()
            .ok_or(Invalid("clip no longer exists"))?;
        if clip.asset != expected_asset {
            return Err(Invalid("clip media changed since selection"));
        }
        if event.is_none() && asset == expected_asset {
            return Err(Invalid("clip already uses this sample"));
        }
        if self.clip_alias(id).is_some() {
            return Err(Invalid("make the clip unique before replacing its sample"));
        }
        if let Some(event) = event {
            let frames = self.existing_import_frames(asset)?;
            let candidate =
                crate::audio_event_group::replace_sample(self, &clip, event, asset, frames)?;
            *self.clip_mut(id)? = candidate;
            return Ok(Created::None);
        }
        if clip.has_retained_audio_roots() {
            return Err(Invalid("ungroup the clip before replacing its sample"));
        }
        self.existing_import_frames(asset)?;
        let media = self
            .asset(asset)
            .ok_or(Invalid("replacement sample is missing"))?;
        interval_valid(
            clip.start,
            clip.duration,
            clip.source_offset,
            clip.source_length,
            media,
        )?;
        clip.asset = asset;
        crate::audio_edit::validate_clip(self, &clip)?;
        *self.clip_mut(id)? = clip;
        Ok(Created::None)
    }

    /// Build assets/tracks privately, then resolve all imported footprints against
    /// the original rows together. The Editor owns preparation and history.
    pub(crate) fn apply_audio_imports(
        &mut self,
        commands: Vec<Command>,
        warp: crate::AudioImportWarp,
        new_track_gain: Option<f32>,
        source_offset: u64,
    ) -> Result<Vec<Created>, Invalid> {
        let count = commands.len();
        let mut incoming = Vec::new();
        let mut owners = Vec::new();
        incoming
            .try_reserve_exact(count)
            .map_err(|_| Invalid("could not reserve imported placements"))?;
        owners
            .try_reserve_exact(count)
            .map_err(|_| Invalid("could not reserve imported owners"))?;
        for command in commands {
            let auto_group_color = matches!(
                command.as_track(),
                Some(crate::TrackCommand::WithAutoGroupColor(_))
            );
            let Command::Clip(clip_cmd) = command.into_without_auto_group_color() else {
                return Err(Invalid("unsupported arrangement audio import command"));
            };
            let (track, start, asset, playback_frames) = match *clip_cmd {
                ClipCommand::ImportPreparedAudioTrackAt {
                    name,
                    before_track,
                    start,
                    path,
                    source_sample_rate,
                    source_frames,
                    playback_frames,
                    conversion_version,
                } => {
                    let track = insert_track_before(self, name, before_track)?;
                    if let Some(gain) = new_track_gain {
                        self.track_mut(track)?.gain = gain;
                    }
                    apply_inherited_group_color(self, track, auto_group_color)?;
                    let asset = self.add_import_asset(
                        track,
                        path,
                        source_sample_rate,
                        source_frames,
                        playback_frames,
                        conversion_version,
                    )?;
                    (track, start, asset, playback_frames)
                }
                ClipCommand::ImportPreparedAudioClip {
                    track,
                    start,
                    path,
                    source_sample_rate,
                    source_frames,
                    playback_frames,
                    conversion_version,
                }
                | ClipCommand::ImportPreparedAudioClipWithOverwrite {
                    track,
                    start,
                    path,
                    source_sample_rate,
                    source_frames,
                    playback_frames,
                    conversion_version,
                } => {
                    let asset = self.add_import_asset(
                        track,
                        path,
                        source_sample_rate,
                        source_frames,
                        playback_frames,
                        conversion_version,
                    )?;
                    (track, start, asset, playback_frames)
                }
                ClipCommand::ImportExistingAudio { asset, placement } => {
                    let playback_frames = self.existing_import_frames(asset)?;
                    let (track, start) = match placement {
                        crate::ExistingAudioPlacement::NewTrack {
                            name,
                            before_track,
                            start,
                        } => {
                            let track = insert_track_before(self, name, before_track)?;
                            if let Some(gain) = new_track_gain {
                                self.track_mut(track)?.gain = gain;
                            }
                            apply_inherited_group_color(self, track, auto_group_color)?;
                            (track, start)
                        }
                        crate::ExistingAudioPlacement::Clip { track, start, .. } => {
                            self.track(track).ok_or(Invalid("track no longer exists"))?;
                            (track, start)
                        }
                        crate::ExistingAudioPlacement::Session { .. } => {
                            return Err(Invalid("unsupported arrangement audio import command"));
                        }
                    };
                    (track, start, asset, playback_frames)
                }
                _ => return Err(Invalid("unsupported arrangement audio import command")),
            };
            let track = self.audio_import_owner(track, asset, new_track_gain, auto_group_color)?;
            let media = self.asset(asset).ok_or(Invalid("imported media missing"))?;
            // Overwrite only the visible pass, never the length of the full recording.
            let duration = playback_frames
                .checked_sub(source_offset)
                .filter(|&n| n != 0)
                .ok_or(Invalid("recording trim exceeds the captured audio"))?;
            interval_valid(start, duration, source_offset, duration, media)?;
            let mut clip = Clip {
                active: true,
                name: crate::imported_clip_name(media.path()).into(),
                flavor: crate::ClipFlavor::default(),
                id: ClipId(0),
                asset,
                start,
                duration,
                source_offset,
                source_length: duration,
                looping: false,
                source_phase: 0,
                fade: ClipFade::neutral(duration)?,
                gain: crate::ClipGain::UNITY,
                edit: None,
            };
            if warp == crate::AudioImportWarp::Beats {
                let settings = crate::default_audio_warp(
                    &clip,
                    self.tempo_map(),
                    crate::WarpMode::Beats {
                        preserve: crate::BeatsPreserve::Transients,
                        tail: crate::BeatsTail::Forward,
                        decay: 100,
                    },
                )?;
                let mut edit = crate::AudioClipEdit::capture(&clip);
                edit.anchor(clip.start, self.tempo_map())?;
                let domain = std::sync::Arc::make_mut(&mut edit.domain);
                domain.warp = Some(settings);
                domain.warp_enabled = true;
                clip.edit = Some(std::sync::Arc::new(edit));
                crate::audio_edit::project_clip(&mut clip, self.tempo_map())?;
            }
            incoming.push(crate::ClipGroupPreview {
                track,
                content: crate::ClipGroupContent::Audio(clip),
            });
            owners.push((track, asset));
        }
        let Created::Clips { first, last } = crate::clip_group::place_batch(self, incoming, &[])?
        else {
            return Err(Invalid("audio import returned no clip identities"));
        };
        let mut results = Vec::new();
        results
            .try_reserve_exact(count)
            .map_err(|_| Invalid("could not reserve imported results"))?;
        for (index, (track, asset)) in owners.into_iter().enumerate() {
            let clip = ClipId(
                first
                    .0
                    .checked_add(index as u64)
                    .filter(|id| *id <= last.0)
                    .ok_or(Invalid("audio import identity range mismatch"))?,
            );
            results.push(Created::Imported { track, asset, clip });
        }
        Ok(results)
    }

    /// Validate a new import member's track and metadata, then add its asset.
    fn add_import_asset(
        &mut self,
        track: TrackId,
        path: PathBuf,
        source_sample_rate: u32,
        source_frames: u64,
        playback_frames: u64,
        conversion_version: u32,
    ) -> Result<AssetId, Invalid> {
        self.track(track).ok_or(Invalid("track no longer exists"))?;
        self.add_prepared_asset(
            path,
            source_sample_rate,
            source_frames,
            playback_frames,
            conversion_version,
        )
    }

    pub(crate) fn add_prepared_asset(
        &mut self,
        path: PathBuf,
        source_sample_rate: u32,
        source_frames: u64,
        playback_frames: u64,
        conversion_version: u32,
    ) -> Result<AssetId, Invalid> {
        self.add_prepared_asset_with_original(
            path,
            source_sample_rate,
            source_frames,
            playback_frames,
            conversion_version,
            None,
        )
    }

    pub(crate) fn add_prepared_original_asset(
        &mut self,
        path: PathBuf,
        source_sample_rate: u32,
        source_frames: u64,
        playback_frames: u64,
        conversion_version: u32,
        original_source: crate::OriginalSourceFacts,
    ) -> Result<AssetId, Invalid> {
        self.add_prepared_asset_with_original(
            path,
            source_sample_rate,
            source_frames,
            playback_frames,
            conversion_version,
            Some(original_source),
        )
    }

    fn add_prepared_asset_with_original(
        &mut self,
        path: PathBuf,
        source_sample_rate: u32,
        source_frames: u64,
        playback_frames: u64,
        conversion_version: u32,
        original_source: Option<crate::OriginalSourceFacts>,
    ) -> Result<AssetId, Invalid> {
        if path.as_os_str().is_empty() {
            return Err(Invalid("media needs a path and frames"));
        }
        validate_conversion_metadata(
            source_frames,
            source_sample_rate,
            playback_frames,
            self.sample_rate,
            conversion_version,
        )?;
        if self.assets.len() >= MAX_ASSETS {
            return Err(Invalid("asset limit reached"));
        }
        let id = AssetId(self.allocate_id()?);
        self.assets.insert(
            id,
            Asset {
                source_fingerprint: None,
                original_source,
                id,
                path,
                source_sample_rate,
                source_frames,
                playback_frames,
                conversion_version,
            },
        );
        Ok(id)
    }

    pub(super) fn apply_import_or_asset_command(
        &mut self,
        command: ClipCommand,
    ) -> Result<Created, Invalid> {
        match command {
            ClipCommand::ImportAudioClipReplacement {
                clip,
                event,
                expected_asset,
                path,
                source_sample_rate,
                source_frames,
                playback_frames,
                conversion_version,
            } => {
                let asset = self.add_prepared_asset(
                    path,
                    source_sample_rate,
                    source_frames,
                    playback_frames,
                    conversion_version,
                )?;
                self.replace_audio_clip_asset(clip, event, expected_asset, asset)?;
                Ok(Created::Asset(asset))
            }
            ClipCommand::ImportAudioTrack {
                name,
                path,
                sample_rate,
                frames,
            } => self.apply(Command::from(ClipCommand::ImportPreparedAudioTrack {
                name,
                path,
                source_sample_rate: sample_rate,
                source_frames: frames,
                playback_frames: frames,
                conversion_version: IDENTITY_CONVERSION,
            })),
            ClipCommand::ImportPreparedAudioTrack {
                name,
                path,
                source_sample_rate,
                source_frames,
                playback_frames,
                conversion_version,
            } => self.apply(Command::from(ClipCommand::ImportPreparedAudioTrackAt {
                name,
                before_track: None,
                start: 0,
                path,
                source_sample_rate,
                source_frames,
                playback_frames,
                conversion_version,
            })),
            ClipCommand::ImportPreparedAudioTrackAt {
                name,
                before_track,
                start,
                path,
                source_sample_rate,
                source_frames,
                playback_frames,
                conversion_version,
            } => {
                validate_conversion_metadata(
                    source_frames,
                    source_sample_rate,
                    playback_frames,
                    self.sample_rate,
                    conversion_version,
                )?;
                let track = insert_track_before(self, name, before_track)?;
                let asset = self.add_prepared_asset(
                    path,
                    source_sample_rate,
                    source_frames,
                    playback_frames,
                    conversion_version,
                )?;
                let clip = match self.apply(Command::from(ClipCommand::PlaceClip {
                    track,
                    asset,
                    start,
                    duration: playback_frames,
                    source_offset: 0,
                    source_length: playback_frames,
                    looping: false,
                }))? {
                    Created::Clip(id) => id,
                    _ => return Err(Invalid("audio import did not create its clip")),
                };
                Ok(Created::Imported { track, asset, clip })
            }
            ClipCommand::ImportPreparedAudioClip {
                track,
                start,
                path,
                source_sample_rate,
                source_frames,
                playback_frames,
                conversion_version,
            } => {
                self.track(track).ok_or(Invalid("track no longer exists"))?;
                validate_conversion_metadata(
                    source_frames,
                    source_sample_rate,
                    playback_frames,
                    self.sample_rate,
                    conversion_version,
                )?;
                let asset = self.add_prepared_asset(
                    path,
                    source_sample_rate,
                    source_frames,
                    playback_frames,
                    conversion_version,
                )?;
                let track = self.audio_import_owner(track, asset, None, false)?;
                let clip = match self.apply(Command::from(ClipCommand::PlaceClip {
                    track,
                    asset,
                    start,
                    duration: playback_frames,
                    source_offset: 0,
                    source_length: playback_frames,
                    looping: false,
                }))? {
                    Created::Clip(id) => id,
                    _ => return Err(Invalid("audio import did not create its clip")),
                };
                Ok(Created::Imported { track, asset, clip })
            }
            ClipCommand::ImportPreparedAudioClipWithOverwrite {
                track,
                start,
                path,
                source_sample_rate,
                source_frames,
                playback_frames,
                conversion_version,
            } => self.apply(Command::from(ClipCommand::ImportPreparedAudioClip {
                track,
                start,
                path,
                source_sample_rate,
                source_frames,
                playback_frames,
                conversion_version,
            })),
            ClipCommand::ImportPreparedSessionAudioClip {
                track,
                scene,
                name,
                path,
                source_sample_rate,
                source_frames,
                playback_frames,
                conversion_version,
                source_start,
                source_end,
                repeat,
            } => {
                let cycle = repeat.resolve(source_start, source_end)?;
                validate_conversion_metadata(
                    source_frames,
                    source_sample_rate,
                    playback_frames,
                    self.sample_rate,
                    conversion_version,
                )?;
                let asset = self.add_prepared_asset(
                    path,
                    source_sample_rate,
                    source_frames,
                    playback_frames,
                    conversion_version,
                )?;
                let created = self.apply(Command::from(ClipCommand::CreateSessionAudioClip {
                    track,
                    scene,
                    name,
                    asset,
                    source_start,
                    source_end,
                }))?;
                if let (Some(range), Created::SessionClip(clip)) = (cycle, created) {
                    self.apply(Command::from(ClipCommand::SetSessionAudioClipLoop {
                        clip,
                        loop_range: Some(range),
                    }))?;
                }
                Ok(created)
            }
            ClipCommand::ImportExistingAudio { asset, placement } => {
                self.apply_existing_audio_import(asset, placement)
            }
            ClipCommand::AddAsset {
                path,
                sample_rate,
                frames,
            } => {
                if sample_rate != self.sample_rate {
                    return Err(Invalid(
                        "media rate differs; prepared conversion is required",
                    ));
                }
                let frames = converted_frame_count(frames, sample_rate, self.sample_rate)?;
                self.add_prepared_asset(path, sample_rate, frames, frames, IDENTITY_CONVERSION)
                    .map(Created::Asset)
            }
            ClipCommand::RelinkAssets(relinks) => {
                if relinks.is_empty() || relinks.len() > crate::MAX_ASSETS {
                    return Err(Invalid(
                        "relink needs between one and the asset limit of files",
                    ));
                }
                let mut seen = std::collections::BTreeSet::new();
                for (id, path) in &relinks {
                    if !seen.insert(*id) {
                        return Err(Invalid("relink names an asset twice"));
                    }
                    if !self.asset_offline(*id) {
                        return Err(Invalid("only missing media can be relinked"));
                    }
                    if !path.is_absolute() {
                        return Err(Invalid("relinked media path must be absolute"));
                    }
                    self.assets
                        .get(id)
                        .ok_or(Invalid("media no longer exists"))?;
                }
                for (id, path) in relinks {
                    if let Some(asset) = self.assets.get_mut(&id) {
                        asset.path = path;
                    }
                    self.offline_assets.remove(&id);
                }
                Ok(Created::None)
            }
            ClipCommand::RemoveAsset(id) => {
                if self.device_uses_asset(id) {
                    return Err(Invalid("media is still referenced by a device"));
                }
                if self
                    .tracks
                    .iter()
                    .any(|t| t.frozen.is_some_and(|freeze| freeze.asset == id))
                {
                    return Err(Invalid("media is still referenced by a frozen track"));
                }
                if self
                    .tracks
                    .iter()
                    .flat_map(Track::clips)
                    .any(|c| c.referenced_assets().any(|asset| asset == id))
                    || self.session.cells.iter().any(|cell| {
                        matches!(&cell.content, crate::SessionCellContent::Audio(clip) if clip.referenced_assets().any(|asset|asset==id))
                    })
                {
                    return Err(Invalid("media is still referenced by a clip"));
                }
                self.assets
                    .remove(&id)
                    .ok_or(Invalid("media no longer exists"))?;
                if self.asset_offline(id) {
                    self.offline_assets.remove(&id);
                }
                Ok(Created::None)
            }
            _ => Err(Invalid("not an import or asset edit command")),
        }
    }
}
