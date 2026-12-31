//! Per-source stream-demand visitation and upcoming page prefetching.

use super::*;

impl SessionPlayback {
    pub(super) fn visit_stream_chunk_sources_with_history(
        &self,
        query: StreamChunkQuery<'_>,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
        history: ScalarOriginHistory<'_>,
    ) -> Result<StreamChunkWindow, Invalid> {
        let StreamChunkQuery {
            routes,
            pending_scene_follow,
            anchor,
            performance_frame,
            arrangement_frame,
            route_generation,
            loop_pass,
            playing,
            maximum_frames,
        } = query;
        let mut window = StreamChunkWindow {
            performance_frame,
            arrangement_frame,
            route_generation,
            frames: if playing { maximum_frames.min(256) } else { 0 },
        };
        if window.frames == 0 {
            return Ok(window);
        }
        let region = self.active_loop_region_at(arrangement_frame);
        if let Some(region) = region {
            (window.arrangement_frame, _) =
                render::normalize_loop_cursor(window.arrangement_frame, region, loop_pass)
                    .map_err(|error| Invalid(error.diagnostic_message()))?;
            let until = if window.arrangement_frame < region.start() {
                region.start() - window.arrangement_frame
            } else {
                region.end() - window.arrangement_frame
            };
            window.frames = window
                .frames
                .min(usize::try_from(until).unwrap_or(usize::MAX));
        }
        if let Some(next) = routes
            .iter()
            .filter_map(|route| route.pending)
            .filter(|pending| pending.frame > performance_frame)
            .map(|pending| pending.frame)
            .chain(
                pending_scene_follow
                    .filter(|follow| follow.trigger_frame > performance_frame)
                    .map(|follow| follow.trigger_frame),
            )
            .chain(self.clip_follow_window_end(routes, performance_frame, anchor))
            .min()
        {
            window.frames = window
                .frames
                .min(usize::try_from(next - performance_frame).unwrap_or(usize::MAX));
        }
        performance_frame
            .checked_add(window.frames as u64)
            .ok_or(Invalid("stream demand performance clock overflow"))?;
        window
            .arrangement_frame
            .checked_add(window.frames as u64)
            .ok_or(Invalid("stream demand arrangement clock overflow"))?;
        self.visit_audition_pages(&window, None, visit)?;
        let raw_audio = self
            .compensation
            .as_ref()
            .is_some_and(|runtime| runtime.graph.needs_upstream_frame_routing());
        for (index, route) in routes.iter().enumerate() {
            // The per-frame audio stage exits before reading either Arrangement
            // or Session pages when this retained track disables local content.
            if raw_audio
                && !self
                    .revision
                    .arrangement()
                    .tracks()
                    .get(index)
                    .ok_or(Invalid("stream demand track missing"))?
                    .audio_content_enabled()
            {
                continue;
            }
            let due_transition = if let Some(pending) = route
                .pending
                .filter(|pending| pending.frame <= performance_frame)
            {
                Some((pending.target, pending.beat, pending.note_chase))
            } else {
                pending_scene_follow
                    .filter(|follow| follow.trigger_frame <= performance_frame)
                    .and_then(|follow| {
                        let target = self.scene_follow_target_for_track(follow, route.id)?;
                        Some((target, follow.trigger_beat, follow.note_chase))
                    })
                    .or_else(|| {
                        self.track_clip_follow(route, performance_frame, anchor)
                            .filter(|start| start.frame == performance_frame)
                            .map(clip_follow::ClipFollowStart::route)
                    })
            };
            let owner = if let Some((target, beat, note_chase)) = due_transition {
                let next = self
                    .owner_for_target(target, beat, performance_frame, note_chase)
                    .map_err(|error| Invalid(error.diagnostic_message()))?;
                // The owner left at this frame fades out over the window.
                if let RouteOwner::SessionAudio { clip, launch_frame } = route.owner
                    && next != route.owner
                {
                    let fade = usize::try_from(self.audio_release_fade()).unwrap_or(usize::MAX);
                    self.visit_session_audio_demand(
                        clip,
                        launch_frame,
                        performance_frame,
                        window.frames.min(fade),
                        visit,
                    )?;
                }
                next
            } else {
                route.owner
            };
            if let Some(release) = route
                .audio_release
                .filter(|release| release.active_at(performance_frame))
            {
                let remaining =
                    usize::try_from(release.end_frame() - performance_frame).unwrap_or(usize::MAX);
                self.visit_session_audio_demand(
                    release.clip,
                    release.launch_frame,
                    performance_frame,
                    window.frames.min(remaining),
                    visit,
                )?;
            }
            match owner {
                RouteOwner::Arrangement => {
                    let track = self
                        .revision
                        .arrangement()
                        .tracks()
                        .get(index)
                        .ok_or(Invalid("stream demand track missing"))?;
                    if self.arrangement_track_demands_audio(index, track, raw_audio) {
                        track.visit_stream_demand(
                            window.arrangement_frame,
                            window.frames,
                            &mut |extent| visit(extent.into()),
                        )?;
                    }
                }
                RouteOwner::SessionAudio { clip, launch_frame } => {
                    self.visit_session_audio_demand(
                        clip,
                        launch_frame,
                        performance_frame,
                        window.frames,
                        visit,
                    )?;
                }
                RouteOwner::Session { .. } | RouteOwner::Silence => {}
            }
        }
        for binding in self
            .revision
            .scalar_automation
            .as_deref()
            .unwrap_or_default()
        {
            let delay = binding.arrival_frames;
            if delay == 0 {
                crate::stream_demand::visit_scalar_page_range(
                    &binding.request.source,
                    window.arrangement_frame,
                    window.frames,
                    &mut *visit,
                )?;
                continue;
            }
            let (owner, lead) = match history {
                ScalarOriginHistory::Current(owner) => (
                    Some(owner),
                    performance_frame
                        .checked_sub(owner.clocks.performance_frame)
                        .ok_or(Invalid("scalar origin frontier is after demand"))?,
                ),
                ScalarOriginHistory::Empty => (None, 0),
            };
            crate::scalar_automation::visit_origin_runs(
                window.frames,
                |offset| {
                    let position = lead
                        .checked_add(offset as u64)
                        .ok_or(Invalid("scalar origin offset overflow"))?;
                    let history = owner
                        .and_then(|owner| owner.compensation.as_ref())
                        .map(|compensation| &compensation.delays);
                    crate::compensation::CompensationRuntime::preview_stage_frame(
                        history,
                        delay,
                        position,
                        |source| {
                            if source >= lead {
                                return window
                                    .arrangement_frame
                                    .checked_add(source - lead)
                                    .map(Some)
                                    .ok_or(Invalid("scalar origin frame overflow"));
                            }
                            let owner =
                                owner.ok_or(Invalid("scalar projection owner is unavailable"))?;
                            let projected = owner
                                .clocks
                                .performance_frame
                                .checked_add(source)
                                .ok_or(Invalid("scalar origin performance overflow"))?;
                            Ok(Some(owner.project_stream_arrangement(projected)?.0))
                        },
                    )
                },
                |_, frame, len| {
                    crate::stream_demand::visit_scalar_page_range(
                        &binding.request.source,
                        frame,
                        len,
                        &mut *visit,
                    )
                },
            )?;
        }
        Ok(window)
    }

    /// Pages one streamed Session audio clip reads for `frames` frames from
    /// `performance_frame` on its launch clock. Resident and inactive clips
    /// demand nothing.
    fn visit_session_audio_demand(
        &self,
        clip: ClipId,
        launch_frame: u64,
        performance_frame: u64,
        frames: usize,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<(), Invalid> {
        let clip = self
            .revision
            .session()
            .audio_clip(clip)
            .ok_or(Invalid("stream demand clip missing"))?;
        self.visit_audio_pages(clip, launch_frame, performance_frame, frames, visit)
    }

    fn visit_audio_pages(
        &self,
        clip: &crate::PreparedSessionAudioClip,
        launch_frame: u64,
        performance_frame: u64,
        frames: usize,
        visit: &mut impl FnMut(StreamResourceExtent) -> Result<(), Invalid>,
    ) -> Result<(), Invalid> {
        if !clip.active {
            return Ok(());
        }
        let Some(elapsed) = performance_frame.checked_sub(launch_frame) else {
            return Ok(());
        };
        if let Some(placement) = &clip.placement {
            return placement.visit_pages(elapsed, frames, visit);
        }
        let PreparedAudioSource::Streamed(source) = clip.source() else {
            return Ok(());
        };
        if let Some(window) = clip.recorded_window(launch_frame) {
            return window.visit(
                &self.timing_view(),
                performance_frame..performance_frame.saturating_add(frames as u64),
                |range| {
                    crate::stream_demand::visit_page_range(
                        source,
                        range.start,
                        usize::try_from(range.end - range.start).map_err(|_| {
                            Invalid("recorded audio page range exceeds address space")
                        })?,
                        &mut |extent| visit(extent.into()),
                    )
                },
            );
        }
        let Some(start) = clip.source_frame(elapsed) else {
            return Ok(());
        };
        let count = frames.min(usize::try_from(clip.playback_end() - start).unwrap_or(usize::MAX));
        crate::stream_demand::visit_page_range(source, start, count, &mut |extent| {
            visit(extent.into())
        })?;
        // Later complete cycles demand the same pages. One suffix and one
        // cycle prefix cover the union, independent of block length or cycle
        // density.
        if let Some(range) = clip.loop_range {
            let rest = (frames - count)
                .min(usize::try_from(range.end() - range.start()).unwrap_or(usize::MAX));
            if rest > 0 {
                crate::stream_demand::visit_page_range(
                    source,
                    range.start(),
                    rest,
                    &mut |extent| visit(extent.into()),
                )?;
            }
        }
        Ok(())
    }

    /// Shared predicate matching [`Self::visit_stream_chunk_sources_with_history`]
    /// so timeline-horizon lookahead prefetches the exact set of Arrangement
    /// tracks whose streamed pages will be demanded.
    fn arrangement_track_demands_audio(
        &self,
        index: usize,
        track: &crate::Track,
        raw_audio: bool,
    ) -> bool {
        // Buffered/ordered paths read raw audio even when postmix is muted.
        let power_off_slot = self.tails.receiver_power_off_slots[index]
            .map(usize::from)
            .is_some_and(|slot| {
                self.tails.mutable_instruments[slot]
                    .as_ref()
                    .is_some_and(|tail| !tail.committed_is_quiescent())
            });
        let buffered = raw_audio
            || self.source_effects.has_chain(index)
            || power_off_slot
            || self.revision.source_routing().is_shared(index)
            || self
                .route_state
                .track_faders
                .get(index)
                .is_some_and(|fader| fader.active())
            || self
                .device_chains
                .get(index)
                .is_some_and(|chain| !chain.is_empty())
            || self
                .mutable_instruments
                .get(index)
                .and_then(Option::as_ref)
                .is_some_and(|runtime| !runtime.committed_is_quiescent())
            || !track.sends().is_empty()
            || track.has_gain_automation()
            || (self.telemetry.device_metering && track.instrument_id.is_some());
        buffered || track.requires_ordered_processing() || !track.source_mix().muted()
    }

    /// Bounded, zero-allocation timeline-horizon lookahead invoked after a
    /// playing block commits. Prefetches pages in strict chronological order
    /// across:
    /// - active Arrangement stems,
    /// - upcoming Arrangement clips entering within the lookahead horizon,
    /// - Arrangement loop wraps (`region.end() -> region.start()`),
    /// - clip-level loop wraps and reversed clips,
    /// - active and queued Session audio clips (including `clip.loop_range` wraps), and
    /// - streamed scalar automation lanes.
    pub(in super::super) fn prefetch_upcoming_stream_pages<P: crate::MediaPages + ?Sized>(
        &self,
        pages: &mut P,
    ) {
        if !self.clocks.playing {
            return;
        }
        let depth = pages.prefetch_lookahead_pages();
        if depth == 0 {
            return;
        }
        let horizon = (depth as u64).saturating_mul(crate::STREAM_PAGE_FRAMES as u64);
        if horizon == 0 {
            return;
        }
        let mut segments: [Option<(u64, u64)>; 2] = [None, None];
        let start = self.clocks.arrangement_frame;
        if let Some(region) = self.active_loop_region_at(start)
            && start < region.end()
        {
            let first_end = start.saturating_add(horizon).min(region.end());
            if first_end > start {
                segments[0] = Some((start, first_end));
            }
            let remaining = horizon.saturating_sub(first_end - start);
            if remaining > 0 {
                let wrap_start = region.start();
                let wrap_end = wrap_start.saturating_add(remaining).min(region.end());
                if wrap_end > wrap_start {
                    segments[1] = Some((wrap_start, wrap_end));
                }
            }
        } else {
            let end = start.saturating_add(horizon);
            if end > start {
                segments[0] = Some((start, end));
            }
        }

        let raw_audio = self
            .compensation
            .as_ref()
            .is_some_and(|runtime| runtime.graph.needs_upstream_frame_routing());
        let tracks = self.revision.arrangement().tracks();

        // Visit Segment 1 across all Arrangement tracks before Segment 2 so
        // pre-wrap pages always take priority over post-wrap pages. Bound total
        // span visits per callback so pathological micro-clip density stays
        // well inside the real-time deadline.
        let mut span_budget = 2048_usize;
        for (seg_start, seg_end) in segments.into_iter().flatten() {
            if span_budget == 0 {
                break;
            }
            for (index, route) in self.route_state.routes.iter().enumerate() {
                if span_budget == 0 {
                    break;
                }
                if !matches!(route.owner, RouteOwner::Arrangement) {
                    continue;
                }
                let Some(track) = tracks.get(index) else {
                    continue;
                };
                if !track.has_streamed_clips {
                    continue;
                }
                if raw_audio && !track.audio_content_enabled() {
                    continue;
                }
                if !self.arrangement_track_demands_audio(index, track, raw_audio) {
                    continue;
                }
                track.prefetch_stream_range(seg_start, seg_end, &mut span_budget, pages);
            }
        }

        let now = self.clocks.performance_frame;
        let prefetch_end = now.saturating_add(horizon);
        let mut prefetch_session = |clip, launch_frame: u64| {
            let start = launch_frame.max(now);
            let frames = usize::try_from(prefetch_end.saturating_sub(start)).unwrap_or(usize::MAX);
            if frames == 0 {
                return;
            }
            // Queued Session targets can also be MIDI.
            let Some(clip) = self.revision.session().audio_clip(clip) else {
                return;
            };
            // Speculation never admits a route or replaces exact demand at the cut.
            let _ = self.visit_audio_pages(clip, launch_frame, start, frames, &mut |extent| {
                if let crate::StreamResourceKey::Audio(source) = extent.source {
                    pages.prefetch_exact_page(source, extent.page_index);
                }
                Ok(())
            });
        };
        for (index, route) in self.route_state.routes.iter().enumerate() {
            if raw_audio
                && !tracks
                    .get(index)
                    .is_some_and(crate::Track::audio_content_enabled)
            {
                continue;
            }
            if let RouteOwner::SessionAudio { clip, launch_frame } = route.owner {
                prefetch_session(clip, launch_frame);
            }
            // A manual launch lives on its route until the quantized boundary.
            // Use the committed pending target so cancellation needs no cache invalidation.
            if let Some(PendingRoute {
                target: RouteTarget::Session(clip),
                frame,
                ..
            }) = route.pending
            {
                prefetch_session(clip, frame);
            }
            if let Some(start) = self
                .track_clip_follow(route, now, self.clocks.anchor)
                .filter(|start| start.frame < prefetch_end)
            {
                prefetch_session(start.target, start.frame);
            }
        }
        if let Some(follow) = self
            .route_state
            .pending_scene_follow
            .filter(|follow| follow.trigger_frame < prefetch_end)
            && let Some((cell_start, cell_end)) =
                self.revision.session().scene_cell_range(follow.next_scene)
        {
            for scene_position in cell_start..cell_end {
                let Some(cell_index) = self.revision.session().scene_cell_index(scene_position)
                else {
                    continue;
                };
                let Some((cell_track, content)) = self.revision.session().cell_route(cell_index)
                else {
                    continue;
                };
                let crate::PreparedSessionCellContent::Audio(clip) = content else {
                    continue;
                };
                if raw_audio {
                    // Dense scenes usually follow route order. Sparse or reordered
                    // cells must still match the stable track identity.
                    let routes = &self.route_state.routes;
                    let position = scene_position - cell_start;
                    let index = if routes
                        .get(position)
                        .is_some_and(|route| route.id == cell_track)
                    {
                        Some(position)
                    } else {
                        routes.iter().position(|route| route.id == cell_track)
                    };
                    if !index
                        .and_then(|i| tracks.get(i))
                        .is_some_and(crate::Track::audio_content_enabled)
                    {
                        continue;
                    }
                }
                prefetch_session(clip, follow.trigger_frame);
            }
        }

        let scalar_bindings = self
            .revision
            .scalar_automation
            .as_deref()
            .unwrap_or_default();
        if !scalar_bindings.is_empty() {
            let mut scalar_budget =
                (depth.min(2) as u64).saturating_mul(crate::STREAM_PAGE_FRAMES as u64);
            for (seg_start, seg_end) in segments.into_iter().flatten() {
                if scalar_budget == 0 {
                    break;
                }
                let seg_frames =
                    usize::try_from((seg_end - seg_start).min(scalar_budget)).unwrap_or(usize::MAX);
                if seg_frames == 0 {
                    continue;
                }
                for binding in scalar_bindings {
                    let _ = crate::stream_demand::visit_scalar_page_range(
                        &binding.request.source,
                        seg_start,
                        seg_frames,
                        |extent| {
                            if let crate::StreamResourceKey::Scalar(source) = extent.source {
                                pages.prefetch_scalar_page(source, extent.page_index);
                            }
                            Ok(())
                        },
                    );
                }
                scalar_budget = scalar_budget.saturating_sub(seg_frames as u64);
            }
        }
    }
}
