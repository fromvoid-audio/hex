//! Stream promotion preparation for ordinary graph publications.
use super::super::*;

pub(super) struct StreamPrepContext {
    pub(super) confirmed_insert: bool,
    pub(super) inserting: bool,
    pub(super) tempo_cut: bool,
    pub(super) stale_fence: bool,
    pub(super) forced_refusal: bool,
    pub(super) frames: Option<usize>,
}

pub(super) enum StreamCommitMode {
    ConfirmedInsert,
    Standard,
}

pub(super) enum StreamDeferKind {
    ForStreamPages,
    Immediate,
}

pub(super) enum StreamPrepOutcome {
    Ready(Option<StreamCommitMode>),
    Deferred(StreamDeferKind),
    Rejected(PlaybackHandoffRejection),
}

pub(super) fn acquire_ordinary_stream_promotions<'a>(
    next: &mut Publication,
    domain_pages: &'a mut [Option<crate::candidate_custody::DomainEnvelope>; 2],
) -> Option<[Option<hex_stream::PreparedRolePromotion<'a>>; 2]> {
    next.streams
        .as_mut()
        .and_then(|streams| streams.prepare_commit(domain_pages).ok())
}

impl Callback {
    pub(super) fn prepare_ordinary_stream_promotions(
        &mut self,
        next: &mut Publication,
        ctx: StreamPrepContext,
    ) -> StreamPrepOutcome {
        if ctx.confirmed_insert && !ctx.stale_fence && self.device_insert_uses_streams(next) {
            return StreamPrepOutcome::Ready(Some(StreamCommitMode::ConfirmedInsert));
        }
        if ctx.forced_refusal || ctx.confirmed_insert || ctx.stale_fence || next.streams.is_none() {
            return StreamPrepOutcome::Ready(None);
        }

        if let Some(outcome) = self.handle_pending_stream_window(next, ctx.frames) {
            return outcome;
        }

        self.cancel_active_stream_action();
        let (active_slot, domain_pages) = self.custody.active_and_domain_pages_mut();
        if let Some(mut active) = active_slot.and_then(ActivePublication::stream_view) {
            active.publication_replaces_prewarm(domain_pages);
        }

        if next.policy.inherits_runtime()
            && self
                .custody
                .active()
                .and_then(ActivePublication::ordinary)
                .is_some_and(|old| {
                    old.source_context.is_none_or(|context| {
                        context.project_generation != next.control_context_generation
                    })
                })
        {
            return StreamPrepOutcome::Rejected(PlaybackHandoffRejection::RuntimeFenceChanged);
        }

        if let Some(frames) = ctx.frames
            && let Some(outcome) = self.reserve_pre_install_stream_window(next, frames)
        {
            return outcome;
        }

        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let foreign_continuation = matches!(
            next.policy,
            PublicationPolicy::InheritUnderNativeParameter { .. }
        ) && next.playback.has_foreign_continuation_states();
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let foreign_continuation = false;

        let (prepared, preview_refused) = {
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            let guard = next.native_continuation.as_ref().and_then(|source| {
                next.playback
                    .foreign_continuation_binding()
                    .and_then(|binding| {
                        native_sources::reserve_parameter_observation(
                            self.plugins.native_sources(),
                            self.transport.status(),
                            binding,
                            source,
                        )
                    })
            });
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            let preview_refused = next.native_continuation.is_some()
                && guard.as_ref().is_none_or(|guard| !guard.is_live());
            #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
            let preview_refused = false;
            if preview_refused {
                (None, true)
            } else {
                let (active_slot, domain_pages, pending_play, stream_prefix) =
                    self.custody.stream_render_parts_mut();
                let previous = if next.policy.inherits_runtime() {
                    active_slot
                        .and_then(ActivePublication::ordinary_mut)
                        .and_then(|old| {
                            old.source_context
                                .map(|context| (&mut *old.playback, context, old.revision))
                        })
                } else {
                    None
                };
                let fenced_restart =
                    matches!(next.policy, PublicationPolicy::InheritUnderArrangement(_))
                        && next.playback.live_restart_requested();
                let stream_frames = if ctx.tempo_cut
                    && next.playback.contains_streamed_sources()
                    && ctx.frames.is_some_and(|count| count != 0)
                {
                    TEMPO_STREAM_WINDOW_FRAMES
                } else {
                    ctx.frames.unwrap_or(0)
                };
                let prepared = next.streams.as_mut().map(|streams| {
                    streams.prepare_install(
                        &mut next.playback,
                        previous,
                        &mut crate::candidate_custody::StreamInstall {
                            domains: domain_pages,
                            pending_play,
                            command_prefix: stream_prefix,
                            frames: stream_frames,
                            fenced_restart,
                            foreign_continuation,
                            confirmed_fade: None,
                            tempo_cut: next
                                .fresh_runtime_cancellation
                                .as_ref()
                                .and_then(|receipt| receipt.0.tempo_cut())
                                .map(|cut| {
                                    crate::candidate_custody::TempoStreamWindow::Exact(&cut.anchor)
                                }),
                        },
                    )
                });
                (prepared, false)
            }
        };

        if preview_refused {
            if let Some(streams) = next.streams.as_mut() {
                streams.cancel_install(self.custody.domain_pages_mut());
            }
            return StreamPrepOutcome::Rejected(PlaybackHandoffRejection::RuntimeFenceChanged);
        }

        match prepared {
            Some(Ok(Some(_))) => self.finalize_prepared_stream_install(next, ctx),
            Some(Ok(None)) => {
                let reason = next
                    .streams
                    .as_mut()
                    .and_then(|streams| streams.take_handoff_diagnostic())
                    .map_or(
                        PublicationWaitReason::StreamPages,
                        PublicationWaitReason::RuntimeHandoff,
                    );
                self.trace_audio(
                    AudioDiagnosticKind::PublicationWaiting { reason },
                    next.revision,
                    next.source_context,
                    ctx.frames.unwrap_or(0),
                );
                StreamPrepOutcome::Deferred(StreamDeferKind::ForStreamPages)
            }
            refused => self.handle_refused_stream_install(next, ctx.frames, refused),
        }
    }

    fn handle_pending_stream_window(
        &mut self,
        next: &mut Publication,
        frames: Option<usize>,
    ) -> Option<StreamPrepOutcome> {
        let pending_window = self
            .custody
            .active_mut()
            .and_then(ActivePublication::stream_view)
            .is_some_and(|active| active.has_pending_render_window());
        if !pending_window {
            return None;
        }
        if next.policy.inherits_runtime() {
            // Give an inheriting successor's predecessor a chance
            // to commit its exact pending window first, while
            // bounding a current demand that can never fit.
            if let Some(frames) = frames {
                let mut reservation = self.reserve_current_stream_window(frames);
                if matches!(
                    reservation,
                    Err(crate::candidate_custody::QuantumFailure::Capacity)
                ) {
                    if let Some(streams) = next.streams.as_mut() {
                        streams.cancel_install(self.custody.domain_pages_mut());
                    }
                    reservation = self.reserve_current_stream_window(frames);
                }
                match reservation {
                    Ok(Some(pins)) => self.custody.set_current_quantum_pins(Some(pins)),
                    Ok(None) | Err(crate::candidate_custody::QuantumFailure::PendingAction) => {}
                    Err(crate::candidate_custody::QuantumFailure::Capacity) => {
                        if !next
                            .streams
                            .as_mut()
                            .is_some_and(|streams| streams.retry_capacity_conflict())
                        {
                            if let Some(streams) = next.streams.as_mut() {
                                streams.cancel_install(self.custody.domain_pages_mut());
                            }
                            return Some(StreamPrepOutcome::Rejected(
                                PlaybackHandoffRejection::StreamedPageCapacity,
                            ));
                        }
                    }
                    Err(crate::candidate_custody::QuantumFailure::Invalid) => {
                        if let Some(streams) = next.streams.as_mut() {
                            streams.cancel_install(self.custody.domain_pages_mut());
                        }
                        return Some(StreamPrepOutcome::Rejected(
                            PlaybackHandoffRejection::StreamedPagesNotReady,
                        ));
                    }
                }
            }
            self.trace_audio(
                AudioDiagnosticKind::PublicationWaiting {
                    reason: PublicationWaitReason::PredecessorWindow,
                },
                next.revision,
                next.source_context,
                frames.unwrap_or(0),
            );
            return Some(StreamPrepOutcome::Deferred(StreamDeferKind::ForStreamPages));
        }
        // A fresh replacement is a recovery path when the current
        // source cannot complete; it must not wait on that source.
        let (active_slot, domain_pages) = self.custody.active_and_domain_pages_mut();
        if let Some(mut active) = active_slot.and_then(ActivePublication::stream_view) {
            active.cancel_pending_render_window(domain_pages);
        }
        None
    }

    fn reserve_pre_install_stream_window(
        &mut self,
        next: &mut Publication,
        frames: usize,
    ) -> Option<StreamPrepOutcome> {
        let mut reservation = self.reserve_current_stream_window(frames);
        if matches!(
            reservation,
            Err(crate::candidate_custody::QuantumFailure::Capacity)
        ) {
            if let Some(streams) = next.streams.as_mut() {
                streams.cancel_install(self.custody.domain_pages_mut());
            }
            reservation = self.reserve_current_stream_window(frames);
        }
        let refusal = match reservation {
            Ok(Some(pins)) => {
                let complete = pins.complete();
                self.custody.set_current_quantum_pins(Some(pins));
                if !complete && next.policy.inherits_runtime() {
                    if let Some(streams) = next.streams.as_mut() {
                        streams.cancel_install(self.custody.domain_pages_mut());
                    }
                    return Some(StreamPrepOutcome::Deferred(StreamDeferKind::ForStreamPages));
                }
                None
            }
            Ok(None) => None,
            Err(crate::candidate_custody::QuantumFailure::PendingAction) => {
                return Some(StreamPrepOutcome::Deferred(StreamDeferKind::ForStreamPages));
            }
            Err(crate::candidate_custody::QuantumFailure::Capacity) => {
                if next
                    .streams
                    .as_mut()
                    .is_some_and(|streams| streams.retry_capacity_conflict())
                {
                    return Some(StreamPrepOutcome::Deferred(StreamDeferKind::ForStreamPages));
                }
                Some(PlaybackHandoffRejection::StreamedPageCapacity)
            }
            Err(crate::candidate_custody::QuantumFailure::Invalid) => {
                Some(PlaybackHandoffRejection::StreamedPagesNotReady)
            }
        };
        if let Some(reason) = refusal {
            if let Some(streams) = next.streams.as_mut() {
                streams.cancel_install(self.custody.domain_pages_mut());
            }
            return Some(StreamPrepOutcome::Rejected(reason));
        }
        None
    }

    fn finalize_prepared_stream_install(
        &mut self,
        next: &mut Publication,
        ctx: StreamPrepContext,
    ) -> StreamPrepOutcome {
        match self.advance_paged_native_removal(next) {
            Ok(true) => {}
            Ok(false) => {
                self.trace_audio(
                    AudioDiagnosticKind::PublicationWaiting {
                        reason: PublicationWaitReason::NativeRemovalFade,
                    },
                    next.revision,
                    next.source_context,
                    ctx.frames.unwrap_or(0),
                );
                return StreamPrepOutcome::Deferred(StreamDeferKind::Immediate);
            }
            Err(reason) => {
                if let Some(streams) = next.streams.as_mut() {
                    streams.cancel_install(self.custody.domain_pages_mut());
                }
                return StreamPrepOutcome::Rejected(reason);
            }
        }
        if !ctx.inserting
            && !ctx.tempo_cut
            && !ctx.confirmed_insert
            && next.policy.inherits_runtime()
            && !self.transport.status().stream_buffering.load(Acquire)
            && let Some(active) = self
                .custody
                .active_mut()
                .and_then(ActivePublication::ordinary_mut)
        {
            match next.playback.advance_mute_fade_from(&mut active.playback) {
                Ok(hex_engine::session_playback::NativeRemovalProgress::Fading) => {
                    self.trace_audio(
                        AudioDiagnosticKind::PublicationWaiting {
                            reason: PublicationWaitReason::NativeRemovalFade,
                        },
                        next.revision,
                        next.source_context,
                        ctx.frames.unwrap_or(0),
                    );
                    return StreamPrepOutcome::Deferred(StreamDeferKind::Immediate);
                }
                Ok(_) => {}
                Err(error) => {
                    if let Some(streams) = next.streams.as_mut() {
                        streams.cancel_install(self.custody.domain_pages_mut());
                    }
                    return StreamPrepOutcome::Rejected(PlaybackHandoffRejection::from_error(
                        error,
                    ));
                }
            }
        }
        // Page planning may span callbacks. Revalidate the
        // actual fence before promoting its protected pages.
        if let PublicationPolicy::InheritUnderArrangement(token) = next.policy
            && self.transport.status().sampler_edit.state(token) != StoppedEditFenceState::Ready
        {
            if let Some(streams) = next.streams.as_mut() {
                streams.cancel_install(self.custody.domain_pages_mut());
            }
            return StreamPrepOutcome::Rejected(PlaybackHandoffRejection::RuntimeFenceChanged);
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        if let PublicationPolicy::InheritUnderNativeParameter {
            source,
            transport_epoch,
            playing,
        } = next.policy
        {
            let changed = !self.native_parameter_fence_matches(
                source,
                transport_epoch,
                playing,
                next.source_context,
            );
            let commands_pending = self.transport.status().admitted_ticket.load(Acquire)
                != self.transport.status().consumed_command.load(Acquire);
            if changed || commands_pending {
                if let Some(streams) = next.streams.as_mut() {
                    streams.cancel_install(self.custody.domain_pages_mut());
                }
                if changed {
                    return StreamPrepOutcome::Rejected(
                        PlaybackHandoffRejection::RuntimeFenceChanged,
                    );
                }
                self.restore_parameter_predecessor_prewarm(next);
                return StreamPrepOutcome::Deferred(StreamDeferKind::ForStreamPages);
            }
        }
        self.trace_audio(
            AudioDiagnosticKind::PublicationPrepared,
            next.revision,
            next.source_context,
            ctx.frames.unwrap_or(0),
        );
        StreamPrepOutcome::Ready(Some(StreamCommitMode::Standard))
    }

    fn handle_refused_stream_install<T>(
        &mut self,
        next: &mut Publication,
        frames: Option<usize>,
        refused: Option<Result<Option<T>, Invalid>>,
    ) -> StreamPrepOutcome {
        let capacity_conflict = next
            .streams
            .as_ref()
            .is_some_and(|streams| streams.capacity_conflict());
        if capacity_conflict
            && next
                .streams
                .as_mut()
                .is_some_and(|streams| streams.retry_candidate_capacity_conflict())
        {
            if let Some(streams) = next.streams.as_mut() {
                streams.cancel_install(self.custody.domain_pages_mut());
            }
            return StreamPrepOutcome::Deferred(StreamDeferKind::ForStreamPages);
        }
        let source_changed = next
            .streams
            .as_mut()
            .is_some_and(|streams| streams.take_source_changed());
        let handoff = next
            .streams
            .as_mut()
            .and_then(|streams| streams.take_handoff_diagnostic());
        let detail = match refused {
            Some(Err(error)) => error.0,
            _ => "stream preparation state unavailable",
        };
        self.trace_audio(
            AudioDiagnosticKind::StreamPreflightFailed { detail, handoff },
            next.revision,
            next.source_context,
            frames.unwrap_or(0),
        );
        if let Some(streams) = next.streams.as_mut() {
            streams.cancel_install(self.custody.domain_pages_mut());
        }
        StreamPrepOutcome::Rejected(if source_changed {
            PlaybackHandoffRejection::StreamSourceChanged
        } else {
            handoff.map_or(
                if capacity_conflict {
                    PlaybackHandoffRejection::StreamedPageCapacity
                } else {
                    PlaybackHandoffRejection::StreamedPagesNotReady
                },
                PlaybackHandoffRejection::from_error,
            )
        })
    }
}
