//! Control-side polling, cancellation, metadata/state queries, and source-reuse policy predicates.
use super::*;

pub(in crate::native_audio::plugins) fn check_cancel(
    cancellation: Option<&RequestCancellation>,
) -> Result<(), String> {
    if cancellation.is_some_and(RequestCancellation::preparation_expired) {
        Err("verified vst3 preparation timed out".into())
    } else if cancellation.is_some_and(RequestCancellation::is_cancelled) {
        Err("vst3 edit cancelled by document request or shutdown".into())
    } else {
        Ok(())
    }
}

pub(in crate::native_audio::plugins) const NATIVE_CONTROL_BUSY_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(5);

pub(in crate::native_audio::plugins) fn check_busy_deadline(
    deadline: std::time::Instant,
    cancellation: Option<&RequestCancellation>,
    timeout_message: &'static str,
) -> Result<(), String> {
    check_cancel(cancellation)?;
    if std::time::Instant::now() >= deadline {
        return Err(timeout_message.into());
    }
    Ok(())
}

pub(in crate::native_audio::plugins) fn captured_state_approved(
    control: &mut PublicationControl,
    binding: Binding,
    state: &NativeDeviceState,
    cancellation: Option<&RequestCancellation>,
) -> Result<bool, String> {
    let deadline = std::time::Instant::now() + NATIVE_CONTROL_BUSY_TIMEOUT;
    loop {
        check_busy_deadline(
            deadline,
            cancellation,
            "timed out waiting for vst3 state approval",
        )?;
        match control.try_native_source_approves_captured_state_typed_on_control(binding, state) {
            Err(
                hex_audio::prepared::NativeControlError::PreparationBusy
                | hex_audio::prepared::NativeControlError::SourceBusy,
            ) => poll_control(control),
            Ok(approved) => return Ok(approved),
            Err(error) => return Err(error.to_string()),
        }
    }
}

pub(in crate::native_audio::plugins) fn poll_control_nonblocking(control: &mut PublicationControl) {
    control.reclaim();
    control.poll_resident_publication();
}

pub(in crate::native_audio::plugins) fn poll_control(control: &mut PublicationControl) {
    // Wait on the control-side condvar up to 5 ms after reclaiming/polling so
    // background preparation wakes immediately instead of blind sleep-polling.
    control.wait_control_progress(std::time::Duration::from_millis(5));
}

pub(in crate::native_audio::plugins) fn poll_control_fast(control: &mut PublicationControl) {
    // Finer condvar wait cap (1 ms) for interactive VST3 parameter gestures.
    control.wait_control_progress(std::time::Duration::from_millis(1));
}

pub(in crate::native_audio::plugins) fn source_metadata(
    control: &mut PublicationControl,
    binding: Binding,
    cancellation: Option<&RequestCancellation>,
) -> Result<hex_audio::plugin_effects::EffectSourceMetadata, String> {
    let deadline = std::time::Instant::now() + NATIVE_CONTROL_BUSY_TIMEOUT;
    loop {
        check_busy_deadline(
            deadline,
            cancellation,
            "timed out waiting for vst3 source metadata",
        )?;
        match control.native_source_metadata_typed(binding) {
            Err(
                hex_audio::prepared::NativeControlError::PreparationBusy
                | hex_audio::prepared::NativeControlError::SourceBusy,
            ) => poll_control(control),
            Ok(metadata) => return Ok(metadata),
            Err(error) => return Err(error.to_string()),
        }
    }
}

pub(in crate::native_audio::plugins) fn original_state(
    control: &mut PublicationControl,
    binding: Binding,
    cancellation: Option<&RequestCancellation>,
) -> Result<NativeDeviceState, String> {
    let deadline = std::time::Instant::now() + NATIVE_CONTROL_BUSY_TIMEOUT;
    loop {
        check_busy_deadline(
            deadline,
            cancellation,
            "timed out waiting for original vst3 source state",
        )?;
        if let Some(state) = control.native_source_prepared_state(binding) {
            return Ok(state);
        }
        if matches!(
            control.native_source_preparation_progress(binding),
            Some(Progress::Failed | Progress::Retiring | Progress::Complete)
        ) {
            return Err(control
                .native_source_preparation_error(binding)
                .unwrap_or_else(|| "original vst3 source is unavailable".into()));
        }
        match control.native_source_metadata_typed(binding) {
            Ok(_)
            | Err(
                hex_audio::prepared::NativeControlError::PreparationBusy
                | hex_audio::prepared::NativeControlError::SourceBusy,
            ) => {}
            Err(error) => return Err(error.to_string()),
        }
        poll_control(control);
    }
}

pub(in crate::native_audio::plugins) fn requested_selection(
    input: &ResidentEffectPreparation<'_>,
    device: u64,
) -> Result<Option<AuthoredSelection>, String> {
    AuthoredSelection::from_targets_and_dense(
        input.authored_plugin_targets(device),
        input.modulated_plugin_target(device)?,
    )
    .map_err(str::to_owned)
}

pub(in crate::native_audio::plugins) fn source_covers_selection(
    armed: Option<&AuthoredSelection>,
    requested: Option<&AuthoredSelection>,
) -> bool {
    armed.and_then(AuthoredSelection::dense_parameter)
        == requested.and_then(AuthoredSelection::dense_parameter)
        && armed.map_or(requested.is_none(), |armed| armed.covers(requested))
}

/// Root's complete validated target set, including live metadata extensions.
pub(in crate::native_audio::plugins) fn armed_selection(
    control: &mut PublicationControl,
    binding: Binding,
    cancellation: Option<&RequestCancellation>,
) -> Result<Option<AuthoredSelection>, String> {
    let metadata = source_metadata(control, binding, cancellation)?;
    let class = metadata.selection().cid;
    AuthoredSelection::from_targets_and_dense(
        metadata
            .authored_base_values()
            .map(|(id, _)| (id, Some(class))),
        metadata.dense_parameter().map(|id| (id, class)),
    )
    .map_err(str::to_owned)
}

pub(in crate::native_audio::plugins) struct CanonicalBasesRequest<'a> {
    pub binding: Binding,
    pub state: &'a NativeDeviceState,
    pub selection: &'a AuthoredSelection,
    pub cancellation: Option<&'a RequestCancellation>,
    pub stopped: Option<(
        hex_audio::prepared::AppliedAudioSource,
        hex_audio::prepared::StoppedEditFence,
    )>,
    pub diagnostics: Option<&'a hex_diagnostics::DiagnosticsHandle>,
}

/// Consume the private query through disposal even after cancellation.
pub(in crate::native_audio::plugins) fn canonical_bases(
    host: &Hosting,
    control: &mut PublicationControl,
    request: CanonicalBasesRequest<'_>,
) -> Result<hex_audio::plugin_effects::CapturedCanonicalBases, String> {
    let CanonicalBasesRequest {
        binding,
        state,
        selection,
        cancellation,
        stopped,
        diagnostics,
    } = request;
    let started = std::time::Instant::now();
    let playing = control
        .status
        .playing
        .load(std::sync::atomic::Ordering::Acquire);
    let source = match stopped {
        Some((source, _)) => source,
        None => {
            control
                .status
                .native_parameter_source(playing)
                .ok_or("vst3 canonical source is not ready")?
                .0
        }
    };
    let begin_deadline = std::time::Instant::now() + NATIVE_CONTROL_BUSY_TIMEOUT;
    let mut query = loop {
        check_busy_deadline(
            begin_deadline,
            cancellation,
            "timed out beginning vst3 canonical bases capture",
        )?;
        let result = match stopped {
            Some((_, fence)) => host.begin_stopped_canonical_bases_capture_on_control(
                control, source, fence, binding, state, selection,
            ),
            None => host.begin_canonical_bases_capture_on_control(
                control, source, binding, state, selection, playing,
            ),
        };
        match result {
            Err(hex_audio::prepared::NativeControlError::PreparationBusy) => poll_control(control),
            result => break result.map_err(|error| error.to_string())?,
        }
    };
    let warm_reused = query.warm_reused();
    loop {
        let mut cancelled = || cancellation.is_some_and(RequestCancellation::is_cancelled);
        if let Some(result) = query.poll_on_control(control, &mut cancelled) {
            if let Some(log) = diagnostics {
                let targets = result.as_ref().map_or(0, |facts| facts.values().count());
                let _ = log.record_typed(
                    hex_diagnostics::Level::Debug,
                    hex_diagnostics::Category::Audio,
                    &format!(
                        "vst3_scratch v=1 kind=canonical_bases warm={warm_reused} targets={targets} ok={} elapsed_us={}",
                        result.is_ok(),
                        started.elapsed().as_micros(),
                    ),
                );
            }
            return result;
        }
        if query.poll_step_is_ready() {
            poll_control_nonblocking(control);
        } else {
            poll_control(control);
        }
    }
}

pub(in crate::native_audio::plugins) const fn retains_instrument_worker(
    is_instrument: bool,
    restoring: bool,
    playing: bool,
    live_override_commit: bool,
) -> bool {
    is_instrument && (restoring || playing || live_override_commit)
}

/// Whether a lane-only automation edit can retain the existing hosted worker
/// instead of spawning a fresh worker and detaching/reopening any open VST3
/// editor window.
///
/// Instruments retain on equal destination and processor configuration across
/// transport states; effects additionally require the tempo map and loop-wrap
/// origin budget (`preserves_timing`) to remain compatible with the existing
/// worker epoch.
pub(in crate::native_audio::plugins) const fn retains_lane_edit_worker(
    is_instrument: bool,
    same_destination: bool,
    same_processor: bool,
    preserves_timing: bool,
) -> bool {
    same_destination && same_processor && (is_instrument || preserves_timing)
}

/// Inputs to [`should_extend_edit_targets`].
#[derive(Clone, Copy)]
pub(in crate::native_audio::plugins) struct ExtendEditTargetsCheck {
    pub is_instrument: bool,
    pub preparing_edit: bool,
    pub fresh_source: bool,
    pub powering_on: bool,
    pub same_dense_parameter: bool,
    pub upstream_topology_changed: bool,
    pub preserves_timing: bool,
}

/// Whether `extend_edit_targets` should arm newly added sparse automation
/// parameters in-place on an existing accepted worker instead of letting
/// `prepare_edit_source` spawn a fresh worker.
pub(in crate::native_audio::plugins) const fn should_extend_edit_targets(
    check: ExtendEditTargetsCheck,
) -> bool {
    check.preparing_edit
        && !check.fresh_source
        && !check.powering_on
        && check.same_dense_parameter
        && !check.upstream_topology_changed
        && (check.is_instrument || check.preserves_timing)
}

pub(in crate::native_audio::plugins) const fn allows_approved_captured_state_reuse(
    retain_instrument: bool,
    preparing_edit: bool,
    restored_canonical_source: bool,
    unchanged_in_predecessor: bool,
    source_accepted: bool,
) -> bool {
    retain_instrument
        || !preparing_edit
        || restored_canonical_source
        || (unchanged_in_predecessor && source_accepted)
}

/// Whether upstream chain topology changes must be evaluated for surviving
/// downstream VST3 effects. Both ordinary edits (`preparing_edit`) and a ready
/// hosted VST3 insertion (`ready_plugin_insert`) can insert a device upstream of
/// an existing VST3 effect on the same project generation.
pub(in crate::native_audio::plugins) const fn evaluates_upstream_topology_change(
    preparing_edit: bool,
    ready_plugin_insert: bool,
) -> bool {
    preparing_edit || ready_plugin_insert
}

/// Whether `prepare_edit_source` must refuse due to an active `self.pending`
/// insertion. Ordinary edits still reject any concurrent pending insertion,
/// whereas companion downstream re-preparation for the exact ready insertion
/// context is allowed.
pub(in crate::native_audio::plugins) const fn blocks_edit_source_for_pending_insert(
    has_pending_insert: bool,
    preparing_edit: bool,
    matches_ready_insert: bool,
) -> bool {
    has_pending_insert && (preparing_edit || !matches_ready_insert)
}

/// Whether `matching_edit_source` must skip a predecessor worker binding and
/// prepare a fresh worker for this edit context instead. Sources already
/// prepared for the current edit context are always reused (for example on a
/// confirmed device-insert retry).
pub(in crate::native_audio::plugins) const fn skips_predecessor_edit_source(
    reintroduced: bool,
    upstream_topology_changed: bool,
    changed_state: bool,
    retain_source: bool,
    is_current_edit_context: bool,
) -> bool {
    (reintroduced || upstream_topology_changed || (changed_state && !retain_source))
        && !is_current_edit_context
}

/// Sequenced parameter continuations reuse the existing worker for effects and
/// for stopped, enabled, unlaned instruments whose idle-flushed capture already
/// matches the live worker state.
pub(in crate::native_audio::plugins) const fn allows_sequenced_candidate_reuse(
    is_instrument: bool,
    playing: bool,
    bypassed: Option<bool>,
    has_authored: bool,
) -> bool {
    !is_instrument || (!playing && matches!(bypassed, Some(false)) && !has_authored)
}

/// Whether `prepare_edit_source` should capture and carry forward the
/// predecessor worker's live runtime state into the fresh replacement worker
/// while retaining the device's unchanged canonical project state for host
/// configuration and save/edit matching.
///
/// Only chain-topology edits (reorders, cross-track moves, section moves,
/// upstream device insertions/removals, and their undo/redo edges) preserve
/// live runtime state; explicit authored-state changes (preset loads, A/B
/// switches, undo of a parameter commit), reloads, and power-on transitions
/// always restore the target authored state directly.
pub(in crate::native_audio::plugins) const fn preserves_predecessor_live_state(
    has_healthy_predecessor: bool,
    same_canonical_state_in_previous: bool,
    predecessor_matches_canonical: bool,
    reloading_device: bool,
    powering_on: bool,
) -> bool {
    has_healthy_predecessor
        && same_canonical_state_in_previous
        && predecessor_matches_canonical
        && !reloading_device
        && !powering_on
}

/// Pair the fresh worker's helper restore state with an optional distinct
/// canonical state. When the live captured state still equals the canonical
/// state, no separate canonical override is needed.
pub(in crate::native_audio::plugins) fn select_edit_restore_states(
    canonical: &NativeDeviceState,
    captured: Option<NativeDeviceState>,
) -> (NativeDeviceState, Option<NativeDeviceState>) {
    match captured {
        Some(live) if !live.processing_eq(canonical) => (live, Some(canonical.clone())),
        _ => (canonical.clone(), None),
    }
}
