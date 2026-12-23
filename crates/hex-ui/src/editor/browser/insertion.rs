//! Enter and marked-sample V capture one selected Arrangement target before bounded worker preparation.
//! Rapid taps while a browser sample insertion is already in flight queue
//! their captured Arrangement target and submit sequentially once the current
//! insertion completes, instead of failing as busy.
use super::{BrowserItemKey, EditorMode, EditorView};
use crate::editor::pending_edit::{Disposition, Receipt};
use gpui::Context;
use hex_engine::playback::{BrowserAuditionTiming, LivePasteTarget, LivePasteWindow};
use hex_session::import_batch::AudioBatchDestination;
use hex_session::import_batch_decode::{AudioBatchContext, AudioBatchControl};
use hex_session::service::Request;
use std::{
    path::PathBuf,
    sync::{Arc, atomic::Ordering::Acquire},
};

pub(in crate::editor) const MAX_PENDING_BROWSER_INSERTIONS: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::editor) enum PendingBrowserInsertionSource {
    AudioFile(PathBuf),
    ProjectSample(hex_project::AssetId),
}

#[derive(Clone, Debug)]
pub(in crate::editor) struct PendingBrowserInsertion {
    project_generation: u64,
    source: PendingBrowserInsertionSource,
    warp: hex_project::AudioImportWarp,
    track: hex_project::TrackId,
    start: u64,
    audition_timing: Option<BrowserAuditionTiming>,
    live_launch: Option<u64>,
}

pub(in crate::editor) enum BrowserInsertionFlight {
    AudioFile {
        control: Arc<AudioBatchControl>,
        track: hex_project::TrackId,
        start: u64,
    },
    ProjectSample {
        asset: hex_project::AssetId,
        track: hex_project::TrackId,
        start: u64,
        receipt: Receipt,
    },
}

impl BrowserInsertionFlight {
    pub(in crate::editor) fn matches(&self, request: &Request) -> bool {
        match (self, request) {
            (
                Self::AudioFile {
                    control: active, ..
                },
                Request::ImportAudioBatch { control, .. },
            ) => Arc::ptr_eq(active, control),
            (
                Self::ProjectSample {
                    asset,
                    track,
                    start,
                    receipt,
                },
                Request::InsertProjectSample {
                    asset: requested_asset,
                    destination:
                        AudioBatchDestination::Track {
                            track: requested_track,
                            start: requested_start,
                        },
                    ..
                },
            ) => {
                receipt.is_queued()
                    && asset == requested_asset
                    && track == requested_track
                    && start == requested_start
            }
            _ => false,
        }
    }

    pub(in crate::editor) fn submitted(&mut self, pending: usize) {
        if let Self::ProjectSample { receipt, .. } = self {
            receipt.submitted(pending);
        }
    }

    pub(in crate::editor) fn finished(
        &mut self,
        generation: u64,
        event: &hex_session::service::Event,
    ) -> bool {
        match self {
            Self::AudioFile {
                control: active, ..
            } => {
                event.project_replaced
                    || event
                        .audio_batch_complete
                        .as_ref()
                        .is_some_and(|control| Arc::ptr_eq(active, control))
            }
            Self::ProjectSample { receipt, .. } => {
                receipt.observe(generation, event.project_replaced, event.request_complete)
                    != Disposition::Waiting
            }
        }
    }
}

/// The active mark owns at most one prepared head. Replacing the mark drops
/// its task and result, so late reads cannot supply a different sample.
pub(in crate::editor) struct MarkedWindow {
    ready: Arc<std::sync::OnceLock<LivePasteWindow>>,
    _task: gpui::Task<()>,
}

impl MarkedWindow {
    fn prepare(
        view: &EditorView,
        source: &PendingBrowserInsertionSource,
        cx: &gpui::App,
    ) -> Option<Self> {
        let state = view.state.as_ref()?;
        let rate = state.project.sample_rate();
        enum Source {
            Browser(PathBuf),
            Project(hex_session::VerifiedAudioFile),
        }
        let source = match source {
            PendingBrowserInsertionSource::AudioFile(path) => Source::Browser(path.clone()),
            PendingBrowserInsertionSource::ProjectSample(asset) => {
                let hex_session::AudioSourceBinding::VerifiedFile(file) = state
                    .canonical_audio_source
                    .as_ref()?
                    .sources()
                    .get(asset)?
                else {
                    return None;
                };
                Source::Project(file.clone())
            }
        };
        let ready = Arc::new(std::sync::OnceLock::new());
        let target = Arc::downgrade(&ready);
        let task = cx.background_executor().spawn(async move {
            let cancelled = || target.strong_count() == 0;
            let head = match source {
                Source::Project(file) => file.live_paste_window(cancelled).ok(),
                Source::Browser(path) => Self::read_browser_head(path, rate, cancelled),
            };
            if let (Some(target), Some(head)) = (target.upgrade(), head) {
                let _ = target.set(head);
            }
        });
        Some(Self { ready, _task: task })
    }

    fn read_browser_head(
        path: PathBuf,
        rate: u32,
        cancelled: impl Fn() -> bool,
    ) -> Option<LivePasteWindow> {
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let mut source = super::PreviewWindowSource::open(path, rate, &cancel).ok()?;
        let count = source
            .output_frames()
            .min(LivePasteWindow::MAX_FRAMES as u64) as usize;
        let mut frames = Vec::with_capacity(count);
        while frames.len() < count {
            if cancelled() {
                return None;
            }
            let len = (count - frames.len()).min(super::BROWSER_PREVIEW_WINDOW_FRAMES);
            frames.extend(source.read_window(frames.len() as u64, len, &cancel).ok()?);
        }
        LivePasteWindow::new(rate, &frames).ok()
    }
}

impl EditorView {
    pub(in crate::editor) fn marked_browser_sample_focused(&self, window: &gpui::Window) -> bool {
        self.browser.marked_sample.is_some()
            && self.browser.results_focus.is_focused(window)
            && self.browser.replacement.is_none()
    }

    pub(in crate::editor) fn mark_browser_sample(
        &mut self,
        toggle: bool,
        window: &gpui::Window,
        cx: &mut Context<Self>,
    ) {
        if !self.browser.results_focus.is_focused(window)
            || self.browser.replacement.is_some()
            || self.has_blocking_overlay()
            || self.browser_place_unavailable()
        {
            return;
        }
        let source = if let Some(path) = self.browser_selected_sample(cx) {
            PendingBrowserInsertionSource::AudioFile(path)
        } else if let Some(ref key @ BrowserItemKey::ProjectSample(_, _, asset)) =
            self.browser_selected_item(cx)
        {
            let source = PendingBrowserInsertionSource::ProjectSample(asset);
            // Placement advances the revision. The same row can still clear its mark.
            let clearing = toggle && self.browser.marked_sample.as_ref() == Some(&source);
            if !clearing && !self.project_sample_current(key) {
                return;
            }
            source
        } else {
            return;
        };
        self.browser.marked_asset = None;
        if toggle && self.browser.marked_sample.as_ref() == Some(&source) {
            self.browser.marked_sample = None;
            self.browser.marked_window = None;
            self.status = "sample mark cleared".into();
        } else {
            self.status = "sample marked · v to place".into();
            self.browser.marked_window = MarkedWindow::prepare(self, &source, cx);
            self.browser.marked_sample = Some(source);
        }
        cx.notify();
    }

    /// Bind only a successful, acknowledged import to its marked file.
    /// The project continues to own the audio and its history.
    pub(in crate::editor) fn remember_marked_import(
        &mut self,
        event: &hex_session::service::Event,
    ) {
        if event.error.is_some() || event.project_replaced {
            return;
        }
        let Some(BrowserInsertionFlight::AudioFile { track, start, .. }) =
            &self.browser.insertion_flight
        else {
            return;
        };
        let Some(PendingBrowserInsertionSource::AudioFile(path)) = &self.browser.marked_sample
        else {
            return;
        };
        let project = &event.state.project;
        if let Some(track) = project.track(*track)
            && let Ok(index) = track
                .clips()
                .binary_search_by_key(start, |clip| clip.start())
            && let Some(clip) = track.clips().get(index)
            && let Some(asset) = project.asset(clip.asset())
            && asset.path() == path
        {
            self.browser.marked_asset = Some(asset.id());
        }
    }

    pub(in crate::editor) fn place_marked_sample(&mut self, cx: &gpui::App) -> bool {
        let Some(source) = self.browser.marked_sample.clone() else {
            return false;
        };
        if self.session_grid.focused_return.is_some() {
            self.error = Some("sample insertion refused · select an arrangement track".into());
        } else if let Err(error) = self.admit_browser_insertion(source, true, cx) {
            self.error = Some(error.into());
        }
        true
    }

    pub(super) fn insert_browser_project_sample(
        &mut self,
        generation: u64,
        revision: u64,
        asset: hex_project::AssetId,
        cx: &mut Context<Self>,
    ) {
        let result = (|| {
            let state = self
                .state
                .as_ref()
                .ok_or("sample insertion refused · no project")?;
            if generation != self.project_generation || revision != state.revision {
                return Err("sample insertion canceled · project changed".into());
            }
            if !self.browser_project_sample_importable(state, asset) {
                return Err("sample insertion refused · source is unavailable".into());
            }
            self.admit_browser_insertion(
                PendingBrowserInsertionSource::ProjectSample(asset),
                false,
                cx,
            )
        })();
        if let Err(error) = result {
            self.error = Some(error.into());
        }
        cx.notify();
    }

    pub(super) fn insert_browser_audio(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.browser_place_unavailable() {
            self.error = Some("sample insertion refused · source is unavailable".into());
        } else if let Err(error) =
            self.admit_browser_insertion(PendingBrowserInsertionSource::AudioFile(path), false, cx)
        {
            self.error = Some(error.into());
        }
        cx.notify();
    }

    pub(in crate::editor) fn drain_pending_browser_insertion(
        &mut self,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.browser.pending_insertions.is_empty()
            || self.browser.insertion_flight.is_some()
            || self.persistence.audio_batch.is_some()
            || self.worker_requests_pending != 0
            || self.mode != EditorMode::Arrangement
            || self.browser_insertion_hard_busy(cx)
        {
            return false;
        }
        let Some(next) = self.browser.pending_insertions.pop_front() else {
            return false;
        };
        self.submit_browser_insertion(next);
        true
    }

    fn submit_browser_insertion(&mut self, insertion: PendingBrowserInsertion) {
        let Some(state) = &self.state else {
            self.error = Some("sample insertion refused · no project".into());
            return;
        };
        if insertion.project_generation != self.project_generation {
            self.error = Some("sample insertion canceled · project changed".into());
            return;
        }
        if state.project.track(insertion.track).is_none() {
            self.error = Some("sample insertion refused · select an arrangement track".into());
            return;
        }
        let revision = state.revision;
        let audition_timing = self.refresh_queued_audition_timing(insertion.audition_timing);
        let routed_audition = audition_timing.is_some();
        // Resolve at dispatch so taps queued behind the first decode can
        // use its result. Undo may have removed the asset in the meantime.
        let source = if let PendingBrowserInsertionSource::AudioFile(path) = &insertion.source
            && self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
            && self.browser.marked_sample.as_ref() == Some(&insertion.source)
            && let Some(asset) = self.browser.marked_asset
            && state
                .project
                .asset(asset)
                .is_some_and(|media| media.path() == path)
            && self.browser_project_sample_importable(state, asset)
        {
            PendingBrowserInsertionSource::ProjectSample(asset)
        } else {
            insertion.source
        };
        let tap = audition_timing.as_ref().and_then(|timing| {
            let launch_frame = insertion.live_launch?;
            let PendingBrowserInsertionSource::ProjectSample(asset) = &source else {
                return None;
            };
            if insertion.warp != hex_project::AudioImportWarp::Off {
                return None;
            }
            let snapshot = state.canonical_audio_source.as_ref()?;
            let hex_session::AudioSourceBinding::Resident(audio) = snapshot.sources().get(asset)?
            else {
                return None;
            };
            let destination = state.project.track(insertion.track)?;
            if destination.is_group() || destination.frozen().is_some() {
                return None;
            }
            // Prefer a local read, then borrow the same installed sample from
            // another track. Only the destination's mixer and effects apply.
            let (source_track, clip) = std::iter::once(destination)
                .chain(
                    state
                        .project
                        .tracks()
                        .iter()
                        .filter(|t| t.id() != insertion.track),
                )
                .find_map(|track| {
                    track
                        .clips()
                        .iter()
                        .rev()
                        .find(|clip| clip.asset() == *asset)
                        .map(|clip| (track.id(), clip))
                })?;
            Some((
                hex_engine::playback::LivePaste {
                    source_track,
                    track: insertion.track,
                    start: insertion.start,
                    source_start: clip.start(),
                    launch_frame,
                    pcm_identity: audio.frames().as_ptr().addr(),
                },
                timing.transport_epoch,
                // Capture before enqueue. A fast worker may publish before
                // the UI sends the tap, in which case only the edit plays.
                self.audio_status()?.applied_revision.load(Acquire),
            ))
        });
        let (request, flight) = match source {
            PendingBrowserInsertionSource::AudioFile(path) => {
                let context = AudioBatchContext {
                    project_generation: self.project_generation,
                    revision,
                    active_gesture: false,
                };
                match Request::browser_audio_batch(
                    path,
                    insertion.track,
                    insertion.start,
                    context,
                    audition_timing,
                ) {
                    Ok((mut request, control)) => {
                        if let Request::ImportAudioBatch { options, .. } = &mut request {
                            options.warp = insertion.warp;
                        }
                        (
                            request,
                            BrowserInsertionFlight::AudioFile {
                                control,
                                track: insertion.track,
                                start: insertion.start,
                            },
                        )
                    }
                    Err(error) => {
                        self.error = Some(error.into());
                        return;
                    }
                }
            }
            PendingBrowserInsertionSource::ProjectSample(asset) => {
                if !self.browser_project_sample_importable(state, asset) {
                    self.error = Some("sample insertion refused · source is unavailable".into());
                    return;
                }
                let destination = AudioBatchDestination::Track {
                    track: insertion.track,
                    start: insertion.start,
                };
                let request = Request::InsertProjectSample {
                    project_generation: self.project_generation,
                    revision,
                    asset,
                    destination,
                    new_track_gain: None,
                    warp: insertion.warp,
                    audition_timing,
                };
                (
                    request,
                    BrowserInsertionFlight::ProjectSample {
                        asset,
                        track: insertion.track,
                        start: insertion.start,
                        receipt: Receipt::new(self.project_generation),
                    },
                )
            }
        };
        // Install custody before enqueue so immediate admission and UI FIFO retries
        // both stamp the same request. A refused entry leaves later taps intact.
        self.browser.insertion_flight = Some(flight);
        if !self.enqueue_captured_audio_import(request) {
            self.browser.insertion_flight = None;
            return;
        }
        if let Some((tap, epoch, applied)) = tap
            && let Some(audio) = self.audio.as_mut()
        {
            audio.control.trigger_live_paste(tap, epoch, applied);
        }
        match &self.browser.insertion_flight {
            Some(BrowserInsertionFlight::AudioFile { control, .. }) => {
                self.persistence.audio_batch = Some(Arc::clone(control));
                if routed_audition {
                    self.stop_browser_preview_for_drop();
                }
                self.persistence.audio_batch_progress = None;
                self.poll_audio_batch();
            }
            Some(BrowserInsertionFlight::ProjectSample { .. }) => {
                self.stop_browser_preview_for_drop()
            }
            None => {}
        }
    }

    pub(super) fn browser_insertion_hard_busy(&self, cx: &gpui::App) -> bool {
        // A sole deferred request can be the Enter insertion we are queuing
        // behind. Other editor requests still keep their ordering barrier.
        let unrelated_request = self.pending_requests.front().is_some_and(|request| {
            self.pending_requests.len() != 1
                || !self
                    .browser
                    .insertion_flight
                    .as_ref()
                    .is_some_and(|flight| flight.matches(request))
        });
        self.persistence.opening_project
            || self.persistence.close_prompt_open
            || self.persistence.save_dialog_open
            || self.persistence.export_dialog_open
            || self.device_panel.gesture.snapshot().is_some()
            || self.device_panel.gesture.has_pending_terminal()
            || !self.device_panel.gesture_barriers.is_empty()
            || self.device_panel.has_pending_draft(cx)
            || unrelated_request
            || self.interaction.active_clip_drag.is_some()
            || self.browser.active_audio_drag.is_some()
            || self.device_panel.active_native_drag.is_some()
            || self.recording.audio.pending_commit_path.is_some()
    }

    fn admit_browser_insertion(
        &mut self,
        source: PendingBrowserInsertionSource,
        live_paste: bool,
        cx: &gpui::App,
    ) -> Result<(), String> {
        if self.mode != EditorMode::Arrangement {
            return Err("sample insertion refused · select an arrangement track".into());
        }
        if self.browser_insertion_hard_busy(cx) {
            return Err("sample insertion refused · arrangement is busy".into());
        }
        let queued =
            self.browser.insertion_flight.is_some() || !self.browser.pending_insertions.is_empty();
        if queued {
            if self.browser.pending_insertions.len() >= MAX_PENDING_BROWSER_INSERTIONS
                || self
                    .persistence
                    .audio_batch
                    .as_ref()
                    .is_some_and(|control| control.progress().cancellation_requested)
            {
                return Err("sample insertion refused · arrangement is busy".into());
            }
        } else if self.persistence.audio_batch.is_some() || self.worker_requests_pending != 0 {
            return Err("sample insertion refused · arrangement is busy".into());
        }
        let state = self
            .state
            .as_ref()
            .ok_or("sample insertion refused · no project")?;
        let track = self
            .selected_track
            .filter(|id| state.project.track(*id).is_some())
            .ok_or("sample insertion refused · select an arrangement track")?;
        let status = self.audio_status();
        let transport_epoch = status.map(|status| status.transport_epoch.load(Acquire));
        let scheduled = self.cursor_position();
        let placement = if live_paste {
            self.live_paste_position()
        } else {
            scheduled
        };
        let grid = self.resolve_input_grid()?;
        // Monitoring can only launch on a frame the graph has yet to render.
        let live_launch = live_paste
            .then(|| grid.next_frame(state.project.tempo_map(), scheduled).ok())
            .flatten();
        let start = grid
            .snap_frame(state.project.tempo_map(), placement)
            .map_err(|_| "sample insertion refused · cannot resolve input grid")?;
        let audition_timing = status.zip(transport_epoch).and_then(|(status, epoch)| {
            let output_identity = self.audio.as_ref()?.control.output_identity()?;
            (self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
                && status.playing.load(Acquire)
                && status.transport_epoch.load(Acquire) == epoch)
                .then_some(BrowserAuditionTiming {
                    live_paste: None,
                    grid,
                    output_identity,
                    transport_epoch: epoch,
                })
        });
        let mut insertion = PendingBrowserInsertion {
            live_launch,
            project_generation: self.project_generation,
            source,
            warp: self.settings.audio_import.arrangement_policy()?,
            track,
            start,
            audition_timing,
        };
        // Monitor at admission, including when another placement owns the worker.
        // Each edit carries its own launch receipt through the insertion FIFO.
        if insertion.warp == hex_project::AudioImportWarp::Off
            && let Some(launch_frame) = insertion.live_launch
            && let Some(timing) = insertion.audition_timing.as_mut()
            && let Some(head) = self
                .browser
                .marked_window
                .as_ref()
                .and_then(|mark| mark.ready.get())
            && let Some(destination) = state.project.track(track)
            && !destination.is_group()
            && destination.frozen().is_none()
            && let Some(applied) = status.map(|s| s.applied_revision.load(Acquire))
            && let Some(audio) = self.audio.as_mut()
        {
            audio.control.trigger_live_paste_window(
                LivePasteTarget {
                    track,
                    start,
                    launch_frame,
                },
                head.for_press(timing),
                timing.transport_epoch,
                applied,
            );
            insertion.live_launch = None;
        }
        self.error = None;
        if queued {
            self.browser.pending_insertions.push_back(insertion);
            self.wake_poll();
        } else {
            self.submit_browser_insertion(insertion);
        }
        Ok(())
    }

    fn refresh_queued_audition_timing(
        &self,
        captured: Option<BrowserAuditionTiming>,
    ) -> Option<BrowserAuditionTiming> {
        let timing = captured?;
        let audio = self.audio.as_ref()?;
        let status = audio.status()?;
        (self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::Resident
            && status.playing.load(Acquire)
            && timing.matches_transport(
                audio.control.output_identity()?,
                status.transport_epoch.load(Acquire),
            ))
        .then_some(timing)
    }
}
