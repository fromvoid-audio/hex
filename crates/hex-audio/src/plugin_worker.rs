//! Joining control custody for the exact copied endpoint. The processor closure
//! runs only on this worker and must bound its own IPC calls/child supervision.
//! This is not installed-plugin process admission or crash recovery authority.
#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
use hex_lattice_contract::ForeignProcessorBinding as Binding;
use hex_plugin_host::transport::*;
pub use hex_plugin_host::transport::{CommittedQuantum, CommittedQuantumState, ReceivedProgram};
use std::{
    sync::atomic::Ordering::{Acquire, Release},
    sync::{Arc, atomic::AtomicU64},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod capture;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod controller;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod deadline;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use controller::{
    NativeWorkerAuthoredParameterProgress, NativeWorkerControllerProgress,
    NativeWorkerControllerQuery, NativeWorkerGuardedEditorWriteProgress,
};
pub use hex_plugin_host::protocol::{
    ControllerRequest, EditorAdmissionState, PARAMETER_PAGE_SIZE, ParameterConversion,
    ParameterConversionStatus, ParameterEdit, ParameterEditKind, ParameterPageQuery, ParameterText,
    PluginEditorPosition, PluginEditorState, RecoveryEdits,
};

/// One successful slow helper exchange; diagnostic only, never audio acceptance.
/// Samples are best-effort and may be discarded when their source retires.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlowPluginExchange {
    pub binding: Binding,
    pub sequence: u64,
    /// Exact queue-commit to worker-pickup wall time in nanoseconds when both
    /// callback and worker share an admitted [`crate::callback_clock::CallbackClock`].
    /// `None` when the callback clock is unavailable or omitted; never fabricated.
    pub queue_to_pickup_ns: Option<u64>,
    /// Wall time between this worker's last empty live poll and the return of
    /// the next accepted pickup. No empty observation means no sample.
    pub empty_poll_to_pickup_ns: Option<u64>,
    pub exchange_ns: u64,
    /// Native SDK processing duration in nanoseconds, or `None` when SDK-side
    /// timing is absent/unavailable (logged explicitly as `unavailable`).
    pub sdk_process_ns: Option<u64>,
    /// CPU time on the original SDK processing thread, when available.
    pub sdk_thread_cpu_ns: Option<u64>,
    pub quantum_ns: u64,
    /// Samples dropped since the previous successful drain, saturating.
    pub dropped: u64,
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod edits;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use edits::StoppedEditProgress;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod parameter_change;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod parameters;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use parameter_change::{
    NativeParameterHold, NativeWorkerParameterChange, NativeWorkerParameterProgress,
    ProcessedParameterChange,
};
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use parameters::{MAX_OBSERVED_PARAMETERS, NativeParameterValue, NativeParameterValues};
mod storage;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use capture::{
    NativeWorkerCapture, NativeWorkerCaptureProgress, NativeWorkerGuardedCaptureProgress,
    NativeWorkerParameterApplication, NativeWorkerSequencedCaptureProgress,
    NativeWorkerStateAfterGuardedWrite, NativeWorkerStateAfterParameter,
};
/// Non-terminal helper refusal carried by [`NativeWorkerCaptureProgress::Refused`].
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use hex_plugin_host::protocol::StateCaptureRefusal;

// Original completion allocation, shared only by joining control and worker.
// The callback never sees the capture mailbox or takes its mutex.
struct Signal {
    blocks: AtomicU64,
    wakeups: AtomicU64,
    offline: Option<OfflineProgress>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    editor_plan: EditorPlanSignal,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    capture: std::sync::Mutex<capture::Slot>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    capture_requested: std::sync::atomic::AtomicBool,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    edits_requested: std::sync::atomic::AtomicBool,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    controller_requested: std::sync::atomic::AtomicBool,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    failure_diagnostics: crossbeam_queue::ArrayQueue<String>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    failure_diagnostics_dropped: AtomicU64,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    deadline_leave_failures: AtomicU64,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    slow_exchange: std::sync::Mutex<Option<SlowPluginExchange>>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    slow_exchange_dropped: AtomicU64,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    clock: crate::callback_clock::CallbackClock,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    slow_quantum_ns_override: Option<u64>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    parameter_change_requested: std::sync::atomic::AtomicBool,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    idle_parameter_change_requested: std::sync::atomic::AtomicBool,
}
#[derive(Default)]
struct OfflineProgress {
    lock: std::sync::Mutex<()>,
    changed: std::sync::Condvar,
}

// The private render owner and callback submission wake a parked worker
// immediately on new work or revocation. Bounded timeouts keep idle deadline
// restoration and safety liveness checks responsive with ~20 wakeups/sec max.
const OFFLINE_IDLE: Duration = Duration::from_millis(10);
const LIVE_POLL: Duration = Duration::from_micros(50);
const QUIET_TRANSPORT: Duration = Duration::from_millis(80);
const LIVE_EVENT_IDLE_PARK: Duration = Duration::from_millis(50);
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
const FAILURE_DIAGNOSTIC_CAPACITY: usize = 4;

impl Signal {
    fn new(offline: bool) -> Self {
        Self::new_with_clock(
            offline,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            crate::callback_clock::CallbackClock::unavailable(),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            None,
        )
    }

    fn new_with_clock(
        offline: bool,
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        clock: crate::callback_clock::CallbackClock,
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))] slow_quantum_ns_override: Option<
            u64,
        >,
    ) -> Self {
        Self {
            blocks: AtomicU64::new(0),
            wakeups: AtomicU64::new(0),
            offline: offline.then(OfflineProgress::default),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            editor_plan: EditorPlanSignal::default(),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            capture: std::sync::Mutex::new(capture::Slot::default()),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            capture_requested: std::sync::atomic::AtomicBool::new(false),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            edits_requested: std::sync::atomic::AtomicBool::new(false),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            controller_requested: std::sync::atomic::AtomicBool::new(false),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            failure_diagnostics: crossbeam_queue::ArrayQueue::new(FAILURE_DIAGNOSTIC_CAPACITY),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            failure_diagnostics_dropped: AtomicU64::new(0),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            deadline_leave_failures: AtomicU64::new(0),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            slow_exchange: std::sync::Mutex::new(None),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            slow_exchange_dropped: AtomicU64::new(0),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            clock,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            slow_quantum_ns_override,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            parameter_change_requested: std::sync::atomic::AtomicBool::new(false),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            idle_parameter_change_requested: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn publish_blocks(&self, blocks: u64) {
        if let Some(offline) = &self.offline {
            let _guard = offline
                .lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.blocks.store(blocks, Release);
            offline.changed.notify_one();
        } else {
            self.blocks.store(blocks, Release);
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn publish_slow_exchange(&self, sample: SlowPluginExchange) {
        if let Ok(mut slot) = self.slow_exchange.try_lock()
            && slot.is_none()
        {
            *slot = Some(sample);
        } else {
            let _ = self.slow_exchange_dropped.fetch_update(
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
                |count| Some(count.saturating_add(1)),
            );
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn take_slow_exchange(&self) -> Option<SlowPluginExchange> {
        let mut slot = self.slow_exchange.try_lock().ok()?;
        let mut sample = slot.take()?;
        sample.dropped = self
            .slow_exchange_dropped
            .swap(0, std::sync::atomic::Ordering::Relaxed);
        Some(sample)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn push_failure_diagnostic(&self, message: String) {
        if self.failure_diagnostics.push(message).is_err() {
            self.failure_diagnostics_dropped
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn take_failure_diagnostic(&self) -> Option<String> {
        self.failure_diagnostics.pop()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn has_failure_diagnostic(&self) -> bool {
        !self.failure_diagnostics.is_empty()
            || self
                .failure_diagnostics_dropped
                .load(std::sync::atomic::Ordering::Relaxed)
                > 0
    }

    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    fn has_failure_diagnostic(&self) -> bool {
        false
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn record_deadline_leave_failure(&self, error: &str) {
        self.deadline_leave_failures
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.push_failure_diagnostic(format!(
            "vst3 worker warning: native transport deadline leave failed: {error}"
        ));
    }

    #[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
    fn deadline_leave_failures(&self) -> u64 {
        self.deadline_leave_failures
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
    fn failure_diagnostics_dropped(&self) -> u64 {
        self.failure_diagnostics_dropped
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use storage::{NativeWorkerResourceBound, NativeWorkerStorage};

// The callback carries just the original scope serial. Joining control
// publishes the fixed prepared targets before releasing that serial.
// Keep this enum `Copy` (no heap allocation on the callback/worker path).
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[derive(Clone, Copy)]
#[allow(clippy::large_enum_variant)]
enum EditorPlan {
    Single(hex_plugin_host::protocol::EditorTouchPlan),
    Group(hex_plugin_host::protocol::EditorTouchPlanSet),
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl EditorPlan {
    fn scope(self) -> std::num::NonZeroU64 {
        match self {
            Self::Single(plan) => plan.scope,
            Self::Group(plan) => plan.scope(),
        }
    }

    fn has_prepared_restore(self, authored: bool, block: &Block) -> bool {
        match self {
            Self::Single(_) => true,
            Self::Group(plan) => {
                authored
                    && plan.targets().iter().all(|target| {
                        block
                            .parameters
                            .as_slice()
                            .iter()
                            .any(|point| point.frame == 0 && point.id == target.parameter)
                    })
            }
        }
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[derive(Default)]
struct EditorPlanSignal {
    scope: AtomicU64,
    count: AtomicU64,
    targets: [AtomicU64; hex_plugin_host::protocol::MAX_PARAMETER_EDITS],
    bases: [AtomicU64; hex_plugin_host::protocol::MAX_PARAMETER_EDITS],
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl EditorPlanSignal {
    fn publish(&self, plan: EditorPlan) {
        use hex_plugin_host::protocol::EditorTouchTarget;
        use std::sync::atomic::Ordering::SeqCst;
        let single;
        let targets = match &plan {
            EditorPlan::Single(plan) => {
                single = [EditorTouchTarget {
                    parameter: plan.parameter,
                    base: plan.base,
                    reading: plan.reading,
                }];
                &single[..]
            }
            EditorPlan::Group(group) => group.targets(),
        };
        self.scope.store(0, SeqCst);
        self.count.store(targets.len() as u64, SeqCst);
        for (index, target) in targets.iter().enumerate() {
            self.targets[index].store(
                u64::from(target.parameter) | (u64::from(target.reading) << 32),
                SeqCst,
            );
            self.bases[index].store(target.base.to_bits(), SeqCst);
        }
        self.scope.store(plan.scope().get(), SeqCst);
    }

    fn lookup(&self, scope: std::num::NonZeroU64) -> Option<EditorPlan> {
        use hex_plugin_host::protocol::{EditorTouchPlan, EditorTouchPlanSet, EditorTouchTarget};
        use std::sync::atomic::Ordering::SeqCst;
        if self.scope.load(SeqCst) != scope.get() {
            return None;
        }
        let count = usize::try_from(self.count.load(SeqCst)).ok()?;
        let mut targets =
            [EditorTouchTarget::default(); hex_plugin_host::protocol::MAX_PARAMETER_EDITS];
        let targets = targets.get_mut(..count)?;
        for (index, entry) in targets.iter_mut().enumerate() {
            let target = self.targets[index].load(SeqCst);
            *entry = EditorTouchTarget {
                parameter: target as u32,
                reading: target >> 32 != 0,
                base: f64::from_bits(self.bases[index].load(SeqCst)),
            };
        }
        if self.scope.load(SeqCst) != scope.get() {
            return None;
        }
        if let [target] = targets {
            return Some(EditorPlan::Single(EditorTouchPlan {
                scope,
                parameter: target.parameter,
                reading: target.reading,
                base: target.base,
            }));
        }
        EditorTouchPlanSet::new(scope, targets)
            .ok()
            .map(EditorPlan::Group)
    }
}

struct Completion {
    fault: Option<Fault>,
}
// The same terminal protects both endpoints and the processor's actual owner.
// In particular, unwind/exit cannot drop a native child before joining control.
enum Processor {
    Function(Box<dyn FnMut(Block) -> Result<Block, Fault> + Send>),
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    Native(Box<hex_plugin_host::native::Prepared>),
}
struct State {
    worker: Worker,
    processor: Option<Processor>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    native_error: Option<hex_plugin_host::Error>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    capture: capture::Work,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    parameters: parameters::Work,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    edits: edits::Work,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    controller: controller::Work,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    control_turn: u8,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pcm_since_routine_control: u8,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    parameter_change: parameter_change::Work,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    editor_started: Option<std::num::NonZeroU64>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    editor_lost: Option<std::num::NonZeroU64>,
}
impl State {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn has_ready_worker_control(&self, signal: &Signal) -> bool {
        (signal.capture_requested.load(Acquire) && !self.capture.between_polls())
            || (signal.controller_requested.load(Acquire) && !self.controller.between_polls())
            || signal.edits_requested.load(Acquire)
            || signal.idle_parameter_change_requested.load(Acquire)
            || self.parameter_change.has_result()
    }

    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    fn has_ready_worker_control(&self, _signal: &Signal) -> bool {
        false
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn next_control_poll_wait(&self, now: Instant) -> Option<Duration> {
        let mut soonest: Option<Duration> = None;
        for poll_after in [
            self.capture.next_poll_after(),
            self.controller.next_poll_after(),
        ]
        .into_iter()
        .flatten()
        {
            let remaining = poll_after
                .saturating_duration_since(now)
                .max(Duration::from_millis(1));
            soonest = Some(soonest.map_or(remaining, |current| current.min(remaining)));
        }
        soonest
    }

    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    fn next_control_poll_wait(&self, _now: Instant) -> Option<Duration> {
        None
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn report_native_failure(
        &self,
        signal: &Signal,
        exchange: &str,
        error: &hex_plugin_host::Error,
    ) {
        let Some(Processor::Native(instance)) = self.processor.as_ref() else {
            return;
        };
        let configuration = instance.configuration();
        let bundle = std::path::Path::new(&configuration.bundle)
            .file_name()
            .unwrap_or_default();
        let message = format!(
            "vst3 worker failed: exchange={exchange} bundle={bundle:?} binding={:?} child={:?} completed_blocks={} cause={error}",
            configuration.binding,
            instance.child_id_on_control(),
            instance.completed_blocks_on_control(),
        );
        // Never acquire global stderr locks or perform blocking I/O on the
        // high-QoS/Mach-RT plugin transport worker; drain on control instead.
        signal.push_failure_diagnostic(message);
    }

    fn prepare_transport(&mut self) -> Result<(), Fault> {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        {
            self.prepare_transport_with(|| {
                qos_threads::set_current_thread(qos_threads::Qos::High)
                    .map_err(|error| std::io::Error::from_raw_os_error(error.errno()))
            })
        }
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        {
            Ok(())
        }
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn prepare_transport_with(
        &mut self,
        set_class: impl FnOnce() -> std::io::Result<()>,
    ) -> Result<(), Fault> {
        if matches!(self.processor, Some(Processor::Native(_))) {
            // The copied bridge is latency-sensitive IPC, not a real-time DSP
            // callback. Request macOS user-initiated QoS once on this joining
            // worker; retain its original source on any scheduling refusal.
            if let Err(error) = set_class() {
                self.native_error = Some(hex_plugin_host::Error::IoAt(
                    "native transport scheduling",
                    error,
                ));
                self.worker.revoke();
                return Err(Fault::Protocol);
            }
        }
        Ok(())
    }
    #[allow(clippy::too_many_arguments)]
    fn process(
        &mut self,
        block: Block,
        sidechain: Option<&[[f32; 2]]>,
        authored: bool,
        dense: Option<hex_plugin_host::transport::DenseParameterLane<'_>>,
        manual_parameter: Option<ParameterPoint>,
        observe_editor: bool,
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))] editor_touch: Option<EditorPlan>,
    ) -> Result<hex_plugin_host::protocol::EditorPcm, Fault> {
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let _ = (sidechain, manual_parameter, dense);
        match self.processor.as_mut() {
            Some(Processor::Function(process)) if !authored && !observe_editor => process(block)
                .map(|block| hex_plugin_host::protocol::EditorPcm {
                    block,
                    performs: Default::default(),
                    restorations: Default::default(),
                    sdk_process_ns: None,
                    sdk_thread_cpu_ns: None,
                }),
            Some(Processor::Function(_)) => Err(Fault::InvalidParameters),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Some(Processor::Native(instance)) => {
                let exchange = instance.with_sidechain_on_worker(sidechain);
                let result = match (dense, authored, observe_editor, editor_touch) {
                    (Some(dense), _, observe, None) => exchange.exchange_armed_dense_on_worker(
                        block,
                        dense,
                        manual_parameter,
                        observe,
                    ),
                    (Some(_), _, _, Some(_)) => return Err(Fault::InvalidParameters),
                    (None, true, _, Some(EditorPlan::Single(plan))) => exchange
                        .exchange_armed_authored_with_editor_touch_on_worker(
                            block,
                            plan,
                            manual_parameter,
                        ),
                    (None, false, _, Some(EditorPlan::Single(plan))) => {
                        exchange.exchange_editor_touch_on_worker(block, plan)
                    }
                    (None, true, _, Some(EditorPlan::Group(plan))) => exchange
                        .exchange_armed_authored_with_editor_group_touch_on_worker(
                            block,
                            &plan,
                            manual_parameter,
                        ),
                    (None, false, _, Some(EditorPlan::Group(_))) => {
                        return Err(Fault::InvalidParameters);
                    }
                    (None, true, true, None) => exchange
                        .exchange_armed_authored_with_editor_on_worker(block, manual_parameter),
                    (None, false, true, None) => exchange.exchange_editor_on_worker(block),
                    (None, true, false, None) => {
                        exchange.exchange_armed_authored_timed_on_worker(block, manual_parameter)
                    }
                    (None, false, false, None) => exchange.exchange_timed_on_worker(block),
                };
                match result {
                    Ok(reply) => Ok(reply),
                    Err(error) => {
                        let fault = if matches!(error, hex_plugin_host::Error::Cancelled) {
                            Fault::Revoked
                        } else {
                            Fault::Protocol
                        };
                        self.native_error = Some(error);
                        Err(fault)
                    }
                }
            }
            None => Err(Fault::Protocol),
        }
    }
}

/// Kept by the existing publication control owner, never by the callback.
/// Joining and final queue/endpoint destruction occur on that control lane.
pub(crate) struct Reaper {
    control: Control,
    join: Option<JoinHandle<Completion>>,
    result: Option<thread::Result<Completion>>,
    completed: Arc<Signal>,
    terminal: crate::native_callback_owner::Terminal<State>,
    worker: Option<Box<State>>,
    storage: Option<crate::native_callback_owner::ChannelStorage>,
}
impl Reaper {
    /// Observation after matching reply publication; not a canonical/audio ACK
    /// or authority to consume a reply without its complete identity check.
    pub fn completed_blocks(&self) -> u64 {
        self.completed.blocks.load(Acquire)
    }
    pub fn revoke(&self) {
        self.control.revoke();
        self.wake_worker();
    }
    pub(super) fn wake_worker(&self) {
        self.control.wake_worker();
        if let Some(join) = &self.join {
            join.thread().unpark();
        }
    }
    fn wake_offline(&self) {
        if self.completed.offline.is_some() {
            self.wake_worker();
        }
    }

    #[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
    fn wait_for_blocks(&self, target: u64, timeout: Duration) -> Result<(), Fault> {
        if let Some(offline) = &self.completed.offline {
            let guard = offline.lock.lock().map_err(|_| Fault::Protocol)?;
            if self.completed_blocks() < target {
                drop(
                    offline
                        .changed
                        .wait_timeout(guard, timeout.min(OFFLINE_IDLE))
                        .map_err(|_| Fault::Protocol)?,
                );
            }
        } else {
            thread::sleep(timeout.min(LIVE_POLL));
        }
        Ok(())
    }
    #[cfg(test)]
    pub fn is_finished(&self) -> bool {
        self.join.as_ref().is_none_or(JoinHandle::is_finished)
    }
    /// Control-only. Preserve a failed completion and never retry foreign DSP.
    pub fn join_on_control(&mut self) -> Result<(), Fault> {
        self.revoke();
        if let Some(join) = self.join.take() {
            self.result = Some(join.join());
        }
        if self.worker.is_none() {
            self.worker = self.terminal.take();
        }
        if self.worker.is_none() {
            return Err(Fault::Protocol);
        }
        match self.result.as_ref() {
            Some(Ok(completion)) => completion.fault.map_or(Ok(()), Err),
            _ => Err(Fault::Protocol),
        }
    }
}
impl Drop for Reaper {
    fn drop(&mut self) {
        let _ = self.join_on_control();
    }
}

pub(crate) fn spawn(
    control: Control,
    worker: Worker,
    process: impl FnMut(Block) -> Result<Block, Fault> + Send + 'static,
) -> std::io::Result<Reaper> {
    spawn_processor(control, worker, Processor::Function(Box::new(process)))
}
fn spawn_processor(
    control: Control,
    worker: Worker,
    processor: Processor,
) -> std::io::Result<Reaper> {
    spawn_processor_with(control, worker, processor, false, spawn_transport).map_err(|failure| {
        let SpawnFailure { error, reaper } = failure;
        drop(reaper); // Legacy synchronous control cleanup; not a disposal receipt.
        error
    })
}
struct SpawnFailure {
    error: std::io::Error,
    reaper: Reaper,
}
struct SpawnedTransport {
    join: JoinHandle<Completion>,
    capture_data_bytes: usize,
}
fn spawn_processor_with(
    control: Control,
    worker: Worker,
    processor: Processor,
    offline: bool,
    spawn: impl FnOnce(
        crate::native_callback_owner::Guard<State>,
        Arc<Signal>,
    ) -> std::io::Result<SpawnedTransport>,
) -> Result<Reaper, SpawnFailure> {
    spawn_processor_with_signal(
        control,
        worker,
        processor,
        Arc::new(Signal::new(offline)),
        spawn,
    )
}

fn spawn_processor_with_signal(
    control: Control,
    worker: Worker,
    processor: Processor,
    completed: Arc<Signal>,
    spawn: impl FnOnce(
        crate::native_callback_owner::Guard<State>,
        Arc<Signal>,
    ) -> std::io::Result<SpawnedTransport>,
) -> Result<Reaper, SpawnFailure> {
    let published = Arc::clone(&completed);
    let (guard, terminal) = crate::native_callback_owner::reserve(State {
        worker,
        processor: Some(processor),
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        native_error: None,
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        capture: capture::Work::default(),
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        parameters: parameters::Work::default(),
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        edits: edits::Work::default(),
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        controller: controller::Work::default(),
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        control_turn: 0,
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        pcm_since_routine_control: 0,
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        parameter_change: parameter_change::Work::default(),
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        editor_started: None,
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        editor_lost: None,
    });
    let storage = storage::reserved_backing(&guard, &completed);
    let join = spawn(guard, published);
    let mut reaper = Reaper {
        control,
        join: None,
        result: None,
        completed,
        terminal,
        worker: None,
        storage,
    };
    match join {
        Ok(spawned) => {
            reaper.storage = reaper.storage.and_then(|mut storage| {
                storage.data_bytes = storage
                    .data_bytes
                    .checked_add(spawned.capture_data_bytes)?
                    .checked_add(std::mem::size_of::<Completion>())?;
                Some(storage)
            });
            reaper.join = Some(spawned.join);
            Ok(reaper)
        }
        Err(error) => {
            reaper.revoke();
            Err(SpawnFailure { error, reaper })
        }
    }
}
fn spawn_transport(
    guard: crate::native_callback_owner::Guard<State>,
    published: Arc<Signal>,
) -> std::io::Result<SpawnedTransport> {
    let run = transport_runner(guard, published);
    let capture_data_bytes = std::mem::size_of_val(&run);
    thread::Builder::new()
        .name("hex-plugin-transport".into())
        .spawn(run)
        .map(|join| SpawnedTransport {
            join,
            capture_data_bytes,
        })
}
fn transport_runner(
    guard: crate::native_callback_owner::Guard<State>,
    published: Arc<Signal>,
) -> impl FnOnce() -> Completion + Send + 'static {
    transport_runner_with_setup(guard, published, State::prepare_transport)
}
fn transport_runner_with_setup(
    mut guard: crate::native_callback_owner::Guard<State>,
    published: Arc<Signal>,
    setup: fn(&mut State) -> Result<(), Fault>,
) -> impl FnOnce() -> Completion + Send + 'static {
    move || {
        let mut fault = None;
        match guard.owner_mut() {
            Some(state) => {
                if let Err(error) = setup(state) {
                    return Completion { fault: Some(error) };
                }
                state.worker.register_wakeup_thread();
            }
            None => {
                return Completion {
                    fault: Some(Fault::Protocol),
                };
            }
        };
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let mut deadline = if published.offline.is_none() {
            guard
                .owner_mut()
                .and_then(|state| deadline::Deadline::for_native_pcm(state, Arc::clone(&published)))
        } else {
            None
        };
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let mut last_empty_poll: Option<Instant> = None;
        loop {
            let Some(state) = guard.owner_mut() else {
                fault = Some(Fault::Protocol);
                break;
            };
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            if let Some(deadline) = &mut deadline {
                deadline.before_poll();
            }
            match state.worker.receive_request() {
                Ok(Some(hex_plugin_host::transport::WorkerRequest {
                    block,
                    sidechain,
                    parameter_capacity,
                    dense_parameter,
                    authored_program,
                    manual_origin_available,
                    editor_scope,
                    published_at_ns,
                })) => {
                    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
                    let _ = published_at_ns;
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    if let Some(deadline) = &mut deadline {
                        deadline.enter();
                    }
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    let pickup_clock_ns = published.clock.try_now_ns();
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    let queue_to_pickup_ns =
                        crate::callback_clock::checked_elapsed_ns(published_at_ns, pickup_clock_ns);
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    let pickup_now = Instant::now();
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    let empty_poll_to_pickup_ns = last_empty_poll
                        .take()
                        .and_then(|empty| pickup_now.checked_duration_since(empty))
                        .and_then(|elapsed| u64::try_from(elapsed.as_nanos()).ok());
                    let dense = dense_parameter.as_ref().map(|request| request.lane());
                    let authored = authored_program.is_some() || dense.is_some();
                    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
                    let _ = (parameter_capacity, manual_origin_available);
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    let mut block = block;
                    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
                    let manual_parameter = None;
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    let manual_parameter = match state.stage_parameter_change(
                        &published,
                        &mut block,
                        parameter_capacity,
                        authored,
                        manual_origin_available,
                        dense.map(|lane| lane.id),
                    ) {
                        Ok(point) => point,
                        Err(error) => {
                            state.worker.revoke();
                            fault = Some(error);
                            break;
                        }
                    };
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    let (editor_touch, lost_origin) = {
                        let plan =
                            editor_scope.and_then(|scope| published.editor_plan.lookup(scope));
                        if let Some(plan) = plan
                            && ((!manual_origin_available
                                && state.editor_started == Some(plan.scope()))
                                || (manual_origin_available
                                    && !plan.has_prepared_restore(authored, &block)))
                        {
                            state.editor_lost = Some(plan.scope());
                        }
                        let active = plan.filter(|plan| {
                            manual_origin_available && state.editor_lost != Some(plan.scope())
                        });
                        if let Some(active) = active {
                            state.editor_started = Some(active.scope());
                        }
                        (
                            active,
                            plan.is_some_and(|plan| state.editor_lost == Some(plan.scope())),
                        )
                    };
                    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
                    let lost_origin = false;
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    let exchange = match state.processor.as_ref() {
                        Some(Processor::Native(instance)) => Some((
                            block.binding,
                            block.sequence,
                            (f64::from(block.frames) * 1_000_000_000.0
                                / instance.configuration().sample_rate)
                                as u64,
                            std::time::Instant::now(),
                        )),
                        _ => published.slow_quantum_ns_override.map(|quantum_ns| {
                            (
                                block.binding,
                                block.sequence,
                                quantum_ns,
                                std::time::Instant::now(),
                            )
                        }),
                    };
                    let sidechain_slice = sidechain
                        .as_ref()
                        .map(|buf| &buf[..usize::from(block.frames)]);
                    let processed = state.process(
                        block,
                        sidechain_slice,
                        authored,
                        dense,
                        manual_parameter,
                        editor_scope.is_some(),
                        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                        editor_touch,
                    );
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    if let (Some((binding, sequence, quantum_ns, started)), Ok(reply)) =
                        (exchange, &processed)
                    {
                        let exchange_ns =
                            started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64;
                        let total_ns = queue_to_pickup_ns.unwrap_or(0).saturating_add(exchange_ns);
                        if exchange_ns >= quantum_ns
                            || queue_to_pickup_ns.is_some_and(|q| q >= quantum_ns)
                            || total_ns >= quantum_ns
                        {
                            published.publish_slow_exchange(SlowPluginExchange {
                                binding,
                                sequence,
                                queue_to_pickup_ns,
                                empty_poll_to_pickup_ns,
                                exchange_ns,
                                sdk_process_ns: reply.sdk_process_ns,
                                sdk_thread_cpu_ns: reply.sdk_thread_cpu_ns,
                                quantum_ns,
                                dropped: 0,
                            });
                        }
                    }
                    let result = processed.and_then(
                        |hex_plugin_host::protocol::EditorPcm {
                             block: reply,
                             performs,
                             restorations,
                             sdk_process_ns: _,
                             sdk_thread_cpu_ns: _,
                         }| {
                            // Native exchange already validated the complete SDK
                            // reply. Retain its private input receipt even if Stop
                            // revokes the transport before callback publication.
                            // The live terminal is still published only below.
                            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                            let manual = state.complete_parameter_change(&reply)?;
                            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
                            let manual = None;
                            state.worker.complete_with_editor_facts(
                                reply,
                                manual,
                                editor_scope.map(|_| hex_plugin_host::transport::EditorPcmFacts {
                                    performs,
                                    restorations,
                                    lost_origin,
                                }),
                            )?;
                            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                            state.observe_parameter_reply(&reply)?;
                            Ok(())
                        },
                    );
                    if let Err(error) = result {
                        state.worker.revoke();
                        if error != Fault::Revoked {
                            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                            if let Some(error) = &state.native_error {
                                state.report_native_failure(&published, "pcm", error);
                            }
                            fault = Some(error);
                        }
                        break;
                    }
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    state.record_pcm_completion();
                    published.publish_blocks(state.worker.completed_blocks());
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    if let Some(deadline) = &mut deadline {
                        deadline.replied();
                    }
                }
                Ok(None) => {
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    state.record_empty_pcm_poll();
                    if published.offline.is_some() {
                        state.worker.park_timeout(OFFLINE_IDLE, || false);
                    } else {
                        let now = Instant::now();
                        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                        let deadline_wait = if let Some(deadline) = &mut deadline {
                            deadline.after_empty_poll(now);
                            deadline.remaining_live_window(now)
                        } else {
                            None
                        };
                        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
                        let deadline_wait: Option<Duration> = None;
                        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                        if matches!(state.processor, Some(Processor::Native(_))) {
                            last_empty_poll = Some(now);
                        }
                        let mut wait = LIVE_EVENT_IDLE_PARK;
                        if let Some(control_wait) = state.next_control_poll_wait(now) {
                            wait = wait.min(control_wait);
                        }
                        if let Some(live_wait) = deadline_wait {
                            wait = wait.min(live_wait.max(Duration::from_millis(1)));
                        }
                        state
                            .worker
                            .park_timeout(wait, || state.has_ready_worker_control(&published));
                    }
                    published
                        .wakeups
                        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                }
                Err(Fault::Revoked) => break,
                Err(error) => {
                    fault = Some(error);
                    break;
                }
            }
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            if let Err(error) = state.publish_parameter_observations(&published) {
                state.worker.revoke();
                fault = Some(error);
                break;
            }
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            if let Err(error) = state.publish_parameter_change(&published) {
                state.worker.revoke();
                fault = Some(error);
                break;
            }
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            if let Err(error) = state.advance_native_control(&published, || {
                if let Some(deadline) = &mut deadline {
                    deadline.leave();
                }
            }) {
                let refused = matches!(error, hex_plugin_host::Error::Cancelled);
                state.worker.revoke();
                if !refused {
                    state.report_native_failure(&published, "control", &error);
                    fault = Some(Fault::Protocol);
                }
                state.native_error = Some(error);
                break;
            }
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            if let Err(error) = state.publish_parameter_change(&published) {
                state.worker.revoke();
                fault = Some(error);
                break;
            }
        }
        Completion { fault }
    }
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod start;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub use start::NativeWorkerStartFailure;

/// Joining native processor/endpoint custody. This is not graph admission.
/// The caller must retain this control owner until the matching callback has
/// returned through its actual terminal guard. Never join/drop it on callback.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub struct NativeWorker {
    reaper: Reaper,
    binding: Binding,
    quantum: u16,
    retirement_requested: bool,
    editor_edits_sealed: bool,
    grouped_editor_callbacks: bool,
    source_storage: Option<hex_plugin_host::native::PreparedStorage>,
    control_client: Option<Box<hex_plugin_host::native::ControlClient>>,
    control_error: Option<hex_plugin_host::Error>,
}
/// Actual native process retirement after joining its transport worker. A
/// processing/stop failure remains explicit even when cancellation reaps the
/// child. This is not callback-carrier return or Root/publication disposal.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[derive(Debug)]
pub struct NativeWorkerRetirement {
    pub native: hex_plugin_host::native::Retirement,
    pub failure: Option<hex_plugin_host::Error>,
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl NativeWorker {
    /// Construct exact paired queues from the consumed actual native lease.
    /// No caller-supplied identity/prefix is treated as source authority.
    pub fn start_on_control(
        instance: hex_plugin_host::native::Prepared,
    ) -> Result<(Self, Callback), hex_plugin_host::Error> {
        Self::start_retained_on_control(instance)
            .map_err(NativeWorkerStartFailure::finish_on_control)
    }
    pub fn binding(&self) -> Binding {
        self.binding
    }

    pub(super) fn record_control_failure(
        &mut self,
        _exchange: &str,
        error: hex_plugin_host::Error,
    ) {
        let bundle = self
            .control_client
            .as_deref()
            .and_then(|client| std::path::Path::new(client.bundle_path()).file_name())
            .unwrap_or_default()
            .to_os_string();
        if let Some(client) = self.control_client.as_mut() {
            client.cancel_native();
        }
        let message = format!(
            "vst3 worker failed: exchange=control bundle={bundle:?} binding={:?} cause={error}",
            self.binding
        );
        if self.reaper.completed.failure_diagnostics.is_empty() {
            self.reaper.completed.push_failure_diagnostic(message);
        }
        if self.control_error.is_none() {
            self.control_error = Some(error);
        }
        self.reaper.revoke();
    }

    pub(super) fn restore_control_client_into_joined_state(&mut self) {
        if let Some(state) = self.reaper.worker.as_mut() {
            if let Some(client) = self.control_client.take()
                && let Some(Processor::Native(instance)) = state.processor.as_mut()
            {
                instance.restore_control_client_on_control(client);
            }
            if state.native_error.is_none()
                && let Some(error) = self.control_error.take()
            {
                state.native_error = Some(error);
            }
        }
    }

    /// Enable exact editor observations on this original native worker's next
    /// physical quantum. The paired endpoint only reports accepted PCM.
    pub fn arm_editor_pcm_on_control(
        &mut self,
        scope: std::num::NonZeroU64,
    ) -> Result<hex_plugin_host::transport::EditorScope, Fault> {
        if self.retirement_requested {
            return Err(Fault::Revoked);
        }
        self.reaper.control.arm_editor_pcm(scope)
    }

    pub fn arm_editor_touch_on_control(
        &mut self,
        plan: hex_plugin_host::protocol::EditorTouchPlan,
    ) -> Result<hex_plugin_host::transport::EditorScope, Fault> {
        if self.retirement_requested {
            return Err(Fault::Revoked);
        }
        if plan.parameter > i32::MAX as u32 || !(0.0..=1.0).contains(&plan.base) {
            return Err(Fault::InvalidParameters);
        }
        let signal = &self.reaper.completed.editor_plan;
        self.reaper
            .control
            .arm_editor_pcm_after(plan.scope, || signal.publish(EditorPlan::Single(plan)))
    }
    pub(crate) fn arm_editor_group_touch_on_control(
        &mut self,
        plan: hex_plugin_host::protocol::EditorTouchPlanSet,
    ) -> Result<EditorScope, Fault> {
        if self.retirement_requested {
            return Err(Fault::Revoked);
        }
        if !self.grouped_editor_callbacks {
            return Err(Fault::InvalidParameters);
        }
        let signal = &self.reaper.completed.editor_plan;
        self.reaper
            .control
            .arm_editor_pcm_after(plan.scope(), || signal.publish(EditorPlan::Group(plan)))
    }
    /// The unique loan control retains this worker while its paired callback
    /// is elsewhere. Source handoff clears the original constructor receipt.
    /// This observation alone is not callback pairing or publication authority.
    pub(crate) fn retains_original_source_on_control(&self) -> bool {
        self.source_storage.is_some() && self.reaper.storage.is_some()
    }
    pub fn quantum_frames(&self) -> u16 {
        self.quantum
    }
    /// Actual constructor pairing; scalar equality alone is insufficient.
    pub fn owns_callback(&self, callback: &Callback) -> bool {
        callback.matches_control(&self.reaper.control)
    }
    /// Actual copied-channel payload only, retained through worker/native
    /// retirement until callback/control destruction. Native instance, worker
    /// terminal and thread resources require their own constructor accounting.
    pub fn transport_storage_on_control(&self, callback: &Callback) -> Option<ConstructorStorage> {
        callback.constructor_storage_on_control(&self.reaper.control)
    }
    /// Original native instance's immutable backing, inspected before transfer
    /// into this worker's actual State. Requires the constructor-paired callback
    /// and a still-retained source; quiescent handoff clears the receipt. This
    /// excludes the source Box, worker/terminal, diagnostics and temporaries and
    /// cannot establish complete resource/publication admission.
    pub fn retained_source_storage_on_control(
        &self,
        callback: &Callback,
    ) -> Option<hex_plugin_host::native::PreparedStorage> {
        self.owns_callback(callback).then_some(())?;
        self.source_storage
    }
    pub(crate) fn dense_effect_transport_storage_on_control(
        &self,
        callback: &DenseEffectCallback,
    ) -> Option<ConstructorStorage> {
        callback.constructor_storage_on_control(&self.reaper.control)
    }

    pub(crate) fn retained_dense_effect_source_storage_on_control(
        &self,
        callback: &DenseEffectCallback,
    ) -> Option<hex_plugin_host::native::PreparedStorage> {
        self.owns_dense_effect_callback(callback).then_some(())?;
        self.source_storage
    }

    pub(crate) fn owns_dense_effect_callback(&self, callback: &DenseEffectCallback) -> bool {
        callback.matches_control(&self.reaper.control)
    }

    pub fn revoke_on_control(&self) {
        self.reaper.revoke();
    }
    /// Same paired transport's actual revocation state. This grants no source
    /// custody or native ACK; graph admission also validates the retained pair.
    pub(crate) fn transport_is_live_on_control(&self) -> bool {
        !self.retirement_requested && !self.reaper.control.is_revoked()
    }

    pub(crate) fn revoked_for_stop_on_control(&self) -> bool {
        !self.retirement_requested
            && self.reaper.control.was_revoked_for_stop()
            && !self.reaper.completed.has_failure_diagnostic()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(crate) fn take_slow_exchange_on_control(&self) -> Option<SlowPluginExchange> {
        self.reaper.completed.take_slow_exchange()
    }

    pub(crate) fn take_concealed_output_on_control(
        &self,
    ) -> Option<hex_plugin_host::transport::ConcealedOutput> {
        self.reaper.control.take_concealed_output()
    }

    pub(crate) fn take_failure_diagnostic_on_control(&self) -> Option<String> {
        if let Some(diagnostic) = self.reaper.completed.take_failure_diagnostic() {
            return Some(diagnostic);
        }
        self.reaper.control.take_callback_fault().map(|fault| {
            let deadline = self.reaper.control.deadline_miss().map_or_else(
                String::new,
                |miss| format!(
                    " reply_sequence={} worker_phase={:?} quantum={} last_received_sequence={:?} last_processed_sequence={:?}",
                    miss.miss.reply_sequence, miss.miss.worker_phase, self.quantum,
                    miss.last_received_sequence, miss.last_processed_sequence
                ),
            );
            format!(
                "vst3 callback transport failed: binding={:?} completed_blocks={} fault={fault:?} cause={}{}",
                self.binding,
                self.reaper.completed_blocks(),
                fault.message(),
                deadline,
            )
        })
    }
    /// Actual original request pickup, distinct from successful processing.
    /// The copied observation grants no graph, canonical or final-output ACK.
    pub fn received_program_on_control(&self) -> Option<ReceivedProgram> {
        self.transport_is_live_on_control()
            .then(|| self.reaper.control.received_program())
            .flatten()
    }

    pub(crate) fn program_frontier_on_control(&self) -> hex_engine::ForeignProgramFrontier {
        use hex_engine::ForeignProgramFrontier;
        if let Some(received) = self.received_program_on_control() {
            received.program.map_or(
                ForeignProgramFrontier::Empty,
                ForeignProgramFrontier::Program,
            )
        } else if self.transport_is_live_on_control() && self.reaper.control.has_no_pcm_pickup() {
            ForeignProgramFrontier::Empty
        } else {
            ForeignProgramFrontier::Unknown
        }
    }

    /// Copied untouched-or-committed observation on the original live pair.
    /// This is not a source, installation, or quiescence witness.
    pub fn quantum_observation_on_control(
        &self,
    ) -> Option<hex_plugin_host::transport::QuantumObservation> {
        self.transport_is_live_on_control()
            .then(|| self.reaper.control.quantum_observation())
            .flatten()
    }

    /// Last accepted callback quantum on this original pair. This is not an
    /// installed-graph, quiescence, worker-receipt or reclamation witness.
    pub fn committed_quantum_on_control(&self) -> Option<CommittedQuantum> {
        self.transport_is_live_on_control()
            .then(|| self.reaper.control.committed_quantum())
            .flatten()
    }

    /// Latest pickup only when its matching reply was successfully published
    /// by this native joining worker. Final Main delivery remains separate.
    pub fn processed_program_on_control(&self) -> Option<ReceivedProgram> {
        let received = self.received_program_on_control()?;
        (self.reaper.completed_blocks() > received.sequence).then_some(received)
    }

    /// Diagnostic publication progress only; never native/root/graph readiness.
    pub fn published_blocks_on_control(&self) -> u64 {
        self.reaper.completed_blocks()
    }
    pub(crate) fn wake_offline_on_control(&self) {
        self.reaper.wake_offline();
    }

    pub(crate) fn wait_for_offline_blocks_on_control(
        &self,
        target: u64,
        timeout: Duration,
    ) -> Result<(), Fault> {
        self.reaper.wait_for_blocks(target, timeout)
    }
    /// Join, retain the exact old ring endpoints, and consume the returned
    /// native processor into its actual quiescent protocol. An admitted capture
    /// first drains through its existing bounded terminal. Unwind/refusal is
    /// terminal and cannot become a retry. A pending editor seal or a sealed
    /// editor refuses this reusable transition without taking the source; the
    /// sealed worker remains available for receipt draining and retirement.
    /// Old callback custody stays separate.
    pub fn quiesce_on_control(
        &mut self,
    ) -> Result<hex_plugin_host::native::Quiescent, hex_plugin_host::Error> {
        if self.retirement_requested {
            return Err(hex_plugin_host::Error::Protocol(
                "native worker retirement is terminal",
            ));
        }
        if self.editor_edits_sealed {
            return Err(hex_plugin_host::Error::Protocol(
                "sealed editor source cannot resume",
            ));
        }
        if self
            .editor_seal_query_pending_on_control()
            .map_err(hex_plugin_host::Error::Protocol)?
        {
            return Err(hex_plugin_host::Error::Protocol(
                "native editor seal query is pending",
            ));
        }
        if self
            .parameter_change_pending_on_control()
            .map_err(hex_plugin_host::Error::Protocol)?
        {
            return Err(hex_plugin_host::Error::Protocol(
                "native parameter input terminal is pending",
            ));
        }
        let joined = self.reaper.join_on_control();
        self.restore_control_client_into_joined_state();
        let state = self
            .reaper
            .worker
            .as_mut()
            .ok_or(hex_plugin_host::Error::Protocol(
                "native worker terminal missing",
            ))?;
        if joined.is_ok()
            && state.native_error.is_none()
            && let Err(error) = state.drain_capture_before_quiescence(&self.reaper.completed)
        {
            state.native_error = Some(error);
        }
        let failure = state.native_error.take().or_else(|| {
            joined
                .err()
                .map(|fault| hex_plugin_host::Error::Protocol(fault.message()))
        });
        if let Some(error) = failure {
            if let Some(Processor::Native(instance)) = state.processor.as_mut()
                && let Err(custody) = instance.cancel_and_reap_on_control()
            {
                return Err(hex_plugin_host::Error::Preparation {
                    cause: Box::new(error),
                    exit: None,
                    custody_error: Some(Box::new(custody)),
                });
            }
            return Err(error);
        }
        match state.processor.take() {
            Some(Processor::Native(instance)) => {
                self.source_storage = None;
                (*instance).quiesce_on_control()
            }
            other => {
                state.processor = other;
                Err(hex_plugin_host::Error::Protocol(
                    "native worker already returned its source",
                ))
            }
        }
    }

    /// Join and retire this exact native source without returning a reusable
    /// lease. Normal completion requires the SDK terminal; processing/stop
    /// failure cancels and observes this same child's actual reap. A refusal
    /// must remain retained as failed custody, never retried or relabelled.
    /// The caller still retains this worker/rings until its matching callback
    /// carrier actually returns; this result alone cannot release a Root slot.
    pub fn retire_on_control(&mut self) -> Result<NativeWorkerRetirement, hex_plugin_host::Error> {
        use hex_plugin_host::Error;
        if self.retirement_requested {
            return Err(Error::Protocol(
                "native worker retirement already requested",
            ));
        }
        self.retirement_requested = true;
        let joined = self.reaper.join_on_control();
        self.restore_control_client_into_joined_state();
        let state = self
            .reaper
            .worker
            .as_mut()
            .ok_or(Error::Protocol("native worker terminal missing"))?;
        let mut failure = state
            .native_error
            .take()
            .or_else(|| joined.err().map(|fault| Error::Protocol(fault.message())));
        let Some(Processor::Native(instance)) = state.processor.as_mut() else {
            return Err(Error::Protocol("native worker already returned its source"));
        };
        if failure.is_none()
            && (state.capture.is_in_flight()
                || state.controller.is_in_flight()
                || instance.has_pending_control_capture_on_control()
                || instance.has_pending_control_controller_on_control())
        {
            // Retirement explicitly cancels the outstanding original request;
            // never send normal SDK Stop while the main lane owns it.
            failure = Some(Error::Cancelled);
        }
        if failure.is_none() {
            match instance.stop_and_reap_on_control() {
                Ok(native) => return Ok(NativeWorkerRetirement { native, failure }),
                Err(error) => failure = Some(error),
            }
        }
        match instance.cancel_and_reap_on_control() {
            Ok(native) => Ok(NativeWorkerRetirement { native, failure }),
            Err(custody) => match failure {
                Some(cause) => Err(Error::Preparation {
                    cause: Box::new(cause),
                    exit: None,
                    custody_error: Some(Box::new(custody)),
                }),
                None => Err(custody),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn slow_exchange_sample_is_bounded_and_preserves_its_original_source() {
        let signal = Signal::new(false);
        let first = SlowPluginExchange {
            binding: Binding {
                root: 1,
                instance: 2,
                graph: 3,
                epoch: 4,
            },
            sequence: 7,
            queue_to_pickup_ns: Some(250),
            empty_poll_to_pickup_ns: Some(300),
            exchange_ns: 900,
            sdk_process_ns: Some(400),
            sdk_thread_cpu_ns: Some(150),
            quantum_ns: 800,
            dropped: 0,
        };
        signal.publish_slow_exchange(first);
        signal.publish_slow_exchange(SlowPluginExchange {
            sequence: 8,
            ..first
        });
        let held = signal.slow_exchange.lock().unwrap();
        signal.publish_slow_exchange(SlowPluginExchange {
            sequence: 9,
            ..first
        });
        assert!(signal.take_slow_exchange().is_none());
        drop(held);
        assert_eq!(
            signal.take_slow_exchange(),
            Some(SlowPluginExchange {
                dropped: 2,
                ..first
            })
        );
        assert!(signal.take_slow_exchange().is_none());
    }

    #[test]
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn gated_source_bound_instrument_correlates_queue_delay_exchange_sdk_absence_and_overflow() {
        let binding = Binding {
            root: 11,
            instance: 22,
            graph: 33,
            epoch: 44,
        };
        let clock = crate::callback_clock::CallbackClock::prewarm_monotonic();
        let (control, mut callback, worker) = channel(binding, 8).unwrap();
        let (gate_tx, gate_rx) = std::sync::mpsc::sync_channel::<()>(1);
        let processor = Processor::Function(Box::new(move |block| {
            // Simulate bounded helper exchange delay without SDK timing.
            thread::sleep(Duration::from_millis(6));
            Ok(block)
        }));
        let signal = Arc::new(Signal::new_with_clock(false, clock, Some(2_000_000)));
        let mut reaper = spawn_processor_with_signal(
            control,
            worker,
            processor,
            Arc::clone(&signal),
            move |guard, published| {
                let run = transport_runner(guard, published);
                let job = move || {
                    // Gate worker pickup so block 0 experiences measurable queue delay.
                    let _ = gate_rx.recv_timeout(Duration::from_secs(2));
                    run()
                };
                let capture_data_bytes = std::mem::size_of_val(&job);
                thread::Builder::new()
                    .spawn(job)
                    .map(|join| SpawnedTransport {
                        join,
                        capture_data_bytes,
                    })
            },
        )
        .unwrap_or_else(|failure| panic!("transport spawn: {}", failure.error));

        let mut output = [[0.0; 2]; 8];
        callback.stage(&[[0.25; 2]; 8], &[], &mut output).unwrap();
        callback
            .finish_with_publish_timestamp(true, clock.try_now_ns())
            .unwrap();
        // Hold worker for 6 ms while request 0 sits in the bounded queue.
        thread::sleep(Duration::from_millis(6));
        gate_tx.send(()).unwrap();

        // Queue a second slow block before control drains slot 0 to verify bounded overflow.
        callback.stage(&[[0.5; 2]; 8], &[], &mut output).unwrap();
        callback
            .finish_with_publish_timestamp(true, clock.try_now_ns())
            .unwrap();

        let deadline = Instant::now() + Duration::from_secs(2);
        while signal.blocks.load(Acquire) < 2 {
            assert!(Instant::now() < deadline, "worker did not finish 2 blocks");
            thread::sleep(Duration::from_millis(1));
        }

        let sample = signal
            .take_slow_exchange()
            .expect("slow sample must publish even when SDK timing is absent");
        assert_eq!(sample.binding, binding);
        assert_eq!(sample.sequence, 0);
        assert!(
            sample.queue_to_pickup_ns.unwrap_or(0) >= 4_000_000,
            "expected measurable queue pickup delay: {sample:?}"
        );
        assert!(
            sample.exchange_ns >= 4_000_000,
            "expected measurable exchange duration: {sample:?}"
        );
        assert_eq!(sample.sdk_process_ns, None);
        assert_eq!(sample.quantum_ns, 2_000_000);
        assert_eq!(
            sample.dropped, 1,
            "second slow block must record bounded overflow"
        );
        assert!(signal.take_slow_exchange().is_none());

        // Clean retirement leaves callback refused and no leaked thread.
        reaper.join_on_control().expect("reaper join");
        assert!(callback.stage(&[[0.0; 2]; 8], &[], &mut output).is_err());

        // Unavailable clock policy never fabricates queue_to_pickup_ns.
        let unavailable = crate::callback_clock::CallbackClock::unavailable();
        let (control2, mut callback2, worker2) = channel(binding, 8).unwrap();
        let processor2 = Processor::Function(Box::new(move |block| {
            thread::sleep(Duration::from_millis(4));
            Ok(block)
        }));
        let signal2 = Arc::new(Signal::new_with_clock(false, unavailable, Some(1_000_000)));
        let mut reaper2 = spawn_processor_with_signal(
            control2,
            worker2,
            processor2,
            Arc::clone(&signal2),
            spawn_transport,
        )
        .unwrap_or_else(|failure| panic!("transport spawn: {}", failure.error));
        callback2.stage(&[[0.1; 2]; 8], &[], &mut output).unwrap();
        callback2
            .finish_with_publish_timestamp(true, unavailable.try_now_ns())
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while signal2.blocks.load(Acquire) < 1 {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(1));
        }
        let sample2 = signal2.take_slow_exchange().expect("exchange sample");
        assert_eq!(sample2.queue_to_pickup_ns, None);
        assert!(sample2.exchange_ns >= 2_000_000);
        assert_eq!(sample2.sdk_process_ns, None);
        reaper2.join_on_control().expect("reaper2 join");
    }

    fn run_fixed_pipeline(
        offline: bool,
        blocks: u64,
        fail_at: Option<u64>,
        idle_before_start: Duration,
    ) -> Duration {
        const QUANTUM: u16 = 256;
        let (control, mut callback, worker) = channel(
            Binding {
                root: 1,
                instance: 2,
                graph: 3,
                epoch: 4,
            },
            QUANTUM,
        )
        .unwrap();
        let mut next = 0;
        let processor = Processor::Function(Box::new(move |block| {
            assert_eq!(block.sequence, next);
            next += 1;
            if fail_at == Some(next) {
                Err(Fault::InvalidSamples)
            } else {
                Ok(block)
            }
        }));
        let mut reaper = spawn_processor_with(control, worker, processor, offline, spawn_transport)
            .unwrap_or_else(|failure| panic!("transport spawn: {}", failure.error));
        thread::sleep(idle_before_start);
        let start = Instant::now();
        for index in 0..blocks {
            let input = [(index % 4 + 1) as f32 / 8.0; 2];
            let mut output = [[0.0; 2]; QUANTUM as usize];
            callback
                .stage(&[input; QUANTUM as usize], &[], &mut output)
                .unwrap();
            callback.finish(true).unwrap();
            let expected = index
                .checked_sub(2)
                .map_or([0.0; 2], |index| [(index % 4 + 1) as f32 / 8.0; 2]);
            assert_eq!(output, [expected; QUANTUM as usize]);
            let target = index + 1;
            let deadline = std::time::Instant::now() + Duration::from_secs(2);
            reaper.wake_offline();
            while reaper.completed_blocks() < target && !reaper.is_finished() {
                let timeout = deadline
                    .checked_duration_since(std::time::Instant::now())
                    .expect("offline reply deadline");
                reaper.wait_for_blocks(target, timeout).unwrap();
            }
            if fail_at == Some(target) {
                assert_eq!(reaper.completed_blocks(), target - 1);
                assert_eq!(reaper.join_on_control(), Err(Fault::InvalidSamples));
                return start.elapsed();
            }
            assert_eq!(reaper.completed_blocks(), target);
        }
        let elapsed = start.elapsed();
        reaper.join_on_control().unwrap();
        elapsed
    }

    #[test]
    fn event_driven_idle_worker_cuts_wakeups_by_over_10x_and_wakes_immediately_on_pcm() {
        const QUANTUM: u16 = 256;
        let (control, mut callback, worker) = channel(
            Binding {
                root: 1,
                instance: 2,
                graph: 3,
                epoch: 4,
            },
            QUANTUM,
        )
        .unwrap();
        let processor = Processor::Function(Box::new(Ok));
        let mut reaper = spawn_processor_with(control, worker, processor, false, spawn_transport)
            .unwrap_or_else(|failure| panic!("transport spawn: {}", failure.error));

        // Let the live worker sit idle for 150 ms. Under the old 1 ms idle / 50 us
        // polling loop this caused 150-3000 wakeups; event-driven park stays <= 6.
        thread::sleep(Duration::from_millis(150));
        let idle_wakeups = reaper
            .completed
            .wakeups
            .load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            idle_wakeups <= 8,
            "expected >10x reduction in idle wakeups (<= 8 in 150 ms), got {idle_wakeups}"
        );

        // Callback submission unparks the worker immediately (far below the 50 ms park timeout).
        let mut output = [[0.0; 2]; QUANTUM as usize];
        let submitted = Instant::now();
        callback
            .stage(&[[0.25; 2]; QUANTUM as usize], &[], &mut output)
            .unwrap();
        callback.finish(true).unwrap();
        let deadline = Instant::now() + Duration::from_secs(1);
        while reaper.completed_blocks() < 1 {
            assert!(Instant::now() < deadline, "worker did not wake on PCM");
            thread::sleep(Duration::from_micros(200));
        }
        let pickup = submitted.elapsed();
        assert!(
            pickup < LIVE_EVENT_IDLE_PARK / 2,
            "callback wakeup should not wait for idle park timeout, took {pickup:?}"
        );
        reaper.join_on_control().unwrap();
    }

    #[test]
    fn event_driven_active_worker_wakes_once_per_submitted_quantum() {
        const QUANTUM: u16 = 256;
        let (control, mut callback, worker) = channel(
            Binding {
                root: 1,
                instance: 2,
                graph: 3,
                epoch: 4,
            },
            QUANTUM,
        )
        .unwrap();
        let processor = Processor::Function(Box::new(Ok));
        let mut reaper = spawn_processor_with(control, worker, processor, false, spawn_transport)
            .unwrap_or_else(|failure| panic!("transport spawn: {}", failure.error));

        // 10 quanta spaced 5 ms apart (~48 kHz live cadence = 50 ms total).
        // Under the old 50-83 us polling loop this caused ~600-1000 wakeups.
        let mut output = [[0.0; 2]; QUANTUM as usize];
        for seq in 0..10_u64 {
            callback
                .stage(&[[0.5; 2]; QUANTUM as usize], &[], &mut output)
                .unwrap();
            callback.finish(true).unwrap();
            let target = seq + 1;
            let deadline = Instant::now() + Duration::from_secs(1);
            while reaper.completed_blocks() < target {
                assert!(Instant::now() < deadline, "missed block {target}");
                thread::sleep(Duration::from_micros(200));
            }
            thread::sleep(Duration::from_millis(5));
        }
        let active_wakeups = reaper
            .completed
            .wakeups
            .load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            active_wakeups <= 25,
            "expected >10x reduction in active wakeups (<= 25 for 10 blocks), got {active_wakeups}"
        );
        reaper.join_on_control().unwrap();
    }

    #[test]
    fn live_transport_keeps_its_reply_prefix_after_idle() {
        run_fixed_pipeline(false, 16, None, QUIET_TRANSPORT * 2);
    }

    #[test]
    fn offline_worker_publishes_exact_replies_and_joins_on_failure() {
        run_fixed_pipeline(true, 16, None, Duration::ZERO);
        run_fixed_pipeline(true, 16, Some(5), Duration::ZERO);
    }

    #[test]
    #[ignore = "release transport timing, run explicitly"]
    fn measure_offline_worker_wakeup() {
        for _ in 0..3 {
            let polling = run_fixed_pipeline(false, 6000, None, Duration::ZERO);
            let wakeups = run_fixed_pipeline(true, 6000, None, Duration::ZERO);
            eprintln!("6000 x 256 frames: polling={polling:?}, wakeups={wakeups:?}");
        }
    }

    #[test]
    fn reaper_constructor_lists_boxes_terminal_counter_and_actual_thread_capture() {
        let captured = [42_u8; 173];
        let process = move |block| {
            std::hint::black_box(&captured);
            Ok(block)
        };
        let processor_bytes = std::mem::size_of_val(&process);
        let (control, callback, worker) = channel(
            Binding {
                root: 1,
                instance: 2,
                graph: 3,
                epoch: 4,
            },
            8,
        )
        .unwrap();
        let capture_bytes = std::cell::Cell::new(0);
        let result = spawn_processor_with(
            control,
            worker,
            Processor::Function(Box::new(process)),
            false,
            |guard, published| {
                let spawned = spawn_transport(guard, published)?;
                capture_bytes.set(spawned.capture_data_bytes);
                Ok(spawned)
            },
        );
        let mut reaper = match result {
            Ok(reaper) => reaper,
            Err(failure) => panic!("original worker spawn: {}", failure.error),
        };
        let storage = reaper.storage.unwrap();
        assert!(
            capture_bytes.get()
                >= std::mem::size_of::<crate::native_callback_owner::Guard<State>>()
                    + std::mem::size_of::<Arc<Signal>>()
        );
        assert_eq!(
            storage.data_bytes,
            std::mem::size_of::<State>()
                + processor_bytes
                + std::mem::size_of::<std::sync::OnceLock<std::sync::Mutex<Box<State>>>>()
                + std::mem::size_of::<Signal>()
                + capture_bytes.get()
                + std::mem::size_of::<Completion>()
        );
        assert_eq!((storage.shared_groups, storage.shared_handles), (2, 4));
        assert_eq!(reaper.join_on_control(), Ok(()));
        assert_eq!(
            reaper.storage.unwrap().data_bytes,
            storage.data_bytes,
            "constructor charge persists through actual worker return until control disposal"
        );
        drop((callback, reaper));
    }
    #[test]
    fn spawn_refusal_retains_the_actual_processor_until_control_disposes_the_return() {
        struct Capture(Arc<AtomicU64>);
        impl Drop for Capture {
            fn drop(&mut self) {
                self.0.fetch_add(1, Release);
            }
        }
        let dropped = Arc::new(AtomicU64::new(0));
        let capture = Capture(Arc::clone(&dropped));
        let (control, callback, worker) = channel(
            Binding {
                root: 1,
                instance: 2,
                graph: 3,
                epoch: 4,
            },
            8,
        )
        .unwrap();
        let returned = spawn_processor_with(
            control,
            worker,
            Processor::Function(Box::new(move |block| {
                let _capture = &capture;
                Ok(block)
            })),
            false,
            |guard, _| {
                drop(guard); // Same closure-ownership return as std thread spawn refusal.
                Err(std::io::Error::other("original thread creation refusal"))
            },
        );
        assert!(returned.is_err());
        assert_eq!(
            dropped.load(Acquire),
            0,
            "failed spawn must return original processor custody"
        );
        drop((returned, callback));
        assert_eq!(dropped.load(Acquire), 1);
    }
    #[test]
    fn processor_capture_returns_to_control_after_exit_or_unwind() {
        struct Capture(Arc<std::sync::Mutex<Option<thread::ThreadId>>>);
        impl Drop for Capture {
            fn drop(&mut self) {
                *self.0.lock().unwrap() = Some(thread::current().id());
            }
        }
        for unwind in [false, true] {
            let destroyed = Arc::new(std::sync::Mutex::new(None));
            let capture = Capture(Arc::clone(&destroyed));
            let (control, mut callback, worker) = channel(
                Binding {
                    root: 1,
                    instance: 2,
                    graph: 3,
                    epoch: 4,
                },
                8,
            )
            .unwrap();
            let mut reaper = spawn(control, worker, move |_| {
                let _retained = &capture;
                assert!(!unwind, "original processor unwind fixture");
                Err(Fault::InvalidSamples)
            })
            .unwrap();
            callback
                .stage(&[[0.5; 2]; 8], &[], &mut [[0.0; 2]; 8])
                .unwrap();
            callback.finish(true).unwrap();
            let deadline = std::time::Instant::now() + Duration::from_secs(3);
            while !reaper.is_finished() {
                assert!(std::time::Instant::now() < deadline);
                thread::yield_now();
            }
            assert_eq!(
                reaper.join_on_control(),
                Err(if unwind {
                    Fault::Protocol
                } else {
                    Fault::InvalidSamples
                })
            );
            assert_eq!(
                *destroyed.lock().unwrap(),
                None,
                "join retains processor custody"
            );
            drop(callback);
            drop(reaper);
            assert_eq!(*destroyed.lock().unwrap(), Some(thread::current().id()));
        }
    }
    #[test]
    fn transport_review_backend_cancel_revokes_before_next_audio_request() {
        let binding = Binding {
            root: 1,
            instance: 2,
            graph: 3,
            epoch: 4,
        };
        let (control, mut callback, worker) = channel(binding, 8).unwrap();
        let mut reaper = spawn(control, worker, |_| Err(Fault::Revoked)).unwrap();
        callback
            .stage(&[[0.5; 2]; 8], &[], &mut [[0.0; 2]; 8])
            .unwrap();
        callback.finish(true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !reaper.is_finished() {
            assert!(std::time::Instant::now() < deadline);
            thread::yield_now();
        }
        assert!(
            matches!(
                callback.stage(&[[0.5; 2]; 8], &[], &mut [[0.0; 2]; 8]),
                Err(Fault::Revoked)
            ),
            "a backend cancellation must publish revocation before worker exit"
        );
        assert_eq!(reaper.join_on_control(), Ok(()));
    }
    #[test]
    fn joining_control_retains_endpoints_after_real_worker_exit_and_refusal() {
        let binding = Binding {
            root: 1,
            instance: 2,
            graph: 3,
            epoch: 4,
        };
        let (control, mut callback, worker) = channel(binding, 8).unwrap();
        let mut reaper = spawn(control, worker, |_| Err(Fault::InvalidSamples)).unwrap();
        callback
            .stage(&[[0.5; 2]; 8], &[], &mut [[0.0; 2]; 8])
            .unwrap();
        callback.finish(true).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        while !reaper.is_finished() {
            assert!(std::time::Instant::now() < deadline);
            thread::yield_now();
        }
        assert_eq!(reaper.join_on_control(), Err(Fault::InvalidSamples));
        assert_eq!(reaper.join_on_control(), Err(Fault::InvalidSamples));
        assert!(matches!(
            reaper.worker.as_mut().unwrap().worker.receive(),
            Err(Fault::Revoked)
        ));
        drop((callback, reaper));
    }

    #[test]
    fn worker_unwind_returns_the_original_guarded_endpoint_after_callback_retirement() {
        let binding = Binding {
            root: 1,
            instance: 2,
            graph: 3,
            epoch: 4,
        };
        let (control, mut callback, worker) = channel(binding, 8).unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::sync_channel(1);
        let (resume_tx, resume_rx) = std::sync::mpsc::sync_channel(1);
        let mut reaper = spawn(control, worker, move |_| {
            entered_tx.send(()).unwrap();
            resume_rx
                .recv_timeout(Duration::from_secs(3))
                .expect("control did not release the worker fixture");
            panic!("original worker unwind fixture");
        })
        .unwrap();
        callback
            .stage(&[[0.5; 2]; 8], &[], &mut [[0.0; 2]; 8])
            .unwrap();
        callback.finish(true).unwrap();
        entered_rx
            .recv_timeout(Duration::from_secs(3))
            .expect("worker fixture did not begin processing");
        drop(callback); // worker endpoint is now the only owner of both rings
        resume_tx.send(()).unwrap();
        assert_eq!(reaper.join_on_control(), Err(Fault::Protocol));
        assert!(reaper.result.as_ref().unwrap().is_err());
        assert!(
            reaper.worker.is_some(),
            "the exact guard returned the endpoint Box despite unwind"
        );
        assert_eq!(reaper.join_on_control(), Err(Fault::Protocol));
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn ready_worker_control_stays_awake_with_unpublished_parameter_change_result() {
        let binding = Binding {
            root: 1,
            instance: 2,
            graph: 3,
            epoch: 4,
        };
        let (_control, _callback, worker) = channel(binding, 8).unwrap();
        let signal = Signal::new(false);
        let mut state = State {
            worker,
            processor: None,
            native_error: None,
            capture: capture::Work::default(),
            parameters: parameters::Work::default(),
            edits: edits::Work::default(),
            controller: controller::Work::default(),
            control_turn: 0,
            pcm_since_routine_control: 0,
            parameter_change: parameter_change::Work::default(),
            editor_started: None,
            editor_lost: None,
        };
        assert!(!state.has_ready_worker_control(&signal));
        state.parameter_change.set_flushed_for_test();
        assert!(
            state.has_ready_worker_control(&signal),
            "unpublished idle parameter flush result must prevent 50ms worker idle park"
        );
    }
}

crate::include_vst3_sdk_tests! {
    #[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
    #[path = "../tests/native_vst3_sdk/plugin_worker_native.rs"]
    pub(crate) mod native_tests;
}
