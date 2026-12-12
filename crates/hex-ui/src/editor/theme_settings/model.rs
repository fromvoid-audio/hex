//! Theme settings state, channel/role descriptors, and preferences path helpers.
use super::EditorView;
use crate::theme;
use gpui::{AnyWindowHandle, Context, Entity, FocusHandle, Subscription, Window};
use hex_preferences::ThemePreferences;
use hex_project::ElementColor;
use hex_widgets::{ColorPicker, HsvColor, NumericControl, RgbColor};
use std::{collections::HashMap, path::PathBuf};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum RgbChannel {
    Red,
    Green,
    Blue,
}

impl RgbChannel {
    pub(super) const ALL: [Self; 3] = [Self::Red, Self::Green, Self::Blue];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Red => "r",
            Self::Green => "g",
            Self::Blue => "b",
        }
    }

    pub(super) fn get(self, color: hex_preferences::RgbColor) -> u8 {
        match self {
            Self::Red => color.red,
            Self::Green => color.green,
            Self::Blue => color.blue,
        }
    }

    pub(super) fn set(self, color: &mut hex_preferences::RgbColor, value: u8) {
        match self {
            Self::Red => color.red = value,
            Self::Green => color.green = value,
            Self::Blue => color.blue = value,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct ThemeChannel {
    pub(super) role: ThemeRole,
    pub(super) component: RgbChannel,
}

impl ThemeChannel {
    pub(super) const fn new(role: ThemeRole, component: RgbChannel) -> Self {
        Self { role, component }
    }

    pub(super) fn color_name(self) -> &'static str {
        self.role.name()
    }

    pub(super) fn channel_name(self) -> &'static str {
        self.component.name()
    }

    pub(super) fn get(self, colors: ThemePreferences) -> u8 {
        self.component.get(self.role.color(colors))
    }

    pub(super) fn set(self, colors: &mut ThemePreferences, value: u8) {
        let mut color = self.role.color(*colors);
        self.component.set(&mut color, value);
        self.role.set(colors, color);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum ThemeRole {
    Background,
    Text,
    Primary,
    Secondary,
    Element(ElementColor),
}

impl std::hash::Hash for ThemeRole {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.name().hash(state);
    }
}

impl ThemeRole {
    pub(super) const CORE: [Self; 4] =
        [Self::Background, Self::Text, Self::Primary, Self::Secondary];

    pub(super) const ELEMENTS_ROW_ONE: [Self; 5] = [
        Self::Element(ElementColor::Red),
        Self::Element(ElementColor::Orange),
        Self::Element(ElementColor::Amber),
        Self::Element(ElementColor::Olive),
        Self::Element(ElementColor::Green),
    ];

    pub(super) const ELEMENTS_ROW_TWO: [Self; 5] = [
        Self::Element(ElementColor::Cyan),
        Self::Element(ElementColor::Blue),
        Self::Element(ElementColor::Violet),
        Self::Element(ElementColor::Rose),
        Self::Element(ElementColor::Gray),
    ];

    pub(super) const ALL: [Self; 14] = [
        Self::Background,
        Self::Text,
        Self::Primary,
        Self::Secondary,
        Self::Element(ElementColor::Red),
        Self::Element(ElementColor::Orange),
        Self::Element(ElementColor::Amber),
        Self::Element(ElementColor::Olive),
        Self::Element(ElementColor::Green),
        Self::Element(ElementColor::Cyan),
        Self::Element(ElementColor::Blue),
        Self::Element(ElementColor::Violet),
        Self::Element(ElementColor::Rose),
        Self::Element(ElementColor::Gray),
    ];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Text => "text",
            Self::Primary => "primary",
            Self::Secondary => "secondary",
            Self::Element(color) => color.key(),
        }
    }

    pub(super) fn color(self, colors: ThemePreferences) -> hex_preferences::RgbColor {
        match self {
            Self::Background => colors.background,
            Self::Text => colors.text,
            Self::Primary => colors.primary,
            Self::Secondary => colors.secondary,
            Self::Element(ElementColor::Gray) => colors.elements.gray,
            Self::Element(ElementColor::Red) => colors.elements.red,
            Self::Element(ElementColor::Orange) => colors.elements.orange,
            Self::Element(ElementColor::Amber) => colors.elements.amber,
            Self::Element(ElementColor::Olive) => colors.elements.olive,
            Self::Element(ElementColor::Green) => colors.elements.green,
            Self::Element(ElementColor::Cyan) => colors.elements.cyan,
            Self::Element(ElementColor::Blue) => colors.elements.blue,
            Self::Element(ElementColor::Violet) => colors.elements.violet,
            Self::Element(ElementColor::Rose) => colors.elements.rose,
        }
    }

    pub(super) fn set(self, colors: &mut ThemePreferences, color: hex_preferences::RgbColor) {
        match self {
            Self::Background => colors.background = color,
            Self::Text => colors.text = color,
            Self::Primary => colors.primary = color,
            Self::Secondary => colors.secondary = color,
            Self::Element(ElementColor::Gray) => colors.elements.gray = color,
            Self::Element(ElementColor::Red) => colors.elements.red = color,
            Self::Element(ElementColor::Orange) => colors.elements.orange = color,
            Self::Element(ElementColor::Amber) => colors.elements.amber = color,
            Self::Element(ElementColor::Olive) => colors.elements.olive = color,
            Self::Element(ElementColor::Green) => colors.elements.green = color,
            Self::Element(ElementColor::Cyan) => colors.elements.cyan = color,
            Self::Element(ElementColor::Blue) => colors.elements.blue = color,
            Self::Element(ElementColor::Violet) => colors.elements.violet = color,
            Self::Element(ElementColor::Rose) => colors.elements.rose = color,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum HsbChannel {
    Hue,
    Saturation,
    Brightness,
}

impl HsbChannel {
    pub(super) const ALL: [Self; 3] = [Self::Hue, Self::Saturation, Self::Brightness];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Hue => "h",
            Self::Saturation => "s",
            Self::Brightness => "b",
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Hue => "hue",
            Self::Saturation => "sat",
            Self::Brightness => "bright",
        }
    }

    pub(super) fn range(self) -> (f64, f64, u8) {
        match self {
            Self::Hue => (0.0, 359.0, 0),
            Self::Saturation | Self::Brightness => (0.0, 100.0, 0),
        }
    }

    pub(super) fn get(self, hsv: HsvColor) -> f64 {
        match self {
            Self::Hue => hsv.hue,
            Self::Saturation => hsv.saturation,
            Self::Brightness => hsv.value,
        }
    }

    pub(super) fn set(self, hsv: &mut HsvColor, value: f64) {
        match self {
            Self::Hue => hsv.hue = value,
            Self::Saturation => hsv.saturation = value,
            Self::Brightness => hsv.value = value,
        }
    }
}

pub(super) struct ColorControl {
    pub(super) entity: Entity<NumericControl>,
    pub(super) _subscription: Subscription,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SettingsTab {
    Audio,
    Playback,
    Editing,
    Midi,
    Appearance,
}

pub(in super::super) struct ThemeSettingsState {
    pub(super) tab: SettingsTab,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) vst3_editor: super::vst3_editor::State,
    pub(super) path: Option<PathBuf>,
    pub(super) window: AnyWindowHandle,
    pub(super) loading: bool,
    pub(super) writable: bool,
    pub(in super::super) open: bool,
    pub(super) saving: bool,
    pub(super) load_generation: u64,
    pub(super) save_generation: u64,
    pub(super) pending_save: Option<(u64, ThemePreferences)>,
    pub(super) saving_colors: Option<(u64, ThemePreferences)>,
    pub(super) before_open: ThemePreferences,
    pub(super) draft: ThemePreferences,
    pub(super) selected_role: ThemeRole,
    pub(super) role_hues: HashMap<ThemeRole, f64>,
    pub(super) error: Option<String>,
    pub(super) focus: FocusHandle,
    pub(super) controls: HashMap<ThemeChannel, ColorControl>,
    pub(super) hsb_controls: HashMap<HsbChannel, ColorControl>,
    pub(super) picker: Option<Entity<ColorPicker>>,
    pub(super) picker_subscription: Option<Subscription>,
}

impl ThemeSettingsState {
    pub(super) fn numeric_controls(&self) -> impl Iterator<Item = &Entity<NumericControl>> {
        self.controls
            .values()
            .chain(self.hsb_controls.values())
            .map(|control| &control.entity)
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(in super::super) fn test_path(&self) -> &std::path::Path {
        self.path.as_deref().unwrap_or(std::path::Path::new(""))
    }
    pub(in super::super) fn new(
        path: Option<PathBuf>,
        window: &Window,
        cx: &mut Context<EditorView>,
    ) -> Self {
        let colors = theme::preferences_in(&*cx);
        Self {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            vst3_editor: super::vst3_editor::State::new(
                path.as_ref().map(|p| p.with_file_name("vst3-editor.json")),
            ),
            path,
            window: window.window_handle(),
            loading: true,
            writable: true,
            tab: SettingsTab::Audio,
            open: false,
            saving: false,
            load_generation: 1,
            save_generation: 0,
            pending_save: None,
            saving_colors: None,
            before_open: colors,
            draft: colors,
            selected_role: ThemeRole::Primary,
            role_hues: ThemeRole::ALL
                .into_iter()
                .map(|role| {
                    let color = role.color(colors);
                    let hsv = hex_widgets::rgb_to_hsv(
                        RgbColor::new(color.red, color.green, color.blue),
                        0.0,
                    );
                    (role, hsv.hue)
                })
                .collect(),
            error: None,
            focus: cx.focus_handle(),
            controls: HashMap::new(),
            hsb_controls: HashMap::new(),
            picker: None,
            picker_subscription: None,
        }
    }
}

pub(in super::super) fn preferences_path_for_home(
    home: Option<&std::path::Path>,
) -> Option<PathBuf> {
    home.filter(|path| !path.as_os_str().is_empty())
        .map(hex_preferences::theme_preferences_path)
}

#[cfg(not(test))]
pub(in super::super) fn default_preferences_path() -> Option<PathBuf> {
    let home = super::super::user_home_directory();
    preferences_path_for_home(home.as_deref())
}

#[cfg(test)]
mod path_tests {
    use super::preferences_path_for_home;
    use std::path::Path;

    #[test]
    fn unset_or_empty_home_returns_none_instead_of_system_library() {
        assert_eq!(preferences_path_for_home(None), None);
        assert_eq!(preferences_path_for_home(Some(Path::new(""))), None);
        let resolved = preferences_path_for_home(Some(Path::new("/Users/tester"))).unwrap();
        assert!(resolved.starts_with("/Users/tester"));
        assert!(!resolved.starts_with("/Library/"));
    }
}

#[cfg(test)]
mod model_tests {
    use super::*;
    use hex_preferences::RgbColor as PrefRgb;

    #[test]
    fn theme_channel_and_role_round_trips_preserve_sibling_channels() {
        let mut prefs = ThemePreferences::default();
        for (role_idx, role) in ThemeRole::ALL.into_iter().enumerate() {
            for (comp_idx, component) in RgbChannel::ALL.into_iter().enumerate() {
                let channel = ThemeChannel::new(role, component);
                let value = (((role_idx * 3 + comp_idx) as u8).wrapping_mul(19)).wrapping_add(17);
                channel.set(&mut prefs, value);
                assert_eq!(channel.get(prefs), value);
            }
            let custom = PrefRgb::new(12, 34, 56);
            role.set(&mut prefs, custom);
            assert_eq!(role.color(prefs), custom);
            assert!(!role.name().is_empty());
        }
    }

    #[test]
    fn hsb_channel_ranges_and_mutators_match_fields() {
        let mut hsv = HsvColor {
            hue: 10.0,
            saturation: 20.0,
            value: 30.0,
        };
        assert_eq!(HsbChannel::Hue.range(), (0.0, 359.0, 0));
        assert_eq!(HsbChannel::Saturation.range(), (0.0, 100.0, 0));
        assert_eq!(HsbChannel::Brightness.range(), (0.0, 100.0, 0));
        for (channel, next) in [
            (HsbChannel::Hue, 240.0),
            (HsbChannel::Saturation, 75.0),
            (HsbChannel::Brightness, 60.0),
        ] {
            channel.set(&mut hsv, next);
            assert_eq!(channel.get(hsv), next);
            assert!(!channel.name().is_empty());
            assert!(!channel.label().is_empty());
        }
    }
}
