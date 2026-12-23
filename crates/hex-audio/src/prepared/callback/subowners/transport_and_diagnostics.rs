//! Command queue, status, audible clock, fault latches, diagnostics, and worker wave pool.
use super::*;

pub(in crate::prepared) struct TransportAndDiagnostics {
    host_callback_entry: Option<Instant>,
    diagnostics: audio_diagnostics::TraceWriter,
    output_trace_remaining: u8,
    action_writer: Option<action_outcomes::Writer>,
    commands: Consumer<QueuedCommand>,
    status: Arc<Status>,
    audible_clock: audible_clock::AudibleClock,
    last_install_kept_audible_clock: bool,
    recovery_position_frozen: bool,
    recovery_seek_pending: Option<u64>,
    device_fault_stopped: bool,
    device_fault_fenced_in_block: bool,
    rate: u32,
    route_transitions: route_transitions::RouteTransitionCallback,
    wave_pool: Option<crate::worker_pool::AudioWorkerPool>,
}

impl TransportAndDiagnostics {
    pub(in super::super) fn new(
        diagnostics: audio_diagnostics::TraceWriter,
        commands: Consumer<QueuedCommand>,
        status: Arc<Status>,
        rate: u32,
        route_transitions: route_transitions::RouteTransitionCallback,
    ) -> Self {
        Self {
            host_callback_entry: None,
            diagnostics,
            output_trace_remaining: 0,
            action_writer: None,
            commands,
            status,
            audible_clock: audible_clock::AudibleClock::new(),
            last_install_kept_audible_clock: false,
            recovery_position_frozen: false,
            recovery_seek_pending: None,
            device_fault_stopped: false,
            device_fault_fenced_in_block: false,
            rate,
            route_transitions,
            wave_pool: None,
        }
    }

    #[inline]
    pub fn host_callback_entry(&self) -> Option<Instant> {
        self.host_callback_entry
    }

    #[inline]
    pub fn replace_host_callback_entry(&mut self, entry: Instant) -> Option<Instant> {
        self.host_callback_entry.replace(entry)
    }

    #[inline]
    pub fn set_host_callback_entry(&mut self, entry: Option<Instant>) {
        self.host_callback_entry = entry;
    }

    #[inline]
    pub fn last_install_kept_audible_clock(&self) -> bool {
        self.last_install_kept_audible_clock
    }

    #[inline]
    pub fn set_last_install_kept_audible_clock(&mut self, kept: bool) {
        self.last_install_kept_audible_clock = kept;
    }

    #[inline]
    pub fn push_diagnostic(&mut self, event: AudioDiagnosticEvent) {
        if event.host_callback_entry.is_some()
            && matches!(
                event.kind,
                AudioDiagnosticKind::PublicationAttempt | AudioDiagnosticKind::PublicationApplied
            )
        {
            // 139 ms at 44.1 kHz / 128 frames, including delayed Main effects.
            self.output_trace_remaining = 48;
        }
        self.diagnostics
            .push(event, &self.status.diagnostics_dropped);
    }

    #[inline]
    pub fn take_output_trace_slot(&mut self) -> bool {
        if self.output_trace_remaining == 0 {
            return false;
        }
        if !self
            .status
            .audio_diagnostics_flags()
            .contains(AudioDiagnosticsFlags::PUBLICATION)
        {
            self.output_trace_remaining = 0;
            return false;
        }
        self.output_trace_remaining -= 1;
        true
    }

    #[inline]
    pub fn action_writer(&self) -> Option<&action_outcomes::Writer> {
        self.action_writer.as_ref()
    }

    #[inline]
    pub fn action_writer_mut(&mut self) -> Option<&mut action_outcomes::Writer> {
        self.action_writer.as_mut()
    }

    #[inline]
    pub fn take_action_writer(&mut self) -> Option<action_outcomes::Writer> {
        self.action_writer.take()
    }

    #[inline]
    pub fn set_action_writer(&mut self, writer: Option<action_outcomes::Writer>) {
        self.action_writer = writer;
    }

    #[inline]
    pub fn commands(&self) -> &Consumer<QueuedCommand> {
        &self.commands
    }

    #[inline]
    pub fn commands_mut(&mut self) -> &mut Consumer<QueuedCommand> {
        &mut self.commands
    }

    #[inline]
    pub fn status(&self) -> &Arc<Status> {
        &self.status
    }

    #[inline]
    pub fn audible_clock(&self) -> &audible_clock::AudibleClock {
        &self.audible_clock
    }

    #[inline]
    pub fn audible_clock_mut(&mut self) -> &mut audible_clock::AudibleClock {
        &mut self.audible_clock
    }

    #[inline]
    pub fn recovery_position_frozen(&self) -> bool {
        self.recovery_position_frozen
    }

    #[inline]
    pub fn set_recovery_position_frozen(&mut self, frozen: bool) {
        self.recovery_position_frozen = frozen;
    }

    #[inline]
    pub fn recovery_seek_pending(&self) -> Option<u64> {
        self.recovery_seek_pending
    }

    #[inline]
    pub fn set_recovery_seek_pending(&mut self, pending: Option<u64>) {
        self.recovery_seek_pending = pending;
    }

    #[inline]
    pub fn device_fault_stopped(&self) -> bool {
        self.device_fault_stopped
    }

    #[inline]
    pub fn set_device_fault_stopped(&mut self, stopped: bool) {
        self.device_fault_stopped = stopped;
    }

    #[inline]
    pub fn device_fault_fenced_in_block(&self) -> bool {
        self.device_fault_fenced_in_block
    }

    #[inline]
    pub fn set_device_fault_fenced_in_block(&mut self, fenced: bool) {
        self.device_fault_fenced_in_block = fenced;
    }

    #[inline]
    pub fn rate(&self) -> u32 {
        self.rate
    }

    #[inline]
    pub fn route_transitions(&self) -> &route_transitions::RouteTransitionCallback {
        &self.route_transitions
    }

    #[inline]
    pub fn status_and_route_transitions_mut(
        &mut self,
    ) -> (
        &Arc<Status>,
        &mut route_transitions::RouteTransitionCallback,
    ) {
        (&self.status, &mut self.route_transitions)
    }

    #[inline]
    pub fn wave_pool(&self) -> Option<&crate::worker_pool::AudioWorkerPool> {
        self.wave_pool.as_ref()
    }

    #[inline]
    pub fn wave_pool_mut(&mut self) -> &mut Option<crate::worker_pool::AudioWorkerPool> {
        &mut self.wave_pool
    }

    #[inline]
    pub fn set_wave_pool(&mut self, pool: Option<crate::worker_pool::AudioWorkerPool>) {
        self.wave_pool = pool;
    }
}
