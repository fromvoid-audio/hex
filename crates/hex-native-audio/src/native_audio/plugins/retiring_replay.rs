//! Resolve one available retiring receipt against its original successor.
mod replay_capture;
use super::*;
use hex_audio::{
    plugin_effects::ManualBaseCaptureError,
    plugin_worker::{
        ControllerRequest, NativeWorkerCaptureProgress, NativeWorkerControllerProgress,
        NativeWorkerControllerQuery, NativeWorkerGuardedCaptureProgress,
        NativeWorkerGuardedEditorWriteProgress, NativeWorkerStateAfterGuardedWrite,
    },
    prepared::{
        AppliedAudioSource, NativeControlError, NativeParameterContinuationCapture,
        NativeParameterContinuationRequest, NativeProcessorIdentity, PublicationControl,
    },
};
use hex_engine::playback::Playback;
use hex_session::service::{
    PluginParameterCapture, RequestCancellation, ResidentRuntimeLoop, RetiringEditorBatch,
    RetiringEditorReplayCompletion, RetiringEditorReplayDisposition, RetiringEditorReplayMode,
};
use replay_capture::{admit, capture, guarded_terminal, stopped_on_replay_source};
use std::{
    sync::atomic::Ordering::Acquire,
    time::{Duration, Instant},
};

pub(in crate::native_audio) struct ReplayCapture {
    pub(super) binding: Binding,
    pub(super) publication: AudioSourceContext,
    pub(super) identity: NativeProcessorIdentity,
    source: AppliedAudioSource,
    transport_epoch: u64,
    playing: bool,
    // An isolated capture cannot use the active worker's guarded-write fact.
    // Its exact producer hold remains owned through callback confirmation.
    fact: Option<NativeWorkerStateAfterGuardedWrite>,
    before: NativeDeviceState,
    after: NativeDeviceState,
}

pub(super) struct ReplayRestore {
    source: AppliedAudioSource,
    transport_epoch: u64,
    playing: bool,
    binding: Binding,
    written: NativeWorkerControllerQuery,
    values: Vec<(u32, f64)>,
    before: NativeDeviceState,
}

impl ReplayRestore {
    fn restore(self, control: Option<&mut PublicationControl>) -> Result<(), String> {
        let control = control
            .filter(|control| {
                control.status.native_parameter_source(self.playing)
                    == Some((self.source, self.transport_epoch))
            })
            .ok_or("vst3 replay recovery lost its original output or transport")?;
        let token = admit(control, None, |control| {
            control.begin_native_source_guarded_editor_write_after_on_control(
                self.binding,
                0,
                &self.written,
                &self.values,
            )
        })?;
        use NativeWorkerGuardedEditorWriteProgress as Progress;
        match guarded_terminal(control, self.binding, &token)? {
            Progress::Applied => {}
            Progress::Conflict => {
                return Err("vst3 replay recovery encountered a newer editor edit".into());
            }
            _ => return Err("vst3 replay recovery could not restore the controller values".into()),
        }
        if !capture(control, self.binding, None)?.processing_eq(&self.before) {
            return Err("vst3 replay recovery could not confirm the original opaque state".into());
        }
        Ok(())
    }
}

impl ReplayCapture {
    pub(super) fn matches_candidate(
        &self,
        control: &PublicationControl,
        state: &NativeDeviceState,
    ) -> bool {
        self.source_matches(control)
            && state.shares_payload_storage_with(&self.after)
            && *state == self.after
    }

    fn source_matches(&self, control: &PublicationControl) -> bool {
        control.status.native_parameter_source(self.playing)
            == Some((self.source, self.transport_epoch))
    }

    pub(super) fn isolated_source(
        &self,
        successor: AudioSourceContext,
    ) -> Option<(AppliedAudioSource, u64, bool)> {
        (self.fact.is_none() && self.publication == successor).then_some((
            self.source,
            self.transport_epoch,
            self.playing,
        ))
    }

    pub(super) fn retain_isolated_states(
        &self,
        successor: AudioSourceContext,
        playback: &mut Playback,
    ) -> Result<bool, String> {
        if !self
            .isolated_source(successor)
            .is_some_and(|(_, _, playing)| playing)
        {
            return Ok(false);
        }
        if playback.has_foreign_continuation_states() {
            if !playback.foreign_continuation_states_match_on_control(
                self.identity,
                self.binding,
                &self.before,
                &self.after,
            ) {
                return Err("vst3 isolated replay continuation states differ".into());
            }
        } else {
            playback
                .retain_foreign_continuation_states_on_control(
                    self.identity,
                    self.binding,
                    self.before.clone(),
                    self.after.clone(),
                )
                .map_err(|error| error.to_string())?;
        }
        Ok(true)
    }

    pub(super) fn publication_request<'a>(
        &'a self,
        control: Option<&PublicationControl>,
        desired: Option<&CanonicalAudioSourceSnapshot>,
        successor: AudioSourceContext,
        playback: &Playback,
    ) -> Result<Option<NativeParameterContinuationRequest<'a>>, String> {
        if successor != self.publication {
            return Err("vst3 replay publication context changed".into());
        }
        let control = control.ok_or("vst3 replay publication output is unavailable")?;
        if desired.is_none_or(|desired| desired.context() != self.source.context)
            || !self.source_matches(control)
            || !playback.has_foreign_binding_on_control(
                self.identity.owner(),
                self.identity.device_id(),
                self.binding,
            )
        {
            return Err("vst3 replay publication source changed".into());
        }
        let Some(fact) = &self.fact else {
            let matching = playback.foreign_nodes_on_control().any(|node| {
                node.owner == self.identity.owner()
                    && node.device_id == self.identity.device_id()
                    && node
                        .foreign_processor()
                        .is_some_and(|processor| processor.binding() == Some(self.binding))
                    && node.configuration.as_deref().is_some_and(|state| {
                        state.shares_payload_storage_with(&self.after) && *state == self.after
                    })
            });
            return if matching {
                Ok(None)
            } else {
                Err("vst3 isolated replay candidate state differs".into())
            };
        };
        Ok(Some(NativeParameterContinuationRequest {
            source: self.source,
            transport_epoch: self.transport_epoch,
            playing: self.playing,
            successor,
            identity: self.identity,
            binding: self.binding,
            previous_state: &self.before,
            capture: NativeParameterContinuationCapture::Guarded {
                fact,
                state: &self.after,
            },
        }))
    }
}

impl Plugins {
    pub(in crate::native_audio) fn retain_isolated_replay_states(
        &self,
        successor: AudioSourceContext,
        playback: &mut Playback,
    ) -> Result<bool, String> {
        self.retiring_replay_capture
            .as_ref()
            .map_or(Ok(false), |replay| {
                replay.retain_isolated_states(successor, playback)
            })
    }

    fn replay_index(&self) -> Option<usize> {
        if self.restore.is_some() || self.replay_editor_hold.is_some() {
            return None;
        }
        self.sources.iter().position(|source| {
            source
                .editor_retirement
                .batch
                .as_ref()
                .is_some_and(|pending| !pending.replay_attempted)
        })
    }

    pub(in crate::native_audio) fn retiring_editor_replay_ready(&self) -> bool {
        self.replay_index().is_some()
    }

    pub(in crate::native_audio) fn begin_retiring_replay_renewal(
        &mut self,
        control: &PublicationControl,
        context: AudioSourceContext,
    ) -> bool {
        let Some(index) = self.replay_index() else {
            return false;
        };
        let Ok(successor) = self.retiring_successor(index) else {
            return false;
        };
        if successor.context != context
            || control
                .status
                .native_parameter_source(false)
                .is_none_or(|(source, _)| {
                    source.context != context || source.output_identity != successor.binding.root
                })
            || control
                .native_source_endpoint_status(successor.binding)
                .is_none_or(|(_, live)| live)
        {
            return false;
        }
        let Some(pending) = self.sources[index].editor_retirement.batch.as_mut() else {
            return false;
        };
        if pending.renewal_attempted
            || pending.offer.successor != successor.binding
            || pending.offer.successor_context != context
        {
            return false;
        }
        pending.renewal_attempted = true;
        true
    }

    pub(in crate::native_audio) fn next_retiring_editor_replay(
        &mut self,
    ) -> Option<RetiringEditorBatch> {
        let index = self.replay_index()?;
        let pending = self.sources[index].editor_retirement.batch.as_mut()?;
        pending.replay_attempted = true;
        Some(pending.offer.clone())
    }

    pub(in crate::native_audio) fn finish_retiring_editor_replay(
        &mut self,
        mut control: Option<&mut PublicationControl>,
        batch: &RetiringEditorBatch,
        disposition: RetiringEditorReplayDisposition,
    ) -> Result<RetiringEditorReplayCompletion, String> {
        self.retiring_replay_capture = None;
        let retry_stopped = std::mem::take(&mut self.retiring_replay_stopped)
            && matches!(disposition, RetiringEditorReplayDisposition::Refused);
        let restore = self.retiring_replay_restore.take();
        let (accepted, recovery) = match disposition {
            RetiringEditorReplayDisposition::Refused => (
                false,
                restore.map_or(Ok(()), |restore| restore.restore(control.as_deref_mut())),
            ),
            RetiringEditorReplayDisposition::Confirmed { receipt_accepted } => {
                (receipt_accepted, Ok(()))
            }
        };
        self.release_replay_editor_hold(control);
        if !accepted
            && let Some(source) = self
                .sources
                .iter_mut()
                .find(|source| source.binding == batch.source)
            && let Some(pending) = source
                .editor_retirement
                .batch
                .as_mut()
                .filter(|pending| pending.replay_attempted && pending.offer == *batch)
        {
            if retry_stopped && recovery.is_ok() && !pending.stopped_retry_attempted {
                pending.stopped_retry_attempted = true;
                pending.replay_attempted = false;
                return Ok(RetiringEditorReplayCompletion::RetryStopped);
            }
            if recovery.is_err() {
                pending.successor_unconfirmed = true;
            }
            source.editor_retirement.report_unresolved();
        }
        recovery.map(|()| RetiringEditorReplayCompletion::Finished)
    }

    /// The publisher has confirmed this candidate's callback fence refusal.
    /// A stopped, still-canonical source can accept a fresh isolated capture.
    pub(in crate::native_audio) fn observe_retiring_replay_stop_rejection(
        &mut self,
        control: &PublicationControl,
        publication: AudioSourceContext,
        previous: ResidentRuntimeLoop,
    ) -> bool {
        let Some(replay) = self.retiring_replay_capture.as_ref() else {
            return false;
        };
        if replay.publication != publication
            || replay.fact.is_some()
            || previous.output_identity != replay.source.output_identity
            || previous.audio_revision != replay.source.audio_revision
            || previous.source_context != Some(replay.source.context)
            || !stopped_on_replay_source(
                control,
                replay.source,
                replay.transport_epoch,
                replay.playing,
            )
        {
            return false;
        }
        self.retiring_replay_stopped = true;
        true
    }

    pub(super) fn replay_state_is_unconfirmed(&self, binding: Binding) -> bool {
        self.sources.iter().any(|source| {
            source
                .editor_retirement
                .batch
                .as_ref()
                .is_some_and(|pending| {
                    let successor = pending.offer.successor;
                    // Stopped renewal preserves the same helper and graph identity.
                    pending.successor_unconfirmed
                        && successor.root == binding.root
                        && successor.graph == binding.graph
                        && successor.instance == binding.instance
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::replay_capture::{RecoveryPage, recovery_values_with_pages};

    #[test]
    fn recovery_values_reads_multiple_pages_without_revision_pinning_and_validates_descriptor_invariants()
     {
        let sig = [0xAA; 32];
        let mut queried_offsets = Vec::new();
        let resolved = recovery_values_with_pages(&[(103, 0.9), (100, 0.1)], |first| {
            queried_offsets.push(first);
            match first {
                0 => Ok(RecoveryPage {
                    first: 0,
                    total: 4,
                    descriptor_signature: sig,
                    page_len: 2,
                    editable_values: vec![(100, 0.25)],
                }),
                2 => Ok(RecoveryPage {
                    first: 2,
                    total: 4,
                    descriptor_signature: sig,
                    page_len: 2,
                    editable_values: vec![(102, 0.5), (103, 0.75)],
                }),
                other => panic!("unexpected offset {other}"),
            }
        })
        .unwrap();
        assert_eq!(queried_offsets, vec![0, 2]);
        assert_eq!(resolved, vec![(103, 0.75), (100, 0.25)]);

        // Changing descriptor_signature across pages must still refuse.
        let sig_changed = recovery_values_with_pages(&[(103, 0.9)], |first| match first {
            0 => Ok(RecoveryPage {
                first: 0,
                total: 4,
                descriptor_signature: sig,
                page_len: 2,
                editable_values: vec![(100, 0.25)],
            }),
            _ => Ok(RecoveryPage {
                first: 2,
                total: 4,
                descriptor_signature: [0xBB; 32],
                page_len: 2,
                editable_values: vec![(103, 0.75)],
            }),
        });
        assert!(sig_changed.is_err());

        // Changing total across pages must still refuse.
        let total_changed = recovery_values_with_pages(&[(103, 0.9)], |first| match first {
            0 => Ok(RecoveryPage {
                first: 0,
                total: 4,
                descriptor_signature: sig,
                page_len: 2,
                editable_values: vec![(100, 0.25)],
            }),
            _ => Ok(RecoveryPage {
                first: 2,
                total: 5,
                descriptor_signature: sig,
                page_len: 2,
                editable_values: vec![(103, 0.75)],
            }),
        });
        assert!(total_changed.is_err());

        // Mismatched page.first must refuse.
        let first_mismatch = recovery_values_with_pages(&[(103, 0.9)], |_| {
            Ok(RecoveryPage {
                first: 1,
                total: 4,
                descriptor_signature: sig,
                page_len: 2,
                editable_values: vec![(103, 0.75)],
            })
        });
        assert!(first_mismatch.is_err());
    }
}
