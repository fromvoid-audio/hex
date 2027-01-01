//! Stateless MIDI span interval queries and additive analytic rendering.
use super::*;

impl PreparedMidiInstrumentTemplate {
    /// Fill caller storage with intervals intersecting the half-open window.
    /// For mutable instruments with runtime-owned long releases, query only
    /// gates and retain their release deadlines. Errors clear the visible count.
    pub fn query<T: MidiTiming + ?Sized>(
        &self,
        launch: BeatTime,
        timing: &T,
        start_frame: u64,
        end_frame: u64,
        buffer: &mut MidiSpanBuffer,
    ) -> Result<(), MidiTemplateError> {
        self.query_with_origin(
            SessionMidiOrigin::launch(launch),
            timing,
            start_frame,
            end_frame,
            buffer,
        )
    }

    /// Query spans from an inclusive elapsed cue without shifting MidiTiming.
    pub fn query_with_origin<T: MidiTiming + ?Sized>(
        &self,
        origin: SessionMidiOrigin,
        timing: &T,
        start_frame: u64,
        end_frame: u64,
        buffer: &mut MidiSpanBuffer,
    ) -> Result<(), MidiTemplateError> {
        self.query_with_origin_and_note_chase(
            origin,
            timing,
            (start_frame, end_frame),
            buffer,
            NoteChase::On,
        )
    }

    /// Query `[frames.0, frames.1)` with an explicit initial-window gate policy.
    /// Off excludes clipped intro occurrences before conversion and capacity
    /// accounting; genuine boundary onsets and later repeats remain eligible.
    pub fn query_with_origin_and_note_chase<T: MidiTiming + ?Sized>(
        &self,
        origin: SessionMidiOrigin,
        timing: &T,
        frames: (u64, u64),
        buffer: &mut MidiSpanBuffer,
        note_chase: NoteChase,
    ) -> Result<(), MidiTemplateError> {
        self.query_with_onset_floor(origin, timing, frames, buffer, None, note_chase)
    }

    pub(crate) fn query_after_onset_with_origin<T: MidiTiming + ?Sized>(
        &self,
        origin: SessionMidiOrigin,
        timing: &T,
        start_frame: u64,
        end_frame: u64,
        buffer: &mut MidiSpanBuffer,
        onset_floor_exclusive: BeatTime,
    ) -> Result<(), MidiTemplateError> {
        self.query_after_onset_with_origin_and_note_chase(
            origin,
            timing,
            (start_frame, end_frame),
            buffer,
            onset_floor_exclusive,
            NoteChase::On,
        )
    }

    pub(crate) fn query_after_onset_with_origin_and_note_chase<T: MidiTiming + ?Sized>(
        &self,
        origin: SessionMidiOrigin,
        timing: &T,
        frames: (u64, u64),
        buffer: &mut MidiSpanBuffer,
        onset_floor_exclusive: BeatTime,
        note_chase: NoteChase,
    ) -> Result<(), MidiTemplateError> {
        self.query_with_onset_floor(
            origin,
            timing,
            frames,
            buffer,
            Some(onset_floor_exclusive),
            note_chase,
        )
    }

    fn query_with_onset_floor<T: MidiTiming + ?Sized>(
        &self,
        origin: SessionMidiOrigin,
        timing: &T,
        frames: (u64, u64),
        buffer: &mut MidiSpanBuffer,
        onset_floor_exclusive: Option<BeatTime>,
        note_chase: NoteChase,
    ) -> Result<(), MidiTemplateError> {
        buffer.len = 0;
        let result = self.query_view().query_inner(
            origin,
            timing,
            frames,
            buffer,
            onset_floor_exclusive,
            note_chase,
        );
        if result.is_err() {
            buffer.len = 0;
        }
        result
    }

    /// Overwrite a caller-owned output window with the exact existing
    /// sine-instrument render. A failed query zeros the output window.
    pub fn render<T: MidiTiming + ?Sized>(
        &self,
        launch: BeatTime,
        timing: &T,
        table: &SineTable,
        start_frame: u64,
        output: &mut [[f32; 2]],
        buffer: &mut MidiSpanBuffer,
    ) -> Result<(), MidiTemplateError> {
        self.render_with_origin(
            SessionMidiOrigin::launch(launch),
            timing,
            table,
            start_frame,
            output,
            buffer,
        )
    }

    /// Direct analytic render from a source-elapsed cue on global timing.
    pub fn render_with_origin<T: MidiTiming + ?Sized>(
        &self,
        origin: SessionMidiOrigin,
        timing: &T,
        _table: &SineTable,
        start_frame: u64,
        output: &mut [[f32; 2]],
        buffer: &mut MidiSpanBuffer,
    ) -> Result<(), MidiTemplateError> {
        if self.event_source {
            output.fill([0.0; 2]);
            buffer.len = 0;
            return Err(MidiTemplateError::MutableEventsNotAnalytic);
        }
        let width = match u64::try_from(output.len()) {
            Ok(width) => width,
            Err(_) => {
                output.fill([0.0; 2]);
                buffer.len = 0;
                return Err(MidiTemplateError::InvalidFrameRange);
            }
        };
        let Some(end) = start_frame.checked_add(width) else {
            output.fill([0.0; 2]);
            buffer.len = 0;
            return Err(MidiTemplateError::ArithmeticOverflow);
        };
        if let Err(error) = self.query_with_origin(origin, timing, start_frame, end, buffer) {
            output.fill([0.0; 2]);
            return Err(error);
        }
        output.fill([0.0; 2]);
        // Span-outer, frame-inner preserves exact per-frame span addition order
        // (0-ULP bit-exact) while borrowing each note from the bank once per span.
        for span in buffer.spans() {
            let s = span.start_frame.max(start_frame);
            let e = span.end_frame.min(end);
            if s >= e {
                continue;
            }
            let Some(voice) = self.span_voice_ref(span) else {
                continue;
            };
            let Ok(resolved) = voice.resolve(&self.shared_contexts, &[], &[]) else {
                continue;
            };
            let offset = (s - start_frame) as usize;
            let len = (e - s) as usize;
            let dst = &mut output[offset..offset + len];
            let gate = span.gate_end_frame - span.start_frame;
            let mut age = s - span.start_frame;
            match resolved {
                crate::midi_note_bank::ResolvedMidiNote::Inline(note) => {
                    for output_frame in dst.iter_mut() {
                        let contribution =
                            note.sample(age, gate, &hex_lattice::EMPTY_DEVICE_RESOURCES);
                        output_frame[0] += contribution[0];
                        output_frame[1] += contribution[1];
                        age += 1;
                    }
                }
                crate::midi_note_bank::ResolvedMidiNote::SharedStatic { context, note } => {
                    for output_frame in dst.iter_mut() {
                        let contribution =
                            context.sample(note, age, gate, &hex_lattice::EMPTY_DEVICE_RESOURCES);
                        output_frame[0] += contribution[0];
                        output_frame[1] += contribution[1];
                        age += 1;
                    }
                }
                crate::midi_note_bank::ResolvedMidiNote::SharedTransition { .. } => {
                    for output_frame in dst.iter_mut() {
                        if let Ok(contribution) = resolved.sample_at(0, age, gate) {
                            output_frame[0] += contribution[0];
                            output_frame[1] += contribution[1];
                        }
                        age += 1;
                    }
                }
            }
        }
        Ok(())
    }

    /// Add this ongoing source to an existing mix using per-contribution track
    /// coefficients. The complete bounded query runs before output is touched;
    /// on failure the span count is cleared and the destination is unchanged.
    /// Muted tracks still validate timing and query bounds, then add nothing.
    /// No master stage is applied here.
    pub fn render_additive<T: MidiTiming + ?Sized>(
        &self,
        context: MidiInstrumentRenderContext<'_, T>,
        mix: PreparedTrackMix,
        start_frame: u64,
        output: &mut [[f32; 2]],
        buffer: &mut MidiSpanBuffer,
    ) -> Result<(), MidiTemplateError> {
        self.prepare_additive_spans(context, start_frame, output.len(), buffer)?;
        self.render_additive_spans(context, mix, start_frame, output, buffer, None)
    }

    /// Clip-owned gain uses the same effective global clock and source origin
    /// as the note query. Template-only public rendering deliberately stays unity.
    pub(crate) fn render_additive_with_volume<
        T: crate::prepared_tempo::MidiTempoBreaks + ?Sized,
    >(
        &self,
        context: MidiInstrumentRenderContext<'_, T>,
        mix: PreparedTrackMix,
        start_frame: u64,
        output: &mut [[f32; 2]],
        buffer: &mut MidiSpanBuffer,
        program: Option<&crate::midi_clip_volume::PreparedMidiClipVolume>,
    ) -> Result<(), MidiTemplateError> {
        self.prepare_additive_spans(context, start_frame, output.len(), buffer)?;
        if mix.muted() {
            return Ok(());
        }
        // Query only actual voice windows, before touching the destination.
        let gains = match program
            .map(|program| {
                volume::prepare_gains(
                    program,
                    context.origin,
                    context.timing,
                    start_frame,
                    output.len(),
                    buffer,
                )
            })
            .transpose()
        {
            Ok(gains) => gains.flatten(),
            Err(error) => {
                buffer.len = 0;
                return Err(error);
            }
        };
        self.render_additive_spans(context, mix, start_frame, output, buffer, gains.as_ref())
    }

    fn prepare_additive_spans<T: MidiTiming + ?Sized>(
        &self,
        context: MidiInstrumentRenderContext<'_, T>,
        start_frame: u64,
        frames: usize,
        buffer: &mut MidiSpanBuffer,
    ) -> Result<(), MidiTemplateError> {
        if self.event_source {
            buffer.len = 0;
            return Err(MidiTemplateError::MutableEventsNotAnalytic);
        }
        let width = match u64::try_from(frames) {
            Ok(width) => width,
            Err(_) => {
                buffer.len = 0;
                return Err(MidiTemplateError::InvalidFrameRange);
            }
        };
        let end_frame = match start_frame.checked_add(width) {
            Some(end) => end,
            None => {
                buffer.len = 0;
                return Err(MidiTemplateError::ArithmeticOverflow);
            }
        };
        self.query_with_onset_floor(
            context.origin,
            context.timing,
            (start_frame, end_frame),
            buffer,
            context.onset_floor_exclusive,
            context.note_chase,
        )?;
        buffer.apply_overdub(context.overdub, context.timing, start_frame)?;
        buffer.suppress_carried(context.suppressions, start_frame);
        Ok(())
    }

    fn render_additive_spans<T: MidiTiming + ?Sized>(
        &self,
        context: MidiInstrumentRenderContext<'_, T>,
        mix: PreparedTrackMix,
        start_frame: u64,
        output: &mut [[f32; 2]],
        buffer: &MidiSpanBuffer,
        gains: Option<&[f64; MIDI_TEMPLATE_QUERY_FRAMES as usize]>,
    ) -> Result<(), MidiTemplateError> {
        if mix.muted() || output.is_empty() {
            return Ok(());
        }
        let end_frame = start_frame + output.len() as u64;
        let direct_gains = mix.direct_channel_gains();

        // Span-outer, frame-inner preserves the exact per-frame span addition
        // order (0-ULP bit-exact) while borrowing each 352-byte `PreparedMidiNote`
        // and hoisting context resolution, range clipping, and gain checks.
        for span in buffer.spans() {
            let s = span.start_frame.max(start_frame);
            let e = span.end_frame.min(end_frame);
            if s >= e {
                continue;
            }
            let Some(voice) = self.span_voice_ref(span) else {
                continue;
            };
            let resolved = voice
                .resolve(&self.shared_contexts, &[], context.continuations)
                .map_err(|_| {
                    MidiTemplateError::InvalidSource("analytic continuation sample was refused")
                })?;
            let offset = (s - start_frame) as usize;
            let len = (e - s) as usize;
            let dst = &mut output[offset..offset + len];
            let gate = span.gate_end_frame - span.start_frame;
            let mut age = s - span.start_frame;
            if let Some(gains) = gains {
                let gain_slice = &gains[offset..offset + len];
                let mut frame_num = s;
                for (output_frame, &gain) in dst.iter_mut().zip(gain_slice) {
                    let contribution = resolved.sample_at(frame_num, age, gate).map_err(|_| {
                        MidiTemplateError::InvalidSource("analytic continuation sample was refused")
                    })?;
                    let contribution = if gain == 1.0 {
                        contribution
                    } else {
                        [
                            (f64::from(contribution[0]) * gain) as f32,
                            (f64::from(contribution[1]) * gain) as f32,
                        ]
                    };
                    mix.add_frame(output_frame, contribution);
                    frame_num += 1;
                    age += 1;
                }
            } else {
                match resolved {
                    crate::midi_note_bank::ResolvedMidiNote::Inline(note) => {
                        if let Some([gl, gr]) = direct_gains {
                            for output_frame in dst.iter_mut() {
                                let contribution =
                                    note.sample(age, gate, &hex_lattice::EMPTY_DEVICE_RESOURCES);
                                output_frame[0] += contribution[0] * gl;
                                output_frame[1] += contribution[1] * gr;
                                age += 1;
                            }
                        } else {
                            for output_frame in dst.iter_mut() {
                                let contribution =
                                    note.sample(age, gate, &hex_lattice::EMPTY_DEVICE_RESOURCES);
                                mix.add_frame(output_frame, contribution);
                                age += 1;
                            }
                        }
                    }
                    crate::midi_note_bank::ResolvedMidiNote::SharedStatic { context, note } => {
                        if let Some([gl, gr]) = direct_gains {
                            for output_frame in dst.iter_mut() {
                                let contribution = context.sample(
                                    note,
                                    age,
                                    gate,
                                    &hex_lattice::EMPTY_DEVICE_RESOURCES,
                                );
                                output_frame[0] += contribution[0] * gl;
                                output_frame[1] += contribution[1] * gr;
                                age += 1;
                            }
                        } else {
                            for output_frame in dst.iter_mut() {
                                let contribution = context.sample(
                                    note,
                                    age,
                                    gate,
                                    &hex_lattice::EMPTY_DEVICE_RESOURCES,
                                );
                                mix.add_frame(output_frame, contribution);
                                age += 1;
                            }
                        }
                    }
                    crate::midi_note_bank::ResolvedMidiNote::SharedTransition { .. } => {
                        let mut frame_num = s;
                        for output_frame in dst.iter_mut() {
                            let contribution =
                                resolved.sample_at(frame_num, age, gate).map_err(|_| {
                                    MidiTemplateError::InvalidSource(
                                        "analytic continuation sample was refused",
                                    )
                                })?;
                            mix.add_frame(output_frame, contribution);
                            frame_num += 1;
                            age += 1;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
