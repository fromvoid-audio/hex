//! Top-dock panel view and transport/slot controls for the Reference Track Player.
use super::*;
use crate::editor::drag::BrowserAudioDrag;

impl EditorView {
    pub(in crate::editor) fn reference_player_panel(
        &self,
        modes: Div,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let rp = &self.device_panel.reference_player;
        let ref_track = self.reference_track();
        let has_track = ref_track.is_some();
        let playing = rp.is_playing();
        let monitoring_ref = rp.monitor_reference;
        let comparing = rp.compare_spectrum;
        let loop_enabled = rp.loop_enabled;
        let modified = self.reference_loop_modified();
        let edited = theme::element_colors(active_theme, ElementColor::Rose).accent;
        let amber = theme::element_colors(active_theme, ElementColor::Amber);
        let accent = active_theme.color(theme::PaletteRole::Primary);
        let bg = active_theme.color(theme::PaletteRole::Background);
        let surface = active_theme.color(theme::PaletteRole::Surface);
        let border = active_theme.color(theme::PaletteRole::Border);
        let text_color = active_theme.color(theme::PaletteRole::Text);
        let muted = active_theme.color(theme::PaletteRole::Muted);

        let pill = |id: &'static str,
                    label: String,
                    tooltip_text: &'static str,
                    active: bool,
                    active_bg: u32,
                    active_fg: u32| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .flex_shrink_0()
                .h(px(16.0))
                .px(px(5.0))
                .rounded(px(2.0))
                .border_1()
                .border_color(rgb(if active { active_bg } else { border }))
                .bg(rgb(if active { active_bg } else { bg }))
                .text_color(rgb(if active { active_fg } else { text_color }))
                .text_size(px(9.0))
                .line_height(px(14.0))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .whitespace_nowrap()
                .child(theme::text(label))
                .tooltip(move |_, cx| {
                    cx.new(|_| super::super::transport::MiniTooltip {
                        kind: crate::tooltips::Kind::Identification,
                        description: tooltip_text.into(),
                    })
                    .into()
                })
        };

        let row = || {
            div()
                .h(px(22.0))
                .flex_shrink_0()
                .flex()
                .items_center()
                .gap(px(4.0))
                .px_1()
                .bg(rgb(surface))
        };
        let mut header = div()
            .id("reference-transport")
            .flex()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(4.0))
            .overflow_x_scroll()
            .child(
                button(
                    active_theme,
                    "load…",
                    "choose a reference audio track (wav, aiff, flac)",
                    ("reference-load-button", 0),
                )
                .w_auto()
                .px_1()
                .debug_selector(|| "reference-load-button".into())
                .on_click(cx.listener(|view, _, _, cx| {
                    cx.stop_propagation();
                    view.prompt_load_reference_track(cx);
                })),
            );

        let mut details = None;
        if let Some(track) = ref_track {
            let gain_db = track.gain_millidb as f32 / 1_000.0;
            let gain_label = if gain_db.abs() < 0.05 {
                "0.0 db".to_owned()
            } else {
                format!("{gain_db:+.1} db")
            };
            let pos_text = format!(
                "{} / {}",
                format_time(rp.current_position(), rp.sample_rate),
                format_time(rp.total_frames, rp.sample_rate)
            );
            header = header
                .child(
                    pill(
                        "reference-play-toggle",
                        if playing { "pause" } else { "play" }.into(),
                        "play and listen to the reference, or pause it",
                        playing,
                        accent,
                        bg,
                    )
                    .on_click(cx.listener(|view, _, _, cx| {
                        cx.stop_propagation();
                        if view.device_panel.reference_player.is_playing() {
                            view.reference_toggle_play(cx);
                        } else {
                            view.set_reference_audition(true, cx);
                        }
                    })),
                )
                .child(
                    pill(
                        "reference-stop-button",
                        "stop".into(),
                        "stop and return to loop start or beginning",
                        false,
                        accent,
                        bg,
                    )
                    .on_click(cx.listener(|view, _, _, cx| {
                        cx.stop_propagation();
                        view.reference_stop(cx);
                    })),
                )
                .child(
                    pill(
                        "reference-loop-toggle",
                        if modified { "loop *" } else { "loop" }.into(),
                        "toggle reference loop · shift-click to store in the active or first empty slot",
                        loop_enabled,
                        if modified { edited } else { accent },
                        bg,
                    )
                    .on_click(cx.listener(|view, event: &gpui::ClickEvent, _, cx| {
                        cx.stop_propagation();
                        if event.modifiers().shift {
                            view.reference_store_current_loop(cx);
                        } else {
                            view.reference_toggle_loop(cx);
                        }
                    })),
                )
                .child(
                    pill(
                        "reference-ab-toggle",
                        if monitoring_ref { "ref" } else { "mix" }.into(),
                        "toggle reference / mix monitoring (shift+r)",
                        monitoring_ref,
                        amber.accent,
                        bg,
                    )
                    .on_click(cx.listener(|view, _, _, cx| {
                        cx.stop_propagation();
                        view.toggle_reference_audition(cx);
                    })),
                )
                .child(
                    pill(
                        "reference-compare-toggle",
                        "cmp".into(),
                        "overlay reference and master spectrum in distinct colors",
                        comparing,
                        amber.accent,
                        bg,
                    )
                    .on_click(cx.listener(|view, _, _, cx| {
                        cx.stop_propagation();
                        view.toggle_reference_spectrum_compare(cx);
                    })),
                );

            // 4 storable cue/loop slots (1..4)
            let mut slot_group = div().flex().items_center().gap(px(2.0)).ml(px(4.0));
            for index in 0..REFERENCE_SLOT_COUNT {
                let slot_idx = index as u8;
                let stored = track.slots[index].as_ref();
                let is_active = track.active_slot == Some(slot_idx);
                let has_loop = stored.is_some_and(|s| s.loop_enabled);
                let label = if has_loop {
                    format!("{} ↻", index + 1)
                } else {
                    format!("{}", index + 1)
                };
                let slot_id: &'static str = match index {
                    0 => "reference-slot-0",
                    1 => "reference-slot-1",
                    2 => "reference-slot-2",
                    _ => "reference-slot-3",
                };
                let tooltip = if is_active && modified {
                    "modified loop · shift-click to store · click to recall"
                } else if stored.is_some() {
                    "click to recall · shift-click to overwrite · alt-click to toggle loop · right-click to clear"
                } else {
                    "empty cue/loop slot · shift-click to store current position or loop"
                };
                let slot_bg = if is_active && modified {
                    edited
                } else if is_active {
                    amber.accent
                } else if stored.is_some() {
                    active_theme.color(theme::PaletteRole::Surface)
                } else {
                    bg
                };
                let slot_fg = if is_active {
                    bg
                } else if stored.is_some() {
                    text_color
                } else {
                    muted
                };
                let slot_border = if is_active || stored.is_some() {
                    amber.accent
                } else {
                    border
                };
                slot_group = slot_group.child(
                    div()
                        .id(slot_id)
                        .debug_selector(move || slot_id.into())
                        .flex_shrink_0()
                        .h(px(16.0))
                        .min_w(px(18.0))
                        .px(px(4.0))
                        .rounded(px(2.0))
                        .border_1()
                        .border_color(rgb(slot_border))
                        .bg(rgb(slot_bg))
                        .text_color(rgb(slot_fg))
                        .text_size(px(9.0))
                        .line_height(px(14.0))
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .whitespace_nowrap()
                        .child(theme::text(label))
                        .tooltip(move |_, cx| {
                            cx.new(|_| super::super::transport::MiniTooltip {
                                kind: crate::tooltips::Kind::Identification,
                                description: tooltip.into(),
                            })
                            .into()
                        })
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |view, event: &gpui::MouseDownEvent, _, cx| {
                                cx.stop_propagation();
                                if event.modifiers.shift {
                                    view.reference_store_slot(slot_idx, cx);
                                } else if event.modifiers.alt {
                                    view.reference_toggle_slot_loop(slot_idx, cx);
                                } else {
                                    view.reference_recall_slot(slot_idx, cx);
                                }
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |view, _, _, cx| {
                                cx.stop_propagation();
                                view.reference_clear_slot(slot_idx, cx);
                            }),
                        ),
                );
            }
            let lufs_readout = match (
                rp.displayed_mix_lufs(),
                rp.displayed_reference_lufs(track.gain_millidb),
            ) {
                (Some(mix), Some(ref_lufs)) => {
                    Some(format!("mix {mix:.1} · ref {ref_lufs:.1} lufs"))
                }
                (Some(mix), None) => Some(format!("mix {mix:.1} lufs")),
                (None, Some(ref_lufs)) => Some(format!("ref {ref_lufs:.1} lufs")),
                (None, None) => None,
            }
            .map(|lufs_text| {
                div()
                    .id("reference-lufs-readout")
                    .debug_selector(|| "reference-lufs-readout".into())
                    .ml(px(4.0))
                    .text_size(px(9.0))
                    .text_color(rgb(muted))
                    .whitespace_nowrap()
                    .child(theme::text(lufs_text))
            });
            let controls = row().id("reference-details").overflow_x_scroll()
                .child(slot_group)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(2.0))
                        .ml(px(4.0))
                        .child(
                            pill(
                                "reference-gain-down",
                                "−".into(),
                                "decrease reference gain by 1 db",
                                false,
                                accent,
                                bg,
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                cx.stop_propagation();
                                view.reference_adjust_gain_millidb(-GAIN_STEP_MILLIDB, cx);
                            })),
                        )
                        .child(
                            pill(
                                "reference-gain-readout",
                                gain_label,
                                "reference trim gain · click to reset to 0.0 db",
                                track.gain_millidb != 0,
                                accent,
                                bg,
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                cx.stop_propagation();
                                view.reference_set_gain_millidb(0, cx);
                            })),
                        )
                        .child(
                            pill(
                                "reference-gain-up",
                                "+".into(),
                                "increase reference gain by 1 db",
                                false,
                                accent,
                                bg,
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                cx.stop_propagation();
                                view.reference_adjust_gain_millidb(GAIN_STEP_MILLIDB, cx);
                            })),
                        )
                        .child(
                            pill(
                                "reference-lufs-match",
                                if rp.volume_match_pending {
                                    "match…".into()
                                } else {
                                    "match".into()
                                },
                                if rp.volume_match_pending {
                                    "waiting for project playback to measure mix lufs · click to cancel"
                                } else {
                                    "match reference volume to project mix based on lufs"
                                },
                                rp.volume_match_active || rp.volume_match_pending,
                                amber.accent,
                                bg,
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                cx.stop_propagation();
                                view.reference_toggle_lufs_match(cx);
                            })),
                        ),
                )
                .when_some(lufs_readout, |el, readout| el.child(readout))
                .child(
                    div()
                        .ml(px(4.0))
                        .text_size(px(9.0))
                        .text_color(rgb(muted))
                        .whitespace_nowrap()
                        .child(theme::text(pos_text)),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(2.0))
                        .child(
                            pill(
                                "reference-zoom-in",
                                "+".into(),
                                "zoom in reference waveform",
                                false,
                                accent,
                                bg,
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                cx.stop_propagation();
                                view.reference_zoom(true, None, cx);
                            })),
                        )
                        .child(
                            pill(
                                "reference-zoom-out",
                                "−".into(),
                                "zoom out reference waveform",
                                false,
                                accent,
                                bg,
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                cx.stop_propagation();
                                view.reference_zoom(false, None, cx);
                            })),
                        )
                        .child(
                            pill(
                                "reference-clear-button",
                                "clear".into(),
                                "remove reference track from project",
                                false,
                                accent,
                                bg,
                            )
                            .on_click(cx.listener(|view, _, _, cx| {
                                cx.stop_propagation();
                                view.reference_clear_track(cx);
                            })),
                        ),
                );
            details = Some(controls);
            header = header.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .ml(px(4.0))
                    .text_size(px(9.0))
                    .text_color(rgb(text_color))
                    .child(theme::text(hex_session::service::text::verbatim(
                        &track.name,
                    ))),
            );
        } else {
            header = header.child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(muted))
                    .child(theme::text("reference track player · no track loaded")),
            );
        }

        let body = if has_track {
            self.reference_waveform_body(cx)
        } else {
            let error_note = rp.error.clone();
            div()
                .id("reference-player-empty")
                .debug_selector(|| "reference-player-empty".into())
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_1()
                .bg(rgb(bg))
                .cursor_pointer()
                .on_click(cx.listener(|view, _, _, cx| {
                    cx.stop_propagation();
                    view.prompt_load_reference_track(cx);
                }))
                .child(
                    div()
                        .text_color(rgb(muted))
                        .child(theme::text("drop audio here or click load…")),
                )
                .children(
                    error_note
                        .map(|err| div().text_color(rgb(amber.accent)).child(theme::text(err))),
                )
        };

        div()
            .id("reference-player")
            .debug_selector(|| "reference-player".into())
            .overflow_hidden()
            .relative()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .flex()
            .flex_col()
            .text_xs()
            .child(row().child(header).child(modes))
            .children(details)
            .child(body)
            .on_drop(cx.listener(|view, drag: &BrowserAudioDrag, _, cx| {
                let current = view.browser_audio_drag_is_current(drag)
                    && !view.edit_pending()
                    && !view.has_blocking_overlay();
                view.clear_browser_audio_drag(drag);
                if !current {
                    view.error =
                        Some("reference drop canceled · try dragging the file again".into());
                    cx.notify();
                } else if view.import_reference_track_path(drag.path.clone(), cx) {
                    view.stop_browser_preview_for_drop();
                }
            }))
            .on_drop(cx.listener(|view, paths: &ExternalPaths, _, cx| {
                if let Some(path) = paths.paths().first() {
                    view.import_reference_track_path(path.clone(), cx);
                }
            }))
    }
}
