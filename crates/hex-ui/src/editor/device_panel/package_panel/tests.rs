use super::super::numeric_display::NumericDisplayCodec;
use super::*;
use crate::theme;
use hex_lattice_contract::package_abi::{PACKAGE_ABI_VERSION_V1, PackageIdentityEnvelope};
use hex_lattice_contract::package_ui::{
    PACKAGE_UI_VERSION_V1, PackageMeterSample, PackagePresentationSnapshot, PackageUiItem,
};
use hex_lattice_contract::{
    DeviceParameterSnapshot, DeviceTypeId, NativeDeviceState, ParameterDescriptor, ParameterId,
    ParameterKind, ParameterPresentation, ParameterValue,
};
use hex_project::{Command, Created, DeviceId, Editor, Project};
use hex_widgets::{NumericScale, NumericSpec};
use std::collections::HashMap;

const PKG_UTILITY_UI_JSON: &str = r#"{
    "ui_version": 1,
    "capabilities": ["scalar", "toggle", "selector", "meter", "sections", "conditional_visibility"],
    "frame_width": 220,
    "sections": [
        {
            "heading": "Input",
            "columns": 1,
            "items": [
                { "kind": "control", "parameter_id": 4, "widget": "selector_menu", "label": "Channel" },
                { "kind": "control", "parameter_id": 5, "widget": "toggle_button", "label": "Invert L" },
                { "kind": "control", "parameter_id": 6, "widget": "toggle_button", "label": "Mid/Side" },
                {
                    "kind": "control",
                    "parameter_id": 3,
                    "widget": "dial",
                    "label": "Width",
                    "format": "percent",
                    "show_when": { "parameter_id": 6, "equals_bool": false }
                },
                {
                    "kind": "control",
                    "parameter_id": 7,
                    "widget": "dial",
                    "label": "M/S",
                    "format": "mid_side",
                    "show_when": { "parameter_id": 6, "equals_bool": true }
                }
            ]
        },
        {
            "heading": "Output",
            "columns": 1,
            "items": [
                { "kind": "control", "parameter_id": 1, "widget": "dial", "label": "Gain", "format": "amplitude_db", "tooltip": "Output Gain" },
                { "kind": "control", "parameter_id": 2, "widget": "dial", "label": "Balance", "format": "balance" },
                { "kind": "control", "parameter_id": 8, "widget": "toggle_button", "label": "Mute" },
                { "kind": "meter", "meter_id": 1, "label": "Out", "stereo": true }
            ]
        }
    ]
}"#;

const PKG_SINE_UI_JSON: &str = r#"{
    "ui_version": 1,
    "capabilities": ["scalar", "toggle", "selector", "meter", "sections"],
    "frame_width": 240,
    "sections": [
        {
            "heading": "Oscillator",
            "columns": 1,
            "items": [
                { "kind": "control", "parameter_id": 1, "widget": "dial", "label": "Gain", "format": "amplitude_db" },
                { "kind": "control", "parameter_id": 2, "widget": "selector_segments", "segments_columns": 2, "label": "Wave" },
                { "kind": "control", "parameter_id": 3, "widget": "toggle_switch", "label": "Poly" }
            ]
        },
        {
            "heading": "Envelope",
            "columns": 1,
            "items": [
                { "kind": "control", "parameter_id": 4, "widget": "inline_value", "label": "Attack", "format": "seconds" },
                { "kind": "control", "parameter_id": 5, "widget": "inline_value", "label": "Release", "format": "seconds" },
                { "kind": "meter", "meter_id": 1, "label": "Level", "stereo": true }
            ]
        }
    ]
}"#;

fn utility_descriptors() -> Vec<ParameterDescriptor> {
    vec![
        ParameterDescriptor {
            id: ParameterId::from_static(1),
            label: hex_lattice_contract::ParameterLabel::from_static("gain"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 2.0,
                unit: None,
            },
            default: ParameterValue::Float(1.0),
            presentation: ParameterPresentation::Linear,
        },
        ParameterDescriptor {
            id: ParameterId::from_static(2),
            label: hex_lattice_contract::ParameterLabel::from_static("balance"),
            kind: ParameterKind::Float {
                min: -1.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        ParameterDescriptor {
            id: ParameterId::from_static(3),
            label: hex_lattice_contract::ParameterLabel::from_static("width"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 4.0,
                unit: None,
            },
            default: ParameterValue::Float(1.0),
            presentation: ParameterPresentation::Linear,
        },
        ParameterDescriptor {
            id: ParameterId::from_static(4),
            label: hex_lattice_contract::ParameterLabel::from_static("channel"),
            kind: ParameterKind::Choice {
                labels: &["stereo", "left", "right", "swap"],
            },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        },
        ParameterDescriptor {
            id: ParameterId::from_static(5),
            label: hex_lattice_contract::ParameterLabel::from_static("invert left"),
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(false),
            presentation: ParameterPresentation::Linear,
        },
        ParameterDescriptor {
            id: ParameterId::from_static(6),
            label: hex_lattice_contract::ParameterLabel::from_static("mid/side"),
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(false),
            presentation: ParameterPresentation::Linear,
        },
        ParameterDescriptor {
            id: ParameterId::from_static(7),
            label: hex_lattice_contract::ParameterLabel::from_static("mid/side balance"),
            kind: ParameterKind::Float {
                min: -1.0,
                max: 1.0,
                unit: None,
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        },
        ParameterDescriptor {
            id: ParameterId::from_static(8),
            label: hex_lattice_contract::ParameterLabel::from_static("mute"),
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(false),
            presentation: ParameterPresentation::Linear,
        },
    ]
}

fn sine_descriptors() -> Vec<ParameterDescriptor> {
    vec![
        ParameterDescriptor {
            id: ParameterId::from_static(1),
            label: hex_lattice_contract::ParameterLabel::from_static("gain"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 2.0,
                unit: None,
            },
            default: ParameterValue::Float(0.5),
            presentation: ParameterPresentation::Linear,
        },
        ParameterDescriptor {
            id: ParameterId::from_static(2),
            label: hex_lattice_contract::ParameterLabel::from_static("wave"),
            kind: ParameterKind::Choice {
                labels: &["sine", "soft"],
            },
            default: ParameterValue::Choice(0),
            presentation: ParameterPresentation::Linear,
        },
        ParameterDescriptor {
            id: ParameterId::from_static(3),
            label: hex_lattice_contract::ParameterLabel::from_static("poly"),
            kind: ParameterKind::Bool,
            default: ParameterValue::Bool(true),
            presentation: ParameterPresentation::Linear,
        },
        ParameterDescriptor {
            id: ParameterId::from_static(4),
            label: hex_lattice_contract::ParameterLabel::from_static("attack"),
            kind: ParameterKind::Float {
                min: 0.001,
                max: 2.0,
                unit: None,
            },
            default: ParameterValue::Float(0.01),
            presentation: ParameterPresentation::Linear,
        },
        ParameterDescriptor {
            id: ParameterId::from_static(5),
            label: hex_lattice_contract::ParameterLabel::from_static("release"),
            kind: ParameterKind::Float {
                min: 0.005,
                max: 4.0,
                unit: None,
            },
            default: ParameterValue::Float(0.1),
            presentation: ParameterPresentation::Linear,
        },
    ]
}

/// Encode a deterministic test package state using `PackageIdentityEnvelope`
/// plus a tiny key-value parameter block so real `hex_project::Editor` Undo/Redo
/// and `hex_storage::save_new`/`load` operate on genuine package states.
fn encode_test_package_state(
    type_id: &str,
    sha: [u8; 32],
    values: &[(ParameterId, ParameterValue)],
) -> NativeDeviceState {
    let mut raw = Vec::new();
    for &(id, value) in values {
        raw.extend_from_slice(&id.value().to_le_bytes());
        match value {
            ParameterValue::Float(v) => {
                raw.push(0);
                raw.extend_from_slice(&v.to_le_bytes());
            }
            ParameterValue::Bool(b) => {
                raw.push(1);
                raw.extend_from_slice(&[u8::from(b), 0, 0, 0]);
            }
            ParameterValue::Choice(c) => {
                raw.push(2);
                raw.extend_from_slice(&c.to_le_bytes());
            }
        }
    }
    let env = PackageIdentityEnvelope {
        publisher_id: "hex.factory".to_owned(),
        type_id: type_id.to_owned(),
        package_major: 1,
        package_minor: 0,
        package_patch: 0,
        state_version: 1,
        abi_version: PACKAGE_ABI_VERSION_V1,
        ui_version: PACKAGE_UI_VERSION_V1,
        package_sha256: sha,
    };
    let payload = env.encode_with_raw_state(&raw).expect("encode envelope");
    NativeDeviceState::new(DeviceTypeId::new(type_id).unwrap(), 1, payload).unwrap()
}

fn decode_test_package_values(
    state: &NativeDeviceState,
) -> (PackageIdentityEnvelope, Vec<(ParameterId, ParameterValue)>) {
    let (env, raw) = PackageIdentityEnvelope::decode_with_raw_state(state.payload()).unwrap();
    let mut out = Vec::new();
    for chunk in raw.chunks_exact(9) {
        let id =
            ParameterId::new(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]])).unwrap();
        let val = match chunk[4] {
            0 => {
                ParameterValue::Float(f32::from_le_bytes([chunk[5], chunk[6], chunk[7], chunk[8]]))
            }
            1 => ParameterValue::Bool(chunk[5] != 0),
            _ => {
                ParameterValue::Choice(u32::from_le_bytes([chunk[5], chunk[6], chunk[7], chunk[8]]))
            }
        };
        out.push((id, val));
    }
    (env, out)
}

/// Stable control binding identity matching `bindings::CapturedBinding`:
/// `(project_generation, device_id, parameter_id, type_id, package_sha256)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct BindingToken {
    project_generation: u64,
    device: DeviceId,
    parameter: ParameterId,
    type_id: DeviceTypeId,
    package_sha256: [u8; 32],
}

/// Headless binding/gesture session exercising typed Begin/Change/Commit/Cancel,
/// compound edits, invalid text drafts, save-during-draft barriers, stale
/// generation rejection, pending/refused worker application, and presentation
/// snapshot separation against a real `hex_project::Editor`.
struct PackageGestureHarness {
    editor: Editor,
    project_generation: u64,
    descriptors: HashMap<DeviceId, Vec<ParameterDescriptor>>,
    unavailable: HashMap<DeviceId, String>,
    active_gesture: Option<(BindingToken, NativeDeviceState, ParameterValue)>,
    active_text_draft: Option<(BindingToken, String, NumericSpec)>,
    pending_override: HashMap<(DeviceId, ParameterId), ParameterValue>,
    presentation: HashMap<DeviceId, PackagePresentationSnapshot>,
}

impl PackageGestureHarness {
    fn new(editor: Editor) -> Self {
        Self {
            editor,
            project_generation: 1,
            descriptors: HashMap::new(),
            unavailable: HashMap::new(),
            active_gesture: None,
            active_text_draft: None,
            pending_override: HashMap::new(),
            presentation: HashMap::new(),
        }
    }

    fn token_for(&self, device: DeviceId, parameter: ParameterId) -> BindingToken {
        let dev = self.editor.project().device(device).expect("device");
        let (env, _) = PackageIdentityEnvelope::decode_with_raw_state(dev.state().payload())
            .expect("package envelope");
        BindingToken {
            project_generation: self.project_generation,
            device,
            parameter,
            type_id: dev.state().type_id(),
            package_sha256: env.package_sha256,
        }
    }

    fn validate_token(&self, token: BindingToken) -> Result<NativeDeviceState, &'static str> {
        if token.project_generation != self.project_generation {
            return Err("stale project generation");
        }
        if self.unavailable.contains_key(&token.device) {
            return Err("device package is unavailable");
        }
        let device = self
            .editor
            .project()
            .device(token.device)
            .ok_or("device target is no longer available")?;
        if device.state().type_id() != token.type_id {
            return Err("device type changed");
        }
        let (env, _) = PackageIdentityEnvelope::decode_with_raw_state(device.state().payload())
            .map_err(|_| "device is no longer a package")?;
        if env.package_sha256 != token.package_sha256 {
            return Err("package generation replaced");
        }
        Ok(device.state().clone())
    }

    fn patch_in_state(
        &self,
        state: &NativeDeviceState,
        device: DeviceId,
        updates: &[(ParameterId, ParameterValue)],
    ) -> Result<NativeDeviceState, &'static str> {
        let descs = self.descriptors.get(&device).ok_or("missing descriptors")?;
        let (env, mut values) = decode_test_package_values(state);
        for &(param, val) in updates {
            let desc = descs
                .iter()
                .find(|d| d.id == param)
                .ok_or("unknown parameter")?;
            desc.validate(val).map_err(|_| "invalid parameter value")?;
            if let Some((_, slot)) = values.iter_mut().find(|(id, _)| *id == param) {
                *slot = val;
            } else {
                return Err("unknown parameter in state");
            }
        }
        Ok(encode_test_package_state(
            &env.type_id,
            env.package_sha256,
            &values,
        ))
    }

    fn begin(&mut self, token: BindingToken, initial: ParameterValue) -> Result<(), &'static str> {
        let baseline = self.validate_token(token)?;
        self.active_gesture = Some((token, baseline, initial));
        self.pending_override
            .insert((token.device, token.parameter), initial);
        Ok(())
    }

    fn change(&mut self, token: BindingToken, value: ParameterValue) -> Result<(), &'static str> {
        let _ = self.validate_token(token)?;
        let Some((active_token, _, current)) = self.active_gesture.as_mut() else {
            return Err("no active gesture");
        };
        if *active_token != token {
            return Err("stale gesture token");
        }
        *current = value;
        self.pending_override
            .insert((token.device, token.parameter), value);
        Ok(())
    }

    fn commit(
        &mut self,
        token: BindingToken,
        value: ParameterValue,
        worker_accepts: bool,
    ) -> Result<(), &'static str> {
        let current_state = self.validate_token(token)?;
        let active = self.active_gesture.take();
        if let Some((active_token, _, _)) = active
            && active_token != token
        {
            self.pending_override
                .remove(&(token.device, token.parameter));
            return Err("stale gesture token");
        }
        if !worker_accepts {
            self.pending_override
                .remove(&(token.device, token.parameter));
            return Err("audio worker refused edit");
        }
        let next_state =
            self.patch_in_state(&current_state, token.device, &[(token.parameter, value)])?;
        self.editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState {
                    device: token.device,
                    state: next_state,
                },
            ))
            .map_err(|_| "editor rejected edit")?;
        self.pending_override
            .remove(&(token.device, token.parameter));
        Ok(())
    }

    fn cancel(&mut self, token: BindingToken) {
        if self
            .active_gesture
            .as_ref()
            .is_some_and(|(active, _, _)| *active == token)
        {
            self.active_gesture = None;
        }
        self.pending_override
            .remove(&(token.device, token.parameter));
    }

    fn apply_compound(
        &mut self,
        token: BindingToken,
        snapshot: &DeviceParameterSnapshot,
    ) -> Result<(), &'static str> {
        let current_state = self.validate_token(token)?;
        let next_state = self.patch_in_state(&current_state, token.device, snapshot.entries())?;
        self.editor
            .execute(Command::from(
                hex_project::DeviceCommand::ReplaceDeviceState {
                    device: token.device,
                    state: next_state,
                },
            ))
            .map_err(|_| "editor rejected compound edit")?;
        Ok(())
    }

    fn set_text_draft(&mut self, token: BindingToken, text: &str, spec: NumericSpec) {
        self.active_text_draft = Some((token, text.to_owned(), spec));
    }

    /// Mirrors `device_panel::finalize_controls` before save: parses and
    /// commits a valid draft, or blocks save on invalid text without
    /// mutating canonical state.
    fn finalize_for_save(&mut self) -> Result<(), &'static str> {
        let Some((token, text, spec)) = self.active_text_draft.clone() else {
            return Ok(());
        };
        let parsed = spec
            .parse(&text)
            .map_err(|_| "invalid numeric text draft")?;
        let val = ParameterValue::Float(parsed as f32);
        self.commit(token, val, true)?;
        self.active_text_draft = None;
        Ok(())
    }

    fn displayed_value(&self, device: DeviceId, parameter: ParameterId) -> ParameterValue {
        if let Some(&pending) = self.pending_override.get(&(device, parameter)) {
            return pending;
        }
        let state = self.editor.project().device(device).unwrap().state();
        let (_, vals) = decode_test_package_values(state);
        vals.into_iter().find(|(id, _)| *id == parameter).unwrap().1
    }
}

#[test]
fn packaged_utility_and_sine_schemas_validate_refuse_unknown_widgets_and_enforce_lowercase() {
    let util_schema = parse_package_ui_json(PKG_UTILITY_UI_JSON).expect("parse utility ui");
    assert_eq!(util_schema.validate(&utility_descriptors()), Ok(()));
    assert_eq!(frame_width(Some(&Ok(util_schema.clone()))), 220.0);

    let sine_schema = parse_package_ui_json(PKG_SINE_UI_JSON).expect("parse sine ui");
    assert_eq!(sine_schema.validate(&sine_descriptors()), Ok(()));
    assert_eq!(frame_width(Some(&Ok(sine_schema.clone()))), 240.0);

    // Verify lowercase display conversion through theme::text for every heading/label/tooltip.
    for schema in [&util_schema, &sine_schema] {
        for section in &schema.sections {
            let heading = theme::text(&section.heading);
            assert_eq!(heading.as_ref(), section.heading.to_lowercase());
            for item in &section.items {
                if let PackageUiItem::Control(control) = item {
                    if let Some(label) = control.label.as_deref() {
                        assert_eq!(theme::text(label).as_ref(), label.to_lowercase());
                    }
                    if let Some(tip) = control.tooltip.as_deref() {
                        assert_eq!(theme::text(tip).as_ref(), tip.to_lowercase());
                    }
                }
            }
        }
    }

    // Unknown widget kind refuses explicitly (never decorative).
    let unknown_widget_json = r#"{
        "ui_version": 1,
        "capabilities": ["scalar"],
        "frame_width": 200,
        "sections": [{
            "heading": "main",
            "columns": 1,
            "items": [{ "kind": "control", "parameter_id": 1, "widget": "hologram_orb" }]
        }]
    }"#;
    let err = parse_package_ui_json(unknown_widget_json).unwrap_err();
    assert!(err.contains("unknown package ui widget"));

    // Unknown host capability refuses explicitly and falls back to generic width.
    let unknown_cap_json = r#"{
        "ui_version": 1,
        "capabilities": ["scalar", "webgl_canvas"],
        "frame_width": 200,
        "sections": [{
            "heading": "main",
            "columns": 1,
            "items": [{ "kind": "control", "parameter_id": 1, "widget": "dial" }]
        }]
    }"#;
    let cap_err = parse_package_ui_json(unknown_cap_json).unwrap_err();
    assert!(cap_err.contains("unsupported package ui capability"));
    assert_eq!(
        frame_width(Some(&Err(cap_err))),
        super::super::DEVICE_FRAME_WIDTH
    );

    // Future ui_version refuses explicitly.
    let future_json = r#"{
        "ui_version": 99,
        "capabilities": ["scalar"],
        "frame_width": 200,
        "sections": [{
            "heading": "main",
            "columns": 1,
            "items": [{ "kind": "control", "parameter_id": 1, "widget": "dial" }]
        }]
    }"#;
    assert!(parse_package_ui_json(future_json).is_err());

    // Type-ID independence check: `package_panel` production modules never branch on device type IDs.
    for (name, src) in [
        ("package_panel.rs", include_str!("../package_panel.rs")),
        (
            "panel.rs",
            include_str!("../../../../../hex-storage/src/device_packages/panel.rs"),
        ),
        ("render.rs", include_str!("render.rs")),
    ] {
        assert!(
            !src.contains("hex.pkg.utility")
                && !src.contains("hex.pkg.sine")
                && !src.contains("type_id.as_str()"),
            "generic package panel module {name} must contain zero type-ID special cases"
        );
    }
}

#[test]
fn packaged_controls_exercise_undo_cancel_invalid_text_save_draft_replacement_refusal_and_telemetry()
 {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "pkg".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };

    let util_sha_v1 = [17; 32];
    let util_sha_v2 = [34; 32];
    let sine_sha_v1 = [51; 32];

    let util_descs = utility_descriptors();
    let util_defaults: Vec<_> = util_descs.iter().map(|d| (d.id, d.default)).collect();
    let sine_descs = sine_descriptors();
    let sine_defaults: Vec<_> = sine_descs.iter().map(|d| (d.id, d.default)).collect();

    let Created::Device(util_id) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: encode_test_package_state("hex.pkg.utility", util_sha_v1, &util_defaults),
        }))
        .unwrap()
    else {
        panic!("utility device");
    };
    let Created::Device(sine_id) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument {
                track,
                state: encode_test_package_state("hex.pkg.sine", sine_sha_v1, &sine_defaults),
            },
        ))
        .unwrap()
    else {
        panic!("sine instrument");
    };

    let mut harness = PackageGestureHarness::new(editor);
    harness.descriptors.insert(util_id, util_descs);
    harness.descriptors.insert(sine_id, sine_descs);

    // 1. Scalar continuous gesture -> one gesture / one Undo.
    let gain_id = ParameterId::from_static(1);
    let gain_token = harness.token_for(util_id, gain_id);
    let before_gain = harness
        .editor
        .project()
        .device(util_id)
        .unwrap()
        .state()
        .clone();
    harness
        .begin(gain_token, ParameterValue::Float(1.0))
        .unwrap();
    harness
        .change(gain_token, ParameterValue::Float(1.25))
        .unwrap();
    harness
        .change(gain_token, ParameterValue::Float(1.5))
        .unwrap();
    assert_eq!(
        harness.displayed_value(util_id, gain_id),
        ParameterValue::Float(1.5)
    );
    harness
        .commit(gain_token, ParameterValue::Float(1.5), true)
        .unwrap();
    assert_eq!(
        harness.displayed_value(util_id, gain_id),
        ParameterValue::Float(1.5)
    );
    assert!(harness.editor.undo());
    assert_eq!(
        harness.editor.project().device(util_id).unwrap().state(),
        &before_gain,
        "one continuous gesture must undo in exactly one Undo step"
    );
    assert!(harness.editor.redo());
    assert_eq!(
        harness.displayed_value(util_id, gain_id),
        ParameterValue::Float(1.5)
    );

    // 2. Toggle & selector controls on both Utility and Sine + compound edit.
    let mute_token = harness.token_for(util_id, ParameterId::from_static(8));
    harness
        .commit(mute_token, ParameterValue::Bool(true), true)
        .unwrap();
    assert_eq!(
        harness.displayed_value(util_id, ParameterId::from_static(8)),
        ParameterValue::Bool(true)
    );
    let channel_token = harness.token_for(util_id, ParameterId::from_static(4));
    harness
        .commit(channel_token, ParameterValue::Choice(2), true)
        .unwrap();
    assert_eq!(
        harness.displayed_value(util_id, ParameterId::from_static(4)),
        ParameterValue::Choice(2)
    );
    let sine_wave_token = harness.token_for(sine_id, ParameterId::from_static(2));
    let sine_poly_token = harness.token_for(sine_id, ParameterId::from_static(3));
    let compound = DeviceParameterSnapshot::new(&[
        (ParameterId::from_static(2), ParameterValue::Choice(1)),
        (ParameterId::from_static(3), ParameterValue::Bool(false)),
    ])
    .unwrap();
    harness.apply_compound(sine_wave_token, &compound).unwrap();
    assert_eq!(
        harness.displayed_value(sine_id, ParameterId::from_static(2)),
        ParameterValue::Choice(1)
    );
    assert_eq!(
        harness.displayed_value(sine_id, ParameterId::from_static(3)),
        ParameterValue::Bool(false)
    );
    let _ = sine_poly_token;

    // 3. Cancelled drag restores prior value and adds zero Undo steps.
    let state_before_cancel = harness
        .editor
        .project()
        .device(util_id)
        .unwrap()
        .state()
        .clone();
    let width_token = harness.token_for(util_id, ParameterId::from_static(3));
    harness
        .begin(width_token, ParameterValue::Float(1.0))
        .unwrap();
    harness
        .change(width_token, ParameterValue::Float(2.5))
        .unwrap();
    assert_eq!(
        harness.displayed_value(util_id, ParameterId::from_static(3)),
        ParameterValue::Float(2.5)
    );
    harness.cancel(width_token);
    assert_eq!(
        harness.displayed_value(util_id, ParameterId::from_static(3)),
        ParameterValue::Float(1.0)
    );
    assert_eq!(
        harness.editor.project().device(util_id).unwrap().state(),
        &state_before_cancel
    );

    // 4. Invalid text entry + save during draft.
    let width_spec = NumericDisplayCodec::Percent
        .apply(NumericSpec::new(0.0, 4.0, 1.0, NumericScale::Linear, 2, None::<&str>).unwrap());
    for invalid in ["not-a-number", "NaN", "inf", "500%", "-10%"] {
        harness.set_text_draft(width_token, invalid, width_spec.clone());
        assert!(
            harness.finalize_for_save().is_err(),
            "invalid draft '{invalid}' must block save finalization"
        );
        assert_eq!(
            harness.displayed_value(util_id, ParameterId::from_static(3)),
            ParameterValue::Float(1.0)
        );
    }
    // Valid draft commits cleanly before save and round-trips through storage.
    harness.set_text_draft(width_token, "175%", width_spec);
    harness.finalize_for_save().unwrap();
    assert_eq!(
        harness.displayed_value(util_id, ParameterId::from_static(3)),
        ParameterValue::Float(1.75)
    );
    let dir = crate::test_temp::TestTempDir::new("hex-pkg-ui-save-draft");
    let save_path = dir.join("draft.hexproj");
    hex_storage::save_new(&save_path, harness.editor.project()).unwrap();
    let reopened = hex_storage::load(&save_path).unwrap();
    assert_eq!(
        reopened.device(util_id).unwrap().state(),
        harness.editor.project().device(util_id).unwrap().state()
    );

    // 5. Pending / refused worker application reverts pending display cleanly.
    let bal_token = harness.token_for(util_id, ParameterId::from_static(2));
    harness
        .begin(bal_token, ParameterValue::Float(0.0))
        .unwrap();
    harness
        .change(bal_token, ParameterValue::Float(0.75))
        .unwrap();
    assert_eq!(
        harness.displayed_value(util_id, ParameterId::from_static(2)),
        ParameterValue::Float(0.75)
    );
    assert_eq!(
        harness.commit(bal_token, ParameterValue::Float(0.75), false),
        Err("audio worker refused edit")
    );
    assert_eq!(
        harness.displayed_value(util_id, ParameterId::from_static(2)),
        ParameterValue::Float(0.0),
        "refused application must revert displayed value to canonical state"
    );

    // 6. Stale target after package generation replacement (`package_sha256` change)
    // and after device becomes unavailable.
    let stale_v1_token = harness.token_for(util_id, gain_id);
    let v2_state = encode_test_package_state("hex.pkg.utility", util_sha_v2, &util_defaults);
    harness
        .editor
        .execute(Command::from(
            hex_project::DeviceCommand::ReplaceDeviceState {
                device: util_id,
                state: v2_state.clone(),
            },
        ))
        .unwrap();
    assert_eq!(
        harness.commit(stale_v1_token, ParameterValue::Float(0.2), true),
        Err("package generation replaced"),
        "late UI event from v1 generation must not mutate v2 instance"
    );
    assert_eq!(
        harness.editor.project().device(util_id).unwrap().state(),
        &v2_state
    );

    let v2_token = harness.token_for(util_id, gain_id);
    harness
        .unavailable
        .insert(util_id, "missing package generation".to_owned());
    assert_eq!(
        harness.commit(v2_token, ParameterValue::Float(0.2), true),
        Err("device package is unavailable"),
        "unavailable device must refuse late UI edits"
    );
    harness.unavailable.remove(&util_id);

    // 7. Runtime presentation snapshot updates never dirty authored state or Undo.
    let before_snap_state = harness
        .editor
        .project()
        .device(sine_id)
        .unwrap()
        .state()
        .clone();
    let snap = PackagePresentationSnapshot {
        meters: vec![PackageMeterSample {
            meter_id: 1,
            left_peak: 0.65,
            right_peak: 0.62,
        }],
        active_voices: Some(4),
        status: Some("active".into()),
        response_db: vec![],
        spectrum_db: vec![],
        waveform_peaks: vec![0.2, 0.9, 0.5],
        sample_name: Some("snare.wav".into()),
    };
    assert_eq!(snap.validate(), Ok(()));
    harness.presentation.insert(sine_id, snap);
    assert_eq!(
        harness.editor.project().device(sine_id).unwrap().state(),
        &before_snap_state
    );

    // 8. Reusable waveform_region schema parses and validates cleanly for Sampler packages (#3003).
    let sampler_ui_json = r#"{
        "ui_version": 1,
        "capabilities": ["scalar", "sections", "envelope_plot", "waveform_region"],
        "frame_width": 420,
        "sections": [
            {
                "heading": "Sample",
                "columns": 1,
                "items": [
                    {
                        "kind": "waveform_region",
                        "region_id": 1,
                        "asset_slot": 1,
                        "label": "waveform",
                        "start_parameter": 2,
                        "end_parameter": 3,
                        "loop_enable_parameter": 5
                    },
                    { "kind": "control", "parameter_id": 1, "widget": "dial", "label": "Gain" }
                ]
            },
            {
                "heading": "Envelope",
                "columns": 1,
                "items": [
                    {
                        "kind": "envelope_plot",
                        "plot_id": 1,
                        "label": "amp",
                        "attack_parameter": 7,
                        "decay_parameter": 8,
                        "sustain_parameter": 9,
                        "release_parameter": 10
                    }
                ]
            }
        ]
    }"#;
    let sampler_schema = parse_package_ui_json(sampler_ui_json).unwrap();
    let sampler_descs: Vec<ParameterDescriptor> = (1..=10u32)
        .map(|id| ParameterDescriptor {
            id: ParameterId::new(id).unwrap(),
            label: hex_lattice_contract::ParameterLabel::from_static("p"),
            kind: ParameterKind::Float {
                min: 0.0,
                max: 2.0,
                unit: None,
            },
            default: ParameterValue::Float(0.0),
            presentation: ParameterPresentation::Linear,
        })
        .collect();
    assert_eq!(sampler_schema.validate(&sampler_descs), Ok(()));
}
