use super::*;
use crate::native_callback_owner::{
    ErrorCallbackOwner, Guard, NativeCallbackOwner, NativeRetirement, reserve_native,
};
use hex_engine::{
    AudioArrangementInput, AudioCandidateOwner, AudioPreparationCustody, AudioStorageReservation,
    OwnedAudioInputs, OwnedAudioSource,
};
use hex_project::{Command, Created, Editor};
use std::time::Duration;

// Match the real native exclusive-output lease while these headless fixtures
// share the actual singleton lifecycle worker.
pub(crate) fn serial() -> std::sync::MutexGuard<'static, ()> {
    static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());
    SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
pub(crate) fn finish(retirement: &mut NativeRetirement) {
    let root = retirement.root();
    root.announce_retirement();
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    while !retirement.advance().unwrap() {
        assert!(
            std::time::Instant::now() < deadline,
            "lifecycle disposal did not finish"
        );
        std::thread::yield_now();
    }
    // These healthy headless fixtures manually drive terminal retirement without
    // a CPAL StreamOwner/Retire message. Wait for the real singleton executor's
    // idle observation before allowing another fixture's independent root. The
    // production path obtains this barrier by FIFO Retire adoption under Lease.
    while root.cleanup_scheduled() {
        assert!(
            std::time::Instant::now() < deadline,
            "executor retained old fixture job"
        );
        std::thread::yield_now();
    }
}

pub(crate) fn recover(
    control: &mut Control,
    ticket: &crate::AudioCandidateTicket,
) -> crate::AudioCandidateRecovery {
    let deadline = std::time::Instant::now() + Duration::from_secs(2);
    loop {
        control.reclaim();
        if let Some(ready) = control.recover_audio_candidate(ticket) {
            return ready;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "lifecycle recovery did not finish: {}",
            control.native_candidate_root().test_status()
        );
        std::thread::yield_now();
    }
}
pub(crate) fn candidate() -> Option<AudioCandidateOwner> {
    candidate_with_session(false).map(|(owner, _)| owner)
}
pub(super) fn candidate_with_session(
    with_session: bool,
) -> Option<(AudioCandidateOwner, Option<hex_project::ClipId>)> {
    candidate_with_context(with_session, None)
}
pub(crate) fn candidate_with_context(
    with_session: bool,
    context: Option<hex_engine::AudioSourceContext>,
) -> Option<(AudioCandidateOwner, Option<hex_project::ClipId>)> {
    if !hex_engine::audio_storage_constructor_layout_supported() {
        return None;
    }
    let mut editor = Editor::new(hex_project::Project::new(48_000).unwrap(), 16).unwrap();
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
    editor
        .execute(Command::from(
            hex_project::DeviceCommand::RemoveInstrument { track },
        ))
        .unwrap();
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
    for start in [0, 8] {
        editor
            .execute(Command::from(hex_project::ClipCommand::PlaceClip {
                track,
                asset,
                start,
                duration: 8,
                source_offset: 0,
                source_length: 8,
                looping: false,
            }))
            .unwrap();
    }
    let session_clip = if with_session {
        let Created::Scene(scene) = editor
            .execute(Command::from(hex_project::ClipCommand::AddScene {
                name: "audio scene".into(),
            }))
            .unwrap()
        else {
            panic!("scene")
        };
        let Created::SessionClip(clip) = editor
            .execute(Command::from(
                hex_project::ClipCommand::CreateSessionAudioClip {
                    track,
                    scene,
                    name: "audio clip".into(),
                    asset,
                    source_start: 2,
                    source_end: 6,
                },
            ))
            .unwrap()
        else {
            panic!("session clip")
        };
        Some(clip)
    } else {
        None
    };
    let frames = if with_session {
        (0..8)
            .map(|index| [0.25 + 0.01 * index as f32; 2])
            .collect()
    } else {
        vec![[0.25; 2]; 8]
    };
    let source = OwnedAudioSource::try_resident(48_000, frames).ok().unwrap();
    let bank = OwnedAudioInputs::try_new(
        vec![(asset, source)],
        AudioStorageReservation {
            allocation_items: 64,
            handle_obligations: 256,
            max_prepared_data_bytes: usize::MAX,
            max_construction_data_bytes: usize::MAX,
            caller_retained_bytes: 0,
            caller_construction_bytes: 0,
        },
    )
    .ok()
    .unwrap();
    let mut custody = AudioPreparationCustody::try_new_on_control().unwrap();
    let input =
        AudioArrangementInput::new(editor.project(), 11, bank).with_audio_prepared_revision();
    let input = if let Some(context) = context {
        input.with_source_context(context)
    } else {
        input
    };
    let token = custody.begin_input_on_control(input).ok().unwrap();
    Some((
        match AudioCandidateOwner::try_new_on_control(custody, token) {
            Ok(owner) => owner,
            Err(refusal) => {
                let reason = format!("{:?}", refusal.reason);
                drop(refusal);
                panic!("actual candidate constructor refused: {reason}");
            }
        },
        session_clip,
    ))
}
pub(crate) fn anchored() -> (
    Control,
    Guard<NativeCallbackOwner>,
    Guard<ErrorCallbackOwner>,
    NativeRetirement,
) {
    let (mut control, callback) = channel(48_000).unwrap();
    let (data, errors, terminals) = reserve_native(callback, Arc::clone(&control.status));
    let retirement = NativeRetirement::new(terminals, control.native_candidate_root());
    control.enable_native_custody().unwrap();
    (control, data, errors, retirement)
}
#[cfg(feature = "allocation-probe")]
pub(crate) fn pair() -> crate::CandidateDomain {
    let mut runtime =
        hex_stream::StreamRuntime::new(hex_stream::StreamConfig::with_pool_pages(4), vec![])
            .unwrap();
    runtime.wait_until_ready(Duration::from_secs(2)).unwrap();
    runtime.split().ok().unwrap()
}

pub(crate) fn stage_eligible_for_test(
    control: &mut Control,
    mut owner: AudioCandidateOwner,
) -> crate::AudioCandidateTicket {
    let ledger = hex_engine::AudioStorageLedgerReservation {
        data_rows: 4096,
        handle_rows: 2048,
        root_rows: 1,
        max_retained_bytes: 96 * 1024 * 1024,
        max_construction_peak_bytes: 96 * 1024 * 1024,
    };
    let summary = owner.seal_constructor_on_control(ledger).unwrap();
    let limits = crate::AudioCandidatePublicationReservation {
        runtime_slots: 3,
        archive_slots: 3,
        member_rows: summary.member_rows.checked_mul(3).unwrap(),
        transfer_rows: summary.transfer_rows.checked_mul(3).unwrap(),
        receipt_rows: 4,
        data_rows: ledger.data_rows,
        handle_rows: ledger.handle_rows,
        max_retained_data_bytes: ledger.max_retained_bytes,
        max_construction_peak_data_bytes: ledger.max_construction_peak_bytes,
    };
    let _ = control.configure_audio_candidate_publication(limits);
    control
        .stage_eligible_audio_candidate(owner, vec![], PublicationPolicy::InheritRuntime, 0)
        .ok()
        .unwrap()
}
