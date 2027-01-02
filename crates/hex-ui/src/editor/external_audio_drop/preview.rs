//! Transient external audio feedback. Hover never publishes assets or edits history.
use super::*;
use crate::theme::{self, PaletteRole};
use gpui::{Div, Task, div, prelude::*, px, rgb};
use hex_session::service::AudioPreview;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

// One decode in flight. Limit retained 4096-bin overviews independently of
// the number of paths accepted by import. Every file still gets a header.
const MAX_OVERVIEWS: usize = 64;

pub(in crate::editor) struct AudioHover {
    pub(super) paths: Arc<[PathBuf]>,
    rate: u32,
    pub(super) lengths: Vec<Option<u64>>,
    target: Option<AudioTarget>,
    _probe: Task<()>,
    _overview: Task<()>,
    cancel: Arc<AtomicBool>,
    overviews: Vec<Option<AudioPreview>>,
}

impl Drop for AudioHover {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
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
            let count = paths.len();
            let selection = Arc::downgrade(&paths);
            let probe = cx.spawn(async move |view, cx| {
                let mut first = 0;
                while first < count {
                    let paths = selection.clone();
                    // Publish the first file promptly. Bound subsequent updates by
                    // both member count and elapsed time between filesystem reads.
                    let end = count.min(first + if first == 0 { 1 } else { 32 });
                    let lengths = cx
                        .background_executor()
                        .spawn(async move {
                            let began = std::time::Instant::now();
                            let mut lengths = Vec::with_capacity(end - first);
                            for index in first..end {
                                // Exit or replacement releases the selection. At most
                                // the current file read needs to finish on this worker.
                                let Some(paths) = paths.upgrade() else { break };
                                lengths.push(hex_session::import_batch_decode::preview_frames(
                                    &paths[index],
                                    rate,
                                ));
                                if began.elapsed() >= std::time::Duration::from_millis(8) {
                                    break;
                                }
                            }
                            lengths
                        })
                        .await;
                    if lengths.is_empty() {
                        break;
                    }
                    first += lengths.len();
                    if !view
                        .update(cx, |view, cx| {
                            let Some(hover) = &mut view.interaction.external_audio_hover else {
                                return false;
                            };
                            if !selection.ptr_eq(&Arc::downgrade(&hover.paths)) {
                                return false;
                            }
                            hover.lengths.extend(lengths);
                            if hover.target.is_some() {
                                cx.notify();
                            }
                            true
                        })
                        .unwrap_or(false)
                    {
                        break;
                    }
                }
            });
            // Run independently of the duration probes so a long first file
            // never delays placement of the following clips.
            let sources = self.browser.preview_sources.clone();
            let cancel = Arc::new(AtomicBool::new(false));
            let cancelled = cancel.clone();
            let selection = Arc::downgrade(&paths);
            #[cfg(test)]
            let test_environment = Arc::clone(&self.test_environment);
            let overview = cx.spawn(async move |view, cx| {
                for index in 0..count.min(MAX_OVERVIEWS) {
                    let Some(path) = selection.upgrade().map(|paths| paths[index].clone()) else {
                        break;
                    };
                    let sources = sources.clone();
                    let stop = cancelled.clone();
                    #[cfg(test)]
                    let environment = test_environment.clone();
                    let preview = cx
                        .background_executor()
                        .spawn(async move {
                            #[cfg(test)]
                            let _environment = environment;
                            sources.prepare_waveform(path, rate, &stop).ok()
                        })
                        .await;
                    if cancelled.load(Ordering::Acquire) {
                        break;
                    }
                    if !view
                        .update(cx, |view, cx| {
                            let Some(hover) = &mut view.interaction.external_audio_hover else {
                                return false;
                            };
                            if !selection.ptr_eq(&Arc::downgrade(&hover.paths)) {
                                return false;
                            }
                            let ready = preview.is_some();
                            hover.overviews.push(preview);
                            if ready && hover.target.is_some() {
                                cx.notify();
                            }
                            true
                        })
                        .unwrap_or(false)
                    {
                        break;
                    }
                }
            });
            self.interaction.external_audio_hover = Some(AudioHover {
                paths,
                rate,
                lengths: Vec::with_capacity(count),
                target: None,
                _probe: probe,
                _overview: overview,
                cancel,
                overviews: Vec::with_capacity(count.min(MAX_OVERVIEWS)),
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
        if let Some(hover) = &mut self.interaction.external_audio_hover
            && hover.target != target
        {
            hover.target = target;
            cx.notify();
        }
    }

    pub(in crate::editor) fn external_audio_preview(
        &self,
        theme: impl theme::ThemeSource,
    ) -> Option<Div> {
        let active_theme = theme.active_theme();
        let hover = self.interaction.external_audio_hover.as_ref()?;
        let target = hover.target?;
        let state = self.state.as_ref()?;
        let body = self.timeline_caches.arrangement_bounds?;
        let viewport = self.visible_viewport(state.timeline_frames);
        let lane = target.lane;
        let rows = target.rows(hover.paths.len());
        if !target.fits(state.project.tracks().len(), hover.paths.len()) {
            return Some(
                div()
                    .debug_selector(|| "finder-track-limit".into())
                    .absolute()
                    .top(px((lane.top - body.top).max(0.)))
                    .w_full()
                    .bg(rgb(theme::color_in(active_theme, PaletteRole::Raised)))
                    .text_color(rgb(theme::color_in(active_theme, PaletteRole::Text)))
                    .child(theme::text(shortcut!(
                        "track limit reached · drop on an existing track without ",
                        option
                    ))),
            );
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
        let accent = rgb(theme::color_in(active_theme, PaletteRole::Secondary));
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
        let mut visible_end = 0.;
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
                        .bg(rgb(theme::color_in(active_theme, PaletteRole::Surface)))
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
                                .bg(rgb(theme::color_in(active_theme, PaletteRole::Raised)))
                                .text_color(accent)
                                .child(theme::text(if rows == 1 {
                                    "+ audio".into()
                                } else {
                                    format!("+ audio {}/{rows}", i + 1)
                                })),
                        ),
                );
            }
            let preview = hover.overviews.get(i).and_then(Option::as_ref);
            let length = hover
                .lengths
                .get(i)
                .copied()
                .flatten()
                .or_else(|| preview.map(|p| p.playback_frames));
            let width = length.map_or(96., |frames| frames as f64 * scale);
            // Round adjacent boundaries consistently. For dense sequences, avoid
            // building thousands of overlapping labels in the same pixel.
            let left = x.max(0.).round();
            let end = x + width;
            let right = end.round().max(left + 1.).min(f64::from(lane.width));
            if end > 0. && right > left && (target.stacked || right > visible_end) {
                visible_end = right;
                let name = path.file_stem().unwrap_or_default().to_string_lossy();
                let wave = preview.and_then(|preview| {
                    let waveform = &preview.waveform;
                    let visible = waveform_span::span(
                        x,
                        width,
                        f64::from(lane.width),
                        waveform.source_frames() as u64,
                    )?;
                    Some(
                        crate::editor::tracks::clip_waveform_body(
                            crate::editor::waveform::waveform_source_segment_view(
                                waveform.clone(),
                                0,
                                visible.start,
                                visible.end,
                                active_theme.color(PaletteRole::Waveform),
                            ),
                        )
                        .debug_selector(move || format!("external-waveform-{i}")),
                    )
                });
                let pending = match hover.lengths.get(i) {
                    _ if preview.is_some() => "",
                    None => "… ",
                    Some(None) => "? ",
                    Some(Some(_)) => "",
                };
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
                        .bg(rgb(theme::color_in(active_theme, PaletteRole::ClipFill)))
                        .text_color(rgb(theme::color_in(active_theme, PaletteRole::ClipText)))
                        .children(wave)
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
