//! `ManualBaseCapture` polling, flush, and fallback state machine.
use super::*;

impl ManualBaseCapture {
    pub fn warm_reused(&self) -> bool {
        self.warm_acquired
    }

    pub fn skipped_restore(&self) -> bool {
        self.skipped_restore
    }

    /// True when the next `poll_on_control` step runs synchronously on an
    /// already-quiescent scratch slot or approves a completed capture, so
    /// control callers can continue immediately without sleep backoff.
    pub fn poll_step_is_ready(&self) -> bool {
        !self.last_busy
            && matches!(
                self.phase,
                Phase::Restore | Phase::Flush | Phase::Capture | Phase::Approve(_)
            )
    }

    fn interruption(
        source: Option<(AppliedAudioSource, u64, bool)>,
        status: &crate::prepared::Status,
        is_cancelled: &mut dyn FnMut() -> bool,
    ) -> Option<ManualBaseCaptureError> {
        if is_cancelled() {
            Some(ManualBaseCaptureError::Cancelled)
        } else {
            source
                .is_some_and(|(source, epoch, playing)| {
                    status.native_parameter_source(playing) != Some((source, epoch))
                })
                .then_some(ManualBaseCaptureError::SourceChanged)
        }
    }

    /// Advance one control operation. A captured envelope is returned once,
    /// only after the exact scratch child has been reaped and its Root cell
    /// recovered. Cancelled, stale and refused captures still drain custody.
    pub fn poll_on_control(
        &mut self,
        output: &mut PublicationControl,
        is_cancelled: &mut dyn FnMut() -> bool,
    ) -> Option<Result<NativeDeviceState, ManualBaseCaptureError>> {
        use ManualBaseCaptureError::Failed;
        if matches!(self.phase, Phase::Finished)
            || output.output_identity() != Some(self.output_identity)
        {
            return None;
        }
        self.last_busy = false;
        if let Phase::Approve(captured) = &self.phase {
            if let Some(error) = Self::interruption(self.source, &output.status, is_cancelled) {
                self.phase = Phase::Finished;
                return Some(Err(error));
            }
            let result = output.approve_native_manual_base_on_control(captured);
            if matches!(
                result,
                Err(crate::prepared::NativeControlError::PreparationBusy)
            ) {
                self.last_busy = true;
                return None;
            }
            let result = Self::interruption(self.source, &output.status, is_cancelled)
                .map_or_else(|| result.map_err(|error| Failed(error.to_string())), Err);
            self.phase = Phase::Finished;
            return Some(result);
        }
        if !matches!(self.phase, Phase::Retire(Some(Err(_))))
            && let Some(error) = Self::interruption(self.source, &output.status, is_cancelled)
        {
            self.phase = Phase::Retire(Some(Err(error)));
        }
        let progress = output.native_source_preparation_progress(self.binding);
        if matches!(progress, Some(Progress::Failed)) {
            self.phase = Phase::Finished;
            return Some(Err(Failed("native manual base disposal failed".into())));
        }
        if matches!(progress, Some(Progress::Retiring | Progress::Complete))
            && !matches!(self.phase, Phase::Retire(_))
        {
            if self.warm_acquired && self.cold_fallback.is_some() {
                output
                    .disable_warm_scratch_native_source_on_control(self.warm_key.original_binding);
                self.fallback_to_cold = true;
            }
            self.phase = Phase::Retire(Some(Err(Failed(
                "native manual base preparation refused".into(),
            ))));
        }
        if let Phase::Retire(result) = &mut self.phase {
            if !matches!(progress, Some(Progress::Complete)) {
                if !matches!(progress, Some(Progress::Retiring)) {
                    output.retire_native_source_preparation(self.binding);
                }
                return None;
            }
            let report = output.recover_native_source_preparation(self.binding)?;
            if self.fallback_to_cold {
                self.fallback_to_cold = false;
                if let Some(error) = Self::interruption(self.source, &output.status, is_cancelled) {
                    self.cold_fallback = None;
                    self.phase = Phase::Finished;
                    return Some(Err(error));
                }
                if let Some(cold) = self.cold_fallback.take() {
                    match cold.hosting.begin_on_control(
                        output,
                        BeginEffectRequest {
                            selection: cold.metadata.selection(),
                            owner: cold.owner,
                            device_id: cold.device_id,
                            graph: cold.graph,
                            sample_rate: cold.rate,
                            profile: cold.profile,
                            restore: Some(cold.state),
                            timings: None,
                        },
                    ) {
                        Ok(scratch) => {
                            self.binding = scratch;
                            self.warm_acquired = false;
                            self.skipped_restore = false;
                            self.restore_state = None;
                            self.flushes = cold.flushes;
                            self.flushed_normalized = None;
                            self.phase = Phase::Prepare;
                            return None;
                        }
                        Err(error) => {
                            self.phase = Phase::Finished;
                            return Some(Err(Failed(error.to_string())));
                        }
                    }
                }
            }
            let result = match (report.error.or(report.cleanup_error), result.take()) {
                (Some(error), _) => Err(Failed(error.to_string())),
                (None, Some(Ok(state))) => {
                    Self::interruption(self.source, &output.status, is_cancelled)
                        .map_or(Ok(state), Err)
                }
                (None, Some(Err(error))) => Err(error),
                (None, None) => Err(Failed(
                    "native manual base capture result is unavailable".into(),
                )),
            };
            return self.complete_terminal(result);
        }

        // Recheck source changes during bounded native I/O without taking
        // locks or borrowing the publication endpoint from the cancellation.
        let status = std::sync::Arc::clone(&output.status);
        let mut interruption = None;
        let mut cancelled = || {
            if interruption.is_none() {
                interruption = Self::interruption(self.source, &status, is_cancelled);
            }
            interruption.is_some()
        };
        let mut parked_state = None;
        let next = match (&self.phase, progress) {
            (Phase::Prepare, Some(Progress::Facts(_))) => output
                .complete_native_source_preparation(self.binding, self.presentation)
                .map(|()| Phase::Prepare),
            (Phase::Prepare, Some(Progress::Prepared { .. })) => output
                .start_native_effect_with_authored_selection(self.binding, None)
                .map(|()| Phase::Prepare),
            (Phase::Prepare, Some(Progress::Effect { .. })) => output
                .quiesce_native_source_preparation(self.binding, self.binding.graph)
                .map(|binding| {
                    self.binding = binding;
                    Phase::Flush
                }),
            (Phase::Restore, Some(Progress::Facts(_))) => {
                let Some(state) = self.restore_state.clone() else {
                    self.phase = Phase::Retire(Some(Err(Failed(
                        "native manual base restore state unavailable".into(),
                    ))));
                    return None;
                };
                output
                    .restore_native_source_state_on_control(self.binding, state, &mut cancelled)
                    .and_then(|restored| {
                        restored
                            .ok_or_else(|| {
                                crate::prepared::NativeControlError::failed(
                                    "native manual base warm restore refused",
                                )
                            })
                            .map(|_| {
                                self.restore_state = None;
                                Phase::Flush
                            })
                    })
            }
            (Phase::Flush, Some(Progress::Facts(_))) => match self.flushes.cohorts.front() {
                Some(points) => output
                    .flush_native_source_parameters_on_control(self.binding, points, &mut cancelled)
                    .and_then(|reply| {
                        let verified = reply.filter(|reply| {
                            reply.disposition == FlushDisposition::Applied
                                && points.as_slice().iter().all(|expected| {
                                    reply.as_slice().iter().any(|value| {
                                        value.id == expected.id
                                            && (!self.flushes.exact_readback
                                                || value.normalized == expected.normalized)
                                    })
                                })
                        });
                        let reply = verified.ok_or_else(|| {
                            crate::prepared::NativeControlError::failed(
                                "native manual base input was not acknowledged",
                            )
                        })?;
                        if let Some((id, _)) = self.manual_point {
                            self.flushed_normalized = reply
                                .as_slice()
                                .iter()
                                .find(|value| value.id == id)
                                .map(|value| value.normalized);
                        }
                        Ok(())
                    })
                    .map(|()| {
                        self.flushes.cohorts.pop_front();
                        if self.flushes.cohorts.is_empty() {
                            Phase::Capture
                        } else {
                            Phase::Flush
                        }
                    }),
                None => Err(crate::prepared::NativeControlError::failed(
                    "native manual base input is unavailable",
                )),
            },
            (Phase::Capture, Some(Progress::Facts(_))) => output
                .capture_native_source_state_on_control(self.binding, &mut cancelled)
                .and_then(|state| {
                    use crate::prepared::NativeControlError;
                    let Some(state) = state else {
                        return Err(NativeControlError::failed(
                            "native manual base capture refused",
                        ));
                    };
                    if Hosting::saved_identity_on_control(&state).map_err(|_| {
                        NativeControlError::failed("native manual base capture identity differs")
                    })? != self.identity
                    {
                        return Err(NativeControlError::failed(
                            "native manual base capture identity differs",
                        ));
                    }
                    if interruption.is_none()
                        && !is_cancelled()
                        && Self::interruption(self.source, &status, &mut || false).is_none()
                        && output.park_warm_scratch_native_source_on_control(
                            self.binding,
                            self.warm_key,
                            false,
                        )
                    {
                        parked_state = Some(state);
                        return Ok(Phase::Finished);
                    }
                    Ok(Phase::Retire(Some(Ok(state))))
                }),
            _ => return None,
        };
        if let Some(state) = parked_state {
            return self.complete_terminal(
                Self::interruption(self.source, &output.status, is_cancelled)
                    .map_or(Ok(state), Err),
            );
        }
        match (interruption, next) {
            (Some(error), _) => {
                self.fallback_to_cold = false;
                self.phase = Phase::Retire(Some(Err(error)));
            }
            (None, Ok(phase)) => self.phase = phase,
            (
                None,
                Err(
                    crate::prepared::NativeControlError::PreparationBusy
                    | crate::prepared::NativeControlError::SourceBusy,
                ),
            ) => {
                self.last_busy = true;
            }
            (None, Err(error)) => {
                if self.warm_acquired && self.cold_fallback.is_some() {
                    output.disable_warm_scratch_native_source_on_control(
                        self.warm_key.original_binding,
                    );
                    self.fallback_to_cold = true;
                }
                self.phase = Phase::Retire(Some(Err(Failed(error.to_string()))));
            }
        }
        None
    }

    fn complete_terminal(
        &mut self,
        result: Result<NativeDeviceState, ManualBaseCaptureError>,
    ) -> Option<Result<NativeDeviceState, ManualBaseCaptureError>> {
        match (result, self.original_binding, self.source) {
            (Ok(state), Some(binding), Some(source)) => {
                let manual_flush = self.manual_point.zip(self.flushed_normalized).map(
                    |((id, before_fingerprint), flushed_normalized)| {
                        state_approval::ManualFlushObservation {
                            id,
                            flushed_normalized,
                            before_fingerprint,
                            after_fingerprint: state_approval::state_fingerprint(&state),
                        }
                    },
                );
                self.phase = Phase::Approve(CompletedManualBase {
                    binding,
                    source,
                    state,
                    manual_flush,
                });
                None
            }
            (result, _, _) => {
                self.phase = Phase::Finished;
                Some(result)
            }
        }
    }
}
