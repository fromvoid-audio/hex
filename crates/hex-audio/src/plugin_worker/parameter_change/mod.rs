//! One host-originated parameter input on the original accepted PCM stream.
//! Fixed request/result storage belongs to the original completion allocation;
//! no SDK callback, invented process block, reader or source owner is added.
use super::*;
use std::{
    num::NonZeroU64,
    sync::{TryLockError, Weak},
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Phase {
    #[default]
    Idle,
    Queued,
    InFlight,
    Complete,
}
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Intent {
    #[default]
    Point,
    Idle,
    Hold,
    Update(u64),
    Release(u64),
    RestoreAndRelease(u64),
}

#[derive(Clone, Copy)]
struct Hold {
    ordinal: u64,
    id: u32,
}

#[derive(Clone, Copy, Debug)]
enum Terminal {
    Processed(ProcessedParameterChange),
    Flushed,
    Released { sequence: u64, first_frame: u64 },
    Refused,
    Withdrawn,
}
#[derive(Default)]
pub(in super::super) struct Slot {
    ordinal: u64,
    last_processed: Option<u64>,
    last_idle_flush: Option<u64>,
    last_guarded_write: Option<(NonZeroU64, bool)>,
    phase: Phase,
    point: ParameterPoint,
    intent: Intent,
    require_arrangement_origin: bool,
    result: Option<Terminal>,
}
#[derive(Default)]
pub(in super::super) struct Work {
    ordinal: Option<u64>,
    point: ParameterPoint,
    input: Option<(u64, u64)>,
    // One serialized mailbox operation can update any of the independently
    // owned lanes. Keep masking all other holds through publication.
    holds: [Option<Hold>; hex_engine::MAX_CONCURRENT_NATIVE_OVERRIDES],
    releasing: Option<u32>,
    result: Option<Terminal>,
}

/// Exact original worker and operation; neither a source/endpoint lease nor
/// canonical edit authority. Retain the one current token until its exact
/// terminal, including after Stop. If custody is lost, retire the original
/// source; never rebind it as though the input had been consumed.
pub struct NativeWorkerParameterChange {
    source: Weak<Signal>,
    binding: Binding,
    ordinal: u64,
    parameter: u32,
    pcm_delivery: bool,
    hold_id: Option<u32>,
}
impl NativeWorkerParameterChange {
    pub(crate) fn delivery_identity(&self) -> Option<(Binding, u64, u32)> {
        self.pcm_delivery
            .then_some((self.binding, self.ordinal, self.parameter))
    }
}
crate::include_vst3_sdk_tests! {
    #[cfg(test)]
    impl NativeWorkerParameterChange {
        pub(crate) fn original_worker_released_on_control(&self) -> bool {
            self.source.upgrade().is_none()
        }
    }
}

/// A live hold command always refers to the exact original worker. The
/// opening operation token doubles as the hold identity after SDK acceptance.
/// Begin requires an SDK-armed target, including before any programme contains
/// that target. Release unmasks the next authored quantum. A validated base
/// can instead be applied while ending the hold in the same PCM quantum.
#[derive(Clone, Copy)]
pub enum NativeParameterHold<'a> {
    Begin {
        id: u32,
        normalized: f64,
    },
    Change {
        hold: &'a NativeWorkerParameterChange,
        normalized: f64,
    },
    Release {
        hold: &'a NativeWorkerParameterChange,
    },
    /// Restore the exact base of an unprogrammed target on the original worker.
    /// A refused point leaves the hold intact; only a successful quantum can
    /// emit Released, and the host still confirms final output separately.
    RestoreAndRelease {
        hold: &'a NativeWorkerParameterChange,
        normalized: f64,
    },
}

/// The requested point travelled in this successful SDK input/reply exchange.
/// This is not controller readback, final host delivery, captured state or a
/// canonical acknowledgement. Plugin output may supersede the requested value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProcessedParameterChange {
    pub point: ParameterPoint,
    pub sequence: u64,
    pub first_frame: u64,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NativeWorkerParameterProgress {
    Pending,
    Processed(ProcessedParameterChange),
    /// A zero-frame exchange acknowledged by the original processor and controller.
    Flushed,
    /// The hold ended at the first sample of this SDK quantum, either by
    /// unmasking its authored points or applying the requested base.
    Released {
        sequence: u64,
        first_frame: u64,
    },
    /// The accepted input already contains this ID, or its quantum/physical
    /// callback budget has no remaining slot.
    /// Its authored points and PCM are preserved; no host point was injected.
    Refused,
    /// Withdrawn while queued, before any native input could consume it.
    Withdrawn,
    Failed,
}
mod control;
mod worker_slot;

#[cfg(test)]
mod tests {
    use super::worker_slot::merge_parameter_input;
    use super::*;
    #[test]
    fn input_merge_preserves_authored_order_and_refuses_conflict_or_capacity_without_overwrite() {
        let host = ParameterPoint {
            frame: 0,
            id: 0,
            normalized: 0.75,
        };
        let mut authored = Parameters::default();
        for (frame, id) in [(0, 7), (3, 8), (7, 7)] {
            authored
                .push(ParameterPoint {
                    frame,
                    id,
                    normalized: 0.25,
                })
                .unwrap();
        }
        let before = authored;
        let merged = merge_parameter_input(&authored, host, 64).unwrap().unwrap();
        assert_eq!(
            merged.as_slice(),
            &[
                host,
                before.as_slice()[0],
                before.as_slice()[1],
                before.as_slice()[2]
            ]
        );
        assert_eq!(authored, before);
        assert_eq!(
            merge_parameter_input(&authored, ParameterPoint { id: 7, ..host }, 64).unwrap(),
            None
        );
        let mut full = Parameters::default();
        for frame in 0..hex_plugin_host::transport::MAX_AUTHORED_POINTS {
            full.push_authored(ParameterPoint {
                frame: (frame / 2) as u16,
                id: 1 + (frame % 2) as u32,
                normalized: 0.25,
            })
            .unwrap();
        }
        let before = full;
        assert_eq!(merge_parameter_input(&full, host, 64).unwrap(), None);
        assert_eq!(full, before);
        let mut almost_full = Parameters::default();
        for frame in 0..hex_plugin_host::transport::MAX_AUTHORED_POINTS - 1 {
            almost_full
                .push_authored(ParameterPoint {
                    frame: (frame / 2) as u16,
                    id: 1 + (frame % 2) as u32,
                    normalized: 0.25,
                })
                .unwrap();
        }
        let before = almost_full;
        assert_eq!(
            merge_parameter_input(&almost_full, host, 0).unwrap(),
            None,
            "completed quantum's free slot does not override an exhausted physical callback"
        );
        assert_eq!(almost_full, before);
        assert_eq!(
            merge_parameter_input(&almost_full, host, 1)
                .unwrap()
                .unwrap()
                .as_slice()
                .len(),
            hex_plugin_host::transport::MAX_AUTHORED_POINTS
        );
    }
}
