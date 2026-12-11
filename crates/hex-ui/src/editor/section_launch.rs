//! Launch a section with the quantized seek worker. W-click enables the
//! canonical Arrangement loop. A plain launch disables an enabled loop in
//! place and continues through the Arrangement from the section start.
//! A refused live loop handoff can still launch from the worker's committed
//! revision. Only the adjacent loop change can use the prior audible graph as
//! its quantization source, under the same fresh-runtime fence as a normal launch.
use super::{
    EditorView,
    audio_admission::{AdmissionState, ProjectRevision},
};
use hex_project::{LoopRegion, SectionId};
use hex_session::arrangement_seek::SectionLaunch;

gpui::actions!(hex_section_launch, [ActivateSectionLaunch]);
pub(super) fn bind_keys(cx: &mut gpui::App) {
    cx.bind_keys([gpui::KeyBinding::new(
        "enter",
        ActivateSectionLaunch,
        Some("hex_section_launch"),
    )]);
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum SectionLoopKey {
    #[default]
    Up,
    Held,
    Used,
    ForwardedToMidi,
}

/// One gesture's immutable playback law, retained by the existing loop receipt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CapturedSectionLaunch {
    pub section: SectionLaunch,
    pub note_chase: hex_engine::NoteChase,
}

pub(super) struct SectionLaunchAfterLoop {
    project: ProjectRevision,
    launch: CapturedSectionLaunch,
    expected_loop: Option<LoopRegion>,
}

impl EditorView {
    pub(super) fn has_arrangement_sections(&self) -> bool {
        self.mode == super::EditorMode::Arrangement
            && self
                .state
                .as_ref()
                .is_some_and(|state| !state.project.arrangement_sections().is_empty())
    }

    /// Delay the ordinary W shortcut until release so a section click can
    /// consume the held key without first looping the current selection.
    pub(super) fn section_loop_key_down(
        &mut self,
        event: &gpui::KeyDownEvent,
        window: &gpui::Window,
    ) -> bool {
        if event.keystroke.key != "w" || event.keystroke.modifiers != gpui::Modifiers::default() {
            return false;
        }
        if self.timeline_nav.section_loop_key == SectionLoopKey::ForwardedToMidi
            && !self.recording.computer_keyboard.enabled
        {
            self.timeline_nav.section_loop_key = SectionLoopKey::Up;
        }
        if self.timeline_nav.section_loop_key != SectionLoopKey::Up {
            return self.timeline_nav.section_loop_key != SectionLoopKey::ForwardedToMidi;
        }
        if event.is_held
            || !self.has_arrangement_sections()
            || self.midi_editor.focus.is_focused(window)
            || self.audio_detail.focus.is_focused(window)
        {
            return false;
        }
        let context = window.context_stack();
        if !context.iter().any(|key| key.contains("hex_editor"))
            || context.iter().any(|key| {
                key.contains("hex_text_editing")
                    || key.contains("hex_text_input")
                    || key.contains("hex_browser_search")
            })
        {
            return false;
        }
        if self.recording.computer_keyboard.enabled {
            let position = window.mouse_position();
            if !self.pointer_hits_section_launch(position.x.into(), position.y.into()) {
                // Preserve the musical key and its note-off while allowing the
                // user to move the pointer to a section before releasing W.
                self.timeline_nav.section_loop_key = SectionLoopKey::ForwardedToMidi;
                return false;
            }
        }
        self.timeline_nav.section_loop_key = SectionLoopKey::Held;
        true
    }

    pub(super) fn section_loop_key_up(
        &mut self,
        event: &gpui::KeyUpEvent,
        window: &gpui::Window,
        cx: &gpui::Context<Self>,
    ) -> bool {
        if event.keystroke.key != "w" {
            return false;
        }
        let prior = std::mem::take(&mut self.timeline_nav.section_loop_key);
        if prior == SectionLoopKey::Held && self.mode == super::EditorMode::Arrangement {
            self.loop_selection_key(window, cx);
        }
        matches!(prior, SectionLoopKey::Held | SectionLoopKey::Used)
    }

    pub(super) fn use_section_loop_key(&mut self) -> bool {
        if self.timeline_nav.section_loop_key == SectionLoopKey::Held {
            self.timeline_nav.section_loop_key = SectionLoopKey::Used;
        }
        self.timeline_nav.section_loop_key != SectionLoopKey::Up
    }

    pub(super) fn toggle_section_autoplay(&mut self) {
        self.timeline_nav.section_autoplay = !self.timeline_nav.section_autoplay;
        if !self.timeline_nav.section_autoplay
            && (self.section_launch_waiting()
                || self
                    .audio_pub
                    .prepared_seek
                    .as_ref()
                    .is_some_and(|seek| seek.kind.section().is_some())
                || self
                    .audio_pub
                    .latched_seek_intent
                    .as_ref()
                    .is_some_and(|seek| seek.kind.section().is_some()))
        {
            self.cancel_section_launch_wait();
            self.invalidate_prepared_seek();
        }
        self.status = if self.timeline_nav.section_autoplay {
            "section autoplay and loop on"
        } else {
            "section autoplay off"
        }
        .into();
    }

    pub(super) fn launch_arrangement_section(&mut self, id: SectionId) {
        if !self.timeline_nav.section_autoplay {
            return;
        }
        self.launch_section(id, true);
    }

    /// Explicit momentary action, independent of header-click autoplay mode.
    pub(super) fn launch_section(&mut self, id: SectionId, looped: bool) {
        let region = (|| {
            let state = self.state.as_ref().ok_or("section source is unavailable")?;
            let section = state
                .project
                .arrangement_section(id)
                .ok_or("section no longer exists")?;
            let tempo = state.project.tempo_map();
            let start = tempo
                .beat_to_frame(section.start())
                .map_err(|_| "section start exceeds playback timing")?;
            let end = tempo
                .beat_to_frame(section.end())
                .map_err(|_| "section end exceeds playback timing")?;
            LoopRegion::new(start, end, looped)
                .map_err(|_| "section must contain a positive playback interval")
        })();
        match region {
            Ok(region) => self.prepare_section_launch(SectionLaunch {
                region,
                quantization: self.session_grid.quantization,
            }),
            Err(error) => self.error = Some(error.into()),
        }
    }

    fn prepare_section_launch(&mut self, section: SectionLaunch) {
        if self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::VerifiedStreaming {
            self.error = Some("section playback is unavailable in verified streaming mode".into());
            return;
        }
        if self.audio_pub.audible_playback.is_none() || self.audio_status().is_none() {
            self.error = Some("section playback source is unavailable".into());
            return;
        }
        self.queue_normal_start(super::playback_settings::Start::Section { section });
    }

    /// Begin the loop transaction only after the original gesture captured its policy.
    pub(super) fn prepare_section_launch_with_note_chase(
        &mut self,
        section: SectionLaunch,
        note_chase: hex_engine::NoteChase,
    ) {
        if self.mode != super::EditorMode::Arrangement {
            self.error = Some("section playback requires arrangement view".into());
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let launch = CapturedSectionLaunch {
            section,
            note_chase,
        };
        let current = self.pending_loop_region().or(state.project.loop_region());
        self.interaction.section_launch_after_loop = None;
        if section.matches_loop(current) {
            if self.attach_launch_to_pending_loop(launch) {
                return;
            }
            // Consume a ready stopped launch in this input turn. Installing the
            // loop receipt itself marks playback as desired, so sample first.
            let from_stop = self
                .audio_status()
                .is_some_and(|status| !status.playing.load(std::sync::atomic::Ordering::Acquire))
                && !self.desired_playing(false);
            self.section_loop_committed(launch);
            if from_stop {
                self.tick_section_launch();
            }
            return;
        }
        let region = if section.region.enabled() {
            Some(section.region)
        } else {
            current.and_then(|current| LoopRegion::new(current.start(), current.end(), false).ok())
        };
        if let Some(region) = region {
            self.submit_section_launch_loop(launch, region);
        }
    }

    pub(super) fn section_loop_committed(&mut self, launch: CapturedSectionLaunch) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let expected_loop = state.project.loop_region();
        if !launch.section.matches_loop(expected_loop) {
            return;
        }
        self.interaction.section_launch_after_loop = Some(SectionLaunchAfterLoop {
            project: ProjectRevision {
                generation: self.project_generation,
                revision: state.revision,
            },
            launch,
            expected_loop,
        });
        self.wake_poll();
    }

    pub(super) fn section_can_replace_refused_loop(&self, section: SectionLaunch) -> bool {
        let (Some(state), Some(audible), Some(admission)) = (
            self.state.as_ref(),
            self.audio_pub.audible_playback.as_ref(),
            self.audio_pub.audio_admission.current(),
        ) else {
            return false;
        };
        admission.project.generation == self.project_generation
            && admission.project.revision == state.revision
            && matches!(admission.state, AdmissionState::Rejected(_))
            && admission.audio_revision.is_some_and(|revision| {
                self.audio_status()
                    .and_then(|status| status.rejected_revision())
                    == Some((
                        revision,
                        hex_engine::PlaybackHandoffRejection::SessionRuntime,
                    ))
            })
            && audible.project_generation == self.project_generation
            && self.applied_project_revision() == Some(audible.state.revision)
            && audible.state.revision.checked_add(1) == Some(state.revision)
            && section.matches_loop(state.project.loop_region())
            && !section.matches_loop(audible.state.project.loop_region())
    }

    pub(super) fn tick_section_launch(&mut self) -> bool {
        let Some(pending) = self.interaction.section_launch_after_loop.as_ref() else {
            return false;
        };
        if self.mode != super::EditorMode::Arrangement
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self
                .audio
                .as_ref()
                .is_none_or(|audio| !super::arrangement_seek::audio_ready_for_seek(&audio.control))
            || self.project_generation != pending.project.generation
            || self.state.as_ref().is_none_or(|state| {
                state.revision != pending.project.revision
                    || state.project.loop_region() != pending.expected_loop
            })
        {
            self.interaction.section_launch_after_loop = None;
            return true;
        }
        if self.applied_project_revision() != Some(pending.project.revision)
            && !self.section_can_replace_refused_loop(pending.launch.section)
        {
            if let Some(admission) = self.audio_pub.audio_admission.current()
                && admission.project == pending.project
                && let AdmissionState::Rejected(reason) = admission.state
            {
                self.interaction.section_launch_after_loop = None;
                self.error = Some(reason.into());
                return true;
            }
            return false;
        }
        let launch = pending.launch;
        self.interaction.section_launch_after_loop = None;
        self.request_section_launch_with_note_chase(launch.section, launch.note_chase);
        true
    }

    pub(super) fn section_launch_waiting(&self) -> bool {
        self.interaction.section_launch_after_loop.is_some() || self.pending_loop_launch()
    }

    pub(super) fn cancel_section_launch_wait(&mut self) {
        self.settings.playback.pending = None;
        self.interaction.section_launch_after_loop = None;
        self.cancel_pending_loop_launch();
    }
}

#[path = "section_launch/geometry.rs"]
mod geometry;
pub(super) use geometry::{ACTION_LEFT, ACTION_SIZE, ACTION_TOP, action_bounds};

#[cfg(all(test, feature = "ui-test-support"))]
pub(in crate::editor) fn test_section_loop_key(visual: &mut gpui::VisualTestContext, down: bool) {
    let keystroke = gpui::Keystroke::parse("w").unwrap();
    if down {
        visual.simulate_event(gpui::KeyDownEvent {
            keystroke,
            is_held: false,
        });
    } else {
        visual.simulate_event(gpui::KeyUpEvent { keystroke });
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
pub(in crate::editor) fn test_tap_loop_key(visual: &mut gpui::VisualTestContext) {
    test_section_loop_key(visual, true);
    test_section_loop_key(visual, false);
    visual.run_until_parked();
}

#[cfg(all(test, feature = "ui-test-support"))]
pub(in crate::editor) fn test_tap_loop_shortcut(visual: &mut gpui::VisualTestContext, key: &str) {
    if key == "w" {
        test_tap_loop_key(visual);
    } else {
        visual.simulate_keystrokes(key);
    }
}
