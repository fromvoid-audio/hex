//! Inner segment-staging pipeline for [`Callback`].
use super::*;

impl Callback {
    pub(super) fn stage_segment_inner(
        &mut self,
        segment: EffectSegment<'_, impl FnMut(usize) -> Option<ProcessTiming>>,
        mut out_events_dst: Option<&mut Events>,
        mut out_parameters_dst: Option<&mut Parameters>,
    ) -> Result<Option<(usize, usize)>, Fault> {
        let EffectSegment {
            frame_offset,
            input,
            sidechain,
            events,
            parameters,
            output,
            mut timing,
            origins,
        } = segment;
        if self.revoked.is_revoked() {
            return Err(Fault::Revoked);
        }
        let stage = self.staged.as_mut().ok_or(Fault::Protocol)?;
        let end = frame_offset
            .checked_add(input.len())
            .ok_or(Fault::Protocol)?;
        if frame_offset != stage.staged_frames
            || input.is_empty()
            || input.len() != output.len()
            || sidechain.is_some_and(|key| key.len() != input.len())
            || end > stage.expected_frames
        {
            return Err(Fault::Protocol);
        }
        if !input.iter().flatten().all(|x| x.is_finite())
            || sidechain.is_some_and(|key| !key.iter().flatten().all(|x| x.is_finite()))
        {
            return Err(Fault::InvalidSamples);
        }
        let input_event_count = stage
            .input_events
            .checked_add(events.len())
            .filter(|count| *count <= MAX_IDENTIFIED_INPUT_NOTES)
            .ok_or(Fault::InvalidEvents)?;
        let legacy_input_events =
            stage.legacy_input_events || events.iter().any(|event| event.note_id.is_none());
        if (input_event_count > MAX_EVENTS && legacy_input_events)
            || !events.iter().all(|e| e.valid(input.len()))
            || events.windows(2).any(|w| w[0].frame > w[1].frame)
        {
            return Err(Fault::InvalidEvents);
        }
        if parameters.len() > MAX_PARAMETER_POINTS.saturating_sub(stage.input_parameters)
            || !parameters
                .iter()
                .all(|point| parameters::valid(*point, input.len()))
            || parameters
                .windows(2)
                .any(|pair| pair[0].frame > pair[1].frame)
        {
            return Err(Fault::InvalidParameters);
        }
        let q = u64::from(self.quantum);
        let quantum_frames = usize::from(self.quantum);
        let initial_offset = (self.state.position % q) as usize;
        let EffectSegmentOrigins { authored, manual } = origins;
        if authored.is_some() && !parameters.is_empty() {
            return Err(Fault::InvalidParameters);
        }
        let program = authored
            .as_ref()
            .map(|segment| segment.program.quantum_program_key());
        let clock_epoch = authored
            .as_ref()
            .and_then(|segment| segment.program.authored_clock_epoch());
        if initial_offset != 0
            && self.authored_origins.program.is_some()
            && self.authored_origins.program != program
        {
            let retained = self
                .authored_origins
                .program
                .zip(authored.as_ref())
                .is_some_and(|(key, segment)| segment.program.contains_quantum_program(key));
            if !retained {
                return Err(Fault::InvalidParameters);
            }
        }
        if initial_offset == 0
            && input.len() == quantum_frames
            && events.is_empty()
            && parameters.is_empty()
            && authored.is_none()
        {
            let position = self.state.position;
            let next_position = position.checked_add(q).ok_or(Fault::Exhausted)?;
            let sequence = position / q;
            if let StagedRequestSource::InInput(meta) = stage.request {
                self.staged_request = InputRequest {
                    block: self.state.input,
                    sidechain: self.state.input_sidechain.take(),
                    parameter_capacity: meta.parameter_capacity,
                    authored_program: meta.authored_program,
                    manual_origin: meta.manual_origin,
                    editor_scope: meta.editor_scope,
                    published_at_ns: None,
                };
                stage.request = StagedRequestSource::Spilled;
            }
            self.state
                .input
                .reset_for_quantum(self.binding, self.quantum, sequence, position);
            self.state.input.pcm[..quantum_frames].copy_from_slice(input);
            if let Some(key) = sidechain {
                let buf = self
                    .state
                    .input_sidechain
                    .get_or_insert([[0.0; 2]; MAX_FRAMES]);
                buf[..quantum_frames].copy_from_slice(key);
            } else {
                self.state.input_sidechain = None;
            }
            self.state.input_manual_origin = manual.and_then(|origin| origin(0));
            let editor_scope = self.revoked.editor_scope.load(Acquire);
            self.state.input_editor_scope = if editor_scope & 1 != 0 {
                NonZeroU64::new(editor_scope >> 1)
            } else {
                None
            };
            self.state.parameter_capacity = MAX_PARAMETER_POINTS;
            self.authored_origins.open(None, None);
            self.state.input.timing = (timing.at)(0);
            if self.state.input.timing.is_some_and(|origin| {
                !origin.is_valid()
                    || timing
                        .playing
                        .is_some_and(|playing| origin.playing != playing)
            }) {
                return Err(Fault::Protocol);
            }
            let mut concealed_output = None;
            if sequence >= self.first_reply_sequence {
                stage_reply(
                    &mut self.replies,
                    &self.revoked,
                    self.binding,
                    self.quantum,
                    self.conceal_output_gap,
                    &mut self.state,
                    sequence - 2,
                )?;
                if self.state.output_gap {
                    stage.concealed = Some(DeadlineMiss {
                        reply_sequence: sequence - 2,
                        worker_phase: self.revoked.worker_progress(sequence - 2).0,
                    });
                    concealed_output = Some((0, quantum_frames));
                }
                if let Some(manual) = self.state.output.manual {
                    stage.manual = Some(AcceptedManualParameter {
                        binding: self.binding,
                        sequence: self.state.output.block.sequence,
                        first_frame: self.state.output.block.first_frame,
                        callback_offset: frame_offset as u16,
                        input: manual.input,
                        origin: manual.origin,
                    });
                }
                if let Some(editor) = self.state.output.editor {
                    stage.editor = Some(AcceptedEditorQuantum {
                        binding: self.binding,
                        sequence: self.state.output.block.sequence,
                        first_frame: self.state.output.block.first_frame,
                        callback_offset: frame_offset as u16,
                        scope: editor.scope,
                        performs: editor.facts.performs,
                        restorations: editor.facts.restorations,
                        lost_origin: editor.facts.lost_origin,
                        origin: editor.origin,
                    });
                }
            }
            let mut output_events = 0;
            let mut output_parameters = 0;
            if sequence >= 2 {
                output.copy_from_slice(&self.state.output.block.pcm[..quantum_frames]);
                let out_events = self.state.output.block.events.as_slice();
                if !out_events.is_empty() {
                    output_events = out_events.len();
                    self.state.output_event_cursor = out_events.len();
                    if let Some(dst) = out_events_dst.as_deref_mut() {
                        for &event in out_events {
                            dst.push(event)?;
                        }
                    }
                }
                let out_parameters = self.state.output.block.parameters.as_slice();
                if !out_parameters.is_empty() {
                    output_parameters = out_parameters.len();
                    self.state.output_parameter_cursor = out_parameters.len();
                    if let Some(dst) = out_parameters_dst.as_deref_mut() {
                        for &point in out_parameters {
                            dst.push(point)?;
                        }
                    }
                }
            } else {
                output.fill([0.0; 2]);
            }
            if output_events > MAX_EVENTS - stage.output_events {
                return Err(Fault::InvalidEvents);
            }
            if output_parameters > MAX_PARAMETER_POINTS - stage.output_parameters {
                return Err(Fault::InvalidParameters);
            }
            self.state.position = next_position;
            stage.request = StagedRequestSource::InInput(StagedRequestMeta {
                parameter_capacity: self.state.parameter_capacity,
                authored_program: self.authored_origins.program,
                manual_origin: self.state.input_manual_origin,
                editor_scope: self.state.input_editor_scope,
            });
            stage.input_events = input_event_count;
            stage.legacy_input_events = legacy_input_events;
            stage.output_events += output_events;
            stage.output_parameters += output_parameters;
            stage.staged_frames = end;
            return Ok(concealed_output);
        }

        let mut concealed_output = (initial_offset != 0 && self.state.output_gap)
            .then_some((0, input.len().min(quantum_frames - initial_offset)));
        let mut output_events = 0;
        let mut output_parameters = 0;
        let mut event_index = 0;
        let mut parameter_index = 0;
        let mut input_parameters = parameters.len();
        for (index, (source, destination)) in input.iter().zip(output).enumerate() {
            let position = self.state.position;
            let offset = (position % q) as usize;
            let sequence = position / q;
            let origin = authored
                .as_ref()
                .and_then(|segment| (segment.origin)(index));
            if offset == 0 {
                if let StagedRequestSource::InInput(meta) = stage.request {
                    self.staged_request = InputRequest {
                        block: self.state.input,
                        sidechain: self.state.input_sidechain.take(),
                        parameter_capacity: meta.parameter_capacity,
                        authored_program: meta.authored_program,
                        manual_origin: meta.manual_origin,
                        editor_scope: meta.editor_scope,
                        published_at_ns: None,
                    };
                    stage.request = StagedRequestSource::Spilled;
                }
                self.state
                    .input
                    .reset_for_quantum(self.binding, self.quantum, sequence, position);
                if sidechain.is_some() {
                    if let Some(buf) = self.state.input_sidechain.as_mut() {
                        buf[..quantum_frames].fill([0.0; 2]);
                    } else {
                        self.state.input_sidechain = Some([[0.0; 2]; MAX_FRAMES]);
                    }
                } else {
                    self.state.input_sidechain = None;
                }
                self.state.input_manual_origin = manual.and_then(|origin| origin(index));
                let editor_scope = self.revoked.editor_scope.load(Acquire);
                self.state.input_editor_scope = if editor_scope & 1 != 0 {
                    NonZeroU64::new(editor_scope >> 1)
                } else {
                    None
                };
                self.state.parameter_capacity = if program.is_some() {
                    MAX_AUTHORED_POINTS
                } else {
                    MAX_PARAMETER_POINTS
                };
                self.authored_origins.open(program, clock_epoch);
                self.state.input.timing = (timing.at)(index);
                if self.state.input.timing.is_some_and(|origin| {
                    !origin.is_valid()
                        || timing
                            .playing
                            .is_some_and(|playing| origin.playing != playing)
                }) {
                    return Err(Fault::Protocol);
                }
                if sequence >= self.first_reply_sequence {
                    stage_reply(
                        &mut self.replies,
                        &self.revoked,
                        self.binding,
                        self.quantum,
                        self.conceal_output_gap,
                        &mut self.state,
                        sequence - 2,
                    )?;
                    if self.state.output_gap {
                        stage.concealed = Some(DeadlineMiss {
                            reply_sequence: sequence - 2,
                            worker_phase: self.revoked.worker_progress(sequence - 2).0,
                        });
                        let start = concealed_output.map_or(index, |span| span.0);
                        concealed_output = Some((start, input.len().min(index + quantum_frames)));
                    }
                    if let Some(manual) = self.state.output.manual {
                        // Extent is at most one quantum, so only one reply
                        // start can fall in the complete physical callback.
                        stage.manual = Some(AcceptedManualParameter {
                            binding: self.binding,
                            sequence: self.state.output.block.sequence,
                            first_frame: self.state.output.block.first_frame,
                            callback_offset: (frame_offset + index) as u16,
                            input: manual.input,
                            origin: manual.origin,
                        });
                    }
                    if let Some(editor) = self.state.output.editor {
                        stage.editor = Some(AcceptedEditorQuantum {
                            binding: self.binding,
                            sequence: self.state.output.block.sequence,
                            first_frame: self.state.output.block.first_frame,
                            callback_offset: (frame_offset + index) as u16,
                            scope: editor.scope,
                            performs: editor.facts.performs,
                            restorations: editor.facts.restorations,
                            lost_origin: editor.facts.lost_origin,
                            origin: editor.origin,
                        });
                    }
                }
            } else if origin.is_some()
                && (self
                    .authored_origins
                    .switch_clock(offset, program, clock_epoch)?
                    || self.authored_origins.frames[offset - 1].is_none())
            {
                // A new clock region or resumed history gets its own SDK call.
                // Its first parameter point must not interpolate backward into
                // the preceding region.
                let change = (timing.at)(index)
                    .filter(|origin| origin.playing)
                    .ok_or(Fault::Protocol)?;
                self.state.input.add_timing_change(offset as u16, change)?;
            } else if index == 0
                && let Some(playing) = timing.playing
                && let Some((prior_frame, prior)) = self.state.input.latest_timing_entry()
            {
                if prior.playing != playing {
                    let change = (timing.at)(index)
                        .filter(|origin| origin.playing == playing)
                        .ok_or(Fault::Protocol)?;
                    self.state.input.add_timing_change(offset as u16, change)?;
                } else if playing && let Some(change) = (timing.at)(index) {
                    if !change.playing {
                        return Err(Fault::Protocol);
                    }
                    let expected = prior
                        .arrangement_frame
                        .checked_add(i64::from(offset as u16 - prior_frame));
                    if expected != Some(change.arrangement_frame)
                        || prior.tempo_micro_bpm != change.tempo_micro_bpm
                    {
                        self.state.input.add_timing_change(offset as u16, change)?;
                    }
                }
            }
            self.state.input.pcm[offset] = *source;
            if let Some(key) = sidechain {
                let buf = self
                    .state
                    .input_sidechain
                    .get_or_insert([[0.0; 2]; MAX_FRAMES]);
                buf[offset] = key[index];
            }
            while let Some(event) = events
                .get(event_index)
                .filter(|e| usize::from(e.frame) == index)
            {
                let mut event = *event;
                event.frame = offset as u16;
                self.state.input.events.push(event)?;
                event_index += 1;
            }
            while let Some(point) = parameters
                .get(parameter_index)
                .filter(|point| usize::from(point.frame) == index)
            {
                self.state.input.parameters.push(ParameterPoint {
                    frame: offset as u16,
                    ..*point
                })?;
                parameter_index += 1;
            }
            if sequence >= 2 {
                *destination = self.state.output.block.pcm[offset];
                let out_events = self.state.output.block.events.as_slice();
                while let Some(event) = out_events
                    .get(self.state.output_event_cursor)
                    .filter(|e| usize::from(e.frame) == offset)
                {
                    self.state.output_event_cursor += 1;
                    output_events += 1;
                    if let Some(dst) = out_events_dst.as_deref_mut() {
                        let mut event = *event;
                        event.frame = index as u16;
                        dst.push(event)?;
                    }
                }
                let out_parameters = self.state.output.block.parameters.as_slice();
                while let Some(point) = out_parameters
                    .get(self.state.output_parameter_cursor)
                    .filter(|point| usize::from(point.frame) == offset)
                {
                    self.state.output_parameter_cursor += 1;
                    output_parameters += 1;
                    if let Some(dst) = out_parameters_dst.as_deref_mut() {
                        dst.push(ParameterPoint {
                            frame: index as u16,
                            ..*point
                        })?;
                    }
                }
            } else {
                *destination = [0.0; 2];
            }
            if authored.is_some() {
                self.authored_origins.frames[offset] = origin;
            }
            self.state.position = position.checked_add(1).ok_or(Fault::Exhausted)?;
            if offset + 1 == quantum_frames {
                // Absence is also frozen at the opening frame. A programme
                // first supplied mid-quantum starts at the next boundary;
                // it cannot replace this quantum's ordinary parameter input.
                if let Some(authored) = &authored
                    && self.authored_origins.program.is_some()
                {
                    let points = self.authored_origins.render(
                        authored,
                        usize::from(self.quantum),
                        &self.state.input.timing_changes,
                    )?;
                    input_parameters += points.as_slice().len();
                    if input_parameters > MAX_AUTHORED_POINTS - stage.input_parameters {
                        return Err(Fault::InvalidParameters);
                    }
                    self.state.input.parameters = points;
                }
                stage.request = StagedRequestSource::InInput(StagedRequestMeta {
                    parameter_capacity: self.state.parameter_capacity,
                    authored_program: self.authored_origins.program,
                    manual_origin: self.state.input_manual_origin,
                    editor_scope: self.state.input_editor_scope,
                });
            }
        }
        if output_events > MAX_EVENTS - stage.output_events {
            return Err(Fault::InvalidEvents);
        }
        if output_parameters > MAX_PARAMETER_POINTS - stage.output_parameters {
            return Err(Fault::InvalidParameters);
        }
        stage.input_events = input_event_count;
        stage.legacy_input_events = legacy_input_events;
        stage.output_events += output_events;
        stage.input_parameters += input_parameters;
        stage.output_parameters += output_parameters;
        stage.staged_frames = end;
        Ok(concealed_output)
    }
}
