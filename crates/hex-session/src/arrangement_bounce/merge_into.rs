//! Isolated source rendering and streaming PCM mixing for [`hex_project::BounceTarget::MergeInto`].
//!
//! Render at original timeline positions before shifting the selected audio.
//! Cross-track merges print independent mixers before summing. Same-track copies
//! share one live mixer. The destination group and Main remain downstream.
use super::group_instruments::InstrumentGroups;
use super::{
    PrepareBounceError, PreparedBounceWork,
    isolate::{isolate_merge_target, sidechain_key_dependencies},
};
use crate::{Project, Session};
use hex_project::{
    BounceMergeSource, BounceSource, BounceTrack, MAX_ARRANGEMENT_BOUNCE_FRAMES,
    TrackContentSnapshot, TrackId,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

const MIX_CHUNK_FRAMES: usize = 4096;

/// Isolate only the dragged merge-into sources at their original timeline
/// positions. The separate target render already includes unshifted target material.
pub(super) fn isolate_merge_sources(
    project: &Project,
    source: &BounceMergeSource,
    plan: &hex_project::MergeIntoPlan,
) -> Result<Project, String> {
    let destination = project.track(plan.target).ok_or("merge target changed")?;
    let parent = if destination.output_destination() == hex_project::TrackOutputDestination::Default
    {
        destination.parent_group()
    } else {
        None
    };
    let source_track_ids =
        super::isolate::merge_render_tracks(project, &plan.source_tracks, parent);
    let source_ids: BTreeSet<u64> = source_track_ids.iter().map(|id| id.value()).collect();
    let instrument_groups = InstrumentGroups::outside(project, &source_track_ids);
    let mut key_only = if project.sidechains().is_empty() {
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

    if let BounceMergeSource::Clips { clips, .. } = source {
        let selected_clips: BTreeSet<u64> = clips.iter().map(|id| id.value()).collect();
        let single_source_id =
            (plan.source_tracks.len() == 1).then_some(plan.source_tracks[0].value());
        let mut promoted_source_instrument: Option<(u64, u64)> = None;
        for track in &mut snapshot.tracks {
            if !source_ids.contains(&track.id) || track.kind == hex_project::TrackKind::Group {
                continue;
            }
            match &mut track.content {
                TrackContentSnapshot::Hybrid {
                    audio_clips,
                    midi_clips,
                } => {
                    audio_clips.retain(|clip| selected_clips.contains(&clip.id));
                    midi_clips.retain(|clip| selected_clips.contains(&clip.id));
                    if single_source_id == Some(track.id)
                        && !midi_clips.is_empty()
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
                }
                _ => return Err("merge bounce requires a hybrid track".into()),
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
        // Strip instrument/MIDI on tracks that are neither the receiver nor
        // a promoted single contributor.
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
                    let audio_clips =
                        std::mem::take(track.audio_clips_mut().map_err(|e| e.to_string())?);
                    track.instrument = None;
                    track.instrument_position = None;
                    track.content = TrackContentSnapshot::Hybrid {
                        audio_clips,
                        midi_clips: Vec::new(),
                    };
                }
            }
        }
    }

    let duplicate = (plan.source_start == plan.source_shifted_start).then_some(plan.target.value());
    let print_mixers = plan.prints_mixers();
    for track in &mut snapshot.tracks {
        track.sends.clear();
        track.soloed = false;
        if !source_ids.contains(&track.id) {
            continue;
        }
        if !print_mixers {
            track.gain = 1.0;
            track.balance = 0.0;
            track.muted = false;
            track.gain_envelope.clear();
            track.gain_touch_spans.clear();
        }
        if Some(track.id) == duplicate {
            track.muted = true;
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

    // Explicit Main outputs bypass a selected parent group in the live graph.
    let mut entries = std::mem::take(&mut snapshot.track_io);
    entries.retain_mut(|entry| {
        entry.monitoring = hex_project::InputMonitoring::Auto;
        source_ids.contains(&entry.track)
            && entry.output == hex_project::TrackOutputDestination::Main
    });
    if !key_only.is_empty() {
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
    }
    snapshot.track_io = entries;

    snapshot
        .track_midi_processors
        .retain(|entry| kept.contains(&entry.track));
    super::isolate::project_mute_marks(&mut snapshot, |track| {
        kept.contains(&track) && track != plan.target.value()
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

    snapshot.mixer_automation.retain_mut(|entry| {
        entry.sends.clear();
        (key_only.contains_key(&entry.track)
            || (print_mixers
                && source_ids.contains(&entry.track)
                && Some(entry.track) != duplicate))
            && (!entry.balance.is_empty() || !entry.mute.is_empty())
    });

    let print_freeze = matches!(source, BounceMergeSource::Range { .. });
    snapshot.frozen_tracks.retain(|entry| {
        kept.contains(&entry.track) && (print_freeze || !source_ids.contains(&entry.track))
    });
    snapshot.loop_region = None;
    snapshot.master_gain = 1.0;
    instrument_groups.neutralize(&mut snapshot);
    snapshot.retain_clip_aliases_after_projection();
    snapshot.retain_automatic_track_names_after_projection();
    snapshot.retain_device_chain_out_sections_after_projection();
    snapshot.retain_modulation_after_projection();
    let isolated_project = Project::from_snapshot(snapshot).map_err(|e| e.to_string())?;
    let offline: Vec<_> = project
        .offline_assets()
        .filter(|id| isolated_project.asset(*id).is_some())
        .collect();
    isolated_project
        .with_offline_assets(offline)
        .map_err(|e| e.to_string())
}

struct MergeScratch<'a>(Vec<&'a Path>);
impl Drop for MergeScratch<'_> {
    fn drop(&mut self) {
        for path in &self.0 {
            let _ = fs::remove_file(path);
        }
    }
}

/// Stream-sum two float32 stereo WAV stems (placed at `source_offset` and
/// `target_offset` frames from the output start) into `dest_path` using
/// bounded chunk memory and atomic create-new WAV publication.
#[allow(clippy::too_many_arguments)]
fn mix_wav_files_streaming(
    dest_path: &Path,
    sample_rate: u32,
    total_frames: u64,
    preview: &hex_export::ExportControl,
    authored_frames: u64,
    source_wav: &Path,
    source_offset: u64,
    source_frames: u64,
    target_wav: &Path,
    target_offset: u64,
    target_frames: u64,
    cancelled: &dyn Fn() -> bool,
) -> Result<u64, String> {
    let limits = hex_media::WavReaderLimits::new(
        u64::from(u32::MAX),
        MAX_ARRANGEMENT_BOUNCE_FRAMES,
        128,
        MIX_CHUNK_FRAMES,
    );
    let mut source_reader =
        hex_media::WavFrameReader::open(source_wav, limits).map_err(|e| e.to_string())?;
    let mut target_reader =
        hex_media::WavFrameReader::open(target_wav, limits).map_err(|e| e.to_string())?;
    let mut scratch = vec![[0.0_f32; 2]; MIX_CHUNK_FRAMES];
    let mut cursor = 0_u64;
    let cancel_flag = AtomicBool::new(false);
    let report = hex_export::write_float_bounce_wav_new(
        dest_path,
        sample_rate,
        total_frames,
        &cancel_flag,
        |output| {
            if cancelled() {
                cancel_flag.store(true, Ordering::Relaxed);
                return Err(hex_export::ExportError::Cancelled);
            }
            for chunk in output.chunks_mut(MIX_CHUNK_FRAMES) {
                chunk.fill([0.0; 2]);
                let chunk_start = cursor;
                let chunk_end = chunk_start.saturating_add(chunk.len() as u64);
                for (reader, stem_offset, stem_frames) in [
                    (&mut source_reader, source_offset, source_frames),
                    (&mut target_reader, target_offset, target_frames),
                ] {
                    let stem_end = stem_offset.saturating_add(stem_frames);
                    let ov_start = chunk_start.max(stem_offset);
                    let ov_end = chunk_end.min(stem_end);
                    if ov_start >= ov_end {
                        continue;
                    }
                    let count = (ov_end - ov_start) as usize;
                    let read_from = ov_start - stem_offset;
                    let dst_offset = (ov_start - chunk_start) as usize;
                    reader
                        .read_frames_into_with_cancel(read_from, &mut scratch[..count], || {
                            cancelled()
                        })
                        .map_err(|err| {
                            if matches!(err, hex_media::ImportError::Cancelled) {
                                hex_export::ExportError::Cancelled
                            } else {
                                hex_export::ExportError::Render(hex_engine::Invalid(
                                    "failed to read merge bounce stem",
                                ))
                            }
                        })?;
                    for (dst, src) in chunk[dst_offset..dst_offset + count]
                        .iter_mut()
                        .zip(&scratch[..count])
                    {
                        dst[0] += src[0];
                        dst[1] += src[1];
                    }
                }
                // Only this sum has destination timing and phase cancellation.
                // Keep tail samples outside the authored preview footprint.
                preview.record_bounce_preview(chunk_start, authored_frames, chunk);
                cursor = chunk_end;
            }
            Ok(())
        },
    )
    .map_err(|e| e.to_string())?;
    Ok(report.frames)
}

/// Render the Arrangement item of a [`hex_project::BounceTarget::MergeInto`] bounce into
/// `dest_path`, mixing the shifted dragged source render with the target
/// track's own post-device render when the target has active Arrangement audio.
#[allow(clippy::too_many_arguments)]
pub(super) fn render_merge_into_arrangement_item<R>(
    session: &Session,
    source: &BounceMergeSource,
    dest_track: TrackId,
    item: &BounceTrack,
    dest_path: &Path,
    retained_resident: u64,
    item_control: &hex_export::ExportControl,
    cancelled: &dyn Fn() -> bool,
    prepare: &mut impl FnMut(
        &Session,
        &Project,
        &BounceTrack,
        u64,
        usize,
    ) -> Result<PreparedBounceWork<R>, PrepareBounceError>,
    render: &(
         impl Fn(
        &Path,
        R,
        &Project,
        &BounceTrack,
        bool,
        &hex_export::ExportControl,
    ) -> Result<u64, String>
         + Sync
     ),
) -> Result<u64, String> {
    let project = session.project();
    let merge = project
        .plan_merge_into_bounce(source, dest_track)
        .map_err(|e| e.to_string())?;
    let source_project = isolate_merge_sources(project, source, &merge)?;
    let source_clips = match source {
        BounceMergeSource::Clips { clips, .. } => clips.clone(),
        BounceMergeSource::Range { .. } => Vec::new(),
    };
    let source_item = BounceTrack {
        source: BounceSource::Arrangement,
        track: *merge
            .source_tracks
            .first()
            .ok_or("merge bounce source tracks missing")?,
        start: merge.source_start,
        end: merge.source_end,
        clips: source_clips,
    };
    let source_tails = matches!(source, BounceMergeSource::Clips { .. });

    // Fast path: target track has no active Arrangement material of its own, so
    // the shifted source render IS the final merged audio on the target track.
    let Some((target_start, target_end)) = merge.target_span else {
        let work = prepare(session, &source_project, &source_item, retained_resident, 0)
            .map_err(PrepareBounceError::into_message)?;
        return render(
            dest_path,
            work.runtime,
            &source_project,
            &source_item,
            source_tails,
            item_control,
        );
    };

    let basename = dest_path
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .ok_or("merge bounce output has no valid filename")?;
    let source_wav = dest_path.with_file_name(format!(".merge-source-{basename}"));
    let target_wav = dest_path.with_file_name(format!(".merge-target-{basename}"));
    let mut scratch = MergeScratch(Vec::new());

    if cancelled() {
        return Err("bounce cancelled".into());
    }
    let source_work = prepare(session, &source_project, &source_item, retained_resident, 0)
        .map_err(PrepareBounceError::into_message)?;
    let stem_control = item_control.intermediate_bounce();
    let source_frames = render(
        &source_wav,
        source_work.runtime,
        &source_project,
        &source_item,
        source_tails,
        &stem_control,
    )?;
    scratch.0.push(&source_wav);

    if cancelled() {
        return Err("bounce cancelled".into());
    }
    let target_item = BounceTrack {
        source: BounceSource::Arrangement,
        track: dest_track,
        start: target_start,
        end: target_end,
        clips: merge.target_clips.clone(),
    };
    let target_project = isolate_merge_target(project, &merge, &target_item)?;
    let target_work = prepare(session, &target_project, &target_item, retained_resident, 0)
        .map_err(PrepareBounceError::into_message)?;
    let target_frames = render(
        &target_wav,
        target_work.runtime,
        &target_project,
        &target_item,
        true,
        &stem_control,
    )?;
    scratch.0.push(&target_wav);

    if cancelled() {
        return Err("bounce cancelled".into());
    }
    let merged_start = item.start;
    let source_offset = merge
        .source_shifted_start
        .checked_sub(merged_start)
        .ok_or("merge bounce source offset underflows")?;
    let target_offset = target_start
        .checked_sub(merged_start)
        .ok_or("merge bounce target offset underflows")?;
    let source_end = source_offset
        .checked_add(source_frames)
        .ok_or("merge bounce source end overflows")?;
    let target_end = target_offset
        .checked_add(target_frames)
        .ok_or("merge bounce target end overflows")?;
    let total_frames = source_end
        .max(target_end)
        .min(MAX_ARRANGEMENT_BOUNCE_FRAMES);
    if total_frames < item.end - item.start {
        return Err("merge bounce output shorter than planned span".into());
    }
    mix_wav_files_streaming(
        dest_path,
        project.sample_rate(),
        total_frames,
        item_control,
        item.end - item.start,
        &source_wav,
        source_offset,
        source_frames,
        &target_wav,
        target_offset,
        target_frames,
        cancelled,
    )
}

#[cfg(test)]
mod tests {
    use crate::{Command, Created, PreparedImport, Session};
    use hex_lattice_contract::DeviceTypeId;
    use hex_project::{BounceMergeSource, BounceTarget, ClipGroupPosition, TimeRange, TrackId};
    use std::{
        fs,
        path::{Path, PathBuf},
        sync::atomic::{AtomicU64, Ordering},
    };

    struct TempDir(PathBuf);
    impl TempDir {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let dir = std::env::temp_dir().join(format!(
                "hex-merge-into-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn write_wav(path: &Path, rate: u32, frames: &[[f32; 2]]) {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let mut cursor = 0usize;
        hex_export::write_float_wav_new(path, rate, frames.len() as u64, &cancel, |out| {
            let n = out.len();
            out.copy_from_slice(&frames[cursor..cursor + n]);
            cursor += n;
            Ok(())
        })
        .unwrap();
    }

    fn add_audio_track(
        session: &mut Session,
        dir: &Path,
        name: &str,
        start: u64,
        sample: [f32; 2],
        len: usize,
    ) -> TrackId {
        let Created::Track(track) = session
            .command(Command::from(hex_project::TrackCommand::InsertTrack {
                name: name.into(),
                before_track: None,
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let path = dir.join(format!("{name}.wav"));
        write_wav(&path, 8_000, &vec![sample; len]);
        let decoded =
            hex_media::decode_wav_file(&path, hex_media::Limits::new(64_000, 4_000)).unwrap();
        session
            .import_prepared_audio_clip_revision(
                PreparedImport::new(decoded).unwrap(),
                track,
                start,
                None,
            )
            .unwrap();
        track
    }

    fn utility_gain_db(db: f32) -> hex_lattice_contract::NativeDeviceState {
        hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Effect,
            DeviceTypeId::from_static("hex.utility"),
        )
        .unwrap()
        .with_output_gain_db(db)
        .unwrap()
    }

    // These small fixtures have one bin per frame. Check both channels,
    // including signed offsets and overlap, against the published float WAV.
    fn assert_preview_matches(control: &hex_export::ExportControl, frames: &[[f32; 2]]) {
        let preview = control.bounce_item_waveform(0).expect("merged waveform");
        assert_eq!(preview.total_bins, frames.len());
        assert_eq!(preview.bins.len(), frames.len());
        for (peaks, frame) in preview.bins.iter().zip(frames) {
            for (peak, &sample) in peaks.iter().zip(frame) {
                assert_eq!((peak.min, peak.max), (sample, sample));
            }
        }
    }

    #[test]
    fn merge_into_clips_prints_independent_mixers_after_devices_before_summing() {
        let dir = TempDir::new();
        let mut session = Session::new(8_000, 16, 40_000).unwrap();
        let src = add_audio_track(&mut session, &dir.0, "src", 0, [0.2, 0.1], 128);
        let dest = add_audio_track(&mut session, &dir.0, "dest", 64, [0.1, -0.2], 128);

        // Put +6 dB utility on both tracks and non-unity mixer gain on both tracks.
        let gain_2x = 10.0_f32.powf(6.0 / 20.0);
        for track in [src, dest] {
            session
                .command(Command::from(hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: utility_gain_db(6.0),
                }))
                .unwrap();
        }
        session
            .command(Command::from(hex_project::TrackCommand::Gain {
                track: src,
                gain: 0.25,
            }))
            .unwrap();
        session
            .command(Command::from(hex_project::TrackCommand::Gain {
                track: dest,
                gain: 0.5,
            }))
            .unwrap();

        let src_clip = session.project().track(src).unwrap().clips()[0].id();
        let before = session.project().snapshot();
        let target = BounceTarget::MergeInto {
            source: BounceMergeSource::Clips {
                clips: vec![src_clip],
                anchor: src_clip,
                position: ClipGroupPosition::Audio(128),
            },
            target: dest,
        };
        let control = hex_export::ExportControl::default();
        let (Created::Clips { first, .. }, _) = session
            .bounce_arrangement(target, true, &dir.0, &control, None)
            .unwrap()
        else {
            panic!("expected merged clip");
        };

        let baked = session.project().track(dest).unwrap();
        assert!(baked.devices().is_empty());
        assert_eq!(baked.gain(), 1.0);
        assert!(!session.project().clip(src_clip).unwrap().active());
        let clip = session.project().clip(first).unwrap();
        assert_eq!((clip.start(), clip.duration()), (64, 192));

        let wav = session.project().asset(clip.asset()).unwrap();
        let decoded =
            hex_media::decode_wav_file(wav.path(), hex_media::Limits::new(64_000, 4_000)).unwrap();
        let frames = decoded.audio().frames();
        assert_preview_matches(&control, frames);
        assert_eq!(frames.len(), 192);
        let d_only = [0.05 * gain_2x, -0.1 * gain_2x];
        let s_only = [0.05 * gain_2x, 0.025 * gain_2x];
        let both = [d_only[0] + s_only[0], d_only[1] + s_only[1]];
        // Sample inside each steady region (skipping any utility smoother edge).
        for (idx, expected) in [(32, d_only), (96, both), (160, s_only)] {
            assert!(
                (frames[idx][0] - expected[0]).abs() < 1e-3
                    && (frames[idx][1] - expected[1]).abs() < 1e-3,
                "frame {idx}: got {:?}, expected {:?}",
                frames[idx],
                expected
            );
        }

        assert!(session.undo());
        assert_eq!(session.project().snapshot().tracks, before.tracks);
    }

    #[test]
    fn merge_into_range_and_empty_target_render_exact_pcm_and_undo() {
        let dir = TempDir::new();
        let mut session = Session::new(8_000, 16, 40_000).unwrap();
        let src = add_audio_track(&mut session, &dir.0, "src", 0, [0.25, -0.125], 256);
        let Created::Track(empty_dest) = session
            .command(Command::from(hex_project::TrackCommand::InsertTrack {
                name: "empty".into(),
                before_track: None,
            }))
            .unwrap()
        else {
            panic!("empty track");
        };
        session
            .command(Command::from(hex_project::DeviceCommand::InsertDevice {
                track: empty_dest,
                before: None,
                state: utility_gain_db(6.0),
            }))
            .unwrap();

        let range = TimeRange::new(vec![src], 32, 160).unwrap();
        let target = BounceTarget::MergeInto {
            source: BounceMergeSource::Range {
                range: range.clone(),
                expand_groups: true,
                start: 100,
            },
            target: empty_dest,
        };
        let control = hex_export::ExportControl::default();
        let (Created::Clips { first, .. }, _) = session
            .bounce_arrangement(target, true, &dir.0, &control, None)
            .unwrap()
        else {
            panic!("expected merged clip");
        };

        let baked = session.project().track(empty_dest).unwrap();
        assert!(baked.devices().is_empty());
        let clip = session.project().clip(first).unwrap();
        assert_eq!((clip.start(), clip.duration()), (100, 128));
        assert_eq!(
            session
                .project()
                .time_range_has_active_clips(&range)
                .unwrap(),
            Some(false)
        );
        let wav = session.project().asset(clip.asset()).unwrap();
        let decoded =
            hex_media::decode_wav_file(wav.path(), hex_media::Limits::new(64_000, 4_000)).unwrap();
        assert_eq!(decoded.audio().frames().len(), 128);
        assert_preview_matches(&control, decoded.audio().frames());
        assert!(
            decoded
                .audio()
                .frames()
                .iter()
                .all(|f| (f[0] - 0.25).abs() < 1e-5 && (f[1] + 0.125).abs() < 1e-5)
        );
        assert!(session.undo());
        assert_eq!(
            session.project().track(empty_dest).unwrap().devices().len(),
            1
        );
        assert!(
            session
                .project()
                .track(empty_dest)
                .unwrap()
                .clips()
                .is_empty()
        );
    }

    #[test]
    fn merge_into_same_track_copies_and_sums_sections_with_exact_pcm_for_clips_and_range() {
        let dir = TempDir::new();
        let mut session = Session::new(8_000, 16, 40_000).unwrap();
        let track = add_audio_track(&mut session, &dir.0, "sec1", 0, [0.25, -0.10], 100);
        let clip1 = session.project().track(track).unwrap().clips()[0].id();
        let sec2_path = dir.0.join("sec2.wav");
        write_wav(&sec2_path, 8_000, &vec![[0.15, 0.20]; 100]);
        let decoded_sec2 =
            hex_media::decode_wav_file(&sec2_path, hex_media::Limits::new(64_000, 4_000)).unwrap();
        session
            .import_prepared_audio_clip_revision(
                PreparedImport::new(decoded_sec2).unwrap(),
                track,
                200,
                None,
            )
            .unwrap();
        session
            .command(Command::from(hex_project::DeviceCommand::InsertDevice {
                track,
                before: None,
                state: utility_gain_db(6.0),
            }))
            .unwrap();
        session
            .command(Command::from(hex_project::TrackCommand::Gain {
                track,
                gain: 0.5,
            }))
            .unwrap();

        let gain = 10.0_f32.powf(6.0 / 20.0);
        let before = session.project().snapshot();

        // 1. Same-track clip merge: drag clip1 [0, 100) onto frame 200 of the same track.
        let clip_target = BounceTarget::MergeInto {
            source: BounceMergeSource::Clips {
                clips: vec![clip1],
                anchor: clip1,
                position: hex_project::ClipGroupPosition::Audio(200),
            },
            target: track,
        };
        let control = hex_export::ExportControl::default();
        let (Created::Clips { first, .. }, _) = session
            .bounce_arrangement(clip_target, true, &dir.0, &control, None)
            .unwrap()
        else {
            panic!("expected same-track merged clip");
        };
        let baked = session.project().track(track).unwrap();
        assert!(baked.devices().is_empty());
        assert_eq!(baked.gain(), 0.5);
        assert_eq!(baked.clips().len(), 1);
        let clip = session.project().clip(first).unwrap();
        assert!(clip.active());
        assert_eq!((clip.start(), clip.duration()), (0, 300));
        let wav = session.project().asset(clip.asset()).unwrap();
        let decoded =
            hex_media::decode_wav_file(wav.path(), hex_media::Limits::new(64_000, 4_000)).unwrap();
        let frames = decoded.audio().frames();
        assert_eq!(frames.len(), 300);
        assert_preview_matches(&control, frames);
        // [0, 100): original section 1 preserved (copied).
        for f in &frames[0..100] {
            assert!((f[0] - 0.25 * gain).abs() < 1e-3, "sec1 L: {}", f[0]);
            assert!((f[1] + 0.10 * gain).abs() < 1e-3, "sec1 R: {}", f[1]);
        }
        // [100, 200): untouched gap stays silent.
        for f in &frames[100..200] {
            assert!(f[0].abs() < 1e-5 && f[1].abs() < 1e-5, "gap: {f:?}");
        }
        // [200, 300): copied section 1 summed with section 2.
        for f in &frames[200..300] {
            assert!(
                (f[0] - (0.25 + 0.15) * gain).abs() < 1e-3,
                "sum L: {}",
                f[0]
            );
            assert!(
                (f[1] - (-0.10 + 0.20) * gain).abs() < 1e-3,
                "sum R: {}",
                f[1]
            );
        }

        assert!(session.undo());
        assert_eq!(session.project().snapshot().tracks, before.tracks);

        // 2. Same-track time-range merge: drag [0, 100) onto frame 200 of the same track.
        let range = TimeRange::new(vec![track], 0, 100).unwrap();
        let range_target = BounceTarget::MergeInto {
            source: BounceMergeSource::Range {
                range,
                expand_groups: true,
                start: 200,
            },
            target: track,
        };
        let control = hex_export::ExportControl::default();
        let (Created::Clips { first, .. }, _) = session
            .bounce_arrangement(range_target, true, &dir.0, &control, None)
            .unwrap()
        else {
            panic!("expected same-track range merged clip");
        };
        let baked_range = session.project().track(track).unwrap();
        assert!(baked_range.devices().is_empty());
        assert_eq!(baked_range.clips().len(), 1);
        let range_clip = session.project().clip(first).unwrap();
        assert!(
            range_clip.active(),
            "same-track range merge must keep the baked clip active across [0, 100)"
        );
        assert_eq!((range_clip.start(), range_clip.duration()), (0, 300));
        let wav = session.project().asset(range_clip.asset()).unwrap();
        let decoded =
            hex_media::decode_wav_file(wav.path(), hex_media::Limits::new(64_000, 4_000)).unwrap();
        let frames = decoded.audio().frames();
        assert_eq!(frames.len(), 300);
        assert_preview_matches(&control, frames);
        for f in &frames[0..100] {
            assert!((f[0] - 0.25 * gain).abs() < 1e-3);
            assert!((f[1] + 0.10 * gain).abs() < 1e-3);
        }
        for f in &frames[200..300] {
            assert!((f[0] - (0.25 + 0.15) * gain).abs() < 1e-3);
            assert!((f[1] - (-0.10 + 0.20) * gain).abs() < 1e-3);
        }
        assert!(session.undo());
        assert_eq!(session.project().snapshot().tracks, before.tracks);
    }
}
