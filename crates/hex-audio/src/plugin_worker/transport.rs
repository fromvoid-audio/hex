//! Transport worker spawning and block-processing loop.
use super::*;

pub(crate) fn spawn(
    control: Control,
    worker: Worker,
    process: impl FnMut(Block) -> Result<Block, Fault> + Send + 'static,
) -> std::io::Result<Reaper> {
    spawn_processor(control, worker, Processor::Function(Box::new(process)))
}
pub(super) fn spawn_processor(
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
pub(super) struct SpawnFailure {
    pub(super) error: std::io::Error,
    pub(super) reaper: Reaper,
}
pub(super) struct SpawnedTransport {
    pub(super) join: JoinHandle<Completion>,
    pub(super) capture_data_bytes: usize,
}
pub(super) fn spawn_processor_with(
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

pub(super) fn spawn_processor_with_signal(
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
pub(super) fn spawn_transport(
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
pub(super) fn transport_runner(
    guard: crate::native_callback_owner::Guard<State>,
    published: Arc<Signal>,
) -> impl FnOnce() -> Completion + Send + 'static {
    transport_runner_with_setup(guard, published, State::prepare_transport)
}
pub(super) fn transport_runner_with_setup(
    mut guard: crate::native_callback_owner::Guard<State>,
    published: Arc<Signal>,
    setup: fn(&mut State) -> Result<(), Fault>,
) -> impl FnOnce() -> Completion + Send + 'static {
    move || {
        let mut fault = None;
        match guard.owner_mut() {
            Some(state) => {
                if let Err(error) = setup(state) {
                    published.notify_waiters();
                    return Completion { fault: Some(error) };
                }
                state.worker.register_wakeup_thread();
            }
            None => {
                published.notify_waiters();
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
        let mut last_wait: Option<(Instant, Instant)> = None;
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
                    let (empty_poll_to_pickup_ns, park_return_to_pickup_ns) =
                        last_wait.take().map_or((None, None), |(empty, returned)| {
                            let elapsed = |at| {
                                pickup_now
                                    .checked_duration_since(at)
                                    .and_then(|d| u64::try_from(d.as_nanos()).ok())
                            };
                            (elapsed(empty), elapsed(returned))
                        });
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
                    let processed = state.process_request(super::state::ProcessRequest {
                        block,
                        sidechain: sidechain_slice,
                        authored,
                        dense,
                        manual_parameter,
                        observe_editor: editor_scope.is_some(),
                        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                        editor_touch,
                    });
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
                                park_return_to_pickup_ns,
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
                        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                        if matches!(state.processor, Some(Processor::Native(_)))
                            || published.slow_quantum_ns_override.is_some()
                        {
                            last_wait = Some((now, Instant::now()));
                        }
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
            if let Some(Processor::Clap(instance)) = state.processor.as_mut() {
                instance.service_editor();
                continue;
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
        published.notify_waiters();
        Completion { fault }
    }
}
