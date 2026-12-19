//! Retiring-editor replay capture, isolated successor confirmation, and recovery page reads.
use super::*;

impl Plugins {
    pub(in crate::native_audio) fn capture_retiring_editor_replay(
        &mut self,
        control: &mut PublicationControl,
        batch: &RetiringEditorBatch,
        mode: RetiringEditorReplayMode<'_>,
        desired: Option<&CanonicalAudioSourceSnapshot>,
        cancellation: Option<&RequestCancellation>,
    ) -> Result<PluginParameterCapture, String> {
        let index = self
            .sources
            .iter()
            .position(|source| source.binding == batch.source)
            .ok_or("vst3 retiring replay source changed")?;
        let successor = self.retiring_successor(index)?;
        if successor.binding != batch.successor
            || successor.context != batch.successor_context
            || self.parameter_gesture.is_some()
            || self.editor_recording.is_some()
            || !self.sources[index]
                .editor_retirement
                .batch
                .as_ref()
                .is_some_and(|pending| pending.replay_attempted && pending.offer == *batch)
        {
            return Err("vst3 retiring replay successor changed".into());
        }
        let binding = successor.binding;
        let desired = desired
            .filter(|desired| desired.context() == successor.context)
            .ok_or("vst3 replay canonical source changed")?;
        let mut target = None;
        desired
            .effect_preparation()
            .visit_plugin_devices(|destination, device, state| {
                if device == batch.device {
                    target = Some((destination, state));
                }
                Ok(())
            })?;
        let (destination, canonical) = target.ok_or("vst3 replay canonical target changed")?;
        let owner = destination.owner();
        let native = self
            .sources
            .iter()
            .find(|native| native.binding == binding)
            .ok_or("vst3 replay successor is unavailable")?;
        if native.owner != owner {
            return Err("vst3 replay successor owner differs".into());
        }
        let authored = native.authored.is_some();
        let identity = NativeProcessorIdentity::new(owner, batch.device)
            .map_err(|_| "vst3 replay target identity differs")?;
        let playing = control.status.playing.load(Acquire);
        let (source, transport_epoch) = control
            .status
            .native_parameter_source(playing)
            .filter(|(source, _)| {
                source.context == successor.context && source.output_identity == binding.root
            })
            .ok_or("vst3 replay applied source changed")?;
        let (expected, apply, isolate) = match mode {
            RetiringEditorReplayMode::VerifyExisting { points } => (points, None, authored),
            RetiringEditorReplayMode::Apply {
                verify_existing,
                cohorts,
                publication,
                manual_base,
            } => (verify_existing, Some((publication, cohorts)), manual_base),
        };
        if isolate {
            self.hold_editor_for_replay(control, binding, cancellation)?;
            let host = self
                .host
                .as_ref()
                .ok_or("qualified vst3 helper unavailable")?;
            if !expected.is_empty() {
                let selection = edits::armed_selection(control, binding, cancellation)?
                    .ok_or("vst3 canonical replay targets are unavailable")?;
                let bases = edits::canonical_bases(
                    host,
                    control,
                    edits::CanonicalBasesRequest {
                        binding,
                        state: canonical,
                        selection: &selection,
                        cancellation,
                        stopped: None,
                        diagnostics: self.diagnostics.as_ref(),
                    },
                )?;
                if expected
                    .iter()
                    .any(|point| !bases.values().any(|base| base == *point))
                {
                    return Err(
                        "vst3 replacement canonical base does not contain the retiring edit".into(),
                    );
                }
            }
            let current = |control: &PublicationControl| {
                control.status.native_parameter_source(playing) == Some((source, transport_epoch))
            };
            if !current(control) {
                self.retiring_replay_stopped = apply.is_some()
                    && stopped_on_replay_source(control, source, transport_epoch, playing);
                return Err("vst3 replay applied source changed".into());
            }
            let Some((publication, cohorts)) = apply else {
                return Ok(PluginParameterCapture {
                    before: canonical.clone(),
                    after: canonical.clone(),
                });
            };
            let captured = capture_isolated_replay(
                host,
                control,
                IsolatedReplayRequest {
                    canonical,
                    cohorts,
                    source,
                    binding,
                    playing,
                    cancellation,
                    #[cfg(all(test, feature = "allocation-probe"))]
                    capture_gate: self.replay_capture_gate.take(),
                },
            );
            let after = match captured {
                Ok(after) => after,
                Err(error) => {
                    self.retiring_replay_stopped =
                        matches!(error, ManualBaseCaptureError::SourceChanged)
                            && stopped_on_replay_source(control, source, transport_epoch, playing);
                    return Err(error.to_string());
                }
            }
            .with_host_metadata_from(canonical)
            .map_err(|error| error.to_string())?;
            if !current(control) {
                self.retiring_replay_stopped =
                    stopped_on_replay_source(control, source, transport_epoch, playing);
                return Err("vst3 replay applied source changed".into());
            }
            self.retiring_replay_capture = Some(ReplayCapture {
                binding,
                publication,
                identity,
                source,
                transport_epoch,
                playing,
                fact: None,
                before: canonical.clone(),
                after: after.clone(),
            });
            return Ok(PluginParameterCapture {
                before: canonical.clone(),
                after,
            });
        }
        if authored {
            return Err("vst3 replay requires an isolated canonical base".into());
        }
        if !expected.is_empty()
            && recovery_values(control, binding, expected, cancellation)?.as_slice() != expected
        {
            return Err("vst3 replacement does not already contain the retiring edit".into());
        }
        let mut available_recovery = if let Some((_, cohorts)) = apply {
            // A stopped successor cannot drain a pending editor gesture during
            // capture. Report its admitted edit before reading recovery state.
            // The guarded write below still rejects edits racing this query.
            confirm_unedited_successor(control, binding, cancellation)?;
            let mut targets: Vec<(u32, f64)> = Vec::new();
            for &point in cohorts.iter().flatten() {
                if !targets.iter().any(|target| target.0 == point.0) {
                    targets.push(point);
                }
            }
            recovery_values(control, binding, &targets, cancellation)?
        } else {
            Vec::new()
        };
        let before = capture(control, binding, cancellation)?;
        if !expected.is_empty() {
            let bound_before = before
                .clone()
                .with_host_metadata_from(canonical)
                .map_err(|error| error.to_string())?;
            if bound_before != *canonical {
                return Err("vst3 replay confirmation differs from canonical state".into());
            }
            confirm_unedited_successor(control, binding, cancellation)?;
            if control.status.native_parameter_source(playing) != Some((source, transport_epoch)) {
                return Err("vst3 replay applied source changed".into());
            }
        }
        let Some((publication, cohorts)) = apply else {
            return Ok(PluginParameterCapture {
                before: before.clone(),
                after: before,
            });
        };
        use NativeWorkerGuardedEditorWriteProgress as Progress;
        let deadline = Instant::now() + super::paused_monitor::PREPARATION_TIMEOUT;
        for points in cohorts {
            if Instant::now() >= deadline {
                return Err("vst3 retiring editor replay reached its preparation deadline".into());
            }
            if control.status.native_parameter_source(playing) != Some((source, transport_epoch)) {
                return Err("vst3 replay applied source changed".into());
            }
            let token = admit(control, cancellation, |control| {
                if let Some(previous) = &self.retiring_replay_restore {
                    control.begin_native_source_guarded_editor_write_after_on_control(
                        binding,
                        0,
                        &previous.written,
                        points,
                    )
                } else {
                    control.begin_native_source_guarded_editor_write_on_control(binding, 0, points)
                }
            })?;
            let outcome = guarded_terminal(control, binding, &token);
            if outcome == Ok(Progress::Conflict) {
                return Err("vst3 replacement accepted a newer editor edit".into());
            }
            // Preserve the first capture and the original values of exactly
            // the targets we might have changed, even after an unknown terminal.
            let mut restore = match self.retiring_replay_restore.take() {
                Some(mut restore) => {
                    restore.written = token;
                    restore
                }
                None => ReplayRestore {
                    source,
                    transport_epoch,
                    playing,
                    binding,
                    written: token,
                    values: Vec::new(),
                    before: before.clone(),
                },
            };
            restore.values.extend(
                available_recovery
                    .extract_if(.., |value| points.iter().any(|point| point.0 == value.0)),
            );
            self.retiring_replay_restore = Some(restore);
            match outcome? {
                Progress::Applied => {}
                Progress::ReadbackChanged => {
                    return Err("vst3 replacement returned a different replay value".into());
                }
                _ => return Err("vst3 retiring editor write lost its successor".into()),
            }
        }
        let restore = self
            .retiring_replay_restore
            .as_ref()
            .ok_or("vst3 retiring editor replay has no applied cohort")?;
        let capture = admit(control, cancellation, |control| {
            control.begin_native_capture_after_guarded_write_on_control(binding, &restore.written)
        })?;
        let fact = loop {
            use NativeWorkerGuardedCaptureProgress as Progress;
            match control.poll_native_capture_after_guarded_write_on_control(binding, &capture) {
                Ok(Progress::Pending) | Err(NativeControlError::PreparationBusy) => {
                    edits::poll_control(control)
                }
                Ok(Progress::Captured(fact)) => break fact,
                Ok(Progress::Refused(reason)) => return Err(reason.to_string()),
                Ok(Progress::Failed) => {
                    return Err("vst3 retiring editor capture lost its successor".into());
                }
                Err(reason) => return Err(reason.to_string()),
            }
        };
        confirm_unedited_successor(control, binding, cancellation)?;
        let after = admit(control, cancellation, |control| {
            control.approve_native_guarded_capture_on_control(binding, &fact)
        })?
        .with_host_metadata_from(canonical)
        .map_err(|error| error.to_string())?;
        if control.status.native_parameter_source(playing) != Some((source, transport_epoch)) {
            return Err("vst3 replay applied source changed".into());
        }
        self.retiring_replay_capture = Some(ReplayCapture {
            binding,
            publication,
            identity,
            source,
            transport_epoch,
            playing,
            fact: Some(fact),
            before: canonical.clone(),
            after: after.clone(),
        });
        Ok(PluginParameterCapture { before, after })
    }
}

pub(super) fn stopped_on_replay_source(
    control: &PublicationControl,
    source: AppliedAudioSource,
    transport_epoch: u64,
    was_playing: bool,
) -> bool {
    was_playing
        && !control.status.device_fault.load(Acquire)
        && !control.status.render_fault.load(Acquire)
        && control
            .status
            .native_parameter_source(false)
            .is_some_and(|(stopped, epoch)| stopped == source && epoch > transport_epoch)
}

struct IsolatedReplayRequest<'a> {
    canonical: &'a NativeDeviceState,
    cohorts: &'a [Vec<(u32, f64)>],
    source: AppliedAudioSource,
    binding: Binding,
    playing: bool,
    cancellation: Option<&'a RequestCancellation>,
    #[cfg(all(test, feature = "allocation-probe"))]
    capture_gate: Option<(
        std::sync::mpsc::SyncSender<()>,
        std::sync::mpsc::Receiver<()>,
    )>,
}

fn capture_isolated_replay(
    host: &Hosting,
    control: &mut PublicationControl,
    request: IsolatedReplayRequest<'_>,
) -> Result<NativeDeviceState, ManualBaseCaptureError> {
    let IsolatedReplayRequest {
        canonical,
        cohorts,
        source,
        binding,
        playing,
        cancellation,
        #[cfg(all(test, feature = "allocation-probe"))]
        capture_gate,
    } = request;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut scratch = loop {
        edits::check_cancel(cancellation).map_err(ManualBaseCaptureError::Failed)?;
        match host.begin_ordered_manual_base_capture_on_control(
            control, source, binding, canonical, cohorts, playing,
        ) {
            Err(NativeControlError::PreparationBusy | NativeControlError::SourceBusy)
                if Instant::now() < deadline =>
            {
                edits::poll_control(control)
            }
            result => {
                break result.map_err(|error| ManualBaseCaptureError::Failed(error.to_string()))?;
            }
        }
    };
    #[cfg(all(test, feature = "allocation-probe"))]
    if let Some((admitted, resume)) = capture_gate {
        admitted.send(()).unwrap();
        resume.recv_timeout(Duration::from_secs(2)).unwrap();
    }
    loop {
        let mut cancelled = || {
            cancellation.is_some_and(RequestCancellation::is_cancelled)
                || Instant::now() >= deadline
        };
        if let Some(terminal) = scratch.poll_on_control(control, &mut cancelled) {
            return terminal;
        }
        edits::poll_control(control);
    }
}

fn confirm_unedited_successor(
    control: &mut PublicationControl,
    binding: Binding,
    cancellation: Option<&RequestCancellation>,
) -> Result<(), String> {
    let token = admit(control, cancellation, |control| {
        control.begin_native_source_controller_query_on_control(
            binding,
            ControllerRequest::ReadEditorFrontier,
        )
    })?;
    loop {
        match control.poll_native_source_controller_query_on_control(binding, &token) {
            Ok(NativeWorkerControllerProgress::Pending)
            | Err(NativeControlError::PreparationBusy) => edits::poll_control(control),
            Ok(NativeWorkerControllerProgress::EditorFrontier(0)) => {
                return edits::check_cancel(cancellation);
            }
            Ok(NativeWorkerControllerProgress::EditorFrontier(_)) => {
                edits::check_cancel(cancellation)?;
                return Err("vst3 replacement accepted a newer editor edit".into());
            }
            _ => return Err("vst3 replacement editor input changed during capture".into()),
        }
    }
}

pub(super) fn guarded_terminal(
    control: &mut PublicationControl,
    binding: Binding,
    token: &NativeWorkerControllerQuery,
) -> Result<NativeWorkerGuardedEditorWriteProgress, String> {
    loop {
        match control.poll_native_source_guarded_editor_write_on_control(binding, token) {
            Ok(NativeWorkerGuardedEditorWriteProgress::Pending)
            | Err(NativeControlError::PreparationBusy) => edits::poll_control(control),
            result => return result.map_err(|error| error.to_string()),
        }
    }
}

pub(super) struct RecoveryPage {
    pub(super) first: u16,
    pub(super) total: u16,
    pub(super) descriptor_signature: [u8; 32],
    pub(super) page_len: usize,
    pub(super) editable_values: Vec<(u32, f64)>,
}

pub(super) fn recovery_values_with_pages(
    points: &[(u32, f64)],
    mut read_page: impl FnMut(u16) -> Result<RecoveryPage, String>,
) -> Result<Vec<(u32, f64)>, String> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(points.len())
        .map_err(|_| "vst3 replay value allocation failed")?;
    values.resize(points.len(), None);
    let mut first = 0_u16;
    let mut expected_total = None;
    let mut expected_signature = None;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline {
        let page = read_page(first)?;
        if page.first != first
            || *expected_total.get_or_insert(page.total) != page.total
            || *expected_signature.get_or_insert(page.descriptor_signature)
                != page.descriptor_signature
        {
            return Err("vst3 replay could not read the original controller values".into());
        }
        for &(id, normalized) in &page.editable_values {
            if let Some(index) = points.iter().position(|&(target, _)| target == id) {
                values[index] = Some((id, normalized));
            }
        }
        if values.iter().all(Option::is_some) {
            return Ok(values.into_iter().flatten().collect());
        }
        let next = first
            .checked_add(
                u16::try_from(page.page_len)
                    .map_err(|_| "vst3 replay could not read the original controller values")?,
            )
            .ok_or("vst3 replay could not read the original controller values")?;
        if next <= first || next >= page.total {
            break;
        }
        first = next;
    }
    Err("vst3 replay could not determine every prior parameter value".into())
}

fn recovery_values(
    control: &mut PublicationControl,
    binding: Binding,
    points: &[(u32, f64)],
    cancellation: Option<&RequestCancellation>,
) -> Result<Vec<(u32, f64)>, String> {
    recovery_values_with_pages(points, |first| {
        let request = admit(control, cancellation, |control| {
            control.begin_native_source_controller_query_on_control(
                binding,
                ControllerRequest::SelectedParameters { first },
            )
        })?;
        let page = loop {
            match control.poll_native_source_controller_query_on_control(binding, &request) {
                Ok(NativeWorkerControllerProgress::Pending)
                | Err(NativeControlError::PreparationBusy) => edits::poll_control(control),
                Ok(NativeWorkerControllerProgress::Page(page)) => break page,
                _ => return Err("vst3 replay could not read the original controller values".into()),
            }
        };
        let editable_values = page
            .as_slice()
            .iter()
            .filter(|parameter| parameter.is_editable())
            .map(|parameter| (parameter.id, parameter.normalized))
            .collect();
        Ok(RecoveryPage {
            first: page.first,
            total: page.total,
            descriptor_signature: page.descriptor_signature,
            page_len: page.as_slice().len(),
            editable_values,
        })
    })
}

pub(super) fn capture(
    control: &mut PublicationControl,
    binding: Binding,
    cancellation: Option<&RequestCancellation>,
) -> Result<NativeDeviceState, String> {
    let token = admit(control, cancellation, |control| {
        control.begin_native_source_state_capture_on_control(binding)
    })?;
    loop {
        match control.poll_native_source_state_capture_on_control(binding, &token) {
            Ok(NativeWorkerCaptureProgress::Pending) | Err(NativeControlError::PreparationBusy) => {
                edits::poll_control(control)
            }
            Ok(NativeWorkerCaptureProgress::Captured(state)) => {
                edits::check_cancel(cancellation)?;
                return Ok(state);
            }
            Ok(NativeWorkerCaptureProgress::Refused(reason)) => return Err(reason.to_string()),
            Ok(NativeWorkerCaptureProgress::Failed) => {
                return Err("vst3 retiring editor capture lost its successor".into());
            }
            Err(reason) => return Err(reason.to_string()),
        }
    }
}

pub(super) fn admit<T>(
    control: &mut PublicationControl,
    cancellation: Option<&RequestCancellation>,
    mut begin: impl FnMut(&mut PublicationControl) -> Result<T, NativeControlError>,
) -> Result<T, String> {
    let until = Instant::now() + Duration::from_millis(150);
    loop {
        edits::check_cancel(cancellation)?;
        match begin(control) {
            Err(
                NativeControlError::PreparationBusy
                | NativeControlError::CaptureMailboxBusy
                | NativeControlError::ControllerMailboxBusy
                | NativeControlError::ParameterMailboxBusy,
            ) if Instant::now() < until => edits::poll_control(control),
            result => return result.map_err(|error| error.to_string()),
        }
    }
}
