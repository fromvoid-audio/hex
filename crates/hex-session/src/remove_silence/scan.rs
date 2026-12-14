//! Per-clip PCM scan routines and isolated single-clip snapshot builder for silence removal.
use super::{SCAN_CHUNK_FRAMES, SilenceScanner};
use crate::{SessionError, VerifiedAudioFile};
use hex_project::{Clip, MAX_CLIPS, Project, TrackContentSnapshot};
use std::collections::BTreeSet;

/// Control-side `MediaPages` adapter for offline silence scanning of
/// `VerifiedStreaming` clips whose non-resident edits take the engine path.
pub(super) struct VerifiedScanPages<'a, F> {
    files: &'a std::collections::BTreeMap<hex_project::AssetId, VerifiedAudioFile>,
    cancelled: &'a mut F,
    cached_key: Option<(hex_engine::StreamSourceKey, u64)>,
    page_buf: Vec<[f32; 2]>,
    error: Option<SessionError>,
}

impl<'a, F: FnMut() -> bool> VerifiedScanPages<'a, F> {
    pub(super) fn new(
        files: &'a std::collections::BTreeMap<hex_project::AssetId, VerifiedAudioFile>,
        cancelled: &'a mut F,
    ) -> Result<Self, SessionError> {
        let mut page_buf = Vec::new();
        page_buf
            .try_reserve_exact(hex_engine::STREAM_PAGE_FRAMES)
            .map_err(|_| SessionError::Allocation)?;
        Ok(Self {
            files,
            cancelled,
            cached_key: None,
            page_buf,
            error: None,
        })
    }

    pub(super) fn is_cancelled(&mut self) -> bool {
        (self.cancelled)()
    }

    pub(super) fn take_error(&mut self) -> Option<SessionError> {
        self.error.take()
    }
}

impl<F: FnMut() -> bool> hex_engine::MediaPages for VerifiedScanPages<'_, F> {
    fn page(
        &mut self,
        key: hex_engine::StreamSourceKey,
        page_index: u64,
    ) -> Option<hex_engine::BorrowedMediaPage<'_>> {
        if self.error.is_some() {
            return None;
        }
        if self.cached_key == Some((key, page_index)) {
            return Some(hex_engine::BorrowedMediaPage {
                page_index,
                frames: &self.page_buf,
            });
        }
        if key != hex_engine::StreamSourceKey::new(key.generation(), key.asset()) {
            self.error = Some(SessionError::Invalid(
                "remove silence requires resident audio for streamed pitched or warped clips",
            ));
            return None;
        }
        let Some(file) = self.files.get(&key.asset()) else {
            self.error = Some(SessionError::Invalid(
                "verified streamed source unavailable for silence scan",
            ));
            return None;
        };
        let page_frames = hex_engine::STREAM_PAGE_FRAMES as u64;
        let start = page_index.checked_mul(page_frames)?;
        if start >= file.playback_frames() {
            return None;
        }
        let end = start
            .saturating_add(page_frames)
            .min(file.playback_frames());
        self.page_buf.clear();
        let page_buf = &mut self.page_buf;
        match file.for_each_playback_chunk(start, end, self.cancelled, &mut |chunk| {
            page_buf.extend_from_slice(chunk);
            Ok(())
        }) {
            Ok(()) => {
                self.cached_key = Some((key, page_index));
                Some(hex_engine::BorrowedMediaPage {
                    page_index,
                    frames: &self.page_buf,
                })
            }
            Err(error) => {
                self.cached_key = None;
                self.error = Some(error);
                None
            }
        }
    }

    fn request_page(&mut self, _key: hex_engine::StreamSourceKey, _page_index: u64) {}
}

/// Merge kept spans from `[scan_start, scan_end)` with any untouched clip
/// prefix `[clip_start, scan_start)` and suffix `[scan_end, clip_end)`,
/// coalescing touching boundaries so the result stays strictly disjoint.
pub(super) fn merge_preserved_outer_spans(
    clip_start: u64,
    clip_end: u64,
    scan_start: u64,
    scan_end: u64,
    scanned: Vec<(u64, u64)>,
) -> Result<Vec<(u64, u64)>, SessionError> {
    if clip_start == scan_start && clip_end == scan_end {
        return Ok(scanned);
    }
    let mut merged: Vec<(u64, u64)> = Vec::new();
    merged
        .try_reserve(scanned.len().saturating_add(2))
        .map_err(|_| SessionError::Allocation)?;
    let mut push_coalesced = |start: u64, end: u64| {
        if start >= end {
            return;
        }
        if let Some((_, prev_end)) = merged.last_mut()
            && start <= *prev_end
        {
            *prev_end = (*prev_end).max(end);
        } else {
            merged.push((start, end));
        }
    };
    if clip_start < scan_start {
        push_coalesced(clip_start, scan_start);
    }
    for (start, end) in scanned {
        push_coalesced(start, end);
    }
    if scan_end < clip_end {
        push_coalesced(scan_end, clip_end);
    }
    if merged.len() > MAX_CLIPS {
        return Err(SessionError::Invalid(
            "remove silence split count exceeds clip limit",
        ));
    }
    Ok(merged)
}

pub(super) struct ReversedScanWindow {
    pub(super) rev_offset: u64,
    pub(super) rev_len: u64,
    pub(super) local: std::ops::Range<u64>,
}

pub(super) fn scan_plain_resident_clip(
    clip: &Clip,
    source_frames: &[[f32; 2]],
    local: std::ops::Range<u64>,
    scanner: &mut SilenceScanner,
    cancelled: &mut impl FnMut() -> bool,
) -> Result<(), SessionError> {
    let gain = clip.gain().linear();
    if gain == 0.0 {
        return scanner.observe_silence(local.end.saturating_sub(local.start));
    }
    let fade = clip.fade();
    let neutral_fade = fade.is_neutral();
    let source_offset = clip.source_offset();
    let source_length = clip.source_length();
    let looping = clip.looping();
    let source_phase = clip.source_phase();

    let mut chunk = Vec::new();
    chunk
        .try_reserve_exact(SCAN_CHUNK_FRAMES)
        .map_err(|_| SessionError::Allocation)?;
    chunk.resize(SCAN_CHUNK_FRAMES, [0.0; 2]);

    let mut elapsed = local.start;
    while elapsed < local.end {
        if cancelled() {
            return Err(SessionError::Invalid("remove silence cancelled"));
        }
        if !looping && elapsed >= source_length {
            return scanner.observe_silence(local.end - elapsed);
        }
        let remaining = local.end - elapsed;
        let take = usize::try_from(remaining.min(SCAN_CHUNK_FRAMES as u64))
            .map_err(|_| SessionError::Invalid("silence scan chunk overflow"))?;

        for (i, out) in chunk[..take].iter_mut().enumerate() {
            let t = elapsed + i as u64;
            if !looping && t >= source_length {
                *out = [0.0; 2];
                continue;
            }
            let rel = if !looping {
                t
            } else {
                let r = t % source_length;
                if source_phase == 0 {
                    r
                } else {
                    let until_wrap = source_length - source_phase;
                    if r >= until_wrap {
                        r - until_wrap
                    } else {
                        r + source_phase
                    }
                }
            };
            let idx = source_offset
                .checked_add(rel)
                .and_then(|v| usize::try_from(v).ok())
                .ok_or(SessionError::Invalid("audio source offset overflow"))?;
            let frame = source_frames
                .get(idx)
                .copied()
                .ok_or(SessionError::Invalid("audio source frame out of bounds"))?;
            let scale = if neutral_fade {
                gain
            } else {
                gain * fade.gain_at(t)
            };
            *out = [frame[0] * scale, frame[1] * scale];
        }
        scanner.observe(&chunk[..take])?;
        elapsed += take as u64;
    }
    Ok(())
}

pub(super) fn scan_plain_verified_clip(
    clip: &Clip,
    verified: &VerifiedAudioFile,
    local: std::ops::Range<u64>,
    scanner: &mut SilenceScanner,
    cancelled: &mut impl FnMut() -> bool,
) -> Result<(), SessionError> {
    let gain = clip.gain().linear();
    if gain == 0.0 {
        return scanner.observe_silence(local.end.saturating_sub(local.start));
    }
    let fade = clip.fade();
    let neutral_fade = fade.is_neutral();
    let source_offset = clip.source_offset();
    let source_length = clip.source_length();
    let looping = clip.looping();
    let source_phase = clip.source_phase();

    let mut scaled = Vec::new();
    let mut elapsed = local.start;

    while elapsed < local.end {
        if cancelled() {
            return Err(SessionError::Invalid("remove silence cancelled"));
        }
        if !looping && elapsed >= source_length {
            return scanner.observe_silence(local.end - elapsed);
        }
        let (seg_src_start, seg_len) = if !looping {
            let len = (local.end - elapsed).min(source_length - elapsed);
            (
                source_offset
                    .checked_add(elapsed)
                    .ok_or(SessionError::Invalid("audio source offset overflow"))?,
                len,
            )
        } else {
            let phase_pos = ((u128::from(source_phase) + u128::from(elapsed))
                % u128::from(source_length)) as u64;
            let len = (local.end - elapsed).min(source_length - phase_pos);
            (
                source_offset
                    .checked_add(phase_pos)
                    .ok_or(SessionError::Invalid("audio source offset overflow"))?,
                len,
            )
        };
        let seg_src_end = seg_src_start
            .checked_add(seg_len)
            .ok_or(SessionError::Invalid("audio source range overflow"))?;

        verified.for_each_playback_chunk(seg_src_start, seg_src_end, cancelled, &mut |raw| {
            if neutral_fade && gain == 1.0 {
                scanner.observe(raw)?;
            } else {
                scaled.clear();
                scaled
                    .try_reserve(raw.len())
                    .map_err(|_| SessionError::Allocation)?;
                for (i, &frame) in raw.iter().enumerate() {
                    let scale = if neutral_fade {
                        gain
                    } else {
                        gain * fade.gain_at(elapsed + i as u64)
                    };
                    scaled.push([frame[0] * scale, frame[1] * scale]);
                }
                scanner.observe(&scaled)?;
            }
            elapsed += raw.len() as u64;
            Ok(())
        })?;
    }
    Ok(())
}

pub(super) fn scan_plain_reversed_verified_clip(
    project: &Project,
    clip: &Clip,
    verified: &VerifiedAudioFile,
    window: ReversedScanWindow,
    scanner: &mut SilenceScanner,
    cancelled: &mut impl FnMut() -> bool,
) -> Result<(), SessionError> {
    let gain = clip.gain().linear();
    if gain == 0.0 {
        return scanner.observe_silence(window.local.end.saturating_sub(window.local.start));
    }
    let outer_fade = clip.projected_outer_fade(project.tempo_map())?;
    let audible_end = window.local.end.min(window.rev_len);
    let rev_end = window
        .rev_offset
        .checked_add(window.rev_len)
        .ok_or(SessionError::Invalid("reversed source range overflow"))?;

    let mut reversed_chunk = Vec::new();
    let mut elapsed = window.local.start;
    while elapsed < audible_end {
        if cancelled() {
            return Err(SessionError::Invalid("remove silence cancelled"));
        }
        let take = (audible_end - elapsed).min(SCAN_CHUNK_FRAMES as u64);
        let chunk_end = rev_end - elapsed;
        let chunk_start = chunk_end - take;

        let mut collected: Vec<[f32; 2]> = Vec::new();
        collected
            .try_reserve_exact(take as usize)
            .map_err(|_| SessionError::Allocation)?;
        verified.for_each_playback_chunk(chunk_start, chunk_end, cancelled, &mut |raw| {
            collected.extend_from_slice(raw);
            Ok(())
        })?;

        reversed_chunk.clear();
        reversed_chunk
            .try_reserve(collected.len())
            .map_err(|_| SessionError::Allocation)?;
        for (i, &frame) in collected.iter().rev().enumerate() {
            let t = elapsed + i as u64;
            let fade_gain = match &outer_fade {
                Some(fade) => fade.gain_at(t)?,
                None => 1.0,
            };
            let scale = gain * fade_gain;
            reversed_chunk.push([frame[0] * scale, frame[1] * scale]);
        }
        scanner.observe(&reversed_chunk)?;
        elapsed += take;
    }
    if window.local.end > elapsed {
        scanner.observe_silence(window.local.end - elapsed)?;
    }
    Ok(())
}

pub(super) fn isolated_single_clip_project(
    project: &Project,
    clip: &Clip,
) -> Result<Project, SessionError> {
    let track = project
        .tracks()
        .iter()
        .find(|track| {
            track
                .clips()
                .iter()
                .any(|candidate| candidate.id() == clip.id())
        })
        .ok_or(SessionError::Invalid(
            "selected arrangement audio clip no longer exists",
        ))?;

    let referenced: BTreeSet<hex_project::AssetId> = clip.referenced_assets().collect();
    let mut assets = Vec::new();
    assets
        .try_reserve_exact(referenced.len())
        .map_err(|_| SessionError::Allocation)?;
    for asset_id in referenced {
        let asset = project.asset(asset_id).ok_or(SessionError::Invalid(
            "cannot remove silence · audio source missing",
        ))?;
        assets.push(hex_project::AssetSnapshot {
            original_source: asset.original_source(),
            source_fingerprint: asset.source_fingerprint(),
            id: asset.id().value(),
            path: asset.path().to_path_buf(),
            source_sample_rate: asset.source_sample_rate(),
            source_frames: asset.source_frames(),
            playback_frames: asset.playback_frames(),
            conversion_version: asset.conversion_version(),
        });
    }

    let clip_snapshot = hex_project::ClipSnapshot {
        active: true,
        name: clip.name().to_owned(),
        flavor: clip.flavor(),
        id: clip.id().value(),
        asset: clip.asset().value(),
        start: clip.start(),
        duration: clip.duration(),
        source_offset: clip.source_offset(),
        source_length: clip.source_length(),
        looping: clip.looping(),
        source_phase: clip.source_phase(),
        edit: clip.audio_edit().cloned(),
        fade: clip.fade(),
        gain: clip.gain(),
    };
    let track_snapshot = hex_project::TrackSnapshot {
        group_output_mutes: Vec::new(),
        tags: Vec::new(),
        kind: track.kind(),
        parent_group: None,
        color: track.color(),
        gain_envelope: Vec::new(),
        gain_touch_spans: Vec::new(),
        gain_touch_epoch: 0,
        id: track.id().value(),
        name: track.name().to_owned(),
        gain: 1.0,
        balance: 0.0,
        muted: false,
        soloed: false,
        devices: Vec::new(),
        instrument: None,
        instrument_position: None,
        content: TrackContentSnapshot::Hybrid {
            audio_clips: vec![clip_snapshot],
            midi_clips: Vec::new(),
        },
        sends: Vec::new(),
    };

    let snapshot = hex_project::Snapshot {
        aliases: hex_project::ClipAliasesSnapshot::default(),
        native_sources: Vec::new(),
        arrangement_sections: Vec::new(),
        auto_first_section: hex_project::AutoFirstSectionSnapshot::Manual,
        track_sounds: Vec::new(),
        arrangement_locators: Vec::new(),
        tuning: project.tuning(),
        return_feeds: Vec::new(),
        automatic_track_names: Vec::new(),
        retained_source_paths: Vec::new(),
        mixer_automation: Vec::new(),
        frozen_tracks: Vec::new(),
        track_io: Vec::new(),
        scene_follow_actions: Vec::new(),
        track_midi_processors: Vec::new(),
        device_chain_out_sections: Vec::new(),
        group_track_limits: Vec::new(),
        solo_locked_tracks: Vec::new(),
        processing_bypassed_tracks: Vec::new(),
        main_processing_bypassed: false,
        main_mono: false,
        automation_modes: Vec::new(),
        reference_track: None,
        mark_types: Vec::new(),
        track_focal_ranges: Vec::new(),
        audio_feeds: Vec::new(),
        midi_routes: Vec::new(),
        sidechains: Vec::new(),
        device_output_routes: Vec::new(),
        import_provenance: None,
        sample_rate: project.sample_rate(),
        sample_rate_mode: project.sample_rate_mode(),
        next_id: project.next_identity(),
        assets,
        tracks: vec![track_snapshot],
        return_tracks: Vec::new(),
        session: hex_project::SessionSnapshot::default(),
        loop_region: None,
        master_gain: 1.0,
        target_gain_db: None,
        main_devices: Vec::new(),
        tempo_points: project.tempo_map().points().to_vec(),
        meter_points: project.meter_map().points().to_vec(),
    };
    Project::from_snapshot(snapshot).map_err(SessionError::from)
}
