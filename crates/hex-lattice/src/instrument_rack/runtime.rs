mod render;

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
    pub(super) asset_slot_map: Vec<(DeviceAssetSlot, DeviceAssetSlot)>,
    pub(super) runtime: Box<dyn MutableInstrumentRuntime>,
    pub(super) delay: Option<RackCompensationDelay>,
    pub(super) routed_occurrences: [RoutedOccurrence; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES],
    pub(super) routed_len: usize,
    pub(super) attenuated_count: usize,
}

pub struct InstrumentRackRuntime {
    pub(super) rack_id: NonZeroU64,
    pub(super) overlap_policy: InstrumentRackOverlapPolicy,
    pub(super) sample_rate: u32,
    pub(super) max_events_per_block: usize,
    pub(super) supports_occurrence_gain: bool,
    pub(super) supports_active_occurrence_ids: bool,
    pub(super) branches: [Option<BranchRuntime>; INSTRUMENT_RACK_BRANCH_COUNT],
    pub(super) branch_scratch: [StereoFrame; INSTRUMENT_RACK_CHUNK_FRAMES],
    pub(super) scratch_dirty_len: usize,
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
                        } else if self.branches[branch_index]
                            .as_ref()
                            .is_some_and(|branch| !branch.runtime.supports_active_occurrence_ids())
                            && let Some(evict_slot) =
                                routed[..*routed_len].iter().position(|e| e.note_off_sent)
                        {
                            let old_attenuated = usize::from(routed[evict_slot].zone_gain < 1.0);
                            *attenuated_count = *attenuated_count + new_attenuated - old_attenuated;
                            routed.copy_within(evict_slot + 1..*routed_len, evict_slot);
                            routed[*routed_len - 1] = RoutedOccurrence {
                                occurrence_id,
                                zone_gain,
                                note_off_sent: false,
                            };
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

    fn run_branch(
        branch: &mut BranchRuntime,
        branch_events: &[NativeInstrumentEvent],
        supports_occurrence_gain: bool,
        ctx: ChunkRenderContext<'_>,
        scratch_buf: BranchScratch<'_>,
        out_slice: &mut [StereoFrame],
    ) {
        let chunk_len = out_slice.len();
        let BranchScratch {
            buffer: branch_scratch,
            dirty_len: scratch_dirty_len,
        } = scratch_buf;
        let zero_event_quiescent = branch_events.is_empty() && branch.runtime.is_quiescent();
        let delay_quiet = branch
            .delay
            .as_ref()
            .is_none_or(RackCompensationDelay::is_quiet);
        let branch_resources = BranchDeviceResources {
            parent: ctx.resources,
            mappings: &branch.asset_slot_map,
        };
        if zero_event_quiescent && delay_quiet {
            if *scratch_dirty_len > 0 {
                branch_scratch[..*scratch_dirty_len].fill([0.0; 2]);
                *scratch_dirty_len = 0;
            }
            branch
                .runtime
                .process_block_with_clock_and_occurrence_gains(
                    &[],
                    &mut branch_scratch[..chunk_len],
                    ctx.clock,
                    &[],
                    &branch_resources,
                );
            *scratch_dirty_len = chunk_len;
            Self::prune_finished_routed(branch);
            return;
        }

        let clear_len = (*scratch_dirty_len).min(chunk_len);
        if clear_len > 0 {
            branch_scratch[..clear_len].fill([0.0; 2]);
        }
        *scratch_dirty_len = (*scratch_dirty_len).max(chunk_len);
        let scratch = &mut branch_scratch[..chunk_len];

        if supports_occurrence_gain && (!ctx.active_gains.is_empty() || branch.attenuated_count > 0)
        {
            if let Ok(dummy_gain) = NativeInstrumentOccurrenceGain::new(1, 1.0, 1.0, 1, 0) {
                let mut branch_gains_buf = [dummy_gain; INSTRUMENT_RACK_MAX_ACTIVE_OCCURRENCES];
                let b_gains_len = Self::build_branch_gains(
                    &branch.routed_occurrences,
                    branch.routed_len,
                    branch.attenuated_count,
                    ctx.active_gains,
                    chunk_len,
                    &mut branch_gains_buf,
                );
                branch
                    .runtime
                    .process_block_with_clock_and_occurrence_gains(
                        branch_events,
                        scratch,
                        ctx.clock,
                        &branch_gains_buf[..b_gains_len],
                        &branch_resources,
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
                    ctx.clock,
                    &[],
                    &branch_resources,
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

    fn dispatch_chunk_events<const EV_CAP: usize>(
        &mut self,
        active_events: &[NativeInstrumentEvent],
        out_slice: &mut [StereoFrame],
        ctx: ChunkRenderContext<'_>,
    ) {
        // Pre-evaluate branch routing before mutating each branch runtime so
        // ExclusiveFirstMatch inspects both branches deterministically.
        let mut branch_events_buf = [[NativeInstrumentEvent::NoteOff {
            frame_offset: 0,
            occurrence_id: 1,
        }; EV_CAP]; INSTRUMENT_RACK_BRANCH_COUNT];
        let mut branch_event_lens = [0_usize; INSTRUMENT_RACK_BRANCH_COUNT];
        let mut branch_ok = [false; INSTRUMENT_RACK_BRANCH_COUNT];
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
                    branch_ok[index] = true;
                }
            }
        }

        let supports_occurrence_gain = self.supports_occurrence_gain;
        for index in 0..INSTRUMENT_RACK_BRANCH_COUNT {
            let Some(branch) = self.branches[index].as_mut() else {
                continue;
            };
            if branch_ok[index] {
                let rlen = next_routed_lens[index];
                branch.routed_occurrences[..rlen].copy_from_slice(&next_routed[index][..rlen]);
                branch.routed_len = rlen;
                branch.attenuated_count = next_attenuated[index];
            }
            Self::run_branch(
                branch,
                &branch_events_buf[index][..branch_event_lens[index]],
                supports_occurrence_gain,
                ctx,
                BranchScratch {
                    buffer: &mut self.branch_scratch,
                    dirty_len: &mut self.scratch_dirty_len,
                },
                out_slice,
            );
        }
    }

    #[inline(never)]
    fn process_chunk_with_events(
        &mut self,
        events: &[NativeInstrumentEvent],
        event_cursor: &mut usize,
        chunk_start: usize,
        out_slice: &mut [StereoFrame],
        ctx: ChunkRenderContext<'_>,
    ) {
        let chunk_end = chunk_start + out_slice.len();
        // Common single-chunk case (`chunk_start == 0`): event frame offsets are
        // already chunk-local, so borrow `events` directly without copying.
        if chunk_start == 0 {
            let start = *event_cursor;
            while *event_cursor < events.len() && events[*event_cursor].frame_offset() < chunk_end {
                *event_cursor += 1;
            }
            let active_events = &events[start..*event_cursor];
            if active_events.len() <= 16 {
                self.dispatch_chunk_events::<16>(active_events, out_slice, ctx);
            } else {
                self.dispatch_chunk_events::<INSTRUMENT_RACK_MAX_EVENTS_PER_BLOCK>(
                    active_events,
                    out_slice,
                    ctx,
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
            self.dispatch_chunk_events::<16>(active_events, out_slice, ctx);
        } else {
            self.dispatch_chunk_events::<INSTRUMENT_RACK_MAX_EVENTS_PER_BLOCK>(
                active_events,
                out_slice,
                ctx,
            );
        }
    }
}

#[derive(Clone, Copy)]
struct ChunkRenderContext<'a> {
    clock: Option<&'a dyn NativeInstrumentClock>,
    active_gains: &'a [NativeInstrumentOccurrenceGain],
    resources: &'a dyn crate::DeviceResources,
}

struct BranchScratch<'a> {
    buffer: &'a mut [StereoFrame; INSTRUMENT_RACK_CHUNK_FRAMES],
    dirty_len: &'a mut usize,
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
