use super::*;
use crate::preset;
use hex_lattice_contract::{
    DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot, DeviceAutomationTarget,
};
use hex_project::{
    DeviceComparison, DeviceModulation, DeviceModulationRoute, DeviceVariant, ElementColor,
    ModulationAmount, ModulationDestination, ModulationOutputId, ModulationRange,
    ModulationRouteId, ModulationSourceId, Modulator,
};
use serde_json::{Value, json};

pub(in crate::preset) fn fixture() -> PortableDeviceUnit {
    let generator = DeviceTypeId::from_static("hex.instrument.sampler");
    let effect = DeviceTypeId::from_static("hex.effect.delay");
    let sampler_state = |version, asset| {
        NativeDeviceState::new(generator, version, vec![2, 255, 0])
            .unwrap()
            .with_output_gain_millidb(-2500)
            .unwrap()
            .with_asset_references(vec![DeviceAssetReference {
                slot: DeviceAssetSlot::new(1).unwrap(),
                asset: DeviceAssetKey::new(asset).unwrap(),
            }])
            .unwrap()
    };
    let source = ModulationSourceId::new(1).unwrap();
    let modulation = DeviceModulation::new(
        vec![Modulator {
            input_track: None,
            scale: Default::default(),
            id: source,
            color: ElementColor::Cyan,
            enabled: true,
            state: NativeDeviceState::new(
                DeviceTypeId::from_static("hex.modulator.macro"),
                1,
                0.25_f32.to_le_bytes().to_vec(),
            )
            .unwrap(),
        }],
        vec![DeviceModulationRoute {
            id: ModulationRouteId::new(2).unwrap(),
            source,
            output: ModulationOutputId::MAIN,
            destination: ModulationDestination::Device {
                device_type: generator,
                target: DeviceAutomationTarget::HostOutputGain,
                vst3_class: None,
            },
            amount: ModulationAmount::new(0.5).unwrap(),
            range: ModulationRange::default(),
            enabled: false,
        }],
    )
    .unwrap();
    PortableDeviceUnit::new(
        DeviceUnitClass::Instrument,
        vec![
            PortableDeviceNode {
                parent: None,
                state: sampler_state(2, 1),
                comparison: Some(DeviceComparison::new(DeviceVariant::B, sampler_state(1, 2))),
                bypassed: false,
                modulation,
            },
            PortableDeviceNode {
                parent: Some(0),
                state: NativeDeviceState::new(effect, 3, vec![9]).unwrap(),
                comparison: None,
                bypassed: true,
                modulation: DeviceModulation::default(),
            },
        ],
        [3, 8]
            .into_iter()
            .map(|tag| PortableDeviceAsset {
                source_rate: 48_000,
                source_frames: 32,
                facts: OriginalSourceFacts::new(OriginalSourceFacts::LAW_VERSION, [tag; 32])
                    .unwrap(),
            })
            .collect(),
    )
    .unwrap()
}

#[test]
fn modulation_gain_depth_survives_portable_unit_storage() {
    let unit = fixture();
    let mut nodes = unit.nodes().to_vec();
    let bank = &nodes[0].modulation;
    let mut routes = bank.routes().to_vec();
    let ModulationDestination::Device { target, .. } = &mut routes[0].destination else {
        panic!("missing device route")
    };
    *target = DeviceAutomationTarget::Parameter(hex_lattice_contract::ParameterId::from_static(1));
    routes[0].amount = ModulationAmount::gain_depth(-0.25).unwrap();
    nodes[0].modulation = DeviceModulation::new(bank.sources().to_vec(), routes).unwrap();
    let revised = PortableDeviceUnit::new(unit.class(), nodes, unit.assets().to_vec()).unwrap();
    let bytes = encode_unit(&revised).unwrap();
    assert_eq!(
        decode_contents(&bytes).unwrap(),
        PresetContents::Unit(revised)
    );
}

#[test]
fn complete_unit_preserves_nested_state_relative_assets_and_colored_mappings() {
    let unit = fixture();
    let bytes = encode_unit(&unit).unwrap();
    let document: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(document["schema"], UNIT_PRESET_SCHEMA);
    assert_eq!(document["nodes"][0]["references"][0]["asset"], 1);
    assert_eq!(
        document["nodes"][0]["comparison"]["references"][0]["asset"],
        2
    );
    assert_eq!(document["nodes"][1]["parent"], 0);
    assert!(document["assets"][0].get("path").is_none());
    assert!(document["assets"][0].get("id").is_none());
    assert_eq!(decode_contents(&bytes).unwrap(), PresetContents::Unit(unit));
    assert!(matches!(
        preset::decode(&bytes),
        Err(Error::Invalid(
            "complete device preset requires a unit load"
        ))
    ));
}

#[test]
fn rejects_wrong_structure_references_metadata_and_unknown_or_duplicate_keys() {
    let bytes = encode_unit(&fixture()).unwrap();
    let document: Value = serde_json::from_slice(&bytes).unwrap();
    for (pointer, bad) in [
        ("/format", json!("foreign")),
        ("/schema", json!(4)),
        ("/nodes/1/parent", json!(1)),
        ("/nodes/0/references/0/asset", json!(3)),
        ("/nodes/0/comparison/type_id", json!("foreign.provider")),
        ("/nodes/0/modulation/sources/0/color", json!("unknown")),
        (
            "/nodes/0/modulation/routes/0/destination/device_type",
            json!("invalid provider"),
        ),
        ("/assets/0/law_version", json!(0)),
        ("/assets/0/source_frames", json!(0)),
    ] {
        let mut changed = document.clone();
        *changed.pointer_mut(pointer).unwrap() = bad;
        assert!(
            decode_contents(&serde_json::to_vec(&changed).unwrap()).is_err(),
            "{pointer} must refuse"
        );
    }
    let mut missing = document.clone();
    missing["nodes"][0]
        .as_object_mut()
        .unwrap()
        .remove("parent");
    assert!(decode_contents(&serde_json::to_vec(&missing).unwrap()).is_err());
    let mut unknown = document.clone();
    unknown["assets"][0]["path"] = json!("original.wav");
    assert!(decode_contents(&serde_json::to_vec(&unknown).unwrap()).is_err());
    let mut external = document.clone();
    external["nodes"][0]["modulation"]["routes"][0]["destination"] = json!({
        "kind": "device",
        "device_type": "hex.effect.delay",
        "target": {"kind": "parameter", "parameter": 1},
        "vst3_class": null,
    });
    assert!(decode_contents(&serde_json::to_vec(&external).unwrap()).is_err());
    let mut excess = document.clone();
    excess["nodes"] = json!(vec![
        document["nodes"][0].clone();
        MAX_PORTABLE_DEVICE_UNIT_NODES + 1
    ]);
    assert!(decode_contents(&serde_json::to_vec(&excess).unwrap()).is_err());
    let mut deep = document.clone();
    let mut nodes = document["nodes"].as_array().unwrap().clone();
    for index in 1..9 {
        let mut child = document["nodes"][1].clone();
        child["parent"] = json!(index);
        nodes.push(child);
    }
    deep["nodes"] = json!(nodes);
    assert!(decode_contents(&serde_json::to_vec(&deep).unwrap()).is_err());
    let duplicate = String::from_utf8(bytes).unwrap().replacen(
        r#""parent":null"#,
        r#""parent":null,"parent":null"#,
        1,
    );
    assert!(decode_contents(duplicate.as_bytes()).is_err());
}

#[test]
fn legacy_schemas_open_as_state_and_publication_never_overwrites() {
    let legacy = br#"{"format":"hex-device-preset","schema":1,"class":"effect","type_id":"hex.effect.delay","state_version":1,"payload":[3]}"#;
    let state = preset::decode(legacy).unwrap();
    assert_eq!(
        decode_contents(legacy).unwrap(),
        PresetContents::State(Box::new(state.clone()))
    );
    let latest_state = preset::encode(&state).unwrap();
    assert_eq!(
        decode_contents(&latest_state).unwrap(),
        PresetContents::State(Box::new(state))
    );

    let directory = crate::test_temp::TempDir::new("hex-unit-preset");
    let path = directory.join(format!("chain.{}", preset::EXTENSION));
    let unit = fixture();
    save_unit_new(&path, &unit).unwrap();
    let original = std::fs::read(&path).unwrap();
    assert_eq!(
        load_contents(&path).unwrap(),
        PresetContents::Unit(unit.clone())
    );
    assert!(preset::load(&path).is_err());
    assert!(matches!(
        save_unit_new(&path, &unit),
        Err(Error::Io(error)) if error.kind() == std::io::ErrorKind::AlreadyExists
    ));
    assert_eq!(std::fs::read(path).unwrap(), original);
    assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
}

#[test]
fn large_project_only_states_refuse_portable_export_in_either_variant() {
    use hex_lattice_contract::{MAX_VST3_DEVICE_STATE_BYTES, VST3_DEVICE_TYPE_ID};
    let state = |size| NativeDeviceState::new(VST3_DEVICE_TYPE_ID, 1, vec![2; size]).unwrap();
    let large = MAX_VST3_DEVICE_STATE_BYTES + 1;
    for (active, inactive) in [(large, 0), (0, large)] {
        let node = PortableDeviceNode {
            parent: None,
            state: state(active),
            bypassed: false,
            comparison: Some(hex_project::DeviceComparison::new(
                hex_project::DeviceVariant::A,
                state(inactive),
            )),
            modulation: Default::default(),
        };
        let unit = PortableDeviceUnit::new(DeviceUnitClass::Effect, vec![node], vec![]).unwrap();
        assert!(matches!(
            encode_unit(&unit),
            Err(Error::Invalid(
                "device state exceeds the portable preset format limit"
            ))
        ));
    }
}

#[test]
fn chain_schema_preserves_root_order_and_rejects_mismatched_lists() {
    let single = fixture();
    let mut nodes = single.nodes().to_vec();
    let mut effect = nodes[1].clone();
    effect.parent = None;
    nodes.push(effect);
    let chain = PortableDeviceUnit::new_chain(
        vec![DeviceUnitClass::Instrument, DeviceUnitClass::Effect],
        nodes,
        single.assets().to_vec(),
    )
    .unwrap();
    let bytes = encode_unit(&chain).unwrap();
    let document: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(document["schema"], 4);
    assert_eq!(document["following"], json!(["effect"]));
    assert_eq!(
        decode_contents(&bytes).unwrap(),
        PresetContents::Unit(chain.clone())
    );
    assert!(preset::decode(&bytes).is_err());
    let folder = crate::test_temp::TempDir::new("chain-preset");
    let path = folder.join("kit.chain.hexpreset");
    save_unit_new(&path, &chain).unwrap();
    assert_eq!(
        load_contents(&path).unwrap(),
        PresetContents::Unit(chain.clone())
    );
    assert!(matches!(
        preset::defaults::save_unit(folder.path(), &chain),
        Err(Error::Invalid(_))
    ));
    let class = chain.class().into();
    let provider = chain.nodes()[0].state.type_id();
    let default = preset::defaults::path(folder.path(), class, provider).unwrap();
    std::fs::create_dir_all(default.parent().unwrap()).unwrap();
    std::fs::write(&default, &bytes).unwrap();
    assert!(preset::defaults::load_contents(folder.path(), class, provider).is_err());
    assert!(preset::defaults::save_unit(folder.path(), &single).is_err());
    assert_eq!(std::fs::read(default).unwrap(), bytes);
    for (field, bad) in [
        ("schema", json!(3)),
        ("following", json!(null)),
        ("following", json!([])),
        ("following", json!(["instrument"])),
        ("following", json!(["effect", "effect"])),
        (
            "following",
            json!(vec!["effect"; MAX_PORTABLE_DEVICE_UNIT_NODES]),
        ),
    ] {
        let mut malformed = document.clone();
        malformed[field] = bad;
        assert!(decode_contents(&serde_json::to_vec(&malformed).unwrap()).is_err());
    }
    let legacy = encode_unit(&single).unwrap();
    let mut doc: Value = serde_json::from_slice(&legacy).unwrap();
    assert!(doc.get("following").is_none());
    doc["following"] = json!([]);
    assert!(decode_contents(&serde_json::to_vec(&doc).unwrap()).is_err());
}
