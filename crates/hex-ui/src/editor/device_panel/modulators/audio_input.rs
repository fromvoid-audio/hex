//! A slot can listen to its own device input or another track's post-fader signal.
use super::*;

#[derive(Clone)]
pub(in crate::editor) struct AudioRateInputAction {
    target: ModulatorTarget,
    source: ModulationSourceId,
    input: Option<TrackId>,
    pub(in crate::editor) label: SharedString,
}

impl AudioRateInputAction {
    pub(in crate::editor) fn current(&self, view: &EditorView) -> bool {
        self.target.current(view)
            && view.device_panel.selected_modulator == Some((self.target.device, self.source))
    }

    pub(in crate::editor) fn perform(self, view: &mut EditorView) {
        if self.current(view) {
            let ModulatorTarget {
                generation,
                revision,
                device,
                ..
            } = self.target;
            submit(
                view,
                generation,
                revision,
                device,
                Edit::AudioInputTrack(self.source, self.input),
            );
        }
    }
}

fn label(project: &hex_project::Project, input: Option<TrackId>) -> SharedString {
    input
        .and_then(|id| track_input_label(project, id))
        .map_or_else(|| theme::text("device input"), SharedString::from)
}

pub(super) fn available(project: &hex_project::Project, device: DeviceId) -> bool {
    project.modulation_input_destination(device).is_ok()
        && !(project
            .device(device)
            .is_some_and(|d| d.state().type_id() == hex_lattice_contract::VST3_DEVICE_TYPE_ID)
            && project.sidechains().iter().any(|r| r.device == device))
}

pub(super) fn button(
    view: &EditorView,
    cx: &mut Context<EditorView>,
    target: ModulatorTarget,
    source: &Modulator,
    key: String,
) -> AnyElement {
    let source_id = source.id;
    let input = source.input_track;
    let Some(state) = view
        .state
        .as_ref()
        .filter(|s| available(&s.project, target.device))
    else {
        return theme::text("device input").into_any_element();
    };
    action(&*cx, key, label(&state.project, input))
        .max_w(px(144.))
        .truncate()
        .on_click(
            cx.listener(move |view, event: &gpui::ClickEvent, window, cx| {
                cx.stop_propagation();
                if !target.current(view) || !finalize_controls(view, cx) {
                    return;
                }
                let Some(state) = view.state.as_ref() else {
                    return;
                };
                let project = &state.project;
                let Ok(tracks) = project.eligible_modulation_input_tracks(target.device) else {
                    return;
                };
                let items = std::iter::once(None)
                    .chain(tracks.into_iter().map(Some))
                    .map(|track| MenuItem {
                        label: "audio input",
                        checked: track == input,
                        swatch: None,
                        action: EditorContextAction::AudioRateInput(AudioRateInputAction {
                            target,
                            source: source_id,
                            input: track,
                            label: label(project, track),
                        }),
                    })
                    .collect();
                show_source_menu(view, items, event.position(), window, cx);
            }),
        )
        .into_any_element()
}
