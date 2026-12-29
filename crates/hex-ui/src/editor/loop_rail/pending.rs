//! One accepted loop intent, correlated with the existing worker FIFO.
//! Section focus is a view-only consequence of its successful canonical install,
//! guarded by the captured selection intent and current stable section scope.
use super::{EditorMode, EditorView, LoopRegion, PendingLoop, ScopeFollow};
use crate::editor::audio_admission::{AdmissionState, ProjectRevision};
use crate::editor::section_launch::CapturedSectionLaunch;
use hex_project::Command;
use hex_session::service::{Event, Request};

impl EditorView {
    pub(in crate::editor) fn pending_loop_region(&self) -> Option<LoopRegion> {
        self.interaction
            .pending_loop
            .filter(|pending| pending.generation == self.project_generation)
            .map(|pending| pending.region)
    }

    pub(in crate::editor) fn pending_loop_matches(&self, request: &Request) -> bool {
        self.interaction.pending_loop.is_some_and(|pending| {
            pending.generation == self.project_generation
                && pending.remaining.is_none()
                && match (pending.toggle, request) {
                    (true, Request::Edit(cmd))
                        if matches!(
                            cmd.as_track(),
                            Some(hex_project::TrackCommand::ToggleLoopRegion)
                        ) =>
                    {
                        true
                    }
                    (false, Request::Edit(cmd)) => matches!(
                        cmd.as_track(),
                        Some(hex_project::TrackCommand::SetLoopRegion {
                            start,
                            end,
                            enabled,
                        }) if (*start, *end, *enabled)
                            == (
                                pending.region.start(),
                                pending.region.end(),
                                pending.region.enabled(),
                            )
                    ),
                    _ => false,
                }
        })
    }

    pub(in crate::editor) fn loop_request_submitted(&mut self) {
        if let Some(pending) = self.interaction.pending_loop.as_mut() {
            pending.remaining = Some(self.worker_requests_pending);
        }
    }

    /// Earlier completions advance the count, never retire our displayed range.
    /// The caller clears a matching terminal only after installing its state.
    pub(in crate::editor) fn loop_request_complete(&mut self, event: &Event) -> bool {
        if event.project_replaced {
            self.interaction.scope_follow = ScopeFollow::Off;
            self.clear_scope_selection();
        }
        let Some(pending) = self.interaction.pending_loop.as_mut() else {
            return false;
        };
        if event.project_replaced || pending.generation != self.project_generation {
            self.interaction.pending_loop = None;
            return false;
        }
        if event.request_complete
            && let Some(remaining) = pending.remaining.as_mut()
        {
            *remaining = remaining.saturating_sub(1);
            return *remaining == 0;
        }
        false
    }

    pub(in crate::editor) fn submit_loop_preview(
        &mut self,
        generation: u64,
        region: LoopRegion,
    ) -> bool {
        self.submit_loop_intent(
            generation,
            region,
            Command::from(hex_project::TrackCommand::SetLoopRegion {
                start: region.start(),
                end: region.end(),
                enabled: region.enabled(),
            }),
        )
    }

    // Keep at most one outstanding move and the most recent repeated-key
    // destination. Never replace another gesture's worker receipt.
    pub(super) fn submit_scope_nudge(&mut self, region: LoopRegion) {
        if self.interaction.pending_loop.is_none()
            && !self.submit_loop_preview(self.project_generation, region)
        {
            return;
        }
        if let Some(pending) = self.interaction.pending_loop.as_mut() {
            pending.keyboard_target = Some(region);
        }
    }

    pub(in crate::editor) fn pending_recording_loop_toggle(&self) -> bool {
        self.interaction
            .pending_loop
            .is_some_and(|pending| pending.toggle && pending.generation == self.project_generation)
    }

    pub(in crate::editor) fn toggle_loop(&mut self) {
        if self.audio_pub.recovery.holds_loop_region() {
            return;
        }
        let command = Command::from(hex_project::TrackCommand::ToggleLoopRegion);
        // Predict the toggle only when no earlier edit can change its input.
        // Keep the command relative to the worker's actual loop in either case.
        let live_take = (self.recording.audio.permits_loop_toggle()
            || self.mixer_can_toggle_loop()
            || self.native_can_toggle_loop())
            && self.interaction.pending_loop.is_none()
            && !self.loop_worker_busy(true);
        if (!self.edit_pending() || live_take)
            && let Some(region) = self.state().and_then(|state| state.project.loop_region())
            && let Ok(preview) = LoopRegion::new(region.start(), region.end(), !region.enabled())
        {
            self.submit_loop_intent(self.project_generation, preview, command);
        } else {
            self.enqueue(Request::Edit(command));
        }
    }

    fn submit_loop_intent(
        &mut self,
        generation: u64,
        region: LoopRegion,
        command: Command,
    ) -> bool {
        if self.audio_pub.recovery.holds_loop_region() {
            return false;
        }
        self.interaction.pending_loop = Some(PendingLoop {
            generation,
            region,
            keyboard_target: None,
            follow_move: self.following_running_scope()
                && self
                    .state()
                    .and_then(|state| state.project.loop_region())
                    .is_some_and(|old| {
                        old.start() != region.start()
                            || (region.enabled() && old.end() != region.end())
                    }),
            toggle: matches!(
                command.as_track(),
                Some(hex_project::TrackCommand::ToggleLoopRegion)
            ),
            remaining: None,
            focus_intent: None,
            start_intent: None,
            launch: None,
        });
        if !self.enqueue(Request::Edit(command)) {
            self.interaction.pending_loop = None;
            return false;
        }
        true
    }

    pub(in crate::editor) fn submit_section_launch_loop(
        &mut self,
        launch: CapturedSectionLaunch,
        region: LoopRegion,
    ) {
        if self.submit_loop_preview(self.project_generation, region)
            && let Some(pending) = self.interaction.pending_loop.as_mut()
        {
            pending.launch = Some(launch);
        }
    }

    /// An accepted edit already targets the requested loop. Launch only after
    /// its own terminal installs the canonical loop, using the latest gesture.
    pub(in crate::editor) fn attach_launch_to_pending_loop(
        &mut self,
        launch: CapturedSectionLaunch,
    ) -> bool {
        if let Some(pending) = self.interaction.pending_loop.as_mut()
            && pending.generation == self.project_generation
            && launch.section.matches_loop(Some(pending.region))
        {
            pending.launch = Some(launch);
            return true;
        }
        false
    }

    pub(in crate::editor) fn pending_loop_launch(&self) -> bool {
        self.interaction
            .pending_loop
            .is_some_and(|pending| pending.launch.is_some())
    }

    pub(in crate::editor) fn cancel_pending_loop_launch(&mut self) {
        if let Some(pending) = self.interaction.pending_loop.as_mut() {
            pending.launch = None;
        }
    }

    pub(in crate::editor) fn submit_selection_loop_preview(
        &mut self,
        region: LoopRegion,
        section: bool,
    ) {
        let intent = self.interaction.selection_intent_epoch;
        if self.submit_loop_preview(self.project_generation, region)
            && let Some(pending) = self.interaction.pending_loop.as_mut()
        {
            pending.start_intent = intent;
            if section {
                pending.focus_intent = intent;
            }
        }
    }

    pub(in crate::editor) fn pending_selection_loop_has_newer_intent(&self) -> bool {
        self.interaction.pending_loop.is_some_and(|pending| {
            pending.start_intent.is_some()
                && pending.start_intent != self.interaction.selection_intent_epoch
        })
    }

    pub(in crate::editor) fn cancel_pending_loop_focus(&mut self) {
        if let Some(pending) = self.interaction.pending_loop.as_mut() {
            pending.focus_intent = None;
        }
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn pending_loop_has_focus_intent(&self) -> bool {
        self.interaction
            .pending_loop
            .is_some_and(|pending| pending.focus_intent.is_some())
    }

    /// Called only after the exact terminal's canonical snapshot is installed.
    pub(in crate::editor) fn loop_state_installed(&mut self, succeeded: bool) {
        let Some(pending) = self.interaction.pending_loop.take() else {
            return;
        };
        if !succeeded || pending.generation != self.project_generation {
            return;
        }
        if pending.toggle
            && let Some(state) = self.state.as_ref()
            && state.project.loop_region() == Some(pending.region)
        {
            self.recording
                .audio
                .loop_installed(pending.generation, state.revision, pending.region);
            self.recording
                .gain
                .loop_installed(pending.generation, state.revision);
            self.recording
                .native_automation
                .loop_installed(pending.generation, state.revision);
            self.observe_native_loop_source();
            self.editor_touch_loop_installed();
        }
        if pending.keyboard_target.is_some()
            && self.interaction.scope_selected
            && self.state().and_then(|state| state.project.loop_region()) == Some(pending.region)
        {
            self.place_locator_play_start(pending.region.start());
        }
        if let Some(launch) = pending.launch {
            self.section_loop_committed(launch);
        } else if let Some(target) = pending.keyboard_target
            && target != pending.region
            && !self.edit_pending()
            && self.state().and_then(|state| state.project.loop_region()) == Some(pending.region)
        {
            self.submit_scope_nudge(target);
        } else if pending.follow_move
            && self.following_running_scope()
            && let Some(state) = self.state()
            && state.project.loop_region() == Some(pending.region)
        {
            self.interaction.scope_follow = ScopeFollow::AwaitingAudio(ProjectRevision {
                generation: pending.generation,
                revision: state.revision,
            });
        }
        if pending.start_intent.is_some()
            && pending.start_intent == self.interaction.selection_intent_epoch
            && self
                .state
                .as_ref()
                .and_then(|state| state.project.loop_region())
                == Some(pending.region)
            && let Some(epoch) = pending.start_intent
        {
            self.interaction.selection_loop_start = Some((epoch, pending.region));
        }
        if self.mode != EditorMode::Arrangement
            || pending.focus_intent.is_none()
            || pending.focus_intent != self.interaction.selection_intent_epoch
            || self
                .state
                .as_ref()
                .and_then(|state| state.project.loop_region())
                != Some(pending.region)
            || self.section_loop_bounds()
                != Ok(Some((pending.region.start(), pending.region.end())))
        {
            return;
        }
        self.enable_arrangement_focus_strict();
    }

    fn following_running_scope(&self) -> bool {
        self.interaction.scope_follow.enabled()
            && self.mode == EditorMode::Arrangement
            && self
                .audio_status()
                .is_some_and(|status| status.playing.load(std::sync::atomic::Ordering::Acquire))
            && self.desired_playing(true)
            && self.audio_pub.deferred_record_pause.is_none()
            && !self.persistence.opening_project
            && !self.persistence.close_prompt_open
    }

    /// A scope edit and its audio handoff can finish in either order. Decide
    /// once, against the running cursor of the newly installed range.
    pub(in crate::editor) fn tick_scope_follow(&mut self) -> bool {
        let ScopeFollow::AwaitingAudio(project) = self.interaction.scope_follow else {
            return false;
        };
        let current = self.state().filter(|state| {
            self.project_generation == project.generation && state.revision == project.revision
        });
        let region = current.and_then(|state| state.project.loop_region());
        let rejected = self
            .audio_pub
            .audio_admission
            .current()
            .is_some_and(|admission| {
                admission.project == project
                    && matches!(admission.state, AdmissionState::Rejected(_))
            });
        if !self.following_running_scope()
            || region.is_none()
            || rejected
            || self.section_launch_waiting()
        {
            self.interaction.scope_follow = ScopeFollow::On;
            return false;
        }
        if self.applied_project_revision() != Some(project.revision) {
            return false;
        }
        self.interaction.scope_follow = ScopeFollow::On;
        if let Some(region) = region
            && !(region.enabled()
                && (region.start()..region.end()).contains(&self.cursor_position()))
        {
            self.request_seek(region.start());
            return true;
        }
        false
    }
}
