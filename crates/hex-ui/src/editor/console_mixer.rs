//! Console mixer presentation reusing canonical controls, gestures and meters.
//! The page is shared with the clip grid; no numeric entity is mounted twice.

use super::{
    EditorView,
    console_track_page::TrackPage,
    playback_subviews::{MeterTarget, PeakReadoutTarget},
    waveform::toggle_button_with_style,
};
use crate::theme;
use gpui::{Context, Div, div, prelude::*, px, relative, rgb};
use hex_ui_model::{
    console_mixer_layout::{
        BOTTOM_COLOR_BAR_HEIGHT, COMPACT_COLUMN_WIDTH_THRESHOLD, FADER_SECTION_BOTTOM_PAD,
        FADER_SECTION_TOP_PAD, IO_SECTION_HEIGHT, MIN_COLUMN_WIDTH, RESIZE_HANDLE_HEIGHT,
        SENDS_SECTION_HEIGHT, meter_top_offset, meter_travel_height, sections_above_fader_height,
    },
    track_meter_scale::{LABELED_TICKS, label_visible_for_height},
};

#[derive(Clone, Copy)]
pub(super) struct ConsoleMixerLayout {
    pub(super) column_width: f32,
    pub(super) scroll_sub_px: f32,
    pub(super) scene_width: f32,
}

/// Adaptive decibel scale ruler aligned pixel-for-pixel with Console stereo
/// meters and vertical `MixerFader` travel.
pub(super) fn db_scale_ruler(theme: impl theme::ThemeSource, meter_height: f32, width: f32) -> Div {
    let active_theme = theme.active_theme();
    let height = meter_height.max(10.0);
    let muted = theme::color_in(active_theme, theme::PaletteRole::Muted);
    let text = theme::color_in(active_theme, theme::PaletteRole::Text);
    let border = theme::control_style(active_theme).border;
    let mut ruler = div().relative().w(px(width)).h(px(height)).flex_shrink_0();
    for tick in LABELED_TICKS {
        let show_label = label_visible_for_height(tick, height);
        let is_unity = tick.db == 0.0;
        let mark_color = if is_unity { text } else { border };
        ruler = ruler.child(
            div()
                .absolute()
                .left_0()
                .bottom(relative(tick.fraction))
                .w(px(if is_unity { 3.5 } else { 2.0 }))
                .h(px(1.0))
                .bg(rgb(mark_color)),
        );
        if show_label {
            ruler = ruler.child(
                div()
                    .absolute()
                    .left(px(4.0))
                    .bottom(relative(tick.fraction))
                    .mb(px(-4.5))
                    .h(px(9.0))
                    .flex()
                    .items_center()
                    .text_size(px(9.0))
                    .line_height(px(8.0))
                    .text_color(rgb(if is_unity { text } else { muted }))
                    .child(theme::text(tick.label)),
            );
        }
    }
    ruler
}

impl EditorView {
    pub(super) fn console_mixer_shows_sends_with(
        &self,
        mixer_show_sends: bool,
        visible_return_count: usize,
        cx: &gpui::App,
    ) -> bool {
        visible_return_count > 0
            && (mixer_show_sends || super::device_panel::pending_send(self, cx).is_some())
    }

    pub(super) fn console_mixer_sections_above_fader_with(
        &self,
        mixer_show_io: bool,
        mixer_show_sends: bool,
        visible_return_count: usize,
        cx: &gpui::App,
    ) -> f32 {
        sections_above_fader_height(
            mixer_show_io,
            self.console_mixer_shows_sends_with(mixer_show_sends, visible_return_count, cx),
            visible_return_count,
        )
    }

    pub(super) fn console_mixer_sections_above_fader(
        &self,
        visible_return_count: usize,
        cx: &gpui::App,
    ) -> f32 {
        let timeline = &self.surfaces.timeline.read(cx).state;
        self.console_mixer_sections_above_fader_with(
            timeline.mixer_show_io,
            timeline.mixer_show_sends,
            visible_return_count,
            cx,
        )
    }

    pub(super) fn console_main_header(
        &self,
        width: f32,
        returns: &super::console_returns::Page,
        frame: super::console_columns::ColumnFrame,
        routing_open: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let paged = returns.paged();
        div()
            .debug_selector(|| "session-scenes-header".into())
            .w(px(width))
            .h_full()
            .flex_shrink_0()
            .child(
                div()
                    .id("console-main-header")
                    .relative()
                    .children(self.signal_path_marker(hex_project::RoutingOwner::Main, cx))
                    .on_drop(super::sampler_load::track_drop_listener(
                        cx,
                        None,
                        hex_project::InstrumentLoadPlacement::First,
                    ))
                    .debug_selector(|| "console-main-header".into())
                    .size_full()
                    .px(px(if paged { 3.0 } else { 6.0 }))
                    .flex()
                    .items_center()
                    .gap(px(if paged { 2.0 } else { 3.0 }))
                    .text_size(px(11.0))
                    .text_color(rgb(theme::color_in(&*cx, theme::PaletteRole::Text)))
                    .on_click(cx.listener(|view, _, window, cx| {
                        super::device_panel::select_main(view, window, cx)
                    }))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(theme::text("main")),
                    )
                    .child(self.routing_toggle_button(routing_open, cx))
                    .children(self.console_return_paging(returns, frame, cx)),
            )
    }

    pub(super) fn console_mixer_row(
        &mut self,
        page: &TrackPage,
        layout: ConsoleMixerLayout,
        returns: &super::console_returns::Page,
        timeline: &super::surface_views::TimelineSurfaceState,
        cx: &mut Context<Self>,
    ) -> Div {
        let ConsoleMixerLayout {
            column_width,
            scroll_sub_px,
            scene_width,
        } = layout;

        super::track_gain::retire_stale(self, cx);
        let show_io = timeline.mixer_show_io;
        let show_sends =
            self.console_mixer_shows_sends_with(timeline.mixer_show_sends, returns.range.len(), cx);
        let fader_height = self.console_mixer_fader_height();
        let meter_height = meter_travel_height(fader_height);
        let active_theme = theme::ActiveTheme::get(cx);
        let border = theme::color_in(active_theme, theme::PaletteRole::Border);
        let surface = theme::color_in(active_theme, theme::PaletteRole::Surface);
        let background = theme::color_in(active_theme, theme::PaletteRole::Background);
        let muted_color = theme::color_in(active_theme, theme::PaletteRole::Muted);

        let mut container = div()
            .debug_selector(|| "console-mixer-row".into())
            .w_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .bg(rgb(surface));

        let Some(state) = self.state.clone() else {
            return container
                .h(px(RESIZE_HANDLE_HEIGHT + fader_height))
                .border_t_1()
                .border_color(rgb(border));
        };

        // 1. Optional I/O routing section.
        if show_io {
            let mut io_tracks = div()
                .h_full()
                .flex_1()
                .min_w_0()
                .flex()
                .when(scroll_sub_px > 0.0, |row| row.ml(px(-scroll_sub_px)))
                .bg(rgb(surface));
            for column in page.displayed_columns() {
                let Some(column) = column else {
                    io_tracks = io_tracks.child(super::session_grid::pending_device_column(
                        active_theme,
                        column_width,
                    ));
                    continue;
                };
                let Some(track) = state
                    .project
                    .tracks()
                    .get(column.index)
                    .filter(|track| track.id() == column.id)
                else {
                    continue;
                };
                let column_width = self.console_track_width(track.id());
                let io_col = div()
                    .debug_selector({
                        let id = track.id();
                        move || format!("console-io-column-{}", id.value())
                    })
                    .w(px(column_width))
                    .h_full()
                    .flex_shrink_0()
                    .border_l_1()
                    .border_color(rgb(border))
                    .when(column_width >= MIN_COLUMN_WIDTH, |column| {
                        column.child(self.build_console_io_section(
                            &state.project,
                            state.revision,
                            track,
                            cx,
                        ))
                    });
                io_tracks = io_tracks.child(io_col);
            }
            let io_main = div()
                .w(px(scene_width))
                .h_full()
                .flex_shrink_0()
                .px(px(5.0))
                .py(px(4.0))
                .flex()
                .flex_col()
                .justify_end()
                .border_l_1()
                .border_color(rgb(border))
                .bg(rgb(surface))
                .text_size(px(8.5))
                .text_color(rgb(muted_color))
                .child(theme::text("main out"));
            container = container.child(
                div()
                    .debug_selector(|| "console-io-section".into())
                    .w_full()
                    .h(px(IO_SECTION_HEIGHT))
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(rgb(border))
                    .child(super::console_columns::pinned_row(
                        io_tracks.child(div().flex_1().min_w(px(12.0)).bg(rgb(background))),
                        returns.width(),
                        io_main,
                        IO_SECTION_HEIGHT,
                    )),
            );
        }

        // 2. Optional Sends dial section.
        if show_sends {
            let mut sends_tracks = div()
                .h_full()
                .flex_1()
                .min_w_0()
                .flex()
                .when(scroll_sub_px > 0.0, |row| row.ml(px(-scroll_sub_px)))
                .bg(rgb(surface));
            let visible_returns: Vec<_> = state
                .project
                .return_tracks()
                .iter()
                .enumerate()
                .skip(returns.range.start)
                .take(returns.range.len())
                .map(|(idx, rt)| (idx, rt.id(), rt.name().to_owned()))
                .collect();
            for column in page.displayed_columns() {
                let Some(column) = column else {
                    sends_tracks = sends_tracks.child(super::session_grid::pending_device_column(
                        active_theme,
                        column_width,
                    ));
                    continue;
                };
                let Some(track) = state
                    .project
                    .tracks()
                    .get(column.index)
                    .filter(|track| track.id() == column.id)
                else {
                    continue;
                };
                let id = track.id();
                let column_width = self.console_track_width(id);
                let mut dials = div()
                    .debug_selector(move || format!("console-sends-column-{}", id.value()))
                    .w(px(column_width))
                    .h_full()
                    .flex_shrink_0()
                    .px(px(4.0))
                    .flex()
                    .items_center()
                    .justify_start()
                    .gap(px(4.0))
                    .border_l_1()
                    .border_color(rgb(border));
                if column_width < MIN_COLUMN_WIDTH {
                    sends_tracks = sends_tracks.child(dials);
                    continue;
                }
                for &(return_index, return_id, ref return_name) in &visible_returns {
                    let gain = track
                        .sends()
                        .iter()
                        .find(|send| send.return_track() == return_id)
                        .map_or(0.0, hex_project::SendLevel::gain);
                    let letter = char::from(b'a' + (return_index.min(25) as u8));
                    let short_label = format!(
                        "{letter} {}",
                        hex_session::service::text::verbatim(return_name)
                    );
                    let tooltip = theme::text(format!(
                        "send to {} · db",
                        hex_session::service::text::verbatim(return_name)
                    ));
                    let dial = super::device_panel::console_return_send_dial(
                        self,
                        cx,
                        id,
                        return_id,
                        short_label,
                        gain,
                    );
                    dials = dials.child(
                        div()
                            .id(gpui::ElementId::Name(
                                format!("console-send-{}-{}", id.value(), return_id.value()).into(),
                            ))
                            .debug_selector(move || {
                                format!("console-send-{}-{}", id.value(), return_id.value())
                            })
                            .w(px(64.0))
                            .h(px(48.0))
                            .flex_shrink_0()
                            .tooltip(move |_, cx| {
                                cx.new(|_| super::transport::MiniTooltip {
                                    kind: crate::tooltips::Kind::Identification,
                                    description: tooltip.clone(),
                                })
                                .into()
                            })
                            .child(dial),
                    );
                }
                sends_tracks = sends_tracks.child(dials);
            }
            let sends_main = div()
                .w(px(scene_width))
                .h_full()
                .flex_shrink_0()
                .px(px(5.0))
                .flex()
                .items_center()
                .border_l_1()
                .border_color(rgb(border))
                .bg(rgb(surface))
                .text_size(px(8.5))
                .text_color(rgb(muted_color))
                .child(theme::text("sends"));
            container = container.child(
                div()
                    .debug_selector(|| "console-sends-section".into())
                    .w_full()
                    .h(px(SENDS_SECTION_HEIGHT))
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(rgb(border))
                    .child(super::console_columns::pinned_row(
                        sends_tracks.child(div().flex_1().min_w(px(12.0)).bg(rgb(background))),
                        returns.width(),
                        sends_main,
                        SENDS_SECTION_HEIGHT,
                    )),
            );
        }

        // 3. Draggable vertical resize splitter handle directly above the fader section.
        container = container.child(self.console_mixer_resize_handle("console-mixer-resize", cx));

        // 4. Resizable vertical fader, meter, dB scale, pan, and activator section.
        let mut fader_tracks = div()
            .h_full()
            .flex_1()
            .min_w_0()
            .flex()
            .when(scroll_sub_px > 0.0, |row| row.ml(px(-scroll_sub_px)))
            .bg(rgb(surface));

        for column in page.displayed_columns() {
            let Some(column) = column else {
                fader_tracks = fader_tracks.child(super::session_grid::pending_device_column(
                    active_theme,
                    column_width,
                ));
                continue;
            };
            let Some(track) = state
                .project
                .tracks()
                .get(column.index)
                .filter(|track| track.id() == column.id)
            else {
                continue;
            };
            let id = track.id();
            let column_width = self.console_track_width(id);
            let compact = column_width < COMPACT_COLUMN_WIDTH_THRESHOLD;
            if column_width < MIN_COLUMN_WIDTH {
                let mut strip = div()
                    .relative()
                    .debug_selector(move || format!("console-mixer-column-{}", id.value()))
                    .w(px(column_width))
                    .h_full()
                    .flex_shrink_0()
                    .overflow_hidden()
                    .border_l_1()
                    .border_color(rgb(border))
                    .flex()
                    .justify_center()
                    .pt(px(FADER_SECTION_TOP_PAD))
                    .pb(px(FADER_SECTION_BOTTOM_PAD));
                if column_width >= 72. {
                    strip = strip.child(
                        div()
                            .debug_selector(move || format!("console-track-gain-{}", id.value()))
                            .child(self.track_volume_fader_with_width(track, 34., cx)),
                    );
                }
                fader_tracks =
                    fader_tracks.child(
                        strip
                            .child(div().pt(px(meter_top_offset())).child(
                                self.meter_slot_or_inline(
                                    MeterTarget::ConsoleTrack {
                                        id,
                                        height: meter_height,
                                    },
                                    active_theme,
                                ),
                            ))
                            .child(
                                div()
                                    .absolute()
                                    .bottom_0()
                                    .left_0()
                                    .right_0()
                                    .h(px(BOTTOM_COLOR_BAR_HEIGHT))
                                    .bg(rgb(
                                        theme::element_colors(active_theme, track.color()).accent
                                    )),
                            )
                            .child(self.console_column_resize_handle(
                                id,
                                format!("console-mixer-column-resize-{}", id.value()),
                                cx,
                            )),
                    );
                continue;
            }
            let track_number = (column.index + 1).to_string();
            let (muted, soloed, solo_locked) = self.displayed_track_switches(track);
            let (act_bg, act_fg) = super::track_gain::activator_colors(active_theme, !muted);
            let (solo_bg, solo_fg, solo_border) = super::track_gain::solo_button_colors(
                active_theme,
                soloed,
                solo_locked,
                theme::PaletteRole::Secondary,
            );
            let activator = toggle_button_with_style(
                "",
                if muted {
                    "activate track"
                } else {
                    "deactivate track"
                },
                ("console-track-mute", id.value()),
                theme::action_style(active_theme).with_state_colors(act_bg, act_fg),
            )
            .debug_selector(move || format!("console-track-mute-{}", id.value()))
            .w(px(if compact { 22.0 } else { 30.0 }))
            .h(px(16.0))
            .rounded(px(2.0))
            .border_1()
            .border_color(rgb(border))
            .text_size(px(if compact { 8.5 } else { 9.5 }))
            .child(theme::text(track_number))
            .on_click(cx.listener(move |view, _, _, cx| {
                cx.stop_propagation();
                view.toggle_mute(id);
                cx.notify();
            }));
            let solo = toggle_button_with_style(
                "s",
                super::track_gain::SOLO_BUTTON_TOOLTIP,
                ("console-track-solo", id.value()),
                theme::action_style(active_theme).with_state_colors(solo_bg, solo_fg),
            )
            .debug_selector(move || format!("console-track-solo-{}", id.value()))
            .relative()
            .w(px(if compact { 18.0 } else { 22.0 }))
            .h(px(16.0))
            .rounded(px(2.0))
            .border_1()
            .border_color(rgb(solo_border))
            .text_size(px(if compact { 8.5 } else { 9.5 }))
            .child(super::track_gain::solo_lock_strip(
                id,
                solo_locked,
                active_theme,
                cx,
            ))
            .on_click(cx.listener(move |view, event: &gpui::ClickEvent, _, cx| {
                cx.stop_propagation();
                if event.modifiers().alt {
                    view.toggle_solo_lock(id);
                } else {
                    view.toggle_solo(id, !event.modifiers().secondary());
                }
                cx.notify();
            }));
            let fader = self.track_volume_fader_with_width(
                track,
                if compact {
                    34.0
                } else {
                    hex_widgets::MIXER_FADER_WIDTH
                },
                cx,
            );
            let pan = self.track_pan_dial(track, cx);
            let peak_box = self.peak_readout_slot_or_inline(
                PeakReadoutTarget::Track(id),
                if compact { 38.0 } else { 56.0 },
                active_theme,
            );
            let arm_row = div()
                .flex()
                .items_center()
                .justify_center()
                .gap(px(if compact { 2.0 } else { 3.0 }))
                .child(
                    self.record_arm_button(
                        super::sample_recorder::Arm::Output(hex_engine::OutputCaptureId::Track(id)),
                        cx,
                    )
                    .w(px(20.0)),
                )
                .child(self.track_processing_bypass_button(active_theme, track, 16.0, true, cx));
            let left_col = div()
                .flex_1()
                .min_w_0()
                .h_full()
                .flex()
                .flex_col()
                .justify_between()
                .items_center()
                .child(peak_box)
                .child(self.console_device_slots(
                    ("console-track-devices", id.value()),
                    super::device_panel::DevicePanelOwner::Track(id),
                    super::device_panel::track_chain(&state.project, track),
                    active_theme,
                    cx,
                ))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .gap(px(2.0))
                        .child(pan)
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(if compact { 2.0 } else { 3.0 }))
                                .child(activator)
                                .child(solo),
                        )
                        .child(arm_row),
                );
            let right_col = div()
                .h_full()
                .flex_shrink_0()
                .flex()
                .items_start()
                .gap(px(2.0))
                .child(
                    div()
                        .debug_selector(move || format!("console-track-gain-{}", id.value()))
                        .h_full()
                        .flex_shrink_0()
                        .flex()
                        .child(fader),
                )
                .child(
                    div()
                        .pt(px(meter_top_offset()))
                        .flex_shrink_0()
                        .flex()
                        .items_start()
                        .gap(px(1.0))
                        .child(self.meter_slot_or_inline(
                            MeterTarget::ConsoleTrack {
                                id,
                                height: meter_height,
                            },
                            active_theme,
                        ))
                        .children(
                            (!compact).then(|| db_scale_ruler(active_theme, meter_height, 15.0)),
                        ),
                );
            let color_bar = div()
                .w_full()
                .h(px(BOTTOM_COLOR_BAR_HEIGHT))
                .flex_shrink_0()
                .bg(rgb(
                    theme::element_colors(active_theme, track.color()).accent
                ));
            let track_col = div()
                .relative()
                .debug_selector(move || format!("console-mixer-column-{}", id.value()))
                .w(px(column_width))
                .h_full()
                .flex_shrink_0()
                .flex()
                .flex_col()
                .border_l_1()
                .border_color(rgb(border))
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .px(px(if compact { 2.0 } else { 4.0 }))
                        .pt(px(FADER_SECTION_TOP_PAD))
                        .pb(px(FADER_SECTION_BOTTOM_PAD))
                        .flex()
                        .gap(px(if compact { 2.0 } else { 4.0 }))
                        .child(left_col)
                        .child(right_col),
                )
                .child(color_bar)
                .child(self.console_column_resize_handle(
                    id,
                    format!("console-mixer-column-resize-{}", id.value()),
                    cx,
                ));
            fader_tracks = fader_tracks.child(track_col);
        }

        let main_peak =
            self.peak_readout_slot_or_inline(PeakReadoutTarget::Main, 32.0, active_theme);
        let main_fader = self.main_volume_fader(cx);
        let main_col = div()
            .debug_selector(|| "console-main-mixer-column".into())
            .w(px(scene_width))
            .h_full()
            .flex_shrink_0()
            .flex()
            .flex_col()
            .border_l_1()
            .border_color(rgb(border))
            .bg(rgb(surface))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px(px(3.0))
                    .pt(px(FADER_SECTION_TOP_PAD))
                    .pb(px(FADER_SECTION_BOTTOM_PAD))
                    .flex()
                    .gap(px(2.0))
                    .child(
                        div()
                            .w(px(32.0))
                            .h_full()
                            .flex_shrink_0()
                            .flex()
                            .flex_col()
                            .justify_between()
                            .items_center()
                            .child(main_peak)
                            .child(
                                self.console_device_slots(
                                    "console-main-devices",
                                    super::device_panel::DevicePanelOwner::Main,
                                    state
                                        .project
                                        .main_devices()
                                        .iter()
                                        .map(hex_project::TrackDeviceRef::Effect),
                                    active_theme,
                                    cx,
                                ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .gap(px(3.0))
                                    .child(
                                        div()
                                            .w(px(30.0))
                                            .h(px(15.0))
                                            .rounded(px(2.0))
                                            .border_1()
                                            .border_color(rgb(border))
                                            .bg(rgb(theme::color_in(
                                                active_theme,
                                                theme::PaletteRole::Raised,
                                            )))
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(8.0))
                                            .text_color(rgb(theme::color_in(
                                                active_theme,
                                                theme::PaletteRole::Text,
                                            )))
                                            .child(theme::text("main")),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .gap(px(2.0))
                                            .child(self.main_processing_bypass_button(
                                                active_theme,
                                                16.0,
                                                true,
                                                cx,
                                            ))
                                            .child(self.record_arm_button(
                                                super::sample_recorder::Arm::Main,
                                                cx,
                                            )),
                                    ),
                            ),
                    )
                    .child(
                        div()
                            .h_full()
                            .flex_shrink_0()
                            .flex()
                            .items_start()
                            .gap(px(1.0))
                            .child(
                                div()
                                    .debug_selector(|| "main-track-controls".into())
                                    .h_full()
                                    .flex_shrink_0()
                                    .flex()
                                    .child(main_fader),
                            )
                            .child(
                                div()
                                    .pt(px(meter_top_offset()))
                                    .flex_shrink_0()
                                    .flex()
                                    .items_start()
                                    .gap(px(1.0))
                                    .child(self.meter_slot_or_inline(
                                        MeterTarget::ConsoleMain {
                                            height: meter_height,
                                        },
                                        active_theme,
                                    ))
                                    .child(db_scale_ruler(active_theme, meter_height, 14.0)),
                            ),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .h(px(BOTTOM_COLOR_BAR_HEIGHT))
                    .flex_shrink_0()
                    .bg(rgb(theme::color_in(
                        active_theme,
                        theme::PaletteRole::Primary,
                    ))),
            );

        container.child(super::console_columns::pinned_row(
            fader_tracks.child(div().flex_1().min_w(px(12.0)).bg(rgb(background))),
            returns.width(),
            main_col,
            fader_height,
        ))
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::super::clip_drag_ui_test::{audio_project, editor_window};
    use super::*;
    use gpui::{
        Modifiers, MouseButton, MouseDownEvent, TestAppContext, VisualTestContext, point, size,
    };
    use hex_project::TrackId;

    #[gpui::test]
    fn console_sends_follow_all_return_pages_and_keep_drafts_on_resize(cx: &mut TestAppContext) {
        cx.update(super::super::bind_editor_keys);
        let (project, first, second, _) = audio_project();
        let mut model = hex_project::Editor::new(project, 32).unwrap();
        for index in 0..16 {
            model
                .execute(hex_project::Command::from(
                    hex_project::TrackCommand::AddReturnTrack {
                        name: format!("bus {index}"),
                    },
                ))
                .unwrap();
        }
        let ids: Vec<_> = model
            .project()
            .return_tracks()
            .iter()
            .map(hex_project::ReturnTrack::id)
            .collect();
        let (handle, editor) = editor_window(cx, model.project().clone(), Default::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        editor.update(&mut visual, |view, cx| {
            view.mode = super::super::EditorMode::Session;
            cx.notify();
        });
        visual.simulate_resize(size(px(1400.0), px(800.0)));
        visual.run_until_parked();
        let selector = |track: TrackId, id: hex_project::ReturnId, suffix: &str| {
            Box::leak(
                format!("return-send-{}-{}{suffix}", track.value(), id.value()).into_boxed_str(),
            ) as &'static str
        };
        let field_id = selector(second, ids[1], "-value");
        let field = visual.debug_bounds(field_id).unwrap().center();
        visual.simulate_click(field, Modifiers::default());
        visual.simulate_keystrokes("secondary-a");
        visual.simulate_input("unfinished");
        visual.run_until_parked();
        let next = visual.debug_bounds("console-return-next").unwrap().center();
        visual.simulate_click(next, Modifiers::default());
        visual.run_until_parked();
        assert!(
            visual.debug_bounds(field_id).is_some(),
            "paging cannot remove a send draft"
        );
        visual.simulate_resize(size(px(640.0), px(540.0)));
        visual.run_until_parked();
        let field = visual.debug_bounds(field_id).unwrap();
        let sends_col = visual
            .debug_bounds(Box::leak(
                format!("console-sends-column-{}", second.value()).into_boxed_str(),
            ))
            .unwrap();
        assert!(
            sends_col.contains(&field.center()),
            "both draft axes survive a narrow page"
        );
        editor.read_with(&visual, |view, cx| {
            assert_eq!(
                super::super::device_panel::pending_send(view, cx)
                    .unwrap()
                    .0,
                second
            )
        });
        visual.simulate_click(field.center(), Modifiers::default());
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        editor.read_with(&visual, |view, cx| {
            assert!(
                super::super::device_panel::pending_send(view, cx).is_none(),
                "escape retires the invalid draft before paging"
            )
        });
        visual.simulate_resize(size(px(1400.0), px(800.0)));
        visual.run_until_parked();
        // Restore the first page through the same public pager the user uses.
        let previous = visual
            .debug_bounds("console-return-previous")
            .unwrap()
            .center();
        visual.simulate_click(previous, Modifiers::default());
        editor.update(&mut visual, |view, cx| {
            view.session_grid.track_start = 0;
            cx.notify();
        });
        visual.run_until_parked();
        for pair in ids.chunks(2) {
            for track in [first, second] {
                let sends_col = visual
                    .debug_bounds(Box::leak(
                        format!("console-sends-column-{}", track.value()).into_boxed_str(),
                    ))
                    .unwrap();
                let header = visual
                    .debug_bounds(Box::leak(
                        format!("session-track-{}", track.value()).into_boxed_str(),
                    ))
                    .unwrap();
                assert_eq!(sends_col.left(), header.left());
                for id in pair {
                    let field = visual
                        .debug_bounds(selector(track, *id, "-value"))
                        .unwrap_or_else(|| {
                            panic!("missing send field for track {track:?}, Return {id:?}")
                        });
                    assert!(sends_col.contains(&field.center()));
                    let cell = visual
                        .debug_bounds(Box::leak(
                            format!("console-send-{}-{}", track.value(), id.value())
                                .into_boxed_str(),
                        ))
                        .unwrap();
                    assert!(cell.contains(&field.center()));
                    assert!(field.right() <= sends_col.right());
                }
            }
            let next = visual.debug_bounds("console-return-next").unwrap().center();
            visual.simulate_click(next, Modifiers::default());
            visual.run_until_parked();
        }
        assert_eq!(
            editor.read_with(&visual, |view, _| view
                .state
                .as_ref()
                .unwrap()
                .project
                .clone()),
            model.project().clone().into(),
            "presentation and canceled drafts do not edit the project"
        );
    }

    #[gpui::test]
    fn device_slots_follow_chain_order_and_scroll_without_moving_the_mixer(
        cx: &mut TestAppContext,
    ) {
        use hex_project::{Command, DeviceCommand, TrackCommand};
        let (project, track, _, _) = audio_project();
        let mut model = hex_project::Editor::new(project, 8).unwrap();
        let effect = hex_engine::default_native_device_state(
            hex_engine::native_device_catalog().unwrap()[0].type_id,
        )
        .unwrap();
        model
            .execute(Command::from(DeviceCommand::InsertInstrument {
                track,
                state: hex_project::test_instrument_state().unwrap(),
            }))
            .unwrap();
        for _ in 0..12 {
            model
                .execute(Command::from(DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: effect.clone(),
                }))
                .unwrap();
        }
        for i in 0..10 {
            model
                .execute(Command::from(TrackCommand::AddTrack {
                    name: format!("track {i}"),
                }))
                .unwrap();
        }
        model
            .execute(Command::from(TrackCommand::AddReturnTrack {
                name: "send".into(),
            }))
            .unwrap();
        let return_track = model.project().return_tracks()[0].id();
        for command in [
            DeviceCommand::InsertReturnDevice {
                return_track,
                before: None,
                state: effect.clone(),
            },
            DeviceCommand::InsertMainDevice {
                before: None,
                state: effect,
            },
        ] {
            model.execute(Command::from(command)).unwrap();
        }
        let project = model.project();
        let (handle, editor) = editor_window(cx, project.clone(), Default::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        editor.update(&mut visual, |view, cx| {
            view.mode = super::super::EditorMode::Session;
            cx.notify();
        });
        visual.simulate_resize(size(px(1200.0), px(800.0)));
        visual.run_until_parked();
        let slot = |device: &hex_project::Device| -> &'static str {
            Box::leak(format!("console-device-slot-{}", device.id().value()).into_boxed_str())
        };
        let strip = project.track(track).unwrap();
        let first = visual
            .debug_bounds(slot(strip.instrument().unwrap()))
            .unwrap();
        let next = visual.debug_bounds(slot(&strip.devices()[0])).unwrap();
        let last = slot(strip.devices().last().unwrap());
        let pan = Box::leak(format!("track-pan-{}", track.value()).into_boxed_str());
        let controls = visual.debug_bounds(pan).unwrap();
        assert!(
            first.bottom() <= next.top() && next.bottom() <= controls.top(),
            "instrument {first:?}, effect {next:?}, pan {controls:?}"
        );
        let bus = visual
            .debug_bounds(slot(&project.return_tracks()[0].devices()[0]))
            .unwrap();
        let main = visual
            .debug_bounds(slot(&project.main_devices()[0]))
            .unwrap();
        assert!(first.right() < bus.left() && bus.right() < main.left());
        assert!(visual.debug_bounds(last).unwrap().bottom() > controls.top());
        visual.simulate_event(gpui::ScrollWheelEvent {
            position: first.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.0), px(-400.0))),
            touch_phase: gpui::TouchPhase::Moved,
            ..Default::default()
        });
        visual.run_until_parked();
        let end = visual.debug_bounds(last).unwrap();
        assert!(
            end.top() >= first.top() && end.bottom() <= controls.top(),
            "{first:?} {end:?} {controls:?}"
        );
        assert_eq!(visual.debug_bounds(pan).unwrap(), controls);
        assert_eq!(
            editor.read_with(&visual, |view, _| view.console_scroll_px()),
            0.0
        );
    }

    #[gpui::test]
    fn console_columns_align_and_keep_distinct_controls(cx: &mut TestAppContext) {
        let (project, first, second, _) = audio_project();
        let (handle, editor) = editor_window(cx, project, Default::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        editor.update(&mut visual, |view, cx| {
            view.mode = super::super::EditorMode::Session;
            view.selected_track = Some(first);
            cx.notify();
        });
        visual.run_until_parked();
        for id in [first, second] {
            let selector = |prefix: &str| {
                Box::leak(format!("{prefix}-{}", id.value()).into_boxed_str()) as &'static str
            };
            let column = visual
                .debug_bounds(selector("console-mixer-column"))
                .unwrap();
            let header = visual.debug_bounds(selector("session-track")).unwrap();
            assert_eq!(column.left(), header.left());
            assert_eq!(column.size.width, header.size.width);
            let gain = visual.debug_bounds(selector("console-track-gain")).unwrap();
            let mute = visual.debug_bounds(selector("console-track-mute")).unwrap();
            let solo = visual.debug_bounds(selector("console-track-solo")).unwrap();
            let meter = visual
                .debug_bounds(selector("console-track-meter"))
                .unwrap();
            assert!(column.contains(&gain.center()));
            assert!(column.contains(&mute.center()));
            assert!(column.contains(&solo.center()));
            assert!(column.contains(&meter.center()));
            assert!(mute.right() <= gain.left());
            assert!(gain.right() <= meter.left());
            assert!(visual.debug_bounds(selector("track-pan")).is_some());
            assert!(
                visual
                    .debug_bounds(selector("console-track-peak"))
                    .is_some()
            );
        }
        assert!(
            visual.debug_bounds("console-track-gain-owner").is_none(),
            "visible controls are not mounted again in the footer"
        );
    }

    #[gpui::test]
    fn pinned_main_column_aligns_and_selects_its_actual_device_chain(cx: &mut TestAppContext) {
        let (project, first, _, _) = audio_project();
        let mut model = hex_project::Editor::new(project, 8).unwrap();
        let hex_project::Created::Scene(scene) = model
            .execute(hex_project::Command::from(
                hex_project::ClipCommand::AddScene { name: "one".into() },
            ))
            .unwrap()
        else {
            panic!("scene result")
        };
        let (handle, editor) = editor_window(cx, model.project().clone(), Default::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        editor.update(&mut visual, |view, cx| {
            view.mode = super::super::EditorMode::Session;
            view.selected_track = Some(first);
            cx.notify();
        });
        for width in [640.0, 1200.0] {
            visual.simulate_resize(size(px(width), px(800.0)));
            visual.run_until_parked();
            let header = visual.debug_bounds("console-main-header").unwrap();
            let scenes = visual.debug_bounds("session-scenes-header").unwrap();
            let column = visual.debug_bounds("console-main-mixer-column").unwrap();
            let slider = visual.debug_bounds("main-volume-slider").unwrap();
            let arm = visual.debug_bounds("sample-arm-main-0").unwrap();
            let scene_label = visual
                .debug_bounds(Box::leak(
                    format!("console-scene-menu-{}", scene.value()).into_boxed_str(),
                ))
                .unwrap();
            assert_eq!(header, scenes);
            assert_eq!(header.left(), column.left());
            assert_eq!(header.size.width, column.size.width);
            let launch = visual
                .debug_bounds(Box::leak(
                    format!("console-launch-scene-{}", scene.value()).into_boxed_str(),
                ))
                .unwrap();
            assert_eq!(column.size.width, px(110.0));
            assert_eq!(launch.left(), column.left() + px(8.0));
            assert_eq!(scene_label.left(), launch.right() + px(4.0));
            let meter = visual.debug_bounds("main-output-meter").unwrap();
            assert!(slider.right() <= meter.left());
            assert!(meter.right() <= column.right());
            assert!(slider.left() >= column.left() && slider.right() <= column.right());
            assert!(slider.top() >= column.top() && slider.bottom() <= column.bottom());
            assert!(column.contains(&arm.center()));
            assert!(visual.debug_bounds("main-gain-up").is_none());
        }
        let header = visual.debug_bounds("console-main-header").unwrap();
        visual.simulate_click(header.center(), Modifiers::default());
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.selected_track.is_none());
            assert!(view.session_grid.focused_return.is_none());
            assert_eq!(
                view.device_panel.main_selected,
                Some(view.project_generation)
            );
            assert!(view.device_panel.active && view.audio_detail.clip_view_open);
        });
    }

    #[gpui::test]
    fn resizable_console_faders_grow_meters_and_support_cancel_reset_and_io_toggle(
        cx: &mut TestAppContext,
    ) {
        cx.update(super::super::bind_editor_keys);
        let (project, first, _, _) = audio_project();
        let (handle, editor) = editor_window(cx, project, Default::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1200.0), px(820.0)));
        editor.update(&mut visual, |view, cx| {
            view.mode = super::super::EditorMode::Session;
            view.audio_detail.clip_view_open = false;
            cx.notify();
        });
        visual.run_until_parked();

        let meter_selector: &'static str =
            Box::leak(format!("track-output-meter-{}", first.value()).into_boxed_str());
        let slider_selector: &'static str =
            Box::leak(format!("track-volume-{}-slider", first.value()).into_boxed_str());
        let initial_meter = visual.debug_bounds(meter_selector).unwrap();
        let initial_slider = visual.debug_bounds(slider_selector).unwrap();
        let handle_bounds = visual.debug_bounds("console-mixer-resize").unwrap();

        // Dragging the splitter handle upward grows both the vertical fader and stereo meter.
        let start = handle_bounds.center();
        let dragged = point(start.x, start.y - px(120.0));
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(dragged, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let taller_meter = visual.debug_bounds(meter_selector).unwrap();
        let taller_slider = visual.debug_bounds(slider_selector).unwrap();
        assert!(taller_meter.size.height > initial_meter.size.height + px(80.0));
        assert!(taller_slider.size.height > initial_slider.size.height + px(80.0));

        // Escape cancels an in-progress resize and restores prior height.
        visual.simulate_keystrokes("escape");
        visual.run_until_parked();
        let restored_meter = visual.debug_bounds(meter_selector).unwrap();
        assert_eq!(restored_meter.size.height, initial_meter.size.height);

        // Commit a resize drag, then double-click the handle to reset to default.
        let start = visual
            .debug_bounds("console-mixer-resize")
            .unwrap()
            .center();
        let dragged = point(start.x, start.y - px(90.0));
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(dragged, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(dragged, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let committed_meter = visual.debug_bounds(meter_selector).unwrap();
        assert!(committed_meter.size.height > initial_meter.size.height + px(60.0));

        let reset_pos = visual
            .debug_bounds("console-mixer-resize")
            .unwrap()
            .center();
        visual.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: reset_pos,
            modifiers: Modifiers::default(),
            click_count: 2,
            first_mouse: false,
        });
        visual.simulate_mouse_up(reset_pos, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            visual.debug_bounds(meter_selector).unwrap().size.height,
            initial_meter.size.height
        );

        // Toggling I/O section exposes per-track in/monitor/out controls.
        assert!(visual.debug_bounds("console-io-section").is_none());
        let io_toggle = visual.debug_bounds("console-toggle-io").unwrap().center();
        visual.simulate_click(io_toggle, Modifiers::default());
        visual.run_until_parked();
        assert!(visual.debug_bounds("console-io-section").is_some());
        let mon_in: &'static str =
            Box::leak(format!("console-io-mon-{}-in", first.value()).into_boxed_str());
        assert!(visual.debug_bounds(mon_in).is_some());
    }

    #[gpui::test]
    fn launcher_track_widths_keep_slot_actions_and_mixed_scroll_aligned(cx: &mut TestAppContext) {
        use hex_project::{ClipCommand, Created, Editor, TrackCommand};
        cx.update(super::super::bind_editor_keys);
        let (project, first, second, source) = audio_project();
        let mut model = Editor::new(project, 32).unwrap();
        let mut scene = |name: &str| {
            let Created::Scene(scene) = model
                .execute(ClipCommand::AddScene { name: name.into() }.into())
                .unwrap()
            else {
                panic!("scene")
            };
            scene
        };
        let filled = scene("clip");
        let empty = scene("empty");
        model
            .execute(
                ClipCommand::CopyArrangementAudioClipToSession {
                    source,
                    scene: filled,
                }
                .into(),
            )
            .unwrap();
        let clip = model
            .project()
            .session_cell(first, filled)
            .unwrap()
            .clip_id()
            .unwrap();
        for index in 0..10 {
            model
                .execute(
                    TrackCommand::AddTrack {
                        name: format!("track {index}"),
                    }
                    .into(),
                )
                .unwrap();
        }
        let (handle, editor) = editor_window(cx, model.project().clone(), Default::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        editor.update(&mut visual, |view, cx| {
            view.mode = super::super::EditorMode::Session;
            cx.notify();
        });
        visual.simulate_resize(size(px(1000.), px(800.)));
        visual.run_until_parked();
        let bounds = |v: &mut VisualTestContext, name: String| {
            v.debug_bounds(Box::leak(name.into_boxed_str()))
        };
        let id = first.value();
        let title = format!("clip-name-label-{}", clip.value());
        assert!(bounds(&mut visual, title.clone()).is_some());
        let from = bounds(&mut visual, format!("console-column-resize-{id}"))
            .unwrap()
            .center();
        let to = point(from.x - px(180.), from.y);
        visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert!(bounds(&mut visual, title).is_none());
        for (scene, prefix) in [(empty, "console-stop-cell"), (filled, "launch-audio")] {
            let cell = bounds(&mut visual, format!("console-cell-{id}-{}", scene.value())).unwrap();
            let button = bounds(&mut visual, format!("{prefix}-{id}-{}", scene.value())).unwrap();
            assert_eq!(cell.size.width, px(24.));
            assert_eq!(button.size.width, px(19.));
            assert!((cell.center().x - button.center().x).abs() <= px(1.));
            visual.simulate_click(button.center(), Modifiers::default());
            visual.run_until_parked();
            if scene == empty {
                // In this offline fixture the stop command reports the missing output.
                editor.read_with(&visual, |view, _| {
                    assert!(view.session_grid.selected_cell.is_none());
                    assert!(
                        view.error
                            .as_ref()
                            .is_some_and(|error| error.contains("audio output"))
                    );
                });
            }
        }
        editor.update(&mut visual, |view, cx| {
            assert_eq!(view.session_grid.selected_cell, Some((first, filled)));
            assert_eq!(view.detail_clip_id(), Some(clip));
            assert!(view.set_console_scroll_px(39., cx));
            assert_eq!(view.session_grid.track_start, 1);
            assert_eq!(view.session_grid.scroll_sub_px, 15.);
        });
        visual.run_until_parked();
        let id = second.value();
        let header = bounds(&mut visual, format!("session-track-{id}")).unwrap();
        for selector in [
            format!("console-cell-{id}-{}", filled.value()),
            format!("console-stop-row-{id}"),
            format!("console-mixer-column-{id}"),
        ] {
            let row = bounds(&mut visual, selector).unwrap();
            assert_eq!((row.left(), row.right()), (header.left(), header.right()));
        }
    }

    #[gpui::test]
    fn console_columns_resize_with_minimum_width_and_double_click_reset(cx: &mut TestAppContext) {
        use hex_ui_model::console_mixer_layout::{
            DEFAULT_COLUMN_WIDTH, MAX_COLUMN_WIDTH, MIN_COLUMN_WIDTH,
        };
        cx.update(super::super::bind_editor_keys);
        let (project, first, second, _) = audio_project();
        let (handle, editor) = editor_window(cx, project, Default::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        editor.update(&mut visual, |view, cx| {
            view.mode = super::super::EditorMode::Session;
            cx.notify();
        });
        visual.simulate_resize(size(px(1200.0), px(800.0)));
        visual.run_until_parked();

        let sel = |prefix: &str, id: TrackId| -> &'static str {
            Box::leak(format!("{prefix}-{}", id.value()).into_boxed_str())
        };
        let header_handle = sel("console-column-resize", first);
        let mixer_handle = sel("console-mixer-column-resize", first);
        assert_eq!(
            visual
                .debug_bounds(sel("session-track", first))
                .unwrap()
                .size
                .width,
            px(DEFAULT_COLUMN_WIDTH)
        );

        let drag = |visual: &mut VisualTestContext, delta: f32| {
            let from = visual.debug_bounds(header_handle).unwrap().center();
            let to = point(from.x + px(delta), from.y);
            visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
            visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
            visual.run_until_parked();
        };
        let width = |visual: &mut VisualTestContext, id| {
            visual
                .debug_bounds(sel("session-track", id))
                .unwrap()
                .size
                .width
        };
        drag(&mut visual, -5.);
        assert_eq!(width(&mut visual, first), px(DEFAULT_COLUMN_WIDTH));
        drag(&mut visual, -51.);
        assert_eq!(width(&mut visual, first), px(MIN_COLUMN_WIDTH));
        assert_eq!(width(&mut visual, second), px(DEFAULT_COLUMN_WIDTH));
        // The narrowest full mixer step keeps all controls inside its column.
        for id in [first, second] {
            let header = visual.debug_bounds(sel("session-track", id)).unwrap();
            let column = visual
                .debug_bounds(sel("console-mixer-column", id))
                .unwrap();
            let expected = if id == first {
                MIN_COLUMN_WIDTH
            } else {
                DEFAULT_COLUMN_WIDTH
            };
            assert_eq!(header.size.width, px(expected));
            assert_eq!(column.size.width, px(expected));
            assert_eq!(column.left(), header.left());
            let gain = visual.debug_bounds(sel("console-track-gain", id)).unwrap();
            let mute = visual.debug_bounds(sel("console-track-mute", id)).unwrap();
            let solo = visual.debug_bounds(sel("console-track-solo", id)).unwrap();
            let meter = visual.debug_bounds(sel("console-track-meter", id)).unwrap();
            assert!(column.contains(&gain.center()));
            assert!(column.contains(&mute.center()));
            assert!(column.contains(&solo.center()));
            assert!(column.contains(&meter.center()));
            assert!(mute.right() <= gain.left());
            assert!(gain.right() <= meter.left());
            assert!(visual.debug_bounds(sel("track-pan", id)).is_some());
            assert!(visual.debug_bounds(sel("console-track-peak", id)).is_some());
        }

        let from = visual.debug_bounds(header_handle).unwrap().center();
        let to = point(from.x - px(46.), from.y);
        visual.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(width(&mut visual, first), px(48.));
        visual.simulate_keystrokes("escape");
        visual.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(width(&mut visual, first), px(MIN_COLUMN_WIDTH));

        drag(&mut visual, -200.);
        assert_eq!(width(&mut visual, first), px(24.));
        assert_eq!(width(&mut visual, second), px(DEFAULT_COLUMN_WIDTH));
        let strip = visual
            .debug_bounds(sel("console-mixer-column", first))
            .unwrap();
        assert_eq!(strip.size.width, px(24.));
        assert!(
            visual
                .debug_bounds(sel("console-track-gain", first))
                .is_none()
        );
        assert_eq!(
            strip.right(),
            visual
                .debug_bounds(sel("session-track", second))
                .unwrap()
                .left()
        );

        // Drag mixer column handle far right to clamp cleanly at MAX_COLUMN_WIDTH.
        let start = visual.debug_bounds(mixer_handle).unwrap().center();
        let widened = point(start.x + px(400.0), start.y);
        visual.simulate_mouse_down(start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(widened, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(widened, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            visual
                .debug_bounds(sel("session-track", first))
                .unwrap()
                .size
                .width,
            px(MAX_COLUMN_WIDTH)
        );
        assert_eq!(
            visual
                .debug_bounds(sel("console-mixer-column", first))
                .unwrap()
                .size
                .width,
            px(MAX_COLUMN_WIDTH)
        );

        // Double-click resets back to DEFAULT_COLUMN_WIDTH.
        let reset = visual.debug_bounds(header_handle).unwrap().center();
        visual.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: reset,
            modifiers: Modifiers::default(),
            click_count: 2,
            first_mouse: false,
        });
        visual.simulate_mouse_up(reset, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        assert_eq!(
            visual
                .debug_bounds(sel("session-track", first))
                .unwrap()
                .size
                .width,
            px(DEFAULT_COLUMN_WIDTH)
        );
    }

    #[gpui::test]
    fn console_horizontal_scroll_middle_pan_and_scrollbar_scroll_clips_and_meters(
        cx: &mut TestAppContext,
    ) {
        cx.update(super::super::bind_editor_keys);
        let (project, first, _, _) = audio_project();
        let mut model = hex_project::Editor::new(project, 32).unwrap();
        let hex_project::Created::Scene(scene) = model
            .execute(hex_project::Command::from(
                hex_project::ClipCommand::AddScene { name: "one".into() },
            ))
            .unwrap()
        else {
            panic!("scene")
        };
        let mut last = first;
        for index in 0..14 {
            let hex_project::Created::Track(id) = model
                .execute(hex_project::Command::from(
                    hex_project::TrackCommand::AddTrack {
                        name: format!("track {index}"),
                    },
                ))
                .unwrap()
            else {
                panic!("track")
            };
            last = id;
        }
        let (handle, editor) = editor_window(cx, model.project().clone(), Default::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        editor.update(&mut visual, |view, cx| {
            view.mode = super::super::EditorMode::Session;
            cx.notify();
        });
        visual.simulate_resize(size(px(1000.0), px(700.0)));
        visual.run_until_parked();

        assert!(
            visual
                .debug_bounds("console-horizontal-scrollbar")
                .is_some()
        );
        let initial_scroll = editor.read_with(&visual, |view, _| view.console_scroll_px());
        assert_eq!(initial_scroll, 0.0);

        // 1. Two-finger horizontal scroll wheel over clips scrolls smoothly.
        let cell_sel: &'static str =
            Box::leak(format!("console-cell-{}-{}", first.value(), scene.value()).into_boxed_str());
        let clip_pos = visual.debug_bounds(cell_sel).unwrap().center();
        visual.simulate_event(gpui::ScrollWheelEvent {
            position: clip_pos,
            delta: gpui::ScrollDelta::Pixels(point(px(-90.0), px(0.0))),
            modifiers: Modifiers::default(),
            touch_phase: gpui::TouchPhase::Moved,
            ..Default::default()
        });
        visual.run_until_parked();
        let after_wheel = editor.read_with(&visual, |view, _| view.console_scroll_px());
        assert!(
            after_wheel > 50.0,
            "horizontal wheel over clips should scroll smoothly (got {after_wheel})"
        );
        // Header, scene clip cell, and mixer column stay pixel-aligned while scrolled.
        let first_header = visual
            .debug_bounds(Box::leak(
                format!("session-track-{}", first.value()).into_boxed_str(),
            ))
            .unwrap();
        let first_mixer = visual
            .debug_bounds(Box::leak(
                format!("console-mixer-column-{}", first.value()).into_boxed_str(),
            ))
            .unwrap();
        let first_cell = visual.debug_bounds(cell_sel).unwrap();
        assert_eq!(first_header.left(), first_mixer.left());
        assert_eq!(first_header.left(), first_cell.left());

        // 2. Vertical wheel over mixer/meters also scrolls horizontally.
        let mixer_row = visual.debug_bounds("console-mixer-row").unwrap();
        let mixer_pos = point(mixer_row.left() + px(160.0), mixer_row.center().y);
        visual.simulate_event(gpui::ScrollWheelEvent {
            position: mixer_pos,
            delta: gpui::ScrollDelta::Pixels(point(px(0.0), px(-120.0))),
            modifiers: Modifiers::default(),
            touch_phase: gpui::TouchPhase::Moved,
            ..Default::default()
        });
        visual.run_until_parked();
        let after_mixer_wheel = editor.read_with(&visual, |view, _| view.console_scroll_px());
        assert!(after_mixer_wheel > after_wheel + 80.0);

        // 3. Middle-mouse drag pans horizontally across tracks.
        let pan_start = visual.debug_bounds("console-mixer-row").unwrap().center();
        let pan_end = point(pan_start.x - px(160.0), pan_start.y);
        visual.simulate_mouse_down(pan_start, MouseButton::Middle, Modifiers::default());
        visual.simulate_mouse_move(pan_end, MouseButton::Middle, Modifiers::default());
        visual.simulate_mouse_up(pan_end, MouseButton::Middle, Modifiers::default());
        visual.run_until_parked();
        let after_pan = editor.read_with(&visual, |view, _| view.console_scroll_px());
        assert!(after_pan > after_mixer_wheel + 100.0);

        // 4. Dragging the horizontal scrollbar thumb to the far right reveals the last track
        // while keeping the Main column pinned on the right.
        let main_before = visual.debug_bounds("console-main-mixer-column").unwrap();
        let bar = visual.debug_bounds("console-horizontal-scrollbar").unwrap();
        let thumb = visual
            .debug_bounds("console-horizontal-scrollbar-thumb")
            .unwrap();
        let drag_start = thumb.center();
        let drag_end = point(bar.right() - px(2.0), drag_start.y);
        visual.simulate_mouse_down(drag_start, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(drag_end, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_up(drag_end, MouseButton::Left, Modifiers::default());
        visual.run_until_parked();
        let last_mixer = visual.debug_bounds(Box::leak(
            format!("console-mixer-column-{}", last.value()).into_boxed_str(),
        ));
        assert!(
            last_mixer.is_some(),
            "scrolling to far right should reveal the last track's mixer strip"
        );
        let main_after = visual.debug_bounds("console-main-mixer-column").unwrap();
        assert_eq!(main_before.left(), main_after.left());
    }
}
