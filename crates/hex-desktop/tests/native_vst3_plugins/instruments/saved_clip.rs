//! A saved audio clip with a hosted effect chain joins a sounding instrument.
use super::*;
use crate::native_audio::tests::resident_sections::run_callback;
use hex_session::service::{TrackClipboardAction, saved_project_tracks};

#[test]
#[ignore = "requires explicit source-bound SDK receipts"]
fn saved_clip_effects_and_later_edits_reach_the_playing_output() {
    const CHILD: &str = "HEX_TEST_SAVED_CLIP_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let name = std::thread::current().name().unwrap().to_owned();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &name, "--ignored", "--nocapture"])
            .env(CHILD, "1")
            .env("HEX_ORIGINAL_INSTANCE_VARIANT", "127")
            .env("HEX_ORIGINAL_TAIL_INSTANCE_VARIANT", "92")
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::with_plugins(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
    );
    assert!(h.next().error.is_none());
    let (mut applied, _) = h.applied(0);
    let mut event = h.run(Request::Import(files.constant_wav(
        "phrase.wav",
        48_000,
        192_000,
        &[4096, -4096],
    )));
    let original = &event.state.project.tracks()[0];
    let track = original.id();
    let clip = original.clips()[0].id();
    applied = h.applied(applied).0;
    for _ in 0..3 {
        let mut insert = request(&event.state, PluginEffectDestination::Track(track));
        insert.selection = signed_effect_selection("tail").into();
        h.run(Request::InsertPluginEffect(insert));
        event = terminal(&mut h);
        assert!(event.error.is_none(), "{:?}", event.error);
        applied = h.applied(applied).0;
    }
    let chain = h.run(Request::AddNativeDevice {
        track,
        class: hex_engine::NativeDeviceClass::Effect,
        type_id: Box::new(hex_engine::DeviceTypeId::from_static("hex.limiter")),
        before: None,
    });
    applied = h.applied(applied).0;
    h.run(Request::SaveLibraryItem {
        project_generation: 0,
        revision: chain.state.revision,
        clip: Some(clip),
        track,
        directory: files.0.clone(),
        control: Default::default(),
    });
    let path = std::fs::read_dir(&files.0)
        .unwrap()
        .flatten()
        .map(|item| item.path())
        .find(|path| path.extension().is_some_and(|ext| ext == "hexclip"))
        .unwrap();
    let source = saved_project_tracks(path)
        .unwrap()
        .remove(0)
        .at_library_drop(None, BeatTime::ZERO);
    h.run(Request::Edit(
        hex_project::TrackCommand::ToggleMute(track).into(),
    ));
    applied = h.applied(applied).0;
    let (playing, applied) =
        super::super::unlaned_effect_commit::insert_instrument_phrase(&mut h, applied);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    let check = |h: &ResidentHarness, audible: bool| {
        let [left, right] = render_completed_block(h)[255];
        assert!(
            ((left + right) * 0.5 - 88.0 / 127.0).abs() < 1e-5,
            "held note changed: {left} {right}"
        );
        assert_eq!(
            (left - right).abs() > 0.0001,
            audible,
            "imported audio: {left} {right}"
        );
    };
    for _ in 0..36 {
        render_completed_block(&h);
    }
    check(&h, false);
    let epoch = h
        .audio
        .as_ref()
        .unwrap()
        .status()
        .unwrap()
        .transport_epoch
        .load(Acquire);
    let imported = run_callback(
        &mut h,
        Request::TrackClipboard {
            project_generation: 0,
            revision: playing.state.revision,
            action: TrackClipboardAction::Import {
                source,
                before: None,
            },
        },
    );
    assert!(imported.error.is_none(), "{:?}", imported.error);
    let (applied, metadata) = h.applied(applied);
    assert_eq!(metadata.context.editor_revision, imported.state.revision);
    let added = imported.state.project.tracks().last().unwrap();
    assert_ne!(added.id(), track);
    assert_eq!(added.devices().len(), 4);
    for _ in 0..12 {
        render_completed_block(&h);
    }
    check(&h, true);
    let muted = run_callback(
        &mut h,
        Request::Edit(hex_project::TrackCommand::ToggleMute(added.id()).into()),
    );
    assert!(muted.error.is_none(), "{:?}", muted.error);
    assert_eq!(
        h.applied(applied).1.context.editor_revision,
        muted.state.revision
    );
    for _ in 0..12 {
        render_completed_block(&h);
    }
    check(&h, false);
    let status = h.audio.as_ref().unwrap().status().unwrap();
    assert!(status.playing.load(Acquire));
    assert_eq!(status.transport_epoch.load(Acquire), epoch);
}
