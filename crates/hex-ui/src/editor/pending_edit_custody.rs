//! Unified pending-edit receipt custody for `EditorView`.
//!
//! Consolidates every ordinary pending-edit preview category behind a single
//! exhaustive [`PendingEditCategory`] registry backed by
//! [`hex_ui_model::pending_edit::PendingReceiptRegistry`].
//!
//! - [`EditorView::observe_pending_edit_completions`] reconciles all pending
//!   previews in one ordered pass inside [`EditorView::receive`].
//! - [`EditorView::retire_all_pending_edits_on_disconnect`] retires every
//!   active pending preview atomically when the session worker disconnects.
//! - [`EditorView::retire_all_abandoned_edits`] retires every abandonable
//!   preview when the worker queue is idle.
//!
//! Adding a new [`PendingEditCategory`] without handling it in disconnect or
//! abandonment is a compile-time exhaustive-match error.

use super::{
    EditorView, audio_event_editor, duplicate, edit_cursor, group_copy, midi_created_selection,
    midi_pending_drag, midi_step,
    pending_edit::{PendingReceiptRegistry, Receipt},
    track_clipboard, track_defaults,
};
use hex_project::ClipId;
use hex_session::service::{Event, ViewState};
use std::sync::Arc;

/// Exhaustive catalog of every ordinary pending-edit display custody owner in `EditorView`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(in crate::editor) enum PendingEditCategory {
    ClipCuts,
    MidiCreatedNoteSelection,
    MidiStep,
    Trim,
    DuplicateIntent,
    TimeRangeMove,
    AheadTimeRangeMove,
    TrackClipboard,
    EmptyTracks,
    LocatorAdds,
    LocatorMove,
    GroupCopy,
    CommittedPasteView,
    CommittedTimeRangeCopyView,
    ClipDetail,
    AudioEvents,
    ClipLoop,
    Bypass,
    MixerEdit,
    ModulationTargetDrag,
    ModulationDepth,
    AudioLoopGesture,
    ClipMove,
    ConsoleClipDrop,
    ClipPaint,
    FocalBrush,
    Section,
    TrackReorder,
    MidiDrag,
    Fade,
    ClipGain,
    ClipActivation,
    Gain,
    DeviceAutomation,
    EqCreations,
    DeviceDuplicate,
    LoopRail,
    SectionLaunchAfterLoop,
    BrowserInsertions,
    SampleDrop,
    ProjectRate,
    ProjectTargetGain,
    ProjectTempo,
    DrumSampler,
}

impl PendingEditCategory {
    /// Complete ordered list of every category retired on session worker disconnect.
    pub(in crate::editor) const ALL: &'static [Self] = &[
        Self::ClipCuts,
        Self::MidiCreatedNoteSelection,
        Self::MidiStep,
        Self::Trim,
        Self::DuplicateIntent,
        Self::TimeRangeMove,
        Self::AheadTimeRangeMove,
        Self::TrackClipboard,
        Self::EmptyTracks,
        Self::LocatorAdds,
        Self::LocatorMove,
        Self::GroupCopy,
        Self::CommittedPasteView,
        Self::CommittedTimeRangeCopyView,
        Self::ClipDetail,
        Self::AudioEvents,
        Self::ClipLoop,
        Self::Bypass,
        Self::MixerEdit,
        Self::ModulationTargetDrag,
        Self::ModulationDepth,
        Self::AudioLoopGesture,
        Self::ClipMove,
        Self::ConsoleClipDrop,
        Self::ClipPaint,
        Self::FocalBrush,
        Self::Section,
        Self::TrackReorder,
        Self::MidiDrag,
        Self::Fade,
        Self::ClipGain,
        Self::ClipActivation,
        Self::Gain,
        Self::DeviceAutomation,
        Self::EqCreations,
        Self::DeviceDuplicate,
        Self::LoopRail,
        Self::SectionLaunchAfterLoop,
        Self::BrowserInsertions,
        Self::SampleDrop,
        Self::ProjectRate,
        Self::ProjectTargetGain,
        Self::ProjectTempo,
        Self::DrumSampler,
    ];

    /// Subset of categories that support idle-queue abandonment retirement during tick.
    pub(in crate::editor) const ABANDONABLE: &'static [Self] = &[
        Self::Bypass,
        Self::MixerEdit,
        Self::ModulationDepth,
        Self::DuplicateIntent,
        Self::TrackClipboard,
        Self::EmptyTracks,
        Self::DeviceDuplicate,
        Self::GroupCopy,
        Self::LocatorAdds,
        Self::ClipDetail,
        Self::ClipMove,
        Self::MidiDrag,
        Self::Fade,
        Self::ClipGain,
        Self::ClipActivation,
    ];
}

/// Centralized pending-edit receipt registry and clipboard/cut/preview custody owned by [`EditorView`].
#[derive(Default)]
pub(in crate::editor) struct PendingEditCustody {
    pub(in crate::editor) registry: PendingReceiptRegistry<PendingEditCategory>,
    pub(in crate::editor) submitted_clip_cuts: Vec<Receipt>,
    pub(in crate::editor) pending_track_clipboard: Option<track_clipboard::Pending>,
    pub(in crate::editor) pending_empty_tracks: Vec<track_defaults::PendingEmptyTrack>,
    pub(in crate::editor) next_empty_track_id: u64,
    // Input context only: a committed cut can remove its focused header.
    // The next real selection intent or document generation invalidates it.
    pub(in crate::editor) track_clipboard_context: Option<(u64, u64)>,
    pub(in crate::editor) pending_group_copy: Option<group_copy::Pending>,
    pub(in crate::editor) committed_paste_view: Option<Arc<ViewState>>,
    pub(in crate::editor) committed_time_range_copy_view: Option<Arc<ViewState>>,
    pub(in crate::editor) pending_project_tempo: Option<super::tempo_input::PendingProjectTempo>,
    pub(in crate::editor) pending_drum_sampler: Option<super::device_panel::PendingDrumSampler>,
    // Once a move has been submitted, a callback may outrun its metadata even
    // after input is canceled. Keep conservative revision tracking until reset.
    pub(in crate::editor) clip_preview_may_apply: bool,
}

impl PendingEditCustody {
    pub(in crate::editor) fn enqueue(&mut self, category: PendingEditCategory, generation: u64) {
        self.registry.enqueue(category, generation);
    }

    pub(in crate::editor) fn mark_submitted(
        &mut self,
        category: PendingEditCategory,
        pending: usize,
    ) -> bool {
        self.registry.mark_submitted(category, pending)
    }

    pub(in crate::editor) fn retire_on_refusal(&mut self, category: PendingEditCategory) -> bool {
        self.registry.retire_key(category)
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn is_registered(&self, category: PendingEditCategory) -> bool {
        self.registry.is_pending(category)
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in crate::editor) fn active_count(&self) -> usize {
        self.registry.active_count()
    }
}

/// Ordered outcomes produced while reconciling pending-edit receipts in [`EditorView::receive`].
pub(in crate::editor) struct PendingEditOutcomes {
    pub(in crate::editor) cell_transfer: Option<super::console_clip_drag::CellTransfer>,
    pub(in crate::editor) audio_placement_selection: Option<audio_event_editor::PlacementSelection>,
    pub(in crate::editor) retry_clip_resize: Option<hex_session::service::Request>,
    pub(in crate::editor) clip_drop: Option<(edit_cursor::DropCursor, Option<ClipId>)>,
    pub(in crate::editor) midi_edit_audition: Option<midi_pending_drag::EditAudition>,
    pub(in crate::editor) retired_trim: Option<super::trim::RetiredTrimViewport>,
    pub(in crate::editor) loop_complete: bool,
    pub(in crate::editor) group_copy_intent: Option<group_copy::Pending>,
    pub(in crate::editor) midi_step_complete: Option<midi_step::Pending>,
    pub(in crate::editor) created_note_selection: Option<midi_created_selection::Completion>,
    pub(in crate::editor) duplicate_completion: Option<duplicate::Completion>,
    pub(in crate::editor) track_clipboard_completion: Option<track_clipboard::Completion>,
}

impl EditorView {
    /// Reconcile every ordinary pending-edit receipt against one ordered session `event`.
    /// Runs synchronously inside [`EditorView::receive`] alongside canonical state installation
    /// so released previews never flicker between terminal retirement and canonical paint.
    pub(in crate::editor) fn observe_pending_edit_completions(
        &mut self,
        event: &mut Event,
    ) -> PendingEditOutcomes {
        let mut console_drop_complete = event.project_replaced;
        self.pending_edits.registry.observe_with(
            self.project_generation,
            event.project_replaced,
            event.request_complete,
            |disposition| {
                use hex_ui_model::pending_edit::ReceiptKeyEvent::{Invalidated, Terminal};
                console_drop_complete |= matches!(
                    disposition,
                    Terminal(PendingEditCategory::ConsoleClipDrop)
                        | Invalidated(PendingEditCategory::ConsoleClipDrop)
                );
            },
        );
        let cell_transfer =
            if console_drop_complete && !event.project_replaced && event.error.is_none() {
                self.session_grid.pending_cell_transfer.take()
            } else {
                None
            };
        if console_drop_complete {
            if self.session_grid.pending_clip_drop.is_some()
                && !event.project_replaced
                && event.error.is_none()
                && let Some(hex_project::Created::Track(first)) = event.created
            {
                self.reveal_inserted_lanes(&event.state.project, first);
            }
            self.retire_console_clip_drop();
        }
        if event.project_replaced {
            self.session_grid.active_clip_drag = None;
            self.session_grid.clip_drag_preview = None;
        }
        let scalar_control_preview = self.audio_detail.clip_controls.has_scalar_preview();
        let play_start_control_preview = self.audio_detail.clip_controls.has_play_start_preview();
        if self
            .audio_detail
            .clip_controls
            .observe(self.project_generation, event)
        {
            if scalar_control_preview {
                self.set_held_gain_audition(None);
                self.service.retire_arrangement_gain_audition();
            }
            if play_start_control_preview {
                self.sync_held_play_start_audition();
                self.service.retire_arrangement_play_start_audition();
            }
            self.retire_sample_bpm_control();
            self.retire_warp_sliders();
        }
        let audio_placement_selection = self.audio_events_request_complete(event);
        let mut retry_clip_resize = self.clip_loop_request_complete(event);
        self.bypass_request_complete(event);
        self.mixer_edit_request_complete(event);
        self.modulation_depth_complete(event);
        let clip_drop = self.clip_move_request_complete(event);
        self.clip_paint_request_complete(event);
        self.focal_brush_request_complete(event);
        self.diagnostics
            .truncated_import
            .observe(self.project_generation, event);
        self.section_request_complete(event);
        self.settings
            .project_rate
            .observe(self.project_generation, event);
        self.settings
            .project_target_gain
            .observe(self.project_generation, event);
        if self
            .pending_edits
            .pending_project_tempo
            .as_mut()
            .is_some_and(|pending| pending.observe(self.project_generation, event))
        {
            self.pending_edits.pending_project_tempo = None;
        }
        if self
            .pending_edits
            .pending_drum_sampler
            .as_mut()
            .is_some_and(|pending| pending.observe(self.project_generation, event))
        {
            self.pending_edits.pending_drum_sampler = None;
        }
        self.track_reorder_complete(event);
        let audio_placement_selection =
            audio_placement_selection.or(self.sample_drop_complete(event));
        let midi_edit_audition = self.midi_drag_request_complete(event);
        self.advance_midi_origin_view(event);
        self.fade_request_complete(event);
        if event.project_replaced {
            self.interaction.expected_clip_preview = None;
            self.interaction.applied_clip_preview = None;
            self.pending_edits.clip_preview_may_apply = false;
            self.pending_requests.retain(|request| {
                self.timeline_nav
                    .locators
                    .queued_add_frame(request)
                    .is_none()
            });
        }
        self.timeline_nav
            .locators
            .observe(self.project_generation, event);
        self.clip_gain_complete(event);
        self.clip_activation_complete(event);
        self.gain_request_complete(event);
        self.gain_take_request_complete(event);
        self.device_automation_complete(event);
        self.eq_creation_request_complete(event);
        let retired_trim = self.trim_request_complete(event, &mut retry_clip_resize);
        let loop_complete = self.loop_request_complete(event);
        let group_copy_intent = self.group_copy_request_complete(event);
        let midi_step_complete = self.take_completed_midi_step(event);
        let created_note_selection = self.take_created_note_selection(event);
        let duplicate_completion = self.take_duplicate_completion(event);
        let track_clipboard_completion = self.take_track_clipboard_completion(event);
        self.observe_empty_track(event);
        PendingEditOutcomes {
            cell_transfer,
            audio_placement_selection,
            retry_clip_resize,
            clip_drop,
            midi_edit_audition,
            retired_trim,
            loop_complete,
            group_copy_intent,
            midi_step_complete,
            created_note_selection,
            duplicate_completion,
            track_clipboard_completion,
        }
    }

    /// Atomically retire every in-flight pending preview when the session worker disconnects.
    pub(in crate::editor) fn retire_all_pending_edits_on_disconnect(&mut self) -> bool {
        let mut visible_change = !self
            .pending_edits
            .registry
            .retire_all_on_disconnect()
            .is_empty();
        visible_change |= self.session_grid.jam.keep_placement();
        for &category in PendingEditCategory::ALL {
            visible_change |= self.retire_category_on_disconnect(category);
        }
        visible_change
    }

    fn retire_category_on_disconnect(&mut self, category: PendingEditCategory) -> bool {
        match category {
            PendingEditCategory::ClipCuts => {
                let had = !self.pending_edits.submitted_clip_cuts.is_empty();
                self.pending_edits.submitted_clip_cuts.clear();
                had
            }
            PendingEditCategory::MidiCreatedNoteSelection => {
                self.midi_editor.pending_created_note_selection = None;
                false
            }
            PendingEditCategory::MidiStep => {
                self.midi_editor.step.cancel_pending();
                false
            }
            PendingEditCategory::Trim => self.retire_pending_trim(),
            PendingEditCategory::DuplicateIntent => self.interaction.duplicate_intent.reject(),
            PendingEditCategory::TimeRangeMove => {
                self.interaction.pending_time_range_move.take().is_some()
            }
            PendingEditCategory::AheadTimeRangeMove => {
                self.interaction.ahead_time_range_move.take().is_some()
            }
            PendingEditCategory::TrackClipboard => {
                self.pending_edits.pending_track_clipboard.take().is_some()
            }
            PendingEditCategory::EmptyTracks => {
                let had = !self.pending_edits.pending_empty_tracks.is_empty();
                self.pending_edits.pending_empty_tracks.clear();
                had
            }
            PendingEditCategory::LocatorAdds => self.timeline_nav.locators.clear_adds(),
            PendingEditCategory::LocatorMove => self.timeline_nav.locators.refuse(),
            PendingEditCategory::GroupCopy => {
                self.pending_edits.pending_group_copy.take().is_some()
            }
            PendingEditCategory::CommittedPasteView => {
                self.pending_edits.committed_paste_view.take().is_some()
            }
            PendingEditCategory::CommittedTimeRangeCopyView => self
                .pending_edits
                .committed_time_range_copy_view
                .take()
                .is_some(),
            PendingEditCategory::ClipDetail => self.retire_clip_detail(),
            PendingEditCategory::AudioEvents => self.retire_pending_audio_events(),
            PendingEditCategory::ClipLoop => self.retire_pending_clip_loop(),
            PendingEditCategory::Bypass => self.clear_pending_bypass(),
            PendingEditCategory::MixerEdit => self.retire_pending_mixer_edit(),
            PendingEditCategory::ModulationTargetDrag => self.cancel_modulation_target_drag(),
            PendingEditCategory::ModulationDepth => self.retire_pending_modulation_depth(),
            PendingEditCategory::AudioLoopGesture => self.cancel_audio_loop_gesture(),
            PendingEditCategory::ClipMove => self.retire_pending_clip_move(),
            PendingEditCategory::ConsoleClipDrop => self.retire_console_clip_drop(),
            PendingEditCategory::ClipPaint => self.retire_pending_clip_paint(),
            PendingEditCategory::FocalBrush => self.retire_pending_focal_brush(),
            PendingEditCategory::Section => self.retire_pending_section(),
            PendingEditCategory::TrackReorder => self.retire_pending_track_reorder(),
            PendingEditCategory::MidiDrag => self.retire_pending_midi_drag(),
            PendingEditCategory::Fade => self.retire_pending_fade(),
            PendingEditCategory::ClipGain => self.retire_clip_gain(),
            PendingEditCategory::ClipActivation => self.retire_clip_activation(),
            PendingEditCategory::Gain => self.retire_pending_gain(),
            PendingEditCategory::DeviceAutomation => self.retire_pending_device_automation(),
            PendingEditCategory::EqCreations => self.retire_all_eq_creations(),
            PendingEditCategory::DeviceDuplicate => {
                self.device_panel.pending_duplicate.take().is_some()
            }
            PendingEditCategory::LoopRail => self.interaction.pending_loop.take().is_some(),
            PendingEditCategory::SectionLaunchAfterLoop => {
                self.interaction.section_launch_after_loop.take().is_some()
            }
            PendingEditCategory::BrowserInsertions => {
                self.browser.insertion_flight = None;
                let had = !self.browser.pending_insertions.is_empty();
                self.browser.pending_insertions.clear();
                had
            }
            PendingEditCategory::SampleDrop => self.browser.pending_sample_drop.take().is_some(),
            PendingEditCategory::ProjectRate => {
                if self.settings.project_rate.is_pending() {
                    self.settings
                        .project_rate
                        .refused("project worker stopped".into());
                    true
                } else {
                    false
                }
            }
            PendingEditCategory::ProjectTargetGain => self.settings.project_target_gain.clear_all(),
            PendingEditCategory::ProjectTempo => {
                self.pending_edits.pending_project_tempo.take().is_some()
            }
            PendingEditCategory::DrumSampler => {
                self.pending_edits.pending_drum_sampler.take().is_some()
            }
        }
    }

    /// Retire every abandonable pending preview when the session queue is idle.
    pub(in crate::editor) fn retire_all_abandoned_edits(&mut self) -> bool {
        let mut visible_change =
            if self.worker_requests_pending == 0 && self.pending_requests.is_empty() {
                !self.pending_edits.registry.retire_abandoned().is_empty()
            } else {
                false
            };
        for &category in PendingEditCategory::ABANDONABLE {
            visible_change |= self.retire_category_if_abandoned(category);
        }
        visible_change
    }

    fn retire_category_if_abandoned(&mut self, category: PendingEditCategory) -> bool {
        match category {
            PendingEditCategory::Bypass => self.retire_abandoned_bypass(),
            PendingEditCategory::MixerEdit => self.retire_abandoned_mixer_edit(),
            PendingEditCategory::ModulationDepth => self.retire_abandoned_modulation_depth(),
            PendingEditCategory::DuplicateIntent => self.retire_abandoned_duplicate(),
            PendingEditCategory::TrackClipboard => self.retire_abandoned_track_clipboard(),
            PendingEditCategory::EmptyTracks => self.retire_abandoned_empty_track(),
            PendingEditCategory::DeviceDuplicate => self.retire_abandoned_device_duplicate(),
            PendingEditCategory::GroupCopy => self.retire_abandoned_group_copy(),
            PendingEditCategory::LocatorAdds => self.retire_abandoned_locator_adds(),
            PendingEditCategory::ClipDetail => self.retire_abandoned_clip_detail(),
            PendingEditCategory::ClipMove => self.retire_abandoned_clip_move(),
            PendingEditCategory::MidiDrag => self.retire_abandoned_midi_drag(),
            PendingEditCategory::Fade => self.retire_abandoned_fade(),
            PendingEditCategory::ClipGain => self.retire_abandoned_clip_gain(),
            PendingEditCategory::ClipActivation => self.retire_abandoned_clip_activation(),
            // Non-abandonable categories have explicit lifecycle terminals or are retired on disconnect.
            PendingEditCategory::ClipCuts
            | PendingEditCategory::MidiCreatedNoteSelection
            | PendingEditCategory::MidiStep
            | PendingEditCategory::Trim
            | PendingEditCategory::TimeRangeMove
            | PendingEditCategory::AheadTimeRangeMove
            | PendingEditCategory::CommittedPasteView
            | PendingEditCategory::CommittedTimeRangeCopyView
            | PendingEditCategory::AudioEvents
            | PendingEditCategory::ClipLoop
            | PendingEditCategory::ModulationTargetDrag
            | PendingEditCategory::AudioLoopGesture
            | PendingEditCategory::ConsoleClipDrop
            | PendingEditCategory::ClipPaint
            | PendingEditCategory::FocalBrush
            | PendingEditCategory::LocatorMove
            | PendingEditCategory::Section
            | PendingEditCategory::TrackReorder
            | PendingEditCategory::Gain
            | PendingEditCategory::DeviceAutomation
            | PendingEditCategory::EqCreations
            | PendingEditCategory::LoopRail
            | PendingEditCategory::SectionLaunchAfterLoop
            | PendingEditCategory::BrowserInsertions
            | PendingEditCategory::SampleDrop
            | PendingEditCategory::ProjectRate
            | PendingEditCategory::ProjectTargetGain
            | PendingEditCategory::ProjectTempo
            | PendingEditCategory::DrumSampler => false,
        }
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use crate::editor::clip_drag_ui_test::{audio_project, editor_window};
    use gpui::{TestAppContext, VisualTestContext};

    #[gpui::test]
    fn delayed_ack_and_disconnect_retire_pending_custody_without_release_flicker(
        cx: &mut TestAppContext,
    ) {
        let (project, _, _, clip) = audio_project();
        let (window, editor) = editor_window(cx, project, Default::default());
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.run_until_parked();

        // Install a released pending clip activation + registry entries and run a full repaint.
        // While ACK is delayed, the preview must remain held with zero release flicker.
        editor.update(&mut visual, |view, cx| {
            let generation = view.project_generation;
            view.pending_edits
                .enqueue(PendingEditCategory::ClipActivation, generation);
            assert!(
                view.pending_edits
                    .mark_submitted(PendingEditCategory::ClipActivation, 2)
            );
            view.pending_edits
                .enqueue(PendingEditCategory::Fade, generation);
            assert!(
                view.pending_edits
                    .mark_submitted(PendingEditCategory::Fade, 1)
            );
            let mut receipt = super::super::pending_edit::Receipt::new(generation);
            assert!(receipt.submitted(1));
            view.interaction.pending_clip_activation = Some(
                super::super::activation::PendingClipActivation::for_test(clip, false, receipt),
            );
            view.pending_edits
                .submitted_clip_cuts
                .push(super::super::pending_edit::Receipt::new(generation));
            cx.notify();
        });
        visual.run_until_parked();

        // Completed repaint while delayed ACK is still pending: previews stay held!
        editor.read_with(&visual, |view, _| {
            assert!(
                view.pending_edits
                    .is_registered(PendingEditCategory::ClipActivation)
            );
            assert!(view.pending_edits.is_registered(PendingEditCategory::Fade));
            assert!(view.interaction.pending_clip_activation.is_some());
            assert_eq!(view.pending_edits.submitted_clip_cuts.len(), 1);
        });

        // Refusal retires only Fade while ClipActivation remains held across repaint.
        editor.update(&mut visual, |view, cx| {
            assert!(
                view.pending_edits
                    .retire_on_refusal(PendingEditCategory::Fade)
            );
            cx.notify();
        });
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(!view.pending_edits.is_registered(PendingEditCategory::Fade));
            assert!(
                view.pending_edits
                    .is_registered(PendingEditCategory::ClipActivation)
            );
            assert!(view.interaction.pending_clip_activation.is_some());
        });

        // Service disconnect atomically retires every remaining pending preview across all categories.
        editor.update(&mut visual, |view, cx| {
            assert!(view.retire_all_pending_edits_on_disconnect());
            cx.notify();
        });
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.pending_edits.active_count(), 0);
            assert!(view.interaction.pending_clip_activation.is_none());
            assert!(view.pending_edits.submitted_clip_cuts.is_empty());
        });
    }

    #[gpui::test]
    fn refuse_device_gesture_barriers_clears_save_and_open_persistence_flags(
        cx: &mut TestAppContext,
    ) {
        let (project, _, _, _) = audio_project();
        let (window, editor) = editor_window(cx, project, Default::default());
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.run_until_parked();

        editor.update(&mut visual, |view, _| {
            view.persistence.saving_project = true;
            view.persistence.opening_project = true;
            view.device_panel
                .gesture_barriers
                .push_back(hex_session::service::Request::SaveCurrent);
            view.device_panel
                .gesture_barriers
                .push_back(hex_session::service::Request::Open(
                    std::path::PathBuf::from("/tmp/nonexistent.hex"),
                ));
            view.refuse_device_gesture_barriers("device gesture busy");
        });

        editor.read_with(&visual, |view, _| {
            assert!(view.device_panel.gesture_barriers.is_empty());
            assert!(
                !view.persistence.saving_project,
                "saving_project must be cleared when SaveCurrent barrier is refused"
            );
            assert!(
                !view.persistence.opening_project,
                "opening_project must be cleared when Open barrier is refused"
            );
        });
    }

    #[gpui::test]
    fn disconnect_retires_submitted_mixer_edit_and_pending_project_rate(cx: &mut TestAppContext) {
        let (project, track, _, _) = audio_project();
        let (window, editor) = editor_window(cx, project, Default::default());
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.run_until_parked();

        editor.update(&mut visual, |view, _| {
            // Install an already-submitted mixer edit (not merely queued).
            view.install_submitted_mixer_edit_for_test(track);
            assert!(
                view.has_pending_mixer_recovery(),
                "expected pending mixer recovery"
            );
            // Install a submitted project sample-rate change.
            let generation = view.project_generation;
            view.settings
                .project_rate
                .install_pending_for_test(generation);
            assert!(
                view.settings.project_rate.is_pending(),
                "expected pending project_rate"
            );
            // Disconnect must retire BOTH even when already submitted.
            assert!(view.retire_all_pending_edits_on_disconnect());
        });

        editor.read_with(&visual, |view, _| {
            assert!(
                !view.has_pending_mixer_recovery(),
                "submitted mixer edit must retire on worker disconnect"
            );
            assert!(
                !view.settings.project_rate.is_pending(),
                "pending project rate must retire on worker disconnect"
            );
        });
    }

    #[gpui::test]
    fn early_enqueue_refusal_retires_clip_paint_preview_immediately(cx: &mut TestAppContext) {
        let (project, track, _, _) = audio_project();
        let (window, editor) = editor_window(cx, project, Default::default());
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.run_until_parked();

        let mut lane_point = None;
        editor.update(&mut visual, |view, _| {
            if let Some(lane) = view.timeline_caches.drag_lanes.get(&track).copied() {
                let x = lane.left + lane.width * 0.25;
                let y = lane.top + lane.height * 0.5;
                assert!(view.begin_clip_paint(x, y, false));
                let x2 = lane.left + lane.width * 0.5;
                assert!(view.update_clip_paint(x2, y, false));
                lane_point = Some((x2, y));
                // Force enqueue() to refuse early via pending_open_path.
                view.persistence.pending_open_path =
                    Some(std::path::PathBuf::from("/tmp/next.hex"));
                assert!(view.finish_clip_paint(x2, y, false));
            }
        });
        assert!(lane_point.is_some(), "expected a visible arrangement lane");
        editor.read_with(&visual, |view, _| {
            assert!(
                view.interaction.clip_paint_gesture.is_none(),
                "clip paint preview must retire immediately when enqueue refuses early"
            );
        });
    }
}
