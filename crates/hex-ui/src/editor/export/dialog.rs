//! Unified in-app Export Audio modal replacing multi-step native OS prompts.
//! Exposes output scope, format, target sample rate, and peak/LUFS normalization
//! in one reviewable view before opening the single native destination save sheet.
use super::*;
use crate::theme::{self, PaletteRole};
use gpui::{Context, Div, FocusHandle, Window, div, prelude::*, px, relative, rgb};
use hex_session::service::{ExportNormalization, ExportOptions};
use std::path::PathBuf;

pub(in crate::editor) const STANDARD_EXPORT_RATES: [u32; 6] =
    [44_100, 48_000, 88_200, 96_000, 176_400, 192_000];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum ExportScope {
    Main,
    SelectedTracks,
    SharedReturns,
    StemsAndReturns,
}

impl ExportScope {
    pub(super) const ALL: [Self; 4] = [
        Self::Main,
        Self::SelectedTracks,
        Self::SharedReturns,
        Self::StemsAndReturns,
    ];

    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Main => "export-scope-main",
            Self::SelectedTracks => "export-scope-tracks",
            Self::SharedReturns => "export-scope-returns",
            Self::StemsAndReturns => "export-scope-stems",
        }
    }

    pub(super) fn is_batch(self) -> bool {
        matches!(self, Self::StemsAndReturns)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::editor) enum NormalizationPreset {
    Off,
    PeakMinus1,
    PeakMinus01,
    LoudnessMinus14,
    LoudnessMinus16,
    LoudnessMinus23,
}

impl NormalizationPreset {
    pub(super) const ALL: [Self; 6] = [
        Self::Off,
        Self::PeakMinus1,
        Self::PeakMinus01,
        Self::LoudnessMinus14,
        Self::LoudnessMinus16,
        Self::LoudnessMinus23,
    ];

    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Off => "export-norm-off",
            Self::PeakMinus1 => "export-norm-peak-1",
            Self::PeakMinus01 => "export-norm-peak-01",
            Self::LoudnessMinus14 => "export-norm-lufs-14",
            Self::LoudnessMinus16 => "export-norm-lufs-16",
            Self::LoudnessMinus23 => "export-norm-lufs-23",
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::PeakMinus1 => "peak -1.0 dbfs",
            Self::PeakMinus01 => "peak -0.1 dbfs",
            Self::LoudnessMinus14 => "-14 lufs · -1.0 tp",
            Self::LoudnessMinus16 => "-16 lufs · -1.0 tp",
            Self::LoudnessMinus23 => "-23 lufs · -1.0 tp",
        }
    }

    pub(super) fn to_normalization(self) -> ExportNormalization {
        match self {
            Self::Off => ExportNormalization::Off,
            Self::PeakMinus1 => ExportNormalization::Peak { target_dbfs: -1.0 },
            Self::PeakMinus01 => ExportNormalization::Peak { target_dbfs: -0.1 },
            Self::LoudnessMinus14 => ExportNormalization::Loudness {
                target_lufs: -14.0,
                true_peak_ceiling_dbfs: Some(-1.0),
            },
            Self::LoudnessMinus16 => ExportNormalization::Loudness {
                target_lufs: -16.0,
                true_peak_ceiling_dbfs: Some(-1.0),
            },
            Self::LoudnessMinus23 => ExportNormalization::Loudness {
                target_lufs: -23.0,
                true_peak_ceiling_dbfs: Some(-1.0),
            },
        }
    }
}

pub(in crate::editor) struct ExportModal {
    pub(super) handle: AnyWindowHandle,
    pub(super) generation: u64,
    pub(super) focus: FocusHandle,
    pub(super) previous: Option<FocusHandle>,
    pub(super) start: u64,
    pub(super) frames: Option<u64>,
    pub(super) has_selection: bool,
    pub(super) project_sample_rate: u32,
    pub(super) selected_tracks: Vec<hex_project::TrackId>,
    pub(super) returns: Vec<hex_engine::OutputCaptureId>,
    pub(super) stems: Vec<Stem>,
    pub(super) document_path: Option<PathBuf>,
    pub(super) scope: ExportScope,
    pub(super) format: ExportFormat,
    pub(super) target_sample_rate: Option<u32>,
    pub(super) normalization: NormalizationPreset,
}

impl ExportModal {
    pub(super) fn scope_available(&self, scope: ExportScope) -> bool {
        match scope {
            ExportScope::Main => true,
            ExportScope::SelectedTracks | ExportScope::StemsAndReturns => {
                !self.selected_tracks.is_empty()
            }
            ExportScope::SharedReturns => !self.returns.is_empty(),
        }
    }

    pub(super) fn scope_label(&self, scope: ExportScope) -> String {
        match scope {
            ExportScope::Main => "main mix".into(),
            ExportScope::SelectedTracks => {
                format!("selected tracks ({})", self.selected_tracks.len())
            }
            ExportScope::SharedReturns => format!("shared returns ({})", self.returns.len()),
            ExportScope::StemsAndReturns => {
                format!("selected stems & returns ({})", self.stems.len())
            }
        }
    }

    pub(super) fn build_signal(&self) -> Option<ExportSignal> {
        match self.scope {
            ExportScope::Main => Some(ExportSignal::Main),
            ExportScope::SelectedTracks if !self.selected_tracks.is_empty() => {
                Some(ExportSignal::CapturedMix(
                    self.selected_tracks
                        .iter()
                        .copied()
                        .map(hex_engine::OutputCaptureId::Track)
                        .collect(),
                ))
            }
            ExportScope::SharedReturns if !self.returns.is_empty() => {
                Some(ExportSignal::CapturedMix(self.returns.clone()))
            }
            ExportScope::StemsAndReturns if !self.selected_tracks.is_empty() => {
                Some(ExportSignal::Stems(self.stems.clone()))
            }
            _ => None,
        }
    }

    pub(super) fn effective_options(&self) -> ExportOptions {
        if self.scope.is_batch() {
            ExportOptions::default()
        } else {
            ExportOptions {
                target_sample_rate: self.target_sample_rate,
                normalization: self.normalization.to_normalization(),
            }
        }
    }

    pub(super) fn suggested_filename(&self) -> String {
        suggested_export_name(
            self.document_path.as_deref(),
            self.format,
            self.scope.is_batch(),
        )
    }

    pub(super) fn range_summary(&self) -> String {
        let rate = f64::from(self.project_sample_rate.max(1));
        if let Some(frames) = self.frames {
            let secs = frames as f64 / rate;
            if self.has_selection {
                format!("time selection · {:.2}s", secs)
            } else {
                format!("entire arrangement · {:.2}s", secs)
            }
        } else {
            "entire song (with finite tails)".into()
        }
    }
}

fn format_rate_label(rate: u32) -> String {
    if rate.is_multiple_of(1_000) {
        format!("{} khz", rate / 1_000)
    } else {
        format!("{}.{} khz", rate / 1_000, (rate % 1_000) / 100)
    }
}

impl EditorView {
    pub(in crate::editor) fn close_export_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(modal) = self.export_modal.take() {
            self.persistence.export_dialog_open = false;
            if let Some(previous) = modal.previous {
                previous.focus(window);
            } else {
                self.focus.focus(window);
            }
            cx.notify();
        }
    }

    pub(super) fn confirm_export_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(modal) = self.export_modal.take() else {
            return;
        };
        if let Some(previous) = modal.previous.as_ref() {
            previous.focus(window);
        } else {
            self.focus.focus(window);
        }
        if !self.export_project_is_current(modal.generation, cx) {
            return;
        }
        let Some(signal) = modal.build_signal() else {
            self.persistence.export_dialog_open = false;
            self.error = Some("export output selection is empty".into());
            cx.notify();
            return;
        };
        let options = modal.effective_options();
        self.export_path_dialog(
            ExportJobRequest {
                handle: modal.handle,
                start: modal.start,
                frames: modal.frames,
                signal,
                format: modal.format,
                options,
            },
            cx,
        );
    }

    pub(in crate::editor) fn export_dialog_overlay(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        let modal = self.export_modal.as_ref()?;
        let active = theme::ActiveTheme::get(cx);
        let control = theme::control_style(active);
        let is_batch = modal.scope.is_batch();
        let effective_rate = if is_batch {
            modal.project_sample_rate
        } else {
            modal
                .target_sample_rate
                .unwrap_or(modal.project_sample_rate)
        };

        let section_title = |title: &'static str| {
            div()
                .text_size(px(10.5))
                .text_color(rgb(active.color(PaletteRole::Muted)))
                .child(theme::text(title))
        };

        // 1. Scope buttons
        let mut scope_row = div().flex().flex_wrap().gap(px(4.0));
        for scope in ExportScope::ALL {
            let available = modal.scope_available(scope);
            let selected = modal.scope == scope;
            let id = scope.id();
            let mut pill = div()
                .id(id)
                .debug_selector(move || id.into())
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .border_1()
                .border_color(rgb(if selected {
                    control.accent
                } else {
                    active.color(PaletteRole::Border)
                }))
                .bg(rgb(if selected {
                    control.accent
                } else {
                    active.color(PaletteRole::Surface)
                }))
                .text_size(px(11.0))
                .text_color(rgb(if selected {
                    control.accent_text
                } else {
                    active.color(PaletteRole::Text)
                }))
                .opacity(if available { 1.0 } else { 0.4 })
                .child(theme::text(modal.scope_label(scope)));
            if available {
                pill = pill
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(modal) = view.export_modal.as_mut() {
                            modal.scope = scope;
                            cx.notify();
                        }
                    }));
            }
            scope_row = scope_row.child(pill);
        }

        // 2. Format buttons
        let mut format_row = div().flex().flex_wrap().gap(px(4.0));
        for (idx, &format) in ExportFormat::ALL.iter().enumerate() {
            let selected = modal.format == format;
            format_row = format_row.child(
                div()
                    .id(("export-format", idx))
                    .debug_selector(move || format!("export-format-{idx}"))
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                    .border_1()
                    .border_color(rgb(if selected {
                        control.accent
                    } else {
                        active.color(PaletteRole::Border)
                    }))
                    .bg(rgb(if selected {
                        control.accent
                    } else {
                        active.color(PaletteRole::Surface)
                    }))
                    .text_size(px(11.0))
                    .text_color(rgb(if selected {
                        control.accent_text
                    } else {
                        active.color(PaletteRole::Text)
                    }))
                    .cursor_pointer()
                    .child(theme::text(format_label(format)))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(modal) = view.export_modal.as_mut() {
                            modal.format = format;
                            cx.notify();
                        }
                    })),
            );
        }

        // 3. Target sample rate buttons
        let mut rate_row = div().flex().flex_wrap().gap(px(4.0));
        let project_rate_selected = !is_batch && modal.target_sample_rate.is_none();
        let mut project_rate_pill = div()
            .id("export-rate-project")
            .debug_selector(|| "export-rate-project".into())
            .px(px(8.0))
            .py(px(4.0))
            .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
            .border_1()
            .border_color(rgb(if project_rate_selected || is_batch {
                control.accent
            } else {
                active.color(PaletteRole::Border)
            }))
            .bg(rgb(if project_rate_selected || is_batch {
                control.accent
            } else {
                active.color(PaletteRole::Surface)
            }))
            .text_size(px(11.0))
            .text_color(rgb(if project_rate_selected || is_batch {
                control.accent_text
            } else {
                active.color(PaletteRole::Text)
            }))
            .child(theme::text(format!(
                "project ({})",
                format_rate_label(modal.project_sample_rate)
            )));
        if !is_batch {
            project_rate_pill =
                project_rate_pill
                    .cursor_pointer()
                    .on_click(cx.listener(|view, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(modal) = view.export_modal.as_mut() {
                            modal.target_sample_rate = None;
                            cx.notify();
                        }
                    }));
        }
        rate_row = rate_row.child(project_rate_pill);
        for rate in STANDARD_EXPORT_RATES {
            let selected = !is_batch && modal.target_sample_rate == Some(rate);
            let mut pill = div()
                .id(("export-rate", rate as usize))
                .debug_selector(move || format!("export-rate-{rate}"))
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .border_1()
                .border_color(rgb(if selected {
                    control.accent
                } else {
                    active.color(PaletteRole::Border)
                }))
                .bg(rgb(if selected {
                    control.accent
                } else {
                    active.color(PaletteRole::Surface)
                }))
                .text_size(px(11.0))
                .text_color(rgb(if selected {
                    control.accent_text
                } else {
                    active.color(PaletteRole::Text)
                }))
                .opacity(if is_batch { 0.4 } else { 1.0 })
                .child(theme::text(format_rate_label(rate)));
            if !is_batch {
                pill = pill
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(modal) = view.export_modal.as_mut() {
                            modal.target_sample_rate = Some(rate);
                            cx.notify();
                        }
                    }));
            }
            rate_row = rate_row.child(pill);
        }

        // 4. Normalization buttons
        let mut norm_row = div().flex().flex_wrap().gap(px(4.0));
        for preset in NormalizationPreset::ALL {
            let selected = if is_batch {
                preset == NormalizationPreset::Off
            } else {
                modal.normalization == preset
            };
            let id = preset.id();
            let mut pill = div()
                .id(id)
                .debug_selector(move || id.into())
                .px(px(8.0))
                .py(px(4.0))
                .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                .border_1()
                .border_color(rgb(if selected {
                    control.accent
                } else {
                    active.color(PaletteRole::Border)
                }))
                .bg(rgb(if selected {
                    control.accent
                } else {
                    active.color(PaletteRole::Surface)
                }))
                .text_size(px(11.0))
                .text_color(rgb(if selected {
                    control.accent_text
                } else {
                    active.color(PaletteRole::Text)
                }))
                .opacity(if is_batch && preset != NormalizationPreset::Off {
                    0.4
                } else {
                    1.0
                })
                .child(theme::text(preset.label()));
            if !is_batch {
                pill = pill
                    .cursor_pointer()
                    .on_click(cx.listener(move |view, _, _, cx| {
                        cx.stop_propagation();
                        if let Some(modal) = view.export_modal.as_mut() {
                            modal.normalization = preset;
                            cx.notify();
                        }
                    }));
            }
            norm_row = norm_row.child(pill);
        }

        let norm_summary = if is_batch {
            "off (stem batch)"
        } else {
            modal.normalization.label()
        };
        let preview_summary = format!(
            "{} · {} · norm {}",
            format_label(modal.format),
            format_rate_label(effective_rate),
            norm_summary
        );

        let card = div()
            .id("export-dialog-panel")
            .debug_selector(|| "export-dialog-panel".into())
            .on_click(|_, _, cx| cx.stop_propagation())
            .w(px(620.0))
            .max_w(relative(0.92))
            .max_h(relative(0.86))
            .p_4()
            .gap_3()
            .flex()
            .flex_col()
            .rounded(px(4.0))
            .border_1()
            .border_color(rgb(active.color(PaletteRole::Border)))
            .bg(rgb(active.color(PaletteRole::Raised)))
            .shadow_lg()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(rgb(active.color(PaletteRole::Text)))
                            .child(theme::text("export audio")),
                    )
                    .child(
                        div()
                            .px(px(7.0))
                            .py(px(2.0))
                            .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                            .bg(rgb(active.color(PaletteRole::Surface)))
                            .text_size(px(10.5))
                            .text_color(rgb(active.color(PaletteRole::Muted)))
                            .child(theme::text(modal.range_summary())),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.0))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(section_title("output scope"))
                            .child(scope_row),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(section_title("format"))
                            .child(format_row)
                            .child(
                                div()
                                    .text_size(px(10.0))
                                    .text_color(rgb(active.color(PaletteRole::Muted)))
                                    .child(theme::text(
                                        "16-bit is dithered · 24-bit and float keep more resolution · float preserves overs",
                                    )),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(section_title("sample rate"))
                            .child(rate_row),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap_1()
                            .child(section_title("normalization (bs.1770-4 lufs / peak)"))
                            .child(norm_row)
                            .when(is_batch, |el| {
                                el.child(
                                    div()
                                        .text_size(px(10.0))
                                        .text_color(rgb(active.color(PaletteRole::Muted)))
                                        .child(theme::text(
                                            "sample-rate conversion and normalization apply to single-file exports",
                                        )),
                                )
                            }),
                    ),
            )
            .child(
                div()
                    .p_2()
                    .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                    .border_1()
                    .border_color(rgb(active.color(PaletteRole::Border)))
                    .bg(rgb(active.color(PaletteRole::Surface)))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .truncate()
                            .text_size(px(11.0))
                            .text_color(rgb(active.color(PaletteRole::Text)))
                            .child(modal.suggested_filename()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(px(10.5))
                            .text_color(rgb(active.color(PaletteRole::Muted)))
                            .child(theme::text(preview_summary)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_end()
                    .gap_2()
                    .child(
                        div()
                            .id("export-cancel")
                            .debug_selector(|| "export-cancel".into())
                            .px_3()
                            .py(px(5.0))
                            .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                            .border_1()
                            .border_color(rgb(active.color(PaletteRole::Border)))
                            .bg(rgb(active.color(PaletteRole::Surface)))
                            .text_size(px(11.5))
                            .text_color(rgb(active.color(PaletteRole::Text)))
                            .cursor_pointer()
                            .child(theme::text("cancel"))
                            .on_click(cx.listener(|view, _, window, cx| {
                                cx.stop_propagation();
                                view.close_export_dialog(window, cx);
                            })),
                    )
                    .child(
                        div()
                            .id("export-confirm")
                            .debug_selector(|| "export-confirm".into())
                            .px_3()
                            .py(px(5.0))
                            .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
                            .bg(rgb(control.accent))
                            .text_size(px(11.5))
                            .text_color(rgb(control.accent_text))
                            .cursor_pointer()
                            .child(theme::text("choose destination & export…"))
                            .on_click(cx.listener(|view, _, window, cx| {
                                cx.stop_propagation();
                                view.confirm_export_dialog(window, cx);
                            })),
                    ),
            );

        Some(
            div()
                .modal_mouse()
                .id("export-dialog-backdrop")
                .debug_selector(|| "export-dialog-backdrop".into())
                .track_focus(&modal.focus)
                .key_context("hex_export_dialog")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .bg(theme::modal_backdrop(active))
                .on_click(cx.listener(|view, _, window, cx| {
                    view.close_export_dialog(window, cx);
                }))
                .capture_key_down(cx.listener(|view, event: &gpui::KeyDownEvent, window, cx| {
                    match event.keystroke.key.as_str() {
                        "escape" => view.close_export_dialog(window, cx),
                        "enter" => view.confirm_export_dialog(window, cx),
                        _ => return,
                    }
                    cx.stop_propagation();
                    window.prevent_default();
                }))
                .child(card),
        )
    }
}
