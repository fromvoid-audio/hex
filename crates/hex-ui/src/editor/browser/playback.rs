//! Resident and windowed browser sample audition playback and polling.
use super::*;
use std::{
    future::Future,
    pin::Pin,
    sync::Mutex,
    task::{Poll, Waker},
};

mod sync;
mod windowed;

fn preview_status(phase: Phase) -> &'static str {
    match phase {
        Phase::Idle => "sample preview stopped",
        Phase::Preparing => "sample preview preparing",
        Phase::Playing => "sample preview playing",
        Phase::Finished => "sample preview finished",
        Phase::Unavailable => "sample preview unavailable",
    }
}

impl PlaybackPreviewRequest {
    fn owns_output(&self, audio: &crate::EditorAudio) -> bool {
        audio.sample_rate == self.sample_rate
            && matches_preview(audio, (self.output_identity, self.output_generation))
    }
}

fn matches_preview(audio: &crate::EditorAudio, (identity, generation): (u64, u64)) -> bool {
    audio.control.output_identity() == Some(identity)
        && audio
            .control
            .preview_snapshot()
            .is_some_and(|snapshot| snapshot.generation == generation)
}

/// Cooperative cancellation flag with immediate async-timer wakeup so a
/// superseded windowed audition exits its backpressure wait without sleeping.
#[derive(Clone, Default)]
pub(super) struct PlaybackCancel {
    flag: Arc<AtomicBool>,
    waker: Arc<Mutex<Option<Waker>>>,
}

impl PlaybackCancel {
    pub(super) fn new() -> Self {
        Self::default()
    }

    #[cfg(all(test, feature = "ui-test-support"))]
    pub(super) fn from_flag(flag: Arc<AtomicBool>) -> Self {
        Self {
            flag,
            waker: Arc::new(Mutex::new(None)),
        }
    }

    pub(super) fn flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.flag)
    }

    pub(super) fn is_cancelled(&self) -> bool {
        self.flag.load(Ordering::Acquire)
    }

    pub(super) fn cancel(&self) {
        self.flag.store(true, Ordering::Release);
        if let Some(waker) = self
            .waker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            waker.wake();
        }
    }

    /// Wait until `timer` completes or this handle is cancelled. Returns `true`
    /// when woken by cancellation.
    async fn wait_timer(&self, mut timer: gpui::Task<()>) -> bool {
        std::future::poll_fn(|cx| {
            if self.is_cancelled() {
                return Poll::Ready(true);
            }
            {
                let mut slot = self
                    .waker
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                *slot = Some(cx.waker().clone());
            }
            if self.is_cancelled() {
                let _ = self
                    .waker
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                return Poll::Ready(true);
            }
            match Pin::new(&mut timer).poll(cx) {
                Poll::Ready(()) => {
                    let _ = self
                        .waker
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .take();
                    Poll::Ready(false)
                }
                Poll::Pending => Poll::Pending,
            }
        })
        .await
    }
}

impl EditorView {
    pub(super) fn set_browser_audition_gain(&mut self, gain: f32, cx: &mut Context<Self>) {
        self.surfaces.browser.update(cx, |surface, cx| {
            surface.state.audition_gain = gain;
            cx.notify();
        });
        if let Some(output) = self.browser.playback_output
            && let Some(audio) = self
                .audio
                .as_mut()
                .filter(|audio| matches_preview(audio, output))
        {
            let _ = audio.control.preview_set_gain(gain);
        }
    }

    pub(in crate::editor) fn cancel_browser_sample_playback(&mut self) {
        self.browser.playback_generation = self.browser.playback_generation.saturating_add(1);
        self.cancel_browser_playback_preparation();
        self.browser.playback_pending = None;
        if let Some(trace) = self.browser.playback_trace.take() {
            trace.record_terminal("cancelled");
        }
        let phase = self.browser.playback_phase;
        if matches!(phase, Phase::Preparing | Phase::Playing)
            && self.status == preview_status(phase)
        {
            self.status = preview_status(Phase::Idle).into();
        }
        self.browser.playback_phase = Phase::Idle;
        let output = self.browser.playback_output.take();
        let path = self.browser.playback_path.take();
        self.browser.playback_project_sample = None;
        self.browser.playback_fraction = 0.0;
        if let Some(output) = output
            && let Some(audio) = self
                .audio
                .as_mut()
                .filter(|audio| matches_preview(audio, output))
        {
            // Rapid navigation can replace an audible preview between UI ticks.
            if let Some(path) = path
                && let Some(snapshot) = audio.control.preview_snapshot()
                && snapshot.started
                && matches!(snapshot.phase, Phase::Playing | Phase::Finished)
            {
                self.browser.ratings.acknowledge(output, &path);
            }
            audio.control.preview_cancel();
        }
    }

    /// Stop the in-flight audition preparation within bounded work; its
    /// result is already stale because the playback generation moved on.
    pub(super) fn cancel_browser_playback_preparation(&self) {
        if let Some(cancel) = &self.browser.playback_in_flight {
            cancel.cancel();
        }
    }

    /// A completed sample drop (admitted into a device, track, Arrangement,
    /// Session or new track) ends that browser interaction, so it stops the
    /// active preview through the ordinary cancellation. A cancelled or refused
    /// drop leaves the preview playing until the user moves on.
    pub(in crate::editor) fn stop_browser_preview_for_drop(&mut self) {
        if self.browser.playback_output.is_some() || self.browser.playback_pending.is_some() {
            self.cancel_browser_sample_playback();
        }
    }

    pub(in crate::editor) fn play_relink_candidate(
        &mut self,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        self.play_browser_audio(BrowserPlaybackSource::File(path), 0.0, cx);
    }

    pub(in crate::editor) fn relink_candidate_playing(&self, path: &std::path::Path) -> bool {
        self.browser.playback_path.as_deref() == Some(path)
            && matches!(
                self.browser.playback_phase,
                Phase::Preparing | Phase::Playing
            )
    }

    pub(super) fn play_browser_sample(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        self.play_browser_sample_from(path, 0.0, cx);
    }

    pub(super) fn play_browser_sample_from(
        &mut self,
        path: PathBuf,
        fraction: f64,
        cx: &mut Context<Self>,
    ) {
        // Previously painted controls can retain a path across source validation.
        if self.browser.replacement.is_some()
            || self.browser_place_unavailable()
            || self.browser.section == BrowserSection::ProjectSamples
        {
            return;
        }
        self.play_browser_audio(BrowserPlaybackSource::File(path), fraction, cx);
    }

    pub(super) fn play_browser_project_sample_from(
        &mut self,
        key: &BrowserItemKey,
        fraction: f64,
        cx: &mut Context<Self>,
    ) {
        // A keyboard preview must not layer a dry audition over the track.
        if self.browser.replacement.is_some() {
            return;
        }
        if self.browser.section != BrowserSection::ProjectSamples {
            return;
        }
        let source = self.state.as_ref().and_then(|state| {
            let BrowserItemKey::ProjectSample(generation, revision, asset) = key else {
                return None;
            };
            if !self.project_sample_current(key) {
                return None;
            }
            let snapshot = state.canonical_audio_source.as_ref()?;
            let context = snapshot.context();
            if context.project_generation != *generation
                || state.audio_authoring_revision(context) != Some(*revision)
            {
                return None;
            }
            match snapshot.sources().get(asset)? {
                hex_session::AudioSourceBinding::Resident(audio) => Some(audio.clone()),
                hex_session::AudioSourceBinding::VerifiedFile(_) => None,
            }
        });
        let Some(source) = source else {
            self.cancel_browser_sample_playback();
            self.error =
                Some("sample preview unavailable · current resident source required".into());
            return;
        };
        self.play_browser_audio(
            BrowserPlaybackSource::ProjectSample(key.clone(), source),
            fraction,
            cx,
        );
    }

    pub(super) fn play_browser_audio(
        &mut self,
        source: BrowserPlaybackSource,
        fraction: f64,
        cx: &mut Context<Self>,
    ) {
        let fraction = if fraction.is_finite() {
            fraction.clamp(0.0, 1.0)
        } else {
            0.0
        };
        if self.browser.playback_output.is_some() {
            self.cancel_browser_sample_playback();
        }
        self.browser.playback_phase = Phase::Unavailable;
        self.browser.playback_fraction = fraction as f32;
        self.status = preview_status(Phase::Unavailable).into();
        if self.audio_pub.document_audio_mode == hex_session::DocumentAudioMode::VerifiedStreaming {
            self.error = Some("sample preview is unavailable in verified streaming mode".into());
            return;
        }
        let Some(generation) = self.browser.playback_generation.checked_add(1) else {
            self.error = Some("sample preview request counter exhausted".into());
            return;
        };
        if self
            .error
            .as_ref()
            .is_some_and(|error| error.starts_with("sample preview"))
        {
            self.error = None;
        }
        self.browser.playback_generation = generation;
        self.cancel_browser_playback_preparation();
        match &source {
            BrowserPlaybackSource::File(path) => {
                self.browser.playback_path = Some(path.clone());
                self.browser.playback_project_sample = None;
            }
            BrowserPlaybackSource::ProjectSample(key, _) => {
                self.browser.playback_path = None;
                self.browser.playback_project_sample = Some(key.clone());
            }
        }
        self.browser.playback_pending = None;
        let Some(audio) = self.audio.as_mut() else {
            self.error = Some("sample preview unavailable · no audio output".into());
            return;
        };
        let audition_gain = self.surfaces.browser.read(cx).state.audition_gain;
        let output_generation = match audio
            .control
            .preview_set_gain(audition_gain)
            .and_then(|()| audio.control.preview_request())
        {
            Ok(token) => token,
            Err(error) => {
                self.error = Some(format!("sample preview failed · {error}").into());
                return;
            }
        };
        let Some(output_identity) = audio.control.output_identity() else {
            self.error = Some("sample preview unavailable · audio output closed".into());
            return;
        };
        let output_sample_rate = audio.sample_rate;
        let queued = self.browser.playback_in_flight.is_some();
        let source_kind = match &source {
            BrowserPlaybackSource::File(_) => "file",
            BrowserPlaybackSource::ProjectSample(_, _) => "project_sample",
        };
        if let Some(previous) = self.browser.playback_trace.take() {
            previous.record_terminal("cancelled");
        }
        let trace = crate::diagnostics::BrowserAuditionTrace::start(
            cx,
            crate::diagnostics::BrowserAuditionClick {
                generation,
                output: output_identity,
                output_generation,
                source_kind,
                output_rate: output_sample_rate,
                start_fraction: fraction,
                queued,
            },
        );
        let request = PlaybackPreviewRequest {
            generation,
            output_generation,
            output_identity,
            source,
            sample_rate: output_sample_rate,
            start_fraction: fraction,
            trace: trace.clone(),
        };
        self.browser.playback_trace = trace;
        self.browser.playback_phase = Phase::Preparing;
        self.browser.playback_output = Some((output_identity, output_generation));
        self.status = preview_status(Phase::Preparing).into();
        if queued {
            self.browser.playback_pending = Some(request);
        } else {
            self.start_browser_sample_playback(request, cx);
        }
    }

    fn start_pending_browser_sample_playback(&mut self, cx: &mut Context<Self>) {
        let Some(request) = self.browser.playback_pending.take() else {
            return;
        };
        if self
            .audio
            .as_ref()
            .is_some_and(|audio| request.owns_output(audio))
        {
            self.start_browser_sample_playback(request, cx);
        } else if self.poll_browser_sample_playback() {
            cx.notify();
        }
    }

    pub(super) fn start_browser_sample_playback(
        &mut self,
        request: PlaybackPreviewRequest,
        cx: &mut Context<Self>,
    ) {
        if let BrowserPlaybackSource::File(path) = &request.source
            && hex_session::service::LibraryItemKind::from_path(path).is_none()
            && self.audition_tempo(&request).is_none()
        {
            self.start_windowed_browser_sample_playback(request.clone(), path.clone(), cx);
        } else {
            self.start_resident_browser_sample_playback(request, cx);
        }
    }

    pub(super) fn start_resident_browser_sample_playback(
        &mut self,
        request: PlaybackPreviewRequest,
        cx: &mut Context<Self>,
    ) {
        let cancel = PlaybackCancel::new();
        self.browser.playback_in_flight = Some(cancel.clone());
        let cancel_flag = cancel.flag();
        let sources = self.browser.preview_sources.clone();
        #[cfg(test)]
        let test_environment = std::sync::Arc::clone(&self.test_environment);
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            let source = request.source.clone();
            let sample_rate = request.sample_rate;
            let trace = request.trace.clone();
            let mode = match &source {
                BrowserPlaybackSource::File(_) => "resident",
                BrowserPlaybackSource::ProjectSample(_, _) => "project_sample",
            };
            let result = cx
                .background_executor()
                .spawn(async move {
                    #[cfg(test)]
                    let _test_environment = test_environment;
                    if let Some(trace) = &trace {
                        trace.record_worker_start(mode);
                    }
                    let prepared = match source {
                        BrowserPlaybackSource::File(path) => {
                            sources.prepare_playback(path, sample_rate, &cancel_flag)
                        }
                        BrowserPlaybackSource::ProjectSample(_, audio) => {
                            PreviewSources::prepare_resident_playback(
                                &audio,
                                sample_rate,
                                &cancel_flag,
                            )
                        }
                    };
                    if let (Ok(pcm), Some(trace)) = (&prepared, &trace) {
                        trace.record_pcm_ready(mode, pcm.frames().len());
                    }
                    prepared.map_err(|failure| failure.to_string())
                })
                .await;
            let _ = this.update(cx, |view, cx| {
                view.browser.playback_in_flight = None;
                let tempo = view.audition_tempo(&request);
                let source_current = match &request.source {
                    BrowserPlaybackSource::File(_) => true,
                    BrowserPlaybackSource::ProjectSample(key, _) => {
                        view.project_sample_current(key)
                    }
                };
                if request.generation == view.browser.playback_generation && !source_current {
                    view.cancel_browser_sample_playback();
                }
                if request.generation == view.browser.playback_generation
                    && source_current
                    && let Some(audio) = view
                        .audio
                        .as_mut()
                        .filter(|audio| request.owns_output(audio))
                {
                    let admitted = result.and_then(|pcm| {
                        let frames = pcm.frames().len();
                        let frame =
                            audition_geometry::frame_at_fraction(frames, request.start_fraction);
                        if let Some(beats) = tempo
                            .and_then(|bpm| sync::loop_length(bpm, frames, request.sample_rate))
                        {
                            audio.control.preview_publish_synced(
                                request.output_generation,
                                pcm,
                                beats,
                            )
                        } else {
                            audio.control.preview_publish_from(
                                request.output_generation,
                                pcm,
                                frame,
                            )
                        }
                        .map(|()| (frame, frames))
                        .map_err(|error| error.to_string())
                    });
                    match admitted {
                        Ok((frame, frames)) => {
                            if let Some(trace) = &request.trace {
                                trace.record_published(mode, frame, frames);
                            }
                            if view
                                .error
                                .as_ref()
                                .is_some_and(|error| error.starts_with("sample preview"))
                            {
                                view.error = None;
                            }
                            // Callback acknowledgement, not publication, marks playback.
                        }
                        Err(error) => {
                            audio.control.preview_cancel();
                            view.browser.playback_output = None;
                            if let Some(trace) = view.browser.playback_trace.take() {
                                trace.record_terminal("failed");
                            }
                            view.browser.playback_phase = Phase::Unavailable;
                            view.status = "sample preview failed".into();
                            view.error = Some(format!("sample preview failed · {error}").into())
                        }
                    }
                }
                view.start_pending_browser_sample_playback(cx);
                cx.notify();
            });
        })
        .detach();
    }
}
