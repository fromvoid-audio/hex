//! Browser file, project-sample, and device row rendering with drag wiring.
use super::super::insertion::PendingBrowserInsertionSource;
use super::super::*;
use super::file_row_tooltip;

fn sample_row(active_theme: theme::ActiveTheme, selected: bool, marked: bool, index: usize) -> Div {
    result_row(active_theme, selected).when(marked, |row| {
        let color = active_theme.color(theme::PaletteRole::WarmAccent);
        row.child(
            div()
                .debug_selector(move || format!("browser-sample-mark-{index}"))
                .flex_shrink_0()
                .px(px(4.0))
                .rounded(px(2.0))
                .bg(rgb(color))
                .text_color(rgb(theme::readable_text(
                    color,
                    active_theme.color(theme::PaletteRole::Background),
                )))
                .child(theme::text("v")),
        )
    })
}

fn sample_label(
    active_theme: theme::ActiveTheme,
    value: impl AsRef<str>,
    selected: bool,
    marked: bool,
) -> Div {
    let label = result_label(active_theme, value, selected, theme::PaletteRole::Text);
    if !marked {
        return label;
    }
    let accent = active_theme.color(theme::PaletteRole::WarmAccent);
    if selected {
        label.bg(rgb(accent)).text_color(rgb(theme::readable_text(
            accent,
            active_theme.color(theme::PaletteRole::Background),
        )))
    } else {
        label.text_color(rgb(accent))
    }
}

impl EditorView {
    fn with_browser_batch_drag(
        row: gpui::Stateful<Div>,
        index: usize,
        source: PathBuf,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let entity = cx.entity();
        let click_path = source.clone();
        row.on_click(cx.listener(move |view, event: &gpui::ClickEvent, _, cx| {
            let gpui::ClickEvent::Mouse(click) = event else {
                return;
            };
            let modifiers = click.down.modifiers;
            if click.down.button == MouseButton::Left
                && !modifiers.secondary()
                && !modifiers.shift
                && let Some(current) =
                    view.painted_browser_file_index(index, &click_path, EntryKind::WaveAudio, cx)
            {
                view.select_browser_row(current, modifiers);
                view.browser_selection_audition(Some(click_path.clone()), cx);
                cx.notify();
            }
        }))
        .on_drag_from_press(move |_, _, _, cx| {
            let batch = entity.update(cx, |view, cx| {
                let indices = &view.browser.selected_indices;
                if !view.browser.results_focused
                    || indices.len() < 2
                    || !indices.contains(&index)
                    || view.painted_browser_file_index(index, &source, EntryKind::WaveAudio, cx)
                        != Some(index)
                {
                    return None;
                }
                if indices.len() > hex_project::MAX_ASSETS {
                    view.error = Some(
                        format!(
                            "audio drop refused · choose at most {} audio files",
                            hex_project::MAX_ASSETS
                        )
                        .into(),
                    );
                    cx.notify();
                    return None;
                }
                let files = view.browser_visible_entries(cx);
                let start = view.browser_file_row_start(cx);
                let mut paths = Vec::with_capacity(indices.len());
                for &row in indices {
                    let Some(entry) = row
                        .checked_sub(start)
                        .and_then(|i| files.get(i))
                        .filter(|entry| entry.kind == EntryKind::WaveAudio)
                    else {
                        view.error = Some("select only audio files to drag them together".into());
                        cx.notify();
                        return None;
                    };
                    paths.push(entry.path.clone());
                }
                Some(BrowserAudioBatch {
                    paths,
                    project_generation: view.project_generation,
                    revision: view.state.as_ref()?.revision,
                    scan_generation: view.browser.scan_generation(),
                })
            })?;
            let ghost = cx.new(|_| BrowserBatchGhost(batch.paths.len()));
            Some((batch, ghost))
        })
    }

    pub(in crate::editor::browser) fn with_browser_audio_drag(
        row: gpui::Stateful<Div>,
        payload: drag::BrowserAudioDrag,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let drag_entity = cx.entity();
        let mut row = row.on_drag(payload.clone(), move |payload, _, window, cx| {
            let position = window.mouse_position();
            payload.snap_modifier.set(window.modifiers().secondary());
            payload.copy_modifier.set(window.modifiers().alt);
            cx.set_active_drag_cursor_style(drag::copy_cursor(payload.copy_modifier.get()), window);
            payload
                .last_pointer
                .set(Some((f32::from(position.x), f32::from(position.y))));
            let (preview, lane_hovered) = drag_entity.update(cx, |view, cx| {
                view.begin_browser_audio_drag(payload);
                if payload.project_asset.is_none() {
                    view.request_browser_audio_preview_for_drag(payload, cx);
                }
                view.browser_audio_drop_position(
                    payload,
                    f32::from(position.x),
                    f32::from(position.y),
                )
            });
            payload.preview.set(preview);
            payload.lane_hovered.set(lane_hovered);
            drag_entity.update(cx, |_, cx| cx.notify());
            cx.new(|_| BrowserAudioDragGhost)
        });
        let move_entity = cx.entity();
        row = row.on_drag_move::<drag::BrowserAudioDrag>(move |event, _, cx| {
            let Some(payload) = event
                .dragged_item()
                .downcast_ref::<drag::BrowserAudioDrag>()
            else {
                return;
            };
            let pointer = event.event.position;
            let pointer_xy = (f32::from(pointer.x), f32::from(pointer.y));
            payload.last_pointer.set(Some(pointer_xy));
            payload.snap_modifier.set(event.event.modifiers.secondary());
            payload.copy_modifier.set(event.event.modifiers.alt);
            let (preview, lane_hovered) = move_entity.update(cx, |view, _| {
                view.browser_audio_drop_position(payload, pointer_xy.0, pointer_xy.1)
            });
            payload.preview.set(preview);
            payload.lane_hovered.set(lane_hovered);
            move_entity.update(cx, |_, cx| cx.notify());
        });
        let release_entity = cx.entity();
        let release_payload = payload.clone();
        row = row.on_mouse_up(MouseButton::Left, move |_, window, cx| {
            cx.set_active_drag_cursor_style(gpui::CursorStyle::Arrow, window);
            release_entity.update(cx, |view, cx| {
                view.clear_browser_audio_drag(&release_payload);
                cx.notify();
            });
        });
        row
    }

    pub(in crate::editor::browser) fn browser_project_sample_row(
        &mut self,
        index: usize,
        list: &ProjectSampleCache,
        row: &ProjectSample,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let key = BrowserItemKey::ProjectSample(list.generation, list.revision, row.asset);
        let reveal_key = key.clone();
        let asset_id = row.asset;
        let selected = self.project_sample_current(&key);
        let payload = self.state.as_ref().and_then(|state| {
            if !list.is_current(self.project_generation, state) {
                return None;
            }
            let asset = state.project.asset(row.asset)?;
            // The list was built with importable_assets on this exact immutable project.
            let slot = state
                .waveforms
                .get(&row.asset)
                .map(|waveform| {
                    PreviewSlot::ready(AudioPreview {
                        playback_frames: asset.playback_frames(),
                        sample_rate: state.project.sample_rate(),
                        waveform: waveform.clone(),
                    })
                })
                .unwrap_or_default();
            let mut payload = self.audio_file_drag_payload(
                asset.path().to_path_buf(),
                row.name.clone(),
                None,
                slot,
            )?;
            payload.project_asset = Some(row.asset);
            Some(payload)
        });
        let active_theme = theme::ActiveTheme::get(cx);
        let marked = self.browser.marked_sample
            == Some(PendingBrowserInsertionSource::ProjectSample(row.asset));
        let row =
            sample_row(active_theme, selected, marked, index)
                .id(("browser-project-sample", row.asset.value()))
                .debug_selector(move || format!("browser-project-sample-{index}"))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |view, mouse: &MouseDownEvent, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                        if view.browser_history_index(&reveal_key, cx).is_none() {
                            return;
                        }
                        if let Some(path) = view.state.as_ref().and_then(|state| {
                            crate::editor::context_menu::sample_path(state, asset_id)
                        }) {
                            view.open_browser_path_menu(path, None, mouse.position, window, cx);
                        }
                    }),
                )
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                        view.browser.results_focus.focus(window);
                        window.prevent_default();
                        let Some(current) = view.browser_history_index(&key, cx) else {
                            return;
                        };
                        view.checkpoint_browser_history(cx);
                        view.browser.random_context_sample = None;
                        view.browser.selected_index = current;
                        view.browser.results_focused = true;
                        view.select_project_sample(Some(key.clone()), cx);
                        if event.click_count == 2
                            && !event.modifiers.shift
                            && !event.modifiers.secondary()
                            && view.replacing_from_panel()
                        {
                            view.commit_replacement(cx);
                            cx.stop_propagation();
                        }
                        cx.notify();
                    }),
                )
                .child(
                    result_icon(
                        active_theme,
                        selected,
                        file_icon(EntryKind::WaveAudio, std::path::Path::new(&row.name)),
                    )
                    .debug_selector(move || format!("browser-project-sample-icon-{index}")),
                )
                .child(sample_label(
                    active_theme,
                    hex_session::service::text::verbatim(&row.name),
                    selected,
                    marked,
                ));
        if let Some(payload) = payload {
            Self::with_browser_audio_drag(row, payload, cx)
        } else {
            row
        }
    }

    pub(super) fn accessible_file_row(
        &mut self,
        index: usize,
        entry: LibraryEntry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let presentation = self.browser.ratings.presentation(&entry);
        let Some(info) = presentation
            .as_ref()
            .filter(|_| self.browser.file_name.is_none())
        else {
            return self.browser_row(index, entry, presentation, cx);
        };
        let description = &info.description;
        let id = gpui::SharedString::from(format!(
            "rating-{:?}-{}",
            entry.kind,
            tree::row_id(&entry.path)
        ));
        let owner = window.use_keyed_state(id, cx, |_, _| gpui::AccessibilityLifetime::default());
        let descriptor = gpui::AccessibilityDescriptor {
            id: gpui::AccessibilityId(owner.entity_id().as_u64()),
            revision: 0,
            lifetime: owner.read(cx).weak(),
            name: theme::text(format!(
                "{} · {description}",
                hex_session::service::text::verbatim(&entry.name)
            )),
            value: gpui::AccessibilityValue::Button,
            enabled: true,
            focused: self.browser.results_focus.is_focused(window)
                && self.browser.results_focused
                && self.browser.selected_index == index,
            status: None,
        };
        let view = cx.weak_entity();
        let path = entry.path.clone();
        let kind = entry.kind;
        self.browser_row(index, entry, presentation, cx)
            .accessibility(descriptor, move |request, window, cx| {
                if !matches!(
                    request.action,
                    gpui::AccessibilityAction::Focus | gpui::AccessibilityAction::Press
                ) {
                    return false;
                }
                view.update(cx, |view, cx| {
                    let Some(current) = view.painted_browser_file_index(index, &path, kind, cx)
                    else {
                        return false;
                    };
                    view.browser.results_focus.focus(window);
                    view.browser.random_context_sample = None;
                    view.select_browser_row(current, gpui::Modifiers::default());
                    if request.action == gpui::AccessibilityAction::Press
                        && matches!(kind, EntryKind::WaveAudio | EntryKind::LibraryItem)
                    {
                        view.browser_selection_audition(Some(path.clone()), cx);
                    }
                    cx.notify();
                    true
                })
                .unwrap_or(false)
            })
    }

    pub(in crate::editor::browser) fn browser_row(
        &mut self,
        index: usize,
        entry: LibraryEntry,
        presentation: Option<ratings::Presentation>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let project =
            entry.kind == EntryKind::Project && self.browser.section == BrowserSection::Projects;
        let disclosure = if project {
            Some(
                if self
                    .browser
                    .expansion
                    .as_ref()
                    .is_some_and(|open| open.matches(&entry.path))
                {
                    tree::Disclosure::Expanded
                } else {
                    tree::Disclosure::Collapsed
                },
            )
        } else if entry.kind == EntryKind::Directory {
            Some(self.browser.tree.disclosure(&entry.path))
        } else {
            None
        };
        let icon = file_icon(entry.kind, &entry.path);
        let path = entry.path.clone();
        if let Some(field) = self.rename_row(&path, cx) {
            return field.id(gpui::SharedString::from(tree::row_id(&path)));
        }
        let name = entry.name.clone();
        let drag_payload = if entry.kind == EntryKind::WaveAudio {
            self.state.as_ref().and_then(|state| {
                // Rendering a row reads only the existing metadata cache.
                let slot = self
                    .browser
                    .preview_cache
                    .get(&PreviewKey {
                        path: path.clone(),
                        sample_rate: state.project.sample_rate(),
                    })
                    .cloned()
                    .unwrap_or_default();
                self.audio_file_drag_payload(
                    path.clone(),
                    name.clone(),
                    Some(self.browser.scan_generation()),
                    slot,
                )
            })
        } else {
            None
        };
        let active_theme = theme::ActiveTheme::get(cx);
        let selected = self.browser_row_selected(index);
        let batch = drag_payload.is_some() && selected && self.browser.selected_indices.len() > 1;
        let click_path = path.clone();
        let click_kind = entry.kind;
        let project_folder =
            click_kind == EntryKind::Directory && self.browser.section == BrowserSection::Projects;

        let marked = entry.kind == EntryKind::WaveAudio
            && matches!(&self.browser.marked_sample, Some(PendingBrowserInsertionSource::AudioFile(file)) if *file == path);
        let mut row = sample_row(active_theme, selected, marked, index)
            .id(gpui::SharedString::from(tree::row_id(&path)))
            .debug_selector(|| format!("browser-entry-{index}"))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    // Even a stale painted row leaves query editing; availability
                    // still gates every selection/audition/import action below.
                    view.browser.results_focus.focus(window);
                    window.prevent_default();
                    if view.browser_place_unavailable() {
                        cx.notify();
                        cx.stop_propagation();
                        return;
                    }
                    let Some(current) =
                        view.painted_browser_file_index(index, &click_path, click_kind, cx)
                    else {
                        return;
                    };
                    view.checkpoint_browser_history(cx);
                    view.browser.random_context_sample = None;
                    // A plain press on a selection might start a drag. Collapse
                    // only on a completed click, after GPUI rules out dragging.
                    if batch && !event.modifiers.secondary() && !event.modifiers.shift {
                        return;
                    }
                    view.select_browser_row(current, event.modifiers);
                    view.browser_selection_audition(
                        matches!(click_kind, EntryKind::WaveAudio | EntryKind::LibraryItem)
                            .then(|| click_path.clone()),
                        cx,
                    );
                    cx.notify();
                    if event.click_count >= 2
                        && !event.modifiers.shift
                        && !event.modifiers.secondary()
                    {
                        match click_kind {
                            EntryKind::Directory if project_folder => {
                                if event.click_count == 2 {
                                    view.open_project_folder(click_path.clone(), cx);
                                }
                            }
                            EntryKind::Directory => view.toggle_browser_folder(
                                click_path.clone(),
                                event.modifiers.secondary(),
                                cx,
                            ),
                            EntryKind::WaveAudio => {
                                if event.click_count == 2 && view.replacing_from_panel() {
                                    view.commit_replacement(cx);
                                }
                                cx.stop_propagation();
                            }
                            EntryKind::LibraryItem => {}
                            EntryKind::DevicePackage => view.drop_external_paths(
                                std::slice::from_ref(&click_path),
                                window,
                                cx,
                            ),
                            EntryKind::DevicePreset => {
                                view.load_browser_device_preset(click_path.clone(), cx)
                            }
                            EntryKind::Project => view.open_browser_project(click_path.clone(), cx),
                        }
                    }
                }),
            );
        let menu_path = path.clone();
        row = row.on_mouse_down(
            MouseButton::Right,
            cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                if view.browser_place_unavailable() {
                    return;
                }
                let Some(current) =
                    view.painted_browser_file_index(index, &menu_path, click_kind, cx)
                else {
                    return;
                };
                view.browser.random_context_sample = None;
                if project_folder && view.project_stages_available() {
                    if !view.browser_row_selected(current) {
                        view.select_browser_row(current, gpui::Modifiers::default());
                    }
                    view.open_project_stage_menu(menu_path.clone(), event.position, window, cx);
                    if view.browser.selected_indices.len() <= 1 {
                        view.append_folder_actions(&menu_path);
                    }
                    return;
                }
                view.browser.selected_index = current;
                view.browser.results_focused = true;
                if click_kind == EntryKind::WaveAudio {
                    view.open_first_sampler_menu(menu_path.clone(), event.position, window, cx);
                } else {
                    view.open_browser_path_menu(
                        menu_path.clone(),
                        None,
                        event.position,
                        window,
                        cx,
                    );
                }
                if click_kind == EntryKind::Directory {
                    view.append_folder_actions(&menu_path);
                }
                view.append_rating_menu(menu_path.clone(), click_kind);
            }),
        );
        if let Some(payload) = drag_payload {
            let hover_path = path.clone();
            let sample_rate = self
                .state
                .as_ref()
                .map_or(48_000, |state| state.project.sample_rate());
            let hover_entity = cx.entity();
            row = row.on_hover(move |hovered, _, cx| {
                if *hovered {
                    hover_entity.update(cx, |view, cx| {
                        view.request_browser_audio_preview(hover_path.clone(), sample_rate, cx);
                    });
                }
            });
            row = if batch {
                Self::with_browser_batch_drag(row, index, path.clone(), cx)
            } else {
                Self::with_browser_audio_drag(row, payload, cx)
            };
        } else if entry.kind == EntryKind::LibraryItem {
            row = self.library_drag_row(row, path.clone(), cx);
        } else if entry.kind == EntryKind::DevicePreset
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("hexpreset"))
            && let Some(state) = &self.state
        {
            let payload = drag::NativeDeviceDrag {
                project_generation: self.project_generation,
                revision: state.revision,
                source: drag::NativeDeviceDragSource::Preset {
                    path: path.clone(),
                    generation: self.browser.scan_generation(),
                },
                destination: Rc::new(Cell::new(None)),
                return_destination: Rc::new(Cell::new(None)),
            };
            row = Self::with_browser_device_drag(row, Some(payload), cx);
        } else if entry.kind != EntryKind::Directory {
            let file = file_move::FileDrag {
                path: path.clone(),
                generation: self.browser.scan_generation(),
            };
            row = row.on_drag(file, |file, _, _, cx| cx.new(|_| file.clone()));
        }
        if entry.kind == EntryKind::Directory && !self.browser_place_unavailable() {
            row = self.file_drop_target(row, path.clone(), cx);
            let payload = self.browser_folder_drag(path.clone(), name);
            row = row.on_drag(payload, |payload, _, _, cx| {
                cx.new(|_| folder_places::FolderGhost(payload.label.clone()))
            });
        }
        let depth = self.browser.tree.depth(&path);
        let control = disclosure.map(|state| {
            let ink = selection_ink(active_theme, selected, theme::PaletteRole::Muted);
            let control = div()
                .w(px(16.0))
                .flex_shrink_0()
                .h(px(ROW_HEIGHT))
                .flex()
                .items_center()
                .text_size(px(10.0))
                .line_height(px(ROW_HEIGHT))
                .text_color(rgb(ink));
            let control = match state {
                tree::Disclosure::Loading => control.child(theme::text("…")),
                tree::Disclosure::Error => control.child(theme::text("!")),
                tree::Disclosure::Expanded | tree::Disclosure::Collapsed => {
                    let path = if matches!(state, tree::Disclosure::Expanded) {
                        "icons/browser-disclosure/expanded.svg"
                    } else {
                        "icons/browser-disclosure/collapsed.svg"
                    };
                    control.child(gpui::svg().path(path).size(px(14.0)).text_color(rgb(ink)))
                }
            };
            let folder = path.clone();
            control
                .debug_selector(move || format!("browser-disclosure-{index}"))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                        if project {
                            view.toggle_saved_tracks(index, folder.clone(), cx);
                        } else {
                            view.toggle_browser_folder(
                                folder.clone(),
                                event.modifiers.secondary(),
                                cx,
                            );
                        }
                        view.browser.results_focus.focus(window);
                        window.prevent_default();
                        cx.stop_propagation();
                    }),
                )
        });
        let error = self.browser.tree.error(&path).map(str::to_owned);
        let badge = if entry.kind == EntryKind::Directory {
            self.project_stage_badge(&path, index, active_theme)
        } else {
            None
        };
        let hint = if entry.kind != EntryKind::Directory {
            Some(shortcut!(cmd, "+r to rename"))
        } else {
            project_folder.then_some(shortcut!(
                "double-click to open latest build · right-click to set stage · ",
                cmd,
                "+r to rename"
            ))
        };
        let mut opacity = 1.0;
        let mut detail = error.or_else(|| hint.map(str::to_owned));
        if let Some(info) = presentation {
            let description = info.description;
            detail = Some(format!(
                shortcut!("{} · + / - to vote · ", cmd, "+r to rename"),
                description
            ));
            if !selected && !marked {
                opacity = ratings::readable_opacity(
                    active_theme.color(theme::PaletteRole::Text),
                    active_theme.color(theme::PaletteRole::Surface),
                    info.opacity,
                );
            }
            if info.score != 0 {
                let loved = info.score == hex_preferences::browser_ratings::LOVED;
                let negative = info.score < 0;
                let role = if negative {
                    theme::PaletteRole::Error
                } else {
                    theme::PaletteRole::Success
                };
                row = row
                    .child(
                        div()
                            .flex_shrink_0()
                            .w(px(if loved { 5.0 } else { 2.0 }))
                            .h(px(if loved { 18.0 } else { 13.0 }))
                            .bg(rgb(active_theme.color(role))),
                    )
                    .child(div().flex_shrink_0().px_1().child(theme::text(if loved {
                        "♥ loved"
                    } else {
                        &info.label
                    })));
            }
        }
        row.tooltip(move |_, cx| file_row_tooltip(&path, detail.as_deref(), cx))
            .child(
                div()
                    .w(px((depth as f32 * 12.0).min(96.0)))
                    .max_w(relative(0.4))
                    .flex_shrink_0(),
            )
            .children(control)
            .child(
                result_icon(active_theme, selected, icon)
                    .debug_selector(move || format!("browser-file-icon-{index}")),
            )
            .child(
                sample_label(
                    active_theme,
                    hex_session::service::text::verbatim(entry.name),
                    selected,
                    marked,
                )
                .opacity(opacity)
                .debug_selector(move || format!("browser-entry-label-{index}")),
            )
            .children(badge)
    }

    pub(in crate::editor::browser) fn browser_device_row(
        &mut self,
        index: usize,
        class: hex_engine::NativeDeviceClass,
        entry: hex_engine::NativeDeviceCatalogEntry,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let class_label = match class {
            hex_engine::NativeDeviceClass::MidiProcessor => "midi",
            hex_engine::NativeDeviceClass::Instrument => "instrument",
            hex_engine::NativeDeviceClass::Effect => "effect",
        };
        let type_id = entry.type_id;
        let debug_type = type_id.as_str().unwrap_or("invalid").to_owned();
        let name = entry.name.to_lowercase();
        let payload = self.state.as_ref().map(|state| drag::NativeDeviceDrag {
            project_generation: self.project_generation,
            revision: state.revision,
            source: drag::NativeDeviceDragSource::Browser { class, type_id },
            destination: Rc::new(Cell::new(None)),
            return_destination: Rc::new(Cell::new(None)),
        });
        let label_id = format!("browser-device-label-{class_label}-{debug_type}");
        let active_theme = theme::ActiveTheme::get(cx);
        let selected = self.browser_row_selected(index);
        let row = result_row(active_theme, selected)
            .id(gpui::SharedString::from(format!(
                "browser-device-{class_label}-{debug_type}"
            )))
            .debug_selector(move || format!("browser-device-{class_label}-{debug_type}"))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |view, event: &MouseDownEvent, window, cx| {
                    let Some(current) =
                        view.browser_history_index(&BrowserItemKey::Device(class, type_id), cx)
                    else {
                        return;
                    };
                    view.checkpoint_browser_history(cx);
                    view.browser.random_context_sample = None;
                    view.select_browser_row(current, event.modifiers);
                    view.browser.results_focus.focus(window);
                    window.prevent_default();
                    if event.click_count == 2
                        && !event.modifiers.shift
                        && !event.modifiers.secondary()
                    {
                        let request = view
                            .selected_track
                            .ok_or("select a track before adding a device")
                            .and_then(|track| {
                                view.browser_device_append_request(track, class, type_id, cx)
                            });
                        match request {
                            Ok(request) => {
                                if view.enqueue_catalog_device(request) {
                                    view.error = None;
                                    view.status = "adding device to track".into();
                                }
                            }
                            Err(reason) => view.error = Some(reason.into()),
                        }
                        cx.stop_propagation();
                    }
                    cx.notify();
                }),
            )
            .child(
                result_icon(active_theme, selected, result_icons::device_icon(class))
                    .debug_selector(move || {
                        format!(
                            "browser-device-icon-{class_label}-{}",
                            type_id.as_str().unwrap_or("invalid")
                        )
                    }),
            )
            .child(
                result_label(active_theme, name, selected, theme::PaletteRole::Text)
                    .debug_selector(move || label_id.clone()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .pl_1()
                    .text_size(px(9.0))
                    .line_height(px(ROW_HEIGHT))
                    .text_color(rgb(selection_ink(
                        active_theme,
                        selected,
                        theme::PaletteRole::Muted,
                    )))
                    .child(theme::text(match class {
                        hex_engine::NativeDeviceClass::Instrument => "inst",
                        hex_engine::NativeDeviceClass::MidiProcessor => "midi",
                        hex_engine::NativeDeviceClass::Effect => "fx",
                    })),
            );
        Self::with_browser_device_drag(row, payload, cx)
    }

    pub(in crate::editor::browser) fn with_browser_device_drag(
        row: gpui::Stateful<Div>,
        payload: Option<drag::NativeDeviceDrag>,
        cx: &Context<Self>,
    ) -> gpui::Stateful<Div> {
        let Some(payload) = payload else {
            return row;
        };
        let drag_entity = cx.entity();
        let release_entity = drag_entity.clone();
        row.on_drag(payload.clone(), move |payload, _, window, cx| {
            cx.set_active_drag_cursor_style(gpui::CursorStyle::ClosedHand, window);
            drag_entity.update(cx, |view, cx| {
                view.begin_native_device_drag(payload);
                cx.notify();
            });
            cx.new(|_| BrowserAudioDragGhost)
        })
        .on_mouse_up(MouseButton::Left, move |_, window, cx| {
            cx.set_active_drag_cursor_style(gpui::CursorStyle::Arrow, window);
            release_entity.update(cx, |view, cx| {
                view.clear_native_device_drag(&payload);
                cx.notify();
            });
        })
    }
}
