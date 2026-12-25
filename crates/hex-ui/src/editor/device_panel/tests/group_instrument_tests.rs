//! The device panel of a group instrument and of the tracks that play it.
use super::*;
use hex_project::{Command, Created, DeviceCommand, Editor, Project, TrackCommand};

#[gpui::test]
fn a_track_shows_its_groups_instrument_as_a_link_and_not_as_its_own(cx: &mut TestAppContext) {
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 16).unwrap();
    let Created::Track(member) = editor
        .execute(Command::from(TrackCommand::AddTrack {
            name: "member".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Track(group) = editor
        .execute(Command::from(TrackCommand::GroupTracks {
            tracks: hex_project::TrackSelectionIds::new(&[member]).unwrap(),
            name: "keys".into(),
        }))
        .unwrap()
    else {
        panic!("group")
    };
    let Created::Device(instrument) = editor
        .execute(Command::from(DeviceCommand::InsertInstrument {
            track: group,
            state: hex_project::default_instrument_state().unwrap(),
        }))
        .unwrap()
    else {
        panic!("instrument")
    };
    let (handle, view) = crate::editor::rendered_test_fixture::editor_window(
        cx,
        editor.project().clone(),
        std::sync::Arc::default(),
    );
    let mut visual = VisualTestContext::from_window(handle, cx);
    let title: &'static str =
        Box::leak(format!("device-drag-title-{}", instrument.value()).into_boxed_str());
    let show = |track, visual: &mut VisualTestContext| {
        view.update(visual, |view, cx| {
            view.audio_detail.clip_view_open = true;
            view.device_panel.active = true;
            view.selected_track = Some(track);
            cx.notify();
        });
        visual.run_until_parked();
    };

    show(group, &mut visual);
    assert!(visual.debug_bounds(title).is_some());
    assert!(visual.debug_bounds("device-group-instrument").is_some());

    show(member, &mut visual);
    assert!(visual.debug_bounds(title).is_none());
    let link = visual.debug_bounds("device-group-instrument").unwrap();
    visual.simulate_click(link.center(), Modifiers::default());
    visual.run_until_parked();
    view.read_with(&visual, |view, _| {
        assert_eq!(view.selected_track, Some(group));
    });
    assert!(visual.debug_bounds(title).is_some());
}
