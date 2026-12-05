//! Browser composition and transient visual review state. Tag storage stays outside the UI.
use super::*;

mod preview;
mod sidebar;
mod sidebar_places;
mod state;
mod tags;
mod widgets;

pub(super) use state::{
    BrowserLayout, CollectionItem, MAX_EDITABLE_COLLECTIONS, available_collection_devices,
    collection_device_key,
};
use state::{
    ICONS, PICKER_BORDER_WIDTH, PICKER_CONTROL_SIZE, PICKER_MIN_WIDTH, PICKER_RESIZE_WIDTH,
    PICKER_ROW_HEIGHT, SECTIONS, TAG_GROUPS,
};
use widgets::{
    browser_caption, browser_divider, browser_heading, browser_vector_icon,
    browser_vector_icon_colored, picker_group_heading, picker_heading, picker_icon, picker_ink,
    picker_label, picker_row,
};
pub(super) use widgets::{
    browser_label_tooltip, crevice_resize_divider_line, resize_divider_line, result_label,
    result_row, selection_ink,
};

pub(super) fn collection_summary(name: &str, available: usize, missing: usize) -> String {
    let noun = if available == 1 { "item" } else { "items" };
    if missing == 0 {
        format!("{name} · {available} {noun}")
    } else {
        format!("{name} · {available} {noun} · {missing} missing")
    }
}
