//! Borrowed `MediaPages` adapter and streamed callback rendering on `ActiveView`.
use super::*;

struct PagePair<'a> {
    left: Option<hex_stream::ProtectedStreamPages<'a>>,
    right: Option<hex_stream::ProtectedStreamPages<'a>>,
}
impl hex_engine::MediaPages for PagePair<'_> {
    fn page(
        &mut self,
        key: hex_engine::StreamSourceKey,
        index: u64,
    ) -> Option<hex_engine::BorrowedMediaPage<'_>> {
        if let Some(page) = self.left.as_mut().and_then(|pages| pages.page(key, index)) {
            return Some(page);
        }
        self.right.as_mut()?.page(key, index)
    }
    fn scalar_page(
        &mut self,
        key: hex_engine::ScalarSourceKey,
        index: u64,
    ) -> Option<hex_engine::BorrowedScalarPage<'_>> {
        if let Some(page) = self
            .left
            .as_mut()
            .and_then(|pages| pages.scalar_page(key, index))
        {
            return Some(page);
        }
        self.right.as_mut()?.scalar_page(key, index)
    }
    fn request_scalar_page(&mut self, _key: hex_engine::ScalarSourceKey, _index: u64) {}
    fn request_page(&mut self, _key: hex_engine::StreamSourceKey, _index: u64) {}
    fn prefetch_page(&mut self, key: hex_engine::StreamSourceKey, index: u64) {
        // Each endpoint ignores sources outside its catalog.
        for pages in [self.left.as_mut(), self.right.as_mut()]
            .into_iter()
            .flatten()
        {
            pages.prefetch_page(key, index);
        }
    }
    fn prefetch_lookahead_pages(&self) -> usize {
        match (&self.left, &self.right) {
            (Some(left), Some(right)) => left
                .prefetch_lookahead_pages()
                .min(right.prefetch_lookahead_pages()),
            (Some(pages), None) | (None, Some(pages)) => pages.prefetch_lookahead_pages(),
            (None, None) => 0,
        }
    }
    fn prefetch_exact_page(&mut self, key: hex_engine::StreamSourceKey, index: u64) {
        for pages in [self.left.as_mut(), self.right.as_mut()]
            .into_iter()
            .flatten()
        {
            pages.prefetch_exact_page(key, index);
        }
    }
    fn prefetch_scalar_page(&mut self, key: hex_engine::ScalarSourceKey, index: u64) {
        for pages in [self.left.as_mut(), self.right.as_mut()]
            .into_iter()
            .flatten()
        {
            pages.prefetch_scalar_page(key, index);
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StreamProgress {
    Complete,
    Buffering { committed_frames: usize },
}
pub(crate) struct StreamOutcome {
    pub(crate) progress: StreamProgress,
    pub(crate) play_applied: bool,
    pub(crate) readiness_refused: bool,
    pub(crate) source_changed: bool,
    pub(crate) read_failed: bool,
    pub(crate) fault: Option<hex_engine::Invalid>,
    pub(crate) action_rejection: Option<(u64, hex_engine::PlaybackActionRejection)>,
    pub(crate) action_applied: Option<u64>,
    pub(crate) activated: Option<u64>,
    pub(crate) missed_launch: Option<u64>,
}
#[derive(Default)]
pub(crate) struct StreamRenderLanes<'a, 'b, 'c, 'w> {
    pub(crate) protect_clock: bool,
    pub(crate) live: Option<hex_engine::LiveTrackAudioInput<'a>>,
    pub(crate) observer: Option<&'a mut hex_engine::NodeSignalObserver<'b>>,
    pub(crate) project: Option<&'a mut hex_engine::ProjectOutputTap<'b, 'c>>,
    pub(crate) foreign: Option<&'a mut dyn hex_lattice::foreign::ForeignProcessors>,
    pub(crate) wave: Option<&'w mut dyn hex_engine::WaveExecutor>,
}
impl ActiveView<'_> {
    pub(crate) fn clear_stream_roles(&mut self, domains: &mut [Option<DomainEnvelope>; 2]) {
        self.state.clear_stream_roles(domains);
    }
    fn silence_stream_suffix(&mut self, output: &mut [hex_engine::Frame], waiting_for_pages: bool) {
        output.fill([0.0; 2]);
        if let Some(workspace) = self.state.streaming.as_mut() {
            if waiting_for_pages {
                workspace.page_fade.apply(output, true);
            } else {
                workspace.page_fade = Default::default();
            }
        }
    }

    /// Cover one extra short block on a stopped start so a page boundary
    /// immediately after the first block need not interrupt audible playback.
    /// Give that optional page two callback intervals (5.8 ms at 128 frames
    /// and 44.1 kHz). Then require only the current block. Missing current
    /// audio still holds the clock until its pages are verified.
    pub(in super::super) fn prepare_render_transition(
        &mut self,
        request: &mut StreamInstall<'_>,
    ) -> Result<Option<hex_engine::StreamChunkWindow>, hex_engine::Invalid> {
        const MAX_PREROLL_ATTEMPTS: u8 = 2;
        let frames = request.frames;
        let stopped_play = request.pending_play
            && self
                .state
                .runtime
                .as_ref()
                .and_then(|runtime| runtime.status())
                .is_some_and(|status| !status.playing);
        if (1..=128).contains(&frames)
            && let Some(workspace) = self.state.streaming.as_mut()
            && workspace.play_preroll_attempts < MAX_PREROLL_ATTEMPTS
            && (stopped_play
                || workspace
                    .pending_action
                    .as_ref()
                    .is_some_and(|action| action.stopped_play_from))
        {
            workspace.play_preroll_attempts += 1;
            request.frames = frames * 2;
            let result =
                self.state
                    .prepare_stream_window(None, request, ProtectionRole::Transition);
            request.frames = frames;
            if result.is_ok()
                || !self
                    .state
                    .streaming
                    .as_ref()
                    .is_some_and(|w| w.capacity_conflict)
            {
                return result;
            }
            // Optional lookahead must never refuse an otherwise valid start.
            self.state.cancel_stream_pending(request.domains);
        }
        self.state
            .prepare_stream_window(None, request, ProtectionRole::Transition)
    }

    #[cfg(all(test, feature = "allocation-probe"))]
    pub(crate) fn render_streamed(
        &mut self,
        domains: &mut [Option<DomainEnvelope>; 2],
        pending_play: bool,
        command_prefix: u64,
        output: &mut [hex_engine::Frame],
        observer: Option<&mut hex_engine::NodeSignalObserver<'_>>,
    ) -> StreamOutcome {
        self.render_streamed_with_foreign(
            domains,
            pending_play,
            command_prefix,
            output,
            StreamRenderLanes {
                observer,
                ..Default::default()
            },
        )
    }
    // The window/transport arguments and borrowed observation lanes have
    // independent owners; foreign endpoints add no stored or adopted resource.
    pub(crate) fn render_streamed_with_foreign(
        &mut self,
        domains: &mut [Option<DomainEnvelope>; 2],
        pending_play: bool,
        command_prefix: u64,
        output: &mut [hex_engine::Frame],
        lanes: StreamRenderLanes<'_, '_, '_, '_>,
    ) -> StreamOutcome {
        let StreamRenderLanes {
            protect_clock,
            live,
            mut observer,
            mut project,
            mut foreign,
            mut wave,
        } = lanes;
        if let Some(workspace) = self.state.streaming.as_mut() {
            workspace.capacity_conflict = false;
            if !pending_play && workspace.pending_action.is_none() {
                workspace.play_preroll_attempts = 0;
            }
            if pending_play || workspace.pending_action.is_some() {
                workspace.page_fade = Default::default();
            }
        }
        let mut request = StreamInstall {
            domains,
            pending_play: false,
            command_prefix,
            frames: output.len(),
            fenced_restart: false,
            foreign_continuation: false,
            confirmed_fade: None,
            tempo_cut: None,
        };
        let (mut action_applied, mut action_rejection) = match self
            .resolve_stream_action(&mut request)
        {
            super::actions::ActionResolution::Ready(Some((ticket, Ok(())))) => (Some(ticket), None),
            super::actions::ActionResolution::Ready(Some((ticket, Err(reason)))) => {
                (None, Some((ticket, reason)))
            }
            super::actions::ActionResolution::Ready(None) => (None, None),
            super::actions::ActionResolution::Pending => {
                self.silence_stream_suffix(output, false);
                return StreamOutcome {
                    progress: StreamProgress::Buffering {
                        committed_frames: 0,
                    },
                    play_applied: false,
                    readiness_refused: false,
                    source_changed: false,
                    read_failed: false,
                    fault: None,
                    action_rejection: None,
                    action_applied: None,
                    activated: None,
                    missed_launch: None,
                };
            }
        };
        let mut committed = 0;
        let mut read_failed = false;
        let mut play_applied = false;
        let mut activated = None;
        let mut missed_launch = None;
        self.service_launch_prewarm(domains, command_prefix, output.len());
        while committed < output.len() {
            let seek_fade_remaining = self
                .state
                .streaming
                .as_ref()
                .and_then(|workspace| workspace.pending_seek_fade)
                .map(|fade| {
                    usize::try_from(fade.total.saturating_sub(fade.elapsed)).unwrap_or(usize::MAX)
                });
            let chunk_frames = match seek_fade_remaining {
                Some(remaining) => (output.len() - committed).min(remaining.max(1)),
                None => output.len() - committed,
            };
            let mut request = StreamInstall {
                domains,
                pending_play: pending_play && !play_applied,
                command_prefix,
                frames: chunk_frames,
                fenced_restart: false,
                foreign_continuation: false,
                confirmed_fade: None,
                tempo_cut: None,
            };
            let mut planned = self.prepare_render_transition(&mut request);
            let mut source_changed = self
                .state
                .streaming
                .as_mut()
                .is_some_and(|workspace| std::mem::take(&mut workspace.source_changed));
            read_failed |= self
                .state
                .streaming
                .as_mut()
                .is_some_and(|workspace| std::mem::take(&mut workspace.read_failed));
            if !matches!(planned, Ok(Some(_))) && self.revoke_launch_prewarm(request.domains) {
                if let Some(scheduled) = self
                    .state
                    .streaming
                    .as_mut()
                    .and_then(|w| w.scheduled.as_mut())
                {
                    scheduled.pressure_blocked = true;
                }
                // Do not re-pin on a later callback until actual old audio
                // commits; a worker request must get a chance to use the pool.
                // Current audio has priority over revocable future pins. One
                // bounded retry, retaining the actual original PendingRoute due.
                planned = self.state.prepare_stream_window(
                    None,
                    &mut request,
                    ProtectionRole::Transition,
                );
                source_changed |= self
                    .state
                    .streaming
                    .as_mut()
                    .is_some_and(|workspace| std::mem::take(&mut workspace.source_changed));
                read_failed |= self
                    .state
                    .streaming
                    .as_mut()
                    .is_some_and(|workspace| std::mem::take(&mut workspace.read_failed));
            }
            // The outgoing range has committed up to this exact cut. A
            // recording cannot wait for the incoming page. Drop the whole
            // launch, then make one bounded request for the original mix.
            // If that is missing too, keep the ordinary buffering path.
            if protect_clock
                && !matches!(planned, Ok(Some(_)))
                && let Some(ticket) = self.decline_late_launch(request.domains)
            {
                missed_launch = Some(ticket);
                planned = self.state.prepare_stream_window(
                    None,
                    &mut request,
                    ProtectionRole::Transition,
                );
                source_changed |= self
                    .state
                    .streaming
                    .as_mut()
                    .is_some_and(|w| std::mem::take(&mut w.source_changed));
                read_failed |= self
                    .state
                    .streaming
                    .as_mut()
                    .is_some_and(|w| std::mem::take(&mut w.read_failed));
            }
            let window = match planned {
                Ok(Some(window)) => window,
                result => {
                    let refused = result.is_err();
                    // Keep partial ready pages under their exact pending intent
                    // across buffering callbacks. Changed demand or commands
                    // invalidate the stamp on the next preparation; failures
                    // still release it immediately.
                    if refused {
                        self.state.cancel_stream_pending(domains);
                    }
                    // A changed file cannot contribute more PCM. Fade only the
                    // last verified output, even if refusal beats the first hold.
                    self.silence_stream_suffix(
                        &mut output[committed..],
                        !pending_play && (source_changed || (!refused && !read_failed)),
                    );
                    // A missing outgoing page need not hold a seek after its
                    // output-only fade has reached silence. The destination
                    // still needs its own source-bound demand and promotion.
                    if self.state.streaming.as_ref().is_some_and(|workspace| {
                        workspace.pending_seek_fade.is_some()
                            && !workspace.capacity_conflict
                            && (refused || workspace.page_fade.settled_hold())
                    }) {
                        match self.complete_pending_seek_fade() {
                            Some(Ok(Some(ticket))) => action_applied = Some(ticket),
                            Some(Err((ticket, reason))) => {
                                action_rejection = Some((ticket, reason));
                            }
                            _ => {}
                        }
                    }
                    return StreamOutcome {
                        progress: StreamProgress::Buffering {
                            committed_frames: committed,
                        },
                        play_applied,
                        readiness_refused: refused,
                        source_changed,
                        read_failed,
                        fault: None,
                        action_rejection,
                        action_applied,
                        activated,
                        missed_launch,
                    };
                }
            };
            let mut promotions = match self.state.prepare_stream_commit(domains) {
                Ok(promotions) => promotions,
                Err(_) => {
                    self.silence_stream_suffix(&mut output[committed..], false);
                    return StreamOutcome {
                        progress: StreamProgress::Buffering {
                            committed_frames: committed,
                        },
                        play_applied,
                        readiness_refused: true,
                        source_changed: false,
                        read_failed,
                        fault: None,
                        action_rejection,
                        action_applied,
                        activated,
                        missed_launch,
                    };
                }
            };
            if pending_play && !play_applied {
                let play = self
                    .state
                    .runtime
                    .as_mut()
                    .ok_or(hex_engine::Invalid("stream current owner missing"))
                    .and_then(|runtime| {
                        runtime
                            .apply_declicked_action(hex_engine::PlaybackAction::Transport(
                                hex_engine::PlaybackCommand::Play,
                            ))
                            .map_err(|_| hex_engine::Invalid("ready stream Play refused"))
                    });
                if let Err(error) = play {
                    self.silence_stream_suffix(&mut output[committed..], false);
                    return StreamOutcome {
                        progress: StreamProgress::Buffering {
                            committed_frames: committed,
                        },
                        play_applied,
                        readiness_refused: false,
                        source_changed: false,
                        read_failed,
                        fault: Some(error),
                        action_rejection,
                        action_applied,
                        activated,
                        missed_launch,
                    };
                }
                play_applied = true;
            }
            let rendered_frames = if window.frames == 0
                && self
                    .state
                    .runtime
                    .as_ref()
                    .is_some_and(|runtime| runtime.renders_when_paused())
            {
                output.len() - committed
            } else {
                // Play may have protected a successor. Only render this output slice.
                window.frames.min(chunk_frames)
            };
            if rendered_frames == 0 {
                self.silence_stream_suffix(&mut output[committed..], false);
            } else {
                let (left, right) = promotions.split_at_mut(1);
                let mut pages = PagePair {
                    left: left[0].as_mut().map(|p| p.pages()),
                    right: right[0].as_mut().map(|p| p.pages()),
                };
                let mut shifted = observer
                    .as_deref_mut()
                    .map(|inner| hex_engine::ShiftedNodeSignalObserver::new(inner, committed));
                let observer: Option<&mut hex_engine::NodeSignalObserver<'_>> = shifted
                    .as_mut()
                    .map(|obs| obs as &mut hex_engine::NodeSignalObserver<'_>);
                let mut project_tap = project.as_deref_mut().map(|tap| tap.shifted(committed));
                let rendered = self
                    .state
                    .runtime
                    .as_mut()
                    .ok_or(hex_engine::Invalid("stream current owner missing"))
                    .and_then(|runtime| {
                        if let Some(live) = &live {
                            // A pending scene may divide this quantum. Input, processor
                            // offsets and page reads must share the exact same span.
                            let range = committed..committed + rendered_frames;
                            let input = live
                                .input
                                .get(range.clone())
                                .ok_or(hex_engine::Invalid("incomplete monitored input block"))?;
                            let mut refuse = hex_lattice::foreign::RefuseForeign;
                            let bank: &mut dyn hex_lattice::foreign::ForeignProcessors =
                                match &mut foreign {
                                    Some(f) => &mut **f,
                                    None => &mut refuse,
                                };
                            let mut window =
                                crate::prepared::NativeEffectWindow::new(bank, committed);
                            return runtime.render_with_live_track_audio(
                                &mut output[range],
                                hex_engine::LiveTrackAudioInput {
                                    track: live.track,
                                    input,
                                },
                                Some(&mut pages),
                                observer,
                                project_tap.as_mut(),
                                &mut window,
                            );
                        }
                        let wave = wave
                            .as_mut()
                            .map(|exec| &mut **exec as &mut dyn hex_engine::WaveExecutor);
                        if let Some(foreign) = foreign.as_mut() {
                            let mut window =
                                crate::prepared::NativeEffectWindow::new(&mut **foreign, committed);
                            runtime.render_with_foreign_processors_and_wave(
                                &mut output[committed..committed + rendered_frames],
                                Some(&mut pages),
                                observer,
                                project_tap.as_mut(),
                                &mut window,
                                wave,
                            )
                        } else {
                            runtime.render_with_pages_and_signal_observers_and_wave(
                                &mut output[committed..committed + rendered_frames],
                                &mut pages,
                                observer,
                                project_tap.as_mut(),
                                wave,
                            )
                        }
                    });
                if let Err(error) = rendered {
                    self.silence_stream_suffix(&mut output[committed..], false);
                    return StreamOutcome {
                        progress: StreamProgress::Buffering {
                            committed_frames: committed,
                        },
                        play_applied,
                        readiness_refused: false,
                        source_changed: false,
                        read_failed,
                        fault: Some(error),
                        action_rejection,
                        action_applied,
                        activated,
                        missed_launch,
                    };
                }
                if let Some(workspace) = self.state.streaming.as_mut() {
                    let rendered_slice = &mut output[committed..committed + rendered_frames];
                    if window.frames != 0 {
                        workspace.page_fade.apply(rendered_slice, false);
                    } else {
                        workspace.page_fade = Default::default();
                    }
                    if let Some(fade) = workspace.pending_seek_fade.as_mut() {
                        let total = fade.total.max(1);
                        let scale = 1.0 / total as f32;
                        for frame in rendered_slice.iter_mut() {
                            fade.elapsed = fade.elapsed.saturating_add(1).min(total);
                            let gain = (total - fade.elapsed) as f32 * scale;
                            frame[0] *= gain;
                            frame[1] *= gain;
                        }
                        if fade.elapsed >= total {
                            workspace.page_fade = Default::default();
                        } else if let Some(&last) = rendered_slice.last() {
                            workspace.page_fade.sync_last(last);
                        }
                    }
                }
                committed += rendered_frames;
            }
            for promotion in promotions.into_iter().flatten() {
                promotion.commit();
            }
            self.state.record_stream_commit();
            if window.frames != 0 {
                if let Some(scheduled) = self
                    .state
                    .streaming
                    .as_mut()
                    .and_then(|w| w.scheduled.as_mut())
                {
                    scheduled.pressure_blocked = false;
                }
                activated = self.observe_launch_activation(domains).or(activated);
            }
            if self
                .state
                .streaming
                .as_ref()
                .and_then(|workspace| workspace.pending_seek_fade)
                .is_some_and(|fade| fade.elapsed >= fade.total)
            {
                match self.complete_pending_seek_fade() {
                    Some(Ok(Some(ticket))) => action_applied = Some(ticket),
                    Some(Err((ticket, reason))) => action_rejection = Some((ticket, reason)),
                    Some(Ok(None)) if committed < output.len() => {
                        let mut resolve_request = StreamInstall {
                            domains,
                            pending_play: false,
                            command_prefix,
                            frames: output.len() - committed,
                            fenced_restart: false,
                            foreign_continuation: false,
                            confirmed_fade: None,
                            tempo_cut: None,
                        };
                        match self.resolve_stream_action(&mut resolve_request) {
                            super::actions::ActionResolution::Ready(Some((ticket, Ok(())))) => {
                                action_applied = Some(ticket);
                            }
                            super::actions::ActionResolution::Ready(Some((
                                ticket,
                                Err(reason),
                            ))) => {
                                action_rejection = Some((ticket, reason));
                            }
                            super::actions::ActionResolution::Ready(None) => {}
                            super::actions::ActionResolution::Pending => {
                                self.silence_stream_suffix(&mut output[committed..], false);
                                return StreamOutcome {
                                    progress: StreamProgress::Buffering {
                                        committed_frames: committed,
                                    },
                                    play_applied,
                                    readiness_refused: false,
                                    source_changed: false,
                                    read_failed,
                                    fault: None,
                                    action_rejection,
                                    action_applied,
                                    activated,
                                    missed_launch,
                                };
                            }
                        }
                    }
                    _ => {}
                }
            }
            if window.frames == 0 {
                break;
            }
        }
        StreamOutcome {
            progress: StreamProgress::Complete,
            play_applied,
            readiness_refused: false,
            source_changed: false,
            read_failed,
            fault: None,
            action_rejection,
            action_applied,
            activated,
            missed_launch,
        }
    }
}
