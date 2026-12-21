//! Cross-thread worker completion, offline progress, and editor-plan signaling.
use super::*;

// Keep short bursts in arrival order. Inline storage is charged by the
// existing Signal reservation. Neither worker nor control waits for the lock.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[derive(Default)]
pub(super) struct SlowExchanges {
    samples: [Option<SlowPluginExchange>; 8],
    read: usize,
    write: usize,
}

// Original completion allocation, shared only by joining control and worker.
// The callback never sees the capture mailbox or takes its mutex.
pub(super) struct Signal {
    pub(super) blocks: AtomicU64,
    pub(super) wakeups: AtomicU64,
    pub(super) offline: Option<OfflineProgress>,
    pub(super) live_waiters: std::sync::atomic::AtomicUsize,
    pub(super) live_progress: OfflineProgress,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) editor_plan: EditorPlanSignal,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) capture: std::sync::Mutex<capture::Slot>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) capture_requested: std::sync::atomic::AtomicBool,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) edits_requested: std::sync::atomic::AtomicBool,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) controller_requested: std::sync::atomic::AtomicBool,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) failure_diagnostics: crossbeam_queue::ArrayQueue<String>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) failure_diagnostics_dropped: AtomicU64,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) deadline_leave_failures: AtomicU64,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) slow_exchange: std::sync::Mutex<SlowExchanges>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) slow_exchange_dropped: AtomicU64,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) clock: crate::callback_clock::CallbackClock,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) slow_quantum_ns_override: Option<u64>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) parameter_change_requested: std::sync::atomic::AtomicBool,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) idle_parameter_change_requested: std::sync::atomic::AtomicBool,
}
#[derive(Default)]
pub(super) struct OfflineProgress {
    pub(super) lock: std::sync::Mutex<()>,
    pub(super) changed: std::sync::Condvar,
}

// The private render owner and callback submission wake a parked worker
// immediately on new work or revocation. Bounded timeouts keep idle deadline
// restoration and safety liveness checks responsive with ~20 wakeups/sec max.
pub(super) const OFFLINE_IDLE: Duration = Duration::from_millis(10);
#[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
pub(super) const QUIET_TRANSPORT: Duration = Duration::from_millis(80);
pub(super) const LIVE_EVENT_IDLE_PARK: Duration = Duration::from_millis(50);
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
pub(super) const FAILURE_DIAGNOSTIC_CAPACITY: usize = 4;

impl Signal {
    pub(super) fn new(offline: bool) -> Self {
        Self::new_with_clock(
            offline,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            crate::callback_clock::CallbackClock::unavailable(),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            None,
        )
    }

    pub(super) fn new_with_clock(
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
            live_waiters: std::sync::atomic::AtomicUsize::new(0),
            live_progress: OfflineProgress::default(),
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
            slow_exchange: std::sync::Mutex::default(),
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

    pub(super) fn publish_blocks(&self, blocks: u64) {
        if let Some(offline) = &self.offline {
            let _guard = offline
                .lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.blocks.store(blocks, Release);
            offline.changed.notify_one();
        } else {
            self.blocks
                .store(blocks, std::sync::atomic::Ordering::SeqCst);
            if self.live_waiters.load(std::sync::atomic::Ordering::SeqCst) != 0 {
                let _guard = self
                    .live_progress
                    .lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                self.live_progress.changed.notify_all();
            }
        }
    }

    pub(super) fn notify_waiters(&self) {
        if let Some(offline) = &self.offline {
            let _guard = offline
                .lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            offline.changed.notify_all();
        }
        if self.live_waiters.load(std::sync::atomic::Ordering::SeqCst) != 0 {
            let _guard = self
                .live_progress
                .lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.live_progress.changed.notify_all();
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn wait_control_cadence(&self, wait: Duration) {
        if wait.is_zero() {
            return;
        }
        let guard = self
            .live_progress
            .lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let _ = self.live_progress.changed.wait_timeout(guard, wait);
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn publish_slow_exchange(&self, sample: SlowPluginExchange) {
        if let Ok(mut queue) = self.slow_exchange.try_lock()
            && queue.samples[queue.write].is_none()
        {
            let write = queue.write;
            queue.samples[write] = Some(sample);
            queue.write = (write + 1) % queue.samples.len();
        } else {
            let _ = self.slow_exchange_dropped.fetch_update(
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
                |count| Some(count.saturating_add(1)),
            );
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn take_slow_exchange(&self) -> Option<SlowPluginExchange> {
        let mut queue = self.slow_exchange.try_lock().ok()?;
        let read = queue.read;
        let mut sample = queue.samples[read].take()?;
        queue.read = (read + 1) % queue.samples.len();
        sample.dropped = self
            .slow_exchange_dropped
            .swap(0, std::sync::atomic::Ordering::Relaxed);
        Some(sample)
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn push_failure_diagnostic(&self, message: String) {
        if self.failure_diagnostics.push(message).is_err() {
            self.failure_diagnostics_dropped
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn take_failure_diagnostic(&self) -> Option<String> {
        self.failure_diagnostics.pop()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn has_failure_diagnostic(&self) -> bool {
        !self.failure_diagnostics.is_empty()
            || self
                .failure_diagnostics_dropped
                .load(std::sync::atomic::Ordering::Relaxed)
                > 0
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
    pub(super) fn deadline_leave_failures(&self) -> u64 {
        self.deadline_leave_failures
            .load(std::sync::atomic::Ordering::Relaxed)
    }

    #[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn failure_diagnostics_dropped(&self) -> u64 {
        self.failure_diagnostics_dropped
            .load(std::sync::atomic::Ordering::Relaxed)
    }
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
// The callback carries just the original scope serial. Joining control
// publishes the fixed prepared targets before releasing that serial.
// Keep this enum `Copy` (no heap allocation on the callback/worker path).
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[derive(Clone, Copy)]
pub(super) struct EditorPlan {
    single: Option<hex_plugin_host::protocol::EditorTouchPlan>,
    group: Option<hex_plugin_host::protocol::EditorTouchPlanSet>,
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl EditorPlan {
    pub(super) fn single(plan: hex_plugin_host::protocol::EditorTouchPlan) -> Self {
        Self {
            single: Some(plan),
            group: None,
        }
    }

    pub(super) fn group(plan: hex_plugin_host::protocol::EditorTouchPlanSet) -> Self {
        Self {
            single: None,
            group: Some(plan),
        }
    }

    pub(super) fn as_single(&self) -> Option<hex_plugin_host::protocol::EditorTouchPlan> {
        self.single
    }

    pub(super) fn as_group(&self) -> Option<&hex_plugin_host::protocol::EditorTouchPlanSet> {
        self.group.as_ref()
    }

    pub(super) fn scope(self) -> std::num::NonZeroU64 {
        if let Some(plan) = self.single {
            plan.scope
        } else if let Some(plan) = self.group {
            plan.scope()
        } else {
            std::num::NonZeroU64::MIN
        }
    }

    pub(super) fn has_prepared_restore(self, authored: bool, block: &Block) -> bool {
        if self.single.is_some() {
            return true;
        }
        let Some(plan) = self.group else {
            return false;
        };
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

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[derive(Default)]
pub(super) struct EditorPlanSignal {
    pub(super) scope: AtomicU64,
    pub(super) count: AtomicU64,
    pub(super) targets: [AtomicU64; hex_plugin_host::protocol::MAX_PARAMETER_EDITS],
    pub(super) bases: [AtomicU64; hex_plugin_host::protocol::MAX_PARAMETER_EDITS],
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
impl EditorPlanSignal {
    pub(super) fn publish(&self, plan: EditorPlan) {
        use hex_plugin_host::protocol::EditorTouchTarget;
        use std::sync::atomic::Ordering::SeqCst;
        let single;
        let targets = if let Some(plan) = plan.as_single() {
            single = [EditorTouchTarget {
                parameter: plan.parameter,
                base: plan.base,
                reading: plan.reading,
            }];
            &single[..]
        } else if let Some(group) = plan.as_group() {
            group.targets()
        } else {
            &[]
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

    pub(super) fn lookup(&self, scope: std::num::NonZeroU64) -> Option<EditorPlan> {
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
            return Some(EditorPlan::single(EditorTouchPlan {
                scope,
                parameter: target.parameter,
                reading: target.reading,
                base: target.base,
            }));
        }
        EditorTouchPlanSet::new(scope, targets)
            .ok()
            .map(EditorPlan::group)
    }
}
