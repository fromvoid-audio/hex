//! Track stop buttons: one in every empty cell and a pinned row above the mixer.

use super::super::*;
use crate::editor::playback_subviews::{ConsoleLoopPlace, ConsoleLoopSlot};
use hex_ui_model::console_mixer_layout::STOP_ROW_HEIGHT;

impl EditorView {
    pub(in crate::editor::session_grid) fn stop_console_track(
        &mut self,
        track: TrackId,
        revision: u64,
    ) {
        self.queue_session_command(
            SessionPlaybackCommand::StopTrack {
                track,
                quantization: self.session_grid.quantization,
            },
            revision,
        );
    }

    /// Stops the track and nothing else: the selection and the cell behind the
    /// button keep their state, and a double-click on it creates no clip.
    pub(in crate::editor::session_grid) fn console_stop_button(
        &self,
        track: TrackId,
        name: String,
        (revision, generation): (u64, u64),
        color: theme::PaletteRole,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let active_theme = theme::ActiveTheme::get(cx);
        let selector = name.clone();
        self.session_icon(
            active_theme,
            "■",
            "stop track",
            ElementId::Name(name.into()),
            cx.listener(move |view, _, window, cx| {
                cx.stop_propagation();
                if view.finish_cell_recording_on(track) {
                    view.focus.focus(window);
                } else if view.session_callback_current(revision, generation) {
                    view.focus.focus(window);
                    view.stop_console_track(track, revision);
                }
                cx.notify();
            }),
        )
        .size(px(19.0))
        .text_color(rgb(theme::color_in(active_theme, color)))
        .debug_selector(move || selector)
    }

    /// The stop button of an empty cell while its track is armed. It keeps
    /// working during the take, which otherwise holds back edits.
    pub(in crate::editor::session_grid) fn console_record_button(
        &self,
        track: TrackId,
        scene: SceneId,
        generation: u64,
        live_notes: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let recording = self.recording_cell() == Some((track, scene));
        let name = format!("console-record-cell-{}-{}", track.value(), scene.value());
        let selector = name.clone();
        let button = self
            .session_icon(
                active_theme,
                "●",
                if recording {
                    "finish recording and play the clip"
                } else {
                    "record a new clip"
                },
                ElementId::Name(name.into()),
                cx.listener(move |view, _, window, cx| {
                    cx.stop_propagation();
                    if view.project_generation == generation
                        && view.cell_still_contains(track, scene, CellExpectation::Empty)
                    {
                        view.focus.focus(window);
                        let starting = view.recording_cell().is_none();
                        view.toggle_cell_recording(track, scene);
                        if starting
                            && view.recording_cell() == Some((track, scene))
                            && view.focus_clip_details(window, cx)
                        {
                            view.select_session_cell(track, scene);
                            view.audio_detail.automation = None;
                            view.audio_detail.clip_view_open = true;
                        }
                    }
                    cx.notify();
                }),
            )
            .size(px(19.0))
            .when(recording, |button| {
                button.text_color(rgb(theme::color_in(
                    active_theme,
                    theme::PaletteRole::Recording,
                )))
            })
            .debug_selector(move || selector);
        div()
            .flex()
            .items_center()
            .gap_1()
            .child(button)
            .when(recording && !live_notes, |row| {
                row.child(theme::text("recording"))
            })
    }

    /// Stays in place while the scenes scroll. Groups have no clip of their own.
    pub(in crate::editor::session_grid) fn console_stop_row(
        &self,
        context: &SessionRowContext,
        cx: &mut Context<Self>,
    ) -> Div {
        let active_theme = theme::ActiveTheme::get(cx);
        let color = |role| theme::color_in(active_theme, role);
        let border = rgb(color(theme::PaletteRole::Border));
        let width = context.column_width;
        let mut row = div()
            .w_full()
            .h_full()
            .flex()
            .when(context.scroll_sub_px > 0.0, |row| {
                row.ml(px(-context.scroll_sub_px))
            });
        let tracks = self
            .state
            .as_ref()
            .map_or(&[][..], |state| state.project.tracks());
        for column in context.page.displayed_columns() {
            let width = column.map_or(width, |column| self.console_track_width(column.id));
            let track = column.and_then(|column| {
                tracks
                    .get(column.index)
                    .filter(|track| track.id() == column.id)
            });
            let Some(track) = track.filter(|track| !track.is_drum_pad()) else {
                row = row.child(pending_device_column(active_theme, width));
                continue;
            };
            let id = track.id();
            let cell = div()
                .debug_selector(move || format!("console-stop-row-{}", id.value()))
                .relative()
                .w(px(width))
                .h_full()
                .flex_shrink_0()
                .flex()
                .items_center()
                .px(px(6.0))
                .when(
                    width == crate::editor::console_mixer_resize::BUTTON_WIDTH,
                    |cell| cell.px_0().justify_center(),
                )
                .border_l_1()
                .border_color(border);
            if track.is_group() {
                row = row.child(cell);
                continue;
            }
            let route = self.route_entry_for_track(
                id.value(),
                context.route_snapshot,
                context.routes_ready,
            );
            let stopping = route
                .and_then(|route| route.pending)
                .is_some_and(|pending| pending.target == SessionRouteTarget::Silence);
            let playing = route.and_then(|route| self.playing_cell_scene(id, route.owner));
            let role = if stopping {
                theme::PaletteRole::Secondary
            } else if playing.is_some() {
                theme::PaletteRole::Text
            } else {
                theme::PaletteRole::Muted
            };
            let slot = playing
                .filter(|_| width >= hex_ui_model::console_mixer_layout::MIN_COLUMN_WIDTH)
                .map(|scene| ConsoleLoopSlot {
                    track: id,
                    scene,
                    color: color(theme::PaletteRole::Text),
                    place: ConsoleLoopPlace::StopRow {
                        fill: theme::element_colors(active_theme, track.color()).accent,
                    },
                });
            row = row.child(
                cell.child(self.console_stop_button(
                    id,
                    format!("console-stop-track-{}", id.value()),
                    (context.revision, context.generation),
                    role,
                    cx,
                ))
                .children(slot.map(|slot| {
                    div()
                        .absolute()
                        .inset_0()
                        .child(self.console_loop_slot_or_inline(slot, width))
                })),
            );
        }
        let main = div()
            .w(px(SCENE_HEADER_WIDTH))
            .h_full()
            .flex_shrink_0()
            .border_l_1()
            .border_color(border);
        crate::editor::console_columns::pinned_row(row, context.return_width, main, STOP_ROW_HEIGHT)
            .debug_selector(|| "console-stop-row".into())
            .bg(rgb(color(theme::PaletteRole::Surface)))
            .border_t_1()
            .border_color(border)
    }

    fn playing_cell_scene(&self, track: TrackId, owner: SessionRouteOwner) -> Option<SceneId> {
        let SessionRouteOwner::Session { clip_id } = owner else {
            return None;
        };
        let cells = self.state.as_ref()?.project.session_cells();
        cells
            .iter()
            .find(|cell| {
                cell.track() == track && cell.clip_id().is_some_and(|clip| clip.value() == clip_id)
            })
            .map(|cell| cell.scene())
    }
}
