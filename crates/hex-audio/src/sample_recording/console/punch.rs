//! Admission follows the installed graph clock. An unready recorder never
//! schedules a route change. Only the render span containing the punch can
//! transfer the track. Until then cancellation needs no command queue slot.
use super::*;

pub(crate) enum Input<'a> {
    Midi(u64, Box<Replay>),
    Audio(&'a mut Reader),
}

pub(crate) struct Request<'a> {
    pub track: u64,
    pub scene: u64,
    pub generation: u64,
    pub epoch: u64,
    pub grid: LaunchQuantization,
    pub input: Input<'a>,
}

impl Control {
    #[cfg(test)]
    pub(crate) fn prepare_console(&mut self, request: Request<'_>) -> Result<(), Invalid> {
        self.prepare_console_at(request, 0)
    }

    pub(crate) fn prepare_console_at(
        &mut self,
        request: Request<'_>,
        earliest: u64,
    ) -> Result<(), Invalid> {
        let (midi, reader, replay) = match request.input {
            Input::Midi(id, replay) => (Some(id), None, Some(replay)),
            Input::Audio(reader) => (None, Some(reader), None),
        };
        let mut take = Take::pending(
            self.rate,
            request.track,
            request.scene,
            request.generation,
            request.epoch,
            midi.map(|_| UNSET),
        )?;
        take.admission.grid = Some(request.grid);
        take.admission.earliest = earliest;
        take.admission.midi_id = midi;
        self.publish_take(take, reader, replay)
    }

    pub(crate) fn console_punch(&self) -> Option<(u64, u64)> {
        self.console.active.as_ref()?.current_punch()
    }

    pub(crate) fn pending_punch(&self) -> Option<u64> {
        let take = self.console.active.as_ref()?;
        let frame = take.admission.target.load(Acquire);
        (frame != UNSET && take.start.load(Acquire) == UNSET && !take.cancelled.load(Acquire))
            .then_some(frame)
    }
}

pub(super) struct Admission {
    pub(super) grid: Option<LaunchQuantization>,
    pub(super) earliest: u64,
    pub(super) midi_id: Option<u64>,
    input_ready: AtomicBool,
    origin: AtomicU64,
    target: AtomicU64,
    start_beat: AtomicU64,
}
impl Default for Admission {
    fn default() -> Self {
        Self {
            grid: None,
            earliest: 0,
            midi_id: None,
            input_ready: AtomicBool::new(false),
            origin: AtomicU64::new(UNSET),
            target: AtomicU64::new(UNSET),
            start_beat: AtomicU64::new(0),
        }
    }
}

impl Take {
    pub(crate) fn pending_start(
        &self,
    ) -> Option<hex_engine::session_playback::recording_clock::Start> {
        self.admission
            .grid
            .filter(|_| self.start.load(Acquire) == UNSET)
            .map(
                |grid| hex_engine::session_playback::recording_clock::Start {
                    grid,
                    earliest: self.admission.earliest,
                },
            )
    }

    pub(crate) fn punch(&self) -> Option<(u64, u64)> {
        let frame = self.start.load(Acquire);
        (frame != UNSET && self.admission.grid.is_some())
            .then(|| (frame, self.admission.start_beat.load(Relaxed)))
    }

    pub(crate) fn input_on_grid(&self) -> bool {
        self.admission
            .grid
            .is_some_and(|g| g != LaunchQuantization::Immediate)
    }

    pub(crate) fn input_origin(&self) -> Option<u64> {
        let origin = self.admission.origin.load(Acquire);
        (origin != UNSET).then_some(origin)
    }

    pub(crate) fn input_ready(&self) {
        self.admission.input_ready.store(true, Release);
    }

    pub(crate) fn midi_punch(&self, id: u64) -> Option<u64> {
        (self.admission.midi_id == Some(id)).then(|| self.start.load(Acquire))
    }
}

impl Callback {
    /// Called once per project render span, after input activation and before
    /// any source is changed. The host can subdivide one device packet.
    pub(crate) fn punch_console(
        &mut self,
        frame: u64,
        span: std::ops::Range<usize>,
        midi_id: Option<u64>,
        project: impl FnOnce(LaunchQuantization) -> Option<(u64, u64)>,
        transfer: impl FnOnce(&[u64], LaunchQuantization) -> bool,
    ) -> bool {
        let Some(take) = self
            .console
            .active
            .as_ref()
            .map(|s| s.source.take.as_ref())
            .filter(|t| !t.cancelled.load(Acquire))
        else {
            return true;
        };
        let Some(grid) = take.admission.grid else {
            return true;
        };
        if take.start.load(Relaxed) != UNSET || span.is_empty() {
            return true;
        }
        let capture = self
            .active
            .as_mut()
            .filter(|c| take.records(c) && c.stage.packet.is_some());
        let midi_ready = take.admission.midi_id.is_none_or(|id| Some(id) == midi_id);
        let audio_ready = if take.audio_lane().is_none() {
            true
        } else if let Some(active) = capture.as_ref() {
            if active.layout.timing_only || take.has_scene_inputs() {
                let origin = frame.saturating_sub(span.start as u64);
                let mut ready = true;
                for lane in take.lanes().filter(|t| !t.midi && t.gains.is_empty()) {
                    if lane.admission.origin.load(Relaxed) == UNSET {
                        lane.admission.origin.store(origin, Release);
                    }
                    ready &= lane.admission.input_ready.load(Acquire);
                }
                ready
            } else {
                true
            }
        } else {
            false
        };
        let ready = midi_ready && audio_ready;
        let Some((at, beat)) = project(grid) else {
            take.cancel();
            return false;
        };
        take.admission.target.store(at, Release);
        let skip = at.saturating_sub(frame).min(span.len() as u64) as usize;
        let due = ready && skip < span.len();
        if let Some(active) = capture.filter(|active| !active.layout.timing_only) {
            active.stage.skip = if due { span.start + skip } else { span.end };
        }
        if !due {
            return true;
        }
        let mut tracks = [0; hex_engine::session_playback::MAX_RECORDED_TRACKS];
        for (track, lane) in tracks.iter_mut().zip(take.lanes()) {
            *track = lane.cell.track;
        }
        let tracks = &tracks[..1 + take.additional.len()];
        if take.lanes().any(|lane| lane.cancelled.load(Acquire)) || !transfer(tracks, grid) {
            take.cancel();
            return false;
        }
        // Confirm the leader last. Its release acknowledges the whole punch.
        for lane in take
            .additional
            .iter()
            .map(|s| s.take.as_ref())
            .chain(std::iter::once(take))
        {
            self.console.replace_at(lane.cell.track, at);
            if !lane.midi && lane.gains.is_empty() && lane.admission.origin.load(Relaxed) == UNSET {
                lane.admission.origin.store(at, Release);
            }
            lane.admission.start_beat.store(beat, Relaxed);
            lane.start.store(at, Release);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample_recording::channel as capture;
    use hex_engine::LaunchQuantization::Quarter;

    #[test]
    fn writer_misses_a_line_and_trims_the_first_and_last_routed_packets() {
        let (mut control, mut callback) = capture(48_000);
        let mut reader = control.start(2, &[], true).unwrap();
        reader.input_gains = Box::new([1.0]);
        control
            .prepare_console(Request {
                track: 1,
                scene: 4,
                generation: 2,
                epoch: 3,
                grid: Quarter,
                input: Input::Audio(&mut reader),
            })
            .unwrap();
        let mut transfers = Vec::new();
        // Writer unready at frame 10, then ready ahead of the line at 20.
        for at in [8, 12, 16, 20, 24, 28] {
            if at == 12 {
                assert!(reader.ready());
            }
            if at == 24 {
                control.queue_console(Quarter).unwrap();
            }
            let line = if at < 10 {
                10
            } else if at <= 20 {
                20
            } else {
                30
            };
            let project = |_| Some((line, 100 * line));
            callback.begin(4);
            callback.begin_console(2, 3, at, true, project, |_| true);
            assert!(
                callback.punch_console(at, 0..4, None, project, |track, grid| {
                    assert_eq!(track, &[1]);
                    transfers.push((track[0], grid, line));
                    true
                })
            );
            if at < 20 {
                assert!(transfers.is_empty());
                assert_eq!(control.pending_punch(), Some(line));
            }
            if let Some((layout, stage)) = callback.observation() {
                let signal: [Frame; 4] = std::array::from_fn(|i| [(at + i as u64) as f32; 2]);
                stage.observe(layout, ProjectSignal::Master, 0, &signal);
            }
            callback.finish(true);
        }
        assert_eq!(transfers, [(1, Quarter, 20)]);
        assert_eq!(control.console_punch(), Some((20, 2000)));
        assert_eq!(control.console_boundary(), Some((30, 3000)));
        let mut samples = Vec::new();
        assert_eq!(
            reader.drain(|n, _, pcm| samples.extend_from_slice(&pcm[..n])),
            Some(End::Stopped)
        );
        assert_eq!(samples, (20..30).map(|i| [i as f32; 2]).collect::<Vec<_>>());
        drop(reader);
        callback.begin_console(2, 3, 32, true, |_| Some((40, 4000)), |_| true);
        assert_eq!(control.console_boundary(), Some((30, 3000)));
    }

    #[test]
    fn cancelled_or_rejected_punch_never_marks_a_take_as_started() {
        for cancel in [true, false] {
            let (mut control, mut callback) = capture(48_000);
            control
                .prepare_console(Request {
                    track: 1,
                    scene: 4,
                    generation: 2,
                    epoch: 3,
                    grid: Quarter,
                    input: Input::Midi(
                        7,
                        Box::new(
                            hex_engine::midi_capture::replay::Replay::prepare(
                                hex_project::TempoMap::constant(
                                    48_000,
                                    hex_project::Tempo::DEFAULT,
                                )
                                .unwrap(),
                                None,
                                hex_project::ResolvedInputGrid::off(),
                            )
                            .unwrap(),
                        ),
                    ),
                })
                .unwrap();
            let project = |_| Some((100, 200));
            callback.begin_console(2, 3, 95, true, project, |_| false);
            assert!(
                callback.punch_console(95, 0..4, Some(7), project, |_, _| panic!(
                    "cut the incumbent before the line"
                ))
            );
            assert_eq!(control.pending_punch(), Some(100));
            if cancel {
                control.cancel_console();
            }
            callback.begin_console(2, 3, 99, true, project, |_| false);
            assert_eq!(
                callback.punch_console(99, 0..4, Some(7), project, |_, _| {
                    assert!(!cancel);
                    false
                }),
                cancel
            );
            assert!(control.console_punch().is_none());
            assert!(control.queue_console(Quarter).is_err());
        }
    }

    #[test]
    fn mid_packet_start_preserves_pcm_timing_and_device_offsets() {
        let (mut control, mut callback) = capture(48_000);
        let mut reader = control.start(2, &[], true).unwrap();
        reader.input_gains = Box::new([1.0]);
        control
            .prepare_console(Request {
                track: 1,
                scene: 4,
                generation: 2,
                epoch: 3,
                grid: Quarter,
                input: Input::Audio(&mut reader),
            })
            .unwrap();
        assert!(reader.ready());
        let project = |_| Some((13, 1300));
        callback.begin(8);
        callback.begin_console(2, 3, 10, true, project, |_| false);
        assert!(callback.punch_console(10, 0..8, None, project, |_, _| true));
        let map = hex_engine::PreparedTempoMap::prepare(
            hex_project::Project::new(48_000)
                .unwrap()
                .tempo_map()
                .clone(),
            48_000,
        )
        .unwrap();
        callback.set_output_clock(Some(OutputClock {
            playback: cpal::StreamInstant::new(1, 0),
            offset_frames: 17,
            graph_latency_frames: Some(7),
            origin: OutputClockOrigin::Unknown,
        }));
        let (layout, stage) = callback.observation().unwrap();
        let signal: [Frame; 8] = std::array::from_fn(|i| [i as f32; 2]);
        stage.observe(layout, ProjectSignal::Master, 0, &signal);
        stage.observe_timing(0, 39, 2, &map);
        stage.observe_timing(2, 7, 6, &map);
        callback.finish(true);
        control.stop();
        callback.begin(0);
        let mut packets = 0;
        assert_eq!(
            reader.drain_with_output_clock(|n, _, pcm, spans, clock| {
                packets += 1;
                assert_eq!(&pcm[..n], &signal[3..]);
                assert_eq!(clock.unwrap().offset_frames, 20);
                assert_eq!(spans.len(), 1);
                assert_eq!(
                    (
                        spans[0].take_start,
                        spans[0].take_end,
                        spans[0].timeline_start
                    ),
                    (0, 5, 8)
                );
            }),
            Some(End::Stopped)
        );
        assert_eq!(packets, 1);
    }
}
