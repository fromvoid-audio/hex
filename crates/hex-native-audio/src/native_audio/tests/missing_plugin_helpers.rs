//! A project keeps playing when its plug-ins cannot be hosted, as when Hex is
//! started without its helper packages.
use super::{resident_lifecycle::finish_replacement, resident_preview::ResidentHarness, *};

#[test]
fn reopened_project_plays_past_plugins_without_helpers() {
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::new();
    assert!(h.next().error.is_none());
    let (applied, _) = h.applied(0);
    h.run(Request::Import(files.wav(48_000, 4096)));
    h.applied(applied);
    let path = files.0.join("song.hex");
    h.run(Request::SaveNew(path.clone()));

    let state = hex_plugin_state::encode(hex_plugin_state::State {
        identity: hex_plugin_state::Identity {
            class: hex_plugin_state::ClassId::new([1; 16]).unwrap(),
            binary: hex_plugin_state::BinaryIdentity {
                executable_sha256: [2; 32],
                info_sha256: [3; 32],
            },
        },
        component: Some(b"component"),
        controller: Some(b"controller"),
    })
    .unwrap();
    let mut editor = hex_project::Editor::new(hex_storage::load(&path).unwrap(), 8).unwrap();
    let track = editor.project().tracks()[0].id();
    for command in [
        hex_project::DeviceCommand::InsertDevice {
            track,
            before: None,
            state: state.clone(),
        },
        hex_project::DeviceCommand::InsertMainDevice {
            before: None,
            state,
        },
    ] {
        editor.execute(hex_project::Command::from(command)).unwrap();
    }
    let with_plugins = files.0.join("song with plug-ins.hex");
    hex_storage::save_new(&with_plugins, editor.project()).unwrap();

    let old_output = h.audio.as_ref().unwrap().control.output_identity().unwrap();
    let opened = h.run(Request::Open(with_plugins));
    finish_replacement(&mut h, &opened, old_output);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    let mut heard = false;
    for _ in 0..32 {
        heard |= h.render().iter().any(|frame| frame[0].abs() > 0.01);
    }
    assert!(heard, "the track plays without its plug-in");
    let status = h.audio.as_ref().unwrap().status().unwrap();
    assert!(!status.render_fault.load(Acquire));
    assert_eq!(status.position.load(Acquire), 32 * 64);
}
