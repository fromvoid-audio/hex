use super::*;

/// Finite audio cycle plan and its signed frame projection. Signed endpoints
/// preserve partial gradients when a complete cycle would begin before zero.
pub struct ProjectedAudioCycles<'a> {
    pub(super) cycles: crate::RepeatCycles,
    pub(super) clock: CycleClock<'a>,
}

pub(super) enum CycleClock<'a> {
    Direct(ElapsedFrameClock<'a>),
    DirectedFrames {
        tempo: &'a TempoMap,
        source_frame: i128,
        base_start: i128,
        window: crate::ContentWindow,
        destination: ElapsedFrameClock<'a>,
    },
}

#[derive(Clone, Copy)]
pub(super) struct ElapsedFrameClock<'a> {
    pub(super) tempo: Option<&'a TempoMap>,
    pub(super) start: i128,
    pub(super) displacement: i128,
}

impl ElapsedFrameClock<'_> {
    pub(super) fn frame(self, elapsed: i128) -> Result<i128, Invalid> {
        let raw = self
            .start
            .checked_add(elapsed)
            .ok_or(Invalid("audio content boundary overflow"))?;
        let frame = self
            .tempo
            .map_or(Ok(raw), |tempo| audio_projection_frame(tempo, raw))?;
        frame
            .checked_add(self.displacement)
            .ok_or(Invalid("audio content boundary overflow"))
    }
}

impl ProjectedAudioCycles<'_> {
    pub fn cycles(&self) -> crate::RepeatCycles {
        self.cycles
    }

    pub fn frame_at_elapsed(&self, elapsed: i128) -> Result<i128, Invalid> {
        match self.clock {
            CycleClock::Direct(clock) => clock.frame(elapsed),
            CycleClock::DirectedFrames {
                tempo,
                source_frame,
                base_start,
                window,
                destination,
            } => {
                // Invert the same base beat clock that maps the retained
                // source read, then apply the actual destination clock.
                let read = if window.reversed {
                    elapsed
                        .checked_neg()
                        .ok_or(Invalid("audio repeat read overflow"))?
                } else {
                    elapsed
                };
                let frame = source_frame
                    .checked_add(read)
                    .ok_or(Invalid("audio repeat read overflow"))?;
                let beat = audio_projection_beat(tempo, frame)?;
                let base = beat - base_start;
                let local = if window.reversed {
                    i128::from(window.end) - base
                } else {
                    base - i128::from(window.start)
                };
                destination.frame(local)
            }
        }
    }
}

impl Clip {
    /// Cycle geometry and the matching destination clock for Arrangement paint.
    /// Retained placements use their saved projection. Source-level repeats
    /// use the legacy frame law or the authored warp endpoint and phase.
    pub fn repeat_cycles<'a>(
        &'a self,
        tempo: &'a TempoMap,
    ) -> Result<Option<ProjectedAudioCycles<'a>>, Invalid> {
        let edit = self.audio_edit();
        if edit.is_some_and(|edit| edit.placement.is_some() || edit.content_view.is_some()) {
            let projection = AudioViewProjection::new(self, tempo)?;
            if let Some(cycles) = projection.retained_repeat_cycles()? {
                return Ok(Some(ProjectedAudioCycles {
                    cycles,
                    clock: CycleClock::Direct(projection.elapsed_frame_clock()),
                }));
            }
            if edit.is_some_and(|edit| edit.placement.is_some()) {
                return Ok(None);
            }
            if let Some(edit) = edit.filter(|edit| {
                edit.domain.looping
                    && !edit.domain.warp_enabled
                    && matches!(edit.domain.clock, AudioDomainClock::Beats(_))
            }) && let Some(content) = edit.content_view
            {
                return projection
                    .directed_frame_cycles(
                        content.window,
                        self.source_length(),
                        self.source_phase(),
                    )
                    .map(Some);
            }
        }
        if !self.looping() {
            return Ok(None);
        }
        let (period, phase, start, length, clock) = match edit {
            Some(edit) if edit.domain.warp_enabled => {
                let period = edit
                    .domain
                    .warp
                    .as_ref()
                    .and_then(|warp| warp.markers.last())
                    .ok_or(Invalid("warp endpoint missing"))?
                    .beat
                    .raw();
                let projection = AudioViewProjection::new(self, tempo)?;
                (
                    period,
                    edit.domain.warp_phase_beat()?,
                    edit.view_start,
                    edit.view_end - edit.view_start,
                    projection.elapsed_frame_clock(),
                )
            }
            edit => {
                let start = edit.map_or(Ok(0), |edit| {
                    edit.projected_domain(tempo).map(|(_, _, start, _)| start)
                })?;
                (
                    self.source_length(),
                    self.source_phase(),
                    start,
                    self.duration(),
                    ElapsedFrameClock {
                        tempo: None,
                        start: i128::from(self.start()),
                        displacement: 0,
                    },
                )
            }
        };
        let first = period
            .checked_sub(phase)
            .filter(|first| *first > 0)
            .ok_or(Invalid("invalid audio repeat phase"))?;
        let window = if let Some(content) = edit.and_then(|edit| edit.content_view) {
            let edge = |offset| {
                content
                    .base_view_start
                    .checked_add(offset)
                    .ok_or(Invalid("audio repeat extent overflow"))
            };
            crate::ContentWindow::new(
                edge(content.window.start)?,
                edge(content.window.end)?,
                content.window.reversed,
            )?
        } else {
            let end = start
                .checked_add(length)
                .ok_or(Invalid("audio repeat extent overflow"))?;
            crate::ContentWindow::new(start, end, false)?
        };
        let cycles = window.repeat_cycles(first, period)?;
        Ok(Some(ProjectedAudioCycles {
            cycles,
            clock: CycleClock::Direct(clock),
        }))
    }
}
