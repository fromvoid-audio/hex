//! Compile-time static parallel-wave eligibility and per-owner scalar automation
//! bitmasks stored inline (`Copy`, zero heap allocations) inside [`PreparedRevision`].
//!
//! Eliminates per-block `O(T x B)` scalar-binding scans and repeated static
//! track/return invariant checks inside the real-time audio callback.

use crate::Project as PlaybackProject;
use crate::scalar_automation::PreparedBinding;
use crate::wave_executor::MAX_WAVE_STAGES;
use hex_lattice::{PreparedProcessorFactory, ProcessorChainOwner};

const TRACK_WORDS: usize = 4; // Covers MAX_TRACKS = 256.

#[inline]
fn set_track_bit(words: &mut [u64; TRACK_WORDS], index: usize) {
    if let Some(word) = words.get_mut(index >> 6) {
        *word |= 1_u64 << (index & 63);
    }
}

#[inline]
fn test_track_bit(words: &[u64; TRACK_WORDS], index: usize) -> bool {
    words
        .get(index >> 6)
        .is_some_and(|word| (*word & (1_u64 << (index & 63))) != 0)
}

#[inline]
fn set_return_bit(word: &mut u64, index: usize) {
    if index < 64 {
        *word |= 1_u64 << index;
    }
}

#[inline]
fn test_return_bit(word: u64, index: usize) -> bool {
    index < 64 && (word & (1_u64 << index)) != 0
}

/// Inline (`Copy`, zero-allocation) precomputed wave scheduling bitmasks for
/// one immutable [`PreparedRevision`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct WaveParallelPrecompute {
    /// Bit `i` is set iff track `i` satisfies static revision-level parallel
    /// wave invariants: `instrument_position() == 0`, no `foreign_instrument`,
    /// non-empty device chain (`<= MAX_WAVE_STAGES`), no foreign effect
    /// bindings, and (when a signal graph is present) no sidechain-keyed stage.
    track_static_eligible: [u64; TRACK_WORDS],
    /// Bit `i` is set iff track `i` has both foreign and native effect stages
    /// (with `instrument_position() == 0`, no `foreign_instrument`,
    /// `<= MAX_WAVE_STAGES` stages, and no sidechain-keyed stage) so its native
    /// stage runs can execute in parallel waves around inline foreign staging.
    track_hybrid_eligible: [u64; TRACK_WORDS],
    /// Bit `i` is set iff every device stage on track `i` has zero input and
    /// output compensation arrival delay (allowing O(1) delay validation).
    track_zero_delay: [u64; TRACK_WORDS],
    /// Bit `i` is set iff return bus `i` satisfies static revision-level
    /// parallel wave invariants.
    return_static_eligible: u64,
    /// Bit `i` is set iff return bus `i` has both foreign and native effect
    /// stages (`<= MAX_WAVE_STAGES`, no sidechain-keyed stage) eligible for
    /// hybrid stage-range parallel wave execution.
    return_hybrid_eligible: u64,
    /// Bit `i` is set iff every device stage on return bus `i` has zero input
    /// and output compensation arrival delay.
    return_zero_delay: u64,
    /// Bit `i` is set iff track `i` owns at least one `scalar_automation` binding.
    track_scalar_mask: [u64; TRACK_WORDS],
    /// Bit `i` is set iff return bus `i` owns at least one `scalar_automation` binding.
    return_scalar_mask: u64,
    /// True iff `Main` owns at least one `scalar_automation` binding.
    main_has_scalar: bool,
    /// True iff any `Source(_)` owns at least one `scalar_automation` binding.
    source_has_scalar: bool,
}

impl WaveParallelPrecompute {
    pub(crate) fn compute(
        arrangement: &PlaybackProject,
        scalar_automation: Option<&[PreparedBinding]>,
    ) -> Self {
        let mut out = Self::default();
        let graph = arrangement.signal_graph.as_ref();

        for (index, track) in arrangement.tracks().iter().enumerate() {
            let has_foreign_effect = track.device_chain.iter().any(|entry| {
                matches!(entry.definition, Some(PreparedProcessorFactory::Foreign(_)))
            });
            let has_native_effect = track.device_chain.iter().any(|entry| {
                !matches!(entry.definition, Some(PreparedProcessorFactory::Foreign(_)))
            });
            if track.instrument_position() != 0
                || track.foreign_instrument.is_some()
                || (has_foreign_effect && !has_native_effect)
            {
                continue;
            }
            if let Some(graph) = graph {
                if let Some(track_graph) = graph.tracks.get(index) {
                    let devices = &track_graph.devices;
                    if !devices.is_empty()
                        && devices.len() == track.device_chain.len()
                        && devices.len() <= MAX_WAVE_STAGES
                        && !devices.iter().any(|&node| graph.stage_has_key(node))
                    {
                        if has_foreign_effect {
                            set_track_bit(&mut out.track_hybrid_eligible, index);
                        } else {
                            set_track_bit(&mut out.track_static_eligible, index);
                        }
                        let all_zero = devices.iter().all(|&node| {
                            let planned = &graph.plan.nodes()[node];
                            planned.input_arrival_frames == 0 && planned.output_arrival_frames == 0
                        });
                        if all_zero {
                            set_track_bit(&mut out.track_zero_delay, index);
                        }
                    }
                }
            } else if !has_foreign_effect
                && !track.device_chain.is_empty()
                && track.device_chain.len() <= MAX_WAVE_STAGES
            {
                set_track_bit(&mut out.track_static_eligible, index);
                set_track_bit(&mut out.track_zero_delay, index);
            }
        }

        for (index, bus) in arrangement.return_buses().iter().enumerate() {
            let has_foreign_effect = bus.device_chain.iter().any(|entry| {
                matches!(entry.definition, Some(PreparedProcessorFactory::Foreign(_)))
            });
            let has_native_effect = bus.device_chain.iter().any(|entry| {
                !matches!(entry.definition, Some(PreparedProcessorFactory::Foreign(_)))
            });
            if has_foreign_effect && !has_native_effect {
                continue;
            }
            if let Some(graph) = graph {
                if let Some(ret_graph) = graph.returns.get(index) {
                    let devices = &ret_graph.devices;
                    if !devices.is_empty()
                        && devices.len() == bus.device_chain.len()
                        && devices.len() <= MAX_WAVE_STAGES
                        && !devices.iter().any(|&node| graph.stage_has_key(node))
                    {
                        if has_foreign_effect {
                            set_return_bit(&mut out.return_hybrid_eligible, index);
                        } else {
                            set_return_bit(&mut out.return_static_eligible, index);
                        }
                        let all_zero = devices.iter().all(|&node| {
                            let planned = &graph.plan.nodes()[node];
                            planned.input_arrival_frames == 0 && planned.output_arrival_frames == 0
                        });
                        if all_zero {
                            set_return_bit(&mut out.return_zero_delay, index);
                        }
                    }
                }
            } else if !has_foreign_effect
                && !bus.device_chain.is_empty()
                && bus.device_chain.len() <= MAX_WAVE_STAGES
            {
                set_return_bit(&mut out.return_static_eligible, index);
                set_return_bit(&mut out.return_zero_delay, index);
            }
        }

        if let Some(bindings) = scalar_automation {
            for binding in bindings {
                match binding.input.identity().owner() {
                    ProcessorChainOwner::Track(id) => {
                        if let Some(index) = arrangement.tracks().iter().position(|t| {
                            t.canonical_track_id().is_some_and(|tid| tid.value() == id)
                        }) {
                            set_track_bit(&mut out.track_scalar_mask, index);
                        }
                    }
                    ProcessorChainOwner::Return(id) => {
                        if let Some(index) = arrangement
                            .return_buses()
                            .iter()
                            .position(|b| b.id.value() == id)
                        {
                            set_return_bit(&mut out.return_scalar_mask, index);
                        }
                    }
                    ProcessorChainOwner::Main => {
                        out.main_has_scalar = true;
                    }
                    ProcessorChainOwner::Source(_) => {
                        out.source_has_scalar = true;
                    }
                }
            }
        }

        out
    }

    #[inline]
    pub(crate) fn track_static_eligible(&self, index: usize) -> bool {
        test_track_bit(&self.track_static_eligible, index)
    }

    #[inline]
    pub(crate) fn track_hybrid_eligible(&self, index: usize) -> bool {
        test_track_bit(&self.track_hybrid_eligible, index)
    }

    #[inline]
    pub(crate) fn track_zero_delay(&self, index: usize) -> bool {
        test_track_bit(&self.track_zero_delay, index)
    }

    #[inline]
    pub(crate) fn return_static_eligible(&self, index: usize) -> bool {
        test_return_bit(self.return_static_eligible, index)
    }

    #[inline]
    pub(crate) fn return_hybrid_eligible(&self, index: usize) -> bool {
        test_return_bit(self.return_hybrid_eligible, index)
    }

    #[inline]
    pub(crate) fn return_zero_delay(&self, index: usize) -> bool {
        test_return_bit(self.return_zero_delay, index)
    }

    #[inline]
    pub(crate) fn track_has_scalar_automation(&self, index: usize) -> bool {
        test_track_bit(&self.track_scalar_mask, index)
    }

    #[inline]
    pub(crate) fn return_has_scalar_automation(&self, index: usize) -> bool {
        test_return_bit(self.return_scalar_mask, index)
    }
}
