//! The editor's single request-submission table (#3860).
//!
//! Both the immediate `enqueue_request` path and the queued drain in `tick`
//! submit through [`EditorView::submit_to_service`]. It classifies which
//! editor-owned pending custodies a request matches *before* the request moves
//! into `Service::submit`, then stamps them on admission. A refusal that drops
//! the request (`Busy`, `Closed`, or `Full` with no UI queue room) retires the
//! same custodies through [`EditorView::on_request_refused`], so a refused
//! request leaves identical pending state whichever path submitted it.
//! A retryable `Full` keeps its custodies; the request is classified again
//! when it is resubmitted.
//!
//! Intents installed only after `enqueue_request` returns (the created-note
//! selection, which binds its tuning terminal after admission) are matched
//! here when they already exist, which covers the queued drain; the immediate
//! path stamps them where they are installed.
use super::super::pending_edit_custody::PendingEditCategory;
use super::super::truncated_import::ImportIntent;
use super::{EditorView, Request, SubmitError, clear_rejected_scene_duplicate, replace_error};
use hex_session::service::BusyReason;

fn is_solo_edit(request: &Request) -> bool {
    use hex_project::TrackCommand;
    let Request::Edit(command) = request else {
        return false;
    };
    matches!(
        command.as_track(),
        Some(
            TrackCommand::ToggleSolo { .. }
                | TrackCommand::ToggleSoloTracks { .. }
                | TrackCommand::IsolateSoloTracks { .. }
                | TrackCommand::ToggleSoloLock { .. }
                | TrackCommand::ToggleSoloLockTracks { .. }
                | TrackCommand::ClearAllSolos
        )
    )
}

/// Editor-owned pending custodies one request matches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PendingKinds {
    /// Read-only host observations are polled but never block editor gestures.
    parameter_observation: bool,
    recording_mix: bool,
    jam: bool,
    solo: bool,
    trim: bool,
    loop_region: bool,
    group_copy: bool,
    group_selection: bool,
    clip_detail: bool,
    audio_events: bool,
    clip_loop: bool,
    bypass: Option<u64>,
    mixer_edit: bool,
    modulation_depth: bool,
    clip_move: bool,
    console_clip_drop: bool,
    clip_paint: bool,
    focal_brush: bool,
    section: bool,
    track_reorder: bool,
    duplicate: bool,
    track_clipboard: bool,
    clip_cut: bool,
    empty_track: Option<u64>,
    device_duplicate: bool,
    midi_drag: bool,
    fade: bool,
    locator_move: bool,
    locator_add: Option<u64>,
    clip_gain: bool,
    clip_activation: bool,
    gain: bool,
    gain_take: bool,
    device_automation: bool,
    time_copy: bool,
    time_range_move: bool,
    sample_drop: bool,
    browser_insertion: bool,
    project_rate: bool,
    project_target_gain: bool,
    project_tempo: bool,
    drum_sampler: bool,
}

impl PendingKinds {
    /// Visit every [`PendingEditCategory`] matched by this submission.
    /// Exhaustively destructures `Self` so adding a new field to `PendingKinds`
    /// requires explicitly classifying it here rather than letting the registry drift.
    fn for_each_category(&self, mut visit: impl FnMut(PendingEditCategory)) {
        let Self {
            // Non-registry request classifications (observations or non-preview intents):
            parameter_observation: _,
            recording_mix: _,
            jam: _,
            solo: _,
            group_selection: _,
            gain_take: _,
            time_copy: _,
            trim,
            loop_region,
            group_copy,
            clip_detail,
            audio_events,
            clip_loop,
            bypass,
            mixer_edit,
            modulation_depth,
            clip_move,
            console_clip_drop,
            clip_paint,
            focal_brush,
            section,
            track_reorder,
            duplicate,
            track_clipboard,
            clip_cut,
            empty_track,
            device_duplicate,
            midi_drag,
            fade,
            locator_move,
            locator_add,
            clip_gain,
            clip_activation,
            gain,
            device_automation,
            time_range_move,
            sample_drop,
            browser_insertion,
            project_rate,
            project_target_gain,
            project_tempo,
            drum_sampler,
        } = *self;
        if trim {
            visit(PendingEditCategory::Trim);
        }
        if loop_region {
            visit(PendingEditCategory::LoopRail);
        }
        if group_copy {
            visit(PendingEditCategory::GroupCopy);
        }
        if clip_detail {
            visit(PendingEditCategory::ClipDetail);
        }
        if audio_events {
            visit(PendingEditCategory::AudioEvents);
        }
        if clip_loop {
            visit(PendingEditCategory::ClipLoop);
        }
        if bypass.is_some() {
            visit(PendingEditCategory::Bypass);
        }
        if mixer_edit {
            visit(PendingEditCategory::MixerEdit);
        }
        if modulation_depth {
            visit(PendingEditCategory::ModulationDepth);
        }
        if clip_move {
            visit(PendingEditCategory::ClipMove);
        }
        if console_clip_drop {
            visit(PendingEditCategory::ConsoleClipDrop);
        }
        if clip_paint {
            visit(PendingEditCategory::ClipPaint);
        }
        if focal_brush {
            visit(PendingEditCategory::FocalBrush);
        }
        if section {
            visit(PendingEditCategory::Section);
        }
        if track_reorder {
            visit(PendingEditCategory::TrackReorder);
        }
        if duplicate {
            visit(PendingEditCategory::DuplicateIntent);
        }
        if track_clipboard {
            visit(PendingEditCategory::TrackClipboard);
        }
        if clip_cut {
            visit(PendingEditCategory::ClipCuts);
        }
        if empty_track.is_some() {
            visit(PendingEditCategory::EmptyTracks);
        }
        if device_duplicate {
            visit(PendingEditCategory::DeviceDuplicate);
        }
        if midi_drag {
            visit(PendingEditCategory::MidiDrag);
        }
        if fade {
            visit(PendingEditCategory::Fade);
        }
        if locator_move {
            visit(PendingEditCategory::LocatorMove);
        }
        if locator_add.is_some() {
            visit(PendingEditCategory::LocatorAdds);
        }
        if clip_gain {
            visit(PendingEditCategory::ClipGain);
        }
        if clip_activation {
            visit(PendingEditCategory::ClipActivation);
        }
        if gain {
            visit(PendingEditCategory::Gain);
        }
        if device_automation {
            visit(PendingEditCategory::DeviceAutomation);
        }
        if time_range_move {
            visit(PendingEditCategory::TimeRangeMove);
        }
        if sample_drop {
            visit(PendingEditCategory::SampleDrop);
        }
        if browser_insertion {
            visit(PendingEditCategory::BrowserInsertions);
        }
        if project_rate {
            visit(PendingEditCategory::ProjectRate);
        }
        if project_target_gain {
            visit(PendingEditCategory::ProjectTargetGain);
        }
        if project_tempo {
            visit(PendingEditCategory::ProjectTempo);
        }
        if drum_sampler {
            visit(PendingEditCategory::DrumSampler);
        }
    }
}

/// One request's classification, captured before submission moves it.
pub(super) struct Submission {
    pub(super) kinds: PendingKinds,
    import_intent: Option<ImportIntent>,
}

/// Why a request will never reach the project worker.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Refusal {
    Busy(BusyReason),
    Closed,
    /// The service queue was full and the UI queue had no room to retry.
    QueueFull,
}

/// A service refusal with the classification of the refused request.
pub(super) struct Refused {
    pub(super) error: SubmitError,
    pub(super) kinds: PendingKinds,
}

fn is_initial_observation(request: &Request) -> bool {
    request.is_read_only_observation()
        && !matches!(
            request,
            Request::ContinuePluginParameters | Request::ContinuePluginParameterConversion
        )
}

impl EditorView {
    // Both the admission check and the recording receipt must cover the
    // same commands. The worker confirms effect edits against the output.
    pub(super) fn is_recording_mix_edit(&self, request: &Request) -> bool {
        let Request::Edit(command) = request else {
            return false;
        };
        hex_session::service::is_recording_track_mix(command)
            || self.state.as_ref().is_some_and(|state| {
                hex_session::service::recording_effect_operation(&state.project, command).is_some()
            })
    }

    pub(super) fn classify_submission(&self, request: &Request) -> Submission {
        Submission {
            kinds: PendingKinds {
                parameter_observation: is_initial_observation(request),
                recording_mix: self.is_recording_mix_edit(request),
                jam: self.session_grid.jam.matches_placement(request),
                solo: is_solo_edit(request),
                trim: self.pending_trim_matches(request),
                loop_region: self.pending_loop_matches(request),
                group_copy: self.pending_group_copy_matches(request),
                group_selection: self.pending_group_selection_matches(request),
                clip_detail: self.audio_detail.clip_controls.matches(request),
                audio_events: self.pending_audio_events_matches(request),
                clip_loop: self.pending_clip_loop_matches(request),
                bypass: self.pending_bypass_id(request),
                mixer_edit: self.pending_mixer_edit_matches(request),
                modulation_depth: self.pending_modulation_depth_matches(request),
                clip_move: self.pending_clip_move_matches(request),
                console_clip_drop: self.console_clip_drop_matches(request),
                clip_paint: self.pending_clip_paint_matches(request),
                focal_brush: self.pending_focal_brush_matches(request),
                section: self.pending_section_matches(request),
                track_reorder: self.pending_track_reorder_matches(request),
                duplicate: self.pending_duplicate_matches(request),
                track_clipboard: self.pending_track_clipboard_matches(request),
                clip_cut: matches!(request, Request::CutClips(_)),
                empty_track: self.pending_empty_track_for_request(request),
                device_duplicate: self.device_panel.pending_duplicate_matches(request),
                midi_drag: self.pending_midi_drag_matches(request),
                fade: self.pending_fade_matches(request),
                locator_move: self.timeline_nav.locators.matches(request),
                locator_add: self.timeline_nav.locators.queued_add_frame(request),
                clip_gain: self.clip_gain_matches(request),
                clip_activation: self.clip_activation_matches(request),
                gain: self.pending_gain_matches(request),
                gain_take: self.pending_gain_take_matches(request),
                device_automation: self.pending_device_automation_matches(request),
                time_copy: self.pending_time_copy_matches(request),
                time_range_move: self.pending_time_range_move_matches(request),
                sample_drop: self.pending_sample_drop_matches(request),
                browser_insertion: self
                    .browser
                    .insertion_flight
                    .as_ref()
                    .is_some_and(|flight| flight.matches(request)),
                project_rate: self.settings.project_rate.matches(request),
                project_target_gain: self.settings.project_target_gain.matches(request),
                project_tempo: self
                    .pending_edits
                    .pending_project_tempo
                    .as_ref()
                    .is_some_and(|pending| pending.matches(request)),
                drum_sampler: self
                    .pending_edits
                    .pending_drum_sampler
                    .as_ref()
                    .is_some_and(|pending| pending.matches(request)),
            },
            import_intent: ImportIntent::capture(request),
        }
    }

    /// Classify, submit and stamp one request. On refusal the original request
    /// returns with its classification; the caller requeues a retryable `Full`
    /// or passes every dropped request to [`Self::on_request_refused`].
    pub(super) fn submit_to_service(&mut self, request: Request) -> Result<(), Box<Refused>> {
        let submission = self.classify_submission(&request);
        let capture = self.prepare_direct_capture(&request);
        match self.service.submit(request) {
            Ok(()) => {
                self.on_request_submitted(submission);
                if let Some(capture) = capture {
                    self.queue_direct_capture(capture);
                }
                Ok(())
            }
            Err(error) => Err(Box::new(Refused {
                error,
                kinds: submission.kinds,
            })),
        }
    }

    fn on_request_submitted(&mut self, submission: Submission) {
        let Submission {
            kinds,
            import_intent,
        } = submission;
        if kinds.parameter_observation {
            self.wake_poll();
        } else {
            self.worker_submitted();
            let generation = self.project_generation;
            let pending = self.worker_requests_pending;
            if kinds.solo {
                self.recording
                    .console_automation
                    .solo_submitted(generation, pending);
            }
            if kinds.jam {
                self.session_grid.jam.placement_submitted(pending);
            }
            if kinds.recording_mix {
                self.recording.audio.mix_submitted(generation, pending);
            }
            kinds.for_each_category(|category| {
                self.pending_edits.enqueue(category, generation);
                self.pending_edits.mark_submitted(category, pending);
            });
        }
        if kinds.project_rate {
            self.settings
                .project_rate
                .submitted(self.worker_requests_pending);
        }
        if kinds.project_target_gain {
            self.settings
                .project_target_gain
                .submitted(self.worker_requests_pending);
        }
        if kinds.project_tempo
            && let Some(pending) = &mut self.pending_edits.pending_project_tempo
        {
            pending.submitted(self.worker_requests_pending);
        }
        if kinds.drum_sampler
            && let Some(pending) = &mut self.pending_edits.pending_drum_sampler
        {
            pending.submitted(self.worker_requests_pending);
        }
        if kinds.sample_drop {
            self.sample_drop_submitted();
        }
        if kinds.browser_insertion
            && let Some(flight) = &mut self.browser.insertion_flight
        {
            flight.submitted(self.worker_requests_pending);
        }
        self.truncated_import_submitted(import_intent);
        if kinds.time_copy {
            self.time_copy_submitted();
        }
        if kinds.time_range_move {
            self.time_range_move_submitted();
        }
        if kinds.trim {
            self.trim_request_submitted();
        }
        if kinds.loop_region {
            self.loop_request_submitted();
        }
        if kinds.group_copy {
            self.group_copy_submitted();
        }
        if kinds.group_selection {
            self.group_selection_submitted();
        }
        if kinds.clip_detail {
            self.audio_detail
                .clip_controls
                .submitted(self.worker_requests_pending);
        }
        if kinds.audio_events {
            self.audio_events_submitted();
        }
        if kinds.clip_loop {
            self.clip_loop_submitted();
        }
        if let Some(bypass_id) = kinds.bypass {
            self.bypass_submitted_by_id(bypass_id);
        }
        if kinds.mixer_edit {
            self.mixer_edit_submitted();
        }
        if kinds.modulation_depth {
            self.modulation_depth_submitted();
        }
        if kinds.clip_move {
            self.clip_move_submitted();
        }
        if kinds.clip_paint {
            self.clip_paint_submitted();
        }
        if kinds.focal_brush {
            self.focal_brush_submitted();
        }
        if kinds.section {
            self.section_submitted();
        }
        if kinds.track_reorder {
            self.track_reorder_submitted();
        }
        if kinds.clip_cut {
            self.clip_cut_submitted();
        }
        if kinds.track_clipboard {
            self.track_clipboard_submitted();
        }
        if let Some(id) = kinds.empty_track {
            self.empty_track_submitted(id);
        }
        if kinds.device_duplicate {
            self.device_panel
                .duplicate_submitted(self.worker_requests_pending);
        }
        if kinds.duplicate {
            self.duplicate_submitted();
        }
        if kinds.midi_drag {
            self.midi_drag_submitted();
        }
        if kinds.locator_move {
            self.timeline_nav
                .locators
                .submitted(self.worker_requests_pending);
        }
        if let Some(frame) = kinds.locator_add {
            self.timeline_nav
                .locators
                .add_submitted(frame, self.worker_requests_pending);
        }
        if kinds.fade {
            self.fade_submitted();
        }
        if kinds.clip_gain {
            self.clip_gain_submitted();
        }
        if kinds.clip_activation {
            self.clip_activation_submitted();
        }
        if kinds.gain {
            self.gain_submitted();
        }
        if kinds.gain_take {
            self.gain_take_submitted();
        }
        if kinds.device_automation {
            self.device_automation_submitted();
        }
    }

    /// Retire every custody owned by a request that was never submitted to the
    /// project worker (e.g. canceled or failed during audio recovery), without
    /// overwriting `self.error`. Returns whether visible editor state changed.
    pub(in crate::editor) fn retire_unsubmitted_request(
        &mut self,
        request: &Request,
        message: Option<&str>,
    ) -> bool {
        let kinds = self.classify_submission(request).kinds;
        self.retire_unsubmitted_custodies(kinds, request, false, message)
    }

    /// Retire every custody owned by a request that will never reach the
    /// worker and show the refusal's actual reason. Returns whether visible
    /// editor state changed.
    pub(super) fn on_request_refused(
        &mut self,
        kinds: PendingKinds,
        request: &Request,
        refusal: Refusal,
    ) -> bool {
        let message = match refusal {
            Refusal::Busy(reason) => super::super::user_errors::busy(reason),
            Refusal::Closed => "project worker stopped",
            Refusal::QueueFull => "request queue full · edit was not applied",
        };
        let mut visible = self.retire_unsubmitted_custodies(
            kinds,
            request,
            refusal == Refusal::Closed,
            Some(message),
        );
        visible |= replace_error(&mut self.error, message);
        visible
    }

    fn retire_unsubmitted_custodies(
        &mut self,
        kinds: PendingKinds,
        request: &Request,
        closed: bool,
        message: Option<&str>,
    ) -> bool {
        let mut visible = false;
        kinds.for_each_category(|category| {
            self.pending_edits.retire_on_refusal(category);
        });
        if matches!(request, Request::RestoreStoppedPlayback) {
            visible |= self.audio_pub.stopped_playback_restore.take().is_some();
            self.audio_pub.deferred_play = None;
        }
        if kinds.jam {
            visible |= self.session_grid.jam.keep_placement();
        }
        if kinds.sample_drop {
            visible |= self.browser.pending_sample_drop.take().is_some();
        }
        if kinds.console_clip_drop {
            visible |= self.retire_console_clip_drop();
        }
        self.midi_take_not_submitted(request);
        self.gain_take_not_submitted(request);
        self.native_automation_request_not_submitted(request, closed);
        self.automation_take_recovery_not_submitted(request, closed);
        if closed {
            visible |= self.cancel_new_preparation();
        }
        self.retire_unsubmitted_export(request);
        if let Request::BounceArrangement { control, .. }
        | Request::SaveLibraryItem { control, .. }
        | Request::CollectBouncedSamples { control, .. }
        | Request::PasteBounce { control, .. } = request
            && self
                .persistence
                .bounce_control
                .as_ref()
                .is_some_and(|active| active.same_job(control))
        {
            visible |= self.abandon_bounce();
        }
        clear_rejected_scene_duplicate(&mut self.session_grid.pending_scene_duplicate, request);
        if let Request::ImportAudioBatch { control, .. } = request
            && self
                .persistence
                .audio_batch
                .as_ref()
                .is_some_and(|active| std::sync::Arc::ptr_eq(active, control))
        {
            control.request_cancel();
            self.persistence.import_display = None;
            self.persistence.audio_batch = None;
            self.persistence.audio_batch_progress = None;
        }
        if kinds.browser_insertion {
            self.browser.insertion_flight = None;
        }
        if matches!(
            request,
            Request::SaveNew(_)
                | Request::CollectSamples(_)
                | Request::SaveVersion(_)
                | Request::SaveProjectAs { .. }
                | Request::SaveCurrent
                | Request::SaveCurrentWithFormatUpgrade { .. }
        ) {
            self.persistence.saving_project = false;
            self.cancel_open_after_save();
        }
        if request.is_project_open() {
            self.persistence.opening_project = false;
            self.persistence.open_progress = None;
        }
        if kinds.time_copy {
            self.midi_editor.pending_created_note_selection = None;
        }
        if kinds.time_range_move {
            visible |= self.refuse_time_range_move(request);
        }
        if kinds.trim {
            visible |= self.retire_pending_trim();
        }
        if kinds.loop_region {
            visible |= self.interaction.pending_loop.take().is_some();
        }
        if kinds.group_copy {
            visible |= self.pending_edits.pending_group_copy.take().is_some();
        }
        if kinds.group_selection {
            self.retire_group_selection();
        }
        if kinds.audio_events {
            visible |= self.retire_pending_audio_events();
        }
        if kinds.clip_loop {
            visible |= self.retire_pending_clip_loop();
        }
        if kinds.clip_detail {
            visible |= self.retire_clip_detail();
        }
        if kinds.bypass.is_some() {
            visible |= self.retire_unsubmitted_bypass(request);
        }
        if kinds.mixer_edit {
            visible |= self.retire_pending_mixer_edit();
        }
        if kinds.modulation_depth {
            visible |= self.retire_pending_modulation_depth();
        }
        if kinds.clip_move {
            visible |= self.retire_pending_clip_move();
        }
        if kinds.clip_paint {
            visible |= self.retire_pending_clip_paint();
        }
        if kinds.focal_brush {
            visible |= self.retire_pending_focal_brush();
        }
        if kinds.section {
            visible |= self.refuse_section(request);
        }
        if kinds.track_reorder {
            visible |= self.retire_pending_track_reorder();
        }
        if kinds.track_clipboard {
            visible |= self.pending_edits.pending_track_clipboard.take().is_some();
        }
        if let Some(id) = kinds.empty_track {
            visible |= self.retire_empty_track(id);
        }
        if kinds.device_duplicate {
            visible |= self.device_panel.pending_duplicate.take().is_some();
        }
        if kinds.duplicate {
            visible |= self.interaction.duplicate_intent.reject();
        }
        if kinds.midi_drag {
            visible |= self.retire_unsubmitted_midi_drag(request);
        }
        if kinds.fade {
            visible |= self.retire_pending_fade();
        }
        if kinds.locator_move {
            visible |= self.timeline_nav.locators.refuse();
        }
        if let Some(frame) = kinds.locator_add {
            visible |= self.timeline_nav.locators.refuse_add(frame);
        }
        if kinds.clip_gain {
            visible |= self.retire_clip_gain();
        }
        if kinds.clip_activation {
            visible |= self.retire_clip_activation();
        }
        if kinds.gain {
            visible |= self.retire_pending_gain();
        }
        if kinds.device_automation {
            visible |= self.retire_pending_device_automation();
        }
        if let Request::InsertPluginEffect(insertion) = request {
            visible |= self.retire_plugin_effect(&insertion.control, false, message);
        }
        if let Some(control) = request.builtin_device_insert_control() {
            visible |= self.retire_plugin_effect(control, false, message);
        }
        if kinds.project_rate {
            if let Some(message) = message {
                self.settings.project_rate.refused(message.into());
            } else {
                self.settings
                    .project_rate
                    .refused("audio recovery did not complete".into());
            }
            visible = true;
        }
        if kinds.project_target_gain {
            visible |= self.settings.project_target_gain.retire_pending();
        }
        if kinds.project_tempo {
            visible |= self.pending_edits.pending_project_tempo.take().is_some();
        }
        if kinds.drum_sampler {
            visible |= self.pending_edits.pending_drum_sampler.take().is_some();
        }
        visible
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests;

#[cfg(all(test, not(feature = "ui-test-support")))]
mod observation_tests {
    use super::*;

    #[test]
    fn recovery_reads_do_not_count_as_editor_mutations() {
        assert!(is_initial_observation(
            &Request::QueryFailedPluginAutomation { request_id: 7 }
        ));
        assert!(!is_initial_observation(&Request::ContinuePluginParameters));
        assert!(!is_initial_observation(
            &Request::ContinuePluginParameterConversion
        ));
        assert!(!is_initial_observation(&Request::Undo));
    }
}
