//! Root action handlers for navigation, clip/time editing, session launch, export, zoom, and tracks.

use super::super::device_automation::RangeEdit;
use super::super::session_navigation::Direction;
use super::super::{
    AddMidiClip, AddMidiTrack, AddTrack, CaptureAutomation, CaptureMidi, ClearSolo,
    ConsolidateSelection, CopyArrangementTime, CopyTimeSelection, CutArrangementTime,
    CutTimeSelection, DeleteArrangementTime, DeleteClip, DeleteSectionMarker,
    DuplicateArrangementTime, DuplicateClip, EditorView, ExportProject, FitTimeline,
    GroupSelection, InsertArrangementTime, InsertTimeSelection, IsolateSolo,
    KeepRollingAudioCapture, LoopSelection, MidiOctaveDown, MidiOctaveUp, MoveLeft, MoveRight,
    NextTrack, PanTimelineLeft, PanTimelineRight, PasteTimeSelection, PreviousTrack, Quit,
    QuitFromMenu, RegroupAudioLoop, RemoveTrack, SelectAllTrackClips, SetScopeEnd, SetScopeStart,
    SplitClip, ToggleFocalPoint, ToggleLoop, ToggleMute, ToggleReferenceAudition,
    ToggleRollingRecorderIsolation, ToggleSolo, TrimLeft, TrimRight, WaveformZoomIn,
    WaveformZoomOut, WaveformZoomReset, ZoomIn, ZoomOut,
};
use crate::diagnostics::ActionTraceContext as _;
use gpui::{Context, prelude::*};
use hex_project::Command;
use hex_session::service::Request as SessionRequest;

impl EditorView {
    pub(super) fn attach_timeline_actions(root: gpui::Div, cx: &mut Context<Self>) -> gpui::Div {
        root.on_action(cx.trace(|view, _: &MoveLeft, window, cx| {
            view.cancel_duplicate_chain();
            if view.move_selected_scope(Direction::Left, window) {
                cx.notify();
                return;
            }
            if !view.midi_editor.focus.is_focused(window)
                && !view.device_panel.sampler_parameter.is_text_editing()
                && view.device_panel.active
                && view.audio_detail.clip_view_open
                && super::super::device_panel::nudge_sampler_cursor(
                    view,
                    if window.modifiers().alt { -100 } else { -10 },
                )
            {
                cx.notify();
                return;
            }
            match super::super::session_navigation::arrow_target(
                view.mode,
                view.midi_editor.focus.is_focused(window),
            ) {
                super::super::session_navigation::ArrowTarget::Piano => {
                    view.navigate_piano_cursor(false);
                }
                super::super::session_navigation::ArrowTarget::Session => {
                    view.navigate_session(
                        super::super::session_navigation::Direction::Left,
                        window,
                        cx,
                    );
                }
                super::super::session_navigation::ArrowTarget::Arrangement => {
                    if let Some(clip) = view.selected_arrangement_midi_clip_data() {
                        view.nudge_midi_clip(clip, false, window.modifiers().secondary());
                    } else if let Some((_, clip, ..)) = view.selected_clip_data() {
                        view.nudge_audio_clip(clip, false, window.modifiers().secondary());
                    }
                }
            }
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &MoveRight, window, cx| {
            view.cancel_duplicate_chain();
            if view.move_selected_scope(Direction::Right, window) {
                cx.notify();
                return;
            }
            if !view.midi_editor.focus.is_focused(window)
                && !view.device_panel.sampler_parameter.is_text_editing()
                && view.device_panel.active
                && view.audio_detail.clip_view_open
                && super::super::device_panel::nudge_sampler_cursor(
                    view,
                    if window.modifiers().alt { 100 } else { 10 },
                )
            {
                cx.notify();
                return;
            }
            match super::super::session_navigation::arrow_target(
                view.mode,
                view.midi_editor.focus.is_focused(window),
            ) {
                super::super::session_navigation::ArrowTarget::Piano => {
                    view.navigate_piano_cursor(true);
                }
                super::super::session_navigation::ArrowTarget::Session => {
                    view.navigate_session(
                        super::super::session_navigation::Direction::Right,
                        window,
                        cx,
                    );
                }
                super::super::session_navigation::ArrowTarget::Arrangement => {
                    if let Some(clip) = view.selected_arrangement_midi_clip_data() {
                        view.nudge_midi_clip(clip, true, window.modifiers().secondary());
                    } else if let Some((_, clip, ..)) = view.selected_clip_data() {
                        view.nudge_audio_clip(clip, true, window.modifiers().secondary());
                    }
                }
            }
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &TrimLeft, window, cx| {
            view.cancel_duplicate_chain();
            if !view.midi_editor.focus.is_focused(window)
                && !view.device_panel.sampler_parameter.is_text_editing()
                && view.device_panel.active
                && view.audio_detail.clip_view_open
                && super::super::device_panel::nudge_sampler_cursor(view, -1)
            {
                cx.notify();
                return;
            }
            if view.midi_editor.focus.is_focused(window) {
                if view.midi_editor.selection.len() == 1 {
                    if let Some(note) = view.midi_editor.selection.primary()
                        && let Some(state) = view.state.as_ref()
                    {
                        view.update_note_field(
                            note,
                            state.revision,
                            view.project_generation,
                            super::super::midi::NoteField::Duration(-1),
                        );
                    }
                } else if view.midi_editor.selection.len() > 1 {
                    view.adjust_selected_group_current(
                        super::super::midi_group_drag::GroupParameter::Duration(-1),
                    );
                }
            } else if view.selected_midi_clip_data().is_some() {
                view.error = Some("midi clip trimming is not supported yet".into());
            } else if let Some((_, clip, ..)) = view.selected_clip_data() {
                view.enqueue(SessionRequest::Edit(Command::from(
                    hex_project::ClipCommand::TrimClipEndBy {
                        clip,
                        frames: -(view.step_frames() as i64),
                    },
                )));
            }
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &TrimRight, window, cx| {
            view.cancel_duplicate_chain();
            if !view.midi_editor.focus.is_focused(window)
                && !view.device_panel.sampler_parameter.is_text_editing()
                && view.device_panel.active
                && view.audio_detail.clip_view_open
                && super::super::device_panel::nudge_sampler_cursor(view, 1)
            {
                cx.notify();
                return;
            }
            if view.midi_editor.focus.is_focused(window) {
                if view.midi_editor.selection.len() == 1 {
                    if let Some(note) = view.midi_editor.selection.primary()
                        && let Some(state) = view.state.as_ref()
                    {
                        view.update_note_field(
                            note,
                            state.revision,
                            view.project_generation,
                            super::super::midi::NoteField::Duration(1),
                        );
                    }
                } else if view.midi_editor.selection.len() > 1 {
                    view.adjust_selected_group_current(
                        super::super::midi_group_drag::GroupParameter::Duration(1),
                    );
                }
            } else if view.selected_midi_clip_data().is_some() {
                view.error = Some("midi clip trimming is not supported yet".into());
            } else if let Some((_, clip, ..)) = view.selected_clip_data() {
                view.enqueue(SessionRequest::Edit(Command::from(
                    hex_project::ClipCommand::TrimClipEndBy {
                        clip,
                        frames: view.step_frames() as i64,
                    },
                )));
            }
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &super::super::CoarserGrid, _, cx| {
            view.step_adaptive_grid_density(true);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &super::super::FinerGrid, _, cx| {
            view.step_adaptive_grid_density(false);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &super::super::ToggleSnapGrid, _, cx| {
            view.toggle_snap_grid();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &CopyTimeSelection, window, cx| {
            if view.midi_editor.focus.is_focused(window) {
                view.copy_piano_notes();
            } else if !view.edit_automation_range(RangeEdit::Copy, window, cx)
                && !view.copy_section(window)
            {
                view.copy_time_selection(false, window);
            }
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &CutTimeSelection, window, cx| {
            if !view.edit_automation_range(RangeEdit::Cut, window, cx) && !view.cut_section(window)
            {
                view.copy_time_selection(true, window);
            }
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &PasteTimeSelection, window, cx| {
            if view.midi_editor.focus.is_focused(window) {
                view.paste_piano_notes();
            } else if !view.edit_automation_range(RangeEdit::Paste, window, cx)
                && !view.paste_section(window)
            {
                view.paste_time_selection(window);
            }
            cx.notify();
        }))
        .on_action(
            cx.trace(|view, _: &super::super::PasteOverSelection, window, cx| {
                view.paste_over_selection(window, cx);
                cx.notify();
            }),
        )
        .on_action(cx.trace(|view, _: &InsertTimeSelection, window, cx| {
            if !view.edit_automation_range(RangeEdit::Insert, window, cx)
                && !view.paste_arrangement_time(window)
            {
                view.insert_time_selection(window);
            }
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &CopyArrangementTime, window, cx| {
            if !view.edit_automation_range(RangeEdit::Copy, window, cx) {
                view.copy_arrangement_time(window);
            }
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &CaptureMidi, _, cx| {
            view.capture_midi(cx);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &CaptureAutomation, _, cx| {
            view.capture_automation(cx);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &CutArrangementTime, window, cx| {
            if !view.edit_automation_range(RangeEdit::Cut, window, cx) {
                view.cut_arrangement_time(window);
            }
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &DuplicateArrangementTime, window, cx| {
            if !view.edit_automation_range(RangeEdit::Duplicate, window, cx) {
                view.duplicate_arrangement_time(window);
            }
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &DeleteArrangementTime, window, cx| {
            if !view.selection_delete_blocked() {
                view.delete_arrangement_time(window);
            }
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &InsertArrangementTime, window, cx| {
            if view.has_arrangement_time_selection(window) {
                view.insert_arrangement_time(window);
                cx.notify();
            } else {
                cx.propagate();
            }
        }))
        .on_action(cx.trace(|view, _: &ToggleFocalPoint, window, cx| {
            view.toggle_focal_point(window, cx);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &DeleteSectionMarker, window, cx| {
            if !view.delete_section_kind(true, window) {
                cx.propagate();
            }
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &RegroupAudioLoop, window, cx| {
            view.group_selected_clips(window, true);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &GroupSelection, window, cx| {
            if crate::diagnostics::actions_enabled(cx) {
                crate::diagnostics::record_group_selection(cx, &view.group_selection_route(window));
            }
            if view.audio_detail.focus.is_focused(window) {
                view.event_group_selected();
            } else if view.section_has_focus(window) {
                if !view.merge_sections(window) {
                    cx.propagate();
                }
            } else if matches!(
                view.focused_header_target(window),
                Some(super::super::track_name::Target::Track(_))
            ) && !view.recording.computer_keyboard.accepts_key("g")
            {
                if let Some(tracks) = view.track_group_membership(None)
                    && let Some(revision) = view.state.as_ref().map(|state| state.revision)
                {
                    view.perform_track_group(
                        view.project_generation,
                        revision,
                        Command::from(hex_project::TrackCommand::GroupTracks {
                            tracks,
                            name: "group".into(),
                        }),
                        window,
                        cx,
                    );
                }
            } else if view.mode == super::super::EditorMode::Arrangement
                && view.focus.is_focused(window)
            {
                view.group_selected_clips(window, false);
            } else {
                cx.propagate();
            }
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &ConsolidateSelection, window, cx| {
            if view.mode == super::super::EditorMode::Arrangement && view.focus.is_focused(window) {
                view.consolidate_selected_clips(window);
            } else {
                cx.propagate();
            }
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &DeleteClip, window, cx| {
            if view.selection_delete_blocked() {
                return;
            }
            if view.delete_locator(window) {
                cx.notify();
                return;
            }
            if view.delete_automation_point(window, cx) {
                return;
            }
            if view.delete_section(window) {
                cx.notify();
                return;
            }
            if view.delete_time_selection(window) || view.delete_cell_block(window) {
                cx.notify();
                return;
            }
            let target = super::super::session_grid::resolve_delete_target(
                view.state.as_ref().map(|state| state.project.as_ref()),
                view.mode,
                view.midi_editor.focus.is_focused(window),
                !view.midi_editor.selection.is_empty(),
                view.session_grid.selected_cell,
                view.session_grid.selected_scene,
                view.selected_clip,
            );
            match target {
                Some(super::super::session_grid::DeleteTarget::MidiNotes) => {
                    view.remove_selected_note();
                }
                Some(super::super::session_grid::DeleteTarget::SessionCell { track, scene }) => {
                    if view.enqueue(SessionRequest::Edit(Command::from(
                        hex_project::ClipCommand::ClearSessionCell { track, scene },
                    ))) {
                        view.cancel_duplicate_chain();
                        view.cancel_midi_note_gesture();
                        view.selected_clip = None;
                    }
                }
                Some(super::super::session_grid::DeleteTarget::SessionScene(scene)) => {
                    if view.enqueue(SessionRequest::Edit(Command::from(
                        hex_project::ClipCommand::RemoveScene(scene),
                    ))) {
                        view.cancel_duplicate_chain();
                        view.cancel_midi_note_gesture();
                        view.session_grid.selected_scene = None;
                        view.session_grid.selected_cell = None;
                        view.selected_clip = None;
                        view.midi_editor.selection.clear();
                    }
                }
                // A focused track header owns Delete; a clip selection
                // retained beside it is never its target.
                Some(super::super::session_grid::DeleteTarget::ArrangementClip(_))
                    if view.track_header_focused(window) => {}
                Some(super::super::session_grid::DeleteTarget::ArrangementClip(clip)) => {
                    let command = if view.selected_midi_clip_data().is_some() {
                        Command::from(hex_project::MidiCommand::RemoveMidiClip(clip))
                    } else {
                        Command::from(hex_project::ClipCommand::RemoveClip(clip))
                    };
                    if view.enqueue(SessionRequest::Edit(command)) {
                        view.cancel_duplicate_chain();
                        view.cancel_midi_note_gesture();
                        view.selected_clip = None;
                    }
                }
                None => {}
            }
            cx.notify();
        }))
        .on_action(cx.trace(
            |view, action: &super::super::SelectedConsoleAction, window, cx| {
                if super::super::session_navigation::session_editor_has_focus(
                    view.mode,
                    view.midi_editor.focus.is_focused(window),
                ) {
                    view.trigger_console_action(action.0);
                    cx.notify();
                }
            },
        ))
        .on_action(cx.trace(
            |view, _: &super::super::LaunchSessionSelection, window, cx| {
                if super::super::session_navigation::session_editor_has_focus(
                    view.mode,
                    view.midi_editor.focus.is_focused(window),
                ) {
                    view.launch_session_selection();
                }
                cx.notify();
            },
        ))
        .on_action(cx.trace(
            |view, _: &super::super::DuplicateTracksWithoutClips, window, cx| {
                if !view.recording.computer_keyboard.accepts_key("d")
                    && (view.track_clipboard_shortcut(
                        window,
                        super::super::track_clipboard::Shortcut::Duplicate {
                            without_clips: true,
                        },
                    ) || view.duplicate_as_loop(window))
                {
                    cx.notify();
                }
            },
        ))
        .on_action(cx.trace(|view, _: &DuplicateClip, window, cx| {
            view.duplicate_key(
                super::super::duplicate::DuplicateKind::Independent,
                window,
                cx,
            );
        }))
        .on_action(
            cx.trace(|view, _: &super::super::DuplicateAliasClip, window, cx| {
                view.duplicate_key(super::super::duplicate::DuplicateKind::Alias, window, cx);
            }),
        )
        .on_action(cx.trace(|view, _: &super::super::AddLocator, window, cx| {
            view.add_locator(window);
            cx.notify();
        }))
        .on_action(
            cx.trace(|view, _: &super::super::PreviousLocator, window, cx| {
                view.navigate_locator(false, window);
                cx.notify();
            }),
        )
        .on_action(cx.trace(|view, _: &super::super::NextLocator, window, cx| {
            view.navigate_locator(true, window);
            cx.notify();
        }))
        .on_action(
            cx.trace(|view, _: &super::super::MakeClipUnique, window, cx| {
                if view.focus.is_focused(window)
                    && !view.track_header_focused(window)
                    && !view
                        .interaction
                        .selection_intent_epoch
                        .is_some_and(|epoch| {
                            view.pending_edits.track_clipboard_context
                                == Some((view.project_generation, epoch))
                        })
                    && !view.recording.computer_keyboard.accepts_key("i")
                    && !window.context_stack().iter().any(|context| {
                        context.contains("hex_text_editing")
                            || context.contains("hex_audio_events")
                            || context.contains("hex_midi")
                            || context.contains("hex_device_selection")
                    })
                {
                    view.make_selected_clips_unique();
                    cx.notify();
                }
            }),
        )
        .on_action(cx.trace(|view, _: &super::super::MoveSceneUp, window, cx| {
            if super::super::session_navigation::session_editor_has_focus(
                view.mode,
                view.midi_editor.focus.is_focused(window),
            ) {
                view.move_selected_scene(super::super::session_navigation::Direction::Up);
            }
            cx.notify();
        }))
        .on_action(
            cx.trace(|view, _: &super::super::MoveSceneDown, window, cx| {
                if super::super::session_navigation::session_editor_has_focus(
                    view.mode,
                    view.midi_editor.focus.is_focused(window),
                ) {
                    view.move_selected_scene(super::super::session_navigation::Direction::Down);
                }
                cx.notify();
            }),
        )
        .on_action(cx.trace(|view, _: &SplitClip, window, cx| {
            view.split_action(window, cx);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &ExportProject, window, cx| {
            view.export_dialog(window, cx);
            cx.notify();
        }))
        .on_action(
            cx.trace(|view, _: &super::super::BounceToNewTracks, window, cx| {
                view.bounce_arrangement_selection(window, false, false);
                cx.notify();
            }),
        )
        .on_action(
            cx.trace(|view, _: &super::super::BounceAndMuteSources, window, cx| {
                if !view.arm_drag_bounce() {
                    view.bounce_arrangement_selection(window, true, false);
                }
                cx.notify();
            }),
        )
        .on_action(
            cx.trace(|view, _: &super::super::BounceMixedRange, window, cx| {
                view.bounce_arrangement_selection(window, false, true);
                cx.notify();
            }),
        )
        .on_action(cx.trace(
            |view, _: &super::super::BounceMixedRangeAndMute, window, cx| {
                view.handle_shift_b_down(window);
                cx.notify();
            },
        ))
        .on_action(cx.trace(|view, _: &LoopSelection, window, cx| {
            view.loop_selection_key(window, cx);
            cx.notify();
        }))
        .on_action(cx.trace(
            |view, _: &super::super::ToggleObjectTimeSelection, window, cx| {
                if view.toggle_object_time_selection_key(window, cx) {
                    cx.notify();
                }
            },
        ))
        .on_action(cx.trace(|view, _: &SetScopeStart, window, cx| {
            view.set_scope_boundary_key(
                super::super::scope_bounds::ScopeBoundaryEdge::Start,
                window,
                cx,
            );
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &SetScopeEnd, window, cx| {
            view.set_scope_boundary_key(
                super::super::scope_bounds::ScopeBoundaryEdge::End,
                window,
                cx,
            );
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &ToggleLoop, window, cx| {
            view.toggle_active_loop_shortcut(window, cx);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &ZoomIn, _, cx| {
            view.zoom_timeline(true);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &ZoomOut, _, cx| {
            view.zoom_timeline(false);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &WaveformZoomIn, _, cx| {
            view.step_global_waveform_zoom(true);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &WaveformZoomOut, _, cx| {
            view.step_global_waveform_zoom(false);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &WaveformZoomReset, _, cx| {
            view.reset_global_waveform_zoom();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &super::super::ZoomToFit, window, cx| {
            if view.zoom_fit_toggle_key(window, cx) {
                cx.notify();
            } else {
                cx.propagate();
            }
        }))
        .on_action(
            cx.trace(|view, _: &super::super::PasteInPlace, window, cx| {
                if view.paste_in_place(window, cx) {
                    cx.notify();
                } else {
                    cx.propagate();
                }
            }),
        )
        .on_action(cx.trace(|view, _: &super::super::PasteBounce, window, cx| {
            if view.paste_bounce(window, cx) {
                cx.notify();
            } else {
                cx.propagate();
            }
        }))
        .on_action(cx.trace(|view, _: &FitTimeline, _, cx| {
            view.fit_timeline();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &PanTimelineLeft, _, cx| {
            view.pan_timeline(false);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &PanTimelineRight, _, cx| {
            view.pan_timeline(true);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &ToggleMute, window, cx| {
            if super::mute_key_blocked_by_context(&window.context_stack()) {
                return;
            }
            view.toggle_selected_tracks_mute();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &ToggleSolo, window, cx| {
            if super::solo_key_blocked_by_context(&window.context_stack()) {
                return;
            }
            if view.enter_automation_snap_from_window(window) {
                cx.notify();
                return;
            }
            view.toggle_selected_tracks_solo(false);
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &ToggleRollingRecorderIsolation, _, cx| {
            view.toggle_rolling_isolation();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &KeepRollingAudioCapture, _, cx| {
            view.keep_rolling_capture();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &ToggleReferenceAudition, window, cx| {
            if super::reference_audition_key_blocked_by_context(&window.context_stack())
                || view.is_free_text_naming()
            {
                return;
            }
            view.toggle_reference_audition(cx);
        }))
        .on_action(cx.trace(|view, _: &IsolateSolo, window, cx| {
            if super::solo_key_blocked_by_context(&window.context_stack()) {
                return;
            }
            if view.enter_automation_snap_from_window(window) {
                cx.notify();
                return;
            }
            view.isolate_selected_tracks_solo();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &ClearSolo, window, cx| {
            if super::solo_key_blocked_by_context(&window.context_stack()) {
                return;
            }
            view.clear_all_solos();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &PreviousTrack, window, cx| {
            if view.move_selected_scope(Direction::Up, window) {
                cx.notify();
                return;
            }
            match super::super::session_navigation::arrow_target(
                view.mode,
                view.midi_editor.focus.is_focused(window),
            ) {
                super::super::session_navigation::ArrowTarget::Piano => {
                    view.transpose_selected_note(true);
                }
                super::super::session_navigation::ArrowTarget::Session => {
                    view.navigate_session(
                        super::super::session_navigation::Direction::Up,
                        window,
                        cx,
                    );
                }
                super::super::session_navigation::ArrowTarget::Arrangement => {
                    view.select_neighbor_track(false, window, cx);
                }
            }
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &NextTrack, window, cx| {
            if view.move_selected_scope(Direction::Down, window) {
                cx.notify();
                return;
            }
            match super::super::session_navigation::arrow_target(
                view.mode,
                view.midi_editor.focus.is_focused(window),
            ) {
                super::super::session_navigation::ArrowTarget::Piano => {
                    view.transpose_selected_note(false);
                }
                super::super::session_navigation::ArrowTarget::Session => {
                    view.navigate_session(
                        super::super::session_navigation::Direction::Down,
                        window,
                        cx,
                    );
                }
                super::super::session_navigation::ArrowTarget::Arrangement => {
                    view.select_neighbor_track(true, window, cx);
                }
            }
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &MidiOctaveUp, window, cx| {
            if view.midi_editor.focus.is_focused(window) {
                view.transpose_selected_note_by(12);
            }
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &MidiOctaveDown, window, cx| {
            if view.midi_editor.focus.is_focused(window) {
                view.transpose_selected_note_by(-12);
            }
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &AddTrack, _, cx| {
            view.add_track();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &AddMidiTrack, _, cx| {
            view.add_midi_track();
            cx.notify();
        }))
        .on_action(cx.trace(|view, _: &AddMidiClip, _, cx| {
            view.add_midi_clip();
            cx.notify();
        }))
        .on_action(
            cx.trace(|view, _: &super::super::RemoveEmptyTracks, window, cx| {
                view.confirm_track_cleanup(window, cx);
                cx.notify();
            }),
        )
        .on_action(cx.trace(|view, _: &RemoveTrack, _, cx| {
            view.remove_track(cx);
            cx.notify();
        }))
        .on_action(
            cx.trace(|view, _: &super::super::RemoveHeaderTracks, window, cx| {
                view.remove_header_tracks(window, cx);
                cx.notify();
            }),
        )
        .on_action(cx.trace(
            |view, _: &super::super::SelectAllHeaderTracks, window, cx| {
                if view.select_all_header_tracks(window) {
                    cx.notify();
                }
            },
        ))
        .on_action(cx.trace(|view, _: &SelectAllTrackClips, window, cx| {
            if view.select_all_clips_on_primary_track(window) {
                cx.notify();
            } else {
                cx.propagate();
            }
        }))
        .on_action(cx.trace(|view, _: &Quit, window, cx| {
            view.request_quit(window, cx);
        }))
        .on_action(cx.trace(|view, _: &QuitFromMenu, window, cx| {
            view.request_quit(window, cx);
        }))
        .on_action(
            cx.trace(|view, _: &super::super::InstallUpdateOnQuit, _, cx| {
                view.select_update(crate::UpdateAction::InstallOnQuit, cx);
            }),
        )
        .on_action(
            cx.trace(|view, _: &super::super::SaveAndRestartForUpdate, _, cx| {
                view.select_update(crate::UpdateAction::SaveAndRestart, cx);
            }),
        )
        .on_action(cx.trace(|view, _: &super::super::CancelUpdate, _, cx| {
            view.cancel_requested_update(cx);
        }))
    }
}
