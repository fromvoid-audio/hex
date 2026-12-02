//! Local owners for workspace primitives and the actual shared menu/meter
//! compositions. No EditorView, canonical commands or audio/file service exists.
use gpui::{
    Context, Div, Entity, FocusHandle, Focusable, Render, Subscription, Window, div, prelude::*,
    px, rgb,
};
use hex_ui_kit::{
    context_menu::{self, MenuItem, PopupMenu},
    output_meter::{self, MeterInput},
    theme,
};
use hex_widgets::*;
use std::{cell::Cell, rc::Rc};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum MeterChannels {
    Mono,
    Stereo,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum RoundActionKind {
    Label,
    Icon,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Kind {
    Text(TextInputKind),
    Menu(bool),
    OutputMeter,
    LevelMeter,
    MeterIndicator(MeterChannels),
    RoundAction(RoundActionKind),
    Splitter(SplitterAxis),
    Button(&'static str),
    ScrollingList,
    TimeMarkers,
}
pub(super) struct Prepared {
    kind: Kind,
    prefix: String,
    numbers: [NumericControlConfig; 2],
    selector: SelectorConfig,
    text: TextInputConfig,
}
pub(super) struct Workspace {
    kind: Kind,
    prefix: String,
    numbers: [Entity<NumericControl>; 2],
    selector: Entity<Selector>,
    text: Entity<TextInput>,
    focus: FocusHandle,
    accessibility_lifetime: gpui::AccessibilityLifetime,
    menu: Option<PopupMenu<usize>>,
    menu_anchor: Rc<Cell<Option<gpui::Point<gpui::Pixels>>>>,
    enabled: bool,
    active: bool,
    count: u64,
    splitter: Option<SplitterGesture>,
    splitter_original: f32,
    splitter_extent: f32,
    scroll: gpui::ScrollHandle,
    status: String,
    _subscriptions: Vec<Subscription>,
}

#[path = "workspace/controls.rs"]
mod controls;
#[path = "workspace/lifecycle.rs"]
mod lifecycle;
#[path = "workspace/render.rs"]
mod render;
#[cfg(all(test, feature = "ui-test-support"))]
#[path = "workspace/tests.rs"]
mod tests;

use render::LocalTooltip;
