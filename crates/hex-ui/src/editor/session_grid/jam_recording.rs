//! Record launches and stops from the console into the arrangement.
use super::*;
use hex_audio::prepared::{
    SessionRouteEntry, SessionRouteOwner, SessionRouteSnapshot, Status, TransportObservation,
};
use hex_engine::AppliedSessionRouteTarget;
use hex_project::{BeatTime, Project, TrackId, grid_beat_at_frame};
use hex_session::session_performance::{
    DeliveredRouteTransition, SessionPerformanceCapture, SessionPerformanceClock,
    SessionPerformanceStart, SessionPerformanceTake,
};
use std::sync::atomic::Ordering::Acquire;

#[derive(Default)]
pub(in crate::editor) struct JamRecorder {
    phase: Phase,
    generation: u64,
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    /// Recording starts with playback.
    Waiting(Waiting),
    Recording(Box<SessionPerformanceCapture>),
    /// Finished, but writing it would replace arrangement clips.
    Confirming(Box<SessionPerformanceCapture>),
}

#[derive(Default)]
struct Waiting {
    /// Performance and Arrangement frame where the transport last stood still.
    stopped_at: Option<(u64, u64)>,
    /// The last transport run seen playing.
    run: Option<u64>,
    /// Transitions delivered since the transport last stood still.
    events: Vec<DeliveredRouteTransition>,
    overflowed: bool,
}

impl JamRecorder {
    pub(super) fn is_recording(&self) -> bool {
        matches!(self.phase, Phase::Waiting(_) | Phase::Recording(_))
    }

    pub(super) fn needs_confirmation(&self) -> bool {
        matches!(self.phase, Phase::Confirming(_))
    }
}

/// The playing transport, or `None` when it is stopped or was read mid-change.
fn playing_clock(status: &Status, output_identity: u64) -> Option<SessionPerformanceClock> {
    let transport_epoch = status.transport_epoch.load(Acquire);
    let seen = status.transport_observation()?;
    (seen.playing && status.transport_epoch.load(Acquire) == transport_epoch).then_some(
        SessionPerformanceClock {
            output_identity,
            transport_epoch,
            performance_frame: seen.performance_frame,
            content_frame: seen.arrangement_frame,
            loop_region: seen.loop_state.and_then(|state| state.active_region),
        },
    )
}

/// Move a clock back to where the transport stood still, so that a recording
/// armed before Play starts with the first frame. A position more than a second
/// away was not where playback started.
fn from_stopped_position(
    clock: SessionPerformanceClock,
    stopped_at: Option<(u64, u64)>,
    sample_rate: u32,
) -> SessionPerformanceClock {
    let Some((performance_frame, content_frame)) = stopped_at else {
        return clock;
    };
    let played = clock.content_frame.checked_sub(content_frame);
    match played.filter(|played| *played <= u64::from(sample_rate)) {
        Some(played) if clock.performance_frame.checked_sub(played) == Some(performance_frame) => {
            SessionPerformanceClock {
                performance_frame,
                content_frame,
                ..clock
            }
        }
        // Playing from the stopped position can also restart the performance clock.
        Some(played) if clock.performance_frame == clock.content_frame => SessionPerformanceClock {
            performance_frame: clock.performance_frame - played,
            content_frame,
            ..clock
        },
        _ => clock,
    }
}

fn applied_target(
    entry: &SessionRouteEntry,
    project: &Project,
) -> Option<AppliedSessionRouteTarget> {
    Some(match entry.owner {
        SessionRouteOwner::Arrangement => AppliedSessionRouteTarget::Arrangement,
        SessionRouteOwner::Silence => AppliedSessionRouteTarget::Silence,
        SessionRouteOwner::Session { clip_id } => {
            let clip = project
                .session_cells()
                .iter()
                .filter_map(|cell| cell.clip_id())
                .find(|clip| clip.value() == clip_id)?;
            match (entry.active_origin, entry.audio_launch_frame) {
                (Some(origin), _) => AppliedSessionRouteTarget::SessionMidi { clip, origin },
                (None, Some(launch_frame)) => {
                    AppliedSessionRouteTarget::SessionAudio { clip, launch_frame }
                }
                (None, None) => return None,
            }
        }
    })
}

/// "bars 2 to 9", counting the last bar the take touches.
fn bar_range(project: &Project, take: &SessionPerformanceTake) -> Option<String> {
    let (start, end) = take.range()?;
    let bar = |frame| {
        let beat = grid_beat_at_frame(project.tempo_map(), frame).ok()?;
        Some(project.meter_map().position(beat).ok()?.bar())
    };
    let (first, last) = (bar(start)?, bar(end.saturating_sub(1))?);
    Some(if first == last {
        format!("bar {first}")
    } else {
        format!("bars {first} to {last}")
    })
}

impl EditorView {
    /// The record button, or the choice that a finished recording waits for.
    pub(super) fn jam_recording_controls(
        &self,
        theme: impl theme::ThemeSource + Copy,
        cx: &mut Context<Self>,
    ) -> Div {
        let row = div().flex().flex_shrink_0().items_center().gap_1();
        if self.session_grid.jam.needs_confirmation() {
            return row
                .child(
                    self.session_icon(
                        theme,
                        "✓",
                        "write the jam and replace the clips under it",
                        "session-jam-replace",
                        cx.listener(|view, _, _, cx| {
                            view.replace_with_jam_recording();
                            cx.notify();
                        }),
                    )
                    .debug_selector(|| "session-jam-replace".into()),
                )
                .child(self.discard_jam_button(theme, cx));
        }
        let recording = self.session_grid.jam.is_recording();
        row.child(
            self.session_icon(
                theme,
                "●",
                if recording {
                    "finish recording the jam"
                } else {
                    "record launches into the arrangement"
                },
                "session-jam-record",
                cx.listener(|view, _, _, cx| {
                    view.toggle_jam_recording();
                    cx.notify();
                }),
            )
            .when(recording, |button| {
                button.text_color(rgb(theme
                    .active_theme()
                    .color(theme::PaletteRole::Recording)))
            })
            .debug_selector(|| "session-jam-record".into()),
        )
        .when(recording, |row| {
            row.child(self.discard_jam_button(theme, cx))
        })
    }

    fn discard_jam_button(
        &self,
        theme: impl theme::ThemeSource + Copy,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        self.session_icon(
            theme,
            "×",
            "discard the recorded jam",
            "session-jam-discard",
            cx.listener(|view, _, _, cx| {
                view.discard_jam_recording();
                cx.notify();
            }),
        )
        .debug_selector(|| "session-jam-discard".into())
    }

    /// Start, or finish the running recording.
    pub(super) fn toggle_jam_recording(&mut self) {
        match std::mem::take(&mut self.session_grid.jam.phase) {
            Phase::Idle => {
                if self.audio.is_none() || self.state.is_none() {
                    self.error = Some("start audio before recording a jam".into());
                    return;
                }
                // Launches from before the recording are not part of it.
                self.drain_jam_transitions();
                self.session_grid.jam = JamRecorder {
                    phase: Phase::Waiting(Waiting::default()),
                    generation: self.project_generation,
                };
                self.status = "recording the console · starts with playback".into();
            }
            Phase::Waiting(_) => self.status = "jam recording canceled".into(),
            Phase::Recording(capture) => self.finish_jam_recording(capture),
            confirming @ Phase::Confirming(_) => self.session_grid.jam.phase = confirming,
        }
    }

    pub(super) fn discard_jam_recording(&mut self) {
        self.session_grid.jam.phase = Phase::Idle;
        self.status = "jam recording discarded".into();
    }

    pub(super) fn replace_with_jam_recording(&mut self) {
        if let Phase::Confirming(capture) = std::mem::take(&mut self.session_grid.jam.phase) {
            self.write_jam_recording(capture, true);
        }
    }

    fn finish_jam_recording(&mut self, capture: Box<SessionPerformanceCapture>) {
        self.write_jam_recording(capture, false);
    }

    fn write_jam_recording(&mut self, capture: Box<SessionPerformanceCapture>, replace: bool) {
        let Some(project) = self.state.as_ref().map(|state| Arc::clone(&state.project)) else {
            return;
        };
        let take = match capture.resolve(&project) {
            Ok(take) => take,
            Err(error) => {
                self.error = Some(format!("jam not recorded · {error}").into());
                return;
            }
        };
        let Some(bars) = bar_range(&project, &take) else {
            self.status = "nothing recorded · no console clip played".into();
            return;
        };
        if take.replaced_clips > 0 && !replace {
            let clips = match take.replaced_clips {
                1 => "1 clip".to_owned(),
                count => format!("{count} clips"),
            };
            self.status = format!(
                "jam covers {bars} · replaces {clips} · click ✓ to write it or × to discard"
            )
            .into();
            self.session_grid.jam.phase = Phase::Confirming(capture);
            return;
        }
        if self.enqueue(Request::Edit(take.command())) {
            self.status = format!("jam recorded to {bars}").into();
        } else {
            self.session_grid.jam.phase = Phase::Confirming(capture);
        }
    }

    fn drain_jam_transitions(&mut self) -> (Vec<DeliveredRouteTransition>, bool) {
        let mut events = Vec::new();
        let Some(audio) = self.audio.as_mut() else {
            return (events, false);
        };
        let drained = audio.control.drain_session_route_transitions(|item| {
            events.push(DeliveredRouteTransition {
                output_identity: item.output_identity,
                transport_epoch: item.transport_epoch,
                transition: item.transition,
            });
        });
        (events, drained.overflowed)
    }

    /// The clock, beat and routes at the start of a recording.
    fn jam_start(&self, clock: SessionPerformanceClock) -> Option<SessionPerformanceStart> {
        let position = self.performance_position()?;
        let tempo = self.state.as_ref()?.project.tempo_map();
        let plain = tempo.frame_to_beat(position.frame).ok()?;
        let start = tempo.frame_to_beat(clock.performance_frame).ok()?;
        let performance_beat = if position.beat == plain {
            grid_beat_at_frame(tempo, clock.performance_frame).ok()?
        } else {
            // The console clock can run apart from the arrangement's beats.
            let beat = position.beat.raw().saturating_sub(plain.raw());
            BeatTime::from_raw(beat.saturating_add(start.raw()))
        };
        Some(SessionPerformanceStart {
            clock,
            performance_beat,
            routes: self.jam_routes(position.snapshot)?,
        })
    }

    /// What every track plays at the last confirmed callback.
    fn jam_routes(
        &self,
        snapshot: SessionRouteSnapshot,
    ) -> Option<Vec<(TrackId, AppliedSessionRouteTarget)>> {
        let project = &self.state.as_ref()?.project;
        let routes = &self.session_grid.routes;
        project
            .tracks()
            .iter()
            .filter(|track| !track.is_group())
            .map(|track| {
                let entry = routes.entry_for_track(snapshot, true, track.id().value())?;
                Some((track.id(), applied_target(&entry, project)?))
            })
            .collect()
    }

    /// The transport and, while it plays, its clock. `None` while it changes.
    fn read_jam_transport(
        &self,
    ) -> Option<(TransportObservation, Option<SessionPerformanceClock>)> {
        let control = &self.audio.as_ref()?.control;
        let status = control.status()?;
        let seen = status.transport_observation()?;
        Some((seen, playing_clock(status, control.output_identity()?)))
    }

    fn await_jam_start(&mut self, mut waiting: Waiting) -> Phase {
        // Drain first: launches delivered while stopped are then already part of
        // the routes that the recording starts with.
        let (events, overflowed) = self.drain_jam_transitions();
        waiting.events.extend(events);
        waiting.overflowed |= overflowed;
        let Some((seen, clock)) = self.read_jam_transport() else {
            return Phase::Waiting(waiting);
        };
        if !seen.playing {
            return Phase::Waiting(Waiting {
                stopped_at: Some((seen.performance_frame, seen.arrangement_frame)),
                ..Waiting::default()
            });
        }
        let previous_run =
            std::mem::replace(&mut waiting.run, clock.map(|clock| clock.transport_epoch));
        let Some(state) = self.state.as_ref() else {
            return Phase::Waiting(waiting);
        };
        let start = clock
            // The run number and the clock change in separate steps.
            .filter(|clock| previous_run == Some(clock.transport_epoch))
            .and_then(|clock| {
                let rate = state.project.sample_rate();
                self.jam_start(from_stopped_position(clock, waiting.stopped_at, rate))
            });
        let Some(start) = start else {
            return Phase::Waiting(waiting);
        };
        let mut capture = SessionPerformanceCapture::new(&state.project, start);
        capture.record(&waiting.events, waiting.overflowed);
        Phase::Recording(Box::new(capture))
    }

    /// Follow the transport once per tick. Returns whether the toolbar changed.
    pub(in crate::editor) fn tick_jam_recording(&mut self) -> bool {
        if matches!(self.session_grid.jam.phase, Phase::Idle) {
            return false;
        }
        if self.session_grid.jam.generation != self.project_generation {
            self.session_grid.jam.phase = Phase::Idle;
            return true;
        }
        if self.session_grid.jam.needs_confirmation() {
            return false;
        }
        match std::mem::take(&mut self.session_grid.jam.phase) {
            Phase::Waiting(waiting) => {
                self.session_grid.jam.phase = self.await_jam_start(waiting);
                matches!(self.session_grid.jam.phase, Phase::Recording(_))
            }
            Phase::Recording(mut capture) => {
                // Read the clock first: every launch before it is then delivered.
                let read = self.read_jam_transport();
                let (events, overflowed) = self.drain_jam_transitions();
                capture.record(&events, overflowed);
                let running = match read {
                    Some((_, Some(clock))) => capture.observe(clock),
                    // A stopped transport or a lost output ends the take.
                    Some((seen, None)) => seen.playing,
                    None => self.audio_status().is_some(),
                };
                if running {
                    self.session_grid.jam.phase = Phase::Recording(capture);
                    false
                } else {
                    self.finish_jam_recording(capture);
                    true
                }
            }
            other => {
                self.session_grid.jam.phase = other;
                false
            }
        }
    }
}

#[cfg(all(test, feature = "ui-test-support"))]
mod ui_tests;
