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

fn compile_inline_fixture(tmp: &TempDir, name: &str, source: &str) -> PathBuf {
    let repo_root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .to_path_buf();
    let inc = repo_root.join("third_party/hex-device-abi-qual/include");
    let src = tmp.0.join(format!("{name}.c"));
    std::fs::write(&src, source).unwrap();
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
fn typed_switch_round_trips_and_renders_exactly() {
    let tmp = TempDir::new("switch");
    let source = include_str!("../../../third_party/hex-device-abi-qual/fixtures/utility_v1.c")
        .replace(
            "HEX_CAP_AUDIO_EFFECT |",
            "HEX_CAP_TYPED_PARAMETERS | HEX_CAP_AUDIO_EFFECT |",
        )
        .replace(
            "out->id = PARAM_MUTE;",
            "out->id = PARAM_MUTE; out->flags = HEX_PARAM_BOOLEAN;",
        );
    let lib = compile_inline_fixture(&tmp, "switch", &source);
    let definition =
        InstalledPackageEffect::load_on_control(&lib, "hex.factory", [0x82; 32]).unwrap();
    let mute = ParameterId::from_static(5);
    let initial = definition.default_state().unwrap();
    assert_eq!(
        definition.read_parameter(&initial, mute).unwrap(),
        ParameterValue::Bool(false)
    );
    assert!(
        definition
            .patch_parameter(&initial, mute, ParameterValue::Float(1.))
            .is_err()
    );
    let saved = definition
        .patch_parameter(&initial, mute, ParameterValue::Bool(true))
        .unwrap();
    let (identity, mut params, raw) =
        shared::decode_param_wrapped_state(saved.payload(), &[]).unwrap();
    params.last_mut().unwrap().1 = 0.25;
    let broken = NativeDeviceState::new(
        saved.type_id(),
        saved.state_version(),
        shared::encode_param_wrapped_state(&identity, &params, raw).unwrap(),
    )
    .unwrap();
    assert!(definition.migrate_state(&broken).is_err());
    let reopened =
        InstalledPackageEffect::load_on_control(&lib, "hex.factory", [0x82; 32]).unwrap();
    let state = reopened.migrate_state(&saved).unwrap();
    assert_eq!(
        reopened.read_parameter(&state, mute).unwrap(),
        ParameterValue::Bool(true)
    );
    let context = DevicePreparationContext {
        sample_rate: 48000,
        tuning: &TuningTable::default(),
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let Some(PreparedProcessorFactory::Owned(factory)) =
        reopened.prepare_runtime_factory(&state, &context).unwrap()
    else {
        panic!("expected effect")
    };
    let semantics = factory.parameter_modulation_semantics(mute).unwrap();
    assert_eq!(
        semantics.stepping,
        hex_lattice_contract::ParameterStepping::Boolean
    );
    assert_eq!(
        Some(semantics),
        hex_lattice_contract::validated_parameter_semantics(&reopened, &state, mute).unwrap()
    );
    let mut rt = factory.create_runtime().unwrap();
    let mut frames = [[0.25, -0.5]; 17];
    rt.begin_block();
    rt.process_block(&mut frames, &EMPTY_DEVICE_RESOURCES);
    rt.commit_block();
    assert_eq!(frames, [[0.; 2]; 17]);
}

#[test]
fn effect_without_parameter_events_does_not_offer_dynamic_controls() {
    let tmp = TempDir::new("static");
    let source = include_str!("../../../third_party/hex-device-abi-qual/fixtures/utility_v1.c")
        .replace("HEX_CAP_PARAMETER_EVENTS", "0");
    let path = compile_inline_fixture(&tmp, "static", &source);
    let definition =
        InstalledPackageEffect::load_on_control(&path, "hex.factory", [0x42; 32]).unwrap();
    let state = definition.default_state().unwrap();
    let gain = ParameterId::from_static(1);
    assert!(
        !definition
            .supports_parameter_automation(&state, gain)
            .unwrap()
    );
    assert_eq!(
        hex_lattice_contract::validated_parameter_semantics(&definition, &state, gain).unwrap(),
        None
    );
}

#[test]
fn installed_effect_callback_avoids_state_io_and_fault_zeroes_all_trailing_chunks() {
    let tmp = TempDir::new("effect_rt_and_fault");
    let c_src = r#"
#include "hex_device_abi_v1.h"
#include <stdlib.h>
#include <string.h>

typedef struct ProbeState {
    float gain;
    uint32_t process_calls;
} ProbeState;

static uint32_t g_get_state_calls = 0u;

static void write_str(uint8_t* dst, size_t cap, const char* src, uint32_t* out_len) {
    size_t len = strlen(src);
    if (len > cap) len = cap;
    memset(dst, 0, cap);
    memcpy(dst, src, len);
    *out_len = (uint32_t)len;
}

static int32_t probe_describe(HexAbiDescriptor* out) {
    if (!out) return HEX_ABI_INVALID_ARG;
    memset(out, 0, sizeof(*out));
    out->struct_size = (uint32_t)sizeof(HexAbiDescriptor);
    out->magic = HEX_PACKAGE_ABI_MAGIC;
    out->abi_version = HEX_PACKAGE_ABI_VERSION_V1;
    out->device_kind = HEX_DEVICE_KIND_AUDIO_EFFECT;
    out->state_version = 1u;
    out->ui_version = 1u;
    out->package_major = 1u;
    out->capabilities = HEX_CAP_AUDIO_EFFECT | HEX_CAP_PARAMETER_EVENTS | HEX_CAP_ZERO_LATENCY;
    out->parameter_count = 1u;
    out->max_state_bytes = 0u;
    write_str(out->type_id, HEX_PACKAGE_ABI_MAX_TYPE_ID_BYTES, "hex.pkg.rtprobe", &out->type_id_len);
    return HEX_ABI_OK;
}

static int32_t probe_param_desc(uint32_t index, HexAbiParameterDescriptor* out) {
    if (!out || index != 0u) return HEX_ABI_INVALID_ARG;
    memset(out, 0, sizeof(*out));
    out->struct_size = (uint32_t)sizeof(HexAbiParameterDescriptor);
    out->id = 1u;
    out->min = 0.0f;
    out->max = 4.0f;
    out->default_value = 1.0f;
    write_str(out->name, HEX_PACKAGE_ABI_MAX_PARAM_NAME_BYTES, "shimmer_tilt", &out->name_len);
    return HEX_ABI_OK;
}

static int32_t probe_create(uint32_t sample_rate, void** out_instance) {
    if (!out_instance || sample_rate < 8000u || sample_rate > 384000u) return HEX_ABI_INVALID_RATE;
    ProbeState* st = (ProbeState*)calloc(1, sizeof(ProbeState));
    if (!st) return HEX_ABI_ALLOCATION_FAILED;
    st->gain = 1.0f;
    *out_instance = st;
    return HEX_ABI_OK;
}

static void probe_destroy(void* instance) { free(instance); }

static int32_t probe_set_state(void* instance, const uint8_t* bytes, uint32_t len) {
    (void)instance; (void)bytes; (void)len;
    abort();
}

static int32_t probe_get_state(const void* instance, uint8_t* out_bytes, uint32_t capacity, uint32_t* out_len) {
    (void)instance; (void)out_bytes; (void)capacity;
    if (++g_get_state_calls > 1u) {
        abort();
    }
    *out_len = 0u;
    return HEX_ABI_OK;
}

static int32_t probe_process(
    void* instance,
    const HexAbiProcessContext* ctx,
    const float* in_stereo,
    float* out_stereo,
    const HexAbiParamEvent* param_events,
    const HexAbiNoteEvent* note_events
) {
    (void)note_events;
    ProbeState* st = (ProbeState*)instance;
    uint32_t ev_idx = 0u;
    st->process_calls += 1u;
    if (st->gain > 2.5f && st->process_calls > 1u) {
        return HEX_ABI_INTERNAL_FAULT;
    }
    for (uint32_t i = 0u; i < ctx->frames; ++i) {
        while (param_events && ev_idx < ctx->param_event_count && param_events[ev_idx].sample_offset <= i) {
            if (param_events[ev_idx].parameter_id == 1u) {
                st->gain = param_events[ev_idx].value;
            }
            ++ev_idx;
        }
        out_stereo[2u * i] = in_stereo[2u * i] * st->gain;
        out_stereo[2u * i + 1u] = in_stereo[2u * i + 1u] * st->gain;
    }
    return HEX_ABI_OK;
}

int32_t hex_device_abi_v1_entry(uint32_t requested_abi_version, HexAbiVtableV1* out_vtable) {
    if (!out_vtable || requested_abi_version != HEX_PACKAGE_ABI_VERSION_V1) return HEX_ABI_UNSUPPORTED_ABI;
    if (out_vtable->struct_size != sizeof(HexAbiVtableV1)) return HEX_ABI_SIZE_MISMATCH;
    out_vtable->abi_version = HEX_PACKAGE_ABI_VERSION_V1;
    out_vtable->describe = probe_describe;
    out_vtable->parameter_descriptor = probe_param_desc;
    out_vtable->create = probe_create;
    out_vtable->destroy = probe_destroy;
    out_vtable->set_state = probe_set_state;
    out_vtable->get_state = probe_get_state;
    out_vtable->process = probe_process;
    return HEX_ABI_OK;
}
"#;
    let dylib = compile_inline_fixture(&tmp, "rtprobe", c_src);
    let def = InstalledPackageEffect::load_on_control(&dylib, "hex.factory", [0x44; 32]).unwrap();
    let id = DeviceTypeId::new("hex.pkg.rtprobe").unwrap();
    let defs: [&dyn NativeDeviceDefinition; 1] = [&def];
    let reg = NativeDeviceRegistry::new(&defs).unwrap();
    let state = reg.default_state(id).unwrap();
    // Dynamic non-built-in parameter name must round-trip faithfully without degrading to "param_0".
    let descriptors = def.descriptors_for_state(&state).unwrap();
    assert_eq!(descriptors.len(), 1);
    assert_eq!(descriptors[0].label, "shimmer_tilt");
    let tuning = TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };

    // 1. Exercise full callback lifecycle (including automation + rollback + reset) without ever
    // calling control-only get_state/set_state (which would abort()).
    let Some(PreparedProcessorFactory::Owned(factory)) =
        def.prepare_runtime_factory(&state, &ctx).unwrap()
    else {
        panic!("expected owned factory");
    };
    let mut rt = factory.create_runtime().unwrap();

    struct StepAutomation {
        lanes: [ParameterId; 1],
    }
    impl hex_lattice::NativeParameterAutomation for StepAutomation {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.lanes
        }

        fn value_at(&self, parameter: ParameterId, sample_offset: usize) -> Option<ParameterValue> {
            if parameter == ParameterId::from_static(1) {
                Some(ParameterValue::Float(if sample_offset < 4 {
                    2.0
                } else {
                    0.5
                }))
            } else {
                None
            }
        }
    }
    let automation = StepAutomation {
        lanes: [ParameterId::from_static(1)],
    };
    let mut auto_buf = [[0.5f32, -0.5f32]; 8];
    rt.begin_block();
    rt.process_block_with_automation(&mut auto_buf, None, &automation, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt.commit_block();
    assert!((auto_buf[0][0] - 1.0).abs() < 1e-6);
    assert!((auto_buf[4][0] - 0.25).abs() < 1e-6);

    // An empty unautomated block must not mark drifted parameters applied
    // without calling the C ABI, so the next non-empty block still restores
    // the drifted slot back to base gain (1.0) at sample 0.
    rt.begin_block();
    rt.process_block(&mut [], &EMPTY_DEVICE_RESOURCES);
    rt.commit_block();

    // Next unautomated block restores the drifted slot back to base gain (1.0) at sample 0.
    let mut plain_buf = [[0.5f32, -0.5f32]; 4];
    rt.begin_block();
    rt.process_block(&mut plain_buf, &EMPTY_DEVICE_RESOURCES);
    rt.rollback_block();
    assert!((plain_buf[0][0] - 0.5).abs() < 1e-6);

    rt.reset();

    // 2. Trigger a fault on chunk 1 of a 3-chunk (> 2 * PACKAGE_ABI_MAX_FRAMES) block and verify
    // ALL trailing chunks are zeroed with no dry-audio leak.
    let fault_state = reg
        .patch_parameter(
            &state,
            ParameterId::from_static(1),
            ParameterValue::Float(3.0),
        )
        .unwrap();
    let Some(PreparedProcessorFactory::Owned(fault_factory)) =
        def.prepare_runtime_factory(&fault_state, &ctx).unwrap()
    else {
        panic!("expected owned factory");
    };
    let mut fault_rt = fault_factory.create_runtime().unwrap();
    let max_chunk = hex_lattice_contract::package_abi::PACKAGE_ABI_MAX_FRAMES as usize;
    let total_frames = max_chunk * 2 + 64;
    let mut frames = vec![[0.25f32, -0.25f32]; total_frames];
    fault_rt.begin_block();
    fault_rt.process_block(&mut frames, &EMPTY_DEVICE_RESOURCES);
    fault_rt.commit_block();

    // Chunk 0 succeeded with gain 3.0.
    assert!((frames[0][0] - 0.75).abs() < 1e-6);
    assert!((frames[max_chunk - 1][0] - 0.75).abs() < 1e-6);
    // Chunk 1 faulted: chunk 1 AND trailing chunk 2 must be completely silent (zero dry leak).
    assert!(
        frames[max_chunk..].iter().all(|&f| f == [0.0, 0.0]),
        "faulting chunk must silence all remaining trailing frames"
    );

    // M10: Genuine C fault must remain latched across reset(), never resuming broken instance.
    fault_rt.reset();
    let mut after_reset = [[0.5f32, -0.5f32]; 8];
    fault_rt.begin_block();
    fault_rt.process_block(&mut after_reset, &EMPTY_DEVICE_RESOURCES);
    fault_rt.commit_block();
    assert_eq!(
        after_reset, [[0.0f32; 2]; 8],
        "genuinely faulted effect must stay silent across reset()"
    );

    // M10: A single transient NaN/Inf upstream sample must be sanitized without latching faulted.
    let mut healthy_rt = factory.create_runtime().unwrap();
    let mut bad_buf = [[f32::NAN, f32::INFINITY], [0.5, -0.5]];
    healthy_rt.begin_block();
    healthy_rt.process_block(&mut bad_buf, &EMPTY_DEVICE_RESOURCES);
    healthy_rt.commit_block();
    assert!(bad_buf.iter().all(|f| f[0].is_finite() && f[1].is_finite()));
    let mut next_buf = [[0.5f32, -0.5f32]; 4];
    healthy_rt.begin_block();
    healthy_rt.process_block(&mut next_buf, &EMPTY_DEVICE_RESOURCES);
    healthy_rt.commit_block();
    assert!(
        (next_buf[0][0] - 0.5).abs() < 1e-6,
        "transient upstream NaN/Inf must not permanently fault effect runtime"
    );
}

#[test]
fn param_wrapped_state_enforces_exact_envelope_budget_and_rejects_oversized() {
    let identity = PackageIdentityEnvelope {
        publisher_id: "hex.factory".to_owned(),
        type_id: "hex.pkg.utility".to_owned(),
        package_major: 1,
        package_minor: 0,
        package_patch: 0,
        state_version: 1,
        abi_version: 1,
        ui_version: 1,
        package_sha256: [0x11; 32],
    };
    let descriptors: Vec<_> = (0..640)
        .map(|i| ParameterDescriptor {
            id: ParameterId::new(10000 + i * 5).unwrap(),
            label: ParameterLabel::from_dynamic("level").unwrap(),
            kind: ParameterKind::Float {
                min: 0.,
                max: 1.,
                unit: None,
            },
            default: ParameterValue::Float(0.),
            presentation: ParameterPresentation::Linear,
        })
        .collect();
    let mut wide: Vec<_> = descriptors
        .iter()
        .enumerate()
        .map(|(i, d)| (d.id.value(), i as f32 / 640.))
        .collect();
    for count in [518, 640] {
        let raw = vec![3; shared::max_wrapped_raw_state_bytes(&identity, count)];
        let bytes = shared::encode_param_wrapped_state(&identity, &wide[..count], &raw).unwrap();
        let (_, values, decoded) =
            shared::decode_param_wrapped_state(&bytes, &descriptors[..count]).unwrap();
        assert_eq!(values, wide[..count]);
        assert_eq!(decoded, raw);
        assert!(shared::decode_param_wrapped_state(&bytes, &descriptors[..count - 1]).is_err());
        assert!(shared::decode_param_wrapped_state(&bytes[1..], &descriptors[..count]).is_err());
    }
    wide[639].1 = f32::NAN;
    let bytes = shared::encode_param_wrapped_state(&identity, &wide, &[]).unwrap();
    assert!(shared::decode_param_wrapped_state(&bytes, &descriptors).is_err());
    wide.push((99999, 0.));
    assert!(shared::encode_param_wrapped_state(&identity, &wide, &[]).is_err());

    // M8: Exact max wrapped budget (accounting for envelope + HXPM param table) must
    // encode to exactly MAX_NATIVE_DEVICE_STATE_BYTES (4096 B) and round-trip into NativeDeviceState.
    let params: Vec<(u32, f32)> = (1..=64_u32).map(|id| (id, id as f32 * 0.25)).collect();
    let max_fit = shared::max_wrapped_raw_state_bytes(&identity, params.len());
    let fit_raw = vec![0xA5u8; max_fit];
    let encoded = shared::encode_param_wrapped_state(&identity, &params, &fit_raw).unwrap();
    assert_eq!(
        encoded.len(),
        hex_lattice_contract::MAX_NATIVE_DEVICE_STATE_BYTES
    );
    let native_state = NativeDeviceState::new(
        DeviceTypeId::new(&identity.type_id).unwrap(),
        identity.state_version,
        encoded.clone(),
    )
    .unwrap();
    let (decoded_id, decoded_params, decoded_raw) =
        shared::decode_param_wrapped_state(native_state.payload(), &[]).unwrap();
    assert_eq!(decoded_id, identity);
    assert_eq!(decoded_params, params);
    assert_eq!(decoded_raw, fit_raw.as_slice());

    // 1 byte past the wrapped envelope budget must refuse with StateTooLarge.
    let over_envelope = vec![0u8; max_fit + 1];
    assert_eq!(
        shared::encode_param_wrapped_state(&identity, &params, &over_envelope),
        Err(DeviceContractError::StateTooLarge)
    );

    // > PACKAGE_ABI_MAX_STATE_BYTES (and > u16::MAX) must refuse with MalformedState.
    let too_big = vec![0u8; PACKAGE_ABI_MAX_STATE_BYTES as usize + 1];
    assert_eq!(
        shared::encode_param_wrapped_state(&identity, &[], &too_big),
        Err(DeviceContractError::MalformedState)
    );
    let oversized = vec![0u8; usize::from(u16::MAX) + 1];
    assert_eq!(
        shared::encode_param_wrapped_state(&identity, &[], &oversized),
        Err(DeviceContractError::MalformedState)
    );
}

#[test]
fn expressive_channel_events_note_timbre_and_reset_pass_without_faulting() {
    use hex_lattice::NativeInstrumentExpression;
    use std::num::NonZeroU64;

    let tmp = TempDir::new("expressive_events");
    let exp_dylib = compile_fixture(&tmp, "expressive_sine", "expressive_sine_v1.c");
    let exp_def =
        InstalledPackageInstrument::load_on_control(&exp_dylib, "hex.factory", [0x33; 32]).unwrap();
    let instruments_slice: [&dyn NativeInstrumentDefinition; 1] = [&exp_def];
    let inst_reg = NativeInstrumentRegistry::new(&instruments_slice).unwrap();
    let exp_id = DeviceTypeId::new("hex.pkg.expressive_sine").unwrap();

    let tuning = TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let state = inst_reg.default_state(exp_id).unwrap();
    let prepared = inst_reg.prepare_instrument(&state, &ctx).unwrap();
    let factory = prepared.prepare_mutable_runtime().unwrap().unwrap();
    let mut rt = factory.create_runtime();

    // Send NoteOn (pitch 60 > 15), channel-wide PitchBend (0xFF), channel-wide
    // ChannelPressure (0xFF), and per-note NoteTimbre (CC74 with channel = pitch 60).
    let occ = NonZeroU64::new(1).unwrap();
    let events = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 100,
        },
        NativeInstrumentEvent::PitchBend {
            frame_offset: 4,
            value: 12_000,
        },
        NativeInstrumentEvent::Expression {
            frame_offset: 8,
            expression: NativeInstrumentExpression::ChannelPressure(96),
        },
        NativeInstrumentEvent::NoteTimbre {
            frame_offset: 12,
            occurrence_id: occ,
            value: 80,
        },
    ];
    let mut buf = [[0.0f32; 2]; 64];
    rt.process_block(&events, &mut buf, &EMPTY_DEVICE_RESOURCES);
    assert!(
        buf[16..]
            .iter()
            .any(|&[l, r]| l.abs() > 1e-4 || r.abs() > 1e-4),
        "expressive events must render audible output without faulting the ABI instance"
    );

    // `reset()` sends NOTE_EVENT_OFF + NOTE_EVENT_ALL_NOTES_OFF (0xFF) and must
    // silence active voices cleanly without faulting.
    rt.reset();
    let mut after_reset = [[0.0f32; 2]; 32];
    rt.process_block(&[], &mut after_reset, &EMPTY_DEVICE_RESOURCES);
    assert!(
        after_reset.iter().all(|&f| f == [0.0, 0.0]),
        "reset() must deliver all-notes-off and silence active voices"
    );
}

#[test]
fn installed_instrument_callback_avoids_state_io_across_blocks_reset_and_copy_history() {
    let tmp = TempDir::new("instrument_rt_state_probe");
    // C instrument fixture with CAP_STATE_PERSISTENCE enabled whose get_state/set_state
    // abort if invoked more than during control-side creation/load.
    let c_src = r#"
#include "hex_device_abi_v1.h"
#include <stdlib.h>
#include <string.h>

typedef struct InstProbe {
    float gain;
    uint32_t active;
} InstProbe;

static uint32_t g_get_state_calls = 0u;
static uint32_t g_set_state_calls = 0u;

static void write_str(uint8_t* dst, size_t cap, const char* src, uint32_t* out_len) {
    size_t len = strlen(src);
    if (len > cap) len = cap;
    memset(dst, 0, cap);
    memcpy(dst, src, len);
    *out_len = (uint32_t)len;
}

static int32_t inst_describe(HexAbiDescriptor* out) {
    if (!out) return HEX_ABI_INVALID_ARG;
    memset(out, 0, sizeof(*out));
    out->struct_size = (uint32_t)sizeof(HexAbiDescriptor);
    out->magic = HEX_PACKAGE_ABI_MAGIC;
    out->abi_version = HEX_PACKAGE_ABI_VERSION_V1;
    out->device_kind = HEX_DEVICE_KIND_INSTRUMENT;
    out->state_version = 1u;
    out->ui_version = 1u;
    out->package_major = 1u;
    out->capabilities = HEX_CAP_INSTRUMENT
        | HEX_CAP_NOTE_EVENTS
        | HEX_CAP_PARAMETER_EVENTS
        | HEX_CAP_CHANNEL_EXPRESSION
        | HEX_CAP_STATE_PERSISTENCE
        | HEX_CAP_ZERO_LATENCY;
    out->parameter_count = 1u;
    out->max_state_bytes = 4u;
    write_str(out->type_id, HEX_PACKAGE_ABI_MAX_TYPE_ID_BYTES, "hex.pkg.instprobe", &out->type_id_len);
    return HEX_ABI_OK;
}

static int32_t inst_param_desc(uint32_t index, HexAbiParameterDescriptor* out) {
    if (!out || index != 0u) return HEX_ABI_INVALID_ARG;
    memset(out, 0, sizeof(*out));
    out->struct_size = (uint32_t)sizeof(HexAbiParameterDescriptor);
    out->id = 1u;
    out->min = 0.0f;
    out->max = 2.0f;
    out->default_value = 0.5f;
    write_str(out->name, HEX_PACKAGE_ABI_MAX_PARAM_NAME_BYTES, "level", &out->name_len);
    return HEX_ABI_OK;
}

static int32_t inst_create(uint32_t sample_rate, void** out_instance) {
    if (!out_instance || sample_rate < 8000u || sample_rate > 384000u) return HEX_ABI_INVALID_RATE;
    InstProbe* st = (InstProbe*)calloc(1, sizeof(InstProbe));
    if (!st) return HEX_ABI_ALLOCATION_FAILED;
    st->gain = 0.5f;
    *out_instance = st;
    return HEX_ABI_OK;
}

static void inst_destroy(void* instance) { free(instance); }

static int32_t inst_set_state(void* instance, const uint8_t* bytes, uint32_t len) {
    (void)instance; (void)bytes; (void)len;
    // Allow at most 1 control-side prepare_instrument validation + 2 twin creations.
    if (++g_set_state_calls > 3u) {
        abort();
    }
    return HEX_ABI_OK;
}

static int32_t inst_get_state(const void* instance, uint8_t* out_bytes, uint32_t capacity, uint32_t* out_len) {
    (void)instance;
    // Allow only the 1 control-side default_state() capture during load.
    if (++g_get_state_calls > 1u) {
        abort();
    }
    if (capacity < 4u) return HEX_ABI_INVALID_STATE;
    out_bytes[0] = 1u; out_bytes[1] = 2u; out_bytes[2] = 3u; out_bytes[3] = 4u;
    *out_len = 4u;
    return HEX_ABI_OK;
}

static int32_t inst_process(
    void* instance,
    const HexAbiProcessContext* ctx,
    const float* in_stereo,
    float* out_stereo,
    const HexAbiParamEvent* param_events,
    const HexAbiNoteEvent* note_events
) {
    (void)in_stereo;
    InstProbe* st = (InstProbe*)instance;
    uint32_t p_idx = 0u;
    uint32_t n_idx = 0u;
    for (uint32_t i = 0u; i < ctx->frames; ++i) {
        while (param_events && p_idx < ctx->param_event_count && param_events[p_idx].sample_offset <= i) {
            if (param_events[p_idx].parameter_id == 1u) st->gain = param_events[p_idx].value;
            ++p_idx;
        }
        while (note_events && n_idx < ctx->note_event_count && note_events[n_idx].sample_offset <= i) {
            if (note_events[n_idx].kind == HEX_NOTE_EVENT_ON) st->active = 1u;
            else if (note_events[n_idx].kind == HEX_NOTE_EVENT_OFF || note_events[n_idx].kind == HEX_NOTE_EVENT_ALL_NOTES_OFF) st->active = 0u;
            ++n_idx;
        }
        float v = st->active ? st->gain : 0.0f;
        out_stereo[2u * i] = v;
        out_stereo[2u * i + 1u] = v;
    }
    return HEX_ABI_OK;
}

int32_t hex_device_abi_v1_entry(uint32_t requested_abi_version, HexAbiVtableV1* out_vtable) {
    if (!out_vtable || requested_abi_version != HEX_PACKAGE_ABI_VERSION_V1) return HEX_ABI_UNSUPPORTED_ABI;
    if (out_vtable->struct_size != sizeof(HexAbiVtableV1)) return HEX_ABI_SIZE_MISMATCH;
    out_vtable->abi_version = HEX_PACKAGE_ABI_VERSION_V1;
    out_vtable->describe = inst_describe;
    out_vtable->parameter_descriptor = inst_param_desc;
    out_vtable->create = inst_create;
    out_vtable->destroy = inst_destroy;
    out_vtable->set_state = inst_set_state;
    out_vtable->get_state = inst_get_state;
    out_vtable->process = inst_process;
    return HEX_ABI_OK;
}
"#;
    let dylib = compile_inline_fixture(&tmp, "instprobe", c_src);
    let def =
        InstalledPackageInstrument::load_on_control(&dylib, "hex.factory", [0x55; 32]).unwrap();
    let id = DeviceTypeId::new("hex.pkg.instprobe").unwrap();
    let defs: [&dyn NativeInstrumentDefinition; 1] = [&def];
    let reg = NativeInstrumentRegistry::new(&defs).unwrap();
    let state = reg.default_state(id).unwrap();
    let tuning = TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let prepared = reg.prepare_instrument(&state, &ctx).unwrap();
    let factory = prepared.prepare_mutable_runtime().unwrap().unwrap();
    let mut pair = NativeInstrumentRuntimePair::new(
        factory.as_ref(),
        NativeInstrumentRuntimeLimits {
            max_pair_bytes: 512 * 1024,
            max_events_per_block: 64,
            max_active_occurrences: 16,
            max_tail_frames: 48_000,
        },
    )
    .unwrap();

    // Multiple begin_block (copy_history_from), process_block, commit_block, rollback_block,
    // and reset() cycles must NEVER invoke control-side get_state or set_state (which abort).
    let mut buf = [[0.0f32; 2]; 16];
    pair.begin_block();
    pair.process_block(
        &[NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 100,
        }],
        &mut buf,
        &EMPTY_DEVICE_RESOURCES,
    )
    .unwrap();
    pair.commit_block();
    assert!((buf[0][0] - 0.5).abs() < 1e-6);

    // Block 2 after commit must continue sounding on the live C instance (no
    // alternating-block silence) while still making zero RT get_state/set_state calls.
    let mut block2 = [[0.0f32; 2]; 16];
    pair.begin_block();
    pair.process_block(&[], &mut block2, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    pair.commit_block();
    assert!(
        (block2[0][0] - 0.5).abs() < 1e-6 && (block2[15][1] - 0.5).abs() < 1e-6,
        "block 2 after commit_block must remain sounding, got {:?}",
        block2[0]
    );

    let mut block3 = [[0.0f32; 2]; 16];
    pair.begin_block();
    pair.process_block(&[], &mut block3, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    pair.rollback_block();
    assert!((block3[0][0] - 0.5).abs() < 1e-6);

    pair.reset();
    assert!(pair.committed_is_quiescent());
}

#[test]
fn oversized_raw_state_rejected_set_state_errors_propagate_and_non_persistent_instrument_receives_base_values()
 {
    let identity = PackageIdentityEnvelope {
        publisher_id: "hex.factory".to_owned(),
        type_id: "hex.pkg.statecheck".to_owned(),
        package_major: 1,
        package_minor: 0,
        package_patch: 0,
        state_version: 1,
        abi_version: 1,
        ui_version: 1,
        package_sha256: [0x22; 32],
    };
    let max_raw = hex_lattice_contract::package_abi::PACKAGE_ABI_MAX_STATE_BYTES as usize;
    // M3: raw_state > PACKAGE_ABI_MAX_STATE_BYTES must be rejected on both encode and decode.
    let too_large = vec![0xAA; max_raw + 1];
    assert_eq!(
        shared::encode_param_wrapped_state(&identity, &[], &too_large),
        Err(DeviceContractError::MalformedState)
    );
    let mut forged_inner = Vec::with_capacity(8);
    forged_inner.extend_from_slice(b"HXP1");
    forged_inner.extend_from_slice(&0u16.to_le_bytes());
    forged_inner.extend_from_slice(&((max_raw + 1) as u16).to_le_bytes());
    let forged_payload = identity.encode_with_raw_state(&forged_inner).unwrap();
    assert_eq!(
        shared::decode_param_wrapped_state(&forged_payload, &[]),
        Err(DeviceContractError::MalformedState)
    );

    let tmp = TempDir::new("m3_m4_instrument");
    // M3 + M4 fixture:
    // 1. Instrument WITH CAP_STATE_PERSISTENCE whose set_state rejects invalid byte 0xFF.
    let c_strict_state = r#"
#include "hex_device_abi_v1.h"
#include <stdlib.h>
#include <string.h>
static void write_str(uint8_t* dst, size_t cap, const char* src, uint32_t* out_len) {
    size_t len = strlen(src); if (len > cap) len = cap;
    memset(dst, 0, cap); memcpy(dst, src, len); *out_len = (uint32_t)len;
}
static int32_t d(HexAbiDescriptor* o) {
    memset(o, 0, sizeof(*o));
    o->struct_size = (uint32_t)sizeof(*o); o->magic = HEX_PACKAGE_ABI_MAGIC;
    o->abi_version = HEX_PACKAGE_ABI_VERSION_V1; o->device_kind = HEX_DEVICE_KIND_INSTRUMENT;
    o->state_version = 1u; o->ui_version = 1u; o->package_major = 1u;
    o->capabilities = HEX_CAP_INSTRUMENT | HEX_CAP_NOTE_EVENTS | HEX_CAP_STATE_PERSISTENCE | HEX_CAP_ZERO_LATENCY;
    o->max_state_bytes = 4u;
    write_str(o->type_id, HEX_PACKAGE_ABI_MAX_TYPE_ID_BYTES, "hex.pkg.strictinst", &o->type_id_len);
    return HEX_ABI_OK;
}
static int32_t pd_none(uint32_t idx, HexAbiParameterDescriptor* o) { (void)idx; (void)o; return HEX_ABI_INVALID_ARG; }
static int32_t c(uint32_t sr, void** out) { (void)sr; *out = calloc(1, 4); return *out ? HEX_ABI_OK : HEX_ABI_ALLOCATION_FAILED; }
static void x(void* i) { free(i); }
static int32_t ss(void* i, const uint8_t* b, uint32_t n) { (void)i; return (n == 4u && b && b[0] == 0x01u) ? HEX_ABI_OK : HEX_ABI_INVALID_STATE; }
static int32_t gs(const void* i, uint8_t* o, uint32_t cap, uint32_t* n) { (void)i; if (cap < 4u) return HEX_ABI_INVALID_STATE; o[0]=1;o[1]=0;o[2]=0;o[3]=0; *n=4; return HEX_ABI_OK; }
static int32_t p(void* i, const HexAbiProcessContext* ctx, const float* in_s, float* out_s, const HexAbiParamEvent* pe, const HexAbiNoteEvent* ne) {
    (void)i; (void)in_s; (void)pe; (void)ne; memset(out_s, 0, sizeof(float)*2u*ctx->frames); return HEX_ABI_OK;
}
int32_t hex_device_abi_v1_entry(uint32_t v, HexAbiVtableV1* vt) {
    if (v != HEX_PACKAGE_ABI_VERSION_V1 || vt->struct_size != sizeof(*vt)) return HEX_ABI_UNSUPPORTED_ABI;
    vt->abi_version = v; vt->describe = d; vt->parameter_descriptor = pd_none; vt->create = c; vt->destroy = x; vt->set_state = ss; vt->get_state = gs; vt->process = p; return HEX_ABI_OK;
}
"#;
    let strict_dylib = compile_inline_fixture(&tmp, "strictinst", c_strict_state);
    let strict_def =
        InstalledPackageInstrument::load_on_control(&strict_dylib, "hex.factory", [0x66; 32])
            .unwrap();
    let bad_payload =
        shared::encode_param_wrapped_state(strict_def.package_identity(), &[], &[0xFF, 0, 0, 0])
            .unwrap();
    let bad_state = NativeDeviceState::new(
        DeviceTypeId::new("hex.pkg.strictinst").unwrap(),
        1,
        bad_payload,
    )
    .unwrap();
    let tuning = TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    assert!(
        matches!(
            strict_def.prepare_instrument(&bad_state, &ctx),
            Err(DeviceContractError::MalformedState)
        ),
        "prepare_instrument must propagate set_state rejection instead of silently ignoring it"
    );

    // M4: Instrument WITHOUT CAP_STATE_PERSISTENCE must still receive its authored
    // non-default base_values via AbiParamEvent on the very first rendered block!
    let c_no_persist = r#"
#include "hex_device_abi_v1.h"
#include <stdlib.h>
#include <string.h>
typedef struct NoPersist { float level; uint32_t active; } NoPersist;
static void write_str(uint8_t* dst, size_t cap, const char* src, uint32_t* out_len) {
    size_t len = strlen(src); if (len > cap) len = cap;
    memset(dst, 0, cap); memcpy(dst, src, len); *out_len = (uint32_t)len;
}
static int32_t d(HexAbiDescriptor* o) {
    memset(o, 0, sizeof(*o));
    o->struct_size = (uint32_t)sizeof(*o); o->magic = HEX_PACKAGE_ABI_MAGIC;
    o->abi_version = HEX_PACKAGE_ABI_VERSION_V1; o->device_kind = HEX_DEVICE_KIND_INSTRUMENT;
    o->state_version = 1u; o->ui_version = 1u; o->package_major = 1u;
    o->capabilities = HEX_CAP_INSTRUMENT | HEX_CAP_NOTE_EVENTS | HEX_CAP_PARAMETER_EVENTS | HEX_CAP_ZERO_LATENCY;
    if (PARAM_COUNT > HEX_PACKAGE_ABI_MAX_PARAMS) o->capabilities |= HEX_CAP_WIDE_PARAMETERS;
    if (PREPARE) o->capabilities |= HEX_CAP_TYPED_PARAMETERS | HEX_CAP_INSTRUMENT_PREPARE;
    if (TIMED) o->capabilities |= HEX_CAP_PREPARED_TAIL;
    o->tail_frames = 99u;
    o->parameter_count = PARAM_COUNT;
    write_str(o->type_id, HEX_PACKAGE_ABI_MAX_TYPE_ID_BYTES, "hex.pkg.nopersist", &o->type_id_len);
    return HEX_ABI_OK;
}
static int32_t pd(uint32_t idx, HexAbiParameterDescriptor* o) {
    if (idx >= PARAM_COUNT) return HEX_ABI_INVALID_ARG;
    memset(o, 0, sizeof(*o));
    o->struct_size = (uint32_t)sizeof(*o); o->id = PARAM_COUNT - idx; o->min = 0.0f; o->max = 2.0f; o->default_value = 0.25f;
    if (PREPARE && o->id != 1) o->flags = HEX_PARAM_SETUP;
    write_str(o->name, HEX_PACKAGE_ABI_MAX_PARAM_NAME_BYTES, "level", &o->name_len);
    return HEX_ABI_OK;
}
static int32_t c(uint32_t sr, void** out) {
    (void)sr; NoPersist* st = (NoPersist*)calloc(1, sizeof(NoPersist));
    if (!st) return HEX_ABI_ALLOCATION_FAILED;
    st->level = 0.25f; *out = st; return HEX_ABI_OK;
}
int32_t hex_device_abi_v1_prepare(void *i, const float *values, uint32_t n, uint32_t *latency) {
    if (n != 3 || values[0] > 1.75f || values[1] != 0.25f) return HEX_ABI_INVALID_ARG;
    *latency = values[0] == 1.5f ? 1u : 0u;
    if (TIMED && values[0] != 1.0f) latency[1] = values[0] == 0.5f ? 100u : 23u;
    ((NoPersist*)i)->level = values[0] - values[1];
    return HEX_ABI_OK;
}
static void x(void* i) { free(i); }
static int32_t ss_noop(void* i, const uint8_t* b, uint32_t n) { (void)i; (void)b; (void)n; return HEX_ABI_OK; }
static int32_t gs_noop(const void* i, uint8_t* o, uint32_t cap, uint32_t* n) { (void)i; (void)o; (void)cap; *n = 0u; return HEX_ABI_OK; }
static int32_t p(void* i, const HexAbiProcessContext* ctx, const float* in_s, float* out_s, const HexAbiParamEvent* pe, const HexAbiNoteEvent* ne) {
    (void)in_s; NoPersist* st = (NoPersist*)i; uint32_t pi = 0u, ni = 0u;
    for (uint32_t f = 0u; f < ctx->frames; ++f) {
        while (pe && pi < ctx->param_event_count && pe[pi].sample_offset <= f) {
            if (PREPARE) {
                if (ctx->param_event_count != 1 || pe[pi].parameter_id != 1) return HEX_ABI_INVALID_ARG;
                st->level += pe[pi].value;
            } else if (pe[pi].parameter_id == PARAM_COUNT && ctx->param_event_count == PARAM_COUNT) st->level = pe[pi].value;
            ++pi;
        }
        while (ne && ni < ctx->note_event_count && ne[ni].sample_offset <= f) {
            if (ne[ni].kind == HEX_NOTE_EVENT_ON) st->active = 1u;
            else if (ne[ni].kind == HEX_NOTE_EVENT_OFF) st->active = 0u;
            ++ni;
        }
        float v = st->active ? st->level : 0.0f;
        out_s[2u*f] = v; out_s[2u*f + 1u] = v;
    }
    return HEX_ABI_OK;
}
int32_t hex_device_abi_v1_entry(uint32_t v, HexAbiVtableV1* vt) {
    if (v != HEX_PACKAGE_ABI_VERSION_V1 || vt->struct_size != sizeof(*vt)) return HEX_ABI_UNSUPPORTED_ABI;
    vt->abi_version = v; vt->describe = d; vt->parameter_descriptor = pd; vt->create = c; vt->destroy = x; vt->set_state = ss_noop; vt->get_state = gs_noop; vt->process = p; return HEX_ABI_OK;
}
"#;
    for (count, timed) in [(1, 0), (518, 0), (3, 0), (3, 1)] {
        // Descriptors arrive in reverse order. Only the last runtime slot
        // controls the output, and only if the whole bank arrived together.
        let setup = u8::from(count == 3);
        let source = format!(
            "#define PARAM_COUNT {count}u\n#define PREPARE {setup}\n#define TIMED {timed}\n{c_no_persist}"
        );
        let np_dylib = compile_inline_fixture(&tmp, &format!("nopersist{count}_{timed}"), &source);
        let np_def =
            InstalledPackageInstrument::load_on_control(&np_dylib, "hex.factory", [0x77; 32])
                .unwrap();
        let np_id = DeviceTypeId::new("hex.pkg.nopersist").unwrap();
        let defs: [&dyn NativeInstrumentDefinition; 1] = [&np_def];
        let reg = NativeInstrumentRegistry::new(&defs).unwrap();
        let default_state = reg.default_state(np_id).unwrap();
        let authored_state = reg
            .patch_parameter(
                &default_state,
                ParameterId::new(count).unwrap(),
                ParameterValue::Float(1.75),
            )
            .unwrap();
        let prepared = reg.prepare_instrument(&authored_state, &ctx).unwrap();
        let factory = prepared.prepare_mutable_runtime().unwrap().unwrap();
        assert_eq!(
            factory.max_release_tail_frames(),
            if timed == 1 { 23 } else { 99 }
        );
        if count == 3 {
            let lanes = factory.parameter_automation_descriptors();
            assert_eq!(lanes.len(), 1);
            assert_eq!(lanes[0].id.value(), 1);
            for &invalid in if timed == 1 {
                &[2., 1.5, 1., 0.5][..]
            } else {
                &[2., 1.5][..]
            } {
                let rejected = reg
                    .patch_parameter(
                        &default_state,
                        ParameterId::new(3).unwrap(),
                        ParameterValue::Float(invalid),
                    )
                    .unwrap();
                assert!(reg.prepare_instrument(&rejected, &ctx).is_err());
            }
        }
        let mut rt = factory.create_runtime();
        let mut buf = [[0.0f32; 2]; 8];
        rt.process_block(
            &[NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 60,
                velocity: 100,
            }],
            &mut buf,
            &EMPTY_DEVICE_RESOURCES,
        );
        assert!(
            (buf[0][0] - 1.75).abs() < 1e-6,
            "non-persistent instrument must receive initial authored base_values (1.75), got {}",
            buf[0][0]
        );
    }
}

#[test]
fn faulted_instrument_clears_occurrences_reports_quiescent_and_faults_on_reset_error() {
    let tmp = TempDir::new("faulted_inst");
    let c_fault = r#"
#include "hex_device_abi_v1.h"
#include <stdlib.h>
#include <string.h>
typedef struct FaultInst { uint32_t calls; uint8_t active; } FaultInst;
static int32_t d(HexAbiDescriptor* o) {
    memset(o, 0, sizeof(*o));
    o->struct_size = (uint32_t)sizeof(*o);
    o->magic = HEX_PACKAGE_ABI_MAGIC;
    o->abi_version = HEX_PACKAGE_ABI_VERSION_V1;
    o->device_kind = HEX_DEVICE_KIND_INSTRUMENT;
    o->state_version = 1u; o->ui_version = 1u; o->package_major = 1u;
    o->capabilities = HEX_CAP_INSTRUMENT | HEX_CAP_NOTE_EVENTS | HEX_CAP_ZERO_LATENCY;
    o->tail_frames = 32u;
    o->parameter_count = 0u;
    o->max_state_bytes = 0u;
    const char* s = "hex.pkg.faultinst";
    memcpy(o->type_id, s, strlen(s));
    o->type_id_len = (uint32_t)strlen(s);
    return HEX_ABI_OK;
}
static int32_t pd(uint32_t i, HexAbiParameterDescriptor* o) { (void)i; (void)o; return HEX_ABI_INVALID_ARG; }
static int32_t c(uint32_t sr, void** out) { (void)sr; *out = calloc(1, sizeof(FaultInst)); return *out ? HEX_ABI_OK : HEX_ABI_ALLOCATION_FAILED; }
static void x(void* i) { free(i); }
static int32_t ss(void* i, const uint8_t* b, uint32_t n) { (void)i; (void)b; (void)n; return HEX_ABI_OK; }
static int32_t gs(const void* i, uint8_t* o, uint32_t cap, uint32_t* n) { (void)i; (void)o; (void)cap; *n = 0u; return HEX_ABI_OK; }
static int32_t p(void* i, const HexAbiProcessContext* ctx, const float* in_s, float* out_s, const HexAbiParamEvent* pe, const HexAbiNoteEvent* ne) {
    (void)in_s; (void)pe;
    FaultInst* st = (FaultInst*)i;
    st->calls += 1u;
    if (st->calls >= 2u) { return HEX_ABI_INTERNAL_FAULT; }
    for (uint32_t ni = 0u; ni < ctx->note_event_count; ++ni) {
        if (ne && ne[ni].kind == HEX_NOTE_EVENT_ON) st->active = 1u;
    }
    float v = st->active ? 0.5f : 0.0f;
    for (uint32_t f = 0u; f < ctx->frames; ++f) { out_s[2u*f] = v; out_s[2u*f + 1u] = v; }
    return HEX_ABI_OK;
}
int32_t hex_device_abi_v1_entry(uint32_t v, HexAbiVtableV1* vt) {
    if (v != HEX_PACKAGE_ABI_VERSION_V1 || vt->struct_size != sizeof(*vt)) return HEX_ABI_UNSUPPORTED_ABI;
    vt->abi_version = v; vt->describe = d; vt->parameter_descriptor = pd; vt->create = c; vt->destroy = x; vt->set_state = ss; vt->get_state = gs; vt->process = p; return HEX_ABI_OK;
}
"#;
    let dylib = compile_inline_fixture(&tmp, "faultinst", c_fault);
    let def =
        InstalledPackageInstrument::load_on_control(&dylib, "hex.factory", [0x88; 32]).unwrap();
    let id = DeviceTypeId::new("hex.pkg.faultinst").unwrap();
    let defs: [&dyn NativeInstrumentDefinition; 1] = [&def];
    let reg = NativeInstrumentRegistry::new(&defs).unwrap();
    let state = reg.default_state(id).unwrap();
    let tuning = TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let factory = reg
        .prepare_instrument(&state, &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();

    // Case 1: Fault during active note clears active occurrences & reports quiescent,
    // and follow-up NoteOff still preflights cleanly and renders silence.
    let mut rt = factory.create_runtime();
    let on = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 60,
        velocity: 100,
    }];
    let mut b1 = [[0.0f32; 2]; 8];
    rt.preflight_events(&on, 8, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt.process_block(&on, &mut b1, &EMPTY_DEVICE_RESOURCES);
    assert!((b1[0][0] - 0.5).abs() < 1e-6);
    assert!(!rt.is_quiescent());

    let mut b2 = [[0.0f32; 2]; 8];
    rt.preflight_events(&[], 8, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt.process_block(&[], &mut b2, &EMPTY_DEVICE_RESOURCES);
    assert!(
        rt.is_quiescent(),
        "faulted instrument must report quiescent"
    );
    assert_eq!(b2, [[0.0f32; 2]; 8]);

    let off = [NativeInstrumentEvent::NoteOff {
        frame_offset: 0,
        occurrence_id: 1,
    }];
    rt.preflight_events(&off, 8, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    let mut b3 = [[0.0f32; 2]; 8];
    rt.process_block(&off, &mut b3, &EMPTY_DEVICE_RESOURCES);
    assert_eq!(b3, [[0.0f32; 2]; 8]);
    assert!(rt.is_quiescent());

    // Case 2: If reset()'s flush call faults, runtime remains faulted and silent.
    let mut rt2 = factory.create_runtime();
    let mut b4 = [[0.0f32; 2]; 8];
    rt2.preflight_events(&on, 8, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt2.process_block(&on, &mut b4, &EMPTY_DEVICE_RESOURCES);
    assert!((b4[0][0] - 0.5).abs() < 1e-6);
    rt2.reset(); // calls == 2 => returns HEX_ABI_INTERNAL_FAULT
    assert!(rt2.is_quiescent());
    let mut b5 = [[0.0f32; 2]; 8];
    rt2.preflight_events(&on, 8, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt2.process_block(&on, &mut b5, &EMPTY_DEVICE_RESOURCES);
    assert_eq!(b5, [[0.0f32; 2]; 8]);

    // Case 3 (M10): Once faulted, a subsequent reset() must NOT un-latch faulted.
    rt.reset();
    let mut b6 = [[0.0f32; 2]; 8];
    rt.preflight_events(&on, 8, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    rt.process_block(&on, &mut b6, &EMPTY_DEVICE_RESOURCES);
    assert_eq!(b6, [[0.0f32; 2]; 8]);
    assert!(rt.is_quiescent());
}

#[test]
fn instrument_accepts_96_semitone_bend_and_tracks_mid_chunk_note_off_tail() {
    use std::num::NonZeroU64;

    let tmp = TempDir::new("pkg_bend_tail");
    let exp_dylib = compile_fixture(&tmp, "expressive_sine", "expressive_sine_v1.c");
    let exp_def =
        InstalledPackageInstrument::load_on_control(&exp_dylib, "hex.factory", [0x44; 32]).unwrap();
    let instruments_slice: [&dyn NativeInstrumentDefinition; 1] = [&exp_def];
    let inst_reg = NativeInstrumentRegistry::new(&instruments_slice).unwrap();
    let exp_id = DeviceTypeId::new("hex.pkg.expressive_sine").unwrap();
    let tuning = TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let state = inst_reg.default_state(exp_id).unwrap();
    let prepared = inst_reg.prepare_instrument(&state, &ctx).unwrap();
    let factory = prepared.prepare_mutable_runtime().unwrap().unwrap();
    let max_tail = factory.max_release_tail_frames();
    let rt = factory.create_runtime();
    let occ = NonZeroU64::new(1).unwrap();

    // H4-pkg: +/-9600 cents accepted; +/-9601 rejected.
    let valid_bend = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 100,
        },
        NativeInstrumentEvent::NotePitchBend {
            frame_offset: 4,
            occurrence_id: occ,
            cents: 9_600,
        },
        NativeInstrumentEvent::NotePitchBend {
            frame_offset: 8,
            occurrence_id: occ,
            cents: -9_600,
        },
    ];
    rt.preflight_events(&valid_bend, 32, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    let invalid_bend = [
        NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 100,
        },
        NativeInstrumentEvent::NotePitchBend {
            frame_offset: 4,
            occurrence_id: occ,
            cents: 9_601,
        },
    ];
    assert!(
        rt.preflight_events(&invalid_bend, 32, &EMPTY_DEVICE_RESOURCES)
            .is_err()
    );

    // M9: Mid-chunk NoteOff must subtract only post-NoteOff frames from tail_frames_remaining.
    if max_tail > 0 {
        let mut rt_tail = factory.create_runtime();
        let chunk_len = (max_tail as usize).clamp(64, 256);
        let note_off_offset = chunk_len - 4;
        let on_off = [
            NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: 1,
                pitch: 60,
                velocity: 100,
            },
            NativeInstrumentEvent::NoteOff {
                frame_offset: note_off_offset,
                occurrence_id: 1,
            },
        ];
        rt_tail
            .preflight_events(&on_off, chunk_len, &EMPTY_DEVICE_RESOURCES)
            .unwrap();
        let mut buf = vec![[0.0f32; 2]; chunk_len];
        rt_tail.process_block(&on_off, &mut buf, &EMPTY_DEVICE_RESOURCES);
        if max_tail > 4 {
            assert!(
                !rt_tail.is_quiescent(),
                "mid-chunk NoteOff with only 4 trailing frames must keep tail active (max_tail={max_tail})"
            );
        }
    }
}

#[test]
fn dense_same_sample_midi_overflow_preserves_note_off_and_active_occurrences() {
    let tmp = TempDir::new("dense_midi_overflow");
    let dylib = compile_fixture(&tmp, "sine", "sine_v1.c");
    let def =
        InstalledPackageInstrument::load_on_control(&dylib, "hex.factory", [0x55; 32]).unwrap();
    let id = NativeDeviceMetadata::type_id(&def);
    let defs: [&dyn NativeInstrumentDefinition; 1] = [&def];
    let reg = NativeInstrumentRegistry::new(&defs).unwrap();
    let state = reg.default_state(id).unwrap();
    let tuning = TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let factory = reg
        .prepare_instrument(&state, &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    let mut rt = factory.create_runtime();

    // Start one active voice in block 1.
    let mut b1 = [[0.0f32; 2]; 16];
    let start = [NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 1,
        pitch: 60,
        velocity: 100,
    }];
    rt.process_block(&start, &mut b1, &EMPTY_DEVICE_RESOURCES);
    assert!(!rt.is_quiescent());

    // Block 2: > PACKAGE_ABI_MAX_NOTE_EVENTS events at sample_offset 0:
    // flood with CC events, followed by the NoteOff for occurrence 1 AND an overflow NoteOn.
    // The NoteOff must still be delivered (not starved by CC flood) and the overflow NoteOn
    // must NOT desync active_occurrences when dropped for capacity.
    let cap = PACKAGE_ABI_MAX_NOTE_EVENTS as usize;
    let mut burst = Vec::with_capacity(cap + 8);
    for i in 0..cap {
        burst.push(NativeInstrumentEvent::ControlChange {
            frame_offset: 0,
            cc: 1,
            value: (i % 128) as u8,
        });
    }
    burst.push(NativeInstrumentEvent::NoteOff {
        frame_offset: 0,
        occurrence_id: 1,
    });
    burst.push(NativeInstrumentEvent::NoteOn {
        frame_offset: 0,
        occurrence_id: 2,
        pitch: 64,
        velocity: 100,
    });
    let mut b2 = [[0.0f32; 2]; 16];
    rt.process_block(&burst, &mut b2, &EMPTY_DEVICE_RESOURCES);

    // Drain any release tail; if NoteOff was delivered AND overflow NoteOn did not pollute
    // active_occurrences, the runtime must reach quiescent cleanly.
    let mut drain = [[0.0f32; 2]; 256];
    for _ in 0..8 {
        rt.process_block(&[], &mut drain, &EMPTY_DEVICE_RESOURCES);
    }
    assert!(
        rt.is_quiescent(),
        "active voice NoteOff must not be starved and overflow NoteOn must not desync active_occurrences"
    );
}

#[test]
fn instrument_automation_evaluates_each_active_lane_once_per_sample() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingAutomation {
        ids: [ParameterId; 1],
        calls: AtomicUsize,
    }
    impl NativeParameterAutomation for CountingAutomation {
        fn parameter_ids(&self) -> &[ParameterId] {
            &self.ids
        }
        fn value_at(&self, parameter: ParameterId, sample_offset: usize) -> Option<ParameterValue> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            if parameter == self.ids[0] {
                Some(ParameterValue::Float(if sample_offset < 16 {
                    0.25
                } else {
                    0.75
                }))
            } else {
                None
            }
        }
    }

    let tmp = TempDir::new("inst_single_pass_auto");
    let dylib = compile_fixture(&tmp, "sine", "sine_v1.c");
    let def =
        InstalledPackageInstrument::load_on_control(&dylib, "hex.factory", [0x66; 32]).unwrap();
    let id = NativeDeviceMetadata::type_id(&def);
    let defs: [&dyn NativeInstrumentDefinition; 1] = [&def];
    let reg = NativeInstrumentRegistry::new(&defs).unwrap();
    let state = reg.default_state(id).unwrap();
    let tuning = TuningTable::default();
    let ctx = DevicePreparationContext {
        sample_rate: 48_000,
        tuning: &tuning,
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let factory = reg
        .prepare_instrument(&state, &ctx)
        .unwrap()
        .prepare_mutable_runtime()
        .unwrap()
        .unwrap();
    let mut rt = factory.create_runtime();
    let param_rt = rt.parameter_automation().expect("supports param events");
    let first_param = param_rt.descriptors()[0].id;
    let frames_len = 32usize;

    let auto = CountingAutomation {
        ids: [first_param],
        calls: AtomicUsize::new(0),
    };
    param_rt
        .preflight(&[], frames_len, None, &[], &auto, &EMPTY_DEVICE_RESOURCES)
        .unwrap();
    assert_eq!(
        auto.calls.swap(0, Ordering::Relaxed),
        frames_len,
        "preflight must evaluate each active lane once per sample"
    );

    let mut out = [[0.0f32; 2]; 32];
    param_rt.process(&[], &mut out, None, &[], &auto, &EMPTY_DEVICE_RESOURCES);
    assert_eq!(
        auto.calls.load(Ordering::Relaxed),
        frames_len,
        "process must evaluate each active lane once per sample (not twice across all params)"
    );
}

#[test]
fn borrowed_resource_instrument_reset_defers_flush_and_does_not_fault() {
    use hex_lattice::{
        DeviceResourceIdentity, DeviceResourcePcm, DeviceResourceView, DeviceResources,
    };
    use hex_lattice_contract::{DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot};

    struct OneMonoResource<'a>(&'a [f32], u8);
    impl DeviceResources for OneMonoResource<'_> {
        fn len(&self) -> usize {
            1
        }
        fn get(&self, index: usize) -> Option<DeviceResourceView<'_>> {
            (index == 0).then(|| DeviceResourceView {
                slot: DeviceAssetSlot::new(1).unwrap(),
                identity: DeviceResourceIdentity {
                    asset: DeviceAssetKey::new(1).unwrap(),
                    content: [self.1; 32],
                    derivation: [2; 32],
                    derivation_version: 1,
                },
                sample_rate: 48_000,
                pcm: DeviceResourcePcm::Mono(self.0),
            })
        }
    }

    let tmp = TempDir::new("borrowed_res_reset");
    let c_src = r#"
#include "hex_device_abi_v1.h"
#include <stdlib.h>
#include <string.h>
typedef struct ResResetInst { uint8_t active, ready; } ResResetInst;
static int32_t d(HexAbiDescriptor* o) {
    memset(o, 0, sizeof(*o));
    o->struct_size = (uint32_t)sizeof(*o);
    o->magic = HEX_PACKAGE_ABI_MAGIC;
    o->abi_version = HEX_PACKAGE_ABI_VERSION_V1;
    o->device_kind = HEX_DEVICE_KIND_INSTRUMENT;
    o->state_version = 1u; o->ui_version = 1u; o->package_major = 1u;
    o->capabilities = HEX_CAP_INSTRUMENT | HEX_CAP_NOTE_EVENTS | HEX_CAP_PARAMETER_EVENTS | HEX_CAP_ZERO_LATENCY | HEX_CAP_BORROWED_RESOURCES;
#ifdef PREPARE
    o->capabilities |= HEX_CAP_RESOURCE_PREPARE;
#endif
    o->tail_frames = 16u;
    o->parameter_count = 1u;
    o->max_state_bytes = 0u;
    const char* s = "hex.pkg.resreset";
    memcpy(o->type_id, s, strlen(s));
    o->type_id_len = (uint32_t)strlen(s);
    return HEX_ABI_OK;
}
static int32_t pd(uint32_t i, HexAbiParameterDescriptor* o) {
    if (i != 0u) return HEX_ABI_INVALID_ARG;
    memset(o, 0, sizeof(*o));
    o->struct_size = (uint32_t)sizeof(*o);
    o->id = 1u;
    const char* lbl = "gain";
    memcpy(o->name, lbl, strlen(lbl));
    o->name_len = (uint32_t)strlen(lbl);
    o->min = 0.0f; o->max = 1.0f; o->default_value = 1.0f;
    return HEX_ABI_OK;
}
static int32_t c(uint32_t sr, void** out) { (void)sr; *out = calloc(1, sizeof(ResResetInst)); return *out ? HEX_ABI_OK : HEX_ABI_ALLOCATION_FAILED; }
static void x(void* i) { free(i); }
static int32_t ss(void* i, const uint8_t* b, uint32_t n) { (void)i; (void)b; (void)n; return HEX_ABI_OK; }
static int32_t gs(const void* i, uint8_t* o, uint32_t cap, uint32_t* n) { (void)i; (void)o; (void)cap; *n = 0u; return HEX_ABI_OK; }
static int32_t p_no_res(void* i, const HexAbiProcessContext* ctx, const float* in_s, float* out_s, const HexAbiParamEvent* pe, const HexAbiNoteEvent* ne) {
    (void)i; (void)ctx; (void)in_s; (void)out_s; (void)pe; (void)ne;
    return HEX_ABI_INVALID_ARG;
}
static int32_t p_res(void* i, const HexAbiProcessContext* ctx, const float* in_s, float* out_s, const HexAbiParamEvent* pe, const HexAbiNoteEvent* ne, const HexAbiResourceView* res, uint32_t res_count) {
    (void)in_s; (void)pe;
    if (res_count == 0u || !res || !res[0].samples || res[0].meta.frame_count == 0u) return HEX_ABI_INVALID_ARG;
    ResResetInst* st = (ResResetInst*)i;
#ifdef PREPARE
    if (ctx->flags == HEX_PROCESS_PREPARE_RESOURCES) {
        if (st->ready || res[0].samples[0] < 0.f) return HEX_ABI_INVALID_ARG;
        st->ready = 1u;
        return HEX_ABI_OK;
    }
    if (!st->ready) return HEX_ABI_INVALID_ARG;
#endif
    for (uint32_t ni = 0u; ni < ctx->note_event_count; ++ni) {
        if (ne[ni].kind == HEX_NOTE_EVENT_ON) st->active = 1u;
        else if (ne[ni].kind == HEX_NOTE_EVENT_OFF || ne[ni].kind == HEX_NOTE_EVENT_ALL_NOTES_OFF) st->active = 0u;
    }
    float v = st->active ? res[0].samples[0] : 0.0f;
    for (uint32_t f = 0u; f < ctx->frames; ++f) { out_s[2u*f] = v; out_s[2u*f + 1u] = v; }
    return HEX_ABI_OK;
}
int32_t hex_device_abi_v1_entry(uint32_t v, HexAbiVtableV1* vt) {
    if (v != HEX_PACKAGE_ABI_VERSION_V1 || vt->struct_size != sizeof(*vt)) return HEX_ABI_UNSUPPORTED_ABI;
    vt->abi_version = v; vt->describe = d; vt->parameter_descriptor = pd; vt->create = c; vt->destroy = x; vt->set_state = ss; vt->get_state = gs; vt->process = p_no_res; return HEX_ABI_OK;
}
int32_t hex_device_abi_v1_resources_entry(uint32_t v, HexAbiResourceVtableV1* vt) {
    if (v != HEX_PACKAGE_ABI_VERSION_V1 || vt->struct_size != sizeof(*vt)) return HEX_ABI_UNSUPPORTED_ABI;
    vt->abi_version = v; vt->process_with_resources = p_res; return HEX_ABI_OK;
}
"#;
    for (name, prefix) in [("legacy", ""), ("prepared", "#define PREPARE\n")] {
        let dylib = compile_inline_fixture(&tmp, name, &format!("{prefix}{c_src}"));
        let def =
            InstalledPackageInstrument::load_on_control(&dylib, "hex.factory", [0x99; 32]).unwrap();
        let id = DeviceTypeId::new("hex.pkg.resreset").unwrap();
        let defs: [&dyn NativeInstrumentDefinition; 1] = [&def];
        let reg = NativeInstrumentRegistry::new(&defs).unwrap();
        let state = reg
            .default_state(id)
            .unwrap()
            .with_asset_references(vec![DeviceAssetReference {
                slot: DeviceAssetSlot::new(1).unwrap(),
                asset: DeviceAssetKey::new(1).unwrap(),
            }])
            .unwrap();
        let sample_pcm = [0.5_f32; 8];
        let resources = OneMonoResource(&sample_pcm, 1);
        let tuning = TuningTable::default();
        let ctx = DevicePreparationContext {
            sample_rate: 48_000,
            tuning: &tuning,
            resources: &resources,
        };
        let factory = reg
            .prepare_instrument(&state, &ctx)
            .unwrap()
            .prepare_mutable_runtime()
            .unwrap()
            .unwrap();
        let replacement = OneMonoResource(&[0.75; 8], 2);
        let mut rt = if prefix.is_empty() {
            factory.create_runtime()
        } else {
            let leases = def.active_module_leases();
            let rejected = OneMonoResource(&[-0.5; 8], 3);
            assert!(matches!(
                reg.prepare_instrument(
                    &state,
                    &DevicePreparationContext {
                        resources: &rejected,
                        ..ctx
                    }
                ),
                Err(DeviceContractError::AssetResourcesUnavailable)
            ));
            for stale in [
                &EMPTY_DEVICE_RESOURCES as &dyn DeviceResources,
                &replacement,
            ] {
                assert!(matches!(
                    factory.create_runtime_with_resources(stale),
                    Err(NativeInstrumentRuntimeError::ResourceUnavailable)
                ));
            }
            assert_eq!(def.active_module_leases(), leases);
            let mut rt = factory.create_runtime_with_resources(&resources).unwrap();
            assert_eq!(
                rt.preflight_events(&[], 4, &replacement),
                Err(NativeInstrumentRuntimeError::ResourceUnavailable)
            );
            let mut untouched = [[0.25; 2]; 4];
            rt.process_block(&[], &mut untouched, &replacement);
            assert_eq!(untouched, [[0.25; 2]; 4]);
            rt
        };

        // Trigger note on with real borrowed resource -> renders 0.5.
        let note_on = [NativeInstrumentEvent::NoteOn {
            frame_offset: 0,
            occurrence_id: 1,
            pitch: 60,
            velocity: 100,
        }];
        let mut out = [[0.0_f32; 2]; 4];
        rt.process_block(&note_on, &mut out, &resources);
        assert_eq!(out[0], [0.5, 0.5]);

        // Reset has no resources parameter: must NOT call resource-less process or fault!
        rt.reset();
        assert!(rt.is_quiescent());

        // Next block with resources receives the deferred note-off -> silent, not faulted.
        let mut after_reset = [[0.0_f32; 2]; 4];
        rt.process_block(&[], &mut after_reset, &resources);
        assert_eq!(after_reset[0], [0.0, 0.0]);

        // Control-side parameter edit on a borrowed-resource package without
        // CAP_STATE_PERSISTENCE must succeed without invoking resource-less process().
        let patched = def
            .patch_parameter(
                &state,
                ParameterId::from_static(1),
                ParameterValue::Float(0.25),
            )
            .expect(
                "patch_parameter must skip resource-less process when CAP_STATE_PERSISTENCE == 0",
            );
        assert_eq!(
            def.read_parameter(&patched, ParameterId::from_static(1))
                .unwrap(),
            ParameterValue::Float(0.25)
        );

        // Subsequent note-on still works (proves instance was NOT permanently bricked by reset).
        let mut retriggered = [[0.0_f32; 2]; 4];
        rt.process_block(&note_on, &mut retriggered, &resources);
        assert_eq!(retriggered[0], [0.5, 0.5]);

        // After deferred reset, preflight must reject a full 64-event sample-0 batch
        // rather than silently dropping the 64th event behind the deferred reset note-off.
        rt.reset();
        let full_batch: Vec<_> = (0..PACKAGE_ABI_MAX_NOTE_EVENTS)
            .map(|idx| NativeInstrumentEvent::NoteOn {
                frame_offset: 0,
                occurrence_id: (idx + 100) as u64,
                pitch: 60,
                velocity: 100,
            })
            .collect();
        assert_eq!(
            rt.preflight_events(&full_batch, 4, &resources),
            Err(NativeInstrumentRuntimeError::EventCapacityExceeded)
        );
    }
}

#[test]
fn sidechain_negotiation_refuses_unmatched_keys_before_invoking_native_code() {
    let tmp = TempDir::new("key-validation");
    for (file, keyed) in [("soft_clip_v1.c", false), ("sidechain_v1.c", true)] {
        let path = compile_fixture(&tmp, file, file);
        let module = PackageModule::load(&path).unwrap();
        let mut instance = module.create_instance(48000).unwrap();
        let main = [[0.5; 2]; 2];
        let mut out = [[0.; 2]; 2];
        instance.process(&main, &mut out, &[], &[]).unwrap();
        assert!((out[0][0] - 1f32.tanh()).abs() < 1e-6);
        for (key, error) in [
            (&main[..1], AbiStatus::InvalidFrames),
            (&[[f32::NAN; 2]; 2][..], AbiStatus::InvalidArg),
        ] {
            out.fill([1.; 2]);
            assert_eq!(
                instance.process_with_sidechain(&main, key, &mut out, &[], None),
                Err(if keyed {
                    error
                } else {
                    AbiStatus::UnsupportedAbi
                })
            );
            assert_eq!(out, [[0.; 2]; 2]);
        }
    }
}

#[test]
fn effect_meter_requires_the_negotiated_symbol_and_discards_invalid_output() {
    let tmp = TempDir::new("meter");
    let mut source = String::from("#define HEX_EXAMPLE_PAD 1\n");
    source.push_str(
        &include_str!("../../../third_party/hex-device-abi-qual/fixtures/soft_clip_v1.c").replace(
            "HEX_CAP_PROCESS_HISTORY;",
            "HEX_CAP_PROCESS_HISTORY | HEX_CAP_FINISH_BLOCK | HEX_CAP_DYNAMICS_METER;",
        ),
    );
    source.push_str("\nvoid hex_device_abi_v1_finish_block(void *instance, uint32_t commit) { (void)instance; (void)commit; }\n");
    let missing = compile_inline_fixture(&tmp, "missing_meter", &source);
    assert!(matches!(
        PackageModule::load(&missing),
        Err(AbiStatus::UnsupportedAbi)
    ));
    source.push_str(
        r#"
uint32_t hex_device_abi_v1_take_dynamics_meter(void *instance, HexAbiDynamicsMeter *out) {
    (void)instance;
    out->post_input_peak = NAN;
    return 1;
}
"#,
    );
    let invalid = compile_inline_fixture(&tmp, "invalid_meter", &source);
    let module = PackageModule::load(&invalid).unwrap();
    let mut instance = module.create_instance(48000).unwrap();
    assert_eq!(instance.take_dynamics_meter(), None);
    assert_eq!(instance.can_audition(0, 0), None);

    let mut source = source.replace(
        "HEX_CAP_DYNAMICS_METER;",
        "HEX_CAP_DYNAMICS_METER | HEX_CAP_AUDITION;",
    );
    let missing = compile_inline_fixture(&tmp, "missing_audition", &source);
    assert!(matches!(
        PackageModule::load(&missing),
        Err(AbiStatus::UnsupportedAbi)
    ));
    source.push_str(
        r#"
uint64_t hex_device_abi_v1_audition(void *instance, uint32_t op, uint32_t index, uint8_t lane) {
    (void)instance; (void)op; (void)index; (void)lane;
    return UINT64_MAX;
}
"#,
    );
    let invalid = compile_inline_fixture(&tmp, "invalid_audition", &source);
    let module = PackageModule::load(&invalid).unwrap();
    let instance = module.create_instance(48000).unwrap();
    assert_eq!(instance.can_audition(0, 0), Some(false));
    assert_eq!(instance.requested_audition(), None);
}

#[test]
fn configured_effect_refuses_excessive_or_inconsistent_latency_before_rendering() {
    let tmp = TempDir::new("configured");
    let mut source = include_str!("../../../third_party/hex-device-abi-qual/fixtures/utility_v1.c")
        .replace(
            "HEX_CAP_ZERO_LATENCY | HEX_CAP_STATE_PERSISTENCE",
            "HEX_CAP_EFFECT_PREPARE",
        );
    source.push_str(r#"
int32_t hex_device_abi_v1_prepare(void* instance, const float* values, uint32_t count, uint32_t* latency) {
    static uint32_t sequence;
    if (!instance || !values || count != 5 || !latency) return HEX_ABI_INVALID_ARG;
    *latency = values[0] > 1 ? 4097 : ++sequence;
    return HEX_ABI_OK;
}
"#);
    let lib = compile_inline_fixture(&tmp, "configured", &source);
    let definition =
        InstalledPackageEffect::load_on_control(&lib, "hex.factory", [0x34; 32]).unwrap();
    let ctx = DevicePreparationContext {
        sample_rate: 48000,
        tuning: &TuningTable::default(),
        resources: &EMPTY_DEVICE_RESOURCES,
    };
    let default = definition.default_state().unwrap();
    let excessive = definition
        .patch_parameter(
            &default,
            ParameterId::from_static(1),
            ParameterValue::Float(2.),
        )
        .unwrap();
    assert!(matches!(
        definition.prepare_runtime_factory(&excessive, &ctx),
        Err(DeviceContractError::UnsupportedProcessingClass)
    ));
    let Some(PreparedProcessorFactory::Owned(factory)) =
        definition.prepare_runtime_factory(&default, &ctx).unwrap()
    else {
        panic!()
    };
    assert_eq!(factory.algorithmic_latency_frames(), Some(1));
    assert!(matches!(
        factory.create_runtime(),
        Err(DeviceContractError::InvalidDescriptor)
    ));
}

fn midi_limits() -> hex_lattice::midi_processor::NativeMidiProcessorLimits {
    hex_lattice::midi_processor::NativeMidiProcessorLimits {
        max_pair_bytes: 256 * 1024,
        max_input_events_per_block: 259,
        max_output_events_per_block: 259,
        max_active_occurrences: 64,
        max_work_units_per_block: 1036,
    }
}

#[test]
fn midi_module_preserves_identity_automation_and_transactional_release() {
    use hex_lattice::midi_processor::{
        NativeMidiProcessorRegistry, NativeMidiProcessorRuntimePair,
    };
    use hex_lattice_contract::package_abi::DEVICE_KIND_MIDI_PROCESSOR;
    let tmp = TempDir::new("midi");
    let path = compile_fixture(&tmp, "velocity", "midi_velocity_v1.c");
    let bank = InstalledPackageRuntimeBank::load_on_control(&[InstalledPackageLoadEntry {
        dylib_path: path.clone(),
        publisher_id: "test".into(),
        package_sha256: [7; 32],
        device_kind: DEVICE_KIND_MIDI_PROCESSOR,
    }])
    .unwrap();
    let defs = bank.midi_refs();
    let registry = NativeMidiProcessorRegistry::new(&defs).unwrap();
    let device = &bank.midi_processors()[0];
    let id = ParameterId::new(1).unwrap();
    let initial = registry
        .default_state(NativeDeviceMetadata::type_id(device))
        .unwrap();
    let edited = registry
        .patch_parameter(&initial, id, ParameterValue::Float(0.5))
        .unwrap();
    assert_eq!(registry.migrate_state(&edited).unwrap(), edited);
    let other = InstalledPackageMidiProcessor::load_on_control(&path, "test", [8; 32]).unwrap();
    assert!(other.migrate_state(&edited).is_err());
    let factory = registry.prepare_midi_processor(&edited, 48000).unwrap();
    let mut pair = NativeMidiProcessorRuntimePair::new(factory.as_ref(), midi_limits()).unwrap();
    struct Lane(ParameterId);
    impl NativeParameterAutomation for Lane {
        fn parameter_ids(&self) -> &[ParameterId] {
            std::slice::from_ref(&self.0)
        }
        fn value_at(&self, id: ParameterId, offset: usize) -> Option<ParameterValue> {
            (id == self.0 && offset == 11).then_some(ParameterValue::Float(1.5))
        }
    }
    let note = |frame_offset, occurrence_id, velocity| NativeInstrumentEvent::NoteOn {
        frame_offset,
        occurrence_id,
        pitch: 61,
        velocity,
    };
    let off = |occurrence_id| NativeInstrumentEvent::NoteOff {
        frame_offset: 5,
        occurrence_id,
    };
    let input = [note(3, 1, 80), note(11, u64::MAX, 80)];
    let mut out = [off(1); 2];
    pair.begin_block();
    assert!(pair.process_block(&input, 16, &mut out[..1], None).is_err());
    assert_eq!(pair.speculative_active_occurrences(), 0);
    assert_eq!(
        pair.process_block_with_automation(&input, 16, &mut out, None, Some(&Lane(id))),
        Ok(2)
    );
    assert_eq!(out, [note(3, 1, 40), note(11, u64::MAX, 120)]);
    pair.commit_block();
    pair.begin_block();
    assert_eq!(pair.process_block(&[off(1)], 16, &mut out, None), Ok(1));
    pair.rollback_block();
    assert_eq!(pair.committed_active_occurrences(), 2);
    pair.begin_block();
    assert_eq!(pair.flush_active_note_offs(5, 16, &mut out), Ok(2));
    assert_eq!(out, [off(1), off(u64::MAX)]);
    pair.commit_block();
    assert!(pair.committed_is_quiescent());
    pair.begin_block();
    pair.process_block(&input, 16, &mut out, None).unwrap();
    pair.commit_block();
    pair.reset();
    assert!(pair.committed_is_quiescent());
}

#[test]
fn malformed_midi_declarations_and_outputs_never_commit() {
    use hex_lattice::midi_processor::{NativeMidiProcessorError, NativeMidiProcessorRuntimePair};
    let tmp = TempDir::new("bad-midi");
    let source =
        include_str!("../../../third_party/hex-device-abi-qual/fixtures/midi_velocity_v1.c")
            .replace(
                "reply->max_active = VOICES;",
                "reply->max_active = v->scale == 0 ? 0 : VOICES;",
            )
            .replace("out[i] = e;", "out[i] = (HexAbiMidiEvent){0};");
    let path = compile_inline_fixture(&tmp, "bad", &source);
    let device = InstalledPackageMidiProcessor::load_on_control(&path, "test", [7; 32]).unwrap();
    let initial = device.default_state().unwrap();
    let bad = device
        .patch_parameter(
            &initial,
            ParameterId::new(1).unwrap(),
            ParameterValue::Float(0.),
        )
        .unwrap();
    assert!(matches!(
        device.prepare_midi_processor(&bad, 48000),
        Err(DeviceContractError::InvalidDescriptor)
    ));
    let factory = device.prepare_midi_processor(&initial, 48000).unwrap();
    let mut pair = NativeMidiProcessorRuntimePair::new(factory.as_ref(), midi_limits()).unwrap();
    let input = [NativeInstrumentEvent::NoteOn {
        frame_offset: 3,
        occurrence_id: 1,
        pitch: 60,
        velocity: 80,
    }];
    let mut output = input;
    pair.begin_block();
    assert_eq!(
        pair.process_block(&input, 16, &mut output, None),
        Err(NativeMidiProcessorError::InvalidOutputEventBatch)
    );
    assert!(pair.speculative_is_quiescent());
    pair.rollback_block();
    assert!(pair.committed_is_quiescent());
}
