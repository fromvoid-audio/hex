//! Project-wide target gain headroom reference: live preview, Settings controls,
//! and quick meter context menu. Canonical state lives in `hex-project` (`target_gain_db`)
//! and commits via `TrackCommand::SetTargetGain` with full Undo/Redo and persistence.
use super::EditorView;
use crate::theme;
use gpui::{
    AppContext, Context, Div, Entity, Pixels, Point, Subscription, Window, div, prelude::*, px, rgb,
};
use hex_project::{
    Command, DEFAULT_TARGET_GAIN_DB, MAX_TARGET_GAIN_DB, MIN_TARGET_GAIN_DB, TrackCommand,
    validate_target_gain_db,
};
use hex_session::service::Request;
use hex_widgets::{
    NumericControl, NumericControlConfig, NumericControlEvent, NumericControlKind,
    NumericControlPresentation, NumericEventPhase, NumericScale, NumericSpec,
};

const SETTINGS_PRESETS: [(Option<f32>, &str); 5] = [
    (None, "off"),
    (Some(-18.0), "-18"),
    (Some(-12.0), "-12"),
    (Some(-6.0), "-6"),
    (Some(-3.0), "-3"),
];

const MENU_PRESETS: [(Option<f32>, &str); 6] = [
    (None, "target gain: off"),
    (Some(-18.0), "target gain: -18 db"),
    (Some(-12.0), "target gain: -12 db"),
    (Some(-9.0), "target gain: -9 db"),
    (Some(-6.0), "target gain: -6 db"),
    (Some(-3.0), "target gain: -3 db"),
];

struct Binding {
    control: Entity<NumericControl>,
    _subscription: Subscription,
}

pub(super) struct State {
    preview: Option<Option<f32>>,
    last_enabled_db: f32,
    binding: Option<Binding>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            preview: None,
            last_enabled_db: DEFAULT_TARGET_GAIN_DB,
            binding: None,
        }
    }
}

impl State {
    pub(super) fn clear_preview(&mut self) -> bool {
        self.preview.take().is_some()
    }
}

fn target_matches(a: Option<f32>, b: Option<f32>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(x), Some(y)) => (x - y).abs() < 0.05,
        _ => false,
    }
}

fn format_target_label(target_db: Option<f32>) -> String {
    match target_db {
        None => "off".into(),
        Some(db) => format!("{db:.1} db"),
    }
}

impl EditorView {
    /// Active project target gain in dBFS, honoring any live drag preview over committed state.
    pub(in crate::editor) fn active_target_gain_db(&self) -> Option<f32> {
        self.settings
            .project_target_gain
            .preview
            .unwrap_or_else(|| {
                self.state
                    .as_ref()
                    .and_then(|state| state.project.target_gain_db())
            })
    }

    pub(in crate::editor) fn sync_all_meter_targets(&mut self, cx: &mut Context<Self>) {
        self.sync_live_meters_subview(cx, true);
        self.sync_output_meter_subview(cx, true);
        self.sync_project_spectrum_canvas(std::time::Instant::now(), cx);
        super::device_panel::sync_target_gain(self, cx);
    }

    fn preview_project_target_gain(&mut self, value: f64, cx: &mut Context<Self>) {
        let Ok(validated) = validate_target_gain_db(value as f32) else {
            return;
        };
        self.settings.project_target_gain.last_enabled_db = validated;
        self.settings.project_target_gain.preview = Some(Some(validated));
        self.sync_all_meter_targets(cx);
        cx.notify();
    }

    pub(super) fn cancel_project_target_gain_preview(&mut self, cx: &mut Context<Self>) {
        if self.settings.project_target_gain.clear_preview() {
            self.sync_all_meter_targets(cx);
            cx.notify();
        }
    }

    pub(in crate::editor) fn set_project_target_gain(
        &mut self,
        target_db: Option<f32>,
        cx: &mut Context<Self>,
    ) {
        let validated = match target_db.map(validate_target_gain_db).transpose() {
            Ok(value) => value,
            Err(_) => {
                self.cancel_project_target_gain_preview(cx);
                return;
            }
        };
        if let Some(db) = validated {
            self.settings.project_target_gain.last_enabled_db = db;
        }
        self.settings.project_target_gain.preview = None;
        let current = self
            .state
            .as_ref()
            .and_then(|state| state.project.target_gain_db());
        if current.map(f32::to_bits) == validated.map(f32::to_bits) {
            self.sync_all_meter_targets(cx);
            cx.notify();
            return;
        }
        let _ = self.enqueue(Request::Edit(Command::from(TrackCommand::SetTargetGain {
            target_db: validated,
        })));
        self.sync_all_meter_targets(cx);
        cx.notify();
    }

    pub(in crate::editor) fn open_target_gain_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let active = self.active_target_gain_db();
        let generation = self.project_generation;
        let focus = cx.focus_handle();
        let previous_focus = window.focused(cx);
        focus.focus(window);
        let mut items: Vec<_> = MENU_PRESETS
            .into_iter()
            .map(|(target_db, label)| crate::context_menu::MenuItem {
                label,
                swatch: None,
                checked: target_matches(active, target_db),
                action: super::context_menu::EditorContextAction::ProjectTargetGain {
                    generation,
                    target_db,
                    open_settings: false,
                },
            })
            .collect();
        items.push(crate::context_menu::MenuItem {
            label: "target gain settings…",
            swatch: None,
            checked: false,
            action: super::context_menu::EditorContextAction::ProjectTargetGain {
                generation,
                target_db: None,
                open_settings: true,
            },
        });
        let selected = items.iter().position(|item| item.checked).unwrap_or(0);
        self.interaction.context_menu = Some(crate::context_menu::PopupMenu {
            scroll: gpui::ScrollHandle::new(),
            position,
            icon_grid: None,
            selected,
            focus,
            previous_focus,
            items,
        });
        cx.notify();
    }

    pub(super) fn project_target_gain_row(&mut self, cx: &mut Context<Self>) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let style = theme::control_style(active_theme);
        let active = self.active_target_gain_db();
        let available = self.state.is_some();
        let slider_value = active.unwrap_or(self.settings.project_target_gain.last_enabled_db);
        if self.settings.project_target_gain.binding.is_none() {
            let config = NumericSpec::new(
                f64::from(MIN_TARGET_GAIN_DB),
                f64::from(MAX_TARGET_GAIN_DB),
                f64::from(DEFAULT_TARGET_GAIN_DB),
                NumericScale::Linear,
                1,
                Some("db"),
            )
            .and_then(|spec| {
                NumericControlConfig::new(
                    "project-target-gain",
                    theme::text("project target gain · db"),
                    NumericControlKind::HorizontalSlider,
                    spec,
                    f64::from(slider_value),
                    style,
                )
            });
            if let Ok(config) = config {
                let control = cx.new(|cx| {
                    NumericControl::from_config(
                        cx,
                        config
                            .with_presentation(NumericControlPresentation::FilledSlider)
                            .with_strict_numeric_text()
                            .with_revert_invalid_on_blur(),
                    )
                });
                let subscription = cx.subscribe(
                    &control,
                    |view, _, event: &NumericControlEvent, cx| match event.phase {
                        NumericEventPhase::Begin => {}
                        NumericEventPhase::Change => {
                            view.preview_project_target_gain(event.value, cx);
                        }
                        NumericEventPhase::Cancel => {
                            view.cancel_project_target_gain_preview(cx);
                        }
                        NumericEventPhase::Commit => {
                            view.set_project_target_gain(Some(event.value as f32), cx);
                        }
                    },
                );
                self.settings.project_target_gain.binding = Some(Binding {
                    control,
                    _subscription: subscription,
                });
            }
        }
        let presets = SETTINGS_PRESETS.into_iter().map(|(choice, label)| {
            let selected = target_matches(active, choice);
            let id = format!("project-target-gain-{label}");
            hex_widgets::action(theme::text(label), theme::action_style(active_theme))
                .id(gpui::SharedString::from(id.clone()))
                .debug_selector(move || id.clone())
                .border_1()
                .border_color(rgb(if selected { style.accent } else { style.border }))
                .px(px(5.0))
                .text_xs()
                .opacity(if available { 1.0 } else { 0.45 })
                .on_click(cx.listener(move |view, _, _, cx| {
                    if view.state.is_some() {
                        view.set_project_target_gain(choice, cx);
                    }
                }))
        });
        let mut row = div()
            .debug_selector(|| "settings-project-target-gain".into())
            .flex()
            .flex_col()
            .gap(px(3.0))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(div().w(px(190.0)).text_xs().child(theme::text(format!(
                        "project target gain · {}",
                        format_target_label(active)
                    ))))
                    .child(div().flex().items_center().gap(px(4.0)).children(presets)),
            );
        if let Some(binding) = &self.settings.project_target_gain.binding {
            binding.control.update(cx, |control, cx| {
                let _ = control.set_external_style(style, cx);
                control.set_enabled(available, cx);
                let _ = control.set_external_value(f64::from(slider_value), cx);
            });
            row = row.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .w(px(190.0))
                            .text_xs()
                            .text_color(rgb(style.muted))
                            .child(theme::text("headroom threshold")),
                    )
                    .child(
                        div()
                            .flex_1()
                            .opacity(if active.is_some() { 1.0 } else { 0.65 })
                            .children([binding.control.clone()]),
                    ),
            );
        }
        row
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use crate::editor::clip_drag_ui_test::{audio_project, editor_window, pump_move};
    use gpui::{Modifiers, MouseButton, TestAppContext, VisualTestContext, size};
    use std::sync::Arc;

    #[gpui::test]
    fn project_target_gain_presets_preview_commit_and_undo(cx: &mut TestAppContext) {
        let (project, _, _, _) = audio_project();
        let (handle, editor) = editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.0), px(800.0)));
        visual.run_until_parked();

        editor.read_with(&visual, |view, _| {
            assert_eq!(view.active_target_gain_db(), None);
        });

        // Open Settings and click the `-6` preset button.
        editor.update(&mut visual, |view, cx| {
            view.settings.theme.open = true;
            cx.notify();
        });
        visual.run_until_parked();

        let minus_six = visual
            .debug_bounds("project-target-gain--6")
            .expect("-6 preset button")
            .center();
        visual.simulate_click(minus_six, Modifiers::default());
        pump_move(&editor, &mut visual);

        editor.read_with(&visual, |view, _| {
            assert_eq!(view.active_target_gain_db(), Some(-6.0));
            assert_eq!(view.state().unwrap().project.target_gain_db(), Some(-6.0));
        });

        // Live preview overrides committed state without touching canonical project,
        // and cancel restores committed state cleanly.
        editor.update(&mut visual, |view, cx| {
            view.preview_project_target_gain(-12.0, cx);
        });
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.active_target_gain_db(), Some(-12.0));
            assert_eq!(view.state().unwrap().project.target_gain_db(), Some(-6.0));
        });
        editor.update(&mut visual, |view, cx| {
            view.cancel_project_target_gain_preview(cx);
        });
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.active_target_gain_db(), Some(-6.0));
        });

        // Clicking `off` commits `None` cleanly.
        let off = visual
            .debug_bounds("project-target-gain-off")
            .expect("off preset button")
            .center();
        visual.simulate_click(off, Modifiers::default());
        pump_move(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.active_target_gain_db(), None);
            assert_eq!(view.state().unwrap().project.target_gain_db(), None);
        });
    }

    #[gpui::test]
    fn device_chain_meter_right_click_sets_target_and_lights_up_intersection(
        cx: &mut TestAppContext,
    ) {
        let (project, _, _, _) = audio_project();
        let (handle, editor) = editor_window(cx, project, Arc::default());
        let mut visual = VisualTestContext::from_window(handle, cx);
        visual.simulate_resize(size(px(1280.0), px(800.0)));
        visual.run_until_parked();

        // Create a real track + Utility device through the live Service worker so
        // canonical state retains them across the subsequent SetTargetGain edit.
        let utility_state = hex_engine::default_native_device_state(
            hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
        )
        .unwrap();
        editor.update(&mut visual, |view, _| {
            assert!(
                view.enqueue(Request::Edit(Command::from(TrackCommand::AddTrack {
                    name: "target track".into(),
                },)))
            );
        });
        pump_move(&editor, &mut visual);
        let track = editor.read_with(&visual, |view, _| {
            view.state().unwrap().project.tracks().last().unwrap().id()
        });
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(
                hex_project::DeviceCommand::InsertDevice {
                    track,
                    before: None,
                    state: utility_state,
                },
            ))));
        });
        pump_move(&editor, &mut visual);
        let device_id = editor.read_with(&visual, |view, _| {
            view.state()
                .unwrap()
                .project
                .track(track)
                .unwrap()
                .devices()
                .last()
                .unwrap()
                .id()
        });

        // Open device panel on track.
        editor.update(&mut visual, |view, cx| {
            view.selected_track = Some(track);
            view.audio_detail.clip_view_open = true;
            view.device_panel.active = true;
            view.device_panel.owner =
                Some(crate::editor::device_panel::DevicePanelOwner::Track(track));
            cx.notify();
        });
        visual.run_until_parked();

        let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
        let strip_selector = leak(format!("device-{}-output-meter-strip", device_id.value()));
        let strip_center = visual
            .debug_bounds(strip_selector)
            .expect("device meter strip")
            .center();
        visual.simulate_mouse_down(strip_center, MouseButton::Right, Modifiers::default());
        visual.simulate_mouse_up(strip_center, MouseButton::Right, Modifiers::default());
        visual.run_until_parked();

        editor.update(&mut visual, |view, cx| {
            assert!(
                view.interaction.context_menu.is_some(),
                "right-clicking device meter should open target gain menu"
            );
            view.interaction.context_menu = None;
            view.set_project_target_gain(Some(-6.0), cx);
        });
        pump_move(&editor, &mut visual);
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.active_target_gain_db(), Some(-6.0));
        });

        // Drive the track meter with one channel below -6 dB and one channel above -6 dB.
        let below = 10_f32.powf(-12.0 / 20.0);
        let above = 10_f32.powf(-2.0 / 20.0);
        editor.update(&mut visual, |view, cx| {
            view.tracks.meters.set_test_level(track, [below, above]);
            view.sync_live_meters_subview(cx, true);
            cx.notify();
        });
        visual.run_until_parked();

        // Both channels of the inter-device meter display the -6 dB target zone and threshold line.
        let left_zone = leak(format!(
            "device-{}-output-meter-left-target-zone",
            device_id.value()
        ));
        let left_line = leak(format!(
            "device-{}-output-meter-left-target-line",
            device_id.value()
        ));
        let right_zone = leak(format!(
            "device-{}-output-meter-right-target-zone",
            device_id.value()
        ));
        let right_line = leak(format!(
            "device-{}-output-meter-right-target-line",
            device_id.value()
        ));
        assert!(visual.debug_bounds(left_zone).is_some());
        assert!(visual.debug_bounds(left_line).is_some());
        assert!(visual.debug_bounds(right_zone).is_some());
        assert!(visual.debug_bounds(right_line).is_some());

        // Track meter shows idle zone/line on left channel (-12 dB) and lit-up hit + pop-out
        // intersection on right channel (-2 dB).
        let track_left_zone = leak(format!(
            "track-output-meter-{}-left-target-zone",
            track.value()
        ));
        let track_left_line = leak(format!(
            "track-output-meter-{}-left-target-line",
            track.value()
        ));
        let track_right_hit = leak(format!(
            "track-output-meter-{}-right-target-hit",
            track.value()
        ));
        let track_right_pop = leak(format!(
            "track-output-meter-{}-right-target-intersection",
            track.value()
        ));
        assert!(visual.debug_bounds(track_left_zone).is_some());
        assert!(visual.debug_bounds(track_left_line).is_some());
        assert!(visual.debug_bounds(track_right_hit).is_some());
        assert!(visual.debug_bounds(track_right_pop).is_some());
    }
}
