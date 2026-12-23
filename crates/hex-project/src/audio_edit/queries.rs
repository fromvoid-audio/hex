//! Reconstruction, capture, and domain/root projection queries for `AudioClipEdit`.
use super::*;

impl Clip {
    /// Preserve the original processing clock before a section transformation.
    pub(crate) fn freeze_processing(&mut self, tempo: &Arc<TempoMap>) -> Result<(), Invalid> {
        if let Some(edit) = &mut self.edit
            && edit.live_musical_start().is_some()
            && edit.processing_projection.is_none()
        {
            let origin_beat_raw = edit.projection_origin()?;
            Arc::make_mut(edit).processing_projection = Some(Arc::new(AudioProcessingProjection {
                tempo: Arc::clone(tempo),
                origin_beat_raw,
            }));
        }
        Ok(())
    }
}

impl AudioClipEdit {
    /// Reconstruct an exact V2 plain-pitch edit from a plain clip. This does not
    /// establish asset extent or source custody; normal project validation does.
    pub fn reconstruct_plain_pitch(clip: &Clip, cents: i16) -> Result<Self, Invalid> {
        if !clip.fade.is_neutral() {
            return Err(Invalid(
                "plain pitch reconstruction requires a neutral fade",
            ));
        }
        Self::reconstruct_faded_pitch(clip, cents)
    }

    /// Reconstruct the full-source frame-clock pitch and retained fade from a plain clip.
    pub fn reconstruct_faded_pitch(clip: &Clip, cents: i16) -> Result<Self, Invalid> {
        if clip.audio_edit().is_some() || cents == 0 || !(-4_800..=4_800).contains(&cents) {
            return Err(Invalid("invalid plain pitch reconstruction"));
        }
        let mut edit = Self::capture(clip);
        let domain = Arc::make_mut(&mut edit.domain);
        domain.pitch_cents = cents;
        domain.warp_resampler = WarpResampler::V2;
        let mut projected = clip.clone();
        projected.fade = ClipFade::neutral(clip.duration)?;
        if !edit.is_plain_pitch_capture(&projected) {
            return Err(Invalid(
                "plain pitch requires a complete neutral frame clip",
            ));
        }
        Ok(edit)
    }

    /// Exact V2 full-frame pitch and frame-clock fade captured from an unlooped clip.
    /// Callers must also establish that the clip covers the complete asset.
    pub fn is_plain_pitch_capture(&self, clip: &Clip) -> bool {
        self.placement.is_none()
            && self.domain.fade_clock == AudioClipFadeClock::LegacyRoot
            && self.is_plain_pitch_source(clip)
    }

    /// Number of output frames before the unwarped resampler reaches the
    /// source end. Match its rounded Q32 step, including the final partial step.
    pub fn unwarped_source_frames(&self) -> u64 {
        let scale = 1_u64 << 32;
        let rate = 2.0_f64.powf(f64::from(self.domain.pitch_cents) / 1200.0);
        let step = (rate * scale as f64).round() as u64;
        let frames =
            (u128::from(self.domain.source_length) << 32).div_ceil(u128::from(step.max(1)));
        u64::try_from(frames).unwrap_or(u64::MAX)
    }

    /// Exact full-asset pitch processing shape for source selection. The
    /// caller separately checks the asset and any destination-only fade slot.
    pub fn is_plain_pitch_source(&self, clip: &Clip) -> bool {
        let outer = self.domain.fade_clock == AudioClipFadeClock::Outer;
        if self.domain.pitch_cents == 0
            || clip.source_offset != 0
            || clip.source_length != clip.duration
            || clip.looping
            || clip.source_phase != 0
            || !clip.fade.is_neutral()
            || (!outer && self.domain.fade.validate_segment(clip.duration).is_err())
            || (outer && self.domain.fade.offset() != 0 && self.domain.fade_start != 0)
        {
            return false;
        }
        let mut expected = Self::capture(clip);
        let domain = Arc::make_mut(&mut expected.domain);
        domain.pitch_cents = self.domain.pitch_cents;
        domain.warp_resampler = WarpResampler::V2;
        domain.fade = self.domain.fade;
        if outer {
            domain.fade_clock = AudioClipFadeClock::Outer;
            domain.fade_start = self.domain.fade_start;
        }
        // A longer one-shot root with the original gate reads precisely the
        // same streamed frames. Extending that gate requires a prepared view.
        if self.placement.is_some() && self.domain.pitch_cents < 0 {
            let frames = self.unwarped_source_frames();
            domain.clock = AudioDomainClock::Frames(frames);
            expected.view_end = frames;
            expected.placement = Some(AudioViewPlacement {
                mode: AudioViewMode::Once,
                outer_length: AudioDomainClock::Frames(clip.duration),
                cycle_phase: 0,
            });
        }
        self == &expected
    }

    /// Whether this is exactly the reversal created from an unedited clip.
    /// Unlike the playback shape query, this proves that removing and then
    /// recreating the edit preserves every authored field.
    pub fn is_plain_reversed_capture(&self, clip: &Clip) -> bool {
        let Some((_, length)) = self.plain_reversed_source(clip) else {
            return false;
        };
        let Ok(window) = crate::ContentWindow::new(0, length, true) else {
            return false;
        };
        let mut expected = Self::capture(clip);
        expected.content_view = Some(AudioContentView {
            restore_plain: true,
            base_view_start: 0,
            base_view_end: length,
            base_placement: None,
            base_start_delta: 0,
            window,
            read_resampler: WarpResampler::default(),
        });
        self == &expected
    }

    /// Return the source offset and length of an unprocessed, full-frame
    /// reversal. This is a shape query only: callers still validate the clip
    /// and establish source availability and custody before reading it.
    pub fn plain_reversed_source(&self, clip: &Clip) -> Option<(u64, u64)> {
        let view = self.content_view?;
        let AudioDomainClock::Frames(length) = self.domain.clock else {
            return None;
        };
        (view.restore_plain
            && view.window.reversed
            && view.window.start == 0
            && view.window.end == length
            && view.base_view_start == 0
            && view.base_view_end == length
            && view.base_placement.is_none()
            && view.base_start_delta == 0
            && self.view_start == 0
            && self.view_end == length
            && self.placement.is_none()
            && self.processing_projection.is_none()
            && matches!(self.timing, AudioClipTiming::Frames)
            && self.placement_start_offset == 0
            && self.placement_end_offset == 0
            && clip.duration() == length
            && length <= self.domain.source_length
            && !self.domain.looping
            && self.domain.source_phase == 0
            && self.domain.pitch_cents == 0
            && !self.domain.warp_enabled
            && self.domain.warp.is_none()
            && self.domain.sample_bpm.is_none()
            && self.domain.events.is_none()
            && self.domain.musical_event_source.is_none()
            && self.domain.source_gain.is_empty()
            && match self.domain.fade_clock {
                AudioClipFadeClock::LegacyRoot => {
                    self.domain.fade.is_neutral() && self.domain.fade_start == 0
                }
                AudioClipFadeClock::Outer => {
                    self.domain.fade.offset() == 0 || self.domain.fade_start == 0
                }
            }
            && self.domain.fade_projection.is_none())
        .then_some((self.domain.source_offset, length))
    }

    pub fn processing_tempo<'a>(&'a self, current: &'a TempoMap) -> &'a TempoMap {
        self.processing_projection.as_ref().map_or_else(
            || self.effective_tempo(current),
            |projection| &projection.tempo,
        )
    }
    pub fn processing_origin(&self) -> Result<i128, Invalid> {
        self.processing_projection.as_ref().map_or_else(
            || self.projection_origin(),
            |projection| Ok(projection.origin_beat_raw),
        )
    }
    /// Retained loop brace `[loop_start, loop_end)` in `domain.clock` units.
    /// Active repeats use `view_start..view_end`; unlooped views retain an
    /// optional independent dimmed loop brace in `loop_range`.
    pub fn loop_bounds(&self) -> (u64, u64) {
        if self
            .placement
            .is_some_and(|placement| placement.mode == AudioViewMode::Repeat)
        {
            (self.view_start, self.view_end)
        } else {
            self.loop_range.unwrap_or((self.view_start, self.view_end))
        }
    }

    /// Clip-editor end marker position in `domain.clock` units. Unlooped clips
    /// end at `view_end`; looped clips display a single cycle aligned with
    /// `view_end` (`loop_end`).
    pub fn clip_end_position(&self) -> u64 {
        self.view_end
    }

    /// Whether this view's placement is currently repeating (falling back to
    /// the legacy `clip.looping()` flag when no placement exists).
    pub fn is_view_looping(&self, clip_looping: bool) -> bool {
        self.placement.map_or(clip_looping, |placement| {
            placement.mode == AudioViewMode::Repeat
        })
    }

    /// Recover the carrier reference from a processing origin without changing
    /// the retained crop, repeat phase or directed read base.
    pub(crate) fn reference_for_processing_origin(&self, origin: i128) -> Result<i128, Invalid> {
        let (delta, start, phase, lead_in) = self.content_view.map_or_else(
            || {
                (
                    0,
                    self.view_start,
                    self.placement.map_or(0, |p| p.cycle_phase),
                    self.repeat_lead_in.unwrap_or(0),
                )
            },
            |view| {
                (
                    view.base_start_delta,
                    view.base_view_start,
                    view.base_placement.map_or(0, |p| p.cycle_phase),
                    0,
                )
            },
        );
        let lead = self.placement.map_or(0, |p| p.mode.leading_ticks());
        origin
            .checked_sub(delta)
            .and_then(|origin| origin.checked_sub(i128::from(lead)))
            .and_then(|origin| origin.checked_add(i128::from(start)))
            .and_then(|origin| origin.checked_sub(i128::from(lead_in)))
            .and_then(|origin| origin.checked_add(i128::from(phase)))
            .ok_or(Invalid("audio frozen reference overflow"))
    }
    pub(crate) fn retain_frame_bounds(
        &mut self,
        start: u64,
        end: u64,
        tempo: &TempoMap,
    ) -> Result<(), Invalid> {
        let Some(beat) = self.live_musical_start() else {
            return Ok(());
        };
        if self.processing_projection.is_none() {
            return Err(Invalid("audio residual needs frozen processing"));
        }
        let length = self
            .placement
            .map_or(self.view_end - self.view_start, |p| p.outer_length.length());
        let beat_end = beat
            .raw()
            .checked_add(length)
            .ok_or(Invalid("audio placement beat end overflow"))?;
        let residual = |actual: u64, nominal: u64| -> Result<i8, Invalid> {
            let difference = i128::from(actual) - i128::from(nominal);
            if !(-1..=1).contains(&difference) {
                return Err(Invalid(
                    "audio structural placement exceeds one-sample rounding residual",
                ));
            }
            i8::try_from(difference).map_err(|_| Invalid("audio placement residual overflow"))
        };
        self.placement_start_offset = residual(start, tempo.beat_to_frame(beat)?)?;
        self.placement_end_offset = if self.placement.is_some_and(|p| p.mode.leading_ticks() > 0) {
            0
        } else {
            residual(end, tempo.beat_to_frame(BeatTime::from_raw(beat_end))?)?
        };
        Ok(())
    }
    /// Retain a structurally moved musical span, keeping `candidate` when its
    /// start and end both stay within the one-sample residual of their beats.
    /// Otherwise the span moves (never resizes) to the allowed start nearest the
    /// candidate: frame-shifted fragments carry one rounding step per edit, and
    /// a second step must not refuse the edit. Returns the start.
    pub(crate) fn retain_moved_frame_span(
        &mut self,
        candidate: u64,
        duration: u64,
        tempo: &TempoMap,
    ) -> Result<u64, Invalid> {
        let Some(beat) = self.live_musical_start() else {
            return Ok(candidate);
        };
        let length = self
            .placement
            .map_or(self.view_end - self.view_start, |p| p.outer_length.length());
        let beat_end = beat
            .raw()
            .checked_add(length)
            .ok_or(Invalid("audio placement beat end overflow"))?;
        let start = i128::from(tempo.beat_to_frame(beat)?);
        let end = i128::from(tempo.beat_to_frame(BeatTime::from_raw(beat_end))?);
        let duration_i = i128::from(duration);
        let low = (start - 1).max(end - duration_i - 1).max(0);
        let high = (start + 1).min(end - duration_i + 1);
        if low > high {
            return Err(Invalid(
                "audio structural placement exceeds one-sample rounding residual",
            ));
        }
        let placed = u64::try_from(i128::from(candidate).clamp(low, high))
            .map_err(|_| Invalid("audio placement frame overflow"))?;
        let placed_end = placed
            .checked_add(duration)
            .ok_or(Invalid("audio placement frame overflow"))?;
        self.retain_frame_bounds(placed, placed_end, tempo)?;
        Ok(placed)
    }
    pub fn projected_fade<'a>(
        &'a self,
        tempo: &'a TempoMap,
    ) -> Result<ProjectedAudioFade<'a>, Invalid> {
        self.domain.fade_clock.require_supported()?;
        let tempo = self.processing_tempo(tempo);
        let (first, length, _, _) = self.projected_domain(tempo)?;
        let origin = if self.reference_start_raw().is_some() {
            self.processing_origin()?
        } else {
            0
        };
        Ok(ProjectedAudioFade {
            edit: self,
            tempo,
            first,
            origin,
            length,
        })
    }
    pub(crate) fn capture(clip: &Clip) -> Self {
        Self {
            repeat_period: None,
            content_view: None,
            processing_projection: None,
            placement_start_offset: 0,
            placement_end_offset: 0,
            domain: Arc::new(AudioClipDomain {
                content: Arc::new(AudioClipContent {
                    events: None,
                    musical_event_source: None,
                    source_offset: clip.source_offset,
                    source_length: clip.source_length,
                    clock: AudioDomainClock::Frames(clip.duration),
                    pitch_cents: 0,
                    sample_bpm: None,
                    warp: None,
                    warp_enabled: false,
                    source_gain: Vec::new(),
                    warp_resampler: WarpResampler::default(),
                }),
                source_phase: clip.source_phase,
                looping: clip.looping,
                fade: clip.fade,
                fade_clock: AudioClipFadeClock::LegacyRoot,
                fade_start: 0,
                fade_projection: None,
            }),
            view_start: 0,
            view_end: clip.duration,
            loop_range: None,
            repeat_lead_in: None,
            timing: AudioClipTiming::Frames,
            placement: None,
        }
    }
    /// The original and its marker forks use this root's clock. A grouped
    /// source reads its retained finite output in frames, independently of
    /// the container length.
    pub fn event_source_clock(&self, source: u64) -> Result<AudioDomainClock, Invalid> {
        let events = self.domain.events.as_deref();
        if source == 0 || events.is_some_and(|events| events.warp_source(source).is_some()) {
            if events.is_some_and(|events| !events.sources.is_empty()) {
                return Err(Invalid("grouped audio requires a retained event source"));
            }
            return Ok(self
                .domain
                .musical_event_source
                .map_or(self.domain.clock, |source| {
                    AudioDomainClock::Beats(source.length)
                }));
        }
        if !matches!(self.domain.clock, AudioDomainClock::Frames(_)) {
            return Err(Invalid("grouped event sources require a frame clock"));
        }
        events
            .and_then(|events| events.source_length(source, self.domain.clock.length()))
            .map(AudioDomainClock::Frames)
            .ok_or(Invalid("audio event source is missing"))
    }
    /// Beat anchors for a read of the original musical source or a marker fork.
    pub fn event_warp_markers(&self, source: u64) -> Option<&[WarpMarker]> {
        if !self.domain.warp_enabled {
            return None;
        }
        if source == 0 {
            self.domain
                .warp
                .as_ref()
                .map(|warp| warp.markers.as_slice())
        } else {
            self.domain
                .events
                .as_ref()?
                .warp_source(source)
                .map(|warp| warp.markers.as_ref())
        }
    }
    /// Map an event's source-clock boundary to its processed source frame.
    pub fn event_source_frame_at(
        &self,
        source: u64,
        position: u64,
        tempo: &TempoMap,
    ) -> Result<u64, Invalid> {
        let clock = self.event_source_clock(source)?;
        if position > clock.length() {
            return Err(Invalid("audio event position exceeds its source"));
        }
        if source == 0 || matches!(clock, AudioDomainClock::Beats(_)) {
            if let Some(source) = self.domain.musical_event_source {
                let origin = self.processing_origin()? + i128::from(source.zero_in_destination);
                let tempo = self.processing_tempo(tempo);
                return u64::try_from(
                    audio_projection_frame(tempo, origin + i128::from(position))?
                        - audio_projection_frame(tempo, origin)?,
                )
                .map_err(|_| Invalid("audio event source projection overflow"));
            }
            self.root_frame_at(position, tempo)
        } else {
            Ok(position)
        }
    }
    /// Inverse source query; grouped PCM is already in finite output frames.
    pub fn event_source_position_at(
        &self,
        source: u64,
        frame: u64,
        tempo: &TempoMap,
    ) -> Result<u64, Invalid> {
        let clock = self.event_source_clock(source)?;
        if source == 0 || matches!(clock, AudioDomainClock::Beats(_)) {
            if let Some(source) = self.domain.musical_event_source {
                let origin = self.processing_origin()? + i128::from(source.zero_in_destination);
                let tempo = self.processing_tempo(tempo);
                let position = audio_projection_beat(
                    tempo,
                    audio_projection_frame(tempo, origin)? + i128::from(frame),
                )? - origin;
                return u64::try_from(position.clamp(0, i128::from(source.length.raw())))
                    .map_err(|_| Invalid("audio event source projection overflow"));
            }
            self.root_position_at(frame, tempo)
        } else {
            self.event_source_frame_at(source, frame, tempo)
        }
    }
    /// Project a signed authoring coordinate, including virtual space outside
    /// the retained destination. Only canonical edits can grow that extent.
    pub fn signed_root_frame_at(&self, position: i128, tempo: &TempoMap) -> Result<i128, Invalid> {
        match self.domain.clock {
            AudioDomainClock::Frames(_) => Ok(position),
            AudioDomainClock::Beats(_) => {
                let origin = self.processing_origin()?;
                let beat = origin
                    .checked_add(position)
                    .ok_or(Invalid("audio event beat overflow"))?;
                let tempo = self.processing_tempo(tempo);
                Ok(audio_projection_frame(tempo, beat)? - audio_projection_frame(tempo, origin)?)
            }
        }
    }

    /// Invert the signed authoring projection in the retained processing clock.
    pub fn signed_root_position_at(&self, frame: i128, tempo: &TempoMap) -> Result<i128, Invalid> {
        match self.domain.clock {
            AudioDomainClock::Frames(_) => Ok(frame),
            AudioDomainClock::Beats(_) => {
                let origin = self.processing_origin()?;
                let tempo = self.processing_tempo(tempo);
                let frame = audio_projection_frame(tempo, origin)?
                    .checked_add(frame)
                    .ok_or(Invalid("audio event frame overflow"))?;
                Ok(audio_projection_beat(tempo, frame)? - origin)
            }
        }
    }

    pub fn root_frame_at(&self, position: u64, tempo: &TempoMap) -> Result<u64, Invalid> {
        let tempo = self.processing_tempo(tempo);
        if position > self.domain.clock.length() {
            return Err(Invalid("audio event position exceeds its root"));
        }
        match self.domain.clock {
            AudioDomainClock::Frames(_) => Ok(position),
            AudioDomainClock::Beats(_) => {
                let origin = self.processing_origin()?;
                u64::try_from(
                    audio_projection_frame(tempo, origin + i128::from(position))?
                        - audio_projection_frame(tempo, origin)?,
                )
                .map_err(|_| Invalid("audio event frame projection overflow"))
            }
        }
    }
    pub fn root_position_at(&self, frame: u64, tempo: &TempoMap) -> Result<u64, Invalid> {
        let tempo = self.processing_tempo(tempo);
        let position = match self.domain.clock {
            AudioDomainClock::Frames(_) => frame,
            AudioDomainClock::Beats(_) => {
                let origin = self.processing_origin()?;
                u64::try_from(
                    audio_projection_beat(
                        tempo,
                        audio_projection_frame(tempo, origin)? + i128::from(frame),
                    )? - origin,
                )
                .map_err(|_| Invalid("audio event clock projection overflow"))?
            }
        };
        Ok(position.min(self.domain.clock.length()))
    }
    pub fn projection_origin(&self) -> Result<i128, Invalid> {
        let start = self
            .reference_start_raw()
            .ok_or(Invalid("audio domain has no musical projection"))?;
        if !(-2 * i128::from(u64::MAX)..=i128::from(u64::MAX)).contains(&start) {
            return Err(Invalid(
                "audio reference placement exceeds bounded beat range",
            ));
        }
        let (start, view_start, phase, lead_in) = if let Some(view) = self.content_view {
            (
                start
                    .checked_add(view.base_start_delta)
                    .ok_or(Invalid("audio base reference overflow"))?,
                view.base_view_start,
                view.base_placement.map_or(0, |p| p.cycle_phase),
                0,
            )
        } else {
            (
                start,
                self.view_start,
                self.placement.map_or(0, |p| p.cycle_phase),
                self.repeat_lead_in.unwrap_or(0),
            )
        };
        let lead = self.placement.map_or(0, |p| p.mode.leading_ticks());
        start
            .checked_add(i128::from(lead))
            .and_then(|origin| origin.checked_add(i128::from(lead_in)))
            .and_then(|origin| origin.checked_sub(i128::from(view_start)))
            .and_then(|origin| origin.checked_sub(i128::from(phase)))
            .ok_or(Invalid("audio projection origin overflow"))
    }
    pub fn projected_domain(&self, tempo: &TempoMap) -> Result<(i128, u64, u64, u64), Invalid> {
        let tempo = self.processing_tempo(tempo);
        match self.domain.clock {
            AudioDomainClock::Frames(length) => Ok((0, length, self.view_start, self.view_end)),
            AudioDomainClock::Beats(length) => {
                let origin = self.processing_origin()?;
                let first = audio_projection_frame(tempo, origin)?;
                let end = audio_projection_frame(tempo, origin + i128::from(length.raw()))?;
                let view_start =
                    audio_projection_frame(tempo, origin + i128::from(self.view_start))?;
                let view_end = audio_projection_frame(tempo, origin + i128::from(self.view_end))?;
                let positive = |frame: i128| {
                    u64::try_from(frame - first)
                        .map_err(|_| Invalid("audio projection has invalid frame span"))
                };
                Ok((
                    first,
                    positive(end)?,
                    positive(view_start)?,
                    positive(view_end)?,
                ))
            }
        }
    }
    /// The packed Arrangement reader requires a forward, one-shot frame root.
    pub(crate) fn plain_frame_event_root(&self) -> bool {
        self.frame_event_root_shape()
            && self
                .domain
                .events
                .as_ref()
                .is_some_and(|events| !events.sources.is_empty())
    }

    pub(crate) fn frame_event_root_shape(&self) -> bool {
        self.placement.is_none() && self.frame_event_content_shape()
    }

    pub(crate) fn frame_event_content_shape(&self) -> bool {
        matches!(self.domain.clock, AudioDomainClock::Frames(_))
            && matches!(self.timing, AudioClipTiming::Frames)
            && self.content_view.is_none()
            && self.processing_projection.is_none()
            && !self.domain.warp_enabled
            && !self.domain.looping
            && self.domain.pitch_cents == 0
            && (self.domain.source_gain.is_empty() || self.domain.grouped_gain_frames().is_some())
    }

    /// The full-source Re-Pitch root supported by bounded verified streaming.
    /// This is a shape check only: callers must validate complete asset extent,
    /// the projected map and actual file/page ownership independently.
    pub fn is_streamed_repitch_root(&self) -> bool {
        let domain = &self.domain;
        domain.source_offset == 0
            && domain.source_length > 0
            && domain.source_length <= MAX_SPARSE_AUDIO_TIMELINE_FRAMES
            && domain.source_phase == 0
            && !domain.looping
            && domain.fade.is_neutral()
            && domain.pitch_cents == 0
            && domain.source_gain.is_empty()
            && domain.events.is_none()
            && domain.warp_enabled
            && domain
                .warp
                .as_ref()
                .is_some_and(|warp| matches!(warp.mode, WarpMode::RePitch))
            && self.content_view.is_none()
            && self.placement.is_none()
    }

    /// Shape supported by bounded Tones/Texture source workers. This grants no
    /// resident expansion or file/page custody; consumers validate the exact map,
    /// source extent and rendering identity independently.
    pub fn is_streamed_granular_root(&self) -> bool {
        let domain = &self.domain;
        domain.source_length > 0
            && domain.source_length <= MAX_SPARSE_AUDIO_TIMELINE_FRAMES
            && domain.fade.is_neutral()
            && domain.events.is_none()
            && domain.musical_event_source.is_none()
            && domain.source_gain.len() <= MAX_AUDIO_POINTS
            && domain.warp_enabled
            && domain.warp.as_ref().is_some_and(|warp| {
                matches!(warp.mode, WarpMode::Tones { .. } | WarpMode::Texture { .. })
            })
            && self.content_view.is_none()
            && self.placement.is_none()
            && self.repeat_period.is_none()
    }

    /// A full-view inactive Warp edit whose audio can read directly from the
    /// original source at unity speed. The musical placement still owns the
    /// clip extent. Retained mode and markers participate only when enabled.
    /// Supply the projected domain length; a validated full-view clip has the
    /// same duration. Asset identity and full-file extent are checked separately.
    pub fn is_long_inactive_warp_root(&self, length: u64) -> bool {
        let domain = &self.domain;
        length > MAX_AUDIO_DOMAIN_FRAMES
            && length <= MAX_SPARSE_AUDIO_TIMELINE_FRAMES
            && !domain.warp_enabled
            && domain.warp.as_ref().is_some_and(|warp| {
                matches!(
                    warp.mode,
                    WarpMode::RePitch | WarpMode::Tones { .. } | WarpMode::Texture { .. }
                )
            })
            && matches!(domain.clock, AudioDomainClock::Beats(_))
            && matches!(self.timing, AudioClipTiming::Musical(_))
            && self.view_start == 0
            && self.view_end == domain.clock.length()
            && self.repeat_period.is_none()
            && self.placement.is_none()
            && self.content_view.is_none()
            && self.processing_projection.is_none()
            && domain.source_offset == 0
            && (1..=MAX_SPARSE_AUDIO_TIMELINE_FRAMES).contains(&domain.source_length)
            && domain.source_phase == 0
            && !domain.looping
            && domain.pitch_cents == 0
            && domain.events.is_none()
            && domain.musical_event_source.is_none()
            && domain.source_gain.is_empty()
            && domain.fade.is_neutral()
    }

    /// A long frame placement that can read the original media directly.
    /// No processing, independent period, or root envelope may be bypassed.
    pub fn is_long_direct_frame_view(&self) -> bool {
        self.domain.clock.length() > MAX_AUDIO_DOMAIN_FRAMES && self.is_direct_frame_view()
    }

    /// A raw cursor can play the intro once before wrapping to the loop.
    /// An independent repeat period or processing still needs a prepared root.
    pub fn is_direct_frame_view(&self) -> bool {
        let domain = &self.domain;
        self.has_direct_frame_source()
            // Once the cursor reaches the source end, silence needs no buffer.
            && self.placement.is_some_and(|p| {
                matches!(p.mode, AudioViewMode::Once | AudioViewMode::Repeat)
            })
            && domain.events.as_ref().is_none_or(|events| {
                domain.clock.length() <= MAX_AUDIO_DOMAIN_FRAMES
                    && events.original_frame_gain(domain.clock.length())
                        == Some(crate::ClipGain::UNITY)
            })
    }

    /// The native raw slot reads the clip's own offset and extent. Only
    /// bypass processing when they also describe the complete split root.
    /// Long roots can carry event fades, which the reader must apply separately.
    pub fn direct_frame_event_gain(&self, clip: &Clip) -> Option<crate::ClipGain> {
        let events = self.domain.events.as_ref()?;
        if self.placement.is_none()
            && self.view_start == 0
            && self.view_end == self.domain.clock.length()
            && self.view_end == clip.duration()
            && self.domain.source_offset == clip.source_offset()
            && self.domain.source_length == clip.source_length()
            && !clip.looping()
            && clip.source_phase() == 0
            && self.has_direct_frame_source()
        {
            events.contiguous_frame_gain(self.view_end, self.view_end > MAX_AUDIO_DOMAIN_FRAMES)
        } else {
            None
        }
    }

    fn has_direct_frame_source(&self) -> bool {
        let domain = &self.domain;
        matches!(domain.clock, AudioDomainClock::Frames(n)
            if n <= MAX_SPARSE_AUDIO_TIMELINE_FRAMES && n <= domain.source_length)
            && matches!(self.timing, AudioClipTiming::Frames)
            && self.repeat_period.is_none()
            && self.processing_projection.is_none()
            && self.content_view.is_none()
            && !domain.looping
            && domain.source_phase == 0
            && !domain.warp_enabled
            && domain.pitch_cents == 0
            && domain.source_gain.is_empty()
            && domain.musical_event_source.is_none()
            && (domain.fade.is_neutral() || domain.fade_clock == AudioClipFadeClock::Outer)
    }

    pub(crate) fn accepts_projected_extent(&self, length: u64, clip: &Clip) -> bool {
        if length <= MAX_AUDIO_DOMAIN_FRAMES {
            return true;
        }
        if self.sections(clip).is_some() {
            return true;
        }
        length <= MAX_SPARSE_AUDIO_TIMELINE_FRAMES
            && (self.direct_frame_event_gain(clip).is_some()
                || self.is_long_direct_frame_view()
                || self.is_plain_reversed_capture(clip)
                || (self.domain.fade_clock == AudioClipFadeClock::Outer
                    && self.plain_reversed_source(clip).is_some())
                || self.is_plain_pitch_source(clip)
                || self.is_streamed_repitch_root()
                || self.is_streamed_granular_root()
                || self.is_long_inactive_warp_root(length)
                || (self.plain_frame_event_root()
                    && self.domain.events.as_ref().is_some_and(|events| {
                        events
                            .events
                            .iter()
                            .try_fold(0u64, |n, event| {
                                n.checked_add(event.end.checked_sub(event.start)?)
                                    .filter(|n| *n <= MAX_AUDIO_DOMAIN_FRAMES)
                            })
                            .is_some()
                    })))
    }
}
