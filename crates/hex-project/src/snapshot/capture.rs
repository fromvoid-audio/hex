//! Capture a live `Project` into a validated metadata `Snapshot`.

use super::*;
use crate::{Project, TrackId};

impl From<&crate::MidiNote> for MidiNoteSnapshot {
    fn from(note: &crate::MidiNote) -> Self {
        Self {
            id: note.id.value(),
            active: note.active,
            start_raw: note.start.raw(),
            duration_raw: note.duration.raw(),
            pitch: note.pitch,
            channel: note.channel,
            velocity: note.velocity,
            expression: note.expression,
            expression_points: note.expression_points.clone(),
        }
    }
}

impl Project {
    fn snapshot_content(&self, content: &crate::TrackContent) -> TrackContentSnapshot {
        TrackContentSnapshot::Hybrid {
            audio_clips: content
                .audio_clips
                .iter()
                .map(|clip| ClipSnapshot {
                    active: clip.active,
                    name: clip.name().to_owned(),
                    flavor: clip.flavor,
                    id: clip.id.0,
                    asset: clip.asset.0,
                    start: clip.start,
                    duration: clip.duration,
                    source_offset: clip.source_offset,
                    source_length: clip.source_length,
                    looping: clip.looping,
                    source_phase: clip.source_phase,
                    edit: clip.audio_edit().cloned(),
                    fade: clip.fade,
                    gain: clip.gain,
                })
                .collect(),
            midi_clips: content
                .midi_clips
                .iter()
                .map(|clip| {
                    let (notes, expression_lanes) =
                        self.snapshot_midi_events(clip.id, &clip.source);
                    MidiClipSnapshot {
                        content_view: clip.content_view,
                        active: clip.active,
                        playback_offset_raw: clip.playback_offset.raw(),
                        one_shot_boundary: clip.source.one_shot_boundary,
                        pattern_mode: clip.source.pattern_mode,
                        generator: clip.source.generator().cloned(),
                        pattern_lengths: clip.source.pattern_lengths.clone(),
                        volume: clip.volume.clone(),
                        name: clip.name().to_owned(),
                        flavor: clip.flavor,
                        id: clip.id.0,
                        start_raw: clip.start.raw(),
                        length_raw: clip.length.raw(),
                        source_length_raw: clip.source.source_length.raw(),
                        source_start_raw: clip.source.source_start.raw(),
                        loop_start_raw: clip.source.loop_start.raw(),
                        loop_end_raw: clip.source.loop_end.raw(),
                        looping: clip.source.looping,
                        notes,
                        expression_lanes,
                    }
                })
                .collect(),
        }
    }

    fn snapshot_midi_events(
        &self,
        id: crate::ClipId,
        source: &crate::MidiSource,
    ) -> (Vec<MidiNoteSnapshot>, Vec<crate::MidiExpressionLane>) {
        // The alias inventory owns these events for every linked placement.
        if self.clip_alias(id).is_some() {
            return (Vec::new(), Vec::new());
        }
        (
            source.notes.iter().map(MidiNoteSnapshot::from).collect(),
            source.expression_lanes.clone(),
        )
    }

    /// Copy editable metadata for a control-side storage or interchange adapter.
    pub fn snapshot(&self) -> Snapshot {
        self.capture_snapshot(self.tracks(), &self.session, self.aliases.snapshot())
    }

    /// Start an isolated Arrangement render without copying Console cells.
    /// Shared sources remain available for projecting a selected Console clip.
    /// Call `Snapshot::retain_clip_aliases_after_projection` before restoring.
    pub fn snapshot_for_bounce(&self) -> Snapshot {
        self.bounce_snapshot_for_tracks(self.tracks(), self.aliases.snapshot())
    }

    /// Start an isolated single-track render with its track-owned inventories.
    /// As with [`Self::snapshot_for_bounce`], project shared sources before restoring.
    pub fn snapshot_for_track_bounce(&self, id: TrackId) -> Result<Snapshot, crate::Invalid> {
        let track = self
            .track(id)
            .ok_or(crate::Invalid("bounce track no longer exists"))?;
        let arrangement = track
            .clips()
            .iter()
            .map(crate::Clip::id)
            .chain(track.midi_clips().iter().map(crate::MidiClip::id));
        // Console cells are materialized by the render adapter after this snapshot.
        let console = self
            .session_cells()
            .iter()
            .filter(|cell| cell.track() == id)
            .filter_map(|cell| match cell.content() {
                crate::SessionCellContent::Audio(clip) => Some(clip.id()),
                crate::SessionCellContent::Midi(clip) => Some(clip.id()),
                crate::SessionCellContent::Stop => None,
            });
        let aliases = self
            .aliases
            .snapshot_for_clips(arrangement.chain(console))?;
        Ok(self.bounce_snapshot_for_tracks(std::slice::from_ref(track), aliases))
    }

    fn bounce_snapshot_for_tracks(
        &self,
        tracks: &[crate::Track],
        aliases: crate::ClipAliasesSnapshot,
    ) -> Snapshot {
        let mut snapshot = self.capture_snapshot(tracks, &crate::SessionGrid::default(), aliases);
        if snapshot.groove_pool.has_links() && tracks.len() != self.tracks().len() {
            let ids = tracks
                .iter()
                .flat_map(|t| {
                    t.clips()
                        .iter()
                        .map(|c| c.id().value())
                        .chain(t.midi_clips().iter().map(|c| c.id().value()))
                })
                .collect();
            snapshot.groove_pool.retain_links(&ids);
        }
        snapshot.track_sounds.clear();
        for section in &mut snapshot.arrangement_sections {
            section.linked_scene = None;
        }
        snapshot.reference_track = None;
        self.flatten_group_device_automation(&mut snapshot);
        snapshot
    }

    fn capture_snapshot(
        &self,
        tracks: &[crate::Track],
        grid: &crate::SessionGrid,
        aliases: crate::ClipAliasesSnapshot,
    ) -> Snapshot {
        Snapshot {
            aliases,
            native_sources: self
                .native_sources
                .iter()
                .map(crate::NativeSourceSnapshot::from)
                .collect(),
            arrangement_sections: self
                .arrangement_sections
                .iter()
                .map(crate::ArrangementSectionSnapshot::from)
                .collect(),
            auto_first_section: self.auto_first_section.into(),
            track_sounds: self.track_sounds().to_vec(),
            review_markers: self.review_markers().to_vec(),
            arrangement_locators: self.arrangement_locators().iter().map(Into::into).collect(),
            tuning: self.tuning,
            audio_feeds: self
                .audio_feeds
                .iter()
                .map(|f| crate::AudioFeedSnapshot {
                    id: f.id().value(),
                    source: f.source(),
                    destination: f.destination().value(),
                    gain: f.gain(),
                })
                .collect(),
            sidechains: self
                .sidechains
                .iter()
                .map(|route| crate::SidechainRouteSnapshot {
                    device: route.device.value(),
                    source: route.source.value(),
                })
                .collect(),
            device_output_routes: self
                .device_output_routes
                .iter()
                .map(|route| crate::DeviceOutputRouteSnapshot {
                    device: route.device.value(),
                    bus_index: route.bus_index,
                    destination: route.destination.into_routing_owner(),
                })
                .collect(),
            midi_routes: self
                .midi_routes
                .iter()
                .map(|r| crate::MidiRouteSnapshot {
                    id: r.id().value(),
                    source: r.source().value(),
                    destination: r.destination().value(),
                })
                .collect(),
            return_feeds: self
                .routing
                .iter()
                .map(|feed| crate::ReturnFeedSnapshot {
                    id: feed.id.value(),
                    source: feed.source.value(),
                    destination: feed.destination.value(),
                    gain: feed.gain,
                })
                .collect(),
            automatic_track_names: tracks
                .iter()
                .filter(|track| track.automatic_name)
                .map(|track| track.id.0)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            retained_source_paths: tracks
                .iter()
                .filter(|track| track.retained_source_path)
                .map(|track| track.id.0)
                .collect::<BTreeSet<_>>()
                .into_iter()
                .collect(),
            group_device_automation: {
                let mut entries: Vec<_> = tracks
                    .iter()
                    .flat_map(|track| {
                        track.group_device_automation.iter().map(|entry| {
                            crate::TrackDeviceAutomationSnapshot {
                                track: track.id.0,
                                device: entry.device.value(),
                                lanes: entry.lanes.clone(),
                            }
                        })
                    })
                    .collect();
                entries.sort_by_key(|entry| (entry.track, entry.device));
                entries
            },
            mixer_automation: {
                let mut entries: Vec<_> = tracks
                    .iter()
                    .filter(|track| track.has_mixer_automation())
                    .map(|track| crate::TrackMixerAutomationSnapshot {
                        track: track.id.0,
                        balance: track.balance_lane.points.clone(),
                        mute: track.mute_lane.points.clone(),
                        sends: track
                            .send_lanes
                            .iter()
                            .map(|(return_id, lane)| crate::SendAutomationSnapshot {
                                return_track: return_id.value(),
                                points: lane.points.clone(),
                            })
                            .collect(),
                    })
                    .collect();
                entries.sort_by_key(|entry| entry.track);
                entries
            },
            frozen_tracks: {
                let mut entries: Vec<_> = tracks
                    .iter()
                    .filter_map(|track| {
                        track.frozen.map(|freeze| crate::FrozenTrackSnapshot {
                            track: track.id.0,
                            asset: freeze.asset.value(),
                            start: freeze.start,
                            duration: freeze.duration,
                            source_frames: freeze.source_frames,
                        })
                    })
                    .collect();
                entries.sort_by_key(|entry| entry.track);
                entries
            },
            track_io: {
                let mut entries: Vec<_> = tracks
                    .iter()
                    .filter(|track| track.has_custom_io())
                    .map(|track| crate::TrackIoSnapshot {
                        track: track.id.0,
                        output: track.output_destination,
                        monitoring: track.input_monitoring,
                    })
                    .collect();
                entries.sort_by_key(|entry| entry.track);
                entries
            },
            clip_follow_actions: crate::session::clip_follow::capture(grid),
            console_pads: crate::session::console_pads::capture(grid),
            scene_lead_ins: crate::session::scene_lead_in::capture(grid),
            scene_recalls: crate::session::scene_recall::capture(grid),
            scene_follow_actions: {
                let mut entries: Vec<_> = grid
                    .scenes
                    .iter()
                    .filter_map(|scene| match scene.follow_action {
                        crate::SceneFollowAction::None => None,
                        crate::SceneFollowAction::NextScene { after_bars } => {
                            Some(crate::SceneFollowActionSnapshot {
                                scene: scene.id.value(),
                                after_bars,
                            })
                        }
                    })
                    .collect();
                entries.sort_by_key(|entry| entry.scene);
                entries
            },
            track_midi_processors: {
                let mut entries: Vec<_> = tracks
                    .iter()
                    .flat_map(|track| {
                        track
                            .midi_processors
                            .iter()
                            .map(|device| TrackMidiProcessorSnapshot {
                                track: track.id.0,
                                device: DeviceSnapshot {
                                    modulation: device.modulation.clone(),
                                    parent: device.parent.map(|id| id.value()),
                                    automation: device.automation().to_vec(),
                                    comparison: device.comparison.clone(),
                                    id: device.id.0,
                                    state: device.state.clone(),
                                    bypassed: device.bypassed,
                                },
                            })
                    })
                    .collect();
                entries.sort_by_key(|entry| entry.track);
                entries
            },
            device_chain_out_sections: {
                let mut entries = Vec::new();
                if self.main_out_device_count() > 0 {
                    entries.push(crate::DeviceChainOutSectionSnapshot {
                        owner: crate::DeviceChainOwnerSnapshot::Main,
                        count: self.main_out_device_count(),
                    });
                }
                for ret in &*self.returns {
                    if ret.out_device_count() > 0 {
                        entries.push(crate::DeviceChainOutSectionSnapshot {
                            owner: crate::DeviceChainOwnerSnapshot::Return(ret.id.value()),
                            count: ret.out_device_count(),
                        });
                    }
                }
                for track in tracks {
                    if track.out_device_count() > 0 {
                        entries.push(crate::DeviceChainOutSectionSnapshot {
                            owner: crate::DeviceChainOwnerSnapshot::Track(track.id.value()),
                            count: track.out_device_count(),
                        });
                    }
                }
                entries.sort_by_key(|entry| entry.owner);
                entries
            },
            group_track_limits: {
                let mut entries: Vec<_> = tracks
                    .iter()
                    .filter_map(|track| {
                        track
                            .group_track_limit()
                            .map(|limit| crate::GroupTrackLimitSnapshot {
                                track: track.id.value(),
                                limit,
                            })
                    })
                    .collect();
                entries.sort_by_key(|entry| entry.track);
                entries
            },
            solo_locked_tracks: {
                let mut ids: Vec<_> = tracks
                    .iter()
                    .filter(|track| track.solo_locked())
                    .map(|track| track.id.value())
                    .collect();
                ids.sort_unstable();
                ids
            },
            processing_bypassed_tracks: {
                let mut ids: Vec<_> = tracks
                    .iter()
                    .filter(|track| track.processing_bypassed())
                    .map(|track| track.id.value())
                    .collect();
                ids.sort_unstable();
                ids
            },
            main_processing_bypassed: self.main_processing_bypassed,
            main_mono: self.main_mono,
            automation_modes: self.automation_mode_snapshot_entries(),
            reference_track: self
                .reference_track
                .as_deref()
                .map(crate::ReferenceTrackSnapshot::from),
            tag_colors: self.tag_colors().clone(),
            mark_types: self
                .mark_types()
                .iter()
                .map(|mt| crate::MarkTypeSnapshot {
                    id: mt.id().value(),
                    name: mt.name().to_owned(),
                    color: mt.color(),
                })
                .collect(),
            track_focal_ranges: {
                let mut entries: Vec<_> = tracks
                    .iter()
                    .filter(|track| !track.focal_ranges().is_empty())
                    .map(|track| crate::TrackFocalRangesSnapshot {
                        track: track.id.0,
                        ranges: track
                            .focal_ranges()
                            .iter()
                            .map(|range| crate::FocalRangeSnapshot {
                                start: range.start(),
                                end: range.end(),
                                mark_type: range.mark_type().value(),
                            })
                            .collect(),
                    })
                    .collect();
                entries.sort_by_key(|entry| entry.track);
                entries
            },
            import_provenance: self.import_provenance.clone(),
            sample_rate: self.sample_rate,
            sample_rate_mode: self.sample_rate_mode,
            next_id: self.next_id,
            assets: self
                .assets
                .values()
                .map(|asset| AssetSnapshot {
                    original_source: asset.original_source,
                    source_fingerprint: asset.source_fingerprint,
                    id: asset.id.0,
                    path: asset.path.clone(),
                    source_sample_rate: asset.source_sample_rate,
                    source_frames: asset.source_frames,
                    playback_frames: asset.playback_frames,
                    conversion_version: asset.conversion_version,
                })
                .collect(),
            tracks: tracks
                .iter()
                .map(|track| TrackSnapshot {
                    group_output_mutes: track.group_output_mutes().to_vec(),
                    tags: track
                        .tags
                        .iter()
                        .map(|tag| tag.as_str().to_owned())
                        .collect(),
                    kind: track.kind,
                    parent_group: track.parent_group.map(TrackId::value),
                    color: track.color,
                    gain_envelope: track.gain_lane.base.clone(),
                    gain_touch_spans: track.gain_lane.spans.clone(),
                    gain_touch_epoch: track.gain_lane.recording_epoch,
                    id: track.id.0,
                    name: track.name.clone(),
                    gain: track.gain,
                    balance: track.balance,
                    muted: track.muted,
                    soloed: track.soloed,
                    devices: track
                        .devices
                        .iter()
                        .map(|device| DeviceSnapshot {
                            modulation: device.modulation.clone(),
                            parent: device.parent.map(|id| id.value()),
                            automation: device.automation().to_vec(),
                            comparison: device.comparison.clone(),
                            id: device.id.value(),
                            bypassed: device.bypassed,
                            state: device.state.clone(),
                        })
                        .collect(),
                    instrument: track.instrument.as_ref().map(|instrument| DeviceSnapshot {
                        modulation: Default::default(),
                        parent: instrument.parent.map(|id| id.value()),
                        automation: Vec::new(),
                        comparison: instrument.comparison.clone(),
                        id: instrument.id.value(),
                        bypassed: instrument.bypassed,
                        state: instrument.state.clone(),
                    }),
                    instrument_position: track.instrument_position,
                    content: self.snapshot_content(&track.content),
                    sends: track
                        .sends
                        .iter()
                        .map(|send| SendLevelSnapshot {
                            return_track: send.return_track.value(),
                            gain: send.gain,
                        })
                        .collect(),
                })
                .collect(),
            return_tracks: self
                .returns
                .iter()
                .map(|track| ReturnTrackSnapshot {
                    pre_fader: track.pre_fader,
                    id: track.id.value(),
                    name: track.name.clone(),
                    gain: track.gain,
                    muted: track.muted,
                    devices: track
                        .devices
                        .iter()
                        .map(|device| DeviceSnapshot {
                            modulation: device.modulation.clone(),
                            parent: device.parent.map(|id| id.value()),
                            automation: device.automation().to_vec(),
                            comparison: device.comparison.clone(),
                            id: device.id.value(),
                            bypassed: device.bypassed,
                            state: device.state.clone(),
                        })
                        .collect(),
                })
                .collect(),
            session: SessionSnapshot {
                scenes: grid
                    .scenes
                    .iter()
                    .map(|scene| SceneSnapshot {
                        timeline: scene.timeline().map(|t| SceneTimelineSnapshot {
                            length_raw: t.length().raw(),
                            frames: t.frames(),
                            color: t.color(),
                            lanes: t
                                .lanes()
                                .map(|(track, content)| {
                                    (track.value(), self.snapshot_content(content))
                                })
                                .collect(),
                        }),
                        alternative_origin: scene.alternative_origin().map(crate::SectionId::value),
                        id: scene.id.value(),
                        name: scene.name.clone(),
                    })
                    .collect(),
                cells: grid
                    .cells
                    .iter()
                    .map(|cell| SessionCellSnapshot {
                        track: cell.track.value(),
                        scene: cell.scene.value(),
                        content: match &cell.content {
                            crate::SessionCellContent::Stop => SessionCellContentSnapshot::Stop,
                            crate::SessionCellContent::Midi(clip) => {
                                let (notes, expression_lanes) =
                                    self.snapshot_midi_events(clip.id, &clip.source);
                                SessionCellContentSnapshot::Midi(SessionMidiClipSnapshot {
                                    content_view: clip.content_view(),
                                    return_length_raw: clip.return_length().map(|b| b.raw()),
                                    active: clip.active,
                                    playback_offset_raw: clip.playback_offset.raw(),
                                    volume: clip.volume.clone(),
                                    flavor: clip.flavor,
                                    id: clip.id.value(),
                                    name: clip.name().to_owned(),
                                    source: MidiSourceSnapshot {
                                        one_shot_boundary: clip.source.one_shot_boundary,
                                        pattern_mode: clip.source.pattern_mode,
                                        generator: clip.source.generator().cloned(),
                                        pattern_lengths: clip.source.pattern_lengths.clone(),
                                        source_length_raw: clip.source.source_length.raw(),
                                        source_start_raw: clip.source.source_start.raw(),
                                        loop_start_raw: clip.source.loop_start.raw(),
                                        loop_end_raw: clip.source.loop_end.raw(),
                                        looping: clip.source.looping,
                                        notes,
                                        expression_lanes,
                                    },
                                })
                            }
                            crate::SessionCellContent::Audio(clip) if clip.launch_repeats() => {
                                SessionCellContentSnapshot::CyclingAudioPlacement(Box::new(
                                    clip.body.retained_snapshot(),
                                ))
                            }
                            crate::SessionCellContent::Audio(clip) if clip.complete => {
                                SessionCellContentSnapshot::AudioPlacement(Box::new(
                                    clip.body.retained_snapshot(),
                                ))
                            }
                            crate::SessionCellContent::Audio(clip) => {
                                SessionCellContentSnapshot::Audio(SessionAudioClipSnapshot {
                                    active: clip.active(),
                                    flavor: clip.flavor(),
                                    id: clip.id().value(),
                                    name: clip.name().to_owned(),
                                    asset: clip.asset().value(),
                                    source_start: clip.source_start(),
                                    source_end: clip.source_end(),
                                    loop_range: clip.loop_range(),
                                    gain: clip.gain(),
                                })
                            }
                        },
                    })
                    .collect(),
            },
            loop_region: self.loop_region,
            main_devices: self
                .main_devices
                .iter()
                .map(|device| DeviceSnapshot {
                    modulation: device.modulation.clone(),
                    parent: device.parent.map(|id| id.value()),
                    automation: device.automation().to_vec(),
                    comparison: device.comparison.clone(),
                    id: device.id.value(),
                    bypassed: device.bypassed,
                    state: device.state.clone(),
                })
                .collect(),
            master_gain: self.master_gain,
            target_gain_db: self.target_gain_db,
            automation_write_style: self.automation_write_style,
            groove_pool: self.groove_pool.clone(),
            metronome_settings: self.metronome_settings,
            scene_metronome: self.scene_metronome.clone(),
            tempo_points: self.tempo_map.points().to_vec(),
            meter_points: self.meter_map.points().to_vec(),
        }
    }
}
