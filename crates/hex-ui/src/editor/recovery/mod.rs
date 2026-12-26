//! Output lifecycle admission and graph/cursor restoration, without canonical edits.
mod classify;
mod deferred_edit;
mod lifecycle;

use super::{
    EditorView,
    drag::BrowserDropDestination,
    recovery_state::{DeferredEditKind, DeferredGraphEdit, StrandedGestureRecovery},
};
use hex_engine::playback::{PlaybackAction, PlaybackCommand};
use hex_engine::{AudioSourceContext, NativeDeviceClass};
use hex_project::{
    AudioViewResizeOperation, ClipCommand, ClipId, Command, DeviceCommand, TrackCommand,
};
use hex_session::service::{
    DeviceClipboardAction, NativeDeviceDropSource, Request, SamplerEdit, TrackClipboardAction,
    ViewState,
};
use hex_session::tuning_gesture::TuningLibraryOperation;
use std::sync::atomic::Ordering::{Acquire, Relaxed};

pub(super) use classify::is_graph_republishing_edit;
use classify::{
    clip_play_start, deferred_graph_edit_applying_status, deferred_graph_edit_waiting_status,
    is_mixer_control_edit, is_track_switch_edit, request_is_current_for_recovery,
};

#[cfg(all(test, feature = "ui-test-support"))]
#[path = "../recovery_tests.rs"]
pub(in crate::editor) mod tests;

#[cfg(all(test, not(feature = "ui-test-support")))]
mod classification_tests;

impl EditorView {
    /// Every UI-queued request awaiting service submission, including one held
    /// behind an in-flight degraded-VST3 audio recovery.
    pub(in crate::editor) fn queued_requests(&self) -> impl Iterator<Item = &Request> {
        self.pending_requests
            .iter()
            .chain(self.device_panel.gesture_barriers.iter())
            .chain(
                self.audio_pub
                    .recovery
                    .deferred_edit
                    .as_ref()
                    .map(|edit| edit.request.as_ref()),
            )
    }

    /// Retire any released previews/receipts owned by an aborted recovery.
    pub(in crate::editor) fn clear_recovery(&mut self) {
        if self.audio_pub.recovery.holds_loop_region() {
            self.interaction.pending_loop = None;
        }
        if self.audio_pub.recovery.holds_clip_play_start() {
            self.audio_detail.clip_loop.retire_deferred_play_start();
        }
        if self.audio_pub.recovery.holds_mixer_edit() {
            self.tracks.gain_controls.retire_deferred_recovery();
        }
        let deferred = self.audio_pub.recovery.deferred_edit.take();
        self.audio_pub.recovery.fail();
        let Some(edit) = deferred else {
            return;
        };
        if edit.kind == DeferredEditKind::SampleDrop {
            self.browser.pending_sample_drop = None;
        }
        if edit.kind == DeferredEditKind::TimeDuplicate {
            self.interaction.pending_time_range_move = None;
        }
        if edit.kind == DeferredEditKind::ToggleDeviceBypass {
            self.device_panel.retire_unsubmitted_bypass(&edit.request);
        }
        self.retire_unsubmitted_request(&edit.request, Some("audio recovery did not complete"));
    }

    pub(super) fn has_resident_vst3(&self) -> bool {
        self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
            && self
                .state
                .as_ref()
                .is_some_and(|state| state.playback_requires_plugin_profile())
    }

    /// Whether the project has any VST3 device bound to the ordinary audio
    /// graph (both `Resident` and ordinary-owned `VerifiedStreaming` projects
    /// where `RestoreStoppedPlayback` renews and reactivates VST3 endpoints).
    pub(super) fn has_live_vst3_for_restore(&self) -> bool {
        self.state
            .as_ref()
            .is_some_and(|state| state.playback_requires_plugin_profile())
            && self.audio_status().is_some_and(|status| {
                status.applied_audio_source().is_none()
                    && (self.audio_pub.document_audio_mode
                        == hex_session::DocumentAudioMode::Resident
                        || status.native_effect_source().is_some())
            })
    }

    pub(super) fn holds_stopped_vst3_requests(&self) -> bool {
        self.audio_pub
            .stopped_playback_restore
            .is_some_and(|restore| {
                !matches!(
                    restore,
                    super::audio_admission::StoppedPlaybackRestore::WaitingForEdits { .. }
                )
            })
            && self.has_resident_vst3()
            && !self.audio_output_closed()
    }

    pub(super) fn has_degraded_vst3_output(&self) -> bool {
        self.audio.is_some()
            && self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
            && self.audio_pub.stopped_playback_restore.is_none()
            && !self.device_panel.degraded_plugins.is_empty()
    }

    /// True only when the audio output itself has a device/render fault requiring
    /// full-engine restart. A single degraded VST3 plugin stays isolated as an
    /// aligned pass-through and must not tear down healthy playback or editors.
    pub(super) fn has_output_fault_requiring_recovery(&self) -> bool {
        self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
            && self.audio_pub.stopped_playback_restore.is_none()
            && self.has_output_fault()
    }

    pub(super) fn has_output_fault(&self) -> bool {
        self.audio_status().is_some_and(|status| {
            status.device_fault.load(Acquire) || status.render_fault.load(Acquire)
        })
    }

    pub(super) fn has_degraded_stranded_device_gesture(&self) -> bool {
        let Some(snapshot) = self.device_panel.gesture.snapshot() else {
            return false;
        };
        (self.has_output_fault_requiring_recovery() || self.has_degraded_vst3_output())
            && self.device_panel.gesture.is_recovery_pending()
            && !self.device_panel.gesture.has_pending_requests()
            && self.device_panel.gesture_barriers.is_empty()
            && snapshot.key.generation == self.project_generation
            && !self.owns_vst3_recording(snapshot.key)
    }
}

impl EditorView {
    /// Scheduled cursor: the frame edits, insertion, zoom anchors and transport
    /// commands act on.
    pub(super) fn cursor_position(&self) -> u64 {
        cursor_frame(
            self.audio_pub.recovery.position(),
            self.audio_status(),
            self.audio_pub.offline_cursor,
            Cursor::Scheduled,
        )
    }

    /// Playhead for display and live gestures timed to the frame leaving Main.
    /// This trails the scheduled cursor by the graph's Main latency.
    pub(super) fn audible_cursor_position(&self) -> u64 {
        cursor_frame(
            self.audio_pub.recovery.position(),
            self.audio_status(),
            self.audio_pub.offline_cursor,
            Cursor::Audible,
        )
    }
}

#[derive(Clone, Copy)]
enum Cursor {
    Scheduled,
    Audible,
}

/// A pending recovery position wins, then the live callback status, then the
/// offline cursor.
fn cursor_frame(
    recovery: Option<u64>,
    status: Option<&hex_audio::prepared::Status>,
    offline: u64,
    cursor: Cursor,
) -> u64 {
    recovery.unwrap_or_else(|| {
        status.map_or(offline, |status| match cursor {
            Cursor::Scheduled => status.position.load(Relaxed),
            Cursor::Audible => status.audible_position.load(Relaxed),
        })
    })
}

#[cfg(all(test, not(feature = "ui-test-support")))]
mod cursor_tests {
    use super::{Cursor, cursor_frame};
    use std::sync::atomic::Ordering::Relaxed;

    #[test]
    fn playhead_shows_the_audible_frame_while_edits_use_the_scheduled_one() {
        let status = hex_audio::prepared::Status::default();
        status.position.store(960, Relaxed);
        status.audible_position.store(672, Relaxed);
        assert_eq!(cursor_frame(None, Some(&status), 0, Cursor::Audible), 672);
        assert_eq!(cursor_frame(None, Some(&status), 0, Cursor::Scheduled), 960);
        // Recovery and offline cursors are not latency-shifted.
        for cursor in [Cursor::Audible, Cursor::Scheduled] {
            assert_eq!(cursor_frame(Some(48), Some(&status), 0, cursor), 48);
            assert_eq!(cursor_frame(None, None, 96, cursor), 96);
        }
    }
}
