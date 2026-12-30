//! Isolated project snapshot projection for offline Arrangement bounce.
use super::{console, group_instruments::InstrumentGroups};
use crate::Project;
use hex_project::{BounceTarget, BounceTrack, TrackContentSnapshot};

/// Upstream tracks required solely as silent (`SendsOnly`) control
/// sources when isolating a bounce, paired with their
/// live output destination.
pub(super) fn control_dependencies(
    project: &Project,
    targets: &std::collections::BTreeSet<hex_project::TrackId>,
) -> std::collections::BTreeMap<u64, hex_project::TrackOutputDestination> {
    upstream_dependencies(project, targets, false)
}

/// Retain the transitive sources needed to drive the printed tracks, without
/// also printing their independent dry outputs.
fn upstream_dependencies(
    project: &Project,
    targets: &std::collections::BTreeSet<hex_project::TrackId>,
    include_track_inputs: bool,
) -> std::collections::BTreeMap<u64, hex_project::TrackOutputDestination> {
    let mut dependencies = std::collections::BTreeSet::new();
    let mut frontier = std::collections::BTreeSet::new();
    let enqueue =
        |id: hex_project::TrackId,
         dependencies: &mut std::collections::BTreeSet<hex_project::TrackId>,
         frontier: &mut std::collections::BTreeSet<hex_project::TrackId>| {
            if !targets.contains(&id) && dependencies.insert(id) {
                frontier.insert(id);
            }
        };
    let device_owner = |device_id: hex_project::DeviceId| -> Option<hex_project::TrackId> {
        project.tracks().iter().find_map(|track| {
            track
                .devices()
                .iter()
                .chain(track.instrument().iter().copied())
                .any(|device| device.id() == device_id)
                .then_some(track.id())
        })
    };
    // A processor key and a modulator can share a source. Queue each
    // track once, including controls of controls reached by the traversal.
    let controls = || {
        project
            .sidechains()
            .iter()
            .map(|r| (r.device, r.source))
            .chain(
                project
                    .audio_modulation_inputs()
                    .map(|r| (r.device, r.track)),
            )
    };
    for (device, track) in controls() {
        if device_owner(device).is_some_and(|owner| targets.contains(&owner)) {
            enqueue(track, &mut dependencies, &mut frontier);
        }
    }
    if include_track_inputs {
        for feed in project.audio_feeds() {
            if targets.contains(&feed.destination())
                && let hex_project::RoutingOwner::Track(source) = feed.source()
            {
                enqueue(source, &mut dependencies, &mut frontier);
            }
        }
    }
    if frontier.is_empty() {
        return std::collections::BTreeMap::new();
    }
    let max_steps = project.tracks().len();
    for _ in 0..max_steps {
        let Some(track_id) = frontier.pop_first() else {
            break;
        };
        let Some(track) = project.track(track_id) else {
            continue;
        };
        if track.is_group() {
            for candidate in project.tracks() {
                let mut parent = candidate.parent_group();
                let mut depth = 0;
                while let Some(group) = parent {
                    if group == track_id {
                        enqueue(candidate.id(), &mut dependencies, &mut frontier);
                        break;
                    }
                    depth += 1;
                    if depth > max_steps {
                        break;
                    }
                    parent = project
                        .track(group)
                        .and_then(hex_project::Track::parent_group);
                }
            }
        }
        for (device, track) in controls() {
            if device_owner(device) == Some(track_id) {
                enqueue(track, &mut dependencies, &mut frontier);
            }
        }
        for feed in project.audio_feeds() {
            if feed.destination() == track_id
                && let hex_project::RoutingOwner::Track(source) = feed.source()
            {
                enqueue(source, &mut dependencies, &mut frontier);
            }
        }
        for route in project.midi_routes() {
            if route.destination() == track_id {
                enqueue(route.source(), &mut dependencies, &mut frontier);
            }
        }
        for other in project.tracks() {
            if other.output_destination() == hex_project::TrackOutputDestination::Track(track_id) {
                enqueue(other.id(), &mut dependencies, &mut frontier);
            }
        }
        for route in project.device_output_routes() {
            if route.destination == hex_project::DeviceOutputDestination::Track(track_id)
                && let Some(owner) = device_owner(route.device)
            {
                enqueue(owner, &mut dependencies, &mut frontier);
            }
        }
        if let Some(source_id) = track.source_id() {
            for peer in project.tracks() {
                if peer.source_id() == Some(source_id) {
                    enqueue(peer.id(), &mut dependencies, &mut frontier);
                }
            }
        }
    }
    dependencies
        .into_iter()
        .filter_map(|id| {
            project
                .track(id)
                .map(|track| (id.value(), track.output_destination()))
        })
        .collect()
}

/// Keep only audible marks for the tracks being printed. An in-place
/// destination retains its own live marks, so never bake those into its clips.
pub(super) fn project_mute_marks(
    snapshot: &mut hex_project::Snapshot,
    include: impl Fn(u64) -> bool,
) {
    snapshot.mark_types.clear();
    snapshot.track_focal_ranges.retain_mut(|entry| {
        if !include(entry.track) {
            return false;
        }
        entry
            .ranges
            .retain(|range| range.mark_type == hex_project::MarkTypeId::MUTE.value());
        !entry.ranges.is_empty()
    });
}

/// Include intermediate source buses even when their headers weren't selected.
/// Stop at the destination's live ancestors, which will process the sum once.
pub(super) fn merge_render_tracks(
    project: &Project,
    sources: &[hex_project::TrackId],
    destination_parent: Option<hex_project::TrackId>,
) -> std::collections::BTreeSet<hex_project::TrackId> {
    use std::collections::{BTreeMap, BTreeSet};
    let parents: BTreeMap<_, _> = project
        .tracks()
        .iter()
        .filter(|t| t.output_destination() == hex_project::TrackOutputDestination::Default)
        .filter_map(|t| Some((t.id(), t.parent_group()?)))
        .collect();
    let mut live = BTreeSet::new();
    let mut next = destination_parent;
    while let Some(id) = next {
        if !live.insert(id) {
            break;
        }
        next = parents.get(&id).copied();
    }
    let mut printed = BTreeSet::new();
    for &source in sources {
        let mut next = Some(source);
        while let Some(id) = next {
            if live.contains(&id) || !printed.insert(id) {
                break;
            }
            next = parents.get(&id).copied();
        }
    }
    printed
}

pub(crate) fn isolated(
    project: &Project,
    target: &BounceTarget,
    item: &BounceTrack,
    in_place: bool,
) -> Result<Project, String> {
    if let BounceTarget::PasteClipboard { source, start, .. } = target {
        return super::paste_clipboard::isolate_paste_clipboard(project, source, *start);
    }
    if let BounceTarget::MergeInto {
        target: dest,
        source,
    } = target
    {
        let merge = project
            .plan_merge_into_bounce(source, *dest)
            .map_err(|e| e.to_string())?;
        return isolate_merge_target(project, &merge, item);
    }
    if let BounceTarget::MergedTracks(ids) = target {
        let (merged, group) = project.with_merged_tracks(ids).map_err(|e| e.to_string())?;
        return isolate_item(&merged, &BounceTarget::Track(group), item, in_place, false);
    }
    isolate_item(project, target, item, in_place, false)
}

pub(super) fn isolate_merge_target(
    project: &Project,
    merge: &hex_project::MergeIntoPlan,
    item: &BounceTrack,
) -> Result<Project, String> {
    isolate_item(
        project,
        &BounceTarget::Track(merge.target),
        item,
        true,
        merge.prints_mixers(),
    )
}

fn isolate_item(
    project: &Project,
    target: &BounceTarget,
    item: &BounceTrack,
    in_place: bool,
    print_mixer: bool,
) -> Result<Project, String> {
    let group_members = if matches!(
        target,
        BounceTarget::Range(_) | BounceTarget::Track(_) | BounceTarget::Tracks(_)
    ) && project
        .track(item.track)
        .is_some_and(hex_project::Track::is_group)
    {
        Some(
            project
                .group_bounce_tracks(item.track)
                .map_err(|e| e.to_string())?,
        )
    } else {
        None
    };
    let group_bus = group_members.is_some();
    let merged_tracks = if let BounceTarget::MergedRange {
        range,
        expand_groups,
    } = target
    {
        let range = project
            .merged_bounce_tracks(range, *expand_groups)
            .map_err(|e| e.to_string())?;
        let parent = project
            .track(item.track)
            .and_then(hex_project::Track::parent_group);
        Some(merge_render_tracks(project, range.tracks(), parent))
    } else {
        None
    };
    let hybrid_scene = if let BounceTarget::ConsoleScene { section, .. } = target {
        let scene = project
            .arrangement_section(*section)
            .ok_or("missing scene")?;
        project.track(item.track).is_some_and(|track| {
            track.midi_clips().iter().any(|clip| {
                clip.start() < scene.end()
                    && clip.start().raw().saturating_add(clip.length().raw()) > scene.start().raw()
            })
        })
    } else {
        false
    };
    let printed: std::collections::BTreeSet<_> = if let Some(tracks) = &merged_tracks {
        tracks.clone()
    } else if let Some(members) = group_members {
        members.iter().map(hex_project::Track::id).collect()
    } else if target.is_clip_render() && !hybrid_scene {
        // Clip processing alone is printed, never an instrument.
        std::collections::BTreeSet::new()
    } else {
        std::collections::BTreeSet::from([item.track])
    };
    let instrument_groups = InstrumentGroups::outside(project, &printed);
    let with_inputs = matches!(target, BounceTarget::Clips(_) | BounceTarget::Range(_))
        && !group_bus
        && project
            .audio_feeds()
            .iter()
            .any(|feed| feed.destination() == item.track)
        && project
            .track(item.track)
            .is_some_and(|track| track.input_monitoring() != hex_project::InputMonitoring::Off);
    let mut upstream = if target.is_clip_render() {
        std::collections::BTreeMap::new()
    } else {
        upstream_dependencies(project, &printed, with_inputs)
    };
    upstream.retain(|&track, _| !instrument_groups.keeps(track));
    if with_inputs
        && project.audio_feeds().iter().any(|feed| {
            upstream.contains_key(&feed.destination().value())
                && !matches!(feed.source(), hex_project::RoutingOwner::Track(_))
        })
    {
        return Err("bounce does not support a return feeding an input track".into());
    }
    // Single-track prints isolate the selected contributor. Group, merged,
    // routed, and peer-dependent in-place renders retain the wider graph.
    let single_track = upstream.is_empty()
        && instrument_groups.is_empty()
        && match target {
            BounceTarget::Track(_) | BounceTarget::Tracks(_) => !group_bus,
            BounceTarget::Clips(_) | BounceTarget::Range(_) => !in_place && !group_bus,
            BounceTarget::ConsoleScene { .. }
            | BounceTarget::AudioGroup { .. }
            | BounceTarget::Consolidate { .. } => true,
            BounceTarget::MergedRange { .. }
            | BounceTarget::MergedTracks(_)
            | BounceTarget::MergeInto { .. }
            | BounceTarget::PasteClipboard { .. } => false,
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

    if let Some(tracks) = merged_tracks {
        let selected: std::collections::BTreeSet<_> =
            tracks.into_iter().map(|id| id.value()).collect();
        snapshot.tracks.retain(|track| {
            selected.contains(&track.id)
                || upstream.contains_key(&track.id)
                || instrument_groups.keeps(track.id)
        });
        for track in &mut snapshot.tracks {
            // The output has one unity mixer, so these tracks' own gain,
            // pan, automation and mutes are part of the printed mix.
            track.sends.clear();
            track.soloed = false;
        }
    } else if let Some(members) = group_members {
        let ids: std::collections::BTreeSet<_> =
            members.iter().map(|track| track.id().value()).collect();
        snapshot.tracks.retain(|track| {
            ids.contains(&track.id)
                || upstream.contains_key(&track.id)
                || instrument_groups.keeps(track.id)
        });
        for track in &mut snapshot.tracks {
            track.sends.clear();
            if upstream.contains_key(&track.id) {
                track.soloed = false;
            } else if track.id == selected_track_id {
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
    } else if target.is_clip_render() {
        let selected: std::collections::BTreeSet<_> =
            item.clips.iter().map(|id| id.value()).collect();
        // Keep the group hierarchy valid, but remove every non-source signal.
        // Grouping/consolidation bakes clip processing only; track/source devices,
        // mixer automation, sends, routing and activation remain live on adoption.
        snapshot.device_output_routes.clear();
        snapshot.sidechains.clear();
        let scene = if let BounceTarget::ConsoleScene { section, .. } = target {
            Some(
                project
                    .arrangement_section(*section)
                    .ok_or("missing scene")?,
            )
        } else {
            None
        };
        if !hybrid_scene {
            snapshot.track_midi_processors.clear();
        }
        snapshot.frozen_tracks.clear();
        for track in &mut snapshot.tracks {
            let audio = if track.id == item.track.value() {
                let mut clips = std::mem::take(track.audio_clips_mut().map_err(|e| e.to_string())?);
                clips.retain(|clip| selected.contains(&clip.id));
                let activate_all = target.is_audio_group()
                    || (scene.is_none() && clips.iter().all(|clip| !clip.active));
                if activate_all {
                    for clip in &mut clips {
                        clip.active = true;
                    }
                }
                clips
            } else {
                Vec::new()
            };
            let midi_clips = if let Some(scene) = scene
                && hybrid_scene
                && track.id == selected_track_id
            {
                let TrackContentSnapshot::Hybrid { midi_clips, .. } = &mut track.content else {
                    return Err("missing mixed scene lane".into());
                };
                midi_clips.retain(|clip| {
                    clip.start_raw < scene.end().raw()
                        && clip.start_raw.saturating_add(clip.length_raw) > scene.start().raw()
                });
                track.instrument_position = track.instrument.as_ref().map(|_| 0);
                std::mem::take(midi_clips)
            } else if instrument_groups.keeps(track.id) {
                Vec::new()
            } else {
                track.instrument = None;
                track.instrument_position = None;
                Vec::new()
            };
            track.content = TrackContentSnapshot::Hybrid {
                audio_clips: audio,
                midi_clips,
            };
            track.group_output_mutes.clear();
            track.devices.clear();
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
        let plays_group_instrument = instrument_groups.is_player(selected_track_id);
        let render_contributor = !selected_is_receiver
            && !plays_group_instrument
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
            && !plays_group_instrument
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
                || upstream.contains_key(&track.id)
                || instrument_groups.keeps(track.id)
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
                } else if !upstream.contains_key(&track.id) {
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
                if !print_mixer {
                    track.gain = 1.0;
                    track.balance = 0.0;
                    track.muted = false;
                    track.gain_envelope.clear();
                    track.gain_touch_spans.clear();
                }
                track.soloed = false;
                track.sends.clear();
                if !selected_is_receiver && !render_contributor && !plays_group_instrument {
                    let audio_clips =
                        std::mem::take(track.audio_clips_mut().map_err(|e| e.to_string())?);
                    track.instrument = None;
                    track.instrument_position = None;
                    track.content = TrackContentSnapshot::Hybrid {
                        audio_clips,
                        midi_clips: Vec::new(),
                    };
                }
            } else if upstream.contains_key(&track.id) {
                // The input or detector sees the source's authored signal,
                // mixer gain, balance, mute and automation.
                track.sends.clear();
                track.soloed = false;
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
    // Upstream processors may feed each other but must never add dry audio
    // to the printed tracks or Main through an auxiliary output.
    if !snapshot.sidechains.is_empty() || !snapshot.device_output_routes.is_empty() {
        let processors: std::collections::BTreeSet<_> = snapshot
            .tracks
            .iter()
            .flat_map(|track| track.devices.iter().chain(track.instrument.iter()))
            .map(|device| device.id)
            .collect();
        let upstream_processors: std::collections::BTreeSet<_> = snapshot
            .tracks
            .iter()
            .filter(|track| upstream.contains_key(&track.id))
            .flat_map(|track| track.devices.iter().chain(track.instrument.iter()))
            .map(|device| device.id)
            .collect();
        snapshot
            .sidechains
            .retain(|route| processors.contains(&route.device));
        snapshot.device_output_routes.retain(|route| {
            processors.contains(&route.device)
                && match route.destination {
                    hex_project::RoutingOwner::Main => !upstream_processors.contains(&route.device),
                    hex_project::RoutingOwner::Track(id) => {
                        if upstream_processors.contains(&route.device) {
                            upstream.contains_key(&id.value())
                        } else {
                            kept.contains(&id.value())
                        }
                    }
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
    let detach_selected = !group_bus && !matches!(target, BounceTarget::MergedRange { .. });
    for track in &mut snapshot.tracks {
        if detach_selected && track.id == selected_track_id {
            track.parent_group = None;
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
    if detach_selected
        && snapshot.tracks.len() > 1
        && let Some(position) = snapshot
            .tracks
            .iter()
            .position(|track| track.id == selected_track_id)
    {
        // A detached top-level target must not sit between a surviving group
        // parent and its following sibling children.
        let detached = snapshot.tracks.remove(position);
        snapshot.tracks.push(detached);
    }
    let input_modes = if with_inputs {
        std::mem::take(&mut snapshot.track_io)
    } else {
        Vec::new()
    };
    if matches!(target, BounceTarget::MergedRange { .. }) {
        // Merged bounces preserve explicit `Main` bypasses inside groups while
        // forcing `InputMonitoring::Auto` so offline rendering never silences
        // authored clips and instruments.
        snapshot.track_io.retain_mut(|entry| {
            if !kept.contains(&entry.track) || upstream.contains_key(&entry.track) {
                return false;
            }
            entry.monitoring = hex_project::InputMonitoring::Auto;
            entry.output != hex_project::TrackOutputDestination::Default
        });
    } else {
        // The selected clips always play through their track devices to
        // offline Main, even when the live track monitors only its input.
        snapshot.track_io.clear();
    }
    if !upstream.is_empty() {
        // Upstream sources must feed the selected track or a control input,
        // never the offline Main bus directly.
        let entries = &mut snapshot.track_io;
        for track in &snapshot.tracks {
            let Some(&live_output) = upstream.get(&track.id) else {
                continue;
            };
            let output = match live_output {
                hex_project::TrackOutputDestination::Track(dest)
                    if upstream.contains_key(&dest.value()) =>
                {
                    hex_project::TrackOutputDestination::Track(dest)
                }
                hex_project::TrackOutputDestination::Default
                    if track
                        .parent_group
                        .is_some_and(|parent| upstream.contains_key(&parent)) =>
                {
                    hex_project::TrackOutputDestination::Default
                }
                _ => hex_project::TrackOutputDestination::SendsOnly,
            };
            let monitoring = input_modes
                .binary_search_by_key(&track.id, |entry| entry.track)
                .map_or(hex_project::InputMonitoring::Auto, |index| {
                    input_modes[index].monitoring
                });
            if output != hex_project::TrackOutputDestination::Default
                || monitoring != hex_project::InputMonitoring::Auto
            {
                entries.push(hex_project::TrackIoSnapshot {
                    track: track.id,
                    monitoring,
                    output,
                });
            }
        }
        entries.sort_by_key(|entry| entry.track);
    }
    snapshot
        .track_midi_processors
        .retain(|entry| kept.contains(&entry.track));
    project_mute_marks(&mut snapshot, |track| {
        kept.contains(&track)
            && !target.is_clip_render()
            && (!in_place || track != selected_track_id)
    });
    snapshot.group_track_limits.clear();
    snapshot.solo_locked_tracks.clear();
    snapshot
        .processing_bypassed_tracks
        .retain(|track| kept.contains(track));
    snapshot.main_processing_bypassed = false;
    snapshot.main_mono = false;
    snapshot.return_tracks.clear();
    snapshot.main_devices.clear();
    if upstream.is_empty() {
        snapshot.audio_feeds.clear();
        snapshot.midi_routes.clear();
    } else {
        snapshot.audio_feeds.retain(|feed| {
            let feeds_target = with_inputs && feed.destination == selected_track_id;
            (feeds_target || upstream.contains_key(&feed.destination))
                && matches!(
                    feed.source,
                    hex_project::RoutingOwner::Track(source) if upstream.contains_key(&source.value())
                )
        });
        snapshot.midi_routes.retain(|route| {
            upstream.contains_key(&route.destination) && upstream.contains_key(&route.source)
        });
    }
    snapshot.return_feeds.clear();
    // A group print includes the children's mixers but leaves its own
    // post-device fader, pan and mute live. Merged ranges print all mixers.
    // The target mixer is printed for cross-track merges. Upstream tracks keep their automation.
    if print_mixer
        || group_bus
        || matches!(target, BounceTarget::MergedRange { .. })
        || !upstream.is_empty()
    {
        snapshot.mixer_automation.retain_mut(|entry| {
            entry.sends.clear();
            let retain_track = if group_bus {
                kept.contains(&entry.track) && entry.track != selected_track_id
            } else if matches!(target, BounceTarget::MergedRange { .. }) {
                kept.contains(&entry.track)
            } else {
                (print_mixer && entry.track == selected_track_id)
                    || upstream.contains_key(&entry.track)
            };
            retain_track && (!entry.balance.is_empty() || !entry.mute.is_empty())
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
    instrument_groups.neutralize(&mut snapshot);
    snapshot.retain_clip_aliases_after_projection();
    snapshot.retain_automatic_track_names_after_projection();
    snapshot.retain_device_chain_out_sections_after_projection();
    snapshot.retain_modulation_after_projection();
    // Snapshots exclude runtime availability; offline clips stay silent here too.
    let isolated = Project::from_snapshot(snapshot).map_err(|e| e.to_string())?;
    let isolated = if with_inputs && target.includes_tails() {
        stop_input_clips(isolated, item)
    } else {
        Ok(isolated)
    }
    .map_err(|e| e.to_string())?;
    let offline: Vec<_> = project
        .offline_assets()
        .filter(|id| isolated.asset(*id).is_some())
        .collect();
    isolated
        .with_offline_assets(offline)
        .map_err(|e| e.to_string())
}

/// Let devices ring out after the last selected clip without exciting them
/// with later input material. Keep preroll and split crossing audio and MIDI
/// using the same time-selection rules as the editor, on the render copy only.
fn stop_input_clips(project: Project, item: &BounceTrack) -> Result<Project, hex_project::Invalid> {
    let tracks = project
        .tracks()
        .iter()
        .filter(|t| t.id() != item.track && !t.is_group() && !t.is_frozen())
        .map(hex_project::Track::id)
        .collect::<Vec<_>>();
    if tracks.is_empty() {
        return Ok(project);
    }
    let tail = u64::from(project.sample_rate()) * hex_export::MAX_ARRANGEMENT_BOUNCE_TAIL_SECONDS;
    let range = hex_project::TimeRange::new(tracks, item.end, item.end.saturating_add(tail))?;
    if project.time_range_has_active_clips(&range)? != Some(true) {
        return Ok(project);
    }
    let (project, _) = project.preview_command(hex_project::Command::from(
        hex_project::ClipCommand::SetTimeRangeActive {
            range,
            active: false,
        },
    ))?;
    Ok(project)
}
