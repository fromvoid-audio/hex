//! Isolated manual and saved-state base capture on one ordinary processor. The
//! original Root source supplies immutable identity and configuration facts.
//! A second Root cell owns the scratch child through exact disposal recovery.
use super::{
    BeginEffectRequest, Binding, EffectSourceMetadata, Hosting, NativeDeviceState, PluginProfile,
    state_approval,
};
use crate::{
    NativeSourcePreparationProgress as Progress,
    prepared::{AppliedAudioSource, PublicationControl},
};
use hex_lattice::ProcessorInstanceIdentity;
use hex_plugin_host::{
    protocol::{FlushDisposition, PresentationPlan},
    transport::{MAX_PARAMETER_POINTS, ParameterPoint, Parameters},
};
use std::collections::VecDeque;

pub(crate) struct BaseCaptureSource {
    pub metadata: EffectSourceMetadata,
    pub identity: ProcessorInstanceIdentity,
    pub profile: PluginProfile,
    pub presentation: PresentationPlan,
    pub prepared: hex_lattice::foreign::PreparedForeignProcessor,
    pub canonical_is_constructor_state: bool,
}

enum Phase {
    Prepare,
    Restore,
    Flush,
    Capture,
    Retire(Option<Result<NativeDeviceState, ManualBaseCaptureError>>),
    Approve(CompletedManualBase),
    Finished,
}

#[derive(Clone)]
struct FlushPlan {
    cohorts: VecDeque<Parameters>,
    exact_readback: bool,
}

struct ColdFallback {
    hosting: Hosting,
    metadata: EffectSourceMetadata,
    owner: hex_lattice::ProcessorChainOwner,
    device_id: u64,
    graph: u64,
    rate: u32,
    profile: PluginProfile,
    state: NativeDeviceState,
    flushes: FlushPlan,
}

impl FlushPlan {
    /// Only single manual edits need a processing-state fingerprint.
    fn manual_id(&self) -> Option<u32> {
        if self.exact_readback || self.cohorts.len() != 1 {
            return None;
        }
        match self.cohorts[0].as_slice() {
            [point] => Some(point.id),
            _ => None,
        }
    }

    fn manual_point(id: u32, normalized: f64) -> Result<Self, String> {
        let mut parameters = Parameters::default();
        parameters
            .push(ParameterPoint {
                id,
                frame: 0,
                normalized,
            })
            .map_err(|_| "native manual base input is invalid")?;
        Ok(Self {
            cohorts: VecDeque::from([parameters]),
            exact_readback: false,
        })
    }

    fn ordered(cohorts: &[Vec<(u32, f64)>]) -> Result<Self, String> {
        let mut plan = Self {
            cohorts: VecDeque::new(),
            exact_readback: true,
        };
        let mut remaining = MAX_PARAMETER_POINTS;
        if cohorts.is_empty() || cohorts.len() > remaining {
            return Err("native replay base cohort count is invalid".into());
        }
        plan.cohorts
            .try_reserve_exact(cohorts.len())
            .map_err(|_| "native replay base cohort allocation failed")?;
        for cohort in cohorts {
            remaining = remaining
                .checked_sub(cohort.len())
                .filter(|_| !cohort.is_empty())
                .ok_or("native replay base input exceeds its point bound")?;
            let mut parameters = Parameters::default();
            for &(id, normalized) in cohort {
                parameters
                    .push(ParameterPoint {
                        id,
                        frame: 0,
                        normalized,
                    })
                    .map_err(|_| "native replay base input is invalid")?;
            }
            if parameters.as_slice().len() != cohort.len() {
                return Err("native replay base cohort repeats a parameter".into());
            }
            plan.cohorts.push_back(parameters);
        }
        Ok(plan)
    }
}

/// One bounded in-flight scratch source, with no callback endpoint or graph
/// publication. Poll on the same control lane even after cancellation until it
/// returns a terminal. If the output itself closes, its Root retains disposal.
#[must_use = "poll the capture through its disposal terminal"]
pub struct ManualBaseCapture {
    binding: Binding,
    output_identity: u64,
    source: Option<(AppliedAudioSource, u64, bool)>,
    original_binding: Option<Binding>,
    warm_key: crate::candidate_custody::WarmScratchKey,
    warm_acquired: bool,
    skipped_restore: bool,
    last_busy: bool,
    fallback_to_cold: bool,
    restore_state: Option<NativeDeviceState>,
    cold_fallback: Option<Box<ColdFallback>>,
    identity: hex_plugin_state::Identity,
    presentation: PresentationPlan,
    flushes: FlushPlan,
    manual_point: Option<(u32, state_approval::StateFingerprint)>,
    flushed_normalized: Option<f64>,
    phase: Phase,
}

/// Failure reported when an isolated capture reaches its terminal.
#[derive(Debug)]
pub enum ManualBaseCaptureError {
    /// The applied source or transport fence changed and the scratch source was recovered.
    SourceChanged,
    Cancelled,
    Failed(String),
}

impl std::fmt::Display for ManualBaseCaptureError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::SourceChanged => f.write_str("native manual base capture source changed"),
            Self::Cancelled => f.write_str("native manual base capture cancelled"),
            Self::Failed(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for ManualBaseCaptureError {}

/// Constructed only after this module has completed and reaped the actual
/// scratch capture. Its fields cannot be assembled by adapters or Root callers.
pub(crate) struct CompletedManualBase {
    binding: Binding,
    source: (AppliedAudioSource, u64, bool),
    state: NativeDeviceState,
    manual_flush: Option<state_approval::ManualFlushObservation>,
}
impl CompletedManualBase {
    pub(crate) fn binding(&self) -> Binding {
        self.binding
    }
    pub(crate) fn state(&self) -> &NativeDeviceState {
        &self.state
    }
    pub(crate) fn manual_flush(&self) -> Option<state_approval::ManualFlushObservation> {
        self.manual_flush
    }
    pub(crate) fn matches_source(&self, status: &crate::prepared::Status) -> bool {
        status.native_parameter_source(self.source.2) == Some((self.source.0, self.source.1))
    }
}

mod hosting;
mod state;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_single_manual_flushes_request_a_persistence_fingerprint() {
        assert_eq!(
            FlushPlan::manual_point(7, 0.4).unwrap().manual_id(),
            Some(7)
        );
        assert_eq!(
            FlushPlan::ordered(&[vec![(7, 0.4)]]).unwrap().manual_id(),
            None
        );
        assert_eq!(
            FlushPlan::ordered(&[vec![(7, 0.4)], vec![(8, 0.2)]])
                .unwrap()
                .manual_id(),
            None
        );
    }
}
