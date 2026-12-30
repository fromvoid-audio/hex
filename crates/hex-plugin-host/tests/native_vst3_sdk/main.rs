//! Original owned SDK modules only; never installed plug-ins or the Hex UI.
use super::*;
use crate::transport::Events;
use hex_plugin_state::decode;
use std::path::PathBuf;

fn build() -> InstanceBuild {
    InstanceBuild::inspect(&PathBuf::from(
        std::env::var_os("HEX_VST3_INSTANCE_RECEIPT").expect("explicit native instance receipt"),
    ))
    .unwrap()
}
fn fixture(name: &str) -> PathBuf {
    PathBuf::from(
        std::env::var_os("HEX_VST3_MACOS_RECEIPT").expect("explicit original SDK fixtures"),
    )
    .parent()
    .unwrap()
    .join("hex-vst3-host.app/Contents/Resources/fixtures")
    .join(format!("{name}.vst3"))
}
fn class() -> ClassId {
    ClassId::new([
        0x48, 0x45, 0x58, 0x50, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12,
    ])
    .unwrap()
}
fn options() -> Options {
    Options {
        preparation: Preparation {
            binding: Binding {
                root: 1,
                instance: 2,
                graph: 3,
                epoch: 4,
            },
            sample_rate: 48000.0,
            quantum: 8,
            input_channels: 2,
            output_channels: 2,
            limits: Limits {
                startup: Duration::from_secs(3),
                exchange: Duration::from_secs(1),
                retirement: Duration::from_secs(3),
            },
        },
        presentation: PresentationLatency {
            input_frames: 77,
            output_frames: 91,
        },
    }
}
fn request(config: &Configuration, n: u64) -> Block {
    let mut block = Block {
        binding: config.binding,
        sequence: n,
        first_frame: n * u64::from(config.quantum),
        frames: config.quantum,
        pcm: [[0.0; 2]; 256],
        events: Events::default(),
        parameters: crate::transport::Parameters::default(),
        timing: None,
        timing_changes: Default::default(),
    };
    for (i, frame) in block.pcm[..usize::from(block.frames)]
        .iter_mut()
        .enumerate()
    {
        let position = block.first_frame + i as u64;
        *frame = [
            (position + 1) as f32 / 256.0,
            -((position + 3) as f32) / 512.0,
        ];
    }
    block
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn offline_retirement_requires_stop_but_skips_sdk_deactivation() {
    let build = build();
    // Variant 100 refuses setActive(false). Variant 58 refuses setProcessing(false).
    for (variant, clean) in [(100, true), (58, false)] {
        let case = Case::new();
        let events = case.root.join("module-events");
        let child_events = events.clone();
        let source = source();
        let state = startup_state(&source, false, 0);
        let setup = case.setup(variant);
        let mut instance = Pending::prepare_with_restore(
            &build,
            source,
            options().preparation,
            Some(state),
            PreparationCancellation::new_on_control().unwrap(),
            move |command| {
                setup(command);
                command
                    .arg("--offline")
                    .env("HEX_ORIGINAL_INSTANCE_MODULE_EVENTS", child_events);
            },
        )
        .unwrap()
        .complete_with_plan_on_control(protocol::PresentationPlan::AllowUnknown)
        .unwrap();
        let input = request(instance.configuration(), 0);
        let output = instance.exchange_on_worker(input).unwrap();
        assert_eq!(
            output.pcm[0],
            [input.pcm[0][0] * 0.375, input.pcm[0][1] * 0.375]
        );
        let result = instance.stop_and_reap_on_control();
        if clean {
            let retired = result.unwrap();
            assert!(retired.status.success());
            assert_eq!(
                retired.terminal.unwrap(),
                Terminal {
                    blocks: 1,
                    frames: 8,
                    failure: 0,
                    closed: true,
                    unloaded: false,
                }
            );
        } else {
            assert!(result.is_err());
            let retired = instance.cancel_and_reap_on_control().unwrap();
            assert!(!retired.status.success());
            assert!(retired.terminal.unwrap().failure != 0);
        }
        assert!(instance.child_id_on_control().is_none());
        assert_eq!(
            fs::read(events).unwrap(),
            b"E",
            "offline worker must not deactivate or unload"
        );
    }
}
#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_guarded_client_prepares_persistent_pcm_and_normal_direct_reap() {
    let build = build();
    let source =
        Source::inspect_on_control(&fixture("processing"), "Contents/MacOS/fixture", class())
            .unwrap();
    let identity = source.identity();
    let cancellation = PreparationCancellation::new_on_control().unwrap();
    let mut instance = Prepared::prepare_on_control(
        &build,
        source,
        options(),
        cancellation,
        TrustUserCode::Acknowledged,
    )
    .unwrap();
    let initial_storage = instance.retained_storage_on_control().unwrap();
    assert_eq!(initial_storage.shared_groups, 3);
    assert_eq!(initial_storage.shared_handle_bound, 5);
    assert_eq!(initial_storage.ipc_handle_bound, 3);
    assert_eq!(initial_storage.native_child_lifetime_bound, 1);
    let original_capacity = instance.config.bundle.capacity();
    instance.config.bundle.reserve_exact(1024);
    let storage = instance.retained_storage_on_control().unwrap();
    assert_eq!(
        storage.data_bytes - initial_storage.data_bytes,
        instance.config.bundle.capacity() - original_capacity,
        "wire path length must not hide retained String capacity"
    );
    #[cfg(feature = "allocation-probe")]
    {
        let measured = allocation_counter::measure(|| {
            assert_eq!(instance.retained_storage_on_control(), Some(storage));
        });
        assert_eq!((measured.count_total, measured.bytes_total), (0, 0));
        assert_eq!((measured.count_current, measured.bytes_current), (0, 0));
    }
    let state = decode(&instance.ready().initial_state).unwrap();
    assert_eq!(state.identity, identity);
    assert_eq!(state.component.unwrap().len(), 32);
    assert!(state.controller.is_none());
    assert_eq!(&state.component.unwrap()[..4], b"HXPS");
    assert_eq!(
        instance.ready().presentation,
        protocol::Presentation::Applied
    );
    assert_eq!(instance.ready().algorithmic_latency_frames, 0);
    for n in 0..4 {
        let block = request(instance.configuration(), n);
        let output = instance.exchange_on_worker(block).unwrap();
        assert_eq!(
            (
                output.binding,
                output.sequence,
                output.first_frame,
                output.frames
            ),
            (block.binding, n, n * 8, 8)
        );
        for (actual, input) in output.pcm[..8].iter().zip(block.pcm) {
            assert_eq!(
                *actual,
                [
                    input[0] * (0.5 + n as f32 * 0.125),
                    input[1] * (0.5 + n as f32 * 0.125)
                ]
            );
        }
    }
    let result = instance.stop_and_reap_on_control();
    assert!(
        result.is_ok(),
        "retirement {result:?}; observed {:?}",
        instance.retired
    );
    let retired = result.unwrap();
    assert!(retired.status.success());
    assert_eq!(
        retired.terminal.unwrap(),
        Terminal {
            blocks: 4,
            frames: 32,
            failure: 0,
            closed: true,
            unloaded: true
        }
    );
    assert!(instance.child_id_on_control().is_none());
    assert_eq!(instance.retained_storage_on_control(), Some(storage));
    assert!(
        instance
            .exchange_on_worker(request(instance.configuration(), 4))
            .is_err()
    );
}

use std::{
    fs,
    sync::{
        atomic::{AtomicU64, Ordering as AtomicOrdering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::Instant,
};
static PROCESS_START_NANOS: std::sync::OnceLock<u128> = std::sync::OnceLock::new();
static NEXT: AtomicU64 = AtomicU64::new(0);
struct Case {
    root: PathBuf,
}
impl Case {
    fn new() -> Self {
        let start_nanos = *PROCESS_START_NANOS.get_or_init(|| {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        });
        let root = std::env::temp_dir().join(format!(
            "hex-instance-client-{}-{start_nanos}-{}",
            std::process::id(),
            NEXT.fetch_add(1, AtomicOrdering::Relaxed)
        ));
        fs::create_dir(&root).unwrap();
        Self { root }
    }
    fn trace(&self) -> PathBuf {
        self.root.join("trace")
    }
    fn release(&self) -> PathBuf {
        self.root.join("release")
    }
    fn setup(&self, variant: u32) -> impl FnOnce(&mut Command) + Send + 'static {
        let trace = self.trace();
        let release = self.release();
        move |command| {
            command
                .env("HEX_ORIGINAL_INSTANCE_VARIANT", variant.to_string())
                .env("HEX_ORIGINAL_INSTANCE_TRACE", trace)
                .env("HEX_ORIGINAL_INSTANCE_RELEASE", release);
        }
    }
    fn setup_restore(&self, variant: u32) -> impl FnOnce(&mut Command) + Send + 'static {
        let setup = self.setup(variant);
        let trace = self.root.join("restore");
        move |command| {
            setup(command);
            command.env("HEX_ORIGINAL_RESTORE_TRACE", trace);
        }
    }
    fn restore_observation(&self) -> [i32; 15] {
        let bytes = fs::read(self.root.join("restore")).unwrap();
        assert_eq!(bytes.len(), 60);
        let mut values = [0; 15];
        for (value, part) in values.iter_mut().zip(bytes.chunks_exact(4)) {
            *value = i32::from_le_bytes(part.try_into().unwrap());
        }
        values
    }
    fn observation(&self) -> Option<[i32; 14]> {
        let bytes = fs::read(self.trace()).ok()?;
        if bytes.len() != 56 {
            return None;
        }
        let mut values = [0; 14];
        for (value, part) in values.iter_mut().zip(bytes.chunks_exact(4)) {
            *value = i32::from_le_bytes(part.try_into().ok()?);
        }
        Some(values)
    }
    fn at_stage<T: Send + 'static>(
        &self,
        stage: i32,
        token: Cancellation,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> T {
        self.after_stage(stage, work, || token.cancel_on_control())
    }
    fn after_stage<T: Send + 'static>(
        &self,
        stage: i32,
        work: impl FnOnce() -> T + Send + 'static,
        after: impl FnOnce(),
    ) -> T {
        let (send, receive) = mpsc::sync_channel(1);
        let task = thread::spawn(move || {
            let _ = send.send(work());
        });
        let mut joining = Joining {
            task: Some(task),
            release: self.release(),
        };
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if self.observation().is_some_and(|values| values[0] == stage) {
                break;
            }
            assert!(
                Instant::now() < until,
                "actual owned SDK did not enter stage{stage}: {:?}",
                self.observation()
            );
            thread::sleep(Duration::from_millis(1));
        }
        assert!(!self.release().exists());
        after();
        let result = receive
            .recv_timeout(Duration::from_secs(5))
            .expect("operation must retire before releasing the actual foreign hang");
        joining.task.take().unwrap().join().unwrap();
        assert!(!self.release().exists());
        result
    }
}
impl Drop for Case {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

struct Joining {
    task: Option<JoinHandle<()>>,
    release: PathBuf,
}
impl Drop for Joining {
    fn drop(&mut self) {
        if let Some(task) = self.task.take() {
            let _ = fs::write(&self.release, []);
            let _ = task.join();
        }
    }
}
fn source() -> Source {
    Source::inspect_on_control(&fixture("processing"), "Contents/MacOS/fixture", class()).unwrap()
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn negotiated_output_buses_preserve_sdk_slots_names_and_actual_activation() {
    use hex_plugin_state::buses::BusKind;
    let build = build();
    for variant in [0, 128, 172, 173, 179] {
        let case = Case::new();
        let mut preparation = options().preparation;
        if variant != 0 {
            preparation.input_channels = 0;
        }
        let pending = Pending::prepare(
            &build,
            source(),
            preparation,
            PreparationCancellation::new_on_control().unwrap(),
            case.setup(variant),
        )
        .unwrap();
        let original = pending.negotiated_audio_outputs().map(<[_]>::to_vec);
        if variant == 179 {
            assert!(
                original.is_none(),
                "unreadable SDK label makes the inventory unavailable"
            );
        } else {
            let buses = original.as_ref().unwrap();
            let actual: Vec<_> = buses
                .iter()
                .map(|bus| {
                    (
                        bus.address.index,
                        bus.kind,
                        bus.channel_count,
                        bus.name.as_str(),
                        bus.default_active,
                        bus.active,
                    )
                })
                .collect();
            let mut expected = vec![(0, BusKind::Main, 2, "main", true, true)];
            if variant != 0 {
                let active = variant != 128;
                expected.extend([
                    (1, BusKind::Auxiliary, 1, "Aux μ", true, active),
                    (2, BusKind::Main, 2, "Output 3", true, active),
                ]);
            }
            assert_eq!(actual, expected);
        }
        let mut instance = pending
            .complete_on_control(Some(options().presentation))
            .unwrap();
        assert_eq!(instance.negotiated_audio_outputs(), original.as_deref());
        assert!(instance.stop_and_reap_on_control().unwrap().status.success());
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn wide_instrument_mixes_output_32_and_refuses_33_before_activation() {
    let build = build();
    let prepare = |case: &Case, variant| {
        let mut preparation = options().preparation;
        preparation.input_channels = 0;
        preparation.sample_rate = 44_100.0;
        Pending::prepare(
            &build,
            source(),
            preparation,
            PreparationCancellation::new_on_control().unwrap(),
            case.setup(variant),
        )
    };
    let case = Case::new();
    let pending = prepare(&case, 182).unwrap();
    let buses = pending.negotiated_audio_outputs().unwrap();
    assert_eq!(buses.len(), 32);
    assert!(
        buses
            .iter()
            .all(|b| b.channel_count == 2 && b.active && b.name.len() == 127)
    );
    assert_eq!(buses[31].address.index, 31);
    let mut instance = pending
        .complete_on_control(Some(options().presentation))
        .unwrap();
    assert_eq!(instance.discrete_aux_outputs_config(), None);
    let mut block = request(instance.configuration(), 0);
    block.pcm.fill([0.; 2]);
    block
        .events
        .push(crate::transport::MidiEvent {
            frame: 0,
            len: 3,
            bytes: [0x92, 60, 127],
            note_id: None,
            is_live: false,
        })
        .unwrap();
    let output = instance.exchange_on_worker(block).unwrap();
    // Main carries the MIDI gate at 0.5. Only the last stereo pair adds a marker.
    assert_eq!(output.pcm[1], [0.75, 0.0]);
    assert!(
        instance
            .stop_and_reap_on_control()
            .unwrap()
            .status
            .success()
    );

    let case = Case::new();
    assert!(
        matches!(prepare(&case, 183), Err(Error::Preparation { cause, .. }) if matches!(cause.as_ref(), Error::Worker(20)))
    );
    let obs = case.observation().unwrap();
    assert_eq!((obs[5], obs[6], obs[7], obs[8], obs[10]), (0, 0, 0, 0, 0));
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn discrete_aux_outputs_deliver_unmixed_buses_preserve_inactive_silence_and_fail_closed() {
    use crate::protocol::{
        DiscreteAuxOutputBlock, DiscreteAuxOutputConfig, MAX_DISCRETE_AUX_STEREO_BUSES,
    };
    use crate::transport::MidiEvent;

    let build = build();
    let instrument_request = |config: &Configuration, n: u64, note_on: bool| -> Block {
        let mut block = Block {
            binding: config.binding,
            sequence: n,
            first_frame: n * u64::from(config.quantum),
            frames: config.quantum,
            pcm: [[0.0; 2]; 256],
            events: Events::default(),
            parameters: crate::transport::Parameters::default(),
            timing: None,
            timing_changes: Default::default(),
        };
        if note_on {
            block
                .events
                .push(MidiEvent {
                    frame: 0,
                    len: 3,
                    bytes: [0x92, 60, 127],
                    note_id: None,
                    is_live: false,
                })
                .unwrap();
        }
        block
    };

    // 1. Both float32 (172) and double-only (173) multi-out instruments deliver
    //    distinct unmixed Main + Bus 1 (mono) + Bus 2 (stereo) signals with
    //    zero hot-path allocations, and preserve discrete mode across epochs.
    for variant in [172_u32, 173] {
        let case = Case::new();
        let mut preparation = options().preparation;
        preparation.input_channels = 0;
        let pending = Pending::prepare(
            &build,
            source().with_discrete_aux_outputs(true),
            preparation,
            PreparationCancellation::new_on_control().unwrap(),
            case.setup(variant),
        )
        .unwrap();
        let expected_cfg = DiscreteAuxOutputConfig {
            aux_bus_count: 2,
            active_aux_mask: 0b11,
        };
        assert_eq!(pending.discrete_aux_outputs_config(), Some(expected_cfg));
        let mut instance = pending
            .complete_on_control(Some(options().presentation))
            .unwrap();
        assert_eq!(instance.discrete_aux_outputs_config(), Some(expected_cfg));

        let mut aux_outputs = DiscreteAuxOutputBlock::new();
        for n in 0..3_u64 {
            let block = instrument_request(instance.configuration(), n, n == 0);
            let output = if n == 1 {
                #[cfg(feature = "allocation-probe")]
                {
                    let mut reply = None;
                    let measured = allocation_counter::measure(|| {
                        let out = instance
                            .exchange_discrete_on_worker(block, &mut aux_outputs)
                            .unwrap();
                        let _b0 = aux_outputs.aux_bus_frames_or_silence(0);
                        let _b1 = aux_outputs.aux_bus_frames_or_silence(1);
                        let _oob = aux_outputs.aux_bus_frames_or_silence(99);
                        reply = Some(out);
                    });
                    assert_eq!(
                        (measured.count_total, measured.bytes_total),
                        (0, 0),
                        "discrete aux exchange must allocate zero bytes on hot path"
                    );
                    reply.unwrap()
                }
                #[cfg(not(feature = "allocation-probe"))]
                {
                    instance
                        .exchange_discrete_on_worker(block, &mut aux_outputs)
                        .unwrap()
                }
            } else {
                instance
                    .exchange_discrete_on_worker(block, &mut aux_outputs)
                    .unwrap()
            };
            assert_eq!(aux_outputs.config(), expected_cfg);
            assert_eq!(aux_outputs.frames(), 8);
            let main = 0.5_f32 + n as f32 * 0.125;
            let bus1 = aux_outputs.active_aux_bus_frames(0).unwrap();
            let bus2 = aux_outputs.active_aux_bus_frames(1).unwrap();
            assert_eq!(aux_outputs.active_aux_bus_frames(2), None);
            assert_eq!(aux_outputs.aux_bus_frames_or_silence(2), &[[0.0, 0.0]; 8]);
            assert_eq!(aux_outputs.aux_bus_frames_or_silence(99), &[[0.0, 0.0]; 8]);
            for frame in 0..8 {
                let mono = if (1..=3).contains(&frame) { 0.125 } else { 0.0 };
                let left_marker = if frame == 1 || frame == 2 { 0.25 } else { 0.0 };
                let right_marker = if frame == 1 || frame == 3 { -0.5 } else { 0.0 };
                assert_eq!(
                    output.pcm[frame],
                    [main, main],
                    "variant {variant} block {n} frame {frame}: Main must stay unmixed"
                );
                assert_eq!(bus1[frame], [mono, 0.0]);
                assert_eq!(bus2[frame], [left_marker, right_marker]);
            }
        }

        // Preserve discrete mode across quiesce -> resume epoch transition.
        let quiescent = instance.quiesce_on_control().unwrap();
        assert_eq!(quiescent.discrete_aux_outputs_config(), Some(expected_cfg));
        let next_binding = Binding {
            epoch: 5,
            ..options().preparation.binding
        };
        let mut instance = quiescent
            .resume_on_control(next_binding, Some(options().presentation))
            .unwrap();
        assert_eq!(instance.discrete_aux_outputs_config(), Some(expected_cfg));
        let block = instrument_request(instance.configuration(), 3, false);
        let output = instance
            .with_discrete_aux_outputs_on_worker(&mut aux_outputs)
            .exchange_timed_on_worker(block)
            .unwrap();
        assert!(output.sdk_process_ns.is_some());
        assert_eq!(output.block.pcm[1], [0.875, 0.875]);
        assert_eq!(aux_outputs.aux_bus_frames_or_silence(0)[1], [0.125, 0.0]);
        assert_eq!(aux_outputs.aux_bus_frames_or_silence(1)[1], [0.25, -0.5]);

        // Legacy non-discrete exchange on a discrete instance fails closed (never downmixes).
        let legacy_block = instrument_request(instance.configuration(), 4, false);
        assert!(instance.exchange_on_worker(legacy_block).is_err());
        let retired = instance.cancel_and_reap_on_control().unwrap();
        assert!(!retired.status.success());
    }

    // 2. Inactive auxiliary buses (variant 128) stay silent without shifting indices.
    {
        let case = Case::new();
        let mut preparation = options().preparation;
        preparation.input_channels = 0;
        let mut instance = Pending::prepare(
            &build,
            source().with_discrete_aux_outputs(true),
            preparation,
            PreparationCancellation::new_on_control().unwrap(),
            case.setup(128),
        )
        .unwrap()
        .complete_on_control(Some(options().presentation))
        .unwrap();
        assert_eq!(
            instance.discrete_aux_outputs_config(),
            Some(DiscreteAuxOutputConfig {
                aux_bus_count: 2,
                active_aux_mask: 0,
            })
        );
        let mut aux_outputs = DiscreteAuxOutputBlock::new();
        let output = instance
            .exchange_discrete_on_worker(
                instrument_request(instance.configuration(), 0, true),
                &mut aux_outputs,
            )
            .unwrap();
        assert_eq!(output.pcm[1], [0.5, 0.5]);
        assert_eq!(aux_outputs.active_aux_bus_frames(0), None);
        assert_eq!(aux_outputs.active_aux_bus_frames(1), None);
        assert_eq!(aux_outputs.aux_bus_frames_or_silence(0), &[[0.0, 0.0]; 8]);
        assert_eq!(aux_outputs.aux_bus_frames_or_silence(1), &[[0.0, 0.0]; 8]);
        assert!(instance.stop_and_reap_on_control().unwrap().status.success());
    }

    // 3. Legacy default mode (not opted in) keeps existing single-stereo downmix
    //    and refuses discrete exchange calls.
    {
        let case = Case::new();
        let mut preparation = options().preparation;
        preparation.input_channels = 0;
        let mut instance = Pending::prepare(
            &build,
            source(),
            preparation,
            PreparationCancellation::new_on_control().unwrap(),
            case.setup(172),
        )
        .unwrap()
        .complete_on_control(Some(options().presentation))
        .unwrap();
        assert_eq!(instance.discrete_aux_outputs_config(), None);
        let output = instance
            .exchange_on_worker(instrument_request(instance.configuration(), 0, true))
            .unwrap();
        // Legacy fold sums Main (0.5) + mono Bus 1 (0.125) + stereo Bus 2 (0.25 / -0.5).
        assert_eq!(output.pcm[1], [0.5 + 0.125 + 0.25, 0.5 + 0.125 - 0.5]);
        let mut aux_outputs = DiscreteAuxOutputBlock::new();
        assert!(
            instance
                .exchange_discrete_on_worker(
                    instrument_request(instance.configuration(), 1, false),
                    &mut aux_outputs,
                )
                .is_err()
        );
        let _ = instance.cancel_and_reap_on_control().unwrap();
    }

    // 4. Oversized auxiliary bus count refuses cleanly before SDK activation.
    assert!(
        source()
            .with_discrete_aux_output_limit((MAX_DISCRETE_AUX_STEREO_BUSES + 1) as u8)
            .is_err()
    );
    {
        let case = Case::new();
        let mut preparation = options().preparation;
        preparation.input_channels = 0;
        let err = match Pending::prepare(
            &build,
            source().with_discrete_aux_output_limit(1).unwrap(),
            preparation,
            PreparationCancellation::new_on_control().unwrap(),
            case.setup(172),
        ) {
            Ok(_) => panic!("2 auxiliary buses must refuse when discrete limit is 1"),
            Err(err) => err,
        };
        assert!(
            matches!(
                &err,
                Error::Preparation { cause, .. } if matches!(cause.as_ref(), Error::Worker(20))
            ),
            "expected SetupTopology refusal before activation, got {err:?}"
        );
        let obs = case.observation().unwrap();
        assert_eq!(
            (obs[5], obs[6], obs[7], obs[8], obs[10]),
            (0, 0, 0, 0, 0),
            "oversized discrete auxiliary bus count must refuse before arrangement, setup, activation, or processing: {obs:?}"
        );
    }

    // 5. Unreadable output bus inventory (variant 179) refuses cleanly when discrete aux opted in.
    {
        let case = Case::new();
        let mut preparation = options().preparation;
        preparation.input_channels = 0;
        let err = match Pending::prepare(
            &build,
            source().with_discrete_aux_outputs(true),
            preparation,
            PreparationCancellation::new_on_control().unwrap(),
            case.setup(179),
        ) {
            Ok(_) => panic!("unreadable bus inventory must refuse discrete auxiliary opt-in"),
            Err(err) => err,
        };
        assert!(
            matches!(
                &err,
                Error::Preparation { cause, .. } if matches!(cause.as_ref(), Error::Protocol(_))
            ),
            "unexpected error {err:?}"
        );
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn independent_processor_note_output_preserves_slices_pcm_and_capacity() {
    use crate::transport::{ProcessTiming, SegmentTiming, channel};
    for (variant, split) in [
        (0, false),
        (167, true),
        (168, false),
        (168, true),
        (169, false),
        (170, false),
        (171, false),
        (174, true),
        (175, false),
        (176, false),
        (177, false),
        (178, false),
    ] {
        let case = Case::new();
        let mut instance = Prepared::prepare(
            &build(),
            source(),
            options(),
            PreparationCancellation::new_on_control().unwrap(),
            case.setup(variant),
        )
        .unwrap();
        let binding = instance.configuration().binding;
        let mut input = request(instance.configuration(), 0);
        if split {
            let (_control, mut callback, mut worker) = channel(binding, 8).unwrap();
            callback.begin_physical_callback(8).unwrap();
            for (offset, playing) in [(0, true), (4, false)] {
                callback
                    .stage_segment_with_timing(
                        offset,
                        &[[0.25, -0.5]; 4],
                        &[],
                        &[],
                        &mut [[0.0; 2]; 4],
                        SegmentTiming {
                            playing: Some(playing),
                            at: |i| {
                                Some(ProcessTiming {
                                    playing,
                                    arrangement_frame: (offset + i) as i64,
                                    ..Default::default()
                                })
                            },
                        },
                    )
                    .unwrap();
            }
            callback.finish(true).unwrap();
            input = worker.receive_request().unwrap().unwrap().block;
            assert_eq!(input.timing_changes.as_slice().len(), 1);
        }
        let pcm = input.pcm;
        let reply = instance.exchange_on_worker(input);
        if matches!(variant, 169..=171 | 175..=178) || (variant == 168 && split) {
            assert!(
                matches!(reply, Err(Error::Worker(7))),
                "invalid processor reply variant {variant} was published"
            );
            instance.cancel_and_reap_on_control().unwrap();
            continue;
        }
        let reply = reply.unwrap();
        assert_eq!(reply.binding, binding);
        for (i, input) in pcm[..8].iter().enumerate() {
            let scale = if split && i >= 4 { 0.625 } else { 0.5 };
            assert_eq!(reply.pcm[i], [input[0] * scale, input[1] * scale]);
        }
        let events = reply.events.as_slice();
        if variant == 0 {
            assert!(events.is_empty());
        } else if variant == 167 {
            let points = reply.parameters.as_slice();
            assert_eq!(points.len(), 1);
            assert_eq!(
                (points[0].frame, points[0].id, points[0].normalized),
                (2, 7, 0.75)
            );
            let notes: Vec<_> = events
                .iter()
                .map(|e| (e.frame, e.bytes, e.vst3_output_note_id()))
                .collect();
            assert_eq!(
                notes,
                [
                    (1, [0x92, 61, 64], Some(0)),
                    (4, [0xa2, 61, 32], Some(0)),
                    (7, [0x82, 61, 127], Some(0))
                ]
            );
            assert!(
                instance
                    .exchange_on_worker(request(instance.configuration(), 1))
                    .unwrap()
                    .events
                    .as_slice()
                    .is_empty()
            );
        } else if variant == 174 {
            let messages: Vec<_> = events
                .iter()
                .map(|event| {
                    (
                        event.frame,
                        event.len,
                        event.bytes,
                        event.is_live,
                        event.vst3_output_note_id(),
                    )
                })
                .collect();
            assert_eq!(
                messages,
                [
                    (0, 3, [0x92, 61, 64], false, Some(23)),
                    (0, 3, [0xb3, 0, 127], true, None),
                    (1, 3, [0xb0, 74, 23], true, None),
                    (2, 2, [0xd2, 67, 0], true, None),
                    (4, 3, [0xe1, 2, 103], true, None),
                    (6, 2, [0xc0, 72, 0], true, None),
                    (7, 3, [0xa3, 61, 125], true, None),
                ]
            );
        } else {
            assert_eq!(events.len(), 64);
            assert_eq!(events[0].bytes, [0x92, 61, 1]);
            for (i, event) in events.iter().enumerate() {
                assert_eq!(event.vst3_output_note_id(), Some(i as i32 + 1));
            }
        }
        instance.stop_and_reap_on_control().unwrap();
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn sdk_timing_follows_the_original_sliced_instrument_reply() {
    use crate::transport::{ProcessTiming, SegmentTiming, channel};
    let case = Case::new();
    let mut options = options();
    options.preparation.input_channels = 0;
    let setup = case.setup(127);
    let mut instance = Prepared::prepare(
        &build(),
        source(),
        options,
        PreparationCancellation::new_on_control().unwrap(),
        move |command| {
            setup(command);
            command.env("HEX_ORIGINAL_SDK_TIMING_GATE", "1");
        },
    )
    .unwrap();
    let binding = instance.configuration().binding;
    let (_control, mut callback, mut worker) = channel(binding, 8).unwrap();
    callback.begin_physical_callback(8).unwrap();
    for (offset, origin, playing) in [(0, 0, true), (4, 40, false)] {
        callback
            .stage_segment_with_timing(
                offset,
                &[[0.0; 2]; 4],
                &[],
                &[],
                &mut [[0.0; 2]; 4],
                SegmentTiming {
                    playing: Some(playing),
                    at: |i| {
                        Some(ProcessTiming {
                            playing,
                            arrangement_frame: origin + i as i64,
                            ..Default::default()
                        })
                    },
                },
            )
            .unwrap();
    }
    callback.finish(true).unwrap();
    let request = worker.receive_request().unwrap().unwrap().block;
    assert_eq!(request.timing_changes.as_slice().len(), 1);
    let (send, receive) = mpsc::sync_channel(1);
    let task = thread::spawn(move || {
        let reply = instance.exchange_timed_on_worker(request);
        send.send((instance, reply)).unwrap();
    });
    let mut joining = Joining {
        task: Some(task),
        release: case.release(),
    };
    let until = Instant::now() + Duration::from_secs(3);
    while case.observation().is_none_or(|values| values[0] != 9) {
        assert!(Instant::now() < until, "SDK gate did not open");
        thread::sleep(Duration::from_millis(1));
    }
    thread::sleep(Duration::from_millis(10));
    fs::write(case.release(), b"release").unwrap();
    let (mut instance, reply) = receive.recv_timeout(Duration::from_secs(3)).unwrap();
    joining.task.take().unwrap().join().unwrap();
    let reply = reply.unwrap();
    assert_eq!(reply.block.binding, binding);
    assert_eq!(reply.block.sequence, 0);
    // The first slice is held for at least 10 ms; each of the two SDK calls
    // then sleeps for 5 ms. A duration that omits either slice fails this bound.
    assert!(reply.sdk_process_ns.unwrap() >= 18_000_000);
    assert_eq!(
        case.observation().unwrap()[10],
        2,
        "two SDK calls form one quantum"
    );
    assert!(
        instance
            .stop_and_reap_on_control()
            .unwrap()
            .status
            .success()
    );
}
#[test]
#[ignore = "explicit signed original slice-clock observation instance profile required"]
fn original_instrument_slice_clock_is_exact_and_published_only_after_join() {
    use crate::transport::{MidiEvent, ProcessTiming, SegmentTiming, channel};
    for (name, target) in [
        ("matched", Some("1,2,3,4,0,1")),
        ("missing", None),
        ("wrong", Some("9,2,3,4,0,1")),
    ] {
        let case = Case::new();
        let path = case.root.join("slice-clock");
        let observation_path = path.clone();
        let setup = case.setup_restore(127);
        let mut options = options();
        options.preparation.input_channels = 0;
        let mut instance = Prepared::prepare(
            &build(),
            source(),
            options,
            PreparationCancellation::new_on_control().unwrap(),
            move |command| {
                setup(command);
                command.env("HEX_ORIGINAL_SLICE_CLOCK_PATH", observation_path);
                command.env_remove("HEX_ORIGINAL_SDK_TIMING_GATE");
                command.env_remove("HEX_ORIGINAL_INSTRUMENT_LIVE_PRESET");
                command.env_remove("HEX_ORIGINAL_SLICE_CLOCK_TARGET");
                if let Some(target) = target {
                    command.env("HEX_ORIGINAL_SLICE_CLOCK_TARGET", target);
                }
            },
        )
        .unwrap();
        let child = u64::from(instance.child_id_on_control().unwrap());
        let component = decode(&instance.ready().initial_state)
            .unwrap()
            .component
            .unwrap();
        assert_eq!((component[20], component[21]), (0, 2));
        let binding = instance.configuration().binding;
        let (_control, mut callback, mut worker) = channel(binding, 8).unwrap();
        let notes = [
            MidiEvent {
                frame: 1,
                bytes: [0x90, 60, 127],
                len: 3,
                note_id: None,
                is_live: false,
            },
            MidiEvent {
                frame: 3,
                bytes: [0x80, 60, 0],
                len: 3,
                note_id: None,
                is_live: false,
            },
        ];
        callback.begin_physical_callback(8).unwrap();
        for (offset, origin, playing) in [(0, 0, true), (4, 40, false)] {
            callback
                .stage_segment_with_timing(
                    offset,
                    &[[0.0; 2]; 4],
                    if offset == 4 { &notes } else { &[] },
                    &[],
                    &mut [[0.0; 2]; 4],
                    SegmentTiming {
                        playing: Some(playing),
                        at: |i| {
                            Some(ProcessTiming {
                                arrangement_frame: origin + i as i64,
                                playing,
                                ..Default::default()
                            })
                        },
                    },
                )
                .unwrap();
        }
        callback.finish(true).unwrap();
        let request = worker.receive_request().unwrap().unwrap().block;
        let reply = instance.exchange_on_worker(request).unwrap();
        assert_eq!(
            (reply.binding, reply.sequence, reply.first_frame),
            (binding, 0, 0)
        );
        assert_eq!(
            &reply.pcm[..8],
            &[
                [0.0; 2], [0.0; 2], [0.0; 2], [0.0; 2], [0.0; 2], [1.0; 2], [1.0; 2], [0.0; 2],
            ]
        );
        assert!(!path.exists(), "worker must not publish the observation");
        assert!(
            instance
                .stop_and_reap_on_control()
                .unwrap()
                .status
                .success()
        );
        assert_eq!(case.observation().unwrap()[10], 2);
        assert_eq!(case.restore_observation().len(), 15);
        if name != "matched" {
            assert!(!path.exists(), "{name} target must not publish a record");
            continue;
        }
        let bytes = fs::read(path).expect("signed observation profile must publish after join");
        assert_eq!(bytes.len(), 144);
        assert_eq!(&bytes[..8], b"HXMC0001");
        let fields: Vec<_> = bytes[8..]
            .chunks_exact(8)
            .map(|field| u64::from_le_bytes(field.try_into().unwrap()))
            .collect();
        assert_eq!(&fields[..9], &[1, 2, 3, 4, 0, 0, 1, 4, 4]);
        assert!(fields[9] > 0 && fields[10] >= fields[9]);
        assert!(fields[11] > 0 && fields[11] <= u64::from(u32::MAX));
        assert!(fields[12] > 0 && fields[12] <= u64::from(u32::MAX));
        assert_eq!(&fields[13..], &[child, 1, 1, 1]);
        // Same widened floor conversion as CPAL's HostTimebase. No output
        // clock or physical presentation claim belongs to this owner test.
        let nanos = |ticks| u128::from(ticks) * u128::from(fields[11]) / u128::from(fields[12]);
        assert!(nanos(fields[10]) >= nanos(fields[9]));
        println!(
            "original_slice_clock,fields={fields:?},start_ns={},end_ns={}",
            nanos(fields[9]),
            nanos(fields[10])
        );
    }
}
fn cancelled_preparation<T>(result: Result<T>) {
    match result {
        Err(Error::Preparation {
            cause,
            exit,
            custody_error,
        }) => {
            assert!(matches!(*cause, Error::Cancelled));
            assert_eq!(exit.unwrap().code(), Some(9));
            assert!(custody_error.is_none());
        }
        _ => panic!("expected cancelled preparation with actual direct reap"),
    }
}
#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_guardian_cancels_entry_state_and_start_hangs_before_ready() {
    for (variant, stage) in [(27, 8), (34, 12), (33, 11)] {
        let case = Case::new();
        let context = PreparationCancellation::new_on_control().unwrap();
        let token = context.token_on_control();
        let setup = case.setup(variant);
        let build = build();
        let source = source();
        let result = case.at_stage(stage, token, move || {
            Prepared::prepare(&build, source, options(), context, setup)
        });
        cancelled_preparation(result);
        assert_eq!(case.observation().unwrap()[4], 0); // no unsafe SDK terminate during hang
    }
}
#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_guardian_cancels_one_dsp_attempt_and_refused_exit_without_replay() {
    for (variant, stage) in [(28, 9), (29, 10), (35, 13)] {
        let case = Case::new();
        let context = PreparationCancellation::new_on_control().unwrap();
        let mut instance =
            Prepared::prepare(&build(), source(), options(), context, case.setup(variant)).unwrap();
        let token = instance.cancellation_on_control();
        let (failed, retired) = case.at_stage(stage, token, move || {
            let block = request(instance.configuration(), 0);
            let failed = if variant == 28 {
                instance.exchange_on_worker(block).err().unwrap()
            } else {
                instance.exchange_on_worker(block).unwrap();
                instance.stop_and_reap_on_control().err().unwrap()
            };
            assert!(
                instance
                    .exchange_on_worker(request(instance.configuration(), 1))
                    .is_err()
            );
            let retired = instance.cancel_and_reap_on_control().unwrap();
            (failed, retired)
        });
        assert!(matches!(failed, Error::Cancelled));
        assert_eq!(retired.status.code(), Some(9));
        assert!(retired.terminal.is_none());
        assert_eq!(case.observation().unwrap()[10], 1); // exact actual SDK attempts, never replayed
    }
}
#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_cancel_before_prepare_never_starts_foreign_code() {
    let case = Case::new();
    let context = PreparationCancellation::new_on_control().unwrap();
    context.token_on_control().cancel_on_control();
    let result = Prepared::prepare(&build(), source(), options(), context, case.setup(0));
    assert!(matches!(result, Err(Error::Cancelled)));
    assert!(!case.trace().exists());
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_startup_crash_is_eof_with_direct_signal_reap_not_a_timeout() {
    use std::os::unix::process::ExitStatusExt;
    let case = Case::new();
    let context = PreparationCancellation::new_on_control().unwrap();
    match Prepared::prepare(&build(), source(), options(), context, case.setup(30)) {
        Err(Error::Preparation {
            cause,
            exit,
            custody_error,
        }) => {
            assert!(
                matches!(*cause, Error::Protocol(_)),
                "crash cause must preserve actual EOF, got {cause:?}"
            );
            assert_eq!(exit.unwrap().signal(), Some(11));
            assert!(custody_error.is_none());
        }
        _ => panic!("expected actual startup crash with direct reap"),
    }
    assert_eq!(case.observation().unwrap()[0], 8);
}
#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_process_and_exit_crashes_retire_without_success_or_replay() {
    use std::os::unix::process::ExitStatusExt;
    for variant in [31, 32] {
        let case = Case::new();
        let mut instance = Prepared::prepare(
            &build(),
            source(),
            options(),
            PreparationCancellation::new_on_control().unwrap(),
            case.setup(variant),
        )
        .unwrap();
        let block = request(instance.configuration(), 0);
        let failed = if variant == 31 {
            instance.exchange_on_worker(block).err().unwrap()
        } else {
            instance.exchange_on_worker(block).unwrap();
            instance.stop_and_reap_on_control().err().unwrap()
        };
        assert!(matches!(failed, Error::Protocol(_)), "{failed:?}");
        assert!(
            instance
                .exchange_on_worker(request(instance.configuration(), 1))
                .is_err()
        );
        let retired = instance.cancel_and_reap_on_control().unwrap();
        assert_eq!(retired.status.signal(), Some(11));
        assert!(retired.terminal.is_none());
        assert_eq!(case.observation().unwrap()[10], 1);
    }
}
#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_foreign_exceptions_preserve_explicit_failure_and_actual_exit() {
    for variant in [25, 26] {
        let case = Case::new();
        match Prepared::prepare(
            &build(),
            source(),
            options(),
            PreparationCancellation::new_on_control().unwrap(),
            case.setup(variant),
        ) {
            Err(Error::Preparation {
                cause,
                exit,
                custody_error,
            }) => {
                assert!(matches!(*cause, Error::Worker(12)), "{cause:?}");
                assert_eq!(exit.unwrap().code(), Some(12));
                assert!(custody_error.is_none());
            }
            _ => panic!("foreign exception was not preserved"),
        }
        assert_eq!(case.observation().unwrap()[4], 0);
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_inherited_autoreap_refuses_before_foreign_entry_without_changing_caller_signals() {
    if std::env::var_os("HEX_HOST_AUTOREAP_DRIVER").is_some() {
        let case = Case::new();
        let result = Prepared::prepare(
            &build(),
            source(),
            options(),
            PreparationCancellation::new_on_control().unwrap(),
            case.setup(0),
        );
        assert!(
            matches!(&result, Err(Error::Custody(_))),
            "expected custody refusal, got {:?}",
            result.err()
        );
        let mut timings = StartupTimings::default();
        let mut retained = Pending::prepare_retained_on_control(
            &build(),
            source(),
            options().preparation,
            PreparationCancellation::new_on_control().unwrap(),
            TrustUserCode::Acknowledged,
            Some(&mut timings),
        )
        .err()
        .unwrap();
        assert!(timings.waitable_probe.is_none());
        assert!(timings.instance_to_facts.is_none());
        let Error::Custody(crate::CustodyError::Lost(original)) = retained.cause() else {
            panic!("actual waitability probe must retain its original OS error");
        };
        assert!(original.raw_os_error().is_some());
        let original = Arc::clone(original);
        for _ in 0..2 {
            let Err(Error::Custody(crate::CustodyError::Lost(error))) =
                retained.poll_disposal_on_control()
            else {
                panic!("lost waitability cannot become a no-instance or reaped result");
            };
            assert!(
                Arc::ptr_eq(&original, &error),
                "polling must retain the actual same OS cause"
            );
        }
        assert!(!case.trace().exists());
        let mut check = Command::new(build().helper())
            .arg("--child-custody-probe")
            .spawn()
            .unwrap();
        assert!(
            check.wait().is_err(),
            "client must leave the actual auto-reap condition unchanged"
        );
        return;
    }
    // Restore the actual SA_NOCLDWAIT negative condition after exec in this
    // isolated test driver, using only the original native fixture constructor.
    let library = PathBuf::from(std::env::var_os("HEX_VST3_MACOS_RECEIPT").unwrap())
        .parent()
        .unwrap()
        .join("hex-vst3-host.app/Contents/MacOS/hex-vst3-autoreap-driver.dylib");
    let result=Command::new(std::env::current_exe().unwrap())
        .args(["--exact","native::tests::actual_inherited_autoreap_refuses_before_foreign_entry_without_changing_caller_signals","--ignored","--nocapture"])
        .env("HEX_HOST_AUTOREAP_DRIVER","1").env("DYLD_INSERT_LIBRARIES",library).output().unwrap();
    assert!(
        result.status.success(),
        "{}",
        format!(
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        )
    );
}
#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_wrong_source_class_and_hash_never_prepare_another_instance() {
    for (wrong_hash, expected) in [(false, 3), (true, 2)] {
        let case = Case::new();
        let mut source = source();
        if wrong_hash {
            source.identity.binary.executable_sha256[0] ^= 1;
        } else {
            source.identity.class = ClassId::new([1; 16]).unwrap();
        }
        match Prepared::prepare(
            &build(),
            source,
            options(),
            PreparationCancellation::new_on_control().unwrap(),
            case.setup(0),
        ) {
            Err(Error::Preparation {
                cause,
                exit,
                custody_error,
            }) => {
                assert!(
                    matches!(*cause,Error::Worker(n) if n==expected),
                    "{cause:?}"
                );
                assert!(exit.is_some());
                assert!(custody_error.is_none());
            }
            _ => panic!("wrong source was not refused"),
        }
        if let Some(values) = case.observation() {
            assert_eq!(values[2], 0);
        }
    }
}
#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn cancelling_one_real_instance_preserves_another_same_class_instance() {
    let case = Case::new();
    let mut first = Prepared::prepare(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        case.setup(28),
    )
    .unwrap();
    let mut second_options = options();
    second_options.preparation.binding.instance = 5;
    let mut second = Prepared::prepare_on_control(
        &build(),
        source(),
        second_options,
        PreparationCancellation::new_on_control().unwrap(),
        TrustUserCode::Acknowledged,
    )
    .unwrap();
    assert_ne!(first.child_id_on_control(), second.child_id_on_control());
    let token = first.cancellation_on_control();
    let retired = case.at_stage(9, token, move || {
        assert!(matches!(
            first.exchange_on_worker(request(first.configuration(), 0)),
            Err(Error::Cancelled)
        ));
        first.cancel_and_reap_on_control().unwrap()
    });
    assert_eq!(retired.status.code(), Some(9));
    let input = request(second.configuration(), 0);
    let output = second.exchange_on_worker(input).unwrap();
    assert_eq!(output.binding.instance, 5);
    for (actual, input) in output.pcm[..8].iter().zip(input.pcm) {
        assert_eq!(*actual, [input[0] * 0.5, input[1] * 0.5]);
    }
    assert!(second.stop_and_reap_on_control().unwrap().status.success());
}
#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn real_immutable_quantum_adapter_has_exact_two_quantum_positions_and_rejects_host_refusal() {
    use crate::transport::{self as plugin_transport, Fault};
    let mut instance = Prepared::prepare_on_control(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        TrustUserCode::Acknowledged,
    )
    .unwrap();
    let (control, mut callback, mut worker) =
        plugin_transport::channel(instance.configuration().binding, 8).unwrap();
    let mut position = 0;
    for count in [3, 5, 7, 1, 2, 6, 4, 4, 8, 1, 7] {
        let mut input = [[0.0; 2]; 8];
        let mut output = [[0.0; 2]; 8];
        for (n, frame) in input[..count].iter_mut().enumerate() {
            *frame = [
                (position + n + 1) as f32 / 256.0,
                -((position + n + 3) as f32) / 512.0,
            ];
        }
        callback
            .stage(&input[..count], &[], &mut output[..count])
            .unwrap();
        callback.finish(true).unwrap();
        while let Some(block) = worker.receive().unwrap() {
            worker
                .complete(instance.exchange_on_worker(block).unwrap())
                .unwrap();
        }
        for (n, actual) in output[..count].iter().enumerate() {
            let index = position + n;
            let expected = if index < 16 {
                [0.0; 2]
            } else {
                let source = index - 16;
                let gain = 0.5 + (source / 8) as f32 * 0.125;
                [
                    (source + 1) as f32 / 256.0 * gain,
                    -((source + 3) as f32) / 512.0 * gain,
                ]
            };
            assert_eq!(*actual, expected, "actual copied sample position{index}");
        }
        position += count;
    }
    assert_eq!(
        instance
            .stop_and_reap_on_control()
            .unwrap()
            .terminal
            .unwrap()
            .frames,
        48
    );
    control.revoke();
    let mut untouched = Prepared::prepare_on_control(
        &build(),
        source(),
        options(),
        PreparationCancellation::new_on_control().unwrap(),
        TrustUserCode::Acknowledged,
    )
    .unwrap();
    let (_control, mut callback, mut worker) =
        plugin_transport::channel(untouched.configuration().binding, 8).unwrap();
    callback
        .stage(&[[0.5; 2]; 8], &[], &mut [[0.0; 2]; 8])
        .unwrap();
    assert_eq!(callback.finish(false), Err(Fault::Protocol));
    assert!(worker.receive().is_err());
    let terminal = untouched
        .stop_and_reap_on_control()
        .unwrap()
        .terminal
        .unwrap();
    assert_eq!((terminal.blocks, terminal.frames), (0, 0));
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_facts_wait_before_setters_state_or_dsp_then_finalize_matching_presentation() {
    let case = Case::new();
    let build = build();
    let selected = source();
    let bound = selected
        .preparation_storage_bound_on_control(&build, None)
        .unwrap();
    #[cfg(feature = "allocation-probe")]
    {
        let measured = allocation_counter::measure(|| {
            assert_eq!(
                selected.preparation_storage_bound_on_control(&build, None),
                Some(bound)
            );
        });
        assert_eq!((measured.count_total, measured.bytes_total), (0, 0));
        assert_eq!((measured.count_current, measured.bytes_current), (0, 0));
    }
    let mut pending = Pending::prepare(
        &build,
        selected,
        options().preparation,
        PreparationCancellation::new_on_control().unwrap(),
        case.setup(0),
    )
    .unwrap();
    let storage = pending.retained_storage_on_control().unwrap();
    assert!(storage.data_bytes <= bound.max_pending_data_bytes);
    assert_eq!(
        pending.config.bundle.capacity(),
        pending.config.bundle.len()
    );
    assert_eq!(
        pending.config.executable.capacity(),
        pending.config.executable.len()
    );
    assert_eq!((storage.shared_groups, storage.shared_handle_bound), (2, 2));
    assert_eq!(
        storage.inventory_node_lifetime_bound,
        pending
            .build
            .retained_storage()
            .unwrap()
            .inventory_node_lifetime_bound
    );
    let capacity = pending.source.bundle.supplied_path.capacity();
    pending.source.bundle.supplied_path.reserve(333);
    let expanded = pending.retained_storage_on_control().unwrap();
    assert_eq!(
        expanded.data_bytes - storage.data_bytes,
        pending.source.bundle.supplied_path.capacity() - capacity
    );
    #[cfg(feature = "allocation-probe")]
    {
        let measured = allocation_counter::measure(|| {
            assert_eq!(pending.retained_storage_on_control(), Some(expanded));
        });
        assert_eq!((measured.count_total, measured.bytes_total), (0, 0));
        assert_eq!((measured.count_current, measured.bytes_current), (0, 0));
    }
    assert_eq!(
        pending.facts(),
        Facts {
            algorithmic_latency_frames: 0,
            tail_frames: 0,
            note_expression: Default::default(),
            presentation_available: true,
            restored: false
        }
    );
    let observed = case.observation().unwrap();
    assert_eq!(observed[0], 14); // first actual latency query, before setter calls
    assert_eq!(
        (observed[2], observed[3], observed[8], observed[10]),
        (1, 1, 0, 0)
    );
    let mut instance = pending
        .complete_on_control(Some(options().presentation))
        .unwrap();
    assert!(
        instance.retained_storage_on_control().unwrap().data_bytes <= bound.max_prepared_data_bytes
    );
    let captured = decode(&instance.ready().initial_state)
        .unwrap()
        .component
        .unwrap();
    assert_eq!(u32::from_le_bytes(captured[24..28].try_into().unwrap()), 77);
    assert_eq!(u32::from_le_bytes(captured[28..32].try_into().unwrap()), 91);
    let input = request(instance.configuration(), 0);
    let output = instance.exchange_on_worker(input).unwrap();
    for (input, output) in input.pcm[..8].iter().zip(&output.pcm[..8]) {
        assert_eq!(*output, [input[0] * 0.5, input[1] * 0.5]);
    }
    assert!(
        instance
            .stop_and_reap_on_control()
            .unwrap()
            .status
            .success()
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_retained_refusal_distinguishes_before_spawn_from_owned_native_failure() {
    use std::os::unix::process::ExitStatusExt;
    let case = Case::new();
    let mut invalid = options().preparation;
    invalid.binding.root = 0;
    let mut refused = Pending::prepare_retained(
        &build(),
        source(),
        invalid,
        None,
        PreparationCancellation::new_on_control().unwrap(),
        case.setup(0),
        None,
    )
    .err()
    .unwrap();
    assert!(matches!(refused.cause(), Error::Protocol(_)));
    assert!(matches!(
        refused.poll_disposal_on_control().unwrap(),
        Some(PreparationDisposal::NoInstance)
    ));
    assert!(!case.trace().exists());
    let case = Case::new();
    let mut timings = StartupTimings::default();
    let mut failed = Pending::prepare_retained(
        &build(),
        source(),
        options().preparation,
        None,
        PreparationCancellation::new_on_control().unwrap(),
        case.setup(30),
        Some(&mut timings),
    )
    .err()
    .unwrap();
    assert!(timings.waitable_probe.is_some());
    assert!(timings.instance_to_facts.is_none());
    assert!(matches!(failed.cause(), Error::Protocol(_)));
    assert!(matches!(
        &failed.custody,
        preparation_failure::Custody::Native(lease) if matches!(lease.child, ChildCustody::Owned(_, _))
    ));
    let original = failed.take_cause_on_control();
    assert!(matches!(original, Error::Protocol(_)));
    assert!(
        matches!(
            &failed.custody,
            preparation_failure::Custody::Native(lease) if matches!(lease.child, ChildCustody::Owned(_, _))
        ),
        "moving the diagnostic does not dispose its actual child"
    );
    let deadline = Instant::now() + Duration::from_secs(3);
    let disposed = loop {
        if let Some(disposed) = failed.poll_disposal_on_control().unwrap() {
            break disposed;
        }
        assert!(Instant::now() < deadline);
        thread::yield_now();
    };
    let PreparationDisposal::Reaped(retired) = disposed else {
        panic!("post-spawn failure cannot be an unstarted constructor")
    };
    assert_eq!(retired.status.signal(), Some(11));
    assert!(retired.terminal.is_none());
    assert_eq!(case.observation().unwrap()[4], 0);
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_retained_completion_failure_keeps_same_lease_until_observed_disposal() {
    use std::sync::{Arc, atomic::AtomicI32};
    for restored in [false, true] {
        for terminal in ["unknown", "cancel", "token"] {
            let case = Case::new();
            let selected = source();
            let state = restored.then(|| startup_state(&selected, true, 3));
            let mut pending = Pending::prepare_retained(
                &build(),
                selected,
                options().preparation,
                state,
                PreparationCancellation::new_on_control().unwrap(),
                case.setup_restore(if restored { 37 } else { 0 }),
                None,
            )
            .unwrap();
            assert_eq!(
                pending.configuration().binding,
                options().preparation.binding
            );
            let original_child = match &pending.lease.child {
                ChildCustody::Owned(child, _) => child.id(),
                _ => panic!("actual pending lease"),
            };
            let dropped = Arc::new(AtomicI32::new(-99));
            pending.lease.reap_probe = Some(Arc::clone(&dropped));
            let mut failure = match terminal {
                "cancel" => pending.cancel_retained_on_control(),
                "token" => {
                    pending.cancellation_on_control().cancel_on_control();
                    pending
                        .complete_retained_on_control(Some(options().presentation))
                        .err()
                        .unwrap()
                }
                _ => pending.complete_retained_on_control(None).err().unwrap(),
            };
            assert_eq!(
                dropped.load(AtomicOrdering::Acquire),
                -99,
                "error handoff retains the actual lease instead of dropping/joining it"
            );
            let preparation_failure::Custody::Native(lease) = &failure.custody else {
                panic!("actual source is still retained")
            };
            assert!(
                matches!(&lease.child, ChildCustody::Owned(child, _) if child.id() == original_child)
            );
            if terminal == "unknown" {
                assert!(matches!(
                    failure.cause(),
                    Error::Protocol("actual presentation contributions are unavailable")
                ));
            } else {
                assert!(matches!(failure.cause(), Error::Cancelled));
            }
            let deadline = Instant::now() + Duration::from_secs(3);
            let retired = loop {
                match failure.poll_disposal_on_control().unwrap() {
                    Some(PreparationDisposal::Reaped(retired)) => break retired,
                    Some(PreparationDisposal::NoInstance) => {
                        panic!("cannot erase actual source custody")
                    }
                    None => {}
                }
                assert!(Instant::now() < deadline);
                thread::yield_now();
            };
            assert!(!retired.status.success());
            assert!(retired.terminal.is_none());
            assert_eq!(dropped.load(AtomicOrdering::Acquire), -99);
            drop(failure); // only after observed disposal, on this control lane
            assert_eq!(
                dropped.load(AtomicOrdering::Acquire),
                retired.status.code().unwrap_or(-1)
            );
            let observed = case.observation().unwrap();
            assert_eq!((observed[8], observed[10]), (0, 0));
        }
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_pending_unknown_presentation_and_cancellation_never_start_foreign_dsp() {
    for restored in [false, true] {
        for terminal in ["unknown", "cancel", "token", "drop"] {
            let case = Case::new();
            let selected = source();
            let state = restored.then(|| startup_state(&selected, true, 3));
            let setup = case.setup_restore(if restored { 37 } else { 0 });
            let pending = Pending::prepare_with_restore(
                &build(),
                selected,
                options().preparation,
                state,
                PreparationCancellation::new_on_control().unwrap(),
                setup,
            )
            .unwrap();
            assert_eq!(pending.facts().restored, restored);
            assert_eq!(case.observation().unwrap()[0], 14);
            if terminal == "unknown" {
                match pending.complete_on_control(None) {
                    Err(Error::Preparation {
                        cause,
                        exit,
                        custody_error,
                    }) => {
                        assert!(matches!(
                            *cause,
                            Error::Protocol("actual presentation contributions are unavailable")
                        ));
                        assert!(!exit.unwrap().success());
                        assert!(custody_error.is_none());
                    }
                    _ => panic!("unknown contributions cannot prepare a present interface"),
                }
            } else if terminal == "cancel" {
                let retired = pending.cancel_and_reap_on_control().unwrap();
                assert!(!retired.status.success());
                assert!(retired.terminal.is_none());
            } else if terminal == "token" {
                pending.cancellation_on_control().cancel_on_control();
                match pending.complete_on_control(Some(options().presentation)) {
                    Err(Error::Preparation {
                        cause,
                        exit,
                        custody_error,
                    }) => {
                        assert!(matches!(*cause, Error::Cancelled));
                        assert!(!exit.unwrap().success());
                        assert!(custody_error.is_none());
                    }
                    _ => panic!("cancelled facts must not complete preparation"),
                }
            } else {
                drop(pending); // the unique lease cancels and directly joins on control
            }
            let observed = case.observation().unwrap();
            assert_eq!((observed[8], observed[10]), (0, 0));
        }
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_absent_optional_interface_accepts_explicit_unavailable_without_fabricated_state() {
    let id = ClassId::new([
        0x48, 0x45, 0x58, 0x33, 1, 2, 3, 4, 5, 6, 7, 8, 9, 0x10, 0x11, 0,
    ])
    .unwrap();
    let selected =
        Source::inspect_on_control(&fixture("effect"), "Contents/MacOS/fixture", id).unwrap();
    let pending = Pending::prepare_on_control(
        &build(),
        selected,
        options().preparation,
        PreparationCancellation::new_on_control().unwrap(),
        TrustUserCode::Acknowledged,
    )
    .unwrap();
    assert!(!pending.facts().presentation_available);
    let mut instance = pending.complete_on_control(None).unwrap();
    assert_eq!(
        instance.ready().presentation,
        protocol::Presentation::Absent
    );
    assert!(
        decode(&instance.ready().initial_state)
            .unwrap()
            .component
            .is_none()
    );
    let block = request(instance.configuration(), 0);
    let output = instance.exchange_on_worker(block).unwrap();
    assert_eq!(
        output.pcm[0],
        [block.pcm[0][0] * 0.5, block.pcm[0][1] * 0.5]
    );
    let stopped = instance.quiesce_on_control().unwrap();
    assert!(!stopped.facts().presentation_available);
    let previous = stopped.configuration().binding;
    let instance = stopped
        .resume_on_control(
            Binding {
                epoch: previous.epoch + 1,
                ..previous
            },
            None,
        )
        .unwrap();
    assert_eq!(
        instance.ready().presentation,
        protocol::Presentation::Absent
    );
    let retired = instance
        .quiesce_on_control()
        .unwrap()
        .retire_on_control()
        .unwrap();
    assert!(retired.status.success());
    assert_eq!(retired.terminal.unwrap().blocks, 1);
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_presentation_latency_change_rejects_the_old_plan_without_processing_or_replay() {
    let case = Case::new();
    let pending = Pending::prepare(
        &build(),
        source(),
        options().preparation,
        PreparationCancellation::new_on_control().unwrap(),
        case.setup(36),
    )
    .unwrap();
    assert_eq!(pending.facts().algorithmic_latency_frames, 0);
    match pending.complete_on_control(Some(options().presentation)) {
        Err(Error::Preparation {
            cause,
            exit,
            custody_error,
        }) => {
            assert!(matches!(*cause, Error::Worker(5)));
            assert!(exit.is_some());
            assert!(custody_error.is_none());
        }
        _ => panic!("changed latency cannot acknowledge the old plan"),
    }
    let observed = case.observation().unwrap();
    assert_eq!((observed[2], observed[8], observed[10]), (1, 0, 0));
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_source_change_while_pending_refuses_before_presentation_or_processing() {
    fn copy(source: &Path, target: &Path) {
        fs::create_dir(target).unwrap();
        for entry in fs::read_dir(source).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            assert!(!kind.is_symlink());
            let target = target.join(entry.file_name());
            if kind.is_dir() {
                copy(&entry.path(), &target);
            } else {
                fs::copy(entry.path(), target).unwrap();
            }
        }
    }
    use std::io::Write;
    let case = Case::new();
    let bundle = case.root.join("source.vst3");
    copy(&fixture("processing"), &bundle);
    let selected = Source::inspect_on_control(&bundle, "Contents/MacOS/fixture", class()).unwrap();
    // This functional stale-source check is not a three-second module-load
    // benchmark. Fresh copied bundles use the supported startup budget; the
    // held-entry deadline regression below separately verifies short limits.
    let mut preparation = options().preparation;
    preparation.limits.startup = Duration::from_secs(30);
    let pending = Pending::prepare(
        &build(),
        selected,
        preparation,
        PreparationCancellation::new_on_control().unwrap(),
        case.setup(0),
    )
    .unwrap();
    assert_eq!(case.observation().unwrap()[0], 14);
    fs::OpenOptions::new()
        .append(true)
        .open(bundle.join("Contents/Info.plist"))
        .unwrap()
        .write_all(b"\n")
        .unwrap();
    match pending.complete_on_control(Some(options().presentation)) {
        Err(Error::Preparation {
            cause,
            exit,
            custody_error,
        }) => {
            assert!(matches!(*cause, Error::Validation(_)));
            assert!(exit.is_some());
            assert!(custody_error.is_none());
        }
        _ => panic!("changed source cannot finalize its old preparation facts"),
    }
    let observed = case.observation().unwrap();
    assert_eq!((observed[8], observed[10]), (0, 0));
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_startup_deadline_retires_a_held_entry_without_release_or_processing() {
    let case = Case::new();
    let setup = case.setup(27);
    let build = build();
    let source = source();
    // The held entry is observed before asserting timeout and is never released;
    // a shorter fixture deadline exercises the same supervision and reap path.
    let mut preparation = options().preparation;
    preparation.limits.startup = Duration::from_millis(500);
    let result = case.after_stage(
        8,
        move || {
            Pending::prepare(
                &build,
                source,
                preparation,
                PreparationCancellation::new_on_control().unwrap(),
                setup,
            )
        },
        || {},
    ); // retain the actual entry hang until supervision expires
    match result {
        Err(Error::Preparation {
            cause,
            exit,
            custody_error,
        }) => {
            assert!(matches!(*cause, Error::Timeout));
            assert_eq!(exit.unwrap().code(), Some(9));
            assert!(custody_error.is_none());
        }
        _ => panic!("held native entry must time out and directly retire"),
    }
    assert!(!case.release().exists());
    let observed = case.observation().unwrap();
    assert_eq!(
        (observed[0], observed[2], observed[8], observed[10]),
        (8, 0, 0, 0)
    );
}

fn startup_state(selected: &Source, controller: bool, latency: u32) -> NativeDeviceState {
    let mut component = Vec::from(&b"HXPS"[..]);
    component.extend(latency.to_le_bytes());
    component.extend(0.75_f32.to_le_bytes());
    component.extend(48000_f64.to_le_bytes());
    component.extend([2, 2, 0, 0]);
    component.extend([0; 8]);
    let mut independent = Vec::from(&b"HXCT"[..]);
    independent.extend(91_u32.to_le_bytes());
    hex_plugin_state::encode(hex_plugin_state::State {
        identity: selected.identity(),
        component: Some(&component),
        controller: controller.then_some(independent.as_slice()),
    })
    .unwrap()
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_public_startup_restore_retains_saved_envelope_and_restores_real_pcm() {
    let selected = source();
    let saved = startup_state(&selected, false, 0);
    let build = build();
    let bound = selected
        .preparation_storage_bound_on_control(&build, Some(&saved))
        .unwrap();
    let pending = Pending::prepare_restored_on_control(
        &build,
        selected,
        options().preparation,
        saved.clone(),
        PreparationCancellation::new_on_control().unwrap(),
        TrustUserCode::Acknowledged,
    )
    .unwrap();
    assert!(pending.facts().restored);
    assert_eq!(pending.facts().algorithmic_latency_frames, 0);
    let pending_storage = pending.retained_storage_on_control().unwrap();
    assert!(pending_storage.data_bytes <= bound.max_pending_data_bytes);
    assert_eq!(pending_storage.shared_groups, 3);
    let provenance_bytes = pending.source.metadata_backing().unwrap()
        + pending.build.retained_storage().unwrap().data_bytes;
    let mut instance = pending
        .complete_on_control(Some(options().presentation))
        .unwrap();
    assert!(instance.ready().restored);
    assert_eq!(instance.configuration().restore.as_ref(), Some(&saved));
    let storage = instance.retained_storage_on_control().unwrap();
    assert!(storage.data_bytes <= bound.max_prepared_data_bytes);
    let control_paths = instance
        .control
        .as_ref()
        .map_or(0, |control| control.storage_bytes().unwrap() - crate::channel::PCM_BYTES);
    assert_eq!(
        storage.data_bytes,
        pending_storage.data_bytes - provenance_bytes
            + instance.ready.initial_state.payload().len()
            + control_paths
    );
    assert_eq!((storage.shared_groups, storage.shared_handle_bound), (4, 6));
    assert_eq!(
        storage.data_bytes,
        instance.config.bundle.capacity()
            + instance.config.executable.capacity()
            + crate::channel::PCM_BYTES
            + instance
                .control
                .as_ref()
                .map_or(0, |control| control.storage_bytes().unwrap())
            + std::mem::size_of_val(instance.negotiated_audio_outputs().unwrap())
            + instance
                .negotiated_audio_outputs()
                .unwrap()
                .iter()
                .map(|bus| bus.name.capacity())
                .sum::<usize>()
            + instance.ready.initial_state.payload().len()
            + saved.payload().len()
            + std::mem::size_of::<UnixStream>()
            + std::mem::size_of::<AtomicBool>()
    );
    assert_ne!(
        instance.ready().initial_state,
        saved,
        "actual IAP capture is separate from the retained canonical envelope"
    );
    let block = request(instance.configuration(), 0);
    let reply = instance.exchange_on_worker(block).unwrap();
    for (actual, input) in reply.pcm[..8].iter().zip(block.pcm) {
        assert_eq!(*actual, [input[0] * 0.375, input[1] * 0.375]);
    }
    assert!(
        instance
            .stop_and_reap_on_control()
            .unwrap()
            .status
            .success()
    );
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_restored_controller_and_latency_facts_precede_capture_and_exact_final_pcm() {
    let case = Case::new();
    let selected = source();
    let saved = startup_state(&selected, true, 3);
    let pending = Pending::prepare_with_restore(
        &build(),
        selected,
        options().preparation,
        Some(saved.clone()),
        PreparationCancellation::new_on_control().unwrap(),
        case.setup_restore(37),
    )
    .unwrap();
    assert_eq!(
        (
            pending.facts().restored,
            pending.facts().algorithmic_latency_frames
        ),
        (true, 3)
    );
    let before = case.restore_observation();
    assert_eq!(&before[..3], &[1, 1, 1]);
    assert!(
        before[3] > 0 && before[4] > 0,
        "the existing host refresh queries real controller metadata and values"
    );
    assert_eq!(&before[10..12], &[0, 0]);
    assert_eq!(
        (
            case.observation().unwrap()[8],
            case.observation().unwrap()[10]
        ),
        (0, 0)
    );
    let mut instance = pending
        .complete_on_control(Some(options().presentation))
        .unwrap();
    let captured = decode(&instance.ready().initial_state).unwrap();
    assert_eq!(
        captured.controller.unwrap(),
        [b'H', b'X', b'C', b'T', 91, 0, 0, 0]
    );
    assert_eq!(instance.configuration().restore.as_ref(), Some(&saved));
    let mut generated = vec![[0.0; 2]; 3];
    let mut actual = Vec::new();
    for n in 0..3 {
        let block = request(instance.configuration(), n);
        generated.extend(block.pcm[..8].iter().map(|frame| {
            [
                frame[0] * (0.5 + n as f32 * 0.125) * 0.75,
                frame[1] * (0.5 + n as f32 * 0.125) * 0.75,
            ]
        }));
        actual.extend_from_slice(&instance.exchange_on_worker(block).unwrap().pcm[..8]);
    }
    assert_eq!(actual, generated[..24]);
    assert_eq!(&case.restore_observation()[10..12], &[1, 1]);
    assert!(
        instance
            .stop_and_reap_on_control()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(&case.restore_observation()[12..15], &[1, 1, 1]);
    assert_eq!(case.observation().unwrap()[1], 0);
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_restore_hangs_cancel_or_time_out_with_direct_reap_and_preserve_another_instance() {
    let mut other_options = options();
    other_options.preparation.binding.instance = 99;
    let mut other = Prepared::prepare_on_control(
        &build(),
        source(),
        other_options,
        PreparationCancellation::new_on_control().unwrap(),
        TrustUserCode::Acknowledged,
    )
    .unwrap();
    for (n, (variant, stage, timeout)) in [
        (41, 16, false),
        (45, 17, false),
        (49, 18, false),
        (57, 19, false),
        (41, 16, true),
    ]
    .into_iter()
    .enumerate()
    {
        let case = Case::new();
        let context = PreparationCancellation::new_on_control().unwrap();
        let token = context.token_on_control();
        let selected = source();
        let saved = startup_state(&selected, true, 3);
        let build = build();
        let setup = case.setup_restore(variant);
        let mut preparation = options().preparation;
        if timeout {
            // The barrier deliberately holds the SDK indefinitely; a shorter
            // fixture deadline exercises the same timeout and direct reap.
            preparation.limits.startup = Duration::from_millis(500);
        }
        let result = case.after_stage(
            stage,
            move || {
                Pending::prepare_with_restore(
                    &build,
                    selected,
                    preparation,
                    Some(saved),
                    context,
                    setup,
                )
            },
            move || {
                if !timeout {
                    token.cancel_on_control();
                }
            },
        );
        if timeout {
            match result {
                Err(Error::Preparation {
                    cause,
                    exit,
                    custody_error,
                }) => {
                    assert!(matches!(*cause, Error::Timeout));
                    assert_eq!(exit.unwrap().code(), Some(9));
                    assert!(custody_error.is_none());
                }
                _ => panic!("held restore must expire and directly retire before barrier release"),
            }
        } else {
            cancelled_preparation(result);
        }
        assert!(!case.release().exists());
        let observed = case.observation().unwrap();
        assert_eq!((observed[0], observed[8], observed[10]), (stage, 0, 0));
        let block = request(other.configuration(), n as u64);
        let output = other.exchange_on_worker(block).unwrap();
        for (actual, input) in output.pcm[..8].iter().zip(block.pcm) {
            assert_eq!(
                *actual,
                [
                    input[0] * (0.5 + n as f32 * 0.125),
                    input[1] * (0.5 + n as f32 * 0.125)
                ]
            );
        }
    }
    assert!(other.stop_and_reap_on_control().unwrap().status.success());
}

mod controller;
mod epoch;
mod live_capture;
mod parameters;

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_reported_tail_survives_completion_and_refreshes_on_original_instance_epoch() {
    let build = build();
    for tail in [0_u32, 96_000, u32::MAX] {
        let case = Case::new();
        let setup = case.setup(0);
        let pending = Pending::prepare(
            &build,
            source(),
            options().preparation,
            PreparationCancellation::new_on_control().unwrap(),
            move |command| {
                setup(command);
                command
                    .env("HEX_ORIGINAL_TAIL_FRAMES", tail.to_string())
                    .env("HEX_ORIGINAL_TAIL_WHEN_QUIESCENT", (tail ^ 1).to_string());
            },
        )
        .unwrap();
        assert_eq!(pending.facts().tail_frames, tail);
        let mut instance = pending
            .complete_on_control(Some(options().presentation))
            .unwrap();
        assert_eq!(instance.ready().tail_frames, tail);
        let child = instance.child_id_on_control();
        let block = request(instance.configuration(), 0);
        instance.exchange_on_worker(block).unwrap();
        let stopped = instance.quiesce_on_control().unwrap();
        assert_eq!(stopped.facts().tail_frames, tail ^ 1);
        let previous = stopped.configuration().binding;
        let mut instance = stopped
            .resume_on_control(
                Binding {
                    epoch: previous.epoch + 1,
                    ..previous
                },
                Some(options().presentation),
            )
            .unwrap();
        assert_eq!(instance.ready().tail_frames, tail ^ 1);
        assert_eq!(instance.child_id_on_control(), child);
        let block = request(instance.configuration(), 1);
        instance.exchange_on_worker(block).unwrap();
        let retired = instance.stop_and_reap_on_control().unwrap();
        assert!(retired.status.success());
        assert_eq!(retired.terminal.unwrap().blocks, 2);
        assert_eq!(
            case.observation().unwrap()[1],
            0,
            "SDK queries stay on the main lane"
        );
    }
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_tail_change_before_final_ack_refuses_without_starting_processing() {
    let case = Case::new();
    let setup = case.setup(0);
    let pending = Pending::prepare(
        &build(),
        source(),
        options().preparation,
        PreparationCancellation::new_on_control().unwrap(),
        move |command| {
            setup(command);
            command
                .env("HEX_ORIGINAL_TAIL_FRAMES", "3")
                .env("HEX_ORIGINAL_TAIL_AFTER_PRESENTATION", "4");
        },
    )
    .unwrap();
    assert_eq!(pending.facts().tail_frames, 3);
    match pending.complete_on_control(Some(options().presentation)) {
        Err(Error::Preparation {
            cause,
            exit,
            custody_error,
        }) => {
            assert!(matches!(*cause, Error::Worker(5)));
            assert!(exit.is_some());
            assert!(custody_error.is_none());
        }
        _ => panic!("changed tail cannot acknowledge the old plan"),
    }
    let observed = case.observation().unwrap();
    assert_eq!((observed[1], observed[8], observed[10]), (0, 0, 0));
}

#[test]
#[ignore = "explicit source-bound native instance and original SDK fixtures required"]
fn actual_tail_change_during_resume_refuses_before_original_instance_restarts() {
    let case = Case::new();
    let setup = case.setup(0);
    let pending = Pending::prepare(
        &build(),
        source(),
        options().preparation,
        PreparationCancellation::new_on_control().unwrap(),
        move |command| {
            setup(command);
            command
                .env("HEX_ORIGINAL_TAIL_FRAMES", "3")
                .env("HEX_ORIGINAL_TAIL_AFTER_RESUME", "4");
        },
    )
    .unwrap();
    let mut instance = pending
        .complete_on_control(Some(options().presentation))
        .unwrap();
    let block = request(instance.configuration(), 0);
    instance.exchange_on_worker(block).unwrap();
    let stopped = instance.quiesce_on_control().unwrap();
    assert_eq!(stopped.facts().tail_frames, 3);
    let previous = stopped.configuration().binding;
    match stopped.resume_on_control(
        Binding {
            epoch: previous.epoch + 1,
            ..previous
        },
        Some(options().presentation),
    ) {
        Err(Error::Preparation {
            cause,
            exit,
            custody_error,
        }) => {
            assert!(matches!(*cause, Error::Worker(5)));
            assert!(exit.is_some());
            assert!(custody_error.is_none());
        }
        _ => panic!("changed tail cannot resume the old plan"),
    }
    let observed = case.observation().unwrap();
    assert_eq!((observed[1], observed[8], observed[10]), (0, 1, 1));
}

mod presentation;
