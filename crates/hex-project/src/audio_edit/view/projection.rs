use super::*;

pub(super) struct ProjectionParts {
    pub clock: AudioDomainClock,
    pub view: std::ops::Range<u64>,
    pub start: i128,
    pub placement: Option<AudioViewPlacement>,
    pub displacement: i128,
    pub repeat_period: Option<u64>,
    pub lead_in: u64,
}

impl<'a> AudioViewProjection<'a> {
    pub fn new(clip: &'a Clip, tempo: &'a TempoMap) -> Result<Self, Invalid> {
        let value = Self::from_clip(clip, tempo)?;
        if clip.start != value.placed_frames.0
            || clip.duration != value.placed_frames.1 - value.placed_frames.0
        {
            return Err(Invalid("audio outer frame cache differs from placement"));
        }
        Ok(value)
    }

    /// Project an uncommitted frame-clock repeat period without changing the
    /// clip, project history or saved state. This is geometry only; callers
    /// must separately prepare and admit audio before exposing an edit.
    pub fn preview_frame_repeat_period(&self, period: u64) -> Result<Self, Invalid> {
        let placement = self
            .clip
            .audio_edit()
            .and_then(|edit| edit.placement)
            .filter(|placement| placement.mode == AudioViewMode::Repeat)
            .ok_or(Invalid("audio repeat preview requires a captured repeat"))?;
        if self.beat_clock || self.content.is_some() {
            return Err(Invalid(
                "audio repeat preview requires a forward frame-clock view",
            ));
        }
        let end = self
            .view_start
            .checked_add(self.audible)
            .ok_or(Invalid("audio repeat preview exceeds its root"))?;
        Self::from_parts_with_period(
            self.clip,
            self.tempo,
            ProjectionParts {
                clock: AudioDomainClock::Frames(self.domain_length),
                view: self.view_start..end,
                start: self.start,
                placement: Some(placement),
                displacement: self.displacement,
                repeat_period: Some(period),
                lead_in: 0,
            },
        )
    }

    pub(in super::super) fn from_clip(
        clip: &'a Clip,
        tempo: &'a TempoMap,
    ) -> Result<Self, Invalid> {
        let edit = clip.audio_edit();
        let retained_outer = edit
            .filter(|edit| edit.placement.is_some())
            .and_then(|edit| edit.processing_projection.as_ref().map(|p| (edit, p)));
        // Outer repeats and directed reads retain their entire old clock, not
        // just the first cycle. Translate its integer frames to the new onset;
        // destination tempo prefixes must never quantize internal seams again.
        let (tempo, reference_start_raw, displacement) =
            if let Some((edit, projection)) = retained_outer {
                let reference = edit.reference_for_processing_origin(projection.origin_beat_raw)?;
                let live = edit
                    .live_musical_start()
                    .ok_or(Invalid("retained outer audio needs musical placement"))?;
                let destination =
                    super::offset_frame(tempo.beat_to_frame(live)?, edit.placement_start_offset)?;
                let source = audio_projection_frame(&projection.tempo, reference)?;
                (
                    &*projection.tempo,
                    Some(reference),
                    i128::from(destination) - source,
                )
            } else {
                (
                    edit.map_or(tempo, |edit| edit.effective_tempo(tempo)),
                    edit.and_then(|edit| edit.reference_start_raw()),
                    edit.map_or(Ok(0), |edit| edit.destination_displacement(clip))?,
                )
            };
        let (clock, view_start, view_end, placement) = edit.map_or(
            (
                AudioDomainClock::Frames(clip.duration),
                0,
                clip.duration,
                None,
            ),
            |edit| {
                (
                    edit.domain.clock,
                    edit.view_start,
                    edit.view_end,
                    edit.placement,
                )
            },
        );
        if matches!(clock, AudioDomainClock::Beats(_)) != reference_start_raw.is_some() {
            return Err(Invalid("audio clock and placement disagree"));
        }
        if let Some(edit) = clip.audio_edit()
            && let Some(content) = edit.content_view
        {
            content.validate(edit)?;
            let current = reference_start_raw.unwrap_or(i128::from(clip.start));
            let base = current
                .checked_add(content.base_start_delta)
                .ok_or(Invalid("audio content base overflow"))?;
            // Use the same bounded signed context as musical projection. Frame
            // bases may be virtual and negative, but must leave room for the
            // retained u64 crop/phase arithmetic before applying displacement.
            if !(-2 * i128::from(u64::MAX)..=i128::from(u64::MAX)).contains(&base) {
                return Err(Invalid("audio content base exceeds bounded clock context"));
            }
            let beat = matches!(clock, AudioDomainClock::Beats(_));
            let base_frame = if beat {
                audio_projection_frame(tempo, base)?
            } else {
                base
            };
            // Base geometry may precede time zero after moving a trimmed clip.
            // A scalar virtual displacement keeps indexed base destinations
            // representable; processing roots retain their signed real origin.
            let shift = base_frame
                .checked_add(displacement)
                .and_then(|n| n.min(0).checked_neg())
                .ok_or(Invalid("audio virtual base displacement overflow"))?;
            let mut value = Self::from_parts(
                clip,
                tempo,
                clock,
                content.base_view_start..content.base_view_end,
                base,
                content.base_placement,
                displacement
                    .checked_add(shift)
                    .ok_or(Invalid("audio virtual base displacement overflow"))?,
            )?;
            let frame = |raw| -> Result<u64, Invalid> {
                let frame = if beat {
                    audio_projection_frame(tempo, raw)?
                } else {
                    raw
                };
                u64::try_from(
                    frame
                        .checked_add(displacement)
                        .ok_or(Invalid("audio content destination overflow"))?,
                )
                .map_err(|_| Invalid("audio content destination exceeds frame range"))
            };
            value.placed_frames = (
                frame(current)?,
                frame(
                    current
                        .checked_add(i128::from(content.window.length()?))
                        .ok_or(Invalid("audio content end overflow"))?,
                )?,
            );
            value.content = Some((content.window, current, displacement));
            return Ok(value);
        }
        Self::from_parts_with_period(
            clip,
            tempo,
            ProjectionParts {
                clock,
                view: view_start..view_end,
                start: reference_start_raw.unwrap_or(i128::from(clip.start)),
                placement,
                displacement,
                repeat_period: edit.and_then(|edit| edit.repeat_period),
                lead_in: edit.and_then(|edit| edit.repeat_lead_in).unwrap_or(0),
            },
        )
    }

    pub(super) fn from_parts(
        clip: &'a Clip,
        tempo: &'a TempoMap,
        clock: AudioDomainClock,
        view: std::ops::Range<u64>,
        start: i128,
        placement: Option<AudioViewPlacement>,
        displacement: i128,
    ) -> Result<Self, Invalid> {
        Self::from_parts_with_period(
            clip,
            tempo,
            ProjectionParts {
                clock,
                view,
                start,
                placement,
                displacement,
                repeat_period: None,
                lead_in: 0,
            },
        )
    }

    // Internal preparation for a future independent repeat period. No saved or
    // editable state supplies it until all playback and display consumers can
    // represent gaps; musical and directed gaps require their own contracts.
    pub(super) fn from_parts_with_period(
        clip: &'a Clip,
        tempo: &'a TempoMap,
        parts: ProjectionParts,
    ) -> Result<Self, Invalid> {
        let ProjectionParts {
            clock,
            view,
            start,
            placement,
            displacement,
            repeat_period,
            lead_in,
        } = parts;
        let (view_start, view_end) = (view.start, view.end);
        let audible = view_end
            .checked_sub(view_start)
            .filter(|n| *n > 0)
            .ok_or(Invalid("audio cycle must have positive length"))?;
        if view_end > clock.length() {
            return Err(Invalid("audio cycle exceeds retained root"));
        }
        let beat_clock = matches!(clock, AudioDomainClock::Beats(_));
        let cycle = repeat_period.unwrap_or(audible);
        if cycle < audible
            || (cycle != audible
                && (beat_clock
                    || placement.is_none_or(|p| p.mode != AudioViewMode::Repeat)
                    || clip.audio_edit().is_some_and(|edit| {
                        edit.content_view.is_some() || edit.processing_projection.is_some()
                    })))
        {
            return Err(Invalid("unsupported audio repeat period"));
        }
        if beat_clock {
            audio_projection_frame(tempo, start)?;
        }
        let (length, phase, mode) = if let Some(p) = placement {
            if matches!(p.outer_length, AudioDomainClock::Beats(_)) != beat_clock {
                return Err(Invalid("audio outer length must use its domain clock"));
            }
            (p.outer_length.length(), p.cycle_phase, p.mode)
        } else {
            (cycle, 0, AudioViewMode::Once)
        };
        if length == 0 || (mode == AudioViewMode::Repeat && phase >= cycle) {
            return Err(Invalid("audio outer length or cycle phase is invalid"));
        }
        if lead_in > 0
            && (mode != AudioViewMode::Repeat
                || phase != 0
                || cycle != audible
                || lead_in > view_start
                || clip
                    .audio_edit()
                    .is_some_and(|edit| edit.content_view.is_some()))
        {
            return Err(Invalid("invalid audio repeat play-start lead-in"));
        }
        let leading = mode.leading_ticks();
        if matches!(mode, AudioViewMode::OnceWithLead(_))
            && (!beat_clock || leading == 0 || leading >= length || phase >= cycle)
        {
            return Err(Invalid("invalid leading musical one-shot placement"));
        }
        let first_read = start + i128::from(leading);
        let end = start
            .checked_add(i128::from(length))
            .ok_or(Invalid("audio outer end overflow"))?;
        // Exhausted Once views retain an unwrapped cursor. Do not subtract
        // phase from cycle or form a physical in-root position in this branch.
        let exhausted = mode == AudioViewMode::Once && phase >= cycle;
        let first_end = first_read + i128::from(cycle) + i128::from(lead_in) - i128::from(phase);
        let first_pass = if lead_in > 0 {
            cycle
                .checked_add(lead_in)
                .ok_or(Invalid("audio repeat lead-in overflow"))?
        } else {
            cycle.saturating_sub(phase)
        };
        let mut count = if exhausted {
            0
        } else if mode == AudioViewMode::Repeat && cycle != audible {
            repeat_spans::AudibleRepeats::new(length, phase, cycle, audible)?.count()
        } else if mode == AudioViewMode::Repeat && length > first_pass {
            1 + (length - first_pass).div_ceil(cycle)
        } else {
            1
        };
        let frame = |position: i128| -> Result<u64, Invalid> {
            let reference = if beat_clock {
                audio_projection_frame(tempo, position)?
            } else {
                position
            };
            u64::try_from(
                reference
                    .checked_add(displacement)
                    .ok_or(Invalid("audio destination frame overflow"))?,
            )
            .map_err(|_| Invalid("audio destination exceeds project frame range"))
        };
        let (start_offset, end_offset) = clip.audio_edit().map_or((0, 0), |edit| {
            if edit.processing_projection.is_some()
                && (edit.placement.is_some() || placement.is_some())
            {
                // Both existing and first-time outer placements translate the
                // saved clock to the residual-adjusted onset.
                (0, 0)
            } else {
                (edit.placement_start_offset, edit.placement_end_offset)
            }
        });
        let outer_frames = (
            super::offset_frame(frame(start)?, start_offset)?,
            super::offset_frame(frame(end)?, end_offset)?,
        );
        if outer_frames.0 >= outer_frames.1 {
            return Err(Invalid("audio outer placement has no frames"));
        }
        if beat_clock && count > 1 && end_offset == 0 {
            let last_begin = i128::from(count - 2)
                .checked_mul(i128::from(cycle))
                .and_then(|offset| first_end.checked_add(offset))
                .ok_or(Invalid("audio last occurrence origin overflow"))?;
            // Frame-to-beat rounding can leave a sub-frame remainder beyond
            // complete repeats. It has no samples when its boundaries project
            // to the same frame. Do not remove a full cycle, a one-frame tail
            // or a retained terminal frame residual.
            if end - last_begin < i128::from(cycle) && frame(last_begin)? == outer_frames.1 {
                count -= 1;
            }
        }
        // A positive beat-clock intro can round to no samples. Preserve its
        // authored cursor while skipping that inaudible first occurrence.
        let mut first_index = 0;
        if beat_clock
            && count > 0
            && phase > 0
            && first_end <= end
            && frame(first_end)? == outer_frames.0
        {
            count -= 1;
            first_index = 1;
        }
        let value = Self {
            clip,
            tempo,
            beat_clock,
            domain_length: clock.length(),
            start,
            first_read,
            end,
            view_start,
            lead_in,
            cycle,
            audible,
            phase,
            count,
            first_index,
            outer_frames,
            placed_frames: outer_frames,
            content: None,
            first_boundary: (if beat_clock {
                audio_projection_frame(tempo, first_end)?
            } else {
                first_end
            })
            .checked_add(displacement)
            .ok_or(Invalid("audio boundary displacement overflow"))?,
            displacement,
        };
        // Reject an empty/oversized first projection at construction; indexed
        // later projections are checked separately across varying tempo maps.
        if count > 0 {
            value.occurrence(0)?;
        }
        Ok(value)
    }

    /// Clock used by the finite outer read, including retained tempo seams.
    pub fn placement_tempo(&self) -> &TempoMap {
        self.tempo
    }
    /// Current outer reference in that clock; destination translation is separate.
    pub fn placement_reference(&self) -> i128 {
        self.content.map_or(self.start, |(_, current, _)| current)
    }

    /// Current directed read window in the retained placement clock.
    pub fn content_window(&self) -> Option<crate::ContentWindow> {
        self.content.map(|(window, _, _)| window)
    }

    pub fn clip(&self) -> &'a Clip {
        self.clip
    }
    pub fn outer_frame_bounds(&self) -> (u64, u64) {
        self.placed_frames
    }
    /// Virtual base destination for a retained elapsed clock boundary. Only
    /// differences are source offsets; virtual displacement grants no placement.
    pub fn base_frame_at_elapsed(&self, elapsed: u64) -> Result<u64, Invalid> {
        u64::try_from(
            self.frame(
                self.start
                    .checked_add(i128::from(elapsed))
                    .ok_or(Invalid("audio base boundary overflow"))?,
            )?,
        )
        .map_err(|_| Invalid("audio base boundary exceeds frame range"))
    }
    /// Fractional virtual base destination, with 32 frame fraction bits. Map
    /// preparation retains source phase through musical reflection/tempo seams.
    pub fn base_frame_q32_at_elapsed(&self, elapsed: u64) -> Result<i128, Invalid> {
        let raw = self
            .start
            .checked_add(i128::from(elapsed))
            .ok_or(Invalid("audio fractional base overflow"))?;
        let frame = if self.beat_clock {
            audio_projection_frame_q32(self.tempo, raw)?
        } else {
            raw.checked_mul(1_i128 << 32)
                .ok_or(Invalid("audio fractional base overflow"))?
        };
        frame
            .checked_add(
                self.displacement
                    .checked_mul(1_i128 << 32)
                    .ok_or(Invalid("audio fractional displacement overflow"))?,
            )
            .ok_or(Invalid("audio fractional base overflow"))
    }
    /// Original finite base placement's reference, before directed reading.
    pub fn base_reference_start(&self) -> i128 {
        self.start
    }
    /// Elapsed destination clock at a project frame; the exact end is permitted.
    pub fn elapsed_at_frame(&self, frame: u64) -> Result<u64, Invalid> {
        u64::try_from(self.signed_elapsed_at_frame(frame)?)
            .map_err(|_| Invalid("audio content frame precedes placement"))
    }

    /// Unwrapped forward destination context before/inside/after this gate.
    /// Units are frames or raw beat ticks, following the same retained clock
    /// and exact endpoint identities as elapsed_at_frame. Negative values are
    /// technical crop/prefix context and do not grant negative placement.
    pub(in super::super) fn signed_elapsed_at_frame(&self, frame: u64) -> Result<i128, Invalid> {
        // A rounded frame endpoint can invert to one raw beat tick outside
        // its authored endpoint. Preserve the finite window's exact identity.
        if frame == self.placed_frames.0 {
            return Ok(0);
        }
        if frame == self.placed_frames.1 {
            return self.content.map_or_else(
                || Ok(self.end - self.start),
                |(window, _, _)| window.length().map(i128::from),
            );
        }
        let (_, start, displacement) = self.content.unwrap_or((
            crate::ContentWindow {
                start: 0,
                end: 1,
                reversed: false,
            },
            self.start,
            self.displacement,
        ));
        let raw = i128::from(frame)
            .checked_sub(displacement)
            .ok_or(Invalid("audio content inverse displacement overflow"))?;
        let position = if self.beat_clock {
            audio_projection_beat(self.tempo, raw)?
        } else {
            raw
        };
        position
            .checked_sub(start)
            .ok_or(Invalid("audio elapsed destination coordinate overflow"))
    }
    /// Project an elapsed destination clock boundary with the same live/frozen law.
    pub fn frame_at_elapsed(&self, elapsed: u64) -> Result<u64, Invalid> {
        u64::try_from(self.elapsed_frame_clock().frame(i128::from(elapsed))?)
            .map_err(|_| Invalid("audio content boundary exceeds frames"))
    }

    pub(super) fn elapsed_frame_clock(&self) -> ElapsedFrameClock<'a> {
        let (start, displacement) = self.content.map_or(
            (self.start, self.displacement),
            |(_, start, displacement)| (start, displacement),
        );
        ElapsedFrameClock {
            tempo: self.beat_clock.then_some(self.tempo),
            start,
            displacement,
        }
    }

    /// Fractional actual destination for an elapsed clip-clock boundary.
    pub fn frame_q32_at_elapsed(&self, elapsed: u64) -> Result<i128, Invalid> {
        let (_, start, displacement) = self.content.unwrap_or((
            crate::ContentWindow {
                start: 0,
                end: 1,
                reversed: false,
            },
            self.start,
            self.displacement,
        ));
        let raw = start
            .checked_add(i128::from(elapsed))
            .ok_or(Invalid("audio fractional destination overflow"))?;
        let frame = if self.beat_clock {
            audio_projection_frame_q32(self.tempo, raw)?
        } else {
            raw.checked_mul(1_i128 << 32)
                .ok_or(Invalid("audio fractional destination overflow"))?
        };
        frame
            .checked_add(
                displacement
                    .checked_mul(1_i128 << 32)
                    .ok_or(Invalid("audio fractional destination overflow"))?,
            )
            .ok_or(Invalid("audio fractional destination overflow"))
    }
    /// Historical signed boundary. It may precede the clip or time zero;
    /// callers must range-check before drawing, never clamp it to project zero.
    pub fn logical_first_boundary(&self) -> i128 {
        self.first_boundary
    }
    /// Internal repeat seams in audible elapsed order. Unlike base occurrence
    /// destinations, this includes finite read direction and retained trims.
    pub fn repeat_boundaries(&self) -> Result<Option<crate::RepeatBoundaryPlan>, Invalid> {
        Ok(self
            .retained_repeat_cycles()?
            .and_then(crate::RepeatCycles::seams))
    }
    pub(super) fn retained_repeat_cycles(&self) -> Result<Option<crate::RepeatCycles>, Invalid> {
        if self.cycle != self.audible {
            let length = u64::try_from(self.end - self.start)
                .map_err(|_| Invalid("audio repeat extent overflow"))?;
            return crate::ContentWindow::new(0, length, false)?
                .repeat_cycles(self.cycle - self.phase, self.cycle)
                .map(Some);
        }
        let edit = self.clip.audio_edit();
        let placement = edit.and_then(|edit| {
            edit.content_view
                .map_or(edit.placement, |v| v.base_placement)
        });
        if placement.is_none_or(|p| p.mode != AudioViewMode::Repeat) {
            return Ok(None);
        }
        let window = self.content.map_or_else(
            || {
                crate::ContentWindow::new(
                    0,
                    u64::try_from(self.end - self.start)
                        .map_err(|_| Invalid("audio repeat extent overflow"))?,
                    false,
                )
            },
            |(window, _, _)| Ok(window),
        )?;
        let first = if self.lead_in > 0 {
            self.cycle
                .checked_add(self.lead_in)
                .ok_or(Invalid("audio repeat lead-in overflow"))?
        } else {
            self.cycle
                .checked_sub(self.phase)
                .ok_or(Invalid("audio repeat phase exceeds cycle"))?
        };
        window.repeat_cycles(first, self.cycle).map(Some)
    }
    // An unwarped root loops in rendered source frames even when its retained
    // directed read is beat-anchored. Keep the read and destination clocks
    // distinct across tempo changes.
    pub(super) fn directed_frame_cycles(
        &self,
        window: crate::ContentWindow,
        period: u64,
        phase: u64,
    ) -> Result<ProjectedAudioCycles<'a>, Invalid> {
        let root = self.occurrence(0)?;
        let origin = i128::from(self.base_frame_at_elapsed(0)?) - i128::from(root.root_start);
        let root_frame = |elapsed| {
            u64::try_from(i128::from(self.base_frame_at_elapsed(elapsed)?) - origin)
                .map_err(|_| Invalid("audio repeat read exceeds its root"))
        };
        let source_window = crate::ContentWindow::new(
            root_frame(window.start)?,
            root_frame(window.end)?,
            window.reversed,
        )?;
        let first = period
            .checked_sub(phase)
            .ok_or(Invalid("invalid audio repeat phase"))?;
        let cycles = source_window.repeat_cycles(first, period)?;
        let base_frame = origin
            + i128::from(if window.reversed {
                source_window.end
            } else {
                source_window.start
            });
        Ok(ProjectedAudioCycles {
            cycles,
            clock: CycleClock::DirectedFrames {
                tempo: self.tempo,
                source_frame: base_frame - self.displacement,
                base_start: self.start,
                window,
                destination: self.elapsed_frame_clock(),
            },
        })
    }
    /// Whether the authored first partial cycle rounds to no samples. Current
    /// projections skip it without changing the cursor; storage uses this query
    /// to preserve the stricter validity contract of historical schemas.
    pub fn has_subframe_intro(&self) -> bool {
        self.first_index != 0
    }
    pub fn occurrence_count(&self) -> u64 {
        self.count
    }
    /// Period in the source clock, including any silent gap in a preview.
    pub fn repeat_period(&self) -> u64 {
        self.cycle
    }
    /// Whether this projection contains a silent interval in every repeat period.
    pub fn has_silent_repeat_gap(&self) -> bool {
        self.cycle != self.audible
    }
    /// Technical placement origin in the declared domain clock, even for
    /// silence. A retained occurrence may carry a separate processing origin.
    pub fn root_origin(&self) -> i128 {
        self.first_read + i128::from(self.lead_in)
            - i128::from(self.view_start)
            - i128::from(self.phase)
    }
    pub(super) fn frame(&self, position: i128) -> Result<i128, Invalid> {
        let frame = if self.beat_clock {
            audio_projection_frame(self.tempo, position)?
        } else {
            position
        };
        frame
            .checked_add(self.displacement)
            .ok_or(Invalid("audio occurrence displacement overflow"))
    }

    pub fn occurrence(&self, index: u64) -> Result<AudioViewOccurrence, Invalid> {
        if index >= self.count {
            return Err(Invalid("audio occurrence index exceeds placement"));
        }
        let source_index = index
            .checked_add(self.first_index)
            .ok_or(Invalid("audio occurrence index overflow"))?;
        let length = u64::try_from(self.end - self.first_read)
            .map_err(|_| Invalid("audio repeat window length overflow"))?;
        let (offset, elapsed_start, elapsed_end) = if self.lead_in > 0 {
            let first_pass = self
                .cycle
                .checked_add(self.lead_in)
                .ok_or(Invalid("audio repeat lead-in overflow"))?;
            if source_index == 0 {
                (0_i128, 0_u64, first_pass.min(length))
            } else {
                let repeat_index = source_index - 1;
                let elapsed_start = first_pass
                    .checked_add(
                        repeat_index
                            .checked_mul(self.cycle)
                            .ok_or(Invalid("audio occurrence elapsed overflow"))?,
                    )
                    .ok_or(Invalid("audio occurrence elapsed overflow"))?;
                if elapsed_start >= length {
                    return Err(Invalid("audio occurrence exceeds repeat window"));
                }
                let elapsed_end = elapsed_start
                    .checked_add(self.cycle)
                    .map_or(length, |end| end.min(length));
                let offset = i128::from(source_index)
                    .checked_mul(i128::from(self.cycle))
                    .ok_or(Invalid("audio occurrence origin overflow"))?;
                (offset, elapsed_start, elapsed_end)
            }
        } else {
            let spans =
                repeat_spans::AudibleRepeats::new(length, self.phase, self.cycle, self.audible)?;
            if source_index >= spans.count() {
                return Err(Invalid("audio occurrence exceeds repeat window"));
            }
            let span = spans
                .span(source_index)
                .ok_or(Invalid("audio occurrence exceeds repeat window"))?;
            let offset = i128::from(span.cycle_index)
                .checked_mul(i128::from(self.cycle))
                .ok_or(Invalid("audio occurrence origin overflow"))?;
            (offset, span.elapsed_start, span.elapsed_end)
        };
        let root_origin = self.root_origin() + offset;
        let begin = self.first_read + i128::from(elapsed_start);
        let end = self.first_read + i128::from(elapsed_end);
        let destination_start = u64::try_from(self.frame(begin)?)
            .map_err(|_| Invalid("audio occurrence precedes project"))?;
        let destination_end = u64::try_from(self.frame(end)?)
            .map_err(|_| Invalid("audio occurrence exceeds project frames"))?;
        if destination_start >= destination_end {
            return Err(Invalid("audio occurrence has no frames"));
        }
        if let Some(edit) = self.clip.audio_edit()
            && edit.processing_projection.is_some()
        {
            let source_origin = edit
                .processing_origin()?
                .checked_add(offset)
                .ok_or(Invalid("audio source occurrence origin overflow"))?;
            let source_tempo = edit.processing_tempo(self.tempo);
            let source_first = audio_projection_frame(source_tempo, source_origin)?;
            let source_frame = |position: i128| -> Result<u64, Invalid> {
                u64::try_from(
                    audio_projection_frame(source_tempo, source_origin + position)? - source_first,
                )
                .map_err(|_| Invalid("audio retained occurrence frame overflow"))
            };
            let root_start = source_frame(begin - root_origin)?;
            let root_end = source_frame(end - root_origin)?;
            let root_frame_length = source_frame(i128::from(self.domain_length))?;
            if root_start >= root_end
                || root_end > root_frame_length
                || root_frame_length > MAX_AUDIO_DOMAIN_FRAMES
            {
                return Err(Invalid(
                    "audio retained occurrence exceeds its processing root",
                ));
            }
            return Ok(AudioViewOccurrence {
                elapsed_start: u64::try_from(begin - self.start)
                    .map_err(|_| Invalid("audio occurrence elapsed overflow"))?,
                elapsed_end: u64::try_from(end - self.start)
                    .map_err(|_| Invalid("audio occurrence elapsed overflow"))?,
                root_origin: source_origin,
                root_frame_origin: source_first,
                root_frame_length,
                root_start,
                root_end,
                destination_start: if index == 0 && self.first_read == self.start {
                    self.outer_frames.0
                } else {
                    destination_start
                },
                destination_end: if end == self.end {
                    self.outer_frames.1
                } else {
                    destination_end
                },
            });
        }
        let root_frame_origin = self.frame(root_origin)?;
        let root_last = self.frame(
            root_origin
                .checked_add(i128::from(self.domain_length))
                .ok_or(Invalid("audio root end overflow"))?,
        )?;
        let root_frame_length = u64::try_from(root_last - root_frame_origin)
            .map_err(|_| Invalid("audio root frame span is invalid"))?;
        // Raw clips only project source coordinates, including when previewing
        // a split or a new loop. Only retained edits can require a PCM render.
        if root_frame_length == 0
            || (root_frame_length > MAX_AUDIO_DOMAIN_FRAMES
                && self.clip.audio_edit().is_some_and(|edit| {
                    !edit.accepts_projected_extent(root_frame_length, self.clip)
                }))
        {
            return Err(Invalid(
                "full audio root exceeds its frame limit or is empty",
            ));
        }
        let root_start = u64::try_from(i128::from(destination_start) - root_frame_origin)
            .map_err(|_| Invalid("audio occurrence starts outside root"))?;
        let root_end = u64::try_from(i128::from(destination_end) - root_frame_origin)
            .map_err(|_| Invalid("audio occurrence ends outside root"))?;
        if root_start >= root_end || root_end > root_frame_length {
            return Err(Invalid("audio occurrence crop exceeds root frames"));
        }
        Ok(AudioViewOccurrence {
            elapsed_start: u64::try_from(begin - self.start)
                .map_err(|_| Invalid("audio occurrence elapsed overflow"))?,
            elapsed_end: u64::try_from(end - self.start)
                .map_err(|_| Invalid("audio occurrence elapsed overflow"))?,
            root_origin,
            root_frame_origin,
            root_frame_length,
            root_start,
            root_end,
            destination_start,
            destination_end,
        })
    }

    /// Bind a legacy fade to the processing clock of a forward base occurrence.
    /// Use `DirectedFadeClock` for the corresponding destination and root samples
    /// when the clip has a directed view.
    pub fn legacy_fade_occurrence(
        &self,
        index: u64,
    ) -> Result<(AudioViewOccurrence, ProjectedAudioFade<'a>), Invalid> {
        let edit = self
            .clip
            .audio_edit()
            .filter(|edit| edit.domain.fade_clock == AudioClipFadeClock::LegacyRoot)
            .ok_or(Invalid("audio occurrence has no legacy fade"))?;
        let occurrence = self.occurrence(index)?;
        let tempo = edit.processing_tempo(self.tempo);
        let (first, origin) = if self.beat_clock {
            let origin = occurrence.root_origin;
            (audio_projection_frame(tempo, origin)?, origin)
        } else {
            (0, 0)
        };
        Ok((
            occurrence,
            ProjectedAudioFade {
                edit,
                tempo,
                first,
                origin,
                length: occurrence.root_frame_length,
            },
        ))
    }
}
