//! Unit tests for installed `.hexdevice` package adapters and runtime bank.
use super::*;
use hex_lattice::{
    DevicePreparationContext, EMPTY_DEVICE_RESOURCES, NativeDeviceRegistry,
    NativeInstrumentRegistry, NativeInstrumentRuntimeLimits, NativeInstrumentRuntimePair,
    TuningTable,
};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);
impl TempDir {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "hex-installed-dev-{tag}-{}-{}",
            std::process::id(),
            TMP_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn compile_fixture(tmp: &TempDir, name: &str, file: &str) -> PathBuf {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let src = repo_root
        .join("third_party/hex-device-abi-qual/fixtures")
        .join(file);
    let inc = repo_root.join("third_party/hex-device-abi-qual/include");
    let out = tmp.0.join(format!("lib{name}.dylib"));
    let res = Command::new("clang")
        .args([
            "-std=c99", "-O2", "-Wall", "-Wextra", "-Werror", "-shared", "-fPIC",
        ])
        .arg("-I")
        .arg(&inc)
        .arg(&src)
        .arg("-o")
        .arg(&out)
        .arg("-lm")
        .output()
        .unwrap();
    assert!(
        res.status.success(),
        "clang failed: {}",
        String::from_utf8_lossy(&res.stderr)
    );
    out
}

#[test]
fn installed_utility_and_sine_run_through_ordinary_lattice_registries_and_oracles() {
    let tmp = TempDir::new("engine_registry");
    let util_dylib = compile_fixture(&tmp, "utility", "utility_v1.c");
    let sine_dylib = compile_fixture(&tmp, "sine", "sine_v1.c");

    let util_def =
        InstalledPackageEffect::load_on_control(&util_dylib, "hex.factory", [0x11; 32]).unwrap();
    let sine_def =
        InstalledPackageInstrument::load_on_control(&sine_dylib, "hex.factory", [0x22; 32])
            .unwrap();

    // Register through the exact ordinary NativeDeviceRegistry & NativeInstrumentRegistry!
    let effects_slice: [&dyn NativeDeviceDefinition; 1] = [&util_def];
    let instruments_slice: [&dyn NativeInstrumentDefinition; 1] = [&sine_def];
    let effect_reg = NativeDeviceRegistry::new(&effects_slice).unwrap();
    let inst_reg = NativeInstrumentRegistry::new(&instruments_slice).unwrap();

    let util_id = DeviceTypeId::new("hex.pkg.utility").unwrap();
    let sine_id = DeviceTypeId::new("hex.pkg.sine").unwrap();

    // Patch Utility gain to 2.0 through ordinary registry path and verify readback.
    let util_default = effect_reg.default_state(util_id).unwrap();
    let util_patched = effect_reg
        .patch_parameter(
            &util_default,
            ParameterId::from_static(1),
            ParameterValue::Float(2.0),
        )
        .unwrap();
    assert_eq!(
        util_def
            .read_parameter(&util_patched, ParameterId::from_static(1))
            .unwrap(),
        ParameterValue::Float(2.0)
    );

    // Mismatched package hash refuses nondestructively.
    let other_util_def =
        InstalledPackageEffect::load_on_control(&util_dylib, "hex.factory", [0x99; 32]).unwrap();
    assert_eq!(
        other_util_def.migrate_state(&util_patched),
        Err(DeviceContractError::UnsupportedStateVersion)
    );

    // Prepare and render Sine through ordinary NativeInstrumentRuntimePair -> Utility OwnedProcessorRuntime!
    let tuning = TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let sine_state = inst_reg.default_state(sine_id).unwrap();
    let prepared_sine = inst_reg.prepare_instrument(&sine_state, &ctx).unwrap();
    let mutable_factory = prepared_sine.prepare_mutable_runtime().unwrap().unwrap();
    let mut pair = NativeInstrumentRuntimePair::new(
        mutable_factory.as_ref(),
        NativeInstrumentRuntimeLimits {
            max_pair_bytes: 512 * 1024,
            max_events_per_block: 64,
            max_active_occurrences: 16,
            max_tail_frames: 48_000,
        },
    )
    .unwrap();

    let mut buf = [[0.0f32; 2]; 128];
    let events = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 10,
            occurrence_id: 1,
            pitch: 69,
            velocity: 127,
        },
        NativeInstrumentEvent::NoteOff {
            frame_offset: 90,
            occurrence_id: 1,
        },
    ];
    pair.begin_block();
    pair.process_block(&events, &mut buf, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    pair.commit_block();
    assert!(pair.committed_is_quiescent());

    // Independent Sine oracle at 48 kHz, A4 = 440 Hz, velocity 1.0, default gain 0.5.
    assert_eq!(buf[9], [0.0, 0.0]);
    let phase_inc = std::f64::consts::TAU * 440.0 / 48_000.0;
    let expected_11 = (phase_inc.sin() * 0.5) as f32;
    assert!((buf[11][0] - expected_11).abs() < 1e-6);
    assert_eq!(buf[90], [0.0, 0.0]);

    // Now run through installed Utility effect (gain = 2.0).
    let Some(PreparedProcessorFactory::Owned(util_factory)) = util_def
        .prepare_runtime_factory(&util_patched, &ctx)
        .unwrap()
    else {
        panic!("expected owned runtime factory");
    };
    let mut util_rt = util_factory.create_runtime().unwrap();
    let pre_gain_11 = buf[11][0];
    util_rt.begin_block();
    util_rt.process_block(&mut buf, &EMPTY_DEVICE_RESOURCES);
    util_rt.commit_block();
    assert!((buf[11][0] - pre_gain_11 * 2.0).abs() < 1e-6);

    // Lease count drops cleanly when runtimes drop on control.
    assert!(util_def.active_module_leases() >= 3);
    drop(util_rt);
    drop(util_factory);
    assert_eq!(util_def.active_module_leases(), 1);
}

#[test]
fn unavailable_package_effect_refuses_processing_and_instrument_renders_silence_preserving_state() {
    let util_id = DeviceTypeId::new("hex.pkg.utility").unwrap();
    let sine_id = DeviceTypeId::new("hex.pkg.sine").unwrap();
    let env = PackageIdentityEnvelope {
        publisher_id: "hex.factory".to_owned(),
        type_id: "hex.pkg.utility".to_owned(),
        package_major: 1,
        package_minor: 0,
        package_patch: 0,
        state_version: 1,
        abi_version: 1,
        ui_version: 1,
        package_sha256: [0x55; 32],
    };
    let state = NativeDeviceState::new(
        util_id,
        1,
        env.encode_with_raw_state(b"preserved-opaque").unwrap(),
    )
    .unwrap();

    let tuning = TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };

    let unavailable_fx = UnavailablePackageEffect::new(util_id, 1);
    assert_eq!(unavailable_fx.migrate_state(&state).unwrap(), state);
    assert_eq!(
        unavailable_fx.prepare_matrix(&state),
        Err(DeviceContractError::ForeignProcessingUnavailable)
    );
    assert!(matches!(
        unavailable_fx.prepare_runtime_factory(&state, &ctx),
        Err(DeviceContractError::ForeignProcessingUnavailable)
    ));

    let sine_env = PackageIdentityEnvelope {
        type_id: "hex.pkg.sine".to_owned(),
        ..env
    };
    let sine_state = NativeDeviceState::new(
        sine_id,
        1,
        sine_env.encode_with_raw_state(b"preserved-sine").unwrap(),
    )
    .unwrap();
    let unavailable_inst = UnavailablePackageInstrument::new(sine_id, 1);
    assert_eq!(
        unavailable_inst.migrate_state(&sine_state).unwrap(),
        sine_state
    );
    let prepared = unavailable_inst
        .prepare_instrument(&sine_state, &ctx)
        .unwrap();
    let factory = prepared.prepare_mutable_runtime().unwrap().unwrap();
    let mut rt = factory.create_runtime();
    let mut buf = [[0.0f32; 2]; 32];
    rt.process_block(
        &[NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 69,
            velocity: 127,
        }],
        &mut buf,
        &EMPTY_DEVICE_RESOURCES,
    );
    assert_eq!(buf, [[0.0; 2]; 32]);
    assert!(rt.is_quiescent());
}

#[test]
fn installed_effect_runtime_tracks_declared_tail_frames_for_quiescence() {
    let tmp = TempDir::new("effect_tail_quiescence");
    let sat_dylib = compile_fixture(&tmp, "saturator", "saturator_v1.c");
    let sat_def =
        InstalledPackageEffect::load_on_control(&sat_dylib, "hex.factory", [0x33; 32]).unwrap();
    let sat_id = DeviceTypeId::new("hex.pkg.saturator").unwrap();
    let effects_slice: [&dyn NativeDeviceDefinition; 1] = [&sat_def];
    let effect_reg = NativeDeviceRegistry::new(&effects_slice).unwrap();
    let state = effect_reg.default_state(sat_id).unwrap();
    let tuning = TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let Some(PreparedProcessorFactory::Owned(factory)) =
        sat_def.prepare_runtime_factory(&state, &ctx).unwrap()
    else {
        panic!("expected owned runtime factory");
    };
    assert_eq!(
        factory.output_tail(),
        hex_lattice::OutputTail::Finite {
            max_tail_frames: 64
        }
    );
    let mut rt = factory.create_runtime().unwrap();
    assert!(rt.committed_is_quiescent());

    // Non-zero input arms the 64-frame declared tail.
    let mut excited = [[0.25f32, -0.25f32]; 16];
    rt.begin_block();
    rt.process_block(&mut excited, &EMPTY_DEVICE_RESOURCES);
    assert!(!rt.speculative_is_quiescent());
    rt.commit_block();
    assert!(!rt.committed_is_quiescent());

    // 32 silent frames only drain half the tail; rollback restores committed state.
    let mut silence_32 = [[0.0f32; 2]; 32];
    rt.begin_block();
    rt.process_block(&mut silence_32, &EMPTY_DEVICE_RESOURCES);
    assert!(!rt.speculative_is_quiescent());
    rt.rollback_block();
    assert!(!rt.committed_is_quiescent());

    // 64 silent frames drain the declared tail completely.
    let mut silence_64 = [[0.0f32; 2]; 64];
    rt.begin_block();
    rt.process_block(&mut silence_64, &EMPTY_DEVICE_RESOURCES);
    assert!(rt.speculative_is_quiescent());
    rt.commit_block();
    assert!(rt.committed_is_quiescent());

    // Reset clears an active tail immediately.
    let mut excited2 = [[0.5f32, 0.5f32]; 8];
    rt.begin_block();
    rt.process_block(&mut excited2, &EMPTY_DEVICE_RESOURCES);
    rt.commit_block();
    assert!(!rt.committed_is_quiescent());
    rt.reset();
    assert!(rt.committed_is_quiescent());
}
