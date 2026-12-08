//! Endpoint command enqueueing and constructor storage quotes.
use super::*;

impl ClientEndpoints {
    pub(crate) fn has_action_admission(&self) -> bool {
        self.action_admission.is_some()
    }
    pub(crate) fn action_admission_identity(&self) -> Option<usize> {
        self.action_admission
            .as_ref()
            .map(action_outcomes::Admission::identity)
    }
    pub(in crate::prepared) fn take_action_admission(
        &mut self,
    ) -> Option<action_outcomes::Admission> {
        self.action_admission.take()
    }
    pub(in crate::prepared) fn restore_action_admission(
        &mut self,
        admission: action_outcomes::Admission,
    ) {
        self.action_admission = Some(admission);
    }
    pub(super) fn stop(&self) {
        self.midi_recording.finish();
        self.status.keyboard_activation.revoke_reserved_prefix();
        self.status.sampler_keyboard.revoke_all();
        self.status
            .pending_stop_marker
            .store(self.command_ticket.saturating_add(1), Release);
        self.processor_audition.invalidate_current_immediately();
        self.stream_idle.set_idle(true);
    }
    pub(crate) fn native_spectrum_identity(
        &self,
    ) -> Option<Option<crate::spectrum_worker::NativeSpectrumIdentity>> {
        self.spectrum_reader
            .as_ref()
            .map_or(Some(None), |reader| reader.native_identity().map(Some))
    }
    pub(crate) fn matches_retired_scalar_output(
        &self,
        status_identity: usize,
        output: u64,
    ) -> bool {
        Arc::as_ptr(&self.status) as usize == status_identity && self.output_identity == output
    }
    pub(crate) fn matches(&self, status: &Arc<Status>) -> bool {
        Arc::ptr_eq(&self.status, status)
    }
}
pub(super) struct CommandSource<'a> {
    pub(super) revision: u64,
    pub(super) project_generation: Option<u64>,
    pub(super) expected_source: Option<AppliedAudioSource>,
    pub(super) stream_idle: &'a crate::candidate_custody::StreamIdleHandle,
}

pub(super) fn enqueue_action(
    commands: &mut Producer<QueuedCommand>,
    admission: &mut Option<action_outcomes::Admission>,
    ticket: &mut u64,
    status: &Status,
    source: CommandSource<'_>,
    audition: &mut processor_audition::ProcessorAuditionTargetControl,
    action: PlaybackAction,
) -> Result<u64, PlaybackAction> {
    // Stamp before admission so a command racing a fault is fenced even if
    // the output installs a replacement before the callback consumes it.
    let transport_epoch = status.transport_epoch.load(Acquire);
    let sampler_edit_gate = status.sampler_edit.gate();
    if sampler_edit_gate & 1 != 0 && !sampler_edit::is_stop(action) {
        return Err(action);
    }
    if status.closing.load(Acquire)
        || (status.device_fault.load(Acquire) && !sampler_edit::is_stop(action))
        || source.revision == 0
        || source.project_generation.is_some_and(|generation| {
            status
                .recording_source()
                .is_some_and(|active| active.context.project_generation != generation)
        })
    {
        return Err(action);
    }
    let Some(next) = ticket.checked_add(1).filter(|ticket| *ticket != u64::MAX) else {
        return Err(action);
    };
    if let Some(admission) = admission.as_mut()
        && !admission.reserve(next)
    {
        return Err(action);
    }
    if let Err(PushError::Full(queued)) = commands.push(QueuedCommand {
        ticket: next,
        action,
        project_generation: source.project_generation,
        expected_source: source.expected_source,
        sampler_edit_gate,
        transport_epoch,
    }) {
        if let Some(admission) = admission.as_mut() {
            admission.rollback(next);
        }
        return Err(queued.action);
    }
    *ticket = next;
    status.admitted_ticket.store(next, Release);
    if matches!(action, PlaybackAction::Transport(PlaybackCommand::Stop)) {
        status.sampler_keyboard.revoke_all();
    }

    if action_invalidates_processor_audition(action) {
        let _ = audition.cancel_immediately();
    }
    if is_stop_action(action) || is_pause_action(action) {
        source.stream_idle.set_idle(true);
    } else if starts_playback(action)
        || matches!(
            action,
            PlaybackAction::Transport(PlaybackCommand::Seek(_))
                | PlaybackAction::Session(hex_engine::SessionPlaybackCommand::Seek(_))
        )
    {
        source.stream_idle.set_idle(false);
    }
    Ok(next)
}
pub(in crate::prepared) fn ordinary_enqueue(
    control: &mut Control,
    action: PlaybackAction,
) -> Result<u64, PlaybackAction> {
    let stream_idle = control.publication.candidate_root.stream_idle_handle();
    enqueue_action(
        &mut control.commands,
        &mut control.action_admission,
        &mut control.command_ticket,
        &control.publication.status,
        CommandSource {
            revision: control.publication.revision,
            project_generation: None,
            expected_source: None,
            stream_idle: &stream_idle,
        },
        &mut control.processor_audition,
        action,
    )
}

pub(in crate::prepared) fn constructor_endpoint_storage_quote() -> Option<usize> {
    std::mem::size_of::<ClientEndpoints>()
        .checked_add(std::mem::size_of::<PublicationControl>())?
        .checked_add(std::mem::size_of::<
            std::sync::OnceLock<std::sync::Mutex<Box<ClientEndpoints>>>,
        >())?
        .checked_add(std::mem::size_of::<
            std::sync::OnceLock<std::sync::Mutex<Box<PublicationControl>>>,
        >())?
        .checked_add(std::mem::size_of::<Client>())?
        .checked_add(std::mem::size_of::<WorkerControl>())?
        .checked_add(resident_forwarding::constructor_storage_quote())?
        .checked_add(retired_scalar_receipts::storage_bytes())
}
