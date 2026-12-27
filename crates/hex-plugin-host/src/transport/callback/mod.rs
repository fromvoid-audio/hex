//! Real-time callback-side staging, concealment, and bounded reply consumption.
mod stage;

use super::*;

/// Borrowed PCM, optional sidechain, MIDI/parameter, clock, and origin windows
/// for staging one contiguous graph segment without heap allocation.
pub struct EffectSegment<'a, F> {
    pub frame_offset: usize,
    pub input: &'a [Frame],
    pub sidechain: Option<&'a [Frame]>,
    pub events: &'a [MidiEvent],
    pub parameters: &'a [ParameterPoint],
    pub output: &'a mut [Frame],
    pub timing: SegmentTiming<F>,
    pub origins: EffectSegmentOrigins<'a>,
}

impl Callback {
    /// Whether the last accepted physical callback completed its processing
    /// quantum and no speculative input is currently staged on this endpoint.
    pub fn at_committed_quantum_boundary(&self) -> bool {
        self.staged.is_none()
            && self.committed_quantum == Some(CommittedQuantumState::Closed)
            && !self.revoked.is_revoked()
    }

    /// Committed request prefix for an exclusively owned offline endpoint.
    /// No observation or borrow of the device callback is permitted.
    pub fn dispatched_blocks_on_control(&self) -> u64 {
        self.committed_position / u64::from(self.quantum)
    }
    /// Permanently refuse this exchange at its actual host validation boundary.
    /// Rejection neither replays work nor destroys either endpoint.
    pub fn reject(&mut self, fault: Fault) {
        let _ = self.fail::<()>(fault);
    }
    /// Constructor pairing only; never native/root publication authority.
    pub fn matches_control(&self, control: &Control) -> bool {
        Arc::ptr_eq(&self.revoked, &control.revoked)
    }
    pub(super) fn staged_request_block(&self) -> Option<&Block> {
        let stage = self.staged.as_ref()?;
        match stage.request {
            StagedRequestSource::None => None,
            StagedRequestSource::InInput(_) => Some(&self.state.input),
            StagedRequestSource::Spilled => Some(&self.staged_request.block),
        }
    }

    pub fn binding(&self) -> Binding {
        self.binding
    }
    /// Diagnostic observation of actual committed transport progress. Staging
    /// alone does not advance it; this grants no worker/readiness authority.
    #[cfg(any(test, feature = "test-support", feature = "allocation-probe"))]
    pub fn committed_position_for_test(&self) -> u64 {
        self.committed_position
    }
    /// Snapshot the original producer's pending requests. This is diagnostic
    /// progress only, not processing completion or native/publication custody.
    #[cfg(any(test, feature = "test-support"))]
    pub fn pending_requests_for_test(&self) -> usize {
        QUEUE_CAPACITY - self.requests.slots()
    }
    pub fn quantum_frames(&self) -> usize {
        usize::from(self.quantum)
    }
    pub fn revoke(&mut self) {
        self.revoked.revoke();
        self.staged = None;
        self.accepted_manual = None;
        self.accepted_editor = None;
    }
    pub fn revoke_for_stop(&mut self) {
        self.revoked.revoke_for_stop();
        self.staged = None;
        self.accepted_manual = None;
        self.accepted_editor = None;
    }
    pub fn latency_frames(&self) -> u32 {
        u32::from(self.quantum) * 2
    }
    /// Whether the visited physical callback has complete staged coverage.
    /// This is not final host acceptance and grants no dispatch authority.
    pub fn has_complete_staged_callback(&self) -> bool {
        self.staged
            .as_ref()
            .is_some_and(|stage| stage.staged_frames == stage.expected_frames)
    }
    /// End at a proven transport hold, such as an audible Pause or a stream
    /// waiting for pages. A contiguous stage ending exactly there may omit the
    /// unvisited suffix. A fully staged monitoring path keeps its extent.
    /// Final host acceptance is still required.
    pub fn end_staging_at_rendered_prefix(&mut self, frame: usize) {
        if let Some(stage) = self.staged.as_mut()
            && frame != 0
            && stage.staged_frames == frame
            && frame < stage.expected_frames
        {
            stage.expected_frames = frame;
        }
    }
    /// Current epoch revocation, including a worker/control request that the
    /// callback has not yet visited. This read grants no future liveness.
    pub fn is_revoked(&self) -> bool {
        self.revoked.is_revoked()
    }
    pub fn fault(&self) -> Option<Fault> {
        Revocation::decode_fault(self.revoked.callback_fault.load(Relaxed))
    }
    pub(super) fn fail<T>(&mut self, fault: Fault) -> Result<T, Fault> {
        self.revoked.record_callback_fault(fault);
        self.staged = None;
        self.accepted_manual = None;
        self.accepted_editor = None;
        Err(fault)
    }
    /// Declare one actual physical callback, even when the graph renders it in
    /// several ordered segments. The complete extent remains at most Q; graph
    /// chunking never grants a second dispatch or same-callback worker wait.
    pub fn begin_physical_callback(&mut self, frames: usize) -> Result<(), Fault> {
        if self.revoked.is_revoked() {
            return self.fail(Fault::Revoked);
        }
        if self.staged.is_some() || frames == 0 || frames > usize::from(self.quantum) {
            return self.fail(Fault::Protocol);
        }
        self.accepted_manual = None;
        self.accepted_editor = None;
        self.staged = Some(Stage {
            request: StagedRequestSource::None,
            manual: None,
            editor: None,
            concealed: None,
            expected_frames: frames,
            staged_frames: 0,
            input_events: 0,
            legacy_input_events: false,
            output_events: 0,
            input_parameters: 0,
            output_parameters: 0,
        });
        Ok(())
    }
    /// Stage one whole physical callback. Output events use offsets within it.
    /// The first 2Q frames are explicit pipeline warmup silence, not an
    /// audible-start guarantee. Segment callers declare the full extent first.
    pub fn stage(
        &mut self,
        input: &[Frame],
        events: &[MidiEvent],
        output: &mut [Frame],
    ) -> Result<Events, Fault> {
        output.fill([0.0; 2]);
        self.begin_physical_callback(input.len())?;
        self.stage_segment(0, input, events, output)
    }
    /// Append the next contiguous graph segment. Input and output event offsets
    /// are relative to this segment. Replies may be consumed, but no request is
    /// published before the single final host-format acceptance in `finish`.
    /// Any gap, overlap, incomplete callback or refusal revokes the whole epoch;
    /// already consumed replies/foreign history are never rolled back/replayed.
    pub fn stage_segment(
        &mut self,
        frame_offset: usize,
        input: &[Frame],
        events: &[MidiEvent],
        output: &mut [Frame],
    ) -> Result<Events, Fault> {
        let reply = self.stage_segment_with_parameters(frame_offset, input, events, &[], output)?;
        if !reply.parameters.as_slice().is_empty() {
            // Legacy event-only consumers cannot silently discard processor
            // feedback. Parameter-capable consumers use the complete reply.
            output.fill([0.0; 2]);
            return self.fail(Fault::InvalidParameters);
        }
        Ok(reply.events)
    }
    /// Stage input and collect processor feedback using the same physical
    /// callback/quantum acceptance as PCM and MIDI. At most 64 input and output
    /// points may cross one callback and at most 64 remain in either quantum.
    /// Malformed/overflowing input revokes before any staged request is sent.
    pub fn stage_segment_with_parameters(
        &mut self,
        frame_offset: usize,
        input: &[Frame],
        events: &[MidiEvent],
        parameters: &[ParameterPoint],
        output: &mut [Frame],
    ) -> Result<SegmentReply, Fault> {
        self.stage_segment_with_timing(
            frame_offset,
            input,
            events,
            parameters,
            output,
            SegmentTiming {
                playing: None,
                at: |_| None,
            },
        )
    }

    /// A partial quantum retains the exact first origin and any opted-in
    /// transport changes across physical callbacks. Copy a new origin only
    /// when the segment changes the most recent valid playing state.
    pub fn stage_segment_with_timing(
        &mut self,
        frame_offset: usize,
        input: &[Frame],
        events: &[MidiEvent],
        parameters: &[ParameterPoint],
        output: &mut [Frame],
        timing: SegmentTiming<impl FnMut(usize) -> Option<ProcessTiming>>,
    ) -> Result<SegmentReply, Fault> {
        self.stage_effect_segment(EffectSegment {
            frame_offset,
            input,
            sidechain: None,
            events,
            parameters,
            output,
            timing,
            origins: EffectSegmentOrigins::default(),
        })
    }

    /// Accumulate compensated origins through graph and physical callback
    /// partitions. Render the authored points once for the actual complete
    /// processing quantum. Ordinary parameter input has a separate path.
    pub fn stage_segment_with_authored_parameters(
        &mut self,
        frame_offset: usize,
        input: &[Frame],
        events: &[MidiEvent],
        output: &mut [Frame],
        timing: SegmentTiming<impl FnMut(usize) -> Option<ProcessTiming>>,
        authored: AuthoredSegment<'_>,
    ) -> Result<SegmentReply, Fault> {
        self.stage_effect_segment(EffectSegment {
            frame_offset,
            input,
            sidechain: None,
            events,
            parameters: &[],
            output,
            timing,
            origins: EffectSegmentOrigins {
                authored: Some(authored),
                manual: None,
            },
        })
    }

    /// Stage the actual effect's compensated clock alongside the normal
    /// parameter, optional sidechain, and PCM input. The copied marker is
    /// never sent to the SDK.
    #[inline]
    pub fn stage_effect_segment(
        &mut self,
        segment: EffectSegment<'_, impl FnMut(usize) -> Option<ProcessTiming>>,
    ) -> Result<SegmentReply, Fault> {
        let mut reply = SegmentReply {
            events: Events::default(),
            parameters: Parameters::default(),
            concealed_output: None,
        };
        reply.concealed_output = self.stage_effect_segment_with_outputs(
            segment,
            Some(&mut reply.events),
            Some(&mut reply.parameters),
        )?;
        Ok(reply)
    }

    /// Stage native PCM (with optional aligned stereo sidechain key for VST3
    /// `kAux` inputs) for a consumer that observes reply metadata on control.
    /// Validate the same output bounds without copying unused events and points.
    #[inline]
    pub fn stage_effect_pcm_segment(
        &mut self,
        segment: EffectSegment<'_, impl FnMut(usize) -> Option<ProcessTiming>>,
    ) -> Result<Option<(usize, usize)>, Fault> {
        self.stage_effect_segment_with_outputs(segment, None, None)
    }

    /// Stage native PCM alongside an optional sidechain key and capture
    /// validated segment-relative MIDI output events from the committed reply.
    #[inline]
    pub fn stage_effect_pcm_and_events_segment(
        &mut self,
        segment: EffectSegment<'_, impl FnMut(usize) -> Option<ProcessTiming>>,
        output_events: &mut Events,
    ) -> Result<Option<(usize, usize)>, Fault> {
        output_events.clear();
        self.stage_effect_segment_with_outputs(segment, Some(output_events), None)
    }

    #[inline]
    pub(super) fn stage_effect_segment_with_outputs(
        &mut self,
        segment: EffectSegment<'_, impl FnMut(usize) -> Option<ProcessTiming>>,
        output_events: Option<&mut Events>,
        output_parameters: Option<&mut Parameters>,
    ) -> Result<Option<(usize, usize)>, Fault> {
        let EffectSegment {
            frame_offset,
            input,
            sidechain,
            events,
            parameters,
            output,
            timing,
            origins,
        } = segment;
        let result = self.stage_segment_inner(
            EffectSegment {
                frame_offset,
                input,
                sidechain,
                events,
                parameters,
                output: &mut *output,
                timing,
                origins,
            },
            output_events,
            output_parameters,
        );
        if let Err(fault) = result {
            output.fill([0.0; 2]);
            return self.fail(fault);
        }
        result
    }

    #[inline]
    /// Call only after final host-format validation. Refusal terminates this
    /// epoch; consumed replies and foreign DSP are never rolled back/replayed.
    pub fn finish(&mut self, host_accepted: bool) -> Result<(), Fault> {
        self.finish_with_publish_timestamp(host_accepted, None)
    }

    /// Same final commit as [`Self::finish`], attaching an optional monotonic
    /// nanosecond timestamp captured at the exact queue commit point (`None`
    /// when the callback clock is unavailable).
    pub fn finish_with_publish_timestamp(
        &mut self,
        host_accepted: bool,
        published_at_ns: Option<u64>,
    ) -> Result<(), Fault> {
        if self.committed_quantum.is_none() {
            // Mark the first transition before any state can be accepted.
            self.revoked
                .quantum_serial
                .store(1, std::sync::atomic::Ordering::SeqCst);
        }
        if !host_accepted {
            return self.fail(Fault::Protocol);
        }
        if self.revoked.is_revoked() {
            return self.fail(Fault::Revoked);
        }
        let Some(stage) = self.staged.take() else {
            return self.fail(Fault::Protocol);
        };
        if stage.staged_frames != stage.expected_frames {
            return self.fail(Fault::Protocol);
        }
        let remaining = |authored: bool| {
            let capacity = if authored {
                MAX_AUTHORED_POINTS
            } else {
                MAX_PARAMETER_POINTS
            };
            capacity.saturating_sub(stage.input_parameters)
        };
        match stage.request {
            StagedRequestSource::None => {}
            StagedRequestSource::InInput(meta) => {
                let req = InputRequest {
                    block: self.state.input,
                    sidechain: self.state.input_sidechain.take(),
                    parameter_capacity: meta
                        .parameter_capacity
                        .min(remaining(meta.authored_program.is_some())),
                    authored_program: meta.authored_program,
                    manual_origin: meta.manual_origin,
                    editor_scope: meta.editor_scope,
                    published_at_ns,
                };
                if self.requests.push(req).is_err() {
                    return self.fail(Fault::Saturated);
                }
                self.revoked.wake_worker();
            }
            StagedRequestSource::Spilled => {
                self.staged_request.parameter_capacity = self
                    .staged_request
                    .parameter_capacity
                    .min(remaining(self.staged_request.authored_program.is_some()));
                self.staged_request.published_at_ns = published_at_ns;
                if self.requests.push(self.staged_request).is_err() {
                    return self.fail(Fault::Saturated);
                }
                self.revoked.wake_worker();
            }
        }
        if !self.state.position.is_multiple_of(u64::from(self.quantum)) {
            self.state.parameter_capacity = self
                .state
                .parameter_capacity
                .min(remaining(self.authored_origins.program.is_some()));
        } else {
            self.state.parameter_capacity = MAX_PARAMETER_POINTS;
        }
        self.committed_position = self.state.position;
        self.accepted_manual = stage.manual;
        self.accepted_editor = stage.editor;
        let quantum = if self.state.position.is_multiple_of(u64::from(self.quantum)) {
            CommittedQuantumState::Closed
        } else if let Some(key) = self.authored_origins.program {
            CommittedQuantumState::OpenProgram(key)
        } else {
            CommittedQuantumState::OpenUnprogrammed
        };
        // Identical observations carry no additional receipt or authority.
        if self.committed_quantum != Some(quantum) {
            self.revoked.publish_quantum(quantum);
            self.committed_quantum = Some(quantum);
        }
        if let Some(miss) = stage.concealed {
            self.revoked.publish_concealment(miss);
        }
        Ok(())
    }

    /// Consume the exact accepted point once, before the next physical
    /// callback. An unaccepted or revoked endpoint never exposes a marker.
    pub fn take_accepted_manual_parameter(&mut self) -> Option<AcceptedManualParameter> {
        self.accepted_manual
            .take()
            .filter(|_| !self.revoked.is_revoked())
    }

    /// Consume once before the next physical callback. Rejection, revocation
    /// and ending/replacing the control scope never return an old marker.
    pub fn take_accepted_editor_quantum(&mut self) -> Option<AcceptedEditorQuantum> {
        self.accepted_editor.take().filter(|marker| {
            self.revoked.editor_scope.load(Acquire) == ((marker.scope.get() << 1) | 1)
                && !self.revoked.is_revoked()
        })
    }
}

fn is_release_midi_event(event: &MidiEvent) -> bool {
    let status = event.bytes[0] & 0xf0;
    status == 0x80
        || (status == 0x90 && event.bytes[2] == 0)
        || (status == 0xb0
            && (matches!(event.bytes[1], 120 | 123)
                || (event.bytes[1] == 64 && event.bytes[2] < 64)))
}

fn is_sustain_off_midi_event(event: &MidiEvent) -> bool {
    event.len >= 3 && (event.bytes[0] & 0xf0) == 0xb0 && event.bytes[1] == 64 && event.bytes[2] < 64
}

fn push_channel_cleanup(
    merged: &mut InputEvents,
    cleanup_channels: u16,
    sustain_off_channels: u16,
) {
    for channel in 0u8..16 {
        let bit = 1u16 << channel;
        if (sustain_off_channels & bit) != 0 {
            let _ = merged.push(MidiEvent {
                frame: 0,
                bytes: [0xb0 | channel, 64, 0],
                len: 3,
                note_id: None,
                is_live: false,
            });
        }
        if (cleanup_channels & bit) != 0 {
            let _ = merged.push(MidiEvent {
                frame: 0,
                bytes: [0xb0 | channel, 123, 0],
                len: 3,
                note_id: None,
                is_live: false,
            });
        }
    }
}

fn merge_stale_releases(
    stale_releases: &Events,
    mut cleanup_channels: u16,
    mut sustain_off_channels: u16,
    current: &mut InputEvents,
) {
    if stale_releases.as_slice().is_empty() && cleanup_channels == 0 && sustain_off_channels == 0 {
        return;
    }
    let mut merged = InputEvents::default();
    let mut current_releases = 0usize;
    for event in current.as_slice() {
        if is_release_midi_event(event) {
            current_releases += 1;
        }
    }
    let stale_slice = stale_releases.as_slice();
    if cleanup_channels == 0
        && sustain_off_channels == 0
        && stale_slice.len().saturating_add(current_releases) <= MAX_EVENTS
    {
        // All stale and current releases fit verbatim within MAX_EVENTS.
        for &event in stale_slice {
            let _ = merged.push(event);
        }
        let free = MAX_EVENTS.saturating_sub(merged.as_slice().len());
        let mut non_release_budget = free.saturating_sub(current_releases);
        for &event in current.as_slice() {
            if merged.as_slice().len() >= MAX_EVENTS {
                break;
            }
            if is_release_midi_event(&event) {
                let _ = merged.push(event);
            } else if non_release_budget > 0 && merged.push(event).is_ok() {
                non_release_budget -= 1;
            }
        }
        *current = merged;
        return;
    }

    // Overflow: collapse stale releases into per-channel CC 123 (+ CC 64=0 for
    // sustain-off) so every affected channel is cleanly silenced within MAX_EVENTS.
    for event in stale_slice {
        let bit = 1u16 << (event.bytes[0] & 0x0f);
        cleanup_channels |= bit;
        if is_sustain_off_midi_event(event) {
            sustain_off_channels |= bit;
        }
    }
    let collapsed_count =
        (cleanup_channels.count_ones() + sustain_off_channels.count_ones()) as usize;
    if collapsed_count.saturating_add(current_releases) <= MAX_EVENTS {
        push_channel_cleanup(&mut merged, cleanup_channels, sustain_off_channels);
        let free = MAX_EVENTS.saturating_sub(merged.as_slice().len());
        let mut non_release_budget = free.saturating_sub(current_releases);
        for &event in current.as_slice() {
            if merged.as_slice().len() >= MAX_EVENTS {
                break;
            }
            if is_release_midi_event(&event) {
                let _ = merged.push(event);
            } else if non_release_budget > 0 && merged.push(event).is_ok() {
                non_release_budget -= 1;
            }
        }
    } else {
        // Extreme burst: also fold current releases into per-channel CC 123 / CC 64=0
        // (at most 32 events total, always fitting inside MAX_EVENTS = 64).
        for event in current.as_slice() {
            if is_release_midi_event(event) {
                let bit = 1u16 << (event.bytes[0] & 0x0f);
                cleanup_channels |= bit;
                if is_sustain_off_midi_event(event) {
                    sustain_off_channels |= bit;
                }
            }
        }
        push_channel_cleanup(&mut merged, cleanup_channels, sustain_off_channels);
        for &event in current.as_slice() {
            if merged.as_slice().len() >= MAX_EVENTS {
                break;
            }
            if !is_release_midi_event(&event) {
                let _ = merged.push(event);
            }
        }
    }
    *current = merged;
}

pub(super) fn stage_reply(
    replies: &mut Consumer<OutputReply>,
    revoked: &Revocation,
    binding: Binding,
    quantum: u16,
    conceal_output_gap: bool,
    state: &mut State,
    expected: u64,
) -> Result<(), Fault> {
    // Count unanswered gaps on entry. Ordered late replies free capacity for
    // later quanta. At the full backlog only an on-time reply can recover.
    let outstanding = expected
        .checked_sub(state.next_output_reply)
        .ok_or(Fault::Protocol)?;
    let mut stale_releases: Option<Events> = None;
    let mut stale_cleanup_channels = 0u16;
    let mut stale_sustain_off_channels = 0u16;
    // At most MAX_CONCEALED_OUTPUT_GAPS stale replies and the current reply can
    // be consumed in one callback. Validate every sequence before discarding its PCM and facts.
    for _ in 0..=MAX_CONCEALED_OUTPUT_GAPS {
        match replies.read_chunk(1) {
            Ok(chunk) => {
                // Validate in place. The ring owns the complete reply until
                // commit, so only copy the active payload into callback state.
                let reply = chunk.as_slices().0.first().ok_or(Fault::Protocol)?;
                reply.valid(binding, quantum, state.next_output_reply)?;
                let sequence = state.next_output_reply;
                state.next_output_reply = sequence.checked_add(1).ok_or(Fault::Exhausted)?;
                if sequence == expected {
                    let source = &reply.block;
                    let output = &mut state.output.block;
                    output.reset_for_quantum(binding, quantum, sequence, source.first_frame);
                    let frames = usize::from(quantum);
                    output.pcm[..frames].copy_from_slice(&source.pcm[..frames]);
                    output.events.len = source.events.len;
                    output.events.values[..source.events.len]
                        .copy_from_slice(source.events.as_slice());
                    output.parameters.copy_validated(&source.parameters);
                    output.timing = source.timing;
                    state.output.manual = reply.manual;
                    state.output.editor = reply.editor;
                    chunk.commit_all();
                    if let Some(stale) = stale_releases.as_ref() {
                        merge_stale_releases(
                            stale,
                            stale_cleanup_channels,
                            stale_sustain_off_channels,
                            &mut output.events,
                        );
                    }
                    state.output_event_cursor = 0;
                    state.output_parameter_cursor = 0;
                    state.output_gap = false;
                    return Ok(());
                }
                for &event in reply.block.events.as_slice() {
                    if is_release_midi_event(&event) {
                        let mut deferred = event;
                        deferred.frame = 0;
                        let stale = stale_releases.get_or_insert_with(Events::default);
                        if stale.push(deferred).is_err() {
                            let bit = 1u16 << (deferred.bytes[0] & 0x0f);
                            stale_cleanup_channels |= bit;
                            if is_sustain_off_midi_event(&deferred) {
                                stale_sustain_off_channels |= bit;
                            }
                        }
                    }
                }
                chunk.commit_all();
            }
            Err(_) if conceal_output_gap && outstanding < u64::from(MAX_CONCEALED_OUTPUT_GAPS) => {
                state.output.block.reset_for_quantum(binding, quantum, 0, 0);
                state.output.block.pcm[..usize::from(quantum)].fill([0.0; 2]);
                if let Some(stale) = stale_releases.as_ref() {
                    merge_stale_releases(
                        stale,
                        stale_cleanup_channels,
                        stale_sustain_off_channels,
                        &mut state.output.block.events,
                    );
                }
                state.output.manual = None;
                state.output.editor = None;
                state.output_event_cursor = 0;
                state.output_parameter_cursor = 0;
                state.output_gap = true;
                return Ok(());
            }
            Err(_) => {
                revoked.record_deadline_miss(expected);
                return Err(Fault::MissingOutput);
            }
        }
    }
    Err(Fault::Protocol)
}

#[cfg(test)]
mod merge_stale_releases_tests {
    use super::*;

    fn note_off(frame: u16, channel: u8, pitch: u8) -> MidiEvent {
        MidiEvent {
            frame,
            bytes: [0x80 | (channel & 0x0f), pitch, 0],
            len: 3,
            note_id: None,
            is_live: false,
        }
    }

    fn sustain_off(frame: u16, channel: u8) -> MidiEvent {
        MidiEvent {
            frame,
            bytes: [0xb0 | (channel & 0x0f), 64, 0],
            len: 3,
            note_id: None,
            is_live: false,
        }
    }

    #[test]
    fn overflowed_stale_releases_collapse_to_cc123_and_sustain_off_preserving_current_releases() {
        let mut stale = Events::default();
        for i in 0..MAX_EVENTS {
            let channel = (i % 4) as u8;
            let event = if i == 5 {
                sustain_off(0, 2)
            } else {
                note_off(0, channel, 48 + (i % 24) as u8)
            };
            stale.push(event).unwrap();
        }
        // Channel 5 overflowed stale_releases and latched cleanup_channels.
        let cleanup_channels = 1u16 << 5;
        let mut current = InputEvents::default();
        for i in 0..10 {
            current
                .push(note_off(4 + i as u16, 7, 60 + i as u8))
                .unwrap();
        }

        merge_stale_releases(&stale, cleanup_channels, 0, &mut current);
        let events = current.as_slice();
        assert!(events.len() <= MAX_EVENTS);
        // Channels 0,1,2,3,5 all receive frame-0 CC 123, channel 2 receives frame-0 CC 64=0.
        for ch in [0u8, 1, 2, 3, 5] {
            assert!(
                events
                    .iter()
                    .any(|e| e.frame == 0 && e.bytes == [0xb0 | ch, 123, 0]),
                "missing CC 123 on channel {ch}"
            );
        }
        assert!(
            events
                .iter()
                .any(|e| e.frame == 0 && e.bytes == [0xb0 | 2, 64, 0])
        );
        // All 10 current NoteOffs on channel 7 are preserved verbatim.
        let ch7_offs = events.iter().filter(|e| e.bytes[0] == (0x80 | 7)).count();
        assert_eq!(ch7_offs, 10);
    }

    #[test]
    fn combined_stale_and_current_release_burst_never_drops_channel_cleanup() {
        let mut stale = Events::default();
        for i in 0..40 {
            stale
                .push(note_off(0, (i % 16) as u8, 40 + (i % 32) as u8))
                .unwrap();
        }
        let mut current = InputEvents::default();
        for i in 0..50 {
            let ev = if i == 0 {
                sustain_off(2, 15)
            } else {
                note_off(2 + i as u16, (i % 16) as u8, 60 + (i % 20) as u8)
            };
            current.push(ev).unwrap();
        }
        merge_stale_releases(&stale, 0, 0, &mut current);
        let events = current.as_slice();
        assert!(events.len() <= MAX_EVENTS);
        // Every channel 0..16 gets CC 123 at frame 0, and channel 15 gets CC 64=0.
        for ch in 0u8..16 {
            assert!(
                events
                    .iter()
                    .any(|e| e.frame == 0 && e.bytes == [0xb0 | ch, 123, 0]),
                "missing CC 123 on channel {ch}"
            );
        }
        assert!(
            events
                .iter()
                .any(|e| e.frame == 0 && e.bytes == [0xb0 | 15, 64, 0])
        );
    }

    #[test]
    fn aligned_fast_path_and_misaligned_spill_preserve_pcm_sidechain_and_events() {
        let binding = Binding {
            root: 1,
            instance: 2,
            graph: 3,
            epoch: 4,
        };
        let quantum: u16 = 8;
        let (_control, mut cb, mut worker) =
            native_pcm_channel_from_completed_prefix(binding, quantum, 0).unwrap();

        // 1. Aligned full-quantum callbacks (exercises fast path + InInput zero-spill push).
        let mut out_events = Events::default();
        for seq in 0..4_u64 {
            let input: [[f32; 2]; 8] = std::array::from_fn(|i| {
                let v = (seq as f32) * 10.0 + i as f32;
                [v, -v]
            });
            let key: [[f32; 2]; 8] = std::array::from_fn(|i| [0.5 + i as f32, 0.25]);
            let mut output = [[9.0_f32; 2]; 8];
            cb.begin_physical_callback(8).unwrap();
            let concealed = cb
                .stage_effect_pcm_and_events_segment(
                    EffectSegment {
                        frame_offset: 0,
                        input: &input,
                        sidechain: Some(&key),
                        events: &[],
                        parameters: &[],
                        output: &mut output,
                        timing: SegmentTiming {
                            playing: Some(true),
                            at: |_| None,
                        },
                        origins: EffectSegmentOrigins::default(),
                    },
                    &mut out_events,
                )
                .unwrap();
            assert_eq!(concealed, None);
            cb.finish(true).unwrap();
            if seq < 2 {
                assert_eq!(output, [[0.0; 2]; 8]);
                assert!(out_events.as_slice().is_empty());
            } else {
                let expected_seq = seq - 2;
                for (i, frame) in output.iter().enumerate() {
                    let v = (expected_seq as f32) * 10.0 + i as f32;
                    assert_eq!(*frame, [v * 2.0, -v * 2.0]);
                }
                assert_eq!(out_events.as_slice().len(), 1);
                assert_eq!(out_events.as_slice()[0].frame, 3);
            }

            let req = worker.receive_request().unwrap().unwrap();
            assert_eq!(req.block.sequence, seq);
            assert_eq!(&req.block.pcm[..8], &input);
            assert_eq!(&req.sidechain.unwrap()[..8], &key);
            let mut reply = Block::empty(binding, quantum);
            reply.sequence = seq;
            reply.first_frame = seq * u64::from(quantum);
            for i in 0..8 {
                reply.pcm[i] = [req.block.pcm[i][0] * 2.0, req.block.pcm[i][1] * 2.0];
            }
            reply.events.push(note_off(3, 0, 60)).unwrap();
            worker.complete(reply).unwrap();
        }

        // 2. Misaligned callback: 4 frames open quantum 4, then 8 frames close quantum 4
        //    and open quantum 5 (exercises StagedRequestSource::InInput -> Spilled).
        let q4_a: [[f32; 2]; 4] = [[100.0, -100.0]; 4];
        let q4_b_and_q5_a: [[f32; 2]; 8] = [
            [101.0, -101.0],
            [102.0, -102.0],
            [103.0, -103.0],
            [104.0, -104.0],
            [200.0, -200.0],
            [201.0, -201.0],
            [202.0, -202.0],
            [203.0, -203.0],
        ];
        let mut out4 = [[0.0; 2]; 4];
        cb.begin_physical_callback(4).unwrap();
        cb.stage_effect_pcm_and_events_segment(
            EffectSegment {
                frame_offset: 0,
                input: &q4_a,
                sidechain: None,
                events: &[],
                parameters: &[],
                output: &mut out4,
                timing: SegmentTiming {
                    playing: Some(true),
                    at: |_| None,
                },
                origins: EffectSegmentOrigins::default(),
            },
            &mut out_events,
        )
        .unwrap();
        cb.finish(true).unwrap();

        let mut out8 = [[0.0; 2]; 8];
        cb.begin_physical_callback(8).unwrap();
        cb.stage_effect_pcm_and_events_segment(
            EffectSegment {
                frame_offset: 0,
                input: &q4_b_and_q5_a,
                sidechain: None,
                events: &[],
                parameters: &[],
                output: &mut out8,
                timing: SegmentTiming {
                    playing: Some(true),
                    at: |_| None,
                },
                origins: EffectSegmentOrigins::default(),
            },
            &mut out_events,
        )
        .unwrap();
        cb.finish(true).unwrap();

        let req4 = worker.receive_request().unwrap().unwrap();
        assert_eq!(req4.block.sequence, 4);
        assert_eq!(&req4.block.pcm[..4], &q4_a);
        assert_eq!(&req4.block.pcm[4..8], &q4_b_and_q5_a[..4]);
    }
}
