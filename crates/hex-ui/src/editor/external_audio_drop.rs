//! Native OS audio-file drops use the same canonical imports as browser samples.
use super::{EditorMode, EditorView, drag::browser_start};
use gpui::{Context, Window};
use hex_session::import_batch::AudioBatchDestination;
use hex_session::import_batch_decode::{AudioBatchCancel, AudioBatchContext};
use hex_session::package_ingress::{ExternalDropKind, classify_external_drop};
use hex_session::service::Request;
use std::path::PathBuf;

mod loading_waveform;
mod preview;
mod progress;
pub(super) use loading_waveform::progressive_waveform_plot;
pub(super) use preview::AudioHover;
pub(super) use progress::ImportDisplay;

#[derive(Clone, Copy, PartialEq)]
struct AudioTarget {
    destination: AudioBatchDestination,
    lane: super::drag::LaneBounds,
    start: u64,
    stacked: bool,
}

impl AudioTarget {
    fn rows(self, files: usize) -> usize {
        if self.stacked { files } else { 1 }
    }

    fn fits(self, tracks: usize, files: usize) -> bool {
        !self.new_lane() || self.rows(files) <= hex_project::MAX_TRACKS.saturating_sub(tracks)
    }

    fn new_lane(self) -> bool {
        matches!(self.destination, AudioBatchDestination::NewTracks { .. })
    }
}

impl EditorView {
    fn external_audio_busy(&self, cx: &Context<Self>) -> bool {
        self.mode != EditorMode::Arrangement
            || self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
            || self.persistence.audio_batch.is_some()
            || self.device_panel.gesture.snapshot().is_some()
            || self.device_panel.gesture.has_pending_terminal()
            || !self.device_panel.gesture_barriers.is_empty()
            || self.device_panel.has_pending_draft(cx)
            || self.worker_requests_pending != 0
            || !self.pending_requests.is_empty()
            || self.interaction.active_clip_drag.is_some()
            || self.browser.active_audio_drag.is_some()
            || self.device_panel.active_native_drag.is_some()
    }

    fn external_audio_target(&self, window: &Window) -> Option<AudioTarget> {
        use super::arrangement_device_drop::ArrangementDropTarget;
        let state = self.state.as_ref()?;
        let pointer = window.mouse_position();
        let x = f32::from(pointer.x);
        let stacked = window.modifiers().alt;
        let (existing, before_track, lane) =
            match self.painted_arrangement_drop_target(x, f32::from(pointer.y))? {
                ArrangementDropTarget::ExistingTrack { track, lane } if stacked => {
                    (None, Some(track), lane)
                }
                ArrangementDropTarget::ExistingTrack { track, lane } => (Some(track), None, lane),
                ArrangementDropTarget::NewTrack {
                    before_track,
                    mut lane,
                    line,
                } => {
                    if !state.project.tracks().is_empty() {
                        lane.top = line;
                    }
                    (None, before_track, lane)
                }
            };
        let viewport = self.visible_viewport(state.timeline_frames);
        let snap = self
            .timeline_nav
            .snap_grid
            .with_platform_modifier(window.modifiers().platform);
        let start = browser_start(
            &state.project,
            viewport.start,
            viewport.length,
            snap,
            x,
            lane,
        )?;
        let destination = match existing {
            Some(track) => AudioBatchDestination::Track { track, start },
            None => AudioBatchDestination::NewTracks {
                before_track,
                start,
            },
        };
        Some(AudioTarget {
            destination,
            lane,
            start,
            stacked,
        })
    }

    /// Route external OS file drops (`#2385`, `#2995`): pure audio drops follow
    /// the canonical audio import path, pure `.hexdevice` drops queue package
    /// installation without modifying any hovered track, and mixed drops refuse
    /// explicitly without mutating tracks or installing partial files.
    pub(super) fn drop_external_paths(
        &mut self,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match classify_external_drop(paths) {
            ExternalDropKind::Empty | ExternalDropKind::AudioOnly => {
                self.drop_external_audio_paths(paths, window, cx);
            }
            ExternalDropKind::Mixed { packages, other } => {
                self.error = Some(
                    format!(
                        "drop refused · drop {packages} .hexdevice package(s) separately from {other} other file(s)"
                    )
                    .into(),
                );
                cx.notify();
            }
            ExternalDropKind::TooMany { count, limit } => {
                self.error = Some(
                    format!(
                        "package drop refused · {count} files exceed the {limit}-package drop limit"
                    )
                    .into(),
                );
                cx.notify();
            }
            ExternalDropKind::PackagesOnly(pkg_paths) => {
                let count = pkg_paths.len();
                let noun = if count == 1 { "package" } else { "packages" };
                // Never auto-insert onto the hovered track when installing
                // external .hexdevice packages (#2995).
                self.error = None;
                self.status = format!(
                    "{count} .hexdevice {noun} ready for control-side install · hovered track unchanged"
                );
                cx.notify();
            }
        }
        self.interaction.external_audio_hover = None;
    }

    pub(super) fn drop_external_audio_paths(
        &mut self,
        paths: &[PathBuf],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if paths.is_empty() || paths.len() > hex_project::MAX_ASSETS {
            self.error = Some("audio drop refused · choose 1..4096 audio files".into());
            cx.notify();
            return;
        }
        if self.external_audio_busy(cx) {
            self.error = Some("audio drop canceled · arrangement is busy".into());
            cx.notify();
            return;
        }
        let Some(state) = self.state.as_ref() else {
            self.error = Some("audio drop canceled · no project is available".into());
            cx.notify();
            return;
        };
        let Some(target) = self.external_audio_target(window) else {
            self.error = Some(
                "audio drop canceled · choose a regular track or empty arrangement space".into(),
            );
            cx.notify();
            return;
        };
        if !target.fits(state.project.tracks().len(), paths.len()) {
            self.error = Some("audio drop refused · track limit reached".into());
            cx.notify();
            return;
        }
        let context = AudioBatchContext {
            project_generation: self.project_generation,
            revision: state.revision,
            active_gesture: false,
        };
        let (mut request, control) =
            match Request::audio_batch(paths.to_vec(), target.destination, context) {
                Ok(request) => request,
                Err(error) => {
                    self.error = Some(error.into());
                    cx.notify();
                    return;
                }
            };
        if let Request::ImportAudioBatch { options, .. } = &mut request {
            options.sequence_on_new_track = target.new_lane() && !target.stacked;
        }
        if target.stacked && paths.len() > 1 {
            self.start_import_parts(request);
            cx.notify();
            return;
        }
        let request = match self.capture_audio_import_policy(request) {
            Ok(request) => request,
            Err(error) => {
                self.error = Some(error.into());
                cx.notify();
                return;
            }
        };
        if let Some(display) = self.capture_import_display(&request) {
            self.start_background_read(request, control, display);
        }
        cx.notify();
    }
    pub(super) fn poll_audio_batch(&mut self) -> bool {
        let Some(control) = self.persistence.audio_batch.clone() else {
            return false;
        };
        let local = control.progress();
        let progress = self
            .persistence
            .import_display
            .as_ref()
            .map_or(local, |d| d.whole_progress(local));
        let (elapsed_changed, waveform_changed) =
            self.persistence
                .import_display
                .as_mut()
                .map_or((false, false), |display| {
                    (
                        display.observe(progress),
                        display.observe_live_waveform(&control),
                    )
                });
        if self.persistence.audio_batch_progress == Some(progress) {
            return elapsed_changed || waveform_changed;
        }
        self.persistence.audio_batch_progress = Some(progress);
        let phase = progress::phase_name(progress.phase);
        let ready = self
            .persistence
            .import_display
            .as_ref()
            .map_or(progress.completed_members, |display| {
                display.ready_count(progress)
            });
        self.status = if progress.cancellation_requested {
            "audio import cancellation requested · waiting for worker".into()
        } else {
            format!(
                "audio import · {phase} {}/{} · {} ready",
                progress.member, progress.total_members, ready
            )
        };
        true
    }
    pub(super) fn cancel_audio_batch(&mut self, cx: &mut Context<Self>) -> bool {
        let had_queued = !self.browser.pending_insertions.is_empty();
        self.browser.pending_insertions.clear();
        let Some(control) = &self.persistence.audio_batch else {
            if !had_queued {
                return false;
            }
            self.status = "queued audio imports cancelled".into();
            cx.notify();
            return true;
        };
        if let Some(display) = &mut self.persistence.import_display {
            display.stop_parts();
        }
        self.status = match control.request_cancel() {
            AudioBatchCancel::Requested | AudioBatchCancel::AlreadyRequested => {
                "audio import cancellation requested · waiting for worker"
            }
            AudioBatchCancel::TooLate => "audio import is committing · use undo after completion",
            AudioBatchCancel::Finished => "audio import result pending",
        }
        .into();
        cx.notify();
        true
    }
}
