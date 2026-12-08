//! Isolated project snapshot projection for offline Arrangement bounce.
use super::console;
use crate::Project;
use hex_project::{BounceTarget, BounceTrack, TrackContentSnapshot};

pub(crate) fn isolated(
    project: &Project,
    target: &BounceTarget,
    item: &BounceTrack,
    in_place: bool,
) -> Result<Project, String> {
    let group_bus = matches!(
        target,
        BounceTarget::Range(_) | BounceTarget::Track(_) | BounceTarget::Tracks(_)
    ) && project
        .track(item.track)
        .is_some_and(hex_project::Track::is_group);
    // Single-track prints isolate the selected contributor. Group and merged
    // renders, and in-place projections that need peers, retain the wider graph.
    let single_track = match target {
        BounceTarget::Track(_) | BounceTarget::Tracks(_) => !group_bus,
        BounceTarget::Clips(_) | BounceTarget::Range(_) => !in_place && !group_bus,
        BounceTarget::AudioGroup { .. } | BounceTarget::MergedRange { .. } => false,
    };
    let mut snapshot = if single_track {
        project
            .snapshot_for_track_bounce(item.track)
            .map_err(|e| e.to_string())?
    } else {
        project.snapshot_for_bounce()
    };
    let selected_track_id = item.track.value();
    let selected_instrument_id = snapshot
        .tracks
        .iter()
        .find(|track| track.id == selected_track_id)
        .and_then(|track| track.instrument.as_ref().map(|instrument| instrument.id));
    let selected_source = snapshot.native_sources.iter().find(|source| {
        selected_instrument_id.is_some_and(|instrument_id| {
            source
                .devices
                .get(source.instrument_index)
                .is_some_and(|device| device.id == instrument_id)
        })
    });
    let selected_source_instrument_id = selected_source
        .and_then(|source| source.devices.get(source.instrument_index))
        .map(|device| device.id);
    let selected_is_receiver =
        selected_source.is_some_and(|source| source.receiver == Some(selected_track_id));

    if let BounceTarget::MergedRange {
        range,
        expand_groups,
    } = target
    {
        let range = project
            .merged_bounce_tracks(range, *expand_groups)
            .map_err(|e| e.to_string())?;
        let selected: std::collections::BTreeSet<_> =
            range.tracks().iter().map(|id| id.value()).collect();
        snapshot.tracks.retain(|track| selected.contains(&track.id));
        for track in &mut snapshot.tracks {
            // The output has one unity mixer, so these tracks' own gain,
            // pan, automation and mutes are part of the printed mix.
            track.sends.clear();
            track.soloed = false;
        }
    } else if group_bus {
        let members = project
            .group_bounce_tracks(item.track)
            .map_err(|e| e.to_string())?;
        let ids: std::collections::BTreeSet<_> =
            members.iter().map(|track| track.id().value()).collect();
        snapshot.tracks.retain(|track| ids.contains(&track.id));
        for track in &mut snapshot.tracks {
            track.sends.clear();
            if track.id == selected_track_id {
                // The descendants mix through their ordinary routes. Only
                // the selected post-device bus is connected to offline Main.
                track.parent_group = None;
                track.gain = 1.0;
                track.balance = 0.0;
                track.muted = false;
                track.soloed = false;
                track.gain_envelope.clear();
                track.gain_touch_spans.clear();
            }
        }
    } else if target.is_audio_group() {
        let selected: std::collections::BTreeSet<_> =
            item.clips.iter().map(|id| id.value()).collect();
        // Keep the group hierarchy valid, but remove every non-source signal.
        // Grouping bakes clip processing only; track/source devices, mixer
        // automation, sends, routing and activation remain live on adoption.
        snapshot.device_output_routes.clear();
        snapshot.sidechains.clear();
        snapshot.track_midi_processors.clear();
        snapshot.frozen_tracks.clear();
        for track in &mut snapshot.tracks {
            let audio = if track.id == item.track.value() {
                let mut clips = std::mem::take(track.audio_clips_mut().map_err(|e| e.to_string())?);
                clips.retain_mut(|clip| {
                    clip.active = true;
                    selected.contains(&clip.id)
                });
                clips
            } else {
                Vec::new()
            };
            track.content = TrackContentSnapshot::Hybrid {
                audio_clips: audio,
                midi_clips: Vec::new(),
            };
            track.group_output_mutes.clear();
            track.devices.clear();
            track.instrument = None;
            track.instrument_position = None;
            track.gain = 1.0;
            track.balance = 0.0;
            track.muted = false;
            track.soloed = false;
            track.gain_envelope.clear();
            track.gain_touch_spans.clear();
            track.sends.clear();
        }
    } else {
        let console_source = matches!(item.source, hex_project::BounceSource::Console { .. });
        if console_source {
            let track = snapshot
                .tracks
                .iter_mut()
                .find(|track| track.id == selected_track_id)
                .ok_or("bounce track changed")?;
            track.content = console::content(project, item, &mut snapshot.next_id)?;
        }
        let selected_midi = snapshot
            .tracks
            .iter()
            .find(|track| track.id == selected_track_id)
            .map(|track| match &track.content {
                TrackContentSnapshot::Hybrid { midi_clips, .. } => midi_clips
                    .iter()
                    .filter(|clip| !target.is_whole_track() || clip.active)
                    .map(|clip| clip.id)
                    .collect::<std::collections::BTreeSet<_>>(),
                _ => std::collections::BTreeSet::new(),
            })
            .ok_or("bounce track changed")?;
        let has_selected_midi = item
            .clips
            .iter()
            .any(|clip| selected_midi.contains(&clip.value()));
        // For a range, earlier notes may still be sounding at its start. Keep
        // the selected track's MIDI for causal preroll, excluding its peers.
        let render_contributor = !selected_is_receiver
            && selected_source_instrument_id.is_some()
            && match target {
                BounceTarget::Clips(_) => !in_place && has_selected_midi,
                BounceTarget::Range(_) => !in_place && !selected_midi.is_empty(),
                BounceTarget::Track(_) | BounceTarget::Tracks(_) => {
                    in_place && !selected_midi.is_empty()
                }
                _ => false,
            };
        if selected_source.is_some()
            && !selected_is_receiver
            && !render_contributor
            && (item
                .clips
                .iter()
                .any(|clip| selected_midi.contains(&clip.value()))
                // A range may include a shared voice's release from an earlier
                // onset. There is no independent contributor audio stem.
                || matches!(target, BounceTarget::Range(_)) && !selected_midi.is_empty())
        {
            return Err(
                "cannot bounce midi from a shared-source contributor; bounce its receiver instead"
                    .into(),
            );
        }

        // Clip and range bounces print only the selected track's input to
        // the shared runtime, not the other tracks' mixed signal.
        let retain_contributors = !console_source
            && selected_is_receiver
            && selected_source_instrument_id.is_some()
            // A whole-track receiver bounce prints only its own input; linked
            // tracks continue through the retained live source after adoption.
            && !target.is_whole_track()
            && (in_place || !matches!(target, BounceTarget::Clips(_) | BounceTarget::Range(_)));
        snapshot.tracks.retain(|track| {
            track.id == selected_track_id
                || (retain_contributors
                    && track.instrument.as_ref().is_some_and(|instrument| {
                        Some(instrument.id) == selected_source_instrument_id
                    }))
        });
        let track_index = snapshot
            .tracks
            .iter()
            .position(|track| track.id == selected_track_id)
            .ok_or("bounce track changed")?;
        if matches!(target, BounceTarget::Clips(_)) {
            let selected = item
                .clips
                .iter()
                .map(|id| id.value())
                .collect::<std::collections::BTreeSet<_>>();
            for track in &mut snapshot.tracks {
                if track.id == selected_track_id {
                    match &mut track.content {
                        TrackContentSnapshot::Hybrid {
                            audio_clips,
                            midi_clips,
                        } => {
                            audio_clips.retain(|c| selected.contains(&c.id));
                            midi_clips.retain(|c| selected.contains(&c.id));
                        }
                        _ => return Err("bounce requires a hybrid track".into()),
                    }
                } else {
                    track.audio_clips_mut().map_err(|e| e.to_string())?.clear();
                }
            }
        }
        if render_contributor {
            // The copied graph gets its own receiver; the canonical source and
            // live graph retain their original receiver and state.
            let source = snapshot
                .native_sources
                .iter_mut()
                .find(|source| {
                    source
                        .devices
                        .get(source.instrument_index)
                        .is_some_and(|device| Some(device.id) == selected_source_instrument_id)
                })
                .ok_or("bounce source changed")?;
            source.receiver = Some(selected_track_id);
        }
        for (index, track) in snapshot.tracks.iter_mut().enumerate() {
            if index == track_index {
                track.gain = 1.0;
                track.balance = 0.0;
                track.muted = false;
                track.soloed = false;
                track.gain_envelope.clear();
                track.gain_touch_spans.clear();
                track.sends.clear();
                if !selected_is_receiver && !render_contributor {
                    let audio_clips =
                        std::mem::take(track.audio_clips_mut().map_err(|e| e.to_string())?);
                    track.instrument = None;
                    track.instrument_position = None;
                    track.content = TrackContentSnapshot::Hybrid {
                        audio_clips,
                        midi_clips: Vec::new(),
                    };
                }
            } else if retain_contributors {
                // Shared MIDI contributors feed the selected receiver's one
                // source instance. Their local audio and effects are not part
                // of that path.
                let midi_clips = match &mut track.content {
                    TrackContentSnapshot::Hybrid { midi_clips, .. } => std::mem::take(midi_clips),
                    _ => return Err("bounce requires a hybrid contributor track".into()),
                };
                track.devices.clear();
                track.instrument_position = Some(0);
                track.content = TrackContentSnapshot::Hybrid {
                    audio_clips: Vec::new(),
                    midi_clips,
                };
                track.gain = 1.0;
                track.balance = 0.0;
                track.muted = false;
                track.soloed = false;
                track.gain_envelope.clear();
                track.gain_touch_spans.clear();
                track.sends.clear();
            }
        }
    }
    for source in &mut snapshot.native_sources {
        let Some(receiver) = source.receiver else {
            continue;
        };
        let instrument_id = source
            .devices
            .get(source.instrument_index)
            .map(|device| device.id);
        let retained_receiver = snapshot.tracks.iter().any(|track| {
            track.id == receiver
                && track
                    .instrument
                    .as_ref()
                    .is_some_and(|instrument| Some(instrument.id) == instrument_id)
        });
        if !retained_receiver {
            source.receiver = None;
        }
    }
    // The isolated copy can drop a retained receiver or strip its instrument.
    // Keep the role only when its original receiver and source still match;
    // rebinding a temporary contributor never transfers the retained role.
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
    let kept: std::collections::BTreeSet<_> = snapshot.tracks.iter().map(|t| t.id).collect();
    // Only retained processors can own a sidechain or auxiliary output.
    // Sidechains keep missing keys so validation catches unsupported graphs;
    // auxiliary device outputs keep only routes whose destination survives in
    // the isolated bounce snapshot (return tracks are cleared below).
    if !snapshot.sidechains.is_empty() || !snapshot.device_output_routes.is_empty() {
        let processors: std::collections::BTreeSet<_> = snapshot
            .tracks
            .iter()
            .flat_map(|track| track.devices.iter().chain(track.instrument.iter()))
            .map(|device| device.id)
            .collect();
        snapshot
            .sidechains
            .retain(|route| processors.contains(&route.device));
        snapshot.device_output_routes.retain(|route| {
            processors.contains(&route.device)
                && match route.destination {
                    hex_project::RoutingOwner::Main => true,
                    hex_project::RoutingOwner::Track(id) => kept.contains(&id.value()),
                    hex_project::RoutingOwner::Return(_) => false,
                }
        });
    }
    // Ancillary inventories have independent owners. Project them onto
    // the surviving rows before restoring the temporary render project.
    let parents: std::collections::BTreeMap<_, _> = project
        .tracks()
        .iter()
        .map(|track| {
            (
                track.id().value(),
                track.parent_group().map(hex_project::TrackId::value),
            )
        })
        .collect();
    for track in &mut snapshot.tracks {
        let mut parent = track.parent_group;
        while let Some(id) = parent {
            if kept.contains(&id) {
                break;
            }
            parent = parents.get(&id).copied().flatten();
        }
        track.parent_group = parent;
    }
    if matches!(target, BounceTarget::MergedRange { .. }) {
        // Merged bounces preserve explicit `Main` bypasses inside groups while
        // forcing `InputMonitoring::Auto` so offline rendering never silences
        // authored clips and instruments.
        snapshot.track_io.retain_mut(|entry| {
            if !kept.contains(&entry.track) {
                return false;
            }
            entry.monitoring = hex_project::InputMonitoring::Auto;
            entry.output != hex_project::TrackOutputDestination::Default
        });
    } else {
        // Post-device/pre-mixer bounces tap before the target track's post-fader
        // output destination, so the isolated target routes to offline Main with
        // `InputMonitoring::Auto` regardless of its live output or monitoring.
        snapshot.track_io.clear();
    }
    snapshot
        .track_midi_processors
        .retain(|entry| kept.contains(&entry.track));
    snapshot.mark_types.clear();
    snapshot.track_focal_ranges.clear();
    snapshot.return_tracks.clear();
    snapshot.main_devices.clear();
    snapshot.audio_feeds.clear();
    snapshot.midi_routes.clear();
    snapshot.return_feeds.clear();
    // A group print includes the children's mixers but leaves its own
    // post-device fader, pan and mute live. Merged ranges print all mixers.
    if group_bus || matches!(target, BounceTarget::MergedRange { .. }) {
        snapshot.mixer_automation.retain_mut(|entry| {
            entry.sends.clear();
            kept.contains(&entry.track)
                && (!group_bus || entry.track != selected_track_id)
                && (!entry.balance.is_empty() || !entry.mute.is_empty())
        });
    } else {
        snapshot.mixer_automation.clear();
    }
    // Range and whole Arrangement prints use the audible freeze. Console
    // cells on the same track still render their own projected material.
    let print_freeze = matches!(
        target,
        BounceTarget::Range(_) | BounceTarget::MergedRange { .. }
    ) || target.is_whole_track()
        && item.source == hex_project::BounceSource::Arrangement;
    snapshot.frozen_tracks.retain(|entry| {
        kept.contains(&entry.track) && (print_freeze || entry.track != selected_track_id)
    });
    snapshot.loop_region = None;
    snapshot.master_gain = 1.0;
    // A Console audio link names an asset, not an Arrangement edit root.
    // The projected windows already own the asset reference and local gain.
    if let hex_project::BounceSource::Console { clip, .. } = item.source
        && let Some(group) = project.clip_alias(clip)
        && project.session_audio_clip(clip).is_some()
    {
        snapshot
            .aliases
            .members
            .retain(|member| member.source != group.value());
        snapshot
            .aliases
            .sources
            .retain(|source| source.id != group.value());
    }
    snapshot.retain_clip_aliases_after_projection();
    snapshot.retain_automatic_track_names_after_projection();
    snapshot.retain_device_chain_out_sections_after_projection();
    // Snapshots exclude runtime availability; offline clips stay silent here too.
    let isolated = Project::from_snapshot(snapshot).map_err(|e| e.to_string())?;
    let offline: Vec<_> = project
        .offline_assets()
        .filter(|id| isolated.asset(*id).is_some())
        .collect();
    isolated
        .with_offline_assets(offline)
        .map_err(|e| e.to_string())
}
