//! Explicit controlled-worker coverage of the live set.
use super::*;

#[test]
#[ignore = "requires verified local SDK receipts and the controlled keyboard fixture"]
fn live_hosted_mix() {
    deadline::qualify(|rate, quantum, changes| hosted_mix(rate, quantum, changes, false));
}

#[test]
#[ignore = "optimized continuous worker delivery against the controlled instrument"]
fn live_paced_worker() {
    deadline::qualify_continuous(|rate, quantum, changes| hosted_mix(rate, quantum, changes, true));
}

use crate::{
    candidate_custody::native_source_test_fixture as fixture,
    native_callback_owner::{Guard, NativeCallbackOwner},
    prepared::native_sources::tests as sdk,
};
use hex_lattice::{ProcessorChainOwner, ProcessorInstanceIdentity};
use hex_lattice_contract::ForeignProcessorBinding as Binding;
use std::time::Duration;

struct Worker {
    data: Guard<NativeCallbackOwner>,
    root: crate::candidate_custody::CandidateRoot,
    binding: Binding,
    times: Vec<deadline::Sample>,
    waits: Vec<u128>,
    consumer: Option<deadline::Consumer>,
}

impl Worker {
    // Only the compressed oracle and setup/teardown synchronize with the
    // source. During paced playback, observe it once at each consumption edge.
    fn render(
        &mut self,
        out: &mut [Frame],
        at: u64,
        clock: Option<crate::sample_recording::OutputClock>,
    ) {
        let mut host = [0.0f32; 256];
        let mut frames = None;
        let mut consumer = self.consumer.as_mut().filter(|_| clock.is_some());
        if let Some(c) = consumer.as_deref_mut() {
            c.next();
            // The first playing quantum preceded arming. At the start of
            // quantum two the output consumes the worker's first block.
            let due = (at / out.len() as u64).saturating_sub(1);
            if due > 0 {
                c.observe(
                    fixture::original_worker_published_blocks(&self.root, self.binding)
                        .is_some_and(|count| count >= due),
                );
            }
        }
        let mut timer = Timer::begin(at);
        let counts = allocation_counter::measure(|| {
            self.data.owner_mut().unwrap().run(|callback, _| {
                callback.begin_block();
                callback.begin_native_effect_callback(out.len()).unwrap();
                timer.begun = timer.start.elapsed().as_nanos();
                let result = callback.render(out);
                timer.rendered = timer.start.elapsed().as_nanos();
                assert!(result.is_ok(), "{result:?}");
                if let Some(clock) = clock {
                    callback.set_sample_recording_output_clock(Some(clock));
                }
                assert!(crate::device::finish_host_chunk(
                    callback,
                    &mut host[..2 * out.len()],
                    out,
                    2,
                    &result,
                    at,
                    timer.start
                ));
                frames = callback
                    .plugins
                    .native_sources()
                    .test_committed_frames(self.binding);
            });
        });
        if let Some(c) = consumer {
            c.delivered(timer.start);
            assert_eq!(counts, Default::default());
            assert!(frames.is_some(), "inactive processor at {at}");
            if self
                .root
                .take_native_source_concealed_output(self.binding)
                .is_some()
            {
                c.concealed += 1;
            }
            return;
        }
        let mut sample = timer.finish();
        assert_eq!(counts, Default::default());
        let wait = Instant::now();
        if let Some(frames) = frames {
            let committed = frames / out.len() as u64;
            while fixture::original_worker_published_blocks(&self.root, self.binding).unwrap_or(0)
                < committed
            {
                assert!(
                    wait.elapsed() < Duration::from_secs(2),
                    "missing worker output at {at}"
                );
                std::thread::yield_now();
            }
        }
        if clock.is_some() {
            assert!(frames.is_some(), "inactive processor at {at}");
            sample.wait = wait.elapsed().as_nanos();
            self.waits.push(sample.wait);
            self.times.push(sample);
        }
    }
}

fn prepare(control: &mut Control, quantum: usize) -> (Set, Playback, Binding) {
    let mut selected = None;
    let set = mix(control.rate, |editor| {
        let Created::Track(track) = editor
            .execute(
                hex_project::MidiCommand::AddMidiTrack {
                    name: "keys".into(),
                }
                .into(),
            )
            .unwrap()
        else {
            panic!("instrument track")
        };
        let identity = ProcessorInstanceIdentity::new(
            ProcessorChainOwner::Track(track.value()),
            editor.project().next_identity(),
        )
        .unwrap();
        let binding = sdk::source_for_profile_with_authored_mode(
            control,
            identity,
            "processing",
            quantum as u16,
            None,
            &[],
            crate::plugin_effects::PluginProfile::Instrument,
        );
        let state = control.native_source_prepared_state(binding).unwrap();
        editor
            .execute(hex_project::DeviceCommand::InsertInstrument { track, state }.into())
            .unwrap();
        selected = Some(binding);
        track
    });
    let binding = selected.unwrap();
    control.publish_native_source_endpoint(binding).unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let revision = loop {
        let result = crate::plugin_effects::Hosting::prepare_on_control(
            control,
            &[binding],
            &[],
            &mut |effects| {
                effects.prepare_registered_source_revision(
                    &set.project,
                    &set.sources,
                    11,
                    hex_engine::PreparedDeviceResourcesInputs {
                        sine_table: Arc::new(hex_devices::SineTable::new()),
                        previous_session: None,
                        transforms: &Default::default(),
                        resources: &set.resources,
                        max_scan_frames: 100_000,
                        cancel: &AtomicBool::new(false),
                    },
                    None,
                )
            },
        );
        match result {
            Ok(ready) => break ready,
            Err(
                crate::prepared::NativeControlError::PreparationBusy
                | crate::prepared::NativeControlError::SelectionBusy,
            ) => {
                assert!(Instant::now() < deadline, "processor preparation");
                std::thread::yield_now();
            }
            Err(error) => panic!("compile: {error}"),
        }
    };
    let graph =
        Playback::try_from_prepared_with_device_resources(Arc::new(revision), &set.resources)
            .unwrap();
    (set, graph, binding)
}

fn hosted_mix(rate: u32, quantum: usize, changes: u64, paced: bool) -> usize {
    assert_eq!(
        std::env::var("HEX_ORIGINAL_INSTANCE_VARIANT").as_deref(),
        Ok("127")
    );
    let _serial = serial();
    let (mut control, mut callback) = channel(rate).unwrap();
    control
        .configure_plugin_callback_quantum(&mut callback, quantum as u16)
        .unwrap();
    let (data, errors, terminals) = reserve_native(callback, Arc::clone(&control.status));
    let retirement = NativeRetirement::new(terminals, control.native_candidate_root());
    control.enable_native_custody().unwrap();
    control
        .configure_device_resource_publication_on_control(ordinary::resource_limits())
        .unwrap();
    control
        .configure_ordinary_streaming_on_control(fixture::domain_for_sources(2), 3, 4096)
        .unwrap();
    control
        .configure_native_source_preparation(2, fixture::source_reservation())
        .unwrap();
    let (set, mut graph, binding) = prepare(&mut control, quantum);
    let capacity = line(rate, changes) as usize / quantum;
    let mut worker = Worker {
        data,
        root: control.native_candidate_root(),
        binding,
        times: Vec::with_capacity(capacity),
        waits: Vec::with_capacity(capacity),
        consumer: paced.then(|| deadline::Consumer::new(rate, quantum)),
    };
    let step = quantum as u64;
    // The bridge reserves two full quanta. The controlled instrument has
    // no additional algorithmic delay.
    let delay = 2 * step;
    assert_eq!(u64::from(graph.main_output_latency_frames()), delay);
    let token = control
        .begin_audio_candidate_domain_preparation(
            hex_stream::StreamConfig::with_pool_pages(4),
            vec![set.source],
            hex_stream::StreamReadinessReservation {
                extents_per_role: 3,
            },
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while control
        .poll_audio_candidate_domain_preparation(token)
        .unwrap()
        != crate::AudioCandidateDomainPreparationProgress::Ready
    {
        assert!(Instant::now() < deadline, "stream preparation");
        std::thread::yield_now();
    }
    let input = Arc::new(
        control
            .new_computer_keyboard_input_on_control()
            .unwrap()
            .with_recording_support()
            .unwrap(),
    );
    graph
        .prepare_computer_keyboard(&set.project, set.keys, Arc::clone(&input))
        .unwrap();
    worker.data.owner_mut().unwrap().run(|c, _| c.begin_block());
    let context = hex_engine::AudioSourceContext {
        project_generation: 7,
        editor_revision: 3,
    };
    control
        .publish_with_admission_and_source_on_control(
            graph,
            PublicationPolicy::InheritRuntime,
            context,
            |_| Ok::<_, ()>(()),
        )
        .unwrap_or_else(|_| panic!("mixed publication"));
    control.command(PlaybackCommand::Play).unwrap();
    let mut block = [[0.; 2]; 128];
    let out = &mut block[..quantum];
    while !control.status.playing.load(Acquire) {
        worker.render(out, 0, None);
        assert!(Instant::now() < deadline, "initial playback");
        std::thread::yield_now();
    }
    let mut at = control.status.performance_frame.load(Acquire);
    assert_eq!(at, step);
    let tracks = [set.keys, set.print, set.monitor];
    let (mut interface, mut take) = arm(
        &mut control,
        &input,
        &set.project,
        tracks,
        set.scenes[1],
        rate,
    );
    interface.submit(at, 256);
    interface.submit(at + 256, 256);
    let start = line(rate, 1);
    let cut = line(rate, 5);
    let period = cut - start;
    let on = start.div_ceil(delay) * delay + 3 * delay;
    let off = on + 2 * delay;
    let mut ended = false;
    let mut released = false;
    let mut punch = BTreeSet::new();
    let mut seen = BTreeSet::new();
    for index in 1..=changes {
        if index == 5 {
            control
                .sample_recording
                .queue_console(LaunchQuantization::ThirtySecond)
                .unwrap();
        }
        let scene = set.scenes[index as usize % 2];
        let ticket = control
            .action_with_ticket(hex_engine::PlaybackAction::Session(
                SessionPlaybackCommand::LaunchScene {
                    scene,
                    quantization: LaunchQuantization::ThirtySecond,
                },
            ))
            .unwrap();
        let boundary = line(rate, index);
        seen.clear();
        while at <= boundary {
            if at == on {
                input.set_key(0, Some((60, 120, 1))).unwrap();
            }
            if at == off {
                input.set_key(0, None).unwrap();
            }
            let mut clock = interface.clock(at);
            clock.graph_latency_frames = Some(delay as u32);
            worker.render(out, at, Some(clock));
            if !ended {
                if !released {
                    interface.submit(at + 512, quantum);
                }
                if let Some(frames) = take.poll_on_worker().expect("input alignment") {
                    assert_eq!(frames, period);
                    ended = true;
                }
                if !released && take.confirmed_frames() == period {
                    SceneInterface::finish(&take);
                    released = true;
                }
            }
            let receipt = control.drain_session_route_transitions(|e| {
                let t = e.transition;
                if tracks.contains(&t.track) {
                    assert_eq!(t.performance_frame, start);
                    assert!(punch.insert(t.track));
                } else {
                    assert_eq!(t.scene, Some(scene));
                    assert_eq!(t.performance_frame, boundary);
                    assert!(seen.insert(t.track));
                }
            });
            assert!(!receipt.overflowed);
            for (offset, actual) in out.iter().enumerate() {
                let frame = at + offset as u64;
                let Some(audible) = frame.checked_sub(delay) else {
                    assert_eq!(*actual, [0.; 2], "unexpected signal in the bridge preroll");
                    continue;
                };
                let mut row = audible * 16 / u64::from(rate);
                if line(rate, row + 1) <= audible {
                    row += 1;
                }
                let mut expected = reference(rate, row, audible);
                let key = if audible < cut {
                    (on..off).contains(&audible)
                } else {
                    (on - delay..off - delay).contains(&(start + (audible - cut) % period))
                };
                if key {
                    expected[0] -= 2. * 120. / 127.;
                    expected[1] += 2. * 120. / 127.;
                }
                for ch in 0..2 {
                    assert!(
                        (actual[ch] - expected[ch]).abs() < 1e-6,
                        "{rate}/{quantum} frame {frame}, boundary {boundary}: {actual:?} vs {expected:?}"
                    );
                }
            }
            at += step;
            assert_eq!(control.status.performance_frame.load(Acquire), at);
        }
        assert_eq!(seen, set.backing);
        assert_eq!(control.status.consumed_command.load(Acquire), ticket);
        assert_eq!(control.status.rejected_action(), None);
        control.reclaim();
    }
    assert!(ended);
    assert_eq!(punch, BTreeSet::from(tracks));
    let mut printed = vec![[0.; 2]; period as usize];
    assert!(
        take.output
            .console
            .as_ref()
            .unwrap()
            .copy_confirmed(0, &mut printed)
    );
    verify_take(&mut control, rate, on - delay, off - delay, 60, &printed);
    for (i, sample) in printed.into_iter().enumerate() {
        let signal = if (on - delay..off - delay).contains(&(start + i as u64)) {
            120. / 127.
        } else {
            0.
        };
        assert_eq!(sample, [signal; 2], "printed frame {i}");
    }
    assert_eq!(control.status.stream_starved_callbacks.load(Acquire), 0);
    let misses = if let Some(consumer) = worker.consumer.take() {
        consumer.report(2)
    } else {
        assert_eq!(worker.times.len() as u64, line(rate, changes) / step);
        let mut waits = std::mem::take(&mut worker.waits);
        waits.sort_unstable();
        eprintln!(
            "live_worker rate={rate} calls={} wait_p50_ns={} wait_p99_ns={} wait_max_ns={}",
            waits.len(),
            waits[waits.len() / 2],
            waits[waits.len() * 99 / 100],
            waits.last().unwrap()
        );
        let budget = 2 * quantum as u128 * 1_000_000_000 / u128::from(rate);
        let late = worker
            .times
            .iter()
            .filter(|sample| sample.wall + sample.wait > budget)
            .count();
        report(rate, quantum, changes, std::mem::take(&mut worker.times)) + late
    };
    control.stop();
    worker.render(out, at, None);
    assert!(!control.status.playing.load(Acquire));
    assert!(control.retire_audio_candidate_domain(token));
    control.request_shutdown();
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        worker.render(out, at, None);
        control.reclaim();
        if let Some(summary) = control.recover_audio_candidate_domain(token) {
            assert!(summary.worker_joined && summary.accounting_complete);
            break;
        }
        assert!(Instant::now() < deadline, "verified source retirement");
        std::thread::yield_now();
    }
    let mut retirement = sdk::rendering::close_backend(worker.data, errors, retirement);
    let returned = sdk::recover(&mut control, binding);
    assert!(returned.error.is_none() && returned.cleanup_error.is_none());
    assert!(
        matches!(returned.disposal,hex_plugin_host::native::PreparationDisposal::Reaped(task) if task.status.success())
    );
    drop(control);
    finish(&mut retirement);
    misses
}
