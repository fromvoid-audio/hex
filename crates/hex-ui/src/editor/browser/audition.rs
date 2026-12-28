//! One bounded sample transport row; cached peaks never decode during painting.
use super::audition_geometry::hit_fraction;
use super::*;
use gpui::{Bounds, CursorStyle, MouseMoveEvent, MouseUpEvent, fill, point, size};

const AUDITION_ROW_HEIGHT: f32 = 22.0;

/// Keep one lookup, including a negative result, for the selected folder.
/// Dropping the task cancels delivery when another selection supersedes it.
pub(super) struct ProjectMix {
    folder: PathBuf,
    scan: u64,
    path: Option<PathBuf>,
    _lookup: gpui::Task<()>,
}

impl EditorView {
    fn audition_control(
        &self,
        id: &'static str,
        label: &'static str,
        tooltip: &'static str,
        active: bool,
        action: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .w(px(22.0))
            .h(px(22.0))
            .flex_shrink_0()
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .text_xs()
            .whitespace_nowrap()
            .cursor_pointer()
            .text_color(rgb(active_theme.color(if active {
                theme::PaletteRole::Primary
            } else {
                theme::PaletteRole::Muted
            })))
            .when(active, |style| {
                style.bg(rgb(active_theme.color(theme::PaletteRole::Hover)))
            })
            .hover(move |style| style.bg(rgb(active_theme.color(theme::PaletteRole::Hover))))
            .tooltip(move |_, cx| super::layout::browser_label_tooltip(tooltip, cx))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, _, window, cx| {
                    view.browser.results_focus.focus(window);
                    window.prevent_default();
                    cx.stop_propagation();
                    action(view, cx);
                    cx.notify();
                }),
            )
            .child(theme::text(label))
    }

    fn audition_volume(&self, gain: f32, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        let entity = cx.entity();
        let owner = entity.entity_id();
        let style = theme::control_style(&*cx);
        div()
            .id("browser-audition-volume")
            .debug_selector(|| "browser-audition-volume".to_owned())
            .relative()
            .w(px(16.0))
            .h(px(AUDITION_ROW_HEIGHT))
            .flex_shrink_0()
            .overflow_hidden()
            .bg(rgb(style.rail))
            .hover(move |rail| rail.bg(rgb(style.hover)))
            .cursor_pointer()
            .tooltip(|_, cx| super::layout::browser_label_tooltip("sample audition volume", cx))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(Self::begin_audition_volume_drag),
            )
            .child(
                div()
                    .debug_selector(|| "browser-audition-volume-fill".to_owned())
                    .absolute()
                    .bottom_0()
                    .w_full()
                    .h(relative(gain))
                    .bg(rgb(style.numeric_fill)),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .border_1()
                    .border_color(rgb(style.border)),
            )
            .child(
                canvas(
                    |_, _, _| (),
                    move |_, _, window, cx| {
                        let view = entity.read(cx);
                        if view.surfaces.browser.read(cx).state.audition_gain_dragging
                            && view.browser.results_focus.is_focused(window)
                        {
                            window.renew_pointer_capture(owner, CursorStyle::ResizeRow);
                        }
                    },
                )
                .absolute()
                .inset_0(),
            )
    }

    fn begin_audition_volume_drag(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let down = f32::from(event.position.y);
        let project_sample_key = self.browser_selected_item(cx).filter(|key| {
            matches!(key, BrowserItemKey::ProjectSample(..))
                && self.browser_history_index(key, cx).is_some()
                && self.project_sample_waveform(key).is_some()
        });
        if !down.is_finite()
            || (self.browser.preview_selected.is_none() && project_sample_key.is_none())
        {
            return;
        }
        let initial = self.surfaces.browser.read(cx).state.audition_gain;
        let owner = cx.entity().downgrade();
        let cancelled = owner.clone();
        let captured_project_key = project_sample_key.clone();
        if !window.capture_pointer(
            cx.entity_id(),
            MouseButton::Left,
            CursorStyle::ResizeRow,
            move |event, window, cx| {
                let released = event
                    .downcast_ref::<MouseUpEvent>()
                    .filter(|event| event.button == MouseButton::Left);
                let position = event
                    .downcast_ref::<MouseMoveEvent>()
                    .map(|event| event.position)
                    .or_else(|| released.map(|event| event.position));
                let Some(y) = position.map(|position| f32::from(position.y)) else {
                    return;
                };
                let _ = owner.update(cx, |view, cx| {
                    if !view.surfaces.browser.read(cx).state.audition_gain_dragging {
                        return;
                    }
                    if view.browser.open
                        && (view.browser.preview_selected.is_some()
                            || captured_project_key.as_ref().is_some_and(|key| {
                                view.browser_selected_item(cx).as_ref() == Some(key)
                                    && view.browser_history_index(key, cx).is_some()
                            }))
                        && view.browser.results_focus.is_focused(window)
                        && y.is_finite()
                    {
                        let gain = (initial + (down - y) / AUDITION_ROW_HEIGHT).clamp(0.0, 1.0);
                        view.set_browser_audition_gain(gain, cx);
                    }
                    if released.is_some() {
                        view.surfaces.browser.update(cx, |surface, cx| {
                            surface.state.audition_gain_dragging = false;
                            cx.notify();
                        });
                    }
                });
            },
            move |_, cx| {
                let _ = cancelled.update(cx, |view, cx| {
                    view.surfaces.browser.update(cx, |surface, cx| {
                        surface.state.audition_gain_dragging = false;
                        cx.notify();
                    });
                });
            },
            cx,
        ) {
            return;
        }
        self.browser.results_focus.focus(window);
        self.surfaces.browser.update(cx, |surface, cx| {
            surface.state.audition_gain_dragging = true;
            cx.notify();
        });
    }

    fn can_audition_project(&self) -> bool {
        self.browser.section == BrowserSection::Projects
            && self.browser.results_focused
            && !self.browser.loading
            && self.browser.error.is_none()
            && self.browser.random_context_sample.is_none()
            && self.browser.replacement.is_none()
    }

    fn selected_mix_folder(&self, cx: &App) -> Option<PathBuf> {
        if !self.can_audition_project() {
            return None;
        }
        match self.browser_selected_item(cx)? {
            BrowserItemKey::Entry(folder, EntryKind::Directory) => Some(folder),
            _ => None,
        }
    }

    pub(in crate::editor) fn refresh_project_mix(
        &mut self,
        autoplay: bool,
        cx: &mut Context<Self>,
    ) {
        let previous = self.browser.project_mix.take();
        let Some(folder) = self.selected_mix_folder(cx) else {
            return;
        };
        let old_path = previous
            .filter(|mix| mix.folder == folder)
            .and_then(|mix| mix.path);
        let scan = self.browser.scan_generation();
        let playback = self.browser.playback_generation;
        let root = folder.clone();
        let lookup = cx.spawn(async move |this, cx| {
            let (root, path) = cx
                .background_executor()
                .spawn(async move {
                    let path = hex_session::service::latest_project_mix(&root)
                        .ok()
                        .flatten();
                    (root, path)
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                if view.browser.scan_generation() != scan
                    || view.selected_mix_folder(cx).as_ref() != Some(&root)
                {
                    return;
                }
                let Some(mix) = view.browser.project_mix.as_mut() else {
                    return;
                };
                mix.path = path.clone();
                if let Some(path) = &path {
                    // A direct export can replace the audio under the same name.
                    view.browser
                        .preview_cache
                        .retain(|key, _| key.path != *path);
                }
                if playback == view.browser.playback_generation {
                    if autoplay
                        && view.browser.auto_audition
                        && view.browser.open
                        && let Some(path) = path
                    {
                        view.play_browser_sample(path, cx);
                    } else if old_path.is_some()
                        && old_path != path
                        && view.browser.playback_path == old_path
                    {
                        view.cancel_browser_sample_playback();
                    }
                }
                cx.notify();
            });
        });
        self.browser.project_mix = Some(ProjectMix {
            folder,
            scan,
            path: None,
            _lookup: lookup,
        });
    }

    fn browser_audition_entry(&self, cx: &App) -> Option<LibraryEntry> {
        if self.browser.section == BrowserSection::Instruments {
            return None;
        }
        let mut entry = self
            .browser
            .random_context_sample
            .clone()
            .or_else(|| self.browser_selected_entry(cx))?;
        // Only the audition controls see audio. Navigation, opening, dragging
        // and replacement still see the selected directory.
        if entry.kind == EntryKind::Directory
            && self.can_audition_project()
            && let Some(mix) = &self.browser.project_mix
            && mix.scan == self.browser.scan_generation()
            && mix.folder == entry.path
            && let Some(path) = &mix.path
        {
            entry.kind = EntryKind::WaveAudio;
            entry.path = path.clone();
        }
        Some(entry)
    }

    fn play_painted_browser_file(
        &mut self,
        path: &std::path::Path,
        fraction: f64,
        cx: &mut Context<Self>,
    ) {
        if let Some(entry) = self.browser_audition_entry(cx)
            && entry.kind == EntryKind::WaveAudio
            && entry.path == path
        {
            self.play_browser_sample_from(entry.path, fraction, cx);
        }
    }

    pub(super) fn browser_audition_row(
        &mut self,
        audition_gain: f32,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let replacing = self.browser.replacement.is_some();
        let replace = self.replacement_target().map(|_| {
            self.audition_control(
                "browser-replace-sample",
                "r",
                if self.replacing_sampler() {
                    "replace sampler sample · enter to apply · escape to cancel"
                } else if self.replacing_from_panel() {
                    "replace event sample · double-click to apply · escape to cancel"
                } else {
                    "replace clip sample · enter to apply · escape to cancel"
                },
                replacing,
                Self::toggle_replacement,
                cx,
            )
        });
        let row = div()
            .h(px(AUDITION_ROW_HEIGHT))
            .w_full()
            .min_w_0()
            .flex_shrink_0()
            .overflow_hidden()
            .flex()
            .items_center()
            .gap(px(2.0))
            .debug_selector(|| "browser-audition-row".to_owned())
            .children(replace);
        if replacing {
            return row.child(
                div()
                    .text_xs()
                    .whitespace_nowrap()
                    .child(theme::text("replace · enter / esc")),
            );
        }
        let entry = self.browser_audition_entry(cx);
        // History and rescans can restore a selection without an audition gesture.
        if self.can_audition_project()
            && let Some(folder) = entry.as_ref().filter(|e| e.kind == EntryKind::Directory)
            && self.browser.project_mix.as_ref().is_none_or(|mix| {
                mix.folder != folder.path || mix.scan != self.browser.scan_generation()
            })
        {
            self.refresh_project_mix(false, cx);
        }
        let fallback = entry.as_ref().map_or_else(
            || self.browser_selected_label(cx),
            |entry| hex_session::service::text::verbatim(&entry.name),
        );
        let sample = entry.filter(|entry| entry.kind == EntryKind::WaveAudio);
        let selected_project_key = self.browser_selected_item(cx).and_then(|key| {
            (matches!(key, BrowserItemKey::ProjectSample(..))
                && self.browser_history_index(&key, cx).is_some())
            .then_some(key)
        });
        let project_waveform = selected_project_key
            .as_ref()
            .and_then(|key| self.project_sample_waveform(key));
        let project_key = selected_project_key;
        let volume = (sample.is_some() || project_key.is_some())
            .then(|| self.audition_volume(audition_gain, cx));
        let stops_audition = |phase| matches!(phase, Phase::Preparing | Phase::Playing);
        let active = stops_audition(self.browser.playback_phase);
        let generation = self.browser.playback_generation;
        let preparing = self.browser.playback_phase == Phase::Preparing;
        let audition = self.audition_control(
            "browser-audition-auto",
            "a",
            if self.browser.auto_audition {
                "automatic sample audition on"
            } else {
                "automatic sample audition off"
            },
            self.browser.auto_audition,
            |view, _| view.browser.auto_audition = !view.browser.auto_audition,
            cx,
        );
        let sync = self.audition_control(
            "browser-audition-sync",
            "s",
            "sync bpm-labelled loops to playback · changes pitch",
            self.browser.sync_audition,
            |view, cx| {
                view.browser.sync_audition = !view.browser.sync_audition;
                if matches!(
                    view.browser.playback_phase,
                    Phase::Playing | Phase::Preparing
                ) {
                    if let Some(path) = view.browser.playback_path.clone() {
                        view.play_browser_sample_from(path, 0.0, cx);
                    } else if let Some(key) = view.browser.playback_project_sample.clone() {
                        view.play_browser_project_sample_from(&key, 0.0, cx);
                    }
                }
            },
            cx,
        );
        let path = sample.as_ref().map(|entry| entry.path.clone());
        let transport_project_key = project_key.clone();
        let control = self.audition_control(
            "browser-audition-transport",
            if active { "■" } else { "▶" },
            if preparing {
                "cancel sample preparation"
            } else if active {
                "stop sample audition"
            } else {
                "play selected sample"
            },
            self.browser.playback_phase == Phase::Playing,
            move |view, cx| {
                if view.browser.playback_generation != generation
                    || active != stops_audition(view.browser.playback_phase)
                {
                    return;
                }
                if active {
                    view.cancel_browser_sample_playback();
                    view.status = "sample preview stopped".into();
                } else if let Some(key) = &transport_project_key {
                    if view.browser_history_index(key, cx).is_some()
                        && view.project_sample_current(key)
                    {
                        view.play_browser_project_sample_from(key, 0.0, cx);
                    }
                } else if let Some(path) = &path {
                    view.play_painted_browser_file(path, 0.0, cx);
                }
            },
            cx,
        );
        let click_path = sample.as_ref().map(|entry| entry.path.clone());
        let click_project_key = project_key.clone();
        let bounds = Rc::clone(&self.browser.waveform_bounds);
        let measured_bounds = Rc::clone(&bounds);
        let fraction = if project_key
            .as_ref()
            .is_some_and(|key| self.browser.playback_project_sample.as_ref() == Some(key))
            || sample
                .as_ref()
                .is_some_and(|entry| self.browser.playback_path.as_ref() == Some(&entry.path))
        {
            self.browser.playback_fraction
        } else {
            0.0
        };
        let mut waveform = div()
            .id("browser-audition-waveform")
            .relative()
            .flex_1()
            .min_w_0()
            .h(px(18.0))
            .overflow_hidden()
            .debug_selector(|| "browser-audition-waveform".to_owned())
            .bg(rgb(active_theme.color(theme::PaletteRole::Surface)))
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    view.browser.results_focus.focus(window);
                    window.prevent_default();
                    cx.stop_propagation();
                    if let Some(bounds) = bounds.get()
                        && let Some(fraction) = hit_fraction(
                            f32::from(event.position.x),
                            f32::from(bounds.left()),
                            f32::from(bounds.size.width),
                        )
                    {
                        if let Some(key) = &click_project_key {
                            if view.browser_history_index(key, cx).is_some()
                                && view.project_sample_current(key)
                            {
                                view.play_browser_project_sample_from(key, fraction, cx);
                                cx.notify();
                            }
                        } else if let Some(path) = &click_path {
                            view.play_painted_browser_file(path, fraction, cx);
                            cx.notify();
                        }
                    }
                }),
            );
        self.browser.preview_selected = None;
        if let Some(project_source) = project_waveform {
            waveform = waveform.child(super::super::overview_waveform::render(
                super::super::overview_waveform::Source::Browser(project_source),
                Rc::clone(&self.timeline_caches.overview_waveform_cache),
                None,
            ));
            let label = fallback;
            waveform =
                waveform.tooltip(move |_, cx| super::layout::browser_label_tooltip(&label, cx));
        } else if let Some(entry) = sample {
            let rate = self
                .state
                .as_ref()
                .map_or(48_000, |state| state.project.sample_rate());
            self.browser.preview_selected = Some(PreviewKey {
                path: entry.path.clone(),
                sample_rate: rate,
            });
            let slot = self.browser_preview_cell(entry.path.clone(), rate);
            if slot.is_pending() {
                self.queue_browser_audio_preview(
                    PreviewKey {
                        path: entry.path,
                        sample_rate: rate,
                    },
                    slot.clone(),
                    cx,
                );
            }
            let metadata = slot.metadata();
            if let Some(metadata) = metadata {
                waveform = waveform.child(super::super::overview_waveform::render(
                    super::super::overview_waveform::Source::Browser(Arc::clone(
                        &metadata.waveform,
                    )),
                    Rc::clone(&self.timeline_caches.overview_waveform_cache),
                    None,
                ));
            } else {
                let label = if slot.is_unavailable() {
                    "unavailable"
                } else {
                    "preparing…"
                };
                waveform = waveform.child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_xs()
                        .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                        .child(theme::text(label)),
                );
            }
            let label = fallback;
            waveform =
                waveform.tooltip(move |_, cx| super::layout::browser_label_tooltip(&label, cx));
        } else {
            waveform = waveform.child(
                div()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .text_xs()
                    .text_color(rgb(active_theme.color(theme::PaletteRole::Muted)))
                    .child(theme::text(fallback)),
            );
        }
        waveform = waveform.child(
            canvas(
                move |bounds, _, _| {
                    measured_bounds.set(Some(bounds));
                },
                move |bounds, _, window, cx| {
                    let width = f32::from(bounds.size.width);
                    if width > 0.0 {
                        let x = (fraction.clamp(0.0, 1.0) * width)
                            .floor()
                            .min((width - 1.0).max(0.0));
                        window.paint_quad(fill(
                            Bounds::new(
                                bounds.origin + point(px(x), px(0.0)),
                                size(px(1.0), bounds.size.height),
                            ),
                            rgb(theme::color_in(cx, theme::PaletteRole::Primary)),
                        ));
                    }
                },
            )
            .absolute()
            .inset_0(),
        );
        row.child(audition)
            .child(sync)
            .child(control)
            .child(waveform)
            .children(volume)
    }
}
