//! Transient Finder feedback. Header probes never publish assets or edit history.
use super::*;
use crate::theme::{self, PaletteRole};
use gpui::{Div, Task, div, prelude::*, px, rgb};
use std::sync::Arc;

pub(in crate::editor) struct AudioHover {
    paths: Arc<[PathBuf]>,
    rate: u32,
    lengths: Vec<Option<u64>>,
    target: Option<AudioTarget>,
    _probe: Task<()>,
}

impl EditorView {
    pub(in crate::editor) fn hover_external_audio(
        &mut self,
        paths: &[PathBuf],
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        let Some(state) = &self.state else { return };
        let rate = state.project.sample_rate();
        if self
            .interaction
            .external_audio_hover
            .as_ref()
            .is_none_or(|h| h.rate != rate || h.paths.as_ref() != paths)
        {
            self.interaction.external_audio_hover = None;
            if self.external_audio_busy(cx)
                || self.external_audio_target(window).is_none()
                || paths.len() > hex_project::MAX_ASSETS
                || !matches!(classify_external_drop(paths), ExternalDropKind::AudioOnly)
            {
                return;
            }
            let paths: Arc<[PathBuf]> = paths.into();
            let probe_paths = paths.clone();
            let probe = cx.spawn(async move |view, cx| {
                // Publish incrementally. Dropping the task on exit stops scheduling probes.
                for chunk in probe_paths.chunks(16) {
                    let chunk = chunk.to_vec();
                    let lengths = cx
                        .background_executor()
                        .spawn(async move {
                            chunk
                                .iter()
                                .map(|path| {
                                    hex_session::import_batch_decode::preview_frames(path, rate)
                                })
                                .collect::<Vec<_>>()
                        })
                        .await;
                    let _ = view.update(cx, |view, cx| {
                        if let Some(hover) = &mut view.interaction.external_audio_hover
                            && Arc::ptr_eq(&hover.paths, &probe_paths)
                        {
                            hover.lengths.extend(lengths);
                            cx.notify();
                        }
                    });
                }
            });
            self.interaction.external_audio_hover = Some(AudioHover {
                paths,
                rate,
                lengths: Vec::new(),
                target: None,
                _probe: probe,
            });
        }
        self.update_external_audio_target(window, cx);
    }

    pub(in crate::editor) fn update_external_audio_target(
        &mut self,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if self.interaction.external_audio_hover.is_none() {
            return;
        }
        let target = if self.external_audio_busy(cx) {
            None
        } else {
            self.external_audio_target(window)
        };
        if let Some(hover) = &mut self.interaction.external_audio_hover {
            hover.target = target;
            cx.notify();
        }
    }

    pub(in crate::editor) fn external_audio_preview(&self) -> Option<Div> {
        let hover = self.interaction.external_audio_hover.as_ref()?;
        let target = hover.target?;
        let state = self.state.as_ref()?;
        let body = self.timeline_caches.arrangement_bounds?;
        let viewport = self.visible_viewport(state.timeline_frames);
        let lane = target.lane;
        let rows = if target.stacked { hover.paths.len() } else { 1 };
        if target.new_lane() && state.project.tracks().len() + rows > hex_project::MAX_TRACKS {
            return None;
        }
        let bottom = self
            .timeline_caches
            .main_track_lane_bounds
            .map_or(body.top + body.height, |main| {
                main.top.min(body.top + body.height)
            });
        let available = (bottom - lane.top).max(0.);
        let height = if target.new_lane() {
            (available / rows as f32).clamp(20., crate::editor::tracks::TRACK_ROW_HEIGHT)
        } else {
            lane.height
        };
        let accent = rgb(theme::color(PaletteRole::Secondary));
        let mut layer = div()
            .absolute()
            .left(px(lane.left - body.left))
            .top(px(lane.top - body.top))
            .w(px(if target.new_lane() {
                body.left + body.width - lane.left
            } else {
                lane.width
            }))
            .h(px(available.min(rows as f32 * height)))
            .overflow_hidden();
        let scale = f64::from(lane.width) / viewport.length.max(1) as f64;
        let start = (i128::from(target.start) - i128::from(viewport.start)) as f64 * scale;
        let mut x = start;
        for (i, path) in hover.paths.iter().enumerate() {
            let y = if target.stacked {
                i as f32 * height
            } else {
                0.
            };
            if y >= available || x >= f64::from(lane.width) {
                break;
            }
            if target.new_lane() && (i == 0 || target.stacked) {
                layer = layer.child(
                    div()
                        .absolute()
                        .top(px(y))
                        .w_full()
                        .h(px(height))
                        .bg(rgb(theme::color(PaletteRole::Surface)))
                        .border_t_1()
                        .border_color(accent)
                        .child(
                            div()
                                .absolute()
                                .left(px(lane.width))
                                .right_0()
                                .h_full()
                                .overflow_hidden()
                                .whitespace_nowrap()
                                .bg(rgb(theme::color(PaletteRole::Raised)))
                                .text_color(accent)
                                .child(theme::text(if rows == 1 {
                                    "+ audio".into()
                                } else {
                                    format!("+ audio {}/{rows}", i + 1)
                                })),
                        ),
                );
            }
            let length = hover.lengths.get(i).copied().flatten();
            let width = length.map_or(96., |frames| frames as f64 * scale);
            let left = x.max(0.).floor();
            let right = (x + width).min(f64::from(lane.width)).ceil();
            if right > left {
                let name = path.file_stem().unwrap_or_default().to_string_lossy();
                let pending = if length.is_none() { "… " } else { "" };
                layer = layer.child(
                    div()
                        .debug_selector(move || format!("finder-clip-{i}"))
                        .absolute()
                        .left(px(left as f32))
                        .top(px(y))
                        .w(px((right - left) as f32))
                        .h(px(height))
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .border_1()
                        .border_color(accent)
                        .bg(rgb(theme::color(PaletteRole::ClipFill)))
                        .text_color(rgb(theme::color(PaletteRole::ClipText)))
                        .child(theme::text(format!(
                            "{pending}{}",
                            hex_session::service::text::verbatim(name)
                        ))),
                );
            }
            if !target.stacked {
                x += width;
            }
        }
        Some(layer)
    }
}
