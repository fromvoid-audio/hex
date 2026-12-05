//! Control-owned selected Arrangement bounce. Rendering and durable create-new
//! media finish before one reserved project/media/history adoption. Originals
//! remain untouched; failed/cancelled jobs remove only their own unpublished files.
use super::*;
use hex_project::{BounceFile, BounceTarget, BounceTrack, TrackContentSnapshot};
use std::{
    fs,
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};
mod console;
pub(crate) use console::console_midi_clip;
pub(crate) mod parallel;
pub(crate) mod streamed;
pub(crate) use parallel::{PrepareBounceError, PreparedBounceMedia, PreparedBounceWork};
pub use streamed::{StreamedBounceRequest, StreamedBouncer};
static NEXT_JOB: AtomicU64 = AtomicU64::new(0);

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
        BounceTarget::AudioGroup { .. } | BounceTarget::MergedRange(_) => false,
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

    if let BounceTarget::MergedRange(range) = target {
        let range = project
            .merged_bounce_range(range)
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
        snapshot.track_io.clear();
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
    // Only retained processors can own a sidechain or auxiliary output.
    // A missing key or destination on a retained route still fails validation.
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
        snapshot
            .device_output_routes
            .retain(|route| processors.contains(&route.device));
    }
    // Ancillary inventories have independent owners. Project them onto
    // the surviving rows before restoring the temporary render project.
    let kept: std::collections::BTreeSet<_> = snapshot.tracks.iter().map(|t| t.id).collect();
    for track in &mut snapshot.tracks {
        track.parent_group = track.parent_group.filter(|parent| kept.contains(parent));
    }
    snapshot.track_io.retain_mut(|entry| {
        if !kept.contains(&entry.track) {
            return false;
        }
        // Offline bounce has no live hardware input; InputMonitoring::In would
        // otherwise silence the track's authored clips and instruments.
        entry.monitoring = hex_project::InputMonitoring::Auto;
        true
    });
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
    if group_bus || matches!(target, BounceTarget::MergedRange(_)) {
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
        BounceTarget::Range(_) | BounceTarget::MergedRange(_)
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

impl Session {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn bounce_arrangement_using<R, T>(
        &mut self,
        target: BounceTarget,
        in_place: bool,
        directory: &Path,
        control: &hex_export::ExportControl,
        mut prepare: impl FnMut(&Session, &Project, u64) -> Result<R, String>,
        mut render: impl FnMut(
            &Path,
            R,
            &Project,
            &BounceTrack,
            bool,
            &hex_export::ExportControl,
        ) -> Result<u64, String>,
        commit: impl FnOnce(&mut Session, Vec<PreparedImport>, Vec<BounceFile>) -> Result<T, String>,
    ) -> Result<T, String> {
        if self.audio_mode != DocumentAudioMode::Resident {
            return Err("arrangement bounce requires resident audio".into());
        }
        let plan = self
            .project()
            .plan_arrangement_bounce(&target, in_place)
            .map_err(|e| e.to_string())?;
        if plan.is_empty() {
            if control.is_cancelled() || self.shutdown.load(Ordering::Acquire) {
                return Err("bounce cancelled".into());
            }
            return commit(self, Vec::new(), Vec::new());
        }
        if self
            .media
            .len()
            .checked_add(plan.len())
            .is_none_or(|n| n > MAX_ASSETS)
        {
            return Err("bounce exceeds resident asset limit".into());
        }
        fs::create_dir_all(directory)
            .map_err(|e| format!("could not create bounce folder: {e}"))?;
        let directory = fs::canonicalize(directory).map_err(|e| e.to_string())?;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let folder = directory.join(format!(
            "arrangement-{}-{nonce}-{}",
            std::process::id(),
            NEXT_JOB.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&folder).map_err(|e| format!("could not reserve bounce folder: {e}"))?;
        let paths = (0..plan.len())
            .map(|i| folder.join(format!("track-{i}.wav")))
            .collect::<Vec<_>>();
        let mut published = Vec::new();
        let result = (|| {
            control
                .prepare_bounce_items(plan.len())
                .map_err(|e| e.to_string())?;
            let mut prepared = Vec::new();
            let mut files = Vec::new();
            for (index, (item, path)) in plan.iter().zip(&paths).enumerate() {
                if control.is_cancelled() || self.shutdown.load(Ordering::Acquire) {
                    return Err("bounce cancelled".into());
                }
                let tails = target.includes_tails();
                let maximum = (item.end - item.start)
                    .checked_add(if tails {
                        u64::from(self.project().sample_rate())
                            .checked_mul(hex_export::MAX_ARRANGEMENT_BOUNCE_TAIL_SECONDS)
                            .ok_or("bounce tail budget overflows")?
                    } else {
                        0
                    })
                    .filter(|n| *n <= hex_project::MAX_ARRANGEMENT_BOUNCE_FRAMES)
                    .ok_or("bounce including tail allowance exceeds its frame budget")?;
                let retained = prepared
                    .iter()
                    .map(|p: &PreparedImport| p.waveform.source_frames() as u64)
                    .sum::<u64>();
                if self
                    .resident_frames
                    .checked_add(retained)
                    .and_then(|n| n.checked_add(maximum))
                    .and_then(|n| {
                        self.native_assets
                            .capacity_frames()
                            .ok()
                            .and_then(|a| a.checked_add(n))
                    })
                    .is_none_or(|n| n > self.max_resident_frames)
                {
                    return Err("bounce exceeds resident frame limit".into());
                }
                let source = isolated(self.project(), &target, item, in_place)?;
                let revision = prepare(
                    self,
                    &source,
                    maximum
                        .checked_add(retained)
                        .ok_or("bounce allowance overflows")?,
                )?;
                let item_control = control
                    .for_bounce_item(index, plan.len())
                    .map_err(|e| e.to_string())?;
                let frames = render(path, revision, &source, item, tails, &item_control)?;
                published.push(path.clone());
                let decoded = hex_media::decode_wav_file(
                    path,
                    hex_media::Limits::new(
                        64 * 1024 * 1024 + 44,
                        hex_project::MAX_ARRANGEMENT_BOUNCE_FRAMES as usize,
                    ),
                )
                .map_err(|e| e.to_string())?;
                prepared.push(PreparedImport::new(decoded).map_err(|e| e.to_string())?);
                item_control.finish_bounce_item();
                files.push(BounceFile {
                    source: item.source,
                    track: item.track,
                    start: item.start,
                    frames,
                    path: path.clone(),
                });
            }
            if control.is_cancelled() || self.shutdown.load(Ordering::Acquire) {
                return Err("bounce cancelled".into());
            }
            commit(self, prepared, files)
        })();
        if result.is_err() {
            for path in published {
                let _ = fs::remove_file(path);
            }
            // `folder` was freshly created exclusively for this bounce job via
            // `fs::create_dir`, and all worker threads have already joined.
            // Removing the directory tree also cleans up any staging files
            // retained by `hex-export` when a concurrent worker was cancelled
            // mid-publication.
            let _ = fs::remove_dir_all(&folder);
        }
        result
    }

    /// Bounded-concurrency parallel bounce execution with automatic resident or
    /// verified streamed media preparation per output.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn bounce_arrangement_parallel_using<R: Send, T>(
        &mut self,
        target: BounceTarget,
        in_place: bool,
        directory: &Path,
        control: &hex_export::ExportControl,
        resident_frame_budget: Option<u64>,
        prepare: impl FnMut(
            &Session,
            &Project,
            &BounceTrack,
            u64,
            usize,
        ) -> Result<PreparedBounceWork<R>, PrepareBounceError>,
        render: impl Fn(
            &Path,
            R,
            &Project,
            &BounceTrack,
            bool,
            &hex_export::ExportControl,
        ) -> Result<u64, String>
        + Sync,
        commit: impl FnOnce(
            &mut Session,
            Vec<PreparedBounceMedia>,
            Vec<BounceFile>,
        ) -> Result<T, String>,
    ) -> Result<T, String> {
        if self.audio_mode != DocumentAudioMode::Resident && self.source_reservation.is_none() {
            return Err("arrangement bounce requires resident audio".into());
        }
        let plan = self
            .project()
            .plan_arrangement_bounce(&target, in_place)
            .map_err(|e| e.to_string())?;
        if plan.is_empty() {
            if control.is_cancelled() || self.shutdown.load(Ordering::Acquire) {
                return Err("bounce cancelled".into());
            }
            return commit(self, Vec::new(), Vec::new());
        }
        if self
            .media
            .len()
            .checked_add(self.verified_sources.len())
            .and_then(|n| n.checked_add(plan.len()))
            .is_none_or(|n| n > MAX_ASSETS)
        {
            return Err("bounce exceeds resident asset limit".into());
        }
        fs::create_dir_all(directory)
            .map_err(|e| format!("could not create bounce folder: {e}"))?;
        let directory = fs::canonicalize(directory).map_err(|e| e.to_string())?;
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let folder = directory.join(format!(
            "arrangement-{}-{nonce}-{}",
            std::process::id(),
            NEXT_JOB.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&folder).map_err(|e| format!("could not reserve bounce folder: {e}"))?;
        let paths = (0..plan.len())
            .map(|i| folder.join(format!("track-{i}.wav")))
            .collect::<Vec<_>>();
        let mut published = Vec::new();
        let result = (|| {
            let (prepared, files) = parallel::run_bounce_plan(
                self,
                &target,
                in_place,
                &plan,
                &paths,
                control,
                resident_frame_budget,
                &mut published,
                prepare,
                &render,
            )?;
            commit(self, prepared, files)
        })();
        if result.is_err() {
            for path in published {
                let _ = fs::remove_file(path);
            }
            // `folder` was freshly created exclusively for this bounce job via
            // `fs::create_dir`, and all worker threads have already joined.
            // Removing the directory tree also cleans up any staging files
            // retained by `hex-export` when a concurrent worker was cancelled
            // mid-publication.
            let _ = fs::remove_dir_all(&folder);
        }
        result
    }

    /// Reserved complete media adoption. Accepts resident PCM outputs,
    /// content-verified streamed outputs, or a mix of both in plan order.
    /// The caller's last preparation hook rechecks cancellation and
    /// seals/enqueues only as its last fallible action.
    #[allow(clippy::too_many_arguments)] // One captured adoption intent per field.
    pub(crate) fn adopt_arrangement_bounce_using<T>(
        &mut self,
        target: BounceTarget,
        in_place: bool,
        adoption: hex_project::BounceAdoption,
        files: Vec<BounceFile>,
        prepared: Vec<PreparedBounceMedia>,
        previous: Option<&hex_engine::PreparedRevision>,
        prepare: impl FnOnce(import_batch::Preparation<'_>) -> Result<T, SessionError>,
    ) -> Result<(Created, T), SessionError> {
        enum AdoptedEntry {
            Resident(ResidentAsset),
            Verified(VerifiedAudioFile),
        }
        if prepared.len() != files.len()
            || (prepared.is_empty() && !(in_place && target.is_whole_track()))
        {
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
        for (member, file) in prepared.into_iter().zip(&files) {
            match member {
                PreparedBounceMedia::Resident(member) => {
                    if member.audio.sample_rate() != self.project().sample_rate()
                        || member.waveform.source_frames() as u64 != file.frames
                        || member.path != file.path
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
                        frames: file.frames,
                        file_identity: member.file_identity,
                    }));
                }
                PreparedBounceMedia::Verified(source) => {
                    if !source.matches_asset_format(self.project().sample_rate())
                        || source.source_frames() != file.frames
                        || source.path() != file.path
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
        let (created, (ids, artifact)) = self.editor.execute_prepared(
            Command::from(hex_project::ClipCommand::CommitArrangementBounce {
                target,
                in_place,
                adoption,
                files,
            }),
            |candidate| {
                let mut ids = candidate
                    .assets()
                    .filter(|a| !media.contains_key(&a.id()))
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
                    native,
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
            },
        )?;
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

impl Session {
    /// Headless control entry point; native workers use the same transaction
    /// with their existing device-resource admission/publication hook.
    pub fn bounce_arrangement(
        &mut self,
        target: BounceTarget,
        in_place: bool,
        directory: &Path,
        control: &hex_export::ExportControl,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), String> {
        self.bounce_arrangement_adopting(
            target,
            in_place,
            hex_project::BounceAdoption::NewTracks,
            directory,
            control,
            previous,
        )
    }

    /// As [`Self::bounce_arrangement`] with an explicit new-track adoption:
    /// optionally muting the sources or landing at a clip drop, in the same
    /// adoption edit and Undo step.
    pub fn bounce_arrangement_adopting(
        &mut self,
        target: BounceTarget,
        in_place: bool,
        adoption: hex_project::BounceAdoption,
        directory: &Path,
        control: &hex_export::ExportControl,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), String> {
        self.bounce_arrangement_adopting_with(
            target, in_place, adoption, directory, control, previous, None,
        )
    }

    /// As [`Self::bounce_arrangement_adopting`]; items with file-backed sources
    /// render through `streamed`, the host's offline page provider. Without one
    /// they refuse explicitly before adoption.
    #[allow(clippy::too_many_arguments)] // The adopting contract plus one host capability.
    pub fn bounce_arrangement_adopting_with(
        &mut self,
        target: BounceTarget,
        in_place: bool,
        adoption: hex_project::BounceAdoption,
        directory: &Path,
        control: &hex_export::ExportControl,
        previous: Option<&hex_engine::PreparedRevision>,
        streamed: Option<StreamedBouncer>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), String> {
        self.project()
            .validate_bounce_adoption(&target, in_place, adoption)
            .map_err(|e| e.to_string())?;
        let captured = target.clone();
        self.bounce_arrangement_parallel_using(
            target,
            in_place,
            directory,
            control,
            None,
            |session, project, _, _, _| {
                let waveforms = std::cell::RefCell::new(
                    session
                        .audio_clip_waveforms()
                        .map_err(|e| PrepareBounceError::Fatal(e.to_string()))?,
                );
                crate::prepare_with_waveforms(
                    project,
                    &session.media_bank(),
                    session.sine_table(),
                    None,
                    &session.audio_transforms,
                    &waveforms,
                )
                .map(|prepared| PreparedBounceWork {
                    runtime: streamed::BounceRevision::capture(
                        Arc::new(prepared),
                        &session.verified_sources,
                    ),
                    runtime_bytes: 0,
                })
                .map_err(|e| PrepareBounceError::Fatal(e.to_string()))
            },
            |path, revision, project, item, tails, control| {
                streamed::render(
                    path,
                    revision,
                    Some(project),
                    None,
                    item.start,
                    item.end - item.start,
                    tails,
                    control,
                    streamed,
                    None,
                )
            },
            |session, prepared, files| {
                session
                    .adopt_arrangement_bounce_using(
                        captured,
                        in_place,
                        adoption,
                        files,
                        prepared,
                        previous,
                        |input| {
                            crate::import_batch::prepare_asset_free(input, &mut || {
                                control.seal_prepared_adoption().map_err(|_| {
                                    SessionError::Invalid("bounce cancelled before adoption")
                                })
                            })
                        },
                    )
                    .map_err(|e| e.to_string())
            },
        )
    }

    /// Freeze an ordinary track by rendering its post-device/pre-mixer audio to
    /// a verified project-rate WAV in `directory` and adopting it via
    /// [`Command::FreezeTrack`]. Original clips, MIDI, instrument, devices, and
    /// automation remain intact across save/reopen and Undo/Redo.
    pub fn freeze_track(
        &mut self,
        track: hex_project::TrackId,
        directory: &Path,
        control: &hex_export::ExportControl,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<(Created, Arc<hex_engine::PreparedRevision>), String> {
        let owner = self
            .project()
            .track(track)
            .ok_or_else(|| "track no longer exists".to_owned())?;
        if owner.is_group() {
            return Err("group tracks cannot be frozen directly".into());
        }
        if owner.is_frozen() {
            return Err("track is already frozen".into());
        }
        if self
            .project()
            .plan_arrangement_bounce(&BounceTarget::Track(track), true)
            .map_err(|e| e.to_string())?
            .is_empty()
        {
            return Err("track has no active arrangement material to freeze".into());
        }
        self.bounce_arrangement_using(
            BounceTarget::Track(track),
            true,
            directory,
            control,
            |session, project, _| {
                let waveforms = std::cell::RefCell::new(
                    session.audio_clip_waveforms().map_err(|e| e.to_string())?,
                );
                crate::prepare_with_waveforms(
                    project,
                    &session.media_bank(),
                    session.sine_table(),
                    None,
                    &session.audio_transforms,
                    &waveforms,
                )
                .map(|prepared| {
                    streamed::BounceRevision::capture(Arc::new(prepared), &session.verified_sources)
                })
                .map_err(|e| e.to_string())
            },
            |path, revision, project, item, tails, control| {
                streamed::render(
                    path,
                    revision,
                    Some(project),
                    None,
                    item.start,
                    item.end - item.start,
                    tails,
                    control,
                    None,
                    None,
                )
            },
            |session, prepared, files| {
                session
                    .adopt_track_freeze(track, files, prepared, previous, |input| {
                        crate::import_batch::prepare_asset_free(input, &mut || {
                            control.seal_prepared_adoption().map_err(|_| {
                                SessionError::Invalid("track freeze cancelled before adoption")
                            })
                        })
                    })
                    .map_err(|e| e.to_string())
            },
        )
    }

    /// Unfreeze a frozen track, restoring live playback of its untouched
    /// original MIDI, clips, devices, and automation in one Undo step.
    pub fn unfreeze_track(
        &mut self,
        track: hex_project::TrackId,
    ) -> Result<Arc<hex_engine::PreparedRevision>, SessionError> {
        self.command(Command::from(hex_project::TrackCommand::UnfreezeTrack {
            track,
        }))?;
        self.compile_prepared_revision(None)
    }

    fn adopt_track_freeze<T>(
        &mut self,
        track: hex_project::TrackId,
        mut files: Vec<BounceFile>,
        mut prepared: Vec<PreparedImport>,
        previous: Option<&hex_engine::PreparedRevision>,
        prepare: impl FnOnce(import_batch::Preparation<'_>) -> Result<T, SessionError>,
    ) -> Result<(Created, T), SessionError> {
        if files.len() != 1 || prepared.len() != 1 {
            return Err(SessionError::Invalid(
                "track freeze requires one rendered file",
            ));
        }
        let file = files
            .pop()
            .ok_or(SessionError::Invalid("missing freeze file"))?;
        let member = prepared
            .pop()
            .ok_or(SessionError::Invalid("missing freeze media"))?;
        if member.audio.sample_rate() != self.project().sample_rate()
            || member.waveform.source_frames() as u64 != file.frames
            || member.path != file.path
        {
            return Err(SessionError::Invalid(
                "freeze decoded media differs from output",
            ));
        }
        self.media
            .try_reserve(1)
            .map_err(|_| SessionError::Allocation)?;
        let additional = member.additional_pcm_frames(
            self.media
                .values()
                .flat_map(|r: &ResidentAsset| [&r.source_audio, &r.audio]),
        )?;
        let total_frames = self
            .resident_frames
            .checked_add(additional)
            .filter(|n| {
                self.native_assets
                    .capacity_frames()
                    .ok()
                    .and_then(|a| a.checked_add(*n))
                    .is_some_and(|n| n <= self.max_resident_frames)
            })
            .ok_or(SessionError::Invalid("freeze resident frame limit reached"))?;
        self.validate_native_legacy_budget(total_frames)?;
        let bins = member.waveform.cached_bin_count();
        let total_bins = self
            .resident_waveform_bins
            .checked_add(bins)
            .ok_or(SessionError::Invalid("freeze waveform count overflows"))?;
        let total_bytes = self
            .resident_waveform_bytes
            .checked_add(
                member
                    .waveform
                    .summary_bytes()
                    .ok_or(SessionError::Allocation)?,
            )
            .ok_or(SessionError::Allocation)?;
        let resident = ResidentAsset {
            source_audio: member.source_audio,
            audio: member.audio,
            waveform: member.waveform,
            frames: file.frames,
            file_identity: member.file_identity,
        };
        let mut media = self.media_bank();
        let waveforms = std::cell::RefCell::new(self.audio_clip_waveforms()?);
        let legacy = self
            .media
            .values()
            .chain(std::iter::once(&resident))
            .flat_map(|r| [&r.source_audio, &r.audio])
            .collect::<Vec<_>>();
        let table = self.sine_table();
        let native = &self.native_assets;
        let transforms = &self.audio_transforms;
        let limits = self.native_reservation;
        let max_frames = self.max_resident_frames;
        let shutdown = &self.shutdown;
        let wake = &self.wake_signal;
        let (created, (asset_id, artifact)) = self.editor.execute_prepared(
            Command::from(hex_project::TrackCommand::FreezeTrack {
                track,
                path: file.path,
                start: file.start,
                duration: file.frames,
                frames: file.frames,
            }),
            |candidate| {
                let asset_id = candidate
                    .track(track)
                    .and_then(|t| t.frozen())
                    .map(|f| f.asset)
                    .ok_or(SessionError::Invalid("freeze candidate asset missing"))?;
                media.insert(asset_id, resident.audio.clone());
                let artifact = prepare(import_batch::Preparation {
                    project: candidate,
                    media: &media,
                    native,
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
                Ok::<_, SessionError>((asset_id, artifact))
            },
        )?;
        *self.audio_clip_waveforms.get_mut() = waveforms.into_inner();
        self.media.insert(asset_id, resident);
        self.resident_frames = total_frames;
        self.resident_waveform_bins = total_bins;
        self.resident_waveform_bytes = total_bytes;
        Ok((created, artifact))
    }
}

#[cfg(test)]
mod tests;
