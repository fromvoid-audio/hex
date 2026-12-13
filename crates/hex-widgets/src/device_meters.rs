//! Device level displays; all signal readings and tooltip text come from the host.
//! The inter-device stereo peak meter is display-only: it owns no pointer, focus
//! or keyboard behavior and never edits a value. Clicks fall through to the host.
use crate::ControlStyle;
use gpui::{
    App, Context, Div, Entity, IntoElement, Render, RenderOnce, SharedString, Window, div,
    prelude::*, px, relative, rgb,
};

/// Input-level evidence drawn inside a meter fader's rail.
#[derive(Clone, Copy, Default, PartialEq)]
pub struct DeviceMeterReadout {
    /// Linear sample amplitude.
    pub level: f32,
    pub signal: u32,
    pub clipping: u32,
    pub target: Option<crate::MeterTargetSpec>,
}

/// Width of each channel bar in the inter-device stereo meter.
pub const STEREO_PEAK_BAR_WIDTH: f32 = 3.0;
/// Gap between the left and right channel bars.
pub const STEREO_PEAK_BAR_GAP: f32 = 1.0;

/// One left/right reading for [`stereo_peak_meter`]. Levels and held peaks are
/// linear sample amplitudes; colors are caller/theme owned.
#[derive(Clone, PartialEq)]
pub struct StereoPeakMeter {
    pub levels: [f32; 2],
    pub held: [f32; 2],
    pub tooltip: SharedString,
    pub colors: crate::MeterColors,
    pub target: Option<crate::MeterTargetSpec>,
}

/// Two thin vertical bars, left then right, each with a held-peak line. The
/// scale spans -60 to 0 dBFS; amplitudes above unity draw in the clipping color.
/// Tooltip text stays live across repaints while hovered without recreating the
/// tooltip view.
/// Selectors: `{id}`, `{id}-left`/`{id}-right`, `{id}-tooltip`, plus `-fill` and
/// `-peak` suffixes.
pub fn stereo_peak_meter(
    id: SharedString,
    meter: StereoPeakMeter,
    style: ControlStyle,
) -> impl IntoElement {
    stereo_peak_meter_with_inspector(id, meter, style, None)
}

/// Attach a host-owned read-only display below the live peak readout.
pub fn stereo_peak_meter_with_inspector(
    id: SharedString,
    meter: StereoPeakMeter,
    style: ControlStyle,
    inspector: Option<gpui::AnyView>,
) -> impl IntoElement {
    StereoPeakMeterElement {
        id,
        meter,
        style,
        inspector,
    }
}

#[derive(IntoElement)]
struct StereoPeakMeterElement {
    inspector: Option<gpui::AnyView>,
    id: SharedString,
    meter: StereoPeakMeter,
    style: ControlStyle,
}

impl RenderOnce for StereoPeakMeterElement {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let tooltip_state = window.use_keyed_state((self.id.clone(), 0x7001_usize), cx, |_, _| {
            MeterTooltipState {
                inspector: None,
                text: self.meter.tooltip.clone(),
                style: self.style,
            }
        });
        tooltip_state.update(cx, |state, _| {
            state.inspector = self.inspector;
            state.text = self.meter.tooltip.clone();
            state.style = self.style;
        });
        let selector_id = self.id.clone();
        let tooltip_id = self.id.clone();
        let mut bars = div()
            .debug_selector(move || selector_id.to_string())
            .flex()
            .gap(px(STEREO_PEAK_BAR_GAP))
            .h_full();
        for (side, (level, held)) in ["left", "right"]
            .into_iter()
            .zip(self.meter.levels.into_iter().zip(self.meter.held))
        {
            bars = bars.child(channel_bar(
                self.id.clone(),
                side,
                level,
                held,
                self.meter.colors,
                self.meter.target,
                self.style,
            ));
        }
        div()
            .id(self.id)
            .h_full()
            .flex_shrink_0()
            .child(bars)
            .tooltip(move |_, cx| {
                let state = tooltip_state.clone();
                let id = tooltip_id.clone();
                cx.new(|_| MeterTooltip { state, id }).into()
            })
    }
}

fn channel_bar(
    id: SharedString,
    side: &'static str,
    level: f32,
    held: f32,
    colors: crate::MeterColors,
    target: Option<crate::MeterTargetSpec>,
    style: ControlStyle,
) -> Div {
    let peak_id = id.clone();
    let held_above = held.is_finite() && held > 1.0;
    let resolved_target = target.and_then(|spec| spec.resolve_60db_amplitude(level));
    crate::level_meter::signal_meter_side_with_target(
        id,
        side,
        crate::MeterLevel::fraction_from_amplitude(level),
        crate::LevelMeterStyle {
            background: style.rail,
            fill: colors.color(crate::MeterLevel::from_amplitude(level, false)),
            above: colors.clipping,
        },
        resolved_target,
    )
    .w(px(STEREO_PEAK_BAR_WIDTH))
    .h_full()
    .when(held.is_finite() && held > 0.0, |bar| {
        let top = 1.0 - crate::MeterLevel::fraction_from_amplitude(held);
        let held_color = match crate::MeterLevel::from_amplitude(held, held_above) {
            crate::MeterLevel::Normal => {
                if let Some(spec) = target.filter(|spec| spec.intersects_amplitude(held)) {
                    spec.colors.hit
                } else {
                    style.text
                }
            }
            level => colors.color(level),
        };
        bar.child(
            div()
                .debug_selector(move || format!("{peak_id}-{side}-peak"))
                .absolute()
                .top(relative(top))
                .mt(px(-top))
                .w_full()
                .h(px(1.0))
                .bg(rgb(held_color)),
        )
    })
}

struct MeterTooltipState {
    inspector: Option<gpui::AnyView>,
    text: SharedString,
    style: ControlStyle,
}

struct MeterTooltip {
    state: Entity<MeterTooltipState>,
    id: SharedString,
}

impl Render for MeterTooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.read(cx);
        let id = self.id.clone();
        div()
            .debug_selector(move || format!("{id}-tooltip"))
            .px(px(6.0))
            .py(px(4.0))
            .bg(rgb(state.style.raised))
            .text_color(rgb(state.style.text))
            .text_size(px(10.0))
            .flex()
            .flex_col()
            .gap(px(3.0))
            .child(state.text.clone())
            .children(state.inspector.clone())
    }
}
