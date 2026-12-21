//! Saved-state and projection invariant validation for `AudioClipEdit`.
use super::*;

impl AudioClipEdit {
    pub fn validate(
        &self,
        clip: &Clip,
        tempo: &TempoMap,
        asset_frames: u64,
    ) -> Result<(), Invalid> {
        let outer_fade = self.domain.fade_clock == AudioClipFadeClock::Outer;
        if let Some(period) = self.repeat_period
            && (self
                .view_end
                .checked_sub(self.view_start)
                .is_none_or(|span| period <= span)
                || !matches!(self.domain.clock, AudioDomainClock::Frames(_))
                || !matches!(self.timing, AudioClipTiming::Frames)
                || self.content_view.is_some()
                || self.processing_projection.is_some()
                || self.placement.is_none_or(|placement| {
                    placement.mode != AudioViewMode::Repeat
                        || period
                            .checked_sub(placement.cycle_phase)
                            .is_none_or(|first| {
                                first == 0 || first >= placement.outer_length.length()
                            })
                }))
        {
            return Err(Invalid("invalid silent audio repeat period"));
        }
        if let Some(view) = self.content_view {
            view.validate(self)?;
        }
        let domain = &self.domain;
        if let Some(projection) = &self.processing_projection
            && (self.live_musical_start().is_none()
                || !(-1..=1).contains(&self.placement_start_offset)
                || !(-1..=1).contains(&self.placement_end_offset)
                || projection.tempo.sample_rate() != tempo.sample_rate()
                || !(-2 * i128::from(u64::MAX)..=i128::from(u64::MAX))
                    .contains(&projection.origin_beat_raw))
        {
            return Err(Invalid("retained audio processing projection is invalid"));
        }
        if self.processing_projection.is_none()
            && (self.placement_start_offset != 0 || self.placement_end_offset != 0)
        {
            return Err(Invalid(
                "audio placement residual requires retained processing",
            ));
        }
        if let AudioClipTiming::Frozen {
            reference_start_raw,
            tempo: frozen,
        } = &self.timing
        {
            if domain.warp_enabled || frozen.sample_rate() != tempo.sample_rate() {
                return Err(Invalid(
                    "frozen audio needs warp off and the project sample rate",
                ));
            }
            audio_projection_frame(frozen, *reference_start_raw)?;
        }
        if domain
            .events
            .as_ref()
            .is_some_and(|events| !events.sources.is_empty())
            && (!matches!(domain.clock, AudioDomainClock::Frames(_))
                || !matches!(self.timing, AudioClipTiming::Frames)
                || domain.pitch_cents != 0
                || domain.warp_enabled
                || domain.looping
                || domain.source_phase != 0)
        {
            return Err(Invalid(
                "grouped audio retains independent processing roots; musical anchoring, pitch and source looping are unsupported",
            ));
        }
        if let Some(events) = &domain.events {
            events.validate(domain.clock.length())?;
            if events.events.len() > crate::MAX_AUDIO_EVENTS && self.sections(clip).is_none() {
                return Err(Invalid(
                    "large audio sequences require complete loop sections",
                ));
            }
        }
        if let Some(source) = domain.musical_event_source {
            let length = source.length.raw();
            if !matches!(domain.clock, AudioDomainClock::Beats(_))
                || self.content_view.is_some()
                || length == 0
                || source
                    .zero_in_destination
                    .checked_add(length)
                    .is_none_or(|end| end > domain.clock.length())
            {
                return Err(Invalid("invalid retained musical event source"));
            }
            let events = domain
                .events
                .as_ref()
                .filter(|events| events.sources.is_empty())
                .ok_or(Invalid("musical event source needs its event sequence"))?;
            for event in &events.events {
                if event
                    .source_start
                    .checked_add(event.length())
                    .is_none_or(|end| end > length)
                {
                    return Err(Invalid("audio event exceeds its retained source clock"));
                }
                if let Some(fade) = event.fade {
                    fade.validate(length, event.source_start, event.length())?;
                }
            }
        }
        let source_end = domain
            .source_offset
            .checked_add(domain.source_length)
            .ok_or(Invalid("audio domain source end overflow"))?;
        if domain.source_length == 0
            || source_end > asset_frames
            || (domain.looping && domain.source_phase >= domain.source_length)
            || (!domain.looping && domain.source_phase != 0)
        {
            return Err(Invalid("audio domain source interval or phase is invalid"));
        }
        if !(-4_800..=4_800).contains(&domain.pitch_cents) {
            return Err(Invalid("audio pitch must be within -4800..4800 cents"));
        }
        if self.view_start >= self.view_end || self.view_end > domain.clock.length() {
            return Err(Invalid("audio crop must be inside its retained domain"));
        }
        if let Some((loop_start, loop_end)) = self.loop_range
            && (loop_start >= loop_end
                || loop_end > domain.clock.length()
                || self
                    .placement
                    .is_some_and(|p| p.mode == AudioViewMode::Repeat))
        {
            return Err(Invalid("invalid retained audio loop range"));
        }
        if let Some(lead_in) = self.repeat_lead_in
            && (lead_in == 0
                || lead_in > self.view_start
                || self.repeat_period.is_some()
                || self.content_view.is_some()
                || self.placement.is_none_or(|placement| {
                    placement.mode != AudioViewMode::Repeat || placement.cycle_phase != 0
                }))
        {
            return Err(Invalid("invalid audio repeat play-start lead-in"));
        }
        if !outer_fade && domain.fade_start >= domain.clock.length() {
            return Err(Invalid("audio fade starts outside its domain"));
        }
        if matches!(domain.clock, AudioDomainClock::Beats(_))
            != self.reference_start_raw().is_some()
        {
            return Err(Invalid("audio clock and placement disagree"));
        }
        let gain_frames = domain.grouped_gain_frames().unwrap_or(asset_frames);
        if domain.source_gain.len() > MAX_AUDIO_POINTS
            || domain
                .source_gain
                .iter()
                .any(|point| point.frame > gain_frames || point.gain_q16 > MAX_SOURCE_GAIN)
            || domain
                .source_gain
                .windows(2)
                .any(|pair| pair[0].frame >= pair[1].frame)
        {
            return Err(Invalid(
                "source gain points must be bounded, sorted and within media",
            ));
        }
        if let Some(warp) = &domain.warp {
            if domain.warp_enabled && self.reference_start_raw().is_none() {
                return Err(Invalid("warp requires musical placement"));
            }
            warp.mode.validate()?;
            warp_projection::validate_warp_markers(
                &warp.markers,
                domain.source_offset,
                source_end,
            )?;
        }
        if domain.warp_enabled && domain.warp.is_none() {
            return Err(Invalid("active warp needs settings and markers"));
        }
        if let Some(events) = domain.events.as_ref()
            && !events.warp_sources.is_empty()
        {
            let warp = domain
                .warp
                .as_ref()
                .filter(|_| matches!(domain.clock, AudioDomainClock::Beats(_)))
                .ok_or(Invalid("event warp sources require a musical warp root"))?;
            for source in &events.warp_sources {
                warp_projection::validate_warp_markers(
                    &source.markers,
                    domain.source_offset,
                    source_end,
                )?;
                if source.markers.last() != warp.markers.last() {
                    return Err(Invalid(
                        "event warp sources must retain the original warp extent",
                    ));
                }
            }
        }
        let (_, length, view_start, view_end) = self.projected_domain(tempo)?;
        if !self.accepts_projected_extent(length, clip) {
            return Err(transform_domain_limit(tempo.sample_rate()));
        }
        if length > MAX_AUDIO_DOMAIN_FRAMES
            && self.is_plain_pitch_source(clip)
            && clip.source_length != asset_frames
        {
            return Err(Invalid("long pitch requires the complete audio source"));
        }
        if length > MAX_AUDIO_DOMAIN_FRAMES
            && self.is_streamed_repitch_root()
            && clip.source_length != asset_frames
        {
            return Err(Invalid("long repitch requires the complete audio source"));
        }
        if self.is_long_inactive_warp_root(length) && clip.source_length != asset_frames {
            return Err(Invalid(
                "long inactive warp requires the complete audio source",
            ));
        }
        if length == 0 || view_start >= view_end {
            return Err(EMPTY_DOMAIN_CROP);
        }
        if self.processing_projection.is_some()
            && self.placement.is_none()
            && view_end - view_start != clip.duration
        {
            return Err(Invalid(
                "retained audio processing crop differs from its exact placed sample span",
            ));
        }
        if clip.source_offset != domain.source_offset
            || clip.source_length != domain.source_length
            || clip.source_phase != domain.source_phase
            || clip.looping != domain.looping
        {
            return Err(Invalid(
                "audio source cache differs from its canonical domain",
            ));
        }
        let leading = self
            .placement
            .is_some_and(|placement| placement.mode.leading_ticks() != 0);
        if leading && (self.content_view.is_some() || self.placement_end_offset != 0) {
            return Err(Invalid(
                "leading musical one-shot cannot use directed reads or a terminal residual",
            ));
        }
        if self.processing_projection.is_some() && self.placement.is_some() {
            // For a leading one-shot only the gate follows the live clock.
            // Its terminal frame still comes from the translated retained map
            // and is validated by AudioViewProjection below.
            let start = self
                .live_musical_start()
                .ok_or(Invalid("retained outer audio needs musical placement"))?;
            let length = self
                .placement
                .ok_or(Invalid("audio placement missing"))?
                .outer_length
                .length();
            let end = start
                .raw()
                .checked_add(length)
                .ok_or(Invalid("audio outer end overflow"))?;
            if offset_frame(tempo.beat_to_frame(start)?, self.placement_start_offset)? != clip.start
                || (!leading
                    && offset_frame(
                        tempo.beat_to_frame(BeatTime::from_raw(end))?,
                        self.placement_end_offset,
                    )? != clip
                        .start
                        .checked_add(clip.duration)
                        .ok_or(Invalid("audio outer end overflow"))?)
            {
                return Err(Invalid(
                    "retained outer frame cache differs from musical endpoints",
                ));
            }
        }
        if self.content_view.is_some()
            || self.placement.is_some()
            || matches!(self.timing, AudioClipTiming::Frozen { .. })
        {
            AudioViewProjection::new(clip, tempo)?;
        } else if let Some(start) = self.live_musical_start() {
            let end = start
                .raw()
                .checked_add(self.view_end - self.view_start)
                .ok_or(Invalid("musical audio end overflow"))?;
            let start_frame =
                offset_frame(tempo.beat_to_frame(start)?, self.placement_start_offset)?;
            let end_frame = offset_frame(
                tempo.beat_to_frame(BeatTime::from_raw(end))?,
                self.placement_end_offset,
            )?;
            if clip.start != start_frame
                || clip.duration
                    != end_frame
                        .checked_sub(start_frame)
                        .ok_or(Invalid("musical audio frame span invalid"))?
            {
                return Err(Invalid(
                    "musical audio frame cache differs from beat endpoints",
                ));
            }
        } else if clip.duration != view_end - view_start {
            return Err(Invalid("audio crop duration differs from frame placement"));
        }
        if outer_fade {
            return outer_fade::validate_context(clip, self, tempo);
        }
        if matches!(domain.clock, AudioDomainClock::Beats(_)) != domain.fade_projection.is_some() {
            return Err(Invalid("audio fade projection and domain clock disagree"));
        }
        if let Some(projection) = &domain.fade_projection {
            if projection.tempo.sample_rate() != tempo.sample_rate()
                || projection.local_start_raw >= domain.clock.length()
                || projection.local_start_raw != domain.fade_start
            {
                return Err(Invalid("audio fade projection is invalid"));
            }
            audio_projection_frame(&projection.tempo, projection.origin_beat_raw)?;
        }
        Ok(())
    }
}
