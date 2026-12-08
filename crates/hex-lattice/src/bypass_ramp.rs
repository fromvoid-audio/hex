//! Transactional wet/dry transition for compatible native effect handoffs.
use hex_lattice_contract::DeviceContractError;

const MAX_ALIGNED_DRY_FRAMES: usize = 16;
/// Maximum passive pass-level compensation delay retained until Stop/next Play
/// per `docs/design/live-repatching-brief.md` rule 10. Matches the bounded
/// reserved bypass capacity so any admitted latency reduction fits without
/// callback allocation.
pub const MAX_MAIN_PASS_DELAY_FRAMES: u32 = crate::MAX_RESERVED_BYPASS_FRAMES;
const MAX_MAIN_PASS_DRY_FRAMES: usize = MAX_MAIN_PASS_DELAY_FRAMES as usize;

/// Value-only aligned PCM retained at Main when an original processor retires.
pub type MainPassDelay = InlineDryDelay<MAX_MAIN_PASS_DRY_FRAMES>;

/// Inline aligned dry history can outlive the processor that filled it.
/// It contains only PCM and a cursor, with no owned DSP or allocation.
#[derive(Clone, Copy, Debug)]
pub struct InlineDryDelay<const CAPACITY: usize> {
    frames: [[f32; 2]; CAPACITY],
    len: usize,
    next: usize,
}

impl<const CAPACITY: usize> InlineDryDelay<CAPACITY> {
    const EMPTY: Self = Self {
        frames: [[0.0; 2]; CAPACITY],
        len: 0,
        next: 0,
    };

    #[inline(never)]
    fn ensure_slot(out: &mut Option<Self>) -> &mut Self {
        out.get_or_insert(Self::EMPTY)
    }

    /// Copy a committed ring directly into `out`, touching only the active
    /// `frames.len()` prefix when reusing an existing slot.
    pub fn copy_committed_ring_into(
        out: &mut Option<Self>,
        frames: &[[f32; 2]],
        next: usize,
    ) -> bool {
        if frames.is_empty() || frames.len() > CAPACITY || next >= frames.len() {
            *out = None;
            return false;
        }
        let slot = Self::ensure_slot(out);
        slot.frames[..frames.len()].copy_from_slice(frames);
        slot.len = frames.len();
        slot.next = next;
        true
    }

    /// Copy a committed ring without transferring its allocation or provider.
    pub fn copy_committed_ring(frames: &[[f32; 2]], next: usize) -> Option<Self> {
        let mut out = None;
        Self::copy_committed_ring_into(&mut out, frames, next).then_some(())?;
        out
    }

    /// Initialize or reuse `out` as a zero-filled pass-level compensation delay
    /// of `len` frames (`1..=CAPACITY`), zeroing only the active `len` frames.
    pub fn zeroed_into(out: &mut Option<Self>, len: usize) -> bool {
        if !(1..=CAPACITY).contains(&len) {
            *out = None;
            return false;
        }
        let slot = Self::ensure_slot(out);
        slot.frames[..len].fill([0.0; 2]);
        slot.len = len;
        slot.next = 0;
        true
    }

    /// Construct a zero-filled pass-level compensation delay of `len` frames
    /// (`1..=CAPACITY`) with no heap allocation.
    pub fn zeroed(len: usize) -> Option<Self> {
        let mut out = None;
        Self::zeroed_into(&mut out, len).then_some(())?;
        out
    }

    /// Copy only the active frames of `self` into `out` without copying unused
    /// trailing capacity.
    pub fn copy_into(&self, out: &mut Option<Self>) {
        let slot = Self::ensure_slot(out);
        slot.frames[..self.len].copy_from_slice(&self.frames[..self.len]);
        slot.len = self.len;
        slot.next = self.next;
    }

    /// Add a committed ring's samples (ordered oldest-to-newest starting at
    /// `next`) into `self` in place. Requires `self.next == 0` and identical length.
    pub fn add_committed_ring(&mut self, frames: &[[f32; 2]], next: usize) -> bool {
        if self.next != 0 || frames.len() != self.len || next >= self.len {
            return false;
        }
        for offset in 0..self.len {
            let src = frames[(next + offset) % self.len];
            self.frames[offset][0] += src[0];
            self.frames[offset][1] += src[1];
        }
        true
    }

    /// Extend `self` in place by `extra` additional frames while preserving
    /// every committed sample already queued in `self` in FIFO order.
    pub fn extend_in_place(&mut self, extra: usize) -> bool {
        if extra == 0 {
            return true;
        }
        let Some(new_len) = self.len.checked_add(extra).filter(|&n| n <= CAPACITY) else {
            return false;
        };
        if self.next > 0 && self.len > 0 {
            self.frames[..self.len].rotate_left(self.next);
        }
        self.frames[self.len..new_len].fill([0.0; 2]);
        self.len = new_len;
        self.next = 0;
        true
    }

    /// Write an extended copy of `self` directly into `out`, touching only the
    /// active prefix and newly added delta frames.
    pub fn extend_into(&self, extra: usize, out: &mut Option<Self>) -> bool {
        if extra == 0 {
            self.copy_into(out);
            return true;
        }
        let Some(new_len) = self.len.checked_add(extra).filter(|&n| n <= CAPACITY) else {
            *out = None;
            return false;
        };
        let slot = Self::ensure_slot(out);
        let tail = self.len - self.next;
        slot.frames[..tail].copy_from_slice(&self.frames[self.next..self.len]);
        slot.frames[tail..self.len].copy_from_slice(&self.frames[..self.next]);
        slot.frames[self.len..new_len].fill([0.0; 2]);
        slot.len = new_len;
        slot.next = 0;
        true
    }

    /// Extend an existing pass delay by `extra` additional frames while
    /// preserving every committed sample already queued in `self` in FIFO order.
    pub fn with_additional_delay(&self, extra: usize) -> Option<Self> {
        let mut out = None;
        self.extend_into(extra, &mut out).then_some(())?;
        out
    }

    /// Shrink `self` in place to `new_len` frames (`1..=self.len`), preserving
    /// the next `new_len` queued frames in FIFO order.
    pub fn shrink_in_place(&mut self, new_len: usize) -> bool {
        if new_len == self.len {
            return true;
        }
        if !(1..self.len).contains(&new_len) {
            return false;
        }
        if self.next > 0 {
            self.frames[..self.len].rotate_left(self.next);
        }
        self.len = new_len;
        self.next = 0;
        true
    }

    /// Write a shrunk copy of `self` directly into `out`, touching only the
    /// retained `new_len` active frames.
    pub fn shrink_into(&self, new_len: usize, out: &mut Option<Self>) -> bool {
        if new_len == self.len {
            self.copy_into(out);
            return true;
        }
        if !(1..self.len).contains(&new_len) {
            *out = None;
            return false;
        }
        let slot = Self::ensure_slot(out);
        let first = new_len.min(self.len - self.next);
        slot.frames[..first].copy_from_slice(&self.frames[self.next..self.next + first]);
        if first < new_len {
            slot.frames[first..new_len].copy_from_slice(&self.frames[..new_len - first]);
        }
        slot.len = new_len;
        slot.next = 0;
        true
    }

    /// Shrink an existing pass delay to `new_len` frames (`1..self.len`),
    /// preserving the next `new_len` queued frames in FIFO order so re-inserted
    /// or re-enabled latency devices consume part of the existing pass floor.
    pub fn shrink_to(&self, new_len: usize) -> Option<Self> {
        let mut out = None;
        self.shrink_into(new_len, &mut out).then_some(())?;
        out
    }

    pub fn latency_frames(&self) -> u32 {
        self.len as u32
    }

    /// Change PCM values in a private copy without moving its playback cursor.
    pub fn map_frames(&mut self, mut map: impl FnMut([f32; 2]) -> [f32; 2]) {
        for frame in &mut self.frames[..self.len] {
            *frame = map(*frame);
        }
    }

    pub fn process(&mut self, frames: &mut [[f32; 2]]) {
        for frame in frames {
            *frame = advance(&mut self.frames[..self.len], &mut self.next, *frame);
        }
    }

    pub fn reset(&mut self) {
        self.frames[..self.len].fill([0.0; 2]);
        self.next = 0;
    }
}

/// Dry input has one control-allocated owner per committed/speculative history.
/// Short legacy delays remain inline. The separately admitted owned lookahead
/// reserves exact configured storage before publication; callback operations
/// copy samples in place and never clone, replace, grow or destroy a buffer.
pub(crate) struct AlignedDry {
    storage: DryStorage,
}
// Keep lengths and cursor construction private to this history owner.
enum DryStorage {
    Inline(InlineDryDelay<MAX_ALIGNED_DRY_FRAMES>),
    Reserved { frames: Vec<[f32; 2]>, next: usize },
}
impl AlignedDry {
    pub(crate) fn new(latency: Option<u32>) -> Option<Self> {
        let len = usize::try_from(latency?).ok()?;
        (1..=MAX_ALIGNED_DRY_FRAMES).contains(&len).then_some(Self {
            storage: DryStorage::Inline(InlineDryDelay {
                frames: [[0.0; 2]; MAX_ALIGNED_DRY_FRAMES],
                len,
                next: 0,
            }),
        })
    }
    pub(crate) fn reserved(frames: u32) -> Result<Self, DeviceContractError> {
        if !(1..=crate::MAX_RESERVED_BYPASS_FRAMES).contains(&frames) {
            return Err(DeviceContractError::InvalidDescriptor);
        }
        let len =
            usize::try_from(frames).map_err(|_| DeviceContractError::RuntimeBudgetExceeded)?;
        let mut frames = Vec::new();
        frames
            .try_reserve_exact(len)
            .map_err(|_| DeviceContractError::RuntimeAllocation)?;
        // The aggregate quote charges this exact logical capacity, excluding
        // allocator bookkeeping. Refuse an allocator's larger logical reserve.
        if frames.capacity() != len {
            return Err(DeviceContractError::RuntimeBudgetExceeded);
        }
        frames.resize(len, [0.0; 2]);
        Ok(Self {
            storage: DryStorage::Reserved { frames, next: 0 },
        })
    }
    pub(crate) fn reserved_storage(&self) -> Option<&Vec<[f32; 2]>> {
        match &self.storage {
            DryStorage::Reserved { frames, .. } => Some(frames),
            DryStorage::Inline(_) => None,
        }
    }
    fn parts(&self) -> (&[[f32; 2]], usize) {
        match &self.storage {
            DryStorage::Inline(dry) => (&dry.frames[..dry.len], dry.next),
            DryStorage::Reserved { frames, next } => (frames, *next),
        }
    }
    fn parts_mut(&mut self) -> (&mut [[f32; 2]], &mut usize) {
        match &mut self.storage {
            DryStorage::Inline(dry) => (&mut dry.frames[..dry.len], &mut dry.next),
            DryStorage::Reserved { frames, next } => (frames, next),
        }
    }
    pub(crate) fn can_copy_from(&self, previous: &Self) -> bool {
        std::mem::discriminant(&self.storage) == std::mem::discriminant(&previous.storage)
            && self.parts().0.len() == previous.parts().0.len()
    }
    pub(crate) fn copy_from(&mut self, previous: &Self) -> bool {
        if !self.can_copy_from(previous) {
            return false;
        }
        let (source, old_next) = previous.parts();
        let (destination, next) = self.parts_mut();
        destination.copy_from_slice(source);
        *next = old_next;
        true
    }
    pub(crate) fn advance(&mut self, input: [f32; 2]) -> [f32; 2] {
        let (frames, next) = self.parts_mut();
        advance(frames, next, input)
    }
    /// Advance the ring with a whole block when the shifted-out dry samples are
    /// unused. Exact same final ring contents and cursor as calling `advance`
    /// for each frame in `input`.
    pub(crate) fn advance_discard(&mut self, input: &[[f32; 2]]) {
        if input.is_empty() {
            return;
        }
        let (ring, next) = self.parts_mut();
        let cap = ring.len();
        if cap == 0 {
            return;
        }
        if input.len() >= cap {
            let tail = &input[input.len() - cap..];
            let new_next = (*next + input.len()) % cap;
            let first = cap - new_next;
            ring[new_next..].copy_from_slice(&tail[..first]);
            ring[..new_next].copy_from_slice(&tail[first..]);
            *next = new_next;
        } else {
            let first = input.len().min(cap - *next);
            ring[*next..*next + first].copy_from_slice(&input[..first]);
            let second = input.len() - first;
            ring[..second].copy_from_slice(&input[first..]);
            *next = (*next + input.len()) % cap;
        }
    }
    pub(crate) fn main_pass_latency_frames(&self) -> Option<u32> {
        let len = self.parts().0.len();
        (1..=MAX_MAIN_PASS_DRY_FRAMES)
            .contains(&len)
            .then_some(len as u32)
    }
    pub(crate) fn write_main_pass_delay(&self, out: &mut Option<MainPassDelay>) -> bool {
        let (frames, next) = self.parts();
        MainPassDelay::copy_committed_ring_into(out, frames, next)
    }
    pub(crate) fn is_quiet(&self) -> bool {
        self.parts().0.iter().all(|f| *f == [0.0; 2])
    }
    pub(crate) fn reset(&mut self) {
        let (frames, next) = self.parts_mut();
        frames.fill([0.0; 2]);
        *next = 0;
    }
}

fn advance(frames: &mut [[f32; 2]], next: &mut usize, input: [f32; 2]) -> [f32; 2] {
    let dry = std::mem::replace(&mut frames[*next], input);
    *next += 1;
    if *next == frames.len() {
        *next = 0;
    }
    dry
}

/// Both options have the same prepared layout within one transaction. A
/// cross-owner caller must preflight compatibility; mismatch never mutates.
pub(crate) fn copy_dry(
    destination: &mut Option<AlignedDry>,
    previous: &Option<AlignedDry>,
) -> bool {
    match (destination.as_mut(), previous.as_ref()) {
        (Some(destination), Some(previous)) => destination.copy_from(previous),
        (None, None) => true,
        _ => false,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct BypassRamp {
    from: f32,
    elapsed: u32,
    total: u32,
    dry_lead: u32,
}

impl BypassRamp {
    pub const INACTIVE: Self = Self {
        from: 0.0,
        elapsed: 0,
        total: 0,
        dry_lead: 0,
    };

    pub fn is_active(self) -> bool {
        self.elapsed < self.total
    }

    fn current(self, target: f32) -> f32 {
        if self.is_active() {
            self.from + (target - self.from) * self.elapsed as f32 / self.total as f32
        } else {
            target
        }
    }

    pub fn inherited(old: Self, old_bypassed: bool, bypassed: bool, rate: u32) -> Self {
        if old_bypassed == bypassed {
            return old;
        }
        let from = old.current(if old_bypassed { 0.0 } else { 1.0 });
        let target = if bypassed { 0.0 } else { 1.0 };
        if from == target {
            return Self::INACTIVE;
        }
        Self {
            from,
            elapsed: 0,
            total: rate.div_ceil(200).max(1),
            dry_lead: 0,
        }
    }

    /// A settled power-off already reset DSP. Keep the outgoing aligned dry
    /// tap until fresh wet samples arrive, then de-click over half a millisecond.
    /// The longer reversal ramp remains for a still-running wet history.
    pub(crate) fn fresh_power_on(latency_frames: u32, sample_rate: u32) -> Self {
        Self {
            from: 0.0,
            elapsed: 0,
            total: sample_rate.div_ceil(2000).max(1),
            dry_lead: latency_frames,
        }
    }

    pub(crate) fn remaining(self) -> usize {
        (self.total.saturating_sub(self.elapsed) + self.dry_lead) as usize
    }

    pub fn next(&mut self, bypassed: bool) -> f32 {
        if self.dry_lead > 0 {
            self.dry_lead -= 1;
            return self.from;
        }
        self.elapsed = self.elapsed.saturating_add(1).min(self.total);
        self.current(if bypassed { 0.0 } else { 1.0 })
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        DeviceTypeId, NativeDeviceState, NativeRuntimeChain, PreparedProcessorInstance,
        ProcessorChainOwner, StereoMatrix,
    };
    use std::sync::Arc;

    #[test]
    fn committed_main_pass_copy_preserves_the_cursor_and_rejects_bad_extent() {
        use super::MainPassDelay;

        for len in [512, 519] {
            let mut ring = [[0.0; 2]; 519];
            let cursor = len - 1;
            ring[cursor] = [0.25, -0.25];
            ring[0] = [0.5, -0.5];
            let ring = &ring[..len];
            let mut delay = MainPassDelay::copy_committed_ring(ring, cursor).unwrap();
            let mut frames = [[0.0; 2]; 2];
            delay.process(&mut frames);
            assert_eq!(frames, [ring[cursor], ring[0]]);
            assert!(MainPassDelay::copy_committed_ring(ring, len).is_none());
        }
        assert!(MainPassDelay::copy_committed_ring(&[], 0).is_none());
        let oversized = vec![[0.0; 2]; super::MAX_MAIN_PASS_DRY_FRAMES + 1];
        assert!(MainPassDelay::copy_committed_ring(&oversized, 0).is_none());

        let mut base =
            MainPassDelay::copy_committed_ring(&[[0.25, -0.25], [0.5, -0.5]], 1).unwrap();
        let mut extended = base.with_additional_delay(2).unwrap();
        assert_eq!(extended.latency_frames(), 4);
        let mut out = [[0.0; 2]; 4];
        extended.process(&mut out);
        assert_eq!(out, [[0.5, -0.5], [0.25, -0.25], [0.0, 0.0], [0.0, 0.0]]);

        let mut shrunk = base.shrink_to(1).unwrap();
        assert_eq!(shrunk.latency_frames(), 1);
        let mut single = [[1.0, 1.0]];
        shrunk.process(&mut single);
        assert_eq!(single, [[0.5, -0.5]]);
        base.reset();
        assert!(MainPassDelay::zeroed(0).is_none());
        assert_eq!(MainPassDelay::zeroed(144).unwrap().latency_frames(), 144);

        // Verify in-place reuse and mutation preserve exact FIFO ordering.
        let mut slot = None;
        assert!(MainPassDelay::copy_committed_ring_into(
            &mut slot,
            &[[0.1, -0.1], [0.2, -0.2], [0.3, -0.3]],
            2,
        ));
        assert!(slot.as_mut().unwrap().extend_in_place(2));
        assert_eq!(slot.as_ref().unwrap().latency_frames(), 5);
        assert!(slot.as_mut().unwrap().shrink_in_place(4));
        let mut fifo = [[0.0; 2]; 4];
        slot.as_mut().unwrap().process(&mut fifo);
        assert_eq!(fifo, [[0.3, -0.3], [0.1, -0.1], [0.2, -0.2], [0.0, 0.0]]);
        assert!(MainPassDelay::zeroed_into(&mut slot, 3));
        let mut zeros = [[1.0; 2]; 3];
        slot.as_mut().unwrap().process(&mut zeros);
        assert_eq!(zeros, [[0.0; 2]; 3]);
    }

    #[test]
    fn dry_lead_continues_across_an_equivalent_publication_and_can_reverse() {
        use super::BypassRamp;

        let mut first = BypassRamp::fresh_power_on(3, 8_000);
        assert_eq!(first.next(false), 0.0);
        let mut next = BypassRamp::inherited(first, false, false, 8_000);
        assert_eq!(next.remaining(), 6);
        assert_eq!(next.next(false), 0.0);
        assert_eq!(next.next(false), 0.0);
        let mut cancelled = BypassRamp::inherited(next, false, true, 8_000);
        assert!(!cancelled.is_active());
        assert_eq!(cancelled.next(true), 0.0);
        assert_eq!(next.next(false), 1.0 / 4.0);
    }

    #[test]
    fn cold_power_on_keeps_exact_latency_then_finishes_its_short_declick() {
        use super::BypassRamp;

        for rate in [8_000_u32, 44_100, 48_000, 192_000] {
            for latency in [0, 11, 2366] {
                let mut ramp = BypassRamp::fresh_power_on(latency, rate);
                for _ in 0..latency {
                    assert_eq!(ramp.next(false), 0.0);
                }
                let frames = rate.div_ceil(2000);
                for frame in 1..=frames {
                    assert_eq!(ramp.next(false), frame as f32 / frames as f32);
                }
                assert!(!ramp.is_active());
                assert_eq!(ramp.remaining(), 0);
                assert_eq!(ramp.next(false), 1.0);
            }
        }
    }

    #[test]
    fn reserved_dry_is_bounded_and_copies_only_into_existing_storage() {
        for len in [1, 16, 17, 2366, crate::MAX_RESERVED_BYPASS_FRAMES] {
            let mut committed = super::AlignedDry::reserved(len).unwrap();
            let mut scratch = super::AlignedDry::reserved(len).unwrap();
            let address = scratch.parts().0.as_ptr();
            for i in 0..len + 7 {
                let actual = committed.advance([i as f32, -(i as f32)]);
                let expected = if i < len {
                    [0.0; 2]
                } else {
                    [(i - len) as f32, -((i - len) as f32)]
                };
                assert_eq!(actual, expected);
            }
            assert!(scratch.copy_from(&committed));
            assert_eq!(scratch.parts(), committed.parts());
            assert_eq!(scratch.parts().0.as_ptr(), address);
            let before = scratch.parts().0.to_vec();
            let other = super::AlignedDry::reserved(if len == 1 { 2 } else { 1 }).unwrap();
            assert!(!scratch.copy_from(&other));
            assert_eq!(scratch.parts().0, before);
            scratch.reset();
            assert!(scratch.is_quiet());
            assert_eq!(scratch.parts().0.as_ptr(), address);
        }
        for len in [0, crate::MAX_RESERVED_BYPASS_FRAMES + 1, u32::MAX] {
            assert!(super::AlignedDry::reserved(len).is_err());
        }
        assert!(super::AlignedDry::new(Some(17)).is_none());
    }

    fn chain(rate: u32, bypassed: bool) -> NativeRuntimeChain {
        let kind = DeviceTypeId::from_static("test.bypass.ramp");
        NativeRuntimeChain::new(vec![PreparedProcessorInstance {
            meter: Default::default(),
            owner: ProcessorChainOwner::Track(1),
            device_id: 7,
            device_type: kind,
            matrix: StereoMatrix::new([[2.0, 0.0], [0.0, 2.0]]).unwrap(),
            bypassed,
            sample_rate: rate,
            configuration: Some(Arc::new(NativeDeviceState::new(kind, 1, vec![]).unwrap())),
            definition: None,
        }])
        .unwrap()
    }

    fn switched(rate: u32, old_bypassed: bool) -> NativeRuntimeChain {
        let mut old = chain(rate, old_bypassed);
        let mut next = chain(rate, !old_bypassed);
        assert!(next.configuration_matches_range(&old, 0..1));
        next.transfer_history_from(&mut old);
        next
    }

    fn render(chain: &mut NativeRuntimeChain, count: usize, block: usize) -> Vec<[f32; 2]> {
        let mut frames = vec![[0.25; 2]; count];
        for part in frames.chunks_mut(block) {
            chain.begin_block();
            chain.process_block(part).unwrap();
            chain.commit_block();
        }
        frames
    }

    #[test]
    fn both_directions_are_smooth_and_independent_of_block_size_and_rate() {
        for rate in [8_000_u32, 44_100, 48_000, 192_000] {
            let length = rate.div_ceil(200) as usize;
            for old_bypassed in [false, true] {
                let reference = render(&mut switched(rate, old_bypassed), length + 5, 1);
                let mut previous = if old_bypassed { 0.25 } else { 0.5 };
                for frame in &reference {
                    assert!((frame[0] - previous).abs() <= 0.25 / length as f32 + 1e-6);
                    previous = frame[0];
                }
                assert_eq!(
                    reference[length - 1][0],
                    if old_bypassed { 0.5 } else { 0.25 }
                );
                for block in [7, 64, 128, 513] {
                    assert_eq!(
                        render(&mut switched(rate, old_bypassed), length + 5, block),
                        reference
                    );
                }
            }
        }
    }

    #[test]
    fn memoryless_removal_fades_and_preserves_the_authored_bypass() {
        const RATE: u32 = 8_000;
        const FADE: usize = 40;
        let candidate = NativeRuntimeChain::empty();
        for partition in [1, 13, 257] {
            let mut running = chain(RATE, false);
            let removal = candidate.native_removal_transition_from(&running).unwrap();
            assert!(running.begin_native_removal(removal));
            assert!(!running.native_removal_ready(removal));
            let output = render(&mut running, FADE + 1, partition);
            assert!(running.native_removal_ready(removal));
            assert_eq!(output[FADE..], [[0.25; 2]]);
            for (index, sample) in output[..FADE].iter().enumerate() {
                let wet = 1.0 - (index + 1) as f32 / FADE as f32;
                assert_eq!(*sample, [0.25 + 0.25 * wet; 2]);
            }
        }

        let mut already_dry = chain(RATE, true);
        let removal = candidate
            .native_removal_transition_from(&already_dry)
            .unwrap();
        assert!(already_dry.begin_native_removal(removal));
        assert!(already_dry.native_removal_ready(removal));
        already_dry.cancel_native_removal(removal);
        assert_eq!(render(&mut already_dry, 1, 1), [[0.25; 2]]);

        let mut bypassing = switched(RATE, false);
        let mut reference = switched(RATE, false);
        let removal = candidate
            .native_removal_transition_from(&bypassing)
            .unwrap();
        assert!(bypassing.begin_native_removal(removal));
        assert!(!bypassing.native_removal_ready(removal));
        let before_cancel = render(&mut bypassing, 11, 7);
        assert!(!bypassing.native_removal_ready(removal));
        bypassing.cancel_native_removal(removal);
        let after_cancel = render(&mut bypassing, FADE - 11, 7);
        assert!(bypassing.native_removal_ready(removal));
        let actual: Vec<_> = before_cancel.into_iter().chain(after_cancel).collect();
        assert_eq!(actual, render(&mut reference, FADE, 1));
    }

    #[test]
    fn reversal_and_rollback_continue_from_the_committed_audible_mix() {
        let mut first = switched(48_000, false);
        let before = render(&mut first, 80, 64);
        let mut reverse = chain(48_000, false);
        reverse.transfer_history_from(&mut first);
        let mut speculative = [[0.25; 2]; 32];
        reverse.begin_block();
        reverse.process_block(&mut speculative).unwrap();
        reverse.rollback_block();
        let after = render(&mut reverse, 240, 7);
        assert!((after[0][0] - before[79][0]).abs() < 0.002);
        assert_eq!(after[239][0], 0.5);
        assert!(after.windows(2).all(|pair| pair[1][0] >= pair[0][0]));
    }

    struct AlignedFixture;
    impl crate::PreparedNativeProcessor for AlignedFixture {
        fn supports_latency_aligned_bypass(&self) -> bool {
            true
        }

        fn runtime_version(&self) -> u32 {
            1
        }

        fn declared_runtime_bytes(&self) -> usize {
            std::mem::size_of::<AlignedFixtureRuntime>()
        }

        fn create_runtime(&self) -> Box<dyn crate::NativeProcessorRuntime> {
            Box::new(AlignedFixtureRuntime(
                super::AlignedDry::new(Some(4)).unwrap(),
            ))
        }

        fn algorithmic_latency_frames(&self) -> Option<u32> {
            Some(4)
        }
    }

    struct AlignedFixtureRuntime(super::AlignedDry);
    impl crate::NativeProcessorRuntime for AlignedFixtureRuntime {
        fn process_block(
            &mut self,
            frames: &mut [crate::StereoFrame],
            _resources: &dyn crate::DeviceResources,
        ) {
            for frame in frames {
                *frame = self.0.advance(*frame).map(|sample| sample * 2.0);
            }
        }

        fn reset(&mut self) {
            self.0.reset();
        }

        fn is_quiescent(&self) -> bool {
            self.0.is_quiet()
        }

        fn can_copy_history_from(&self, previous: &dyn crate::NativeProcessorRuntime) -> bool {
            previous.as_any().is::<Self>()
        }

        fn copy_history_from(&mut self, previous: &dyn crate::NativeProcessorRuntime) {
            if let Some(previous) = previous.as_any().downcast_ref::<Self>() {
                self.0.copy_from(&previous.0);
            }
        }

        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    fn aligned_chain(bypassed: bool) -> NativeRuntimeChain {
        let kind = DeviceTypeId::from_static("test.bypass.aligned");
        let prepared = PreparedProcessorInstance {
            meter: Default::default(),
            owner: ProcessorChainOwner::Track(1),
            device_id: 7,
            device_type: kind,
            matrix: StereoMatrix::identity(),
            bypassed,
            sample_rate: 8_000,
            configuration: Some(Arc::new(NativeDeviceState::new(kind, 1, vec![]).unwrap())),
            definition: Some(Arc::new(AlignedFixture)),
        };
        assert_eq!(prepared.algorithmic_latency_frames(), Some(4));
        let chain = NativeRuntimeChain::new(vec![prepared]).unwrap();
        assert_eq!(
            chain.algorithmic_latency_frames_for_entry(0).unwrap(),
            Some(4)
        );
        chain
    }

    #[test]
    fn aligned_bypass_preserves_delay_and_rollback_through_rapid_reversal() {
        let samples: Vec<_> = (0..200).map(|n| [n as f32 / 256.0; 2]).collect();
        let mut output = samples.clone();
        let mut current = aligned_chain(false);
        let switches = [
            (16, 25, true, 1.0),
            (25, 91, false, 0.775),
            (91, 200, true, 1.0),
        ];
        current.begin_block();
        current.process_block(&mut output[..16]).unwrap();
        current.commit_block();
        for (start, end, bypassed, from) in switches {
            let mut next = aligned_chain(bypassed);
            assert!(next.configuration_matches_range(&current, 0..1));
            assert!(next.can_inherit_from(&current));
            next.transfer_history_from(&mut current);
            next.begin_block();
            next.process_block(&mut [[-0.25; 2]; 11]).unwrap();
            next.rollback_block();

            for part in output[start..end].chunks_mut(53) {
                next.begin_block();
                next.process_block(part).unwrap();
                next.commit_block();
            }
            let target = if bypassed { 0.0 } else { 1.0 };
            for (offset, actual) in output[start..end].iter().enumerate() {
                let wet = from + (target - from) * (offset + 1).min(40) as f32 / 40.0;
                let expected = samples[start + offset - 4][0] * (1.0 + wet);
                assert!(
                    (actual[0] - expected).abs() < 1e-6,
                    "frame {}",
                    start + offset
                );
                assert_eq!(actual[0], actual[1]);
            }
            current = next;
        }
    }

    #[test]
    fn aligned_dry_advance_discard_matches_frame_by_frame_advance() {
        for cap in [1, 4, 11, 66] {
            for len in [0, 1, 3, 4, 11, 17, 66, 256] {
                let make = |cap: usize| {
                    super::AlignedDry::new(Some(cap as u32))
                        .unwrap_or_else(|| super::AlignedDry::reserved(cap as u32).unwrap())
                };
                let mut block = make(cap);
                let mut scalar = make(cap);
                // Prime to a non-zero cursor before testing the batch call.
                for i in 0..(cap / 2 + 1) {
                    let f = [i as f32 * 0.1, -(i as f32) * 0.2];
                    assert_eq!(block.advance(f), scalar.advance(f));
                }
                let input: Vec<[f32; 2]> = (0..len)
                    .map(|i| [(i as f32 + 1.0) * 0.01, -((i as f32 + 1.0) * 0.02)])
                    .collect();
                block.advance_discard(&input);
                for &f in &input {
                    scalar.advance(f);
                }
                for k in 0..cap {
                    let sentinel = [-(k as f32) - 1.0, k as f32 + 1.0];
                    assert_eq!(
                        block.advance(sentinel),
                        scalar.advance(sentinel),
                        "cap={cap} len={len} drain={k}"
                    );
                }
            }
        }
    }

    #[test]
    fn host_bypass_automation_ramps_smoothly_and_is_block_size_independent() {
        use crate::{
            DeviceResources, HostAutomationLane, NativeInstrumentClock, NativeProcessorRuntime,
            ParameterAutomationPoint, PreparedNativeProcessor, PreparedParameterAutomation,
            PreparedRuntimeInstance, StereoFrame,
        };
        use hex_lattice_contract::DeviceAutomationTarget;

        struct DoubleWithLatency(u32);
        struct DoubleRuntime {
            delay: Vec<[f32; 2]>,
            cursor: usize,
        }
        impl PreparedNativeProcessor for DoubleWithLatency {
            fn runtime_version(&self) -> u32 {
                1
            }
            fn declared_runtime_bytes(&self) -> usize {
                std::mem::size_of::<DoubleRuntime>() + self.0 as usize * 8
            }
            fn algorithmic_latency_frames(&self) -> Option<u32> {
                Some(self.0)
            }
            fn supports_latency_aligned_bypass(&self) -> bool {
                self.0 > 0
            }
            fn create_runtime(&self) -> Box<dyn NativeProcessorRuntime> {
                Box::new(DoubleRuntime {
                    delay: vec![[0.0; 2]; self.0 as usize],
                    cursor: 0,
                })
            }
        }
        impl NativeProcessorRuntime for DoubleRuntime {
            fn process_block(&mut self, frames: &mut [StereoFrame], _: &dyn DeviceResources) {
                for frame in frames {
                    let input = *frame;
                    let delayed = if self.delay.is_empty() {
                        input
                    } else {
                        let out = self.delay[self.cursor];
                        self.delay[self.cursor] = input;
                        self.cursor = (self.cursor + 1) % self.delay.len();
                        out
                    };
                    *frame = [delayed[0] * 2.0, delayed[1] * 2.0];
                }
            }
            fn reset(&mut self) {
                self.delay.fill([0.0; 2]);
                self.cursor = 0;
            }
            fn can_copy_history_from(&self, other: &dyn NativeProcessorRuntime) -> bool {
                other.as_any().is::<Self>()
            }
            fn copy_history_from(&mut self, other: &dyn NativeProcessorRuntime) {
                if let Some(old) = other.as_any().downcast_ref::<Self>() {
                    self.delay.clone_from(&old.delay);
                    self.cursor = old.cursor;
                }
            }
            fn as_any(&self) -> &dyn std::any::Any {
                self
            }
        }

        struct LinearBeatClock {
            start: u64,
        }
        impl NativeInstrumentClock for LinearBeatClock {
            fn tempo_micro_bpm_at_offset(&self, _: usize) -> Option<u32> {
                Some(120_000_000)
            }
            fn performance_frame_at_offset(&self, offset: usize) -> Option<u64> {
                Some(self.start + offset as u64)
            }
            fn beat_at_offset(&self, offset: usize) -> Option<u64> {
                Some(self.start + offset as u64)
            }
            fn arrangement_beat_at_offset(&self, offset: usize) -> Option<u64> {
                Some(self.start + offset as u64)
            }
        }

        // 8000 Hz => 5ms ramp == 40 samples.
        let sample_rate = 8_000_u32;
        let program = PreparedParameterAutomation::new_with_host(
            vec![],
            vec![HostAutomationLane {
                target: DeviceAutomationTarget::HostBypass,
                points: 0..3,
            }],
            vec![
                ParameterAutomationPoint {
                    beat_raw: 0,
                    normalized: 1.0,
                    step: true,
                    curve_tension_millis: 0,
                },
                ParameterAutomationPoint {
                    beat_raw: 32,
                    normalized: 0.0,
                    step: true,
                    curve_tension_millis: 0,
                },
                ParameterAutomationPoint {
                    beat_raw: 100,
                    normalized: 1.0,
                    step: true,
                    curve_tension_millis: 0,
                },
            ],
        )
        .unwrap();

        for latency in [0_u32, 4_u32] {
            let render = |chunk_size: usize| {
                let kind = DeviceTypeId::from_static("hex.test.double");
                let prepared = PreparedProcessorInstance {
                    meter: Default::default(),
                    owner: ProcessorChainOwner::Track(1),
                    device_id: 1,
                    device_type: kind,
                    matrix: StereoMatrix::identity(),
                    bypassed: false,
                    sample_rate,
                    configuration: Some(Arc::new(NativeDeviceState::new(kind, 1, vec![]).unwrap())),
                    definition: Some(Arc::new(DoubleWithLatency(latency))),
                };
                let mut instance = PreparedRuntimeInstance::from(prepared);
                instance.automation = program.clone();
                let mut chain = NativeRuntimeChain::new_prepared(vec![instance]).unwrap();
                let mut out = vec![[0.25_f32, -0.25_f32]; 160];
                let mut pos = 0usize;
                while pos < out.len() {
                    let end = (pos + chunk_size).min(out.len());
                    let clock = LinearBeatClock { start: pos as u64 };
                    chain.begin_block();
                    let mut scratch = out[pos..end].to_vec();
                    chain
                        .process_range_with_clock(0..1, &mut scratch, Some(&clock), Some(&clock))
                        .unwrap();
                    chain.rollback_block();

                    chain.begin_block();
                    chain
                        .process_range_with_clock(
                            0..1,
                            &mut out[pos..end],
                            Some(&clock),
                            Some(&clock),
                        )
                        .unwrap();
                    chain.commit_block();
                    pos = end;
                }
                out
            };

            let ref_out = render(160);
            for chunk in [1, 13, 32, 64] {
                assert_eq!(render(chunk), ref_out, "latency={latency} chunk={chunk}");
            }
            for frame in &ref_out[(latency as usize)..32] {
                assert!((frame[0] - 0.25).abs() < 1e-6);
            }
            assert!(ref_out[52][0] > 0.30 && ref_out[52][0] < 0.45);
            for frame in &ref_out[76..100] {
                assert!((frame[0] - 0.50).abs() < 1e-6);
            }
            for frame in &ref_out[145..160] {
                assert!((frame[0] - 0.25).abs() < 1e-6);
            }
        }
    }
}
