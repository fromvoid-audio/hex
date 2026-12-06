use super::*;

pub(in crate::playback) fn with_shifted_observer<R>(
    observer: Option<&mut crate::NodeSignalObserver<'_>>,
    offset: usize,
    render: impl FnOnce(Option<&mut crate::NodeSignalObserver<'_>>) -> R,
) -> R {
    match observer {
        Some(inner) if offset != 0 => {
            let mut shifted = crate::ShiftedNodeSignalObserver::new(inner, offset);
            render(Some(&mut shifted))
        }
        other => render(other),
    }
}

/// Report a render part's project signals at their callback-relative offset.
pub(in crate::playback) fn with_part_offset<'a, 'observer, R>(
    project: Option<&mut crate::ProjectOutputTap<'a, 'observer>>,
    offset: usize,
    render: impl FnOnce(Option<&mut crate::ProjectOutputTap<'a, 'observer>>) -> R,
) -> R {
    match project {
        Some(tap) => {
            let previous = tap.part_offset();
            tap.replace_part_offset(previous.saturating_add(offset));
            let result = render(Some(&mut *tap));
            tap.replace_part_offset(previous);
            result
        }
        None => render(None),
    }
}

/// Foreign endpoints stage one physical callback; a declicked render part
/// reports its segments at their callback-relative offset.
pub(in crate::playback) struct ShiftedForeign<'a> {
    pub(in crate::playback) inner: &'a mut dyn hex_lattice::foreign::ForeignProcessors,
    pub(in crate::playback) offset: usize,
}

impl hex_lattice::foreign::ForeignProcessors for ShiftedForeign<'_> {
    fn returns_post_trim(&self, node: hex_lattice::foreign::ForeignProcessorNode<'_>) -> bool {
        self.inner.returns_post_trim(node)
    }
    fn process_segment(
        &mut self,
        node: hex_lattice::foreign::ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [Frame],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), hex_lattice_contract::DeviceContractError> {
        self.inner.process_segment(
            node,
            self.offset.saturating_add(frame_offset),
            frames,
            clock,
        )
    }
    fn process_segment_with_parameters(
        &mut self,
        node: hex_lattice::foreign::ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [Frame],
        parameters: &[hex_lattice_contract::ForeignParameterPoint],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), hex_lattice_contract::DeviceContractError> {
        self.process_segment_with_notes(node, frame_offset, frames, parameters, &[], clock)
    }
    fn process_segment_with_notes(
        &mut self,
        node: hex_lattice::foreign::ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [Frame],
        parameters: &[hex_lattice_contract::ForeignParameterPoint],
        notes: &[hex_lattice::foreign::ForeignNote],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), hex_lattice_contract::DeviceContractError> {
        self.inner.process_segment_with_notes(
            node,
            self.offset.saturating_add(frame_offset),
            frames,
            parameters,
            notes,
            clock,
        )
    }
    fn process_segment_with_sidechain(
        &mut self,
        node: hex_lattice::foreign::ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [Frame],
        sidechain: &[Frame],
        parameters: &[hex_lattice_contract::ForeignParameterPoint],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), hex_lattice_contract::DeviceContractError> {
        self.inner.process_segment_with_sidechain(
            node,
            self.offset.saturating_add(frame_offset),
            frames,
            sidechain,
            parameters,
            clock,
        )
    }
    fn process_segment_with_modulation(
        &mut self,
        node: hex_lattice::foreign::ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [Frame],
        lane: hex_lattice::foreign::ForeignModulationSamples<'_>,
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), hex_lattice_contract::DeviceContractError> {
        let Some(offset) = self.offset.checked_add(frame_offset) else {
            self.inner.reject_callback();
            frames.fill([0.0; 2]);
            return Err(hex_lattice_contract::DeviceContractError::ForeignProcessingFailed);
        };
        self.inner
            .process_segment_with_modulation(node, offset, frames, lane, clock)
    }
    fn process_segment_with_modulations(
        &mut self,
        node: hex_lattice::foreign::ForeignProcessorNode<'_>,
        frame_offset: usize,
        frames: &mut [Frame],
        lanes: &[hex_lattice::foreign::ForeignModulationSamples<'_>],
        notes: &[hex_lattice::foreign::ForeignNote],
        clock: Option<&dyn hex_lattice::NativeInstrumentClock>,
    ) -> Result<(), hex_lattice_contract::DeviceContractError> {
        let Some(offset) = self.offset.checked_add(frame_offset) else {
            self.inner.reject_callback();
            frames.fill([0.0; 2]);
            return Err(hex_lattice_contract::DeviceContractError::ForeignProcessingFailed);
        };
        self.inner
            .process_segment_with_modulations(node, offset, frames, lanes, notes, clock)
    }
    fn drain_output_notes(
        &mut self,
        node: hex_lattice::foreign::ForeignProcessorNode<'_>,
        out: &mut hex_lattice::foreign::ForeignOutputEvents,
    ) -> Result<usize, hex_lattice_contract::DeviceContractError> {
        if self.offset == 0 {
            return self.inner.drain_output_notes(node, out);
        }
        let mut raw = hex_lattice::foreign::ForeignOutputEvents::new();
        let _ = self.inner.drain_output_notes(node, &mut raw)?;
        let shift = u16::try_from(self.offset).unwrap_or(u16::MAX);
        let mut pushed = 0;
        for mut note in raw.as_slice().iter().copied() {
            note.frame = note.frame.saturating_sub(shift);
            if !out.push(note) {
                return Err(hex_lattice_contract::DeviceContractError::RuntimeBudgetExceeded);
            }
            pushed += 1;
        }
        Ok(pushed)
    }
    fn read_auxiliary_output(
        &mut self,
        node: hex_lattice::foreign::ForeignProcessorNode<'_>,
        bus_index: usize,
        frame_offset: usize,
        dst: &mut [Frame],
    ) -> Result<bool, hex_lattice_contract::DeviceContractError> {
        let Some(offset) = self.offset.checked_add(frame_offset) else {
            self.inner.reject_callback();
            dst.fill([0.0; 2]);
            return Err(hex_lattice_contract::DeviceContractError::ForeignProcessingFailed);
        };
        self.inner
            .read_auxiliary_output(node, bus_index, offset, dst)
    }
    fn committed_tail_is_drained(
        &self,
        node: hex_lattice::foreign::ForeignProcessorNode<'_>,
    ) -> bool {
        self.inner.committed_tail_is_drained(node)
    }
    fn reject_callback(&mut self) {
        self.inner.reject_callback();
    }
}

/// The legacy finite cursor at the donor cursor's Arrangement beat when the
/// tempo map changed (Pulse #4118, #4135); an unchanged map keeps the frame.
/// Every legacy cursor handoff (linear, promotion, demotion and transport
/// copy) uses it. Frame zero remains beat zero even without timing metadata. A cursor
/// inside the donor's active loop that remaps at or after the candidate loop
/// end wraps by whole loop lengths, as the finite loop renderer does. Linear
/// MIDI renders statelessly from the cursor, so a held note continues as the
/// candidate's occurrence at that beat and ends at its remapped gate.
pub(in crate::playback) fn remapped_linear_position(
    next: &Project,
    previous: &Project,
    position: u64,
) -> Result<u64, PlaybackHandoffError> {
    use crate::MidiTiming as _;
    let conversion = || PlaybackHandoffError::Session(crate::SessionPlaybackError::TempoConversion);
    if position == 0 || next.tempo_map == previous.tempo_map {
        return Ok(position);
    }
    let (Some(new_timing), Some(old_timing)) =
        (next.midi_volume_timing(), previous.midi_volume_timing())
    else {
        return Err(conversion());
    };
    let beat = old_timing
        .frame_to_beat(position)
        .map_err(|_| conversion())?;
    let frame = new_timing.beat_to_frame(beat).map_err(|_| conversion())?;
    let looped = previous
        .loop_region()
        .is_some_and(|region| region.enabled() && position < region.end());
    let Some(region) = next
        .loop_region()
        .filter(|region| looped && region.enabled() && frame >= region.end())
    else {
        return Ok(frame);
    };
    let length = region
        .end()
        .checked_sub(region.start())
        .filter(|length| *length > 0)
        .ok_or_else(conversion)?;
    let offset = frame.checked_sub(region.start()).ok_or_else(conversion)?;
    Ok(region.start() + offset % length)
}
