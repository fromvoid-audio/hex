//! Unit tests for device-card drop-target geometry and resolution.
use super::geometry::{REPLACE_PAD_HEIGHT, REPLACE_PAD_WIDTH};
use super::*;

#[test]
fn replace_pad_bounds_stays_within_device_card_top_right() {
    let card = Bounds::from_corners(
        gpui::point(px(100.0), px(40.0)),
        gpui::point(px(300.0), px(220.0)),
    );
    let pad = replace_pad_bounds(card);
    assert_eq!(pad.size.width, px(REPLACE_PAD_WIDTH));
    assert_eq!(pad.size.height, px(REPLACE_PAD_HEIGHT));
    assert!(pad.origin.x >= card.origin.x);
    assert!(pad.origin.y >= card.origin.y);
    assert!(pad.right() <= card.right());
}

#[test]
fn device_card_drop_target_distinguishes_vst3_instrument_replacement_and_effect_insertion() {
    use hex_project::{Command, Created, Editor, Project};

    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::MidiCommand::AddMidiTrack {
            name: "midi".into(),
        }))
        .unwrap()
    else {
        panic!("track");
    };
    let sine = hex_engine::default_native_device_state_for_class(
        NativeDeviceClass::Instrument,
        hex_lattice_contract::DeviceTypeId::from_static("hex.instrument.sine"),
    )
    .unwrap();
    let utility = hex_engine::default_native_device_state(
        hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
    )
    .unwrap();
    let Created::Device(instrument) = editor
        .execute(Command::from(
            hex_project::DeviceCommand::InsertInstrument { track, state: sine },
        ))
        .unwrap()
    else {
        panic!("instrument");
    };
    let Created::Device(pre_effect) = editor
        .execute(Command::from(hex_project::DeviceCommand::InsertDevice {
            track,
            before: Some(instrument),
            state: utility,
        }))
        .unwrap()
    else {
        panic!("pre effect");
    };

    let selection = |role: hex_plugin_catalog::PluginRole| {
        drag::NativeDeviceDragSource::PluginEffect(drag::PluginDrag::Vst3(std::sync::Arc::new(
            hex_plugin_catalog::PluginSelection {
                module: std::path::PathBuf::from("/tmp/test.vst3"),
                executable_relative_path: "Contents/MacOS/test".into(),
                cid: [0x11; 16],
                class_name: "test plugin".into(),
                role,
                executable_sha256: "a".repeat(64),
                info_sha256: "b".repeat(64),
            },
        )))
    };
    let vst3_instrument = selection(hex_plugin_catalog::PluginRole::Instrument);
    let vst3_effect = selection(hex_plugin_catalog::PluginRole::Effect);

    let left_inst = drag::NativeDeviceDropTarget {
        track,
        section: hex_project::DeviceChainSection::Main,
        before: Some(instrument),
        replace: None,
    };
    let right_inst = drag::NativeDeviceDropTarget {
        track,
        section: hex_project::DeviceChainSection::Main,
        before: None,
        replace: None,
    };
    let front = drag::NativeDeviceDropTarget {
        track,
        section: hex_project::DeviceChainSection::Main,
        before: Some(pre_effect),
        replace: None,
    };
    let replace_inst = drag::NativeDeviceDropTarget {
        track,
        section: hex_project::DeviceChainSection::Main,
        before: None,
        replace: Some(instrument),
    };

    let inst_targets = DeviceCardDropCandidates {
        left: left_inst,
        right: right_inst,
        front,
        replacement: replace_inst,
    };

    // Dragging a VST3 instrument onto an existing instrument card targets replacement,
    // never post-instrument insertion.
    assert_eq!(
        resolve_device_card_drop_target(
            &vst3_instrument,
            NativeDeviceClass::Instrument,
            DeviceCardDropHit {
                inside: true,
                in_vst3_replace_pad: false,
                in_left_half: false,
            },
            inst_targets,
        ),
        Some(replace_inst)
    );
    // Dragging a VST3 instrument onto an effect card targets front_target (matching native instruments).
    assert_eq!(
        resolve_device_card_drop_target(
            &vst3_instrument,
            NativeDeviceClass::Effect,
            DeviceCardDropHit {
                inside: true,
                in_vst3_replace_pad: false,
                in_left_half: false,
            },
            inst_targets,
        ),
        Some(front)
    );
    // Dragging a VST3 effect onto an instrument card targets post-instrument right_target.
    assert_eq!(
        resolve_device_card_drop_target(
            &vst3_effect,
            NativeDeviceClass::Instrument,
            DeviceCardDropHit {
                inside: true,
                in_vst3_replace_pad: false,
                in_left_half: true,
            },
            inst_targets,
        ),
        Some(right_inst)
    );
    // Dragging a VST3 effect onto the right half of pre_effect targets before == Some(instrument).
    let left_pre = drag::NativeDeviceDropTarget {
        track,
        section: hex_project::DeviceChainSection::Main,
        before: Some(pre_effect),
        replace: None,
    };
    let right_pre = drag::NativeDeviceDropTarget {
        track,
        section: hex_project::DeviceChainSection::Main,
        before: Some(instrument),
        replace: None,
    };
    let replace_pre = drag::NativeDeviceDropTarget {
        track,
        section: hex_project::DeviceChainSection::Main,
        before: None,
        replace: Some(pre_effect),
    };
    assert_eq!(
        resolve_device_card_drop_target(
            &vst3_effect,
            NativeDeviceClass::Effect,
            DeviceCardDropHit {
                inside: true,
                in_vst3_replace_pad: false,
                in_left_half: false,
            },
            DeviceCardDropCandidates {
                left: left_pre,
                right: right_pre,
                front,
                replacement: replace_pre,
            },
        ),
        Some(right_pre)
    );
}
