//! Isolated source rendering for [`BounceTarget::PasteClipboard`] (`Shift+V`).
//!
//! Renders captured Arrangement clipboard material (whole clips or a time
//! range) through its surviving source track(s)'s instruments and effects at
//! the paste frame, merging multi-track sources into one stereo float32 WAV
//! without modifying the live project.
use super::group_instruments::InstrumentGroups;
use super::isolate::sidechain_key_dependencies;
use crate::Project;
use hex_project::{BouncePasteSource, TrackContentSnapshot, TrackId};
use std::collections::{BTreeMap, BTreeSet};

/// Build an isolated bounce project containing only the clipboard's surviving
/// source tracks (plus any sidechain key dependencies), with all existing clips
/// cleared and the clipboard's captured material materialized at `start`.
pub(super) fn isolate_paste_clipboard(
    project: &Project,
    source: &BouncePasteSource,
    start: u64,
) -> Result<Project, String> {
    let source_track_ids: BTreeSet<TrackId> = source
        .source_tracks()
        .iter()
        .copied()
        .filter(|id| project.track(*id).is_some())
        .collect();
    let source_ids: BTreeSet<u64> = source_track_ids.iter().map(|id| id.value()).collect();
    let instrument_groups = InstrumentGroups::outside(project, &source_track_ids);
    let mut key_only = if project.sidechains().is_empty() || source_track_ids.is_empty() {
        BTreeMap::new()
    } else {
        sidechain_key_dependencies(project, &source_track_ids)
    };
    key_only.retain(|&track, _| !instrument_groups.keeps(track));
    let key_only = key_only;
    let mut snapshot = project.snapshot_for_bounce();
    snapshot.tracks.retain(|track| {
        source_ids.contains(&track.id)
            || key_only.contains_key(&track.id)
            || instrument_groups.keeps(track.id)
    });

    let single_source_id = (source_ids.len() == 1)
        .then(|| source_ids.iter().next().copied())
        .flatten();
    let has_midi = match source {
        BouncePasteSource::Clips(clipboard) => clipboard.contains_midi(),
        BouncePasteSource::Range(clipboard) => clipboard.contains_midi(),
    };
    let mut promoted_source_instrument: Option<(u64, u64)> = None;

    for track in &mut snapshot.tracks {
        track.sends.clear();
        track.soloed = false;
        if !source_ids.contains(&track.id) {
            continue;
        }
        match &mut track.content {
            TrackContentSnapshot::Audio(clips) => clips.clear(),
            TrackContentSnapshot::Instrument(clips) => clips.clear(),
            TrackContentSnapshot::Hybrid {
                audio_clips,
                midi_clips,
            } => {
                audio_clips.clear();
                midi_clips.clear();
            }
        }
        if single_source_id == Some(track.id)
            && has_midi
            && let Some(instrument_id) = track.instrument.as_ref().map(|i| i.id)
            && let Some(native_source) = snapshot.native_sources.iter().find(|s| {
                s.devices
                    .get(s.instrument_index)
                    .is_some_and(|d| d.id == instrument_id)
            })
            && native_source.receiver != Some(track.id)
            && !instrument_groups.is_player(track.id)
        {
            promoted_source_instrument = Some((track.id, instrument_id));
        }
        let parent_kept = track
            .parent_group
            .is_some_and(|parent| source_ids.contains(&parent));
        if single_source_id.is_some() {
            // Single source track: render post-device/pre-mixer at unity so the
            // destination track's live mixer owns gain/pan.
            track.parent_group = None;
            track.gain = 1.0;
            track.balance = 0.0;
            track.muted = false;
            track.gain_envelope.clear();
            track.gain_touch_spans.clear();
        } else if !parent_kept {
            // Multi-track merge: retain each source track's authored mix balance
            // while detaching any uncopied outer group wrapper.
            track.parent_group = None;
        }
    }

    if let Some((track_id, instrument_id)) = promoted_source_instrument
        && let Some(native_source) = snapshot.native_sources.iter_mut().find(|s| {
            s.devices
                .get(s.instrument_index)
                .is_some_and(|d| d.id == instrument_id)
        })
    {
        native_source.receiver = Some(track_id);
    }

    // Strip shared-source instruments on tracks that are neither the receiver
    // nor a promoted single contributor.
    let receivers: BTreeSet<(u64, u64)> = snapshot
        .native_sources
        .iter()
        .filter_map(|s| {
            let receiver = s.receiver?;
            let inst = s.devices.get(s.instrument_index)?.id;
            Some((receiver, inst))
        })
        .collect();
    for track in &mut snapshot.tracks {
        if !source_ids.contains(&track.id) {
            continue;
        }
        if let Some(inst_id) = track.instrument.as_ref().map(|i| i.id) {
            let is_shared = snapshot.native_sources.iter().any(|s| {
                s.devices
                    .get(s.instrument_index)
                    .is_some_and(|d| d.id == inst_id)
            });
            if is_shared
                && !instrument_groups.is_player(track.id)
                && !receivers.contains(&(track.id, inst_id))
            {
                track.instrument = None;
                track.instrument_position = None;
            }
        }
    }

    for native_source in &mut snapshot.native_sources {
        let Some(receiver) = native_source.receiver else {
            continue;
        };
        let instrument_id = native_source
            .devices
            .get(native_source.instrument_index)
            .map(|device| device.id);
        let retained_receiver = snapshot.tracks.iter().any(|track| {
            track.id == receiver
                && track
                    .instrument
                    .as_ref()
                    .is_some_and(|instrument| Some(instrument.id) == instrument_id)
        });
        if !retained_receiver {
            native_source.receiver = None;
        }
    }
    snapshot.retained_source_paths.retain(|id| {
        snapshot
            .tracks
            .iter()
            .find(|track| track.id == *id)
            .is_some_and(|track| {
                track.instrument.as_ref().is_some_and(|instrument| {
                    snapshot.native_sources.iter().any(|source| {
                        source.receiver == Some(*id)
                            && source
                                .devices
                                .get(source.instrument_index)
                                .is_some_and(|device| device.id == instrument.id)
                    })
                })
            })
    });

    let kept: BTreeSet<u64> = snapshot.tracks.iter().map(|t| t.id).collect();
    if !snapshot.sidechains.is_empty() || !snapshot.device_output_routes.is_empty() {
        let processors: BTreeSet<u64> = snapshot
            .tracks
            .iter()
            .flat_map(|track| track.devices.iter().chain(track.instrument.iter()))
            .map(|device| device.id)
            .collect();
        let key_only_processors: BTreeSet<u64> = snapshot
            .tracks
            .iter()
            .filter(|track| key_only.contains_key(&track.id))
            .flat_map(|track| track.devices.iter().chain(track.instrument.iter()))
            .map(|device| device.id)
            .collect();
        snapshot
            .sidechains
            .retain(|route| processors.contains(&route.device));
        snapshot.device_output_routes.retain(|route| {
            processors.contains(&route.device)
                && match route.destination {
                    hex_project::RoutingOwner::Main => !key_only_processors.contains(&route.device),
                    hex_project::RoutingOwner::Track(id) => {
                        if key_only_processors.contains(&route.device) {
                            key_only.contains_key(&id.value())
                        } else {
                            kept.contains(&id.value())
                        }
                    }
                    hex_project::RoutingOwner::Return(_) => false,
                }
        });
    }

    let parents: BTreeMap<u64, Option<u64>> = project
        .tracks()
        .iter()
        .map(|track| (track.id().value(), track.parent_group().map(TrackId::value)))
        .collect();
    for track in &mut snapshot.tracks {
        if source_ids.contains(&track.id) {
            if track
                .parent_group
                .is_some_and(|parent| !source_ids.contains(&parent))
            {
                track.parent_group = None;
            }
            continue;
        }
        let mut parent = track.parent_group;
        while let Some(id) = parent {
            if kept.contains(&id) {
                break;
            }
            parent = parents.get(&id).copied().flatten();
        }
        track.parent_group = parent;
    }

    if !key_only.is_empty() {
        let mut entries = Vec::new();
        for track in &snapshot.tracks {
            let Some(&live_output) = key_only.get(&track.id) else {
                continue;
            };
            let output = match live_output {
                hex_project::TrackOutputDestination::Track(dest)
                    if key_only.contains_key(&dest.value()) =>
                {
                    hex_project::TrackOutputDestination::Track(dest)
                }
                hex_project::TrackOutputDestination::Default
                    if track
                        .parent_group
                        .is_some_and(|parent| key_only.contains_key(&parent)) =>
                {
                    hex_project::TrackOutputDestination::Default
                }
                _ => hex_project::TrackOutputDestination::SendsOnly,
            };
            if output != hex_project::TrackOutputDestination::Default {
                entries.push(hex_project::TrackIoSnapshot {
                    track: track.id,
                    monitoring: hex_project::InputMonitoring::Auto,
                    output,
                });
            }
        }
        entries.sort_by_key(|entry| entry.track);
        snapshot.track_io = entries;
    } else {
        snapshot.track_io.clear();
    }

    snapshot
        .track_midi_processors
        .retain(|entry| kept.contains(&entry.track));
    snapshot.mark_types.clear();
    snapshot.track_focal_ranges.clear();
    snapshot.group_track_limits.clear();
    snapshot.solo_locked_tracks.clear();
    snapshot
        .processing_bypassed_tracks
        .retain(|track| kept.contains(track));
    snapshot.main_processing_bypassed = false;
    snapshot.main_mono = false;
    snapshot.return_tracks.clear();
    snapshot.main_devices.clear();
    if key_only.is_empty() {
        snapshot.audio_feeds.clear();
        snapshot.midi_routes.clear();
    } else {
        snapshot.audio_feeds.retain(|feed| {
            key_only.contains_key(&feed.destination)
                && matches!(
                    feed.source,
                    hex_project::RoutingOwner::Track(src) if key_only.contains_key(&src.value())
                )
        });
        snapshot.midi_routes.retain(|route| {
            key_only.contains_key(&route.destination) && key_only.contains_key(&route.source)
        });
    }
    snapshot.return_feeds.clear();
    // Clear destination-position mixer automation on source tracks so Range
    // clipboard materialization installs its captured automation cleanly.
    if !key_only.is_empty() {
        snapshot.mixer_automation.retain_mut(|entry| {
            entry.sends.clear();
            key_only.contains_key(&entry.track)
                && (!entry.balance.is_empty() || !entry.mute.is_empty())
        });
    } else {
        snapshot.mixer_automation.clear();
    }
    snapshot
        .frozen_tracks
        .retain(|entry| key_only.contains_key(&entry.track));
    snapshot.loop_region = None;
    snapshot.master_gain = 1.0;
    instrument_groups.neutralize(&mut snapshot);
    snapshot.retain_clip_aliases_after_projection();
    snapshot.retain_automatic_track_names_after_projection();
    snapshot.retain_device_chain_out_sections_after_projection();
    snapshot.retain_modulation_after_projection();

    let mut isolated_project = Project::from_snapshot(snapshot).map_err(|e| e.to_string())?;
    let offline: Vec<_> = project
        .offline_assets()
        .filter(|id| isolated_project.asset(*id).is_some())
        .collect();
    isolated_project = isolated_project
        .with_offline_assets(offline)
        .map_err(|e| e.to_string())?;
    source
        .materialize_for_bounce(&mut isolated_project, start)
        .map_err(|e| e.to_string())?;
    Ok(isolated_project)
}
