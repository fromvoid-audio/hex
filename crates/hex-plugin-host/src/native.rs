//! Actual Mac child control/worker custody. No process-global signal changes or
//! numeric PID signalling. The helper's pre-SDK guardian owns self-cancellation.
mod control;
pub use control::ControlClient;
mod deadline;
pub use deadline::MAX_DEADLINE_PAIRS;
mod edits;
mod epoch;
mod exchange;
mod lease;
mod pending;
mod source;
pub(super) use lease::duration_to_ms_u32;
use lease::{ChildCustody, Lease, wait};
pub use pending::Pending;
use source::measure_revalidation;
pub use source::{
    Cancellation, Limits, Options, Preparation, PreparationCancellation, Retirement, Source,
    StartupTimings, TrustUserCode,
};
mod live_capture;
mod parameter_page;
pub use epoch::Quiescent;
pub use parameter_page::{AuthoredParameterExtensionProgress, AuthoredParameterMetadata};
mod preparation_failure;
pub use preparation_failure::{PreparationDisposal, PreparationFailure};
mod storage;
mod worker_exchange;
pub use storage::{
    PendingStorage, PreparationResourceBound, PreparationStorageBound, PreparedStorage,
};
pub use worker_exchange::{DiscreteAuxExchange, SidechainExchange};

use crate::transport::Block;
use crate::{
    Error, Result,
    channel::{Channel, Packet, end_after, pause},
    protocol::{self, Configuration, Facts, PresentationLatency, Ready, Terminal},
};
use hex_lattice_contract::{ForeignProcessorBinding as Binding, NativeDeviceState};
use hex_plugin_state::{BinaryIdentity, ClassId, Identity};
use hex_plugin_worker::macos::{
    build_identity::InstanceBuild,
    identity::{Bundle, Executable},
};
use std::{
    io::Read,
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy)]
enum EditorTouchMode<'a> {
    Single(protocol::EditorTouchPlan),
    Group(&'a protocol::EditorTouchPlanSet),
}

#[derive(Default)]
struct ExchangeExtras<'a> {
    sidechain: Option<&'a [[f32; 2]]>,
    discrete_aux: Option<&'a mut protocol::DiscreteAuxOutputBlock>,
}

#[derive(Default)]
struct ExchangeOptions<'a> {
    metadata: Option<&'a AuthoredParameterMetadata>,
    manual_parameter: Option<crate::transport::ParameterPoint>,
    observe_editor: bool,
    editor_touch: Option<EditorTouchMode<'a>>,
    dense: Option<crate::transport::DenseParameterLane<'a>>,
    extras: ExchangeExtras<'a>,
}

/// Unique actual child. Move this into the existing joining worker, never into
/// the callback. Drop may wait for actual process retirement on that lane.
pub struct Prepared {
    lease: Box<Lease>,
    config: Configuration,
    ready: Ready,
    output_buses: Option<Box<[hex_plugin_state::buses::BusDescriptor]>>,
    discrete_aux_outputs: Option<protocol::DiscreteAuxOutputConfig>,
    limits: Limits,
    sequence: u64,
    packet: Packet,
    retired: Option<Retirement>,
    faulted: bool,
    live_capture: Option<live_capture::PendingCapture>,
    live_capture_sequence: u64,
    edit_query_sequence: u64,
    idle_flush_sequence: u64,
    last_edit_sequence: u64,
    last_pcm_edit_sequence: u64,
    last_pcm_restoration_sequence: u64,
    last_edit_frame: u64,
    parameter_page: Option<parameter_page::PendingPage>,
    parameter_page_sequence: u64,
    controller_page_gate: control::ControllerPageGate,
    authored_parameter_metadata: Option<AuthoredParameterMetadata>,
    control: Option<Box<ControlClient>>,
    grouped_editor_callbacks: bool,
    offline: bool,
}
impl Prepared {
    /// Detach the dedicated out-of-band control channel for joining control
    /// custody while the real-time audio lane runs independently.
    pub fn take_control_client_on_control(&mut self) -> Option<Box<ControlClient>> {
        self.control.take()
    }

    /// Re-attach the dedicated control channel after joining the audio lane.
    pub fn restore_control_client_on_control(&mut self, client: Box<ControlClient>) {
        if client.is_faulted() {
            self.faulted = true;
        }
        self.control = Some(client);
    }

    pub fn has_pending_control_capture_on_control(&self) -> bool {
        self.control
            .as_deref()
            .is_some_and(ControlClient::has_pending_live_capture)
    }

    pub fn has_pending_control_controller_on_control(&self) -> bool {
        self.control
            .as_deref()
            .is_some_and(ControlClient::has_pending_controller_request)
    }

    /// The original helper was started in SDK offline processing mode.
    pub const fn is_offline_on_control(&self) -> bool {
        self.offline
    }

    /// Cancel an instance still held by control during host preparation and
    /// retain its actual lease for independent, nonblocking disposal observation.
    /// This neither returns any callback endpoint nor grants graph admission.
    pub fn cancel_retained_on_control(self) -> PreparationFailure {
        self.cancel_retained_with_cause_on_control(Error::Cancelled)
    }
    /// Same retained-lease cancellation as `cancel_retained_on_control`, storing
    /// the caller's exact refusal cause without duplicating `Error` storage.
    pub fn cancel_retained_with_cause_on_control(self, cause: Error) -> PreparationFailure {
        PreparationFailure::native(cause, self.lease, self.limits.retirement)
    }
    /// Off-callback preparation. The caller must not independently reap these
    /// children or change their signal disposition while they are owned here.
    pub fn prepare_on_control(
        build: &InstanceBuild,
        source: Source,
        options: Options,
        cancellation: PreparationCancellation,
        _trust: TrustUserCode,
    ) -> Result<Self> {
        Self::prepare(build, source, options, cancellation, |_| {})
    }
    fn prepare(
        build: &InstanceBuild,
        source: Source,
        options: Options,
        cancellation: PreparationCancellation,
        setup: impl FnOnce(&mut Command),
    ) -> Result<Self> {
        Pending::prepare(build, source, options.preparation, cancellation, setup)?
            .complete_on_control(Some(options.presentation))
    }
    /// Cumulative actual successful PCM exchanges, not callback/graph acceptance.
    pub fn completed_blocks_on_control(&self) -> u64 {
        self.sequence
    }
    pub fn grouped_editor_callbacks_enabled(&self) -> bool {
        self.grouped_editor_callbacks
    }
    /// Original negotiated SDK slots, including inactive outputs, on the control lane.
    /// None means the helper could not identify every descriptor. These facts do not route audio.
    pub fn negotiated_audio_outputs(&self) -> Option<&[hex_plugin_state::buses::BusDescriptor]> {
        self.output_buses.as_deref()
    }
    /// Negotiated discrete auxiliary stereo output layout when opted in on `Source`.
    pub fn discrete_aux_outputs_config(&self) -> Option<protocol::DiscreteAuxOutputConfig> {
        self.discrete_aux_outputs
    }
    pub fn ready(&self) -> &Ready {
        &self.ready
    }
    pub fn cancellation_on_control(&self) -> Cancellation {
        self.lease.cancellation.clone()
    }
    pub fn configuration(&self) -> &Configuration {
        &self.config
    }
    pub fn child_id_on_control(&self) -> Option<u32> {
        match &self.lease.child {
            ChildCustody::Owned(child, _) => Some(child.id()),
            _ => None,
        }
    }
    /// The PCM period reserved for this exact native child and joining
    /// transport. The permit itself stays with the waitable child.
    pub fn deadline_period_on_worker(&self) -> Option<Duration> {
        match &self.lease.child {
            ChildCustody::Owned(_, permit) => permit.as_ref().map(deadline::Permit::period),
            _ => None,
        }
    }
    /// Bind an optional aligned stereo sidechain key slice for one worker
    /// exchange without allocating or mutating sticky state.
    pub fn with_sidechain_on_worker<'a>(
        &'a mut self,
        sidechain: Option<&'a [[f32; 2]]>,
    ) -> SidechainExchange<'a> {
        SidechainExchange {
            instance: self,
            sidechain,
        }
    }

    /// Bind a preallocated discrete auxiliary stereo output block for one worker
    /// exchange without allocating on the audio/exchange hot path.
    pub fn with_discrete_aux_outputs_on_worker<'a>(
        &'a mut self,
        aux_outputs: &'a mut protocol::DiscreteAuxOutputBlock,
    ) -> DiscreteAuxExchange<'a> {
        DiscreteAuxExchange {
            instance: self,
            aux_outputs,
        }
    }

    /// Exchange one PCM quantum for an instance opted into discrete auxiliary
    /// output transport. Writes Main stereo output to the returned `Block` and
    /// all discrete auxiliary stereo buses into `aux_outputs` without allocating.
    pub fn exchange_discrete_on_worker(
        &mut self,
        block: Block,
        aux_outputs: &mut protocol::DiscreteAuxOutputBlock,
    ) -> Result<Block> {
        self.exchange_on_worker_with_metadata(
            block,
            ExchangeOptions {
                extras: ExchangeExtras {
                    sidechain: None,
                    discrete_aux: Some(aux_outputs),
                },
                ..ExchangeOptions::default()
            },
        )
        .map(|reply| reply.block)
    }

    /// Only on the existing joining transport worker. A failed operation
    /// permanently faults this lease; no foreign DSP retry/replay is possible.
    pub fn exchange_on_worker(&mut self, block: Block) -> Result<Block> {
        self.exchange_on_worker_with_metadata(block, ExchangeOptions::default())
            .map(|reply| reply.block)
    }

    /// Return the original PCM reply and its helper-side diagnostic timing.
    pub fn exchange_timed_on_worker(&mut self, block: Block) -> Result<protocol::EditorPcm> {
        self.exchange_on_worker_with_metadata(block, ExchangeOptions::default())
    }

    /// Opt this exchange into facts about the effective editor input. This
    /// does not drain or acknowledge the ordered editor receipt reader.
    pub fn exchange_editor_on_worker(&mut self, block: Block) -> Result<protocol::EditorPcm> {
        self.exchange_on_worker_with_metadata(
            block,
            ExchangeOptions {
                observe_editor: true,
                ..ExchangeOptions::default()
            },
        )
    }
    /// Apply an eligible unlaned editor touch with the original normalized base.
    /// The caller must bind this plan to the actual canonical source.
    pub fn exchange_editor_touch_on_worker(
        &mut self,
        block: Block,
        plan: protocol::EditorTouchPlan,
    ) -> Result<protocol::EditorPcm> {
        self.exchange_editor_touch_with_extras(block, plan, ExchangeExtras::default())
    }
    fn exchange_editor_touch_with_extras(
        &mut self,
        block: Block,
        plan: protocol::EditorTouchPlan,
        extras: ExchangeExtras<'_>,
    ) -> Result<protocol::EditorPcm> {
        if !self.has_armed_authored_parameter(plan.parameter) || plan.reading {
            return Err(Error::Protocol(
                "editor touch requires an exact writable unlaned target",
            ));
        }
        self.exchange_on_worker_with_metadata(
            block,
            ExchangeOptions {
                observe_editor: true,
                editor_touch: Some(EditorTouchMode::Single(plan)),
                extras,
                ..ExchangeOptions::default()
            },
        )
    }

    /// Deliver one authored input block to the same lease that observed the
    /// selected parameters. The SDK processing snapshot rechecks eligibility
    /// and steps before entering DSP. Normalized feedback cannot stale them.
    pub fn exchange_authored_on_worker(
        &mut self,
        block: Block,
        metadata: &AuthoredParameterMetadata,
    ) -> Result<Block> {
        self.exchange_authored_with_manual_on_worker(block, metadata, ExchangeOptions::default())
            .map(|reply| reply.block)
    }

    /// Deliver one dense authored lane using metadata from this exact lease.
    /// The worker rechecks the raw ID and SDK step count before applying it.
    pub fn exchange_dense_authored_on_worker(
        &mut self,
        block: Block,
        metadata: &AuthoredParameterMetadata,
        dense: crate::transport::DenseParameterLane<'_>,
    ) -> Result<Block> {
        if !metadata.matches(self) {
            return Err(Error::Protocol("authored parameter source differs"));
        }
        self.exchange_on_worker_with_metadata(
            block,
            ExchangeOptions {
                metadata: Some(metadata),
                dense: Some(dense),
                ..ExchangeOptions::default()
            },
        )
        .map(|reply| reply.block)
    }

    /// The prepared callback sidecar uses the metadata retained by its own
    /// armed lease. An editor touch plan is a separate ownership admission.
    pub fn exchange_armed_dense_on_worker(
        &mut self,
        block: Block,
        dense: crate::transport::DenseParameterLane<'_>,
        manual_parameter: Option<crate::transport::ParameterPoint>,
        observe_editor: bool,
    ) -> Result<protocol::EditorPcm> {
        self.exchange_armed_dense_with_extras(
            block,
            dense,
            manual_parameter,
            observe_editor,
            ExchangeExtras::default(),
        )
    }
    fn exchange_armed_dense_with_extras(
        &mut self,
        block: Block,
        dense: crate::transport::DenseParameterLane<'_>,
        manual_parameter: Option<crate::transport::ParameterPoint>,
        observe_editor: bool,
        extras: ExchangeExtras<'_>,
    ) -> Result<protocol::EditorPcm> {
        let metadata = self
            .authored_parameter_metadata
            .take()
            .ok_or(Error::Protocol("dense parameter metadata is not armed"))?;
        let result = if metadata.matches(self) {
            self.exchange_on_worker_with_metadata(
                block,
                ExchangeOptions {
                    metadata: Some(&metadata),
                    manual_parameter,
                    observe_editor,
                    dense: Some(dense),
                    extras,
                    ..ExchangeOptions::default()
                },
            )
        } else {
            Err(Error::Protocol("authored parameter source differs"))
        };
        self.authored_parameter_metadata = Some(metadata);
        result
    }

    fn exchange_authored_with_manual_on_worker(
        &mut self,
        block: Block,
        metadata: &AuthoredParameterMetadata,
        options: ExchangeOptions<'_>,
    ) -> Result<protocol::EditorPcm> {
        if !metadata.matches(self) {
            return Err(Error::Protocol("authored parameter source differs"));
        }
        self.exchange_on_worker_with_metadata(
            block,
            ExchangeOptions {
                metadata: Some(metadata),
                dense: None,
                ..options
            },
        )
    }
    /// Retain the exact capability observation with the lease that will run
    /// authored requests. Admission and endpoint construction remain with
    /// the caller. A renewed epoch must install a new observation.
    pub fn arm_authored_parameter_metadata_on_control(
        &mut self,
        mut metadata: AuthoredParameterMetadata,
    ) -> Result<()> {
        self.require_live_epoch()?;
        if !metadata.matches(self) {
            return Err(Error::Protocol("authored parameter source differs"));
        }
        metadata.retain_reserved_capacity(self.authored_parameter_metadata.as_ref())?;
        self.authored_parameter_metadata = Some(metadata);
        Ok(())
    }

    /// Used only by the original joining worker when admitting a live hold.
    pub fn has_armed_authored_parameter(&self, id: u32) -> bool {
        self.authored_parameter_metadata
            .as_ref()
            .is_some_and(|metadata| metadata.matches(self) && metadata.step_count(id).is_some())
    }

    pub fn exchange_armed_authored_on_worker(&mut self, block: Block) -> Result<Block> {
        self.exchange_armed_authored_with_manual_on_worker(block, None)
    }

    /// On the joining worker, distinguish its one newly admitted manual input
    /// from prepared authored points. Native SDK metadata validates both kinds.
    pub fn exchange_armed_authored_with_manual_on_worker(
        &mut self,
        block: Block,
        manual_parameter: Option<crate::transport::ParameterPoint>,
    ) -> Result<Block> {
        self.exchange_armed_with_mode(
            block,
            ExchangeOptions {
                manual_parameter,
                ..ExchangeOptions::default()
            },
        )
        .map(|reply| reply.block)
    }

    /// Observe editor input alongside the exact source-bound authored quantum.
    pub fn exchange_armed_authored_with_editor_on_worker(
        &mut self,
        block: Block,
        manual_parameter: Option<crate::transport::ParameterPoint>,
    ) -> Result<protocol::EditorPcm> {
        self.exchange_armed_with_mode(
            block,
            ExchangeOptions {
                manual_parameter,
                observe_editor: true,
                ..ExchangeOptions::default()
            },
        )
    }

    /// Return the original authored PCM reply and its helper-side diagnostic timing.
    pub fn exchange_armed_authored_timed_on_worker(
        &mut self,
        block: Block,
        manual: Option<crate::transport::ParameterPoint>,
    ) -> Result<protocol::EditorPcm> {
        self.exchange_armed_with_mode(
            block,
            ExchangeOptions {
                manual_parameter: manual,
                ..ExchangeOptions::default()
            },
        )
    }

    /// A scoped editor gesture may temporarily replace one authored parameter.
    /// Other authored values retain their existing per-sample SDK contract.
    pub fn exchange_armed_authored_with_editor_touch_on_worker(
        &mut self,
        block: Block,
        plan: protocol::EditorTouchPlan,
        manual: Option<crate::transport::ParameterPoint>,
    ) -> Result<protocol::EditorPcm> {
        self.exchange_armed_authored_with_editor_touch_and_extras(
            block,
            plan,
            manual,
            ExchangeExtras::default(),
        )
    }
    fn exchange_armed_authored_with_editor_touch_and_extras(
        &mut self,
        block: Block,
        plan: protocol::EditorTouchPlan,
        manual: Option<crate::transport::ParameterPoint>,
        extras: ExchangeExtras<'_>,
    ) -> Result<protocol::EditorPcm> {
        if !self.has_armed_authored_parameter(plan.parameter)
            || manual.is_some_and(|point| point.id == plan.parameter)
        {
            return Err(Error::Protocol(
                "editor touch requires an exact writable target",
            ));
        }
        let points = block.parameters.as_slice();
        let has_target = points.iter().any(|point| point.id == plan.parameter);
        if (plan.reading
            && !points
                .iter()
                .any(|point| point.id == plan.parameter && point.frame == 0))
            || (!plan.reading
                && (has_target || points.len() == crate::transport::MAX_PARAMETER_POINTS))
        {
            return Err(Error::Protocol(
                "editor touch cannot reserve its exact restoration",
            ));
        }
        self.exchange_armed_with_mode(
            block,
            ExchangeOptions {
                manual_parameter: manual,
                observe_editor: true,
                editor_touch: Some(EditorTouchMode::Single(plan)),
                extras,
                ..ExchangeOptions::default()
            },
        )
    }

    /// Exact grouped unlaned takeover on the original prepared SDK worker.
    pub fn exchange_editor_group_touch_on_worker(
        &mut self,
        block: Block,
        plan: &protocol::EditorTouchPlanSet,
    ) -> Result<protocol::EditorPcm> {
        self.validate_editor_group(&block, plan, None)?;
        if plan.targets().iter().any(|target| target.reading) {
            return Err(Error::Protocol("unlaned group cannot read authored input"));
        }
        self.exchange_on_worker_with_metadata(
            block,
            ExchangeOptions {
                observe_editor: true,
                editor_touch: Some(EditorTouchMode::Group(plan)),
                ..ExchangeOptions::default()
            },
        )
    }

    /// Exact grouped takeover with authored input and per-target restoration.
    pub fn exchange_armed_authored_with_editor_group_touch_on_worker(
        &mut self,
        block: Block,
        plan: &protocol::EditorTouchPlanSet,
        manual: Option<crate::transport::ParameterPoint>,
    ) -> Result<protocol::EditorPcm> {
        self.exchange_armed_authored_with_editor_group_touch_and_extras(
            block,
            plan,
            manual,
            ExchangeExtras::default(),
        )
    }
    fn exchange_armed_authored_with_editor_group_touch_and_extras(
        &mut self,
        block: Block,
        plan: &protocol::EditorTouchPlanSet,
        manual: Option<crate::transport::ParameterPoint>,
        extras: ExchangeExtras<'_>,
    ) -> Result<protocol::EditorPcm> {
        self.validate_editor_group(&block, plan, manual)?;
        self.exchange_armed_with_mode(
            block,
            ExchangeOptions {
                manual_parameter: manual,
                observe_editor: true,
                editor_touch: Some(EditorTouchMode::Group(plan)),
                extras,
                ..ExchangeOptions::default()
            },
        )
    }

    fn validate_editor_group(
        &self,
        block: &Block,
        plan: &protocol::EditorTouchPlanSet,
        manual: Option<crate::transport::ParameterPoint>,
    ) -> Result<()> {
        let points = block.parameters.as_slice();
        let mut reserved = points.len() + usize::from(manual.is_some());
        for target in plan.targets() {
            let id = target.parameter;
            if !self.has_armed_authored_parameter(id) || manual.is_some_and(|point| point.id == id)
            {
                return Err(Error::Protocol(
                    "editor group requires exact writable targets",
                ));
            }
            if target.reading {
                if !points
                    .iter()
                    .any(|point| point.id == id && point.frame == 0)
                {
                    return Err(Error::Protocol(
                        "editor group is missing its authored restoration",
                    ));
                }
            } else {
                if points.iter().any(|point| point.id == id) {
                    return Err(Error::Protocol("unlaned group target has authored input"));
                }
                reserved += 1;
            }
        }
        if reserved > crate::transport::MAX_PARAMETER_POINTS {
            return Err(Error::Protocol(
                "editor group cannot reserve its exact restorations",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "native/unit_tests.rs"]
mod tests;

crate::include_vst3_sdk_tests! {
    #[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
    #[path = "../tests/native_vst3_sdk/main.rs"]
    mod native_vst3_sdk;
}
