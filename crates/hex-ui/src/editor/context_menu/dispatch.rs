//! Context-menu item dispatch, navigation, overlay rendering, and target predicates.
use super::*;
use gpui::prelude::*;

impl EditorView {
    // Right-clicking outside the selection owns only the clicked audio.
    // The menu's revision and selection intent are checked before dispatch.
    fn normalization_targets(
        &self,
        clip: ClipId,
        event: Option<u64>,
    ) -> Vec<hex_project::NormalizeTarget> {
        use hex_project::NormalizeTarget;
        if let Some(id) = event {
            let selected = &self.audio_detail.event;
            if selected.selected_ids().any(|e| e == id) {
                return selected
                    .selected_ids()
                    .map(|id| NormalizeTarget {
                        clip,
                        event: Some(id),
                    })
                    .collect();
            }
        } else if let Some(state) = &self.state
            && state.project.clip(clip).is_some()
        {
            let selected = self.selected_clip_ids();
            if selected.contains(&clip) {
                return selected
                    .into_iter()
                    .filter(|&id| state.project.clip(id).is_some())
                    .map(|clip| NormalizeTarget { clip, event: None })
                    .collect();
            }
        }
        vec![NormalizeTarget { clip, event }]
    }

    pub(super) fn select_context_item(
        &mut self,
        action: EditorContextAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Opening the picker reuses the menu's anchor and focus for its draft.
        if !matches!(
            action,
            EditorContextAction::ClipColor {
                choice: ClipColorChoice::Open,
                ..
            }
        ) {
            self.dismiss_context_menu(window, cx);
        }
        match action {
            EditorContextAction::AudioEvent(action) => action.run(self, window, cx),
            EditorContextAction::FollowClipScope(action) => {
                action.run(self);
                cx.notify();
            }
            EditorContextAction::SetClipStart(action) => {
                action.run(self);
                cx.notify();
            }
            EditorContextAction::SetSceneMetronome {
                generation,
                revision,
                source,
            } => {
                self.set_scene_metronome(generation, revision, source);
                cx.notify();
            }
            EditorContextAction::Metronome {
                sound: hex_engine::playback::MetronomeSound::Pattern(pattern),
                ..
            } => self.open_metronome_pattern(pattern, window, cx),
            EditorContextAction::Metronome { sound, .. } => {
                self.choose_metronome_sound(sound);
            }
            EditorContextAction::RestartAudioEngine => {
                self.recover_audio();
                cx.notify();
            }
            EditorContextAction::HistoryPlayback(action) => {
                self.history_playback_menu_action(action, cx)
            }
            EditorContextAction::NoteChase(action) => self.note_chase_menu_action(action, cx),
            EditorContextAction::Tags(action) => self.perform_tag_action(action, window, cx),
            EditorContextAction::Automation(action) => {
                self.automation_menu_action(action, window, cx)
            }
            EditorContextAction::TakeLane {
                track,
                generation,
                revision,
                promotion,
            } => {
                if self.mode != super::super::EditorMode::Arrangement
                    || self.project_generation != generation
                    || self.state.as_ref().is_none_or(|s| s.revision != revision)
                    || self.edit_pending()
                {
                    self.error = Some("finish the current edit and reopen the take menu".into());
                } else {
                    let command = match promotion {
                        None => {
                            Command::from(hex_project::TrackCommand::AddTakeLane { target: track })
                        }
                        Some((target, start, end)) => {
                            Command::from(hex_project::ClipCommand::PromoteTakeRange {
                                lane: track,
                                target,
                                start,
                                end,
                            })
                        }
                    };
                    if self.enqueue(Request::Edit(command)) {
                        self.error = None;
                    }
                }
                cx.notify();
            }
            EditorContextAction::SaveDefaultTrack {
                track,
                generation,
                revision,
            } => {
                if generation == self.project_generation
                    && self.state.as_ref().is_some_and(|s| s.revision == revision)
                {
                    self.save_track_template(Some(track), cx);
                }
            }
            EditorContextAction::ClearDefaultTrack => self.save_track_template(None, cx),
            EditorContextAction::ExplainTrack {
                track,
                generation,
                revision,
            } => {
                if generation == self.project_generation
                    && self
                        .state
                        .as_ref()
                        .is_some_and(|s| s.revision == revision && s.project.track(track).is_some())
                {
                    self.explain_track(track, window, cx);
                }
            }
            EditorContextAction::Variations {
                generation,
                revision,
                clip,
            } => self.open_variation(generation, revision, clip, window, cx),
            EditorContextAction::NormalizeAudio {
                generation,
                revision,
                clip,
                event,
                intent,
            } => {
                if !self.edit_pending()
                    && intent == self.audio_event_selection_intent()
                    && !self.active_edit_blocks_context_command()
                    && self.project_generation == generation
                    && self.state.as_ref().is_some_and(|s| s.revision == revision)
                    && (event.is_none() || self.detail_clip_id() == Some(clip))
                {
                    let targets = self.normalization_targets(clip, event);
                    self.enqueue(Request::NormalizeAudio {
                        project_generation: generation,
                        revision,
                        targets,
                    });
                }
                cx.notify();
            }
            EditorContextAction::SliceSampler {
                generation,
                revision,
                clip,
            } => {
                if let Err(e) = self.slice_to_sampler(generation, revision, clip, cx) {
                    self.error = Some(e.into());
                }
                cx.notify();
            }
            EditorContextAction::Groove(action) if action.opens_pool() => {
                self.open_groove_pool(action, window, cx)
            }
            EditorContextAction::Groove(action) => self.groove_action(action, cx),
            EditorContextAction::ClipAlias(target) => {
                if !self.clip_alias_menu_current(&target) || self.edit_pending() {
                    return;
                }
                let console = self.state.as_ref().and_then(|s| {
                    s.project.session_cells().iter().find_map(|cell| {
                        if cell.track() != target.track {
                            return None;
                        }
                        match cell.content() {
                            hex_project::SessionCellContent::Midi(c) if c.id() == target.clip => {
                                Some((cell.scene(), true))
                            }
                            hex_project::SessionCellContent::Audio(c) if c.id() == target.clip => {
                                Some((cell.scene(), false))
                            }
                            _ => None,
                        }
                    })
                });
                if let Some((scene, midi)) = console {
                    if midi {
                        self.select_session_midi(target.track, scene, target.clip);
                    } else {
                        self.select_session_cell(target.track, scene);
                    }
                } else if !self.selected_clip_ids().contains(&target.clip) {
                    self.select_clip_header(
                        target.track,
                        target.clip,
                        gpui::Modifiers::default(),
                        window,
                        cx,
                    );
                }
                match target.operation {
                    ClipAliasOperation::Duplicate(kind) => self.duplicate_selected_with_kind(kind),
                    ClipAliasOperation::MakeUnique => self.make_selected_clips_unique(),
                    ClipAliasOperation::ApplySettings => {
                        self.enqueue(Request::Edit(Command::from(
                            hex_project::ClipCommand::ApplyClipSettingsToAliases(target.clip),
                        )));
                    }
                }
                cx.notify();
            }
            EditorContextAction::InputQuantization { generation, policy } => {
                if generation == self.project_generation {
                    self.set_input_quantization(policy);
                    cx.notify();
                }
            }
            EditorContextAction::LaunchQuantization {
                generation,
                quantization,
            } => {
                if generation == self.project_generation {
                    self.session_grid.quantization = quantization;
                    cx.notify();
                }
            }
            EditorContextAction::Section(action) => self.section_menu_action(action, window, cx),
            EditorContextAction::BrowserEntry(action, path, generation) => {
                self.browser_entry_action(action, path, generation, window, cx)
            }
            EditorContextAction::BrowserRating(path, kind, change) => {
                self.change_browser_rating(path, kind, change, cx)
            }
            EditorContextAction::NormalizeSample(path) => {
                self.confirm_sample_normalization(path, window, cx)
            }
            EditorContextAction::RevealPath(path) => self.reveal_browser_path(path, cx),
            EditorContextAction::ProjectStage(paths, stage) => {
                self.assign_project_stage(&paths, stage, cx)
            }
            EditorContextAction::LoadFirstSampler(target) => self.load_first_sampler(target, cx),
            EditorContextAction::CancelSamplerLoad { request_id } => {
                self.cancel_first_sampler_load(Some(request_id))
            }
            EditorContextAction::RemoveBrowserSource(source) => {
                self.remove_browser_source(source, window, cx);
            }
            EditorContextAction::RelocateBrowserPlace(path) => {
                self.prompt_relocate_browser_place(path, cx);
            }
            EditorContextAction::AdaptiveGrid {
                generation,
                density,
            } => {
                if generation == self.project_generation {
                    self.set_adaptive_grid_density(density);
                    cx.notify();
                }
            }
            EditorContextAction::WaveformDecibels {
                generation,
                enabled,
            } => {
                if generation == self.project_generation {
                    self.timeline_caches
                        .waveform_geometry_cache
                        .set_amplitude_scale(
                            super::super::waveform::WaveformAmplitudeScale::from_decibels(enabled),
                        );
                    cx.notify();
                }
            }
            EditorContextAction::WaveformZoomToggle { generation } => {
                if generation == self.project_generation {
                    self.toggle_global_waveform_zoom();
                    cx.notify();
                }
            }
            EditorContextAction::FollowScopeBar { generation } => {
                if generation == self.project_generation
                    && self.mode == super::super::EditorMode::Arrangement
                    && self
                        .state()
                        .is_some_and(|s| s.project.loop_region().is_some())
                {
                    self.interaction.scope_follow.toggle();
                    cx.notify();
                }
            }
            EditorContextAction::DeviceComparison(target) => {
                self.perform_device_comparison(target, cx)
            }
            EditorContextAction::AddModulator(action) => action.perform(self),
            EditorContextAction::AudioRateInput(action) => action.perform(self),
            EditorContextAction::DevicePreset(target) => {
                self.perform_device_preset_action(target, window, cx)
            }
            EditorContextAction::BounceTracks {
                generation,
                revision,
                tracks,
            } => {
                self.bounce_tracks_in_place(tracks.ids(), generation, revision);
                cx.notify();
            }
            EditorContextAction::RemoveClipSilence {
                generation,
                revision,
                clips,
                time_range,
                preview,
            } => self.perform_remove_clip_silence(
                super::super::silence_removal_settings::Target {
                    generation,
                    revision,
                    clips,
                    time_range,
                },
                preview,
                window,
                cx,
            ),
            EditorContextAction::ClearMutedClips {
                generation,
                revision,
                tracks,
                scope,
            } => self.perform_clear_muted_clips(generation, revision, tracks, scope, window, cx),
            EditorContextAction::TrackClipboard {
                generation,
                revision,
                action,
            } => self.start_track_clipboard(generation, revision, action),
            EditorContextAction::TrackGroup {
                generation,
                revision,
                command,
            } => self.perform_track_group(generation, revision, *command, window, cx),
            EditorContextAction::MoveTracksToGroup(action) => {
                self.perform_move_tracks_to_group(action, window, cx)
            }
            EditorContextAction::ClipFollow(action) => self.choose_clip_follow(action, window, cx),
            EditorContextAction::SceneLeadIn(action) => {
                self.choose_scene_lead_in(action, window, cx)
            }
            EditorContextAction::SceneRecall(action) => {
                self.choose_scene_recall(action, window, cx)
            }
            EditorContextAction::ConsolePad(action) => self.choose_console_pad(action, cx),
            EditorContextAction::PlaceIcon { path, id } => {
                self.set_browser_place_icon(path, id, cx)
            }
            EditorContextAction::SectionIcon { index, id } => {
                self.set_browser_section_icon(index, id, cx)
            }
            EditorContextAction::BrowserCollection { target, action } => {
                self.perform_browser_collection_action(&target, action, window, cx)
            }
            EditorContextAction::RenameTrackName {
                generation,
                revision,
                target,
            } => self.begin_captured_name(target, generation, revision, window, cx),
            EditorContextAction::TrackColor {
                generation,
                track,
                color,
            } => {
                if generation == self.project_generation
                    && self
                        .state
                        .as_ref()
                        .is_some_and(|s| s.project.track(track).is_some())
                {
                    self.enqueue(Request::Edit(Command::from(
                        hex_project::TrackCommand::SetTrackColor { track, color },
                    )));
                    cx.notify();
                }
            }
            EditorContextAction::ClipColor {
                generation,
                track,
                clip,
                choice,
            } => {
                if generation == self.project_generation
                    && self
                        .state
                        .as_ref()
                        .is_some_and(|s| clip_belongs_to_track(&s.project, track, clip))
                {
                    match choice {
                        ClipColorChoice::Open => self.open_clip_color_picker(track, clip, cx),
                        ClipColorChoice::UseTrack(draft) => {
                            self.commit_clip_color(&draft, ClipFlavor::Muted, cx);
                        }
                    }
                }
            }
            EditorContextAction::ProjectTargetGain {
                generation,
                target_db,
                open_settings,
            } => {
                if generation != self.project_generation {
                    return;
                }
                if open_settings {
                    self.open_theme_settings(window, cx);
                } else {
                    self.set_project_target_gain(target_db, cx);
                }
            }
            EditorContextAction::InsertScene {
                generation,
                revision,
                before,
            } => {
                self.insert_console_scene(before, generation, revision, cx);
            }
            EditorContextAction::SceneFollow {
                generation,
                revision,
                scene,
                action,
            } => {
                if self.session_callback_current(revision, generation) {
                    self.enqueue(Request::Edit(Command::from(
                        hex_project::ClipCommand::SetSceneFollowAction { scene, action },
                    )));
                }
                cx.notify();
            }
            EditorContextAction::ConsoleClipLoop {
                generation,
                revision,
                clip,
            } => {
                self.toggle_console_clip_loop(clip, revision, generation);
                cx.notify();
            }
            EditorContextAction::InsertReturn { generation } => {
                if generation != self.project_generation {
                    return;
                }
                let Some(state) = &self.state else {
                    return;
                };
                let count = state.project.return_tracks().len();
                if count >= hex_project::MAX_RETURN_TRACKS {
                    self.error = Some("return track limit reached".into());
                    cx.notify();
                    return;
                }
                let gain = match self.settings.track_defaults.captured_gain() {
                    Ok(gain) => gain,
                    Err(error) => {
                        self.error = Some(error.into());
                        cx.notify();
                        return;
                    }
                };
                if device_panel::enqueue_return_edit(
                    self,
                    Command::from(hex_project::TrackCommand::AddReturnTrackWithGain {
                        name: format!("return {}", count + 1),
                        gain,
                    }),
                    cx,
                ) {
                    self.error = None;
                }
                cx.notify();
            }
            EditorContextAction::InsertTrack(action) => {
                if action.generation != self.project_generation {
                    return;
                }
                let Some(state) = &self.state else {
                    return;
                };
                if action
                    .before_track
                    .is_some_and(|track| state.project.track(track).is_none())
                {
                    self.error = Some("track insertion anchor no longer exists".into());
                    cx.notify();
                    return;
                }
                self.insert_default_track(action.before_track);
                cx.notify();
            }
            EditorContextAction::UtilityMode(action) => {
                if action.generation != self.project_generation
                    || self.device_panel.owner != Some(action.owner)
                {
                    return;
                }
                let available = self
                    .state
                    .as_ref()
                    .is_some_and(|state| utility_device_exists(&state.project, action.device));
                if !available {
                    return;
                }
                let key = device_panel::ParameterKey {
                    device: action.device,
                    parameter: ParameterId::from_static(9),
                };
                let value = ParameterValue::Bool(action.mid_side);
                self.device_panel.pending_values.insert(key, value);
                if !self.enqueue_device_barrier(Request::SetDeviceParameter {
                    device: action.device,
                    parameter: key.parameter,
                    value,
                }) {
                    self.device_panel.pending_values.remove(&key);
                    self.error = Some("could not change mix width mode".into());
                }
                cx.notify();
            }
        }
    }

    pub(super) fn active_edit_blocks_context_command(&self) -> bool {
        self.tracks.name.is_editing()
            || self.interaction.clip_name_edit.is_some()
            || self.track_reorder_active()
            || self.track_resize_active()
            || self.interaction.active_clip_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.midi_editor.active_trim_drag.is_some()
            || self.interaction.active_fade_drag.is_some()
            || self.interaction.time_selection_gesture.is_some()
    }

    pub(in super::super) fn perform_remove_clip_silence(
        &mut self,
        target: super::super::silence_removal_settings::Target,
        preview: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_edit_blocks_context_command() {
            self.error = Some("finish the current edit before removing silence".into());
            cx.notify();
            return;
        }
        if !target.clips.is_empty()
            && target.time_range.is_none_or(|(start, end)| start < end)
            && target.generation == self.project_generation
            && self.state.as_ref().is_some_and(|state| {
                state.revision == target.revision
                    && target
                        .clips
                        .iter()
                        .all(|id| state.project.clip(*id).is_some())
            })
            && !self.edit_pending()
            && device_panel::finalize_controls(self, cx)
        {
            if preview {
                self.open_silence_preview(target, window, cx);
                return;
            }
            let config = self.settings.silence_removal.active_scan_config();
            self.focus.focus(window);
            self.enqueue(Request::RemoveClipSilence {
                action: hex_session::remove_silence::SilenceAction::Direct,
                project_generation: target.generation,
                revision: target.revision,
                clips: target.clips,
                time_range: target.time_range,
                config,
            });
            cx.notify();
        }
    }

    pub(in super::super) fn perform_clear_muted_clips(
        &mut self,
        generation: u64,
        revision: u64,
        tracks: hex_project::TrackSelectionIds,
        scope: hex_project::ClearMutedClipsScope,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_edit_blocks_context_command() {
            self.error = Some("finish the current edit before clearing muted clips".into());
            cx.notify();
            return;
        }
        let expected_mode = match scope {
            hex_project::ClearMutedClipsScope::Arrangement => super::super::EditorMode::Arrangement,
            hex_project::ClearMutedClipsScope::Session => super::super::EditorMode::Session,
        };
        if self.mode == expected_mode
            && generation == self.project_generation
            && self.state.as_ref().is_some_and(|state| {
                state.revision == revision
                    && state.project.muted_clip_count(&tracks, scope).unwrap_or(0) > 0
            })
            && !self.edit_pending()
            && device_panel::finalize_controls(self, cx)
        {
            self.focus.focus(window);
            self.enqueue(Request::Edit(Command::from(
                hex_project::ClipCommand::ClearMutedClips { tracks, scope },
            )));
            cx.notify();
        }
    }

    pub(in super::super) fn perform_track_group(
        &mut self,
        generation: u64,
        revision: u64,
        command: Command,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active_edit_blocks_context_command() {
            self.error = Some("finish the current edit before changing tracks".into());
            cx.notify();
            return;
        }
        if generation == self.project_generation
            && self
                .state
                .as_ref()
                .is_some_and(|state| state.revision == revision)
            && !self.edit_pending()
            && device_panel::finalize_controls(self, cx)
        {
            self.focus.focus(window);
            let auto_color = matches!(
                command.as_track(),
                Some(hex_project::TrackCommand::GroupTracks { .. })
            ) && self.settings.track_defaults.auto_color_group_tracks();
            self.enqueue(Request::Edit(command.with_auto_group_color(auto_color)));
            cx.notify();
        }
    }

    fn navigate_context_menu(&mut self, forward: bool, cx: &mut Context<Self>) {
        if let Some(menu) = &mut self.interaction.context_menu {
            let count = menu.items.len();
            if count > 0 {
                for _ in 0..count {
                    menu.selected = if forward {
                        (menu.selected + 1) % count
                    } else {
                        (menu.selected + count - 1) % count
                    };
                    if context_item_enabled(&menu.items[menu.selected]) {
                        break;
                    }
                }
                if menu.icon_grid.is_none() {
                    menu.scroll.scroll_to_item(menu.selected);
                }
            }
            cx.notify();
        }
    }

    fn clip_alias_menu_current(&self, target: &ClipAliasAction) -> bool {
        target.generation == self.project_generation
            && self.state.as_ref().is_some_and(|s| {
                s.revision == target.revision
                    && clip_belongs_to_track(&s.project, target.track, target.clip)
                    && (matches!(target.operation, ClipAliasOperation::Duplicate(_))
                        || s.project.clip_alias(target.clip).is_some())
            })
    }

    pub(in super::super) fn context_menu_overlay(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if self.interaction.context_menu.as_ref().is_some_and(|menu| {
            menu.items.iter().any(|item| match &item.action {
                EditorContextAction::AudioEvent(action) => !action.current(self),
                EditorContextAction::SetClipStart(action) => !action.current(self),
                EditorContextAction::FollowClipScope(action) => !action.current(self),
                EditorContextAction::HistoryPlayback(action) => {
                    !self.history_playback_menu_current(action)
                }
                EditorContextAction::NoteChase(action) => !self.note_chase_menu_current(action),
                EditorContextAction::Tags(action) => action.stale(self),
                EditorContextAction::Automation(action) => self.automation_action_stale(action),
                EditorContextAction::ClipAlias(target) => !self.clip_alias_menu_current(target),
                EditorContextAction::SetSceneMetronome {
                    generation,
                    revision,
                    ..
                } => {
                    self.project_generation != *generation
                        || self
                            .state
                            .as_ref()
                            .is_none_or(|state| state.revision != *revision)
                }
                EditorContextAction::Section(action) => self.section_menu_stale(action),
                EditorContextAction::LoadFirstSampler(target) => {
                    !self.first_sampler_target_current(target)
                }
                EditorContextAction::CancelSamplerLoad { request_id } => {
                    !self.first_sampler_pending_matches(*request_id)
                }
                EditorContextAction::DeviceComparison(target) => {
                    !super::super::device_comparison::current(self, target)
                }
                EditorContextAction::AddModulator(action) => !action.current(self),
                EditorContextAction::AudioRateInput(action) => !action.current(self),
                EditorContextAction::DevicePreset(target) => {
                    !super::super::device_preset::current(self, target)
                }
                EditorContextAction::ProjectStage(_, _) => !self.project_stages_available(),
                EditorContextAction::PlaceIcon { path, .. } => {
                    !self.browser_place_icon_assignable(path)
                }
                EditorContextAction::SectionIcon { index, .. } => {
                    !self.browser_section_icon_assignable(*index)
                }
                EditorContextAction::BrowserCollection { target, action } => {
                    !self.browser_collection_action_valid(target, *action)
                }
                EditorContextAction::RemoveBrowserSource(source) => {
                    !self.browser_source_removable(source)
                }
                EditorContextAction::RelocateBrowserPlace(path) => {
                    !self.browser_place_relocatable(path)
                }
                EditorContextAction::BounceTracks {
                    generation,
                    revision,
                    tracks,
                } => {
                    *generation != self.project_generation
                        || self.state.as_ref().is_none_or(|s| {
                            s.revision != *revision
                                || tracks
                                    .ids()
                                    .iter()
                                    .any(|track| s.project.track(*track).is_none())
                        })
                }
                EditorContextAction::TakeLane {
                    track,
                    generation,
                    revision,
                    ..
                }
                | EditorContextAction::SaveDefaultTrack {
                    track,
                    generation,
                    revision,
                }
                | EditorContextAction::ExplainTrack {
                    track,
                    generation,
                    revision,
                } => {
                    *generation != self.project_generation
                        || self.state.as_ref().is_none_or(|s| {
                            s.revision != *revision || s.project.track(*track).is_none()
                        })
                }
                EditorContextAction::NormalizeAudio {
                    generation,
                    revision,
                    clip,
                    event,
                    intent,
                } => {
                    *generation != self.project_generation
                        || *intent != self.audio_event_selection_intent()
                        || self.state.as_ref().is_none_or(|s| s.revision != *revision)
                        || (event.is_some() && self.detail_clip_id() != Some(*clip))
                }
                EditorContextAction::SliceSampler {
                    generation,
                    revision,
                    clip,
                } => {
                    self.mode != super::super::EditorMode::Arrangement
                        || *generation != self.project_generation
                        || self.state.as_ref().is_none_or(|s| {
                            s.revision != *revision || s.project.clip(*clip).is_none()
                        })
                }
                EditorContextAction::Variations {
                    generation,
                    revision,
                    clip,
                } => {
                    self.mode != super::super::EditorMode::Arrangement
                        || *generation != self.project_generation
                        || self.state.as_ref().is_none_or(|s| {
                            s.revision != *revision
                                || (s.project.clip(*clip).is_none()
                                    && s.project.midi_clip(*clip).is_none())
                        })
                }
                EditorContextAction::Groove(action) => !action.current(self),
                EditorContextAction::RemoveClipSilence {
                    generation,
                    revision,
                    clips,
                    ..
                } => {
                    *generation != self.project_generation
                        || self.state.as_ref().is_none_or(|s| {
                            s.revision != *revision
                                || clips.iter().any(|clip| s.project.clip(*clip).is_none())
                        })
                }
                EditorContextAction::ClearMutedClips {
                    generation,
                    revision,
                    tracks,
                    scope,
                } => {
                    let expected_mode = match *scope {
                        hex_project::ClearMutedClipsScope::Arrangement => {
                            super::super::EditorMode::Arrangement
                        }
                        hex_project::ClearMutedClipsScope::Session => {
                            super::super::EditorMode::Session
                        }
                    };
                    self.mode != expected_mode
                        || *generation != self.project_generation
                        || self.state.as_ref().is_none_or(|s| {
                            s.revision != *revision
                                || s.project.muted_clip_count(tracks, *scope).unwrap_or(0) == 0
                        })
                }
                EditorContextAction::TrackClipboard {
                    generation,
                    revision,
                    ..
                }
                | EditorContextAction::TrackGroup {
                    generation,
                    revision,
                    ..
                } => {
                    *generation != self.project_generation
                        || self.state.as_ref().is_none_or(|s| s.revision != *revision)
                }
                EditorContextAction::MoveTracksToGroup(action) => {
                    self.move_tracks_to_group_stale(action)
                }
                EditorContextAction::ClipFollow(action) => self.clip_follow_is_stale(action),
                EditorContextAction::SceneLeadIn(action) => self.scene_lead_in_is_stale(action),
                EditorContextAction::SceneRecall(action) => self.scene_recall_is_stale(action),
                EditorContextAction::ConsolePad(action) => self.console_pad_item_is_stale(action),
                EditorContextAction::InsertTrack(action) => {
                    action.generation != self.project_generation
                        || self.state.as_ref().is_none_or(|state| {
                            action
                                .before_track
                                .is_some_and(|track| state.project.track(track).is_none())
                        })
                }
                EditorContextAction::ClearDefaultTrack => {
                    !self.settings.track_defaults.has_template
                }
                EditorContextAction::InsertReturn { generation } => {
                    *generation != self.project_generation
                }
                EditorContextAction::AdaptiveGrid { generation, .. }
                | EditorContextAction::FollowScopeBar { generation }
                | EditorContextAction::WaveformDecibels { generation, .. }
                | EditorContextAction::WaveformZoomToggle { generation }
                | EditorContextAction::LaunchQuantization { generation, .. }
                | EditorContextAction::InputQuantization { generation, .. } => {
                    *generation != self.project_generation
                }
                EditorContextAction::InsertScene {
                    generation,
                    revision,
                    before,
                } => {
                    self.mode != super::super::EditorMode::Session
                        || *generation != self.project_generation
                        || self.state.as_ref().is_none_or(|state| {
                            state.revision != *revision
                                || before.is_some_and(|id| {
                                    !state.project.scenes().iter().any(|scene| scene.id() == id)
                                })
                        })
                }
                EditorContextAction::SceneFollow {
                    generation,
                    revision,
                    scene,
                    ..
                } => {
                    self.mode != super::super::EditorMode::Session
                        || *generation != self.project_generation
                        || self.state.as_ref().is_none_or(|state| {
                            state.revision != *revision
                                || !state
                                    .project
                                    .scenes()
                                    .iter()
                                    .any(|item| item.id() == *scene)
                        })
                }
                EditorContextAction::ConsoleClipLoop {
                    generation,
                    revision,
                    clip,
                } => {
                    self.mode != super::super::EditorMode::Session
                        || *generation != self.project_generation
                        || self.state.as_ref().is_none_or(|state| {
                            state.revision != *revision
                                || super::super::session_grid::console_clip_loops(
                                    &state.project,
                                    *clip,
                                )
                                .is_none()
                        })
                }
                EditorContextAction::RenameTrackName {
                    generation,
                    revision,
                    target,
                } => {
                    *generation != self.project_generation
                        || self.state.as_ref().is_none_or(|state| {
                            state.revision != *revision || target.name(&state.project).is_none()
                        })
                }
                EditorContextAction::TrackColor {
                    generation, track, ..
                } => {
                    *generation != self.project_generation
                        || self
                            .state
                            .as_ref()
                            .is_none_or(|s| s.project.track(*track).is_none())
                }
                EditorContextAction::ClipColor {
                    generation, track, clip, choice,
                } => {
                    *generation != self.project_generation
                        || self.state.as_ref().is_none_or(|s| {
                            !clip_belongs_to_track(&s.project, *track, *clip)
                                || matches!(choice, ClipColorChoice::UseTrack(draft) if draft.revision != s.revision)
                        })
                }
                EditorContextAction::UtilityMode(action) => {
                    let owner_matches = self.device_panel.owner == Some(action.owner);
                    let device_exists = self
                        .state
                        .as_ref()
                        .is_some_and(|state| utility_device_exists(&state.project, action.device));
                    !owner_matches || !device_exists || action.generation != self.project_generation
                }
                EditorContextAction::BrowserEntry(..)
                | EditorContextAction::BrowserRating(..)
                | EditorContextAction::NormalizeSample(_)
                | EditorContextAction::RevealPath(_)
                | EditorContextAction::Metronome { .. }
                | EditorContextAction::RestartAudioEngine => false,
                EditorContextAction::ProjectTargetGain { generation, .. } => {
                    *generation != self.project_generation
                }
            })
        }) {
            self.dismiss_context_menu(window, cx);
            return None;
        }
        self.interaction.context_menu.as_ref().map(|menu| {
            let header = clip_color::header(menu, cx).or_else(|| metronome::header(menu));
            if header.is_none()
                && !menu.items.iter().any(|item| {
                    matches!(
                        item.action,
                        EditorContextAction::NoteChase(_)
                            | EditorContextAction::Automation(_)
                            | EditorContextAction::MoveTracksToGroup(_)
                            | EditorContextAction::ClipFollow(_)
                            | EditorContextAction::SceneLeadIn(_)
                            | EditorContextAction::SceneRecall(_)
                    )
                })
            {
                return crate::context_menu::popup(
                    menu,
                    window,
                    cx,
                    Self::select_context_item,
                    Self::dismiss_context_menu,
                    Self::navigate_context_menu,
                );
            }
            let picking_color = clip_color::draft(menu).is_some();
            crate::context_menu::popup_with_item_state(
                menu,
                window,
                cx,
                Self::select_context_item,
                if picking_color {
                    Self::finish_clip_color_picker
                } else {
                    Self::dismiss_context_menu
                },
                Self::navigate_context_menu,
                (context_item_label, context_item_enabled, header),
            )
            .when(picking_color, |popup| {
                popup.capture_key_down(cx.listener(Self::clip_color_key))
            })
        })
    }
}

pub(super) fn context_item_enabled(item: &MenuItem<EditorContextAction>) -> bool {
    match &item.action {
        EditorContextAction::Metronome {
            sound: hex_engine::playback::MetronomeSound::Custom,
            custom_label,
            ..
        } => custom_label.is_some(),
        EditorContextAction::NoteChase(action) => action.enabled(),
        EditorContextAction::MoveTracksToGroup(MoveTracksToGroupAction::Move {
            enabled, ..
        }) => *enabled,
        _ => true,
    }
}

pub(in super::super) fn context_item_label(
    item: &MenuItem<EditorContextAction>,
) -> gpui::SharedString {
    match &item.action {
        EditorContextAction::Metronome {
            custom_label: Some(label),
            ..
        } => label.clone(),
        EditorContextAction::Tags(action) => action.label(),
        EditorContextAction::AudioRateInput(action) => action.label.clone(),
        EditorContextAction::SceneLeadIn(action) => {
            action.label().unwrap_or_else(|| item.label.into())
        }
        EditorContextAction::SceneRecall(action) => {
            action.label().unwrap_or_else(|| item.label.into())
        }
        EditorContextAction::ClipFollow(action) => {
            action.label().unwrap_or_else(|| item.label.into())
        }
        EditorContextAction::MoveTracksToGroup(MoveTracksToGroupAction::Move { label, .. }) => {
            label.clone()
        }
        EditorContextAction::Automation(super::super::device_automation::Action::Show(
            entry,
            _,
        )) if item.label == "parameter" => entry.label.clone(),
        EditorContextAction::Automation(super::super::device_automation::Action::Device {
            label,
            ..
        }) => label.clone(),
        _ => item.label.into(),
    }
}

pub(super) fn clip_belongs_to_track(
    project: &hex_project::Project,
    track: TrackId,
    clip: ClipId,
) -> bool {
    project.track(track).is_some_and(|t| {
        t.clips().iter().any(|c| c.id() == clip) || t.midi_clips().iter().any(|c| c.id() == clip)
    }) || project.session_cells().iter().any(|cell| {
        cell.track() == track
            && match cell.content() {
                hex_project::SessionCellContent::Audio(c) => c.id() == clip,
                hex_project::SessionCellContent::Midi(c) => c.id() == clip,
                _ => false,
            }
    })
}

fn utility_device_exists(project: &hex_project::Project, id: DeviceId) -> bool {
    project.device_location(id).is_some_and(|location| {
        hex_devices::effect_panel_type(location.device.state().type_id())
            == hex_devices::utility::UTILITY_TYPE_ID
    })
}

pub(super) fn insertion_anchor(state: &ViewState, after_track: Option<TrackId>) -> Option<TrackId> {
    after_track
        .and_then(|track| {
            state
                .project
                .tracks()
                .iter()
                .position(|candidate| candidate.id() == track)
        })
        .and_then(|index| state.project.tracks().get(index + 1))
        .map(|track| track.id())
}
