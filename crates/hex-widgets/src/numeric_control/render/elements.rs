//! Pointer gesture capture element, value fields, and filled slider presentation.
use super::*;

pub(super) struct GestureCaptureElement {
    pub(super) entity: Entity<NumericControl>,
}

impl IntoElement for GestureCaptureElement {
    type Element = Self;

    fn into_element(self) -> Self {
        self
    }
}

impl Element for GestureCaptureElement {
    type RequestLayoutState = ();
    type PrepaintState = ();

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
    ) -> (LayoutId, Self::RequestLayoutState) {
        // Capture installs window listeners only; it must never enter flex flow
        // or add a gap/shrink the dial while a pointer is held.
        let mut style = Style {
            position: gpui::Position::Absolute,
            ..Style::default()
        };
        style.size.width = px(0.0).into();
        style.size.height = px(0.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Window,
        _: &mut App,
    ) -> Self::PrepaintState {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&gpui::InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut Self::RequestLayoutState,
        _: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let control = self.entity.read(cx);
        let hidden = control.press.is_some_and(|press| {
            press.dragging && matches!(press.target, PressTarget::Value | PressTarget::Fader)
        }) && window.is_window_active();
        let cursor =
            if hidden {
                CursorStyle::Hidden
            } else if control.press.is_some_and(|press| {
                matches!(press.target, PressTarget::Control | PressTarget::Fader)
            }) || control.pending_busy_press.is_some_and(|press| {
                matches!(press.target, PressTarget::Control | PressTarget::Fader)
            }) {
                CursorStyle::PointingHand
            } else {
                CursorStyle::Arrow
            };
        window.renew_pointer_capture(self.entity.entity_id(), cursor);
    }
}

pub(super) fn value_field(
    id: SharedString,
    child: NumericTextElement,
    invalid: bool,
    editing: bool,
    enabled: bool,
    style: ControlStyle,
    on_down: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    value_field_sized(
        id,
        child,
        ValueFieldPresentation {
            invalid,
            editing,
            enabled,
            style,
            width: px(46.0),
            height: px(18.0),
        },
        on_down,
    )
}

#[derive(Clone, Copy)]
pub(in super::super) struct ValueFieldPresentation {
    pub(in super::super) invalid: bool,
    pub(in super::super) editing: bool,
    pub(in super::super) enabled: bool,
    pub(in super::super) style: ControlStyle,
    pub(in super::super) width: Pixels,
    pub(in super::super) height: Pixels,
}

pub(in super::super) fn value_field_sized(
    id: SharedString,
    child: NumericTextElement,
    presentation: ValueFieldPresentation,
    on_down: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    let ValueFieldPresentation {
        invalid,
        editing,
        enabled,
        style,
        width,
        height,
    } = presentation;
    let value_id = id.clone();
    div()
        .id((id, 0x7012_usize))
        .debug_selector(move || format!("{value_id}-value"))
        .flex()
        .w(width)
        .h(height)
        .overflow_hidden()
        .rounded(px(crate::CONTROL_CORNER_RADIUS))
        .px(px(2.0))
        .items_center()
        .justify_center()
        .border_1()
        .border_color(if invalid {
            rgb(style.invalid)
        } else {
            gpui::rgba(0)
        })
        .when(editing || invalid, |field| field.bg(rgb(style.background)))
        .text_size(px(style.font_size))
        .text_color(rgb(if enabled { style.text } else { style.muted }))
        .cursor(CursorStyle::Arrow)
        .on_mouse_down(MouseButton::Left, on_down)
        .child(child)
}

/// Horizontal filled field; vertical controls use their separate fader geometry.
pub(super) struct SliderPresentation {
    pub(super) value: f32,
    pub(super) bipolar: bool,
    pub(super) center_mark: bool,
    pub(super) field: ValueFieldPresentation,
}

pub(super) fn filled_slider(
    id: SharedString,
    text: NumericTextElement,
    presentation: SliderPresentation,
    on_down: impl Fn(&MouseDownEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let SliderPresentation {
        value,
        bipolar,
        center_mark,
        field,
    } = presentation;
    let origin = if bipolar { 0.5 } else { 0.0 };
    let fill_id = id.clone();
    let center_id = id.clone();
    let slider_id = id.clone();
    let fill = div()
        .debug_selector(move || format!("{fill_id}-bar-fill"))
        .absolute()
        .left(relative(value.min(origin)))
        .w(relative((value - origin).abs()))
        .h_full()
        .bg(rgb(if field.enabled {
            field.style.numeric_fill
        } else {
            field.style.muted
        }))
        .when(!field.enabled, |fill| fill.opacity(0.35));
    div()
        .debug_selector(move || format!("{slider_id}-slider"))
        .relative()
        .flex()
        .flex_1()
        .min_w(px(46.0))
        // Keep the surrounding row's hit area while thinning the painted field.
        .h(px(14.0))
        .overflow_hidden()
        .bg(rgb(field.style.rail))
        .child(fill)
        .when(bipolar && center_mark, |bar| {
            bar.child(
                div()
                    .debug_selector(move || format!("{center_id}-bar-center"))
                    .absolute()
                    .left(relative(0.5))
                    .w(px(1.0))
                    .h_full()
                    .bg(rgb(field.style.muted))
                    .opacity(0.6),
            )
        })
        .child(
            value_field_sized(id, text, field, on_down)
                .relative()
                .w_full()
                .h_full(),
        )
        // Paint the frame over the field without shrinking its editable hit area.
        .child(
            div()
                .absolute()
                .inset_0()
                .border_1()
                .border_color(rgb(if field.invalid {
                    field.style.invalid
                } else {
                    field.style.border
                })),
        )
}
