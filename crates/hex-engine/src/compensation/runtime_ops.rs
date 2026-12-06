use super::*;

impl CompensationRuntime {
    #[inline]
    fn demote_if_pure_uniform(&mut self) {
        if let StampStorageMode::PureUniform(cur) = self.stamp_history.1.mode {
            self.stamp_history.1.mode = StampStorageMode::RingWithBg(cur);
            self.stamps.reset_cursor_for_demotion();
        }
    }

    pub fn push_transport_stamp(&mut self, stamp: TransportStamp) -> Result<(), CompensationError> {
        if !self.transaction_active {
            return Err(CompensationError::TransactionInactive);
        }
        let cap = self.stamps.capacity().min(u32::MAX as usize) as u32;
        self.stamp_streak.1.push_one(&stamp, cap);
        self.demote_if_pure_uniform();
        self.stamp_history.1.tail_run = None;
        self.stamps.push(Some(stamp));
        if self.stamps.valid_len() == self.stamps.capacity() {
            self.stamp_history.1.mode = StampStorageMode::Ring;
        }
        Ok(())
    }

    /// Push a slice of populated transport stamps in order, writing only the
    /// surviving ring tail when `stamps.len() > capacity` and updating streaks
    /// in O(1) when `summary` certifies uniform block properties.
    pub(crate) fn push_transport_stamps_batch(
        &mut self,
        stamps: &[Option<TransportStamp>],
        summary: Option<IncomingStampSummary>,
    ) -> Result<(), CompensationError> {
        if !self.transaction_active {
            return Err(CompensationError::TransactionInactive);
        }
        if stamps.is_empty() {
            return Ok(());
        }
        let cap = self.stamps.capacity().min(u32::MAX as usize) as u32;
        if let Some(summary) = summary
            && let (Some(Some(first)), Some(Some(last))) = (stamps.first(), stamps.last())
            && let Ok(count) = u32::try_from(stamps.len())
        {
            self.stamp_streak
                .1
                .push_uniform_batch(first, last, count, summary, cap);
        } else {
            for slot in stamps {
                let stamp = slot.as_ref().ok_or(CompensationError::BufferLength)?;
                self.stamp_streak.1.push_one(stamp, cap);
            }
        }
        self.demote_if_pure_uniform();
        self.stamp_history.1.tail_run = None;
        self.stamps.push_slice(stamps);
        if self.stamps.valid_len() == self.stamps.capacity() {
            self.stamp_history.1.mode = StampStorageMode::Ring;
        }
        Ok(())
    }

    /// Push a compact uniform stamp run without materializing or copying into
    /// the backing `RingPair` once the full compensation horizon is uniform.
    pub(crate) fn push_uniform_transport_stamps(
        &mut self,
        run: UniformStampRun,
    ) -> Result<(), CompensationError> {
        if !self.transaction_active {
            return Err(CompensationError::TransactionInactive);
        }
        if run.len == 0 {
            return Ok(());
        }
        let cap = self.stamps.capacity();
        let cap_u32 = cap.min(u32::MAX as usize) as u32;
        self.stamp_streak.1.push_uniform_run(&run, cap_u32);
        if cap == 0 {
            return Ok(());
        }
        if run.len >= cap {
            let full = run.tail(cap);
            self.stamp_history.1.mode = StampStorageMode::PureUniform(full);
            self.stamp_history.1.tail_run = Some(full);
            return Ok(());
        }
        match self.stamp_history.1.mode {
            StampStorageMode::PureUniform(mut cur) => {
                if cur.try_extend(&run, cap) {
                    self.stamp_history.1.mode = StampStorageMode::PureUniform(cur);
                    self.stamp_history.1.tail_run = Some(cur);
                    return Ok(());
                }
                self.stamp_history.1.mode = StampStorageMode::RingWithBg(cur);
                self.stamp_history.1.tail_run = Some(run);
                self.stamps.reset_cursor_for_demotion();
                for i in 0..run.len {
                    self.stamps.push(run.stamp(i));
                }
                if self.stamps.valid_len() == cap {
                    self.stamp_history.1.mode = StampStorageMode::Ring;
                }
            }
            StampStorageMode::Ring | StampStorageMode::RingWithBg(_) => {
                let updated_tail = match self.stamp_history.1.tail_run {
                    Some(mut prev) => {
                        if prev.try_extend(&run, cap) {
                            prev
                        } else {
                            run.tail(cap)
                        }
                    }
                    None => run.tail(cap),
                };
                self.stamp_history.1.tail_run = Some(updated_tail);
                if updated_tail.len == cap {
                    self.stamp_history.1.mode = StampStorageMode::PureUniform(updated_tail);
                    return Ok(());
                }
                for i in 0..run.len {
                    self.stamps.push(run.stamp(i));
                }
                if self.stamps.valid_len() == cap {
                    self.stamp_history.1.mode = StampStorageMode::Ring;
                }
            }
        }
        Ok(())
    }

    pub(crate) fn push_incoming_stamps(
        &mut self,
        incoming: IncomingStamps<'_>,
        summary: Option<IncomingStampSummary>,
    ) -> Result<(), CompensationError> {
        match incoming {
            IncomingStamps::Uniform(run) => self.push_uniform_transport_stamps(run),
            IncomingStamps::Slice(slice) => self.push_transport_stamps_batch(slice, summary),
        }
    }

    #[inline]
    fn query_delay<R>(
        &self,
        delay_frames: u32,
        from_run: impl FnOnce(&UniformStampRun, usize) -> Option<R>,
        from_stamp: impl FnOnce(&TransportStamp) -> Option<R>,
    ) -> Option<R> {
        let delay = delay_frames as usize;
        match self.history_state().mode {
            StampStorageMode::PureUniform(ref run) => from_run(run, delay),
            StampStorageMode::Ring => self
                .stamps
                .at_delay_ref(delay)?
                .as_ref()
                .and_then(from_stamp),
            StampStorageMode::RingWithBg(ref bg) => {
                let ring_valid = self.stamps.valid_len();
                if delay < ring_valid {
                    self.stamps
                        .at_delay_ref(delay)?
                        .as_ref()
                        .and_then(from_stamp)
                } else if delay < self.stamps.capacity() {
                    from_run(bg, delay - ring_valid)
                } else {
                    None
                }
            }
        }
    }

    #[inline]
    pub(crate) fn pure_uniform_history(&self) -> Option<UniformStampRun> {
        match self.history_state().mode {
            StampStorageMode::PureUniform(run) => Some(run),
            _ => None,
        }
    }

    pub fn stamp_at_delay(&self, delay_frames: u32) -> Option<TransportStamp> {
        self.query_delay(
            delay_frames,
            |run, d| run.stamp_at_delay(d),
            |stamp| Some(*stamp),
        )
    }

    #[inline]
    pub(crate) fn meter_at_delay(&self, delay_frames: u32) -> Option<(u8, u8)> {
        self.query_delay(
            delay_frames,
            |run, d| (d < run.len).then_some((run.meter.numerator(), run.meter.denominator())),
            |stamp| {
                let meter = stamp.meter?;
                Some((meter.numerator(), meter.denominator()))
            },
        )
    }

    #[inline]
    pub(crate) fn cycle_beats_raw_at_delay(&self, delay_frames: u32) -> Option<(u64, u64)> {
        self.query_delay(
            delay_frames,
            |run, d| (d < run.len).then_some(run.cycle_beats_raw).flatten(),
            |stamp| stamp.cycle_beats_raw,
        )
    }

    #[inline]
    pub(crate) fn performance_beat_raw_at_delay(&self, delay_frames: u32) -> Option<u64> {
        self.query_delay(
            delay_frames,
            |run, d| run.beat_raw_at_delay(d),
            |stamp| Some(stamp.performance_beat_raw),
        )
    }

    #[inline]
    pub(crate) fn arrangement_beat_raw_at_delay(&self, delay_frames: u32) -> Option<u64> {
        self.query_delay(
            delay_frames,
            |run, d| run.beat_raw_at_delay(d),
            |stamp| stamp.arrangement_beat_raw,
        )
    }

    #[inline]
    pub(crate) fn tempo_micro_bpm_at_delay(&self, delay_frames: u32) -> Option<u32> {
        self.query_delay(
            delay_frames,
            |run, d| (d < run.len).then_some(run.tempo_micro_bpm),
            |stamp| stamp.tempo_micro_bpm,
        )
    }

    #[inline]
    pub(crate) fn arrangement_frame_at_delay(&self, delay_frames: u32) -> Option<u64> {
        self.query_delay(
            delay_frames,
            |run, d| run.frame_at_delay(d),
            |stamp| Some(stamp.arrangement_frame),
        )
    }

    #[inline]
    pub(crate) fn authored_clock_epoch_at_delay(&self, delay_frames: u32) -> Option<NonZeroU64> {
        self.query_delay(
            delay_frames,
            |run, d| (d < run.len).then_some(run.authored_clock_epoch).flatten(),
            |stamp| stamp.authored_clock_epoch,
        )
    }

    #[inline]
    pub(crate) fn running_arrangement_frame_at_delay(&self, delay_frames: u32) -> Option<u64> {
        self.query_delay(
            delay_frames,
            |run, d| {
                run.transport_is_running
                    .then(|| run.frame_at_delay(d))
                    .flatten()
            },
            |stamp| {
                stamp
                    .transport_is_running
                    .then_some(stamp.arrangement_frame)
            },
        )
    }

    #[inline]
    pub(crate) fn running_performance_frame_at_delay(&self, delay_frames: u32) -> Option<u64> {
        self.query_delay(
            delay_frames,
            |run, d| {
                run.transport_is_running
                    .then(|| run.frame_at_delay(d))
                    .flatten()
            },
            |stamp| {
                stamp
                    .transport_is_running
                    .then_some(stamp.performance_frame)
            },
        )
    }

    #[inline]
    pub(crate) fn loop_pass_at_delay(&self, delay_frames: u32) -> Option<u64> {
        self.query_delay(
            delay_frames,
            |run, d| (d < run.len).then_some(run.loop_pass),
            |stamp| Some(stamp.loop_pass),
        )
    }

    #[inline]
    pub(crate) fn transport_is_running_at_delay(&self, delay_frames: u32) -> Option<bool> {
        self.query_delay(
            delay_frames,
            |run, d| (d < run.len).then_some(run.transport_is_running),
            |stamp| Some(stamp.transport_is_running),
        )
    }

    #[inline]
    pub(crate) fn running_frames_at_delay(&self, delay_frames: u32) -> Option<(u64, u64)> {
        self.query_delay(
            delay_frames,
            |run, d| {
                run.transport_is_running
                    .then(|| run.frame_at_delay(d).map(|f| (f, f)))
                    .flatten()
            },
            |stamp| {
                stamp
                    .transport_is_running
                    .then_some((stamp.arrangement_frame, stamp.performance_frame))
            },
        )
    }

    #[inline]
    pub(crate) fn arrangement_frame_and_running_at_delay(
        &self,
        delay_frames: u32,
    ) -> Option<(u64, bool)> {
        self.query_delay(
            delay_frames,
            |run, d| run.frame_at_delay(d).map(|f| (f, run.transport_is_running)),
            |stamp| Some((stamp.arrangement_frame, stamp.transport_is_running)),
        )
    }

    /// Oldest already-staged frame the input can still see after a compatible
    /// handoff. At the next render one new stamp is pushed before this read.
    pub(crate) fn oldest_pending_stage_clock(&self, input_delay: u32) -> Option<NonZeroU64> {
        let valid_len = match self.history_state().mode {
            StampStorageMode::PureUniform(run) => run.len,
            StampStorageMode::Ring => self.stamps.valid_len(),
            StampStorageMode::RingWithBg(bg) => {
                (self.stamps.valid_len() + bg.len).min(self.stamps.capacity())
            }
        };
        let index = valid_len.min(input_delay as usize).checked_sub(1)?;
        self.authored_clock_epoch_at_delay(index as u32)
    }

    /// Preview an upcoming stage's Arrangement frame before its stamp is pushed.
    /// The supplied incoming projection belongs to the same planned clock as
    /// the caller's eventual render. Historical stamps are read verbatim from
    /// this owner's current transactional history; no clock is rebased here.
    pub(crate) fn preview_stage_frame<E>(
        history: Option<&Self>,
        delay_frames: u32,
        upcoming_offset: u64,
        incoming: impl FnOnce(u64) -> Result<Option<u64>, E>,
    ) -> Result<Option<u64>, E> {
        let delay = u64::from(delay_frames);
        if upcoming_offset >= delay {
            incoming(upcoming_offset - delay)
        } else {
            Ok(history.and_then(|history| {
                history.arrangement_frame_at_delay((delay - upcoming_offset - 1) as u32)
            }))
        }
    }

    pub fn node_input_stamp(
        &self,
        node_index: usize,
    ) -> Result<Option<TransportStamp>, CompensationError> {
        let node = self
            .plan
            .nodes()
            .get(node_index)
            .ok_or(CompensationError::InvalidIndex)?;
        Ok(self.stamp_at_delay(node.input_arrival_frames))
    }

    pub fn node_output_stamp(
        &self,
        node_index: usize,
    ) -> Result<Option<TransportStamp>, CompensationError> {
        let node = self
            .plan
            .nodes()
            .get(node_index)
            .ok_or(CompensationError::InvalidIndex)?;
        Ok(self.stamp_at_delay(node.output_arrival_frames))
    }

    /// True once timeline history covers every output's cumulative latency.
    pub fn history_ready(&self) -> bool {
        self.arrangement_frame_at_delay(self.plan.max_latency_frames())
            .is_some()
    }

    pub fn commit_transaction(&mut self) -> Result<(), CompensationError> {
        if !self.transaction_active {
            return Err(CompensationError::TransactionInactive);
        }
        for edge in &mut self.edges {
            edge.commit_transaction()?;
        }
        if self.direct_commit {
            self.stamps.commit_direct();
        } else {
            self.stamps.commit();
        }
        self.stamp_streak.0 = self.stamp_streak.1;
        self.stamp_history.0 = self.stamp_history.1;
        self.transaction_active = false;
        Ok(())
    }

    pub fn rollback_transaction(&mut self) -> Result<(), CompensationError> {
        if !self.transaction_active {
            return Err(CompensationError::TransactionInactive);
        }
        for edge in &mut self.edges {
            edge.rollback_transaction()?;
        }
        self.stamps.rollback();
        self.stamp_streak.1 = self.stamp_streak.0;
        self.stamp_history.1 = self.stamp_history.0;
        self.transaction_active = false;
        Ok(())
    }

    pub(crate) fn latest_stamp(&self) -> Option<TransportStamp> {
        self.stamp_at_delay(0)
    }
    pub(crate) fn is_closed(&self) -> bool {
        !self.transaction_active
    }
    pub(crate) fn history_horizon(&self) -> u32 {
        self.plan.max_latency_frames()
    }
    pub(crate) fn edge_history_is_silent(&self, index: usize) -> bool {
        self.is_closed()
            && self
                .edges
                .get(index)
                .is_some_and(DelayPair::history_is_silent)
    }

    pub(crate) fn committed_main_pass_edge(
        &self,
        index: usize,
        latency: u32,
    ) -> Option<hex_lattice::MainPassDelay> {
        let edge = self.edges.get(index)?;
        if !self.is_closed() || edge.delay_frames() != latency {
            return None;
        }
        edge.committed_main_pass_delay()
    }

    /// Borrow a single fully committed alignment ring of exact `latency` frames.
    pub(crate) fn committed_main_pass_pcm_at(
        &self,
        index: usize,
        latency: u32,
    ) -> Option<(&[Frame], usize)> {
        if !self.is_closed() {
            return None;
        }
        let edge = self.edges.get(index)?;
        if edge.delay_frames() != latency {
            return None;
        }
        edge.committed_main_pass_pcm()
    }

    /// True when no committed routing edge holds PCM. Transport stamps do not
    /// affect signal quiescence. This visits only the bounded edge table.
    pub(crate) fn pcm_history_is_silent(&self) -> bool {
        self.is_closed() && self.edges.iter().all(DelayPair::history_is_silent)
    }
    pub(crate) fn can_copy_edge_history_from(
        &self,
        target: usize,
        source: &Self,
        origin: usize,
    ) -> bool {
        self.is_closed()
            && source.is_closed()
            && self
                .edges
                .get(target)
                .zip(source.edges.get(origin))
                .is_some_and(|(target, origin)| target.can_copy_history_from(origin))
    }
    pub(crate) fn copy_edge_history_from(
        &mut self,
        target: usize,
        source: &Self,
        origin: usize,
    ) -> Result<(), CompensationError> {
        if !self.can_copy_edge_history_from(target, source, origin) {
            return Err(CompensationError::InvalidIndex);
        }
        self.edges[target].copy_history_from(&source.edges[origin]);
        Ok(())
    }
    pub(crate) fn copy_stamp_history_from(
        &mut self,
        source: &Self,
    ) -> Result<(), CompensationError> {
        if !self.is_closed()
            || !source.is_closed()
            || self.stamps.capacity() < source.stamps.capacity()
        {
            return Err(CompensationError::StorageLimit);
        }
        let target_cap = self.stamps.capacity();
        let source_cap = source.stamps.capacity();
        match source.stamp_history.0.mode {
            StampStorageMode::Ring => {
                self.stamps
                    .copy_history_from_bank(&source.stamps, source.direct_commit);
                self.stamp_history = source.stamp_history;
            }
            StampStorageMode::PureUniform(run) => {
                self.stamps.reset();
                let state = if target_cap == source_cap {
                    StampHistoryState {
                        mode: StampStorageMode::PureUniform(run),
                        tail_run: Some(run),
                    }
                } else {
                    StampHistoryState {
                        mode: StampStorageMode::RingWithBg(run),
                        tail_run: Some(run),
                    }
                };
                self.stamp_history = (state, state);
            }
            StampStorageMode::RingWithBg(bg) => {
                self.stamps
                    .copy_history_from_bank(&source.stamps, source.direct_commit);
                let keep = source_cap.saturating_sub(source.stamps.valid_len());
                let trimmed = bg.tail(keep);
                let mode = if trimmed.len == 0 {
                    StampStorageMode::Ring
                } else {
                    StampStorageMode::RingWithBg(trimmed)
                };
                let state = StampHistoryState {
                    mode,
                    tail_run: source.stamp_history.0.tail_run,
                };
                self.stamp_history = (state, state);
            }
        }
        self.stamp_streak = source.stamp_streak;
        Ok(())
    }
    /// Discard both speculative and committed history at a transport epoch change.
    /// This bounded clear must be coordinated with the owner's DSP/clock reset.
    pub fn reset_epoch(&mut self) {
        for edge in &mut self.edges {
            edge.reset_epoch();
        }
        self.stamps.reset();
        self.stamp_streak = (StampStreak::default(), StampStreak::default());
        self.stamp_history = (StampHistoryState::default(), StampHistoryState::default());
        self.transaction_active = false;
    }
}
