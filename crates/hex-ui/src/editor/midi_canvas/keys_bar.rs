//! Piano-roll keyboard strip, audition toggle and toolbar button elements.
use super::*;

pub(in crate::editor) struct DrumKeys {
    owner: (u64, u64, hex_project::TrackId),
    pub(super) pads: Box<[Option<hex_devices::drum_rack_drop::DrumRackPadSummary>; 128]>,
}

pub(in crate::editor) struct Fold {
    original: crate::editor::PitchViewport,
    note_fit: bool,
    rows: Option<(u64, u128)>,
}

impl EditorView {
    pub(super) fn remember_unfolded_rows(&mut self) {
        self.midi_editor.fold = Some(Fold {
            original: self.midi_editor.piano_pitch,
            note_fit: self.midi_editor.piano_pitch_note_fit,
            rows: None,
        });
    }

    pub(super) fn toggle_fold(&mut self) {
        self.cancel_midi_note_gesture();
        self.timeline_nav.zoom_fit.clear_clip();
        if let Some(fold) = self.midi_editor.fold.take() {
            self.midi_editor.piano_pitch = fold.original;
            self.midi_editor.piano_pitch_note_fit = fold.note_fit;
        } else {
            self.remember_unfolded_rows();
        }
    }

    pub(super) fn refresh_fold(
        &mut self,
        revision: u64,
        source: &hex_project::MidiSource,
        ghosts: &[hex_project::MidiNoteInsert],
    ) {
        let editor = &mut self.midi_editor;
        let Some(fold) = &mut editor.fold else { return };
        let pitches = if let Some((previous, pitches)) = fold.rows
            && previous == revision
        {
            pitches
        } else {
            let pitches = if let Some(keys) = &editor.drum_keys {
                keys.pads
                    .iter()
                    .flatten()
                    .fold(0, |mask, pad| mask | (1u128 << pad.receive_note))
            } else if source.notes().is_empty() && ghosts.is_empty() {
                u128::MAX
            } else {
                source
                    .notes()
                    .iter()
                    .map(|n| n.pitch())
                    .chain(ghosts.iter().map(|n| n.pitch))
                    .fold(0, |mask, pitch| mask | (1u128 << pitch))
            };
            fold.rows = Some((revision, pitches));
            pitches
        };
        if pitches != editor.piano_pitch.pitches() {
            editor.piano_pitch = if pitches == u128::MAX {
                fold.original
            } else {
                crate::editor::PitchViewport::folded(pitches, editor.piano_pitch_grid_height)
            };
            editor.piano_pitch_note_fit = pitches == u128::MAX && fold.note_fit;
        }
    }

    // Resolve the retained clip, which may belong to a different track than the selection.
    pub(super) fn refresh_drum_keys(&mut self) -> f32 {
        let rack = self.detail_midi_clip_owner_track().and_then(|id| {
            let snapshot = self.state.as_ref()?;
            let state = snapshot.project.track(id)?.instrument()?.state();
            (state.type_id() == hex_lattice_contract::DRUM_RACK_TYPE_ID)
                .then_some((id, snapshot, state))
        });
        let Some((id, snapshot, state)) = rack else {
            self.midi_editor.drum_keys = None;
            return 38.;
        };
        let owner = (self.project_generation, snapshot.revision, id);
        if self
            .midi_editor
            .drum_keys
            .as_ref()
            .is_none_or(|keys| keys.owner != owner)
        {
            self.midi_editor.drum_keys = hex_devices::drum_rack_drop::pad_summaries(state)
                .ok()
                .map(|pads| {
                    let mut pads = std::rc::Rc::new(pads);
                    crate::editor::device_panel::project_pads(&mut pads, &snapshot.project, id);
                    let mut loaded = Box::new(std::array::from_fn(|_| None));
                    for pad in std::rc::Rc::unwrap_or_clone(pads) {
                        if pad.occupied_type.is_some() {
                            let note = usize::from(pad.receive_note);
                            loaded[note] = Some(pad);
                        }
                    }
                    DrumKeys {
                        owner,
                        pads: loaded,
                    }
                });
        }
        106.
    }

    pub(super) fn piano_keys(&self, width: f32, cx: &mut Context<Self>) -> impl IntoElement {
        let active_theme = theme::ActiveTheme::get(cx);
        let viewport = self.midi_editor.piano_pitch;
        let held = self.midi_live_pitches();
        let entity = cx.entity();
        let input = self.piano_pitch_input(cx);
        let pointer_layer = input.pointer_layer();
        let mut keys = input
            .handle(
                "midi-piano-keys".into(),
                hex_widgets::SplitterHandleConfig::thin(
                    hex_widgets::SplitterAxis::Horizontal,
                    active_theme.color(theme::PaletteRole::Surface),
                ),
            )
            .relative()
            .w(px(width))
            .mt(px(NOTE_GRID_BORDER))
            .h(px(self.piano_grid_height()))
            .flex_shrink_0();
        for pitch in viewport.coverage().rev() {
            let Some((top, bottom)) = viewport.visible_row(pitch) else {
                continue;
            };
            let black = matches!(pitch % 12, 1 | 3 | 6 | 8 | 10);
            let is_c = pitch % 12 == 0;
            let drum = self
                .midi_editor
                .drum_keys
                .as_ref()
                .and_then(|keys| keys.pads[usize::from(pitch)].as_ref());
            let marker = drum
                .and_then(|pad| pad.color.checked_sub(1))
                .and_then(|index| hex_project::ElementColor::TRACK_CHOICES.get(usize::from(index)));
            let label = if let Some(pad) = drum {
                pad.name.clone()
            } else if is_c {
                format!("c{} {}", i16::from(pitch) / 12 - 2, pitch)
            } else {
                pitch.to_string()
            };
            keys = keys.child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(relative(top))
                    .h(relative(bottom - top))
                    .flex()
                    .items_center()
                    .pl(px(2.0))
                    .text_size(px(if drum.is_some() { 9. } else { 7. }))
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .debug_selector(move || format!("midi-piano-key-{pitch}"))
                    .text_color(rgb(if held[usize::from(pitch)] {
                        active_theme.color(theme::PaletteRole::Background)
                    } else if drum.is_some() {
                        active_theme.color(theme::PaletteRole::Primary)
                    } else if black {
                        active_theme.color(theme::PaletteRole::Muted)
                    } else {
                        active_theme.color(theme::PaletteRole::Text)
                    }))
                    .bg(rgb(if held[usize::from(pitch)] {
                        active_theme.color(theme::PaletteRole::Primary)
                    } else if black {
                        active_theme.color(theme::PaletteRole::Background)
                    } else {
                        active_theme.color(theme::PaletteRole::Raised)
                    }))
                    .border_b_1()
                    .border_color(rgb(active_theme.color(theme::PaletteRole::Border)))
                    .when_some(marker, |key, colour| {
                        key.child(
                            hex_widgets::device_identity_marker(
                                theme::element_colors(active_theme, *colour).accent,
                            )
                            .mr(px(3.))
                            .flex_shrink_0(),
                        )
                    })
                    .child(theme::text(label)),
            );
        }
        keys.children([pointer_layer]).child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    let wheel_entity = entity.clone();
                    window.on_mouse_event(move |event: &ScrollWheelEvent, phase, _, cx| {
                        if !phase.capture() || !bounds.contains(&event.position) {
                            return;
                        }
                        // The keyboard owns only the pitch axis: Alt zooms it and a
                        // plain wheel scrolls it; time pan and Cmd zoom are ignored.
                        let (zoom, delta) =
                            match crate::editor::midi_wheel::resolve(
                                event.modifiers,
                                event.delta,
                                event.physical_delta(),
                            ) {
                                Some(crate::editor::midi_wheel::WheelNav::ZoomPitch(delta)) => {
                                    (true, delta)
                                }
                                Some(crate::editor::midi_wheel::WheelNav::Scroll {
                                    pitch, ..
                                }) if pitch != 0.0 => (false, pitch),
                                _ => return,
                            };
                        cx.stop_propagation();
                        wheel_entity.update(cx, |view, cx| {
                            let canvas = gesture_bounds_from(bounds);
                            let changed = if zoom {
                                view.zoom_piano_pitch_wheel_at(
                                    canvas,
                                    f32::from(event.position.y),
                                    delta,
                                )
                            } else {
                                view.scroll_piano_wheel(canvas, delta, 0.0)
                            };
                            if changed {
                                cx.notify();
                            }
                        });
                    });
                },
            )
            .absolute()
            .size_full(),
        )
    }

    pub(super) fn midi_audition_button(&self, cx: &mut Context<Self>) -> gpui::Stateful<Div> {
        const HINT: &str =
            "toggle note audition · selection plays up to 17 notes · live midi stays connected";
        let active_theme = theme::ActiveTheme::get(cx);
        let style =
            crate::editor::clip_chrome::mode_style(active_theme, self.midi_editor.audition.enabled);
        let ink = style.text;
        hex_widgets::action_surface(style)
            .id(HINT)
            .debug_selector(|| HINT.into())
            .w(px(25.0))
            .h(px(22.0))
            .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
            .children([gpui::svg()
                .path("icons/midi/audition.svg")
                .size(px(14.0))
                .text_color(rgb(ink))
                .debug_selector(|| "midi-audition-speaker".into())])
            .tooltip(|_, cx| {
                cx.new(|_| crate::editor::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: HINT.into(),
                })
                .into()
            })
            .on_click(cx.listener(|v, _, window, cx| {
                v.midi_editor.audition.enabled = !v.midi_editor.audition.enabled;
                v.cancel_midi_audition();
                if v.midi_editor.audition.enabled {
                    v.recording.computer_keyboard.suspended = false;
                    v.wake_poll();
                }
                v.midi_editor.focus.focus(window);
                cx.notify();
            }))
    }

    pub(in crate::editor) fn midi_button(
        &self,
        style: hex_widgets::ActionStyle,
        label: &'static str,
        tooltip: &'static str,
        click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    ) -> gpui::Stateful<Div> {
        self.midi_button_with_id(style, tooltip, label, tooltip, click)
    }

    pub(in crate::editor) fn midi_button_with_id(
        &self,
        style: hex_widgets::ActionStyle,
        id: &'static str,
        label: &'static str,
        tooltip: &'static str,
        click: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static,
    ) -> gpui::Stateful<Div> {
        let button = hex_widgets::action(theme::text(label), style)
            .id(id)
            .min_w(px(22.0))
            .px(px(5.))
            .rounded(px(hex_widgets::TOGGLE_CORNER_RADIUS))
            .h(px(22.0))
            .text_xs()
            .tooltip(move |_, cx| {
                cx.new(|_| crate::editor::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::Identification,
                    description: tooltip.into(),
                })
                .into()
            })
            .on_click(click);
        #[cfg(feature = "ui-test-support")]
        let button = button.debug_selector(move || tooltip.into());
        button
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use crate::editor::midi_canvas::creation_tests::{fixture, pump};
    use gpui::{TestAppContext, px};
    use hex_session::service::Request;
    use std::num::NonZeroU64;

    fn fold(visual: &mut gpui::VisualTestContext) {
        let button = visual.debug_bounds("fold notes").unwrap();
        visual.simulate_click(button.center(), gpui::Modifiers::default());
        visual.run_until_parked();
    }

    #[gpui::test]
    fn fold_uses_played_pitches_and_restores_the_original_view(cx: &mut TestAppContext) {
        use crate::editor::midi_canvas::creation_tests::double_down;
        let (mut visual, editor, _env, _) = fixture(cx);
        let original = editor.read_with(&visual, |v, _| v.midi_editor.piano_pitch);
        fold(&mut visual);
        assert!(visual.debug_bounds("midi-piano-key-60").is_some());
        fold(&mut visual);
        for (index, pitch) in [51, 68, 51].into_iter().enumerate() {
            if index == 2 {
                fold(&mut visual);
                assert!(visual.debug_bounds("midi-piano-key-60").is_none());
                assert!(visual.debug_bounds("midi-piano-key-68").is_some());
            }
            let key = visual
                .debug_bounds(if pitch == 51 {
                    "midi-piano-key-51"
                } else {
                    "midi-piano-key-68"
                })
                .unwrap();
            let roll = visual.debug_bounds("midi-note-roll").unwrap();
            let at = gpui::point(
                roll.left() + roll.size.width * (0.2 + 0.3 * index as f32),
                key.center().y,
            );
            double_down(&mut visual, at, gpui::Modifiers::default());
            visual.simulate_mouse_up(at, gpui::MouseButton::Left, gpui::Modifiers::default());
            pump(&editor, &mut visual);
        }
        fold(&mut visual);
        editor.read_with(&visual, |view, _| {
            assert_eq!(view.midi_editor.piano_pitch, original);
            assert_eq!(
                view.midi_clip()
                    .unwrap()
                    .notes()
                    .iter()
                    .map(|n| n.pitch())
                    .collect::<Vec<_>>(),
                [51, 68, 51]
            );
        });
    }

    #[gpui::test]
    fn folded_empty_rack_tracks_channel_load_rename_and_undo(cx: &mut TestAppContext) {
        use hex_project::{DeviceCommand, TrackCommand};
        let (mut visual, editor, _env, _) = fixture(cx);
        let rack = editor.read_with(&visual, |v, _| v.selected_track.unwrap());
        let registry = hex_devices::native_instrument_registry().unwrap();
        let state = registry
            .default_state(hex_lattice_contract::DRUM_RACK_TYPE_ID)
            .unwrap();
        editor.update(&mut visual, |v, _| {
            assert!(v.enqueue(Request::Edit(
                DeviceCommand::InsertInstrument { track: rack, state }.into()
            )))
        });
        pump(&editor, &mut visual);
        fold(&mut visual);
        assert!(visual.debug_bounds("midi-piano-key-60").is_none());
        assert!(visual.debug_bounds("no-loaded-pads").is_some());
        editor.update(&mut visual, |v, _| {
            assert!(
                v.enqueue(Request::Edit(
                    TrackCommand::InsertDrumPad {
                        rack,
                        receive_note: 36,
                        play_note: 60,
                        name: "kick".into(),
                        state: registry
                            .default_state(hex_devices::TEST_INSTRUMENT_TYPE_ID)
                            .unwrap(),
                    }
                    .into()
                ))
            )
        });
        pump(&editor, &mut visual);
        assert!(visual.debug_bounds("midi-piano-key-36").is_some());
        assert!(visual.debug_bounds("no-loaded-pads").is_none());
        let track = editor.read_with(&visual, |v, _| {
            v.state
                .as_ref()
                .unwrap()
                .project
                .drum_pad_track(rack, 36)
                .unwrap()
                .id()
        });
        editor.update(&mut visual, |v, _| {
            assert!(
                v.enqueue(Request::Edit(
                    TrackCommand::RenameTrack {
                        track,
                        name: "thump".into()
                    }
                    .into()
                ))
            )
        });
        pump(&editor, &mut visual);
        for name in ["thump", "kick"] {
            editor.update(&mut visual, |v, _| {
                let keys = v.midi_editor.drum_keys.as_ref().unwrap();
                assert_eq!(keys.pads[36].as_ref().unwrap().name, name);
                assert!(v.enqueue(Request::Undo));
            });
            pump(&editor, &mut visual);
        }
        assert!(visual.debug_bounds("no-loaded-pads").is_some());
    }

    #[gpui::test]
    fn drum_keys_follow_clip_instrument_and_history(cx: &mut TestAppContext) {
        let (mut visual, editor, _env, _) = fixture(cx);
        let width = visual.debug_bounds("midi-piano-keys").unwrap().size.width;
        let id = NonZeroU64::MIN;
        let rack =
            hex_devices::drum_rack_drop::default_drum_rack_with_empty_pads(id, 60, 2).unwrap();
        let state = hex_devices::drum_rack_drop::build_pad_instrument_state(
            &rack,
            id,
            hex_devices::TEST_INSTRUMENT_TYPE_ID,
            Some("bell"),
        )
        .unwrap();
        let state = hex_devices::drum_rack_drop::edit_group(
            &state,
            1u128 << 60,
            hex_devices::drum_rack_drop::PadGroupEdit::Color(3),
        )
        .unwrap();
        editor.update(&mut visual, |view, _| {
            assert!(view.enqueue(Request::Edit(hex_project::Command::from(
                hex_project::DeviceCommand::InsertInstrument {
                    track: view.selected_track.unwrap(),
                    state,
                }
            ))));
        });
        pump(&editor, &mut visual);
        editor.read_with(&visual, |view, _| {
            let keys = view.midi_editor.drum_keys.as_ref().unwrap();
            let bell = keys.pads[60].as_ref().unwrap();
            assert_eq!(bell.name, "bell");
            assert_eq!(bell.color, 3);
            assert!(keys.pads[61].is_none());
        });
        let keys = visual.debug_bounds("midi-piano-keys").unwrap();
        let roll = visual.debug_bounds("midi-note-roll").unwrap();
        let ruler = visual.debug_bounds("midi-source-ruler").unwrap();
        let lane = visual.debug_bounds("midi-velocity-lane").unwrap();
        assert_eq!(lane.left(), roll.left());
        assert_eq!(lane.size.width, roll.size.width);
        assert!(keys.size.width > width);
        assert!((ruler.left() - roll.left()).abs() <= px(1.));
        fold(&mut visual);
        assert!(visual.debug_bounds("midi-piano-key-60").is_some());
        assert!(visual.debug_bounds("midi-piano-key-61").is_none());
        assert!(visual.debug_bounds("midi-piano-key-59").is_none());
        editor.update(&mut visual, |view, _| assert!(view.enqueue(Request::Undo)));
        pump(&editor, &mut visual);
        assert!(visual.debug_bounds("midi-piano-key-61").is_some());
        assert_eq!(
            visual.debug_bounds("midi-piano-keys").unwrap().size.width,
            width
        );
        editor.read_with(&visual, |view, _| {
            assert!(view.midi_editor.drum_keys.is_none())
        });
    }
}
