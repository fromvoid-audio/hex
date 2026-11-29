use super::*;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct RoutedOccurrence {
    occurrence_id: u64,
    zone_gain: f32,
    note_off_sent: bool,
}

impl RoutedOccurrence {
    pub(super) const EMPTY: Self = Self {
        occurrence_id: 0,
        zone_gain: 1.0,
        note_off_sent: false,
    };
}

pub(super) struct BranchRuntime {
    pub(super) branch_id: NonZeroU64,
    pub(super) device_id: NonZeroU64,
    pub(super) gain: f32,
    pub(super) zone: InstrumentRackZone,
    pub(super) compensation_delay_frames: u32,
    pub(super) runtime: Box<dyn MutableInstrumentRuntime>,
    pub(super) delay: Option<RackCompensationDelay>,
    pub(super) routed_occurrences: [RoutedOccurrence; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES],
    pub(super) routed_len: usize,
    pub(super) attenuated_count: usize,
}

pub(super) struct InstrumentRackRuntime {
    pub(super) rack_id: NonZeroU64,
    pub(super) overlap_policy: InstrumentRackOverlapPolicy,
    pub(super) sample_rate: u32,
    pub(super) max_events_per_block: usize,
    pub(super) supports_occurrence_gain: bool,
    pub(super) supports_active_occurrence_ids: bool,
    pub(super) branches: [Option<BranchRuntime>; INSTRUMENT_RACK_BRANCH_COUNT],
    pub(super) branch_scratch: [StereoFrame; INSTRUMENT_RACK_CHUNK_FRAMES],
    pub(super) scratch_dirty: bool,
}

impl InstrumentRackRuntime {
    fn evaluate_branch_gains(
        &self,
        pitch: u8,
        velocity: u8,
    ) -> [Option<f32>; INSTRUMENT_RACK_BRANCH_COUNT] {
        let g0 = self.branches[0]
            .as_ref()
            .and_then(|b| b.zone.evaluate_gain(pitch, velocity));
        let g1 = match self.overlap_policy {
            InstrumentRackOverlapPolicy::Layer => self.branches[1]
                .as_ref()
                .and_then(|b| b.zone.evaluate_gain(pitch, velocity)),
            InstrumentRackOverlapPolicy::ExclusiveFirstMatch => {
                if g0.is_some() {
                    None
                } else {
                    self.branches[1]
                        .as_ref()
                        .and_then(|b| b.zone.evaluate_gain(pitch, velocity))
                }
            }
        };
        [g0, g1]
    }

    #[inline]
    fn find_routed(slots: &[RoutedOccurrence], len: usize, occurrence_id: u64) -> Option<usize> {
        slots[..len]
            .iter()
            .position(|entry| entry.occurrence_id == occurrence_id)
    }

    fn filter_events_for_branch(
        &self,
        branch_index: usize,
        routed: &mut [RoutedOccurrence; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES],
        routed_len: &mut usize,
        attenuated_count: &mut usize,
        events: &[NativeInstrumentEvent],
        out: &mut [NativeInstrumentEvent],
    ) -> Result<usize, NativeInstrumentRuntimeError> {
        let mut len = 0_usize;
        for &event in events {
            match event {
                NativeInstrumentEvent::NoteOn {
                    occurrence_id,
                    pitch,
                    velocity,
                    ..
                } => {
                    let gains = self.evaluate_branch_gains(pitch, velocity);
                    if let Some(zone_gain) = gains[branch_index] {
                        let new_attenuated = usize::from(zone_gain < 1.0);
                        if let Some(existing) =
                            Self::find_routed(routed, *routed_len, occurrence_id)
                        {
                            let old_attenuated = usize::from(routed[existing].zone_gain < 1.0);
                            *attenuated_count = *attenuated_count + new_attenuated - old_attenuated;
                            routed[existing] = RoutedOccurrence {
                                occurrence_id,
                                zone_gain,
                                note_off_sent: false,
                            };
                        } else if *routed_len < routed.len() {
                            routed[*routed_len] = RoutedOccurrence {
                                occurrence_id,
                                zone_gain,
                                note_off_sent: false,
                            };
                            *routed_len += 1;
                            *attenuated_count += new_attenuated;
                        } else {
                            return Err(
                                NativeInstrumentRuntimeError::ActiveOccurrenceCapacityExceeded,
                            );
                        }
                        if len >= out.len() {
                            return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
                        }
                        out[len] = event;
                        len += 1;
                    }
                }
                NativeInstrumentEvent::NoteOff { occurrence_id, .. } => {
                    if let Some(slot) = Self::find_routed(routed, *routed_len, occurrence_id) {
                        let entry = &mut routed[slot];
                        if !entry.note_off_sent {
                            entry.note_off_sent = true;
                            if len >= out.len() {
                                return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
                            }
                            out[len] = event;
                            len += 1;
                        }
                    }
                }
                NativeInstrumentEvent::NotePressure { occurrence_id, .. }
                | NativeInstrumentEvent::NotePitchBend { occurrence_id, .. }
                | NativeInstrumentEvent::NoteTimbre { occurrence_id, .. } => {
                    if Self::find_routed(routed, *routed_len, occurrence_id.get()).is_some() {
                        if len >= out.len() {
                            return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
                        }
                        out[len] = event;
                        len += 1;
                    }
                }
                NativeInstrumentEvent::Expression { .. }
                | NativeInstrumentEvent::ControlChange { .. }
                | NativeInstrumentEvent::PitchBend { .. } => {
                    if len >= out.len() {
                        return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
                    }
                    out[len] = event;
                    len += 1;
                }
            }
        }
        Ok(len)
    }

    fn build_branch_gains(
        routed: &[RoutedOccurrence],
        routed_len: usize,
        attenuated_count: usize,
        caller_gains: &[NativeInstrumentOccurrenceGain],
        chunk_len: usize,
        out: &mut [NativeInstrumentOccurrenceGain; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES],
    ) -> usize {
        if caller_gains.is_empty() && attenuated_count == 0 {
            return 0;
        }
        let mut len = 0_usize;
        let span = chunk_len.max(1) as u64;
        for &g in caller_gains {
            let Some(slot) = Self::find_routed(routed, routed_len, g.occurrence_id()) else {
                continue;
            };
            let entry = routed[slot];
            let combined = if entry.zone_gain < 1.0 {
                g.with_attenuation(
                    f64::from(entry.zone_gain),
                    f64::from(entry.zone_gain),
                    span,
                    0,
                )
                .unwrap_or(g)
            } else {
                g
            };
            if len < out.len() {
                out[len] = combined;
                len += 1;
            }
        }
        if attenuated_count > 0 {
            for entry in &routed[..routed_len] {
                if entry.zone_gain < 1.0
                    && !caller_gains
                        .iter()
                        .any(|g| g.occurrence_id() == entry.occurrence_id)
                    && len < out.len()
                    && let Ok(gain) = NativeInstrumentOccurrenceGain::new(
                        entry.occurrence_id,
                        f64::from(entry.zone_gain),
                        f64::from(entry.zone_gain),
                        span,
                        0,
                    )
                {
                    out[len] = gain;
                    len += 1;
                }
            }
        }
        len
    }

    fn prune_finished_routed(branch: &mut BranchRuntime) {
        if branch.routed_len == 0 {
            return;
        }
        if branch.runtime.is_quiescent() {
            branch.routed_len = 0;
            branch.attenuated_count = 0;
            return;
        }
        if branch.runtime.supports_active_occurrence_ids() {
            let mut active = [0_u64; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES];
            if let Ok(n) = branch.runtime.active_occurrence_ids(&mut active) {
                let active_slice = &active[..n];
                let mut i = 0;
                while i < branch.routed_len {
                    let entry = branch.routed_occurrences[i];
                    if entry.note_off_sent && !active_slice.contains(&entry.occurrence_id) {
                        if entry.zone_gain < 1.0 {
                            branch.attenuated_count = branch.attenuated_count.saturating_sub(1);
                        }
                        branch.routed_len -= 1;
                        branch.routed_occurrences[i] = branch.routed_occurrences[branch.routed_len];
                    } else {
                        i += 1;
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn run_branch(
        branch: &mut BranchRuntime,
        branch_events: &[NativeInstrumentEvent],
        supports_occurrence_gain: bool,
        active_gains: &[NativeInstrumentOccurrenceGain],
        chunk_len: usize,
        chunk_clock_ref: Option<&dyn NativeInstrumentClock>,
        resources: &dyn crate::DeviceResources,
        branch_scratch: &mut [StereoFrame; INSTRUMENT_RACK_CHUNK_FRAMES],
        scratch_dirty: &mut bool,
        out_slice: &mut [StereoFrame],
    ) {
        let zero_event_quiescent = branch_events.is_empty() && branch.runtime.is_quiescent();
        let delay_quiet = branch
            .delay
            .as_ref()
            .is_none_or(RackCompensationDelay::is_quiet);
        if zero_event_quiescent && delay_quiet {
            if *scratch_dirty {
                branch_scratch[..chunk_len].fill([0.0; 2]);
                *scratch_dirty = false;
            }
            branch
                .runtime
                .process_block_with_clock_and_occurrence_gains(
                    &[],
                    &mut branch_scratch[..chunk_len],
                    chunk_clock_ref,
                    &[],
                    resources,
                );
            Self::prune_finished_routed(branch);
            return;
        }

        let scratch = &mut branch_scratch[..chunk_len];
        if *scratch_dirty {
            scratch.fill([0.0; 2]);
        }
        *scratch_dirty = true;

        if supports_occurrence_gain && (!active_gains.is_empty() || branch.attenuated_count > 0) {
            if let Ok(dummy_gain) = NativeInstrumentOccurrenceGain::new(1, 1.0, 1.0, 1, 0) {
                let mut branch_gains_buf = [dummy_gain; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES];
                let b_gains_len = Self::build_branch_gains(
                    &branch.routed_occurrences,
                    branch.routed_len,
                    branch.attenuated_count,
                    active_gains,
                    chunk_len,
                    &mut branch_gains_buf,
                );
                branch
                    .runtime
                    .process_block_with_clock_and_occurrence_gains(
                        branch_events,
                        scratch,
                        chunk_clock_ref,
                        &branch_gains_buf[..b_gains_len],
                        resources,
                    );
            } else {
                return;
            }
        } else {
            branch
                .runtime
                .process_block_with_clock_and_occurrence_gains(
                    branch_events,
                    scratch,
                    chunk_clock_ref,
                    &[],
                    resources,
                );
        }
        Self::prune_finished_routed(branch);
        if let Some(delay) = &mut branch.delay {
            delay.process(scratch);
        }
        let gain = branch.gain;
        if gain != 0.0 {
            for (dst, &src) in out_slice.iter_mut().zip(scratch.iter()) {
                dst[0] += src[0] * gain;
                dst[1] += src[1] * gain;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dispatch_chunk_events<const EV_CAP: usize>(
        &mut self,
        active_events: &[NativeInstrumentEvent],
        chunk_len: usize,
        out_slice: &mut [StereoFrame],
        chunk_clock_ref: Option<&dyn NativeInstrumentClock>,
        active_gains: &[NativeInstrumentOccurrenceGain],
        resources: &dyn crate::DeviceResources,
    ) {
        // Pre-evaluate branch routing before mutating each branch runtime so
        // ExclusiveFirstMatch inspects both branches deterministically.
        let mut branch_events_buf = [[NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; EV_CAP]; INSTRUMENT_RACK_BRANCH_COUNT];
        let mut branch_event_lens = [0_usize; INSTRUMENT_RACK_BRANCH_COUNT];
        let mut next_routed = [[RoutedOccurrence::EMPTY; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES];
            INSTRUMENT_RACK_BRANCH_COUNT];
        let mut next_routed_lens = [0_usize; INSTRUMENT_RACK_BRANCH_COUNT];
        let mut next_attenuated = [0_usize; INSTRUMENT_RACK_BRANCH_COUNT];
        for index in 0..INSTRUMENT_RACK_BRANCH_COUNT {
            if let Some(branch) = &self.branches[index] {
                let rlen = branch.routed_len;
                next_routed[index][..rlen].copy_from_slice(&branch.routed_occurrences[..rlen]);
                next_routed_lens[index] = rlen;
                next_attenuated[index] = branch.attenuated_count;
                if let Ok(n) = self.filter_events_for_branch(
                    index,
                    &mut next_routed[index],
                    &mut next_routed_lens[index],
                    &mut next_attenuated[index],
                    active_events,
                    &mut branch_events_buf[index],
                ) {
                    branch_event_lens[index] = n;
                }
            }
        }

        let supports_occurrence_gain = self.supports_occurrence_gain;
        for index in 0..INSTRUMENT_RACK_BRANCH_COUNT {
            let Some(branch) = self.branches[index].as_mut() else {
                continue;
            };
            let rlen = next_routed_lens[index];
            branch.routed_occurrences[..rlen].copy_from_slice(&next_routed[index][..rlen]);
            branch.routed_len = rlen;
            branch.attenuated_count = next_attenuated[index];
            Self::run_branch(
                branch,
                &branch_events_buf[index][..branch_event_lens[index]],
                supports_occurrence_gain,
                active_gains,
                chunk_len,
                chunk_clock_ref,
                resources,
                &mut self.branch_scratch,
                &mut self.scratch_dirty,
                out_slice,
            );
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn process_chunk_with_events(
        &mut self,
        events: &[NativeInstrumentEvent],
        event_cursor: &mut usize,
        chunk_start: usize,
        chunk_len: usize,
        chunk_end: usize,
        out_slice: &mut [StereoFrame],
        chunk_clock_ref: Option<&dyn NativeInstrumentClock>,
        active_gains: &[NativeInstrumentOccurrenceGain],
        resources: &dyn crate::DeviceResources,
    ) {
        // Common single-chunk case (`chunk_start == 0`): event frame offsets are
        // already chunk-local, so borrow `events` directly without copying.
        if chunk_start == 0 {
            let start = *event_cursor;
            while *event_cursor < events.len() && events[*event_cursor].frame_offset() < chunk_end {
                *event_cursor += 1;
            }
            let active_events = &events[start..*event_cursor];
            if active_events.len() <= 16 {
                self.dispatch_chunk_events::<16>(
                    active_events,
                    chunk_len,
                    out_slice,
                    chunk_clock_ref,
                    active_gains,
                    resources,
                );
            } else {
                self.dispatch_chunk_events::<INSTRUMENT_RACK_MAX_EVENTS_PER_BLOCK>(
                    active_events,
                    chunk_len,
                    out_slice,
                    chunk_clock_ref,
                    active_gains,
                    resources,
                );
            }
            return;
        }
        let mut chunk_events = [NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; INSTRUMENT_RACK_MAX_EVENTS_PER_BLOCK];
        let mut chunk_event_len = 0_usize;
        while *event_cursor < events.len() && events[*event_cursor].frame_offset() < chunk_end {
            if chunk_event_len < chunk_events.len() {
                let local_offset = events[*event_cursor]
                    .frame_offset()
                    .saturating_sub(chunk_start);
                chunk_events[chunk_event_len] =
                    shift_event_offset(events[*event_cursor], local_offset);
                chunk_event_len += 1;
            }
            *event_cursor += 1;
        }
        let active_events = &chunk_events[..chunk_event_len];
        if active_events.len() <= 16 {
            self.dispatch_chunk_events::<16>(
                active_events,
                chunk_len,
                out_slice,
                chunk_clock_ref,
                active_gains,
                resources,
            );
        } else {
            self.dispatch_chunk_events::<INSTRUMENT_RACK_MAX_EVENTS_PER_BLOCK>(
                active_events,
                chunk_len,
                out_slice,
                chunk_clock_ref,
                active_gains,
                resources,
            );
        }
    }
}

pub(super) fn shift_event_offset(
    event: NativeInstrumentEvent,
    local_offset: usize,
) -> NativeInstrumentEvent {
    match event {
        NativeInstrumentEvent::Expression { expression, .. } => NativeInstrumentEvent::Expression {
            frame_offset: local_offset,
            expression,
        },
        NativeInstrumentEvent::ControlChange { cc, value, .. } => {
            NativeInstrumentEvent::ControlChange {
                frame_offset: local_offset,
                cc,
                value,
            }
        }
        NativeInstrumentEvent::PitchBend { value, .. } => NativeInstrumentEvent::PitchBend {
            frame_offset: local_offset,
            value,
        },
        NativeInstrumentEvent::NotePressure {
            occurrence_id,
            value,
            ..
        } => NativeInstrumentEvent::NotePressure {
            frame_offset: local_offset,
            occurrence_id,
            value,
        },
        NativeInstrumentEvent::NotePitchBend {
            occurrence_id,
            cents,
            ..
        } => NativeInstrumentEvent::NotePitchBend {
            frame_offset: local_offset,
            occurrence_id,
            cents,
        },
        NativeInstrumentEvent::NoteTimbre {
            occurrence_id,
            value,
            ..
        } => NativeInstrumentEvent::NoteTimbre {
            frame_offset: local_offset,
            occurrence_id,
            value,
        },
        NativeInstrumentEvent::NoteOn {
            occurrence_id,
            pitch,
            velocity,
            ..
        } => NativeInstrumentEvent::NoteOn {
            frame_offset: local_offset,
            occurrence_id,
            pitch,
            velocity,
        },
        NativeInstrumentEvent::NoteOff { occurrence_id, .. } => NativeInstrumentEvent::NoteOff {
            frame_offset: local_offset,
            occurrence_id,
        },
    }
}

impl MutableInstrumentRuntime for InstrumentRackRuntime {
    fn supports_active_occurrence_ids(&self) -> bool {
        self.supports_active_occurrence_ids
    }

    fn supports_occurrence_gain(&self) -> bool {
        self.supports_occurrence_gain
    }

    fn active_occurrence_ids(
        &self,
        output: &mut [u64],
    ) -> Result<usize, NativeInstrumentRuntimeError> {
        if !self.supports_active_occurrence_ids {
            return Err(NativeInstrumentRuntimeError::UnsupportedActiveOccurrenceIds);
        }
        let mut buf_a = [0_u64; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES];
        let mut buf_b = [0_u64; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES];
        let len_a = match &self.branches[0] {
            Some(branch) => branch.runtime.active_occurrence_ids(&mut buf_a)?,
            None => 0,
        };
        let len_b = match &self.branches[1] {
            Some(branch) => branch.runtime.active_occurrence_ids(&mut buf_b)?,
            None => 0,
        };
        let mut merged = [0_u64; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES * 2];
        let mut count = 0_usize;
        let mut ia = 0_usize;
        let mut ib = 0_usize;
        while ia < len_a || ib < len_b {
            let next = match (ia < len_a, ib < len_b) {
                (true, true) => {
                    if buf_a[ia] < buf_b[ib] {
                        let v = buf_a[ia];
                        ia += 1;
                        v
                    } else if buf_b[ib] < buf_a[ia] {
                        let v = buf_b[ib];
                        ib += 1;
                        v
                    } else {
                        let v = buf_a[ia];
                        ia += 1;
                        ib += 1;
                        v
                    }
                }
                (true, false) => {
                    let v = buf_a[ia];
                    ia += 1;
                    v
                }
                (false, true) => {
                    let v = buf_b[ib];
                    ib += 1;
                    v
                }
                (false, false) => break,
            };
            merged[count] = next;
            count += 1;
        }
        if count > output.len() {
            return Err(NativeInstrumentRuntimeError::ActiveOccurrenceCapacityExceeded);
        }
        output[..count].copy_from_slice(&merged[..count]);
        Ok(count)
    }

    fn preflight_events(
        &self,
        events: &[NativeInstrumentEvent],
        frame_count: usize,
        resources: &dyn crate::DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if events.len() > self.max_events_per_block {
            return Err(NativeInstrumentRuntimeError::EventCapacityExceeded);
        }
        if events.is_empty() {
            for branch in self.branches.iter().flatten() {
                branch
                    .runtime
                    .preflight_events(&[], frame_count, resources)?;
            }
            return Ok(());
        }
        if events.len() <= 16 {
            let mut branch_events = [NativeInstrumentEvent::NoteOff {
                frame_offset: 0,
                occurrence_id: 1,
            }; 16];
            for (index, slot) in self.branches.iter().enumerate() {
                if let Some(branch) = slot {
                    let mut sim_routed =
                        [RoutedOccurrence::EMPTY; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES];
                    let mut sim_len = branch.routed_len;
                    let mut sim_attenuated = branch.attenuated_count;
                    sim_routed[..sim_len].copy_from_slice(&branch.routed_occurrences[..sim_len]);
                    let len = self.filter_events_for_branch(
                        index,
                        &mut sim_routed,
                        &mut sim_len,
                        &mut sim_attenuated,
                        events,
                        &mut branch_events,
                    )?;
                    branch.runtime.preflight_events(
                        &branch_events[..len],
                        frame_count,
                        resources,
                    )?;
                }
            }
            return Ok(());
        }
        let mut branch_events = [NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; INSTRUMENT_RACK_MAX_EVENTS_PER_BLOCK];
        for (index, slot) in self.branches.iter().enumerate() {
            if let Some(branch) = slot {
                let mut sim_routed =
                    [RoutedOccurrence::EMPTY; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES];
                let mut sim_len = branch.routed_len;
                let mut sim_attenuated = branch.attenuated_count;
                sim_routed[..sim_len].copy_from_slice(&branch.routed_occurrences[..sim_len]);
                let len = self.filter_events_for_branch(
                    index,
                    &mut sim_routed,
                    &mut sim_len,
                    &mut sim_attenuated,
                    events,
                    &mut branch_events,
                )?;
                branch
                    .runtime
                    .preflight_events(&branch_events[..len], frame_count, resources)?;
            }
        }
        Ok(())
    }

    fn preflight_clock(
        &self,
        clock: Option<&dyn NativeInstrumentClock>,
        frames: usize,
        resources: &dyn crate::DeviceResources,
    ) -> Result<(), NativeInstrumentRuntimeError> {
        for branch in self.branches.iter().flatten() {
            branch.runtime.preflight_clock(clock, frames, resources)?;
        }
        Ok(())
    }

    fn preflight_occurrence_gains(
        &self,
        events: &[NativeInstrumentEvent],
        gains: &[NativeInstrumentOccurrenceGain],
    ) -> Result<(), NativeInstrumentRuntimeError> {
        if gains.is_empty() {
            return Ok(());
        }
        if !self.supports_occurrence_gain {
            return Err(NativeInstrumentRuntimeError::UnsupportedOccurrenceGain);
        }
        if gains.len() > INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES {
            return Err(NativeInstrumentRuntimeError::InvalidOccurrenceGain);
        }
        let mut branch_events = [NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; INSTRUMENT_RACK_MAX_EVENTS_PER_BLOCK];
        let mut branch_gains = [gains[0]; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES];
        for (index, slot) in self.branches.iter().enumerate() {
            if let Some(branch) = slot {
                let mut sim_routed =
                    [RoutedOccurrence::EMPTY; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES];
                let mut sim_len = branch.routed_len;
                let mut sim_attenuated = branch.attenuated_count;
                sim_routed[..sim_len].copy_from_slice(&branch.routed_occurrences[..sim_len]);
                let ev_len = self.filter_events_for_branch(
                    index,
                    &mut sim_routed,
                    &mut sim_len,
                    &mut sim_attenuated,
                    events,
                    &mut branch_events,
                )?;
                let g_len = Self::build_branch_gains(
                    &sim_routed,
                    sim_len,
                    sim_attenuated,
                    gains,
                    1,
                    &mut branch_gains,
                );
                if g_len > 0 {
                    branch.runtime.preflight_occurrence_gains(
                        &branch_events[..ev_len],
                        &branch_gains[..g_len],
                    )?;
                }
            }
        }
        Ok(())
    }

    fn process_block(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        resources: &dyn crate::DeviceResources,
    ) {
        self.process_block_with_clock_and_occurrence_gains(events, frames, None, &[], resources);
    }

    fn process_block_with_clock(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        resources: &dyn crate::DeviceResources,
    ) {
        self.process_block_with_clock_and_occurrence_gains(events, frames, clock, &[], resources);
    }

    fn process_block_with_clock_and_occurrence_gains(
        &mut self,
        events: &[NativeInstrumentEvent],
        frames: &mut [StereoFrame],
        clock: Option<&dyn NativeInstrumentClock>,
        gains: &[NativeInstrumentOccurrenceGain],
        resources: &dyn crate::DeviceResources,
    ) {
        let total_frames = frames.len();
        if total_frames == 0 {
            return;
        }
        let mut chunk_gains_storage = gains
            .first()
            .copied()
            .map(|first| [first; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES]);

        let mut event_cursor = 0_usize;
        let mut chunk_start = 0_usize;
        while chunk_start < total_frames {
            let chunk_len = (total_frames - chunk_start).min(INSTRUMENT_RACK_CHUNK_FRAMES);
            let chunk_end = chunk_start + chunk_len;

            let active_gains: &[NativeInstrumentOccurrenceGain] =
                if let Some(storage) = chunk_gains_storage.as_mut() {
                    let gain_len = gains.len().min(storage.len());
                    for (dst, &src) in storage[..gain_len].iter_mut().zip(&gains[..gain_len]) {
                        *dst = src.advance_frames(chunk_start as u64).unwrap_or(src);
                    }
                    &storage[..gain_len]
                } else {
                    &[]
                };

            let offset_clock = clock.map(|base| OffsetClock {
                clock: base,
                offset: chunk_start,
            });
            let chunk_clock_ref: Option<&dyn NativeInstrumentClock> = offset_clock
                .as_ref()
                .map(|c| c as &dyn NativeInstrumentClock);
            let out_slice = &mut frames[chunk_start..chunk_end];

            if event_cursor < events.len() && events[event_cursor].frame_offset() < chunk_end {
                self.process_chunk_with_events(
                    events,
                    &mut event_cursor,
                    chunk_start,
                    chunk_len,
                    chunk_end,
                    out_slice,
                    chunk_clock_ref,
                    active_gains,
                    resources,
                );
            } else {
                let supports_occurrence_gain = self.supports_occurrence_gain;
                for index in 0..INSTRUMENT_RACK_BRANCH_COUNT {
                    let Some(branch) = self.branches[index].as_mut() else {
                        continue;
                    };
                    Self::run_branch(
                        branch,
                        &[],
                        supports_occurrence_gain,
                        active_gains,
                        chunk_len,
                        chunk_clock_ref,
                        resources,
                        &mut self.branch_scratch,
                        &mut self.scratch_dirty,
                        out_slice,
                    );
                }
            }

            chunk_start = chunk_end;
        }
    }

    fn reset(&mut self) {
        for branch in self.branches.iter_mut().flatten() {
            branch.runtime.reset();
            branch.routed_len = 0;
            branch.attenuated_count = 0;
            if let Some(delay) = &mut branch.delay {
                delay.reset();
            }
        }
        self.scratch_dirty = true;
    }

    fn is_quiescent(&self) -> bool {
        self.branches.iter().flatten().all(|branch| {
            branch.runtime.is_quiescent()
                && branch
                    .delay
                    .as_ref()
                    .is_none_or(RackCompensationDelay::is_quiet)
        })
    }

    fn can_copy_history_from(&self, previous: &dyn MutableInstrumentRuntime) -> bool {
        let Some(other) = previous.as_any().downcast_ref::<Self>() else {
            return false;
        };
        if self.rack_id != other.rack_id
            || self.overlap_policy != other.overlap_policy
            || self.sample_rate != other.sample_rate
            || self.max_events_per_block != other.max_events_per_block
        {
            return false;
        }
        self.branches
            .iter()
            .zip(&other.branches)
            .all(|(dst, src)| match (dst, src) {
                (None, None) => true,
                (Some(a), Some(b)) => {
                    a.branch_id == b.branch_id
                        && a.device_id == b.device_id
                        && a.gain.to_bits() == b.gain.to_bits()
                        && a.zone == b.zone
                        && a.compensation_delay_frames == b.compensation_delay_frames
                        && a.runtime.can_copy_history_from(b.runtime.as_ref())
                }
                _ => false,
            })
    }

    fn copy_history_from(&mut self, previous: &dyn MutableInstrumentRuntime) {
        let Some(other) = previous.as_any().downcast_ref::<Self>() else {
            return;
        };
        if !self.can_copy_history_from(previous) {
            return;
        }
        for (dst, src) in self.branches.iter_mut().zip(&other.branches) {
            if let (Some(a), Some(b)) = (dst.as_mut(), src.as_ref()) {
                if a.runtime.can_copy_history_from(b.runtime.as_ref()) {
                    a.runtime.copy_history_from(b.runtime.as_ref());
                } else if let Some(inner_dst) = a.runtime.as_any().downcast_ref::<Self>() {
                    let inner_proof = InstrumentRackZoneRetargetProof {
                        rack_id: inner_dst.rack_id,
                        sample_rate: inner_dst.sample_rate,
                    };
                    a.runtime
                        .retarget_history_from(b.runtime.as_ref(), &inner_proof);
                }
                a.routed_occurrences[..b.routed_len]
                    .copy_from_slice(&b.routed_occurrences[..b.routed_len]);
                a.routed_len = b.routed_len;
                a.attenuated_count = b.attenuated_count;
                if let (Some(dst_delay), Some(src_delay)) = (&mut a.delay, &b.delay) {
                    dst_delay.copy_from(src_delay);
                }
            }
        }
    }

    fn can_retarget_history_from(
        &self,
        previous: &dyn MutableInstrumentRuntime,
        proof: &dyn PreparedInstrumentHistoryRetarget,
    ) -> bool {
        let Some(zone_proof) = proof
            .as_any()
            .downcast_ref::<InstrumentRackZoneRetargetProof>()
        else {
            return false;
        };
        if zone_proof.rack_id != self.rack_id || zone_proof.sample_rate != self.sample_rate {
            return false;
        }
        let Some(other) = previous.as_any().downcast_ref::<Self>() else {
            return false;
        };
        if self.rack_id != other.rack_id
            || self.sample_rate != other.sample_rate
            || self.max_events_per_block != other.max_events_per_block
        {
            return false;
        }
        self.branches
            .iter()
            .zip(&other.branches)
            .all(|(dst, src)| match (dst, src) {
                (None, None) => true,
                (Some(a), Some(b)) => {
                    let child_compatible = if a.runtime.can_copy_history_from(b.runtime.as_ref()) {
                        true
                    } else if let Some(inner_dst) = a.runtime.as_any().downcast_ref::<Self>() {
                        let inner_proof = InstrumentRackZoneRetargetProof {
                            rack_id: inner_dst.rack_id,
                            sample_rate: inner_dst.sample_rate,
                        };
                        a.runtime
                            .can_retarget_history_from(b.runtime.as_ref(), &inner_proof)
                    } else {
                        false
                    };
                    a.branch_id == b.branch_id
                        && a.device_id == b.device_id
                        && a.gain.to_bits() == b.gain.to_bits()
                        && a.compensation_delay_frames == b.compensation_delay_frames
                        && child_compatible
                }
                _ => false,
            })
    }

    fn retarget_history_from(
        &mut self,
        previous: &dyn MutableInstrumentRuntime,
        proof: &dyn PreparedInstrumentHistoryRetarget,
    ) {
        if !self.can_retarget_history_from(previous, proof) {
            return;
        }
        let Some(other) = previous.as_any().downcast_ref::<Self>() else {
            return;
        };
        for (dst, src) in self.branches.iter_mut().zip(&other.branches) {
            if let (Some(a), Some(b)) = (dst.as_mut(), src.as_ref()) {
                if a.runtime.can_copy_history_from(b.runtime.as_ref()) {
                    a.runtime.copy_history_from(b.runtime.as_ref());
                } else if let Some(inner_dst) = a.runtime.as_any().downcast_ref::<Self>() {
                    let inner_proof = InstrumentRackZoneRetargetProof {
                        rack_id: inner_dst.rack_id,
                        sample_rate: inner_dst.sample_rate,
                    };
                    a.runtime
                        .retarget_history_from(b.runtime.as_ref(), &inner_proof);
                }
                a.routed_occurrences[..b.routed_len]
                    .copy_from_slice(&b.routed_occurrences[..b.routed_len]);
                a.routed_len = b.routed_len;
                a.attenuated_count = b.attenuated_count;
                if let (Some(dst_delay), Some(src_delay)) = (&mut a.delay, &b.delay) {
                    dst_delay.copy_from(src_delay);
                }
            }
        }
    }

    fn fixed_storage_bytes(&self) -> usize {
        let mut total = std::mem::size_of::<Self>();
        for branch in self.branches.iter().flatten() {
            total = total.saturating_add(branch.runtime.fixed_storage_bytes());
            if let Some(delay) = &branch.delay {
                total = total.saturating_add(delay.storage_bytes());
            }
        }
        total
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}
