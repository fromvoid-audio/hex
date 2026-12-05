//! Successor replay runs on the original native reader. The control result
//! distinguishes refusal from a completed SDK write whose readback has changed.
use super::*;
use hex_plugin_host::protocol::{FlushDisposition, MAX_EDITOR_FLUSH_PARAMETERS};

#[derive(Clone, Copy)]
pub(super) struct GuardedWrite {
    pub(super) expected_editor_admission: u64,
    pub(super) parameters: Parameters,
    pub(super) previous: Option<NonZeroU64>,
}

impl GuardedWrite {
    fn new(
        expected_editor_admission: u64,
        points: &[(u32, f64)],
        previous: Option<NonZeroU64>,
    ) -> Result<Self, &'static str> {
        // The SDK zero-frame flush accepts at most 64 distinct parameters.
        if points.is_empty() || points.len() > MAX_EDITOR_FLUSH_PARAMETERS {
            return Err("invalid native guarded editor write extent");
        }
        let mut parameters = Parameters::default();
        for &(id, normalized) in points {
            parameters
                .push(ParameterPoint {
                    frame: 0,
                    id,
                    normalized,
                })
                .map_err(|_| "invalid native guarded editor value")?;
        }
        if parameters.as_slice().len() != points.len() {
            return Err("duplicate native guarded editor target");
        }
        Ok(Self {
            expected_editor_admission,
            parameters,
            previous,
        })
    }

    pub(super) fn apply(
        self,
        instance: &mut hex_plugin_host::native::Prepared,
    ) -> Result<NativeWorkerGuardedEditorWriteProgress, Error> {
        use NativeWorkerGuardedEditorWriteProgress as Progress;
        let flushed = instance
            .flush_editor_parameters_on_worker(&self.parameters, self.expected_editor_admission)?;
        match flushed.disposition {
            FlushDisposition::EditorConflict => Ok(Progress::Conflict),
            FlushDisposition::Applied => {
                let matches = self.parameters.as_slice().iter().all(|point| {
                    flushed
                        .as_slice()
                        .iter()
                        .any(|value| value.id == point.id && value.normalized == point.normalized)
                });
                Ok(if matches {
                    Progress::Applied
                } else {
                    Progress::ReadbackChanged
                })
            }
            FlushDisposition::Empty => {
                Err(Error::Protocol("native guarded editor write was empty"))
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeWorkerGuardedEditorWriteProgress {
    Pending,
    /// The exact SDK flush and controller readback accepted all values.
    Applied,
    /// The worker refused the write before changing any parameter.
    Conflict,
    /// The SDK processed the write but the controller returned different values.
    ReadbackChanged,
    /// The original source failed or was revoked. Application is unknown.
    Failed,
}

impl Reply {
    pub(super) fn guarded(result: NativeWorkerGuardedEditorWriteProgress) -> Option<Self> {
        Some(Self {
            guarded_write: Some(result),
            ..Self::default()
        })
    }
}

impl NativeWorker {
    /// Serialize one bounded write on the exact source's existing worker.
    /// Only an applied terminal may subsequently sequence a state capture.
    pub fn begin_guarded_editor_write_on_control(
        &mut self,
        expected_editor_admission: u64,
        points: &[(u32, f64)],
    ) -> Result<NativeWorkerControllerQuery, crate::prepared::NativeControlError> {
        self.begin_guarded_editor_write_after(expected_editor_admission, points, None)
    }

    /// Continue or restore values while the exact processed write owns the
    /// latest host input generation and the helper has no newer editor input.
    pub(crate) fn begin_guarded_editor_write_after(
        &mut self,
        expected_editor_admission: u64,
        points: &[(u32, f64)],
        after: Option<&NativeWorkerControllerQuery>,
    ) -> Result<NativeWorkerControllerQuery, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        let previous = after
            .map(|token| self.guarded_write_ordinal(token))
            .transpose()
            .map_err(NativeControlError::failed)?;
        let write = GuardedWrite::new(expected_editor_admission, points, previous)
            .map_err(NativeControlError::failed)?;
        self.begin_query(Operation::guarded(write))
    }

    /// Only the exact guarded write token consumes its terminal.
    pub fn poll_guarded_editor_write_on_control(
        &mut self,
        request: &NativeWorkerControllerQuery,
    ) -> Result<NativeWorkerGuardedEditorWriteProgress, crate::prepared::NativeControlError> {
        use crate::prepared::NativeControlError;
        use NativeWorkerGuardedEditorWriteProgress as Progress;
        if request.kind != Kind::GuardedWrite {
            return Err(NativeControlError::failed(
                "native controller operation kind differs",
            ));
        }
        match self.poll_reply(request, |reply| reply.guarded_write)? {
            Poll::Pending => Ok(Progress::Pending),
            Poll::Failed => Ok(Progress::Failed),
            Poll::Ready(reply) => reply.ok_or_else(|| {
                NativeControlError::failed("native guarded editor write terminal differs")
            }),
        }
    }

    pub(crate) fn guarded_write_ordinal(
        &self,
        request: &NativeWorkerControllerQuery,
    ) -> Result<NonZeroU64, &'static str> {
        if request.binding != self.binding
            || request.source.as_ptr() != Arc::as_ptr(&self.reaper.completed)
        {
            return Err("native guarded editor write source differs");
        }
        request
            .parameter_ordinal
            .ok_or("native controller operation kind differs")
    }
}
