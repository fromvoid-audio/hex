//! End-to-end control-side device admission, edit history and storage.
//! Run on a native host with at least 12 GiB installed and 1 GiB available.
use hex_engine::{PreparedRevision, SessionPlayback, SessionPlaybackCommand};
use hex_project::{Command, Created, DeviceCommand, Editor, Project, TrackCommand};
use std::sync::Arc;

fn device_project(tracks: usize, effects: usize, kind: &'static str) -> Editor {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 1).unwrap();
    let Created::Track(track) = editor
        .execute(
            TrackCommand::AddTrack {
                name: "test".into(),
            }
            .into(),
        )
        .unwrap()
    else {
        panic!("track")
    };
    let state =
        hex_engine::default_native_device_state(hex_engine::DeviceTypeId::from_static(kind))
            .unwrap();
    editor
        .execute(Command::from(DeviceCommand::InsertDevice {
            track,
            before: None,
            state,
        }))
        .unwrap();
    let mut snapshot = editor.project().snapshot();
    let mut template = snapshot.tracks.remove(0);
    let device = template.devices.remove(0);
    for _ in 0..tracks {
        let mut track = template.clone();
        track.id = snapshot.next_id;
        snapshot.next_id += 1;
        for _ in 0..effects {
            let mut next = device.clone();
            next.id = snapshot.next_id;
            snapshot.next_id += 1;
            track.devices.push(next);
        }
        snapshot.tracks.push(track);
    }
    Editor::new(Project::from_snapshot(snapshot).unwrap(), 2).unwrap()
}

fn render_with_live_controls(project: &Project) -> usize {
    let tracks = project
        .tracks()
        .iter()
        .map(|track| track.id())
        .collect::<Vec<_>>();
    let revision = PreparedRevision::prepare_with_armed_automation_tracks(
        project,
        &Default::default(),
        Arc::new(hex_devices::SineTable::new()),
        None,
        &Default::default(),
        &tracks,
    )
    .unwrap();
    let bytes = SessionPlayback::interactive_runtime_allowance(&revision).unwrap();
    let mut playback = SessionPlayback::new(Arc::new(revision)).unwrap();
    playback.apply(SessionPlaybackCommand::Play).unwrap();
    playback.render(&mut [[0.0; 2]; 128]).unwrap();
    assert_eq!(playback.performance_frame(), 128);
    bytes
}

#[test]
fn large_device_delays_fit_live_playback() {
    hex_engine::configure_device_memory_on_control();
    let editor = device_project(2, 18, "hex.delay");
    let bytes = render_with_live_controls(editor.project());
    eprintln!("delay runtime quote {bytes}");
    assert!(bytes > 192 * 1024 * 1024);
}

#[test]
fn large_device_inventory_is_editable() {
    hex_engine::configure_device_memory_on_control();
    let mut editor = device_project(200, 200, "hex.utility");
    let track = editor.project().tracks()[199].id();
    let state = editor.project().tracks()[199].devices()[0].state().clone();
    editor
        .execute(
            DeviceCommand::InsertDevice {
                track,
                before: None,
                state,
            }
            .into(),
        )
        .unwrap();
    assert!(editor.undo());
    assert_eq!(editor.project().tracks()[199].devices().len(), 200);
    assert!(editor.redo());
    assert_eq!(editor.project().tracks()[199].devices().len(), 201);
    let saved = hex_storage::encode(editor.project()).unwrap();
    assert_eq!(
        hex_storage::decode(&saved).unwrap().snapshot(),
        editor.project().snapshot()
    );
    let owner = hex_project::DeviceChainOwner::Track(track);
    let id = editor.project().tracks()[199].devices()[200].id();
    let selection = hex_project::DeviceSelectionIds::new(&[id]).unwrap();
    let clipboard = editor.project().capture_devices(owner, &selection).unwrap();
    editor
        .execute(
            DeviceCommand::PasteDevices {
                owner,
                before: None,
                clipboard: Arc::new(clipboard),
            }
            .into(),
        )
        .unwrap();
    assert_eq!(editor.project().tracks()[199].devices().len(), 202);
    let bytes = render_with_live_controls(editor.project());
    eprintln!("utility runtime quote {bytes}");
}
