//! Tuning editor open/close lifecycle, canonical state synchronization,
//! numeric control creation, and accessibility binding.

use super::*;

impl EditorView {
    pub(in crate::editor) fn open_tuning(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.has_strict_blocking_modal() {
            return;
        }
        if self.settings.tuning.open {
            self.settings.tuning.focus.focus(window);
            return;
        }
        self.close_non_strict_overlays(window, cx);
        self.interaction.pointer_down = None;
        self.settings.tuning.open = true;
        self.settings.tuning.window_active = true;
        self.settings.tuning.midi_last_query = None;
        self.settings
            .tuning
            .midi_spans
            .get_or_insert_with(|| Box::new(hex_engine::MidiSpanBuffer::default()));
        self.reprepare_controller_for_recording();
        self.cancel_computer_keyboard();
        self.settings.tuning.audition_keyboard.enabled = true;
        self.settings.tuning.shift = window.modifiers().shift;
        self.refresh_tuning_variations(cx);
        self.settings.tuning.focus.focus(window);
        self.sync_tuning(cx);
        self.request_tuning_library_list();
        cx.notify();
    }

    pub(in crate::editor) fn close_tuning(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.cancel_tuning_audition();
        let _ = self.settings.tuning.client.cancel();
        self.settings.tuning.drag = None;
        self.settings.tuning.palette_hover = None;
        self.settings.tuning.context = None;
        self.settings.tuning.open = false;
        self.reset_tuning_controls(cx);
        self.settings.tuning.analysis_queued = None;
        self.settings.tuning.deferred_library = None;
        self.settings.tuning.deferred_dialog = None;
        self.focus.focus(window);
        cx.notify();
    }

    fn reset_tuning_controls(&mut self, cx: &mut Context<Self>) {
        self.settings.tuning.control_epoch = std::rc::Rc::new(());
        for (
            _,
            Control {
                entity,
                _subscription,
            },
        ) in std::mem::take(&mut self.settings.tuning.controls)
        {
            drop(_subscription);
            entity.update(cx, |input, cx| input.cancel(cx));
        }
    }

    pub(in crate::editor) fn sync_tuning(&mut self, cx: &mut Context<Self>) {
        let Some(canonical) = self.state.as_ref().map(|state| state.project.tuning()) else {
            return;
        };
        if self.settings.tuning.generation != self.project_generation {
            self.cancel_tuning_audition();
            self.reset_tuning_controls(cx);
            self.settings.tuning.client.reset();
            self.settings.tuning.drag = None;
            self.settings.tuning.palette_hover = None;
            self.settings.tuning.name = None;
            self.settings.tuning.library_pending = None;
            self.settings.tuning.library_terminal = None;
            self.settings.tuning.deferred_library = None;
            self.settings.tuning.deferred_dialog = None;
            self.settings.tuning.generation = self.project_generation;
        }
        let value = self
            .settings
            .tuning
            .client
            .snapshot()
            .map(|s| s.tuning)
            .unwrap_or(canonical);
        if self.settings.tuning.value != value {
            if self.settings.tuning.client.snapshot().is_none() {
                self.reset_tuning_controls(cx);
            }
            let scale_changed = self.settings.tuning.value.scale() != value.scale();
            self.settings.tuning.value = value;
            self.settings.tuning.selected =
                self.settings.tuning.selected.min(value.scale().count() - 1);
            if scale_changed {
                self.refresh_tuning_variations(cx);
            }
        }
        self.settings.tuning.selected =
            self.settings.tuning.selected.min(value.scale().count() - 1);
        self.settings.tuning.pair = self.settings.tuning.pair.min(value.scale().count() - 1);
        if !self.settings.tuning.open {
            return;
        }
        let mut fields = vec![
            Field::Count,
            Field::RootHz,
            Field::RootKey,
            Field::RootDegree,
            Field::Period,
            Field::Level,
            Field::Attack,
            Field::Release,
            Field::Reach,
        ];
        for i in 0..value.scale().count() {
            fields.push(Field::Hz(i));
            fields.push(Field::Cents(i));
        }
        let active_theme = theme::ActiveTheme::get(cx);
        for field in fields {
            let Ok((spec, value, label)) = field.spec(value, self.settings.tuning.reach) else {
                continue;
            };
            if let Some(control) = self.settings.tuning.controls.get(&field) {
                control.entity.update(cx, |input, cx| {
                    let _ = input.set_external_value(value, cx);
                    let _ = input.set_external_style(theme::control_style(active_theme), cx);
                });
                continue;
            }
            let config = NumericControlConfig::new(
                format!("tuning-{field:?}"),
                theme::text(label),
                NumericControlKind::HorizontalSlider,
                spec,
                value,
                theme::control_style(active_theme),
            );
            let Ok(config) = config else { continue };
            let appearance = if matches!(
                field,
                Field::Hz(_) | Field::Cents(_) | Field::Count | Field::RootKey | Field::RootDegree
            ) {
                NumericControlPresentation::InlineValue
            } else {
                NumericControlPresentation::FilledSlider
            };
            let entity =
                cx.new(|cx| NumericControl::from_config(cx, config.with_presentation(appearance)));
            entity.update(cx, |input, cx| input.set_tab_navigation(true, cx));
            let generation = self.project_generation;
            let epoch = self.settings.tuning.control_epoch.clone();
            let subscription =
                cx.subscribe(&entity, move |view, _, event: &NumericControlEvent, cx| {
                    if view.settings.tuning.open
                        && view.project_generation == generation
                        && std::rc::Rc::ptr_eq(&view.settings.tuning.control_epoch, &epoch)
                        && !matches!(field, Field::Hz(i) | Field::Cents(i) if i >= view.settings.tuning.value.scale().count())
                    {
                        view.tuning_numeric(field, event.clone(), cx);
                    }
                });
            self.settings.tuning.controls.insert(
                field,
                Control {
                    entity,
                    _subscription: subscription,
                },
            );
        }
        self.bind_tuning_accessibility(cx);
        if self.settings.tuning.client.snapshot().is_none()
            && self.device_panel.gesture.snapshot().is_none()
        {
            if let Some((operation, owner)) = self.settings.tuning.deferred_library.take() {
                self.request_tuning_library(operation, owner);
            }
            if let Some(save) = self.settings.tuning.deferred_dialog.take() {
                self.tuning_file_dialog(save, cx);
            }
        }
    }

    fn bind_tuning_accessibility(&self, cx: &mut Context<Self>) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let revision = state.revision;
        let generation = self.project_generation;
        let acknowledged = state.project.tuning();
        let owner = cx.weak_entity();
        let guard: std::rc::Rc<dyn Fn(&gpui::App) -> bool> = std::rc::Rc::new(move |cx| {
            owner
                .read_with(cx, |view, _| {
                    view.settings.tuning.open
                        && view.project_generation == generation
                        && view.state.as_ref().is_some_and(|s| s.revision == revision)
                        && !view.edit_pending()
                        && view.settings.tuning.client.snapshot().is_none()
                })
                .unwrap_or(false)
        });
        for (field, control) in &self.settings.tuning.controls {
            let Ok((_, value, label)) = field.spec(acknowledged, self.settings.tuning.reach) else {
                continue;
            };
            let pending = self.settings.tuning.client.snapshot().is_some()
                || self.edit_pending()
                || !self.settings.tuning.open
                || matches!(field, Field::Hz(i) | Field::Cents(i) if *i >= acknowledged.scale().count());
            let guard = guard.clone();
            control.entity.update(cx, |input, cx| {
                if let Ok(value) = input.accessibility_value(value) {
                    input.set_accessibility_binding(
                        gpui::AccessibilityBinding {
                            revision,
                            name: theme::text(label),
                            value,
                            pending,
                            guard,
                        },
                        cx,
                    );
                }
            });
        }
    }
}
