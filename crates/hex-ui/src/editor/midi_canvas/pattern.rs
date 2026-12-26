//! Clip-local drum programming. Cycle lengths belong to the clip even on silent pads.
//! Every edit expands to ordinary notes in one history transaction. Never fold
//! a lane that has diverged through piano-roll edits or Undo.
use super::*;
use crate::editor::{midi_pending_drag::Frozen, midi_source_controls::SourceValues};
use hex_project::{ClipId, MidiCommand, MidiNote, MidiNoteInsert, MidiNoteUpdate};

const STEP: u64 = BeatTime::ONE.raw() / 4;
const MAX_STEPS: usize = hex_project::MidiSource::MAX_PATTERN_TRIGS as usize;
const PAGE: usize = 16;

#[derive(Default)]
pub(in crate::editor) struct State {
    page: usize,
    drag: Option<Drag>,
}

impl State {
    pub(in crate::editor) fn cancel(&mut self) -> bool {
        self.drag.take().is_some()
    }
}

#[derive(Clone, Copy)]
pub(in crate::editor) struct Trig {
    pitch: u8,
    index: usize,
    velocity: u8,
}

#[derive(Clone, Copy)]
struct Drag {
    clip: ClipId,
    revision: u64,
    trig: Trig,
    y: f32,
    moved: bool,
    velocity: u8,
}

impl Drag {
    fn update(&mut self, y: f32) {
        let delta = self.y - y;
        self.moved |= delta.abs() >= 3.;
        if self.moved {
            self.velocity = (f32::from(if self.trig.velocity == 0 {
                100
            } else {
                self.trig.velocity
            }) + delta.round())
            .clamp(1., 127.) as u8;
        }
    }

    fn result(self) -> Trig {
        let velocity = if self.moved {
            self.velocity
        } else if self.trig.velocity == 0 {
            100
        } else {
            0
        };
        Trig {
            velocity,
            ..self.trig
        }
    }
}

#[derive(Clone, Copy)]
struct Grid {
    start: u64,
    end: u64,
    count: usize,
}

impl Grid {
    fn new(values: SourceValues) -> Option<Self> {
        let (start, end) = if values.looping {
            (values.loop_start, values.loop_end)
        } else {
            (values.source_start, values.clip_end)
        };
        let count = end.checked_sub(start)?.div_ceil(STEP) as usize;
        (end <= values.source_length && (1..=MAX_STEPS).contains(&count)).then_some(Self {
            start,
            end,
            count,
        })
    }

    fn insert(self, pitch: u8, index: usize, velocity: u8) -> MidiNoteInsert {
        let start = self.start + index as u64 * STEP;
        MidiNoteInsert {
            active: true,
            start: BeatTime::from_raw(start),
            duration: BeatTime::from_raw(STEP.min(self.end - start)),
            pitch,
            channel: 0,
            velocity,
        }
    }
}

struct Lane<'a> {
    grid: Grid,
    pitch: u8,
    cells: Vec<Option<&'a MidiNote>>,
    length: usize,
}

impl<'a> Lane<'a> {
    fn read(
        grid: Grid,
        pitch: u8,
        notes: impl Iterator<Item = &'a MidiNote>,
        preferred: Option<usize>,
    ) -> Option<Self> {
        let mut cells = vec![None; grid.count];
        for note in notes {
            let start = note.start().raw();
            if start >= grid.end || start.saturating_add(note.duration().raw()) <= grid.start {
                continue;
            }
            let offset = start.checked_sub(grid.start)?;
            let index = (offset / STEP) as usize;
            // A gate must be representable without erasing timing, overlaps,
            // expression, channel or mute data during a cycle change.
            if !offset.is_multiple_of(STEP)
                || !note.active()
                || note.channel() != 0
                || !note.expression().is_default()
                || !note.expression_points().is_empty()
                || note.duration().raw() > STEP.min(grid.end - start)
                || cells[index].replace(note).is_some()
            {
                return None;
            }
        }
        let length = preferred.unwrap_or(PAGE).min(grid.count);
        let mut lane = Self {
            grid,
            pitch,
            cells,
            length,
        };
        if (length..grid.count).any(|i| lane.velocity(i) != lane.velocity(i % length)) {
            lane.length = grid.count;
        }
        Some(lane)
    }

    fn velocity(&self, i: usize) -> u8 {
        self.cells[i].map_or(0, MidiNote::velocity)
    }

    fn gate(&self, clip: ClipId, trig: Trig) -> Option<MidiCommand> {
        if trig.index >= self.length || self.velocity(trig.index) == trig.velocity {
            return None;
        }
        let mut remove = Vec::new();
        let mut insert = Vec::new();
        let mut notes = Vec::new();
        for i in (trig.index..self.grid.count).step_by(self.length) {
            match (self.cells[i], trig.velocity) {
                (Some(n), 0) => remove.push(n.id()),
                (Some(n), velocity) => notes.push(MidiNoteUpdate {
                    note: n.id(),
                    start: n.start(),
                    duration: n.duration(),
                    pitch: self.pitch,
                    channel: n.channel(),
                    velocity,
                }),
                (None, velocity) => insert.push(self.grid.insert(self.pitch, i, velocity)),
            }
        }
        Some(if notes.is_empty() {
            MidiCommand::EditMidiNotes {
                clip,
                remove,
                insert,
            }
        } else {
            MidiCommand::UpdateMidiNotes { clip, notes }
        })
    }

    fn resize(&self, clip: ClipId, length: usize) -> MidiCommand {
        let mut remove = Vec::new();
        let mut insert = Vec::new();
        for i in length..self.grid.count {
            let velocity = self.velocity(i % length);
            if self.velocity(i) == velocity {
                continue;
            }
            if let Some(note) = self.cells[i] {
                remove.push(note.id())
            }
            if velocity > 0 {
                insert.push(self.grid.insert(self.pitch, i, velocity))
            }
        }
        MidiCommand::SetMidiPatternLength {
            clip,
            pitch: self.pitch,
            trigs: length as u16,
            remove,
            insert,
        }
    }
}

impl EditorView {
    pub(super) fn pattern_available(&self) -> bool {
        self.midi_editor
            .drum_keys
            .as_ref()
            .is_some_and(|keys| keys.pads.iter().any(Option::is_some))
    }

    pub(super) fn pattern_switch(
        &self,
        clip: ClipId,
        enabled: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        self.midi_button(
            theme::action_style(theme::ActiveTheme::get(cx)),
            if enabled { "piano roll" } else { "pattern" },
            if enabled {
                "show piano roll"
            } else {
                "show drum pattern"
            },
            cx.listener(move |v, _, _, cx| {
                if v.detail_clip_id() != Some(clip) || v.edit_pending() {
                    return;
                }
                v.cancel_midi_note_gesture();
                v.enqueue(Request::Edit(
                    MidiCommand::SetMidiPatternMode {
                        clip,
                        enabled: !enabled,
                    }
                    .into(),
                ));
                cx.notify();
            }),
        )
    }

    fn pattern_lane(&self, clip: ClipId, pitch: u8) -> Option<Lane<'_>> {
        let project = &self.state.as_ref()?.project;
        let grid = Grid::new(SourceValues::for_clip(project, clip)?)?;
        let source = project.midi_source(clip)?;
        Lane::read(
            grid,
            pitch,
            source.notes().iter().filter(|n| n.pitch() == pitch),
            source.pattern_length(pitch).map(usize::from),
        )
    }

    fn finish_trig(&mut self, y: f32, cx: &mut Context<Self>) {
        let Some(mut drag) = self.midi_editor.pattern.drag.take() else {
            return;
        };
        cx.notify();
        if self.edit_pending()
            || self.detail_clip_id() != Some(drag.clip)
            || self.state.as_ref().map(|s| s.revision) != Some(drag.revision)
        {
            return;
        }
        drag.update(y);
        let trig = drag.result();
        if let Some(command) = self
            .pattern_lane(drag.clip, trig.pitch)
            .and_then(|lane| lane.gate(drag.clip, trig))
        {
            self.submit_midi_drag_preview(drag.clip, Frozen::Pattern(trig), command.into());
        }
    }
}

impl EditorView {
    pub(super) fn pattern_panel(
        &self,
        clip: ClipId,
        values: SourceValues,
        source: &hex_project::MidiSource,
        cx: &mut Context<Self>,
    ) -> Div {
        use theme::PaletteRole::{Background, Border, Primary, Raised, Surface, Text};
        let theme = theme::ActiveTheme::get(cx);
        let color = |role| rgb(theme.color(role));
        let state = &self.midi_editor.pattern;
        let mut panel = div()
            .flex()
            .flex_col()
            .h(px(self.audio_detail.detail_body_height))
            .min_w_0()
            .bg(color(Surface))
            .text_color(color(Text))
            .text_xs()
            .on_mouse_move(cx.listener(|v, e: &MouseMoveEvent, _, cx| {
                if let Some(drag) = v.midi_editor.pattern.drag.as_mut() {
                    if e.pressed_button == Some(MouseButton::Left) {
                        drag.update(e.position.y.into());
                    } else {
                        v.midi_editor.pattern.cancel();
                    }
                    cx.notify();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|v, e: &gpui::MouseUpEvent, _, cx| {
                    v.finish_trig(e.position.y.into(), cx)
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|v, e: &gpui::MouseUpEvent, _, cx| {
                    v.finish_trig(e.position.y.into(), cx)
                }),
            );
        let mut header = div()
            .h(px(MIDI_TOOLBAR_HEIGHT))
            .flex()
            .items_center()
            .gap_2()
            .px_1()
            .child(self.pattern_switch(clip, true, cx))
            .child(theme::text("pattern · 1/16"));
        let Some(grid) = Grid::new(values) else {
            return panel.child(header).child(theme::text(
                "use a clip range within the source up to 4096 trigs",
            ));
        };
        let page = state.page.min((grid.count - 1) / PAGE);
        let first = page * PAGE;
        let navigation = |label, hint, next| {
            self.midi_button(
                theme::action_style(theme),
                label,
                hint,
                cx.listener(move |v, _, _, cx| {
                    v.midi_editor.pattern.page = next;
                    cx.notify();
                }),
            )
        };
        if page > 0 {
            header = header.child(navigation("‹", "previous trigs", page - 1))
        }
        header = header.child(theme::text(format!(
            "trigs {}–{} / {}",
            first + 1,
            (first + PAGE).min(grid.count),
            grid.count
        )));
        if first + PAGE < grid.count {
            header = header.child(navigation("›", "next trigs", page + 1))
        }
        panel = panel.child(header.child(theme::text(
            "click gate · drag velocity · length repeats from first trig",
        )));
        let Some(keys) = &self.midi_editor.drum_keys else {
            return panel;
        };
        let preview = state
            .drag
            .filter(|d| d.moved)
            .map(Drag::result)
            .or_else(|| self.pending_pattern(clip));
        let mut rows = div()
            .id("drum-pattern")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll();
        let mut by_pitch: [Vec<_>; 128] = std::array::from_fn(|_| Vec::new());
        for note in source.notes() {
            by_pitch[usize::from(note.pitch())].push(note)
        }
        for pad in keys.pads.iter().flatten() {
            let pitch = pad.receive_note;
            let mut row = div().flex().items_center().h(px(32.)).gap_1().px_1().child(
                div()
                    .w(px(108.))
                    .flex_shrink_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(theme::text(format!("{pitch} {}", pad.name))),
            );
            let Some(lane) = Lane::read(
                grid,
                pitch,
                by_pitch[usize::from(pitch)].iter().copied(),
                source.pattern_length(pitch).map(usize::from),
            ) else {
                rows = rows.child(row.child(theme::text("edit complex notes in piano roll")));
                continue;
            };
            let length = lane.length;
            let adjust = |label: &'static str, next: usize| {
                div()
                    .id((label, usize::from(pitch)))
                    .w(px(22.))
                    .h(px(22.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_sm()
                    .bg(color(if next == length { Raised } else { Border }))
                    .text_color(color(if next == length { Primary } else { Text }))
                    .cursor_pointer()
                    .debug_selector(move || format!("pattern-{pitch}-{label}"))
                    .child(theme::text(label))
                    .on_click(cx.listener(move |v, _, _, cx| {
                        if next == length || v.edit_pending() || v.detail_clip_id() != Some(clip) {
                            return;
                        }
                        let Some(current) = v.pattern_lane(clip, pitch) else {
                            return;
                        };
                        if current.length != length || next > current.grid.count {
                            return;
                        }
                        let command = current.resize(clip, next);
                        v.enqueue(Request::Edit(command.into()));
                        cx.notify();
                    }))
            };
            row = row
                .child(adjust("−", length.saturating_sub(1).max(1)))
                .child(
                    div()
                        .w(px(76.))
                        .text_center()
                        .child(theme::text(format!("{length} trigs"))),
                )
                .child(adjust("+", (length + 1).min(grid.count)));
            for (label, preset) in [("2", 2), ("4", 4), ("8", 8), ("16", 16)] {
                if preset <= grid.count {
                    row = row.child(adjust(label, preset));
                }
            }
            for index in first..first + PAGE {
                let mut cell = div()
                    .flex_1()
                    .min_w_0()
                    .h(px(26.))
                    .relative()
                    .rounded_sm()
                    .overflow_hidden();
                if index.is_multiple_of(4) {
                    cell = cell.ml(px(4.))
                }
                if index >= grid.count {
                    row = row.child(cell);
                    continue;
                }
                let local = index % length;
                let velocity = lane.velocity(local);
                let trig = Trig {
                    pitch,
                    index: local,
                    velocity,
                };
                let shown = preview
                    .filter(|t| t.pitch == pitch && t.index == local)
                    .map_or(velocity, |t| t.velocity);
                cell = cell
                    .bg(color(if (index / 4).is_multiple_of(2) {
                        Border
                    } else {
                        Background
                    }))
                    .cursor_pointer()
                    .debug_selector(move || format!("pattern-{pitch}-trig-{index}"))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |v, e: &MouseDownEvent, _, cx| {
                            if v.edit_pending() || v.detail_clip_id() != Some(clip) {
                                return;
                            }
                            let Some(s) = v.state.as_ref() else { return };
                            v.midi_editor.pattern.drag = Some(Drag {
                                clip,
                                revision: s.revision,
                                trig,
                                y: e.position.y.into(),
                                moved: false,
                                velocity,
                            });
                            cx.stop_propagation();
                            cx.notify();
                        }),
                    );
                if index >= length {
                    cell = cell.opacity(0.65)
                }
                if local == 0 {
                    cell = cell.border_l_2().border_color(color(Primary))
                }
                if shown > 0 {
                    cell = cell
                        .child(
                            div()
                                .absolute()
                                .bottom_0()
                                .debug_selector(move || {
                                    format!("pattern-{pitch}-velocity-{index}-{shown}")
                                })
                                .w_full()
                                .h(relative(f32::from(shown) / 127.))
                                .bg(color(Primary)),
                        )
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    div()
                                        .bg(color(Surface))
                                        .rounded_sm()
                                        .px(px(2.))
                                        .child(theme::text(shown.to_string())),
                                ),
                        );
                }
                row = row.child(cell);
            }
            rows = rows.child(row);
        }
        panel.child(rows)
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod tests {
    use super::super::creation_tests::{fixture, pump};
    use super::*;
    use gpui::{Modifiers, TestAppContext};
    use std::num::NonZeroU64;

    #[gpui::test]
    fn programmed_gates_repeat_drag_and_undo_as_midi(cx: &mut TestAppContext) {
        let (mut visual, editor, _env, clip) = fixture(cx);
        let id = NonZeroU64::MIN;
        let rack =
            hex_devices::drum_rack_drop::default_drum_rack_with_empty_pads(id, 36, 4).unwrap();
        let mut state = rack;
        for (pad, name) in [(1, "kick"), (4, "hat")] {
            state = hex_devices::drum_rack_drop::build_pad_instrument_state(
                &state,
                NonZeroU64::new(pad).unwrap(),
                hex_devices::TEST_INSTRUMENT_TYPE_ID,
                Some(name),
            )
            .unwrap();
        }
        editor.update(&mut visual, |v, _| {
            assert!(
                v.enqueue(Request::Edit(
                    hex_project::DeviceCommand::InsertInstrument {
                        track: v.selected_track.unwrap(),
                        state
                    }
                    .into()
                ))
            )
        });
        pump(&editor, &mut visual);
        let click = |visual: &mut gpui::VisualTestContext, id: &'static str| {
            let at = visual
                .debug_bounds(id)
                .unwrap_or_else(|| panic!("missing {id}"))
                .center();
            visual.simulate_click(at, Modifiers::default());
            visual.run_until_parked();
        };
        click(&mut visual, "show drum pattern");
        pump(&editor, &mut visual);
        assert!(visual.debug_bounds("pattern-37-trig-0").is_none());
        click(&mut visual, "pattern-39-trig-1");
        pump(&editor, &mut visual);
        click(&mut visual, "pattern-39-8");
        pump(&editor, &mut visual);
        click(&mut visual, "pattern-36-2");
        pump(&editor, &mut visual);
        editor.update(&mut visual, |v, _| {
            assert!(
                v.enqueue(Request::Edit(
                    MidiCommand::PlaceMidiClip {
                        track: v.selected_track.unwrap(),
                        start: BeatTime::from_quarters(4).unwrap(),
                        length: BeatTime::from_quarters(4).unwrap(),
                    }
                    .into()
                ))
            );
        });
        pump(&editor, &mut visual);
        editor.update(&mut visual, |v, cx| {
            let other = v
                .state
                .as_ref()
                .unwrap()
                .project
                .track(v.selected_track.unwrap())
                .unwrap()
                .midi_clips()[1]
                .id();
            assert_ne!(other, clip);
            v.selected_clip = Some(other);
            cx.notify();
        });
        visual.run_until_parked();
        click(&mut visual, "show drum pattern");
        pump(&editor, &mut visual);
        click(&mut visual, "pattern-36-4");
        pump(&editor, &mut visual);
        click(&mut visual, "show piano roll");
        pump(&editor, &mut visual);
        let other = editor.update(&mut visual, |v, cx| {
            let other = v.detail_clip_id().unwrap();
            assert_eq!(
                v.pattern_lane(v.detail_clip_id().unwrap(), 36)
                    .unwrap()
                    .length,
                4
            );
            v.selected_clip = Some(clip);
            cx.notify();
            other
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("pattern-36-trig-0").is_some());
        click(&mut visual, "pattern-36-trig-0");
        visual.run_until_parked();
        editor.read_with(&visual, |v, _| {
            assert_eq!(v.pending_pattern(clip).unwrap().velocity, 100)
        });
        pump(&editor, &mut visual);
        let check = |visual: &gpui::VisualTestContext, velocity: u8| {
            editor.read_with(visual, |v, _| {
                let notes = v
                    .state
                    .as_ref()
                    .unwrap()
                    .project
                    .midi_source(clip)
                    .unwrap()
                    .notes();
                assert_eq!(notes.iter().filter(|n| n.pitch() == 39).count(), 2);
                let mut hits = notes
                    .iter()
                    .filter(|n| n.pitch() == 36)
                    .map(|n| (n.start().raw(), n.velocity()))
                    .collect::<Vec<_>>();
                hits.sort();
                let expected: Vec<_> = if velocity == 0 {
                    vec![]
                } else {
                    (0..8).map(|i| (i * 2 * STEP, velocity)).collect()
                };
                assert_eq!(hits, expected);
            });
        };
        check(&visual, 100);
        let at = visual.debug_bounds("pattern-36-trig-6").unwrap().center();
        let end = point(at.x, at.y + px(20.));
        visual.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        visual.simulate_mouse_move(end, Some(MouseButton::Left), Modifiers::default());
        visual.simulate_mouse_up(end, MouseButton::Left, Modifiers::default());
        for _ in 0..2 {
            editor.update(&mut visual, |_, cx| cx.notify());
            visual.run_until_parked();
            assert!(visual.debug_bounds("pattern-36-velocity-0-80").is_some());
            assert!(visual.debug_bounds("pattern-36-velocity-14-80").is_some());
        }
        pump(&editor, &mut visual);
        check(&visual, 80);
        click(&mut visual, "pattern-36-trig-10");
        pump(&editor, &mut visual);
        check(&visual, 0);
        editor.update(&mut visual, |v, _| assert!(v.enqueue(Request::Undo)));
        pump(&editor, &mut visual);
        check(&visual, 80);
        editor.update(&mut visual, |v, cx| {
            v.selected_clip = Some(other);
            cx.notify();
        });
        visual.run_until_parked();
        assert!(visual.debug_bounds("midi-note-roll").is_some());
    }
}
