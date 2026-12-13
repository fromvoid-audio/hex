//! Physical runtime/anchor split. It grants no native publication or cost
//! completeness by itself. Hosts must retain exact covering anchors and their
//! own actual catalog/resource custody until every report is consumed.
use super::*;
mod anchors;
mod playback;
pub use playback::{AudioCandidateRuntimeStatus, StreamPlayback};

pub struct AudioCandidateSplitRefusal {
    pub reason: AudioStorageError,
    pub owner: AudioCandidateOwner,
}
/// The original preparation wrapper/bank/token stays intact in control custody.
pub struct AudioCandidateAnchors {
    pub(super) owner: AudioCandidateOwner,
}
struct ClaimedState {
    identity: AudioCandidateIdentity,
    source_context: Option<crate::AudioSourceContext>,
    runtime: Option<Box<RuntimeOwner>>,
    groups: Vec<Group>,
    journal: Vec<groups::TransferRow>,
    phase: ClaimedPhase,
    first_panic: Option<Box<dyn Any + Send>>,
    owned_runtime_bytes: Option<usize>,
}
impl ClaimedState {
    fn wrapper_storage_bytes(&self) -> usize {
        let Self {
            identity: _,
            source_context: _,
            runtime: _,
            groups: _,
            journal: _,
            phase: _,
            first_panic: _,
            owned_runtime_bytes: _,
        } = self;
        // Existing Runtime/Vec allocations move unchanged from the constructor;
        // only this wrapper is a new allocation at the split frontier.
        std::mem::size_of::<Self>()
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClaimedPhase {
    Current,
    Retired,
    Pending,
    Disposed,
    Failed,
}
/// No raw Playback/Arc, mutable-root, Clone or legacy reconstruction escape.
/// Its exact nested Runtime Box and group/journal backings come from the same
/// original constructor; a split never reruns the compiler or adopts a runtime.
pub struct ClaimedAudioCandidateRuntime {
    inner: Box<ClaimedState>,
}
/// A borrow of both actual halves, never a detached scalar capability. Native
/// hosts must retain these exact anchors before transferring their runtime.
pub struct AudioCandidateConstructorClaims<'a> {
    anchors: &'a AudioCandidateAnchors,
    runtime: &'a ClaimedAudioCandidateRuntime,
}
impl AudioCandidateConstructorClaims<'_> {
    pub fn identity(&self) -> AudioCandidateIdentity {
        self.runtime.identity()
    }
    pub fn summary(&self) -> Option<AudioCandidateConstructorSummary> {
        self.anchors.owner.inner.constructor_data
    }
}
#[derive(Clone, Copy)]
pub(crate) enum CandidateHandoff<'a> {
    Ordinary,
    ApprovedInsert,
    Tempo(
        &'a crate::session_playback::PreparedTempoAnchor,
        crate::session_playback::ClaimedTempoPair,
    ),
}

pub(super) fn reserved_state_bytes() -> usize {
    std::mem::size_of::<ClaimedState>()
}
impl ClaimedAudioCandidateRuntime {
    pub fn source_context(&self) -> Option<crate::AudioSourceContext> {
        self.inner.source_context
    }

    /// Non-default fixture pressure on the real transfer preflight allowance.
    /// This changes no owner/location/activity flag and exposes no runtime.
    #[cfg(any(test, feature = "instrument-test-support"))]
    pub fn test_set_owned_runtime_reservation(&mut self, bytes: usize) -> Option<usize> {
        self.inner.owned_runtime_bytes.replace(bytes)
    }
    #[cfg(any(test, feature = "instrument-test-support"))]
    pub fn test_track_boxes(
        &self,
        id: hex_project::TrackId,
    ) -> Option<(Option<usize>, Option<usize>)> {
        self.inner.runtime.as_ref()?.playback.test_track_boxes(id)
    }
    #[cfg(any(test, feature = "instrument-test-support"))]
    pub fn test_tail_boxes(
        &self,
        id: hex_project::TrackId,
    ) -> Option<(Option<usize>, Option<usize>)> {
        self.inner.runtime.as_ref()?.playback.test_tail_boxes(id)
    }
    #[cfg(any(test, feature = "instrument-test-support"))]
    pub fn test_tail_activity(&self, id: hex_project::TrackId) -> Option<(bool, bool)> {
        self.inner.runtime.as_ref()?.playback.test_tail_activity(id)
    }
    pub fn identity(&self) -> AudioCandidateIdentity {
        self.inner.identity
    }
    #[cfg(any(test, feature = "instrument-test-support"))]
    pub fn test_prepared_strong_count(&self) -> Option<usize> {
        self.inner
            .runtime
            .as_ref()?
            .playback
            .prepared_revision()
            .map(std::sync::Arc::strong_count)
    }
    #[cfg(any(test, feature = "instrument-test-support"))]
    pub fn test_runtime_address(&self) -> Option<usize> {
        self.inner
            .runtime
            .as_ref()
            .map(|r| r.as_ref() as *const RuntimeOwner as usize)
    }
    pub fn sample_rate(&self) -> Option<u32> {
        self.inner
            .runtime
            .as_ref()
            .map(|r| r.playback.sample_rate())
    }
    /// Actual CURRENT sampler transport and activation, including epoch zero
    /// before its first keyboard input. No source or runtime owner is exposed.
    pub fn current_sampler_edit_status(&self) -> Option<(AudioCandidateRuntimeStatus, u64)> {
        let status = self.status()?;
        let runtime = self.inner.runtime.as_ref()?;
        runtime.sampler_sources.as_ref()?;
        Some((
            status,
            runtime
                .playback
                .current_sampler_keyboard_epoch()
                .unwrap_or(0),
        ))
    }
    /// Actual runtime activation scalar, independent of a newer mailbox binding.
    pub fn current_sampler_keyboard_epoch(&self) -> Option<u64> {
        let runtime = self.inner.runtime.as_ref()?;
        runtime.sampler_sources.as_ref()?;
        runtime.playback.current_sampler_keyboard_epoch()
    }
    pub fn current_sampler_keyboard_rejected_epoch(&self) -> Option<u64> {
        let runtime = self.inner.runtime.as_ref()?;
        runtime.sampler_sources.as_ref()?;
        runtime.playback.current_sampler_keyboard_rejected_epoch()
    }
    /// Scalar input only; the current runtime retains its exact constructor bank.
    pub fn apply_current_sampler_keyboard(
        &mut self,
        frame: Option<crate::live_keyboard_runtime::CurrentSamplerKeyboardFrame>,
    ) -> Result<bool, crate::Invalid> {
        if self.inner.phase != ClaimedPhase::Current {
            return Err(crate::Invalid("sampler runtime is not current"));
        }
        let runtime = self
            .inner
            .runtime
            .as_mut()
            .ok_or(crate::Invalid("sampler runtime unavailable"))?;
        if runtime.sampler_sources.is_none() {
            return Ok(false);
        }
        runtime.playback.apply_current_sampler_keyboard(frame)?;
        Ok(true)
    }
    /// Priority output Stop with the host's exact scalar clock. Ordinary playback may retain
    /// only its matching output-bound input; legacy native CURRENT keeps terminal Stop.
    pub fn apply_priority_stop(
        &mut self,
        clock: &crate::live_keyboard_runtime::KeyboardActivationClock,
    ) -> Result<(), crate::PlaybackActionError> {
        if self.inner.phase != ClaimedPhase::Current {
            return Err(crate::PlaybackActionError::SessionNotPrepared);
        }
        let runtime = self
            .inner
            .runtime
            .as_mut()
            .ok_or(crate::PlaybackActionError::SessionNotPrepared)?;
        if runtime.sampler_sources.is_some() {
            runtime.apply_action(crate::PlaybackAction::Transport(
                crate::PlaybackCommand::Stop,
            ))
        } else {
            runtime.playback.apply_priority_stop(clock);
            Ok(())
        }
    }
    pub fn apply_action(
        &mut self,
        action: crate::PlaybackAction,
    ) -> Result<(), crate::PlaybackActionError> {
        if self.inner.phase != ClaimedPhase::Current {
            return Err(crate::PlaybackActionError::SessionNotPrepared);
        }
        self.inner
            .runtime
            .as_mut()
            .ok_or(crate::PlaybackActionError::SessionNotPrepared)?
            .apply_action(action)
    }
    /// `apply_action` with the transport declick of
    /// `Playback::try_apply_declicked_action`.
    pub fn apply_declicked_action(
        &mut self,
        action: crate::PlaybackAction,
    ) -> Result<(), crate::PlaybackActionError> {
        self.current_owner()?.apply_declicked_action(action)
    }
    /// The Pause/Stop whose fade is in progress, if any.
    pub fn pending_transport_fade(&self) -> Option<crate::PlaybackAction> {
        self.inner
            .runtime
            .as_ref()
            .and_then(|runtime| runtime.playback.pending_transport_fade())
    }
    /// `Playback::finish_transport_fade` on the current runtime.
    pub fn finish_transport_fade(&mut self) {
        if let Some(runtime) = self.inner.runtime.as_mut() {
            runtime.playback.finish_transport_fade();
        }
    }
    /// One deferred Pause/Stop refusal recorded at its fade end.
    pub fn take_transport_fade_failure(&mut self) -> Option<crate::PlaybackActionRejection> {
        self.inner
            .runtime
            .as_mut()
            .and_then(|runtime| runtime.playback.take_transport_fade_failure())
    }
    fn current_owner(&mut self) -> Result<&mut RuntimeOwner, crate::PlaybackActionError> {
        self.current_runtime_mut()
            .ok_or(crate::PlaybackActionError::SessionNotPrepared)
    }
    pub fn render(&mut self, output: &mut [crate::Frame]) -> Result<(), crate::Invalid> {
        if self.inner.phase != ClaimedPhase::Current {
            return Err(crate::Invalid("candidate runtime is not current"));
        }
        self.inner
            .runtime
            .as_mut()
            .ok_or(crate::Invalid("candidate runtime unavailable"))?
            .render_with_signal_observers(output, None, None)
    }
    /// Pure exact next-chunk demand. A proposed Play/Pause flag is speculative;
    /// neither transport nor page readiness is committed by this observation.
    pub fn visit_next_stream_chunk(
        &self,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(crate::StreamResourceExtent) -> Result<(), crate::Invalid>,
    ) -> Result<crate::StreamChunkWindow, crate::Invalid> {
        if self.inner.phase != ClaimedPhase::Current {
            return Err(crate::Invalid("candidate runtime is not current"));
        }
        self.inner
            .runtime
            .as_ref()
            .ok_or(crate::Invalid("candidate runtime unavailable"))?
            .playback
            .visit_next_stream_chunk(maximum_frames, playing, visit)
    }
    /// Visit bounded callback demand without changing committed playback state.
    pub fn visit_current_stream_quantum(
        &mut self,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(crate::StreamResourceExtent) -> Result<(), crate::Invalid>,
    ) -> Result<usize, crate::Invalid> {
        if self.inner.phase != ClaimedPhase::Current {
            return Err(crate::Invalid("candidate runtime is not current"));
        }
        self.inner
            .runtime
            .as_mut()
            .ok_or(crate::Invalid("candidate runtime unavailable"))?
            .playback
            .visit_current_stream_quantum(maximum_frames, playing, false, visit)
    }
    /// Visit at most 256 frames at a checked offset from the current clock.
    /// This speculative observation does not commit playback state.
    pub fn visit_current_stream_quantum_at(
        &mut self,
        start_offset: u64,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(crate::StreamResourceExtent) -> Result<(), crate::Invalid>,
    ) -> Result<usize, crate::playback::StreamQuantumProjectionError> {
        if self.inner.phase != ClaimedPhase::Current {
            return Err(crate::playback::StreamQuantumProjectionError::Projection(
                crate::Invalid("candidate runtime is not current"),
            ));
        }
        self.inner
            .runtime
            .as_mut()
            .ok_or(crate::playback::StreamQuantumProjectionError::Projection(
                crate::Invalid("candidate runtime unavailable"),
            ))?
            .playback
            .visit_current_stream_quantum_at(start_offset, maximum_frames, playing, false, visit)
    }
    /// Runs the real handoff's pure preflight against the actual predecessor.
    /// Scratch planning may change; committed owners/history/routes do not.
    pub fn preview_stream_handoff(
        &mut self,
        previous: &mut Self,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(crate::StreamResourceExtent) -> Result<(), crate::Invalid>,
    ) -> Result<crate::StreamChunkWindow, crate::PlaybackHandoffError> {
        self.preview_stream_handoff_with_report(previous, maximum_frames, playing, visit)
            .map(|(window, _)| window)
    }
    /// Preview the same claimed handoff and its running-audio classification.
    /// The report is observational and does not grant publication authority.
    pub fn preview_stream_handoff_with_report(
        &mut self,
        previous: &mut Self,
        maximum_frames: usize,
        playing: Option<bool>,
        visit: &mut impl FnMut(crate::StreamResourceExtent) -> Result<(), crate::Invalid>,
    ) -> Result<(crate::StreamChunkWindow, crate::SessionHandoffReport), crate::PlaybackHandoffError>
    {
        let invalid =
            || crate::PlaybackHandoffError::Session(crate::SessionPlaybackError::InvalidCommand);
        if self.inner.phase != ClaimedPhase::Current
            || previous.inner.phase != ClaimedPhase::Current
            || self.identity() == previous.identity()
        {
            return Err(invalid());
        }
        let next = self.inner.runtime.as_mut().ok_or_else(invalid)?;
        let old = previous.inner.runtime.as_mut().ok_or_else(invalid)?;
        if next.sampler_sources.is_some() || old.sampler_sources.is_some() {
            return Err(invalid());
        }
        next.playback.preview_stream_handoff_with_report(
            &mut old.playback,
            maximum_frames,
            playing,
            visit,
            false,
            false,
        )
    }
    /// Render a separately prepared paused track monitor through the current
    /// candidate runtime with an optional project output tap.
    pub fn render_with_paused_track_monitor_and_tap(
        &self,
        monitor: &mut crate::session_playback::PausedTrackMonitor,
        input: &[crate::Frame],
        output: &mut [crate::Frame],
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
    ) -> Result<(), crate::Invalid> {
        if self.inner.phase != ClaimedPhase::Current {
            return Err(crate::Invalid("candidate runtime is not current"));
        }
        let runtime = self
            .inner
            .runtime
            .as_ref()
            .filter(|runtime| runtime.sampler_sources.is_none())
            .ok_or(crate::Invalid("paused monitor requires a session runtime"))?;
        runtime
            .playback
            .render_with_paused_track_monitor_and_tap(monitor, input, output, project)
    }

    /// Advance only the paused monitor's retained audio after input removal.
    pub fn drain_paused_track_monitor_and_tap(
        &self,
        monitor: &mut crate::session_playback::PausedTrackMonitor,
        output: &mut [crate::Frame],
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
    ) -> Result<bool, crate::Invalid> {
        if self.inner.phase != ClaimedPhase::Current {
            return Err(crate::Invalid("candidate runtime is not current"));
        }
        let runtime = self
            .inner
            .runtime
            .as_ref()
            .filter(|runtime| runtime.sampler_sources.is_none())
            .ok_or(crate::Invalid("paused monitor requires a session runtime"))?;
        runtime
            .playback
            .drain_paused_track_monitor_and_tap(monitor, output, project)
    }

    /// Render a paused track monitor through foreign effect endpoints.
    pub fn render_paused_track_monitor_with_foreign_and_tap(
        &self,
        monitor: &mut crate::PausedTrackMonitor,
        input: &[crate::Frame],
        output: &mut [crate::Frame],
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), crate::Invalid> {
        if self.inner.phase != ClaimedPhase::Current {
            return Err(crate::Invalid("candidate runtime is not current"));
        }
        let runtime = self
            .inner
            .runtime
            .as_ref()
            .filter(|runtime| runtime.sampler_sources.is_none())
            .ok_or(crate::Invalid("paused monitor requires a session runtime"))?;
        runtime
            .playback
            .render_paused_track_monitor_with_foreign_and_tap(
                monitor, input, output, project, foreign,
            )
    }

    /// Drain a paused track monitor through foreign effect endpoints.
    pub fn drain_paused_track_monitor_with_foreign_and_tap(
        &self,
        monitor: &mut crate::PausedTrackMonitor,
        output: &mut [crate::Frame],
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<bool, crate::Invalid> {
        if self.inner.phase != ClaimedPhase::Current {
            return Err(crate::Invalid("candidate runtime is not current"));
        }
        let runtime = self
            .inner
            .runtime
            .as_ref()
            .filter(|runtime| runtime.sampler_sources.is_none())
            .ok_or(crate::Invalid("paused monitor requires a session runtime"))?;
        runtime
            .playback
            .drain_paused_track_monitor_with_foreign_and_tap(monitor, output, project, foreign)
    }

    /// Render loaned resident notes through the private downstream graph with
    /// an optional project tap.
    pub fn render_paused_source_monitor_with_foreign_and_tap(
        &mut self,
        monitor: &mut crate::PausedSourceMonitor,
        output: &mut [crate::Frame],
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        project: Option<&mut crate::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn hex_lattice::foreign::ForeignProcessors,
    ) -> Result<(), crate::Invalid> {
        if self.inner.phase != ClaimedPhase::Current {
            return Err(crate::Invalid("candidate runtime is not current"));
        }
        let runtime = self
            .inner
            .runtime
            .as_mut()
            .filter(|runtime| runtime.sampler_sources.is_none())
            .ok_or(crate::Invalid(
                "paused source monitor requires a session runtime",
            ))?;
        runtime
            .playback
            .render_paused_source_monitor_with_foreign_and_tap(
                monitor, output, observer, project, foreign,
            )
    }

    /// The current covering graph is actually borrowed through this runtime's
    /// own original prepared-root handle. There is no detached report accessor.
    pub fn contains_streamed_sources(&self) -> bool {
        self.inner
            .runtime
            .as_ref()
            .is_none_or(|r| r.playback.contains_streamed_sources())
    }
    pub fn try_inherit_and_retire_in_place(
        &mut self,
        previous: &mut Option<Self>,
        retired: &mut Option<Self>,
        manifest: &mut Option<AudioCandidateTransfer>,
    ) -> Result<(), crate::PlaybackHandoffError> {
        self.inherit_and_retire(previous, retired, manifest, CandidateHandoff::Ordinary)
    }

    /// Install an explicitly approved successor at the predecessor's held
    /// fade. The ordinary claims, transfer journal and retirement still own
    /// every resource that moves between these two graphs.
    pub fn try_inherit_and_retire_at_device_insert_cut(
        &mut self,
        previous: &mut Option<Self>,
        retired: &mut Option<Self>,
        manifest: &mut Option<AudioCandidateTransfer>,
    ) -> Result<(), crate::PlaybackHandoffError> {
        self.inherit_and_retire(
            previous,
            retired,
            manifest,
            CandidateHandoff::ApprovedInsert,
        )
    }

    /// Install the exact compensated tempo switch and retire the real donor
    /// through the same constructor transfer journal. A wrong clock, loop or
    /// revision refuses before changing the donor, manifest or origins. The
    /// host must still validate the live fence and actual protected pages.
    pub fn try_inherit_and_retire_at_tempo_cut(
        &mut self,
        previous: &mut Option<Self>,
        retired: &mut Option<Self>,
        manifest: &mut Option<AudioCandidateTransfer>,
        anchor: &crate::session_playback::PreparedTempoAnchor,
    ) -> Result<(), crate::PlaybackHandoffError> {
        let previous_identity = previous
            .as_ref()
            .ok_or(crate::PlaybackHandoffError::RuntimeFenceChanged)?
            .identity();
        let pair = crate::session_playback::ClaimedTempoPair {
            previous: previous_identity,
            candidate: self.identity(),
        };
        self.inherit_and_retire(
            previous,
            retired,
            manifest,
            CandidateHandoff::Tempo(anchor, pair),
        )
    }

    fn inherit_and_retire(
        &mut self,
        previous: &mut Option<Self>,
        retired: &mut Option<Self>,
        manifest: &mut Option<AudioCandidateTransfer>,
        handoff: CandidateHandoff<'_>,
    ) -> Result<(), crate::PlaybackHandoffError> {
        let invalid =
            || crate::PlaybackHandoffError::Session(crate::SessionPlaybackError::InvalidCommand);
        if self.inner.phase != ClaimedPhase::Current || retired.is_some() || manifest.is_some() {
            return Err(invalid());
        }
        let old = previous.as_mut().ok_or_else(invalid)?;
        if old.inner.phase != ClaimedPhase::Current || old.identity() == self.identity() {
            return Err(invalid());
        }
        let next_runtime = self.inner.runtime.as_mut().ok_or_else(invalid)?;
        let old_runtime = old.inner.runtime.as_mut().ok_or_else(invalid)?;
        if next_runtime.sampler_sources.is_some() || old_runtime.sampler_sources.is_some() {
            return Err(invalid());
        }
        let transfer = groups::Transfer::new(
            &mut self.inner.groups,
            &mut old.inner.groups,
            &mut self.inner.journal,
            self.inner
                .owned_runtime_bytes
                .as_mut()
                .ok_or_else(invalid)?,
        );
        next_runtime.playback.inherit_candidate_groups(
            &mut old_runtime.playback,
            transfer,
            handoff,
        )?;
        *manifest = Some(AudioCandidateTransfer {
            predecessor: old.identity(),
            successor: self.identity(),
            rows: std::mem::take(&mut self.inner.journal),
        });
        old.inner.phase = ClaimedPhase::Retired;
        *retired = previous.take();
        Ok(())
    }
    /// A successful Drop closes only the actual remaining origin book. Neither
    /// anchor cleanup, catalog release nor original-bank recovery is implied.
    pub fn dispose_on_control(
        &mut self,
    ) -> Result<AudioCandidateRuntimeDisposed, AudioStorageError> {
        if !matches!(
            self.inner.phase,
            ClaimedPhase::Current | ClaimedPhase::Retired
        ) {
            return Err(AudioStorageError::UnknownStorage);
        }
        let runtime = self
            .inner
            .runtime
            .as_ref()
            .ok_or(AudioStorageError::UnknownStorage)?;
        validate_runtime_groups(runtime, &self.inner.groups)?;
        self.inner.phase = ClaimedPhase::Pending;
        if let Err(payload) = catch_unwind(AssertUnwindSafe(|| drop(self.inner.runtime.take()))) {
            self.inner.first_panic = Some(payload);
            self.inner.phase = ClaimedPhase::Failed;
            return Err(AudioStorageError::UnknownStorage);
        }
        self.inner.phase = ClaimedPhase::Disposed;
        for group in &mut self.inner.groups {
            group.closed = group.present;
        }
        Ok(AudioCandidateRuntimeDisposed {
            runtime: self.inner.identity,
            groups: std::mem::take(&mut self.inner.groups),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn actual_compensation_swap_closes_displaced_and_adopted_original_origins() {
        if !crate::audio_storage_constructor_layout_supported() {
            return;
        }
        for incoming in [None, Some(0)] {
            let (mut old, old_anchor) =
                AudioCandidateOwner::test_compensation_origin_owner(Some(3))
                    .split_constructor_on_control()
                    .ok()
                    .unwrap();
            let (mut next, next_anchor) =
                AudioCandidateOwner::test_compensation_origin_owner(incoming)
                    .split_constructor_on_control()
                    .ok()
                    .unwrap();
            let old_id = old.identity();
            let new_id = next.identity();
            let next_runtime = next.inner.runtime.as_mut().unwrap();
            let old_runtime = old.inner.runtime.as_mut().unwrap();
            let mut transfer = groups::Transfer::new(
                &mut next.inner.groups,
                &mut old.inner.groups,
                &mut next.inner.journal,
                next.inner.owned_runtime_bytes.as_mut().unwrap(),
            );
            let (original, displaced) = next_runtime
                .playback
                .test_swap_compensation_origins(&mut old_runtime.playback, &mut transfer)
                .unwrap();
            assert_eq!(displaced.is_some(), incoming.is_some());
            if let Some(displaced) = displaced {
                assert_ne!(original, displaced);
            }
            transfer.commit();
            let manifest = AudioCandidateTransfer {
                predecessor: old_id,
                successor: new_id,
                rows: std::mem::take(&mut next.inner.journal),
            };
            assert_eq!(manifest.moved_groups_from(old_id), 1);
            assert_eq!(
                manifest.moved_groups_from(new_id),
                usize::from(incoming.is_some())
            );
            assert_eq!(manifest.moved_groups(), 1 + usize::from(incoming.is_some()));
            let mut anchors = [Some(old_anchor), Some(next_anchor)];
            old.dispose_on_control()
                .unwrap()
                .record_anchor_cells_on_control(&mut anchors)
                .unwrap();
            assert!(
                anchors[0]
                    .as_mut()
                    .unwrap()
                    .finish_disposal_on_control()
                    .is_err(),
                "adopted original storage still lives in the successor"
            );
            next.dispose_on_control()
                .unwrap()
                .record_anchor_cells_on_control(&mut anchors)
                .unwrap();
            for anchor in anchors.iter_mut().flatten() {
                anchor.finish_disposal_on_control().unwrap();
                assert!(anchor.recover_inputs_on_control().is_some());
            }
        }
    }
    #[test]
    fn split_keeps_actual_runtime_box_and_original_custodian_until_normal_bound_disposal() {
        let Some((custody, token, pointer, capacity)) =
            crate::audio_preparation::candidate_test_fixture(false)
        else {
            return;
        };
        let mut owner = AudioCandidateOwner::try_new_on_control(custody, token)
            .ok()
            .unwrap();
        let summary = owner
            .seal_constructor_on_control(crate::AudioStorageLedgerReservation {
                data_rows: 4096,
                handle_rows: 2048,
                root_rows: 4,
                max_retained_bytes: 64 * 1024 * 1024,
                max_construction_peak_bytes: 64 * 1024 * 1024,
            })
            .unwrap();
        let box_address = owner.inner.runtime.as_deref().unwrap() as *const RuntimeOwner as usize;
        let wrapper_address = owner.inner.as_ref() as *const CandidateState as usize;
        let groups_address = owner.inner.groups.as_ptr() as usize;
        let journal_address = owner.inner.journal.as_ptr() as usize;
        let identity = owner.identity();
        let (mut runtime, mut anchor) = owner.split_constructor_on_control().ok().unwrap();
        assert_eq!(
            summary.member_rows,
            runtime.inner.groups.capacity() + anchor.owner.inner.archive.groups.capacity()
        );
        assert_eq!(summary.transfer_rows, runtime.inner.journal.capacity());
        assert_eq!(runtime.identity(), identity);
        assert!(anchor.matches_current(&runtime));
        assert_eq!(
            anchor.constructor_claims(&runtime).unwrap().summary(),
            Some(summary)
        );
        assert_eq!(
            runtime.inner.runtime.as_deref().unwrap() as *const RuntimeOwner as usize,
            box_address
        );
        assert_eq!(
            anchor.owner.inner.as_ref() as *const CandidateState as usize,
            wrapper_address
        );
        assert_eq!(runtime.inner.groups.as_ptr() as usize, groups_address);
        assert_eq!(runtime.inner.journal.as_ptr() as usize, journal_address);
        assert!(anchor.recover_inputs_on_control().is_none());
        assert!(anchor.finish_disposal_on_control().is_err());
        runtime
            .apply_action(crate::PlaybackAction::Transport(
                crate::PlaybackCommand::Play,
            ))
            .unwrap();
        assert_eq!(
            runtime.arrangement_beat_at(0),
            Some(hex_project::BeatTime::ZERO)
        );
        assert_eq!(
            runtime.arrangement_beat_at(24_000),
            Some(hex_project::BeatTime::ONE)
        );
        assert!(runtime.status().unwrap().playing);
        assert!(runtime.set_device_metering(true));
        let mut output = [[0.0; 2]; 8];
        runtime
            .render_with_post_node_observer(&mut output, None)
            .unwrap();
        assert!(anchor.constructor_claims(&runtime).is_none());
        let (runtime, proof) = std::thread::spawn(move || {
            let proof = runtime.dispose_on_control().unwrap();
            (runtime, proof)
        })
        .join()
        .unwrap();
        assert_eq!(runtime.inner.phase, ClaimedPhase::Disposed);
        let mut runtime = runtime;
        assert!(runtime.status().is_none());
        assert_eq!(runtime.arrangement_beat_at(24_000), None);
        assert!(runtime.session_route_status(0).is_none());
        assert!(!runtime.set_device_metering(true));
        assert!(
            runtime
                .render_with_post_node_observer(&mut [[0.0; 2]; 1], None)
                .is_err()
        );
        assert!(runtime.set_gain_recording_override(1, 1.0).is_err());
        assert_eq!(proof.identity(), identity);
        let mut anchors = [Some(anchor)];
        proof.record_anchor_cells_on_control(&mut anchors).unwrap();
        assert!(proof.record_anchor_cells_on_control(&mut anchors).is_err());
        let anchor = anchors[0].as_mut().unwrap();
        anchor.finish_disposal_on_control().unwrap();
        let bank = anchor.recover_inputs_on_control().unwrap();
        assert_eq!(
            (bank.sources.as_ptr() as usize, bank.sources.capacity()),
            (pointer, capacity)
        );
    }
}
