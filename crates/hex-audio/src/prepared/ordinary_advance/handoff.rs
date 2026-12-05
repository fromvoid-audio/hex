//! Fenced refusal checks and runtime state inheritance for ordinary graph publications.
use super::super::*;

pub(super) struct FencedRefusalContext<'a> {
    pub(super) confirmed_insert: bool,
    pub(super) inserting: bool,
    pub(super) stale_fence_present: bool,
    pub(super) forced_refusal: bool,
    pub(super) active: Option<&'a ActivePublication>,
    pub(super) status: &'a Status,
    pub(super) transport_fade_active: bool,
    pub(super) stream_pending_play: bool,
    #[cfg(test)]
    pub(super) test_hooks: &'a mut super::super::callback::CallbackTestHooks,
}

pub(super) struct RuntimeHandoffContext<'a> {
    pub(super) fenced_refusal: Option<hex_engine::PlaybackHandoffError>,
    pub(super) forced_refusal: bool,
    pub(super) stale_fence: Option<hex_engine::PlaybackHandoffError>,
    pub(super) active: &'a mut Option<ActivePublication>,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) status: &'a Status,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) native_sources: &'a crate::candidate_custody::NativeEndpointBank,
}

pub(super) fn evaluate_ordinary_fenced_refusal(
    ctx: FencedRefusalContext<'_>,
    next: &Publication,
) -> Option<hex_engine::PlaybackHandoffError> {
    if ctx.confirmed_insert && !ctx.stale_fence_present {
        let active = ctx.active.and_then(ActivePublication::ordinary);
        let cut_is_current = || {
            next.approved_device_insert()
                .is_some_and(|basis| basis.cut_is_current(ctx.status, active))
        };
        if !cut_is_current() {
            Some(hex_engine::PlaybackHandoffError::RuntimeFenceChanged)
        } else if !next
            .fresh_runtime_cancellation
            .as_ref()
            .is_some_and(PublicationReceiptOwner::begin_confirmed_apply)
        {
            Some(hex_engine::PlaybackHandoffError::FreshRuntimeCancelled)
        } else {
            (!cut_is_current()).then_some(hex_engine::PlaybackHandoffError::RuntimeFenceChanged)
        }
    } else if let PublicationPolicy::DeviceInsert { fence, .. }
    | PublicationPolicy::InheritAtTempoCut(fence) = next.policy
        && !ctx.confirmed_insert
        && !ctx.stale_fence_present
        && !ctx.forced_refusal
    {
        #[cfg(test)]
        if let Some(barrier) = ctx.test_hooks.test_before_fresh_runtime_apply.take() {
            barrier.wait();
            barrier.wait();
        }
        if !next
            .fresh_runtime_cancellation
            .as_ref()
            .is_some_and(PublicationReceiptOwner::begin_apply)
        {
            Some(hex_engine::PlaybackHandoffError::FreshRuntimeCancelled)
        } else {
            #[cfg(test)]
            if let Some(barrier) = ctx
                .test_hooks
                .test_after_fresh_runtime_apply_decision
                .take()
            {
                barrier.wait();
                barrier.wait();
            }
            let active = ctx.active.and_then(ActivePublication::ordinary);
            let fence = if ctx.inserting {
                next.retained_insert_fence(fence)
            } else {
                fence
            };
            (Callback::runtime_fence_changed(ctx.status, active, fence)
                || ctx.status.consumed_command.load(Acquire) != fence.admitted_command_ticket
                || ctx.status.closing.load(Acquire)
                || ctx.transport_fade_active
                || ctx.stream_pending_play)
                .then_some(hex_engine::PlaybackHandoffError::RuntimeFenceChanged)
        }
    } else {
        None
    }
}

pub(super) fn perform_ordinary_runtime_handoff(
    ctx: RuntimeHandoffContext<'_>,
    next: &mut Publication,
) -> Option<Result<(), hex_engine::PlaybackHandoffError>> {
    if let Some(error) = ctx.fenced_refusal {
        Some(Err(error))
    } else if ctx.forced_refusal {
        Some(Err(hex_engine::PlaybackHandoffError::Session(
            hex_engine::SessionPlaybackError::ReleaseBankFull,
        )))
    } else if let Some(error) = ctx.stale_fence {
        Some(Err(error))
    } else if matches!(
        next.policy,
        PublicationPolicy::InstallFreshRuntime
            | PublicationPolicy::InstallFreshRuntimeIfUnchanged(_)
            | PublicationPolicy::InstallQuantizedSeekWhenReady { .. }
            | PublicationPolicy::InstallUnderStoppedArrangement(_)
            | PublicationPolicy::InstallUnderNativeEpoch(_)
            | PublicationPolicy::HandoffFromVerified { .. }
    ) {
        None
    } else {
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let foreign_continuation = matches!(
            next.policy,
            PublicationPolicy::InheritUnderNativeParameter { .. }
        ) && next.playback.has_foreign_continuation_states();
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let foreign_continuation = false;
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let mut guard = next.native_continuation.as_ref().and_then(|source| {
            next.playback
                .foreign_continuation_binding()
                .and_then(|binding| {
                    native_sources::reserve_parameter_observation(
                        ctx.native_sources,
                        ctx.status,
                        binding,
                        source,
                    )
                })
        });
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let isolated_fence_changed = foreign_continuation
            && next.native_continuation.is_none()
            && match next.policy {
                PublicationPolicy::InheritUnderNativeParameter {
                    source,
                    transport_epoch,
                    playing,
                } => {
                    // The graph pair was already compared. Recheck
                    // the concurrently changing source and transport.
                    ctx.status.native_parameter_source(playing) != Some((source, transport_epoch))
                        || ctx.status.device_fault.load(Acquire)
                        || ctx.status.render_fault.load(Acquire)
                        || ctx.status.admitted_ticket.load(Acquire)
                            != ctx.status.consumed_command.load(Acquire)
                }
                _ => true,
            };
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        let refused = isolated_fence_changed
            || next.native_continuation.is_some()
                && guard.as_mut().is_none_or(|guard| {
                    !guard.try_order_before_revocation()
                        || ctx
                            .status
                            .device_fault
                            .compare_exchange(false, false, AcqRel, Acquire)
                            .is_err()
                        || ctx
                            .status
                            .render_fault
                            .compare_exchange(false, false, AcqRel, Acquire)
                            .is_err()
                        || ctx
                            .status
                            .pending_stop_marker
                            .compare_exchange(0, 0, AcqRel, Acquire)
                            .is_err()
                        || {
                            let consumed = ctx.status.consumed_command.load(Acquire);
                            ctx.status
                                .admitted_ticket
                                .compare_exchange(consumed, consumed, AcqRel, Acquire)
                                .is_err()
                        }
                });
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        let refused = false;
        if refused {
            Some(Err(hex_engine::PlaybackHandoffError::RuntimeFenceChanged))
        } else {
            ctx.active
                .as_mut()
                .and_then(ActivePublication::ordinary_mut)
                .map(|previous| {
                    let generation = next
                        .explicit_control_context
                        .then_some(next.control_context_generation);
                    let previous_generation = previous
                        .explicit_control_context
                        .then_some(previous.control_context_generation);
                    if let Some(cut) = next
                        .fresh_runtime_cancellation
                        .as_ref()
                        .and_then(|receipt| receipt.0.tempo_cut())
                    {
                        next.playback.try_inherit_runtime_with_tempo_anchor(
                            &mut previous.playback,
                            generation,
                            previous_generation,
                            &cut.anchor,
                        )
                    } else if matches!(next.policy, PublicationPolicy::InheritUnderArrangement(_))
                        && next.playback.live_restart_requested()
                    {
                        next.playback.try_restart_runtime_under_arrangement_fence(
                            &mut previous.playback,
                            generation,
                            previous_generation,
                        )
                    } else if foreign_continuation {
                        next.playback
                            .try_inherit_runtime_with_stored_foreign_continuation(
                                &mut previous.playback,
                                generation,
                                previous_generation,
                            )
                    } else {
                        next.playback.try_inherit_runtime_in_control_context(
                            &mut previous.playback,
                            generation,
                            previous_generation,
                        )
                    }
                })
        }
    }
}
