//! The grid edits a local draft. Only Use Pattern changes the monitor output.
mod presets;

use super::EditorView;
use crate::theme::{self, PaletteRole};
use gpui::{Context, Div, FocusHandle, Window, div, prelude::*, px, rgb};
use hex_engine::playback::{MetronomePattern, MetronomeSound};

#[derive(Default)]
pub(in crate::editor) struct PatternEditor {
    pub(super) last_applied: MetronomePattern,
    panel: Option<Panel>,
}

impl PatternEditor {
    pub(in crate::editor) fn is_open(&self) -> bool {
        self.panel.is_some()
    }
}

struct Panel {
    draft: MetronomePattern,
    presets: presets::Presets,
    focus: FocusHandle,
    previous_focus: Option<FocusHandle>,
    apply_failed: bool,
}

#[derive(Clone, Copy)]
enum Action {
    Bars(i8),
    Steps(i8),
    Low(u16),
    High(u16),
    Name,
    Save,
    CancelName,
    Clear,
    Apply,
    Cancel,
}

impl EditorView {
    pub(super) fn open_metronome_pattern(
        &mut self,
        draft: MetronomePattern,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let focus = cx.focus_handle();
        let previous_focus = window.focused(cx);
        focus.focus(window);
        self.interaction.metronome_pattern.panel = Some(Panel {
            draft,
            presets: presets::Presets::new(draft),
            focus,
            previous_focus,
            apply_failed: false,
        });
        self.update_metronome_presets(None, cx);
        cx.notify();
    }

    fn edit_metronome_pattern(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(mut panel) = self.interaction.metronome_pattern.panel.take() else {
            return;
        };
        cx.notify();
        let p = &mut panel.draft;
        match action {
            Action::Name => {
                let name = cx.new(crate::editor::browser_input::metronome_pattern_name);
                name.read(cx).focus(window);
                panel.presets.name = Some(name);
                panel.presets.error = None;
            }
            Action::CancelName => {
                panel.presets.name = None;
                panel.presets.error = None;
                panel.focus.focus(window);
            }
            Action::Save => {
                let pattern = panel.presets.named_draft(*p, cx);
                self.interaction.metronome_pattern.panel = Some(panel);
                if let Some(pattern) = pattern {
                    self.update_metronome_presets(Some(pattern), cx);
                }
                return;
            }
            Action::Bars(delta) => {
                *p = MetronomePattern::new(
                    p.bars().saturating_add_signed(delta),
                    p.steps(),
                    p.low,
                    p.high,
                );
            }
            Action::Steps(delta) => {
                *p = MetronomePattern::new(
                    p.bars(),
                    p.steps().saturating_add_signed(delta),
                    p.low,
                    p.high,
                );
            }
            Action::Low(bit) => p.low ^= bit,
            Action::High(bit) => p.high ^= bit,
            Action::Clear => {
                p.low = 0;
                p.high = 0;
            }
            Action::Apply | Action::Cancel => {
                if matches!(action, Action::Apply) {
                    let sound = MetronomeSound::Pattern(*p);
                    self.choose_metronome_sound(sound);
                    if self.audio_pub.metronome_settings.sound != sound {
                        panel.apply_failed = true;
                        self.interaction.metronome_pattern.panel = Some(panel);
                        return;
                    }
                    self.interaction.metronome_pattern.last_applied = *p;
                }
                window.focus(panel.previous_focus.as_ref().unwrap_or(&self.focus));
                return;
            }
        }
        if !matches!(action, Action::Name | Action::CancelName) {
            panel.presets.edited(*p, cx);
        }
        self.interaction.metronome_pattern.panel = Some(panel);
    }

    pub(in crate::editor) fn metronome_pattern_overlay(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        let panel = self.interaction.metronome_pattern.panel.as_ref()?;
        let p = panel.draft;
        let active = theme::ActiveTheme::get(cx);
        let color = |role| active.color(role);
        let style = theme::action_style(active);
        let selected = |role| {
            style.with_state_colors(
                color(role),
                theme::readable_text(color(role), color(PaletteRole::Text)),
            )
        };
        let button = |id: &'static str, label: &'static str, action: Action| {
            let enabled = match action {
                Action::Bars(-1) => p.bars() > 1,
                Action::Bars(_) => p.bars() < MetronomePattern::MAX_BARS,
                Action::Steps(-1) => p.steps() > 1,
                Action::Steps(_) => p.steps() < MetronomePattern::MAX_STEPS,
                _ => true,
            };
            let fill = if matches!(action, Action::Apply) {
                selected(PaletteRole::Primary)
            } else {
                style
            };
            hex_widgets::action(theme::text(label), fill)
                .id(id)
                .debug_selector(move || id.into())
                .h(px(26.))
                .px_2()
                .border_1()
                .border_color(rgb(color(PaletteRole::Border)))
                .when(!enabled, |b| b.cursor_default().opacity(0.4))
                .when(enabled, |b| {
                    b.on_click(
                        cx.listener(move |v, _, w, cx| v.edit_metronome_pattern(action, w, cx)),
                    )
                })
        };
        let row = || div().flex().gap_1().items_center();
        let count = |n: u8, unit: &str| {
            div().w(px(66.)).text_center().child(theme::text(format!(
                "{n} {unit}{}",
                if n == 1 { "" } else { "s" }
            )))
        };
        let header = row()
            .child(
                div()
                    .flex_1()
                    .text_sm()
                    .child(theme::text("metronome pattern")),
            )
            .child(button("metro-less-bars", "−", Action::Bars(-1)))
            .child(count(p.bars(), "bar"))
            .child(button("metro-more-bars", "+", Action::Bars(1)))
            .child(div().w(px(8.)))
            .child(button("metro-less-steps", "−", Action::Steps(-1)))
            .child(count(p.steps(), "step"))
            .child(button("metro-more-steps", "+", Action::Steps(1)));
        let lane = |name| row().child(div().w(px(40.)).child(theme::text(name)));
        let mut numbers = lane("").text_color(rgb(color(PaletteRole::Muted)));
        let mut high = lane("high");
        let mut low = lane("low");
        for i in 0..p.steps() {
            let bit = 1u16 << i;
            let bar_start = i > 0 && (i * p.bars()).is_multiple_of(p.steps());
            numbers = numbers.child(
                div()
                    .flex_1()
                    .text_center()
                    .when(bar_start, |d| d.ml_1())
                    .child(theme::text((i + 1).to_string())),
            );
            let cell = |id: &'static str, mask, role, action| {
                let on = mask & bit != 0;
                let fill = if on {
                    selected(role)
                } else {
                    hex_widgets::ActionStyle {
                        background: color(PaletteRole::Surface),
                        ..style
                    }
                };
                hex_widgets::action_surface(fill)
                    .id((id, usize::from(i)))
                    .debug_selector(move || format!("{id}-{}", i + 1))
                    .flex_1()
                    .h(px(30.))
                    .when(bar_start, |d| d.ml_1())
                    .border_1()
                    .border_color(rgb(if on {
                        fill.background
                    } else {
                        color(PaletteRole::Border)
                    }))
                    .when(on, |d| {
                        d.child(div().size(px(6.)).rounded_full().bg(rgb(fill.text)))
                    })
                    .on_click(
                        cx.listener(move |v, _, w, cx| v.edit_metronome_pattern(action, w, cx)),
                    )
            };
            high = high.child(cell(
                "metro-high",
                p.high,
                PaletteRole::Primary,
                Action::High(bit),
            ));
            low = low.child(cell(
                "metro-low",
                p.low,
                PaletteRole::Secondary,
                Action::Low(bit),
            ));
        }
        let mut presets = row().child(div().w(px(60.)).child(theme::text("pattern")));
        if panel.presets.busy {
            presets = presets.child(theme::text(if panel.presets.name.is_some() {
                "saving…"
            } else {
                "loading…"
            }));
        } else if let Some(name) = &panel.presets.name {
            presets = presets
                .child(div().flex_1().min_w_0().child(name.clone()))
                .child(button("metro-cancel-name", "back", Action::CancelName))
                .child(button("metro-save", "save", Action::Save));
        } else if let Some(selector) = &panel.presets.selector {
            presets = presets
                .child(div().flex_1().min_w_0().child(selector.clone()))
                .child(button("metro-save-as", "save as…", Action::Name));
        }
        let footer = row()
            .child(button("metro-clear", "clear", Action::Clear))
            .child(div().flex_1())
            .child(button("metro-cancel", "cancel", Action::Cancel))
            .child(button("metro-apply", "use pattern", Action::Apply));
        let card = div()
            .id("metronome-pattern")
            .debug_selector(|| "metronome-pattern".into())
            .w(px(620.))
            .max_w_full()
            .p(px(16.))
            .flex()
            .flex_col()
            .gap_3()
            .text_xs()
            .bg(rgb(color(PaletteRole::Raised)))
            .border_1()
            .border_color(rgb(color(PaletteRole::Border)))
            .child(header)
            .child(presets.h(px(26.)))
            .when_some(panel.presets.error.as_ref(), |card, message| {
                card.child(
                    div()
                        .debug_selector(|| "metro-preset-error".into())
                        .text_color(rgb(color(PaletteRole::Error)))
                        .child(message.clone()),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(numbers)
                    .child(high)
                    .child(low),
            )
            .when(panel.apply_failed, |card| {
                card.child(theme::text("pattern unchanged · try again"))
            })
            .child(footer);
        let naming = panel.presets.name.is_some();
        let saving = naming && panel.presets.busy;
        if let Some(name) = &panel.presets.name
            && !panel.presets.busy
        {
            name.read(cx).focus(window);
        } else if !panel.focus.is_focused(window)
            && !panel
                .presets
                .selector
                .as_ref()
                .is_some_and(|s| s.read(cx).is_open())
        {
            panel.focus.focus(window);
        }
        Some(
            div()
                .modal_mouse()
                .id("metronome-pattern-overlay")
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .p_4()
                .bg(theme::modal_backdrop(active))
                .track_focus(&panel.focus)
                .key_context("hex_metronome_pattern")
                .on_key_down(cx.listener(move |v, e: &gpui::KeyDownEvent, w, cx| {
                    // The focused name field receives native text after key dispatch.
                    if naming && !saving && !matches!(e.keystroke.key.as_str(), "enter" | "escape")
                    {
                        return;
                    }
                    cx.stop_propagation();
                    if saving || e.keystroke.modifiers.modified() || e.is_held {
                        return;
                    }
                    match e.keystroke.key.as_str() {
                        "escape" if naming => v.edit_metronome_pattern(Action::CancelName, w, cx),
                        "enter" if naming => v.edit_metronome_pattern(Action::Save, w, cx),
                        "escape" => v.edit_metronome_pattern(Action::Cancel, w, cx),
                        "enter" => v.edit_metronome_pattern(Action::Apply, w, cx),
                        _ => {}
                    }
                }))
                .child(card),
        )
    }
}
