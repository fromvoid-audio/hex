//! Audio, streamed-page, and resident-clip rendering for compiled tracks.

use super::{PreparedTrackMix, Track};
use crate::{
    Clip, Frame, Invalid, MediaPages, clip_index, loop_seam, midi_template, prepared_tempo,
    render_streamed_page_span_captured,
};

impl Track {
    /// Add only this track's finite Arrangement source to an existing mix buffer.
    /// `start_frame` anchors output[0]; transport is not changed. The range end is
    /// checked before any samples are added, so overflow leaves output untouched.
    pub fn render_additive(&self, start_frame: u64, output: &mut [Frame]) -> Result<(), Invalid> {
        if self.foreign_instrument.is_some() {
            return Err(Invalid("vst3 instrument render owner is unavailable"));
        }
        self.require_volume_timing(None)?;
        if self.has_gain_automation() {
            return Err(Invalid("automated track requires project rendering"));
        }
        if self.has_streamed_clips {
            return Err(Invalid("streamed clips require a media page provider"));
        }
        self.render_additive_with_midi_floor(start_frame, output, None, None)
    }

    pub(crate) fn require_volume_timing(
        &self,
        timing: Option<&dyn prepared_tempo::MidiTempoBreaks>,
    ) -> Result<(), Invalid> {
        if timing.is_none()
            && self
                .instrument
                .as_ref()
                .is_some_and(|i| i.volumes.is_some())
        {
            return Err(Invalid("clip volume requires project rendering timing"));
        }
        Ok(())
    }

    pub(crate) fn render_additive_with_midi_floor(
        &self,
        start_frame: u64,
        output: &mut [Frame],
        midi_onset_floor_exclusive: Option<u64>,
        timing: Option<&dyn prepared_tempo::MidiTempoBreaks>,
    ) -> Result<(), Invalid> {
        self.require_volume_timing(timing)?;
        let length = u64::try_from(output.len()).map_err(|_| Invalid("render length overflow"))?;
        let end_frame = start_frame
            .checked_add(length)
            .ok_or(Invalid("render range overflow"))?;
        if !self.source_mix.muted {
            self.render_unmuted_range(
                start_frame,
                end_frame,
                output,
                midi_onset_floor_exclusive,
                timing,
            )?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_additive_with_suppressions_and_pages(
        &self,
        start_frame: u64,
        performance_frame: u64,
        output: &mut [Frame],
        suppressions: &[midi_template::MidiOccurrenceSuppression],
        pages: Option<&mut (impl MediaPages + ?Sized)>,
        continuations: &[Option<hex_lattice::AnalyticContinuation>],
        timing: Option<&dyn prepared_tempo::MidiTempoBreaks>,
        interactive_onset_floor: Option<crate::midi_compile::InteractiveOnsetFloor>,
    ) -> Result<(), Invalid> {
        self.require_volume_timing(timing)?;
        let length = u64::try_from(output.len()).map_err(|_| Invalid("render length overflow"))?;
        let end_frame = start_frame
            .checked_add(length)
            .ok_or(Invalid("render range overflow"))?;
        if !self.source_mix.muted {
            if let Some(page_provider) = pages {
                self.render_audio_range_with_pages(start_frame, end_frame, output, page_provider);
            } else {
                self.render_audio_range(start_frame, end_frame, output);
            }
            self.render_instrument_range_with_suppressions(
                (start_frame, end_frame),
                output,
                None,
                performance_frame,
                suppressions,
                None,
                continuations,
                timing,
                interactive_onset_floor,
            )?;
        }
        Ok(())
    }

    pub(crate) fn render_additive_with_pages(
        &self,
        start_frame: u64,
        output: &mut [Frame],
        pages: &mut (impl MediaPages + ?Sized),
        timing: Option<&dyn prepared_tempo::MidiTempoBreaks>,
    ) -> Result<(), Invalid> {
        self.require_volume_timing(timing)?;
        let length = u64::try_from(output.len()).map_err(|_| Invalid("render length overflow"))?;
        let end_frame = start_frame
            .checked_add(length)
            .ok_or(Invalid("render range overflow"))?;
        if !self.source_mix.muted {
            self.render_unmuted_range_with_pages(
                start_frame,
                end_frame,
                output,
                None,
                pages,
                timing,
            )?;
        }
        Ok(())
    }

    pub(crate) fn render_audio_additive(
        &self,
        start_frame: u64,
        output: &mut [Frame],
    ) -> Result<(), Invalid> {
        let length = u64::try_from(output.len()).map_err(|_| Invalid("render length overflow"))?;
        let end_frame = start_frame
            .checked_add(length)
            .ok_or(Invalid("render range overflow"))?;
        self.render_audio_range(start_frame, end_frame, output);
        Ok(())
    }

    // The direct Main fast path taps each existing source addition once. It
    // does not regroup sources into a track buffer (which changes rounding).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_additive_captured<P: MediaPages + ?Sized>(
        &self,
        start_frame: u64,
        performance_frame: u64,
        output: &mut [Frame],
        suppressions: &[midi_template::MidiOccurrenceSuppression],
        pages: Option<&mut P>,
        capture: &mut [Frame],
        continuations: &[Option<hex_lattice::AnalyticContinuation>],
        timing: Option<&dyn prepared_tempo::MidiTempoBreaks>,
        loop_fade: Option<loop_seam::LoopEndFade>,
        interactive_onset_floor: Option<crate::midi_compile::InteractiveOnsetFloor>,
    ) -> Result<(), Invalid> {
        self.require_volume_timing(timing)?;
        let end_frame = start_frame
            .checked_add(
                u64::try_from(output.len()).map_err(|_| Invalid("render length overflow"))?,
            )
            .ok_or(Invalid("render range overflow"))?;
        if capture.len() != output.len() {
            return Err(Invalid("capture length mismatch"));
        }
        if !self.source_mix.muted {
            if let Some(fade) = loop_fade.filter(|fade| fade.intersects(start_frame, output.len()))
            {
                if output.len() > 256 {
                    return Err(Invalid("captured source range exceeds render chunk"));
                }
                let mut audio = [[0.0; 2]; 256];
                let mut audio_capture = [[0.0; 2]; 256];
                let count = output.len();
                self.render_audio_range_captured(
                    start_frame,
                    end_frame,
                    &mut audio[..count],
                    pages,
                    Some(&mut audio_capture[..count]),
                );
                fade.apply(start_frame, &mut audio[..count]);
                fade.apply(start_frame, &mut audio_capture[..count]);
                for ((out, captured), (sample, tap)) in output
                    .iter_mut()
                    .zip(capture.iter_mut())
                    .zip(audio.iter().zip(audio_capture.iter()))
                {
                    out[0] += sample[0];
                    out[1] += sample[1];
                    captured[0] += tap[0];
                    captured[1] += tap[1];
                }
            } else {
                self.render_audio_range_captured(
                    start_frame,
                    end_frame,
                    output,
                    pages,
                    Some(capture),
                );
            }
            self.render_instrument_range_with_suppressions(
                (start_frame, end_frame),
                output,
                None,
                performance_frame,
                suppressions,
                Some(capture),
                continuations,
                timing,
                interactive_onset_floor,
            )?;
        }
        Ok(())
    }

    pub(crate) fn render_audio_additive_with_pages(
        &self,
        start_frame: u64,
        output: &mut [Frame],
        pages: &mut (impl MediaPages + ?Sized),
    ) -> Result<(), Invalid> {
        let length = u64::try_from(output.len()).map_err(|_| Invalid("render length overflow"))?;
        let end_frame = start_frame
            .checked_add(length)
            .ok_or(Invalid("render range overflow"))?;
        self.render_audio_range_with_pages(start_frame, end_frame, output, pages);
        Ok(())
    }

    pub(crate) fn render_raw_audio<P: MediaPages + ?Sized>(
        &self,
        start: u64,
        output: &mut [Frame],
        pages: Option<&mut P>,
    ) -> Result<(), Invalid> {
        self.render_raw_audio_excluding(start, output, pages, [None; 2])
    }

    /// Pure precondition check matching [`Self::try_render_raw_audio_overwrite`],
    /// allowing wide offline wave batches to verify eligibility before mutating
    /// compensation delay lines.
    pub(crate) fn can_render_raw_audio_overwrite(&self, start: u64, len: usize) -> bool {
        if !self.audio_content_enabled() || self.clips.len() != 1 {
            return false;
        }
        let Some(end) = start.checked_add(len as u64) else {
            return false;
        };
        let clip = &self.clips[0];
        if clip.is_streamed() || clip.start > start || clip.end < end {
            return false;
        }
        let metadata = clip.metadata.as_deref();
        if metadata.is_some_and(|m| m.sparse.is_some() || m.fade.is_some() || m.gain != 1.0) {
            return false;
        }
        let source_phase = metadata.map_or(0, |m| m.source_phase);
        clip.can_render_neutral_overwrite(start, source_phase, len)
    }

    /// Overwrite `output` directly when this track has a single resident,
    /// un-faded, unity-gain, non-sparse clip covering `[start, start + output.len())`,
    /// avoiding a prior `output.fill([0.0; 2])` and read-modify-write.
    pub(crate) fn try_render_raw_audio_overwrite(&self, start: u64, output: &mut [Frame]) -> bool {
        if !self.audio_content_enabled() || self.clips.len() != 1 {
            return false;
        }
        let Some(end) = start.checked_add(output.len() as u64) else {
            return false;
        };
        let clip = &self.clips[0];
        if clip.is_streamed() || clip.start > start || clip.end < end {
            return false;
        }
        let metadata = clip.metadata.as_deref();
        if metadata.is_some_and(|m| m.sparse.is_some() || m.fade.is_some() || m.gain != 1.0) {
            return false;
        }
        let source_phase = metadata.map_or(0, |m| m.source_phase);
        clip.render_neutral_overwrite(start, source_phase, output)
    }
    pub(crate) fn render_raw_audio_excluding<P: MediaPages + ?Sized>(
        &self,
        start: u64,
        output: &mut [Frame],
        pages: Option<&mut P>,
        excluded: [Option<u64>; 2],
    ) -> Result<(), Invalid> {
        let end = start
            .checked_add(output.len() as u64)
            .ok_or(Invalid("raw source range overflow"))?;
        self.render_audio_range_captured_with_mix(
            start,
            end,
            output,
            pages,
            None,
            PreparedTrackMix::identity(),
            excluded,
        );
        Ok(())
    }

    pub(crate) fn render_unmuted_range(
        &self,
        start_frame: u64,
        end_frame: u64,
        output: &mut [Frame],
        midi_onset_floor_exclusive: Option<u64>,
        timing: Option<&dyn prepared_tempo::MidiTempoBreaks>,
    ) -> Result<(), Invalid> {
        self.require_volume_timing(timing)?;
        self.render_audio_range(start_frame, end_frame, output);
        self.render_instrument_range(
            start_frame,
            end_frame,
            output,
            midi_onset_floor_exclusive,
            timing,
        )
    }

    pub(crate) fn render_audio_range(
        &self,
        start_frame: u64,
        end_frame: u64,
        output: &mut [Frame],
    ) {
        self.render_audio_range_captured::<dyn MediaPages>(
            start_frame,
            end_frame,
            output,
            None,
            None,
        );
    }

    pub(crate) fn render_audio_range_captured<P: MediaPages + ?Sized>(
        &self,
        start_frame: u64,
        end_frame: u64,
        output: &mut [Frame],
        pages: Option<&mut P>,
        capture: Option<&mut [Frame]>,
    ) {
        self.render_audio_range_captured_with_mix(
            start_frame,
            end_frame,
            output,
            pages,
            capture,
            self.source_mix,
            [None; 2],
        );
    }

    #[allow(clippy::too_many_arguments)] // Existing mix/capture sinks with one fixed occurrence exclusion.
    pub(crate) fn render_audio_range_captured_with_mix<P: MediaPages + ?Sized>(
        &self,
        start_frame: u64,
        end_frame: u64,
        output: &mut [Frame],
        pages: Option<&mut P>,
        mut capture: Option<&mut [Frame]>,
        source_mix: PreparedTrackMix,
        excluded: [Option<u64>; 2],
    ) {
        if let Some(pages) = pages {
            self.render_audio_range_with_pages_captured_with_mix(
                start_frame,
                end_frame,
                output,
                pages,
                capture,
                source_mix,
                excluded,
            );
            return;
        }
        clip_index::visit(
            &self.clip_index,
            &self.clips,
            start_frame,
            end_frame,
            |clip| {
                if !clip.is_streamed() && !excluded.contains(&Some(clip.start)) {
                    self.render_resident_clip(
                        clip,
                        start_frame,
                        end_frame,
                        output,
                        capture.as_deref_mut(),
                        source_mix,
                    );
                }
            },
        );
    }

    pub(crate) fn render_unmuted_range_with_pages(
        &self,
        start_frame: u64,
        end_frame: u64,
        output: &mut [Frame],
        midi_onset_floor_exclusive: Option<u64>,
        pages: &mut (impl MediaPages + ?Sized),
        timing: Option<&dyn prepared_tempo::MidiTempoBreaks>,
    ) -> Result<(), Invalid> {
        self.require_volume_timing(timing)?;
        self.render_audio_range_with_pages(start_frame, end_frame, output, pages);
        self.render_instrument_range(
            start_frame,
            end_frame,
            output,
            midi_onset_floor_exclusive,
            timing,
        )
    }

    pub(crate) fn render_audio_range_with_pages(
        &self,
        start_frame: u64,
        end_frame: u64,
        output: &mut [Frame],
        pages: &mut (impl MediaPages + ?Sized),
    ) {
        self.render_audio_range_with_pages_captured(start_frame, end_frame, output, pages, None);
    }

    pub(crate) fn render_audio_range_with_pages_captured(
        &self,
        start_frame: u64,
        end_frame: u64,
        output: &mut [Frame],
        pages: &mut (impl MediaPages + ?Sized),
        capture: Option<&mut [Frame]>,
    ) {
        self.render_audio_range_with_pages_captured_with_mix(
            start_frame,
            end_frame,
            output,
            pages,
            capture,
            self.source_mix,
            [None; 2],
        );
    }

    #[allow(clippy::too_many_arguments)] // Same track audio mix plus the borrowed page provider.
    pub(crate) fn render_audio_range_with_pages_captured_with_mix(
        &self,
        start_frame: u64,
        end_frame: u64,
        output: &mut [Frame],
        pages: &mut (impl MediaPages + ?Sized),
        mut capture: Option<&mut [Frame]>,
        source_mix: PreparedTrackMix,
        excluded: [Option<u64>; 2],
    ) {
        clip_index::visit(
            &self.clip_index,
            &self.clips,
            start_frame,
            end_frame,
            |clip| {
                if excluded.contains(&Some(clip.start)) {
                    return;
                }
                if !clip.is_streamed() {
                    self.render_resident_clip(
                        clip,
                        start_frame,
                        end_frame,
                        output,
                        capture.as_deref_mut(),
                        source_mix,
                    );
                    return;
                }
                clip.visit_streamed_spans(start_frame, end_frame, |source, span| {
                    render_streamed_page_span_captured(
                        source_mix,
                        source,
                        span,
                        output,
                        pages,
                        capture.as_deref_mut(),
                    )
                });
            },
        );
    }

    pub(crate) fn render_resident_clip(
        &self,
        clip: &Clip,
        start_frame: u64,
        end_frame: u64,
        output: &mut [Frame],
        mut capture: Option<&mut [Frame]>,
        source_mix: PreparedTrackMix,
    ) {
        if !clip.active {
            return;
        }
        let metadata = clip.metadata.as_deref();
        let mut span_end = end_frame.min(clip.end);
        if !clip.looping && metadata.is_none_or(|metadata| metadata.musical_repeat.is_none()) {
            span_end = span_end.min(clip.start.saturating_add(clip.source_length as u64));
        }
        let span_start = start_frame.max(clip.start);
        if span_start >= span_end {
            return;
        }
        let output_start = (span_start - start_frame) as usize;
        let output_end = (span_end - start_frame) as usize;
        let source_phase = metadata.map_or(0, |metadata| metadata.source_phase);
        let clip_gain = metadata.map_or(1.0, |metadata| metadata.gain);
        let fade = metadata.and_then(|metadata| metadata.fade.as_ref());
        if let Some(map) = metadata.and_then(|metadata| metadata.sparse.as_ref())
            && let Some(audio) = clip.audio.as_ref()
        {
            let first = clip.source_offset + (span_start - clip.start) as usize;
            map.visit(first..first + output_end - output_start, |root, packed| {
                let from = output_start + (root.start - first);
                for (offset, sample) in audio.frames()[packed].iter().copied().enumerate() {
                    let index = from + offset;
                    let mut sample = sample;
                    if let Some(fade) = fade {
                        let position = span_start + (index - output_start) as u64;
                        let gain = fade.gain_at(position - clip.start);
                        sample[0] *= gain;
                        sample[1] *= gain;
                    }
                    source_mix.add_captured(
                        &mut output[index],
                        sample.map(|channel| channel * clip_gain),
                        capture
                            .as_deref_mut()
                            .and_then(|frames| frames.get_mut(index)),
                    );
                }
            });
            return;
        }
        if fade.is_none()
            && clip_gain == 1.0
            && capture.is_none()
            && clip.render_neutral_additive(
                span_start,
                source_phase,
                &mut output[output_start..output_end],
                source_mix,
            )
        {
            return;
        }
        if fade.is_some() || clip_gain != 1.0 {
            for (offset, frame) in output[output_start..output_end].iter_mut().enumerate() {
                let position = span_start + offset as u64;
                let mut sample = clip.at(position, source_phase);
                if let Some(fade) = fade {
                    let gain = fade.gain_at(position - clip.start);
                    sample[0] *= gain;
                    sample[1] *= gain;
                }
                if clip_gain != 1.0 {
                    sample[0] *= clip_gain;
                    sample[1] *= clip_gain;
                }
                source_mix.add_captured(
                    frame,
                    sample,
                    capture
                        .as_deref_mut()
                        .and_then(|frames| frames.get_mut(output_start + offset)),
                );
            }
        } else if source_phase == 0 {
            for (offset, frame) in output[output_start..output_end].iter_mut().enumerate() {
                source_mix.add_captured(
                    frame,
                    clip.at(span_start + offset as u64, 0),
                    capture
                        .as_deref_mut()
                        .and_then(|frames| frames.get_mut(output_start + offset)),
                );
            }
        } else {
            for (offset, frame) in output[output_start..output_end].iter_mut().enumerate() {
                source_mix.add_captured(
                    frame,
                    clip.at(span_start + offset as u64, source_phase),
                    capture
                        .as_deref_mut()
                        .and_then(|frames| frames.get_mut(output_start + offset)),
                );
            }
        }
    }
}
