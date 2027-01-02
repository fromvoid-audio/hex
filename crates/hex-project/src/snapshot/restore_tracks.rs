//! Restore and validate tracks, clips, devices, sends, and track-owned maps.

use super::restore::{RestoreCtx, TrackRestoreMaps};
use super::*;
use crate::edit::{interval_valid, name_valid};
use crate::{
    AssetId, Clip, ClipId, Device, DeviceId, Invalid, MAX_CLIPS, MAX_DEVICES,
    MAX_DEVICES_PER_TRACK, MidiClip, MidiNote, NoteId, Track, TrackContent, TrackId,
};
use std::{collections::BTreeSet, sync::Arc};

pub(super) fn restore_tracks(
    snapshot_tracks: Vec<TrackSnapshot>,
    ctx: &mut RestoreCtx<'_>,
    maps: TrackRestoreMaps,
) -> Result<Vec<Track>, Invalid> {
    let mut automatic_track_names = maps.automatic_track_names;
    let mut retained_source_paths = maps.retained_source_paths;
    let mut mixer_automation_map = maps.mixer_automation;
    let mut group_device_automation = maps.group_device_automation;
    let mut frozen_tracks_map = maps.frozen_tracks;
    let mut track_io_map = maps.track_io;
    let mut track_midi_processor_map = maps.track_midi_processors;
    let mark_type_ids = maps.mark_type_ids;
    let mut track_focal_ranges_map = maps.track_focal_ranges;
    let ids = &mut *ctx.ids;
    let max_id = &mut *ctx.max_id;
    let total_clips = &mut *ctx.total_clips;
    let total_devices = &mut *ctx.total_devices;
    let total_notes = &mut *ctx.total_notes;
    let assets = ctx.assets;
    let return_ids = ctx.return_ids;
    let project = ctx.project;

    let mut tracks = Vec::with_capacity(snapshot_tracks.len());
    for track in snapshot_tracks {
        insert_id(track.id, ids, max_id)?;
        name_valid(&track.name)?;
        if !track.gain.is_finite() || !(0.0..=2.0).contains(&track.gain) {
            return Err(Invalid("gain must be finite and within 0..2"));
        }
        if !track.balance.is_finite() || !(-1.0..=1.0).contains(&track.balance) {
            return Err(Invalid("balance must be finite and within -1..1"));
        }
        if track.devices.len() > MAX_DEVICES_PER_TRACK {
            return Err(Invalid("track device limit reached"));
        }
        match (track.instrument.as_ref(), track.instrument_position) {
            (Some(_), Some(position)) if position <= track.devices.len() => {}
            (None, None) => {}
            (Some(_), Some(_)) => {
                return Err(Invalid("instrument position exceeds effect count"));
            }
            (Some(_), None) => {
                return Err(Invalid("instrument position is missing"));
            }
            (None, Some(_)) => {
                return Err(Invalid("instrument position exists without instrument"));
            }
        }
        *total_devices = (*total_devices)
            .checked_add(track.devices.len())
            .ok_or(Invalid("device count overflow"))?;
        if *total_devices > MAX_DEVICES {
            return Err(Invalid("project device limit reached"));
        }
        let mut devices = Vec::with_capacity(track.devices.len());
        for device in track.devices {
            insert_id(device.id, ids, max_id)?;
            devices.push(Device {
                combined_automation: None,
                modulation: device.modulation,
                parent: device.parent.map(DeviceId),
                automation: device.automation,
                comparison: device.comparison,
                id: DeviceId(device.id),
                state: device.state,
                bypassed: device.bypassed,
            });
        }
        let instrument = if let Some(instrument) = track.instrument {
            let source = project
                .native_sources
                .iter()
                .find(|source| source.instrument().id().value() == instrument.id)
                .ok_or(Invalid("track instrument has no retained source"))?;
            let expected = source.instrument();
            if !instrument.automation.is_empty()
                || !instrument.modulation.is_empty()
                || expected.state() != &instrument.state
                || expected.bypassed() != instrument.bypassed
                || expected.comparison() != instrument.comparison.as_ref()
            {
                return Err(Invalid(
                    "track instrument projection differs from retained source",
                ));
            }
            Some(source.binding()?)
        } else {
            None
        };
        let content = restore_content(
            track.content,
            ids,
            max_id,
            total_clips,
            total_notes,
            assets,
            project,
        )?;
        if track.sends.len() > crate::MAX_RETURN_SENDS_PER_TRACK {
            return Err(Invalid("track return send limit reached"));
        }
        let mut send_targets = BTreeSet::new();
        let mut sends = Vec::with_capacity(track.sends.len());
        for send in track.sends {
            if !return_ids.contains(&send.return_track) {
                return Err(Invalid("send return target is missing"));
            }
            if !send_targets.insert(send.return_track) {
                return Err(Invalid("track return send targets must be unique"));
            }
            if !send.gain.is_finite() || !(0.0..=2.0).contains(&send.gain) || send.gain == 0.0 {
                return Err(Invalid(
                    "send gain must be finite, nonzero, and within 0..2",
                ));
            }
            sends.push(crate::SendLevel {
                return_track: crate::ReturnId(send.return_track),
                gain: send.gain,
            });
        }
        let (balance_lane, mute_lane, send_lanes) = if let Some(entry) =
            mixer_automation_map.remove(&track.id)
        {
            if entry.balance.is_empty() && entry.mute.is_empty() && entry.sends.is_empty() {
                return Err(Invalid("empty mixer automation entry is not allowed"));
            }
            let balance =
                crate::MixerAutomationLane::new(crate::MixerLaneTarget::Balance, entry.balance)?;
            let mute = crate::MixerAutomationLane::new(crate::MixerLaneTarget::Mute, entry.mute)?;
            if entry.sends.len() > crate::MAX_RETURN_SENDS_PER_TRACK
                || entry
                    .sends
                    .windows(2)
                    .any(|pair| pair[0].return_track >= pair[1].return_track)
            {
                return Err(Invalid(
                    "send automation lanes must have unique ascending return ids",
                ));
            }
            let mut send_lanes = Vec::with_capacity(entry.sends.len());
            for send in entry.sends {
                if send.points.is_empty() {
                    return Err(Invalid("empty send automation lane is not allowed"));
                }
                if !return_ids.contains(&send.return_track) {
                    return Err(Invalid("send automation return target is missing"));
                }
                let return_id = crate::ReturnId(send.return_track);
                let lane = crate::MixerAutomationLane::new(
                    crate::MixerLaneTarget::Send(return_id),
                    send.points,
                )?;
                send_lanes.push((return_id, lane));
            }
            (balance, mute, send_lanes)
        } else {
            (
                crate::MixerAutomationLane::default(),
                crate::MixerAutomationLane::default(),
                Vec::new(),
            )
        };
        let frozen = if let Some(entry) = frozen_tracks_map.remove(&track.id) {
            if track.kind == crate::TrackKind::Group {
                return Err(Invalid("group tracks cannot be frozen directly"));
            }
            let state = crate::TrackFreezeState {
                asset: AssetId(entry.asset),
                start: entry.start,
                duration: entry.duration,
                source_frames: entry.source_frames,
            };
            state.validate(assets)?;
            Some(state)
        } else {
            None
        };
        let (output_destination, input_monitoring) =
            if let Some(entry) = track_io_map.remove(&track.id) {
                if track.kind == crate::TrackKind::Group
                    && entry.monitoring != crate::InputMonitoring::Auto
                {
                    return Err(Invalid("group tracks do not support input monitoring"));
                }
                (entry.output, entry.monitoring)
            } else {
                (
                    crate::TrackOutputDestination::Default,
                    crate::InputMonitoring::Auto,
                )
            };
        let midi_processors = if let Some(devices) = track_midi_processor_map.remove(&track.id) {
            if track.kind == crate::TrackKind::Group {
                return Err(Invalid("group tracks cannot host a midi processor"));
            }
            if devices.len() > crate::MAX_MIDI_PROCESSORS_PER_TRACK {
                return Err(Invalid("track midi processor limit reached"));
            }
            let mut restored = Vec::with_capacity(devices.len());
            for device in devices {
                if device.parent.is_some() {
                    return Err(Invalid("midi processor must be a serial root"));
                }
                *total_devices = (*total_devices)
                    .checked_add(1)
                    .ok_or(Invalid("device count overflow"))?;
                if *total_devices > MAX_DEVICES {
                    return Err(Invalid("project device limit reached"));
                }
                insert_id(device.id, ids, max_id)?;
                restored.push(Device {
                    combined_automation: None,
                    modulation: device.modulation,
                    parent: None,
                    automation: device.automation,
                    comparison: device.comparison,
                    id: DeviceId(device.id),
                    state: device.state,
                    bypassed: device.bypassed,
                });
            }
            restored
        } else {
            Vec::new()
        };
        let focal_ranges = match track_focal_ranges_map.remove(&track.id) {
            Some(ranges) => crate::focal_points::snapshot_ranges(ranges, &mark_type_ids)?,
            None => Default::default(),
        };
        tracks.push(Track::from_data(crate::TrackData {
            group_output_mutes: crate::group_output_mute::snapshot_ranges(
                track.kind,
                track.group_output_mutes,
            )?,
            focal_ranges,
            tags: crate::track_tags::snapshot_list(track.tags)?,
            kind: track.kind,
            parent_group: track.parent_group.map(TrackId),
            group_track_limit: None,
            color: track.color,
            gain_lane: crate::GainLane::new(
                track.gain_envelope,
                track.gain_touch_spans,
                track.gain_touch_epoch,
            )?,
            balance_lane,
            mute_lane,
            send_lanes,
            group_device_automation: group_device_automation
                .remove(&track.id)
                .unwrap_or_default(),
            frozen,
            output_destination,
            input_monitoring,
            id: TrackId(track.id),
            name: track.name,
            automatic_name: automatic_track_names.remove(&track.id),
            gain: track.gain,
            balance: track.balance,
            muted: track.muted,
            soloed: track.soloed,
            solo_locked: false,
            processing_bypassed: false,
            automation_mode: crate::AutomationMode::Read,
            devices,
            out_device_count: 0,
            midi_processors,
            instrument,
            retained_source_path: retained_source_paths.remove(&track.id),
            instrument_position: track.instrument_position,
            content: content.into(),
            sends,
        }));
    }

    if !automatic_track_names.is_empty() {
        return Err(Invalid("automatic track name owner is missing"));
    }
    if !retained_source_paths.is_empty() {
        return Err(Invalid("retained source path owner is missing"));
    }
    if !group_device_automation.is_empty() {
        return Err(Invalid("group device automation track owner is missing"));
    }
    if !mixer_automation_map.is_empty() {
        return Err(Invalid("mixer automation track owner is missing"));
    }
    if !frozen_tracks_map.is_empty() {
        return Err(Invalid("frozen track owner is missing"));
    }
    if !track_io_map.is_empty() {
        return Err(Invalid("track io owner is missing"));
    }
    if !track_midi_processor_map.is_empty() {
        return Err(Invalid("track midi processor owner is missing"));
    }
    if !track_focal_ranges_map.is_empty() {
        return Err(Invalid("track focal ranges owner is missing"));
    }
    let mut total_mixer_points = 0_usize;
    for track in &tracks {
        total_mixer_points = total_mixer_points
            .checked_add(track.balance_lane.points.len())
            .and_then(|n| n.checked_add(track.mute_lane.points.len()))
            .ok_or(Invalid("mixer automation point count overflow"))?;
        for (_, lane) in &track.send_lanes {
            total_mixer_points = total_mixer_points
                .checked_add(lane.points.len())
                .ok_or(Invalid("mixer automation point count overflow"))?;
        }
    }
    if total_mixer_points > crate::MAX_MIXER_AUTOMATION_POINTS {
        return Err(Invalid("project mixer automation point limit reached"));
    }

    Ok(tracks)
}

pub(super) fn restore_audio(
    clip: crate::ClipSnapshot,
    ids: &mut BTreeSet<u64>,
    max_id: &mut u64,
    assets: &std::collections::BTreeMap<AssetId, crate::Asset>,
) -> Result<Clip, Invalid> {
    insert_id(clip.id, ids, max_id)?;
    name_valid(&clip.name)?;
    let media = assets
        .get(&AssetId(clip.asset))
        .ok_or(Invalid("clip media reference is missing"))?;
    interval_valid(
        clip.start,
        clip.duration,
        clip.source_offset,
        clip.source_length,
        media,
    )?;
    clip.fade.validate_segment(clip.duration)?;
    if (clip.looping && clip.source_phase >= clip.source_length)
        || (!clip.looping && clip.source_phase != 0)
    {
        return Err(Invalid("clip source phase is outside its source interval"));
    }
    Ok(Clip {
        active: clip.active,
        name: clip.name.into(),
        flavor: clip.flavor,
        id: ClipId(clip.id),
        asset: AssetId(clip.asset),
        start: clip.start,
        duration: clip.duration,
        source_offset: clip.source_offset,
        source_length: clip.source_length,
        looping: clip.looping,
        source_phase: clip.source_phase,
        edit: clip.edit.map(Arc::new),
        fade: clip.fade,
        gain: clip.gain,
    })
}

pub(super) fn restore_content(
    input: TrackContentSnapshot,
    ids: &mut BTreeSet<u64>,
    max_id: &mut u64,
    total_clips: &mut usize,
    total_notes: &mut usize,
    assets: &std::collections::BTreeMap<AssetId, crate::Asset>,
    project: &crate::Project,
) -> Result<TrackContent, Invalid> {
    let (audio_clips, midi_clips) = input.into_parts();
    let track_clip_count = audio_clips
        .len()
        .checked_add(midi_clips.len())
        .ok_or(Invalid("clip count overflow"))?;
    *total_clips = (*total_clips)
        .checked_add(track_clip_count)
        .ok_or(Invalid("clip count overflow"))?;
    if *total_clips > MAX_CLIPS {
        return Err(Invalid("clip limit reached"));
    }
    let mut compiled_audio = Vec::with_capacity(audio_clips.len());
    for clip in audio_clips {
        compiled_audio.push(restore_audio(clip, ids, max_id, assets)?);
    }
    let mut compiled_midi = Vec::with_capacity(midi_clips.len());
    for clip in midi_clips {
        insert_id(clip.id, ids, max_id)?;
        name_valid(&clip.name)?;
        let start = crate::BeatTime::from_raw(clip.start_raw);
        let length = crate::BeatTime::from_raw(clip.length_raw);
        let source_length = crate::BeatTime::from_raw(clip.source_length_raw);
        let source_start = crate::BeatTime::from_raw(clip.source_start_raw);
        let loop_start = crate::BeatTime::from_raw(clip.loop_start_raw);
        let loop_end = crate::BeatTime::from_raw(clip.loop_end_raw);
        crate::midi::validate_clip(start, length)?;
        if let Some(g) = &clip.generator {
            g.validate(source_length)?;
        }
        crate::midi::validate_source_boundary(
            source_length,
            source_start,
            loop_start,
            loop_end,
            clip.looping,
            clip.one_shot_boundary,
        )?;
        let alias_content = project.aliases.midi_content(ClipId(clip.id))?;
        if let Some(content) = &alias_content
            && (!clip.notes.is_empty()
                || !clip.expression_lanes.is_empty()
                || content.source_length != source_length)
        {
            return Err(Invalid(
                "alias midi member contains inline notes, expression lanes, or wrong extent",
            ));
        }
        *total_notes = (*total_notes)
            .checked_add(clip.notes.len())
            .ok_or(Invalid("note count overflow"))?;
        if *total_notes > crate::midi_note_capacity() {
            return Err(Invalid("note limit reached"));
        }
        let mut notes = Vec::with_capacity(clip.notes.len());
        for note in clip.notes {
            insert_id(note.id, ids, max_id)?;
            let note_start = crate::BeatTime::from_raw(note.start_raw);
            let duration = crate::BeatTime::from_raw(note.duration_raw);
            crate::midi::validate_note(
                note_start,
                duration,
                source_length,
                note.pitch,
                note.channel,
                note.velocity,
            )?;
            note.expression.validate()?;
            crate::midi::validate_note_expression_points(&note.expression_points, duration)?;
            notes.push(MidiNote {
                id: NoteId(note.id),
                active: note.active,
                start: note_start,
                duration,
                pitch: note.pitch,
                channel: note.channel,
                velocity: note.velocity,
                expression: note.expression,
                expression_points: note.expression_points,
            });
        }
        crate::midi_note_overwrite::validate_occupancy(&notes)?;
        crate::midi::validate_expression_lanes(&clip.expression_lanes, source_length)?;
        clip.volume.validate_source_length(source_length)?;
        clip.playback_offset_raw
            .checked_add(length.raw())
            .ok_or(Invalid("midi playback window end overflow"))?;
        if let Some(view) = clip.content_view
            && view.length()? != length.raw()
        {
            return Err(Invalid("midi content window differs from placement"));
        }
        compiled_midi.push(MidiClip {
            content_view: clip.content_view,
            active: clip.active,
            playback_offset: crate::BeatTime::from_raw(clip.playback_offset_raw),
            volume: clip.volume.clone(),
            name: clip.name.as_str().into(),
            flavor: clip.flavor,
            id: ClipId(clip.id),
            start,
            length,
            source: std::sync::Arc::new(crate::MidiSource {
                content: alias_content.unwrap_or_else(|| {
                    std::sync::Arc::new(crate::MidiContent {
                        source_length,
                        notes,
                        expression_lanes: clip.expression_lanes,
                    })
                }),
                one_shot_boundary: clip.one_shot_boundary,
                pattern_mode: clip.pattern_mode,
                generator: clip.generator.map(std::sync::Arc::new),
                pattern_lengths: crate::MidiSource::validated_pattern_lengths(
                    clip.pattern_lengths,
                )?,
                source_start,
                loop_start,
                loop_end,
                looping: clip.looping,
            }),
        });
    }
    let content = TrackContent {
        audio_clips: compiled_audio,
        midi_clips: compiled_midi,
    };
    Ok(content)
}
