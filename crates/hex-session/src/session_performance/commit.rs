//! Atomic prepare-before-commit execution for a finished Session performance
//! capture.

use super::binding::SessionPerformanceError;
use super::capture::SessionPerformanceCapture;
use super::projection::derive_commands;
use crate::{Session, SessionError, prepare_with_waveforms};
use hex_project::{ClipId, Created};
use std::sync::Arc;

/// Result of committing a captured Session performance into Arrangement.
#[derive(Debug)]
pub struct SessionPerformanceCommit {
    pub commands_applied: usize,
    pub placed_clips: Vec<ClipId>,
    pub prepared: Option<Arc<hex_engine::PreparedRevision>>,
}

impl Session {
    /// Atomically commit a finished, delivery-confirmed Session performance
    /// capture into Arrangement in one Undo/Redo step with prepare-before-commit.
    ///
    /// Refuses stale/replaced projects, overflowed/cancelled captures, timing
    /// discontinuities, and unsupported/offline sources without mutating the
    /// canonical project or history.
    pub fn commit_session_performance(
        &mut self,
        capture: SessionPerformanceCapture,
        previous: Option<&hex_engine::PreparedRevision>,
    ) -> Result<SessionPerformanceCommit, SessionError> {
        if capture.cancelled {
            return Err(SessionError::Invalid(
                "session performance capture was cancelled",
            ));
        }
        if capture.overflowed {
            return Err(SessionError::Invalid(
                "session performance capture overflowed",
            ));
        }
        if let Some(error) = capture.failure {
            return Err(map_perf_error(error));
        }
        let Some(end_frame) = capture.finished_end_frame else {
            return Err(SessionError::Invalid(
                "session performance capture has not finished",
            ));
        };
        capture
            .binding
            .validate_against(self)
            .map_err(map_perf_error)?;

        let commands =
            derive_commands(self.project(), &capture.binding, &capture.events, end_frame)
                .map_err(map_perf_error)?;
        if commands.is_empty() {
            return Ok(SessionPerformanceCommit {
                commands_applied: 0,
                placed_clips: Vec::new(),
                prepared: None,
            });
        }
        let commands_applied = commands.len();
        let media = self.media_bank();
        let sine_table = self.sine_table();
        let (created, prepared) =
            self.editor
                .execute_many_prepared(commands, |candidate, _results| {
                    prepare_with_waveforms(
                        candidate,
                        &media,
                        Arc::clone(&sine_table),
                        previous.map(|rev| rev.session().as_ref()),
                        &self.audio_transforms,
                        &self.audio_clip_waveforms,
                    )
                    .map(Arc::new)
                    .map_err(SessionError::from)
                })?;
        let placed_clips = created
            .into_iter()
            .filter_map(|item| match item {
                Created::Clip(id) => Some(id),
                _ => None,
            })
            .collect();
        Ok(SessionPerformanceCommit {
            commands_applied,
            placed_clips,
            prepared: Some(prepared),
        })
    }
}

fn map_perf_error(error: SessionPerformanceError) -> SessionError {
    match error {
        SessionPerformanceError::InvalidBinding(msg)
        | SessionPerformanceError::UnsupportedSource(msg) => SessionError::Invalid(msg),
        SessionPerformanceError::StaleObservation => {
            SessionError::Invalid("delivered route transition does not match active output")
        }
        SessionPerformanceError::Overflow => {
            SessionError::Invalid("session performance observation buffer overflowed")
        }
        SessionPerformanceError::Cancelled => {
            SessionError::Invalid("session performance capture was cancelled")
        }
        SessionPerformanceError::NotFinished => {
            SessionError::Invalid("session performance capture has not finished")
        }
        SessionPerformanceError::AlreadyFinished => {
            SessionError::Invalid("session performance capture is already finished")
        }
        SessionPerformanceError::TimingDiscontinuity => {
            SessionError::Invalid("session performance encountered a clock discontinuity")
        }
        SessionPerformanceError::StaleProject => {
            SessionError::Invalid("canonical project changed before session performance commit")
        }
    }
}
