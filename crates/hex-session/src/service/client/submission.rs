//! Non-blocking request submission, audition controls, seek/export polling, and event drainage on [`Service`].
use super::*;

impl Service {
    /// Lock or unlock track and device automation during worker-assembled
    /// Arrangement time-range clipboard edits (`CutTimeRange`, `PasteTimeRange`,
    /// `PasteTimeRangeInto`, `PasteOverClips`, `InsertTimeRange`).
    pub fn set_automation_locked(&self, locked: bool) {
        self.automation_locked.store(locked, Ordering::Release);
    }

    pub fn automation_locked(&self) -> bool {
        self.automation_locked.load(Ordering::Acquire)
    }

    /// Enable or disable automatic group-color inheritance when tracks are added
    /// to or reparented into a group.
    pub fn set_auto_color_group_tracks(&self, enabled: bool) {
        self.auto_color_group_tracks
            .store(enabled, Ordering::Release);
    }

    pub fn auto_color_group_tracks(&self) -> bool {
        self.auto_color_group_tracks.load(Ordering::Acquire)
    }

    /// Wait-free snapshot of any active `Request::Open*` / `Request::NewWithAudioMode`
    /// progress on the session worker.
    pub fn project_open_progress(&self) -> ProjectOpenProgress {
        self.open_progress.snapshot()
    }

    /// Request cancellation of the currently queued or in-flight project open.
    /// Returns `true` when an open was marked for cancellation.
    pub fn cancel_project_open(&self) -> bool {
        let cancelled = self.open_progress.request_cancel();
        if cancelled {
            self.worker_wake_signal.notify();
        }
        cancelled
    }

    /// Install or replace an optional control-side wake callback invoked whenever
    /// the session worker (or its export/seek lanes) enqueues an `Event` or status
    /// observation. Never called from the audio callback.
    pub fn set_wake_callback(&self, callback: Option<WakeCallback>) {
        let installed = callback.is_some();
        self.wake_hook.set(callback);
        if installed {
            self.wake_hook.wake();
        }
    }

    /// Construction failure recorded before the initial-state sender disconnects.
    pub fn startup_failure(&self) -> Option<&str> {
        self.startup_failure.get().map(String::as_str)
    }

    /// Receive a bounded track mute or solo display observation. A full channel
    /// drops the observation; the ordinary terminal remains authoritative.
    pub fn try_track_switch_view(&self) -> Result<TrackSwitchViewObservation, TryRecvError> {
        self.track_switch_views.try_recv()
    }

    /// Receive an optional display observation without consuming a terminal.
    pub fn try_arrangement_edit_view(
        &self,
    ) -> Result<ArrangementEditViewObservation, TryRecvError> {
        self.arrangement_edit_views.try_recv()
    }

    /// Bound retained note updates before admission. A rejected replacement
    /// clears only a variation, never another owner's audition.
    pub fn audition_variation(&self, target: Option<ArrangementVariationAudition>) -> bool {
        if let Some(target) = target {
            if matches!(&target.edit,ClipVariation::Midi(notes) if notes.is_empty() || notes.len()>hex_project::midi_note_capacity())
            {
                self.clip_audition
                    .clear(Some(clip_audition::Kind::Variation), false);
                return false;
            }
            self.clip_audition
                .set(clip_audition::Target::Variation(target));
        } else {
            self.clip_audition
                .clear(Some(clip_audition::Kind::Variation), false);
        }
        true
    }

    /// True while the request is held, including preparation. This does
    /// not acknowledge installation on the audio callback.
    pub fn holds_variation(&self, proposal: &ArrangementVariationAudition) -> bool {
        self.clip_audition.holds_variation(proposal)
    }

    pub fn finish_variation_audition(&self) {
        self.clip_audition.release(clip_audition::Kind::Variation);
    }

    /// Keep only the latest resident sample choice. Passing None cancels the
    /// preparation or retires the released preview after its edit terminal.
    pub fn audition_arrangement_sample(&self, target: Option<ArrangementSampleAudition>) {
        if let Some(target) = target {
            self.clip_audition
                .set(clip_audition::Target::Sample(target));
        } else {
            self.clip_audition
                .clear(Some(clip_audition::Kind::Sample), false);
        }
    }

    /// Decode on the session worker. File choices share cancellation and
    /// release with resident samples, so only one overlay can own playback.
    pub fn audition_arrangement_file(&self, target: ArrangementFileAudition) {
        self.clip_audition.set(clip_audition::Target::File(target));
    }

    /// Audition through the sampler's existing MIDI pattern. Shares the
    /// latest-choice mailbox and release/cancel lifecycle with clip samples.
    pub fn audition_sampler_file(&self, target: SamplerFileAudition) {
        self.clip_audition
            .set(clip_audition::Target::Sampler(target));
    }

    /// Keep one in-flight preparation and the latest held Sampler value.
    /// Input cancellation never retires a released edit awaiting its receipt.
    pub fn audition_sampler_edit(&self, target: Option<SamplerAudition>) {
        if let Some(target) = target {
            self.clip_audition
                .set(clip_audition::Target::SamplerEdit(target));
        } else {
            self.clip_audition
                .clear(Some(clip_audition::Kind::SamplerEdit), true);
        }
    }

    pub fn finish_sampler_audition(&self) {
        self.clip_audition.release(clip_audition::Kind::SamplerEdit);
    }

    pub fn retire_sampler_audition(&self) {
        self.clip_audition
            .clear(Some(clip_audition::Kind::SamplerEdit), false);
    }

    /// Retain the exact sample while its canonical command is in flight.
    pub fn finish_arrangement_sample_audition(&self) {
        self.clip_audition.release(clip_audition::Kind::Sample);
    }

    /// Replace the one held stretch audition target outside the canonical FIFO.
    pub fn audition_arrangement_stretch(&self, target: Option<ArrangementStretchAudition>) {
        if let Some(target) = target {
            self.clip_audition
                .set(clip_audition::Target::Stretch(target));
        } else {
            self.clip_audition
                .clear(Some(clip_audition::Kind::Stretch), false);
        }
    }

    /// Hold the audible stretch preview until the ordinary edit's terminal.
    pub fn finish_arrangement_stretch_audition(&self) {
        self.clip_audition.release(clip_audition::Kind::Stretch);
    }

    /// Replace the held play-start target, or cancel held input. Released audio
    /// remains owned by the pending clip edit until its exact terminal.
    pub fn audition_arrangement_play_start(&self, target: Option<ArrangementPlayStartAudition>) {
        if let Some(target) = target {
            self.clip_audition
                .set(clip_audition::Target::PlayStart(target));
        } else {
            self.clip_audition
                .clear(Some(clip_audition::Kind::PlayStart), true);
        }
    }

    /// Retain the last applied play-start preview through a single commit.
    pub fn finish_arrangement_play_start_audition(&self) {
        self.clip_audition.release(clip_audition::Kind::PlayStart);
    }

    /// Retire the audition after refusal or installation of the authored edit.
    pub fn retire_arrangement_play_start_audition(&self) {
        self.clip_audition
            .clear(Some(clip_audition::Kind::PlayStart), false);
    }

    /// Coalesce held edits. The existing DeviceAutomation request owns commit.
    pub fn audition_arrangement_automation(&self, target: Option<ArrangementAutomationAudition>) {
        match target {
            Some(target)
                if target.points.len() <= hex_project::MAX_DEVICE_AUTOMATION_POINTS_PER_LANE =>
            {
                self.clip_audition
                    .set(clip_audition::Target::Automation(target));
            }
            _ => self
                .clip_audition
                .clear(Some(clip_audition::Kind::Automation), true),
        }
    }

    pub fn finish_arrangement_automation_audition(&self) {
        self.clip_audition.release(clip_audition::Kind::Automation);
    }

    pub fn retire_arrangement_automation_audition(&self) {
        self.clip_audition
            .clear(Some(clip_audition::Kind::Automation), false);
    }

    /// Replace only the latest held gain target. The worker coalesces pointer
    /// values before preparation, and the preview does not enter history.
    pub fn audition_arrangement_gain(&self, target: Option<ArrangementGainAudition>) {
        match target {
            Some(target) if target.edit.valid() => {
                self.clip_audition.set(clip_audition::Target::Gain(target));
            }
            _ => self
                .clip_audition
                .clear(Some(clip_audition::Kind::Gain), true),
        }
    }

    pub fn finish_arrangement_gain_audition(&self) {
        self.clip_audition.release(clip_audition::Kind::Gain);
    }

    pub fn retire_arrangement_gain_audition(&self) {
        self.clip_audition
            .clear(Some(clip_audition::Kind::Gain), false);
    }

    /// Replace the complete held group target. An invalid target cancels the
    /// held audition; it can never admit only part of a selection.
    /// Returns true when a valid target was stored, not when audio applied it.
    /// Passing None cancels held input and returns false.
    pub fn audition_arrangement_move(&self, target: Option<ArrangementMoveAudition>) -> bool {
        match target {
            Some(target) if target.valid() => {
                self.clip_audition.set(clip_audition::Target::Move(target));
                true
            }
            _ => {
                self.clip_audition
                    .clear(Some(clip_audition::Kind::Move), true);
                false
            }
        }
    }

    /// Retain the admitted group preview until its matching canonical request.
    pub fn finish_arrangement_move_audition(&self) {
        self.clip_audition.release(clip_audition::Kind::Move);
    }

    /// Retire the preview after the matching terminal or refusal.
    pub fn retire_arrangement_move_audition(&self) {
        self.clip_audition
            .clear(Some(clip_audition::Kind::Move), false);
    }

    #[cfg(feature = "source-overview-test-support")]
    pub fn held_arrangement_gain_audition_for_test(&self) -> Option<ArrangementGainAudition> {
        match self.clip_audition.held()? {
            clip_audition::Target::Gain(target) => Some(target),
            _ => None,
        }
    }

    #[cfg(feature = "source-overview-test-support")]
    pub fn held_arrangement_stretch_audition_for_test(&self) -> Option<ArrangementStretchAudition> {
        match self.clip_audition.held()? {
            clip_audition::Target::Stretch(target) => Some(target),
            _ => None,
        }
    }

    #[cfg(feature = "source-overview-test-support")]
    pub fn held_arrangement_play_start_audition_for_test(
        &self,
    ) -> Option<ArrangementPlayStartAudition> {
        match self.clip_audition.held()? {
            clip_audition::Target::PlayStart(target) => Some(target),
            _ => None,
        }
    }

    #[cfg(feature = "source-overview-test-support")]
    pub fn held_sampler_audition_for_test(&self) -> Option<SamplerAudition> {
        match self.clip_audition.held()? {
            clip_audition::Target::SamplerEdit(target) => Some(target),
            _ => None,
        }
    }

    /// Submit without waiting for worker capacity.
    pub fn submit(&self, request: Request) -> Result<(), SubmitError> {
        let replaces_audition_source = matches!(
            &request,
            Request::NewWithAudioMode { .. }
                | Request::Open(_)
                | Request::OpenWith { .. }
                | Request::OpenWithAudioMode { .. }
                | Request::RestartAudio { .. }
        );
        let diagnostic = self.diagnostics.begin(&request);
        let result = self.submit_traced(request, diagnostic);
        if result.is_ok() && replaces_audition_source {
            self.clip_audition.clear(None, false);
        }
        self.diagnostics.returned(diagnostic, &result);
        result
    }

    /// Submit one save bound to the current document generation and revision.
    /// Rejection returns the original request; a delivered terminal echoes the
    /// identity, including validation or persistence failure. A stopped worker
    /// remains a separate disconnection, never a successful save terminal.
    pub fn submit_correlated_save(
        &self,
        request: Request,
        correlation: SaveCorrelation,
    ) -> Result<(), SubmitError> {
        if !matches!(
            request,
            Request::SaveNew(_)
                | Request::CollectSamples(_)
                | Request::SaveVersion(_)
                | Request::SaveProjectAs { .. }
                | Request::SaveCurrent
                | Request::SaveCurrentWithFormatUpgrade { .. }
        ) || correlation.request_id == 0
        {
            return Err(SubmitError::busy(
                request,
                BusyReason::InvalidSaveCorrelation,
            ));
        }
        let diagnostic = self.diagnostics.begin(&request);
        let result = match self.requests.as_ref() {
            Some(requests) => requests.submit_traced_save(request, diagnostic, Some(correlation)),
            None => Err(SubmitError::closed(request)),
        };
        self.diagnostics.returned(diagnostic, &result);
        result
    }

    /// Iterations of the worker's request-wait loop since start (#4574): each
    /// is one bounded native/control poll. A read-only diagnostic scalar for
    /// idle wake measurement; it grants no ordering or completion evidence.
    pub fn worker_wakes(&self) -> u64 {
        self.diagnostics.worker_wakes()
    }

    /// Install one read-only control observer. Logging has no effect on request
    /// admission, canonical state, cancellation or publication authority.
    pub fn set_diagnostic_observer(
        &self,
        observer: Arc<diagnostics::DiagnosticObserver>,
    ) -> Result<(), &'static str> {
        self.diagnostics.install(observer)
    }

    pub(in super::super) fn submit_traced(
        &self,
        request: Request,
        diagnostic: Option<diagnostics::DiagnosticRequest>,
    ) -> Result<(), SubmitError> {
        if let Request::BounceArrangement {
            target:
                hex_project::BounceTarget::Clips(ids)
                | hex_project::BounceTarget::AudioGroup { clips: ids, .. }
                | hex_project::BounceTarget::Consolidate { clips: ids, .. }
                | hex_project::BounceTarget::MergeInto {
                    source: hex_project::BounceMergeSource::Clips { clips: ids, .. },
                    ..
                },
            ..
        }
        | Request::CollectBouncedSamples { clips: ids, .. } = &request
            && (ids.is_empty()
                || ids.len() > hex_project::MAX_CLIPS
                || ids.capacity() > hex_project::MAX_CLIPS)
        {
            return Err(SubmitError::busy(request, BusyReason::InvalidBounceTarget));
        }
        if let Request::BounceArrangement {
            target: hex_project::BounceTarget::Tracks(ids),
            ..
        } = &request
            && (ids.is_empty()
                || ids.len() > hex_project::MAX_TRACKS
                || ids.capacity() > hex_project::MAX_TRACKS)
        {
            return Err(SubmitError::busy(request, BusyReason::InvalidBounceTarget));
        }
        if matches!(&request, Request::ResidentArrangementSeek(_)) {
            if self.arrangement_seek.is_some() {
                return Err(SubmitError::busy(request, BusyReason::SeekWorkerActive));
            }
            if self
                .resident_seek_count
                .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                    (n < REQUEST_CAPACITY).then(|| n + 1)
                })
                .is_err()
            {
                return Err(SubmitError::busy(request, BusyReason::SeekQueueFull));
            }
            return match try_submit_traced(self.requests.as_ref(), request, diagnostic) {
                Ok(()) => Ok(()),
                Err(error) => {
                    self.resident_seek_count.fetch_sub(1, Ordering::AcqRel);
                    Err(error)
                }
            };
        }
        if matches!(&request, Request::Export(_) | Request::ExportRange { .. }) {
            if self
                .export_busy
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
            {
                return Err(SubmitError::busy(request, BusyReason::ExportPending));
            }
            match try_submit_traced(self.requests.as_ref(), request, diagnostic) {
                Ok(()) => Ok(()),
                Err(error) => {
                    self.export_busy.store(false, Ordering::Release);
                    Err(error)
                }
            }
        } else {
            try_submit_traced(self.requests.as_ref(), request, diagnostic)
        }
    }

    /// Poll for one committed state or operation result without waiting.
    /// The untitled automatic-recovery slot, when this service checkpoints one.
    pub fn recovery_slot(&self) -> Option<&Path> {
        self.recovery_slot.as_deref()
    }

    pub fn try_event(&self) -> Result<Event, TryRecvError> {
        self.events.try_recv()
    }

    /// Configure the durable path where undelivered export recovery notices
    /// are recorded on shutdown, saturated/disconnected channels, or exit.
    pub fn set_export_recovery_path(&self, path: Option<PathBuf>) {
        self.export_recovery.set_path(path);
    }

    /// Drain undelivered export recovery notices captured in memory for this
    /// service (e.g. during shutdown with a saturated result channel).
    pub fn take_export_recovery_notices(&self) -> Vec<crate::ExportRecoveryNotice> {
        self.export_recovery.take_notices()
    }

    /// Consume one separate export result and release the single-job reservation.
    pub fn try_export_event(&self) -> Result<ExportEvent, TryRecvError> {
        match self.export_events.try_recv() {
            Ok(event) => {
                self.export_busy.store(false, Ordering::Release);
                self.export_drain_signal.notify();
                Ok(event)
            }
            Err(TryRecvError::Disconnected) => {
                self.export_busy.store(false, Ordering::Release);
                self.export_drain_signal.notify();
                Err(TryRecvError::Disconnected)
            }
            Err(TryRecvError::Empty) => Err(TryRecvError::Empty),
        }
    }

    /// Prepare an independent Arrangement candidate on its dedicated worker.
    /// This does not perform live route/Stop admission or publish to audio.
    pub fn request_arrangement_seek(
        &self,
        spec: ArrangementSeekSpec,
    ) -> Result<u64, ArrangementSeekSubmitError> {
        self.arrangement_seek
            .as_ref()
            .ok_or(ArrangementSeekSubmitError::Closed)?
            .submit(spec)
    }

    /// Submit scalar native seek intent without publishing an owning graph through the UI.
    pub fn submit_resident_arrangement_seek(
        &self,
        intent: ResidentArrangementSeekIntent,
    ) -> Result<(), SubmitError> {
        if self.arrangement_seek.is_some() {
            return Err(SubmitError::busy(
                Request::ResidentArrangementSeek(intent),
                BusyReason::SeekWorkerActive,
            ));
        }
        self.submit(Request::ResidentArrangementSeek(intent))
    }

    pub fn try_resident_arrangement_seek_result(&self) -> Option<ResidentArrangementSeekResult> {
        let result = self.resident_seek_results.as_ref()?.try_recv().ok()?;
        self.resident_seek_count.fetch_sub(1, Ordering::AcqRel);
        Some(result)
    }

    /// Consume a completed candidate without waiting.
    pub fn try_arrangement_seek_result(&self) -> Option<ArrangementSeekResult> {
        self.arrangement_seek.as_ref()?.try_result()
    }

    /// Return a stale result for control-side destruction on the seek worker.
    /// On backpressure, ownership is returned boxed and unchanged for a later retry.
    pub fn retire_arrangement_seek_result(
        &self,
        result: ArrangementSeekResult,
    ) -> Result<(), Box<ArrangementSeekResult>> {
        match self.arrangement_seek.as_ref() {
            Some(worker) => worker.retire_boxed_result(result),
            None => Err(Box::new(result)),
        }
    }

    /// Return a UI-held seek result immediately before this service is dropped.
    /// The worker drains it during shutdown, avoiding final graph destruction
    /// on the UI thread.
    pub fn retire_arrangement_seek_result_for_shutdown(
        &self,
        result: ArrangementSeekResult,
    ) -> Result<(), Box<ArrangementSeekResult>> {
        match self.arrangement_seek.as_ref() {
            Some(worker) => worker.retire_boxed_result_for_shutdown(result),
            None => Err(Box::new(result)),
        }
    }

    /// Cancel admitted seek preparation and discard its ready candidate.
    pub fn invalidate_arrangement_seek(&self) {
        if let Some(worker) = &self.arrangement_seek {
            worker.invalidate();
        }
    }
}

#[cfg(test)]
pub(in super::super) fn try_submit(
    sender: &request_cancellation::Sender,
    request: Request,
) -> Result<(), SubmitError> {
    sender.submit(request)
}

fn try_submit_traced(
    sender: Option<&request_cancellation::Sender>,
    request: Request,
    diagnostic: Option<diagnostics::DiagnosticRequest>,
) -> Result<(), SubmitError> {
    match sender {
        Some(sender) => sender.submit_traced(request, diagnostic),
        None => Err(SubmitError::closed(request)),
    }
}
