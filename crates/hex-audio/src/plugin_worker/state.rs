//! Worker runtime state machine, processor custody, and joining control reaper.
use super::*;

pub(super) struct Completion {
    pub(super) fault: Option<Fault>,
}
// The same terminal protects both endpoints and the processor's actual owner.
// In particular, unwind/exit cannot drop a native child before joining control.
pub(super) enum Processor {
    Function(Box<dyn FnMut(Block) -> Result<Block, Fault> + Send>),
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    Native(Box<hex_plugin_host::native::Prepared>),
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    Clap(Box<clap::Instance>),
}
pub(super) struct State {
    pub(super) worker: Worker,
    pub(super) processor: Option<Processor>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) native_error: Option<hex_plugin_host::Error>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) capture: capture::Work,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) parameters: parameters::Work,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) edits: edits::Work,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) controller: controller::Work,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) control_turn: u8,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) pcm_since_routine_control: u8,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) parameter_change: parameter_change::Work,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) editor_started: Option<std::num::NonZeroU64>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) editor_lost: Option<std::num::NonZeroU64>,
}
impl State {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn has_ready_worker_control(&self, signal: &Signal) -> bool {
        matches!(&self.processor,Some(Processor::Clap(instance)) if instance.pending())
            || (signal.capture_requested.load(Acquire) && !self.capture.between_polls())
            || (signal.controller_requested.load(Acquire) && !self.controller.between_polls())
            || signal.edits_requested.load(Acquire)
            || signal.idle_parameter_change_requested.load(Acquire)
            || self.parameter_change.has_result()
    }

    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    pub(super) fn has_ready_worker_control(&self, _signal: &Signal) -> bool {
        false
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn next_control_poll_wait(&self, now: Instant) -> Option<Duration> {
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
    pub(super) fn next_control_poll_wait(&self, _now: Instant) -> Option<Duration> {
        None
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn report_native_failure(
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

    pub(super) fn prepare_transport(&mut self) -> Result<(), Fault> {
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
    pub(super) fn prepare_transport_with(
        &mut self,
        set_class: impl FnOnce() -> std::io::Result<()>,
    ) -> Result<(), Fault> {
        if matches!(
            self.processor,
            Some(Processor::Native(_) | Processor::Clap(_))
        ) {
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
}

pub(super) struct ProcessRequest<'a> {
    pub(super) block: Block,
    pub(super) sidechain: Option<&'a [[f32; 2]]>,
    pub(super) authored: bool,
    pub(super) dense: Option<hex_plugin_host::transport::DenseParameterLane<'a>>,
    pub(super) manual_parameter: Option<ParameterPoint>,
    pub(super) observe_editor: bool,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) editor_touch: Option<EditorPlan>,
}

impl State {
    pub(super) fn process_request(
        &mut self,
        request: ProcessRequest<'_>,
    ) -> Result<hex_plugin_host::protocol::EditorPcm, Fault> {
        let ProcessRequest {
            block,
            sidechain,
            authored,
            dense,
            manual_parameter,
            observe_editor,
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            editor_touch,
        } = request;
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let _ = (sidechain, manual_parameter, dense);
        match self.processor.as_mut() {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Some(Processor::Clap(instance)) => {
                if authored
                    || observe_editor
                    || manual_parameter.is_some()
                    || dense.is_some()
                    || sidechain.is_some()
                    || editor_touch.is_some()
                {
                    return Err(Fault::Configuration);
                }
                instance
                    .effect
                    .process(block)
                    .map(|block| hex_plugin_host::protocol::EditorPcm {
                        block,
                        performs: Default::default(),
                        restorations: Default::default(),
                        sdk_process_ns: None,
                        sdk_thread_cpu_ns: None,
                    })
            }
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
                    (None, true, _, Some(plan)) if plan.as_single().is_some() => exchange
                        .exchange_armed_authored_with_editor_touch_on_worker(
                            block,
                            plan.as_single().unwrap_or(
                                hex_plugin_host::protocol::EditorTouchPlan {
                                    scope: plan.scope(),
                                    parameter: 0,
                                    base: 0.0,
                                    reading: false,
                                },
                            ),
                            manual_parameter,
                        ),
                    (None, false, _, Some(plan)) if plan.as_single().is_some() => exchange
                        .exchange_editor_touch_on_worker(
                            block,
                            plan.as_single().unwrap_or(
                                hex_plugin_host::protocol::EditorTouchPlan {
                                    scope: plan.scope(),
                                    parameter: 0,
                                    base: 0.0,
                                    reading: false,
                                },
                            ),
                        ),
                    (None, true, _, Some(plan)) if plan.as_group().is_some() => {
                        let Some(group) = plan.as_group() else {
                            return Err(Fault::InvalidParameters);
                        };
                        exchange.exchange_armed_authored_with_editor_group_touch_on_worker(
                            block,
                            group,
                            manual_parameter,
                        )
                    }
                    (None, false, _, Some(plan)) if plan.as_group().is_some() => {
                        return Err(Fault::InvalidParameters);
                    }
                    (None, _, _, Some(_)) => return Err(Fault::InvalidParameters),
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
    pub(super) control: Control,
    pub(super) join: Option<JoinHandle<Completion>>,
    pub(super) result: Option<thread::Result<Completion>>,
    pub(super) completed: Arc<Signal>,
    pub(super) terminal: crate::native_callback_owner::Terminal<State>,
    pub(super) worker: Option<Box<State>>,
    pub(super) storage: Option<crate::native_callback_owner::ChannelStorage>,
}
impl Reaper {
    /// Observation after matching reply publication; not a canonical/audio ACK
    /// or authority to consume a reply without its complete identity check.
    pub fn completed_blocks(&self) -> u64 {
        self.completed.blocks.load(Acquire)
    }
    pub fn revoke(&self) {
        self.control.revoke();
        self.completed.notify_waiters();
        self.wake_worker();
    }
    pub(super) fn wake_worker(&self) {
        self.control.wake_worker();
        if let Some(join) = &self.join {
            join.thread().unpark();
        }
    }
    #[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
    pub(super) fn wake_offline(&self) {
        if self.completed.offline.is_some() {
            self.wake_worker();
        }
    }

    #[cfg(any(test, all(target_os = "macos", target_arch = "aarch64")))]
    pub(super) fn wait_for_blocks(&self, target: u64, timeout: Duration) -> Result<(), Fault> {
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
            struct WaiterGuard<'a>(&'a std::sync::atomic::AtomicUsize);
            impl Drop for WaiterGuard<'_> {
                fn drop(&mut self) {
                    self.0.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                }
            }
            self.completed
                .live_waiters
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            let _waiter = WaiterGuard(&self.completed.live_waiters);
            let guard = self
                .completed
                .live_progress
                .lock
                .lock()
                .map_err(|_| Fault::Protocol)?;
            if self
                .completed
                .blocks
                .load(std::sync::atomic::Ordering::SeqCst)
                < target
            {
                drop(
                    self.completed
                        .live_progress
                        .changed
                        .wait_timeout(guard, timeout.min(OFFLINE_IDLE))
                        .map_err(|_| Fault::Protocol)?,
                );
            }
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
