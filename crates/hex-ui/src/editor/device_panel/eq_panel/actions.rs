//! EditorView EQ panel gesture-cancellation hooks, test accessors, and unit tests.

use super::*;

#[cfg(all(test, feature = "ui-test-support"))]
pub(in crate::editor::device_panel) fn spectrum_intent_for_test(
    view: &EditorView,
    device: DeviceId,
) -> (bool, bool) {
    let panel = &view.device_panel.eq_panels[&device];
    (
        view.device_panel.eq_spectrum.enabled(device),
        panel.show_input,
    )
}

#[cfg(all(test, feature = "ui-test-support"))]
pub(in crate::editor::device_panel) fn queued_scrolls_for_test(
    view: &EditorView,
    device: DeviceId,
) -> (usize, bool) {
    scroll_queue::counts(view, device)
}

#[cfg(all(test, feature = "ui-test-support"))]
pub(in crate::editor::device_panel) fn selection_for_test(
    view: &EditorView,
    device: DeviceId,
) -> (Option<NodeId>, Vec<NodeId>) {
    let panel = &view.device_panel.eq_panels[&device];
    (panel.selected, panel.group.clone())
}

#[cfg(all(test, feature = "ui-test-support"))]
pub(in crate::editor::device_panel) fn graph_for_test(
    view: &EditorView,
    device: DeviceId,
) -> Entity<ResponseGraph> {
    view.device_panel.eq_panels[&device].entity.clone()
}

#[cfg(all(test, feature = "ui-test-support"))]
pub(in crate::editor::device_panel) fn nested_pair_begin_for_test(
    view: &mut EditorView,
    cx: &Context<EditorView>,
    device: DeviceId,
    node_id: u32,
) -> bool {
    let state = current(view, device)
        .and_then(|raw| EqState::from_editor(&raw).ok())
        .expect("eq state");
    let node = *state
        .node(NodeId::new(u64::from(node_id)).expect("eq node id"))
        .expect("eq node");
    gestures::paired_event(
        view,
        cx,
        device,
        node,
        ResponseGraphEvent {
            node_id,
            phase: ResponseGraphPhase::Begin,
            position: [0.5, 0.5],
            modifiers: gpui::Modifiers::default(),
        },
    );
    view.device_panel
        .eq_panels
        .get(&device)
        .is_some_and(|panel| panel.pair_drag.is_some())
}

impl EditorView {
    pub(in crate::editor) fn cancel_eq_creation(&mut self) -> bool {
        let Some(snapshot) = self.device_panel.gesture.snapshot() else {
            return false;
        };
        let GestureTarget::EqNodeCreation { device } = snapshot.target else {
            return false;
        };
        if !self.device_panel.gesture.has_pending_terminal() {
            let _ = self.cancel_device_gesture();
        }
        let terminal = self.device_panel.gesture.terminal();
        if let Some(panel) = self.device_panel.eq_panels.get_mut(&device)
            && let Some(creation) = panel
                .creation
                .as_mut()
                .filter(|creation| creation.key == snapshot.key)
        {
            creation.terminal = terminal;
            panel.cancel_creation_capture = true;
            if panel.selected == Some(creation.id) {
                panel.selected = creation.selected_before;
            }
        }
        true
    }

    // A created node first has valid automation targets in the accepted
    // canonical state. Only reveal the axes actually written by this drag.
    pub(in crate::editor) fn reveal_created_eq_automation(&mut self, device: DeviceId, id: NodeId) {
        use hex_lattice_contract::DeviceAutomationTarget;
        let mut revealed = false;
        for field in [
            eq::NodeParameter::Frequency,
            eq::NodeParameter::Gain,
            eq::NodeParameter::Q,
        ] {
            let Ok(parameter) = id.parameter(field) else {
                continue;
            };
            let target = DeviceAutomationTarget::Parameter(parameter);
            if self
                .state
                .as_ref()
                .and_then(|state| state.project.device(device))
                .is_some_and(|entry| entry.automation_target(target).is_some())
            {
                revealed |= self.remember_automation_parameter(device, target);
            }
        }
        if revealed {
            self.show_recording_automation();
        }
    }

    pub(in crate::editor) fn eq_creation_request_complete(
        &mut self,
        event: &hex_session::service::Event,
    ) {
        let terminal = self.device_panel.gesture.terminal();
        let client_key = self
            .device_panel
            .gesture
            .snapshot()
            .map(|snapshot| snapshot.key);
        for (device, panel) in &mut self.device_panel.eq_panels {
            let Some(mut creation) = panel.creation.take() else {
                continue;
            };
            if event.project_replaced {
                panel.cancel_creation_capture = true;
                if panel.selected == Some(creation.id) {
                    panel.selected = creation.selected_before;
                }
                continue;
            }
            let Some(ack) = event
                .gesture_ack
                .as_ref()
                .filter(|ack| ack.key == creation.key)
            else {
                panel.creation = Some(creation);
                continue;
            };
            let expected = if client_key == Some(creation.key) {
                terminal.or(creation.terminal)
            } else {
                creation.terminal
            };
            let refused_begin = ack.phase == GesturePhase::Begin && !ack.accepted;
            let replaced_source = event
                .state
                .project
                .device(*device)
                .is_none_or(|entry| entry.state() != &creation.expected)
                || event.state.project.next_identity() != creation.next_id;
            let exact_terminal = expected == Some((ack.phase, ack.sequence));
            let retires_creation = refused_begin
                || exact_terminal
                || (replaced_source && ack.phase == GesturePhase::Cancel);
            if !retires_creation {
                panel.creation = Some(creation);
                continue;
            }
            panel.cancel_creation_capture = true;
            if ack.preview_retained {
                let accepted = event
                    .device_preview
                    .as_ref()
                    .map(|preview| &preview.state.project)
                    .unwrap_or(&event.state.project);
                if let Some(entry) = accepted.device(*device)
                    && let Ok(state) = EqState::from_editor(entry.state())
                {
                    creation.state = state;
                }
                if panel.selected == Some(creation.id) && creation.state.node(creation.id).is_err()
                {
                    panel.selected = creation.selected_before;
                }
                creation.terminal = Some((ack.phase, ack.sequence));
                panel.creation = Some(creation);
                continue;
            }
            let committed = ack.accepted
                && ack.phase == GesturePhase::Commit
                && event
                    .state
                    .project
                    .device(*device)
                    .and_then(|entry| EqState::from_editor(entry.state()).ok())
                    .is_some_and(|state| state == creation.state);
            if committed {
                if panel.bank
                    == creation
                        .state
                        .node(creation.id)
                        .map_or(panel.bank, |node| node.bank)
                    && (panel.selected == creation.selected_before
                        || panel.selected == Some(creation.id))
                {
                    panel.selected = Some(creation.id);
                }
            } else if panel.selected == Some(creation.id) {
                panel.selected = creation.selected_before;
            }
        }
    }
    pub(in crate::editor) fn retire_all_eq_creations(&mut self) -> bool {
        let mut retired = false;
        for panel in self.device_panel.eq_panels.values_mut() {
            if let Some(creation) = panel.creation.take() {
                panel.cancel_creation_capture = true;
                if panel.selected == Some(creation.id) {
                    panel.selected = creation.selected_before;
                }
                retired = true;
            }
        }
        retired
    }
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod tests {
    use super::super::*;

    #[test]
    fn hiding_input_retains_output_and_uses_identical_spectrum_coordinates() {
        use hex_audio::{
            spectrum::SpectrumFrame,
            spectrum_worker::{
                PublishedSpectra, PublishedSpectrum, SpectrumStamp, SpectrumTargetId,
            },
        };
        let frame = SpectrumFrame {
            sample_rate_hz: 48_000,
            bins_dbfs: [-36.0; hex_audio::spectrum::SPECTRUM_BANDS],
            peak_dbfs: [-36.0; hex_audio::spectrum::SPECTRUM_BANDS],
        };
        let pair = PublishedSpectra {
            input: Some(frame.clone()),
            output: PublishedSpectrum {
                stamp: SpectrumStamp {
                    target: SpectrumTargetId(1),
                    generation: 2,
                    sample_rate_hz: 48_000,
                    applied_revision: 3,
                },
                frame,
                captured_at: std::time::Instant::now(),
                processed_at: std::time::Instant::now(),
            },
        };
        let shown = spectrum_layers(Some(&pair), true, 20_000.0);
        assert_eq!(shown.0, shown.1, "equal signals align on the same axes");
        let hidden = spectrum_layers(Some(&pair), false, 20_000.0);
        assert_eq!(hidden.0, shown.0, "input visibility cannot hide output");
        assert!(hidden.1.is_none());
        assert_eq!(hidden.2, shown.2, "the held peak follows the output");
        assert_eq!(spectrum_layers(None, true, 20_000.0), (None, None, None));
    }

    #[test]
    fn creation_zones_and_vertical_domains_have_explicit_boundaries() {
        use hex_widgets::ResponseGraphCreationTrigger::{Click, Grab};
        use node_geometry::{CreationGesture, NOTCH_CREATION_EDGE, SIDE_CREATION_EDGE};

        for x in [0.0, 0.05, SIDE_CREATION_EDGE] {
            for y in [0.0, NOTCH_CREATION_EDGE, 0.5] {
                assert_eq!(
                    creation_kind([x, y], CreationGesture::Grab),
                    eq::NodeKind::LowShelf
                );
                assert_eq!(node_geometry::creation_hint([x, y], Grab).id, "low-shelf");
                assert_eq!(
                    creation_kind([x, y], CreationGesture::DoubleClick),
                    eq::NodeKind::LowCut
                );
                assert_eq!(node_geometry::creation_hint([x, y], Click).id, "low-cut");
            }
        }
        for x in [1.0 - SIDE_CREATION_EDGE, 0.95, 1.0] {
            for y in [0.0, NOTCH_CREATION_EDGE, 0.5] {
                assert_eq!(
                    creation_kind([x, y], CreationGesture::Grab),
                    eq::NodeKind::HighShelf
                );
                assert_eq!(node_geometry::creation_hint([x, y], Grab).id, "high-shelf");
                assert_eq!(
                    creation_kind([x, y], CreationGesture::DoubleClick),
                    eq::NodeKind::HighCut
                );
                assert_eq!(node_geometry::creation_hint([x, y], Click).id, "high-cut");
            }
        }
        for (gesture, trigger) in [
            (CreationGesture::Grab, Grab),
            (CreationGesture::DoubleClick, Click),
        ] {
            for x in [
                SIDE_CREATION_EDGE + 0.001,
                0.5,
                1.0 - SIDE_CREATION_EDGE - 0.001,
            ] {
                for y in [0.0, NOTCH_CREATION_EDGE] {
                    assert_eq!(creation_kind([x, y], gesture), eq::NodeKind::Notch);
                    assert_eq!(node_geometry::creation_hint([x, y], trigger).id, "notch");
                }
                assert_eq!(
                    creation_kind([x, NOTCH_CREATION_EDGE + 0.001], gesture),
                    eq::NodeKind::Bell
                );
                assert_eq!(node_geometry::creation_hint([x, 0.5], trigger).id, "bell");
            }
        }
        assert_eq!(q_from_y(-1.0), 0.1);
        assert!((q_from_y(2.0) - 18.0).abs() < 0.0001);
    }
}
