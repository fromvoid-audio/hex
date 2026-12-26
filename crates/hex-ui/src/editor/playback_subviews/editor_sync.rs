//! `EditorView` synchronization and slot-or-inline helpers for isolated playback subviews.
use super::*;

impl PlaybackSubviews {
    pub(in crate::editor) fn playhead_positions(
        &self,
        cx: &gpui::App,
    ) -> crate::editor::poll_cadence::PlayheadPositions {
        [
            self.arrangement_playhead.read(cx).x(),
            self.piano_roll_playhead.read(cx).x(),
            self.audio_detail_playhead.read(cx).x(),
        ]
    }
}

impl EditorView {
    /// True while a nested `ClipContents` / `TrackHeaderCache` gesture is active
    /// so `EditorWindowRoot` renders `EditorView` uncached and GPUI keeps nested
    /// scene caches active without `window.refreshing`.
    pub(in crate::editor) fn has_active_nested_cache_gesture(&self) -> bool {
        self.tracks.automation_view.devices.pointer_active()
            || (self.tracks.automation_view.enabled
                && self.recording.native_automation.preview_active())
            || self.interaction.active_clip_drag.is_some()
            || self.browser.active_audio_drag.is_some()
            || self.interaction.active_trim_drag.is_some()
            || self.midi_editor.active_trim_drag.is_some()
            || self.interaction.active_fade_drag.is_some()
            || self.interaction.arrangement_pan.is_some()
            || self.device_panel.active_native_drag.is_some()
            || self.interaction.time_range_move_gesture.is_some()
            || self
                .interaction
                .time_selection_gesture
                .as_ref()
                .is_some_and(|gesture| gesture.tail_press.is_none() || gesture.moved)
            || self.interaction.clip_paint_gesture.is_some()
    }

    /// True while a modal, popover, or floating drag ghost paints above the
    /// workspace so live playback subviews yield to inline z-order underneath it.
    pub(in crate::editor) fn has_foreground_overlay(&self) -> bool {
        self.has_blocking_overlay()
            || self.browser.active_audio_drag.is_some()
            || self.displayed_clip_drag().is_some()
    }

    pub(in crate::editor) fn uses_sibling_playback_overlay(&self) -> bool {
        self.audio_pub.playback_subviews.hosted && !self.has_foreground_overlay()
    }

    pub(in crate::editor) fn caches_editor_view(&self) -> bool {
        self.uses_sibling_playback_overlay() && !self.has_active_nested_cache_gesture()
    }

    /// True when keyboard focus resides in `EditorView` or in a mounted sibling
    /// device overlay hosted under [`EditorWindowRoot`].
    pub(in crate::editor) fn contains_focused_surface(
        &self,
        window: &Window,
        cx: &gpui::App,
    ) -> bool {
        self.focus.contains_focused(window, cx)
            || (self.uses_sibling_playback_overlay()
                && self
                    .audio_pub
                    .playback_subviews
                    .device_overlays_focus
                    .contains_focused(window, cx))
    }

    pub(in crate::editor) fn refresh_sibling_overlay_flag(&self) {
        self.audio_pub
            .playback_subviews
            .use_sibling_overlay
            .set(self.uses_sibling_playback_overlay());
        self.audio_pub
            .playback_subviews
            .cache_editor_view
            .set(self.caches_editor_view());
    }

    /// Panels that still draw a live playhead inline rather than via the
    /// isolated Arrangement, Piano Roll, or Audio Detail playhead entities.
    pub(in crate::editor) fn has_inline_playhead_panel(&self) -> bool {
        if !self.audio_detail.clip_view_open {
            return false;
        }
        if self.device_panel.active {
            // Rattle evaluates authored drive automation at the stopped playhead
            // only (`rattle_panel.rs` filters on `!playing`); during playback it
            // does not read the playhead and never needs root re-renders.
            let playing = self
                .audio_status()
                .is_some_and(|status| status.playing.load(std::sync::atomic::Ordering::Acquire));
            return !playing && crate::editor::device_panel::has_rattle_preview(self);
        }
        if self.uses_sibling_playback_overlay() {
            // Audio clip detail playheads (Arrangement Events/Source + Session Audio)
            // render in the isolated sibling `AudioDetailPlayheadView`.
            return false;
        }
        // Fallback when `EditorView` is mounted directly without `EditorWindowRoot`:
        // Arrangement/Session audio clip detail editors draw an inline playhead.
        self.detail_clip_id().is_some_and(|clip| {
            self.state.as_ref().is_some_and(|state| {
                state.project.clip(clip).is_some()
                    || state.project.session_audio_clip(clip).is_some()
            })
        })
    }

    pub(in crate::editor) fn sync_metronome_subview(
        &self,
        cx: &mut Context<Self>,
        notify: bool,
    ) -> bool {
        let active_theme = theme::ActiveTheme::get(cx);
        let enabled = self.metronome_enabled();
        let pending = self.metronome_pending();
        let playing = self
            .audio_status()
            .is_some_and(|status| status.playing.load(std::sync::atomic::Ordering::Acquire));
        let phase = self
            .state
            .as_ref()
            .map_or(MetronomeBeatPhase::Left, |state| {
                metronome_beat_phase(
                    enabled,
                    playing,
                    self.audible_cursor_position(),
                    state.project.tempo_map(),
                    state.project.meter_map(),
                )
            });
        let next = MetronomeVisualState {
            pending,
            phase,
            action_style: theme::action_style(active_theme),
            icon_color: active_theme.color(if enabled {
                theme::PaletteRole::Primary
            } else {
                theme::PaletteRole::Muted
            }),
        };
        let entity = self.audio_pub.playback_subviews.metronome.clone();
        let changed = entity.update(cx, |view, cx| {
            let changed = view.sync(next);
            if changed && notify {
                cx.notify();
            }
            changed
        });
        if changed && notify {
            self.audio_pub.playback_subviews.mark_tick_activity();
        }
        changed
    }

    pub(in crate::editor) fn sync_cpu_meter_subview(
        &self,
        cx: &mut Context<Self>,
        notify: bool,
    ) -> bool {
        let active_theme = theme::ActiveTheme::get(cx);
        let colors = (
            active_theme.color(theme::PaletteRole::Warning),
            active_theme.color(theme::PaletteRole::Secondary),
            active_theme.color(theme::PaletteRole::Muted),
        );
        let cpu_meter = &self.diagnostics.cpu_meter;
        let entity = self.audio_pub.playback_subviews.cpu_meter.clone();
        let changed = entity.update(cx, |view, cx| {
            let changed = view.sync_from(cpu_meter, colors);
            if changed && notify {
                cx.notify();
            }
            changed
        });
        if changed && notify {
            self.audio_pub.playback_subviews.mark_tick_activity();
        }
        changed
    }

    pub(in crate::editor) fn sync_output_meter_subview(
        &self,
        cx: &mut Context<Self>,
        notify: bool,
    ) -> bool {
        let meter_input = self.diagnostics.output_meter_frame.map_or(
            MeterInput::Offline,
            crate::editor::refresh::AudioFrame::meter_input,
        );
        let reading = self.tracks.meters.main_reading();
        let target_db = self.active_target_gain_db();
        let palette = theme::preferences_in(&*cx);
        let entity = self.audio_pub.playback_subviews.output_meter.clone();
        let changed = entity.update(cx, |view, cx| {
            let changed = view.sync(meter_input, reading, target_db, palette);
            if changed && notify {
                cx.notify();
            }
            changed
        });
        if changed && notify {
            self.audio_pub.playback_subviews.mark_tick_activity();
        }
        changed
    }

    pub(in crate::editor) fn sync_playhead_and_position_subviews(
        &self,
        cx: &mut Context<Self>,
        notify: bool,
    ) -> bool {
        let active_theme = theme::ActiveTheme::get(cx);
        let millis = self.position_millis();
        let text_color = active_theme.color(theme::PaletteRole::Text);
        let readout_entity = self.audio_pub.playback_subviews.position_readout.clone();
        let readout_changed = readout_entity.update(cx, |view, cx| {
            let changed =
                view.sync_millis(millis, text_color, || Self::format_position_millis(millis));
            if changed && notify {
                cx.notify();
            }
            changed
        });

        let playing = self
            .audio_status()
            .is_some_and(|status| status.playing.load(std::sync::atomic::Ordering::Acquire));
        let arrangement_position = self
            .state
            .as_ref()
            .map(|_| self.audible_cursor_position())
            .filter(|&frame| frame > 0 || playing);
        let arrangement_entity = self
            .audio_pub
            .playback_subviews
            .arrangement_playhead
            .clone();
        let arrangement_changed = arrangement_entity.update(cx, |view, cx| {
            let changed = view.sync(arrangement_position);
            if changed && notify {
                cx.notify();
            }
            changed
        });

        let piano_beat = self.midi_playhead_source_beat();
        let secondary_color = active_theme.color(theme::PaletteRole::Secondary);
        let piano_entity = self.audio_pub.playback_subviews.piano_roll_playhead.clone();
        let piano_changed = piano_entity.update(cx, |view, cx| {
            let changed = view.sync(piano_beat, secondary_color);
            if changed && notify {
                cx.notify();
            }
            changed
        });

        let audio_detail_fraction = self.audio_detail_playhead_fraction();
        let audio_detail_entity = self
            .audio_pub
            .playback_subviews
            .audio_detail_playhead
            .clone();
        let audio_detail_changed = audio_detail_entity.update(cx, |view, cx| {
            let changed = view.sync(audio_detail_fraction);
            if changed && notify {
                cx.notify();
            }
            changed
        });

        let focal_entity = self.audio_pub.playback_subviews.focal_headers.clone();
        let focal_changed = focal_entity.update(cx, |view, cx| {
            let changed = self.sync_active_focal_headers(active_theme, view);
            if changed && notify {
                cx.notify();
            }
            changed
        });

        let any = readout_changed
            || arrangement_changed
            || piano_changed
            || audio_detail_changed
            || focal_changed;
        if any && notify {
            self.audio_pub.playback_subviews.mark_tick_activity();
        }
        any
    }

    pub(in crate::editor) fn sync_live_meters_subview(
        &self,
        cx: &mut Context<Self>,
        notify: bool,
    ) -> bool {
        let palette = theme::preferences_in(&*cx);
        let target_db = self.active_target_gain_db();
        let entity = self.audio_pub.playback_subviews.live_meters.clone();
        let track_meters = &self.tracks.meters;
        let project_generation = self.project_generation;
        let changed = entity.update(cx, |view, cx| {
            let changed = view.sync_from(track_meters, palette, target_db, project_generation);
            if changed && notify {
                cx.notify();
            }
            changed
        });
        if changed && notify {
            self.audio_pub.playback_subviews.mark_tick_activity();
        }
        changed
    }

    /// Returns `(line_frame, paint_unlocked_markers)` when the sibling
    /// `ArrangementEditCursorView` owns dynamic rendering of the project-level
    /// point cursor line and, when no other marker takes precedence, its
    /// unlocked top/bottom play-start triangles.
    pub(in crate::editor) fn isolated_project_point_cursor_display(
        &self,
        guide: Option<u64>,
        clip_editor_start: Option<u64>,
    ) -> (Option<u64>, bool) {
        if !self.uses_sibling_playback_overlay()
            || self.mode != crate::editor::EditorMode::Arrangement
            || guide.is_some()
            || (self.interaction.play_start_at_beginning
                && !self.ruler_locked_play_start_drag_active())
        {
            return (None, false);
        }
        // A range drawn in Main keeps its anchor without a line on the tracks.
        let Some(cursor) = self
            .project_point_cursor()
            .filter(|_| self.scene_time_range().is_none())
        else {
            return (None, false);
        };
        let paint_markers = self.valid_locked_play_start().is_none()
            && clip_editor_start.is_none()
            && self.selected_arrangement_play_start().is_none()
            && (self.tracks.automation_view.enabled
                || self
                    .interaction
                    .time_selection
                    .is_none_or(|selection| selection.anchor_frame == selection.end_frame));
        (Some(cursor.frame), paint_markers)
    }

    /// Sync the isolated Arrangement edit-cursor / locked-marker pulse colors
    /// and dynamic project-level point cursor state.
    /// Deliberately omits `mark_tick_activity()` so idle cursor pulsing never
    /// pins `PollCadence` awake at 60 Hz.
    pub(in crate::editor) fn sync_edit_cursor_subview(
        &self,
        cx: &mut Context<Self>,
        notify: bool,
    ) -> bool {
        let active_theme = theme::ActiveTheme::get(cx);
        let cursor_color = self.edit_cursor_color();
        let locked_color = self.valid_locked_play_start().map_or_else(
            || theme::locked_time_position_marker_color(active_theme, 0.0),
            |c| c.locked_color(active_theme),
        );
        let marker_color = theme::time_position_marker_color(active_theme);
        let (project_point_frame, project_point_markers) =
            self.isolated_project_point_cursor_display(None, None);
        let entity = self
            .audio_pub
            .playback_subviews
            .arrangement_edit_cursor
            .clone();
        entity.update(cx, |view, cx| {
            let changed = view.sync(
                cursor_color,
                locked_color,
                marker_color,
                project_point_frame,
                project_point_markers,
            );
            if changed && notify {
                cx.notify();
            }
            changed
        })
    }

    pub(in crate::editor) fn sync_all_playback_subviews(
        &self,
        cx: &mut Context<Self>,
        notify: bool,
    ) -> bool {
        let mut any = false;
        any |= self.sync_edit_cursor_subview(cx, notify);
        any |= self.sync_playhead_and_position_subviews(cx, notify);
        any |= self.sync_metronome_subview(cx, notify);
        any |= self.sync_cpu_meter_subview(cx, notify);
        any |= self.sync_output_meter_subview(cx, notify);
        any |= self.sync_live_meters_subview(cx, notify);
        any |= self.sync_console_loops_subview(cx, notify);
        any
    }

    /// Metronome toggle and beat-blink indicator for the transport left zone.
    pub(in crate::editor) fn transport_metronome_element(
        &self,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.uses_sibling_playback_overlay() {
            let slots = Rc::clone(&self.audio_pub.playback_subviews.slots);
            return div()
                .relative()
                .w(px(crate::editor::header::CONTROL_SIZE))
                .h(px(crate::editor::header::CONTROL_SIZE))
                .flex_shrink_0()
                .child(
                    canvas(
                        move |bounds, _, _| {
                            if let Ok(mut slots) = slots.try_borrow_mut() {
                                slots.metronome = Some(bounds);
                            }
                        },
                        |_, _, _, _| (),
                    )
                    .absolute()
                    .inset_0(),
                )
                .into_any_element();
        }
        self.sync_metronome_subview(cx, false);
        self.audio_pub
            .playback_subviews
            .metronome
            .clone()
            .into_any_element()
    }

    /// Position readout element for the transport center zone.
    pub(in crate::editor) fn transport_position_element(
        &self,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.uses_sibling_playback_overlay() {
            let slots = Rc::clone(&self.audio_pub.playback_subviews.slots);
            return div()
                .relative()
                .px(px(4.0))
                .w(px(64.0))
                .max_w(px(82.0))
                .h_full()
                .flex_shrink_0()
                .child(
                    canvas(
                        move |bounds, _, _| {
                            if let Ok(mut slots) = slots.try_borrow_mut() {
                                slots.position_readout = Some(bounds);
                            }
                        },
                        |_, _, _, _| (),
                    )
                    .absolute()
                    .inset_0(),
                )
                .into_any_element();
        }
        self.sync_playhead_and_position_subviews(cx, false);
        self.audio_pub
            .playback_subviews
            .position_readout
            .clone()
            .into_any_element()
    }

    /// CPU meter element for the transport header diagnostics row.
    pub(in crate::editor) fn transport_cpu_meter_element(
        &self,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.uses_sibling_playback_overlay() {
            let slots = Rc::clone(&self.audio_pub.playback_subviews.slots);
            return div()
                .relative()
                .w(px(CPU_METER_WIDTH))
                .h(px(CPU_METER_HEIGHT))
                .flex_shrink_0()
                .child(
                    canvas(
                        move |bounds, _, _| {
                            if let Ok(mut slots) = slots.try_borrow_mut() {
                                slots.cpu_meter = Some(bounds);
                            }
                        },
                        |_, _, _, _| (),
                    )
                    .absolute()
                    .inset_0(),
                )
                .into_any_element();
        }
        self.sync_cpu_meter_subview(cx, false);
        self.audio_pub
            .playback_subviews
            .cpu_meter
            .clone()
            .into_any_element()
    }

    /// Status-bar stereo output meter element.
    pub(in crate::editor) fn status_output_meter_element(
        &self,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.uses_sibling_playback_overlay() {
            let slots = Rc::clone(&self.audio_pub.playback_subviews.slots);
            return div()
                .relative()
                .w(px(OUTPUT_METER_WIDTH))
                .h(px(OUTPUT_METER_HEIGHT))
                .flex_shrink_0()
                .child(
                    canvas(
                        move |bounds, _, _| {
                            if let Ok(mut slots) = slots.try_borrow_mut() {
                                slots.output_meter = Some(bounds);
                            }
                        },
                        |_, _, _, _| (),
                    )
                    .absolute()
                    .inset_0(),
                )
                .into_any_element();
        }
        self.sync_output_meter_subview(cx, false);
        self.audio_pub
            .playback_subviews
            .output_meter
            .clone()
            .into_any_element()
    }

    /// Arrangement playhead layer (inline entity or no-op when hosted as sibling).
    pub(in crate::editor) fn arrangement_playhead_element(
        &self,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.uses_sibling_playback_overlay() {
            return div().into_any_element();
        }
        self.sync_playhead_and_position_subviews(cx, false);
        self.audio_pub
            .playback_subviews
            .arrangement_playhead
            .clone()
            .into_any_element()
    }

    /// Piano Roll playhead overlay (inline entity or no-op when hosted as sibling).
    pub(in crate::editor) fn piano_roll_playhead_element(
        &self,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.uses_sibling_playback_overlay() {
            return div().into_any_element();
        }
        self.sync_playhead_and_position_subviews(cx, false);
        self.audio_pub
            .playback_subviews
            .piano_roll_playhead
            .clone()
            .into_any_element()
    }

    /// Host a live device-panel entity (e.g. EQ `ResponseGraph` or
    /// `DeviceMeterView`) in the sibling [`PlaybackOverlayView`] when active,
    /// leaving a sized placeholder inside `EditorView` so 60 Hz entity updates
    /// never dirty `EditorView` in GPUI's view tree. Falls back to inline
    /// mounting when a foreground overlay or nested cache gesture is active.
    pub(in crate::editor) fn device_overlay_slot_or_inline<V: 'static + Render>(
        &self,
        entity: Entity<V>,
    ) -> AnyElement {
        if self.uses_sibling_playback_overlay() {
            let slots = Rc::clone(&self.audio_pub.playback_subviews.slots);
            let view = AnyView::from(entity);
            return div()
                .relative()
                .size_full()
                .child(
                    canvas(
                        move |bounds, window, _| {
                            if let Ok(mut slots) = slots.try_borrow_mut() {
                                slots.device_overlays.push(DeviceOverlaySlot {
                                    view: view.clone(),
                                    bounds,
                                    clip_mask: window.content_mask().bounds,
                                });
                            }
                        },
                        |_, _, _, _| (),
                    )
                    .absolute()
                    .inset_0(),
                )
                .into_any_element();
        }
        entity.into_any_element()
    }

    pub(in crate::editor) fn focal_header_slot_or_inline(
        &self,
        track_id: TrackId,
        theme: impl theme::ThemeSource,
    ) -> AnyElement {
        if self.uses_sibling_playback_overlay() {
            let slots = Rc::clone(&self.audio_pub.playback_subviews.slots);
            return canvas(
                move |bounds, window, _| {
                    if let Ok(mut slots) = slots.try_borrow_mut() {
                        slots.focal_headers.push(FocalHeaderSlot {
                            track_id,
                            bounds,
                            clip_mask: window.content_mask().bounds,
                        });
                    }
                },
                |_, _, _, _| (),
            )
            .absolute()
            .inset_0()
            .into_any_element();
        }
        let Some(accent) = self.current_track_focal_color(track_id, theme) else {
            return div().into_any_element();
        };
        div()
            .absolute()
            .inset_0()
            .children([crate::editor::focal_points::build_header_focal_overlay(
                track_id, accent,
            )])
            .into_any_element()
    }

    pub(in crate::editor) fn meter_slot_or_inline(
        &self,
        target: MeterTarget,
        theme: impl theme::ThemeSource,
    ) -> Div {
        if self.uses_sibling_playback_overlay() {
            let slots = Rc::clone(&self.audio_pub.playback_subviews.slots);
            let mut placeholder = div().relative().w(px(meter_well_width())).flex_shrink_0();
            match target {
                MeterTarget::ArrangementTrack { height, .. } => {
                    placeholder = placeholder.h(px((height - 6.0).max(10.0))).mt(px(2.0));
                }
                MeterTarget::Main { .. } => {
                    placeholder = placeholder.h_full().min_h(px(10.0));
                }
                MeterTarget::ConsoleTrack { height, .. }
                | MeterTarget::ConsoleReturn { height, .. }
                | MeterTarget::ConsoleMain { height } => {
                    placeholder = placeholder.h(px(height.max(10.0)));
                }
                MeterTarget::Return { height, .. } => {
                    placeholder = placeholder.h(px((height - 8.0).clamp(10.0, 42.0)));
                }
            }
            return placeholder.child(
                canvas(
                    move |bounds, window, _| {
                        if let Ok(mut slots) = slots.try_borrow_mut() {
                            slots.meters.push(MeterSlot {
                                target,
                                bounds,
                                clip_mask: window.content_mask().bounds,
                            });
                        }
                    },
                    |_, _, _, _| (),
                )
                .absolute()
                .inset_0(),
            );
        }
        let target_db = self.active_target_gain_db();
        match target {
            MeterTarget::ArrangementTrack { id, height } => {
                crate::editor::track_meters::render_arrangement(
                    theme,
                    id,
                    self.tracks.meters.reading(id),
                    height,
                    target_db,
                )
            }
            MeterTarget::ConsoleTrack { id, height } => div()
                .debug_selector(move || format!("console-track-meter-{}", id.value()))
                .children([crate::editor::track_meters::render_console(
                    theme,
                    id,
                    self.tracks.meters.reading(id),
                    height,
                    target_db,
                )]),
            MeterTarget::ConsoleReturn { id, height } => {
                crate::editor::track_meters::render_console_return(
                    theme,
                    id,
                    self.tracks.meters.return_reading(id),
                    height,
                    target_db,
                )
            }
            MeterTarget::ConsoleMain { height } => {
                crate::editor::track_meters::render_console_main(
                    theme,
                    self.tracks.meters.main_reading(),
                    height,
                    target_db,
                )
            }
            MeterTarget::Return { id, height } => crate::editor::track_meters::render_return(
                theme,
                id,
                self.tracks.meters.return_reading(id),
                height,
                target_db,
            ),
            MeterTarget::Main { height } => crate::editor::track_meters::render_main(
                theme,
                self.tracks.meters.main_reading(),
                height,
                target_db,
            ),
        }
    }

    pub(in crate::editor) fn peak_readout_slot_or_inline(
        &self,
        target: PeakReadoutTarget,
        width: f32,
        theme: impl theme::ThemeSource,
    ) -> Div {
        let selector = match target {
            PeakReadoutTarget::Track(id) => format!("console-track-peak-{}", id.value()),
            PeakReadoutTarget::Return(id) => format!("console-return-peak-{}", id.value()),
            PeakReadoutTarget::Main => "console-main-peak".to_string(),
        };
        if self.uses_sibling_playback_overlay() {
            let slots = Rc::clone(&self.audio_pub.playback_subviews.slots);
            return div()
                .relative()
                .w(px(width))
                .h(px(16.0))
                .flex_shrink_0()
                .child(
                    canvas(
                        move |bounds, window, _| {
                            if let Ok(mut slots) = slots.try_borrow_mut() {
                                slots.peak_readouts.push(PeakReadoutSlot {
                                    target,
                                    bounds,
                                    clip_mask: window.content_mask().bounds,
                                });
                            }
                        },
                        |_, _, _, _| (),
                    )
                    .absolute()
                    .inset_0(),
                );
        }
        let reading = match target {
            PeakReadoutTarget::Track(id) => self.tracks.meters.reading(id),
            PeakReadoutTarget::Return(id) => self.tracks.meters.return_reading(id),
            PeakReadoutTarget::Main => self.tracks.meters.main_reading(),
        };
        let peak = reading.peak_hold[0]
            .max(reading.peak_hold[1])
            .max(reading.level[0])
            .max(reading.level[1]);
        let clipped = reading.clipped[0] || reading.clipped[1] || (peak.is_finite() && peak > 1.0);
        let active_theme = theme.active_theme();
        let style = theme::control_style(active_theme);
        let colors = theme::meter_colors(active_theme);
        div()
            .debug_selector(move || selector.clone())
            .w(px(width))
            .h(px(16.0))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(2.0))
            .border_1()
            .border_color(rgb(if clipped {
                colors.clipping
            } else {
                style.border
            }))
            .bg(rgb(if clipped {
                colors.clipping
            } else {
                style.background
            }))
            .text_size(px(8.5))
            .text_color(rgb(if clipped {
                theme::readable_text(colors.clipping, style.text)
            } else if peak > hex_ui_model::track_meter_scale::FLOOR_AMPLITUDE {
                style.text
            } else {
                style.muted
            }))
            .child(theme::text(
                hex_ui_model::track_meter_scale::compact_peak_readout(peak),
            ))
    }
}
