//! Browser sidebar/tag layout state, resize math, and preferences mapping.
use super::*;

pub(super) const SECTIONS: [(BrowserSection, &str); 5] = [
    (BrowserSection::Samples, "samples"),
    (BrowserSection::Instruments, "devices"),
    (BrowserSection::Projects, "projects"),
    (BrowserSection::All, "all"),
    (BrowserSection::Plugins, "vst3"),
];
const SECTION_PREFS: [hex_preferences::BrowserSidebarSection; 5] = [
    hex_preferences::BrowserSidebarSection::Samples,
    hex_preferences::BrowserSidebarSection::Devices,
    hex_preferences::BrowserSidebarSection::Projects,
    hex_preferences::BrowserSidebarSection::All,
    hex_preferences::BrowserSidebarSection::Plugins,
];
pub(super) const DEFAULT_SECTION_ORDER: [usize; 5] = [3, 0, 1, 2, 4];
pub(super) const DEFAULT_SECTION_ICONS: [usize; 5] = [0, 1, 2, 6, 3];

fn collection_device_prefix(class: hex_engine::NativeDeviceClass) -> &'static str {
    match class {
        hex_engine::NativeDeviceClass::MidiProcessor => "midi",
        hex_engine::NativeDeviceClass::Instrument => "instrument",
        hex_engine::NativeDeviceClass::Effect => "effect",
    }
}

pub(in crate::editor::browser) fn collection_device_key(
    class: hex_engine::NativeDeviceClass,
    type_id: hex_lattice_contract::DeviceTypeId,
) -> Option<String> {
    let prefix = collection_device_prefix(class);
    let raw = type_id.as_str().ok()?;
    Some(format!("{prefix}:{raw}"))
}

pub(in crate::editor::browser) fn available_collection_devices(
    keys: &[String],
    catalog: &[(
        hex_engine::NativeDeviceClass,
        hex_engine::NativeDeviceCatalogEntry,
    )],
) -> usize {
    keys.iter()
        .filter_map(|key| key.split_once(':'))
        .filter(|&(prefix, id)| {
            catalog.iter().any(|(class, entry)| {
                collection_device_prefix(*class) == prefix
                    && entry.type_id.as_str().ok() == Some(id)
            })
        })
        .count()
}

pub(in crate::editor::browser) const MAX_EDITABLE_COLLECTIONS: usize = 8;

const PRESET_COLLECTION_SLOTS: [hex_project::ElementColor; MAX_EDITABLE_COLLECTIONS] = [
    hex_project::ElementColor::Red,
    hex_project::ElementColor::Orange,
    hex_project::ElementColor::Amber,
    hex_project::ElementColor::Green,
    hex_project::ElementColor::Cyan,
    hex_project::ElementColor::Blue,
    hex_project::ElementColor::Violet,
    hex_project::ElementColor::Rose,
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::editor::browser) struct CollectionItem {
    pub(in crate::editor::browser) name: Arc<str>,
    pub(in crate::editor::browser) color: hex_project::ElementColor,
    pub(in crate::editor::browser) enabled: bool,
    pub(in crate::editor::browser) devices: Vec<String>,
    pub(in crate::editor::browser) plugins: Arc<Vec<hex_preferences::BrowserCollectionPlugin>>,
}

impl CollectionItem {
    pub(in crate::editor::browser) fn target(&self, index: usize) -> CollectionTarget {
        CollectionTarget {
            index,
            name: self.name.clone(),
        }
    }
}

fn default_collections() -> Vec<CollectionItem> {
    vec![
        CollectionItem {
            name: "favorites".into(),
            color: hex_project::ElementColor::Red,
            enabled: true,
            devices: Vec::new(),
            plugins: Arc::default(),
        },
        CollectionItem {
            name: "inspiration".into(),
            color: hex_project::ElementColor::Cyan,
            enabled: true,
            devices: Vec::new(),
            plugins: Arc::default(),
        },
        CollectionItem {
            name: "recent finds".into(),
            color: hex_project::ElementColor::Rose,
            enabled: true,
            devices: Vec::new(),
            plugins: Arc::default(),
        },
    ]
}

fn element_color_name(color: hex_project::ElementColor) -> &'static str {
    match color {
        hex_project::ElementColor::Gray => "gray",
        hex_project::ElementColor::Red => "red",
        hex_project::ElementColor::Orange => "orange",
        hex_project::ElementColor::Amber => "amber",
        hex_project::ElementColor::Olive => "olive",
        hex_project::ElementColor::Green => "green",
        hex_project::ElementColor::Cyan => "cyan",
        hex_project::ElementColor::Blue => "blue",
        hex_project::ElementColor::Violet => "violet",
        hex_project::ElementColor::Rose => "rose",
    }
}

fn element_color_from_name(name: &str) -> hex_project::ElementColor {
    match name {
        "gray" => hex_project::ElementColor::Gray,
        "red" => hex_project::ElementColor::Red,
        "orange" => hex_project::ElementColor::Orange,
        "amber" => hex_project::ElementColor::Amber,
        "olive" => hex_project::ElementColor::Olive,
        "green" => hex_project::ElementColor::Green,
        "cyan" => hex_project::ElementColor::Cyan,
        "blue" => hex_project::ElementColor::Blue,
        "violet" => hex_project::ElementColor::Violet,
        "rose" => hex_project::ElementColor::Rose,
        _ => hex_project::ElementColor::Gray,
    }
}
// Retain the 22px control-column width plus the sidebar's one-pixel border.
// Compact row height is independent of that existing resize minimum.
pub(super) const PICKER_CONTROL_SIZE: f32 = 22.0;
pub(super) const PICKER_ROW_HEIGHT: f32 = 18.0;
pub(super) const PICKER_BORDER_WIDTH: f32 = 1.0;
pub(super) const PICKER_MIN_WIDTH: f32 = PICKER_CONTROL_SIZE + PICKER_BORDER_WIDTH;
pub(super) const PICKER_RESIZE_WIDTH: f32 = 4.0;
// Capture within one divider width; an extra divider width of intentional
// expansion releases the current gesture, avoiding threshold chatter.
fn picker_resize_width(raw: f32, maximum: f32, locked: bool) -> (f32, bool) {
    let width = raw.clamp(PICKER_MIN_WIDTH, maximum);
    let band = PICKER_RESIZE_WIDTH * if locked { 2.0 } else { 1.0 };
    let locked = width <= PICKER_MIN_WIDTH + band;
    (if locked { PICKER_MIN_WIDTH } else { width }, locked)
}

pub(super) const ICONS: [&str; 7] = [
    "icons/browser-place/samples.svg",
    "icons/browser-place/devices.svg",
    "icons/browser-place/projects.svg",
    "icons/browser-place/collection.svg",
    "icons/browser-place/waveform.svg",
    "icons/browser-place/folder.svg",
    "icons/browser-place/search.svg",
];
pub(super) const TAG_GROUPS: [(&str, &[&str]); 6] = [
    ("content", &["audio clip", "midi clip", "preset", "sample"]),
    ("type", &["loop", "one shot", "impulse response"]),
    ("sounds", &["bass", "keys", "lead", "pad", "texture"]),
    ("drums", &["kick", "snare", "clap", "hat", "percussion"]),
    ("character", &["acoustic", "analog", "bright", "dark"]),
    ("devices", &["instrument", "audio effect", "midi effect"]),
];

pub(super) const MINI_TAGS_DEFAULT_HEIGHT: f32 = 26.0;
pub(super) const MINI_TAGS_MAX_HEIGHT: f32 = 140.0;

pub(in crate::editor::browser) struct BrowserLayout {
    pub(super) sidebar_width: f32,
    pub(in crate::editor::browser) sidebar_width_customized: bool,
    pub(in crate::editor::browser) sidebar_drag: Option<(f32, f32, bool)>,
    pub(in crate::editor::browser) mini_tags_height: f32,
    pub(in crate::editor::browser) mini_tags_drag: Option<(f32, f32)>,
    pub(super) tags_visible: bool,
    pub(in crate::editor::browser) tags_visible_customized: bool,
    pub(super) editor_visible: bool,
    pub(super) settings_visible: bool,
    pub(super) group_open: [bool; samples::TAG_GROUP_COUNT],
    pub(super) metadata_filters_open: bool,
    pub(super) editor_group_open: [bool; 6],
    pub(in crate::editor::browser) mini_tag_input:
        Option<(Vec<BrowserTagTarget>, gpui::Entity<TextInput>)>,
    pub(super) mini_tag_error: Option<String>,
    pub(in crate::editor::browser) tag_create_input:
        Option<(Option<String>, gpui::Entity<TextInput>)>,
    pub(in crate::editor::browser) tag_rename_input: Option<(String, gpui::Entity<TextInput>)>,
    pub(in crate::editor::browser) tag_reparent_source: Option<String>,
    pub(in crate::editor::browser) tag_merge_source: Option<String>,
    pub(in crate::editor::browser) collection_add_input: Option<gpui::Entity<TextInput>>,
    pub(in crate::editor::browser) collection_rename_input:
        Option<(Arc<str>, gpui::Entity<TextInput>)>,
    pub(in crate::editor::browser) collections_editing: bool,
    pub(super) collections_heading_hovered: bool,
    pub(super) visible: [bool; 5],
    pub(super) icons: [usize; 5],
    pub(super) section_icon_ids: [Option<String>; 5],
    pub(super) section_order: [usize; 5],
    pub(in crate::editor::browser) collections: Vec<CollectionItem>,
}

impl Default for BrowserLayout {
    fn default() -> Self {
        Self {
            sidebar_width: 124.0,
            sidebar_width_customized: false,
            sidebar_drag: None,
            mini_tags_height: MINI_TAGS_DEFAULT_HEIGHT,
            mini_tags_drag: None,
            tags_visible: true,
            tags_visible_customized: false,
            editor_visible: false,
            settings_visible: false,
            group_open: [true, true, false, false, false, false, true],
            metadata_filters_open: false,
            editor_group_open: [true; 6],
            mini_tag_input: None,
            mini_tag_error: None,
            tag_create_input: None,
            tag_rename_input: None,
            tag_reparent_source: None,
            tag_merge_source: None,
            collection_add_input: None,
            collection_rename_input: None,
            collections_editing: false,
            collections_heading_hovered: false,
            visible: [true; 5],
            icons: DEFAULT_SECTION_ICONS,
            section_icon_ids: Default::default(),
            section_order: DEFAULT_SECTION_ORDER,
            collections: default_collections(),
        }
    }
}

impl BrowserLayout {
    pub(in crate::editor::browser) fn begin_mini_tags_resize(&mut self, y: f32, initial: f32) {
        self.mini_tags_drag = Some((y, initial));
    }

    pub(in crate::editor::browser) fn update_mini_tags_resize(
        &mut self,
        y: f32,
        window_height: f32,
    ) {
        if let Some((start_y, initial)) = self.mini_tags_drag {
            let max_height = if window_height.is_finite() && window_height > 260.0 {
                MINI_TAGS_MAX_HEIGHT.min(window_height * 0.35)
            } else {
                MINI_TAGS_MAX_HEIGHT
            }
            .max(MINI_TAGS_DEFAULT_HEIGHT);
            // Dragging upward (smaller y) grows the mini tag strip upward into results.
            let next = (initial + (start_y - y)).clamp(MINI_TAGS_DEFAULT_HEIGHT, max_height);
            self.mini_tags_height = next;
        }
    }

    pub(in crate::editor::browser) fn begin_sidebar_resize(&mut self, x: f32, initial: f32) {
        self.sidebar_drag = Some((x, initial, initial == PICKER_MIN_WIDTH));
    }
    pub(in crate::editor::browser) fn update_sidebar_resize(&mut self, x: f32, width: f32) {
        if let Some((start, initial, locked)) = self.sidebar_drag {
            let (next, locked) = picker_resize_width(
                initial + x - start,
                (width - 124.0).max(PICKER_MIN_WIDTH),
                locked,
            );
            self.sidebar_width = next;
            self.sidebar_drag = Some((start, initial, locked));
        }
    }
    pub(in crate::editor::browser) fn history_source_available(
        &self,
        source: &BrowserSection,
    ) -> bool {
        if let BrowserSection::Collection(index) = source {
            return self
                .collections
                .get(*index)
                .is_some_and(|item| item.enabled);
        }
        SECTIONS
            .iter()
            .position(|(section, _)| section == source)
            .is_none_or(|index| self.visible[index])
    }

    /// Returns unchecked preset color slots filling up to `MAX_EDITABLE_COLLECTIONS`
    /// while in collection edit mode, picking unused colors and non-colliding names first.
    pub(in crate::editor::browser) fn available_preset_collection_slots(
        &self,
    ) -> Vec<(String, hex_project::ElementColor)> {
        let remaining = MAX_EDITABLE_COLLECTIONS.saturating_sub(self.collections.len());
        if remaining == 0 {
            return Vec::new();
        }
        let mut used_names: std::collections::HashSet<String> = self
            .collections
            .iter()
            .map(|item| item.name.to_string())
            .collect();
        let mut slots = Vec::with_capacity(remaining);
        let unused_colors = PRESET_COLLECTION_SLOTS
            .into_iter()
            .filter(|color| !self.collections.iter().any(|item| item.color == *color));
        let fallback_colors = PRESET_COLLECTION_SLOTS
            .into_iter()
            .filter(|color| self.collections.iter().any(|item| item.color == *color));
        for color in unused_colors.chain(fallback_colors) {
            if slots.len() >= remaining {
                break;
            }
            let base = element_color_name(color);
            let name = if !used_names.contains(base) {
                base.to_owned()
            } else {
                let mut suffix = 2_usize;
                loop {
                    let candidate = format!("{base} {suffix}");
                    if !used_names.contains(&candidate) {
                        break candidate;
                    }
                    suffix += 1;
                }
            };
            used_names.insert(name.clone());
            slots.push((name, color));
        }
        slots
    }

    pub(in crate::editor::browser) fn samples_visible(&self) -> bool {
        self.visible[0]
    }
    pub(in crate::editor::browser) fn set_samples_visible(&mut self, visible: bool) {
        self.visible[0] = visible;
    }
    pub(in crate::editor::browser) fn can_hide_section(&self, index: usize) -> bool {
        index < self.visible.len()
            && (!self.visible[index] || self.visible.iter().filter(|v| **v).count() > 1)
    }
    pub(in crate::editor::browser) fn first_visible_section(&self) -> BrowserSection {
        for index in self.section_order {
            if self.visible[index] {
                return SECTIONS[index].0.clone();
            }
        }
        BrowserSection::All
    }
    pub(in crate::editor::browser) fn collection_name_index(
        &self,
        name: &Arc<str>,
    ) -> Option<usize> {
        self.collections
            .iter()
            .position(|item| Arc::ptr_eq(&item.name, name))
    }

    pub(in crate::editor::browser) fn collection_at_target(
        &self,
        target: &CollectionTarget,
    ) -> Option<&CollectionItem> {
        self.collections
            .get(target.index)
            .filter(|item| Arc::ptr_eq(&item.name, &target.name))
    }

    pub(in crate::editor::browser) fn collection_name(&self, index: usize) -> Option<&str> {
        self.collections.get(index).map(|item| item.name.as_ref())
    }

    pub(super) fn collection_row_active(&self, target: &CollectionTarget) -> bool {
        !self.collections_editing
            && self
                .collection_at_target(target)
                .is_some_and(|item| item.enabled)
    }
    pub(in crate::editor::browser) fn section_icon_id(&self, index: usize) -> Option<&str> {
        self.section_icon_ids.get(index)?.as_deref()
    }
    pub(in crate::editor::browser) fn section_icon_path(&self, index: usize) -> &'static str {
        if let Some(id) = self.section_icon_id(index) {
            place_icons::path_for_id(id).unwrap_or(ICONS[5])
        } else {
            ICONS[self.icons[index]]
        }
    }
    pub(in crate::editor::browser) fn set_section_icon_id(
        &mut self,
        index: usize,
        id: Option<&'static str>,
    ) {
        if index >= self.icons.len() {
            return;
        }
        self.section_icon_ids[index] = id.map(str::to_owned);
        if let Some(path) = id.and_then(place_icons::path_for_id)
            && let Some(pos) = ICONS.iter().position(|candidate| *candidate == path)
        {
            self.icons[index] = pos;
        } else {
            self.icons[index] = DEFAULT_SECTION_ICONS[index];
        }
    }
    pub(in crate::editor::browser) fn move_section_in_order(
        &mut self,
        order_pos: usize,
        delta: isize,
    ) -> bool {
        let target = order_pos as isize + delta;
        if order_pos >= self.section_order.len()
            || target < 0
            || (target as usize) >= self.section_order.len()
        {
            return false;
        }
        self.section_order.swap(order_pos, target as usize);
        true
    }
    pub(in crate::editor::browser) fn apply_preferences(&mut self, prefs: &BrowserPlaces) {
        for (index, section) in SECTION_PREFS.into_iter().enumerate() {
            self.visible[index] = !prefs.sidebar_section_hidden(section);
            let saved_icon = prefs.sidebar_section_icon(section).map(str::to_owned);
            self.section_icon_ids[index] = saved_icon.clone();
            if let Some(id) = saved_icon.as_deref() {
                if let Some(path) = place_icons::path_for_id(id)
                    && let Some(pos) = ICONS.iter().position(|candidate| *candidate == path)
                {
                    self.icons[index] = pos;
                } else {
                    self.icons[index] = 5;
                }
            } else {
                self.icons[index] = DEFAULT_SECTION_ICONS[index];
            }
        }
        if !self.visible.iter().any(|v| *v) {
            self.visible[3] = true;
        }
        let saved_order = prefs.sidebar_order();
        if saved_order.len() == SECTION_PREFS.len() {
            let mut next = DEFAULT_SECTION_ORDER;
            let mut ok = true;
            for (slot, section) in saved_order.iter().enumerate() {
                if let Some(idx) = SECTION_PREFS.iter().position(|s| s == section) {
                    next[slot] = idx;
                } else {
                    ok = false;
                }
            }
            if ok {
                self.section_order = next;
            }
        }
        if let Some(saved_collections) = prefs.collections() {
            self.collections = saved_collections
                .iter()
                .map(|item| CollectionItem {
                    name: Arc::from(item.name.as_str()),
                    color: element_color_from_name(&item.color),
                    enabled: item.enabled,
                    devices: item.devices.clone(),
                    plugins: Arc::new(item.plugins.clone()),
                })
                .collect();
        }
        if let Some(width) = prefs.sidebar_width() {
            self.sidebar_width = width as f32;
            self.sidebar_width_customized = true;
        }
        if let Some(tags_visible) = prefs.tags_visible() {
            self.tags_visible = tags_visible;
            self.tags_visible_customized = true;
        }
    }
    pub(in crate::editor::browser) fn write_preferences(
        &self,
        places: &mut BrowserPlaces,
    ) -> Result<(), hex_preferences::PreferencesError> {
        // First clear hidden flags so re-enabling sections never hits the
        // last-visible-section check mid-update, then apply hidden flags.
        for (index, section) in SECTION_PREFS.into_iter().enumerate() {
            if self.visible[index] {
                places.set_sidebar_section_hidden(section, false)?;
            }
        }
        for (index, section) in SECTION_PREFS.into_iter().enumerate() {
            if !self.visible[index] {
                places.set_sidebar_section_hidden(section, true)?;
            }
            places.set_sidebar_section_icon(section, self.section_icon_ids[index].as_deref())?;
        }
        if self.section_order != DEFAULT_SECTION_ORDER {
            let order = self
                .section_order
                .into_iter()
                .map(|idx| SECTION_PREFS[idx])
                .collect();
            places.set_sidebar_order(order)?;
        } else {
            places.set_sidebar_order(Vec::new())?;
        }
        let defaults = default_collections();
        if self.collections != defaults {
            let stored = self
                .collections
                .iter()
                .map(|item| hex_preferences::BrowserCollectionPreference {
                    name: item.name.to_string(),
                    color: element_color_name(item.color).to_owned(),
                    enabled: item.enabled,
                    devices: item.devices.clone(),
                    plugins: item.plugins.as_ref().clone(),
                })
                .collect();
            places.set_collections(Some(stored))?;
        } else {
            places.set_collections(None)?;
        }
        if self.sidebar_width_customized {
            let clamped = (self.sidebar_width.round() as u32).clamp(
                hex_preferences::MIN_SIDEBAR_WIDTH,
                hex_preferences::MAX_SIDEBAR_WIDTH,
            );
            places.set_sidebar_width(Some(clamped))?;
        }
        if self.tags_visible_customized {
            places.set_tags_visible(Some(self.tags_visible));
        }
        Ok(())
    }
    pub(in crate::editor::browser) fn reveal_all(&mut self) {
        if let Some(index) = SECTIONS
            .iter()
            .position(|(section, _)| *section == BrowserSection::All)
        {
            self.visible[index] = true;
        }
    }
}

impl BrowserLayout {
    pub(in crate::editor::browser) fn editor_width(&self, base_width: f32) -> f32 {
        if self.editor_visible {
            (base_width * 0.3).clamp(90.0, 190.0)
        } else {
            0.0
        }
    }

    pub(in crate::editor::browser) fn base_width_for_total(&self, total_width: f32) -> f32 {
        if self.editor_visible {
            total_width - (total_width * 0.3 / 1.3).clamp(90.0, 190.0)
        } else {
            total_width
        }
    }

    pub(super) fn sidebar_width(&self, base_width: f32) -> f32 {
        self.sidebar_width
            .clamp(PICKER_MIN_WIDTH, (base_width - 124.0).max(PICKER_MIN_WIDTH))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_collection_counts_require_the_exact_class_and_type() {
        use hex_engine::{NativeDeviceCatalogEntry, NativeDeviceClass};
        use hex_lattice_contract::DeviceTypeId;
        let id = DeviceTypeId::from_static("hex.test");
        let entry = |type_id| NativeDeviceCatalogEntry {
            type_id,
            name: String::new(),
            parameters: &[],
            ports: hex_lattice_contract::STEREO_AUDIO_EFFECT_PORTS,
            port_capabilities: hex_lattice_contract::DevicePortCapabilities::from_ports(
                hex_lattice_contract::STEREO_AUDIO_EFFECT_PORTS,
            )
            .unwrap(),
        };
        let catalog = [
            (NativeDeviceClass::Instrument, entry(id)),
            (
                NativeDeviceClass::Effect,
                entry(DeviceTypeId::from_static("invalid")),
            ),
        ];
        let keys = [
            collection_device_key(NativeDeviceClass::Instrument, id).unwrap(),
            "midi:hex.test".into(),
            "instrument:hex.missing".into(),
            "INSTRUMENT:hex.test".into(),
            "instrument:hex.test:other".into(),
            "legacy".into(),
            "effect:".into(),
        ];
        assert_eq!(available_collection_devices(&keys, &catalog), 1);
    }

    #[test]
    fn picker_resize_width_snaps_lock_and_clamps_bounds() {
        assert_eq!(
            picker_resize_width(10.0, 200.0, false),
            (PICKER_MIN_WIDTH, true)
        );
        assert_eq!(picker_resize_width(250.0, 200.0, false), (200.0, false));
        let (locked_w, still_locked) = picker_resize_width(PICKER_MIN_WIDTH + 4.0, 200.0, true);
        assert_eq!(locked_w, PICKER_MIN_WIDTH);
        assert!(still_locked);
        let (unlocked_w, locked_after) = picker_resize_width(160.0, 200.0, true);
        assert_eq!(unlocked_w, 160.0);
        assert!(!locked_after);
    }

    #[test]
    fn browser_layout_visibility_ordering_and_width_math() {
        let mut layout = BrowserLayout::default();
        assert!(layout.samples_visible());
        assert!(layout.can_hide_section(0));
        assert_eq!(layout.editor_width(400.0), 0.0);
        assert_eq!(layout.base_width_for_total(400.0), 400.0);

        layout.editor_visible = true;
        let ed = layout.editor_width(400.0);
        assert!((90.0..=190.0).contains(&ed));
        let base = layout.base_width_for_total(400.0 + ed);
        assert!((base - 400.0).abs() < 1.0);

        // Moving the first item backward is a no-op; moving forward swaps.
        let before = layout.section_order;
        assert!(!layout.move_section_in_order(0, -1));
        assert!(layout.move_section_in_order(0, 1));
        assert_eq!(layout.section_order[0], before[1]);
        assert_eq!(layout.section_order[1], before[0]);

        // Hiding All and calling reveal_all restores BrowserSection::All.
        layout.visible[3] = false;
        assert!(!layout.history_source_available(&BrowserSection::All));
        layout.reveal_all();
        assert!(layout.history_source_available(&BrowserSection::All));

        // Toggling samples visibility reflects in samples_visible().
        layout.set_samples_visible(false);
        assert!(!layout.samples_visible());
        layout.set_samples_visible(true);
        assert!(layout.samples_visible());
    }
}
