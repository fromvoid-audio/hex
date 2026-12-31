//! MIDI pads that launch and stop in the console: choosing one, listing them,
//! and doing what a pressed pad was mapped to.
use super::*;
use crate::context_menu::MenuItem;
use crate::editor::context_menu::EditorContextAction;
use hex_midi::{Pad, PadControl};
use hex_project::{
    ClipCommand, Command, ConsolePad, ConsolePadAction, ConsolePadControl, Project,
    SessionCellContent,
};
use hex_session::service::Request;

/// Actions that need no scene or clip, so they are always listed.
const GENERAL: [ConsolePadAction; 6] = [
    ConsolePadAction::LaunchSelected,
    ConsolePadAction::StopAll,
    ConsolePadAction::CancelQueued,
    ConsolePadAction::RecordSelected,
    ConsolePadAction::StopSelected,
    ConsolePadAction::CancelSelected,
];

#[derive(Default)]
pub(super) struct ConsolePads {
    /// The project and the action that the next pressed pad gets.
    learning: Option<(u64, ConsolePadAction)>,
    /// The table that the MIDI ports compare with.
    active: Vec<(Pad, ConsolePadAction)>,
}

#[derive(Clone)]
pub(in crate::editor) struct ConsolePadMenuAction {
    generation: u64,
    action: ConsolePadAction,
    remove: bool,
}

fn midi_control(control: ConsolePadControl) -> PadControl {
    match control {
        ConsolePadControl::Note(number) => PadControl::Note(number),
        ConsolePadControl::Controller(number) => PadControl::Controller(number),
    }
}

/// The port a pad was mapped on, or the only one with its name: the same device
/// can have another identity on another computer.
fn resolve_port<'a>(ports: &'a [hex_midi::Port], pad: &ConsolePad) -> Option<&'a hex_midi::Port> {
    let same = ports.iter().find(|port| port.id == pad.port);
    same.or_else(|| {
        let mut named = ports.iter().filter(|port| port.name == pad.port_name);
        named.next().filter(|_| named.next().is_none())
    })
}

/// The pads that can trigger now. The first one wins when two pads end up on
/// the same control.
fn active_pads(project: &Project, ports: &[hex_midi::Port]) -> Vec<(Pad, ConsolePadAction)> {
    let mut active: Vec<(Pad, ConsolePadAction)> = Vec::new();
    for mapped in project.console_pads() {
        if !project.console_pad_target_exists(mapped.action) {
            continue;
        }
        let Some(port) = resolve_port(ports, mapped) else {
            continue;
        };
        let pad = Pad {
            port: port.id,
            channel: mapped.channel,
            control: midi_control(mapped.control),
        };
        if !active.iter().any(|(other, _)| *other == pad) {
            active.push((pad, mapped.action));
        }
    }
    active
}

fn pad_label(pad: &ConsolePad) -> String {
    let channel = pad.channel + 1;
    match pad.control {
        ConsolePadControl::Note(number) => format!("note {number} ch {channel}"),
        ConsolePadControl::Controller(number) => format!("cc {number} ch {channel}"),
    }
}

fn action_label(project: &Project, action: ConsolePadAction) -> String {
    match action {
        ConsolePadAction::LaunchScene(id) => {
            let mut scenes = project.scenes().iter();
            match scenes.find(|scene| scene.id() == id) {
                Some(scene) => format!("launch scene {}", scene.name()),
                None => "launch a removed scene".into(),
            }
        }
        ConsolePadAction::LaunchClip(id) => {
            let mut cells = project.session_cells().iter().map(|cell| cell.content());
            match cells.find(|content| content.clip_id() == Some(id)) {
                Some(SessionCellContent::Midi(clip)) => format!("launch clip {}", clip.name()),
                Some(SessionCellContent::Audio(clip)) => format!("launch clip {}", clip.name()),
                Some(SessionCellContent::Stop) | None => "launch a removed clip".into(),
            }
        }
        ConsolePadAction::LaunchSelected => "launch the selection".into(),
        ConsolePadAction::RecordSelected => "record or finish the selected cell".into(),
        ConsolePadAction::StopSelected => "stop the selected track".into(),
        ConsolePadAction::CancelSelected => "cancel the selected track’s queue".into(),
        ConsolePadAction::StopAll => "stop all clips".into(),
        ConsolePadAction::CancelQueued => "cancel queued launches".into(),
    }
}

impl EditorView {
    /// The menu items that map a pad to `action` and remove it again.
    pub(in crate::editor) fn console_pad_items(
        &self,
        action: ConsolePadAction,
    ) -> Vec<MenuItem<EditorContextAction>> {
        let Some(state) = &self.state else {
            return Vec::new();
        };
        let mut pads = state.project.console_pads().iter();
        let mapped = pads.any(|pad| pad.action == action);
        let item = |label, checked, remove| MenuItem {
            label,
            swatch: None,
            checked,
            action: EditorContextAction::ConsolePad(ConsolePadMenuAction {
                generation: self.project_generation,
                action,
                remove,
            }),
        };
        let mut items = vec![item("map a midi pad…", mapped, false)];
        if mapped {
            items.push(item("remove midi pad", false, true));
        }
        items
    }

    pub(in crate::editor) fn console_pad_item_is_stale(
        &self,
        action: &ConsolePadMenuAction,
    ) -> bool {
        action.generation != self.project_generation
            || self
                .state
                .as_ref()
                .is_none_or(|state| !state.project.console_pad_target_exists(action.action))
    }

    pub(in crate::editor) fn choose_console_pad(
        &mut self,
        chosen: ConsolePadMenuAction,
        cx: &mut Context<Self>,
    ) {
        if self.console_pad_item_is_stale(&chosen) {
            return;
        }
        if chosen.remove {
            self.remove_console_pad(chosen.action);
        } else {
            self.learn_console_pad(chosen.action);
        }
        cx.notify();
    }

    fn remove_console_pad(&mut self, action: ConsolePadAction) {
        let command = ClipCommand::RemoveConsolePad(action);
        self.enqueue(Request::Edit(Command::from(command)));
    }

    /// Give `action` to the next pad that is pressed.
    pub(in crate::editor) fn learn_console_pad(&mut self, action: ConsolePadAction) {
        let input = &mut self.recording.controller_input;
        if !input.has_selected_ports() {
            self.error = Some("choose a midi input before mapping a pad".into());
            return;
        }
        if self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::VerifiedStreaming {
            self.error = Some("midi input is not available for a streamed project".into());
            return;
        }
        input.pads.learning = Some((self.project_generation, action));
        if let Some(handle) = &input.handle {
            handle.learn_pad(true);
        }
    }

    fn cancel_console_pad_learning(&mut self) {
        let input = &mut self.recording.controller_input;
        if input.pads.learning.take().is_some()
            && let Some(handle) = &input.handle
        {
            handle.learn_pad(false);
        }
    }

    /// Consume presses during text entry as well, so they cannot fire on blur.
    pub(in crate::editor) fn drain_console_pads(&mut self, window: &gpui::Window) -> bool {
        let handle = self.recording.controller_input.handle.as_ref();
        let pressed = handle.map_or_else(Vec::new, hex_midi::Handle::take_pressed_pads);
        self.trigger_console_pads(&pressed, window);
        !pressed.is_empty()
    }

    pub(in crate::editor) fn tick_console_pads(&mut self) -> bool {
        let mut changed = false;

        let input = &self.recording.controller_input;
        if let Some((generation, action)) = input.pads.learning {
            let gone = generation != self.project_generation
                || !input.has_selected_ports()
                || self
                    .state
                    .as_ref()
                    .is_none_or(|state| !state.project.console_pad_target_exists(action));
            let learned = input.handle.as_ref();
            let learned = learned.and_then(hex_midi::Handle::take_learned_pad);
            if gone {
                self.cancel_console_pad_learning();
                changed = true;
            } else if let Some(pad) = learned {
                self.learned_console_pad(pad);
                changed = true;
            }
        }
        self.sync_console_pads();
        changed
    }

    fn sync_console_pads(&mut self) {
        let ports = self.recording.controller_input.active_ports();
        let active = match &self.state {
            Some(state) if !state.project.console_pads().is_empty() => {
                active_pads(&state.project, &ports)
            }
            _ => Vec::new(),
        };
        let input = &mut self.recording.controller_input;
        if active == input.pads.active {
            return;
        }
        if let Some(handle) = &input.handle {
            let table: Vec<_> = active.iter().map(|(pad, _)| *pad).collect();
            handle.configure_pads(&table);
        }
        input.pads.active = active;
    }

    fn learned_console_pad(&mut self, pad: Pad) {
        let input = &mut self.recording.controller_input;
        let ports = input.active_ports();
        let Some(port) = ports.iter().find(|port| port.id == pad.port) else {
            // The port left between the press and now. Wait for another press.
            if let Some(handle) = &input.handle {
                handle.learn_pad(true);
            }
            return;
        };
        let Some((_, action)) = input.pads.learning.take() else {
            return;
        };
        let name = &port.name;
        let end = name.floor_char_boundary(hex_project::MAX_CONSOLE_PAD_PORT_BYTES);
        let pad = ConsolePad {
            port: pad.port,
            port_name: name[..end].into(),
            channel: pad.channel,
            control: match pad.control {
                PadControl::Note(number) => ConsolePadControl::Note(number),
                PadControl::Controller(number) => ConsolePadControl::Controller(number),
            },
            action,
        };
        let command = ClipCommand::SetConsolePad(pad);
        self.enqueue(Request::Edit(Command::from(command)));
    }

    /// Do what the pressed pads are mapped to, in the order they were pressed.
    fn trigger_console_pads(&mut self, pressed: &[Pad], window: &gpui::Window) {
        if pressed.is_empty()
            || self.has_strict_blocking_modal()
            || window.context_stack().iter().any(|context| {
                context.contains("hex_text_input")
                    || context.contains("hex_text_editing")
                    || context.contains("hex_numeric_control")
            })
        {
            return;
        }
        let active = &self.recording.controller_input.pads.active;
        let actions: Vec<_> = pressed
            .iter()
            .filter_map(|pad| active.iter().find(|(other, _)| other == pad))
            .map(|(_, action)| *action)
            .collect();
        for action in actions {
            self.trigger_console_action(action);
        }
    }

    pub(super) fn console_pad_rows(&self, cx: &mut Context<Self>) -> Option<Div> {
        let project = &self.state.as_ref()?.project;
        let input = &self.recording.controller_input;
        let ports = input.active_ports();
        let learning = input.pads.learning.map(|(_, action)| action);
        let targets = project.console_pads().iter().map(|pad| pad.action);
        let actions = GENERAL
            .into_iter()
            .chain(targets.filter(|action| !GENERAL.contains(action)));
        let theme = theme::ActiveTheme::get(cx);
        let muted = rgb(theme.color(theme::PaletteRole::Muted));
        let rows = actions.enumerate().map(|(index, action)| {
            let mut pads = project.console_pads().iter();
            let pad = pads.find(|pad| pad.action == action);
            let state = if learning == Some(action) {
                "press a pad…".into()
            } else if let Some(pad) = pad {
                let connected = resolve_port(&ports, pad).is_some();
                let suffix = if connected { "" } else { " · not connected" };
                format!("{}{suffix}", pad_label(pad))
            } else {
                "map…".into()
            };
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    div()
                        .id(("console-pad", index))
                        .debug_selector(move || format!("console-pad-{index}"))
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .justify_between()
                        .gap(px(6.0))
                        .cursor_pointer()
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .child(theme::text(action_label(project, action))),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_color(muted)
                                .child(theme::text(state)),
                        )
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let learning = view.recording.controller_input.pads.learning;
                            if learning.is_some_and(|(_, current)| current == action) {
                                view.cancel_console_pad_learning();
                            } else {
                                view.learn_console_pad(action);
                            }
                            cx.notify();
                        })),
                )
                .children(pad.map(|_| {
                    div()
                        .id(("console-pad-remove", index))
                        .debug_selector(move || format!("console-pad-remove-{index}"))
                        .flex_shrink_0()
                        .cursor_pointer()
                        .child(theme::text("×"))
                        .on_click(cx.listener(move |view, _, _, cx| {
                            view.remove_console_pad(action);
                            cx.notify();
                        }))
                }))
        });
        let rows: Vec<_> = rows.collect();
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(4.0))
                .child(div().text_color(muted).child(theme::text("console pads")))
                .child(
                    div()
                        .id("console-pads")
                        .debug_selector(|| "console-pads".into())
                        .max_h(px(160.0))
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .children(rows),
                ),
        )
    }

    /// Says in the console that a pad is awaited. A click stops waiting.
    pub(in crate::editor) fn console_pad_prompt(
        &self,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<Div>> {
        let (_, action) = self.recording.controller_input.pads.learning?;
        let project = &self.state.as_ref()?.project;
        let label = format!("press a pad to {} · ×", action_label(project, action));
        let accent = theme::control_style(theme::ActiveTheme::get(cx)).accent;
        Some(
            div()
                .id("console-pad-prompt")
                .debug_selector(|| "console-pad-prompt".into())
                .flex_shrink_0()
                .px_1()
                .text_xs()
                .text_color(rgb(accent))
                .cursor_pointer()
                .child(theme::text(label))
                .on_click(cx.listener(|view, _, _, cx| {
                    view.cancel_console_pad_learning();
                    cx.notify();
                })),
        )
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::*;
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    use gpui::{Entity, TestAppContext, VisualTestContext};
    use hex_project::SceneId;

    fn port(id: u32, name: &str) -> hex_midi::Port {
        hex_midi::Port {
            id,
            name: name.into(),
        }
    }

    fn note(port: u32, number: u8) -> Pad {
        Pad {
            port,
            channel: 9,
            control: PadControl::Note(number),
        }
    }

    fn edit(editor: &Entity<EditorView>, visual: &mut VisualTestContext, command: ClipCommand) {
        editor.update(visual, |view, _| {
            assert!(view.enqueue(Request::Edit(Command::from(command))));
        });
        pump(editor, visual);
    }

    fn scene(editor: &Entity<EditorView>, visual: &VisualTestContext, index: usize) -> SceneId {
        editor.read_with(visual, |view, _| {
            view.state.as_ref().unwrap().project.scenes()[index].id()
        })
    }

    fn click(visual: &mut VisualTestContext, id: &'static str) {
        visual.run_until_parked();
        let at = visual.debug_bounds(id).unwrap().center();
        visual.simulate_click(at, gpui::Modifiers::default());
        visual.run_until_parked();
    }

    #[gpui::test]
    fn a_pressed_pad_is_mapped_shown_and_removed(cx: &mut TestAppContext) {
        let (mut visual, editor, _environment, _) = fixture(cx);
        for name in ["intro", "drop"] {
            edit(
                &editor,
                &mut visual,
                ClipCommand::AddScene { name: name.into() },
            );
        }
        let launch = ConsolePadAction::LaunchScene(scene(&editor, &visual, 1));
        editor.update(&mut visual, |view, cx| {
            view.recording.controller_input.selected_port = None;
            view.recording.controller_input.all_ports = false;
            view.learn_console_pad(launch);
            assert!(view.error.take().unwrap().contains("choose a midi input"));
            view.recording.controller_input.selected_port = Some(port(7, "pads"));
            view.mode = crate::editor::EditorMode::Session;
            view.learn_console_pad(launch);
            cx.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("console-pad-prompt").is_some());
        editor.update(&mut visual, |view, _| {
            // A press on a port that is not used is not taken.
            view.learned_console_pad(note(8, 36));
            assert!(view.recording.controller_input.pads.learning.is_some());
            view.learned_console_pad(note(7, 36));
        });
        pump(&editor, &mut visual);
        assert!(visual.debug_bounds("console-pad-prompt").is_none());
        editor.update(&mut visual, |view, _| {
            view.sync_console_pads();
            let active = &view.recording.controller_input.pads.active;
            assert_eq!(active, &[(note(7, 36), launch)]);
        });

        click(&mut visual, "controller-input-menu");
        // The scene comes after the six general actions.
        click(&mut visual, "console-pad-remove-6");
        pump(&editor, &mut visual);
        editor.update(&mut visual, |view, _| {
            let project = &view.state.as_ref().unwrap().project;
            assert!(project.console_pads().is_empty());
            view.sync_console_pads();
            assert!(view.recording.controller_input.pads.active.is_empty());
        });
        // Clicking a row waits for a pad, and clicking it again stops waiting.
        for waiting in [true, false] {
            click(&mut visual, "console-pad-1");
            editor.read_with(&visual, |view, _| {
                let learning = view.recording.controller_input.pads.learning;
                assert_eq!(learning.is_some(), waiting);
            });
        }
    }

    #[gpui::test]
    fn selected_cell_actions_share_the_count_and_respect_text_entry(cx: &mut TestAppContext) {
        use crate::editor::{track_name::Target, worker_ui_fixture};
        cx.update(crate::editor::bind_editor_keys);
        let instrument = hex_project::TrackCommand::InsertTrackWithDevice {
            name: "keys".into(),
            before_track: None,
            slot: hex_project::TrackDeviceSlot::Instrument,
            state: hex_project::test_instrument_state().unwrap(),
        };
        let fixture = worker_ui_fixture::open_with_section_support(
            cx,
            vec![
                Command::from(instrument),
                Command::from(hex_project::TrackCommand::AddReturnTrack {
                    name: "room".into(),
                }),
            ],
            false,
            true,
        );
        let editor = fixture.editor.clone();
        let mut visual = VisualTestContext::from_window(fixture.handle, cx);
        let record = note(7, 36);
        let cancel = Pad {
            control: PadControl::Controller(20),
            ..record
        };
        let track = visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                let project = &view.state.as_ref().unwrap().project;
                let track = project.tracks()[0].id();
                let scene = project.scenes()[0].id();
                view.select_session_cell(track, scene);
                view.focus.focus(window);
                view.toggle_track_arm(track, view.project_generation, false);
                if !view.pre_roll_enabled() {
                    view.toggle_pre_roll();
                }
                cx.notify();
                track
            })
        });
        visual.run_until_parked();
        let press = |visual: &mut VisualTestContext, pad| {
            visual.update(|window, cx| {
                editor.update(cx, |view, cx| {
                    view.recording.controller_input.pads.active = vec![
                        (record, ConsolePadAction::RecordSelected),
                        (cancel, ConsolePadAction::CancelSelected),
                    ];
                    view.trigger_console_pads(&[pad], window);
                    cx.notify();
                })
            });
            visual.run_until_parked();
        };
        let counting = |visual: &VisualTestContext| {
            editor.read_with(visual, |view, _| {
                view.count_remaining().is_some()
                    && view.recording_cell().is_some_and(|(id, _)| id == track)
            })
        };
        press(
            &mut visual,
            Pad {
                channel: 8,
                ..record
            },
        );
        assert!(!counting(&visual));
        press(&mut visual, record);
        assert!(counting(&visual));
        visual.simulate_keystrokes("alt-shift-enter");
        assert!(!counting(&visual));
        visual.simulate_keystrokes("shift-enter");
        assert!(counting(&visual));
        press(&mut visual, cancel);
        assert!(!counting(&visual));
        press(&mut visual, record);
        assert!(counting(&visual));
        visual.simulate_keystrokes("alt-enter");
        assert!(!counting(&visual));

        visual.update(|window, cx| {
            editor.update(cx, |view, cx| {
                view.begin_captured_name(
                    Target::Return(view.state.as_ref().unwrap().project.return_tracks()[0].id()),
                    view.project_generation,
                    view.state.as_ref().unwrap().revision,
                    window,
                    cx,
                );
                cx.notify();
            })
        });
        visual.run_until_parked();
        assert!(visual.update(|window, _| {
            window
                .context_stack()
                .iter()
                .any(|c| c.contains("hex_text_input") || c.contains("hex_text_editing"))
        }));
        press(&mut visual, record);
        assert!(!counting(&visual));
        visual.simulate_keystrokes("shift-enter");
        assert!(!counting(&visual));
    }

    #[gpui::test]
    fn pads_find_their_port_by_name_and_rest_without_a_target(cx: &mut TestAppContext) {
        let (mut visual, editor, _environment, _) = fixture(cx);
        for name in ["intro", "drop"] {
            edit(
                &editor,
                &mut visual,
                ClipCommand::AddScene { name: name.into() },
            );
        }
        let drop = scene(&editor, &visual, 1);
        let launch = ConsolePadAction::LaunchScene(drop);
        for (number, action) in [(36, launch), (37, ConsolePadAction::StopAll)] {
            let pad = ConsolePad {
                port: 7,
                port_name: "pads".into(),
                channel: 9,
                control: ConsolePadControl::Note(number),
                action,
            };
            edit(&editor, &mut visual, ClipCommand::SetConsolePad(pad));
        }
        let active = |visual: &VisualTestContext, ports: &[hex_midi::Port]| {
            editor.read_with(visual, |view, _| {
                active_pads(&view.state.as_ref().unwrap().project, ports)
            })
        };
        let stop = |port| (note(port, 37), ConsolePadAction::StopAll);
        let both = |port| vec![(note(port, 36), launch), stop(port)];
        assert_eq!(active(&visual, &[port(7, "renamed")]), both(7));
        assert_eq!(
            active(&visual, &[port(3, "pads"), port(4, "keys")]),
            both(3)
        );
        assert!(active(&visual, &[port(3, "pads"), port(4, "pads")]).is_empty());
        edit(&editor, &mut visual, ClipCommand::RemoveScene(drop));
        assert_eq!(active(&visual, &[port(7, "pads")]), [stop(7)]);
    }
}
