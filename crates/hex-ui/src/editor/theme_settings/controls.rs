//! Color picker, RGB/HSB numeric controls, and draft collection for theme settings.
use super::EditorView;
use super::model::{ColorControl, HsbChannel, RgbChannel, ThemeChannel, ThemeRole};
use crate::theme;
use gpui::{AppContext, Context};
use hex_preferences::ThemePreferences;
use hex_widgets::{
    ColorPicker, ColorPickerConfig, ColorPickerEvent, HsvColor, NumericControl,
    NumericControlConfig, NumericControlEvent, NumericControlKind, NumericEventPhase, NumericScale,
    NumericSpec, RgbColor,
};

/// Move each swatch halfway toward the palette averages. This keeps lighter
/// and darker variations distinct. Exclude near-neutrals where a difference
/// of a few RGB steps would otherwise become a strong unintended hue.
fn balanced_palette(mut colors: ThemePreferences) -> Result<ThemePreferences, String> {
    let swatches = hex_project::ElementColor::ALL.map(|slot| {
        let role = ThemeRole::Element(slot);
        let c = role.color(colors);
        let hsv = hex_widgets::rgb_to_hsv(RgbColor::new(c.red, c.green, c.blue), 0.0);
        (role, hsv)
    });
    // HSV channels are percentages. Require at least 5% absolute chroma.
    let chromatic = swatches
        .into_iter()
        .filter(|(_, hsv)| hsv.saturation * hsv.value / 100.0 >= 5.0);
    let mut count = 0.0;
    let mut saturation = 0.0;
    let mut value = 0.0;
    for (_, hsv) in chromatic.clone() {
        count += 1.0;
        saturation += hsv.saturation;
        value += hsv.value;
    }
    if count < 2.0 {
        return Ok(colors);
    }
    for (role, mut hsv) in chromatic {
        hsv.saturation = (hsv.saturation + saturation / count) * 0.5;
        hsv.value = (hsv.value + value / count) * 0.5;
        let rgb = hex_widgets::hsv_to_rgb(hsv).ok_or("invalid balanced color")?;
        role.set(
            &mut colors,
            hex_preferences::RgbColor::new(rgb.red, rgb.green, rgb.blue),
        );
    }
    Ok(colors)
}

impl EditorView {
    pub(super) fn balance_palette(&mut self, cx: &mut Context<Self>) {
        if self.settings.theme.saving {
            return;
        }
        match self
            .collect_theme_control_drafts(cx)
            .and_then(balanced_palette)
        {
            Ok(colors) => {
                self.settings.theme.draft = colors;
                if theme::colors_are_legible(colors) {
                    theme::apply_preferences_in(cx, colors);
                }
                self.sync_theme_controls(cx);
            }
            Err(error) => {
                self.settings.theme.error = Some(format!("invalid color value · {error}"))
            }
        }
        cx.notify();
    }

    pub(super) fn ensure_role_rgb_controls(&mut self, role: ThemeRole, cx: &mut Context<Self>) {
        let style = crate::theme::control_style(&*cx);
        for component in RgbChannel::ALL {
            let channel = ThemeChannel::new(role, component);
            if self.settings.theme.controls.contains_key(&channel) {
                continue;
            }
            let spec = match NumericSpec::new(
                0.0,
                255.0,
                0.0,
                NumericScale::Linear,
                0,
                None::<std::sync::Arc<str>>,
            ) {
                Ok(spec) => spec,
                Err(error) => {
                    self.settings.theme.error = Some(error.to_string());
                    return;
                }
            };
            let id = format!("theme-{}-{}", channel.color_name(), channel.channel_name());
            let config = match NumericControlConfig::new(
                id,
                theme::text(channel.channel_name()),
                NumericControlKind::HorizontalSlider,
                spec,
                f64::from(channel.get(self.settings.theme.draft)),
                style,
            ) {
                Ok(config) => config,
                Err(error) => {
                    self.settings.theme.error = Some(error.to_string());
                    return;
                }
            };
            let entity = cx.new(|control_cx| NumericControl::from_config(control_cx, config));
            let subscription =
                cx.subscribe(&entity, move |view, _, event: &NumericControlEvent, cx| {
                    if matches!(
                        event.phase,
                        NumericEventPhase::Change
                            | NumericEventPhase::Commit
                            | NumericEventPhase::Cancel
                    ) {
                        view.update_theme_channel(channel, event.value, cx);
                    }
                });
            self.settings.theme.controls.insert(
                channel,
                ColorControl {
                    entity,
                    _subscription: subscription,
                },
            );
        }
    }

    pub(super) fn create_theme_controls(&mut self, cx: &mut Context<Self>) {
        let role = self.settings.theme.selected_role;
        self.ensure_role_rgb_controls(role, cx);
        if self.settings.theme.picker.is_some() {
            self.sync_theme_controls(cx);
            return;
        }
        let style = crate::theme::control_style(&*cx);
        for channel in HsbChannel::ALL {
            let (minimum, maximum, precision) = channel.range();
            let spec = match NumericSpec::new(
                minimum,
                maximum,
                minimum,
                NumericScale::Linear,
                precision,
                None::<std::sync::Arc<str>>,
            ) {
                Ok(spec) => spec,
                Err(error) => {
                    self.settings.theme.error = Some(error.to_string());
                    return;
                }
            };
            let hsv = self.selected_hsv();
            let config = match NumericControlConfig::new(
                format!("theme-hsb-{}", channel.name()),
                theme::text(channel.label()),
                NumericControlKind::HorizontalSlider,
                spec,
                channel.get(hsv),
                style,
            ) {
                Ok(config) => config,
                Err(error) => {
                    self.settings.theme.error = Some(error.to_string());
                    return;
                }
            };
            let entity = cx.new(|control_cx| NumericControl::from_config(control_cx, config));
            let subscription =
                cx.subscribe(&entity, move |view, _, event: &NumericControlEvent, cx| {
                    if matches!(
                        event.phase,
                        NumericEventPhase::Change
                            | NumericEventPhase::Commit
                            | NumericEventPhase::Cancel
                    ) {
                        view.update_theme_hsb(channel, event.value, cx);
                    }
                });
            self.settings.theme.hsb_controls.insert(
                channel,
                ColorControl {
                    entity,
                    _subscription: subscription,
                },
            );
        }
        let color = role.color(self.settings.theme.draft);
        let rgb = RgbColor::new(color.red, color.green, color.blue);
        let hue = self
            .settings
            .theme
            .role_hues
            .get(&role)
            .copied()
            .unwrap_or(0.0);
        let config = match ColorPickerConfig::new("theme-color-picker", rgb, hue, style) {
            Ok(config) => config,
            Err(error) => {
                self.settings.theme.error = Some(error.into());
                return;
            }
        };
        let entity = cx.new(|picker_cx| ColorPicker::from_config(picker_cx, config));
        let subscription = cx.subscribe(&entity, |view, _, event: &ColorPickerEvent, cx| {
            view.update_theme_picker(*event, cx);
        });
        self.settings.theme.picker = Some(entity);
        self.settings.theme.picker_subscription = Some(subscription);
        self.sync_theme_controls(cx);
    }

    pub(super) fn update_theme_channel(
        &mut self,
        channel: ThemeChannel,
        value: f64,
        cx: &mut Context<Self>,
    ) {
        if self.settings.theme.saving {
            return;
        }
        if !value.is_finite() || !(0.0..=255.0).contains(&value) {
            self.settings.theme.error = Some("color channel must be between 0 and 255".into());
            return;
        }
        channel.set(&mut self.settings.theme.draft, value.round() as u8);
        if self.settings.theme.selected_role == channel.role {
            self.sync_theme_controls(cx);
        }
        let valid = theme::colors_are_legible(self.settings.theme.draft);
        if valid {
            theme::apply_preferences_in(cx, self.settings.theme.draft);
        }
        self.settings.theme.error =
            (!valid).then(|| "text needs 4.5:1 contrast; accent colors need 3:1 contrast".into());
        cx.notify();
    }

    pub(super) fn sync_theme_controls(&mut self, cx: &mut Context<Self>) {
        let colors = self.settings.theme.draft;
        let style = crate::theme::control_style(&*cx);
        for (channel, control) in &self.settings.theme.controls {
            let value = f64::from(channel.get(colors));
            control.entity.update(cx, |control, cx| {
                let _ = control.set_external_style(style, cx);
                let _ = control.set_external_value(value, cx);
            });
        }
        let role = self.settings.theme.selected_role;
        let color = role.color(colors);
        let hue = self
            .settings
            .theme
            .role_hues
            .get(&role)
            .copied()
            .unwrap_or(0.0);
        if let Some(picker) = self.settings.theme.picker.clone() {
            let hsv = picker.update(cx, |picker, cx| {
                picker.set_external_color(
                    RgbColor::new(color.red, color.green, color.blue),
                    hue,
                    cx,
                );
                picker.hsv()
            });
            self.settings.theme.role_hues.insert(role, hsv.hue);
            for (channel, control) in &self.settings.theme.hsb_controls {
                let value = channel.get(hsv);
                control.entity.update(cx, |control, cx| {
                    let _ = control.set_external_style(style, cx);
                    let _ = control.set_external_value(value, cx);
                });
            }
        }
    }

    pub(super) fn selected_hsv(&self) -> HsvColor {
        let role = self.settings.theme.selected_role;
        let color = role.color(self.settings.theme.draft);
        let preferred = self
            .settings
            .theme
            .role_hues
            .get(&role)
            .copied()
            .unwrap_or(0.0);
        hex_widgets::rgb_to_hsv(RgbColor::new(color.red, color.green, color.blue), preferred)
    }

    pub(super) fn select_theme_role(&mut self, role: ThemeRole, cx: &mut Context<Self>) {
        self.settings.theme.selected_role = role;
        self.ensure_role_rgb_controls(role, cx);
        if let Some(picker) = self.settings.theme.picker.as_ref() {
            let color = role.color(self.settings.theme.draft);
            let rgb = RgbColor::new(color.red, color.green, color.blue);
            let hue = self
                .settings
                .theme
                .role_hues
                .get(&role)
                .copied()
                .unwrap_or(0.0);
            picker.update(cx, |picker, cx| {
                picker.cancel_pointer(cx);
                picker.set_external_color(rgb, hue, cx);
            });
        }
        self.sync_theme_controls(cx);
        cx.notify();
    }

    pub(super) fn update_theme_hsb(
        &mut self,
        channel: HsbChannel,
        value: f64,
        cx: &mut Context<Self>,
    ) {
        if self.settings.theme.saving {
            return;
        }
        let (minimum, maximum, _) = channel.range();
        if !value.is_finite() || !(minimum..=maximum).contains(&value) {
            self.settings.theme.error = Some("hsv value is outside its valid range".into());
            return;
        }
        let Some(picker) = self.settings.theme.picker.as_ref() else {
            return;
        };
        picker.update(cx, |picker, cx| {
            let mut hsv = picker.hsv();
            channel.set(&mut hsv, value);
            let _ = picker.set_hsv(hsv, cx);
        });
    }

    pub(super) fn update_theme_picker(&mut self, event: ColorPickerEvent, cx: &mut Context<Self>) {
        if self.settings.theme.saving {
            return;
        }
        let role = self.settings.theme.selected_role;
        role.set(
            &mut self.settings.theme.draft,
            hex_preferences::RgbColor::new(event.color.red, event.color.green, event.color.blue),
        );
        self.settings.theme.role_hues.insert(role, event.hsv.hue);
        let valid = theme::colors_are_legible(self.settings.theme.draft);
        if valid {
            theme::apply_preferences_in(cx, self.settings.theme.draft);
        }
        self.settings.theme.error =
            (!valid).then(|| "text needs 4.5:1 contrast; accent colors need 3:1 contrast".into());
        self.sync_theme_controls(cx);
        cx.notify();
    }

    pub(super) fn collect_theme_control_drafts(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Result<ThemePreferences, String> {
        let mut colors = self.settings.theme.draft;
        for (channel, control) in &self.settings.theme.controls {
            let result = control.entity.update(cx, |control, cx| {
                let prepared = control
                    .prepare_finish_edit_for_owner(cx)
                    .map_err(|error| error.to_string())?;
                if let Some(prepared) = prepared {
                    channel.set(&mut colors, prepared.value.round() as u8);
                    control.accept_finish_edit_for_owner(prepared, cx);
                }
                Ok::<(), String>(())
            });
            result.map_err(|error| error.to_string())?;
        }
        self.settings.theme.draft = colors;
        let mut hsv = self.selected_hsv();
        let mut hsb_edited = false;
        for (channel, control) in &self.settings.theme.hsb_controls {
            let result = control.entity.update(cx, |control, cx| {
                let prepared = control
                    .prepare_finish_edit_for_owner(cx)
                    .map_err(|error| error.to_string())?;
                if let Some(prepared) = prepared {
                    channel.set(&mut hsv, prepared.value);
                    control.accept_finish_edit_for_owner(prepared, cx);
                    hsb_edited = true;
                }
                Ok::<(), String>(())
            });
            result.map_err(|error| error.to_string())?;
        }
        if hsb_edited {
            let Some(color) = hex_widgets::hsv_to_rgb(hsv) else {
                return Err("hsv value is outside its valid range".into());
            };
            self.settings.theme.selected_role.set(
                &mut self.settings.theme.draft,
                hex_preferences::RgbColor::new(color.red, color.green, color.blue),
            );
            self.settings
                .theme
                .role_hues
                .insert(self.settings.theme.selected_role, hsv.hue);
        }
        let colors = self.settings.theme.draft;
        let valid = theme::colors_are_legible(colors);
        if valid {
            theme::apply_preferences_in(cx, colors);
        }
        self.sync_theme_controls(cx);
        self.settings.theme.error =
            (!valid).then(|| "text needs 4.5:1 contrast; accent colors need 3:1 contrast".into());
        Ok(colors)
    }
}
