//! Loop position, finished repeats and launch countdowns on Console clips.
use super::*;
use hex_audio::prepared::{SessionRouteOwner, SessionRouteTarget};
use hex_project::{BeatTime, SceneId, SessionCellContent};
use hex_ui_model::loop_progress::{
    LaunchedSource, beat_tenths, beats_until, frame_tenths, tenths_label,
};

/// Room a clip cell keeps free for the repeat count or countdown.
pub(in crate::editor) const LABEL_WIDTH: f32 = 28.0;
const BAR_HEIGHT: f32 = 2.0;
/// Keeps the stop row readouts clear of the stop button.
const STOP_ROW_BUTTON_ROOM: f32 = 28.0;
/// Larger counts would not fit the cell.
const MAX_COUNT: u64 = 999;

/// A painted cell whose clip plays or waits for its launch.
#[derive(Clone, Copy, Debug)]
pub(in crate::editor) struct ConsoleLoopSlot {
    pub(in crate::editor) track: TrackId,
    pub(in crate::editor) scene: SceneId,
    pub(in crate::editor) color: u32,
    pub(in crate::editor) place: ConsoleLoopPlace,
}

#[derive(Clone, Copy, Debug)]
pub(in crate::editor) enum ConsoleLoopPlace {
    /// On the clip, with the distance from the cell's right edge to the label.
    Clip { label_right: f32 },
    /// In the track's stop row, with the clip color behind the playhead.
    StopRow { fill: u32 },
}

#[derive(Clone, Copy, Debug)]
pub(in crate::editor) struct PlacedConsoleLoop {
    slot: ConsoleLoopSlot,
    bounds: Bounds<Pixels>,
    clip_mask: Bounds<Pixels>,
}

/// What one cell shows. The bar is held in whole pixels, so a slow loop only
/// repaints when it visibly moves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::editor) struct ConsoleLoopState {
    pub(in crate::editor) bar: Option<u32>,
    pub(in crate::editor) repeats: u64,
    pub(in crate::editor) launch_in: Option<u64>,
    /// Length of the playing pass, in tenths of a beat.
    pub(in crate::editor) length: Option<u64>,
}

impl ConsoleLoopState {
    fn label(self) -> Option<String> {
        match self.launch_in {
            Some(beats) => Some(format!("-{}", beats.min(MAX_COUNT))),
            None if self.repeats > MAX_COUNT => Some(format!("{MAX_COUNT}+")),
            None if self.repeats > 0 => Some(format!("×{}", self.repeats)),
            None => None,
        }
    }

    fn element(self, slot: ConsoleLoopSlot) -> Div {
        match slot.place {
            ConsoleLoopPlace::Clip { label_right } => self.clip_element(slot, label_right),
            ConsoleLoopPlace::StopRow { fill } => self.stop_row_element(slot, fill),
        }
    }

    /// Finished passes, clip length and a playhead over the part already played.
    fn stop_row_element(self, slot: ConsoleLoopSlot, fill: u32) -> Div {
        let track = slot.track.value();
        let Some(played) = self.bar else {
            return div();
        };
        div()
            .absolute()
            .inset_0()
            .text_xs()
            .text_color(rgb(slot.color))
            .child(
                div()
                    .debug_selector(move || format!("console-track-playhead-{track}"))
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px(played as f32 + 1.0))
                    .bg(gpui::Hsla::from(rgb(fill)).alpha(0.3))
                    .border_r_1()
                    .border_color(rgb(slot.color)),
            )
            .child(
                div()
                    .absolute()
                    .inset_0()
                    .pl(px(STOP_ROW_BUTTON_ROOM))
                    .pr(px(6.0))
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .debug_selector(move || format!("console-track-passes-{track}"))
                            .children(self.label().map(theme::text)),
                    )
                    .children(self.length.map(|length| {
                        div()
                            .debug_selector(move || format!("console-track-length-{track}"))
                            .child(theme::text(tenths_label(length)))
                    })),
            )
    }

    /// Fills a cell-sized box with the bar and label.
    fn clip_element(self, slot: ConsoleLoopSlot, label_right: f32) -> Div {
        let id = (slot.track.value(), slot.scene.value());
        div()
            .absolute()
            .inset_0()
            .text_xs()
            .text_color(rgb(slot.color))
            .children(self.bar.map(|width| {
                div()
                    .debug_selector(move || format!("console-loop-bar-{}-{}", id.0, id.1))
                    .absolute()
                    .left_0()
                    .bottom_0()
                    .w(px(width as f32))
                    .h(px(BAR_HEIGHT))
                    .bg(rgb(slot.color))
            }))
            .children(self.label().map(|label| {
                div()
                    .debug_selector(move || format!("console-loop-label-{}-{}", id.0, id.1))
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .right(px(label_right))
                    .w(px(LABEL_WIDTH))
                    .flex()
                    .items_center()
                    .justify_end()
                    .child(theme::text(label))
            }))
    }
}

/// Isolated overlay for every painted Console cell that plays or waits.
pub(in crate::editor) struct ConsoleLoopsView {
    states: Vec<ConsoleLoopState>,
    slots: Rc<RefCell<PlaybackOverlaySlots>>,
    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) render_count: usize,
}

impl ConsoleLoopsView {
    pub(super) fn new(slots: Rc<RefCell<PlaybackOverlaySlots>>) -> Self {
        Self {
            states: Vec::new(),
            slots,
            #[cfg(all(test, feature = "ui-test-support"))]
            render_count: 0,
        }
    }

    fn sync(&mut self, states: impl Iterator<Item = ConsoleLoopState>) -> bool {
        let mut count = 0;
        let mut changed = false;
        for state in states {
            match self.states.get_mut(count) {
                Some(held) => changed |= std::mem::replace(held, state) != state,
                None => {
                    self.states.push(state);
                    changed = true;
                }
            }
            count += 1;
        }
        changed |= self.states.len() != count;
        self.states.truncate(count);
        changed
    }
}

impl Render for ConsoleLoopsView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        #[cfg(all(test, feature = "ui-test-support"))]
        {
            self.render_count = self.render_count.saturating_add(1);
        }
        let container = div().absolute().inset_0();
        let Ok(slots) = self.slots.try_borrow() else {
            return container;
        };
        container.children(
            slots
                .console_loops
                .iter()
                .zip(&self.states)
                .map(|(placed, state)| {
                    let (mask, bounds) = (placed.clip_mask, placed.bounds);
                    div()
                        .absolute()
                        .left(mask.origin.x)
                        .top(mask.origin.y)
                        .w(mask.size.width)
                        .h(mask.size.height)
                        .overflow_hidden()
                        .child(
                            div()
                                .absolute()
                                .left(bounds.origin.x - mask.origin.x)
                                .top(bounds.origin.y - mask.origin.y)
                                .w(bounds.size.width)
                                .h(bounds.size.height)
                                .child(state.element(placed.slot)),
                        )
                }),
        )
    }
}

impl EditorView {
    /// Shows a cell's playback in the overlay, or in place under a dialog.
    pub(in crate::editor) fn console_loop_slot_or_inline(
        &self,
        slot: ConsoleLoopSlot,
        width: f32,
    ) -> AnyElement {
        if !self.uses_sibling_playback_overlay() {
            let state = self
                .performance_position()
                .map(|position| self.console_loop_state(slot, width, position));
            return state.unwrap_or_default().element(slot).into_any_element();
        }
        let slots = Rc::clone(&self.audio_pub.playback_subviews.slots);
        canvas(
            move |bounds, window, _| {
                if let Ok(mut slots) = slots.try_borrow_mut() {
                    slots.console_loops.push(PlacedConsoleLoop {
                        slot,
                        bounds,
                        clip_mask: window.content_mask().bounds,
                    });
                }
            },
            |_, _, _, _| (),
        )
        .absolute()
        .inset_0()
        .into_any_element()
    }

    pub(in crate::editor) fn sync_console_loops_subview(
        &self,
        cx: &mut Context<Self>,
        notify: bool,
    ) -> bool {
        let subviews = &self.audio_pub.playback_subviews;
        let Ok(slots) = subviews.slots.try_borrow() else {
            return false;
        };
        let position = (!slots.console_loops.is_empty())
            .then(|| self.performance_position())
            .flatten();
        let states = slots.console_loops.iter().map(|placed| {
            position.map_or_else(Default::default, |position| {
                self.console_loop_state(placed.slot, placed.bounds.size.width.into(), position)
            })
        });
        let changed = subviews.console_loops.update(cx, |view, cx| {
            let changed = view.sync(states);
            if changed && notify {
                cx.notify();
            }
            changed
        });
        if changed && notify {
            subviews.mark_tick_activity();
        }
        changed
    }

    fn console_loop_state(
        &self,
        slot: ConsoleLoopSlot,
        width: f32,
        position: crate::editor::midi_cue::PerformancePosition,
    ) -> ConsoleLoopState {
        let route =
            self.session_grid
                .routes
                .entry_for_track(position.snapshot, true, slot.track.value());
        let content = self
            .state
            .as_ref()
            .and_then(|state| state.project.session_cell(slot.track, slot.scene));
        let (Some(route), Some(content)) = (route, content) else {
            return ConsoleLoopState::default();
        };
        let (clip_id, launched, elapsed, length) = match content {
            SessionCellContent::Stop => return ConsoleLoopState::default(),
            SessionCellContent::Midi(clip) => {
                let source = clip.source();
                let end = source.effective_end();
                let launched = if let Some(window) = clip.content_view() {
                    let Ok(length) = window.length() else {
                        return ConsoleLoopState::default();
                    };
                    LaunchedSource {
                        first_pass: length,
                        cycle: source.looping().then_some(length),
                        offset: 0,
                    }
                } else {
                    LaunchedSource {
                        first_pass: end.raw().saturating_sub(source.source_start().raw()),
                        cycle: source
                            .looping()
                            .then(|| end.raw().saturating_sub(source.loop_start().raw())),
                        offset: clip.playback_offset().raw(),
                    }
                };
                let elapsed = route
                    .active_origin
                    .and_then(|origin| origin.elapsed_at(position.beat))
                    .map(BeatTime::raw);
                let length = Some(beat_tenths(launched.pass_length()));
                (clip.id().value(), launched, elapsed, length)
            }
            SessionCellContent::Audio(clip) => {
                let Some(state) = self.state.as_ref() else {
                    return ConsoleLoopState::default();
                };
                let tempo = state.project.tempo_map();
                let launched = if clip.placement().is_some() {
                    let (Ok(first_pass), Ok(cycle)) =
                        (clip.first_pass_frames(tempo), clip.placement_cycle(tempo))
                    else {
                        return ConsoleLoopState::default();
                    };
                    LaunchedSource {
                        first_pass,
                        cycle: cycle.map(|range| range.end() - range.start()),
                        offset: 0,
                    }
                } else {
                    let end = clip
                        .loop_range()
                        .map_or(clip.source_end(), |range| range.end());
                    LaunchedSource {
                        first_pass: end.saturating_sub(clip.source_start()),
                        cycle: clip.loop_range().map(|range| range.end() - range.start()),
                        offset: 0,
                    }
                };
                let elapsed = route
                    .audio_launch_frame
                    .and_then(|launch| position.frame.checked_sub(launch));
                let length = frame_tenths(
                    launched.pass_length(),
                    state.project.sample_rate(),
                    u64::from(tempo.tempo_at(position.beat).micro_bpm()),
                );
                (clip.id().value(), launched, elapsed, length)
            }
        };
        let progress = (route.owner == SessionRouteOwner::Session { clip_id })
            .then_some(elapsed)
            .flatten()
            .and_then(|elapsed| launched.progress(elapsed));
        ConsoleLoopState {
            bar: progress.map(|progress| (progress.fraction * width.max(0.0)) as u32),
            repeats: progress.map_or(0, |progress| progress.repeats),
            launch_in: route
                .pending
                .filter(|pending| pending.target == SessionRouteTarget::Session { clip_id })
                .map(|pending| beats_until(position.beat.raw(), pending.beat_raw)),
            length: progress.and(length),
        }
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod ui_tests;
