//! A scene is one admission until punch and seal. Its audio returns then
//! follow their own Stop and graph receipts. Only the leading source can
//! carry a MIDI replay. Additional sources are always ordinary audio takes.
use super::*;
use crate::midi_recording::Target;

impl Source {
    /// Only the part of the final latency interval at or after a new
    /// replay attack can contain the next pass. Preserve the preceding tail.
    pub(in crate::sample_recording) fn print_overlap(&self, latency: u32) -> u64 {
        use hex_engine::session_playback::RecordedTrackSource;
        let Some(plan) = self.midi_loop() else {
            return 0;
        };
        let latency = u64::from(latency);
        match plan.first_attack_frame() {
            Ok(Some(at)) => latency.saturating_sub(at.saturating_sub(plan.launch_frame)),
            Ok(None) => 0,
            Err(_) => latency,
        }
    }

    pub(super) fn lanes(&self) -> impl Iterator<Item = &Source> {
        std::iter::once(self).chain(self.take.additional.iter())
    }
}

impl Take {
    pub(super) fn lanes(&self) -> impl Iterator<Item = &Take> {
        std::iter::once(self).chain(self.additional.iter().map(|s| s.take.as_ref()))
    }

    pub(crate) fn has_audio(&self) -> bool {
        self.audio_lane().is_some()
    }

    pub(in crate::sample_recording) fn recorded_scene(&self) -> u64 {
        self.cell.scene
    }

    pub(in crate::sample_recording) fn scene_track(&self) -> u64 {
        self.cell.track
    }

    pub(in crate::sample_recording) fn has_scene_inputs(&self) -> bool {
        self.additional.iter().any(|s| s.take.gains.is_empty())
    }

    pub(in crate::sample_recording) fn cancelled_before_seal(&self) -> bool {
        self.cancelled.load(Acquire) && !self.sealed.load(Acquire)
    }

    pub(in crate::sample_recording) fn abort_scene(&self) {
        for lane in self.lanes() {
            lane.cancel();
        }
    }

    pub(super) fn released(&self) -> bool {
        self.lanes().all(|t| t.cancelled.load(Acquire))
    }

    pub(in crate::sample_recording) fn audio_lane(&self) -> Option<&Take> {
        if self.midi {
            self.additional.first().map(|s| s.take.as_ref())
        } else {
            Some(self)
        }
    }

    pub(super) fn finish_scene(&self, frame: u64) {
        let end = self.end.load(Relaxed);
        // The output callback owns these values. A single observed finish
        // controls all lanes, even if a new UI request arrives mid-span.
        for source in &self.additional {
            let lane = &source.take;
            if lane.cancelled.load(Acquire) {
                continue;
            }
            lane.grid.store(self.grid.load(Relaxed), Release);
            lane.limit_reached
                .store(self.limit_reached.load(Relaxed), Relaxed);
            lane.beat.store(self.beat.load(Relaxed), Relaxed);
            lane.end.store(end, Release);
            if frame >= end {
                lane.sealed.store(true, Release);
            }
        }
    }
}

impl Control {
    /// The caller reserves one output reader first. Its optional print is
    /// followed by zero or more stereo input pairs in device request order.
    /// Reserve all destinations together. The writer prepares all PCM before admission.
    pub(crate) fn prepare_scene(
        &mut self,
        scene: u64,
        start: impl Into<hex_engine::session_playback::recording_clock::Start>,
        epoch: u64,
        midi: Option<(Target, Replay)>,
        reader: &mut Reader,
        physical: &[u64],
    ) -> Result<Vec<RecordedCell>, Invalid> {
        let source = reader
            .source_binding()
            .ok_or(Invalid("missing recording source"))?;
        let generation = source.context.project_generation;
        if scene == 0
            || physical.len() > crate::input_capture::MAX_INPUT_PAIRS
            || reader
                .scene_monitors
                .iter()
                .any(|(t, _)| !physical.contains(t))
            || reader.rate != self.rate
            || reader.console.is_some()
            || !self
                .active
                .as_ref()
                .is_some_and(|s| Arc::ptr_eq(s, &reader.state))
            || reader.state.load(Acquire) != PENDING
        {
            return Err(Invalid("prepare a new input for this scene"));
        }
        let print = match reader.sources.as_ref() {
            [super::super::Source::Track(id)] if !reader.input_gains.is_empty() => Some(*id),
            [] => None,
            _ => return Err(Invalid("choose one routed print for the scene")),
        };
        let mut tracks = Vec::new();
        let mut instrument = None;
        let mut replay = None;
        if let Some((target, prepared)) = midi {
            if target.project_generation != generation
                || target.transport_epoch != epoch
                || target.audio_revision != source.audio_revision
                || target.canonical_revision != source.context.editor_revision
                || target.output_identity != source.output_identity
                || target.capture.sample_rate != self.rate
                || !matches!(
                    target.capture.route,
                    hex_engine::midi_capture::MidiCaptureRoute::SessionCell { .. }
                )
            {
                return Err(Invalid("the scene recording source changed"));
            }
            tracks.push(target.capture.track.value());
            instrument = Some(target.capture.take_id);
            replay = Some(Box::new(prepared));
        }
        tracks.extend(print);
        tracks.extend_from_slice(physical);
        if tracks.len() < 2
            || tracks
                .iter()
                .enumerate()
                .any(|(i, &t)| t == 0 || tracks[..i].contains(&t))
        {
            return Err(Invalid("choose distinct armed tracks for this scene"));
        }
        if tracks.len() > self.console.free_slots() {
            return Err(Invalid("wait for a clip save before recording this scene"));
        }
        let mut leader = Take::pending(
            self.rate,
            tracks[0],
            scene,
            generation,
            epoch,
            instrument.map(|_| UNSET),
        )?;
        let start = start.into();
        leader.admission.grid = Some(start.grid);
        leader.admission.earliest = start.earliest;
        leader.admission.midi_id = instrument;
        leader.recording = Some(Arc::clone(&reader.state));
        if print == Some(leader.cell.track) {
            leader.gains = reader.input_gains.clone();
        }
        let mut others = Vec::with_capacity(tracks.len() - 1);
        for &track in &tracks[1..] {
            let mut audio = Take::pending(self.rate, track, scene, generation, epoch, None)?;
            audio.admission.grid = Some(start.grid);
            audio.admission.earliest = start.earliest;
            if print == Some(track) {
                audio.gains = reader.input_gains.clone();
            }
            others.push(Source {
                take: Arc::new(audio),
                replay: None,
            });
        }
        leader.additional = others.into_boxed_slice();
        let cells = leader.lanes().map(|t| t.cell).collect();
        let root =
            self.publish_monitored(leader, replay, std::mem::take(&mut reader.scene_monitors))?;
        let mut audio = std::iter::once(&root)
            .chain(root.additional.iter().map(|s| &s.take))
            .filter(|t| !t.midi);
        reader.console = audio.clone().next().cloned();
        if print.is_some() {
            audio.next();
        }
        reader.scene_inputs = audio.cloned().collect();
        reader.scene_owner = Some(root);
        Ok(cells)
    }
}

impl Callback {
    /// Only a print sourced solely from the instrument in this reservation
    /// shares its MIDI placement. A mixed bus keeps its own capture clock.
    /// Called while the launch is pending, before any route is transferred.
    pub(crate) fn align_scene_print(
        &mut self,
        delay: impl FnOnce(u64) -> Option<(u32, u32)>,
    ) -> bool {
        let Some(take) = self.console.active.as_ref().map(|b| &b.source.take) else {
            return true;
        };
        let Some(active) = self.active.as_mut().filter(|c| take.records(c)) else {
            return true;
        };
        if !take.midi
            || active.layout.tracks.as_ref() != [take.cell.track]
            || !active.layout.returns.is_empty()
            || active.layout.main
        {
            return true;
        }
        // The MIDI ledger subtracts Main delay from a key's frame. Its
        // signal arrives at the tap later, so both delays precede frame zero.
        let timing = delay(take.cell.track).and_then(|(main, tap)| {
            let shift = u64::from(main) + u64::from(tap);
            let reserved = take.audio_lane()?.reserved_audio_frames();
            (shift + (FRAMES as u64) < reserved).then_some((main, shift))
        });
        let Some((main, shift)) = timing else {
            // Cancelling hides this reservation from console_take(). Finish
            // the bound writer here while its identity is still known.
            take.abort_scene();
            self.end(End::SourceChanged);
            return false;
        };
        active.print_main_latency = main;
        active.print_skip = shift;
        active.print_delay = shift;
        true
    }

    /// An aborted Arm can precede this span's first render. Inspect the
    /// incoming owner too. No late or unrelated terminal may stop a new take.
    pub(crate) fn complete_scene_midi(&mut self, id: u64, delivered: Option<u64>) {
        self.console.poll();
        let Some(take) = self
            .console
            .active
            .as_ref()
            .map(|s| &s.source.take)
            .filter(|t| !t.additional.is_empty() && t.admission.midi_id == Some(id))
        else {
            return;
        };
        if delivered.is_some() && take.boundary().map(|b| b.0) == delivered {
            return;
        }
        take.abort_scene();
        if let Some(state) = &take.recording {
            request_stop(state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn source() -> AppliedAudioSource {
        AppliedAudioSource {
            context: hex_engine::AudioSourceContext {
                project_generation: 1,
                editor_revision: 2,
            },
            audio_revision: 3,
            output_identity: 4,
        }
    }
    #[cfg(feature = "allocation-probe")]
    #[test]
    fn editor_trigger_reserves_one_or_five_audio_lanes_without_initializing_pcm() {
        let mut largest = 0;
        for lanes in [1, 5, 1, 5] {
            let (mut control, _callback) = crate::sample_recording::channel(48_000);
            let mut reader = control.start_bound(source()).unwrap();
            let start = std::time::Instant::now();
            let editor = allocation_counter::measure(|| {
                if lanes == 1 {
                    control
                        .prepare_console(punch::Request {
                            track: 1,
                            scene: 4,
                            generation: 1,
                            epoch: 8,
                            grid: LaunchQuantization::Quarter,
                            input: punch::Input::Audio(&mut reader),
                        })
                        .unwrap();
                } else {
                    reader.input_gains = Box::new([1.0]);
                    reader.sources = Box::new([crate::sample_recording::Source::Track(1)]);
                    let cells = control
                        .prepare_scene(
                            4,
                            LaunchQuantization::Quarter,
                            8,
                            None,
                            &mut reader,
                            &[2, 3, 4, 5],
                        )
                        .unwrap();
                    assert_eq!(cells.len(), lanes);
                }
            });
            let trigger = start.elapsed();
            let writer = std::thread::scope(|s| {
                s.spawn(move || allocation_counter::measure(|| assert!(reader.ready())))
                    .join()
                    .unwrap()
            });
            eprintln!(
                "{lanes} lanes · control {trigger:?} {} bytes · ready {:?} {} writer bytes",
                editor.bytes_total,
                start.elapsed(),
                writer.bytes_total
            );
            largest = largest.max(editor.bytes_total);
            assert!(
                writer.bytes_total + editor.bytes_total
                    >= (lanes * audio_frames(48_000).unwrap() * 8) as u64
            );
        }
        assert!(largest < 256 * 1024, "editor allocated {largest} bytes");
    }
    #[test]
    fn interrupted_reservation_never_admits_a_partial_scene() {
        for rate in [44_100, 48_000] {
            let (mut control, mut callback) = crate::sample_recording::channel(rate);
            let mut reader = control.start_bound(source()).unwrap();
            control
                .prepare_scene(
                    4,
                    LaunchQuantization::Immediate,
                    8,
                    None,
                    &mut reader,
                    &[2, 3],
                )
                .unwrap();
            assert!(
                reader
                    .scene_inputs
                    .iter()
                    .all(|t| t.samples.get().is_none())
            );
            let first = &reader.scene_inputs[0];
            assert!(!first.write(0, &[[0.75; 2]]));
            first.reserve_samples().unwrap();
            assert_eq!(
                first.samples.get().unwrap().len(),
                audio_frames(rate).unwrap()
            );
            assert_eq!(first.available(), 0);
            callback.begin(64);
            assert!(callback.selection().is_none());
            assert_eq!(control.console_punch(), None);
            reader.abort_scene();
            assert!(!reader.ready());
            assert!(reader.scene_inputs[1].samples.get().is_none());
            assert!(reader.scene_inputs.iter().all(|t| t.available() == 0));
            callback.begin(64);
            assert!(callback.selection().is_none());
            assert!(
                control
                    .queue_console(LaunchQuantization::Immediate)
                    .is_err()
            );
        }
    }

    #[test]
    fn wait_for_every_input_and_preserve_the_clock_when_a_pair_is_late() {
        let (mut control, mut callback) = crate::sample_recording::channel(8_000);
        let mut reader = control.start_bound(source()).unwrap();
        let grid = LaunchQuantization::Quarter;
        for invalid in [&[][..], &[1], &[1, 1], &[2, 0], &[1, 2, 3, 4, 5]] {
            assert!(
                control
                    .prepare_scene(4, grid, 8, None, &mut reader, invalid)
                    .is_err()
            );
            assert_eq!(control.console_capacity(0).free_loops, 16);
        }
        let cells = control
            .prepare_scene(4, grid, 8, None, &mut reader, &[2, 1, 7, 5])
            .unwrap();
        assert_eq!(cells.len(), 4);
        let room = control.console_capacity(0);
        assert!(room.multi_track);
        assert_eq!((room.free_loops, room.free_cells), (12, 0));
        assert_eq!(reader.scene_inputs.len(), 4);
        assert!(reader.ready());
        for at in [8, 12] {
            callback.begin(4);
            callback.begin_console(1, 8, at, true, |_| Some((at + 2, 100)), |_| true);
            assert!(callback.punch_console(
                at,
                0..4,
                None,
                |_| Some((at + 2, 100)),
                |tracks, _| {
                    assert_eq!(at, 12);
                    assert_eq!(tracks, &[2, 1, 7, 5]);
                    true
                }
            ));
            for lane in &reader.scene_inputs {
                assert_eq!(lane.input_origin(), Some(8));
                if at == 8 {
                    assert!(lane.punch().is_none());
                    lane.input_ready();
                } else {
                    assert_eq!(lane.punch(), Some((14, 100)));
                }
            }
            callback.finish(true);
        }
        assert!(control.queue_next_cell(cells[0], 6, grid).is_err());
        control.queue_console(grid).unwrap();
        callback.begin_console(1, 8, 16, true, |_| Some((18, 200)), |_| true);
        for &cell in &cells {
            assert_eq!(control.console_boundary_for(cell), Some((18, 200)));
        }
        callback.begin_console(1, 8, 20, true, |_| None, |_| true);
        control.cancel_console_cell(cells[1]);
        assert_eq!(callback.console_observation().0.unwrap().tracks().len(), 3);
        callback.revoke_console_output();
        assert!(callback.console_observation().0.is_none());
        assert_eq!(control.console_capacity(24).free_loops, 16);
    }

    #[test]
    fn a_new_pair_never_displaces_the_fifteen_owners_already_waiting_for_a_save() {
        let (mut control, mut callback) = crate::sample_recording::channel(8000);
        for i in 1..=15 {
            control.arm_console(i, 1, 1, 8, Some(i * 2), None).unwrap();
            control
                .queue_console(LaunchQuantization::Immediate)
                .unwrap();
            callback.begin_console(1, 8, i * 2 + 1, true, |_| Some((i * 2 + 1, 100)), |_| true);
        }
        let mut reader = control.start_bound(source()).unwrap();
        assert!(
            control
                .prepare_scene(
                    2,
                    LaunchQuantization::Quarter,
                    8,
                    None,
                    &mut reader,
                    &[18, 19]
                )
                .is_err()
        );
        assert!(reader.console.is_none());
        assert_eq!(control.console_capacity(32).free_loops, 1);
        assert_eq!(callback.console_observation().0.unwrap().tracks().len(), 15);
    }
    #[test]
    fn scene_monitors_follow_their_own_punch_and_cut_without_feeding_the_print() {
        use hex_project::{Command, Created, Editor, Project, TrackCommand};
        let mut editor = Editor::new(Project::new(48000).unwrap(), 8).unwrap();
        let mut track = || {
            let Created::Track(id) = editor
                .execute(Command::from(TrackCommand::AddTrack {
                    name: "input".into(),
                }))
                .unwrap()
            else {
                panic!("missing track")
            };
            OutputCaptureId::Track(id)
        };
        let print = track();
        let (mut control, mut callback) = crate::sample_recording::channel(48000);
        let mut reader = control
            .start_bound_input(source(), print, &[(track(), 1.0)])
            .unwrap();
        let grid = LaunchQuantization::Quarter;
        let (mut a, feed_a) = crate::input_capture::test_monitor_source();
        let (mut b, feed_b) = crate::input_capture::test_monitor_source();
        a.submit(&[0.25; 768]);
        let mut signal = [-0.5; 768];
        signal[64..].fill(-0.25);
        b.submit(&signal);
        reader.monitor_scene_input(21, feed_a).unwrap();
        reader.monitor_scene_input(22, feed_b).unwrap();
        assert!(
            reader
                .monitor_scene_input(22, crate::input_capture::test_monitor_source().1)
                .is_err()
        );
        assert!(
            control
                .prepare_scene(4, grid, 8, None, &mut reader, &[21, 23])
                .is_err()
        );
        assert_eq!(control.console_capacity(0).free_loops, 16);
        let cells = control
            .prepare_scene(4, grid, 8, None, &mut reader, &[21, 22, 23])
            .unwrap();
        assert!(reader.ready());
        for lane in &reader.scene_inputs {
            lane.input_ready();
        }
        let clock = hex_engine::PreparedTempoMap::prepare(
            hex_project::TempoMap::constant(48000, hex_project::Tempo::DEFAULT).unwrap(),
            48000,
        )
        .unwrap();
        callback.begin(64);
        callback.begin_console(1, 8, 0, true, |_| Some((8, 0)), |_| true);
        assert!(callback.punch_console(0, 0..64, None, |_| Some((8, 0)), |_, _| true));
        let mut exercise = || {
            callback.stage_scene_monitors(0, 17);
            callback.stage_scene_monitors(17, 47);
            for _ in 0..2 {
                callback.stage_scene_monitors(0, 64);
                let loops = callback.console_observation().0.unwrap();
                assert_eq!(loops.tracks().len(), 4);
                for channel in loops.tracks().iter() {
                    let mut dry = [[0.0; 2]; 64];
                    channel.render(0, &mut dry, &clock);
                    let value = match channel.track() {
                        21 => 0.25,
                        22 => -0.5,
                        _ => 0.0,
                    };
                    assert_eq!(dry[..8], [[0.0; 2]; 8]);
                    assert_eq!(
                        dry[8],
                        [value; 2],
                        "monitor at punch on {}",
                        channel.track()
                    );
                    assert_eq!(dry[8..], [[value; 2]; 56]);
                }
            }
            for lane in &reader.scene_inputs {
                assert!(lane.write(0, &[[0.125; 2]; 88]));
            }
            #[cfg(feature = "allocation-probe")]
            a.disconnect();
            control
                .queue_console(LaunchQuantization::Immediate)
                .unwrap();
            callback.begin_console(1, 8, 64, true, |_| Some((96, 0)), |_| true);
            callback.stage_scene_monitors(64, 64);
            assert_eq!(
                control.scene_monitor_failed(cells[1]),
                cfg!(feature = "allocation-probe")
            );
            assert!(!control.scene_monitor_failed(cells[2]));
            let loops = callback.console_observation().0.unwrap();
            for channel in loops.tracks().iter() {
                let mut out = [[0.0; 2]; 64];
                channel.render(64, &mut out, &clock);
                let before = match channel.track() {
                    21 if !cfg!(feature = "allocation-probe") => 0.25,
                    22 => -0.25,
                    _ => 0.0,
                };
                assert_eq!(out[..32], [[before; 2]; 32]);
                let after = if channel.track() == cells[0].track {
                    0.0
                } else {
                    0.125
                };
                assert_eq!(out[32..], [[after; 2]; 32]);
            }
            callback.revoke_console_output();
            callback.begin_console(1, 8, 128, false, |_| None, |_| false);
            assert!(callback.console_observation().0.is_none());
        };
        #[cfg(feature = "allocation-probe")]
        assert_eq!(
            allocation_counter::measure(&mut exercise),
            Default::default()
        );
        #[cfg(not(feature = "allocation-probe"))]
        exercise();
    }
}
