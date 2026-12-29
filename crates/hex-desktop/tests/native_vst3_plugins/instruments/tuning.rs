use super::*;
use hex_session::tuning_gesture::{TuningGestureKey, TuningGestureRequest};

#[test]
#[ignore = "requires explicit source-bound SDK receipts"]
fn pitch_edits_survive_release_with_hosted_and_sample_instruments() {
    const CHILD: &str = "HEX_DESKTOP_TEST_PITCH_CHILD";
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
    let mut h = ResidentHarness::with_plugins(
        host(),
        Some(EffectPresentation {
            input_frames: 0,
            output_frames: 512,
        }),
    );
    assert!(h.next().error.is_none());
    let (mut applied, _) = h.applied(0);
    let files = Files::new();
    for i in 0..4 {
        let added = h.run(Request::Edit(Command::from(
            hex_project::MidiCommand::AddMidiTrack {
                name: format!("pitch {i}"),
            },
        )));
        let Some(Created::Track(track)) = added.created else {
            panic!("track");
        };
        (applied, _) = h.applied(applied);
        let installed = if i == 0 {
            h.run(Request::LoadFirstSampler {
                request_id: 1,
                project_generation: 0,
                revision: added.state.revision,
                target: hex_session::service::SamplerLoadTarget::Track {
                    track,
                    slot: hex_session::service::SamplerLoadSlot::New(
                        hex_project::InstrumentLoadPlacement::First,
                    ),
                },
                path: files.wav(48_000, 8192),
                cancel: Arc::new(AtomicBool::new(false)),
            })
        } else {
            h.service
                .submit(Request::InsertPluginEffect(request(
                    &added.state,
                    PluginEffectDestination::Instrument(track),
                )))
                .unwrap();
            terminal(&mut h)
        };
        assert!(installed.error.is_none(), "{:?}", installed.error);
        (applied, _) = h.applied(applied);
    }
    let imported = h.run(Request::Import(files.constant_wav(
        "recording.wav",
        48_000,
        96_000,
        &[256, 256],
    )));
    (applied, _) = h.applied(applied);
    let track = imported.state.project.tracks().last().unwrap().id();
    let mut insert = request(&imported.state, PluginEffectDestination::Track(track));
    insert.selection = signed_effect_selection("tail").into();
    let class = vst3_class(&insert.selection);
    h.run(Request::InsertPluginEffect(insert));
    let accepted = terminal(&mut h);
    assert!(accepted.error.is_none(), "{:?}", accepted.error);
    let metadata;
    (applied, metadata) = h.applied(applied);
    let device = accepted.state.project.track(track).unwrap().devices()[0].id();
    let query = hex_session::service::PluginParameterQuery {
        context: metadata.context,
        device,
        output_identity: h.audio.as_ref().unwrap().control.output_identity().unwrap(),
        request_id: 1,
        page_first: None,
    };
    h.run(Request::QueryPluginParameters(query));
    let rows = h.next().plugin_parameters.unwrap().rows.unwrap();
    let id = rows[0].id;
    let points = [(BeatTime::ZERO, 0.0), (BeatTime::ONE, 1.0)]
        .into_iter()
        .map(|(beat, value)| hex_project::AutomationPoint {
            beat,
            value: hex_project::AutomationValue::new(value).unwrap(),
            outgoing: hex_project::AutomationInterpolation::Linear,
        })
        .collect();
    h.run(Request::DeviceAutomation {
        track: None,
        project_generation: 0,
        revision: accepted.state.revision,
        device,
        target: hex_project::DeviceAutomationTarget::Vst3 { parameter: id },
        vst3_class: Some(class),
        points,
    });
    (applied, _) = h.applied(applied);
    for (token, playing) in [(1, false), (2, true)] {
        if playing {
            h.audio
                .as_mut()
                .unwrap()
                .control
                .command(PlaybackCommand::Play)
                .unwrap();
            for _ in 0..4 {
                h.render_plugin_block();
            }
        }
        let key = TuningGestureKey {
            generation: 0,
            token,
        };
        let begin = h.run(Request::TuningGesture(TuningGestureRequest::Begin { key }));
        assert!(begin.tuning_gesture_ack.as_ref().unwrap().accepted);
        let original = begin.state.project.tuning();
        let mut scale = original.scale();
        assert!(scale.move_degree(1, if playing { 135.0 } else { 115.0 }));
        let tuning =
            hex_tuning::ProjectTuning::new(true, scale, hex_tuning::Audition::default()).unwrap();
        let change = h.run(Request::TuningGesture(TuningGestureRequest::Change {
            key,
            sequence: 1,
            tuning,
        }));
        let ack = change.tuning_gesture_ack.unwrap();
        assert!(ack.accepted, "preview refused {ack:?}");
        (applied, _) = h.applied(applied);
        let commit = h.run(Request::TuningGesture(TuningGestureRequest::Commit {
            key,
            sequence: 2,
            tuning,
        }));
        let ack = commit.tuning_gesture_ack.unwrap();
        assert!(ack.accepted, "commit refused {ack:?}");
        (applied, _) = h.applied(applied);
        assert_eq!(commit.state.project.tuning(), tuning);
        assert_eq!(commit.state.revision, begin.state.revision + 1);
        let document = hex_storage::encode(&commit.state.project).unwrap();
        assert_eq!(hex_storage::decode(&document).unwrap().tuning(), tuning);
        assert_eq!(h.run(Request::Undo).state.project.tuning(), original);
        (applied, _) = h.applied(applied);
        assert_eq!(h.run(Request::Redo).state.project.tuning(), tuning);
        (applied, _) = h.applied(applied);
    }
}
