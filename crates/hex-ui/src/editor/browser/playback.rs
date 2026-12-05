//! Resident and windowed browser sample audition playback and polling.
use super::*;
use std::{
    future::Future,
    pin::Pin,
    sync::Mutex,
    task::{Poll, Waker},
};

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
        self.browser.playback_path = None;
        self.browser.playback_project_sample = None;
        self.browser.playback_fraction = 0.0;
        if let Some(output) = output
            && let Some(audio) = self
                .audio
                .as_mut()
                .filter(|audio| matches_preview(audio, output))
        {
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
        if self.browser_place_unavailable()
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
        if let BrowserPlaybackSource::File(path) = &request.source {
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
                        audio
                            .control
                            .preview_publish_from(request.output_generation, pcm, frame)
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

    pub(super) fn start_windowed_browser_sample_playback(
        &mut self,
        request: PlaybackPreviewRequest,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let cancel = PlaybackCancel::new();
        self.browser.playback_in_flight = Some(cancel.clone());
        #[cfg(test)]
        let test_environment = Arc::clone(&self.test_environment);
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            #[cfg(test)]
            let _test_environment = test_environment;
            let open_cancel = cancel.flag();
            let open_trace = request.trace.clone();
            let rate = request.sample_rate;
            let opened = cx
                .background_executor()
                .spawn(async move {
                    if let Some(trace) = &open_trace {
                        trace.record_worker_start("windowed");
                    }
                    PreviewWindowSource::open(path, rate, &open_cancel)
                })
                .await;
            let mut source = match opened {
                Ok(source) => source,
                Err(PreviewFailure::Cancelled) => {
                    let _ = this.update(cx, |view, cx| {
                        view.finish_browser_window_preparation(None, &request, cx)
                    });
                    return;
                }
                Err(PreviewFailure::Failed(_)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.browser.playback_in_flight = None;
                        if request.generation == view.browser.playback_generation
                            && !cancel.is_cancelled()
                            && view
                                .audio
                                .as_ref()
                                .is_some_and(|audio| request.owns_output(audio))
                        {
                            if let Some(trace) = &request.trace {
                                trace.record_header_fallback();
                            }
                            view.start_resident_browser_sample_playback(request, cx);
                        } else {
                            view.start_pending_browser_sample_playback(cx);
                        }
                    });
                    return;
                }
                Err(error) => {
                    let _ = this.update(cx, |view, cx| {
                        view.finish_browser_window_preparation(
                            Some(error.to_string()),
                            &request,
                            cx,
                        )
                    });
                    return;
                }
            };
            let total = match usize::try_from(source.output_frames()) {
                Ok(total) => total,
                Err(_) => {
                    let _ = this.update(cx, |view, cx| {
                        view.finish_browser_window_preparation(
                            Some("sample preview length is too large".into()),
                            &request,
                            cx,
                        )
                    });
                    return;
                }
            };
            let mut position = audition_geometry::frame_at_fraction(total, request.start_fraction);
            if !cancel.is_cancelled()
                && let Some(trace) = &request.trace
            {
                trace.record_header_read(source.source_rate(), rate, total, position);
            }
            let started = this.update(cx, |view, _| {
                if cancel.is_cancelled() || request.generation != view.browser.playback_generation {
                    return Ok(false);
                }
                let Some(audio) = view
                    .audio
                    .as_mut()
                    .filter(|audio| request.owns_output(audio))
                else {
                    return Ok(false);
                };
                audio
                    .control
                    .preview_begin_windows(request.output_generation, position, total)
                    .map(|()| true)
                    .map_err(|error| error.to_string())
            });
            match started {
                Ok(Ok(true)) => {}
                Ok(Ok(false)) | Err(_) => {
                    let _ = this.update(cx, |view, cx| {
                        view.finish_browser_window_preparation(None, &request, cx)
                    });
                    return;
                }
                Ok(Err(error)) => {
                    let _ = this.update(cx, |view, cx| {
                        view.finish_browser_window_preparation(Some(error), &request, cx)
                    });
                    return;
                }
            }
            let mut failure = None;
            while position < total && !cancel.is_cancelled() {
                let count = (total - position).min(BROWSER_PREVIEW_WINDOW_FRAMES);
                let read_cancel = cancel.flag();
                let read_trace = request.trace.clone();
                let read = cx
                    .background_executor()
                    .spawn(async move {
                        let result = source.read_window(position as u64, count, &read_cancel);
                        if let (Ok(frames), Some(trace)) = (&result, &read_trace) {
                            trace.record_pcm_ready("windowed", frames.len());
                        }
                        (source, result)
                    })
                    .await;
                source = read.0;
                let frames = match read.1 {
                    Ok(frames) => frames,
                    Err(PreviewFailure::Cancelled) => break,
                    Err(error) => {
                        failure = Some(error.to_string());
                        break;
                    }
                };
                let mut window = match hex_engine::Audio::new(rate, frames) {
                    Ok(window) => window,
                    Err(error) => {
                        failure = Some(error.to_string());
                        break;
                    }
                };
                loop {
                    let delivery = this.update(cx, |view, _| {
                        if cancel.is_cancelled()
                            || request.generation != view.browser.playback_generation
                        {
                            return WindowDelivery::Stale;
                        }
                        let Some(audio) = view
                            .audio
                            .as_mut()
                            .filter(|audio| request.owns_output(audio))
                        else {
                            return WindowDelivery::Stale;
                        };
                        audio.control.reclaim_preview();
                        match audio.control.preview_publish_window(
                            request.output_generation,
                            position,
                            window,
                        ) {
                            Ok(()) => WindowDelivery::Accepted,
                            Err(refusal)
                                if refusal.reason
                                    == hex_audio::sample_preview::WindowRefusalReason::Full =>
                            {
                                WindowDelivery::Full(refusal.audio)
                            }
                            Err(refusal) => WindowDelivery::Failed(refusal.to_string()),
                        }
                    });
                    match delivery {
                        Ok(WindowDelivery::Accepted) => {
                            if let Some(trace) = &request.trace {
                                trace.record_published("windowed", position, count);
                            }
                            position += count;
                            break;
                        }
                        Ok(WindowDelivery::Full(returned)) => {
                            window = returned;
                            if cancel
                                .wait_timer(
                                    cx.background_executor()
                                        .timer(std::time::Duration::from_millis(5)),
                                )
                                .await
                            {
                                break;
                            }
                        }
                        Ok(WindowDelivery::Failed(error)) => {
                            failure = Some(error);
                            break;
                        }
                        Ok(WindowDelivery::Stale) | Err(_) => {
                            cancel.cancel();
                            break;
                        }
                    }
                }
                if failure.is_some() {
                    break;
                }
            }
            let _ = this.update(cx, |view, cx| {
                view.finish_browser_window_preparation(failure, &request, cx)
            });
        })
        .detach();
    }

    pub(super) fn finish_browser_window_preparation(
        &mut self,
        failure: Option<String>,
        request: &PlaybackPreviewRequest,
        cx: &mut Context<Self>,
    ) {
        self.browser.playback_in_flight = None;
        if request.generation == self.browser.playback_generation
            && let Some(error) = failure
            && let Some(audio) = self
                .audio
                .as_mut()
                .filter(|audio| request.owns_output(audio))
        {
            audio.control.preview_cancel();
            self.browser.playback_output = None;
            if let Some(trace) = self.browser.playback_trace.take() {
                trace.record_terminal("failed");
            }
            self.browser.playback_phase = Phase::Unavailable;
            self.status = "sample preview failed".into();
            self.error = Some(format!("sample preview failed · {error}").into());
        }
        self.start_pending_browser_sample_playback(cx);
        cx.notify();
    }

    pub(in crate::editor) fn browser_preview_selected(
        &mut self,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.browser.results_focused || self.browser.section == BrowserSection::Instruments {
            return;
        }
        if self.browser.section == BrowserSection::ProjectSamples {
            if let Some(key) = self.browser_selected_item(cx) {
                self.play_browser_project_sample_from(&key, 0.0, cx);
            }
        } else if let Some(entry) = self.browser.random_context_sample.clone() {
            self.play_browser_sample(entry.path, cx);
        } else if let Some(entry) = self.browser_selected_entry(cx) {
            match entry.kind {
                EntryKind::WaveAudio => self.play_browser_sample(entry.path, cx),
                EntryKind::Directory => self.expand_browser_folder(entry.path, cx),
                EntryKind::Project => {}
            }
        }
        cx.notify();
    }

    pub(in crate::editor) fn poll_browser_sample_playback(&mut self) -> bool {
        let Some((identity, _)) = self.browser.playback_output else {
            return false;
        };
        if self
            .browser
            .playback_project_sample
            .as_ref()
            .is_some_and(|key| !self.project_sample_current(key))
        {
            self.cancel_browser_sample_playback();
            return true;
        }
        let snapshot = self
            .audio
            .as_ref()
            .filter(|audio| audio.control.output_identity() == Some(identity))
            .and_then(|audio| audio.control.preview_snapshot());
        self.accept_browser_sample_snapshot(snapshot)
    }

    pub(super) fn accept_browser_sample_snapshot(
        &mut self,
        snapshot: Option<hex_audio::sample_preview::Snapshot>,
    ) -> bool {
        let Some((_, generation)) = self.browser.playback_output else {
            return false;
        };
        let Some(snapshot) = snapshot else {
            return self.accept_browser_sample_phase(Phase::Unavailable);
        };
        if snapshot.generation != generation {
            if snapshot.phase == Phase::Unavailable {
                return self.accept_browser_sample_phase(Phase::Unavailable);
            }
            self.cancel_browser_sample_playback();
            self.status = "sample preview stopped".into();
            return true;
        }
        let mut progress_changed = false;
        if snapshot.frames > 0
            && matches!(
                snapshot.phase,
                Phase::Preparing | Phase::Playing | Phase::Finished
            )
        {
            let fraction = (snapshot.frame as f64 / snapshot.frames as f64).clamp(0.0, 1.0) as f32;
            let width = self
                .browser
                .waveform_bounds
                .get()
                .map_or(1.0, |bounds| f32::from(bounds.size.width).max(1.0));
            progress_changed =
                (fraction * width).floor() != (self.browser.playback_fraction * width).floor();
            self.browser.playback_fraction = fraction;
        }
        self.accept_browser_sample_phase(snapshot.phase) || progress_changed
    }

    pub(super) fn accept_browser_sample_phase(&mut self, phase: Phase) -> bool {
        if self.browser.playback_phase == phase {
            return false;
        }
        self.browser.playback_phase = phase;
        self.status = preview_status(phase).into();
        if phase == Phase::Playing
            && let Some((output, generation)) = self.browser.playback_output
            && let Some(trace) = self
                .browser
                .playback_trace
                .as_ref()
                .filter(|trace| trace.matches_output(output, generation))
        {
            trace.record_callback_ack();
        } else if matches!(phase, Phase::Finished | Phase::Idle) {
            self.browser.playback_output = None;
            if let Some(trace) = self.browser.playback_trace.take() {
                trace.record_terminal(if phase == Phase::Finished {
                    "finished"
                } else {
                    "cancelled"
                });
            }
        } else if phase == Phase::Unavailable {
            if let Some(trace) = self.browser.playback_trace.take() {
                trace.record_terminal("unavailable");
            }
            self.cancel_browser_sample_playback();
            self.browser.playback_phase = Phase::Unavailable;
            self.error = Some("sample preview unavailable · audio output stopped".into());
        }
        true
    }

    pub(super) fn browser_selection_audition(
        &mut self,
        path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        if self.browser.playback_path != path {
            if self.browser.playback_output.is_some() {
                self.cancel_browser_sample_playback();
                self.status = "sample preview stopped".into();
            } else {
                self.browser.playback_path = None;
                self.browser.playback_fraction = 0.0;
                self.browser.playback_phase = Phase::Idle;
            }
        }
        if self.browser.auto_audition
            && let Some(path) = path
        {
            self.play_browser_sample(path, cx);
        }
    }
}
