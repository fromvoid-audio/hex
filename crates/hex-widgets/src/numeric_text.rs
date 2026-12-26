use crate::text_edit_core::{TextReplaceOutcome, TextReplaceReject};
use crate::{ControlStyle, numeric_control::NumericControl};
use gpui::{
    App, Bounds, Context, Element, ElementId, ElementInputHandler, Entity, EntityInputHandler,
    GlobalElementId, LayoutId, MouseDownEvent, PaintQuad, Pixels, Point, ShapedLine, Style,
    TextRun, UTF16Selection, UnderlineStyle, Window, fill, point, prelude::*, px, relative, rgb,
    size,
};
use std::ops::Range;

pub(crate) struct NumericTextElement {
    pub(crate) input: Entity<NumericControl>,
    pub(crate) centered: bool,
}

impl NumericControl {
    fn handle_replace_result(&mut self, result: Result<TextReplaceOutcome, TextReplaceReject>) {
        match result {
            Ok(outcome) => {
                if outcome.changed {
                    self.invalidate_pending_text();
                }
                self.text_modified |= outcome.changed;
                self.invalid_text = false;
            }
            Err(TextReplaceReject::MaxBytesExceeded) => {
                self.invalid_text = true;
            }
            Err(TextReplaceReject::InvalidRange | TextReplaceReject::RejectedText) => {}
        }
    }
}

impl EntityInputHandler for NumericControl {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let (actual_utf16, text) = self.edit.text_for_range(range);
        actual.replace(actual_utf16);
        text
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(self.edit.selected_utf16_range())
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.edit.marked_utf16_range()
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if !self.is_editing() {
            return;
        }
        self.caret_activity = self.caret_activity.wrapping_add(1);
        cx.notify();
        self.edit.unmark_text();
        self.invalidate_text_pointer_selection();
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_editing() || range.as_ref().is_some_and(|r| r.start > r.end) {
            return;
        }
        self.caret_activity = self.caret_activity.wrapping_add(1);
        cx.notify();
        self.invalidate_text_pointer_selection();
        let policy = self.text_edit_policy();
        let strict = self.strict_numeric_text && !self.deferred_text_enabled();
        let spec = &self.spec;
        let result =
            self.edit
                .replace_text_in_range_checked(range, new_text, policy, |candidate| {
                    !strict || spec.is_valid_draft_prefix(candidate)
                });
        self.handle_replace_result(result);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        new_selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.is_editing()
            || range.as_ref().is_some_and(|r| r.start > r.end)
            || new_selected.as_ref().is_some_and(|r| r.start > r.end)
        {
            return;
        }
        self.caret_activity = self.caret_activity.wrapping_add(1);
        cx.notify();
        self.invalidate_text_pointer_selection();
        let policy = self.text_edit_policy();
        let strict = self.strict_numeric_text && !self.deferred_text_enabled();
        let spec = &self.spec;
        let result = self.edit.replace_and_mark_text_in_range_checked(
            range,
            new_text,
            new_selected,
            policy,
            |candidate| !strict || spec.is_valid_draft_prefix(candidate),
        );
        self.handle_replace_result(result);
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let line = self.last_layout.as_ref()?;
        let range = self.edit.byte_range_for_utf16(range);
        let origin_x = self.last_origin_x.unwrap_or(bounds.left());
        let text = self.edit.text();
        let case = self.value_text_case();
        Some(Bounds::from_corners(
            point(
                origin_x + line.x_for_index(case.display_offset(text, range.start)),
                bounds.top(),
            ),
            point(
                origin_x + line.x_for_index(case.display_offset(text, range.end)),
                bounds.bottom(),
            ),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        let bounds = self.last_bounds?;
        let origin_x = self.last_origin_x.unwrap_or(bounds.left());
        let index = self.last_layout.as_ref()?.index_for_x(point.x - origin_x)?;
        let index = self
            .value_text_case()
            .source_offset(self.edit.text(), index);
        Some(self.edit.utf16_offset_for_byte(index))
    }
}

pub struct TextPaintState {
    line: ShapedLine,
    origin_x: Pixels,
    cursor: Option<PaintQuad>,
    selection: Option<PaintQuad>,
}

impl IntoElement for NumericTextElement {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for NumericTextElement {
    type RequestLayoutState = ();
    type PrepaintState = Option<TextPaintState>;

    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }
    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.0).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }
    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let input = self.input.read(cx);
        let source = input.edit.text();
        let selected = input.edit.selected();
        let case = input.value_text_case();
        let text = input.value_string();
        let style = window.text_style();
        let color = rgb(input.style.text).into();
        let run = TextRun {
            len: text.len(),
            font: style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let marked = input.edit.marked().map(|range| {
            case.display_offset(source, range.start)..case.display_offset(source, range.end)
        });
        let caret_run = TextRun {
            len: 1,
            ..run.clone()
        };
        let runs = if let Some(marked) = marked {
            vec![
                TextRun {
                    len: marked.start,
                    ..run.clone()
                },
                TextRun {
                    len: marked.end - marked.start,
                    underline: Some(UnderlineStyle {
                        color: Some(color),
                        thickness: px(1.0),
                        wavy: false,
                    }),
                    ..run.clone()
                },
                TextRun {
                    len: text.len() - marked.end,
                    ..run
                },
            ]
            .into_iter()
            .filter(|run| run.len > 0)
            .collect()
        } else {
            vec![run]
        };
        let line = window.text_system().shape_line(
            text.into(),
            style.font_size.to_pixels(window.rem_size()),
            &runs,
            None,
        );
        let cell_width = window
            .text_system()
            .shape_line(
                "m".into(),
                style.font_size.to_pixels(window.rem_size()),
                &[caret_run],
                None,
            )
            .width
            .max(px(1.0));
        let cursor_x = line.x_for_index(case.display_offset(source, input.edit.cursor()));
        let caret_width = if input.editing.is_editing() && selected.is_empty() {
            cell_width
        } else {
            px(0.0)
        };
        let max_x = (bounds.size.width - caret_width).max(px(0.0));
        let shift = if cursor_x > max_x {
            cursor_x - max_x
        } else if cursor_x < px(0.0) {
            cursor_x
        } else {
            px(0.0)
        };
        // Center the resting value below the dial. Keep the editor's leading
        // edge stable as the user types and let long drafts scroll as usual.
        let origin_x = if self.centered && !input.is_editing() && line.width <= bounds.size.width {
            bounds.center().x - line.width / 2.0
        } else {
            bounds.left() - shift
        };
        let selection = (!selected.is_empty()).then(|| {
            fill(
                Bounds::from_corners(
                    point(
                        origin_x + line.x_for_index(case.display_offset(source, selected.start)),
                        bounds.top(),
                    ),
                    point(
                        origin_x + line.x_for_index(case.display_offset(source, selected.end)),
                        bounds.bottom(),
                    ),
                ),
                rgb(selection_tint(input.style)),
            )
        });
        let cursor = (input.editing.is_editing() && selected.is_empty()).then(|| {
            fill(
                Bounds::new(
                    point(origin_x + cursor_x, bounds.top()),
                    size(
                        cell_width.min(bounds.size.width),
                        bounds.bottom() - bounds.top(),
                    ),
                ),
                rgb(input.style.accent),
            )
        });
        Some(TextPaintState {
            line,
            origin_x,
            cursor,
            selection,
        })
    }
    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        state: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(state) = state.take() else {
            return;
        };
        let focus = self.input.read(cx).focus.clone();
        if self.input.read(cx).editing.is_editing() {
            let input = self.input.clone();
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase.capture() && !bounds.contains(&event.position) {
                    input.update(cx, |control, cx| control.finish_text_edit_on_blur(cx));
                    window.refresh();
                }
            });
            window.handle_input(
                &focus,
                ElementInputHandler::new(bounds, self.input.clone()),
                cx,
            );
        }
        if let Some(selection) = state.selection {
            window.paint_quad(selection);
        }
        if focus.is_focused(window)
            && let Some(cursor) = state.cursor
        {
            let activity = self.input.read(cx).caret_activity;
            crate::text_caret::paint(cursor, self.input.entity_id(), activity, window, cx);
        }
        let _ = state.line.paint(
            point(state.origin_x, bounds.top()),
            window.line_height(),
            window,
            cx,
        );
        self.input.update(cx, |input, _| {
            input.last_layout = Some(state.line);
            input.last_bounds = Some(bounds);
            input.last_origin_x = Some(state.origin_x);
        });
    }
}

fn selection_tint(style: ControlStyle) -> u32 {
    const OPACITY: f32 = 0.4;
    let blend = |accent: u32, surface: u32, shift: u32| {
        let accent = ((accent >> shift) & 0xff) as f32;
        let surface = ((surface >> shift) & 0xff) as f32;
        (accent * OPACITY + surface * (1.0 - OPACITY)).round() as u32
    };
    (blend(style.accent, style.surface, 16) << 16)
        | (blend(style.accent, style.surface, 8) << 8)
        | blend(style.accent, style.surface, 0)
}

#[cfg(test)]
mod tests {
    use super::selection_tint;
    use crate::ControlStyle;
    use gpui::EntityInputHandler;

    #[gpui::test]
    fn bottom_gap_compact_dial_centers_its_readout_without_moving_the_editor(
        cx: &mut gpui::TestAppContext,
    ) {
        let (handle, control) =
            crate::tests::open_numeric_control(cx, crate::NumericControlKind::Knob);
        control.update(cx, |control, cx| {
            control.set_presentation(crate::NumericControlPresentation::CompactDial, cx);
        });
        let mut visual = gpui::VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let left = control.read_with(cx, |control, _| control.last_bounds.unwrap().left());
        assert_eq!(
            control.read_with(cx, |control, _| control.last_origin_x),
            Some(left)
        );
        control.update(cx, |control, cx| {
            control.set_dial_layout(crate::DialLayout::BottomGap, cx);
        });
        visual.run_until_parked();
        let knob = visual.debug_bounds("test-control-knob").unwrap();
        control.read_with(cx, |control, _| {
            let width = control.last_layout.as_ref().unwrap().width;
            assert_eq!(
                control.last_origin_x.unwrap() + width / 2.0,
                knob.center().x
            );
        });
        let field = visual.debug_bounds("test-control-value").unwrap();
        visual.simulate_click(field.center(), gpui::Modifiers::default());
        visual.run_until_parked();
        control.read_with(cx, |control, _| {
            assert!(control.is_editing());
            assert_eq!(control.last_origin_x, Some(left));
        });
    }

    #[gpui::test]
    fn native_updates_after_finish_leave_the_numeric_readout_closed(cx: &mut gpui::TestAppContext) {
        let (handle, control) =
            crate::tests::open_numeric_control(cx, crate::NumericControlKind::Knob);
        let mut visual = gpui::VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let field = visual.debug_bounds("test-control-value").unwrap().center();
        visual.simulate_click(field, gpui::Modifiers::default());
        visual.update(|window, cx| {
            control.update(cx, |control, cx| {
                control.finish_edit(cx).unwrap();
                let closed = control.display_text().to_owned();
                control.replace_and_mark_text_in_range(None, "12345", None, window, cx);
                control.replace_text_in_range(None, "7", window, cx);
                assert_eq!(control.display_text(), closed);
                assert_eq!(control.marked_text_range(window, cx), None);
                assert!(!control.is_editing());
            });
        });
        visual.run_until_parked();
    }

    #[gpui::test]
    fn invalid_native_ranges_preserve_the_selected_numeric_composition(
        cx: &mut gpui::TestAppContext,
    ) {
        let (handle, control) =
            crate::tests::open_numeric_control(cx, crate::NumericControlKind::Knob);
        let mut visual = gpui::VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let field = visual.debug_bounds("test-control-value").unwrap().center();
        visual.simulate_click(field, gpui::Modifiers::default());
        visual.update(|window, cx| {
            control.update(cx, |control, cx| {
                control.replace_and_mark_text_in_range(None, "0.5", Some(2..3), window, cx);
                let reversed = std::ops::Range { start: 99, end: 98 };
                control.replace_text_in_range(Some(reversed.clone()), "9", window, cx);
                control.replace_and_mark_text_in_range(None, "6", Some(reversed), window, cx);
                assert_eq!(control.display_text(), "0.5");
                assert_eq!(control.marked_text_range(window, cx), Some(0..3));
                assert_eq!(
                    control
                        .selected_text_range(false, window, cx)
                        .unwrap()
                        .range,
                    2..3
                );
                control.replace_text_in_range(None, "0.6", window, cx);
                control.finish_edit(cx).unwrap();
                assert_eq!(control.value(), 0.6);
            });
        });
    }

    #[gpui::test]
    fn numeric_composition_remains_provisional_until_confirmed(cx: &mut gpui::TestAppContext) {
        let (handle, control) =
            crate::tests::open_numeric_control(cx, crate::NumericControlKind::Knob);
        let mut visual = gpui::VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let field = visual.debug_bounds("test-control-value").unwrap().center();
        visual.simulate_click(field, gpui::Modifiers::default());
        visual.update(|window, cx| {
            control.update(cx, |control, cx| {
                control.replace_and_mark_text_in_range(None, "0.5", None, window, cx);
            })
        });
        visual.simulate_keystrokes("enter");
        visual.update(|window, cx| {
            control.update(cx, |control, cx| {
                assert_eq!(control.value(), 0.0, "Enter committed provisional text");
                assert!(control.prepare_finish_edit_for_owner(cx).is_err());
                assert!(control.finish_edit(cx).is_err());
                assert!(control.is_editing());
                assert_eq!(control.marked_text_range(window, cx), Some(0..3));
                assert_eq!(control.display_text(), "0.5");
                control.replace_text_in_range(None, "0.6", window, cx);
            })
        });
        visual.simulate_keystrokes("enter");
        control.read_with(cx, |control, _| {
            assert_eq!(control.value(), 0.6);
            assert!(!control.is_editing());
        });
    }

    #[gpui::test]
    fn closing_a_selected_numeric_draft_clears_its_painted_selection(
        cx: &mut gpui::TestAppContext,
    ) {
        let (handle, control) =
            crate::tests::open_numeric_control(cx, crate::NumericControlKind::Knob);
        let mut visual = gpui::VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let field = visual.debug_bounds("test-control-value").unwrap().center();
        let tint = gpui::Background::from(gpui::rgb(selection_tint(crate::tests::STYLE)));
        let highlighted = |visual: &mut gpui::VisualTestContext| {
            visual
                .rendered_filled_quads("test-control-value")
                .iter()
                .any(|(_, fill)| *fill == tint)
        };
        for deferred in [false, true] {
            control.update(cx, |control, cx| {
                control.set_external_value(0.1234, cx).unwrap();
                control.set_deferred_text(deferred, cx);
                if deferred {
                    control
                        .set_external_display(0.1234, "Mixed dB", cx)
                        .unwrap();
                }
            });
            visual.simulate_click(field, gpui::Modifiers::default());
            visual.run_until_parked();
            assert!(highlighted(&mut visual));
            visual.simulate_keystrokes("enter");
            visual.run_until_parked();
            assert!(
                !highlighted(&mut visual),
                "closed draft is still highlighted"
            );
            control.read_with(cx, |control, _| {
                assert!(!control.is_editing());
                assert_eq!(control.value(), 0.1234);
            });
        }
    }

    #[gpui::test]
    fn line_breaks_separate_digits_and_preserve_marked_selection(cx: &mut gpui::TestAppContext) {
        let (handle, control) =
            crate::tests::open_numeric_control(cx, crate::NumericControlKind::Knob);
        let mut visual = gpui::VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let field = visual.debug_bounds("test-control-value").unwrap().center();
        visual.simulate_click(field, gpui::Modifiers::default());
        visual.update(|window, cx| {
            control.update(cx, |control, cx| {
                control.replace_text_in_range(None, "0.\r\n5", window, cx);
                assert_eq!(control.display_text(), "0.  5");
            })
        });
        visual.simulate_keystrokes("enter");
        control.read_with(cx, |control, _| {
            assert!(control.is_editing());
            assert_eq!(control.value(), 0.0);
        });
        visual.simulate_keystrokes("secondary-a");
        visual.update(|window, cx| {
            control.update(cx, |control, cx| {
                control.replace_and_mark_text_in_range(None, "🎹\r\n5", Some(4..5), window, cx);
                assert_eq!(control.display_text(), "🎹  5");
                assert_eq!(
                    control
                        .selected_text_range(false, window, cx)
                        .unwrap()
                        .range,
                    4..5
                );
                assert_eq!(control.marked_text_range(window, cx), Some(0..5));
                control.replace_text_in_range(None, &"\n".repeat(300), window, cx);
                assert_eq!(control.display_text(), "🎹  5");
                assert_eq!(control.marked_text_range(window, cx), Some(0..5));
                control.replace_text_in_range(None, "0.5", window, cx);
            })
        });
        visual.simulate_keystrokes("enter");
        assert_eq!(control.read_with(cx, |control, _| control.value()), 0.5);
    }

    fn style(accent: u32) -> ControlStyle {
        ControlStyle {
            background: 0x202020,
            surface: 0x303030,
            raised: 0x383838,
            rail: 0x282828,
            border: 0x505050,
            text: 0xe0e0e0,
            muted: 0xaaaaaa,
            accent,
            accent_text: 0x202020,
            numeric_fill: 0x31515a,
            hover_text: 0xe0e0e0,
            focus_marker: 0xaaaaaa,
            dial_rail: 0x000000,
            hover: 0x404040,
            selection: 0x3350a0,
            invalid: 0xff554c,
            font_size: 10.0,
            text_case: crate::TextCase::Preserve,
        }
    }

    #[test]
    fn numeric_text_selection_tint_tracks_the_injected_secondary_accent() {
        assert_ne!(
            selection_tint(style(0x55ddee)),
            selection_tint(style(0xee8844))
        );
        assert_ne!(selection_tint(style(0x55ddee)), style(0x303030).surface);
    }

    #[gpui::test]
    fn selecting_all_text_in_tight_inline_value_does_not_shift_origin(
        cx: &mut gpui::TestAppContext,
    ) {
        let spec = crate::NumericSpec::new(
            1.0,
            999.99,
            120.0,
            crate::NumericScale::Linear,
            2,
            None::<String>,
        )
        .unwrap();
        let config = crate::NumericControlConfig::new(
            "tight-inline",
            "bpm",
            crate::NumericControlKind::HorizontalSlider,
            spec,
            999.99,
            ControlStyle {
                font_size: 9.0,
                ..style(0x55ddee)
            },
        )
        .unwrap()
        .with_presentation(crate::NumericControlPresentation::InlineValue);
        let (handle, control) = {
            let window = cx.add_window(|_, cx| {
                let mut control = crate::NumericControl::from_config(cx, config);
                control.set_inline_value_width(42.0, cx).unwrap();
                control
            });
            (*window, window.root(cx).unwrap())
        };
        let mut visual = gpui::VisualTestContext::from_window(handle, cx);
        visual.run_until_parked();
        let field = visual.debug_bounds("tight-inline-value").unwrap();
        assert_eq!(field.size.width, gpui::px(40.0));
        visual.simulate_click(field.center(), gpui::Modifiers::default());
        visual.run_until_parked();
        control.read_with(cx, |control, _| {
            assert!(control.is_editing());
            assert_eq!(control.display_text(), "999.99");
            let bounds = control.last_bounds.expect("painted numeric bounds");
            let line = control.last_layout.as_ref().expect("shaped numeric line");
            if line.width <= bounds.size.width {
                assert_eq!(
                    control.last_origin_x,
                    Some(bounds.left()),
                    "selecting full text that fits must not shift left for an unrendered block caret"
                );
            }
        });
    }
}
