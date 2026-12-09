//! Musical anchoring, unanchoring, and frame-crop updates for `AudioClipEdit`.
use super::*;

impl AudioClipEdit {
    pub(crate) fn anchor(&mut self, clip_start: u64, tempo: &TempoMap) -> Result<(), Invalid> {
        self.anchor_at_reference(clip_start, i128::from(clip_start), tempo)
    }
    pub(crate) fn anchor_at_reference(
        &mut self,
        clip_start: u64,
        reference_start: i128,
        tempo: &TempoMap,
    ) -> Result<(), Invalid> {
        if self.live_musical_start().is_some() {
            return Ok(());
        }
        if matches!(self.timing, AudioClipTiming::Frozen { .. }) {
            self.timing = AudioClipTiming::Musical(tempo.frame_to_beat(clip_start)?);
            return Ok(());
        }
        let phase = self.placement.map_or(0, |p| p.cycle_phase);
        let lead_in = self.repeat_lead_in.unwrap_or(0);
        let origin_frame = if let Some(view) = self.content_view {
            reference_start
                .checked_add(view.base_start_delta)
                .and_then(|n| n.checked_sub(i128::from(view.base_view_start)))
                .and_then(|n| {
                    n.checked_sub(i128::from(view.base_placement.map_or(0, |p| p.cycle_phase)))
                })
                .ok_or(Invalid("audio content anchor origin overflow"))?
        } else {
            reference_start + i128::from(lead_in) - i128::from(self.view_start) - i128::from(phase)
        };
        let origin_beat = audio_projection_beat(tempo, origin_frame)?;
        let beat_at = |frame: u64| -> Result<u64, Invalid> {
            u64::try_from(
                audio_projection_beat(tempo, origin_frame + i128::from(frame))? - origin_beat,
            )
            .map_err(|_| Invalid("musical audio domain projection overflow"))
        };
        let length = beat_at(self.domain.clock.length())?;
        let start = beat_at(self.view_start)?;
        let end = beat_at(self.view_end)?;
        let loop_range = self
            .loop_range
            .map(|(ls, le)| Ok::<_, Invalid>((beat_at(ls)?, beat_at(le)?)))
            .transpose()?;
        let new_lead_in = self
            .repeat_lead_in
            .map(|lead| {
                let play_start_beat = beat_at(
                    self.view_start
                        .checked_sub(lead)
                        .ok_or(Invalid("audio repeat lead-in precedes root"))?,
                )?;
                start
                    .checked_sub(play_start_beat)
                    .filter(|n| *n > 0)
                    .ok_or(Invalid("audio repeat lead-in beat span invalid"))
            })
            .transpose()?;
        let (fade_start, author_origin, local_start) = if self.domain.fade_clock
            == AudioClipFadeClock::Outer
        {
            // The selected source and its cycle phase do not move an
            // already authored destination envelope.
            let first = i128::from(clip_start);
            let origin = audio_projection_beat(tempo, first)?;
            let author = audio_projection_beat(tempo, first + i128::from(self.domain.fade_start))?;
            let prefix = u64::try_from(author - origin)
                .map_err(|_| Invalid("outer fade prefix exceeds musical clock"))?;
            (prefix, author, 0)
        } else {
            let start = beat_at(self.domain.fade_start)?;
            (start, origin_beat + i128::from(start), start)
        };
        let events = self
            .domain
            .events
            .as_ref()
            .map(|events| events.reproject_to_beats(length, beat_at).map(Arc::new))
            .transpose()?;
        let placement = self
            .placement
            .map(|p| -> Result<_, Invalid> {
                let outer_start = audio_projection_beat(tempo, reference_start)?;
                let outer_end = audio_projection_beat(
                    tempo,
                    reference_start
                        .checked_add(i128::from(p.outer_length.length()))
                        .ok_or(Invalid("audio outer end overflow"))?,
                )?;
                Ok(AudioViewPlacement {
                    mode: p.mode,
                    outer_length: AudioDomainClock::Beats(BeatTime::from_raw(
                        u64::try_from(
                            outer_end
                                .checked_sub(outer_start)
                                .ok_or(Invalid("audio outer beat span invalid"))?,
                        )
                        .map_err(|_| Invalid("audio outer beat span overflow"))?,
                    )),
                    cycle_phase: if new_lead_in.is_some() {
                        0
                    } else {
                        u64::try_from(outer_start - origin_beat - i128::from(start)).map_err(
                            |_| Invalid("audio consumed offset is not representable in beats"),
                        )?
                    },
                })
            })
            .transpose()?;
        if let Some(mut view) = self.content_view {
            let base = reference_start
                .checked_add(view.base_start_delta)
                .ok_or(Invalid("audio content anchor overflow"))?;
            let base_beat = audio_projection_beat(tempo, base)?;
            let at = |elapsed: u64| -> Result<u64, Invalid> {
                u64::try_from(audio_projection_beat(tempo, base + i128::from(elapsed))? - base_beat)
                    .map_err(|_| Invalid("audio content beat conversion overflow"))
            };
            let new_start = beat_at(view.base_view_start)?;
            let new_end = beat_at(view.base_view_end)?;
            view.base_placement = view
                .base_placement
                .map(|p| -> Result<_, Invalid> {
                    Ok(AudioViewPlacement {
                        mode: p.mode,
                        outer_length: AudioDomainClock::Beats(BeatTime::from_raw(at(p
                            .outer_length
                            .length())?)),
                        cycle_phase: u64::try_from(base_beat - origin_beat - i128::from(new_start))
                            .map_err(|_| Invalid("audio content phase conversion overflow"))?,
                    })
                })
                .transpose()?;
            view.base_view_start = new_start;
            view.base_view_end = new_end;
            view.base_start_delta = base_beat - audio_projection_beat(tempo, reference_start)?;
            view.window = crate::ContentWindow::new(
                at(view.window.start)?,
                at(view.window.end)?,
                view.window.reversed,
            )?;
            self.content_view = Some(view);
        }
        let domain = Arc::make_mut(&mut self.domain);
        domain.clock = AudioDomainClock::Beats(BeatTime::from_raw(length));
        domain.events = events;
        domain.fade_start = fade_start;
        domain.fade_projection = Some(AudioFadeProjection {
            tempo: tempo.clone(),
            origin_beat_raw: author_origin,
            local_start_raw: local_start,
        });
        self.view_start = start;
        self.view_end = end;
        self.loop_range = loop_range.filter(|&range| range != (start, end));
        self.repeat_lead_in = new_lead_in;
        self.timing = AudioClipTiming::Musical(tempo.frame_to_beat(clip_start)?);
        self.placement = placement;
        self.sync_content_length()?;
        Ok(())
    }
    pub(crate) fn unanchor(&mut self, tempo: &TempoMap) -> Result<(), Invalid> {
        // Frozen beat processing is already frame-placed; do not flatten its
        // event/fade mapping into a different source program.
        if matches!(self.timing, AudioClipTiming::Frozen { .. }) {
            return Ok(());
        }
        if self.reference_start_raw().is_some()
            && (self.domain.events.is_some()
                || self.placement.is_some_and(|p| p.mode.leading_ticks() > 0))
        {
            if self.domain.warp_enabled {
                return Err(Invalid("disable warp before frame anchoring"));
            }
            // Frame placement need not flatten a beat-domain event program
            // or a finite read with its own silent gate.
            // Freeze its complete processing clock just as global tempo edits
            // do for unwarped clips, preserving moved sources and retained fades.
            let reference_start_raw =
                self.reference_for_processing_origin(self.processing_origin()?)?;
            let frozen = self
                .processing_projection
                .as_ref()
                .map_or_else(|| Arc::new(tempo.clone()), |p| Arc::clone(&p.tempo));
            self.timing = AudioClipTiming::Frozen {
                reference_start_raw,
                tempo: frozen,
            };
            self.processing_projection = None;
            self.placement_start_offset = 0;
            self.placement_end_offset = 0;
            return Ok(());
        }
        if self.reference_start_raw().is_some() && !self.domain.fade.is_neutral() {
            return Err(Invalid(
                "musical audio with a retained fade cannot switch to frame anchoring; clear the fade first",
            ));
        }
        if self.domain.warp_enabled {
            return Err(Invalid("disable warp before frame anchoring"));
        }
        let (origin_frame, length, start, end) = self.projected_domain(tempo)?;
        let loop_range = self
            .loop_range
            .map(|(ls, le)| {
                Ok::<_, Invalid>((
                    self.root_frame_at(ls, tempo)?,
                    self.root_frame_at(le, tempo)?,
                ))
            })
            .transpose()?;
        let new_lead_in = self
            .repeat_lead_in
            .map(|lead| {
                let play_start = self
                    .view_start
                    .checked_sub(lead)
                    .ok_or(Invalid("audio repeat lead-in precedes root"))?;
                let play_frame = self.root_frame_at(play_start, tempo)?;
                start
                    .checked_sub(play_frame)
                    .filter(|n| *n > 0)
                    .ok_or(Invalid("audio repeat lead-in frame span invalid"))
            })
            .transpose()?;
        let placement = self
            .placement
            .map(|p| -> Result<_, Invalid> {
                if let Some(musical_start) = self.live_musical_start() {
                    let first = tempo.beat_to_frame(musical_start)?;
                    let last = tempo.beat_to_frame(BeatTime::from_raw(
                        musical_start
                            .raw()
                            .checked_add(p.outer_length.length())
                            .ok_or(Invalid("audio outer end overflow"))?,
                    ))?;
                    Ok(AudioViewPlacement {
                        mode: p.mode,
                        outer_length: AudioDomainClock::Frames(last - first),
                        cycle_phase: if new_lead_in.is_some() {
                            0
                        } else {
                            u64::try_from(i128::from(first) - origin_frame - i128::from(start))
                                .map_err(|_| Invalid("audio phase frame span invalid"))?
                        },
                    })
                } else {
                    Ok(p)
                }
            })
            .transpose()?;
        if let Some(mut view) = self.content_view {
            let current = self
                .reference_start_raw()
                .ok_or(Invalid("audio musical reference missing"))?;
            let base = current
                .checked_add(view.base_start_delta)
                .ok_or(Invalid("audio content frame conversion overflow"))?;
            let base_frame = audio_projection_frame(tempo, base)?;
            let at = |elapsed: u64| -> Result<u64, Invalid> {
                u64::try_from(
                    audio_projection_frame(tempo, base + i128::from(elapsed))? - base_frame,
                )
                .map_err(|_| Invalid("audio content frame conversion overflow"))
            };
            let new_start = self.root_frame_at(view.base_view_start, tempo)?;
            let new_end = self.root_frame_at(view.base_view_end, tempo)?;
            view.base_placement = view
                .base_placement
                .map(|p| -> Result<_, Invalid> {
                    Ok(AudioViewPlacement {
                        mode: p.mode,
                        outer_length: AudioDomainClock::Frames(at(p.outer_length.length())?),
                        cycle_phase: u64::try_from(
                            base_frame - origin_frame - i128::from(new_start),
                        )
                        .map_err(|_| Invalid("audio content phase frame conversion overflow"))?,
                    })
                })
                .transpose()?;
            view.base_view_start = new_start;
            view.base_view_end = new_end;
            view.base_start_delta = base_frame - audio_projection_frame(tempo, current)?;
            view.window = crate::ContentWindow::new(
                at(view.window.start)?,
                at(view.window.end)?,
                view.window.reversed,
            )?;
            self.content_view = Some(view);
        }
        let domain = Arc::make_mut(&mut self.domain);
        domain.clock = AudioDomainClock::Frames(length);
        // Reanchoring is explicit. Preserve the visible fade endpoints in frames.
        domain.fade = ClipFade::new(
            length
                .checked_add(domain.fade.offset())
                .ok_or(Invalid("frame fade span overflow"))?,
            domain.fade.offset(),
            domain.fade.fade_in().min(length),
            domain.fade.fade_out().min(length),
        )?
        .with_shape(
            domain.fade.in_start(),
            domain.fade.out_end_offset(),
            domain.fade.in_curve(),
            domain.fade.out_curve(),
        )?
        .with_curve_positions(domain.fade.in_position(), domain.fade.out_position())?
        .with_endpoint_floors(domain.fade.in_floor(), domain.fade.out_floor())?
        .with_curve_laws(domain.fade.curve_laws());
        domain.fade_start = 0;
        domain.fade_projection = None;
        self.view_start = start;
        self.view_end = end;
        self.loop_range = loop_range.filter(|&range| range != (start, end));
        self.repeat_lead_in = new_lead_in;
        self.timing = AudioClipTiming::Frames;
        self.placement = placement;
        self.sync_content_length()?;
        Ok(())
    }
    pub(crate) fn crop_at_frame(
        &self,
        clip: &Clip,
        frame: u64,
        tempo: &TempoMap,
    ) -> Result<u64, Invalid> {
        if self.processing_projection.is_some() {
            let (_, _, view_start, _) = self.projected_domain(tempo)?;
            let root_frame =
                u64::try_from(i128::from(view_start) + i128::from(frame) - i128::from(clip.start))
                    .map_err(|_| Invalid("audio crop precedes retained processing root"))?;
            return self.root_position_at(root_frame, tempo);
        }
        match self.domain.clock {
            AudioDomainClock::Frames(_) => self
                .view_start
                .checked_add(
                    frame
                        .checked_sub(clip.start)
                        .ok_or(Invalid("audio crop precedes clip"))?,
                )
                .ok_or(Invalid("audio crop overflow")),
            AudioDomainClock::Beats(_) => u64::try_from(
                self.reference_beat_at_destination(clip, frame, tempo)?
                    - self.projection_origin()?,
            )
            .map_err(|_| Invalid("audio crop precedes its root")),
        }
    }
}
