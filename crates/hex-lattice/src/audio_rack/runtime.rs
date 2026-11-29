use super::*;
use crate::{
    DeviceMeter, DevicePreparationContext, EMPTY_DEVICE_RESOURCES, NativeDeviceRegistry,
    NativeRuntimeChain, PreparedParameterAutomation, PreparedRuntimeInstance, ProcessorChainOwner,
    ProcessorInstanceIdentity, StereoFrame,
};
use std::{num::NonZeroU64, sync::Arc};

/// Exact-capacity control-allocated stereo delay ring for branch PDC alignment
/// and latency-aligned rack bypass. Callback operations never reallocate or drop.
struct CompensationDelay {
    frames: Vec<StereoFrame>,
    next: usize,
    non_zero_remaining: usize,
}

impl CompensationDelay {
    fn new_on_control(len: u32) -> Result<Self, AudioRackError> {
        let count = usize::try_from(len).map_err(|_| AudioRackError::CompensationDelayExceeded)?;
        let mut frames = Vec::new();
        frames
            .try_reserve_exact(count)
            .map_err(|_| AudioRackError::AllocationFailed)?;
        frames.resize(count, [0.0; 2]);
        Ok(Self {
            frames,
            next: 0,
            non_zero_remaining: 0,
        })
    }

    fn process(&mut self, samples: &mut [StereoFrame]) {
        let len = self.frames.len();
        let n = samples.len();
        if len == 0 || n == 0 {
            return;
        }
        if self.non_zero_remaining == 0 && samples.iter().all(|s| s[0] == 0.0 && s[1] == 0.0) {
            self.next = (self.next + n) % len;
            return;
        }
        if n <= len {
            let first = n.min(len - self.next);
            let second = n - first;
            self.frames[self.next..self.next + first].swap_with_slice(&mut samples[..first]);
            if second > 0 {
                self.frames[..second].swap_with_slice(&mut samples[first..]);
            }
            // Newly pushed samples now live in `frames[next..next+first]` followed by `frames[..second]`.
            let latest_pos = self.frames[..second]
                .iter()
                .rposition(|s| s[0] != 0.0 || s[1] != 0.0)
                .map(|p| first + p)
                .or_else(|| {
                    self.frames[self.next..self.next + first]
                        .iter()
                        .rposition(|s| s[0] != 0.0 || s[1] != 0.0)
                });
            let mut next = self.next + n;
            if next >= len {
                next -= len;
            }
            self.next = next;
            let decayed = self.non_zero_remaining.saturating_sub(n);
            self.non_zero_remaining = match latest_pos {
                Some(pos) => decayed.max(len - n + 1 + pos),
                None => decayed,
            };
            return;
        }
        let mut next = self.next;
        let mut last_nonzero_from_end = 0_usize;
        for (i, sample) in samples.iter_mut().enumerate() {
            let input = *sample;
            if input[0] != 0.0 || input[1] != 0.0 {
                last_nonzero_from_end = n - i;
            }
            let out = self.frames[next];
            self.frames[next] = input;
            next += 1;
            if next == len {
                next = 0;
            }
            *sample = out;
        }
        self.next = next;
        let decayed = self.non_zero_remaining.saturating_sub(n);
        if last_nonzero_from_end > 0 {
            let from_input = len.saturating_sub(last_nonzero_from_end - 1);
            self.non_zero_remaining = decayed.max(from_input);
        } else {
            self.non_zero_remaining = decayed;
        }
    }

    /// Push `input` into the delay ring without emitting delayed output.
    fn push_slice(&mut self, input: &[StereoFrame]) {
        let len = self.frames.len();
        let n = input.len();
        if len == 0 || n == 0 {
            return;
        }
        if self.non_zero_remaining == 0 && input.iter().all(|s| s[0] == 0.0 && s[1] == 0.0) {
            self.next = (self.next + n) % len;
            return;
        }
        if n >= len {
            let start_next = (self.next + (n - len)) % len;
            let tail = &input[n - len..];
            let first = len - start_next;
            self.frames[start_next..].copy_from_slice(&tail[..first]);
            self.frames[..start_next].copy_from_slice(&tail[first..]);
            self.next = start_next;
            self.non_zero_remaining = tail
                .iter()
                .rposition(|s| s[0] != 0.0 || s[1] != 0.0)
                .map_or(0, |pos| pos + 1);
        } else {
            let first = n.min(len - self.next);
            self.frames[self.next..self.next + first].copy_from_slice(&input[..first]);
            if first < n {
                self.frames[..n - first].copy_from_slice(&input[first..]);
            }
            let mut next = self.next + n;
            if next >= len {
                next -= len;
            }
            self.next = next;
            let decayed = self.non_zero_remaining.saturating_sub(n);
            self.non_zero_remaining = match input.iter().rposition(|s| s[0] != 0.0 || s[1] != 0.0) {
                Some(pos) => decayed.max(len - n + 1 + pos),
                None => decayed,
            };
        }
    }

    fn copy_from(&mut self, source: &Self) {
        if self.frames.len() == source.frames.len() {
            if self.non_zero_remaining > 0 || source.non_zero_remaining > 0 {
                self.frames.copy_from_slice(&source.frames);
            }
            self.next = source.next;
            self.non_zero_remaining = source.non_zero_remaining;
        }
    }

    fn reset(&mut self) {
        if self.non_zero_remaining > 0 {
            self.frames.fill([0.0; 2]);
            self.non_zero_remaining = 0;
        }
        self.next = 0;
    }

    #[inline]
    fn is_quiet(&self) -> bool {
        self.non_zero_remaining == 0
    }
}

enum PreparedBranchStage {
    Chain(NativeRuntimeChain),
    NestedRack {
        device_id: NonZeroU64,
        runtime: Box<AudioRackRuntime>,
    },
}

struct PreparedBranchRuntime {
    branch_id: NonZeroU64,
    gain: f32,
    muted: bool,
    stages: Vec<PreparedBranchStage>,
    branch_latency_frames: u32,
    compensation_delay_frames: u32,
    committed_delay: Option<CompensationDelay>,
    scratch_delay: Option<CompensationDelay>,
    scratch: Vec<StereoFrame>,
}

/// Control-prepared, real-time-safe nested native Audio Rack runtime.
///
/// All branch chains, depth-2 nested racks, compensation delay rings,
/// rack-bypass dry delays, and scratch buffers are allocated on control during
/// `prepare_on_control`. Callback execution (`begin_block`, `process_block`,
/// `commit_block`, `rollback_block`, `reset`, `begin_output_tail`,
/// `inherit_compatible_branches_from`) performs zero heap allocations, locks,
/// I/O, or final drops.
pub struct AudioRackRuntime {
    rack_id: NonZeroU64,
    sample_rate: u32,
    bypassed: bool,
    rack_latency_frames: u32,
    max_block_frames: usize,
    declared_storage_bytes: usize,
    total_work_stages: usize,
    branches: [PreparedBranchRuntime; AUDIO_RACK_BRANCH_COUNT],
    committed_rack_dry: Option<CompensationDelay>,
    scratch_rack_dry: Option<CompensationDelay>,
    block_started: bool,
    tail_mode: bool,
}

impl AudioRackRuntime {
    /// Validate `spec`, resolve active Rack macro mappings via canonical
    /// parameter semantics, and prepare all serial/nested effect branches, PDC
    /// delay alignment, and preallocated scratch buffers on the control thread.
    pub fn prepare_on_control(
        owner: ProcessorChainOwner,
        spec: &AudioRackSpec,
        registry: &NativeDeviceRegistry<'_>,
        limits: AudioRackLimits,
    ) -> Result<Self, AudioRackError> {
        Self::prepare_on_control_with_overrides(owner, spec, registry, limits, &[])
    }

    /// Control-side preparation honoring explicit per-target automation overrides
    /// for mappings configured with `AudioRackMacroPrecedence::AutomationOverridesMacro`.
    pub fn prepare_on_control_with_overrides(
        owner: ProcessorChainOwner,
        spec: &AudioRackSpec,
        registry: &NativeDeviceRegistry<'_>,
        limits: AudioRackLimits,
        automated_targets: &[(NonZeroU64, hex_lattice_contract::ParameterId)],
    ) -> Result<Self, AudioRackError> {
        spec.validate(&limits)?;
        if !owner.is_valid() {
            return Err(AudioRackError::RuntimeBudgetExceeded);
        }
        let (effective, _) =
            macros::resolve_rack_macros_on_control(spec, registry, automated_targets)?;
        Self::prepare_on_control_at_depth(owner, &effective, registry, limits, 1)
    }

    fn prepare_on_control_at_depth(
        owner: ProcessorChainOwner,
        spec: &AudioRackSpec,
        registry: &NativeDeviceRegistry<'_>,
        limits: AudioRackLimits,
        depth: usize,
    ) -> Result<Self, AudioRackError> {
        if depth == 0 || depth > limits.max_depth {
            return Err(AudioRackError::RecursionProhibited);
        }
        let tuning = crate::TuningTable::default();
        let context = DevicePreparationContext {
            sample_rate: spec.sample_rate,
            tuning: &tuning,
            resources: &EMPTY_DEVICE_RESOURCES,
        };
        struct PreparedBranchParts {
            stages: Vec<PreparedBranchStage>,
            latency_frames: u32,
            storage_bytes: usize,
            work_stages: usize,
        }
        let mut prepared_branches: [Option<PreparedBranchParts>; AUDIO_RACK_BRANCH_COUNT] =
            [None, None];

        for (branch_index, branch) in spec.branches.iter().enumerate() {
            let mut stages = Vec::new();
            let mut pending_leaves = Vec::new();
            let mut branch_latency = 0_u32;
            let mut branch_bytes = 0_usize;
            let mut branch_work_stages = 0_usize;

            let flush_leaves = |pending: &mut Vec<PreparedRuntimeInstance>,
                                stages: &mut Vec<PreparedBranchStage>,
                                branch_bytes: &mut usize,
                                branch_work_stages: &mut usize|
             -> Result<(), AudioRackError> {
                if pending.is_empty() {
                    return Ok(());
                }
                let count = pending.len();
                let instances = std::mem::take(pending);
                let chain = NativeRuntimeChain::new_prepared(instances)?;
                let chain_bytes = chain
                    .storage_view()
                    .entry_capacity_bytes()
                    .ok_or(AudioRackError::RuntimeBudgetExceeded)?
                    .checked_add(chain.declared_pair_bytes())
                    .ok_or(AudioRackError::RuntimeBudgetExceeded)?;
                *branch_bytes = branch_bytes
                    .checked_add(chain_bytes)
                    .ok_or(AudioRackError::RuntimeBudgetExceeded)?;
                *branch_work_stages = branch_work_stages
                    .checked_add(count)
                    .ok_or(AudioRackError::WorkBudgetExceeded)?;
                stages.push(PreparedBranchStage::Chain(chain));
                Ok(())
            };

            for device in &branch.devices {
                if device.state.type_id() == AUDIO_RACK_TYPE_ID {
                    flush_leaves(
                        &mut pending_leaves,
                        &mut stages,
                        &mut branch_bytes,
                        &mut branch_work_stages,
                    )?;
                    let mut nested_spec = AudioRackSpec::decode_state(&device.state)?;
                    if device.bypassed {
                        nested_spec.bypassed = true;
                    }
                    let nested_runtime = Self::prepare_on_control_at_depth(
                        owner,
                        &nested_spec,
                        registry,
                        limits,
                        depth + 1,
                    )?;
                    branch_latency = branch_latency
                        .checked_add(nested_runtime.rack_latency_frames())
                        .ok_or(AudioRackError::CompensationDelayExceeded)?;
                    branch_bytes = branch_bytes
                        .checked_add(nested_runtime.declared_storage_bytes())
                        .ok_or(AudioRackError::RuntimeBudgetExceeded)?;
                    branch_work_stages = branch_work_stages
                        .checked_add(nested_runtime.total_work_stages)
                        .ok_or(AudioRackError::WorkBudgetExceeded)?;
                    stages.push(PreparedBranchStage::NestedRack {
                        device_id: device.device_id,
                        runtime: Box::new(nested_runtime),
                    });
                } else {
                    let identity = ProcessorInstanceIdentity {
                        owner,
                        device_id: device.device_id.get(),
                    };
                    let prepared =
                        registry.prepare_runtime_instance(identity, &device.state, &context)?;
                    let migrated = registry.migrate_state(&device.state)?;
                    let instance = PreparedRuntimeInstance {
                        modulation: None,
                        automation: PreparedParameterAutomation::default(),
                        meter: Arc::new(DeviceMeter::default()),
                        owner,
                        device_id: device.device_id.get(),
                        device_type: migrated.type_id(),
                        matrix: prepared.matrix,
                        bypassed: device.bypassed,
                        sample_rate: spec.sample_rate,
                        configuration: Some(Arc::new(migrated)),
                        definition: prepared.processor,
                    };
                    let latency = instance
                        .algorithmic_latency_frames()
                        .ok_or(AudioRackError::UnknownBranchLatency)?;
                    branch_latency = branch_latency
                        .checked_add(latency)
                        .ok_or(AudioRackError::CompensationDelayExceeded)?;
                    pending_leaves.push(instance);
                }
            }
            flush_leaves(
                &mut pending_leaves,
                &mut stages,
                &mut branch_bytes,
                &mut branch_work_stages,
            )?;
            stages.shrink_to_fit();
            prepared_branches[branch_index] = Some(PreparedBranchParts {
                stages,
                latency_frames: branch_latency,
                storage_bytes: branch_bytes,
                work_stages: branch_work_stages,
            });
        }

        let [
            Some(PreparedBranchParts {
                stages: stages_a,
                latency_frames: lat_a,
                storage_bytes: bytes_a,
                work_stages: work_a,
            }),
            Some(PreparedBranchParts {
                stages: stages_b,
                latency_frames: lat_b,
                storage_bytes: bytes_b,
                work_stages: work_b,
            }),
        ] = prepared_branches
        else {
            return Err(AudioRackError::AllocationFailed);
        };

        let rack_latency_frames = lat_a.max(lat_b);
        let comp_a = rack_latency_frames - lat_a;
        let comp_b = rack_latency_frames - lat_b;
        if comp_a > limits.max_compensation_delay_frames
            || comp_b > limits.max_compensation_delay_frames
            || rack_latency_frames > limits.max_compensation_delay_frames
        {
            return Err(AudioRackError::CompensationDelayExceeded);
        }

        let total_work_stages = work_a
            .checked_add(work_b)
            .and_then(|s| s.checked_add(4))
            .ok_or(AudioRackError::WorkBudgetExceeded)?;
        let work_units = total_work_stages
            .checked_mul(limits.max_block_frames)
            .ok_or(AudioRackError::WorkBudgetExceeded)?;
        if work_units > limits.max_work_units_per_block {
            return Err(AudioRackError::WorkBudgetExceeded);
        }

        let scratch_bytes = limits
            .max_block_frames
            .checked_mul(std::mem::size_of::<StereoFrame>())
            .and_then(|one| one.checked_mul(AUDIO_RACK_BRANCH_COUNT))
            .ok_or(AudioRackError::RuntimeBudgetExceeded)?;
        let delay_frames_total = usize::try_from(comp_a)
            .ok()
            .and_then(|a| a.checked_add(usize::try_from(comp_b).ok()?))
            .and_then(|ab| ab.checked_add(usize::try_from(rack_latency_frames).ok()?))
            .ok_or(AudioRackError::RuntimeBudgetExceeded)?;
        let delay_bytes = delay_frames_total
            .checked_mul(2)
            .and_then(|pairs| pairs.checked_mul(std::mem::size_of::<StereoFrame>()))
            .ok_or(AudioRackError::RuntimeBudgetExceeded)?;
        let declared_storage_bytes = bytes_a
            .checked_add(bytes_b)
            .and_then(|sum| sum.checked_add(scratch_bytes))
            .and_then(|sum| sum.checked_add(delay_bytes))
            .ok_or(AudioRackError::RuntimeBudgetExceeded)?;
        if declared_storage_bytes > limits.max_pair_bytes {
            return Err(AudioRackError::RuntimeBudgetExceeded);
        }

        let make_delay_pair = |frames: u32| -> Result<
            (Option<CompensationDelay>, Option<CompensationDelay>),
            AudioRackError,
        > {
            if frames == 0 {
                Ok((None, None))
            } else {
                Ok((
                    Some(CompensationDelay::new_on_control(frames)?),
                    Some(CompensationDelay::new_on_control(frames)?),
                ))
            }
        };
        let make_scratch = |len: usize| -> Result<Vec<StereoFrame>, AudioRackError> {
            let mut buf = Vec::new();
            buf.try_reserve_exact(len)
                .map_err(|_| AudioRackError::AllocationFailed)?;
            buf.resize(len, [0.0; 2]);
            Ok(buf)
        };

        let (committed_delay_a, scratch_delay_a) = make_delay_pair(comp_a)?;
        let (committed_delay_b, scratch_delay_b) = make_delay_pair(comp_b)?;
        let (committed_rack_dry, scratch_rack_dry) = make_delay_pair(rack_latency_frames)?;

        let branch_a = PreparedBranchRuntime {
            branch_id: spec.branches[0].branch_id,
            gain: spec.branches[0].gain,
            muted: spec.branches[0].muted,
            stages: stages_a,
            branch_latency_frames: lat_a,
            compensation_delay_frames: comp_a,
            committed_delay: committed_delay_a,
            scratch_delay: scratch_delay_a,
            scratch: make_scratch(limits.max_block_frames)?,
        };
        let branch_b = PreparedBranchRuntime {
            branch_id: spec.branches[1].branch_id,
            gain: spec.branches[1].gain,
            muted: spec.branches[1].muted,
            stages: stages_b,
            branch_latency_frames: lat_b,
            compensation_delay_frames: comp_b,
            committed_delay: committed_delay_b,
            scratch_delay: scratch_delay_b,
            scratch: make_scratch(limits.max_block_frames)?,
        };

        Ok(Self {
            rack_id: spec.rack_id,
            sample_rate: spec.sample_rate,
            bypassed: spec.bypassed,
            rack_latency_frames,
            max_block_frames: limits.max_block_frames,
            declared_storage_bytes,
            total_work_stages,
            branches: [branch_a, branch_b],
            committed_rack_dry,
            scratch_rack_dry,
            block_started: false,
            tail_mode: false,
        })
    }

    pub const fn rack_id(&self) -> NonZeroU64 {
        self.rack_id
    }

    pub const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub const fn is_bypassed(&self) -> bool {
        self.bypassed
    }

    pub const fn rack_latency_frames(&self) -> u32 {
        self.rack_latency_frames
    }

    pub const fn max_block_frames(&self) -> usize {
        self.max_block_frames
    }

    pub const fn declared_storage_bytes(&self) -> usize {
        self.declared_storage_bytes
    }

    pub fn branch_id(&self, branch: usize) -> Option<NonZeroU64> {
        self.branches.get(branch).map(|b| b.branch_id)
    }

    pub fn branch_latency_frames(&self, branch: usize) -> Option<u32> {
        self.branches.get(branch).map(|b| b.branch_latency_frames)
    }

    pub fn branch_compensation_delay_frames(&self, branch: usize) -> Option<u32> {
        self.branches
            .get(branch)
            .map(|b| b.compensation_delay_frames)
    }

    pub fn nested_rack_count(&self) -> usize {
        self.branches
            .iter()
            .flat_map(|b| b.stages.iter())
            .filter(|s| matches!(s, PreparedBranchStage::NestedRack { .. }))
            .count()
    }

    pub fn nested_rack_latency_frames(&self, nested_rack_id: NonZeroU64) -> Option<u32> {
        for branch in &self.branches {
            for stage in &branch.stages {
                if let PreparedBranchStage::NestedRack { runtime, .. } = stage
                    && runtime.rack_id == nested_rack_id
                {
                    return Some(runtime.rack_latency_frames);
                }
            }
        }
        None
    }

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

        if self.bypassed && !self.tail_mode {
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
        if gain_a == 0.0 && gain_b == 0.0 {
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

    /// True only when no uncommitted block is open, all branch chains and
    /// nested racks are quiescent, and every delay ring holds silence.
    pub fn committed_is_quiescent(&self) -> bool {
        !self.block_started
            && self.branches.iter().all(|branch| {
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
            })
            && self
                .committed_rack_dry
                .as_ref()
                .is_none_or(CompensationDelay::is_quiet)
    }

    /// Speculative quiescence inside an open block.
    pub fn speculative_is_quiescent(&self) -> bool {
        self.block_started
            && self.branches.iter().all(|branch| {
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
            })
            && self
                .scratch_rack_dry
                .as_ref()
                .is_none_or(CompensationDelay::is_quiet)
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
