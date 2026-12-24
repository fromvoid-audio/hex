//! Worker-side parameter-change `Work`/`Slot` execution and `State` advancement.
use super::*;

impl Work {
    pub(in super::super) fn has_hold(&self) -> bool {
        self.holds.iter().any(Option::is_some)
    }

    pub(in super::super) fn has_result(&self) -> bool {
        self.result.is_some()
    }

    #[cfg(test)]
    pub(in super::super) fn set_flushed_for_test(&mut self) {
        self.result = Some(Terminal::Flushed);
    }
}
impl Slot {
    pub(in super::super) fn pending(&self) -> bool {
        self.phase != Phase::Idle
    }

    pub(in super::super) fn next_ordinal(&self) -> Result<std::num::NonZeroU64, &'static str> {
        self.ordinal
            .checked_add(1)
            .and_then(std::num::NonZeroU64::new)
            .ok_or("native parameter input ordinal exhausted")
    }

    pub(in super::super) fn supersede_with_guarded_write(&mut self, ordinal: std::num::NonZeroU64) {
        self.ordinal = ordinal.get();
        self.last_processed = None;
        self.last_idle_flush = None;
    }

    pub(in super::super) fn record_guarded_write(
        &mut self,
        ordinal: NonZeroU64,
        readback_matches: bool,
    ) {
        self.last_guarded_write = Some((ordinal, readback_matches));
    }

    pub(in super::super) fn guarded_write_readback(&self, ordinal: NonZeroU64) -> Option<bool> {
        let (written, matches) = self.last_guarded_write?;
        (self.phase == Phase::Idle && self.ordinal == ordinal.get() && ordinal == written)
            .then_some(matches)
    }

    pub(in super::super) fn guarded_write_is_current(&self, ordinal: NonZeroU64) -> bool {
        self.guarded_write_readback(ordinal) == Some(true)
    }

    pub(in super::super) fn processed_ordinal(&self) -> Option<u64> {
        (self.phase == Phase::Idle && self.last_processed == Some(self.ordinal))
            .then_some(self.ordinal)
    }

    pub(in super::super) fn processed_parameter(&self) -> Option<(u64, u32, u64)> {
        self.processed_ordinal()
            .map(|ordinal| (ordinal, self.point.id, self.point.normalized.to_bits()))
    }

    pub(in super::super) fn is_processed(&self, request: &NativeWorkerParameterChange) -> bool {
        request.pcm_delivery
            && self.processed_ordinal() == Some(request.ordinal)
            && self.point.id == request.parameter
    }

    pub(in super::super) fn idle_flushed_parameter(&self) -> Option<(u64, u32, u64)> {
        (self.phase == Phase::Idle && self.last_idle_flush == Some(self.ordinal)).then_some((
            self.ordinal,
            self.point.id,
            self.point.normalized.to_bits(),
        ))
    }

    pub(in super::super) fn is_idle_flushed(&self, request: &NativeWorkerParameterChange) -> bool {
        !request.pcm_delivery
            && self
                .idle_flushed_parameter()
                .is_some_and(|(ordinal, id, _)| {
                    ordinal == request.ordinal && id == request.parameter
                })
    }

    pub(super) fn matches(&self, request: &NativeWorkerParameterChange) -> bool {
        self.phase != Phase::Idle && self.ordinal == request.ordinal
    }
}
pub(super) fn merge_parameter_input(
    authored: &Parameters,
    point: ParameterPoint,
    parameter_capacity: usize,
) -> Result<Option<Parameters>, Fault> {
    if parameter_capacity == 0
        || authored.as_slice().len() == hex_plugin_host::transport::MAX_AUTHORED_POINTS
        || authored
            .as_slice()
            .iter()
            .any(|existing| existing.id == point.id)
    {
        return Ok(None);
    }
    let mut merged = Parameters::default();
    merged.push(point)?;
    for existing in authored.as_slice() {
        merged.push_authored(*existing)?;
    }
    Ok(Some(merged))
}
fn without_parameters(
    points: &Parameters,
    mut held: impl FnMut(u32) -> bool,
) -> Result<Parameters, Fault> {
    let mut filtered = Parameters::default();
    for point in points.as_slice().iter().filter(|point| !held(point.id)) {
        filtered.push_authored(*point)?;
    }
    Ok(filtered)
}

impl State {
    /// Serialized with PCM on the native worker, or called by joining control
    /// after its actual terminal. Idle points use the same exact mailbox/token
    /// and never enter a PCM block. No mailbox guard spans native I/O.
    pub(in super::super) fn advance_idle_parameter_change(
        &mut self,
        signal: &Signal,
    ) -> Result<(), hex_plugin_host::Error> {
        use hex_plugin_host::Error;
        if self.parameter_change.ordinal.is_some()
            || !signal.parameter_change_requested.load(Acquire)
        {
            return Ok(());
        }
        let (ordinal, point) = {
            let mut mailbox = match signal.capture.try_lock() {
                Ok(slot) => slot,
                Err(TryLockError::WouldBlock) => return Ok(()),
                Err(TryLockError::Poisoned(_)) => {
                    return Err(Error::Protocol("native parameter mailbox failed"));
                }
            };
            let slot = &mut mailbox.parameter_change;
            if slot.phase != Phase::Queued || slot.intent != Intent::Idle {
                return Ok(());
            }
            slot.phase = Phase::InFlight;
            signal.parameter_change_requested.store(false, Release);
            signal.idle_parameter_change_requested.store(false, Release);
            (slot.ordinal, slot.point)
        };
        let Some(Processor::Native(instance)) = self.processor.as_mut() else {
            return Err(Error::Protocol("native parameter source missing"));
        };
        let mut points = Parameters::default();
        points
            .push(point)
            .map_err(|_| Error::Protocol("invalid native parameter input"))?;
        instance.flush_idle_parameters_on_worker(&points)?;
        self.parameter_change.ordinal = Some(ordinal);
        self.parameter_change.result = Some(Terminal::Flushed);
        Ok(())
    }
    pub(in super::super) fn stage_parameter_change(
        &mut self,
        signal: &Signal,
        block: &mut Block,
        parameter_capacity: usize,
        authored: bool,
        manual_origin_available: bool,
        dense_id: Option<u32>,
    ) -> Result<Option<ParameterPoint>, Fault> {
        let work = &mut self.parameter_change;
        let pending = work.ordinal.is_none() && signal.parameter_change_requested.load(Acquire);
        if !pending && (!authored || !work.has_hold()) {
            return Ok(None);
        }
        let original = block.parameters;
        if authored && work.has_hold() {
            block.parameters = without_parameters(&original, |id| {
                work.holds.iter().flatten().any(|h| h.id == id)
            })?;
        }
        if !pending {
            return Ok(None);
        }
        let mut mailbox = match signal.capture.try_lock() {
            Ok(slot) => slot,
            Err(TryLockError::WouldBlock) => return Ok(None),
            Err(TryLockError::Poisoned(_)) => return Err(Fault::Protocol),
        };
        let slot = &mut mailbox.parameter_change;
        // Withdrawal may win after the worker's atomic observation and before
        // this lock. It must not become a source fault or a late mutation.
        if slot.phase != Phase::Queued || slot.intent == Intent::Idle {
            return Ok(None);
        }
        // Preserve queued custody through compensated pre-roll. Existing held
        // masking still applies, but an observed operation may only consume a
        // quantum whose exact first input sample has an Arrangement origin.
        if slot.require_arrangement_origin && !manual_origin_available {
            return Ok(None);
        }
        let (ordinal, point, intent) = (slot.ordinal, slot.point, slot.intent);
        work.ordinal = Some(ordinal);
        slot.phase = Phase::InFlight;
        signal.parameter_change_requested.store(false, Release);
        drop(mailbox);

        let current = work
            .holds
            .iter()
            .position(|slot| slot.is_some_and(|h| h.id == point.id));
        let owns = |ordinal| {
            current
                .and_then(|i| work.holds[i])
                .is_some_and(|h| h.ordinal == ordinal)
        };
        let start = match intent {
            Intent::Point if current.is_none() => None,
            Intent::Hold
                if current.is_none()
                    && matches!(&self.processor, Some(Processor::Native(instance))
                    if instance.has_armed_authored_parameter(point.id)) =>
            {
                let Some(index) = work.holds.iter().position(Option::is_none) else {
                    work.result = Some(Terminal::Refused);
                    return Ok(None);
                };
                Some(index)
            }
            Intent::Update(lease) | Intent::RestoreAndRelease(lease) if owns(lease) => None,
            Intent::Release(lease) if owns(lease) => {
                work.holds[current.ok_or(Fault::Protocol)?] = None;
                work.releasing = Some(point.id);
                work.input = Some((block.sequence, block.first_frame));
                block.parameters = without_parameters(&original, |id| {
                    work.holds.iter().flatten().any(|h| h.id == id)
                })?;
                return Ok(None);
            }
            _ => {
                work.result = Some(Terminal::Refused);
                return Ok(None);
            }
        };

        if dense_id == Some(point.id) {
            work.result = Some(Terminal::Refused);
            return Ok(None);
        }
        let parameters = match start {
            Some(_) => without_parameters(&block.parameters, |id| id == point.id)?,
            None => block.parameters,
        };
        // Removed points were counted by this physical callback. Reclaim those
        // slots only after admitting the exact hold and accepting the new point.
        let capacity = parameter_capacity + original.as_slice().len() - parameters.as_slice().len();
        let Some(merged) = merge_parameter_input(&parameters, point, capacity)? else {
            work.result = Some(Terminal::Refused);
            return Ok(None);
        };
        if let Some(index) = start {
            work.holds[index] = Some(Hold {
                ordinal,
                id: point.id,
            });
        }
        if matches!(intent, Intent::RestoreAndRelease(_)) {
            // Do not lose the hold if the restored point could not fit.
            // The exact reply yields Released, not a recordable point.
            work.holds[current.ok_or(Fault::Protocol)?] = None;
            work.releasing = Some(point.id);
        }
        block.parameters = merged;
        work.point = point;
        work.input = Some((block.sequence, block.first_frame));
        Ok(Some(point))
    }
    pub(in super::super) fn complete_parameter_change(
        &mut self,
        reply: &Block,
    ) -> Result<Option<ManualParameterInput>, Fault> {
        let work = &mut self.parameter_change;
        let Some((sequence, first_frame)) = work.input.take() else {
            return Ok(None);
        };
        if sequence != reply.sequence || first_frame != reply.first_frame {
            return Err(Fault::Protocol);
        }
        let operation = work
            .ordinal
            .and_then(std::num::NonZeroU64::new)
            .ok_or(Fault::Protocol)?;
        if let Some(parameter) = work.releasing {
            work.result = Some(Terminal::Released {
                sequence,
                first_frame,
            });
            return Ok(Some(ManualParameterInput {
                operation,
                action: ManualParameterAction::Release { parameter },
            }));
        }
        let point = work.point;
        work.result = Some(Terminal::Processed(ProcessedParameterChange {
            point,
            sequence,
            first_frame,
        }));
        Ok(Some(ManualParameterInput {
            operation,
            action: ManualParameterAction::Point(point),
        }))
    }

    pub(in super::super) fn publish_parameter_change(
        &mut self,
        signal: &Signal,
    ) -> Result<(), Fault> {
        let Some(result) = self.parameter_change.result else {
            return Ok(());
        };
        let mut mailbox = match signal.capture.try_lock() {
            Ok(slot) => slot,
            Err(TryLockError::WouldBlock) => return Ok(()),
            Err(TryLockError::Poisoned(_)) => return Err(Fault::Protocol),
        };
        let slot = &mut mailbox.parameter_change;
        if Some(slot.ordinal) != self.parameter_change.ordinal || slot.phase != Phase::InFlight {
            return Err(Fault::Protocol);
        }
        slot.result = Some(result);
        slot.phase = Phase::Complete;
        self.parameter_change = Work {
            holds: self.parameter_change.holds,
            ..Work::default()
        };
        Ok(())
    }
}
