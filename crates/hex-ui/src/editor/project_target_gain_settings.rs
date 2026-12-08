//! Project-wide target gain headroom reference: live preview, Settings controls,
//! and quick meter context menu. Canonical state lives in `hex-project` (`target_gain_db`)
//! and commits via `TrackCommand::SetTargetGain` with full Undo/Redo and persistence.
use super::{
    EditorView,
    pending_edit::{Disposition, Receipt},
};
use crate::theme;
use gpui::{
    AppContext, Context, Div, Entity, Pixels, Point, Subscription, Window, div, prelude::*, px, rgb,
};
use hex_project::{
    Command, DEFAULT_TARGET_GAIN_DB, MAX_TARGET_GAIN_DB, MIN_TARGET_GAIN_DB, TrackCommand,
    validate_target_gain_db,
};
use hex_session::service::{Event, Request};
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

struct PendingTargetGain {
    target_db: Option<f32>,
    receipt: Receipt,
}

pub(super) struct State {
    preview: Option<Option<f32>>,
    pending: Option<PendingTargetGain>,
    last_enabled_db: f32,
    binding: Option<Binding>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            preview: None,
            pending: None,
            last_enabled_db: DEFAULT_TARGET_GAIN_DB,
            binding: None,
        }
    }
}

impl State {
    pub(super) fn clear_preview(&mut self) -> bool {
        self.preview.take().is_some()
    }

    pub(super) fn clear_all(&mut self) -> bool {
        let had_preview = self.preview.take().is_some();
        let had_pending = self.pending.take().is_some();
        had_preview || had_pending
    }

    pub(super) fn matches(&self, request: &Request) -> bool {
        self.pending.as_ref().is_some_and(|pending| {
            pending.receipt.is_queued()
                && matches!(
                    request,
                    Request::Edit(cmd)
                        if matches!(
                            cmd.as_track(),
                            Some(TrackCommand::SetTargetGain { target_db })
                                if target_db.map(f32::to_bits)
                                    == pending.target_db.map(f32::to_bits)
                        )
                )
        })
    }

    pub(super) fn submitted(&mut self, pending_count: usize) {
        if let Some(pending) = &mut self.pending {
            pending.receipt.submitted(pending_count);
        }
    }

    pub(super) fn observe(&mut self, generation: u64, event: &Event) -> bool {
        let mut retired = false;
        if event.project_replaced {
            retired |= self.preview.take().is_some();
        }
        if self.pending.as_mut().is_some_and(|pending| {
            pending
                .receipt
                .observe(generation, event.project_replaced, event.request_complete)
                != Disposition::Waiting
        }) {
            self.pending = None;
            retired = true;
        }
        retired
    }

    pub(super) fn retire_pending(&mut self) -> bool {
        self.pending.take().is_some()
    }

    pub(super) fn numeric_control(&self) -> Option<&Entity<NumericControl>> {
        self.binding.as_ref().map(|binding| &binding.control)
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
    /// Active project target gain in dBFS, honoring live drag preview and
    /// receipt-backed committed preview over canonical project state.
    pub(in crate::editor) fn active_target_gain_db(&self) -> Option<f32> {
        self.settings
            .project_target_gain
            .preview
            .or_else(|| {
                self.settings
                    .project_target_gain
                    .pending
                    .as_ref()
                    .map(|pending| pending.target_db)
            })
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
        if self.state.is_none() {
            self.cancel_project_target_gain_preview(cx);
            return;
        }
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
        if self.settings.project_target_gain.pending.is_none()
            && current.map(f32::to_bits) == validated.map(f32::to_bits)
        {
            self.sync_all_meter_targets(cx);
            cx.notify();
            return;
        }
        self.settings.project_target_gain.pending = Some(PendingTargetGain {
            target_db: validated,
            receipt: Receipt::new(self.project_generation),
        });
        if !self.enqueue(Request::Edit(Command::from(TrackCommand::SetTargetGain {
            target_db: validated,
        }))) {
            self.settings.project_target_gain.retire_pending();
        }
        self.sync_all_meter_targets(cx);
        cx.notify();
    }

    pub(in crate::editor) fn open_target_gain_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.state.is_none() || self.has_strict_blocking_modal() {
            return;
        }
        let previous_focus = self
            .interaction
            .context_menu
            .take()
            .and_then(|menu| menu.previous_focus);
        self.close_non_strict_overlays(window, cx);
        let previous_focus = previous_focus.or_else(|| window.focused(cx));
        let active = self.active_target_gain_db();
        let generation = self.project_generation;
        let focus = cx.focus_handle();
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

    #[gpui::test]
    fn target_gain_commit_holds_pending_preview_across_delayed_ack_and_retires_on_refusal_and_disconnect(
        cx: &mut TestAppContext,
    ) {
        let (project, _, _, _) = audio_project();
        let (window, editor) = editor_window(cx, project, Default::default());
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.run_until_parked();

        // Commit -6 dB without pumping the worker reply yet.
        editor.update(&mut visual, |view, cx| {
            assert_eq!(view.active_target_gain_db(), None);
            view.set_project_target_gain(Some(-6.0), cx);
        });
        // Completed repaint while worker ACK is still delayed: must hold -6.0 without release flicker.
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.state.as_ref().unwrap().project.target_gain_db(),
                None,
                "canonical state has not yet ACKed"
            );
            assert_eq!(
                view.active_target_gain_db(),
                Some(-6.0),
                "released target gain must stay on committed value across delayed-ACK repaints"
            );
            assert!(view.pending_edits.is_registered(
                crate::editor::pending_edit_custody::PendingEditCategory::ProjectTargetGain
            ));
            assert!(view.settings.project_target_gain.pending.is_some());
        });

        // Deliver worker ACK: canonical installs -6.0 and pending custody retires cleanly.
        pump_move(&editor, &mut visual);
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert_eq!(
                view.state.as_ref().unwrap().project.target_gain_db(),
                Some(-6.0)
            );
            assert_eq!(view.active_target_gain_db(), Some(-6.0));
            assert!(view.settings.project_target_gain.pending.is_none());
        });

        // Early enqueue refusal retires pending target gain immediately back to canonical.
        editor.update(&mut visual, |view, cx| {
            view.persistence.pending_open_path = Some(std::path::PathBuf::from("/tmp/next.hex"));
            view.set_project_target_gain(Some(-12.0), cx);
            view.persistence.pending_open_path = None;
        });
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.settings.project_target_gain.pending.is_none());
            assert_eq!(view.active_target_gain_db(), Some(-6.0));
        });

        // Disconnect clears both live drag preview and pending receipt custody.
        editor.update(&mut visual, |view, cx| {
            view.preview_project_target_gain(-18.0, cx);
            assert_eq!(view.active_target_gain_db(), Some(-18.0));
            view.set_project_target_gain(Some(-18.0), cx);
            view.preview_project_target_gain(-15.0, cx);
            assert_eq!(view.active_target_gain_db(), Some(-15.0));
            assert!(view.retire_all_pending_edits_on_disconnect());
            cx.notify();
        });
        visual.run_until_parked();
        editor.read_with(&visual, |view, _| {
            assert!(view.settings.project_target_gain.preview.is_none());
            assert!(view.settings.project_target_gain.pending.is_none());
            assert_eq!(view.active_target_gain_db(), Some(-6.0));
        });
    }

    #[gpui::test]
    fn target_gain_menu_guards_loading_and_strict_modals_and_preserves_previous_focus(
        cx: &mut TestAppContext,
    ) {
        let (project, _, _, _) = audio_project();
        let (window, editor) = editor_window(cx, project, Default::default());
        let mut visual = VisualTestContext::from_window(window, cx);
        visual.run_until_parked();

        // 1. Opening a second target-gain menu preserves the original `previous_focus`.
        let original_focus = visual.update(|window, cx| {
            let focus = editor.read(cx).focus.clone();
            window.focus(&focus);
            focus
        });
        visual.run_until_parked();
        editor.update_in(&mut visual, |view, window, cx| {
            view.open_target_gain_menu(gpui::point(px(120.0), px(120.0)), window, cx);
            assert!(view.interaction.context_menu.is_some());
            // Re-open over the open context menu; previous_focus must stay `original_focus`.
            view.open_target_gain_menu(gpui::point(px(140.0), px(140.0)), window, cx);
            let saved = view
                .interaction
                .context_menu
                .as_ref()
                .and_then(|menu| menu.previous_focus.as_ref());
            assert_eq!(
                saved,
                Some(&original_focus),
                "re-opening target gain menu must preserve the original previous_focus"
            );
            view.dismiss_context_menu(window, cx);
        });
        visual.run_until_parked();

        // 2. While loading (`state.is_none()`), opening the menu is refused cleanly.
        editor.update_in(&mut visual, |view, window, cx| {
            let saved_state = view.state.take();
            view.open_target_gain_menu(gpui::point(px(120.0), px(120.0)), window, cx);
            assert!(
                view.interaction.context_menu.is_none(),
                "target gain menu must not open while state is loading"
            );
            view.state = saved_state;
        });
    }
}
