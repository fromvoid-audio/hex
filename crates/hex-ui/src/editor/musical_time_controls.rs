//! Editor controls for arrangement snap density and meter.
use super::musical_time::AdaptiveGridDensity;
use crate::theme;
use gpui::{Context, Div, Window, div, prelude::*, px};
use hex_project::{BeatTime, Command, Meter};
use hex_session::service::Request;

impl super::EditorView {
    /// Context-menu and keyboard density share the arranger resolver. Piano-roll
    /// MidiGrid remains its independent fixed-note policy. No captured edit is changed.
    pub(super) fn set_adaptive_grid_density(&mut self, density: AdaptiveGridDensity) {
        self.timeline_nav.snap_grid = self.timeline_nav.snap_grid.with_density(density);
        self.status = format!("arranger · {}", density.label());
    }

    pub(super) fn step_adaptive_grid_density(&mut self, coarser: bool) {
        if self.mode == super::EditorMode::Arrangement {
            self.set_adaptive_grid_density(self.timeline_nav.snap_grid.density().stepped(coarser));
        }
    }

    pub(super) fn toggle_snap_grid(&mut self) {
        self.timeline_nav.snap_grid = self.timeline_nav.snap_grid.toggled();
        self.status = format!("arranger · snap {}", self.timeline_nav.snap_grid.label());
    }

    pub(super) fn cursor_beat(&self) -> Option<BeatTime> {
        let state = self.state.as_ref()?;
        let beat = state
            .project
            .tempo_map()
            .frame_to_beat(self.cursor_position())
            .ok()?;
        beat.snap_to(BeatTime::ONE).ok()
    }

    fn time_edit_admitted(&self) -> bool {
        !self.persistence.opening_project
            && !self.persistence.close_prompt_open
            && self.worker_requests_pending == 0
            && self.pending_requests.is_empty()
    }

    pub(super) fn cycle_meter(&mut self) {
        if !self.time_edit_admitted() {
            self.error = Some("meter edit waits for pending project work".into());
            return;
        }
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let Some(beat) = self.cursor_beat() else {
            self.error = Some("meter point unavailable at this cursor position".into());
            return;
        };
        let current = state.project.meter_map().meter_at(beat);
        let signature = match (current.numerator(), current.denominator()) {
            (4, 4) => (3, 4),
            (3, 4) => (6, 8),
            (6, 8) => (5, 4),
            _ => (4, 4),
        };
        let Ok(meter) = Meter::new(signature.0, signature.1) else {
            self.error = Some("meter point unavailable".into());
            return;
        };
        self.enqueue(Request::Edit(Command::from(
            hex_project::TrackCommand::SetMeterPoint { beat, meter },
        )));
    }

    pub(super) fn time_controls(&self, cx: &mut Context<Self>) -> Div {
        let Some(state) = self.state.as_ref() else {
            return div().w(px(self.track_header_width())).flex_shrink_0();
        };
        let beat = self.cursor_beat();
        let meter_label = beat.map_or_else(
            || "—".into(),
            |beat| {
                let meter = state.project.meter_map().meter_at(beat);
                format!("{}/{}", meter.numerator(), meter.denominator())
            },
        );
        div()
            .w(px(self.track_header_width()))
            .h_full()
            .flex_shrink_0()
            .px_2()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(6.0))
            .child(self.time_button(
                &meter_label,
                "cycle meter at cursor snapped quarter · 4/4, 3/4, 6/8, 5/4",
                // Device gestures repeatedly queue edits. Only check admission on click.
                beat.is_some(),
                |view, _, _| view.cycle_meter(),
                cx,
            ))
            .child(self.waveform_zoom_control(cx))
    }

    fn time_button(
        &self,
        label: &str,
        description: &'static str,
        meter_available: bool,
        handler: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        hex_widgets::action(theme::text(label), theme::action_style(&*cx))
            .id(description)
            .debug_selector(|| "arrangement-meter".into())
            .px_1()
            .whitespace_nowrap()
            .h(px(super::arrangement::ARRANGEMENT_RULER_CONTROL_HEIGHT))
            .text_xs()
            .opacity(if meter_available { 1.0 } else { 0.45 })
            .tooltip(move |_, cx| {
                cx.new(|_| super::transport::MiniTooltip {
                    kind: crate::tooltips::Kind::control("cycle meter at cursor"),
                    description: description.into(),
                })
                .into()
            })
            .on_click(cx.listener(move |view, _, window, cx| {
                handler(view, window, cx);
                cx.notify();
            }))
    }
}
