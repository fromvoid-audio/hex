//! Instrument, MIDI span, expression-event, and occurrence-suppression rendering
//! for compiled tracks.

use super::{PreparedTrackMix, Track};
use crate::{
    Frame, Invalid, midi_clip_volume, midi_compile, midi_note_bank, midi_template, prepared_tempo,
};

/// One pasted clip plays from its beginning if installation missed the attack.
/// Only the linear pass sharing the handoff's clock offset uses this translation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MidiPaste {
    pub(crate) clip: hex_project::ClipId,
    pub(crate) delay: u64,
    pub(crate) arrangement: u64,
    pub(crate) performance: u64,
}

impl MidiPaste {
    pub(crate) fn applies(self, arrangement: u64, performance: u64) -> bool {
        arrangement >= self.arrangement
            && performance.checked_sub(self.performance) == Some(arrangement - self.arrangement)
    }
}

impl crate::InstrumentTrack {
    fn visit_playing_spans(
        &self,
        start: u64,
        end: u64,
        query: midi_compile::SpanQuery,
        paste: Option<MidiPaste>,
        interactive_floor: Option<midi_compile::InteractiveOnsetFloor>,
        mut visit: impl FnMut(&midi_compile::CompiledNoteSpan),
    ) {
        self.visit_spans(start, end, query, |span| {
            if paste.is_none_or(|p| p.clip != span.clip)
                && span.admitted_at_interactive_start(interactive_floor)
            {
                visit(span);
            }
        });
        let Some(paste) = paste else { return };
        // A live edit can restart the instrument after the authored gate ended.
        // Only the new clip's translated attacks are fresh at that boundary.
        // Query the same interval index twice, without scanning or copying the clip.
        self.visit_spans(
            start.saturating_sub(paste.delay),
            end.saturating_sub(paste.delay),
            query,
            |span| {
                if span.clip == paste.clip {
                    visit(&midi_compile::CompiledNoteSpan {
                        start: span.start.saturating_add(paste.delay),
                        gate_end: span.gate_end.saturating_add(paste.delay),
                        end: span.end.saturating_add(paste.delay),
                        ..*span
                    });
                }
            },
        );
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct TrackInstrumentContext<'a> {
    pub(crate) paste: Option<MidiPaste>,
    pub(crate) performance_frame: u64,
    pub(crate) suppressions: &'a [midi_template::MidiOccurrenceSuppression],
    pub(crate) continuations: &'a [Option<hex_lattice::analytic::AnalyticContinuation>],
    pub(crate) timing: Option<&'a dyn prepared_tempo::MidiTempoBreaks>,
    pub(crate) interactive_onset_floor: Option<crate::midi_compile::InteractiveOnsetFloor>,
}

impl Track {
    pub(crate) fn render_instrument_additive_with_suppressions(
        &self,
        start_frame: u64,
        output: &mut [Frame],
        instrument: TrackInstrumentContext<'_>,
    ) -> Result<(), Invalid> {
        let length = u64::try_from(output.len()).map_err(|_| Invalid("render length overflow"))?;
        let end_frame = start_frame
            .checked_add(length)
            .ok_or(Invalid("render range overflow"))?;
        self.render_instrument_range_with_suppressions(
            (start_frame, end_frame),
            output,
            None,
            None,
            instrument,
        )
    }

    pub(crate) fn render_raw_instrument(
        &self,
        start: u64,
        output: &mut [Frame],
        instrument: TrackInstrumentContext<'_>,
    ) -> Result<(), Invalid> {
        let end = start
            .checked_add(output.len() as u64)
            .ok_or(Invalid("raw instrument range overflow"))?;
        self.render_instrument_range_with_mix(
            (start, end),
            output,
            None,
            None,
            PreparedTrackMix::identity(),
            instrument,
        )
    }
    /// Queries analytic source occurrences for reconstruction. Audible capture
    /// supplies its action's onset floor; structural/capability proofs pass None
    /// and remain conservative. Already-owned release ledgers are independent.
    pub(crate) fn for_each_active_midi_span(
        &self,
        frame: u64,
        interactive_onset_floor: Option<crate::midi_compile::InteractiveOnsetFloor>,
        mut visit: impl FnMut(&midi_compile::CompiledNoteSpan, midi_note_bank::PreparedMidiNote),
    ) -> Result<(), Invalid> {
        let end = frame
            .checked_add(1)
            .ok_or(Invalid("midi span frame overflow"))?;
        if let Some(instrument) = &self.instrument {
            instrument.for_each_intersecting(frame, end, None, |span| {
                if !span.admitted_at_interactive_start(interactive_onset_floor) {
                    return;
                }
                if let Some(sampler) = instrument.bank.sampler(span.sampler_index) {
                    visit(span, sampler);
                }
            });
        }
        Ok(())
    }

    pub(crate) fn for_each_mutable_midi_span(
        &self,
        start: u64,
        end: u64,
        visit: impl FnMut(&midi_compile::CompiledNoteSpan),
    ) -> Result<(), Invalid> {
        if let Some(instrument) = self.mutable_instrument_in_range(start, end)? {
            instrument.for_each_intersecting(start, end, None, visit);
        }
        Ok(())
    }

    pub(crate) fn visit_mutable_playback_spans(
        &self,
        start: u64,
        end: u64,
        paste: Option<MidiPaste>,
        interactive_floor: Option<midi_compile::InteractiveOnsetFloor>,
        visit: impl FnMut(&midi_compile::CompiledNoteSpan),
    ) -> Result<(), Invalid> {
        if let Some(instrument) = self.mutable_instrument_in_range(start, end)? {
            instrument.visit_playing_spans(
                start,
                end,
                midi_compile::SpanQuery::Gates,
                paste,
                interactive_floor,
                visit,
            );
        }
        Ok(())
    }

    fn mutable_instrument_in_range(
        &self,
        start: u64,
        end: u64,
    ) -> Result<Option<&crate::InstrumentTrack>, Invalid> {
        if start > end {
            return Err(Invalid("midi span frame range is invalid"));
        }
        Ok(self
            .instrument
            .as_ref()
            .filter(|instrument| instrument.mutable))
    }

    pub(crate) fn expression_events_in_range(
        &self,
        start: u64,
        end: u64,
    ) -> impl Iterator<Item = midi_compile::CompiledExpressionEvent> + '_ {
        let runs = self
            .instrument
            .as_ref()
            .map_or(&[][..], |i| i.expression_events.as_slice());
        midi_compile::expression_window(runs, start, end)
    }

    pub(crate) fn render_instrument_range(
        &self,
        start_frame: u64,
        end_frame: u64,
        output: &mut [Frame],
        midi_onset_floor_exclusive: Option<u64>,
        timing: Option<&dyn prepared_tempo::MidiTempoBreaks>,
    ) -> Result<(), Invalid> {
        self.render_instrument_range_with_suppressions(
            (start_frame, end_frame),
            output,
            None,
            midi_onset_floor_exclusive,
            TrackInstrumentContext {
                timing,
                ..Default::default()
            },
        )
    }

    pub(crate) fn render_instrument_range_with_suppressions(
        &self,
        range: (u64, u64),
        output: &mut [Frame],
        capture: Option<&mut [Frame]>,
        midi_onset_floor_exclusive: Option<u64>,
        instrument: TrackInstrumentContext<'_>,
    ) -> Result<(), Invalid> {
        self.render_instrument_range_with_mix(
            range,
            output,
            capture,
            midi_onset_floor_exclusive,
            self.source_mix,
            instrument,
        )
    }

    pub(crate) fn render_instrument_range_with_mix(
        &self,
        (start_frame, end_frame): (u64, u64),
        output: &mut [Frame],
        mut capture: Option<&mut [Frame]>,
        midi_onset_floor_exclusive: Option<u64>,
        source_mix: PreparedTrackMix,
        instrument: TrackInstrumentContext<'_>,
    ) -> Result<(), Invalid> {
        let TrackInstrumentContext {
            paste,
            performance_frame,
            suppressions,
            continuations,
            timing,
            interactive_onset_floor,
        } = instrument;
        self.require_volume_timing(timing)?;
        if let Some(instrument) = &self.instrument {
            if instrument.mutable {
                return Ok(());
            }
            let mut bypass_scratch: Option<[[f32; 2]; 256]> = None;
            let mut bypass_capture_scratch: Option<[[f32; 2]; 256]> = None;
            for chunk_start in (start_frame..end_frame).step_by(256) {
                let chunk_end = chunk_start.saturating_add(256).min(end_frame);
                let output_start = (chunk_start - start_frame) as usize;
                let output_end = (chunk_end - start_frame) as usize;
                let chunk_len = output_end - output_start;
                let target = if self.instrument_bypass_lane.is_some() {
                    let buf = bypass_scratch.get_or_insert([[0.0_f32; 2]; 256]);
                    buf[..chunk_len].fill([0.0_f32; 2]);
                    &mut buf[..chunk_len]
                } else {
                    &mut output[output_start..output_end]
                };
                let mut chunk_capture =
                    if self.instrument_bypass_lane.is_some() && capture.is_some() {
                        let buf = bypass_capture_scratch.get_or_insert([[0.0_f32; 2]; 256]);
                        buf[..chunk_len].fill([0.0_f32; 2]);
                        Some(&mut buf[..chunk_len])
                    } else {
                        None
                    };
                let chunk_performance_frame = performance_frame
                    .checked_add(chunk_start - start_frame)
                    .ok_or(Invalid("midi performance frame overflow"))?;
                let mut failure = None;
                instrument.visit_playing_spans(
                    chunk_start,
                    chunk_end,
                    midi_compile::SpanQuery::Sounding {
                        minimum_start_exclusive: midi_onset_floor_exclusive,
                    },
                    paste.filter(|p| p.applies(chunk_start, chunk_performance_frame)),
                    interactive_onset_floor,
                    |span| {
                        if failure.is_some() {
                            return;
                        }
                        let carried = !suppressions.is_empty()
                            && self.track_id.is_some_and(|track| {
                                suppressions
                                    .binary_search_by(|entry| {
                                        (entry.track, entry.clip, entry.note, entry.iteration)
                                            .cmp(&(track, span.clip, span.note, span.iteration))
                                    })
                                    .ok()
                                    .and_then(|index| suppressions.get(index))
                                    .is_some_and(|entry| {
                                        entry.until_frame > chunk_performance_frame
                                    })
                            });
                        if carried {
                            return;
                        }
                        let start = span.start.max(chunk_start);
                        let end = span.end.min(chunk_end);
                        if start >= end {
                            return;
                        }
                        let Some(voice) = instrument.bank.sampler_ref(span.sampler_index) else {
                            return;
                        };
                        let volume = instrument.volumes.as_ref().and_then(|v| v.clip(span.clip));
                        if chunk_performance_frame
                            .checked_add(end - 1 - chunk_start)
                            .is_none()
                        {
                            failure = Some(Invalid("midi performance frame overflow"));
                            return;
                        }
                        let resolved =
                            match voice.resolve(&instrument.shared_contexts, &[], continuations) {
                                Ok(resolved) => resolved,
                                Err(error) => {
                                    failure = Some(error);
                                    return;
                                }
                            };
                        let gate = span.gate_end - span.start;
                        if volume.is_none() && capture.is_none() {
                            if source_mix.muted() {
                                return;
                            }
                            let offset = (start - chunk_start) as usize;
                            let len = (end - start) as usize;
                            let dst = &mut target[offset..offset + len];
                            let mut age = start - span.start;
                            match resolved {
                                midi_note_bank::ResolvedMidiNote::Inline(note) => {
                                    if let Some([gl, gr]) = source_mix.direct_channel_gains() {
                                        for frame in dst.iter_mut() {
                                            let sample = note.sample(
                                                age,
                                                gate,
                                                &hex_lattice::EMPTY_DEVICE_RESOURCES,
                                            );
                                            frame[0] += sample[0] * gl;
                                            frame[1] += sample[1] * gr;
                                            age += 1;
                                        }
                                    } else {
                                        for frame in dst.iter_mut() {
                                            let sample = note.sample(
                                                age,
                                                gate,
                                                &hex_lattice::EMPTY_DEVICE_RESOURCES,
                                            );
                                            source_mix.add_frame(frame, sample);
                                            age += 1;
                                        }
                                    }
                                    return;
                                }
                                midi_note_bank::ResolvedMidiNote::SharedStatic {
                                    context,
                                    note,
                                } => {
                                    if let Some([gl, gr]) = source_mix.direct_channel_gains() {
                                        for frame in dst.iter_mut() {
                                            let sample = context.sample(
                                                note,
                                                age,
                                                gate,
                                                &hex_lattice::EMPTY_DEVICE_RESOURCES,
                                            );
                                            frame[0] += sample[0] * gl;
                                            frame[1] += sample[1] * gr;
                                            age += 1;
                                        }
                                    } else {
                                        for frame in dst.iter_mut() {
                                            let sample = context.sample(
                                                note,
                                                age,
                                                gate,
                                                &hex_lattice::EMPTY_DEVICE_RESOURCES,
                                            );
                                            source_mix.add_frame(frame, sample);
                                            age += 1;
                                        }
                                    }
                                    return;
                                }
                                midi_note_bank::ResolvedMidiNote::SharedTransition { .. } => {
                                    let mut abs = chunk_performance_frame + (start - chunk_start);
                                    for frame in dst.iter_mut() {
                                        match resolved.sample_at(abs, age, gate) {
                                            Ok(sample) => source_mix.add_frame(frame, sample),
                                            Err(error) => {
                                                failure = Some(error);
                                                return;
                                            }
                                        }
                                        abs += 1;
                                        age += 1;
                                    }
                                    return;
                                }
                            }
                        }
                        let mut volume_ramp: Option<midi_clip_volume::VolumeRamp> = None;
                        for frame_position in start..end {
                            let gain = if let Some(volume) = volume {
                                if volume_ramp.is_none_or(|ramp| {
                                    ramp.next_boundary
                                        .is_some_and(|next| frame_position >= next)
                                }) {
                                    let Some(timing) = timing else {
                                        failure = Some(Invalid(
                                            "clip volume requires project rendering timing",
                                        ));
                                        return;
                                    };
                                    match volume.segment_or_hold(
                                        timing,
                                        frame_position,
                                        (end - frame_position) as usize,
                                    ) {
                                        Ok(ramp) => volume_ramp = Some(ramp),
                                        Err(error) => {
                                            failure = Some(error);
                                            return;
                                        }
                                    }
                                }
                                match volume_ramp.map(|ramp| ramp.gain_at(frame_position)) {
                                    Some(Ok(gain)) => gain,
                                    Some(Err(error)) => {
                                        failure = Some(error);
                                        return;
                                    }
                                    None => {
                                        failure = Some(Invalid("clip volume ramp is unavailable"));
                                        return;
                                    }
                                }
                            } else {
                                1.0
                            };
                            let relative = frame_position - span.start;
                            let absolute = chunk_performance_frame + (frame_position - chunk_start);
                            match resolved.sample_at(absolute, relative, gate) {
                                Ok(mut sample) => {
                                    if gain != 1.0 {
                                        sample[0] = (f64::from(sample[0]) * gain) as f32;
                                        sample[1] = (f64::from(sample[1]) * gain) as f32;
                                    }
                                    let cap_slot = if let Some(cap) = chunk_capture.as_deref_mut() {
                                        cap.get_mut((frame_position - chunk_start) as usize)
                                    } else {
                                        capture.as_deref_mut().and_then(|frames| {
                                            frames.get_mut((frame_position - start_frame) as usize)
                                        })
                                    };
                                    source_mix.add_captured(
                                        &mut target[(frame_position - chunk_start) as usize],
                                        sample,
                                        cap_slot,
                                    );
                                }
                                Err(error) => {
                                    failure = Some(error);
                                    return;
                                }
                            }
                        }
                    },
                );
                if let Some(error) = failure {
                    return Err(error);
                }
                if let Some(bypass_lane) = &self.instrument_bypass_lane
                    && let Some(bypass_buf) = bypass_scratch.as_ref()
                {
                    let bypass_cap_buf = bypass_capture_scratch.as_ref();
                    for i in 0..chunk_len {
                        let gain = bypass_lane.gain_at(chunk_start + i as u64);
                        if gain != 0.0 {
                            let s = bypass_buf[i];
                            output[output_start + i][0] += s[0] * gain;
                            output[output_start + i][1] += s[1] * gain;
                            if let (Some(cap), Some(cap_buf)) =
                                (capture.as_deref_mut(), bypass_cap_buf)
                            {
                                let c = cap_buf[i];
                                cap[output_start + i][0] += c[0] * gain;
                                cap[output_start + i][1] += c[1] * gain;
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
