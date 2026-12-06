//! Functional view-local fixtures; no engine, project, audio or settings I/O.
#[path = "compositions.rs"]
mod compositions;
#[path = "eq.rs"]
mod eq;
#[path = "eq_spectrum.rs"]
mod eq_spectrum;
#[path = "gallery/fixture.rs"]
mod fixture;
#[path = "gallery/registry.rs"]
mod registry;
#[cfg(all(test, feature = "ui-test-support"))]
#[path = "tests.rs"]
mod tests;

use fixture::{Fixture, Number};
use gpui::{
    Context, Div, FocusHandle, Focusable, KeyDownEvent, Render, Window, div, prelude::*, px, rgb,
};
use hex_ui_kit::{device_composition, theme};
use registry::{CompositionKind, EQ_KEY, EntryCategory, GalleryEntry, VECTOR_KEY, gallery_entries};
use std::collections::HashMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Owner {
    Track,
    Return,
}
impl Owner {
    fn label(self) -> &'static str {
        match self {
            Self::Track => "track",
            Self::Return => "return",
        }
    }
}

pub(super) struct Gallery {
    entries: Vec<GalleryEntry>,
    selected_index: usize,
    owner: Owner,
    selected: bool,
    disabled: bool,
    bypassed: bool,
    alternate: bool,
    active_tab: usize,
    section: Option<usize>,
    section_focus_subscriptions: Vec<gpui::Subscription>,
    header_focus: FocusHandle,
    page_focus: [FocusHandle; 2],
    fixtures: HashMap<String, Fixture>,
    error: Option<String>,
}

impl Gallery {
    pub(super) fn new(cx: &mut Context<Self>) -> Self {
        let entries = gallery_entries();
        let mut view = Self {
            entries,
            selected_index: 0,
            owner: Owner::Track,
            selected: false,
            disabled: false,
            bypassed: false,
            alternate: false,
            active_tab: 0,
            section: None,
            section_focus_subscriptions: Vec::new(),
            header_focus: cx.focus_handle().tab_index(0).tab_stop(true),
            page_focus: std::array::from_fn(|_| cx.focus_handle().tab_index(0).tab_stop(true)),
            fixtures: HashMap::new(),
            error: None,
        };
        view.ensure_fixture(cx);
        view
    }

    fn current_entry(&self) -> &GalleryEntry {
        &self.entries[self.selected_index]
    }

    fn is_eq_active(&self) -> bool {
        self.current_entry().composition == CompositionKind::Eq
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn select_key_for_test(&mut self, key: &str, cx: &mut Context<Self>) {
        if let Some(index) = self.entries.iter().position(|entry| entry.key == key) {
            self.selected_index = index;
            self.ensure_fixture(cx);
        }
    }

    pub(super) fn focus_first(&self, window: &mut Window, _: &mut Context<Self>) {
        self.header_focus.focus(window);
    }

    fn ensure_fixture(&mut self, cx: &mut Context<Self>) {
        let entry = self.entries[self.selected_index].clone();
        if self.fixtures.contains_key(&entry.key) {
            return;
        }
        match Fixture::new(&entry, cx) {
            Ok(fixture) => {
                self.fixtures.insert(entry.key, fixture);
            }
            Err(error) => self.error = Some(error),
        }
    }

    fn observe_vector_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.current_entry().composition != CompositionKind::Vector
            || !self.section_focus_subscriptions.is_empty()
        {
            return;
        }
        let Some(fixture) = self.fixtures.get(VECTOR_KEY) else {
            return;
        };
        let mut handles = Vec::new();
        for (index, number) in fixture.numbers.iter().enumerate() {
            handles.push((
                number.entity.focus_handle(cx),
                if index < 24 { index / 3 } else { 8 },
            ));
        }
        for (index, toggle) in fixture.toggles.iter().enumerate() {
            handles.push((toggle.focus_handle(cx), index));
        }
        for handle in &self.page_focus {
            handles.push((handle.clone(), 8));
        }
        for (handle, section) in handles {
            self.section_focus_subscriptions.push(cx.on_focus(
                &handle,
                window,
                move |view, window, cx| {
                    if view.current_entry().composition == CompositionKind::Vector && !view.disabled
                    {
                        view.section = Some(section);
                        // Match production: focus events arrive after paint.
                        cx.defer_in(window, |_, _, cx| cx.notify());
                    }
                },
            ));
        }
    }

    fn finish_drafts(&mut self, cx: &mut Context<Self>) -> bool {
        let active_key = self.current_entry().key.clone();
        let is_eq = self.is_eq_active();
        if let Some(fixture) = self.fixtures.get(&active_key) {
            let mut prepared = Vec::new();
            for (index, number) in fixture.numbers.iter().enumerate() {
                match number
                    .entity
                    .update(cx, |control, cx| control.prepare_finish_edit_for_owner(cx))
                {
                    Ok(Some(value)) => prepared.push((index, number.entity.clone(), value)),
                    Ok(None) => {}
                    Err(error) => {
                        self.error = Some(format!("finish the fixture value · {error}"));
                        return false;
                    }
                }
            }
            for (index, entity, value) in prepared {
                if is_eq && let Some(fixture) = self.fixtures.get_mut(EQ_KEY) {
                    eq::apply_numeric(fixture, index, value.value);
                }
                entity.update(cx, |control, cx| {
                    control.accept_finish_edit_for_owner(value, cx)
                });
            }
        }
        self.error = None;
        true
    }

    fn choose_index(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        if index >= self.entries.len() {
            return;
        }
        if !self.finish_drafts(cx) {
            cx.notify();
            return;
        }
        if self.is_eq_active()
            && self.entries[index].composition != CompositionKind::Eq
            && let Some(fixture) = self.fixtures.get(EQ_KEY)
        {
            fixture.graph.update(cx, |graph, cx| graph.cancel(cx));
        }
        self.selected_index = index;
        self.selected = false;
        self.disabled = false;
        self.bypassed = false;
        self.active_tab = 0;
        self.section = None;
        self.ensure_fixture(cx);
        self.focus_first(window, cx);
        cx.notify();
    }

    pub(super) fn restyle(&mut self, cx: &mut Context<Self>) {
        self.alternate =
            theme::preferences_in(&*cx) != hex_preferences::ThemePreferences::default();
        for fixture in self.fixtures.values() {
            fixture.sync(self.disabled, cx);
        }
        cx.notify();
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn is_alternate(&self) -> bool {
        self.alternate
    }

    fn set_alternate(&mut self, alternate: bool, cx: &mut Context<Self>) {
        let palette = if alternate {
            alternate_palette()
        } else {
            hex_preferences::ThemePreferences::default()
        };
        if theme::colors_are_legible(palette) {
            theme::apply_preferences_in(cx, palette);
            self.restyle(cx);
        } else {
            cx.notify();
        }
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "tab" => {
                if self.finish_drafts(cx) {
                    if event.keystroke.modifiers.shift {
                        window.focus_prev();
                    } else {
                        window.focus_next();
                    }
                }
            }
            "escape" => self.selected = false,
            "enter" | "space" if self.header_focus.is_focused(window) && !self.disabled => {
                self.selected = true
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn button(
        &self,
        active_theme: theme::ActiveTheme,
        id: &'static str,
        label: &str,
    ) -> gpui::Stateful<Div> {
        hex_widgets::device_action(
            theme::text(label),
            theme::device_segment_style(active_theme, false),
        )
        .id(id)
        .debug_selector(move || id.into())
        .w(px(112.0))
        .h(px(22.0))
        .cursor_pointer()
    }
}

fn alternate_palette() -> hex_preferences::ThemePreferences {
    hex_preferences::ThemePreferences {
        background: hex_preferences::RgbColor::new(225, 229, 238),
        text: hex_preferences::RgbColor::new(24, 27, 34),
        primary: hex_preferences::RgbColor::new(145, 25, 45),
        secondary: hex_preferences::RgbColor::new(16, 70, 145),
        ..hex_preferences::ThemePreferences::default()
    }
}

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.ensure_fixture(cx);
        self.observe_vector_focus(window, cx);
        let active_theme = theme::ActiveTheme::get(cx);
        let mut navigation = div()
            .id("gallery-navigation")
            .w(px(172.0))
            .flex_shrink_0()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(3.0));
        let mut previous_category: Option<EntryCategory> = None;
        for (index, entry) in self.entries.iter().enumerate() {
            if previous_category != Some(entry.category) {
                previous_category = Some(entry.category);
                navigation = navigation.child(
                    div()
                        .pt(px(if index == 0 { 0.0 } else { 4.0 }))
                        .text_color(rgb(theme::color_in(
                            active_theme,
                            theme::PaletteRole::Muted,
                        )))
                        .child(theme::text(entry.category.section_heading())),
                );
            }
            let key = entry.key.clone();
            navigation = navigation.child(
                hex_widgets::device_segment(
                    theme::text(entry.label.as_str()),
                    theme::device_segment_style(active_theme, index == self.selected_index),
                )
                .id(gpui::ElementId::Name(key.clone().into()))
                .debug_selector(move || key.clone())
                .w_full()
                .h(px(22.0))
                .flex_shrink_0()
                .cursor_pointer()
                .on_click(
                    cx.listener(move |view, _, window, cx| view.choose_index(index, window, cx)),
                ),
            );
        }
        let sample = self.sample(window, cx);
        let entry = self.current_entry();
        let is_effect = entry.is_effect();
        let is_eq = entry.composition == CompositionKind::Eq;
        let controls = div()
            .flex()
            .flex_wrap()
            .gap(px(4.0))
            .child(
                self.button(
                    active_theme,
                    "select-sample",
                    if self.selected {
                        "clear selection"
                    } else {
                        "select device"
                    },
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    if !view.disabled {
                        view.selected = !view.selected;
                        cx.notify();
                    }
                })),
            )
            .child(
                self.button(
                    active_theme,
                    "disable-sample",
                    if self.disabled {
                        "enable controls"
                    } else {
                        "disable controls"
                    },
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    view.disabled = !view.disabled;
                    cx.notify();
                })),
            )
            .child(
                self.button(
                    active_theme,
                    "bypass-sample",
                    if self.bypassed {
                        "enable fixture"
                    } else {
                        "bypass fixture"
                    },
                )
                .on_click(cx.listener(|view, _, _, cx| {
                    if !view.disabled {
                        view.bypassed = !view.bypassed;
                        cx.notify();
                    }
                })),
            )
            .child(
                self.button(
                    active_theme,
                    "theme-sample",
                    if self.alternate {
                        "default theme"
                    } else {
                        "alternate theme"
                    },
                )
                .on_click(cx.listener(|view, _, _, cx| view.set_alternate(!view.alternate, cx))),
            )
            .when(is_effect, |controls| {
                controls.child(
                    self.button(active_theme, "owner-sample", self.owner.label())
                        .on_click(cx.listener(|view, _, _, cx| {
                            view.owner = if view.owner == Owner::Track {
                                Owner::Return
                            } else {
                                Owner::Track
                            };
                            cx.notify();
                        })),
                )
            });
        let status = self.error.clone().unwrap_or_else(|| {
            let state_label = if self.disabled {
                "disabled"
            } else if self.bypassed {
                "bypassed"
            } else {
                "enabled"
            };
            if let Some(type_id) = entry.type_id.as_deref() {
                format!(
                    "{} · {} ({type_id}) · {} params · {} · {state_label}",
                    entry.label,
                    entry.category.label(),
                    entry.parameter_count,
                    self.owner.label(),
                )
            } else {
                format!(
                    "{} fixture · {} · {state_label}",
                    entry.label,
                    self.owner.label(),
                )
            }
        });
        let viewport_height = device_composition::FRAME_HEIGHT + 8.0;
        div()
            .id("layout-review")
            .size_full()
            .flex()
            .flex_col()
            .p(px(8.0))
            .gap(px(8.0))
            .bg(rgb(theme::color_in(
                active_theme,
                theme::PaletteRole::Background,
            )))
            .font_family(theme::FONT_FAMILY)
            .text_size(px(10.0))
            .text_color(rgb(theme::color_in(active_theme, theme::PaletteRole::Text)))
            .on_key_down(cx.listener(Self::key_down))
            .child(
                div()
                    .pl(px(theme::TITLEBAR_LEADING_INSET))
                    .h(px(22.0))
                    .child(theme::text(format!(
                        "hex · native layout review · {} devices · fixture only",
                        self.entries.iter().filter(|e| e.type_id.is_some()).count()
                    ))),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .gap(px(10.0))
                    .child(navigation)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(8.0))
                            .child(theme::text(status))
                            .child(controls)
                            .child(
                                div()
                                    .id("sample-viewport")
                                    .debug_selector(|| "sample-viewport".into())
                                    .flex()
                                    .items_start()
                                    .w_full()
                                    .min_w_0()
                                    .h(px(viewport_height))
                                    .flex_shrink_0()
                                    .overflow_x_scroll()
                                    .child(sample),
                            )
                            .when(is_eq, |view| {
                                view.child(theme::text(
                                    "static spectrum fixture · audition unavailable",
                                ))
                            })
                            .child(theme::text(
                                "local controls · tab / shift-tab focus · arrows edit · escape cancels",
                            ))
                            .child(theme::text(
                                "selection paints only the header · click any card area to select",
                            ))
                            .child(theme::text(
                                "type a long value to inspect readout clipping; selector choices open a real popup",
                            )),
                    ),
            )
            .child(theme::text(
                "fixture only · functional view-local controls · static normalized graphs · no dsp, audio, project or settings i/o",
            ))
    }
}
