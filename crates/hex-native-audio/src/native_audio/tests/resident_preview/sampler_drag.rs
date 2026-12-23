//! Exercise held Sampler edits through the worker and the production callback.
use super::*;
use hex_engine::SamplerParameter;
use hex_project::{Command, Created, MidiCommand};
use hex_session::service::{
    SamplerAudition, SamplerDrag, SamplerEdit, SamplerLoadSlot, SamplerLoadTarget,
    SamplerParameterEdit, SamplerParameterOwner,
};

#[test]
fn sampler_drag_changes_the_next_hit_before_release_and_cancel_restores_it() {
    let _native = native_fixture();
    let files = Files::new();
    let mut h = ResidentHarness::new();
    assert!(h.next().error.is_none());
    let (mut applied, _) = h.applied(0);
    let added = h.run(Request::Edit(Command::from(MidiCommand::AddMidiTrack {
        name: "sampler".into(),
    })));
    let Some(Created::Track(track)) = added.created else {
        panic!("track")
    };
    applied = h.applied(applied).0;
    let path = files.wav(48_000, 1024);
    // Opposite polarities make the two possible attack transients unambiguous.
    let mut bytes = std::fs::read(&path).unwrap();
    for sample in bytes[44 + 512 * 2..].chunks_exact_mut(2) {
        sample.copy_from_slice(&(-8192_i16).to_le_bytes());
    }
    std::fs::write(&path, bytes).unwrap();
    let loaded = h.run(Request::LoadFirstSampler {
        request_id: 1,
        project_generation: 0,
        revision: added.state.revision,
        target: SamplerLoadTarget::Track {
            track,
            slot: SamplerLoadSlot::New(hex_project::InstrumentLoadPlacement::First),
        },
        path,
        cancel: Arc::new(AtomicBool::new(false)),
    });
    let device = loaded
        .state
        .project
        .track(track)
        .unwrap()
        .instrument()
        .unwrap()
        .id();
    applied = h.applied(applied).0;
    let input = Arc::new(hex_live_input::ComputerKeyboardInput::default());
    h.run(Request::PrepareComputerKeyboard {
        project_generation: 0,
        revision: loaded.state.revision,
        request_id: 2,
        track,
        input: Arc::clone(&input),
    });
    let (mut revision, metadata) = h.applied(applied);
    // Drain the complete 1024-frame one-shot before the next trigger.
    let hit = |h: &ResidentHarness, token| {
        input.set_key(0, Some((60, 127, token))).unwrap();
        let block = h.render();
        input.set_key(0, None).unwrap();
        for _ in 0..16 {
            h.render();
        }
        block[63][0]
    };
    let original = hit(&h, 1);
    assert!(original > 0.1);
    let preview = |parameter, value| SamplerAudition {
        context: metadata.context,
        device,
        edit: SamplerDrag::parameter(None, parameter, value),
    };
    for (token, parameter, value, expected) in [
        (2, SamplerParameter::AttackMs, 500., 0.),
        (3, SamplerParameter::StartFrame, 512., -original),
        (4, SamplerParameter::Gain, 0.5, original * 0.5),
    ] {
        h.service
            .audition_sampler_edit(Some(preview(parameter, value)));
        revision = h.applied(revision).0;
        let level = hit(&h, token);
        assert!(
            level != 0. && (level - expected).abs() < 0.005,
            "{parameter:?}: {level} vs {expected}"
        );
        h.service.audition_sampler_edit(None);
        revision = h.applied(revision).0;
        assert!((hit(&h, token + 10) - original).abs() < 1e-6);
    }
    let query = h.run(Request::QueryDeviceAutomationCloseSafety { request_id: 3 });
    assert_eq!(query.state.project, loaded.state.project);
    assert_eq!(query.state.revision, loaded.state.revision);
    h.service
        .audition_sampler_edit(Some(preview(SamplerParameter::Gain, 0.75)));
    revision = h.applied(revision).0;
    h.service
        .submit(Request::SamplerEdit(SamplerEdit::Parameter(
            SamplerParameterEdit {
                request_id: 4,
                project_generation: 0,
                revision: loaded.state.revision,
                owner: SamplerParameterOwner::Track(track),
                device,
                parameter: SamplerParameter::Gain,
                value: 0.5,
                cancel: Arc::new(AtomicBool::new(false)),
            },
        )))
        .unwrap();
    h.service.finish_sampler_audition();
    let committed = h.next();
    assert!(committed.error.is_none(), "{:?}", committed.error);
    h.service.retire_sampler_audition();
    revision = h.applied(revision).0;
    assert!((hit(&h, 20) - original * 0.5).abs() < 1e-6);
    assert_eq!(h.run(Request::Undo).state.project, loaded.state.project);
    revision = h.applied(revision).0;
    check_playing_pattern(&mut h, track, device, revision, original);
}

fn check_playing_pattern(
    h: &mut ResidentHarness,
    track: hex_project::TrackId,
    device: hex_project::DeviceId,
    mut revision: u64,
    original: f32,
) {
    use hex_project::{BeatTime, TrackCommand};
    let placed = h.run(Request::Edit(Command::from(MidiCommand::PlaceMidiClip {
        track,
        start: BeatTime::ZERO,
        length: BeatTime::ONE,
    })));
    let Some(Created::Clip(clip)) = placed.created else {
        panic!("clip")
    };
    revision = h.applied(revision).0;
    h.run(Request::Edit(Command::from(MidiCommand::AddMidiNote {
        clip,
        start: BeatTime::ZERO,
        duration: BeatTime::ONE,
        pitch: 60,
        channel: 0,
        velocity: 127,
    })));
    revision = h.applied(revision).0;
    h.run(Request::Edit(Command::from(TrackCommand::SetLoopRegion {
        start: 0,
        end: 2048,
        enabled: true,
    })));
    let (mut revision, metadata) = h.applied(revision);
    h.audio
        .as_mut()
        .unwrap()
        .control
        .command(PlaybackCommand::Play)
        .unwrap();
    // Fix the handoff position independently of worker scheduling.
    let apply_at = |h: &mut ResidentHarness, after, frame, preview| {
        let status = h.audio.as_ref().unwrap().status().unwrap();
        for _ in 0..32 {
            if status.position.load(Acquire) == frame {
                break;
            }
            h.render();
        }
        assert_eq!(status.position.load(Acquire), frame);
        h.service.audition_sampler_edit(preview);
        let deadline = Instant::now() + Duration::from_secs(2);
        while h.submitted.is_none_or(|(revision, _)| revision <= after) {
            h.pump();
            assert!(
                Instant::now() < deadline,
                "sampler preview was not submitted"
            );
            std::thread::yield_now();
        }
        h.applied(after).0
    };
    let next_hit = |h: &ResidentHarness| {
        let status = h.audio.as_ref().unwrap().status().unwrap();
        for _ in 0..=32 {
            // The acknowledgement can land mid-hit. Observe an onset triggered
            // wholly after installation, two blocks into the new iteration.
            if status.position.load(Acquire) == 0 {
                h.render();
                h.render();
                return h.render()[0][0];
            }
            h.render();
        }
        panic!("pattern stopped advancing");
    };
    assert_eq!(next_hit(h), original);
    let preview = |parameter, value| {
        Some(SamplerAudition {
            context: metadata.context,
            device,
            edit: SamplerDrag::parameter(None, parameter, value),
        })
    };
    // Gain must affect the voice already sounding, before another NoteOn.
    revision = apply_at(h, revision, 192, preview(SamplerParameter::Gain, 0.5));
    assert_eq!(h.render()[63][0], original * 0.5);
    assert_eq!(next_hit(h), original * 0.5);
    for (parameter, value, expected) in [
        (SamplerParameter::StartFrame, 512., -original),
        (SamplerParameter::StartFrame, 0., original),
        (SamplerParameter::AttackMs, 500., 0.),
    ] {
        revision = apply_at(h, revision, 192, preview(parameter, value));
        let level = next_hit(h);
        assert!(
            level != 0. && (level - expected).abs() < 0.005,
            "playing {parameter:?}: {level} vs {expected}"
        );
    }
    // Cancel just before wrap. The first restored onset and its successor
    // must both have exactly the original level, without a duplicate voice.
    apply_at(h, revision, 2048 - 64, None);
    assert_eq!(next_hit(h), original);
    assert_eq!(next_hit(h), original);
}
