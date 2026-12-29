//! Bounded on-demand PCM detail window cache for zoomed file-backed clips.
//!
//! File-backed WAV/RF64 sources retain a 65,536-bin peak+RMS overview without
//! holding whole-file PCM in memory. When the user zooms into a clip past the
//! overview's bin resolution (or into individual-sample trace mode), this cache
//! schedules bounded (`<= MAX_WAVEFORM_DETAIL_WINDOW_FRAMES`), cancellable
//! background reads on GPUI's background executor and triggers a repaint once
//! exact PCM arrives. While loading, painting immediately uses the overview.
use super::{EditorMode, EditorView, waveform_source};
use gpui::Context;
use hex_session::{
    AudioSourceBinding, CachedWaveform, MAX_WAVEFORM_DETAIL_WINDOW_FRAMES, VerifiedAudioFile,
    WaveformDetailBinding, WaveformDetailIdentity,
};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const MAX_CACHED_DETAIL_WINDOWS: usize = 64;
const MAX_CACHED_DETAIL_FRAMES: usize = 8_388_608;
const MAX_IN_FLIGHT_DETAIL_REQUESTS: usize = 4;
const MAX_FAILED_KEYS: usize = 32;
const MIN_DETAIL_WINDOW_FRAMES: u64 = 16_384;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(in crate::editor) struct DetailWindowKey {
    pub(in crate::editor) identity: WaveformDetailIdentity,
    pub(in crate::editor) start: u64,
    pub(in crate::editor) end: u64,
}

impl DetailWindowKey {
    fn covers(self, identity: WaveformDetailIdentity, start: u64, end: u64) -> bool {
        self.identity == identity && self.start <= start && end <= self.end
    }

    fn read(
        self,
        file: &VerifiedAudioFile,
        cancelled: &AtomicBool,
    ) -> Result<Arc<CachedWaveform>, WaveformDetailBinding> {
        file.read_waveform_detail_window(self.start, self.end, || cancelled.load(Ordering::Acquire))
            .map_err(|_| file.waveform_detail_binding())
    }
}

struct CachedDetailEntry {
    key: DetailWindowKey,
    waveform: Arc<CachedWaveform>,
    frames: usize,
}

struct FailedRead {
    key: DetailWindowKey,
    binding: WaveformDetailBinding,
    visible: bool,
}

struct InFlightDetailRequest {
    generation: u64,
    key: DetailWindowKey,
    cancelled: Arc<AtomicBool>,
}

impl InFlightDetailRequest {
    fn active_key(&self) -> Option<DetailWindowKey> {
        (!self.cancelled.load(Ordering::Acquire)).then_some(self.key)
    }
}

/// Bounded LRU and in-flight coordinator for file-backed waveform detail windows.
#[derive(Default)]
pub(in crate::editor) struct WaveformDetailCache {
    generation: u64,
    entries: VecDeque<CachedDetailEntry>,
    cached_frames: usize,
    in_flight: Vec<InFlightDetailRequest>,
    waiting_for_slot: bool,
    // PCM is shared by content, but a failed read belongs to the exact verified binding.
    failed: VecDeque<FailedRead>,
}

impl Drop for WaveformDetailCache {
    fn drop(&mut self) {
        self.cancel_all_in_flight();
    }
}

impl WaveformDetailCache {
    fn cancel_all_in_flight(&mut self) {
        for req in &self.in_flight {
            req.cancelled.store(true, Ordering::Release);
        }
    }

    pub(in crate::editor) fn reconcile_generation(&mut self, generation: u64) {
        if self.generation != generation {
            self.cancel_all_in_flight();
            self.waiting_for_slot = false;
            self.entries.clear();
            self.cached_frames = 0;
            self.failed.clear();
            self.generation = generation;
        }
    }

    /// Look up any cached detail window covering `[src_start..src_end)` for `identity`.
    pub(in crate::editor) fn lookup_covering(
        &self,
        identity: WaveformDetailIdentity,
        src_start: u64,
        src_end: u64,
    ) -> Option<(u64, Arc<CachedWaveform>)> {
        if src_start >= src_end {
            return None;
        }
        self.entries.iter().rev().find_map(|entry| {
            entry
                .key
                .covers(identity, src_start, src_end)
                .then(|| (entry.key.start, Arc::clone(&entry.waveform)))
        })
    }

    fn touch_cached(&mut self, key: DetailWindowKey) -> bool {
        let Some(index) = self.entries.iter().rposition(|entry| entry.key == key) else {
            return false;
        };
        if index + 1 < self.entries.len()
            && let Some(entry) = self.entries.remove(index)
        {
            self.entries.push_back(entry);
        }
        true
    }

    fn mark_visible_failure(&mut self, key: DetailWindowKey, file: &VerifiedAudioFile) -> bool {
        if let Some(failed) = self
            .failed
            .iter_mut()
            .find(|f| f.key == key && f.binding.matches(file))
        {
            failed.visible = true;
            return true;
        }
        false
    }

    fn plan_requests<'a>(
        &mut self,
        desired: impl IntoIterator<Item = (u64, u64, &'a VerifiedAudioFile)>,
    ) -> Vec<(u64, DetailWindowKey, VerifiedAudioFile, Arc<AtomicBool>)> {
        // Admit a set that can coexist in the cache. Reading another visible
        // window beyond either limit would evict one the next repaint needs.
        let mut visible: Vec<(DetailWindowKey, &VerifiedAudioFile, bool)> = Vec::new();
        let mut frames = 0;
        let mut probes = 0;
        // Fill remaining failure slots before a later batch displaces visible
        // failures. Otherwise one completion can wake another full retry batch.
        let probe_limit = match MAX_FAILED_KEYS - self.failed.len() {
            0 => MAX_IN_FLIGHT_DETAIL_REQUESTS,
            free => free.min(MAX_IN_FLIGHT_DETAIL_REQUESTS),
        };
        for failed in &mut self.failed {
            failed.visible = false;
        }
        for (start, end, file) in desired {
            let identity = file.waveform_detail_identity();
            if let Some((key, _, _)) = visible
                .iter()
                .find(|(key, _, _)| key.covers(identity, start, end))
            {
                // Both paths remain wanted when their shared PCM window is deduplicated.
                self.mark_visible_failure(*key, file);
                continue;
            }
            let covering = self
                .entries
                .iter()
                .rev()
                .map(|entry| entry.key)
                .chain(
                    self.in_flight
                        .iter()
                        .filter_map(InFlightDetailRequest::active_key),
                )
                .find(|key| key.covers(identity, start, end));
            let key = if let Some(key) = covering {
                key
            } else {
                let Some((start, end)) =
                    quantize_detail_window(start, end, identity.playback_frames)
                else {
                    continue;
                };
                DetailWindowKey {
                    identity,
                    start,
                    end,
                }
            };
            let count = (key.end - key.start) as usize;
            if count > MAX_CACHED_DETAIL_FRAMES - frames {
                continue;
            }
            if self.mark_visible_failure(key, file) && covering.is_none() {
                continue;
            }
            // One bad window does not invalidate the entire recording. Keep
            // trying its other windows while leaving room for another reader.
            let probe = covering.is_none()
                && self
                    .failed
                    .iter()
                    .any(|failed| failed.binding.matches(file));
            if probe {
                if probes == probe_limit {
                    continue;
                }
                probes += 1;
            }
            visible.push((key, file, probe));
            frames += count;
            if visible.len() == MAX_CACHED_DETAIL_WINDOWS || frames == MAX_CACHED_DETAIL_FRAMES {
                break;
            }
        }
        // A cancelled read can still own a worker, descriptor and decode scratch.
        // Its exact terminal returns the slot, even across a document change.
        for req in &self.in_flight {
            if req.active_key().is_some() && !visible.iter().any(|(key, _, _)| *key == req.key) {
                req.cancelled.store(true, Ordering::Release);
            }
        }
        let mut to_spawn = Vec::new();
        self.waiting_for_slot = false;
        if probes > 0 {
            // A returned worker slot goes to an untried reader before another
            // window of a reader that has already failed.
            visible.sort_by_key(|(_, _, probe)| *probe);
        }
        for (key, file, _) in visible {
            if self.touch_cached(key)
                || self
                    .in_flight
                    .iter()
                    .any(|req| req.active_key() == Some(key))
            {
                continue;
            }
            if self.in_flight.len() >= MAX_IN_FLIGHT_DETAIL_REQUESTS {
                self.waiting_for_slot = true;
                continue;
            }
            let cancelled = Arc::new(AtomicBool::new(false));
            self.in_flight.push(InFlightDetailRequest {
                generation: self.generation,
                key,
                cancelled: Arc::clone(&cancelled),
            });
            to_spawn.push((self.generation, key, file.clone(), cancelled));
        }
        to_spawn
    }

    /// Repaint for new detail, returned capacity or another eligible path after a refusal.
    pub(in crate::editor) fn complete(
        &mut self,
        generation: u64,
        key: DetailWindowKey,
        cancelled: &Arc<AtomicBool>,
        result: Result<Arc<CachedWaveform>, WaveformDetailBinding>,
    ) -> bool {
        let Some(pos) = self.in_flight.iter().position(|req| {
            req.generation == generation && req.key == key && Arc::ptr_eq(&req.cancelled, cancelled)
        }) else {
            return false;
        };
        self.in_flight.swap_remove(pos);
        if generation != self.generation || cancelled.load(Ordering::Acquire) {
            return std::mem::take(&mut self.waiting_for_slot);
        }
        match result {
            Ok(waveform) => {
                self.insert(key, waveform);
                true
            }
            Err(binding) => {
                let mut replan = true;
                if self.failed.len() == MAX_FAILED_KEYS {
                    if let Some(index) = self.failed.iter().position(|failed| !failed.visible) {
                        self.failed.remove(index);
                    } else {
                        // Repainting would immediately retry the visible entry
                        // displaced by this failure.
                        self.failed.pop_front();
                        replan = false;
                    }
                }
                self.failed.push_back(FailedRead {
                    key,
                    binding,
                    visible: true,
                });
                replan
            }
        }
    }

    pub(in crate::editor) fn insert(
        &mut self,
        key: DetailWindowKey,
        waveform: Arc<CachedWaveform>,
    ) {
        if let Some(pos) = self.entries.iter().position(|entry| entry.key == key)
            && let Some(old) = self.entries.remove(pos)
        {
            self.cached_frames = self.cached_frames.saturating_sub(old.frames);
        }
        let frames = waveform.source_frames();
        self.cached_frames = self.cached_frames.saturating_add(frames);
        self.entries.push_back(CachedDetailEntry {
            key,
            waveform,
            frames,
        });
        while self.entries.len() > MAX_CACHED_DETAIL_WINDOWS
            || (self.entries.len() > 1 && self.cached_frames > MAX_CACHED_DETAIL_FRAMES)
        {
            if let Some(evicted) = self.entries.pop_front() {
                self.cached_frames = self.cached_frames.saturating_sub(evicted.frames);
            } else {
                break;
            }
        }
    }
}

/// Quantize a visible source span into a power-of-two padded detail window
/// (`<= MAX_WAVEFORM_DETAIL_WINDOW_FRAMES`) aligned to quarter-window steps so
/// panning and zooming in stay within already-cached windows.
pub(in crate::editor) fn quantize_detail_window(
    src_start: u64,
    src_end: u64,
    total_frames: u64,
) -> Option<(u64, u64)> {
    let max_window = u64::try_from(MAX_WAVEFORM_DETAIL_WINDOW_FRAMES)
        .ok()?
        .min(total_frames);
    if src_start >= src_end || src_end > total_frames || max_window == 0 {
        return None;
    }
    let span = src_end - src_start;
    if span > max_window {
        return None;
    }
    let target = span
        .saturating_add(span / 2)
        .clamp(MIN_DETAIL_WINDOW_FRAMES.min(max_window), max_window);
    let window_len = target
        .checked_next_power_of_two()
        .unwrap_or(max_window)
        .min(max_window);
    let step = (window_len / 4).max(4_096);
    let center = src_start + span / 2;
    let raw_start = center.saturating_sub(window_len / 2);
    let mut start = (raw_start / step) * step;
    let mut end = start.saturating_add(window_len).min(total_frames);
    if end < src_end {
        end = src_end.min(total_frames);
        start = end.saturating_sub(window_len);
    }
    if start > src_start {
        start = src_start;
        end = start.saturating_add(window_len).min(total_frames);
    }
    (start <= src_start && end >= src_end && end - start <= max_window).then_some((start, end))
}

/// Ask for interpolation samples beyond the visible edges, so the next window
/// loads before a pan reaches the end of a cached one. The guard never turns a
/// readable span into one beyond the read limit.
fn guarded_detail_span(start: u64, end: u64, total_frames: u64) -> (u64, u64) {
    let span = end.saturating_sub(start);
    let spare = (MAX_WAVEFORM_DETAIL_WINDOW_FRAMES as u64).saturating_sub(span);
    let guard = (span / 8).min(spare / 2);
    (
        start.saturating_sub(guard),
        end.saturating_add(guard).min(total_frames),
    )
}

/// True when `waveform` has no retained PCM and the current zoom density
/// exceeds (or approaches) its summary bin resolution within the detail budget.
pub(in crate::editor) fn needs_detail_window(
    waveform: &CachedWaveform,
    src_start: u64,
    src_end: u64,
    viewport_frames: u64,
    lane_width_logical: f32,
    scale: f32,
) -> bool {
    if waveform.bounded_samples(0..1, 1).is_some() {
        return false;
    }
    if src_start >= src_end
        || src_end - src_start > MAX_WAVEFORM_DETAIL_WINDOW_FRAMES as u64
        || viewport_frames == 0
        || !(lane_width_logical.is_finite()
            && lane_width_logical > 0.0
            && scale.is_finite()
            && scale > 0.0)
    {
        return false;
    }
    let device_columns = (lane_width_logical * scale).max(1.0) as f64;
    let frames_per_device_col = viewport_frames as f64 / device_columns;
    let summary_frames_per_bin =
        waveform.source_frames() as f64 / waveform.bins().len().max(1) as f64;
    frames_per_device_col < summary_frames_per_bin * 1.5 || frames_per_device_col <= 1.0
}

/// Narrow storage without reordering clips. The read allowance is spent in the
/// track's canonical order, which can differ from the index's time order.
fn detail_track_clips<'a>(
    track: &'a hex_project::Track,
    index: Option<&super::arrangement_clip_index::TrackClipIndex>,
    viewport: &std::ops::Range<u64>,
) -> &'a [hex_project::Clip] {
    use super::arrangement_clip_index::IndexedClipKind;

    let clips = track.clips();
    let Some(index) = index else {
        return clips;
    };
    if let (Some(first), Some(last)) = (index.clips.first(), index.clips.last())
        && viewport.start <= first.start
        && viewport.end >= last.prefix_max_end
    {
        return clips;
    }
    let candidates = index.candidate_slice(viewport.start, viewport.end);
    if candidates.len() >= clips.len() / 2 {
        return clips;
    }

    let mut first = clips.len();
    let mut end = 0;
    for entry in candidates {
        if entry.end > viewport.start
            && let IndexedClipKind::Audio(i) = entry.kind
        {
            first = first.min(i);
            end = end.max(i + 1);
        }
    }
    clips.get(first..end).unwrap_or_default()
}

/// Keep reads and paint masks on the same clip-relative boundaries. A tile is
/// at most half a read, leaving room for neighboring columns on either side.
/// At overview scales avoid subdividing an arbitrarily large project.
pub(super) fn arrangement_tiles(
    state: &super::ViewState,
    clip: &hex_project::Clip,
    visible: std::ops::Range<u64>,
    viewport_frames: u64,
) -> impl Iterator<Item = std::ops::Range<u64>> {
    let max_tile = MAX_WAVEFORM_DETAIL_WINDOW_FRAMES as u64 / 2;
    let tiled = clip.audio_edit().is_none()
        && !clip.looping()
        && !state.audio_clip_waveforms.contains_key(&clip.id())
        && state
            .waveforms
            .get(&clip.asset())
            .is_some_and(|w| w.bounded_samples(0..1, 1).is_none());
    // Beyond eight tiles per viewport use one stable overview. A sliver
    // entering the viewport must not switch to a previously cached close-up.
    let step = if viewport_frames > max_tile * 8 {
        clip.duration().max(1)
    } else {
        viewport_frames
            .clamp(MIN_DETAIL_WINDOW_FRAMES / 2, max_tile)
            .next_power_of_two()
    };
    let mut start = if tiled {
        clip.start() + visible.start.saturating_sub(clip.start()) / step * step
    } else {
        visible.start
    };
    let end = if tiled {
        clip.start().saturating_add(clip.duration())
    } else {
        visible.end
    };
    std::iter::from_fn(move || {
        if start >= visible.end || start >= end {
            return None;
        }
        let next = if tiled {
            start.saturating_add(step).min(end)
        } else {
            end
        };
        let tile = start..next;
        start = next;
        Some(tile)
    })
}

impl EditorView {
    /// Detail starts at the same partially visible row as the Arrangement list.
    /// The full window height bounds lookahead even before the resized list is measured.
    pub(super) fn arrangement_detail_clip_spans<'a>(
        &'a self,
        state: &'a super::ViewState,
        viewport: std::ops::Range<u64>,
        window_height: f32,
    ) -> impl Iterator<Item = (&'a hex_project::Clip, std::ops::Range<u64>)> {
        // The gate and tile boundaries stay fixed during a slide. Only the
        // source reads move, including while the released edit awaits its receipt.
        let slide = self
            .displayed_loop_clip_id()
            .filter(|&id| self.displaying_audio_slide(id))
            .and_then(|id| self.pending_clip_loop_audio(id));
        let clip_index = self.timeline_caches.arrangement_clip_index.borrow();
        let current = clip_index.is_current(self.project_generation, state);
        let viewport_frames = viewport.end.saturating_sub(viewport.start);
        let clip_viewport = viewport.clone();
        let list = &self.tracks.scroll.list;
        let top = list.logical_scroll_top();
        let mut remaining = window_height + f32::from(top.offset_in_item);
        (top.item_ix..list.item_count())
            .map_while(move |row| {
                if remaining <= 0.0 {
                    return None;
                }
                remaining -= self.arrangement_list_row_height(row)?;
                Some(row)
            })
            .filter_map(|row| self.arrangement_list_track_index(row))
            .filter_map(|index| state.project.tracks().get(index))
            .flat_map(move |track| {
                let index = if current && track.clips().len() >= 32 {
                    clip_index.track(track.id())
                } else {
                    None
                };
                detail_track_clips(track, index, &clip_viewport)
            })
            .filter(move |clip| {
                slide.is_some_and(|shown| shown.id() == clip.id())
                    || clip.audio_edit().is_none()
                    || !state.audio_clip_waveforms.contains_key(&clip.id())
            })
            .filter_map(move |clip| {
                let end = clip.start().checked_add(clip.duration())?;
                let span = clip.start().max(viewport.start)..end.min(viewport.end);
                (!span.is_empty()).then_some((clip, span))
            })
            .flat_map(move |(clip, span)| {
                let shown = slide
                    .filter(|shown| shown.id() == clip.id())
                    .unwrap_or(clip);
                arrangement_tiles(state, clip, span, viewport_frames).map(move |tile| (shown, tile))
            })
    }

    /// Schedule bounded background PCM detail reads for zoomed file-backed clips
    /// visible in the Arrangement, Audio Event Editor, or Clip Source View.
    pub(in crate::editor) fn sync_waveform_detail_windows(
        &mut self,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) {
        self.timeline_caches
            .waveform_detail_cache
            .borrow_mut()
            .reconcile_generation(self.project_generation);

        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(canonical_sources) = state.canonical_audio_source.as_ref() else {
            return;
        };
        let scale = window.scale_factor();
        let mut detail_pane_request = None;

        // Give the open Audio Detail pane (Events or Source tab) first choice of
        // the detail budget so zooming inside it never stalls behind Arrangement.
        if self.audio_detail.clip_view_open
            && let Some(clip_id) = self.detail_clip_id()
            && self.audio_detail.event.owner() == Some((clip_id, self.project_generation))
            && let Some(clip) = state.project.clip(clip_id)
            && let Some(asset) = state.project.asset(clip.asset())
            && let Some(waveform) = state.waveforms.get(&clip.asset())
            && let Some(AudioSourceBinding::VerifiedFile(file)) =
                canonical_sources.sources().get(&clip.asset())
        {
            if self.audio_detail.event.source_view {
                let source_viewport = self.audio_source_viewport();
                if let Some((first, end)) = source_viewport.intersect(0, asset.playback_frames()) {
                    let width = self
                        .audio_detail
                        .event
                        .source_bounds
                        .map(|b| f32::from(b.size.width))
                        .filter(|w| *w > 0.0)
                        .unwrap_or(900.0);
                    if needs_detail_window(
                        waveform,
                        first,
                        end,
                        source_viewport.length,
                        width,
                        scale,
                    ) {
                        detail_pane_request = Some((first, end, file));
                    }
                }
            } else if let Some((src_start, src_end, viewport_frames)) = self
                .audio_event_visible_source_span(
                    state,
                    clip,
                    waveform,
                    file.waveform_detail_identity(),
                )
            {
                let width = self
                    .audio_detail
                    .event
                    .bounds
                    .map(|b| f32::from(b.size.width))
                    .filter(|w| *w > 0.0)
                    .unwrap_or(900.0);
                if needs_detail_window(waveform, src_start, src_end, viewport_frames, width, scale)
                {
                    detail_pane_request = Some((src_start, src_end, file));
                }
            }
        }

        let viewport = (self.mode == EditorMode::Arrangement)
            .then(|| self.visible_viewport(state.timeline_frames));
        let to_spawn = {
            let mut cache = self.timeline_caches.waveform_detail_cache.borrow_mut();
            if let Some(viewport) = viewport
                && let Some(viewport_end) = viewport.end()
            {
                let lane_width = self
                    .timeline_caches
                    .main_track_lane_bounds
                    .map(|b| b.width)
                    .filter(|w| *w > 0.0)
                    .unwrap_or(1200.0);
                let arrangement = self
                    .arrangement_detail_clip_spans(
                        state,
                        viewport.start..viewport_end,
                        f32::from(window.viewport_size().height),
                    )
                    .filter_map(|(clip, span)| {
                        let waveform = state.waveforms.get(&clip.asset())?;
                        let AudioSourceBinding::VerifiedFile(file) =
                            canonical_sources.sources().get(&clip.asset())?
                        else {
                            return None;
                        };
                        let (start, end) = if clip.audio_edit().is_none() {
                            let (start, end) = waveform_source::visible_clip_source_span(
                                clip,
                                clip.start(),
                                span,
                                waveform.source_frames(),
                            )?;
                            if clip.looping() || end - start >= clip.duration() {
                                (start, end)
                            } else {
                                guarded_detail_span(start, end, waveform.source_frames() as u64)
                            }
                        } else {
                            let (start, end) = super::waveform_frame::visible_source_span(
                                &state.project,
                                clip,
                                None,
                                span,
                                super::waveform_frame::Clock::Arrangement,
                            )?;
                            guarded_detail_span(start, end, waveform.source_frames() as u64)
                        };
                        needs_detail_window(
                            waveform,
                            start,
                            end,
                            viewport.length,
                            lane_width,
                            scale,
                        )
                        .then_some((start, end, file))
                    });
                cache.plan_requests(detail_pane_request.into_iter().chain(arrangement))
            } else {
                cache.plan_requests(detail_pane_request)
            }
        };

        for (generation, key, file, cancelled) in to_spawn {
            let worker_cancel = Arc::clone(&cancelled);
            let task = cx
                .background_executor()
                .spawn(async move { key.read(&file, &worker_cancel) });
            cx.spawn(async move |this, cx| {
                let result = task.await;
                let _ = this.update(cx, |view, cx| {
                    let mut cache = view.timeline_caches.waveform_detail_cache.borrow_mut();
                    let inserted_detail = result.is_ok()
                        && generation == cache.generation
                        && !cancelled.load(Ordering::Acquire);
                    let changed = cache.complete(generation, key, &cancelled, result);
                    drop(cache);
                    if changed {
                        if inserted_detail {
                            view.timeline_caches.waveform_detail_epoch =
                                view.timeline_caches.waveform_detail_epoch.wrapping_add(1);
                            if view.audio_detail.clip_view_open {
                                view.surfaces.clip_detail.update(cx, |_, cx| cx.notify());
                            }
                        }
                        cx.notify();
                    }
                });
            })
            .detach();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_media::waveform::{Peak, Waveform};

    fn dummy_identity(tag: u8, playback_frames: u64) -> WaveformDetailIdentity {
        WaveformDetailIdentity {
            fingerprint: [tag; 32],
            project_rate: 48_000,
            conversion: 1,
            playback_frames,
        }
    }

    fn dummy_detail_waveform(frames: usize) -> Arc<CachedWaveform> {
        let bins = vec![
            [Peak {
                min: -0.5,
                max: 0.5
            }; 2];
            frames.min(64)
        ];
        Arc::new(Waveform::from_peaks(frames, bins).unwrap())
    }

    #[test]
    fn quantize_detail_window_covers_visible_range_and_respects_budget() {
        let total = 8_640_000_u64; // 3 minutes at 48 kHz
        let (s, e) = quantize_detail_window(4_000_000, 4_010_000, total).expect("valid window");
        assert!(s <= 4_000_000 && e >= 4_010_000);
        assert!(e - s <= MAX_WAVEFORM_DETAIL_WINDOW_FRAMES as u64);
        assert!(e <= total);

        // Tail edge near end of file stays in-bounds and still covers the span.
        let (ts, te) = quantize_detail_window(total - 500, total, total).expect("tail window");
        assert!(ts <= total - 500 && te == total);
        assert!(te - ts <= MAX_WAVEFORM_DETAIL_WINDOW_FRAMES as u64);

        // Span wider than detail budget is rejected cleanly.
        assert!(
            quantize_detail_window(0, MAX_WAVEFORM_DETAIL_WINDOW_FRAMES as u64 + 1, total)
                .is_none()
        );
        assert!(quantize_detail_window(100, 100, total).is_none());
    }

    #[test]
    fn needs_detail_window_triggers_past_summary_resolution_and_skips_resident() {
        // 3-minute peak-only summary (65,536 bins -> ~131.8 frames/bin).
        let bins = vec![
            [Peak {
                min: -0.5,
                max: 0.5
            }; 2];
            hex_media::waveform::MAX_BINS
        ];
        let peak_only = Waveform::from_peaks(8_640_000, bins).unwrap();
        // Zoomed way out (1,000,000 frames across 2000 device px = 500 frames/px > 1.5 * 131.8) -> false.
        assert!(!needs_detail_window(
            &peak_only, 0, 200_000, 1_000_000, 1000.0, 2.0
        ));
        // Zoomed in (100,000 frames across 2000 device px = 50 frames/px < 1.5 * 131.8) -> true.
        assert!(needs_detail_window(
            &peak_only, 100_000, 200_000, 100_000, 1000.0, 2.0
        ));

        // Resident waveform with retained PCM never requests a detail window.
        let audio = hex_engine::Audio::new(48_000, vec![[0.25, -0.25]; 1024]).unwrap();
        let resident = hex_media::waveform::summarize(&audio, 512).unwrap();
        assert!(!needs_detail_window(&resident, 0, 128, 128, 1000.0, 2.0));
    }

    fn verified_detail_file(
        temp: &crate::test_temp::TestTempDir,
        frames: u32,
    ) -> VerifiedAudioFile {
        let path = temp.join("sample.wav");
        crate::test_temp::write_silent_pcm16_wav(&path, frames);
        let limits = hex_media::VerifiedWavReaderLimits::new(
            hex_media::WavReaderLimits::new(8_000_000, u64::from(frames), 64, 4096),
            64 * 1024,
        );
        VerifiedAudioFile::inspect(path, 48_000, limits, || false).unwrap()
    }

    fn dense_detail_project() -> hex_project::Project {
        use hex_project::{BeatTime, Command, Editor, Project};

        let mut editor = Editor::new(Project::new(48_000).unwrap(), 1).unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::ImportAudioTrack {
                name: "track".into(),
                path: "sample.wav".into(),
                sample_rate: 48_000,
                frames: 128,
            }))
            .unwrap();
        editor
            .execute(Command::from(hex_project::MidiCommand::PlaceMidiClip {
                track: editor.project().tracks()[0].id(),
                start: BeatTime::from_quarters(8).unwrap(),
                length: BeatTime::from_quarters(1).unwrap(),
            }))
            .unwrap();
        let mut snap = editor.project().snapshot();
        let prototype = snap.tracks[0].audio_clips_mut().unwrap()[0].clone();
        for n in 1..64 {
            let mut item = prototype.clone();
            item.id = snap.next_id;
            snap.next_id += 1;
            item.start = n * 128;
            snap.tracks[0].audio_clips_mut().unwrap().push(item);
        }
        // Keep the last two clips in reverse time order in canonical storage.
        snap.tracks[0].audio_clips_mut().unwrap().swap(62, 63);
        Project::from_snapshot(snap).unwrap()
    }

    #[test]
    fn narrow_detail_view_prunes_offscreen_clips_in_canonical_order() {
        use hex_ui_model::arrangement_clip_index::ArrangementClipIndex;

        let project = dense_detail_project();
        let track = &project.tracks()[0];
        let mut index = ArrangementClipIndex::default();
        index.ensure_current_tracks(1, 1, 1, project.tracks(), |_| Some((62 * 128, 65 * 128)));
        let indexed = index.track(track.id()).unwrap();
        let view = 62 * 128..64 * 128;
        let candidates = detail_track_clips(track, Some(indexed), &view);
        assert_eq!(candidates.len(), 2);
        assert_eq!(candidates[0].start(), 63 * 128);
        assert_eq!(candidates[1].start(), 62 * 128);
        assert!(detail_track_clips(track, Some(indexed), &(view.end..view.end + 1)).is_empty());
        assert_eq!(
            detail_track_clips(track, Some(indexed), &(0..view.end)).len(),
            64
        );
        assert_eq!(detail_track_clips(track, None, &view).len(), 64);
    }

    #[cfg(feature = "ui-test-support")]
    #[gpui::test]
    fn dense_detail_selection_ignores_another_views_index(cx: &mut gpui::TestAppContext) {
        use crate::editor::track_layout_ui_test::project_window;

        let project = dense_detail_project();
        let mut other = project.snapshot();
        other.tracks[0].audio_clips_mut().unwrap().clear();
        let (other_window, other_editor) =
            project_window(cx, hex_project::Project::from_snapshot(other).unwrap());
        let other_state =
            other_editor.read_with(&other_window, |v, _| Arc::clone(v.state.as_ref().unwrap()));
        let (window, editor) = project_window(cx, project);
        editor.read_with(&window, |view, _| {
            let state = view.state.as_ref().unwrap();
            let index = &view.timeline_caches.arrangement_clip_index;
            assert!(index.borrow().is_current(view.project_generation, state));
            let select = || {
                view.arrangement_detail_clip_spans(state, 62 * 128..64 * 128, 800.0)
                    .map(|(clip, _)| clip.start())
                    .collect::<Vec<_>>()
            };
            assert_eq!(select(), [63 * 128, 62 * 128]);
            index
                .borrow_mut()
                .ensure_current(view.project_generation, &other_state);
            assert!(!index.borrow().is_current(view.project_generation, state));
            assert_eq!(select(), [63 * 128, 62 * 128]);
        });
    }

    #[test]
    fn visible_detail_windows_settle_when_the_view_exceeds_the_cache() {
        let temp = crate::test_temp::TestTempDir::new("detail-working-set");
        let path = temp.join("sample.wav");
        // Inspect a 48 kHz WAV at 192 kHz project rate (4x playback frames) so
        // the test fixture stays small on disk while exercising the full frame budget.
        crate::test_temp::write_silent_pcm16_wav(&path, 2_500_000);
        let limits = hex_media::VerifiedWavReaderLimits::new(
            hex_media::WavReaderLimits::new(16_000_000, 2_500_000, 64, 4096),
            64 * 1024,
        );
        let file = VerifiedAudioFile::inspect(path, 192_000, limits, || false).unwrap();
        let identity = file.waveform_detail_identity();
        let mut cache = WaveformDetailCache::default();
        // Small windows fill the entry limit; large windows fill the frame limit.
        for (start_step, span, budget) in [
            (25_000, 256, MAX_CACHED_DETAIL_WINDOWS),
            (
                280_000,
                180_000,
                MAX_CACHED_DETAIL_FRAMES / MAX_WAVEFORM_DETAIL_WINDOW_FRAMES,
            ),
        ] {
            cache.reconcile_generation(start_step);
            let count = budget + 2;
            let desired: Vec<_> = (0..count)
                .map(|i| {
                    let start = i as u64 * start_step;
                    (start, start + span, &file)
                })
                .collect();
            let mut scheduled = 0;
            for _ in 0..count + 2 {
                let mut visited = 0;
                let requests =
                    cache.plan_requests(desired.iter().copied().inspect(|_| visited += 1));
                assert_eq!(
                    visited, budget,
                    "planner requested another candidate after exhausting its budget"
                );
                if requests.is_empty() {
                    break;
                }
                assert!(requests.len() <= MAX_IN_FLIGHT_DETAIL_REQUESTS);
                for (generation, key, _, token) in requests {
                    let frames = (key.end - key.start) as usize;
                    assert!(cache.complete(
                        generation,
                        key,
                        &token,
                        Ok(dummy_detail_waveform(frames))
                    ));
                    scheduled += 1;
                }
            }
            assert!(
                cache.plan_requests(desired.iter().copied()).is_empty(),
                "static viewport keeps rereading evicted waveform detail"
            );
            assert!(scheduled > 0 && scheduled <= count);
            assert!(
                cache.entries.len() <= MAX_CACHED_DETAIL_WINDOWS
                    && cache.cached_frames <= MAX_CACHED_DETAIL_FRAMES
            );
            let last = desired.last().unwrap();
            let requests = cache.plan_requests([*last]);
            if cache.lookup_covering(identity, last.0, last.1).is_none() {
                assert_eq!(requests.len(), 1);
            }
        }
    }

    #[test]
    fn failed_detail_read_allows_an_identical_recording_at_another_path() {
        let missing_dir = crate::test_temp::TestTempDir::new("missing-detail-copy");
        let intact_dir = crate::test_temp::TestTempDir::new("intact-detail-copy");
        let missing = verified_detail_file(&missing_dir, 40_000);
        let intact = verified_detail_file(&intact_dir, 40_000);
        assert_eq!(
            missing.waveform_detail_identity(),
            intact.waveform_detail_identity()
        );
        std::fs::remove_file(missing.path()).unwrap();
        let mut cache = WaveformDetailCache::default();
        let [(generation, key, file, token)] = cache
            .plan_requests([(100, 228, &missing)])
            .try_into()
            .unwrap();
        let failure = key.read(&file, &token).unwrap_err();
        cache.complete(generation, key, &token, Err(failure));
        assert!(cache.plan_requests([(100, 228, &missing)]).is_empty());

        let mut available = cache.plan_requests([(100, 228, &missing), (100, 228, &intact)]);
        assert_eq!(available.len(), 1, "an intact copy must get its own read");
        let (generation, key, file, token) = available.pop().unwrap();
        assert_eq!(file.path(), intact.path());
        // While the intact reader is active either clip can keep it alive.
        assert!(cache.plan_requests([(100, 228, &missing)]).is_empty());
        assert!(!token.load(Ordering::Acquire));
        let waveform = key.read(&file, &token).unwrap();
        assert!(cache.complete(generation, key, &token, Ok(Arc::clone(&waveform))));
        let (_, cached) = cache
            .lookup_covering(missing.waveform_detail_identity(), 100, 228)
            .unwrap();
        assert!(Arc::ptr_eq(&cached, &waveform));
        assert!(
            cache
                .plan_requests([(100, 228, &missing), (100, 228, &intact)])
                .is_empty()
        );
    }

    #[test]
    fn reverified_sample_at_the_same_path_retries_a_failed_window() {
        let dir = crate::test_temp::TestTempDir::new("reverified-waveform-detail");
        let original = verified_detail_file(&dir, 40_000);
        std::fs::remove_file(original.path()).unwrap();
        let mut cache = WaveformDetailCache::default();
        let [(g, k, f, t)] = cache
            .plan_requests([(100, 228, &original)])
            .try_into()
            .unwrap();
        assert!(cache.complete(g, k, &t, Err(k.read(&f, &t).unwrap_err())));
        assert!(
            cache
                .plan_requests([(100, 228, &original.clone())])
                .is_empty()
        );

        let restored = verified_detail_file(&dir, 40_000);
        // A failure in the first window leaves other windows of the original
        // binding eligible once the file is readable again.
        let [(g, k, f, t)] = cache
            .plan_requests([(30_000, 30_128, &original)])
            .try_into()
            .unwrap();
        assert!(cache.complete(g, k, &t, k.read(&f, &t)));
        assert_eq!(
            original.waveform_detail_identity(),
            restored.waveform_detail_identity()
        );
        let [(g, k, f, t)] = cache
            .plan_requests([(100, 228, &restored)])
            .try_into()
            .unwrap();
        let waveform = k.read(&f, &t).unwrap();
        assert_eq!(
            waveform.bounded_samples(100..228, 128).unwrap(),
            &[[0.; 2]; 128]
        );
        assert!(cache.complete(g, k, &t, Ok(waveform)));
        assert!(
            cache
                .lookup_covering(restored.waveform_detail_identity(), 100, 228)
                .is_some()
        );
        assert!(cache.plan_requests([(100, 228, &restored)]).is_empty());
    }

    #[test]
    fn failed_reads_advance_to_visible_windows_and_alternate_paths() {
        let missing_dir = crate::test_temp::TestTempDir::new("waiting-missing-detail");
        let intact_dir = crate::test_temp::TestTempDir::new("waiting-intact-detail");
        let missing = verified_detail_file(&missing_dir, 200_000);
        let intact = verified_detail_file(&intact_dir, 200_000);
        std::fs::remove_file(missing.path()).unwrap();
        for first in [0, 100_000] {
            let demand = [
                (0, 128, &missing),
                (25_000, 25_128, &missing),
                (50_000, 50_128, &missing),
                (75_000, 75_128, &missing),
                (first, first + 128, &intact),
            ];
            let mut cache = WaveformDetailCache::default();
            let requests = cache.plan_requests(demand);
            assert_eq!(requests.len(), 4);
            let mut wake = false;
            for (g, k, f, t) in requests {
                let error = k.read(&f, &t).unwrap_err();
                wake |= cache.complete(g, k, &t, Err(error));
            }
            assert!(wake, "all workers failed without waking the intact window");
            let [(g, k, f, t)] = cache.plan_requests(demand).try_into().unwrap();
            assert_eq!(f.path(), intact.path());
            assert!(cache.complete(g, k, &t, k.read(&f, &t)));
            assert!(
                cache
                    .lookup_covering(intact.waveform_detail_identity(), first, first + 128)
                    .is_some()
            );
            assert!(cache.plan_requests(demand).is_empty());
        }
    }

    #[test]
    fn missing_windows_settle_and_allow_an_intact_visible_detail_read() {
        let dir = crate::test_temp::TestTempDir::new("saturated-detail-failures");
        let file = verified_detail_file(&dir, 1_200_000);
        std::fs::remove_file(file.path()).unwrap();
        let other_dir = crate::test_temp::TestTempDir::new("waiting-behind-missing-detail");
        let intact = verified_detail_file(&other_dir, 40_000);
        let demands = (0..48u64)
            .map(|i| (i * 25_000, i * 25_000 + 128, &file))
            .chain(std::iter::once((100, 228, &intact)))
            .collect::<Vec<_>>();
        for repaint_each_completion in [false, true] {
            let mut cache = WaveformDetailCache::default();
            let mut pending = VecDeque::from(cache.plan_requests(demands.iter().copied()));
            let mut attempts = 0;
            let mut wake = false;
            while let Some((g, k, f, t)) = pending.pop_front() {
                let result = k.read(&f, &t);
                if result.is_err() {
                    attempts += 1;
                } else {
                    assert!(attempts <= 2 * MAX_IN_FLIGHT_DETAIL_REQUESTS);
                }
                wake |= cache.complete(g, k, &t, result);
                assert!(attempts <= MAX_FAILED_KEYS + MAX_IN_FLIGHT_DETAIL_REQUESTS);
                if wake && (repaint_each_completion || pending.is_empty()) {
                    pending.extend(cache.plan_requests(demands.iter().copied()));
                    wake = false;
                }
            }
            assert_eq!(cache.failed.len(), MAX_FAILED_KEYS);
            let (start, waveform) = cache
                .lookup_covering(intact.waveform_detail_identity(), 100, 228)
                .expect("intact waveform starved behind the missing recording");
            assert_eq!(
                waveform
                    .bounded_samples((100 - start) as usize..(228 - start) as usize, 128)
                    .unwrap(),
                &[[0.; 2]; 128]
            );
            let [(g, k, f, t)] = cache
                .plan_requests([(30_000, 30_128, &intact)])
                .try_into()
                .unwrap();
            assert!(cache.complete(g, k, &t, k.read(&f, &t)));
        }
    }

    #[test]
    fn cancelled_detail_workers_keep_their_slots_until_their_own_terminal() {
        let temp = crate::test_temp::TestTempDir::new("retiring-detail-workers");
        let file = verified_detail_file(&temp, 200_000);
        let demand = |start: u64| {
            (0..4)
                .map(move |i| start + i * 25_000)
                .map(|first| (first, first + 128, &file))
        };
        for replace_document in [false, true] {
            let mut cache = WaveformDetailCache::default();
            cache.reconcile_generation(1);
            let mut old = cache.plan_requests(demand(0));
            assert_eq!(old.len(), 4);
            let keys: Vec<_> = old.iter().map(|(_, key, _, _)| *key).collect();
            if replace_document {
                cache.reconcile_generation(2);
            }
            assert!(
                cache.plan_requests(demand(100_000)).is_empty(),
                "cancelled jobs still running must count against the worker limit"
            );
            assert!(cache.plan_requests(demand(0)).is_empty());
            assert!(
                old.iter()
                    .all(|(_, _, _, token)| token.load(Ordering::Acquire))
            );

            let (generation, key, _, token) = old.pop().unwrap();
            let late_result = || Ok(dummy_detail_waveform(1));
            assert!(cache.complete(generation, key, &token, late_result()));
            let mut current = cache.plan_requests(demand(0));
            assert_eq!(current.len(), 1);
            assert!(!cache.complete(generation, key, &token, late_result()));
            for (generation, key, _, token) in old {
                cache.complete(generation, key, &token, late_result());
            }
            assert!(
                cache.entries.is_empty(),
                "retired reads published stale detail"
            );
            current.extend(cache.plan_requests(demand(0)));
            assert_eq!(
                current
                    .iter()
                    .map(|(_, key, _, _)| *key)
                    .collect::<Vec<_>>(),
                keys
            );
            for (generation, key, _, token) in current {
                assert!(cache.complete(
                    generation,
                    key,
                    &token,
                    Ok(dummy_detail_waveform((key.end - key.start) as usize))
                ));
            }
            assert!(cache.plan_requests(demand(0)).is_empty());
            assert_eq!(cache.entries.len(), 4);
        }
    }

    #[test]
    fn detail_cache_enforces_lru_and_frame_budget_and_generation_reset() {
        let mut cache = WaveformDetailCache::default();
        cache.reconcile_generation(1);
        let id = dummy_identity(7, 20_000_000);
        // Exceed the frame budget with maximum-size windows and verify LRU eviction.
        let count = (MAX_CACHED_DETAIL_FRAMES / MAX_WAVEFORM_DETAIL_WINDOW_FRAMES) as u64 + 4;
        for i in 0..count {
            let start = i * 300_000;
            let len = MAX_WAVEFORM_DETAIL_WINDOW_FRAMES as u64;
            cache.insert(
                DetailWindowKey {
                    identity: id,
                    start,
                    end: start + len,
                },
                dummy_detail_waveform(MAX_WAVEFORM_DETAIL_WINDOW_FRAMES),
            );
        }
        assert!(cache.cached_frames <= MAX_CACHED_DETAIL_FRAMES);
        assert!(cache.entries.len() <= MAX_CACHED_DETAIL_WINDOWS);
        assert!(cache.lookup_covering(id, 0, 1_000).is_none());
        let last = count - 1;
        let (ws, _) = cache
            .lookup_covering(id, last * 300_000 + 100, last * 300_000 + 5_000)
            .expect("most recent window retained");
        assert_eq!(ws, last * 300_000);

        // Generation change clears cached entries immediately.
        cache.reconcile_generation(2);
        assert!(cache.entries.is_empty());
        assert_eq!(cache.cached_frames, 0);
    }

    #[test]
    fn multi_track_two_second_detail_working_set_fits_without_starvation() {
        let temp = crate::test_temp::TestTempDir::new("detail-multi-track");
        let path = temp.join("stem.wav");
        crate::test_temp::write_silent_pcm16_wav(&path, 500_000);
        let limits = hex_media::VerifiedWavReaderLimits::new(
            hex_media::WavReaderLimits::new(8_000_000, 500_000, 64, 4096),
            64 * 1024,
        );
        let file = VerifiedAudioFile::inspect(path, 192_000, limits, || false).unwrap();
        let identity = file.waveform_detail_identity();
        let mut cache = WaveformDetailCache::default();
        // 16 visible clips each spanning 100,000 frames (~2 s at 48 kHz) must all stay cached
        // simultaneously without starving tracks 7..16.
        let desired: Vec<_> = (0..16u64)
            .map(|i| {
                let start = i * 120_000;
                (start, start + 100_000, &file)
            })
            .collect();
        for _ in 0..16 {
            let batch = cache.plan_requests(desired.iter().copied());
            if batch.is_empty() {
                break;
            }
            for (generation, key, _, token) in batch {
                let frames = (key.end - key.start) as usize;
                assert!(cache.complete(generation, key, &token, Ok(dummy_detail_waveform(frames))));
            }
        }
        for &(start, end, _) in &desired {
            assert!(
                cache.lookup_covering(identity, start, end).is_some(),
                "clip span {start}..{end} was starved out of WaveformDetailCache"
            );
        }
    }

    #[cfg(feature = "ui-test-support")]
    struct VerifiedStreamingCoarseFixture {
        _temp: crate::test_temp::TestTempDir,
        service: hex_session::service::Service,
        replacement: hex_session::service::Event,
        imported: hex_session::service::Event,
        track: hex_project::TrackId,
        clip: hex_project::ClipId,
        identity: WaveformDetailIdentity,
    }

    #[cfg(feature = "ui-test-support")]
    fn replace_view_content(
        src: &hex_session::service::ViewState,
        project: Arc<hex_project::Project>,
        waveforms: Arc<std::collections::BTreeMap<hex_project::AssetId, Arc<CachedWaveform>>>,
    ) -> Arc<hex_session::service::ViewState> {
        Arc::new(hex_session::service::ViewState {
            canonical_audio_source: src.canonical_audio_source.clone(),
            comparison_audio: src.comparison_audio.clone(),
            project,
            waveforms,
            source_overviews: src.source_overviews.clone(),
            audio_clip_waveforms: Arc::clone(&src.audio_clip_waveforms),
            midi_preview: Arc::clone(&src.midi_preview),
            gain_preview: src.gain_preview.clone(),
            timeline_frames: src.timeline_frames,
            can_undo: src.can_undo,
            can_redo: src.can_redo,
            revision: src.revision,
            unsaved: src.unsaved,
            document_path: src.document_path.clone(),
        })
    }

    #[cfg(feature = "ui-test-support")]
    fn verified_streaming_coarse_fixture(
        name: &str,
        cx: &mut gpui::TestAppContext,
    ) -> VerifiedStreamingCoarseFixture {
        use crate::editor::track_reorder_ui_test::next;
        use hex_session::service::{Request, Service};

        let temp = crate::test_temp::TestTempDir::new(name);
        let path = temp.join("kick.wav");
        // Include close opposite peaks in one bin and an impulse beyond a single read.
        let frames = 524_288u32;
        {
            let data_bytes = frames * 2;
            let mut wav = Vec::with_capacity(44 + data_bytes as usize);
            wav.extend_from_slice(b"RIFF");
            wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
            wav.extend_from_slice(b"WAVEfmt ");
            wav.extend_from_slice(&16u32.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&1u16.to_le_bytes());
            wav.extend_from_slice(&48_000u32.to_le_bytes());
            wav.extend_from_slice(&(48_000u32 * 2).to_le_bytes());
            wav.extend_from_slice(&2u16.to_le_bytes());
            wav.extend_from_slice(&16u16.to_le_bytes());
            wav.extend_from_slice(b"data");
            wav.extend_from_slice(&data_bytes.to_le_bytes());
            for i in 0..frames {
                let sample: i16 = match i {
                    1_000 | 5_000 | 400_000 => 32_000,
                    5_012 => -32_000,
                    _ => 0,
                };
                wav.extend_from_slice(&sample.to_le_bytes());
            }
            std::fs::write(&path, wav).unwrap();
        }

        cx.update(super::super::bind_editor_keys);
        let service = Service::new(48_000, 16, 4_000_000).unwrap();
        let _initial = next(&service);
        service
            .submit(Request::NewWithAudioMode {
                mode: hex_session::DocumentAudioMode::VerifiedStreaming,
                reservation: Some(hex_session::SourcePlanReservation {
                    reader: hex_media::VerifiedWavReaderLimits {
                        reader: hex_media::WavReaderLimits {
                            max_file_bytes: 64 * 1024 * 1024,
                            max_source_frames: 4_000_000,
                            max_header_count: 32,
                            max_window_frames: 4096,
                        },
                        max_manifest_bytes: 1024 * 1024,
                    },
                    max_retained_sources: 4,
                    max_path_bytes: 1024 * 1024,
                    max_manifest_bytes: 4 * 1024 * 1024,
                }),
            })
            .unwrap();
        let replacement = next(&service);
        assert!(replacement.project_replaced);
        service.submit(Request::Import(path)).unwrap();
        let mut imported = next(&service);
        assert!(imported.error.is_none(), "{:?}", imported.error);
        let track = imported.state.project.tracks()[0].id();
        let clip = imported.state.project.tracks()[0].clips()[0].id();
        let asset = imported.state.project.tracks()[0].clips()[0].asset();
        let identity = match imported
            .state
            .canonical_audio_source
            .as_ref()
            .and_then(|sources| sources.sources().get(&asset))
        {
            Some(AudioSourceBinding::VerifiedFile(file)) => file.waveform_detail_identity(),
            other => panic!("expected VerifiedFile binding, got {:?}", other.is_some()),
        };

        // Coarse peak-only overview: 256 bins over 524,288 frames (2,048 frames/bin), so
        // bin 0 covers 0..2048 and carries the full-scale impulse from frame 1,000.
        let mut bins = vec![[hex_media::waveform::Peak { min: 0.0, max: 0.0 }; 2]; 256];
        bins[0] = [hex_media::waveform::Peak {
            min: 0.0,
            max: 0.98,
        }; 2];
        bins[400_000 / 2048] = bins[0];
        bins[5_000 / 2048] = [hex_media::waveform::Peak {
            min: -0.98,
            max: 0.98,
        }; 2];
        let coarse_overview = Arc::new(Waveform::from_peaks(frames as usize, bins).unwrap());
        imported.state = replace_view_content(
            &imported.state,
            Arc::clone(&imported.state.project),
            Arc::new(std::collections::BTreeMap::from([(asset, coarse_overview)])),
        );

        VerifiedStreamingCoarseFixture {
            _temp: temp,
            service,
            replacement,
            imported,
            track,
            clip,
            identity,
        }
    }

    #[cfg(feature = "ui-test-support")]
    #[gpui::test]
    fn panning_a_long_clip_keeps_loaded_samples_across_the_read_limit(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::editor::viewport::Viewport;
        let VerifiedStreamingCoarseFixture {
            _temp,
            service,
            replacement,
            imported,
            clip,
            identity,
            ..
        } = verified_streaming_coarse_fixture("pan-long-clip", cx);
        let window = cx.add_window(|window, cx| {
            let mut view = EditorView::new(window, cx, service, Err("headless test".into()));
            view.receive(replacement);
            view.receive(imported);
            view.mode = EditorMode::Arrangement;
            view.viewport = Some(Viewport {
                start: 280_000,
                length: 300_000,
            });
            view
        });
        let editor = window.root(cx).unwrap();
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        visual.simulate_resize(gpui::size(gpui::px(1280.0), gpui::px(800.0)));
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            let state = view.state.as_ref().unwrap();
            // The same source frame must stay exact even before the next read completes.
            for start in [280_000, 210_000] {
                let (clip, span) = view
                    .arrangement_detail_clip_spans(state, start..start + 300_000, 800.0)
                    .find(|(_, span)| span.contains(&400_000))
                    .unwrap();
                let (waveform, mapping) = view
                    .resolve_audio_waveform_source(state, clip, span.start, span.end)
                    .unwrap();
                let super::super::waveform_geometry::WaveformMapping::ClipDetail {
                    window_start,
                    ..
                } = mapping
                else {
                    panic!("lost detail at pan {start}");
                };
                let local = (400_000 - window_start) as usize;
                let sample = waveform.bounded_samples(local..local + 1, 1).unwrap()[0];
                assert!(sample[0] > 0.95, "lost impulse at pan {start}");
            }
        });

        // The shifted read is outside the initially cached end of the file.
        editor.update(&mut visual, |view, cx| {
            view.commit_audio_clip_loop(
                clip,
                hex_project::AudioViewResizeOperation::Slide { ticks: -260_000 },
            );
            cx.notify();
        });
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.displaying_audio_slide(clip));
            assert!(
                view.timeline_caches
                    .waveform_detail_cache
                    .borrow()
                    .lookup_covering(identity, 20_000, 20_512)
                    .is_some(),
                "detail must follow the shifted source, not the original timeline"
            );
        });
    }

    #[cfg(feature = "ui-test-support")]
    #[gpui::test]
    fn panning_an_edited_clip_to_the_end_of_a_loaded_window_keeps_its_waveform(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::editor::viewport::Viewport;
        const LENGTH: u64 = 40_000;
        let VerifiedStreamingCoarseFixture {
            _temp,
            service,
            replacement,
            mut imported,
            clip,
            identity,
            ..
        } = verified_streaming_coarse_fixture("pan-edited-clip", cx);
        // Uniform event gain plays straight from the file, without prepared peaks.
        let mut model =
            hex_project::Editor::new(imported.state.project.as_ref().clone(), 4).unwrap();
        model
            .execute(hex_project::Command::from(
                hex_project::ClipCommand::EditAudioEvents {
                    clip,
                    operation: hex_project::AudioEventEdit::SetGain {
                        event: 1,
                        gain: hex_project::ClipGain::new(-6_000).unwrap(),
                    },
                },
            ))
            .unwrap();
        imported.state = replace_view_content(
            &imported.state,
            Arc::new(model.project().clone()),
            Arc::clone(&imported.state.waveforms),
        );
        let window = cx.add_window(|window, cx| {
            let mut view = EditorView::new(window, cx, service, Err("headless test".into()));
            view.receive(replacement);
            view.receive(imported);
            view.mode = EditorMode::Arrangement;
            // Observe the arrangement alone; the detail pane paints this clip too.
            view.audio_detail.clip_view_open = false;
            view.viewport = Some(Viewport {
                start: 200_000,
                length: LENGTH,
            });
            view
        });
        let editor = window.root(cx).unwrap();
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        visual.simulate_resize(gpui::size(gpui::px(1280.0), gpui::px(800.0)));
        visual.run_until_parked();
        let loaded_end = editor.read_with(&visual, |view, _| {
            let cache = view.timeline_caches.waveform_detail_cache.borrow();
            let entry = cache.entries.back().expect("the first view loads detail");
            assert!(entry.key.covers(identity, 200_000, 200_000 + LENGTH));
            entry.key.end
        });
        // The columns beside the view reach past the loaded samples here.
        for gap in (0..64).rev() {
            let start = loaded_end - LENGTH - gap;
            editor.update(&mut visual, |view, cx| {
                view.timeline_caches
                    .waveform_geometry_cache
                    .borrow_mut()
                    .clear_paint_samples();
                view.viewport = Some(Viewport {
                    start,
                    length: LENGTH,
                });
                cx.notify();
            });
            // Draw once with only the first window loaded, as a fast pan does.
            visual.update(|window, cx| window.draw(cx).clear());
            editor.read_with(&visual, |view, _| {
                assert!(
                    !view
                        .timeline_caches
                        .waveform_geometry_cache
                        .borrow()
                        .painted_waveforms()
                        .is_empty(),
                    "waveform vanished {gap} frames before the loaded end"
                );
            });
        }
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(
                view.timeline_caches
                    .waveform_detail_cache
                    .borrow()
                    .lookup_covering(identity, loaded_end - LENGTH, loaded_end + 1)
                    .is_some(),
                "the next window must load before the view leaves the current one"
            );
        });
    }

    #[cfg(feature = "ui-test-support")]
    #[gpui::test]
    fn detail_window_completion_invalidates_clip_content_cache_and_repaints_exact_waveform(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::editor::viewport::Viewport;

        let VerifiedStreamingCoarseFixture {
            _temp,
            service,
            replacement,
            imported,
            track,
            clip,
            identity,
        } = verified_streaming_coarse_fixture("detail-clip-cache-invalidation", cx);

        let window = cx.add_window(|window, cx| {
            let mut view = EditorView::new(window, cx, service, Err("headless test".into()));
            view.receive(replacement);
            view.receive(imported);
            view.mode = EditorMode::Arrangement;
            view.viewport = Some(Viewport {
                start: 0,
                length: 512,
            });
            view
        });
        let editor = window.root(cx).unwrap();
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        visual.simulate_resize(gpui::size(gpui::px(1_280.0), gpui::px(800.0)));
        visual.run_until_parked();

        // Background detail read must have completed, bumped waveform_detail_epoch,
        // invalidated ClipContents's cached scene, and repainted exact silent PCM in 0..512
        // instead of leaving the track stuck on the stale cached coarse overview.
        let clip_bounds = visual
            .debug_bounds(Box::leak(
                format!("clip-visual-{}", clip.value()).into_boxed_str(),
            ))
            .expect("painted clip bounds");
        editor.read_with(&visual, |view, cx| {
            assert!(
                view.timeline_caches.waveform_detail_epoch > 0,
                "completing a waveform detail read must advance waveform_detail_epoch"
            );
            assert!(
                view.timeline_caches
                    .waveform_detail_cache
                    .borrow()
                    .lookup_covering(identity, 0, 512)
                    .is_some(),
                "detail window covering 0..512 must be cached"
            );
            assert!(
                view.timeline_caches
                    .clip_content_cache
                    .build_count(track, cx)
                    .unwrap_or(0)
                    >= 2,
                "ClipContents must rebuild after detail PCM arrives instead of replaying the stale coarse scene"
            );
            let cache = view.timeline_caches.waveform_geometry_cache.borrow();
            let last_paint = cache
                .painted_waveforms()
                .iter()
                .rev()
                .find(|sample| {
                    sample.bounds.origin.y >= clip_bounds.origin.y
                        && sample.bounds.bottom() <= clip_bounds.bottom()
                })
                .expect("painted clip waveform");
            let span = last_paint.ordinates[0].1 - last_paint.ordinates[0].0;
            assert!(
                span < 1.0,
                "repainted zoomed clip must show exact silent PCM in 0..512 rather than coarse bin 0 spike (span={span})"
            );
        });

        let down = clip_bounds.center();
        let to = gpui::point(down.x - gpui::px(48.), down.y);
        let mods = gpui::Modifiers {
            platform: true,
            alt: true,
            ..Default::default()
        };
        visual.simulate_mouse_down(down, gpui::MouseButton::Left, mods);
        for release in [false, true] {
            editor.read_with(&visual, |view, _| {
                view.timeline_caches
                    .waveform_geometry_cache
                    .borrow_mut()
                    .clear_paint_samples();
            });
            if release {
                visual.simulate_mouse_up(to, gpui::MouseButton::Left, mods);
            } else {
                visual.simulate_mouse_move(to, gpui::MouseButton::Left, mods);
            }
            visual.run_until_parked();
            editor.read_with(&visual, |view, _| {
                assert!(view.displaying_audio_slide(clip));
                let cache = view.timeline_caches.waveform_geometry_cache.borrow();
                let paint = cache
                    .painted_waveforms()
                    .iter()
                    .rev()
                    .find(|paint| clip_bounds.contains(&paint.bounds.center()))
                    .expect("slide waveform");
                let span = paint.ordinates[0].1 - paint.ordinates[0].0;
                assert!(
                    span < 1.,
                    "slide smeared the offscreen impulse over silence: {span}, released={release}"
                );
            });
        }
    }

    #[cfg(feature = "ui-test-support")]
    #[gpui::test]
    fn zoomed_slide_resolves_close_peaks_in_the_event_editor(cx: &mut gpui::TestAppContext) {
        check_zoomed_slide(cx, true);
    }

    #[cfg(feature = "ui-test-support")]
    #[gpui::test]
    fn zoomed_slide_resolves_close_peaks_in_the_arrangement(cx: &mut gpui::TestAppContext) {
        check_zoomed_slide(cx, false);
    }

    #[cfg(feature = "ui-test-support")]
    fn check_zoomed_slide(cx: &mut gpui::TestAppContext, event: bool) {
        use crate::editor::viewport::Viewport;
        use gpui::{Modifiers, MouseButton, point, px};

        let VerifiedStreamingCoarseFixture {
            _temp,
            service,
            replacement,
            imported,
            clip,
            ..
        } = verified_streaming_coarse_fixture("sliding-peaks", cx);
        let zoom = Viewport {
            start: 4_750,
            length: 512,
        };
        let window = cx.add_window(|window, cx| {
            let mut view = EditorView::new(window, cx, service, Err("headless test".into()));
            view.receive(replacement);
            view.receive(imported);
            view.mode = EditorMode::Arrangement;
            if event {
                view.viewport = Some(Viewport::fit(20_000_000));
                view.selected_clip = Some(clip);
                view.audio_detail.clip_view_open = true;
                view.sync_audio_navigation();
                view.store_event_camera(zoom.into());
            } else {
                view.viewport = Some(zoom);
            }
            view
        });
        let editor = window.root(cx).unwrap();
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        visual.simulate_resize(gpui::size(px(1_280.), px(800.)));
        visual.run_until_parked();
        let bounds = if event {
            visual.debug_bounds("audio-event-waveform-1")
        } else {
            visual.debug_bounds(Box::leak(
                format!("clip-visual-{}", clip.value()).into_boxed_str(),
            ))
        }
        .expect("visible waveform");
        let cache = editor.read_with(&visual, |v, _| {
            if event {
                std::rc::Rc::clone(&v.audio_detail.waveform_geometry_cache)
            } else {
                std::rc::Rc::clone(&v.timeline_caches.waveform_geometry_cache)
            }
        });
        let peaks = || {
            let cache = cache.borrow();
            let paint = cache
                .painted_waveforms()
                .iter()
                .rev()
                .find(|p| bounds.contains(&p.bounds.center()))
                .expect("waveform paint");
            let (left, right) = paint.audible.expect("opposite peaks");
            let pitch = f32::from(paint.bounds.size.width) / 512.;
            let span = (right - left) / pitch;
            assert!(
                (10.0..=15.0).contains(&span),
                "peaks twelve frames apart span {span} frames"
            );
            (left, pitch, paint.lane_count)
        };
        let (origin, pitch, lanes) = peaks();
        let down = bounds.center();
        let mods = Modifiers {
            platform: true,
            alt: true,
            ..Default::default()
        };
        visual.simulate_mouse_down(down, MouseButton::Left, mods);
        for (dx, release) in [(48., false), (-48., false), (-48., true)] {
            cache.borrow_mut().clear_paint_samples();
            let to = point(down.x + px(dx), down.y);
            if release {
                visual.simulate_mouse_up(to, MouseButton::Left, mods);
            } else {
                visual.simulate_mouse_move(to, MouseButton::Left, mods);
            }
            visual.run_until_parked();
            let (left, _, shifted_lanes) = peaks();
            assert_eq!(
                shifted_lanes, lanes,
                "sliding must preserve the channel layout"
            );
            assert!(
                (left - origin - dx).abs() <= 2. * pitch,
                "peaks moved {} px for {dx} px of drag, released={release}",
                left - origin
            );
        }
    }

    #[cfg(feature = "ui-test-support")]
    #[gpui::test]
    fn audio_event_editor_schedules_and_repaints_detail_pcm_while_arrangement_stays_zoomed_out(
        cx: &mut gpui::TestAppContext,
    ) {
        use crate::editor::viewport::Viewport;

        let VerifiedStreamingCoarseFixture {
            _temp,
            service,
            replacement,
            imported,
            clip,
            identity,
            ..
        } = verified_streaming_coarse_fixture("event-detail-repaint", cx);

        let window = cx.add_window(|window, cx| {
            let mut view = EditorView::new(window, cx, service, Err("headless test".into()));
            view.receive(replacement);
            view.receive(imported);
            view.mode = EditorMode::Arrangement;
            // Keep the Arrangement overview open while zooming into the silent 0..512.
            view.viewport = Some(Viewport {
                start: 0,
                length: 20_000_000,
            });
            view.selected_clip = Some(clip);
            view.audio_detail.clip_view_open = true;
            view.audio_detail.event.source_view = false;
            view.sync_audio_navigation();
            view.store_event_camera(crate::editor::signed_frame_viewport::SignedFrameViewport {
                start: 0,
                length: 512,
            });
            view
        });
        let editor = window.root(cx).unwrap();
        let mut visual = gpui::VisualTestContext::from_window(window.into(), cx);
        visual.simulate_resize(gpui::size(gpui::px(1_280.0), gpui::px(800.0)));
        visual.run_until_parked();

        let event_bounds = visual
            .debug_bounds("audio-event-waveform-1")
            .expect("painted audio event waveform bounds");
        editor.read_with(&visual, |view, _| {
            assert!(
                view.timeline_caches
                    .waveform_detail_cache
                    .borrow()
                    .lookup_covering(identity, 0, 512)
                    .is_some(),
                "Audio Event Editor must schedule and cache a detail window covering 0..512"
            );
            let cache = view.audio_detail.waveform_geometry_cache.borrow();
            let last_paint = cache
                .painted_waveforms()
                .iter()
                .rev()
                .find(|sample| {
                    sample.bounds.origin.y >= event_bounds.origin.y - gpui::px(2.0)
                        && sample.bounds.bottom() <= event_bounds.bottom() + gpui::px(2.0)
                })
                .expect("painted audio event waveform sample");
            let span = last_paint.ordinates[0].1 - last_paint.ordinates[0].0;
            assert!(
                span < 1.0,
                "Audio Event Editor must repaint exact silent PCM in 0..512 instead of coarse bin 0 spike (span={span})"
            );
        });

        // The overview can prefetch the far end of this short file. Start with
        // a cold cache and keep the lane at the beginning, so only the event
        // can request the distant impulse.
        editor.update(&mut visual, |view, cx| {
            view.viewport = Some(Viewport::fit(512));
            *view.timeline_caches.waveform_detail_cache.borrow_mut() =
                WaveformDetailCache::default();
            cx.notify();
        });
        visual.run_until_parked();
        editor.update(&mut visual, |view, cx| {
            assert!(
                view.timeline_caches
                    .waveform_detail_cache
                    .borrow()
                    .lookup_covering(identity, 399_744, 400_256)
                    .is_none()
            );
            view.audio_detail
                .waveform_geometry_cache
                .borrow_mut()
                .clear_paint_samples();
            view.event_commit(hex_project::AudioEventEdit::Transform(
                hex_project::AudioEventTransform::Slide {
                    events: vec![1],
                    ticks: 399_744,
                },
            ));
            cx.notify();
        });
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(
                view.timeline_caches
                    .waveform_detail_cache
                    .borrow()
                    .lookup_covering(identity, 399_744, 400_256)
                    .is_some()
            );
            let cache = view.audio_detail.waveform_geometry_cache.borrow();
            let paint = cache
                .painted_waveforms()
                .iter()
                .rev()
                .find(|p| event_bounds.contains(&p.bounds.center()))
                .expect("shifted event");
            assert!(paint.ordinates[0].1 - paint.ordinates[0].0 > 1.);
        });
    }
}
