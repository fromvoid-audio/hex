//! Admission helpers for fresh, history-preserving and quantized Arrangement seeks.
//!
//! Preroll runs on the session service worker. This module only validates the
//! exact source and captures a control-side runtime fence; it never prepares a
//! graph or touches the audio callback.

mod admission;
mod lifecycle;
#[cfg(all(test, feature = "ui-test-support"))]
pub(super) use admission::LAST_SEEK_RETIREMENT;
use admission::*;
pub(super) use admission::{
    LaunchPoint, PendingSeek, SeekIntent, SeekKind, SeekStage, audio_ready_for_seek,
    resolve_prepared_seek_terminal,
};
use hex_audio::prepared::{FreshRuntimeCancellationResult, FreshRuntimeFence};
use hex_session::arrangement_seek::{ArrangementSeekResult, ArrangementSeekSubmitError};
use hex_session::service::DevicePreviewIdentity;
use std::sync::Arc;

#[cfg(all(test, not(feature = "ui-test-support")))]
#[path = "arrangement_seek_unit_tests.rs"]
mod unit_tests;

use super::{EditorView, PendingPlayback};
use std::sync::atomic::Ordering::Acquire;

impl EditorView {
    fn seek_context_is_current(
        &self,
        generation: u64,
        revision: u64,
        recovery: Option<u64>,
        kind: SeekKind,
    ) -> bool {
        (self.mode == super::EditorMode::Arrangement
            || recovery.is_some()
            || matches!(kind, SeekKind::LatencyRestore))
            && self.project_generation == generation
            && self
                .state
                .as_ref()
                .is_some_and(|state| state.revision == revision)
            && !self.any_recording_blocks_edits()
            && !self.persistence.opening_project
            && !self.persistence.close_prompt_open
            && self.audio_pub.recovery.permits_seek(recovery)
            && !self.device_panel.gesture.has_pending_terminal()
            && self.device_panel.gesture_barriers.is_empty()
            && self.settings.tuning.client.snapshot().is_none()
            && self
                .audio
                .as_ref()
                .is_some_and(|audio| audio_ready_for_seek(&audio.control))
    }

    fn active_seek_preview(&self) -> Option<DevicePreviewIdentity> {
        let state = self.state.as_ref()?;
        let snapshot = self.device_panel.gesture.snapshot()?;
        (!self.device_panel.gesture.has_pending_terminal()
            && snapshot.key.generation == self.project_generation)
            .then_some(DevicePreviewIdentity {
                project_generation: self.project_generation,
                canonical_revision: state.revision,
                key: snapshot.key,
                sequence: snapshot.sequence,
            })
    }

    // A preview seek remains a preview, even after its fresh runtime applies.
    // In particular, None must never admit a tuning/device preview as canonical.
    fn seek_source_is_current(
        &self,
        generation: u64,
        revision: u64,
        preview: Option<DevicePreviewIdentity>,
        recovery: Option<u64>,
        kind: SeekKind,
    ) -> bool {
        self.seek_context_is_current(generation, revision, recovery, kind)
            && self.worker_requests_pending == 0
            && self.pending_requests.is_empty()
            && match preview {
                Some(identity) => self.active_seek_preview() == Some(identity),
                None => {
                    self.device_panel.gesture.snapshot().is_none()
                        && !self.device_gesture_pending()
                        && self
                            .audio_pub
                            .audible_playback
                            .as_ref()
                            .is_some_and(|audible| {
                                audible.device_preview_identity.is_none()
                                    && audible.tuning_preview_identity.is_none()
                                    && audible.clip_preview_identity.is_none()
                            })
                }
            }
    }

    pub(super) fn pending_seek_source_is_current(&self, pending: &PendingSeek) -> bool {
        match pending.kind {
            SeekKind::CommittedLocator { source, .. } => {
                // A fast callback may install the candidate before the worker's
                // result reports its audio revision. Keep only the pending scalar
                // correlation in that interval; the callback fence still decides
                // whether the worker's candidate can actually be installed.
                (pending.stage == SeekStage::Preparing
                    && self.committed_locator_seek_context_is_current(source))
                    || self.committed_locator_seek_source_is_current(source)
                    || self.native_seek_applied_source(pending).is_some()
            }
            _ => self.seek_source_is_current(
                pending.project_generation,
                pending.project_revision,
                pending.device_preview_identity,
                pending.recovery_generation,
                pending.kind,
            ),
        }
    }

    pub(super) fn seek_publication_is_current(
        &self,
        request_id: u64,
        preview: Option<DevicePreviewIdentity>,
    ) -> bool {
        self.audio_pub.prepared_seek.as_ref().is_some_and(|pending| {
            pending.request_id == request_id
                && pending.native_output_identity.is_none_or(|identity| {
                    self.audio.as_ref().and_then(|audio| audio.control.output_identity()) == Some(identity)
                })
                // This predicate is ONLY applied-metadata eligibility, not
                // publication admission. Invalidation can lose the callback
                // CAS, and Complete can precede applied/rejected telemetry.
                // Keep the Published source eligible until actual terminal
                // promotion proves which runtime was installed or returned.
                && matches!(pending.stage, SeekStage::Published { .. })
                && pending.device_preview_identity == preview
                && (self.native_seek_applied_source(pending).is_some()
                    || self.pending_seek_source_is_current(pending))
        }) || (preview.is_none()
            && self.audio_pub.recovery.prepared_request() == Some(request_id)
            && self.state.as_ref().is_some_and(|state| {
                self.seek_source_is_current(
                    self.project_generation,
                    state.revision,
                    None,
                    self.audio_pub.recovery.generation(),
                    SeekKind::Fresh,
                )
            }))
    }

    /// Applied source correlation survives cancellation of musical intent. Retain only the
    /// existing scalar native slot until its protected metadata arrives; stale previews and
    /// superseded outputs/sources must never keep that slot alive.
    pub(super) fn native_seek_applied_source(&self, pending: &PendingSeek) -> Option<(u64, u64)> {
        let SeekStage::Published { audio_revision } = pending.stage else {
            return None;
        };
        let audio = self.audio.as_ref()?;
        if pending.prepared_revision.is_some()
            || pending.native_output_identity.is_none()
            || pending.native_output_identity != audio.control.output_identity()
            || pending.project_generation != self.project_generation
            || match pending.kind {
                SeekKind::CommittedLocator { source, .. } => self
                    .committed_locator_seek_ack_view(source)
                    .is_none_or(|state| state.revision != pending.project_revision),
                _ => self.state.as_ref()?.revision != pending.project_revision,
            }
            || audio.control.status()?.applied_revision.load(Acquire) != audio_revision
            || pending
                .device_preview_identity
                .is_some_and(|identity| self.active_seek_preview() != Some(identity))
        {
            return None;
        }
        Some((pending.request_id, audio_revision))
    }

    pub(super) fn current_seek_requires_preroll(&self) -> Option<bool> {
        let candidate = self.audio_pub.audible_playback.as_ref()?;
        let (audio, state) = match self.audio_pub.document_audio_mode {
            hex_session::DocumentAudioMode::Resident => {
                return candidate.worker_requires_preroll.or_else(|| {
                    candidate
                        .prepared_revision
                        .as_ref()
                        .map(|prepared| prepared.arrangement_seek_requires_preroll())
                });
            }
            hex_session::DocumentAudioMode::VerifiedStreaming => {
                (self.audio.as_ref()?, self.state.as_ref()?)
            }
        };
        let status = audio.control.status()?;
        let applied_revision = status.applied_revision.load(Acquire);
        let verified_candidate_is_applied =
            verified_audio_candidate_is_current(VerifiedSeekCandidateContext {
                client_mode: audio.mode,
                output_identity: audio.control.output_identity(),
                candidate_audio_revision: candidate.audio_revision,
                applied_audio_revision: applied_revision,
                candidate_generation: candidate.project_generation,
                current_generation: self.project_generation,
                candidate_project_revision: candidate.state.revision,
                current_project_revision: state.revision,
                applied_project_revision: self.audio_pub.applied_project_revision,
                has_prepared_revision: candidate.prepared_revision.is_some(),
                is_canonical_candidate: candidate.seek_request_id.is_none()
                    && candidate.device_preview_identity.is_none()
                    && candidate.tuning_preview_identity.is_none()
                    && candidate.clip_preview_identity.is_none(),
            });
        seek_requires_preroll_for_mode(
            self.audio_pub.document_audio_mode,
            candidate.prepared_revision.as_ref(),
            verified_candidate_is_applied,
        )
    }

    pub(super) fn current_preroll_source(
        &self,
    ) -> Option<(Option<Arc<hex_engine::PreparedRevision>>, u64, u64)> {
        self.current_seek_requires_preroll()?
            .then(|| self.current_prepared_seek_source())
            .flatten()
    }

    fn current_prepared_seek_source(
        &self,
    ) -> Option<(Option<Arc<hex_engine::PreparedRevision>>, u64, u64)> {
        let state = self.state.as_ref()?;
        let candidate = self.audio_pub.audible_playback.as_ref()?;
        Some((
            candidate.prepared_revision.clone(),
            candidate.audio_revision,
            state.revision,
        ))
    }

    pub(super) fn request_prepared_seek(&mut self, destination_frame: u64, start_playing: bool) {
        self.request_prepared_seek_with_kind(destination_frame, start_playing, SeekKind::Fresh);
    }

    pub(super) fn request_prepared_latency_restore(&mut self, frame: u64) {
        self.request_prepared_seek_with_kind(frame, false, SeekKind::LatencyRestore);
    }

    /// Start only from the exact applied graph for a complete committed locator view.
    pub(super) fn request_committed_locator_seek(
        &mut self,
        destination_frame: u64,
        source: hex_audio::prepared::AppliedAudioSource,
        quantization: Option<hex_engine::LaunchQuantization>,
    ) {
        let Some(state) = self.committed_locator_seek_view(source) else {
            return;
        };
        if state
            .project
            .arrangement_locators()
            .binary_search_by_key(&destination_frame, |locator| locator.frame())
            .is_err()
        {
            return;
        }
        let intent = SeekIntent {
            note_chase: hex_engine::NoteChase::On,
            kind: SeekKind::CommittedLocator {
                source,
                quantization,
            },
            recovery_generation: None,
            destination_frame,
            start_playing: true,
            project_generation: self.project_generation,
            project_revision: state.revision,
            prepared_revision: None,
            device_preview_identity: None,
        };
        self.wake_poll();
        self.audio_pub.latency_rebuild = None;
        self.queue_normal_start(super::playback_settings::Start::Prepared {
            intent,
            audio_revision: source.audio_revision,
        });
    }

    pub(super) fn request_history_playback(&mut self, frame: u64) {
        self.settings.playback.pending = None;
        self.request_prepared_seek_with_kind(frame, true, SeekKind::History);
    }

    /// The section/loop owner already captured the gesture's policy before its loop edit.
    /// Keep the existing adjacent-refused-loop admission proof; do not re-gate this receipt.
    pub(super) fn request_section_launch_with_note_chase(
        &mut self,
        section: hex_session::arrangement_seek::SectionLaunch,
        note_chase: hex_engine::NoteChase,
    ) {
        if !section.matches_loop(
            self.state
                .as_ref()
                .and_then(|state| state.project.loop_region()),
        ) {
            self.error = Some("scene launch requires its arrangement loop state".into());
            return;
        }
        let Some((prepared_revision, audio_revision, project_revision)) =
            self.current_prepared_seek_source()
        else {
            self.error = Some("scene playback source is unavailable".into());
            return;
        };
        self.wake_poll();
        let intent = SeekIntent {
            note_chase,
            kind: SeekKind::Section(section),
            recovery_generation: None,
            destination_frame: section.region.start(),
            start_playing: true,
            project_generation: self.project_generation,
            project_revision,
            prepared_revision,
            device_preview_identity: self.active_seek_preview(),
        };
        // A stopped clock has no quantization delay. Use the same source-fenced
        // interactive start as transport Play when the applied graph supports it.
        if self
            .audio_status()
            .is_some_and(|status| !status.playing.load(Acquire))
            && !self.desired_playing(false)
            && self.audio_pub.prepared_seek.is_none()
            && self.audio_pub.latched_seek_intent.is_none()
            && intent.device_preview_identity.is_none()
            && self
                .audio_pub
                .audible_playback
                .as_ref()
                .is_some_and(|candidate| candidate.can_start_stopped_section())
            && let Some(source) = self.normal_start_source()
            && source.audio_revision == audio_revision
            && let Some(fence) = self.capture_seek_admission_fence(&intent, audio_revision)
            && (!section.region.enabled()
                || self
                    .audio_status()
                    .and_then(|status| status.transport_observation())
                    .is_some_and(|clock| {
                        !clock.playing
                            && clock.audio_revision == audio_revision
                            && clock.control_generation == source.context.project_generation
                            && clock.consumed_command_ticket == fence.admitted_command_ticket()
                            && clock.loop_state.and_then(|state| state.active_region)
                                == Some((section.region.start(), section.region.end()))
                    }))
        {
            self.queue_applied_source_play_with_note_chase(
                intent.destination_frame,
                source,
                false,
                note_chase,
                hex_engine::PlaybackStartFade::PreserveOnset,
            );
            return;
        }
        // Keep the original preparation or queued launch while its source and transport
        // fence still match. Once the callback switches graphs the old fence expires.
        if let Some(pending) = &self.audio_pub.prepared_seek
            && matches!(
                pending.stage,
                SeekStage::Preparing | SeekStage::Published { .. }
            )
            && !pending.cancelled
            && self.audio_pub.latched_seek_intent.is_none()
            && pending.kind.section() == Some(section)
            && pending.note_chase == note_chase
            && pending.project_generation == intent.project_generation
            && pending.project_revision == project_revision
            && pending.device_preview_identity == intent.device_preview_identity
            && match (&pending.prepared_revision, &intent.prepared_revision) {
                (Some(previous), Some(current)) => Arc::ptr_eq(previous, current),
                (None, None) => self
                    .audio
                    .as_ref()
                    .and_then(|audio| audio.control.output_identity())
                    .is_some_and(|id| pending.native_output_identity == Some(id)),
                _ => false,
            }
            && self.audio_pub.playback_candidates.iter().all(|candidate| {
                candidate.seek_request_id == Some(pending.request_id)
                    && pending.stage
                        == (SeekStage::Published {
                            audio_revision: candidate.audio_revision,
                        })
            })
            && !matches!(pending.stage, SeekStage::Published { audio_revision }
                if self.audio_status().and_then(|status| status.rejected_revision()).is_some_and(|(rejected, _)| rejected == audio_revision))
            && self.capture_seek_source_fence(&intent, audio_revision) == Some(pending.fence)
        {
            return;
        }
        self.submit_prepared_seek_intent(intent, audio_revision);
    }

    pub(super) fn launch_timeline_point(&mut self, frame: u64, point: LaunchPoint) {
        let quantization = self.session_grid.quantization;
        if quantization == hex_engine::LaunchQuantization::Immediate
            || !self
                .audio_status()
                .is_some_and(|status| status.playing.load(Acquire))
        {
            if let Some(source) = self.normal_start_source() {
                self.queue_applied_source_play(frame, source, true);
            } else {
                self.queue_normal_play(frame);
            }
            return;
        }
        if self.section_install_pending() {
            self.error = Some("applying edit · wait for audio".into());
            return;
        }
        self.cancel_section_launch_wait();
        self.request_prepared_seek_with_kind(frame, true, SeekKind::Point(point, quantization));
    }

    fn request_prepared_seek_with_kind(
        &mut self,
        destination_frame: u64,
        start_playing: bool,
        kind: SeekKind,
    ) {
        self.wake_poll();
        if self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::VerifiedStreaming {
            self.error = Some(
                match kind {
                    SeekKind::Section(_) => {
                        "scene playback is unavailable in verified streaming mode"
                    }
                    SeekKind::Point(LaunchPoint::Ruler, _) => {
                        "ruler launch quantization is unavailable in verified streaming mode"
                    }
                    SeekKind::Point(LaunchPoint::Locator, _) => {
                        "locator launch quantization is unavailable in verified streaming mode"
                    }
                    _ => "stateful arrangement seek is unavailable for verified streaming audio",
                }
                .into(),
            );
            return;
        }
        let Some((prepared_revision, audio_revision, project_revision)) =
            (if !matches!(kind, SeekKind::Fresh) {
                self.current_prepared_seek_source()
            } else {
                self.current_preroll_source()
            })
        else {
            self.error = Some(
                match kind {
                    SeekKind::Section(_) => "scene playback source is unavailable",
                    SeekKind::Point(LaunchPoint::Ruler, _) => {
                        "ruler playback source is unavailable"
                    }
                    SeekKind::Point(LaunchPoint::Locator, _) => {
                        "locator playback source is unavailable"
                    }
                    _ => "stateful arrangement seek source is unavailable",
                }
                .into(),
            );
            return;
        };
        let intent = super::arrangement_seek::SeekIntent {
            note_chase: hex_engine::NoteChase::On,
            kind,
            recovery_generation: None,
            destination_frame,
            start_playing,
            project_generation: self.project_generation,
            project_revision,
            prepared_revision,
            device_preview_identity: self.active_seek_preview(),
        };
        if matches!(kind, SeekKind::Section(_) | SeekKind::Point(..))
            || (matches!(kind, SeekKind::Fresh) && start_playing)
        {
            self.queue_normal_start(super::playback_settings::Start::Prepared {
                intent,
                audio_revision,
            });
            return;
        }
        self.submit_prepared_seek_intent(intent, audio_revision);
    }

    pub(super) fn submit_prepared_seek_intent(&mut self, intent: SeekIntent, audio_revision: u64) {
        if intent.kind.quantization().is_some() && self.audio_pub.prepared_seek.is_some() {
            self.invalidate_prepared_seek();
        }
        if self.audio_pub.retired_seek_result.is_some() {
            latch_latest_intent(&mut self.audio_pub.latched_seek_intent, intent);
            self.status = "seek queued · reclaiming the previous candidate".into();
            return;
        }
        if let Some(pending) = self.audio_pub.prepared_seek.as_ref()
            && pending.defers_replacement()
        {
            if pending.prepared_revision.is_none() && pending.stage == SeekStage::Preparing {
                self.invalidate_prepared_seek();
            }
            latch_latest_intent(&mut self.audio_pub.latched_seek_intent, intent);
            self.status = "seek queued · waiting for the current graph".into();
            return;
        }
        self.admit_prepared_seek(intent, audio_revision);
    }

    pub(super) fn desired_playing(&self, actual_playing: bool) -> bool {
        desired_playing_with_pending(
            self.audio_pub.play_intent.desired_playing(actual_playing),
            self.audio_pub
                .prepared_seek
                .as_ref()
                .filter(|seek| !seek.cancelled)
                .map(|seek| seek.start_playing),
            self.audio_pub
                .latched_seek_intent
                .as_ref()
                .map(|intent| intent.start_playing)
                .or_else(|| self.section_launch_waiting().then_some(true)),
        )
    }

    /// Reuse scalar preparation for a recovery-owned stopped cursor, retaining all source,
    /// output, route and callback freshness checks. This is not a user seek barrier exemption.
    pub(super) fn request_recovery_prepared_seek(
        &mut self,
        position: u64,
        generation: u64,
    ) -> Option<u64> {
        if !self.audio_pub.recovery.permits_seek(Some(generation))
            || self.audio_pub.prepared_seek.is_some()
            || self.audio_pub.retired_seek_result.is_some()
            || self.audio_pub.latched_seek_intent.is_some()
            || self.audio_pub.recovery.seek_needed(true) != Some(position)
        {
            return None;
        }
        let (prepared_revision, audio_revision, project_revision) =
            self.current_preroll_source()?;
        let intent = SeekIntent {
            note_chase: hex_engine::NoteChase::On,
            kind: SeekKind::Fresh,
            recovery_generation: Some(generation),
            destination_frame: position,
            start_playing: false,
            project_generation: self.project_generation,
            project_revision,
            prepared_revision,
            device_preview_identity: None,
        };
        self.admit_prepared_seek(intent, audio_revision);
        self.audio_pub
            .prepared_seek
            .as_ref()
            .filter(|seek| seek.recovery_generation == Some(generation))
            .map(|seek| seek.request_id)
    }

    pub(super) fn play_toggle_action(
        &self,
        actual_playing: bool,
        start_frame: u64,
    ) -> ToggleAction {
        toggle_action(
            self.audio_pub.play_intent.desired_playing(actual_playing),
            self.audio_pub
                .latched_seek_intent
                .as_ref()
                .map(|intent| intent.start_playing)
                .or_else(|| self.section_launch_waiting().then_some(true)),
            self.audio_pub
                .prepared_seek
                .as_ref()
                .filter(|seek| !seek.cancelled)
                .map(|seek| seek.start_playing),
            start_frame,
            self.current_seek_requires_preroll()
                .or_else(|| self.audio.is_none().then_some(false)),
        )
    }
}

impl Drop for EditorView {
    fn drop(&mut self) {
        // Request cancellation before Service shutdown; native custody remains
        // with its worker even when publication admission has already won.
        self.cancel_plugin_effect();
        if let Some(control) = &self.persistence.bounce_control {
            control.cancel();
        }
        self.cancel_browser_sample_playback();
        if let Some(control) = &self.persistence.audio_batch {
            control.request_cancel();
        }
        // CandidateReady still lives in PendingPlayback, so convert it into
        // the same bounded result owner before the Service begins shutdown.
        self.invalidate_prepared_seek();
        let Some(result) = self.audio_pub.retired_seek_result.take() else {
            return;
        };
        if let Err(result) = self
            .service
            .retire_arrangement_seek_result_for_shutdown(result)
        {
            // The normal invariant leaves at least one worker handback slot
            // empty: UI consumes `ready` before retaining this result and does
            // not admit another seek while it is held. Keep ownership in the
            // field if that invariant is ever violated. This defensive
            // invariant failure cannot be reclaimed safely
            // without blocking or adding another owner slot. Rust will drop
            // the field after this method, so do not claim worker-side
            // destruction in that unreachable-by-contract case.
            self.audio_pub.retired_seek_result = Some(*result);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ToggleAction {
    Pause,
    PlayFrom(u64),
    Unavailable,
}

fn toggle_action(
    desired_playing: bool,
    pending_latched_play: Option<bool>,
    pending_prepared_play: Option<bool>,
    start_frame: u64,
    requires_preroll: Option<bool>,
) -> ToggleAction {
    if desired_playing_with_pending(desired_playing, pending_prepared_play, pending_latched_play) {
        ToggleAction::Pause
    } else {
        match requires_preroll {
            // Interactive starts reset effect history and chase held notes in
            // the already prepared runtime. Exact-history seeks retain their
            // separate worker path; Play must never replay the song prefix.
            Some(_) => ToggleAction::PlayFrom(start_frame),
            None => ToggleAction::Unavailable,
        }
    }
}

fn desired_playing_with_pending(
    base: bool,
    prepared_seek: Option<bool>,
    latched_seek: Option<bool>,
) -> bool {
    latched_seek.or(prepared_seek).unwrap_or(base)
}

/// Keep the play hit area stationary and animate only the queued glyph.
pub(super) fn launch_triangle(
    queued: bool,
    selector: &'static str,
    scene: Option<(u32, &'static str)>,
) -> gpui::AnyElement {
    use gpui::{AnimationExt, prelude::*};
    let glyph = match scene {
        Some((fill, outline_selector)) => {
            outlined_triangle(fill, outline_selector).into_any_element()
        }
        None => crate::theme::text("▶").into_any_element(),
    };
    if !queued {
        return glyph;
    }
    gpui::div()
        .debug_selector(move || selector.into())
        .child(glyph)
        .with_animation(
            selector,
            gpui::Animation::new(std::time::Duration::from_millis(850))
                .repeat()
                .with_easing(gpui::pulsating_between(0.28, 1.0)),
            |el, alpha| el.opacity(alpha),
        )
        .into_any_element()
}

impl super::EditorView {
    fn queued_launch(&self) -> Option<(SeekKind, u64)> {
        if let Some(intent) = &self.audio_pub.latched_seek_intent {
            return Some((intent.kind, intent.destination_frame));
        }
        let seek = self.audio_pub.prepared_seek.as_ref()?;
        (!seek.cancelled && seek.project_generation == self.project_generation)
            .then_some((seek.kind, seek.destination_frame))
    }

    pub(super) fn locator_launch_queued(&self, frame: u64) -> bool {
        matches!(self.queued_launch(), Some((SeekKind::Point(LaunchPoint::Locator, _) | SeekKind::CommittedLocator { .. }, target)) if target == frame)
    }

    pub(super) fn queued_ruler_launch(&self) -> Option<u64> {
        match self.queued_launch()? {
            (SeekKind::Point(LaunchPoint::Ruler, _), frame) => Some(frame),
            _ => None,
        }
    }

    pub(super) fn scene_launch_queued(&self, frame: u64) -> bool {
        matches!(self.queued_launch(), Some((SeekKind::Section(_), target)) if target == frame)
    }
}

// Keep the silhouette legible over both the lifted selection and the miniature
// waveform. Both fills start at the line, with contrast along the sloped edges.
fn outlined_triangle(fill: u32, selector: &'static str) -> gpui::Div {
    use gpui::{PathBuilder, canvas, div, point, prelude::*, px, rgb};
    let outline = crate::theme::waveform_ink_for_fill(fill);
    div()
        .w(px(9.0))
        .h(px(10.0))
        .flex_shrink_0()
        .debug_selector(move || selector.into())
        .child(
            canvas(
                |_, _, _| (),
                move |bounds, _, window, _| {
                    for (color, right, vertical) in [(outline, 0., 0.), (fill, 2., 1.7)] {
                        let mut triangle = PathBuilder::fill();
                        triangle.move_to(point(bounds.left(), bounds.top() + px(vertical)));
                        triangle.line_to(point(bounds.right() - px(right), bounds.center().y));
                        triangle.line_to(point(bounds.left(), bounds.bottom() - px(vertical)));
                        triangle.close();
                        if let Ok(path) = triangle.build() {
                            window.paint_path(path, rgb(color));
                        }
                    }
                },
            )
            .size_full(),
        )
}
