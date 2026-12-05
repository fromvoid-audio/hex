//! Disposable owners for widget events. All edits stop at this view's local values.
#[path = "rectangle_demo.rs"]
mod rectangle_demo;
#[path = "response_demo.rs"]
mod response_demo;
#[path = "waveform_demo.rs"]
mod waveform_demo;

#[path = "sample/lifecycle.rs"]
mod lifecycle;
#[path = "sample/prepare.rs"]
mod prepare;
#[path = "sample/render.rs"]
mod render;
#[cfg(all(test, feature = "ui-test-support"))]
#[path = "sample/tests.rs"]
mod tests;

use super::catalog::{Demo, Item};
use super::workspace::{self, Workspace};
use gpui::{Entity, Subscription};
use hex_widgets::*;
use rectangle_demo::RectangleDemo;
use response_demo::ResponseDemo;
use std::{cell::RefCell, rc::Rc};

pub(super) struct Prepared {
    item: Item,
    prefix: String,
    numbers: Vec<NumericControlConfig>,
    toggle: ToggleConfig,
    selector: SelectorConfig,
    picker: ColorPickerConfig,
    workspace: Option<workspace::Prepared>,
}

pub(super) struct Sample {
    pub item: Item,
    prefix: String,
    numbers: Vec<Entity<NumericControl>>,
    toggle: Entity<Toggle>,
    selector: Entity<Selector>,
    graph: Entity<ResponseGraph>,
    response: ResponseDemo,
    rectangle: Entity<RectangleDemo>,
    waveform_cache: Rc<RefCell<waveform_demo::Cache>>,
    bars: Entity<BarEditor>,
    values: [f32; 64],
    bars_before: Option<[f32; 64]>,
    picker: Entity<ColorPicker>,
    _subscriptions: Vec<Subscription>,
    paint_subscriptions: Vec<Subscription>,
    style: ControlStyle,
    pub enabled: bool,
    pub status: String,
    pub narrow: bool,
    actions: u32,
    workspace: Option<Entity<Workspace>>,
}
