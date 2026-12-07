//! Control-side audible silence scanner and Arrangement silence-removal planner.
//!
//! Scans each selected Arrangement audio clip's actual playback samples against
//! a realistic audible-silence threshold (`-60 dBFS`) with hysteresis-safe
//! minimum silence duration (`150 ms`) and transient/tail padding (`10 ms` lead,
//! `40 ms` trail). Offline or unavailable sources refuse explicitly and are
//! never mistaken for silence.
use crate::{Session, SessionError, VerifiedAudioFile};
use hex_project::{Clip, ClipId, ClipSilencePlan, MAX_CLIPS, Project, TrackContentSnapshot};
use std::collections::BTreeSet;

/// Audible silence threshold in dBFS (`10^(-60/20) = 0.001` linear peak).
/// Signals below `-60 dBFS` (digital zero, 16-bit dither, quiet room tone)
/// are treated as silence while audible audio and soft reverb tails remain intact.
pub const DEFAULT_SILENCE_THRESHOLD_DBFS: f32 = -60.0;
/// Minimum continuous silent duration required to trim or split a clip (ms).
/// Shorter dips (zero-crossings, consonant pauses, tight gaps) are bridged.
pub const DEFAULT_MIN_SILENCE_MS: u64 = 150;
/// Pre-roll kept ahead of each audible onset so attacks stay unclipped (ms).
pub const DEFAULT_LEAD_PAD_MS: u64 = 10;
/// Post-roll kept after each audible offset so natural decays fade cleanly (ms).
pub const DEFAULT_TRAIL_PAD_MS: u64 = 40;

const SCAN_CHUNK_FRAMES: usize = 4096;
const MAX_NESTED_ASSET_VISITS: usize = 4096;

/// Parameters controlling audible silence detection.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SilenceScanConfig {
    pub threshold_dbfs: f32,
    pub min_silence_ms: u64,
    pub lead_pad_ms: u64,
    pub trail_pad_ms: u64,
}

impl Default for SilenceScanConfig {
    fn default() -> Self {
        Self {
            threshold_dbfs: DEFAULT_SILENCE_THRESHOLD_DBFS,
            min_silence_ms: DEFAULT_MIN_SILENCE_MS,
            lead_pad_ms: DEFAULT_LEAD_PAD_MS,
            trail_pad_ms: DEFAULT_TRAIL_PAD_MS,
        }
    }
}

impl SilenceScanConfig {
    fn threshold_linear(self) -> Result<f32, SessionError> {
        if !self.threshold_dbfs.is_finite() || self.threshold_dbfs > 0.0 {
            return Err(SessionError::Invalid("invalid silence threshold"));
        }
        let linear = 10.0_f32.powf(self.threshold_dbfs / 20.0);
        if !linear.is_finite() || linear < 0.0 {
            return Err(SessionError::Invalid("invalid silence threshold"));
        }
        Ok(linear)
    }

    fn ms_to_frames(sample_rate: u32, ms: u64) -> Result<u64, SessionError> {
        if sample_rate == 0 {
            return Err(SessionError::Invalid("invalid project sample rate"));
        }
        let frames = u128::from(sample_rate)
            .checked_mul(u128::from(ms))
            .map(|n| n / 1_000)
            .ok_or(SessionError::Invalid("silence scan duration overflow"))?;
        u64::try_from(frames).map_err(|_| SessionError::Invalid("silence scan duration overflow"))
    }
}

/// Bounded streaming state machine that identifies non-silent timeline spans
/// from contiguous project-rate stereo frames.
pub struct SilenceScanner {
    threshold_linear: f32,
    min_silence_frames: u64,
    lead_pad_frames: u64,
    trail_pad_frames: u64,
    cursor: u64,
    max_regions: usize,
    regions: Vec<(u64, u64)>,
}

impl SilenceScanner {
    pub fn new(sample_rate: u32, config: SilenceScanConfig) -> Result<Self, SessionError> {
        let threshold_linear = config.threshold_linear()?;
        let min_silence_frames =
            SilenceScanConfig::ms_to_frames(sample_rate, config.min_silence_ms)?;
        let lead_pad_frames = SilenceScanConfig::ms_to_frames(sample_rate, config.lead_pad_ms)?;
        let trail_pad_frames = SilenceScanConfig::ms_to_frames(sample_rate, config.trail_pad_ms)?;
        Ok(Self {
            threshold_linear,
            min_silence_frames,
            lead_pad_frames,
            trail_pad_frames,
            cursor: 0,
            max_regions: MAX_CLIPS.saturating_mul(2).saturating_add(2),
            regions: Vec::new(),
        })
    }

    /// Advance the scan with a chunk of contiguous stereo frames at the current offset.
    pub fn observe(&mut self, frames: &[[f32; 2]]) -> Result<(), SessionError> {
        for &[left, right] in frames {
            let pos = self.cursor;
            self.cursor = self
                .cursor
                .checked_add(1)
                .ok_or(SessionError::Invalid("silence scan frame count overflow"))?;
            let peak = stereo_peak(left, right);
            if peak >= self.threshold_linear {
                if let Some((_, last_end)) = self.regions.last_mut()
                    && pos - *last_end < self.min_silence_frames
                {
                    *last_end = pos + 1;
                    continue;
                }
                if self.regions.len() >= self.max_regions {
                    return Err(SessionError::Invalid(
                        "remove silence split count exceeds clip limit",
                    ));
                }
                self.regions.push((pos, pos + 1));
            }
        }
        Ok(())
    }

    /// Advance the scan across `count` exact digital-zero frames in O(1).
    pub fn observe_silence(&mut self, count: u64) -> Result<(), SessionError> {
        self.cursor = self
            .cursor
            .checked_add(count)
            .ok_or(SessionError::Invalid("silence scan frame count overflow"))?;
        Ok(())
    }

    /// Finalize kept absolute timeline intervals `[start, end)` anchored at `clip_start`.
    /// Completely silent clips return an empty vector.
    pub fn finish(self, clip_start: u64) -> Result<Vec<(u64, u64)>, SessionError> {
        let total = self.cursor;
        if self.regions.is_empty() || total == 0 {
            return Ok(Vec::new());
        }

        let mut padded: Vec<(u64, u64)> = Vec::new();
        padded
            .try_reserve(self.regions.len())
            .map_err(|_| SessionError::Allocation)?;

        let last_index = self.regions.len() - 1;
        for (index, &(raw_start, raw_end)) in self.regions.iter().enumerate() {
            let start = if index == 0 && raw_start < self.min_silence_frames {
                0
            } else {
                raw_start.saturating_sub(self.lead_pad_frames)
            };
            let end =
                if index == last_index && total.saturating_sub(raw_end) < self.min_silence_frames {
                    total
                } else {
                    raw_end.saturating_add(self.trail_pad_frames).min(total)
                };

            if let Some((_, prev_end)) = padded.last_mut()
                && start <= *prev_end
            {
                *prev_end = (*prev_end).max(end);
            } else {
                padded.push((start, end));
            }
        }

        if padded.len() > MAX_CLIPS {
            return Err(SessionError::Invalid(
                "remove silence split count exceeds clip limit",
            ));
        }

        let mut absolute = Vec::new();
        absolute
            .try_reserve_exact(padded.len())
            .map_err(|_| SessionError::Allocation)?;
        for (local_start, local_end) in padded {
            let start = clip_start
                .checked_add(local_start)
                .ok_or(SessionError::Invalid("silence scan timeline overflow"))?;
            let end = clip_start
                .checked_add(local_end)
                .ok_or(SessionError::Invalid("silence scan timeline overflow"))?;
            absolute.push((start, end));
        }
        Ok(absolute)
    }
}

#[inline]
fn stereo_peak(left: f32, right: f32) -> f32 {
    let l = if left.is_finite() { left.abs() } else { 0.0 };
    let r = if right.is_finite() { right.abs() } else { 0.0 };
    l.max(r)
}

/// Result summary for reporting a silence-removal run to the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RemoveSilenceOutcome {
    pub removed_clips: usize,
    pub trimmed_clips: usize,
    pub split_clips: usize,
    pub added_clips: usize,
}

impl RemoveSilenceOutcome {
    pub fn changed(self) -> bool {
        self.removed_clips > 0 || self.trimmed_clips > 0 || self.split_clips > 0
    }

    pub fn status_message(self) -> String {
        self.status_message_for_scope(false)
    }

    pub fn status_message_for_scope(self, time_range: bool) -> String {
        if !self.changed() {
            return if time_range {
                "no silence found in selected time range".into()
            } else {
                "no silence found in selected audio clips".into()
            };
        }
        let mut parts = Vec::new();
        if self.removed_clips > 0 {
            parts.push(if self.removed_clips == 1 {
                "1 silent clip removed".to_owned()
            } else {
                format!("{} silent clips removed", self.removed_clips)
            });
        }
        if self.split_clips > 0 {
            parts.push(if self.split_clips == 1 {
                "1 clip split".to_owned()
            } else {
                format!("{} clips split", self.split_clips)
            });
        }
        if self.trimmed_clips > 0 {
            parts.push(if self.trimmed_clips == 1 {
                "1 clip trimmed".to_owned()
            } else {
                format!("{} clips trimmed", self.trimmed_clips)
            });
        }
        format!("removed silence · {}", parts.join(", "))
    }
}

pub fn summarize_plans(project: &Project, plans: &[ClipSilencePlan]) -> RemoveSilenceOutcome {
    let mut outcome = RemoveSilenceOutcome {
        removed_clips: 0,
        trimmed_clips: 0,
        split_clips: 0,
        added_clips: 0,
    };
    for plan in plans {
        let Some(clip) = project.clip(plan.clip) else {
            continue;
        };
        let start = clip.start();
        let end = start.saturating_add(clip.duration());
        match plan.keep.as_slice() {
            [] => outcome.removed_clips += 1,
            [(s, e)] if *s == start && *e == end => {}
            [_] => outcome.trimmed_clips += 1,
            many => {
                outcome.split_clips += 1;
                outcome.added_clips += many.len() - 1;
            }
        }
    }
    outcome
}

impl Session {
    /// Scan the selected Arrangement audio clips and build a validated
    /// `ClipSilencePlan` per clip without mutating canonical state.
    /// When `time_range` is `Some((start, end))`, only each clip's overlap with
    /// `[start, end)` is scanned; portions outside the range remain untouched.
    pub fn plan_remove_clip_silence(
        &self,
        clips: &[ClipId],
        time_range: Option<(u64, u64)>,
        config: SilenceScanConfig,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<Vec<ClipSilencePlan>, SessionError> {
        if let Some((start, end)) = time_range
            && start >= end
        {
            return Err(SessionError::Invalid(
                "remove silence time range must be non-empty",
            ));
        }
        if clips.is_empty() || clips.len() > MAX_CLIPS {
            return Err(SessionError::Invalid(
                "remove silence requires a bounded arrangement audio clip selection",
            ));
        }
        let mut unique = BTreeSet::new();
        for &id in clips {
            if !unique.insert(id) {
                return Err(SessionError::Invalid(
                    "remove silence selection contains duplicate clips",
                ));
            }
        }

        let project = self.project();
        let mut ordered_clips: Vec<&Clip> = Vec::new();
        ordered_clips
            .try_reserve_exact(clips.len())
            .map_err(|_| SessionError::Allocation)?;
        for track in project.tracks() {
            for clip in track.clips() {
                if unique.contains(&clip.id()) {
                    ordered_clips.push(clip);
                }
            }
        }
        if ordered_clips.len() != unique.len() {
            return Err(SessionError::Invalid(
                "selected arrangement audio clip no longer exists",
            ));
        }

        for clip in &ordered_clips {
            self.ensure_clip_sources_available(project, clip)?;
        }

        let mut media_bank = None;
        let mut plans = Vec::new();
        plans
            .try_reserve_exact(ordered_clips.len())
            .map_err(|_| SessionError::Allocation)?;
        for clip in ordered_clips {
            if cancelled() {
                return Err(SessionError::Invalid("remove silence cancelled"));
            }
            let keep = self.scan_clip_keep_ranges(
                project,
                clip,
                time_range,
                config,
                &mut media_bank,
                &mut cancelled,
            )?;
            plans.push(ClipSilencePlan {
                clip: clip.id(),
                keep,
            });
        }
        Ok(plans)
    }

    fn ensure_clip_sources_available(
        &self,
        project: &Project,
        clip: &Clip,
    ) -> Result<(), SessionError> {
        let mut stack: Vec<&Clip> = vec![clip];
        let mut visited = 0usize;
        while let Some(current) = stack.pop() {
            visited += 1;
            if visited > MAX_NESTED_ASSET_VISITS {
                return Err(SessionError::Invalid(
                    "cannot remove silence · audio clip nesting exceeds limit",
                ));
            }
            let asset_id = current.asset();
            if project.asset(asset_id).is_none() {
                return Err(SessionError::Invalid(
                    "cannot remove silence · audio source missing",
                ));
            }
            if project.asset_offline(asset_id) {
                return Err(SessionError::Invalid(
                    "cannot remove silence · audio source is offline",
                ));
            }
            if self.native_assets.contains(asset_id) && !self.media.contains_key(&asset_id) {
                return Err(SessionError::DeviceAssetClipUnsupported(asset_id));
            }
            if !self.media.contains_key(&asset_id) && !self.verified_sources.contains_key(&asset_id)
            {
                return Err(SessionError::Invalid(
                    "cannot remove silence · audio source is unavailable",
                ));
            }
            if let Some(edit) = current.audio_edit()
                && let Some(events) = &edit.domain.events
            {
                for root in &events.sources {
                    stack.push(&root.clip);
                }
            }
        }
        Ok(())
    }

    fn scan_clip_keep_ranges(
        &self,
        project: &Project,
        clip: &Clip,
        time_range: Option<(u64, u64)>,
        config: SilenceScanConfig,
        media_bank: &mut Option<crate::MediaBank>,
        cancelled: &mut impl FnMut() -> bool,
    ) -> Result<Vec<(u64, u64)>, SessionError> {
        let clip_start = clip.start();
        let clip_end = clip_start
            .checked_add(clip.duration())
            .ok_or(SessionError::Invalid("audio clip timeline end overflow"))?;
        let (scan_start, scan_end) = match time_range {
            Some((range_start, range_end)) => {
                let overlap_start = clip_start.max(range_start);
                let overlap_end = clip_end.min(range_end);
                if overlap_start >= overlap_end {
                    return Ok(vec![(clip_start, clip_end)]);
                }
                (overlap_start, overlap_end)
            }
            None => (clip_start, clip_end),
        };
        let local_start = scan_start - clip_start;
        let local_end = scan_end - clip_start;

        let sample_rate = project.sample_rate();
        let mut scanner = SilenceScanner::new(sample_rate, config)?;
        let local_range = local_start..local_end;

        if clip.audio_edit().is_none() {
            if let Some(audio) = self.audio(clip.asset()) {
                scan_plain_resident_clip(
                    clip,
                    audio.frames(),
                    local_range,
                    &mut scanner,
                    cancelled,
                )?;
            } else if let Some(verified) = self.verified_sources.get(&clip.asset()) {
                scan_plain_verified_clip(clip, verified, local_range, &mut scanner, cancelled)?;
            } else {
                return Err(SessionError::Invalid(
                    "cannot remove silence · audio source is unavailable",
                ));
            }
        } else if let Some(verified) = self.verified_sources.get(&clip.asset())
            && !hex_engine::audio_transform::AudioTransformPreparation::clip_requires_resident_source(
                clip,
            )
            && let Some((rev_offset, rev_len)) =
                clip.audio_edit().and_then(|e| e.plain_reversed_source(clip))
        {
            scan_plain_reversed_verified_clip(
                project,
                clip,
                verified,
                ReversedScanWindow {
                    rev_offset,
                    rev_len,
                    local: local_range,
                },
                &mut scanner,
                cancelled,
            )?;
        } else {
            let media = media_bank.get_or_insert_with(|| self.media_bank());
            self.scan_edited_clip_via_engine(
                project,
                clip,
                local_range,
                media,
                &mut scanner,
                cancelled,
            )?;
        }

        let scanned = scanner.finish(scan_start)?;
        merge_preserved_outer_spans(clip_start, clip_end, scan_start, scan_end, scanned)
    }

    fn scan_edited_clip_via_engine(
        &self,
        project: &Project,
        clip: &Clip,
        local: std::ops::Range<u64>,
        media: &crate::MediaBank,
        scanner: &mut SilenceScanner,
        cancelled: &mut impl FnMut() -> bool,
    ) -> Result<(), SessionError> {
        let isolated = isolated_single_clip_project(project, clip)?;
        let prepared = if media.verified.is_empty() {
            hex_engine::PreparedRevision::prepare_with_audio_transforms(
                &isolated,
                &media.resident,
                self.sine_table(),
                None,
                &self.audio_transforms,
            )
            .map_err(SessionError::from)?
        } else {
            media
                .prepare_with_effects(
                    &isolated,
                    self.sine_table(),
                    None,
                    None,
                    Some(&self.audio_transforms),
                )
                .map_err(SessionError::from)?
        };
        let playback = prepared.arrangement();
        let mut renderer = hex_engine::Renderer::new(playback);
        let seek_frame = clip
            .start()
            .checked_add(local.start)
            .ok_or(SessionError::Invalid("silence scan timeline overflow"))?;
        renderer.seek(seek_frame);
        renderer.play();

        let mut buffer = Vec::new();
        buffer
            .try_reserve_exact(SCAN_CHUNK_FRAMES)
            .map_err(|_| SessionError::Allocation)?;
        buffer.resize(SCAN_CHUNK_FRAMES, [0.0; 2]);

        let mut remaining = local.end.saturating_sub(local.start);
        if playback.contains_streamed_sources() {
            let mut pages = VerifiedScanPages::new(&self.verified_sources, cancelled)?;
            while remaining > 0 {
                if pages.is_cancelled() {
                    return Err(SessionError::Invalid("remove silence cancelled"));
                }
                let take = usize::try_from(remaining.min(SCAN_CHUNK_FRAMES as u64))
                    .map_err(|_| SessionError::Invalid("silence scan block overflow"))?;
                renderer.render_with_pages(&mut buffer[..take], &mut pages)?;
                if let Some(error) = pages.take_error() {
                    return Err(error);
                }
                scanner.observe(&buffer[..take])?;
                remaining -= take as u64;
            }
        } else {
            while remaining > 0 {
                if cancelled() {
                    return Err(SessionError::Invalid("remove silence cancelled"));
                }
                let take = usize::try_from(remaining.min(SCAN_CHUNK_FRAMES as u64))
                    .map_err(|_| SessionError::Invalid("silence scan block overflow"))?;
                renderer.render(&mut buffer[..take])?;
                scanner.observe(&buffer[..take])?;
                remaining -= take as u64;
            }
        }
        Ok(())
    }
}

/// Control-side `MediaPages` adapter for offline silence scanning of
/// `VerifiedStreaming` clips whose non-resident edits take the engine path.
struct VerifiedScanPages<'a, F> {
    files: &'a std::collections::BTreeMap<hex_project::AssetId, VerifiedAudioFile>,
    cancelled: &'a mut F,
    cached_key: Option<(hex_engine::StreamSourceKey, u64)>,
    page_buf: Vec<[f32; 2]>,
    error: Option<SessionError>,
}

impl<'a, F: FnMut() -> bool> VerifiedScanPages<'a, F> {
    fn new(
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

    fn is_cancelled(&mut self) -> bool {
        (self.cancelled)()
    }

    fn take_error(&mut self) -> Option<SessionError> {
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
fn merge_preserved_outer_spans(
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

struct ReversedScanWindow {
    rev_offset: u64,
    rev_len: u64,
    local: std::ops::Range<u64>,
}

fn scan_plain_resident_clip(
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

fn scan_plain_verified_clip(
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

fn scan_plain_reversed_verified_clip(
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

fn isolated_single_clip_project(project: &Project, clip: &Clip) -> Result<Project, SessionError> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PreparedImport, Session};
    use hex_engine::Audio;
    use hex_media::DecodedAudio;
    use hex_project::{ClipCommand, Command, Created, Project};
    use std::path::PathBuf;

    fn sine_frames(count: usize, amp: f32) -> Vec<[f32; 2]> {
        (0..count)
            .map(|i| {
                // High enough frequency that peaks cross amp every few samples.
                let s = (i as f32 * 0.35).sin() * amp;
                [s, s]
            })
            .collect()
    }

    fn ms_frames(rate: u32, ms: u64) -> usize {
        ((u64::from(rate) * ms) / 1000) as usize
    }

    #[test]
    fn scanner_removes_wholly_silent_and_sub_threshold_noise_floor() {
        let rate = 48_000;
        let mut zero_scanner = SilenceScanner::new(rate, SilenceScanConfig::default()).unwrap();
        zero_scanner
            .observe(&vec![[0.0, 0.0]; ms_frames(rate, 500)])
            .unwrap();
        assert_eq!(
            zero_scanner.finish(10_000).unwrap(),
            Vec::<(u64, u64)>::new()
        );

        // -70 dBFS noise floor (~0.000316) is below the -60 dBFS (0.001) audible silence threshold.
        let floor_amp = 10.0_f32.powf(-70.0 / 20.0);
        let mut floor_scanner = SilenceScanner::new(rate, SilenceScanConfig::default()).unwrap();
        floor_scanner
            .observe(&sine_frames(ms_frames(rate, 600), floor_amp))
            .unwrap();
        assert_eq!(floor_scanner.finish(0).unwrap(), Vec::<(u64, u64)>::new());
    }

    #[test]
    fn scanner_splits_audible_segments_with_padding_and_bridges_short_gaps() {
        let rate = 48_000;
        let mut pcm = Vec::new();
        // 300ms leading silence
        pcm.extend(vec![[0.0; 2]; ms_frames(rate, 300)]);
        // 200ms audible (-20 dBFS)
        pcm.extend(sine_frames(ms_frames(rate, 200), 0.1));
        // 80ms brief pause (< 150ms min_silence) -> MUST be bridged
        pcm.extend(vec![[0.0; 2]; ms_frames(rate, 80)]);
        // 200ms audible
        pcm.extend(sine_frames(ms_frames(rate, 200), 0.1));
        // 400ms genuine silence (>= 150ms) -> MUST be split and removed
        pcm.extend(vec![[0.0; 2]; ms_frames(rate, 400)]);
        // 250ms audible
        pcm.extend(sine_frames(ms_frames(rate, 250), 0.1));
        // 350ms trailing silence
        pcm.extend(vec![[0.0; 2]; ms_frames(rate, 350)]);

        let mut scanner = SilenceScanner::new(rate, SilenceScanConfig::default()).unwrap();
        for chunk in pcm.chunks(1024) {
            scanner.observe(chunk).unwrap();
        }
        let clip_start = 10_000u64;
        let keep = scanner.finish(clip_start).unwrap();
        assert_eq!(keep.len(), 2, "expected 2 audible clips, got {keep:?}");

        // First segment starts ~290ms (300ms - 10ms lead pad), ends ~820ms (780ms + 40ms trail pad).
        assert!((keep[0].0 as i64 - (clip_start + ms_frames(rate, 290) as u64) as i64).abs() <= 16);
        assert!((keep[0].1 as i64 - (clip_start + ms_frames(rate, 820) as u64) as i64).abs() <= 16);
        // Second segment starts ~1170ms (1180ms - 10ms lead pad), ends ~1470ms (1430ms + 40ms trail pad).
        assert!(
            (keep[1].0 as i64 - (clip_start + ms_frames(rate, 1170) as u64) as i64).abs() <= 16
        );
        assert!(
            (keep[1].1 as i64 - (clip_start + ms_frames(rate, 1470) as u64) as i64).abs() <= 16
        );
    }

    #[test]
    fn scanner_keeps_clip_untouched_when_leading_and_trailing_silence_below_minimum() {
        let rate = 48_000;
        let mut pcm = Vec::new();
        pcm.extend(vec![[0.0; 2]; ms_frames(rate, 50)]);
        pcm.extend(sine_frames(ms_frames(rate, 400), 0.2));
        pcm.extend(vec![[0.0; 2]; ms_frames(rate, 60)]);
        let total = pcm.len() as u64;

        let mut scanner = SilenceScanner::new(rate, SilenceScanConfig::default()).unwrap();
        scanner.observe(&pcm).unwrap();
        assert_eq!(scanner.finish(500).unwrap(), vec![(500, 500 + total)]);
    }

    fn prepared_import(path: &str, rate: u32, frames: Vec<[f32; 2]>) -> PreparedImport {
        let len = frames.len();
        let audio = Audio::new(rate, frames).unwrap();
        PreparedImport::new(DecodedAudio::from_parts(
            PathBuf::from(path),
            audio,
            rate,
            len,
            None,
        ))
        .unwrap()
    }

    fn imported_clip_id(created: Created) -> ClipId {
        match created {
            Created::Imported { clip, .. } => clip,
            other => panic!("expected Created::Imported, got {other:?}"),
        }
    }

    #[test]
    fn session_plans_and_executes_remove_silence_across_multiple_clips_and_reversed_edit() {
        let rate = 48_000;
        let mut session = Session::new(rate, 16, 1_000_000).unwrap();

        // Asset 1: wholly silent (500ms)
        let silent_import = prepared_import(
            "/tmp/silent.wav",
            rate,
            vec![[0.0; 2]; ms_frames(rate, 500)],
        );
        let (created, _) = session
            .import_prepared_revision(silent_import, None)
            .unwrap();
        let silent_clip = imported_clip_id(created);

        // Asset 2: 200ms audio + 300ms silence + 200ms audio
        let mut gapped = Vec::new();
        gapped.extend(sine_frames(ms_frames(rate, 200), 0.25));
        gapped.extend(vec![[0.0; 2]; ms_frames(rate, 300)]);
        gapped.extend(sine_frames(ms_frames(rate, 200), 0.25));
        let gapped_import = prepared_import("/tmp/gapped.wav", rate, gapped);
        let (created, _) = session
            .import_prepared_revision(gapped_import, None)
            .unwrap();
        let gapped_clip = imported_clip_id(created);

        // Asset 3: 500ms silence followed by 300ms audio, then reversed so audio is at start and silence at end!
        let mut tail_audio_vec = Vec::new();
        tail_audio_vec.extend(vec![[0.0; 2]; ms_frames(rate, 500)]);
        tail_audio_vec.extend(sine_frames(ms_frames(rate, 300), 0.3));
        let rev_import = prepared_import("/tmp/rev.wav", rate, tail_audio_vec);
        let (created, _) = session.import_prepared_revision(rev_import, None).unwrap();
        let rev_clip = imported_clip_id(created);
        session
            .command(Command::from(ClipCommand::ReverseClips(vec![rev_clip])))
            .unwrap();

        let plans = session
            .plan_remove_clip_silence(
                &[silent_clip, gapped_clip, rev_clip],
                None,
                SilenceScanConfig::default(),
                || false,
            )
            .unwrap();
        assert_eq!(plans.len(), 3);
        let outcome = summarize_plans(session.project(), &plans);
        assert_eq!(outcome.removed_clips, 1);
        assert_eq!(outcome.split_clips, 1);
        assert_eq!(outcome.trimmed_clips, 1);

        session
            .command(Command::from(ClipCommand::RemoveClipSilence {
                clips: plans,
            }))
            .unwrap();

        // Silent track now has 0 clips.
        assert!(session.project().tracks()[0].clips().is_empty());
        // Gapped track now has 2 clips.
        assert_eq!(session.project().tracks()[1].clips().len(), 2);
        // Reversed track now has 1 clip starting at 0 (audio reversed to start, trailing silence trimmed).
        let rev_clips = session.project().tracks()[2].clips();
        assert_eq!(rev_clips.len(), 1);
        assert_eq!(rev_clips[0].start(), 0);
        assert!(rev_clips[0].duration() < ms_frames(rate, 400) as u64);

        // Single undo restores all three original clips.
        assert!(session.undo());
        assert_eq!(session.project().tracks()[0].clips().len(), 1);
        assert_eq!(session.project().tracks()[1].clips().len(), 1);
        assert_eq!(session.project().tracks()[2].clips().len(), 1);
    }

    #[test]
    fn refuses_offline_asset_instead_of_treating_as_silence() {
        let mut editor = hex_project::Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(hex_project::TrackCommand::AddTrack {
                name: "offline".into(),
            }))
            .unwrap()
        else {
            panic!("track")
        };
        let Created::Asset(asset) = editor
            .execute(Command::from(ClipCommand::AddAsset {
                path: PathBuf::from("/tmp/missing.wav"),
                sample_rate: 48_000,
                frames: 48_000,
            }))
            .unwrap()
        else {
            panic!("asset")
        };
        let Created::Clip(clip) = editor
            .execute(Command::from(ClipCommand::PlaceClip {
                track,
                asset,
                start: 0,
                duration: 48_000,
                source_offset: 0,
                source_length: 48_000,
                looping: false,
            }))
            .unwrap()
        else {
            panic!("clip")
        };
        let project = editor
            .project()
            .clone()
            .with_offline_assets([asset])
            .unwrap();
        let session = Session::from_loaded(project, 8, 1_000_000, Vec::new()).unwrap();
        let err = session
            .plan_remove_clip_silence(&[clip], None, SilenceScanConfig::default(), || false)
            .unwrap_err();
        assert!(
            err.to_string().contains("offline"),
            "unexpected error: {err}"
        );
    }

    fn write_mono_wav(path: &std::path::Path, rate: u32, samples: &[i16]) {
        let data_bytes = (samples.len() * 2) as u32;
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&rate.to_le_bytes());
        wav.extend_from_slice(&(rate * 2).to_le_bytes());
        wav.extend_from_slice(&2_u16.to_le_bytes());
        wav.extend_from_slice(&16_u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        for &sample in samples {
            wav.extend_from_slice(&sample.to_le_bytes());
        }
        std::fs::write(path, wav).unwrap();
    }

    #[test]
    fn service_request_removes_silence_handles_noop_stale_revision_and_undo() {
        use crate::service::{Event, Request, Service};
        use std::time::Duration;

        let dir = crate::test_temp::TempDir::new("remove-silence-service");
        let rate = 48_000_u32;
        let silent_wav = dir.path().join("silent.wav");
        write_mono_wav(&silent_wav, rate, &vec![0_i16; ms_frames(rate, 500)]);

        let mut gapped = Vec::new();
        gapped.extend(vec![12_000_i16; ms_frames(rate, 200)]);
        gapped.extend(vec![0_i16; ms_frames(rate, 300)]);
        gapped.extend(vec![12_000_i16; ms_frames(rate, 200)]);
        let gapped_wav = dir.path().join("gapped.wav");
        write_mono_wav(&gapped_wav, rate, &gapped);

        let loud_wav = dir.path().join("loud.wav");
        write_mono_wav(&loud_wav, rate, &vec![10_000_i16; ms_frames(rate, 400)]);

        let service = Service::new(rate, 16, 4_000_000).unwrap();
        let next = |svc: &Service| -> Event {
            let deadline = std::time::Instant::now() + crate::test_wait::HANG_BOUND;
            loop {
                if let Ok(ev) = svc.try_event() {
                    return ev;
                }
                assert!(std::time::Instant::now() < deadline, "service timed out");
                std::thread::sleep(Duration::from_millis(2));
            }
        };

        let init = next(&service);
        assert!(init.error.is_none());

        service.submit(Request::Import(silent_wav)).unwrap();
        let ev1 = next(&service);
        assert!(ev1.error.is_none(), "{:?}", ev1.error);
        let silent_clip = ev1.state.project.tracks()[0].clips()[0].id();

        service.submit(Request::Import(gapped_wav)).unwrap();
        let ev2 = next(&service);
        assert!(ev2.error.is_none(), "{:?}", ev2.error);
        let gapped_clip = ev2.state.project.tracks()[1].clips()[0].id();

        service.submit(Request::Import(loud_wav)).unwrap();
        let ev3 = next(&service);
        assert!(ev3.error.is_none(), "{:?}", ev3.error);
        let loud_clip = ev3.state.project.tracks()[2].clips()[0].id();
        let generation = 0_u64;
        let revision = ev3.state.revision;

        // 1. Stale revision refuses cleanly without mutating state.
        service
            .submit(Request::RemoveClipSilence {
                project_generation: generation,
                revision: revision.saturating_sub(1),
                clips: vec![silent_clip],
                time_range: None,
                config: SilenceScanConfig::default(),
            })
            .unwrap();
        let stale = next(&service);
        assert!(
            stale
                .error
                .as_deref()
                .is_some_and(|e| e.contains("project changed")),
            "expected stale refusal, got {:?}",
            stale.error
        );

        // 2. Running on an all-audible clip is a clean no-op with informative status.
        service
            .submit(Request::RemoveClipSilence {
                project_generation: generation,
                revision,
                clips: vec![loud_clip],
                time_range: None,
                config: SilenceScanConfig::default(),
            })
            .unwrap();
        let noop = next(&service);
        assert!(noop.error.is_none(), "{:?}", noop.error);
        assert_eq!(noop.state.revision, revision);
        assert_eq!(
            noop.status.as_deref(),
            Some("no silence found in selected audio clips")
        );

        // 3. Multi-clip remove silence deletes silent clip, splits gapped clip, leaves loud clip untouched.
        service
            .submit(Request::RemoveClipSilence {
                project_generation: generation,
                revision,
                clips: vec![silent_clip, gapped_clip],
                time_range: None,
                config: SilenceScanConfig::default(),
            })
            .unwrap();
        let done = next(&service);
        assert!(done.error.is_none(), "{:?}", done.error);
        assert!(
            done.status
                .as_deref()
                .is_some_and(|s| s.contains("removed silence")),
            "unexpected status: {:?}",
            done.status
        );
        assert!(done.state.project.tracks()[0].clips().is_empty());
        assert_eq!(done.state.project.tracks()[1].clips().len(), 2);
        assert_eq!(done.state.project.tracks()[2].clips().len(), 1);

        // 4. Single undo restores all original clips.
        service.submit(Request::Undo).unwrap();
        let undone = next(&service);
        assert!(undone.error.is_none(), "{:?}", undone.error);
        assert_eq!(undone.state.project.tracks()[0].clips().len(), 1);
        assert_eq!(undone.state.project.tracks()[1].clips().len(), 1);
        assert_eq!(undone.state.project.tracks()[2].clips().len(), 1);
    }

    #[test]
    fn scans_verified_streaming_file_backed_wav_without_whole_file_pcm() {
        let dir = crate::test_temp::TempDir::new("remove-silence-verified");
        let rate = 48_000_u32;
        let mut samples = Vec::new();
        samples.extend(vec![0_i16; ms_frames(rate, 300)]);
        samples.extend(vec![10_000_i16; ms_frames(rate, 250)]);
        samples.extend(vec![0_i16; ms_frames(rate, 350)]);
        let wav_path = dir.path().join("streamed.wav");
        write_mono_wav(&wav_path, rate, &samples);

        let limits = hex_media::VerifiedWavReaderLimits {
            reader: hex_media::WavReaderLimits {
                max_file_bytes: 16 * 1024 * 1024,
                max_source_frames: 4_000_000,
                max_header_count: 64,
                max_window_frames: 4096,
            },
            max_manifest_bytes: 1024 * 1024,
        };
        let verified = VerifiedAudioFile::inspect(wav_path, rate, limits, || false).unwrap();
        let mut scanner = SilenceScanner::new(rate, SilenceScanConfig::default()).unwrap();
        verified
            .for_each_playback_chunk(0, verified.playback_frames(), &mut || false, &mut |chunk| {
                scanner.observe(chunk)
            })
            .unwrap();
        let keep = scanner.finish(0).unwrap();
        assert_eq!(keep.len(), 1);
        // Starts around 290ms (300ms - 10ms lead pad) and ends around 590ms (550ms + 40ms trail pad).
        assert!((keep[0].0 as i64 - ms_frames(rate, 290) as i64).abs() <= 16);
        assert!((keep[0].1 as i64 - ms_frames(rate, 590) as i64).abs() <= 16);
    }

    #[test]
    fn time_range_silence_removal_only_cuts_inside_range_and_preserves_outer_audio_and_silence() {
        let rate = 48_000;
        let mut session = Session::new(rate, 16, 4_000_000).unwrap();

        // Track 0 clip [0, 1200ms):
        //   0..300ms   silent (OUTSIDE range -> must stay intact!)
        //   300..500ms audible
        //   500..800ms silent (INSIDE range -> must be cut!)
        //   800..1000ms audible
        //   1000..1200ms silent (OUTSIDE range -> must stay intact!)
        let mut pcm = Vec::new();
        pcm.extend(vec![[0.0; 2]; ms_frames(rate, 300)]);
        pcm.extend(sine_frames(ms_frames(rate, 200), 0.3));
        pcm.extend(vec![[0.0; 2]; ms_frames(rate, 300)]);
        pcm.extend(sine_frames(ms_frames(rate, 200), 0.3));
        pcm.extend(vec![[0.0; 2]; ms_frames(rate, 200)]);
        let (created, _) = session
            .import_prepared_revision(prepared_import("/tmp/partial.wav", rate, pcm), None)
            .unwrap();
        let partial_clip = imported_clip_id(created);

        // Track 1 clip: wholly silent [0, 1000ms). With time range [400ms, 900ms),
        // the middle [400ms, 900ms) is removed and [0, 400ms) + [900ms, 1000ms) stay!
        let (created2, _) = session
            .import_prepared_revision(
                prepared_import(
                    "/tmp/silent-outer.wav",
                    rate,
                    vec![[0.0; 2]; ms_frames(rate, 1000)],
                ),
                None,
            )
            .unwrap();
        let silent_clip = imported_clip_id(created2);

        let range_start = ms_frames(rate, 400) as u64;
        let range_end = ms_frames(rate, 900) as u64;

        // Invalid empty/reversed time range refuses cleanly.
        assert!(
            session
                .plan_remove_clip_silence(
                    &[partial_clip],
                    Some((range_end, range_start)),
                    SilenceScanConfig::default(),
                    || false
                )
                .is_err()
        );
        assert!(
            session
                .plan_remove_clip_silence(
                    &[partial_clip],
                    Some((range_start, range_start)),
                    SilenceScanConfig::default(),
                    || false
                )
                .is_err()
        );

        let plans = session
            .plan_remove_clip_silence(
                &[partial_clip, silent_clip],
                Some((range_start, range_end)),
                SilenceScanConfig::default(),
                || false,
            )
            .unwrap();
        assert_eq!(plans.len(), 2);

        // Partial clip: outer prefix [0, 400ms) merges seamlessly with audible [400ms, 540ms),
        // and audible [790ms, 900ms) merges seamlessly with outer suffix [900ms, 1200ms).
        let keep_partial = &plans[0].keep;
        assert_eq!(keep_partial.len(), 2, "keep: {keep_partial:?}");
        assert_eq!(keep_partial[0].0, 0);
        assert!((keep_partial[0].1 as i64 - ms_frames(rate, 540) as i64).abs() <= 16);
        assert!((keep_partial[1].0 as i64 - ms_frames(rate, 790) as i64).abs() <= 16);
        assert_eq!(keep_partial[1].1, ms_frames(rate, 1200) as u64);

        // Silent clip: middle [400ms, 900ms) removed, leaving [0, 400ms) and [900ms, 1000ms).
        let keep_silent = &plans[1].keep;
        assert_eq!(
            keep_silent,
            &vec![(0, range_start), (range_end, ms_frames(rate, 1000) as u64)]
        );

        session
            .command(Command::from(ClipCommand::RemoveClipSilence {
                clips: plans,
            }))
            .unwrap();
        assert_eq!(session.project().tracks()[0].clips().len(), 2);
        assert_eq!(session.project().tracks()[1].clips().len(), 2);
        assert!(session.undo());
        assert_eq!(session.project().tracks()[0].clips().len(), 1);
        assert_eq!(session.project().tracks()[1].clips().len(), 1);
    }

    #[test]
    fn custom_scan_config_controls_threshold_min_silence_and_padding() {
        let rate = 48_000;
        let mut session = Session::new(rate, 16, 4_000_000).unwrap();

        // Clip with -30 dBFS room tone in a 200ms gap between two -6 dBFS tones.
        let loud = 10.0_f32.powf(-6.0 / 20.0);
        let noise_floor = 10.0_f32.powf(-30.0 / 20.0);
        let mut pcm = Vec::new();
        pcm.extend(sine_frames(ms_frames(rate, 200), loud));
        pcm.extend(sine_frames(ms_frames(rate, 200), noise_floor));
        pcm.extend(sine_frames(ms_frames(rate, 200), loud));
        let (created, _) = session
            .import_prepared_revision(prepared_import("/tmp/noisy-gap.wav", rate, pcm), None)
            .unwrap();
        let clip = imported_clip_id(created);

        // 1. Default -60 dBFS threshold keeps the -30 dBFS gap intact (unchanged).
        let default_plans = session
            .plan_remove_clip_silence(&[clip], None, SilenceScanConfig::default(), || false)
            .unwrap();
        assert!(!summarize_plans(session.project(), &default_plans).changed());

        // 2. Raising threshold to -20 dBFS cuts the -30 dBFS gap with custom 5ms lead / 15ms trail.
        let aggressive = SilenceScanConfig {
            threshold_dbfs: -20.0,
            min_silence_ms: 150,
            lead_pad_ms: 5,
            trail_pad_ms: 15,
        };
        let cut_plans = session
            .plan_remove_clip_silence(&[clip], None, aggressive, || false)
            .unwrap();
        assert_eq!(cut_plans[0].keep.len(), 2);
        assert!((cut_plans[0].keep[0].1 as i64 - ms_frames(rate, 215) as i64).abs() <= 16);
        assert!((cut_plans[0].keep[1].0 as i64 - ms_frames(rate, 395) as i64).abs() <= 16);

        // 3. Raising min_silence_ms above the 200ms gap bridges it so the clip stays intact.
        let bridged = SilenceScanConfig {
            threshold_dbfs: -20.0,
            min_silence_ms: 300,
            lead_pad_ms: 5,
            trail_pad_ms: 15,
        };
        let bridged_plans = session
            .plan_remove_clip_silence(&[clip], None, bridged, || false)
            .unwrap();
        assert!(!summarize_plans(session.project(), &bridged_plans).changed());
    }

    #[test]
    fn edited_clip_silence_scan_succeeds_in_multitrack_project_with_inventories() {
        let rate = 48_000;
        let mut session = Session::new(rate, 16, 4_000_000).unwrap();

        let mut pcm = Vec::new();
        pcm.extend(sine_frames(ms_frames(rate, 200), 0.5));
        pcm.extend(vec![[0.0; 2]; ms_frames(rate, 300)]);
        pcm.extend(sine_frames(ms_frames(rate, 200), 0.5));
        let (created, _) = session
            .import_prepared_revision(prepared_import("/tmp/edited-multi.wav", rate, pcm), None)
            .unwrap();
        let clip = imported_clip_id(created);

        // Apply a clip fade envelope so scanning takes `scan_edited_clip_via_engine` ->
        // `isolated_single_clip_project`.
        let duration = session.project().clip(clip).unwrap().duration();
        let envelope = hex_project::ClipFade::new(duration, 0, 480, 480)
            .unwrap()
            .with_shape(50, 100, 300, -250)
            .unwrap();
        session
            .command(Command::from(ClipCommand::SetClipFadeEnvelope {
                clip,
                fade: envelope,
            }))
            .unwrap();

        // Populate multi-track inventories that Project::from_snapshot strictly validates:
        // automatic track names, native instrument source, linked MIDI clip aliases, focal ranges,
        // and a loop region.
        let op_state = hex_engine::default_native_device_state_for_class(
            hex_engine::NativeDeviceClass::Instrument,
            hex_lattice_contract::DeviceTypeId::from_static("hex.instrument.operator"),
        )
        .unwrap();
        let Created::Track(other_track) = session
            .command(Command::from(
                hex_project::TrackCommand::InsertDefaultTrackWithDevice {
                    before_track: None,
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    device_name: "operator".into(),
                    state: op_state,
                },
            ))
            .unwrap()
        else {
            panic!("default instrument track")
        };
        let Created::Clip(midi_clip) = session
            .command(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track: other_track,
                start: hex_project::BeatTime::ZERO,
                length: hex_project::BeatTime::from_quarters(4).unwrap(),
            }))
            .unwrap()
        else {
            panic!("midi clip")
        };
        session
            .command(Command::from(
                hex_project::ClipCommand::DuplicateAliasClips(vec![midi_clip]),
            ))
            .unwrap();
        session
            .command(Command::from(
                hex_project::TrackCommand::SeedDefaultMarkTypes,
            ))
            .unwrap();
        let mark_type = session.project().mark_types()[0].id();
        session
            .command(Command::from(
                hex_project::TrackCommand::ToggleTrackFocalRange {
                    tracks: vec![other_track],
                    start: hex_project::BeatTime::ZERO,
                    end: hex_project::BeatTime::from_quarters(2).unwrap(),
                    mark_type: hex_project::FocalMarkTarget::Existing(mark_type),
                },
            ))
            .unwrap();
        session
            .command(Command::from(hex_project::TrackCommand::SetLoopRegion {
                start: 0,
                end: 48_000,
                enabled: true,
            }))
            .unwrap();

        let plans = session
            .plan_remove_clip_silence(&[clip], None, SilenceScanConfig::default(), || false)
            .expect("multi-track project inventories must not fail isolated silence scan");
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].keep.len(), 2);
    }

    #[test]
    fn edited_verified_streaming_clip_scans_via_engine_with_media_pages() {
        let dir = crate::test_temp::TempDir::new("remove-silence-streamed-edit");
        let rate = 48_000_u32;
        let mut samples = Vec::new();
        samples.extend(vec![10_000_i16; ms_frames(rate, 200)]);
        samples.extend(vec![0_i16; ms_frames(rate, 300)]);
        samples.extend(vec![10_000_i16; ms_frames(rate, 200)]);
        let wav_path = dir.path().join("streamed-edited.wav");
        write_mono_wav(&wav_path, rate, &samples);

        let reservation = crate::SourcePlanReservation {
            reader: hex_media::VerifiedWavReaderLimits {
                reader: hex_media::WavReaderLimits {
                    max_file_bytes: 16 * 1024 * 1024,
                    max_source_frames: 4_000_000,
                    max_header_count: 64,
                    max_window_frames: 4096,
                },
                max_manifest_bytes: 1024 * 1024,
            },
            max_retained_sources: 16,
            max_path_bytes: 64 * 1024,
            max_manifest_bytes: 4 * 1024 * 1024,
        };
        let mut session = Session::new_with_audio_mode(
            rate,
            16,
            4_000_000,
            crate::DocumentAudioMode::VerifiedStreaming,
            Some(reservation),
        )
        .unwrap();
        let verified = session.verify_import(wav_path).unwrap();
        let (created, _) = session
            .import_verified_revision(
                verified,
                crate::verified_import::VerifiedImportDestination::NewTrack {
                    before: None,
                    start: 0,
                },
                None,
            )
            .unwrap();
        let clip = imported_clip_id(created);

        // Frame-clock outer fade envelope is a non-resident AudioClipEdit, so playback stays
        // streamed while Remove Silence routes through scan_edited_clip_via_engine.
        let duration = session.project().clip(clip).unwrap().duration();
        let envelope = hex_project::ClipFade::new(duration, 0, 480, 480)
            .unwrap()
            .with_shape(50, 100, 300, -250)
            .unwrap();
        session
            .command(Command::from(ClipCommand::SetClipFadeEnvelope {
                clip,
                fade: envelope,
            }))
            .unwrap();

        let plans = session
            .plan_remove_clip_silence(&[clip], None, SilenceScanConfig::default(), || false)
            .expect("verified streaming clip with non-resident edit must scan via MediaPages");
        assert_eq!(plans.len(), 1);
        assert_eq!(plans[0].keep.len(), 2);
        assert!((plans[0].keep[0].1 as i64 - ms_frames(rate, 240) as i64).abs() <= 16);
        assert!((plans[0].keep[1].0 as i64 - ms_frames(rate, 490) as i64).abs() <= 16);
    }
}
