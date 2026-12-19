//! Arrangement track header surface, name plate, arm/mute/solo/send/gain controls, and meters.
use super::super::*;

pub(in crate::editor) const TRACK_RETURN_SENDS_GLYPH: &str = "↪";

impl EditorView {
    pub(in crate::editor::tracks) fn audio_arm_button(
        &self,
        track: hex_project::TrackId,
        eligible: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let generation = self.project_generation;
        let armed = self.is_track_armed(track);
        let (background, text) = if armed {
            (
                theme::color_in(active_theme, theme::PaletteRole::Recording),
                theme::color_in(active_theme, theme::PaletteRole::Background),
            )
        } else {
            crate::editor::track_gain::activator_colors(active_theme, false)
        };
        toggle_button_with_style(
            "○",
            if !eligible {
                "recording unavailable on this track"
            } else if armed {
                "disarm track for recording · cmd+click to arm multiple"
            } else {
                "arm track for recording · cmd+click to arm multiple"
            },
            ("track-audio-arm", track.value()),
            theme::action_style(active_theme).with_state_colors(background, text),
        )
        .debug_selector(move || format!("track-audio-arm-{}", track.value()))
        .w(px(16.0))
        .h(px(16.0))
        .text_size(px(10.0))
        .border_1()
        .border_color(rgb(theme::control_style(active_theme).border))
        .flex_shrink_0()
        .when(!eligible, |button| {
            button.opacity(0.45).cursor(gpui::CursorStyle::Arrow)
        })
        .on_click(cx.listener(move |view, event: &gpui::ClickEvent, _, cx| {
            if eligible {
                cx.stop_propagation();
                view.toggle_track_arm(track, generation, event.modifiers().platform);
                cx.notify();
            }
        }))
    }

    pub(in crate::editor) fn build_track_header(
        &mut self,
        state: &ViewState,
        track: &Track,
        track_index: usize,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        self.build_track_header_with_meter(state, track, track_index, true, cx)
    }

    pub(in crate::editor) fn build_track_header_with_meter(
        &mut self,
        state: &ViewState,
        track: &Track,
        track_index: usize,
        include_meter: bool,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let active_theme = theme::ActiveTheme::get(cx);
        let track_id = track.id();
        let selected = self.selected_track() == Some(track_id);
        let track_selected = self.tracks.selection.contains(track_id);
        let track_name = track.name().to_owned();
        let name_colors = theme::element_colors(active_theme, track.color());
        let (name_fill, name_text) = if track_selected {
            (name_colors.accent, name_colors.accent_text)
        } else {
            (name_colors.muted, name_colors.muted_text)
        };
        let hierarchy_indent = self.timeline_nav.track_hierarchy_indent.pixels(track_id);
        let is_group = track.is_group();
        let track_name_view = crate::editor::track_header::name(active_theme)
            .text_color(rgb(name_text))
            .flex()
            .items_center()
            .children((track_selected || is_group).then(|| {
                crate::editor::track_header::selection_marker(
                    format!("selected-track-marker-{}", track_id.value()),
                    track_selected,
                )
            }))
            .id(("track-name", track_id.value()))
            .children(self.signal_path_marker(hex_project::RoutingOwner::Track(track_id), cx))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                    if event.click_count == 1 {
                        view.begin_track_reorder(track_id, event.position, window, cx);
                    }
                }),
            )
            .relative()
            .debug_selector(|| format!("track-name-{}", track_id.value()))
            .children(is_group.then(|| {
                let folded = self
                    .timeline_nav
                    .arrangement_focus
                    .projection
                    .folded(track_id);
                div()
                    .id(("group-fold", track_id.value()))
                    .debug_selector(move || format!("group-fold-{}", track_id.value()))
                    .w(px(14.0))
                    .h_full()
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        if view.arrangement_view_change_available(cx)
                            && view
                                .state
                                .as_ref()
                                .and_then(|state| state.project.track(track_id))
                                .is_some_and(Track::is_group)
                        {
                            view.timeline_nav
                                .arrangement_focus
                                .projection
                                .toggle_fold(track_id);
                            view.reconcile_arrangement_focus();
                            cx.notify();
                        }
                    }))
                    .tooltip(move |_, cx| {
                        cx.new(|_| crate::editor::transport::MiniTooltip {
                            kind: crate::tooltips::Kind::Identification,
                            description: if folded { "expand group" } else { "fold group" }.into(),
                        })
                        .into()
                    })
                    .child(theme::text(if folded { "▸" } else { "▾" }))
            }))
            .child(self.track_name_label(
                crate::editor::track_name::Target::Track(track.id()),
                track.name(),
                cx,
            ))
            .children(self.track_tags_header(track, cx))
            .children(self.group_track_counts(track).map(|(visible, total)| {
                if let Some(input) = self.group_track_limit_input(track_id) {
                    div()
                        .id(("group-track-limit-editor", track_id.value()))
                        .debug_selector(move || {
                            format!("group-track-limit-input-{}", track_id.value())
                        })
                        .w(px(38.0))
                        .ml(px(3.0))
                        .flex_shrink_0()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(input)
                } else {
                    crate::editor::track_header::group_track_count_badge(
                        active_theme,
                        track_id,
                        visible,
                        total,
                        track.group_track_limit(),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            if event.click_count >= 2 {
                                view.begin_group_track_limit(track_id, window, cx);
                            }
                        }),
                    )
                    .on_click(|_, _, cx| cx.stop_propagation())
                }
            }))
            .tooltip(move |_, cx| {
                cx.new(|_| ClipTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    name: track_name.clone(),
                })
                .into()
            });
        let group_depth = self
            .timeline_nav
            .track_hierarchy_indent
            .ancestors(track_id)
            .len();
        let right_cut_inset = group_depth as f32 * crate::editor::track_header::GROUP_CHAMFER;
        let header_height = self.track_body_height(track_id);
        let name_area = div()
            .id(("track-name-area", track_id.value()))
            .cursor_pointer()
            .debug_selector(move || format!("track-name-area-{}", track_id.value()))
            .h_full()
            .min_w_0()
            .flex_1()
            .flex()
            .flex_col()
            .justify_start()
            .relative()
            .pl(px(if is_group { 2.0 } else { 4.0 }))
            .pr(px(2.0 + right_cut_inset))
            .when(is_group, |plate| {
                plate.ml(px(
                    hierarchy_indent + crate::editor::track_hierarchy_indent::RAIL_FILL_WIDTH
                ))
            })
            .children([crate::editor::track_header::name_plate(
                active_theme,
                track_id,
                name_fill,
                group_depth,
                is_group,
            )])
            .child(track_name_view)
            .children(
                (header_height >= TRACK_ROW_HEIGHT)
                    .then(|| self.build_track_io_row(&state.project, state.revision, track, cx)),
            );
        let name_column = div()
            .h_full()
            .min_w_0()
            .flex_1()
            .flex()
            .children((!is_group && hierarchy_indent > 0.0).then(|| {
                div()
                    .w(px(hierarchy_indent))
                    .flex_shrink_0()
                    .debug_selector(move || format!("track-hierarchy-indent-{}", track_id.value()))
            }))
            .child(name_area);
        let sample_source = crate::editor::sample_recorder::Arm::Output(
            hex_engine::OutputCaptureId::Track(track_id),
        );
        let resident_layout =
            self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident;
        let (switch_revision, (canonical_muted, soloed, solo_locked)) =
            self.observed_track_switches(track_id).unwrap_or((
                state.revision,
                (track.muted(), track.soloed(), track.solo_locked()),
            ));
        let mute_key = hex_session::automation_pass::AutomationPassLaneKey::TrackMixer {
            track: track_id,
            target: hex_project::MixerLaneTarget::Mute,
        };
        let latched_mute = self.recording.console_automation.latched_value(mute_key);
        let muted = latched_mute.map_or(canonical_muted, |v| v >= 0.5);
        let mute_border = if self.recording.console_automation.is_lane_latched(mute_key) {
            theme::color_in(active_theme, theme::PaletteRole::WarmAccent)
        } else {
            theme::control_style(active_theme).border
        };
        let trace_paint = crate::diagnostics::actions_enabled(cx);
        let generation = self.project_generation;
        let (active_background, active_text) =
            crate::editor::track_gain::activator_colors(active_theme, !muted);
        let (solo_background, solo_text, solo_border) =
            crate::editor::track_gain::solo_button_colors(
                active_theme,
                soloed,
                solo_locked,
                theme::PaletteRole::Primary,
            );
        let activator = toggle_button_with_style(
            "",
            if muted {
                "activate track"
            } else {
                "deactivate track"
            },
            ("track-mute", track_id.value()),
            theme::action_style(active_theme).with_state_colors(active_background, active_text),
        )
        .relative()
        .children(trace_paint.then(|| {
            crate::diagnostics::track_switch_paint(
                generation,
                switch_revision,
                track_id,
                "mute",
                muted,
            )
        }))
        .debug_selector(move || format!("track-mute-{}", track_id.value()))
        .w(px(34.0))
        .flex_shrink_0()
        .h(px(14.0))
        .text_size(px(10.0))
        .border_1()
        .border_color(rgb(mute_border))
        .child(theme::text((track_index + 1).to_string()))
        .on_click(cx.listener(move |view, _, _, cx| {
            cx.stop_propagation();
            view.toggle_mute(track_id);
            cx.notify();
        }));
        let solo = toggle_button_with_style(
            "s",
            crate::editor::track_gain::SOLO_BUTTON_TOOLTIP,
            ("track-solo", track_id.value()),
            theme::action_style(active_theme).with_state_colors(solo_background, solo_text),
        )
        .relative()
        .children(trace_paint.then(|| {
            crate::diagnostics::track_switch_paint(
                generation,
                switch_revision,
                track_id,
                "solo",
                soloed || solo_locked,
            )
        }))
        .debug_selector(move || format!("track-solo-{}", track_id.value()))
        .w(px(16.0))
        .h(px(16.0))
        .text_size(px(10.0))
        .border_1()
        .border_color(rgb(solo_border))
        .on_click(cx.listener(move |view, event: &gpui::ClickEvent, _, cx| {
            cx.stop_propagation();
            if event.modifiers().alt {
                view.toggle_solo_lock(track_id);
            } else {
                view.toggle_solo(track_id, !event.modifiers().platform);
            }
            cx.notify();
        }));
        let (hint, style) = self.automation_toggle_style(active_theme);
        let automation = toggle_button_with_style(
            crate::editor::transport::GLOBAL_AUTOMATION_GLYPH,
            hint,
            ("track-automation-toggle", track_id.value()),
            style,
        )
        .w(px(16.0))
        .h(px(16.0))
        .px_0()
        .debug_selector(move || format!("track-automation-toggle-{}", track_id.value()))
        .on_click(cx.listener(move |view, _, _, cx| {
            cx.stop_propagation();
            view.toggle_automation_view(cx);
        }));
        let sends = button(
            active_theme,
            TRACK_RETURN_SENDS_GLYPH,
            "edit return sends",
            ("track-return-sends", track_id.value()),
        )
        .w(px(16.0))
        .h(px(16.0))
        .px_0()
        .debug_selector(move || format!("track-return-sends-{}", track_id.value()))
        .on_click(cx.listener(move |view, _, _, cx| {
            cx.stop_propagation();
            let next = if view.session_grid.send_menu_track == Some(track_id) {
                None
            } else {
                Some(track_id)
            };
            if next != view.session_grid.send_menu_track
                && !crate::editor::device_panel::finalize_controls(view, cx)
            {
                cx.notify();
                return;
            }
            if next.is_some() {
                view.tracks.io.menu = None;
            }
            view.session_grid.send_menu_track = next;
            cx.notify();
        }));
        let processing_bypass =
            self.track_processing_bypass_button(active_theme, track, 18.0, false, cx);
        // Keep the working switches above the resize gutter, with numeric
        // controls taking the second line only when they fit.
        let header_controls = div()
            .id(("arrangement-track-controls", track_id.value()))
            .debug_selector(move || format!("track-controls-{}", track_id.value()))
            .w(px(TRACK_CONTROLS_WIDTH))
            .flex_shrink_0()
            .flex()
            .flex_col()
            .gap(px(2.0))
            .child(
                div()
                    .w_full()
                    .h(px(crate::editor::track_header::NAME_HEIGHT))
                    .flex()
                    .items_center()
                    .gap(px(2.0))
                    .child(activator)
                    .children([automation, sends])
                    .child(processing_bypass)
                    .child(div().flex_1())
                    .child(self.sample_arm_button(sample_source, cx))
                    .child(solo)
                    .children(
                        resident_layout.then(|| self.audio_arm_button(track_id, !is_group, cx)),
                    ),
            )
            .children((header_height >= TRACK_ROW_HEIGHT).then(|| {
                div()
                    .w_full()
                    .flex()
                    .gap(px(2.0))
                    .child(
                        self.track_volume(track, cx)
                            .id(("track-volume-hit", track_id.value()))
                            .when(
                                self.tracks.automation_view.enabled
                                    && crate::editor::track_gain::automated(track),
                                |field| field.cursor_pointer(),
                            )
                            .on_click(cx.listener(move |view, _, _, cx| {
                                cx.stop_propagation();
                                if view.tracks.automation_view.enabled
                                    && view.automation_view_change_available(cx)
                                {
                                    view.select_touched_track_gain_lane(track_id);
                                    cx.notify();
                                }
                            })),
                    )
                    .children(resident_layout.then(|| {
                        self.track_pan(track, cx)
                            .id(("track-pan-hit", track_id.value()))
                            .on_click(|_, _, cx| cx.stop_propagation())
                    }))
            }));
        let header_focus = self.track_header_focus(track_id, cx);
        let click_focus = header_focus.clone();
        let next_ancestors = self
            .arrangement_row_index(track_index)
            .and_then(|row| self.arrangement_track_index(row + 1))
            .and_then(|index| state.project.tracks().get(index))
            .map_or(&[][..], |next| {
                self.timeline_nav
                    .track_hierarchy_indent
                    .ancestors(next.id())
            });
        let branch_ends = |ancestor| !next_ancestors.iter().any(|(id, _)| *id == ancestor);
        let own_branch_ends = branch_ends(track_id);
        let border_color = theme::color_in(active_theme, theme::PaletteRole::Border);
        let rail_corner_radius = crate::editor::track_hierarchy_indent::RAIL_FILL_WIDTH / 2.0;
        let group_rails = self
            .timeline_nav
            .track_hierarchy_indent
            .ancestors(track_id)
            .iter()
            .enumerate()
            .map(|(depth, &(ancestor, color))| {
                let identity = theme::element_colors(active_theme, color);
                let fill = if self.tracks.selection.contains(ancestor) {
                    identity.accent
                } else {
                    identity.muted
                };
                let ends = branch_ends(ancestor);
                div()
                    .absolute()
                    .left(px(1.0
                        + depth as f32
                            * crate::editor::track_hierarchy_indent::RAIL_WIDTH))
                    .top_0()
                    .bottom(px(if ends { 1.0 } else { 0.0 }))
                    .w(px(crate::editor::track_hierarchy_indent::RAIL_WIDTH))
                    .border_r_1()
                    .border_color(rgb(border_color))
                    .debug_selector(move || {
                        format!("track-group-rail-{}-{}", track_id.value(), ancestor.value())
                    })
                    .when(ends, |rail| rail.rounded_bl(px(rail_corner_radius)))
                    .bg(rgb(fill))
            })
            .collect::<Vec<_>>();
        let group_cap = is_group.then(|| {
            div()
                .absolute()
                .left(px(1.0 + hierarchy_indent))
                .top(px(1.0))
                .bottom(px(if own_branch_ends { 1.0 } else { 0.0 }))
                .rounded_tl(px(rail_corner_radius))
                .when(own_branch_ends, |rail| {
                    rail.rounded_bl(px(rail_corner_radius))
                })
                .w(px(crate::editor::track_hierarchy_indent::RAIL_FILL_WIDTH))
                .debug_selector(move || format!("track-color-strip-{}", track_id.value()))
                .bg(rgb(name_fill))
        });
        let header_width = self.track_header_width();
        let header = crate::editor::track_header::surface(
            active_theme,
            ("arrangement-track-header", track_id.value()),
            header_width,
            header_height,
            selected,
            None,
        )
        .pl_0()
        .pb_0()
        .debug_selector(move || format!("arrangement-track-header-{}", track_id.value()))
        .children(track_selected.then(|| {
            div()
                .absolute()
                .inset_0()
                .debug_selector(move || format!("selected-track-header-wash-{}", track_id.value()))
                .bg(gpui::Hsla::from(rgb(theme::track_selection_fill(active_theme))).alpha(0.46))
        }))
        .track_focus(&header_focus)
        .key_context("hex_track_header")
        .on_click(
            cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
                view.select_track_with_modifiers(track_id, event.modifiers(), window);
                click_focus.focus(window);
                cx.notify();
            }),
        )
        .child(
            div()
                .w_full()
                .h_full()
                .flex()
                .items_start()
                .gap(px(2.0))
                .child(name_column)
                .child(header_controls)
                .children(self.track_performance_indicator(
                    active_theme,
                    hex_engine::OutputCaptureId::Track(track_id),
                ))
                .children(self.track_latency_indicator(
                    active_theme,
                    crate::editor::track_latency::Owner::Track(track_id),
                ))
                .children([if include_meter {
                    self.meter_slot_or_inline(
                        crate::editor::playback_subviews::MeterTarget::ArrangementTrack {
                            id: track_id,
                            height: header_height,
                        },
                        active_theme,
                    )
                } else {
                    div()
                        .w(px(2.0 * hex_widgets::STEREO_PEAK_BAR_WIDTH
                            + hex_widgets::STEREO_PEAK_BAR_GAP))
                        .h(px(header_height - 6.0))
                        .mt(px(2.0))
                        .flex_shrink_0()
                }]),
        )
        .children(
            (header_height >= 2.0 * TRACK_ROW_HEIGHT
                && !state.project.return_tracks().is_empty()
                && self.session_grid.send_menu_track != Some(track_id))
            .then(|| {
                crate::editor::device_panel::header_send_bank(
                    self,
                    cx,
                    track,
                    state.project.return_tracks(),
                )
            }),
        )
        .children(self.track_resize_handles(track_id, cx))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |view, event: &gpui::MouseDownEvent, window, cx| {
                cx.stop_propagation();
                view.open_track_color_context_menu(event.position, track_id, window, cx);
            }),
        );
        let header = self.device_drop_header(track_id, header, cx);
        if group_rails.is_empty() && group_cap.is_none() {
            return header.into_any_element();
        }
        // Paint group rails and caps as siblings after `header` so continuing
        // stems cross the header's 1px top/bottom borders seamlessly instead of
        // being painted over by `header`'s own border.
        div()
            .relative()
            .w(px(header_width))
            .h(px(header_height))
            .flex_shrink_0()
            .child(header)
            .children(group_rails)
            .children(group_cap)
            .into_any_element()
    }

    fn processing_bypass_toggle_surface(
        active_theme: theme::ActiveTheme,
        bypassed: bool,
        has_processing: bool,
        width: f32,
        tooltip: &'static str,
        element_id: (&'static str, u64),
        selector: String,
    ) -> gpui::Stateful<Div> {
        let (bg, fg, border) = crate::editor::track_gain::processing_bypass_button_colors(
            active_theme,
            bypassed,
            has_processing,
        );
        toggle_button_with_style(
            "fx",
            tooltip,
            element_id,
            theme::action_style(active_theme).with_state_colors(bg, fg),
        )
        .debug_selector(move || selector.clone())
        .w(px(width))
        .h(px(14.0))
        .px_0()
        .flex_shrink_0()
        .text_size(px(9.0))
        .border_1()
        .border_color(rgb(border))
    }

    pub(in crate::editor) fn track_processing_bypass_button(
        &self,
        active_theme: theme::ActiveTheme,
        track: &hex_project::Track,
        width: f32,
        console: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let track_id = track.id();
        let bypassed = track.processing_bypassed();
        let prefix = if console {
            "console-track-processing-bypass"
        } else {
            "track-processing-bypass"
        };
        let tooltip = if bypassed {
            "enable track processing (currently bypassed)"
        } else {
            "bypass track processing (hear dry signal)"
        };
        Self::processing_bypass_toggle_surface(
            active_theme,
            bypassed,
            track.has_processing_devices(),
            width,
            tooltip,
            (prefix, track_id.value()),
            format!("{prefix}-{}", track_id.value()),
        )
        .on_click(cx.listener(move |view, _, _, cx| {
            cx.stop_propagation();
            view.toggle_processing_bypass(track_id);
            cx.notify();
        }))
    }

    pub(in crate::editor) fn main_processing_bypass_button(
        &self,
        active_theme: theme::ActiveTheme,
        width: f32,
        console: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let (bypassed, has_processing) = self.state.as_ref().map_or((false, false), |state| {
            (
                state.project.main_processing_bypassed(),
                !state.project.main_devices().is_empty(),
            )
        });
        let selector = if console {
            "console-main-processing-bypass"
        } else {
            "main-processing-bypass"
        };
        let tooltip = if bypassed {
            "enable main processing (currently bypassed)"
        } else {
            "bypass main processing (hear dry signal)"
        };
        Self::processing_bypass_toggle_surface(
            active_theme,
            bypassed,
            has_processing,
            width,
            tooltip,
            (selector, 0),
            selector.to_owned(),
        )
        .on_click(cx.listener(move |view, _, _, cx| {
            cx.stop_propagation();
            view.toggle_main_processing_bypass();
            cx.notify();
        }))
    }

    pub(in crate::editor) fn main_mono_button(
        &self,
        active_theme: theme::ActiveTheme,
        width: f32,
        console: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let mono = self
            .state
            .as_ref()
            .is_some_and(|state| state.project.main_mono());
        let (bg, fg, border) =
            crate::editor::track_gain::main_mono_button_colors(active_theme, mono);
        let selector = if console {
            "console-main-mono"
        } else {
            "main-mono"
        };
        let tooltip = if mono {
            "return main output to stereo (mono active)"
        } else {
            "sum main output to mono"
        };
        toggle_button_with_style(
            "mono",
            tooltip,
            (selector, 0),
            theme::action_style(active_theme).with_state_colors(bg, fg),
        )
        .debug_selector(move || selector.into())
        .w(px(width))
        .h(px(14.0))
        .px_0()
        .flex_shrink_0()
        .text_size(px(9.0))
        .border_1()
        .border_color(rgb(border))
        .on_click(cx.listener(move |view, _, _, cx| {
            cx.stop_propagation();
            view.toggle_main_mono();
            cx.notify();
        }))
    }
}
