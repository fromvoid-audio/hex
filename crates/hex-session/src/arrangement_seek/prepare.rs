//! Headless and resident preroll preparation dispatch for Arrangement seeks.

use super::types::{ArrangementSeekMode, ArrangementSeekSpec};
use super::worker::ResidentWork;
use hex_engine::{ArrangementPrerollError, SessionPlayback, playback::Playback};
use std::sync::{Arc, atomic::AtomicBool};

pub(super) fn prepare(
    spec: ArrangementSeekSpec,
    cancelled: &AtomicBool,
) -> Result<Playback, ArrangementPrerollError> {
    match spec.mode {
        ArrangementSeekMode::SectionLoop(region)
            if !region.enabled()
                || spec.destination_frame != region.start()
                || !spec.start_playing =>
        {
            Err(ArrangementPrerollError::CandidatePositionMismatch)
        }
        ArrangementSeekMode::LinearArrangement => {
            let runtime = SessionPlayback::prepare_arrangement_preroll_from_revision(
                Arc::clone(&spec.prepared_revision),
                spec.destination_frame,
                spec.work_budget_frames,
                spec.start_playing,
                cancelled,
            )?;
            Playback::from_arrangement_preroll(runtime)
        }
        ArrangementSeekMode::HistoryPreservingInteractive => {
            let runtime = SessionPlayback::prepare_history_preserving_arrangement_preroll(
                Arc::clone(&spec.prepared_revision),
                None,
                spec.destination_frame,
                spec.work_budget_frames,
                spec.start_playing,
                cancelled,
            )?;
            Playback::from_interactive_arrangement_preroll(runtime)
        }
        ArrangementSeekMode::Interactive => {
            let runtime = SessionPlayback::prepare_interactive_arrangement_preroll_from_revision_with_note_chase(
                Arc::clone(&spec.prepared_revision),
                spec.destination_frame,
                spec.work_budget_frames,
                spec.start_playing,
                spec.note_chase,
                cancelled,
            )?;
            Playback::from_interactive_arrangement_preroll(runtime)
        }
        ArrangementSeekMode::SectionLoop(region) => Playback::from_interactive_arrangement_preroll(
            SessionPlayback::prepare_section_arrangement_preroll_with_note_chase(
                Arc::clone(&spec.prepared_revision),
                None,
                region,
                spec.work_budget_frames,
                spec.note_chase,
                cancelled,
            )?,
        ),
    }
}

pub(super) fn prepare_resident(
    spec: &ArrangementSeekSpec,
    resident: ResidentWork,
    cancelled: &AtomicBool,
) -> Result<Playback, ArrangementPrerollError> {
    let result = if let Some((sources, prepare)) = &resident.files {
        prepare(crate::service::ResidentFileSeekRequest {
            spec,
            resources: &resident.resources,
            sources,
            cancelled,
        })
    } else {
        let runtime = match spec.mode {
            ArrangementSeekMode::LinearArrangement => Err(
                ArrangementPrerollError::MediaPreparation(
                    "resident seek requires an interactive runtime policy",
                ),
            ),
            ArrangementSeekMode::HistoryPreservingInteractive => {
                SessionPlayback::prepare_history_preserving_arrangement_preroll(
                    Arc::clone(&spec.prepared_revision),
                    Some(&resident.resources),
                    spec.destination_frame,
                    spec.work_budget_frames,
                    spec.start_playing,
                    cancelled,
                )
            }
            ArrangementSeekMode::SectionLoop(region) => {
                SessionPlayback::prepare_section_arrangement_preroll_with_note_chase(
                    Arc::clone(&spec.prepared_revision),
                    Some(&resident.resources),
                    region,
                    spec.work_budget_frames,
                    spec.note_chase,
                    cancelled,
                )
            }
            ArrangementSeekMode::Interactive => {
                SessionPlayback::prepare_interactive_arrangement_preroll_with_device_resources_and_note_chase(
                    Arc::clone(&spec.prepared_revision),
                    &resident.resources,
                    spec.destination_frame,
                    spec.work_budget_frames,
                    spec.start_playing,
                    spec.note_chase,
                    cancelled,
                )
            }
        };
        // Keep one large constructor Result live, matching the existing preroll stack contract.
        runtime.and_then(Playback::from_interactive_arrangement_preroll)
    };
    drop(resident);
    result
}
