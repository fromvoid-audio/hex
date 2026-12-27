//! Stream window preparation, commit, and role clearing on `StateView`.
use super::*;

/// The longest stretch of audio whose pages one preparation can protect.
const MAX_WINDOW_FRAMES: usize = 256;

impl StateView<'_> {
    pub(in crate::candidate_custody::eligible::publication) fn cancel_stream_pending(
        &mut self,
        domains: &mut [Option<DomainEnvelope>; 2],
    ) {
        if let Some(workspace) = self.streaming.as_mut() {
            workspace.cancel_pending(self.domain_refs, domains);
        }
    }
    pub(in crate::candidate_custody::eligible::publication) fn prepare_stream_window(
        &mut self,
        previous: Option<&mut StateView<'_>>,
        request: &mut StreamInstall<'_>,
        role: ProtectionRole,
    ) -> Result<Option<hex_engine::StreamChunkWindow>, hex_engine::Invalid> {
        self.prepare_stream_window_at(previous, request, role, None)
    }
    pub(in super::super) fn prepare_stream_window_at(
        &mut self,
        mut previous: Option<&mut StateView<'_>>,
        request: &mut StreamInstall<'_>,
        role: ProtectionRole,
        due: Option<u64>,
    ) -> Result<Option<hex_engine::StreamChunkWindow>, hex_engine::Invalid> {
        if request.tempo_cut.is_some() && (previous.is_none() || due.is_some()) {
            return Err(hex_engine::Invalid(
                "tempo cut requires its exact stream predecessor",
            ));
        }
        let refs = self.domain_refs;
        let workspace = self
            .streaming
            .as_mut()
            .filter(|w| w.valid())
            .ok_or(hex_engine::Invalid("stream demand workspace unavailable"))?;
        workspace.handoff_diagnostic = None;
        workspace.source_changed = false;
        workspace.read_failed = false;
        workspace.capacity_conflict = false;
        let runtime = self
            .runtime
            .as_mut()
            .ok_or(hex_engine::Invalid("stream runtime unavailable"))?;
        let context = runtime
            .source_context()
            .ok_or(hex_engine::Invalid("canonical stream context unavailable"))?;
        if context.project_generation != self.context_generation {
            return Err(hex_engine::Invalid("canonical stream context differs"));
        }
        let rate = runtime
            .sample_rate()
            .ok_or(hex_engine::Invalid("stream rate unavailable"))?;
        let predecessor = if role == ProtectionRole::Candidate {
            previous.as_ref().map(|old| old.correlation.owner)
        } else {
            workspace.predecessor
        };
        // A larger transaction may cover more distinct pages than the fixed
        // readiness reservation. At most nine pure attempts halve the 256-frame
        // maximum to one, without allocating or publishing a partial intent.
        // Failure at one frame retains the existing refusal.
        let mut frames = request.frames.min(MAX_WINDOW_FRAMES);
        // An edit that takes over from sounding output just before a page
        // boundary needs the next page within a few milliseconds, sooner than a
        // reader can deliver it. Ask for a full window while the old output
        // still plays. The part beyond this callback is optional: capacity
        // pressure or a failed read shrinks it again below. A first publication
        // has nothing to cover the wait, so it starts with what it needs now.
        if role == ProtectionRole::Candidate
            && due.is_none()
            && request.frames != 0
            && request.confirmed_fade.is_none()
            && previous
                .as_ref()
                .and_then(|old| old.runtime.as_ref()?.status())
                .is_some_and(|old| old.playing)
        {
            frames = MAX_WINDOW_FRAMES;
        }
        // Only an immediate successor shrinks after shared-pool capacity
        // refusal. Each retry replans its exact source and clock; the owner
        // cancels every partial domain intent before retrying. Current demand
        // and scheduled prewarm retain their existing limits and protection.
        if role == ProtectionRole::Candidate && due.is_none() {
            frames = frames.min(workspace.candidate_frame_limit);
        }
        let window = loop {
            for rows in &mut workspace.extents {
                rows.clear();
            }
            let domains = &*request.domains;
            let staged = workspace.pending_action.as_ref();
            let extents = &mut workspace.extents;
            let limit = workspace.limit;
            let overflow = std::cell::Cell::new(false);
            let mut visit = |extent: StreamResourceExtent| {
                let index = refs
                    .iter()
                    .flatten()
                    .find_map(|token| {
                        domains
                            .get(token.slot)
                            .and_then(Option::as_ref)
                            .filter(|pages| pages.inner.token == *token)
                            .and_then(|pages| pages.inner.loan.as_ref())
                            .is_some_and(|loan| loan.covers_resource_key(extent.source))
                            .then_some(token.slot)
                    })
                    .ok_or(hex_engine::Invalid(
                        "stream demand source lacks actual domain",
                    ))?;
                let result = Workspace::insert(extents, limit, index, extent);
                if result.is_err() {
                    overflow.set(true);
                }
                result
            };
            let planned = if let Some(due) = due {
                runtime.visit_pending_stream_chunk(due, frames, &mut visit)
            } else if let Some(previous) = previous.as_deref_mut() {
                let previous = previous
                    .runtime
                    .as_mut()
                    .ok_or(hex_engine::Invalid("stream predecessor unavailable"))?;
                let preview = if let Some(fade_remaining) = request.confirmed_fade {
                    runtime.preview_device_insert(previous, fade_remaining, frames, &mut visit)
                } else if let Some(cut) = &request.tempo_cut {
                    match cut {
                        TempoStreamWindow::Forecast(anchor) => {
                            runtime.forecast_tempo_cut(previous, frames, &mut visit, anchor)
                        }
                        TempoStreamWindow::Exact(anchor) => {
                            runtime.preview_tempo_cut(previous, frames, &mut visit, anchor)
                        }
                    }
                } else if request.fenced_restart {
                    runtime.preview_ordinary_fenced_restart(
                        previous,
                        frames,
                        request.pending_play.then_some(true),
                        &mut visit,
                    )
                } else if request.foreign_continuation {
                    runtime.preview_ordinary_with_stored_foreign_continuation(
                        previous,
                        frames,
                        request.pending_play.then_some(true),
                        &mut visit,
                    )
                } else {
                    runtime.preview_stream_handoff(
                        previous,
                        frames,
                        request.pending_play.then_some(true),
                        &mut visit,
                    )
                };
                match preview {
                    Ok(window) => Ok(window),
                    Err(_) if overflow.get() => {
                        Err(hex_engine::Invalid("exact stream demand capacity exceeded"))
                    }
                    Err(error) if error.is_transient() => {
                        // Preview has the same temporary release/tail pressure
                        // as the actual handoff. Keep the exact candidate in its
                        // deferred carrier and let the predecessor drain before
                        // replanning; this is not a page-readiness rejection.
                        workspace.cancel_pending(refs, request.domains);
                        workspace.handoff_diagnostic = Some(error);
                        return Ok(None);
                    }
                    Err(error) => {
                        workspace.handoff_diagnostic = Some(error);
                        return Err(hex_engine::Invalid("stream handoff demand refused"));
                    }
                }
            } else if let Some(staged) = staged.filter(|_| role == ProtectionRole::Transition) {
                runtime.visit_prepared_stream_action(&staged.prepared, frames, &mut visit)
            } else {
                runtime.visit_next_stream_chunk(
                    frames,
                    request.pending_play.then_some(true),
                    &mut visit,
                )
            };
            if overflow.get() && frames > 1 {
                frames = frames.div_ceil(2);
                continue;
            }
            // Only the preview knows that the edit removes a device. A page missed
            // after the fade of its stage began refuses the edit, so a removal
            // must not depend on pages beyond this callback.
            if frames > request.frames && runtime.native_removal_pending() {
                frames = request.frames;
                continue;
            }
            break planned?;
        };
        if request.frames == 0
            && (request.pending_play
                || workspace
                    .pending_action
                    .as_ref()
                    .is_some_and(|staged| staged.prepared.playing_after_commit()))
        {
            return Ok(None);
        }
        if due.is_none() {
            if workspace.role.is_some_and(|old| old != role) {
                workspace.cancel_pending(refs, request.domains);
            }
            workspace.role = Some(role);
            if role == ProtectionRole::Candidate {
                workspace.candidate_role = CandidateRole::Publication;
            }
        }
        let stamps = if due.is_some() {
            &mut workspace.prewarm_stamps
        } else {
            &mut workspace.stamps
        };
        let mut complete = true;
        for token in refs.into_iter().flatten() {
            let pages = envelope(request.domains, token)?;
            let rows = &workspace.extents[token.slot];
            let loan = pages
                .inner
                .loan
                .as_mut()
                .ok_or(hex_engine::Invalid("stream loan unavailable"))?;
            // Bounded by the caller's actual demand capacity. In particular a
            // worker CapacityExhausted receipt must release its pending key so
            // an old active window can retry after speculative pins clear.
            let mut failed_window = false;
            for _ in 0..workspace.limit {
                let Some((failure, outgoing_revision)) = loan.take_failure_with_outgoing_revision()
                else {
                    break;
                };
                // Pool pressure is retryable after ready pages are pumped and
                // stale buffers returned. Consuming its receipt releases the
                // failed pending key; continue bounded service below. Actual
                // source/read failures still refuse the affected window.
                let demanded = rows
                    .iter()
                    .any(|row| row.source == failure.key && row.page_index == failure.page_index);
                failed_window |=
                    failure.kind != hex_stream::StreamFailureKind::CapacityExhausted && demanded;
                workspace.source_changed |= demanded
                    && failure.kind == hex_stream::StreamFailureKind::SourceChanged
                    && matches!(failure.key, hex_engine::StreamResourceKey::Audio(_));
                workspace.read_failed |= current_read_failure(failure, demanded);
                if let Some(revision) = outgoing_revision
                    && !matches!(
                        failure.kind,
                        hex_stream::StreamFailureKind::CapacityExhausted
                            | hex_stream::StreamFailureKind::Cancelled
                    )
                {
                    pages.inner.outgoing_failure = Some((revision, failure));
                }
                pages.inner.last_failure = Some(failure);
            }
            if failed_window
                && !workspace.source_changed
                && role == ProtectionRole::Candidate
                && due.is_none()
                && window.frames > request.frames.max(1)
            {
                // The failed page may lie beyond this callback. Ask again for
                // the part that this callback plays before refusing the edit.
                workspace.candidate_frame_limit = request.frames.max(1);
                workspace.capacity_conflict = true;
                workspace.read_failed = false;
            }
            if failed_window {
                return Err(hex_engine::Invalid("stream worker readiness failed"));
            }
            if let Some(stamp) = stamps[token.slot] {
                let same = stamp.artifact == self.correlation.owner
                    && stamp.project_generation == context.project_generation
                    && stamp.editor_revision == context.editor_revision
                    && stamp.device_epoch == self.correlation.root
                    && stamp.device_rate == rate
                    && stamp.predecessor == predecessor
                    && stamp.admitted_command_prefix == request.command_prefix
                    && stamp.window == window;
                if !same || !loan.matches_resource_intent(role, stamp, rows) {
                    let _ = loan.cancel(role, stamp.request_epoch);
                    stamps[token.slot] = None;
                }
            }
            if stamps[token.slot].is_none() {
                let epoch = pages
                    .inner
                    .epoch
                    .checked_add(1)
                    .ok_or(hex_engine::Invalid("stream request epoch exhausted"))?;
                let stamp = ReadinessStamp {
                    request_epoch: epoch,
                    artifact: self.correlation.owner,
                    project_generation: context.project_generation,
                    editor_revision: context.editor_revision,
                    device_epoch: self.correlation.root,
                    device_rate: rate,
                    predecessor,
                    admitted_command_prefix: request.command_prefix,
                    window,
                };
                #[cfg(all(test, feature = "allocation-probe", feature = "stream-test-support"))]
                if role == ProtectionRole::Candidate && due.is_none() {
                    crate::candidate_window_probe::attempt(window.frames);
                }
                let submitted = loan.submit_resources(role, stamp, rows);
                #[cfg(all(test, feature = "allocation-probe", feature = "stream-test-support"))]
                if role == ProtectionRole::Candidate && due.is_none() && submitted.is_ok() {
                    crate::candidate_window_probe::accepted(token.slot);
                }
                if let Err(refusal) = submitted {
                    #[cfg(all(
                        test,
                        feature = "allocation-probe",
                        feature = "stream-test-support"
                    ))]
                    if role == ProtectionRole::Candidate
                        && due.is_none()
                        && refusal == hex_stream::ReadinessRefusal::Capacity
                    {
                        crate::candidate_window_probe::capacity(window.frames, token.slot);
                    }
                    workspace.capacity_conflict = refusal == hex_stream::ReadinessRefusal::Capacity;
                    if workspace.capacity_conflict
                        && role == ProtectionRole::Candidate
                        && due.is_none()
                        && window.frames > 1
                    {
                        workspace.candidate_frame_limit = window.frames.div_ceil(2);
                    }
                    return Err(hex_engine::Invalid("stream protection reservation refused"));
                }
                pages.inner.epoch = epoch;
                stamps[token.slot] = Some(stamp);
            }
            let stamp =
                stamps[token.slot].ok_or(hex_engine::Invalid("stream intent unavailable"))?;
            if !loan.is_resource_protected(role, stamp, rows) {
                match loan
                    .service(role, stamp, workspace.limit, workspace.limit)
                    .map_err(|_| hex_engine::Invalid("stream readiness service refused"))?
                {
                    ReadinessProgress::Pending => complete = false,
                    ReadinessProgress::InstalledProtected => {
                        if !loan.acknowledge_resources(role, stamp, rows) {
                            return Err(hex_engine::Invalid("stream readiness receipt differs"));
                        }
                    }
                }
            }
        }
        if !complete {
            return Ok(None);
        }
        for token in refs.into_iter().flatten() {
            let stamp =
                stamps[token.slot].ok_or(hex_engine::Invalid("stream stamp unavailable"))?;
            if !envelope(request.domains, token)?
                .inner
                .loan
                .as_ref()
                .is_some_and(|loan| {
                    loan.can_promote_resources(role, stamp, &workspace.extents[token.slot])
                })
            {
                return Err(hex_engine::Invalid("stream protected role cannot commit"));
            }
        }
        if due.is_none() {
            workspace.predecessor = predecessor;
        }
        Ok(Some(window))
    }
    pub(in crate::candidate_custody::eligible::publication) fn prepare_stream_commit<'a>(
        &mut self,
        domains: &'a mut [Option<DomainEnvelope>; 2],
    ) -> Result<[Option<hex_stream::PreparedRolePromotion<'a>>; 2], hex_engine::Invalid> {
        let workspace = self
            .streaming
            .as_ref()
            .ok_or(hex_engine::Invalid("stream workspace unavailable"))?;
        let role = workspace
            .role
            .ok_or(hex_engine::Invalid("stream role unavailable"))?;
        let (left, right) = domains.split_at_mut(1);
        let prepare = |index: usize, pages: &'a mut Option<DomainEnvelope>| {
            let token = self
                .domain_refs
                .into_iter()
                .flatten()
                .find(|token| token.slot == index);
            let Some(token) = token else {
                return Ok(None);
            };
            let stamp =
                workspace.stamps[index].ok_or(hex_engine::Invalid("stream stamp unavailable"))?;
            let loan = pages
                .as_mut()
                .filter(|pages| pages.inner.token == token)
                .and_then(|pages| pages.inner.loan.as_mut())
                .ok_or(hex_engine::Invalid("stream exact loan unavailable"))?;
            loan.prepare_resource_promotion(role, stamp, &workspace.extents[index])
                .map(Some)
                .ok_or(hex_engine::Invalid("stream protected commit refused"))
        };
        Ok([prepare(0, &mut left[0])?, prepare(1, &mut right[0])?])
    }
    pub(in crate::candidate_custody::eligible::publication) fn record_stream_commit(&mut self) {
        if let Some(workspace) = self.streaming.as_mut() {
            workspace.active = workspace.stamps;
            workspace.stamps = [None; 2];
            if matches!(workspace.candidate_role, CandidateRole::Publication) {
                workspace.candidate_role = CandidateRole::None;
            }
            workspace.role = None;
        }
    }
}

impl StateView<'_> {
    pub(in crate::candidate_custody::eligible::publication) fn clear_stream_roles(
        &mut self,
        domains: &mut [Option<DomainEnvelope>; 2],
    ) {
        self.cancel_stream_pending(domains);
        if let Some(workspace) = self.streaming.as_mut() {
            workspace.page_fade = Default::default();
            for token in self.domain_refs.into_iter().flatten() {
                if let Some(stamp) = workspace.active[token.slot].take()
                    && let Ok(pages) = envelope(domains, token)
                    && let Some(loan) = pages.inner.loan.as_mut()
                {
                    let _ = loan.cancel(ProtectionRole::Active, stamp.request_epoch);
                }
            }
        }
    }
}
