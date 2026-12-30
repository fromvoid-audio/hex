//! Prepare a validated project at a different sample rate using authored metadata.
//! No source files, playback caches, history, or output devices are opened here.
use crate::{
    Asset, AssetId, AudioClipContent, AudioClipTiming, AudioDomainClock, AudioEventFade,
    AudioViewPlacement, Clip, ClipFade, ContentWindow, GroupOutputMuteRange, Invalid, LoopRegion,
    Project, SessionAudioLoop, SessionCellContent, TempoMap, clip_alias, converted_frame_count,
    import_conversion_version,
};
use std::{collections::BTreeMap, sync::Arc};

/// How to resolve the project clock when applying settings. The saved
/// effective rate stays authoritative when opening or moving a project.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SampleRateMode {
    #[default]
    Fixed,
    FollowInterface,
}

impl Project {
    pub fn sample_rate_mode(&self) -> SampleRateMode {
        self.sample_rate_mode
    }

    /// Set the mode on a private candidate after resolving its effective rate.
    pub fn with_sample_rate_mode(mut self, mode: SampleRateMode) -> Self {
        self.sample_rate_mode = mode;
        self
    }

    /// Build a separate candidate in the current saved format. Musical positions
    /// retain their beats. Frame positions round to the nearest destination
    /// frame, with ties away from zero. Asset ends use the original source
    /// duration, so rate changes never compound rounded media lengths.
    /// Empty or unrepresentable intervals refuse without changing the source.
    /// The caller owns media preparation, history and publication.
    pub fn at_sample_rate(&self, sample_rate: u32) -> Result<Self, Invalid> {
        if sample_rate == self.sample_rate {
            return Ok(self.clone());
        }
        if self
            .tracks
            .iter()
            .any(|track| !track.gain_lane.spans.is_empty())
        {
            return Err(Invalid(
                "sample rate changes with recorded gain touch are unsupported",
            ));
        }
        let mut rate = RateChange {
            from: self.sample_rate,
            to: sample_rate,
            assets: &self.assets,
            converted: Default::default(),
            tempos: Default::default(),
        };
        let mut candidate = self.clone();
        candidate.tempo_map = rate.shared_tempo(&self.tempo_map)?;
        candidate.sample_rate = sample_rate;
        for locator in Arc::make_mut(&mut candidate.arrangement_locators) {
            locator.frame = rate.frame(locator.frame)?;
        }
        for asset in candidate.assets.values_mut() {
            asset.playback_frames =
                converted_frame_count(asset.source_frames, asset.source_sample_rate, sample_rate)?;
            asset.conversion_version =
                import_conversion_version(asset.source_sample_rate, sample_rate);
        }
        for track in &mut candidate.tracks {
            // Beat-only rows need no write, including to their shared clip vectors.
            if track.clips().is_empty()
                && track.group_output_mutes.is_empty()
                && track.frozen.is_none()
            {
                continue;
            }
            if !track.clips().is_empty() {
                for clip in &mut track.content.audio_clips {
                    rate.clip(clip, &candidate.tempo_map)?;
                }
            }
            for range in Arc::make_mut(&mut track.group_output_mutes) {
                *range = GroupOutputMuteRange::new(
                    rate.frame(range.start())?,
                    rate.frame(range.end())?,
                )?;
            }
            if let Some(frozen) = &mut track.frozen {
                let source_frames = candidate
                    .assets
                    .get(&frozen.asset)
                    .ok_or(Invalid("frozen track asset is missing"))?
                    .playback_frames();
                let start = rate.frame(frozen.start)?;
                let duration = rate
                    .media_frame(frozen.asset, frozen.duration)?
                    .min(source_frames);
                if duration == 0 || start.checked_add(duration).is_none() {
                    return Err(Invalid(
                        "frozen track render interval is invalid at target sample rate",
                    ));
                }
                frozen.start = start;
                frozen.duration = duration;
                frozen.source_frames = source_frames;
                frozen.validate(&candidate.assets)?;
            }
        }
        if let Some(first) = candidate
            .session
            .cells
            .iter()
            .position(|cell| matches!(cell.content, SessionCellContent::Audio(_)))
        {
            for cell in &mut candidate.session.cells[first..] {
                if let SessionCellContent::Audio(clip) = &mut cell.content {
                    if clip.complete {
                        rate.clip(clip.body_mut(), &candidate.tempo_map)?;
                        continue;
                    }
                    let asset = clip.asset();
                    clip.replace_window(
                        asset,
                        rate.media_frame(asset, clip.source_start())?
                            ..rate.media_frame(asset, clip.source_end())?,
                    )?;
                    if let Some(cycle) = clip.loop_range {
                        clip.loop_range = Some(SessionAudioLoop::new(
                            rate.media_frame(asset, cycle.start())?,
                            rate.media_frame(asset, cycle.end())?,
                        )?);
                    }
                }
            }
        }
        if candidate
            .aliases
            .sources
            .values()
            .any(|s| matches!(s, clip_alias::Content::Audio { .. }))
        {
            for source in Arc::make_mut(&mut candidate.aliases).sources.values_mut() {
                if let clip_alias::Content::Audio { asset, content } = source {
                    rate.content(*asset, content)?;
                }
            }
            // Rate conversion rebuilt the placement and registry payloads.
            Arc::clone(&candidate.aliases).validate_and_bind(&mut candidate)?;
        }
        if let Some(region) = candidate.loop_region {
            candidate.loop_region = Some(LoopRegion::new(
                rate.frame(region.start())?,
                rate.frame(region.end())?,
                region.enabled(),
            )?);
        }
        drop(rate);
        // Includes shared aliases, retained roots, routing and mixed occupancy.
        // Keep the private candidate's offline availability and shared metadata.
        candidate.validate_in_place()?;
        Ok(candidate)
    }
}

struct RateChange<'a> {
    from: u32,
    to: u32,
    assets: &'a BTreeMap<AssetId, Asset>,
    // The borrowed original project keeps every source allocation alive
    // throughout conversion. Asset identity also affects endpoint rounding.
    converted: std::collections::HashMap<(AssetId, *const AudioClipContent), ConvertedContent>,
    tempos: std::collections::HashMap<*const TempoMap, Arc<TempoMap>>,
}

struct ConvertedContent {
    origin: u64,
    payload: Arc<AudioClipContent>,
}

/// A group can still share one timeline with its retained roots even after
/// a split or move. Independently reordered events use the local clock.
fn group_origin(content: &AudioClipContent) -> Option<u64> {
    let events = content.events.as_ref()?;
    let mut origin = None;
    for event in &events.events {
        let root = events.retained_source(event.source)?;
        let start = root
            .clip
            .start()
            .checked_add(event.source_start)?
            .checked_sub(event.start)?;
        if origin.is_some_and(|previous| previous != start) {
            return None;
        }
        origin = Some(start);
    }
    origin
}

impl RateChange<'_> {
    fn frame(&self, frame: u64) -> Result<u64, Invalid> {
        self.relative_frame(0, frame)
    }

    // Project both endpoints in the same clock. Widen before adding so a
    // silent repeat period or exhausted finite read can extend past its root.
    fn relative_frame(&self, origin: u64, offset: u64) -> Result<u64, Invalid> {
        let project = |frame: u128| {
            (frame * u128::from(self.to) + u128::from(self.from / 2)) / u128::from(self.from)
        };
        let origin = u128::from(origin);
        u64::try_from(project(origin + u128::from(offset)) - project(origin))
            .map_err(|_| Invalid("position exceeds the target sample rate's frame range"))
    }

    fn tempo(&self, tempo: &TempoMap) -> Result<TempoMap, Invalid> {
        TempoMap::new(self.to, tempo.points().to_vec())
    }

    fn shared_tempo(&mut self, tempo: &Arc<TempoMap>) -> Result<Arc<TempoMap>, Invalid> {
        let key = Arc::as_ptr(tempo);
        if let Some(converted) = self.tempos.get(&key) {
            return Ok(Arc::clone(converted));
        }
        let converted = Arc::new(self.tempo(tempo)?);
        self.tempos
            .try_reserve(1)
            .map_err(|_| Invalid("could not reserve converted tempo maps"))?;
        self.tempos.insert(key, Arc::clone(&converted));
        Ok(converted)
    }

    fn media_frame(&self, asset: AssetId, frame: u64) -> Result<u64, Invalid> {
        let original = self
            .assets
            .get(&asset)
            .ok_or(Invalid("rate change media is missing"))?;
        if frame == original.playback_frames() {
            converted_frame_count(
                original.source_frames(),
                original.source_sample_rate(),
                self.to,
            )
        } else {
            self.frame(frame)
        }
    }

    fn media_interval(
        &self,
        asset: AssetId,
        offset: u64,
        length: u64,
    ) -> Result<(u64, u64), Invalid> {
        let end = offset
            .checked_add(length)
            .ok_or(Invalid("audio source end overflow"))?;
        let start = self.media_frame(asset, offset)?;
        Ok((start, span(start, self.media_frame(asset, end)?)?))
    }

    fn clip(&mut self, clip: &mut Clip, tempo: &TempoMap) -> Result<(), Invalid> {
        let old_end = clip
            .start
            .checked_add(clip.duration)
            .ok_or(Invalid("clip end overflow"))?;
        let old_start = clip.start;
        let start = self.frame(old_start)?;
        let end = self.frame(old_end)?;
        clip.start = start;
        clip.duration = span(start, end)?;
        let old_read = clip
            .source_offset
            .checked_add(clip.source_phase)
            .ok_or(Invalid("audio source phase overflow"))?;
        (clip.source_offset, clip.source_length) =
            self.media_interval(clip.asset, clip.source_offset, clip.source_length)?;
        clip.source_phase = self
            .media_frame(clip.asset, old_read)?
            .checked_sub(clip.source_offset)
            .ok_or(Invalid("audio source phase is reversed"))?;
        // Nearest-frame rounding can put the final read exactly at the
        // exclusive loop end. That instant is the next cycle's first sample.
        if clip.looping && clip.source_phase == clip.source_length {
            clip.source_phase = 0;
        }
        let Some(edit) = &mut clip.edit else {
            clip.fade = self.fade(
                clip.fade,
                clip.duration,
                i128::from(old_start) - i128::from(clip.fade.offset()),
            )?;
            return Ok(());
        };
        let edit = Arc::make_mut(edit);
        let fade_base = edit.linear_frame_fade_base(old_start);
        let domain = Arc::make_mut(&mut edit.domain);
        domain.source_phase = clip.source_phase;
        let group_start = self.content(clip.asset, &mut domain.content)?;
        if let Some(projection) = &mut domain.fade_projection {
            domain.fade = self.fade(domain.fade, 1, 0)?;
            projection.tempo = self.tempo(&projection.tempo)?;
        } else {
            let fade_base = fade_base.unwrap_or(i128::from(group_start));
            let fade_start = fade_base + i128::from(domain.fade_start);
            domain.fade = self.fade(
                domain.fade,
                1,
                fade_start - i128::from(domain.fade.offset()),
            )?;
            domain.fade_start =
                u64::try_from(self.signed_frame(fade_start) - self.signed_frame(fade_base))
                    .map_err(|_| Invalid("fade start exceeds the target frame range"))?;
            self.frame_view(edit, old_start, start, end, group_start)?;
        }
        if let AudioClipTiming::Frozen { tempo, .. } = &mut edit.timing {
            *tempo = self.shared_tempo(tempo)?;
        }
        if let Some(projection) = &mut edit.processing_projection {
            let projection = Arc::make_mut(projection);
            projection.tempo = self.shared_tempo(&projection.tempo)?;
            edit.retain_frame_bounds(start, end, tempo)?;
        }
        crate::audio_edit::project_clip(clip, tempo)?;
        Ok(())
    }

    fn frame_view(
        &self,
        edit: &mut crate::AudioClipEdit,
        old_start: u64,
        start: u64,
        end: u64,
        group_start: u64,
    ) -> Result<(), Invalid> {
        let origin = edit.view_start;
        let duration = end - start;
        if edit.placement.is_none() && edit.content_view.is_none() {
            // Unslipped splits share a processing root. Round each cut
            // on the timeline, then express it relative to that root.
            let root = self.signed_frame(i128::from(old_start) - i128::from(origin));
            let relative = |frame: u64| {
                u64::try_from(i128::from(frame) - root)
                    .map_err(|_| Invalid("projected audio crop exceeds the frame range"))
            };
            edit.view_start = relative(start)?;
            edit.view_end = relative(end)?.min(edit.domain.clock.length());
            edit.loop_range = edit
                .loop_range
                .map(|(ls, le)| {
                    Ok::<_, Invalid>((
                        self.relative_frame(group_start, ls)?,
                        self.relative_frame(group_start, le)?
                            .min(edit.domain.clock.length()),
                    ))
                })
                .transpose()?
                .filter(|&(ls, le)| ls < le && (ls, le) != (edit.view_start, edit.view_end));
            let readable = span(edit.view_start, edit.view_end)?;
            if readable < duration {
                // The media root can round one frame shorter than the
                // gate. Keep the gate with a finite read and silent tail.
                edit.placement = Some(AudioViewPlacement {
                    mode: crate::AudioViewMode::Once,
                    outer_length: AudioDomainClock::Frames(duration),
                    cycle_phase: 0,
                });
            }
            return Ok(());
        }

        let cycle_origin = group_start.checked_add(origin).ok_or(Invalid(
            "grouped audio cycle origin exceeds the frame range",
        ))?;
        let old_lead_in = edit.repeat_lead_in;
        edit.view_start = self.relative_frame(group_start, origin)?;
        edit.view_end = self.relative_frame(group_start, edit.view_end)?;
        edit.loop_range = edit
            .loop_range
            .map(|(ls, le)| {
                Ok::<_, Invalid>((
                    self.relative_frame(group_start, ls)?,
                    self.relative_frame(group_start, le)?
                        .min(edit.domain.clock.length()),
                ))
            })
            .transpose()?
            .filter(|&(ls, le)| ls < le && (ls, le) != (edit.view_start, edit.view_end));
        edit.repeat_lead_in = old_lead_in
            .map(|lead| {
                let old_play = origin
                    .checked_sub(lead)
                    .ok_or(Invalid("audio repeat lead-in precedes root"))?;
                let new_play = self.relative_frame(group_start, old_play)?;
                Ok::<_, Invalid>(edit.view_start.checked_sub(new_play).filter(|&n| n > 0))
            })
            .transpose()?
            .flatten();
        edit.repeat_period = edit
            .repeat_period
            .map(|period| self.relative_frame(cycle_origin, period))
            .transpose()?;
        let cycle = edit
            .repeat_period
            .unwrap_or(edit.view_end - edit.view_start);
        self.placement(&mut edit.placement, cycle_origin, cycle)?;
        if let Some(view) = &mut edit.content_view {
            self.directed_view(view, old_start, start, group_start)?;
            edit.sync_content_length()?;
        } else if let Some(placement) = &mut edit.placement {
            placement.outer_length = AudioDomainClock::Frames(duration);
        }
        Ok(())
    }

    fn directed_view(
        &self,
        view: &mut crate::AudioContentView,
        old_start: u64,
        start: u64,
        group_start: u64,
    ) -> Result<(), Invalid> {
        let base_length = view.base_length()?;
        let origin = view.base_view_start;
        u64::try_from(view.base_start_delta.unsigned_abs())
            .map_err(|_| Invalid("audio read displacement exceeds the frame range"))?;
        let base_frame = i128::from(old_start) + view.base_start_delta;
        // A split can subsequently be flipped on its own. Its base
        // displacement still tells us which edge originally led.
        let forward_offset = i128::from(view.window.start);
        let reverse_offset = i128::from(base_length - view.window.end);
        let reflected = match (
            view.base_start_delta == -forward_offset,
            view.base_start_delta == -reverse_offset,
        ) {
            (true, false) => false,
            (false, true) => true,
            _ => view.window.reversed,
        };
        view.base_view_start = self.relative_frame(group_start, origin)?;
        view.base_view_end = self.relative_frame(group_start, view.base_view_end)?;
        self.placement(
            &mut view.base_placement,
            group_start.checked_add(origin).ok_or(Invalid(
                "grouped audio cycle origin exceeds the frame range",
            ))?,
            view.base_view_end - view.base_view_start,
        )?;
        let base_start = self.signed_frame(base_frame);
        view.base_start_delta = base_start - i128::from(start);
        let projected_length = view.base_length()?;
        let boundary = |position| {
            if position == 0 {
                return 0;
            }
            if position == base_length {
                return projected_length;
            }
            let elapsed = if reflected {
                base_length - position
            } else {
                position
            };
            let elapsed = self.signed_frame(base_frame + i128::from(elapsed)) - base_start;
            let elapsed = elapsed.min(i128::from(projected_length)) as u64;
            if reflected {
                projected_length - elapsed
            } else {
                elapsed
            }
        };
        view.window = ContentWindow::new(
            boundary(view.window.start),
            boundary(view.window.end),
            view.window.reversed,
        )?;
        Ok(())
    }

    fn content(
        &mut self,
        asset: AssetId,
        content: &mut Arc<AudioClipContent>,
    ) -> Result<u64, Invalid> {
        let key = (asset, Arc::as_ptr(content));
        if let Some(converted) = self.converted.get(&key) {
            *content = Arc::clone(&converted.payload);
            return Ok(converted.origin);
        }
        let origin = if matches!(content.clock, AudioDomainClock::Frames(_)) {
            group_origin(content)
        } else {
            None
        };
        self.convert_content(asset, Arc::make_mut(content), origin)?;
        self.converted
            .try_reserve(1)
            .map_err(|_| Invalid("could not reserve converted audio sources"))?;
        let origin = origin.unwrap_or(0);
        self.converted.insert(
            key,
            ConvertedContent {
                origin,
                payload: Arc::clone(content),
            },
        );
        Ok(origin)
    }

    fn warp_markers(
        &self,
        asset: AssetId,
        markers: &mut [crate::WarpMarker],
    ) -> Result<(), Invalid> {
        for marker in markers {
            marker.source_frame = self.media_frame(asset, marker.source_frame)?;
        }
        Ok(())
    }

    fn convert_content(
        &mut self,
        asset: AssetId,
        content: &mut AudioClipContent,
        group_start: Option<u64>,
    ) -> Result<(), Invalid> {
        (content.source_offset, content.source_length) =
            self.media_interval(asset, content.source_offset, content.source_length)?;
        let grouped = content.grouped_gain_frames().is_some();
        for point in &mut content.source_gain {
            point.frame = if grouped {
                self.relative_frame(group_start.unwrap_or(0), point.frame)?
            } else {
                self.media_frame(asset, point.frame)?
            };
        }
        if let Some(warp) = &mut content.warp {
            self.warp_markers(asset, &mut warp.markers)?;
        }
        if let Some(events) = &mut content.events
            && !events.warp_sources.is_empty()
        {
            for source in &mut Arc::make_mut(events).warp_sources {
                self.warp_markers(asset, Arc::make_mut(&mut source.markers))?;
            }
        }
        if let AudioDomainClock::Frames(length) = &mut content.clock {
            let origin = group_start.unwrap_or(0);
            *length = self.relative_frame(origin, *length)?;
            if let Some(events) = &mut content.events {
                self.events(Arc::make_mut(events), origin, *length)?;
            }
        }
        Ok(())
    }

    fn events(
        &mut self,
        events: &mut crate::AudioEvents,
        origin: u64,
        length: u64,
    ) -> Result<(), Invalid> {
        // Event placement follows the group. Its read and fade follow the
        // retained root, even after an event has moved independently.
        for index in 0..events.events.len() {
            let source_origin = events
                .retained_source(events.events[index].source)
                .map_or(0, |root| root.clip.start());
            let event = &mut events.events[index];
            event.start = self.relative_frame(origin, event.start)?;
            event.end = self.relative_frame(origin, event.end)?;
            event.source_start = self.relative_frame(source_origin, event.source_start)?;
            event.fade = event
                .fade
                .map(|fade| fade.reproject(|frame| self.relative_frame(source_origin, frame)))
                .transpose()?;
        }
        for root in &mut events.sources {
            root.tempo = self.shared_tempo(&root.tempo)?;
            self.clip(&mut root.clip, &root.tempo)?;
        }
        for index in 0..events.events.len() {
            let limit = events
                .source_length(events.events[index].source, length)
                .ok_or(Invalid("retained audio event source is missing"))?;
            let event = &mut events.events[index];
            let end = event.fade.map_or(limit, |fade| {
                limit.min(fade.source_start() + fade.shape().span())
            });
            // Two independently rounded spans can disagree by one frame.
            // Preserve the onset and stop at the final readable sample.
            let available = end.saturating_sub(event.source_start);
            if available > 0 && event.length().checked_sub(available) == Some(1) {
                event.end -= 1;
            }
        }
        Ok(())
    }

    fn placement(
        &self,
        placement: &mut Option<AudioViewPlacement>,
        origin: u64,
        cycle: u64,
    ) -> Result<(), Invalid> {
        if let Some(placement) = placement
            && let AudioDomainClock::Frames(length) = &mut placement.outer_length
        {
            *length = self.frame(*length)?;
            placement.cycle_phase = self.relative_frame(origin, placement.cycle_phase)?;
            if placement.mode == crate::AudioViewMode::Repeat && placement.cycle_phase == cycle {
                placement.cycle_phase = 0;
            }
        }
        Ok(())
    }

    fn signed_frame(&self, frame: i128) -> i128 {
        let numerator = frame.abs() * i128::from(self.to) + i128::from(self.from / 2);
        frame.signum() * (numerator / i128::from(self.from))
    }

    fn fade(&self, fade: ClipFade, duration: u64, origin: i128) -> Result<ClipFade, Invalid> {
        let project = |frame| self.signed_frame(frame);
        let zero = project(origin);
        let relative = |frame| {
            u64::try_from(project(origin + i128::from(frame)) - zero)
                .map_err(|_| Invalid("fade exceeds the target sample rate's frame range"))
        };
        let shape = fade.with_offset(0, 1)?;
        let projected = AudioEventFade::new(0, shape)?.reproject(relative)?.shape();
        projected.with_offset(relative(fade.offset())?, duration)
    }
}

fn span(start: u64, end: u64) -> Result<u64, Invalid> {
    end.checked_sub(start)
        .filter(|span| *span > 0)
        .ok_or(Invalid(
            "sample rate change would collapse an audio interval",
        ))
}

#[cfg(test)]
mod silent_repeat_tests {
    use crate::{AudioViewProjection, AudioViewResizeOperation, Command, Created, Editor, Project};

    #[test]
    fn sample_rate_change_rescales_silent_repeat_period_and_retains_source() {
        let mut editor = Editor::new(Project::new(32_000).unwrap(), 8).unwrap();
        let Created::Imported { clip, asset, .. } = editor
            .execute(Command::from(crate::ClipCommand::ImportAudioTrack {
                name: "source".into(),
                path: "source.wav".into(),
                sample_rate: 32_000,
                frames: 8_000,
            }))
            .unwrap()
        else {
            panic!("audio fixture")
        };
        for operation in [
            AudioViewResizeOperation::RepeatOuterEnd {
                project_frame: 22_000,
            },
            AudioViewResizeOperation::CycleEnd {
                project_frame: 10_000,
            },
        ] {
            editor
                .execute(Command::from(crate::ClipCommand::ResizeAudioClipView {
                    clip,
                    operation,
                }))
                .unwrap();
        }
        let before = editor.project().snapshot();
        for (rate, span, period, outer) in [
            (16_000, 4_000, 5_000, 11_000),
            (48_000, 12_000, 15_000, 33_000),
        ] {
            let converted = editor.project().at_sample_rate(rate).unwrap();
            let clip = converted.clip(clip).unwrap();
            let edit = clip.audio_edit().unwrap();
            assert_eq!(edit.repeat_period, Some(period));
            assert_eq!(edit.view_end - edit.view_start, span);
            assert_eq!(clip.duration(), outer);
            assert_eq!(clip.asset(), asset);
            let projection = AudioViewProjection::new(clip, converted.tempo_map()).unwrap();
            assert!(projection.root_position_for_frame(span).unwrap().is_none());
            assert_eq!(projection.root_position_for_frame(period).unwrap(), Some(0));
        }
        assert_eq!(editor.project().snapshot(), before);
    }

    #[test]
    fn sample_rate_change_rescales_frozen_track_and_round_trips_snapshot() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(track) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "frozen".into(),
            }))
            .unwrap()
        else {
            panic!("track");
        };
        let Created::Asset(frozen_asset) = editor
            .execute(Command::from(crate::TrackCommand::FreezeTrack {
                track,
                path: "freeze/frozen.wav".into(),
                start: 24_000,
                duration: 48_000,
                frames: 48_000,
            }))
            .unwrap()
        else {
            panic!("frozen asset");
        };

        for (target_rate, expected_start, expected_frames) in [
            (96_000_u32, 48_000_u64, 96_000_u64),
            (24_000_u32, 12_000_u64, 24_000_u64),
        ] {
            let converted = editor.project().at_sample_rate(target_rate).unwrap();
            let frozen = converted
                .track(track)
                .unwrap()
                .frozen()
                .expect("frozen state preserved");
            assert_eq!(frozen.asset, frozen_asset);
            assert_eq!(frozen.start, expected_start);
            assert_eq!(frozen.duration, expected_frames);
            assert_eq!(frozen.source_frames, expected_frames);
            assert_eq!(
                converted.asset(frozen_asset).unwrap().playback_frames(),
                expected_frames
            );
            let reopened = Project::from_snapshot(converted.snapshot()).unwrap();
            assert_eq!(reopened, converted);
        }
    }

    #[test]
    fn sample_rate_downsampling_rejects_touching_group_output_mutes_and_round_trips_disjoint() {
        let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
        let Created::Track(child) = editor
            .execute(Command::from(crate::TrackCommand::AddTrack {
                name: "child".into(),
            }))
            .unwrap()
        else {
            panic!("child");
        };
        let Created::Track(group) = editor
            .execute(Command::from(crate::TrackCommand::GroupTracks {
                tracks: crate::TrackSelectionIds::new(&[child]).unwrap(),
                name: "group".into(),
            }))
            .unwrap()
        else {
            panic!("group");
        };

        let mut touching_fixture = editor.project().clone();
        let group_idx = touching_fixture
            .tracks
            .iter()
            .position(|t| t.id() == group)
            .unwrap();
        touching_fixture.tracks[group_idx].group_output_mutes = vec![
            crate::GroupOutputMuteRange::new(0, 10).unwrap(),
            crate::GroupOutputMuteRange::new(11, 20).unwrap(),
        ]
        .into();
        touching_fixture.validate_in_place().unwrap();
        assert!(
            touching_fixture.at_sample_rate(8_000).is_err(),
            "touching downsampled group output mute ranges must be rejected instead of producing an unopenable project"
        );

        let mut disjoint_fixture = editor.project().clone();
        disjoint_fixture.tracks[group_idx].group_output_mutes = vec![
            crate::GroupOutputMuteRange::new(0, 48).unwrap(),
            crate::GroupOutputMuteRange::new(96, 144).unwrap(),
        ]
        .into();
        let converted = disjoint_fixture.at_sample_rate(8_000).unwrap();
        let reopened = Project::from_snapshot(converted.snapshot()).unwrap();
        assert_eq!(reopened, converted);
    }
}
