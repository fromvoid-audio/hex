//! Theme settings state, channel/role descriptors, and preferences path helpers.
use super::EditorView;
use crate::theme;
use gpui::{AnyWindowHandle, Context, Entity, FocusHandle, Subscription, Window};
use hex_preferences::ThemePreferences;
use hex_widgets::{ColorPicker, HsvColor, NumericControl, RgbColor};
use std::{collections::HashMap, path::PathBuf};

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum ThemeChannel {
    BackgroundRed,
    BackgroundGreen,
    BackgroundBlue,
    TextRed,
    TextGreen,
    TextBlue,
    PrimaryRed,
    PrimaryGreen,
    PrimaryBlue,
    SecondaryRed,
    SecondaryGreen,
    SecondaryBlue,
}

impl ThemeChannel {
    pub(super) const ALL: [Self; 12] = [
        Self::BackgroundRed,
        Self::BackgroundGreen,
        Self::BackgroundBlue,
        Self::TextRed,
        Self::TextGreen,
        Self::TextBlue,
        Self::PrimaryRed,
        Self::PrimaryGreen,
        Self::PrimaryBlue,
        Self::SecondaryRed,
        Self::SecondaryGreen,
        Self::SecondaryBlue,
    ];

    pub(super) fn color_name(self) -> &'static str {
        match self {
            Self::BackgroundRed | Self::BackgroundGreen | Self::BackgroundBlue => "background",
            Self::TextRed | Self::TextGreen | Self::TextBlue => "text",
            Self::PrimaryRed | Self::PrimaryGreen | Self::PrimaryBlue => "primary",
            Self::SecondaryRed | Self::SecondaryGreen | Self::SecondaryBlue => "secondary",
        }
    }

    pub(super) fn channel_name(self) -> &'static str {
        match self {
            Self::BackgroundRed | Self::TextRed | Self::PrimaryRed | Self::SecondaryRed => "r",
            Self::BackgroundGreen | Self::TextGreen | Self::PrimaryGreen | Self::SecondaryGreen => {
                "g"
            }
            Self::BackgroundBlue | Self::TextBlue | Self::PrimaryBlue | Self::SecondaryBlue => "b",
        }
    }

    pub(super) fn get(self, colors: ThemePreferences) -> u8 {
        let color = match self {
            Self::BackgroundRed | Self::BackgroundGreen | Self::BackgroundBlue => colors.background,
            Self::TextRed | Self::TextGreen | Self::TextBlue => colors.text,
            Self::PrimaryRed | Self::PrimaryGreen | Self::PrimaryBlue => colors.primary,
            Self::SecondaryRed | Self::SecondaryGreen | Self::SecondaryBlue => colors.secondary,
        };
        match self.channel_name() {
            "r" => color.red,
            "g" => color.green,
            _ => color.blue,
        }
    }

    pub(super) fn set(self, colors: &mut ThemePreferences, value: u8) {
        let color = match self {
            Self::BackgroundRed | Self::BackgroundGreen | Self::BackgroundBlue => {
                &mut colors.background
            }
            Self::TextRed | Self::TextGreen | Self::TextBlue => &mut colors.text,
            Self::PrimaryRed | Self::PrimaryGreen | Self::PrimaryBlue => &mut colors.primary,
            Self::SecondaryRed | Self::SecondaryGreen | Self::SecondaryBlue => {
                &mut colors.secondary
            }
        };
        match self.channel_name() {
            "r" => color.red = value,
            "g" => color.green = value,
            _ => color.blue = value,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) enum ThemeRole {
    Background,
    Text,
    Primary,
    Secondary,
}

impl ThemeRole {
    pub(super) const ALL: [Self; 4] =
        [Self::Background, Self::Text, Self::Primary, Self::Secondary];

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Text => "text",
            Self::Primary => "primary",
            Self::Secondary => "secondary",
        }
    }

    pub(super) fn color(self, colors: ThemePreferences) -> hex_preferences::RgbColor {
        match self {
            Self::Background => colors.background,
            Self::Text => colors.text,
            Self::Primary => colors.primary,
            Self::Secondary => colors.secondary,
        }
    }

    pub(super) fn set(self, colors: &mut ThemePreferences, color: hex_preferences::RgbColor) {
        match self {
            Self::Background => colors.background = color,
            Self::Text => colors.text = color,
            Self::Primary => colors.primary = color,
            Self::Secondary => colors.secondary = color,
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

pub(in super::super) struct ThemeSettingsState {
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
        for (idx, channel) in ThemeChannel::ALL.into_iter().enumerate() {
            let value = ((idx as u8) * 19).wrapping_add(17);
            channel.set(&mut prefs, value);
            assert_eq!(channel.get(prefs), value);
        }
        for role in ThemeRole::ALL {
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
