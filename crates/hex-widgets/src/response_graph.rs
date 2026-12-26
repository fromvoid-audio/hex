//! Bounded response graph with reusable node hit targets and pointer capture.
use crate::ControlStyle;
use crate::focus_marker::corner_markers;
use crate::marquee::{Marquee, MarqueeMode};
use crate::spectrum_painter::{self, Layer as SpectrumLayer, Pass as SpectrumPass};
use gpui::{
    App, Bounds, Context, CursorStyle, Element, ElementId, Entity, EventEmitter, FocusHandle,
    Focusable, GlobalElementId, LayoutId, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, PathBuilder, Pixels, Point, SharedString, Style, Subscription, Window, canvas,
    div, point, prelude::*, px, quad, rgb, size,
};

gpui::actions!(hex_response_graph, [RemoveNode, CancelPointer]);

/// Install opt-in graph deletion and held-pointer Escape bindings.
pub fn bind_response_graph_keys(cx: &mut App) {
    cx.bind_keys([
        gpui::KeyBinding::new("backspace", RemoveNode, Some("hex_response_graph_remove")),
        gpui::KeyBinding::new(
            "x",
            RemoveNode,
            Some("hex_response_graph_remove && !hex_text_editing && !hex_text_input"),
        ),
        gpui::KeyBinding::new("escape", CancelPointer, Some("hex_response_graph")),
    ]);
}

mod axes;
mod creation_hint;
mod curve_creation;
mod input;
mod model;
mod paint;
mod scroll;
mod spectrum_grab;
mod state;

pub use axes::ResponseGraphAxes;
pub use creation_hint::ResponseGraphCreationHint;
pub use model::{
    ResponseGraphAnalyzerStyle, ResponseGraphAxisConstraint, ResponseGraphCreationTrigger,
    ResponseGraphEvent, ResponseGraphLive, ResponseGraphLiveNode, ResponseGraphMarqueeEvent,
    ResponseGraphMarqueePhase, ResponseGraphModel, ResponseGraphNode, ResponseGraphNodePolicy,
    ResponseGraphPhase, ResponseGraphReference,
};
pub use scroll::{ResponseGraphScrollEvent, ResponseGraphScrollPhase};
pub use spectrum_grab::ResponseGraphSpectrumLabelFormatter;

#[cfg(test)]
use input::{
    cycle_node, drag_position, drag_threshold_crossed, point_inside_graph, pointer_end_phases,
};
use model::{
    CachedStaticPaths, Drag, MAX_CURVE_POINTS, MAX_NODES, MarqueePress, MarqueeStart, NODE_RADIUS,
    PLOT_INSET, Press, StaticPathCacheKey, valid_curve, valid_optional_analyzer,
    validate_node_policies,
};
#[cfg(test)]
use paint::circular_node_quad;

/// Compact DSP-independent graph. The owner maps normalized graph points to
/// domain values and sends the emitted drag phases through its normal edit API.
/// Held node/creation input uses the shared Window pointer lease; wheel intent
/// remains an independent stream. No canonical acknowledgement extends capture.
pub struct ResponseGraph {
    id: SharedString,
    model: ResponseGraphModel,
    live: Option<ResponseGraphLive>,
    /// Nodes to ring, sorted, and the ring color.
    highlights: (Vec<u32>, u32),
    node_policies: Option<Vec<ResponseGraphNodePolicy>>,
    references: std::sync::Arc<[ResponseGraphReference]>,
    style: ControlStyle,
    analyzer_style: Option<ResponseGraphAnalyzerStyle>,
    listening_ranges: Vec<[f32; 2]>,
    center_fill: bool,
    axes: Option<ResponseGraphAxes>,
    axis_label_widths: Option<(gpui::Font, Vec<f32>)>,
    #[cfg(test)]
    axis_label_shapes: usize,
    curve_epoch: u64,
    static_paths: Option<std::rc::Rc<CachedStaticPaths>>,
    #[cfg(test)]
    static_path_builds: usize,
    bounds: Option<Bounds<Pixels>>,
    drag: Option<Drag>,
    press: Option<Press>,
    relative_command_y_nodes: Vec<u32>,
    editable: bool,
    creation_enabled: bool,
    creation_drag_enabled: bool,
    marquee_start: MarqueeStart,
    marquee: Option<MarqueePress>,
    creation_hint_resolver:
        Option<fn([f32; 2], ResponseGraphCreationTrigger) -> ResponseGraphCreationHint>,
    creation_hover: Option<creation_hint::Hover>,
    curve_creation_enabled: bool,
    curve_hover_pointer: Option<Point<Pixels>>,
    curve_hover: Option<[f32; 2]>,
    spectrum_grab: spectrum_grab::SpectrumGrab,
    circular_nodes: bool,
    node_hover_pointer: Option<Point<Pixels>>,
    hovered_node: Option<u32>,
    creation_hint_was_focused: bool,
    tab_navigation: bool,
    backspace_removal: bool,
    focus: FocusHandle,
    focus_blur: Option<Subscription>,
    scroll: scroll::State,
}

impl EventEmitter<ResponseGraphEvent> for ResponseGraph {}
impl EventEmitter<ResponseGraphMarqueeEvent> for ResponseGraph {}

impl Focusable for ResponseGraph {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

#[cfg(test)]
mod capture_tests;
#[cfg(test)]
mod marquee_tests;
#[cfg(test)]
mod node_appearance_tests;
#[cfg(test)]
mod node_policy_tests;
#[cfg(test)]
mod reference_tests;
#[cfg(test)]
mod tests;
