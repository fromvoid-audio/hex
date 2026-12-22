//! Block processing, commit/rollback, quiescence, and branch-inheritance methods for [`super::AudioRackRuntime`].

use super::*;

impl AudioRackRuntime {
    /// Enter residual output-tail draining mode before control-side retirement.
    pub fn begin_output_tail(&mut self) {
        self.tail_mode = true;
        for branch in &mut self.branches {
            for stage in &mut branch.stages {
                match stage {
                    PreparedBranchStage::Chain(chain) => chain.begin_output_tail(),
                    PreparedBranchStage::NestedRack { runtime, .. } => {
                        runtime.begin_output_tail();
                    }
                }
            }
        }
    }

    /// Start a speculative transactional block across both branches, nested
    /// racks, and delay rings.
    pub fn begin_block(&mut self) {
        for branch in &mut self.branches {
            for stage in &mut branch.stages {
                match stage {
                    PreparedBranchStage::Chain(chain) => chain.begin_block(),
                    PreparedBranchStage::NestedRack { runtime, .. } => runtime.begin_block(),
                }
            }
            if let (Some(scratch), Some(committed)) =
                (&mut branch.scratch_delay, &branch.committed_delay)
            {
                scratch.copy_from(committed);
            }
        }
        if let (Some(scratch), Some(committed)) =
            (&mut self.scratch_rack_dry, &self.committed_rack_dry)
        {
            scratch.copy_from(committed);
        }
        self.block_started = true;
    }

    /// Process one audio block in place through both latency-aligned branches
    /// (including nested racks) and sum their weighted outputs. Zero callback
    /// allocations.
    pub fn process_block(&mut self, frames: &mut [StereoFrame]) -> Result<(), AudioRackError> {
        self.render_block(frames, None)
    }

    /// Render one normalized wet proportion per frame, overriding both
    /// branch gains. Refuse non-container routing before advancing history.
    pub fn process_container_block(
        &mut self,
        frames: &mut [StereoFrame],
        mix: &[f32],
    ) -> Result<(), AudioRackError> {
        if !self.branches[0].stages.is_empty() || self.branches.iter().any(|b| b.muted) {
            return Err(AudioRackError::InvalidNestedState);
        }
        if frames.len() > self.max_block_frames {
            return Err(AudioRackError::BlockTooLarge);
        }
        if mix.len() != frames.len() || mix.iter().any(|v| !(0.0..=1.0).contains(v)) {
            return Err(AudioRackError::InvalidGain);
        }
        self.render_block(frames, Some(mix))
    }

    fn render_block(
        &mut self,
        frames: &mut [StereoFrame],
        mix: Option<&[f32]>,
    ) -> Result<(), AudioRackError> {
        if !self.block_started {
            return Err(AudioRackError::BlockNotStarted);
        }
        let len = frames.len();
        if len == 0 {
            return Ok(());
        }
        if len > self.max_block_frames {
            return Err(AudioRackError::BlockTooLarge);
        }

        if self.bypassed {
            if let Some(dry) = &mut self.scratch_rack_dry {
                dry.process(frames);
            }
            return Ok(());
        }

        // Advance latency-aligned dry history so switching into bypass stays phase-aligned.
        if let Some(dry) = &mut self.scratch_rack_dry {
            dry.push_slice(frames);
        }

        for branch in &mut self.branches {
            let buf = &mut branch.scratch[..len];
            buf.copy_from_slice(frames);
            for stage in &mut branch.stages {
                match stage {
                    PreparedBranchStage::Chain(chain) => {
                        if !chain.is_empty() {
                            chain.process_block(buf)?;
                        }
                    }
                    PreparedBranchStage::NestedRack { runtime, .. } => {
                        runtime.process_block(buf)?;
                    }
                }
            }
            if let Some(delay) = &mut branch.scratch_delay {
                delay.process(buf);
            }
        }

        let gain_a = if self.branches[0].muted {
            0.0
        } else {
            self.branches[0].gain
        };
        let gain_b = if self.branches[1].muted {
            0.0
        } else {
            self.branches[1].gain
        };
        let buf_a = &self.branches[0].scratch[..len];
        let buf_b = &self.branches[1].scratch[..len];
        if let Some(mix) = mix {
            for (((dst, a), b), &wet) in frames.iter_mut().zip(buf_a).zip(buf_b).zip(mix) {
                let dry = 1.0 - wet;
                *dst = [a[0] * dry + b[0] * wet, a[1] * dry + b[1] * wet];
            }
        } else if gain_a == 0.0 && gain_b == 0.0 {
            frames.fill([0.0; 2]);
        } else if gain_a == 0.0 {
            for (dst, &b) in frames.iter_mut().zip(buf_b) {
                *dst = [b[0] * gain_b, b[1] * gain_b];
            }
        } else if gain_b == 0.0 {
            for (dst, &a) in frames.iter_mut().zip(buf_a) {
                *dst = [a[0] * gain_a, a[1] * gain_a];
            }
        } else {
            for ((dst, &a), &b) in frames.iter_mut().zip(buf_a).zip(buf_b) {
                *dst = [a[0] * gain_a + b[0] * gain_b, a[1] * gain_a + b[1] * gain_b];
            }
        }
        Ok(())
    }

    /// Commit speculative block histories for both branches, nested racks, and
    /// all delay rings.
    pub fn commit_block(&mut self) {
        if self.block_started {
            for branch in &mut self.branches {
                for stage in &mut branch.stages {
                    match stage {
                        PreparedBranchStage::Chain(chain) => chain.commit_block(),
                        PreparedBranchStage::NestedRack { runtime, .. } => runtime.commit_block(),
                    }
                }
                std::mem::swap(&mut branch.committed_delay, &mut branch.scratch_delay);
            }
            std::mem::swap(&mut self.committed_rack_dry, &mut self.scratch_rack_dry);
            self.block_started = false;
        }
    }

    /// Discard speculative block changes and retain committed histories.
    pub fn rollback_block(&mut self) {
        if self.block_started {
            for branch in &mut self.branches {
                for stage in &mut branch.stages {
                    match stage {
                        PreparedBranchStage::Chain(chain) => chain.rollback_block(),
                        PreparedBranchStage::NestedRack { runtime, .. } => runtime.rollback_block(),
                    }
                }
                if let (Some(scratch), Some(committed)) =
                    (&mut branch.scratch_delay, &branch.committed_delay)
                {
                    scratch.copy_from(committed);
                }
            }
            if let (Some(scratch), Some(committed)) =
                (&mut self.scratch_rack_dry, &self.committed_rack_dry)
            {
                scratch.copy_from(committed);
            }
            self.block_started = false;
        }
    }

    /// Hard reset (Stop): clears all branch chains, nested racks, and delay rings.
    pub fn reset(&mut self) {
        for branch in &mut self.branches {
            for stage in &mut branch.stages {
                match stage {
                    PreparedBranchStage::Chain(chain) => chain.reset(),
                    PreparedBranchStage::NestedRack { runtime, .. } => runtime.reset(),
                }
            }
            if let Some(delay) = &mut branch.committed_delay {
                delay.reset();
            }
            if let Some(delay) = &mut branch.scratch_delay {
                delay.reset();
            }
        }
        if let Some(dry) = &mut self.committed_rack_dry {
            dry.reset();
        }
        if let Some(dry) = &mut self.scratch_rack_dry {
            dry.reset();
        }
        self.block_started = false;
        self.tail_mode = false;
    }

    /// True only when no uncommitted block is open, active branch chains and
    /// nested racks are quiescent, and every active delay ring holds silence.
    /// Bypassed racks route solely through `committed_rack_dry`.
    pub fn committed_is_quiescent(&self) -> bool {
        !self.block_started
            && self
                .committed_rack_dry
                .as_ref()
                .is_none_or(CompensationDelay::is_quiet)
            && (self.bypassed
                || self.branches.iter().all(|branch| {
                    branch.stages.iter().all(|stage| match stage {
                        PreparedBranchStage::Chain(chain) => {
                            chain.committed_range_is_quiescent(0..chain.len())
                        }
                        PreparedBranchStage::NestedRack { runtime, .. } => {
                            runtime.committed_is_quiescent()
                        }
                    }) && branch
                        .committed_delay
                        .as_ref()
                        .is_none_or(CompensationDelay::is_quiet)
                }))
    }

    /// Speculative quiescence inside an open block.
    pub fn speculative_is_quiescent(&self) -> bool {
        self.block_started
            && self
                .scratch_rack_dry
                .as_ref()
                .is_none_or(CompensationDelay::is_quiet)
            && (self.bypassed
                || self.branches.iter().all(|branch| {
                    branch.stages.iter().all(|stage| match stage {
                        PreparedBranchStage::Chain(chain) => {
                            chain.speculative_range_is_quiescent(0..chain.len())
                        }
                        PreparedBranchStage::NestedRack { runtime, .. } => {
                            runtime.speculative_is_quiescent()
                        }
                    }) && branch
                        .scratch_delay
                        .as_ref()
                        .is_none_or(CompensationDelay::is_quiet)
                }))
    }

    /// Read-only compatibility preflight for transferring committed DSP and
    /// compensation-delay history for `branch` from `previous`.
    pub fn can_inherit_branch_from(&self, branch: usize, previous: &Self) -> bool {
        if self.block_started
            || previous.block_started
            || self.rack_id != previous.rack_id
            || self.sample_rate != previous.sample_rate
        {
            return false;
        }
        let (Some(dst), Some(src)) = (self.branches.get(branch), previous.branches.get(branch))
        else {
            return false;
        };
        if dst.branch_id != src.branch_id
            || dst.compensation_delay_frames != src.compensation_delay_frames
            || dst.stages.len() != src.stages.len()
        {
            return false;
        }
        dst.stages
            .iter()
            .zip(src.stages.iter())
            .all(|(d, s)| match (d, s) {
                (PreparedBranchStage::Chain(dc), PreparedBranchStage::Chain(sc)) => {
                    dc.len() == sc.len()
                        && dc.configuration_matches_range(sc, 0..dc.len())
                        && dc.can_inherit_from(sc)
                }
                (
                    PreparedBranchStage::NestedRack {
                        device_id: d_id,
                        runtime: dr,
                    },
                    PreparedBranchStage::NestedRack {
                        device_id: s_id,
                        runtime: sr,
                    },
                ) => {
                    d_id == s_id
                        && dr.rack_id == sr.rack_id
                        && dr.sample_rate == sr.sample_rate
                        && dr.rack_latency_frames == sr.rack_latency_frames
                        && (0..AUDIO_RACK_BRANCH_COUNT)
                            .all(|inner| dr.can_inherit_branch_from(inner, sr))
                }
                _ => false,
            })
    }

    /// Transfer committed histories for each compatible branch (and unchanged
    /// nested sub-branches) without allocating.
    pub fn inherit_compatible_branches_from(
        &mut self,
        previous: &Self,
    ) -> Result<[bool; AUDIO_RACK_BRANCH_COUNT], AudioRackError> {
        if self.block_started || previous.block_started {
            return Err(AudioRackError::BlockNotStarted);
        }
        let mut inherited = [false; AUDIO_RACK_BRANCH_COUNT];
        for (branch, slot) in inherited.iter_mut().enumerate() {
            if self.can_inherit_branch_from(branch, previous) {
                let dst = &mut self.branches[branch];
                let src = &previous.branches[branch];
                for (d_stage, s_stage) in dst.stages.iter_mut().zip(src.stages.iter()) {
                    match (d_stage, s_stage) {
                        (PreparedBranchStage::Chain(dc), PreparedBranchStage::Chain(sc)) => {
                            dc.inherit_from(sc);
                        }
                        (
                            PreparedBranchStage::NestedRack { runtime: dr, .. },
                            PreparedBranchStage::NestedRack { runtime: sr, .. },
                        ) => {
                            let _ = dr.inherit_compatible_branches_from(sr)?;
                        }
                        _ => {}
                    }
                }
                if let (Some(dst_committed), Some(dst_scratch), Some(src_committed)) = (
                    &mut dst.committed_delay,
                    &mut dst.scratch_delay,
                    &src.committed_delay,
                ) {
                    dst_committed.copy_from(src_committed);
                    dst_scratch.copy_from(src_committed);
                }
                *slot = true;
            } else if self.rack_id == previous.rack_id
                && self.sample_rate == previous.sample_rate
                && self.branches[branch].branch_id == previous.branches[branch].branch_id
                && self.branches[branch].compensation_delay_frames
                    == previous.branches[branch].compensation_delay_frames
                && self.branches[branch].stages.len() == previous.branches[branch].stages.len()
            {
                // Partial nested inheritance: preserve unchanged sibling inner
                // branches inside a matching nested Audio Rack.
                let dst = &mut self.branches[branch];
                let src = &previous.branches[branch];
                for (d_stage, s_stage) in dst.stages.iter_mut().zip(src.stages.iter()) {
                    if let (
                        PreparedBranchStage::NestedRack {
                            device_id: d_id,
                            runtime: dr,
                        },
                        PreparedBranchStage::NestedRack {
                            device_id: s_id,
                            runtime: sr,
                        },
                    ) = (d_stage, s_stage)
                        && d_id == s_id
                        && dr.rack_id == sr.rack_id
                    {
                        let _ = dr.inherit_compatible_branches_from(sr)?;
                    }
                }
            }
        }
        if self.rack_id == previous.rack_id
            && self.sample_rate == previous.sample_rate
            && self.rack_latency_frames == previous.rack_latency_frames
            && let (Some(dst_committed), Some(dst_scratch), Some(src_committed)) = (
                &mut self.committed_rack_dry,
                &mut self.scratch_rack_dry,
                &previous.committed_rack_dry,
            )
        {
            dst_committed.copy_from(src_committed);
            dst_scratch.copy_from(src_committed);
        }
        Ok(inherited)
    }
}
