use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
#[test]
fn group_tracks_admit_compilation_and_supported_native_preparation() {
    use hex_project::{Command, Created, Editor, Project, TrackSelectionIds};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 8).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(hex_project::TrackCommand::AddTrack {
            name: "child".into(),
        }))
        .unwrap()
    else {
        panic!("track")
    };
    assert!(validate_constructor_project(editor.project()).is_ok());
    assert!(crate::compile::project(editor.project(), &Default::default()).is_ok());
    editor
        .execute(Command::from(hex_project::TrackCommand::GroupTracks {
            tracks: TrackSelectionIds::new(&[track]).unwrap(),
            name: "group".into(),
        }))
        .unwrap();
    assert!(validate_constructor_project(editor.project()).is_ok());
    assert!(crate::compile::project(editor.project(), &Default::default()).is_ok());
    let effects = hex_devices::native_registry().unwrap();
    assert!(validate_constructor_project_with_effects(editor.project(), Some(&effects)).is_ok());
}
#[test]
fn rooted_bank_reservation_refusal_preserves_exact_bank_then_success_transfers_once() {
    if !constructor_supported("rooted_preparation_input") {
        return;
    }
    for streamed in [false, true] {
        let (project, bank, _) = arrangement_clip_tests::fixture(streamed, false, 2);
        let identity = bank.test_bank_identity();
        let mut bank = Some(bank);
        let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
        let context = AudioSourceContext {
            project_generation: 7,
            editor_revision: 42,
        };
        let refusal = custody
            .begin_prepared_revision_in_place_on_control(&project, 0, context, &mut bank)
            .err()
            .unwrap();
        assert_eq!(refusal.reason, AudioStorageError::SourceMismatch);
        assert_eq!(bank.as_ref().unwrap().test_bank_identity(), identity);
        assert_eq!(custody.phase(), AudioPreparationPhase::Vacant);
        let token = custody
            .begin_prepared_revision_in_place_on_control(&project, 11, context, &mut bank)
            .unwrap();
        assert!(bank.is_none());
        assert_eq!(
            custody.bank.as_ref().unwrap().test_bank_identity(),
            identity
        );
        assert_eq!(custody.source_context(), Some(context));
        let mut draft = crate::AudioCandidateDraft::new_on_control();
        draft.prepare_on_control(&custody, &token).unwrap();
        let mut custody = Some(custody);
        let mut token = Some(token);
        let mut owner = None;
        draft
            .finish_on_control(&mut custody, &mut token, &mut owner)
            .unwrap();
        assert!(custody.is_none() && token.is_none());
        let mut owner = owner.unwrap();
        owner.dispose_on_control().unwrap();
        assert_eq!(
            owner
                .recover_inputs_on_control()
                .unwrap()
                .test_bank_identity(),
            identity
        );
    }
}
#[test]
fn rooted_bank_survives_reservation_unwind_and_partial_constructor_failure() {
    if !constructor_supported("rooted_preparation_unwind") {
        return;
    }
    struct Payload(Arc<AtomicUsize>);
    impl Drop for Payload {
        fn drop(&mut self) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }
    let (project, bank, _) = arrangement_clip_tests::fixture(false, false, 2);
    let identity = bank.test_bank_identity();
    let mut bank = Some(bank);
    let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
    let context = AudioSourceContext {
        project_generation: 2,
        editor_revision: 9,
    };
    let drops = Arc::new(AtomicUsize::new(0));
    let payload = drops.clone();
    assert_eq!(
        custody
            .begin_prepared_revision_with(&project, 11, context, &mut bank, || {
                std::panic::panic_any(Payload(payload))
            })
            .err()
            .unwrap()
            .reason,
        AudioStorageError::UnknownStorage
    );
    assert_eq!(bank.as_ref().unwrap().test_bank_identity(), identity);
    assert_eq!(custody.phase(), AudioPreparationPhase::FailedIncomplete);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    let first = custody.first_panic.as_ref().unwrap().as_ref() as *const dyn Any as *const ();
    assert!(
        custody
            .begin_prepared_revision_in_place_on_control(&project, 11, context, &mut bank)
            .is_err()
    );
    custody.close_on_control();
    custody.cleanup_on_control();
    assert_eq!(
        custody.first_panic.as_ref().unwrap().as_ref() as *const dyn Any as *const (),
        first
    );
    assert_eq!(bank.as_ref().unwrap().test_bank_identity(), identity);
    drop(custody);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
    let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
    custody.panic_after = Some(1);
    let token = custody
        .begin_prepared_revision_in_place_on_control(&project, 11, context, &mut bank)
        .unwrap();
    assert!(bank.is_none());
    assert!(custody.matches(&token));
    assert_eq!(custody.phase(), AudioPreparationPhase::FailedIncomplete);
    assert_eq!(
        custody.bank.as_ref().unwrap().test_bank_identity(),
        identity
    );
    custody.close_on_control();
    custody.cleanup_on_control();
    assert!(custody.recover_on_control(&token).is_none());
    assert_eq!(
        custody.bank.as_ref().unwrap().test_bank_identity(),
        identity
    );
}
fn constructor_supported(test: &str) -> bool {
    if crate::pcm_arc::native_layout_known() {
        eprintln!("hex preparation evidence: {test}; branch=supported-constructor");
        return true;
    }
    let frames = vec![[0.0; 2]; 8];
    let pointer = frames.as_ptr();
    let refusal = OwnedAudioSource::try_resident(48_000, frames)
        .err()
        .unwrap();
    assert_eq!(refusal.reason, AudioStorageError::UnsupportedConstructor);
    assert_eq!(refusal.frames.as_ptr(), pointer);
    eprintln!(
        "hex preparation evidence: {test}; branch=unsupported-refusal; original-owner=preserved"
    );
    false
}
pub(super) fn fixture(clips: usize) -> (hex_project::Project, OwnedAudioInputs) {
    use hex_project::{Command, Created, Editor, Project};
    let mut editor = Editor::new(Project::new(48_000).unwrap(), 32).unwrap();
    let Created::Track(track) = editor
        .execute(Command::from(
            hex_project::TrackCommand::InsertTrackWithDevice {
                name: "audio".into(),
                before_track: None,
                slot: hex_project::TrackDeviceSlot::Instrument,
                state: hex_project::default_instrument_state().expect("fixture instrument state"),
            },
        ))
        .unwrap()
    else {
        panic!("track")
    };
    let Created::Asset(asset) = editor
        .execute(Command::from(hex_project::ClipCommand::AddAsset {
            path: "audio.wav".into(),
            sample_rate: 48_000,
            frames: 8,
        }))
        .unwrap()
    else {
        panic!("asset")
    };
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::RemoveInstrument { track },
        ))
        .unwrap();
    for n in 0..clips {
        editor
            .execute(Command::from(hex_project::ClipCommand::PlaceClip {
                track,
                asset,
                start: n as u64 * 8,
                duration: 8,
                source_offset: 0,
                source_length: 8,
                looping: false,
            }))
            .unwrap();
    }
    let source = OwnedAudioSource::try_resident(48_000, vec![[0.25; 2]; 8]);
    let source = match source {
        Ok(source) => source,
        Err(error) => {
            assert_eq!(error.reason, AudioStorageError::UnsupportedConstructor);
            // Tests calling this fixture are gated on actual constructor support.
            panic!("supported fixture constructor refused");
        }
    };
    let inputs = OwnedAudioInputs::try_new(
        vec![(asset, source)],
        AudioStorageReservation {
            allocation_items: 8,
            handle_obligations: 16, // caller reserve includes fixed inventory handles
            max_prepared_data_bytes: usize::MAX,
            max_construction_data_bytes: usize::MAX,
            caller_retained_bytes: 0,
            caller_construction_bytes: 0,
        },
    )
    .unwrap_or_else(|_| panic!("input reservation"));
    (editor.project().clone(), inputs)
}
#[test]
fn every_late_alias_failure_recovers_exact_original_bank_and_live_caller_tokens() {
    if !constructor_supported("every_late_alias_failure") {
        return;
    }
    for after in 0..3 {
        let (project, mut bank) = fixture(3);
        let source = bank
            .source_token(project.assets().next().unwrap().id())
            .unwrap();
        let alias = bank.alias_on_control(&source).unwrap();
        let pointer = bank.sources.as_ptr();
        let capacity = bank.sources.capacity();
        let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
        custody.fail_after = Some(after);
        let token = custody
            .begin_arrangement_on_control(&project, 1, bank)
            .unwrap_or_else(|_| panic!("preflight"));
        assert_eq!(custody.phase(), AudioPreparationPhase::Cleaning);
        assert_eq!(custody.installed_source_bindings(), after + 1);
        assert!(custody.recover_on_control(&token).is_none());
        custody.cleanup_on_control();
        let bank = custody.recover_on_control(&token).unwrap();
        assert_eq!(bank.sources.as_ptr(), pointer);
        assert_eq!(bank.sources.capacity(), capacity);
        assert_eq!(bank.owning_handle_count(), 2);
        assert!(bank.source_view(&source).is_ok());
        assert!(bank.source_view(&alias).is_ok());
        assert!(custody.recover_on_control(&token).is_none());
    }
    eprintln!(
        "hex preparation evidence: every_late_alias_failure; supported-controls=completed; aliases=3"
    );
}
#[test]
fn capacity_and_generation_refusals_preserve_original_owner_and_tokens() {
    if !constructor_supported("capacity_and_generation_refusal") {
        return;
    }
    let (project, mut bank) = fixture(2);
    let token = bank
        .source_token(project.assets().next().unwrap().id())
        .unwrap();
    let pointer = bank.sources.as_ptr();
    bank.reservation.handle_obligations = 1;
    let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
    let refusal = custody
        .begin_arrangement_on_control(&project, 1, bank)
        .err()
        .unwrap();
    assert_eq!(refusal.reason, AudioStorageError::Capacity);
    assert_eq!(refusal.inputs.sources.as_ptr(), pointer);
    assert!(refusal.inputs.source_view(&token).is_ok());
    let refusal = custody
        .begin_arrangement_on_control(&project, 0, refusal.inputs)
        .err()
        .unwrap();
    assert_eq!(refusal.reason, AudioStorageError::SourceMismatch);
    assert_eq!(refusal.inputs.sources.as_ptr(), pointer);
    assert_eq!(custody.phase(), AudioPreparationPhase::Vacant);
    eprintln!(
        "hex preparation evidence: capacity_and_generation_refusal; supported-controls=completed"
    );
}
#[test]
fn construction_panic_retains_bank_partial_aliases_and_first_payload_without_retry() {
    if !constructor_supported("construction_panic_retention") {
        return;
    }
    let (project, bank) = fixture(3);
    let pointer = bank.sources.as_ptr();
    let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
    custody.panic_after = Some(1);
    let token = custody
        .begin_arrangement_on_control(&project, 1, bank)
        .unwrap_or_else(|_| panic!("preflight"));
    assert_eq!(custody.phase(), AudioPreparationPhase::FailedIncomplete);
    assert_eq!(custody.installed_source_bindings(), 2);
    assert_eq!(custody.bank.as_ref().unwrap().sources.as_ptr(), pointer);
    let payload = custody.first_panic.as_ref().unwrap().as_ref() as *const dyn Any;
    custody.cleanup_on_control();
    assert!(!custody.cancel(&token));
    assert!(custody.recover_on_control(&token).is_none());
    assert!(std::ptr::eq(
        payload,
        custody.first_panic.as_ref().unwrap().as_ref()
    ));
    assert_eq!(custody.installed_source_bindings(), 2);
    eprintln!(
        "hex preparation evidence: construction_panic_retention; supported-controls=completed"
    );
}
#[test]
fn actual_slot_destructor_panic_tombstone_retains_remaining_alias_and_bank() {
    if !constructor_supported("actual_slot_destructor_panic") {
        return;
    }
    let (project, bank) = fixture(2);
    let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
    let token = custody
        .begin_arrangement_on_control(&project, 1, bank)
        .unwrap_or_else(|_| panic!("preflight"));
    let count = Arc::new(AtomicUsize::new(0));
    let observed = Arc::clone(&count);
    let thread = std::thread::current().id();
    custody.slots[0].probe = Some(DropProbe(Some(Box::new(move || {
        assert_eq!(std::thread::current().id(), thread);
        observed.fetch_add(1, Ordering::Relaxed);
        panic!("actual owned slot field destructor");
    }))));
    assert!(custody.cancel(&token));
    custody.cleanup_on_control();
    assert_eq!(custody.phase(), AudioPreparationPhase::FailedIncomplete);
    assert_eq!(custody.slots[0].disposal, Disposal::Pending);
    assert!(custody.slots[1].owner.is_some());
    assert!(custody.bank.is_some());
    assert!(custody.first_panic.is_some());
    custody.cleanup_on_control();
    assert_eq!(count.load(Ordering::Relaxed), 1);
    assert!(custody.recover_on_control(&token).is_none());
    eprintln!(
        "hex preparation evidence: actual_slot_destructor_panic; supported-controls=completed; destructor-count=1"
    );
}
#[test]
fn grouped_origins_recover_original_bank_after_late_alias_failure_or_cancel() {
    use hex_project::{Command, Editor};
    assert!(crate::pcm_arc::native_layout_known());
    for fail in [false, true] {
        let (project, bank) = fixture(2);
        let identity = bank.test_bank_identity();
        let source = bank
            .source_token(project.assets().next().unwrap().id())
            .unwrap();
        let ids = project.tracks()[0]
            .clips()
            .iter()
            .map(|clip| clip.id())
            .collect();
        let mut editor = Editor::new(project, 8).unwrap();
        editor
            .execute(Command::from(hex_project::ClipCommand::GroupClips(ids)))
            .unwrap();
        let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
        custody.fail_after = fail.then_some(0);
        let token = custody
            .begin_arrangement_on_control(editor.project(), 1, bank)
            .unwrap_or_else(|_| panic!("grouped preflight"));
        assert!(custody.slots[0].prepared_origin.is_some());
        assert!(custody.slots[0].owner.is_some());
        assert_eq!(custody.resident_pcm_capacity_frames().unwrap(), 24);
        if fail {
            assert_eq!(custody.phase(), AudioPreparationPhase::Cleaning);
        } else {
            assert_eq!(custody.phase(), AudioPreparationPhase::ArrangementSources);
            assert!(custody.cancel(&token));
        }
        let caller = std::thread::current().id();
        custody.slots[0].probe = Some(DropProbe(Some(Box::new(move || {
            assert_eq!(std::thread::current().id(), caller);
        }))));
        custody.cleanup_on_control();
        assert!(custody.slots[0].prepared_origin.is_none());
        assert!(custody.slots[0].owner.is_none());
        let recovered = custody.recover_on_control(&token).unwrap();
        assert_eq!(recovered.test_bank_identity(), identity);
        assert!(recovered.source_view(&source).is_ok());
    }
}
