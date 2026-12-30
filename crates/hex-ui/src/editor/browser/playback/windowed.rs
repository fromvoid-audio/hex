//! Windowed browser sample audition, snapshot polling, and selection audition.
use super::*;

impl EditorView {
    pub(in crate::editor::browser) fn start_windowed_browser_sample_playback(
        &mut self,
        request: PlaybackPreviewRequest,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) {
        let cancel = PlaybackCancel::new();
        self.browser.playback_in_flight = Some(cancel.clone());
        #[cfg(test)]
        let test_environment = Arc::clone(&self.test_environment);
        // Submit the file probe during selection, before the next UI turn.
        // Output ownership is still checked on the foreground before publication.
        let open_cancel = cancel.flag();
        let open_trace = request.trace.clone();
        let rate = request.sample_rate;
        let open = cx.background_executor().spawn(async move {
            if let Some(trace) = &open_trace {
                trace.record_worker_start("windowed");
            }
            PreviewWindowSource::open(path, rate, &open_cancel)
        });
        let this = cx.entity().downgrade();
        cx.spawn(async move |_, cx| {
            #[cfg(test)]
            let _test_environment = test_environment;
            let mut source = match open.await {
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

    pub(in crate::editor::browser) fn finish_browser_window_preparation(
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
        if !self.browser.results_focused {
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
                EntryKind::WaveAudio | EntryKind::LibraryItem => {
                    self.play_browser_sample(entry.path, cx)
                }
                EntryKind::Directory => self.expand_browser_folder(entry.path, cx),
                EntryKind::Project | EntryKind::DevicePreset | EntryKind::DevicePackage => {}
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

    pub(in crate::editor::browser) fn accept_browser_sample_snapshot(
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
        if snapshot.started
            && matches!(snapshot.phase, Phase::Playing | Phase::Finished)
            && let Some(output) = self.browser.playback_output
            && let Some(path) = self.browser.playback_path.as_deref()
        {
            self.browser.ratings.acknowledge(output, path);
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

    pub(in crate::editor::browser) fn accept_browser_sample_phase(&mut self, phase: Phase) -> bool {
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

    pub(in crate::editor::browser) fn browser_selection_audition(
        &mut self,
        path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) {
        self.browser.project_mix = None;
        if let Some(path) = path
            .as_ref()
            .filter(|path| hex_library::is_supported_audio_extension(path.extension()))
        {
            self.browser.last_sample = Some(path.clone());
        }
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
        if self.browser.replacement.is_some() {
            self.preview_replacement(cx);
            return;
        }
        if path.is_none() && self.browser.section == BrowserSection::Projects {
            self.refresh_project_mix(self.browser.auto_audition, cx);
        } else if self.browser.auto_audition
            && let Some(path) = path
        {
            self.play_browser_sample(path, cx);
        }
    }
}
