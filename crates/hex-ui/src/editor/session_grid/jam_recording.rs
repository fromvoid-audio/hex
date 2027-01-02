//! Record launches, stops and control moves from the console into the arrangement.
use super::*;
mod placement;
use hex_audio::prepared::{
    SessionRouteEntry, SessionRouteOwner, SessionRouteSnapshot, TransportObservation,
};
use hex_engine::AppliedSessionRouteTarget;
use hex_project::{BeatTime, Project, TrackId, grid_beat_at_frame};
use hex_session::capture_automation::{CapturedAutomationPhrase, build_capture_automation};
use hex_session::session_performance::{
    DeliveredRouteTransition, MAX_SESSION_PERFORMANCE_EVENTS, SessionPerformanceCapture,
    SessionPerformanceClock, SessionPerformanceError, SessionPerformanceStart,
};
use placement::Placement;
use std::sync::atomic::Ordering::Acquire;

#[derive(Default)]
pub(in crate::editor) struct JamRecorder {
    phase: Phase,
    generation: u64,
    finish_pending: bool,
}

#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    /// Recording starts with playback.
    Waiting(Waiting),
    Recording(Box<Jam>),
    /// Finished, and written as soon as earlier edits are done.
    Finishing(Box<Jam>),
    /// Finished, but writing it would replace arrangement clips or lose moves.
    Confirming(Box<Jam>),
    /// The project worker owns the edit. The editor keeps the recording
    /// until the matching terminal, including through backpressure.
    Writing(Box<Placement>),
}

struct Jam {
    capture: SessionPerformanceCapture,
    /// The project when the recording started.
    before: Arc<Project>,
    moves: Moves,
    interruption: Option<&'static str>,
    preview_revision: Option<u64>,
    can_split: bool,
}

/// Control moves of a jam, in the times of the automation capture history.
enum Moves {
    Recording {
        from: u64,
        through: u64,
    },
    Heard(Option<CapturedAutomationPhrase>),
    /// They cannot be written, and the choice is to write the clips alone.
    Refused,
}

#[derive(Default)]
struct Waiting {
    /// Performance and Arrangement frame where the transport last stood still.
    stopped_at: Option<(u64, u64)>,
    /// When that was seen, on the clock of the control moves.
    stopped_ns: Option<u64>,
    /// The last transport run seen playing.
    run: Option<u64>,
    /// Transitions delivered since the transport last stood still.
    events: Vec<DeliveredRouteTransition>,
    overflowed: bool,
}

impl JamRecorder {
    pub(super) fn is_recording(&self) -> bool {
        matches!(
            self.phase,
            Phase::Waiting(_) | Phase::Recording(_) | Phase::Finishing(_)
        )
    }

    pub(super) fn needs_confirmation(&self) -> bool {
        matches!(self.phase, Phase::Confirming(_))
    }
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

/// "bars 2 to 9", counting the last bar that the range touches.
fn bar_range(project: &Project, (start, end): (u64, u64)) -> Option<String> {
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

/// The automation edits of a jam and the arrangement frames they cover.
struct MovePlan {
    commands: Vec<Command>,
    controls: usize,
    range: (u64, u64),
    /// Time of the last move, to mark it as captured.
    through: u64,
}

fn plan_moves(
    project: &Project,
    phrase: &CapturedAutomationPhrase,
) -> Result<MovePlan, &'static str> {
    let plan = build_capture_automation(project, phrase, 0)?;
    let frame = |beat| {
        let frame = project.tempo_map().beat_to_frame(beat);
        frame.map_err(|_| "the recorded control timing is not valid")
    };
    Ok(MovePlan {
        range: (
            frame(plan.start_beat)?,
            frame(plan.end_beat)?.saturating_add(1),
        ),
        controls: plan.lane_count,
        commands: plan.commands,
        through: phrase.latest_event_ns,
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
                        "write the jam to the arrangement",
                        "session-jam-replace",
                        cx.listener(|view, _, _, cx| {
                            view.replace_with_jam_recording();
                            cx.notify();
                        }),
                    )
                    .debug_selector(|| "session-jam-replace".into()),
                )
                .when(
                    matches!(&self.session_grid.jam.phase, Phase::Confirming(jam) if jam.can_split),
                    |row| {
                        let button = self.session_icon(
                            theme,
                            "↳",
                            "write selected launches · keep the rest of the jam",
                            "session-jam-selected",
                            cx.listener(|view, _, _, cx| {
                                view.write_selected_jam_tracks();
                                cx.notify();
                            }),
                        );
                        row.child(button.debug_selector(|| "session-jam-selected".into()))
                    },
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
        match self.session_grid.jam.phase {
            Phase::Waiting(_) | Phase::Recording(_) => {
                self.session_grid.jam.finish_pending = true;
                self.tick_jam_recording();
            }
            Phase::Finishing(_) | Phase::Confirming(_) | Phase::Writing(_) => {}
            Phase::Idle => {
                if self.audio.is_none() || self.state.is_none() {
                    self.error = Some("start audio before recording a jam".into());
                    return;
                }
                // Launches from before the recording are not part of it.
                self.drain_jam_transitions();
                self.recording.capture_automation.set_performance(true);
                let phase = self.await_jam_start(Waiting::default());
                self.session_grid.jam = JamRecorder {
                    phase,
                    generation: self.project_generation,
                    finish_pending: false,
                };
                self.status = "recording the console · starts with playback".into();
            }
        }
    }

    pub(super) fn discard_jam_recording(&mut self) {
        if matches!(self.session_grid.jam.phase, Phase::Writing(_)) {
            return;
        }
        self.session_grid.jam.phase = Phase::Idle;
        self.recording.capture_automation.set_performance(false);
        self.status = "jam recording discarded".into();
    }

    pub(super) fn replace_with_jam_recording(&mut self) {
        if self.edit_pending() {
            self.status = "finish the current edit before retrying the jam".into();
            return;
        }
        match std::mem::take(&mut self.session_grid.jam.phase) {
            Phase::Confirming(jam) => {
                let current = jam.preview_revision.is_some_and(|revision| {
                    self.state
                        .as_ref()
                        .is_some_and(|state| state.revision == revision)
                });
                self.write_jam_recording(jam, current);
            }
            other => self.session_grid.jam.phase = other,
        }
    }

    /// Write the jam once the project has accepted every earlier edit.
    fn finish_jam_recording(&mut self, jam: Box<Jam>) {
        if self.edit_pending() || self.recording.capture_automation.has_unsettled_moves() {
            self.status = "finishing the jam".into();
            self.session_grid.jam.phase = Phase::Finishing(jam);
        } else {
            self.write_jam_recording(jam, false);
        }
    }

    /// Take the moves out of the capture history. Returns why that failed.
    fn collect_jam_moves(&mut self, jam: &mut Jam, project: &Project) -> Option<&'static str> {
        let Moves::Recording { from, through } = jam.moves else {
            return None;
        };
        let history = self.recording.capture_automation.history();
        let generation = self.project_generation;
        let heard = jam
            .capture
            .moves(history, generation, from..=through, &jam.before, project);
        self.recording.capture_automation.set_performance(false);
        match heard {
            Ok(phrase) => {
                jam.moves = Moves::Heard(phrase);
                None
            }
            Err(reason) => {
                jam.moves = Moves::Refused;
                Some(reason)
            }
        }
    }

    fn write_jam_recording(&mut self, mut jam: Box<Jam>, confirmed: bool) {
        let Some(project) = self.state.as_ref().map(|state| Arc::clone(&state.project)) else {
            return;
        };
        let through = jam.capture.confirmed_end();
        let take = match jam.capture.resolve_confirmed(&project) {
            Ok(take) => take,
            Err(error) => {
                self.recording.capture_automation.set_performance(false);
                let action = match error {
                    SessionPerformanceError::TempoChanged => "restore the original tempo",
                    SessionPerformanceError::ClipRemoved
                    | SessionPerformanceError::TrackRemoved => {
                        "restore the recorded tracks and clips"
                    }
                    _ => {
                        self.error = Some(format!("jam not recorded · {error}").into());
                        return;
                    }
                };
                self.status = format!(
                    "jam kept to frame {through} · {action} then click ✓ to preview or × to discard"
                );
                jam.preview_revision = None;
                self.session_grid.jam.phase = Phase::Confirming(jam);
                return;
            }
        };
        jam.preview_revision = self.state.as_ref().map(|state| state.revision);
        let mut refused = self.collect_jam_moves(&mut jam, &project);
        let interrupted = jam
            .capture
            .first_unconfirmed_frame()
            .map(|_| "launch history full")
            .or(jam.interruption);
        let plan = match &jam.moves {
            Moves::Heard(Some(phrase)) => Some(plan_moves(&project, phrase)),
            _ => None,
        };
        let plan = plan.and_then(|plan| match plan {
            Ok(plan) => Some(plan),
            Err(reason) => {
                refused = Some(reason);
                jam.moves = Moves::Refused;
                None
            }
        });
        let moved = plan.as_ref().map(|plan| plan.range);
        let range = match (take.range(), moved) {
            (Some(clips), Some(moves)) => Some((clips.0.min(moves.0), clips.1.max(moves.1))),
            (clips, moves) => clips.or(moves),
        };
        let Some(bars) = range.and_then(|range| bar_range(&project, range)) else {
            match interrupted.or(refused) {
                Some(reason) => self.error = Some(format!("jam not recorded · {reason}").into()),
                None => {
                    self.status = "nothing recorded · no clip played and no control moved".into();
                }
            }
            return;
        };
        let clips = match take.replaced_clips {
            1 => "1 clip".to_owned(),
            count => format!("{count} clips"),
        };
        let replaces = take.replaced_clips > 0;
        if let Some(reason) = interrupted.filter(|_| !confirmed || refused.is_some()) {
            let moves = if refused.is_some() {
                " without control moves"
            } else {
                ""
            };
            self.status = format!(
                "{reason} · jam incomplete from frame {through} · {bars} replaces {clips} · click ✓ to write the confirmed part{moves} or × to discard"
            );
            self.session_grid.jam.phase = Phase::Confirming(jam);
            return;
        }
        if let Some(reason) = refused {
            let replacing = if replaces {
                format!(" and replace {clips}")
            } else {
                String::new()
            };
            self.status = format!(
                "control moves not recorded · {reason} · click ✓ to write only the launches{replacing} or × to discard"
            );
            self.session_grid.jam.phase = Phase::Confirming(jam);
            return;
        }
        if replaces && !confirmed {
            self.status = format!(
                "jam covers {bars} · replaces {clips} · click ✓ to write it or × to discard"
            );
            self.session_grid.jam.phase = Phase::Confirming(jam);
            return;
        }
        let (commands, controls, through) = plan.map_or((Vec::new(), 0, None), |plan| {
            (plan.commands, plan.controls, Some(plan.through))
        });
        let message = match controls {
            0 => format!("jam recorded to {bars}"),
            1 => format!("jam recorded to {bars} · 1 control"),
            count => format!("jam recorded to {bars} · {count} controls"),
        };
        self.submit_jam(jam, take.command_with(commands), message, through, None);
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
        let transport_epoch = status.transport_epoch.load(Acquire);
        let seen = status.transport_observation()?;
        let clock = (seen.playing && status.transport_epoch.load(Acquire) == transport_epoch)
            .then_some(SessionPerformanceClock {
                output_identity: control.output_identity()?,
                transport_epoch,
                performance_frame: seen.performance_frame,
                content_frame: seen.arrangement_frame,
                loop_region: seen.loop_state.and_then(|state| state.active_region),
            });
        Some((seen, clock))
    }

    fn await_jam_start(&mut self, mut waiting: Waiting) -> Phase {
        // Drain first: launches delivered while stopped are then already part of
        // the routes that the recording starts with.
        let now = self.recording.capture_automation.now_ns();
        let (events, overflowed) = self.drain_jam_transitions();
        if overflowed || events.len() > MAX_SESSION_PERFORMANCE_EVENTS - waiting.events.len() {
            waiting.overflowed = true;
        } else if !waiting.overflowed {
            waiting.events.extend(events);
        }
        let Some((seen, clock)) = self.read_jam_transport() else {
            return Phase::Waiting(waiting);
        };
        if !seen.playing {
            return Phase::Waiting(Waiting {
                stopped_at: Some((seen.performance_frame, seen.arrangement_frame)),
                stopped_ns: Some(now),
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
        Phase::Recording(Box::new(Jam {
            capture,
            before: Arc::clone(&state.project),
            interruption: None,
            preview_revision: None,
            can_split: false,
            moves: Moves::Recording {
                from: waiting.stopped_ns.unwrap_or(now),
                through: now,
            },
        }))
    }

    /// Follow the transport once per tick. Returns whether the toolbar changed.
    pub(in crate::editor) fn tick_jam_recording(&mut self) -> bool {
        // A finish click between ticks needs the same transport, launch and
        // control observations. Hold the request across unstable clock reads.
        let finish = std::mem::take(&mut self.session_grid.jam.finish_pending);
        if matches!(self.session_grid.jam.phase, Phase::Idle) {
            return false;
        }
        if self.session_grid.jam.generation != self.project_generation {
            self.session_grid.jam.phase = Phase::Idle;
            self.recording.capture_automation.set_performance(false);
            return true;
        }
        if self.session_grid.jam.needs_confirmation() {
            return false;
        }
        let mut phase = std::mem::take(&mut self.session_grid.jam.phase);
        if let Phase::Waiting(waiting) = phase {
            phase = self.await_jam_start(waiting);
            if !finish {
                self.session_grid.jam.phase = phase;
                return matches!(self.session_grid.jam.phase, Phase::Recording(_));
            }
            // Play may also have arrived between ticks. Confirm its epoch
            // before deciding that a second click canceled an unstarted take.
            if let Phase::Waiting(waiting) = phase {
                phase = self.await_jam_start(waiting);
            }
        }
        match phase {
            Phase::Waiting(waiting) => {
                if waiting.run.is_some() || !waiting.events.is_empty() || waiting.overflowed {
                    self.session_grid.jam.phase = Phase::Waiting(waiting);
                    self.session_grid.jam.finish_pending = true;
                    self.status = "waiting for the playback clock to finish the jam".into();
                } else {
                    self.recording.capture_automation.set_performance(false);
                    self.status = "jam recording canceled".into();
                }
                true
            }
            Phase::Finishing(jam) => {
                self.finish_jam_recording(jam);
                !matches!(self.session_grid.jam.phase, Phase::Finishing(_))
            }
            Phase::Recording(mut jam) => {
                if self
                    .state
                    .as_ref()
                    .is_some_and(|state| state.project.tempo_map() != jam.before.tempo_map())
                {
                    jam.interruption = Some("tempo changed");
                } else if self.audio_status().is_none()
                    || self.has_output_fault_requiring_recovery()
                {
                    jam.interruption = Some("audio interrupted");
                }
                if jam.interruption.is_some() {
                    self.finish_jam_recording(jam);
                    return true;
                }
                let now = self.recording.capture_automation.now_ns();
                let capture = &mut jam.capture;
                // Read the clock first: every launch before it is then delivered.
                let read = self.read_jam_transport();
                if finish && read.is_none_or(|(seen, clock)| seen.playing && clock.is_none()) {
                    // A publication is in flight. Never silently commit a stale cut.
                    self.session_grid.jam.phase = Phase::Recording(jam);
                    self.session_grid.jam.finish_pending = true;
                    self.status = "waiting for the playback clock to finish the jam".into();
                    return true;
                }
                let (mut events, overflowed) = self.drain_jam_transitions();
                if finish && let Some((_, Some(clock))) = read {
                    // A later callback may have published while we drained.
                    events
                        .retain(|item| item.transition.performance_frame < clock.performance_frame);
                }
                capture.record(&events, overflowed);
                let running = match read {
                    Some((_, Some(clock))) => capture.observe(clock),
                    // A stopped transport or a lost output ends the take.
                    Some((seen, None)) => seen.playing,
                    None => self.audio_status().is_some(),
                };
                if running && let Moves::Recording { through, .. } = &mut jam.moves {
                    *through = now;
                }
                if running && !finish {
                    self.session_grid.jam.phase = Phase::Recording(jam);
                    false
                } else {
                    self.finish_jam_recording(jam);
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
