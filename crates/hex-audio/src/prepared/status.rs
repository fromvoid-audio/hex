//! Atomic status mirror published by the prepared callback for control readers.
use super::*;
use hex_engine::playback::{MetronomePattern, MetronomeSettings, MetronomeSound};

mod output_overloads;

/// Zero-sized 128-byte cache-line barrier for Apple Silicon (`#[repr(C)]`).
/// Separates read-mostly, control-written, and callback-written atomics onto
/// disjoint L1/L2 cache lines without changing public field access paths.
#[derive(Default)]
#[repr(align(128))]
pub(super) struct CacheLinePad;

#[repr(C)]
pub struct Status {
    // --- Read-mostly configuration & independently structured mailboxes ---
    pub(super) interface_sample_rate: Option<u32>,
    pub(super) buffer_size_frames: Option<u32>,
    pub(super) sampler_edit: sampler_edit::Fence,
    pub(super) sampler_keyboard: sampler_keyboard::Mailbox,
    pub(super) keyboard_activation: Arc<hex_live_input::KeyboardActivationClock>,
    pub(super) project_spectrum: crate::spectrum_worker::ProjectSelectionMailbox,
    pub(super) applied_source: applied_source::AppliedSourceStatus,
    pub(super) recording_source: applied_source::AppliedSourceStatus,
    pub(super) monitor_loop_start: AtomicU64,
    pub(super) monitor_loop_end: AtomicU64,
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    pub(super) returned_ordinary_source: applied_source::AppliedSourceStatus,
    pub(super) render_fault_record: crate::render_fault::RenderFaultRecord,
    pub(super) transport_observation: transport_observation::TransportObservationSlot,
    pub(super) route_slots: Box<[AtomicRouteSlot]>,

    // --- Control-written atomics (isolated on their own 128-byte cache lines) ---
    pub(super) _pad_control: CacheLinePad,
    metronome_settings: AtomicU64,
    pub(super) diagnostics_flags: AtomicU32,
    pub(super) pending_stop_marker: AtomicU64,
    pub(super) audition_stop_marker: AtomicU64,
    pub(super) admitted_ticket: AtomicU64,
    /// The sole stopped Play reserved for a Console recorder. Zero is idle.
    pub(super) console_start: AtomicU64,
    pub(crate) closing: AtomicBool,
    pub(super) publication_pending: admission::PublicationAdmission,
    pub(super) bound_recording: AtomicBool,
    pub(super) preview_used: AtomicBool,
    pub(super) constructor_mode: AtomicBool,
    pub(super) verified_streaming_mode: AtomicBool,
    pub(super) split_endpoints: AtomicBool,
    pub(super) client_exposed: AtomicBool,
    pub(super) submitted_revision: AtomicU64,
    /// Latched for this output after a device error; recovery opens a new output.
    pub device_fault: AtomicBool,
    pub(super) sampler_console: AtomicBool,
    pub(super) native_parameter_revoked_gesture: AtomicU64,

    // --- Callback-written hot atomics (isolated from control-written lines) ---
    pub(super) _pad_callback: CacheLinePad,
    // Only the callback writes this: even when idle, odd while handling Stop.
    pub(super) consumed_stop_generation: AtomicU64,
    pub(super) ordinary_owner_active: AtomicBool,
    pub(super) ordinary_native_revision: AtomicU64,
    pub midi_recording_fault: AtomicBool,
    pub(super) route_transition_overflowed: AtomicBool,
    pub(super) route_transition_dropped: AtomicU64,
    pub render_fault: AtomicBool,
    pub(super) diagnostics_dropped: AtomicU64,
    pub cpu_meter: crate::cpu_meter::CpuMeter,
    pub callback_max_ns: AtomicU64,
    pub deadline_misses: AtomicU64,
    /// Nonfatal backend xruns, independent of our measured callback time.
    pub(crate) output_xruns: AtomicU64,
    pub peak_left: AtomicU32,
    pub peak_right: AtomicU32,
    /// Callback-latched maximum peak bits accumulated between UI polls (drained on read).
    pub latched_peak_left: AtomicU32,
    pub latched_peak_right: AtomicU32,
    /// Callback-latched between-poll clip flags: bit 0 = left > 1.0, bit 1 = right > 1.0.
    pub latched_clip_flags: AtomicU32,
    pub applied_revision: AtomicU64,
    /// Highest admitted command consumed, including commands discarded by Stop.
    /// Release publication follows transport state; readers acquire before reading it.
    pub consumed_command: AtomicU64,
    /// Opt-in streamed prefix resolved by ready Play or real Pause/Stop/rejection;
    /// dequeuing a pending Play does not advance this observation.
    pub stream_applied_command_prefix: AtomicU64,
    /// Best-effort render telemetry, never a readiness/ownership receipt.
    pub stream_buffering: AtomicBool,
    /// Monotonic count of callbacks that held streamed playback silent while
    /// the transport was already playing with no Play/action pre-roll pending:
    /// disk pages arrived too late for audible output. Counted per output;
    /// a replacement output starts from zero. Best-effort telemetry.
    pub stream_starved_callbacks: AtomicU64,
    /// Latest streamed launch accepted into actual PendingRoute scheduling.
    pub stream_scheduled_command: AtomicU64,
    /// Latest scheduled launch whose actual due route/render chunk committed.
    pub stream_activated_command: AtomicU64,
    /// Latest schedule observation cancelled or not retained by actual handoff.
    /// This does not claim that an already committed musical route was undone.
    pub stream_invalidated_schedule: AtomicU64,
    pub stream_readiness_refused: AtomicBool,
    /// A demanded active stream reported changed media; retained through Stop
    /// until a replacement graph is installed or the output is replaced;
    /// cached audio alone does not reverify the file.
    pub stream_source_changed: AtomicBool,
    /// Coalescing notification of a demanded audio-page decode/read failure.
    /// The sole control notification observer takes it through
    /// `take_stream_read_failure`; it is not persistent unavailability state.
    pub stream_read_failed: AtomicBool,
    /// Frames committed before the latest BUFFERING gap; zero when complete.
    pub stream_committed_frames: AtomicU64,
    /// Latest rejected command is read through `rejected_action` for a coherent pair.
    pub(super) rejected_action_ticket: AtomicU64,
    pub(super) rejected_action_reason: AtomicU32,
    pub(super) rejected_action_sequence: AtomicU64,
    /// Latest permanently rejected publication; transient handoffs are retried.
    /// Latest rejected graph is read through `rejected_revision` for a coherent pair.
    pub(super) rejected_revision: AtomicU64,
    pub(super) rejected_revision_reason: AtomicU32,
    pub(super) rejected_revision_sequence: AtomicU64,
    /// Scheduled Arrangement cursor: the next content frame the graph renders.
    /// Recording, scheduling and edits use this position.
    pub position: AtomicU64,
    /// Arrangement frame now leaving Main output: `position` delayed by the
    /// graph's Main output latency, mapped back across loop wraps. Use this for
    /// the playhead and taps aligned to it. Scheduling still uses `position`.
    pub audible_position: AtomicU64,
    // Last callback-published cursor, frozen before fault Stop rewinds the graph.
    pub(super) recovery_position: AtomicU64,
    pub performance_frame: AtomicU64,
    pub transport_epoch: AtomicU64,
    // A capture admitted at or before this epoch crossed an output fault,
    // even if a queued graph subsequently clears the render-fault flag.
    pub(super) last_output_fault_epoch: AtomicU64,
    pub gain_recording_fault: AtomicBool,
    pub native_parameter_input_fault: AtomicBool,
    pub gain_recording_ready: AtomicBool,
    pub playing: AtomicBool,
    /// Last callback-admitted interactive click state.
    pub metronome_enabled: AtomicBool,
    /// The morphing console scene, or zero, and its progress as `f32` bits.
    /// For display: the two may be read apart.
    morph_scene: AtomicU64,
    morph_progress: AtomicU32,
    pub session_capability: AtomicU32,
    pub shutdown_complete: AtomicBool,
    pub(super) route_sequence: AtomicU64,
    pub(super) route_revision: AtomicU64,
    pub(super) route_count: AtomicU32,
    pub(super) route_capability: AtomicU32,
    pub(super) route_generation: AtomicU64,
    pub(super) route_performance_at_update: AtomicU64,
    pub(super) route_clock_anchor_tag: AtomicU32,
    pub(super) route_clock_cut_frame: AtomicU64,
    pub(super) route_clock_old_beat_raw: AtomicU64,
    pub(super) route_clock_new_beat_raw: AtomicU64,
    pub(super) _pad_tail: CacheLinePad,
    overloads: output_overloads::History,
}

impl Default for Status {
    fn default() -> Self {
        let route_slots = (0..MAX_TRACKS)
            .map(|_| AtomicRouteSlot::new())
            .collect::<Vec<_>>()
            .into_boxed_slice();
        Self::with_route_slots(route_slots)
    }
}

// Low 16 bits hold the voice and gain. The remaining bytes hold the bar
// and step counts and the two 16-bit masks, all visible in one block update.
fn pack_metronome(settings: MetronomeSettings) -> u64 {
    let sound = match settings.sound {
        MetronomeSound::Wood => 0,
        MetronomeSound::Click => 1,
        MetronomeSound::KickHat => 2,
        MetronomeSound::Custom => 3,
        MetronomeSound::LowHigh => 4,
        MetronomeSound::Pattern(p) => {
            5 | (u64::from(p.bars()) << 16)
                | (u64::from(p.steps()) << 24)
                | (u64::from(p.low) << 32)
                | (u64::from(p.high) << 48)
        }
    };
    (u64::from(settings.volume_percent()) << 4) | sound
}

impl Status {
    /// Control-side hint for avoiding disruptive previews. The recording callback
    /// still checks the exact source at every installation.
    pub fn bound_recording_active(&self) -> bool {
        self.bound_recording.load(Acquire)
    }

    /// Output-wide monitor preferences, independent of graph and transport
    /// ownership. One atomic word coalesces slider changes without queueing
    /// commands. No other data is published with it.
    pub fn set_metronome_settings(&self, settings: MetronomeSettings) {
        self.metronome_settings
            .store(pack_metronome(settings), Relaxed);
    }

    pub fn metronome_settings(&self) -> MetronomeSettings {
        let settings = self.metronome_settings.load(Relaxed);
        let volume = (settings as u16) >> 4;
        let sound = match settings & 0xf {
            1 => MetronomeSound::Click,
            2 => MetronomeSound::KickHat,
            3 => MetronomeSound::Custom,
            4 => MetronomeSound::LowHigh,
            5 => MetronomeSound::Pattern(MetronomePattern::new(
                (settings >> 16) as u8,
                (settings >> 24) as u8,
                (settings >> 32) as u16,
                (settings >> 48) as u16,
            )),
            _ => MetronomeSound::Wood,
        };
        MetronomeSettings::new(sound, volume)
    }

    /// Publish the optional audible bridge under the same queue prefix as
    /// the priority Stop. The marker still uses the full ticket range.
    pub(super) fn request_priority_stop(&self, ticket: u64, audition: bool) {
        let marker = ticket.saturating_add(1);
        self.audition_stop_marker
            .store(if audition { marker } else { 0 }, Relaxed);
        self.pending_stop_marker.store(marker, Release);
    }

    /// Nominal rate of this native output's interface, captured at open.
    /// Headless endpoints do not have an interface.
    pub fn interface_sample_rate(&self) -> Option<u32> {
        self.interface_sample_rate
    }

    /// Reset the latched maximum callback duration counter for UI profiler resets.
    pub fn reset_callback_max_ns(&self) {
        self.callback_max_ns.swap(0, Relaxed);
    }
    /// Configured hardware buffer size in frames when fixed by the output open.
    pub fn buffer_size_frames(&self) -> Option<u32> {
        self.buffer_size_frames
    }

    /// Wait-free callback publication of output sample peaks and between-poll
    /// latched max-peak/clip flags. Strictly positive finite IEEE-754 f32 values
    /// preserve ordering as `u32` (excluding `-0.0`, whose sign bit `0x8000_0000`
    /// would poison `fetch_max`), so `fetch_max` is exact and lock-free.
    pub fn record_output_peaks(&self, peaks: [f32; 2]) {
        let sanitize = |value: f32| {
            if value.is_finite() && value > 0.0 {
                value
            } else {
                0.0
            }
        };
        let left = sanitize(peaks[0]);
        let right = sanitize(peaks[1]);
        self.peak_left.store(left.to_bits(), Relaxed);
        self.peak_right.store(right.to_bits(), Relaxed);
        let mut clip_mask = 0_u32;
        if left > 0.0 {
            self.latched_peak_left.fetch_max(left.to_bits(), Relaxed);
            if left > 1.0 {
                clip_mask |= 1;
            }
        }
        if right > 0.0 {
            self.latched_peak_right.fetch_max(right.to_bits(), Relaxed);
            if right > 1.0 {
                clip_mask |= 2;
            }
        }
        if clip_mask != 0 {
            self.latched_clip_flags.fetch_or(clip_mask, Relaxed);
        }
    }

    /// Drain callback-latched between-poll stereo peak maxima and clip flags.
    pub fn take_latched_output_peaks(&self) -> ([f32; 2], [bool; 2]) {
        let left = f32::from_bits(self.latched_peak_left.swap(0, AcqRel));
        let right = f32::from_bits(self.latched_peak_right.swap(0, AcqRel));
        let flags = self.latched_clip_flags.swap(0, AcqRel);
        ([left, right], [flags & 1 != 0, flags & 2 != 0])
    }

    /// Snapshot of the publication reservation, not a guarantee that admission will succeed:
    /// other actors may own admission, and the state can change immediately after this read.
    pub fn publication_in_flight(&self) -> bool {
        self.publication_pending.load(Acquire)
    }

    /// True once a combined-configured output has completed its one-way
    /// verified-to-ordinary owner handoff on the callback.
    pub fn ordinary_owner_active(&self) -> bool {
        self.ordinary_owner_active.load(Acquire)
    }

    #[cfg(feature = "worker-test-support")]
    pub(crate) fn headless_shutdown_requested(&self) -> bool {
        self.closing.load(Acquire)
    }
    #[cfg(test)]
    pub(crate) fn set_split_for_test(&self) {
        self.split_endpoints.store(true, Release);
    }
    #[cfg(test)]
    pub(crate) fn publication_reserve_for_test(&self) -> bool {
        self.publication_pending.reserve_publication()
    }
    #[cfg(test)]
    pub(crate) fn publication_clear_for_test(&self) {
        self.publication_pending.store(false, Release);
    }
    pub(crate) fn preview_permitted(&self) -> bool {
        !self.constructor_mode.load(Acquire)
            && !self.closing.load(Acquire)
            && !self.device_fault.load(Acquire)
            && !self.render_fault.load(Acquire)
    }
    pub(crate) fn mark_preview_used(&self) {
        self.preview_used.store(true, Release);
    }
    pub(crate) fn preview_unused(&self) -> bool {
        !self.preview_used.load(Acquire)
    }
    pub(crate) fn reserve_midi_begin(&self) -> Result<(), &'static str> {
        if self.device_fault.load(Acquire) || self.render_fault.load(Acquire) {
            return Err("midi recording output has failed");
        }
        if self.closing.load(Acquire) {
            return Err("midi recording output is closing");
        }
        if self.verified_streaming_mode.load(Acquire) {
            return Err("midi recording is unavailable for streamed documents");
        }
        if !self.publication_pending.reserve_midi() {
            return Err("playback publication or recording is pending");
        }
        Ok(())
    }
    pub(crate) fn midi_end(&self) {
        self.publication_pending.midi_finished();
    }
    pub(crate) fn reserve_gain_begin(&self) -> Result<bool, &'static str> {
        if self.device_fault.load(Acquire) || self.render_fault.load(Acquire) {
            return Err("gain recording output has failed");
        }
        if self.closing.load(Acquire) {
            return Err("gain recording output is closing");
        }
        if self.constructor_mode.load(Acquire) {
            return Err("gain recording is unavailable for streamed documents");
        }
        if self.split_endpoints.load(Acquire) {
            if !self.publication_pending.reserve_gain() {
                return Err("playback publication or gain recording is pending");
            }
            Ok(true)
        } else if self.publication_pending.reserve_legacy_gain() {
            Ok(true)
        } else {
            Err("playback publication or recording is pending")
        }
    }
    pub(crate) fn gain_begin_committed(&self) {
        self.publication_pending.legacy_gain_started();
    }
    pub(crate) fn reserve_parameter_input(
        &self,
        owner: ParameterInputOwner,
    ) -> Result<(), &'static str> {
        if self.device_fault.load(Acquire) || self.render_fault.load(Acquire) {
            return Err("native parameter input output has failed");
        }
        if self.closing.load(Acquire) {
            return Err("native parameter input output is closing");
        }
        if !self.publication_pending.reserve_parameter_input(owner) {
            return Err("playback publication or live input is pending");
        }
        Ok(())
    }
    pub(crate) fn parameter_input_end(&self, owner: ParameterInputOwner) {
        self.publication_pending.parameter_input_finished(owner);
    }
    pub(crate) fn revoke_native_parameter_input(&self, gesture: u64) {
        self.native_parameter_revoked_gesture
            .fetch_max(gesture, AcqRel);
    }
    pub(super) fn native_parameter_input_revoked(&self, gesture: u64) -> bool {
        self.native_parameter_revoked_gesture.load(Acquire) >= gesture
    }
    pub(crate) fn gain_end(&self) {
        self.publication_pending.gain_finished();
    }
    pub(crate) fn candidate_boundary_data_bytes(&self) -> Option<usize> {
        self.route_slots
            .len()
            .checked_mul(std::mem::size_of::<AtomicRouteSlot>())
            .and_then(|bytes| bytes.checked_add(std::mem::size_of_val(self)))
            .and_then(|bytes| {
                bytes.checked_add(std::mem::size_of::<hex_live_input::KeyboardActivationClock>())
            })
            .and_then(|bytes| bytes.checked_add(2 * std::mem::size_of::<usize>()))
    }
    pub(super) fn with_route_slots(route_slots: Box<[AtomicRouteSlot]>) -> Self {
        Self {
            metronome_settings: AtomicU64::new(pack_metronome(MetronomeSettings::default())),
            sampler_edit: Default::default(),
            sampler_keyboard: Default::default(),
            keyboard_activation: Arc::default(),
            project_spectrum: Default::default(),
            pending_stop_marker: AtomicU64::new(0),
            audition_stop_marker: AtomicU64::new(0),
            consumed_stop_generation: AtomicU64::new(0),
            admitted_ticket: AtomicU64::new(0),
            console_start: AtomicU64::new(0),
            closing: AtomicBool::new(false),
            publication_pending: admission::PublicationAdmission::default(),
            bound_recording: AtomicBool::new(false),
            preview_used: AtomicBool::new(false),
            constructor_mode: AtomicBool::new(false),
            ordinary_owner_active: AtomicBool::new(false),
            verified_streaming_mode: AtomicBool::new(false),
            applied_source: applied_source::AppliedSourceStatus::default(),
            recording_source: applied_source::AppliedSourceStatus::default(),
            monitor_loop_start: AtomicU64::default(),
            monitor_loop_end: AtomicU64::default(),
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            returned_ordinary_source: applied_source::AppliedSourceStatus::default(),
            ordinary_native_revision: AtomicU64::new(0),
            midi_recording_fault: AtomicBool::new(false),
            route_transition_overflowed: AtomicBool::new(false),
            route_transition_dropped: AtomicU64::new(0),
            split_endpoints: AtomicBool::new(false),
            client_exposed: AtomicBool::new(false),
            submitted_revision: AtomicU64::new(0),
            device_fault: AtomicBool::new(false),
            render_fault: AtomicBool::new(false),
            render_fault_record: crate::render_fault::RenderFaultRecord::default(),
            interface_sample_rate: None,
            buffer_size_frames: None,
            diagnostics_flags: AtomicU32::new(0),
            diagnostics_dropped: AtomicU64::new(0),
            cpu_meter: crate::cpu_meter::CpuMeter::default(),
            callback_max_ns: AtomicU64::new(0),
            deadline_misses: AtomicU64::new(0),
            output_xruns: AtomicU64::new(0),
            overloads: output_overloads::History::new(),
            peak_left: AtomicU32::new(0),
            peak_right: AtomicU32::new(0),
            latched_peak_left: AtomicU32::new(0),
            latched_peak_right: AtomicU32::new(0),
            latched_clip_flags: AtomicU32::new(0),
            applied_revision: AtomicU64::new(0),
            consumed_command: AtomicU64::new(0),
            stream_applied_command_prefix: AtomicU64::new(0),
            stream_buffering: AtomicBool::new(false),
            stream_starved_callbacks: AtomicU64::new(0),
            stream_scheduled_command: AtomicU64::new(0),
            stream_activated_command: AtomicU64::new(0),
            stream_invalidated_schedule: AtomicU64::new(0),
            stream_readiness_refused: AtomicBool::new(false),
            stream_source_changed: AtomicBool::new(false),
            stream_read_failed: AtomicBool::new(false),
            stream_committed_frames: AtomicU64::new(0),
            rejected_action_ticket: AtomicU64::new(0),
            rejected_action_reason: AtomicU32::new(0),
            rejected_action_sequence: AtomicU64::new(0),
            rejected_revision: AtomicU64::new(0),
            rejected_revision_reason: AtomicU32::new(0),
            rejected_revision_sequence: AtomicU64::new(0),
            position: AtomicU64::new(0),
            audible_position: AtomicU64::new(0),
            recovery_position: AtomicU64::new(0),
            performance_frame: AtomicU64::new(0),
            transport_epoch: AtomicU64::new(1),
            last_output_fault_epoch: AtomicU64::new(0),
            gain_recording_fault: AtomicBool::new(false),
            native_parameter_input_fault: AtomicBool::new(false),
            native_parameter_revoked_gesture: AtomicU64::new(0),
            gain_recording_ready: AtomicBool::new(false),
            playing: AtomicBool::new(false),
            metronome_enabled: AtomicBool::new(false),
            morph_scene: AtomicU64::new(0),
            morph_progress: AtomicU32::new(0),
            session_capability: AtomicU32::new(SessionCapabilityStatus::Legacy as u32),
            sampler_console: AtomicBool::new(false),
            shutdown_complete: AtomicBool::new(false),
            transport_observation: Default::default(),
            route_sequence: AtomicU64::new(0),
            route_revision: AtomicU64::new(0),
            route_count: AtomicU32::new(0),
            route_capability: AtomicU32::new(SessionCapabilityStatus::Legacy as u32),
            route_generation: AtomicU64::new(0),
            route_performance_at_update: AtomicU64::new(0),
            route_clock_anchor_tag: AtomicU32::new(0),
            route_clock_cut_frame: AtomicU64::new(0),
            route_clock_old_beat_raw: AtomicU64::new(0),
            route_clock_new_beat_raw: AtomicU64::new(0),
            route_slots,
            _pad_control: CacheLinePad,
            _pad_callback: CacheLinePad,
            _pad_tail: CacheLinePad,
        }
    }
}

impl Status {
    /// Last callback-published arrangement cursor, retained across a fault Stop.
    /// A pending explicit priority Stop takes precedence and returns zero even
    /// before the callback consumes it.
    /// This is a recovery observation, not the current transport position or a
    /// claim that the corresponding audio reached the physical device.
    pub fn recovery_position(&self) -> u64 {
        if !self.closing.load(Acquire) && self.pending_stop_marker.load(Acquire) != 0 {
            return 0;
        }
        self.recovery_position.load(Acquire)
    }
    /// Current diagnostic configuration; this observation grants no authority.
    pub fn audio_diagnostics_flags(&self) -> AudioDiagnosticsFlags {
        AudioDiagnosticsFlags::from_bits(self.diagnostics_flags.load(Relaxed))
    }
    /// Number of callback trace records lost to the bounded diagnostic queue.
    pub fn audio_diagnostics_dropped(&self) -> u64 {
        self.diagnostics_dropped.load(Relaxed)
    }
    /// Read bounded diagnostic telemetry on control/UI, never in a callback.
    pub fn render_fault_snapshot(&self) -> Option<crate::RenderFaultSnapshot> {
        if !self.render_fault.load(Acquire) {
            return None;
        }
        let snapshot = self.render_fault_record.read();
        if self.render_fault.load(Acquire) {
            snapshot
        } else {
            None
        }
    }
    pub(super) fn try_new() -> Result<Self, Invalid> {
        let mut slots = Vec::new();
        slots
            .try_reserve_exact(MAX_TRACKS)
            .map_err(|_| Invalid("could not allocate Session route telemetry"))?;
        slots.extend((0..MAX_TRACKS).map(|_| AtomicRouteSlot::new()));
        Ok(Self::with_route_slots(slots.into_boxed_slice()))
    }

    /// Read one coherent bounded route snapshot into caller-owned storage.
    /// Returns `None` after three contended attempts or when `output` is too
    /// short. Ignore all output entries when it returns `None`.
    pub fn session_routes(&self, output: &mut [SessionRouteEntry]) -> Option<SessionRouteSnapshot> {
        for _ in 0..ROUTE_READER_ATTEMPTS {
            let before = self.route_sequence.load(SeqCst);
            if before & 1 != 0 {
                continue;
            }
            let audio_revision = self.route_revision.load(SeqCst);
            let count = usize::try_from(self.route_count.load(SeqCst)).ok()?;
            let capability =
                SessionCapabilityStatus::from_code(self.route_capability.load(SeqCst))?;
            let route_state_generation = self.route_generation.load(SeqCst);
            let performance_at_update = self.route_performance_at_update.load(SeqCst);
            let clock_anchor = match self.route_clock_anchor_tag.load(SeqCst) {
                0 => None,
                1 => Some(hex_engine::SessionClockAnchor::from_raw(
                    self.route_clock_cut_frame.load(SeqCst),
                    self.route_clock_old_beat_raw.load(SeqCst),
                    self.route_clock_new_beat_raw.load(SeqCst),
                )),
                _ => return None,
            };
            if count > output.len() || count > self.route_slots.len() {
                return None;
            }
            for (index, destination) in output.iter_mut().take(count).enumerate() {
                let slot = self.route_slots.get(index)?;
                let owner = match slot.owner_tag.load(SeqCst) {
                    1 => SessionRouteOwner::Arrangement,
                    2 => SessionRouteOwner::Session {
                        clip_id: slot.owner_clip_id.load(SeqCst),
                    },
                    3 => SessionRouteOwner::Silence,
                    _ => return None,
                };
                let active_origin = match slot.active_origin_tag.load(SeqCst) {
                    0 => None,
                    1 => Some(hex_engine::SessionMidiOrigin::from_raw(
                        slot.active_performance_anchor_raw.load(SeqCst),
                        slot.active_elapsed_at_anchor_raw.load(SeqCst),
                    )),
                    _ => return None,
                };
                let audio_launch_frame = match slot.audio_launch_tag.load(SeqCst) {
                    0 => None,
                    1 => Some(slot.audio_launch_frame.load(SeqCst)),
                    _ => return None,
                };
                let pending = match slot.pending_tag.load(SeqCst) {
                    0 => None,
                    1 => {
                        let target = match slot.pending_target_tag.load(SeqCst) {
                            1 => SessionRouteTarget::Arrangement,
                            2 => SessionRouteTarget::Session {
                                clip_id: slot.pending_clip_id.load(SeqCst),
                            },
                            3 => SessionRouteTarget::Silence,
                            _ => return None,
                        };
                        Some(SessionPendingRoute {
                            target,
                            performance_frame: slot.pending_frame.load(SeqCst),
                            beat_raw: slot.pending_beat_raw.load(SeqCst),
                        })
                    }
                    _ => return None,
                };
                *destination = SessionRouteEntry {
                    track_id: slot.track_id.load(SeqCst),
                    owner,
                    active_origin,
                    audio_launch_frame,
                    pending,
                };
            }
            let after = self.route_sequence.load(SeqCst);
            if before == after {
                return Some(SessionRouteSnapshot {
                    audio_revision,
                    count,
                    capability,
                    route_state_generation,
                    performance_at_update,
                    clock_anchor,
                });
            }
        }
        None
    }

    /// The output has begun to close and confirms no further request.
    pub fn output_closing(&self) -> bool {
        self.closing.load(Acquire)
    }

    /// Read one coherent callback-published transport observation, or `None`
    /// when no supported active runtime is published, the output is closing,
    /// or a bounded read conflicts with a concurrent callback. The result is
    /// telemetry only and can become stale immediately.
    pub fn transport_observation(&self) -> Option<TransportObservation> {
        if self.closing.load(Acquire) {
            return None;
        }
        let value = self.transport_observation.read()?;
        (!self.closing.load(Acquire)).then_some(value)
    }

    pub(super) fn begin_route_snapshot(&self) {
        self.route_sequence.fetch_add(1, SeqCst);
    }

    pub(super) fn end_route_snapshot(&self) {
        self.route_sequence.fetch_add(1, SeqCst);
    }

    pub(super) fn publish_route_header(
        &self,
        revision: u64,
        count: usize,
        capability: SessionCapabilityStatus,
        generation: u64,
        performance_at_update: u64,
        clock_anchor: Option<hex_engine::SessionClockAnchor>,
    ) {
        self.route_revision.store(revision, SeqCst);
        self.route_count.store(count as u32, SeqCst);
        self.route_capability.store(capability as u32, SeqCst);
        self.route_generation.store(generation, SeqCst);
        self.route_performance_at_update
            .store(performance_at_update, SeqCst);
        if let Some(anchor) = clock_anchor {
            self.route_clock_cut_frame.store(anchor.cut_frame, SeqCst);
            self.route_clock_old_beat_raw
                .store(anchor.old_beat.raw(), SeqCst);
            self.route_clock_new_beat_raw
                .store(anchor.new_beat.raw(), SeqCst);
            self.route_clock_anchor_tag.store(1, SeqCst);
        } else {
            self.route_clock_cut_frame.store(0, SeqCst);
            self.route_clock_old_beat_raw.store(0, SeqCst);
            self.route_clock_new_beat_raw.store(0, SeqCst);
            self.route_clock_anchor_tag.store(0, SeqCst);
        }
    }

    pub(super) fn publish_empty_routes(&self) {
        self.metronome_enabled.store(false, Relaxed);
        self.publish_scene_morph(None);
        self.begin_route_snapshot();
        for slot in self.route_slots.iter() {
            slot.clear();
        }
        self.publish_route_header(0, 0, SessionCapabilityStatus::Legacy, 0, 0, None);
        self.sampler_console.store(false, Release);
        self.session_capability
            .store(SessionCapabilityStatus::Legacy as u32, Relaxed);
        self.end_route_snapshot();
    }

    pub(super) fn publish_route_slot(&self, index: usize, route: hex_engine::SessionRouteStatus) {
        let Some(slot) = self.route_slots.get(index) else {
            return;
        };
        slot.track_id.store(route.track.value(), SeqCst);
        match route.owner {
            hex_engine::SessionPlaybackOwner::Arrangement => {
                slot.owner_tag.store(1, SeqCst);
                slot.owner_clip_id.store(0, SeqCst);
            }
            hex_engine::SessionPlaybackOwner::Session { clip } => {
                slot.owner_tag.store(2, SeqCst);
                slot.owner_clip_id.store(clip.value(), SeqCst);
            }
            hex_engine::SessionPlaybackOwner::Silence => {
                slot.owner_tag.store(3, SeqCst);
                slot.owner_clip_id.store(0, SeqCst);
            }
        }
        if let Some(origin) = route.active_origin {
            slot.active_performance_anchor_raw
                .store(origin.performance_anchor.raw(), SeqCst);
            slot.active_elapsed_at_anchor_raw
                .store(origin.elapsed_at_anchor.raw(), SeqCst);
            slot.active_origin_tag.store(1, SeqCst);
        } else {
            slot.active_performance_anchor_raw.store(0, SeqCst);
            slot.active_elapsed_at_anchor_raw.store(0, SeqCst);
            slot.active_origin_tag.store(0, SeqCst);
        }
        if let Some(launch) = route.audio_launch_frame {
            slot.audio_launch_frame.store(launch, SeqCst);
            slot.audio_launch_tag.store(1, SeqCst);
        } else {
            slot.audio_launch_frame.store(0, SeqCst);
            slot.audio_launch_tag.store(0, SeqCst);
        }
        if let Some(pending) = route.pending {
            let (tag, clip_id) = match pending.target {
                hex_engine::SessionRouteTarget::Arrangement => (1, 0),
                hex_engine::SessionRouteTarget::Session { clip } => (2, clip.value()),
                hex_engine::SessionRouteTarget::Silence => (3, 0),
            };
            slot.pending_target_tag.store(tag, SeqCst);
            slot.pending_clip_id.store(clip_id, SeqCst);
            slot.pending_frame.store(pending.performance_frame, SeqCst);
            slot.pending_beat_raw.store(pending.beat.raw(), SeqCst);
            slot.pending_tag.store(1, SeqCst);
        } else {
            slot.pending_tag.store(0, SeqCst);
            slot.pending_target_tag.store(0, SeqCst);
            slot.pending_clip_id.store(0, SeqCst);
            slot.pending_frame.store(0, SeqCst);
            slot.pending_beat_raw.store(0, SeqCst);
        }
    }
}

impl Status {
    pub fn rejected_action(&self) -> Option<(u64, PlaybackActionRejection)> {
        for _ in 0..3 {
            let before = self.rejected_action_sequence.load(SeqCst);
            if before & 1 != 0 {
                continue;
            }
            let ticket = self.rejected_action_ticket.load(SeqCst);
            let reason = self.rejected_action_reason.load(SeqCst);
            let after = self.rejected_action_sequence.load(SeqCst);
            if before == after {
                return (ticket != 0)
                    .then(|| PlaybackActionRejection::from_code(reason))
                    .flatten()
                    .map(|reason| (ticket, reason));
            }
        }
        None
    }

    pub fn rejected_revision(&self) -> Option<(u64, PlaybackHandoffRejection)> {
        for _ in 0..3 {
            let before = self.rejected_revision_sequence.load(SeqCst);
            if before & 1 != 0 {
                continue;
            }
            let revision = self.rejected_revision.load(SeqCst);
            let reason = self.rejected_revision_reason.load(SeqCst);
            let after = self.rejected_revision_sequence.load(SeqCst);
            if before == after {
                return (revision != 0)
                    .then(|| PlaybackHandoffRejection::from_code(reason))
                    .flatten()
                    .map(|reason| (revision, reason));
            }
        }
        None
    }

    pub fn sampler_console_available(&self) -> bool {
        self.sampler_console.load(Acquire)
    }
    /// The console scene that is morphing and how far it is, from `0.0` to `1.0`.
    pub fn scene_morph(&self) -> Option<(u64, f32)> {
        let scene = self.morph_scene.load(Relaxed);
        let progress = f32::from_bits(self.morph_progress.load(Relaxed));
        (scene != 0).then_some((scene, progress))
    }

    pub(super) fn publish_scene_morph(&self, morph: Option<(u64, f32)>) {
        let (scene, progress) = morph.unwrap_or((0, 0.0));
        self.morph_progress.store(progress.to_bits(), Relaxed);
        self.morph_scene.store(scene, Relaxed);
    }

    pub fn session_capability(&self) -> Option<SessionCapabilityStatus> {
        SessionCapabilityStatus::from_code(self.session_capability.load(Acquire))
    }

    pub(super) fn publish_rejected_action(&self, ticket: u64, reason: PlaybackActionRejection) {
        self.rejected_action_sequence.fetch_add(1, SeqCst);
        self.rejected_action_reason.store(reason as u32, SeqCst);
        self.rejected_action_ticket.store(ticket, SeqCst);
        self.rejected_action_sequence.fetch_add(1, SeqCst);
    }

    pub(super) fn publish_rejected_revision(
        &self,
        revision: u64,
        reason: PlaybackHandoffRejection,
    ) {
        self.rejected_revision_sequence.fetch_add(1, SeqCst);
        self.rejected_revision_reason.store(reason as u32, SeqCst);
        self.rejected_revision.store(revision, SeqCst);
        self.rejected_revision_sequence.fetch_add(1, SeqCst);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metronome_level_round_trips_above_two_hundred_percent() {
        let status = Status::default();
        for sound in [
            MetronomeSound::Wood,
            MetronomeSound::Click,
            MetronomeSound::KickHat,
            MetronomeSound::Custom,
            MetronomeSound::LowHigh,
            MetronomeSound::Pattern(MetronomePattern::new(4, 16, 0x8001, 0xffff)),
            MetronomeSound::Pattern(MetronomePattern::new(2, 7, 0x33, 0x57)),
        ] {
            for level in [0, 100, 200, 201, 255, 256, 399, 400, 401, u16::MAX] {
                status.set_metronome_settings(MetronomeSettings::new(sound, level));
                let restored = status.metronome_settings();
                assert_eq!(restored.sound, sound);
                assert_eq!(restored.volume_percent(), level.min(400));
            }
        }
    }

    #[test]
    fn status_publishes_rejected_revision_atomically() {
        let status = Status::default();
        assert_eq!(status.applied_revision.load(Acquire), 0);
        assert_eq!(status.rejected_revision(), None);
        status.publish_rejected_revision(7, PlaybackHandoffRejection::RuntimeFenceChanged);
        assert_eq!(
            status.rejected_revision(),
            Some((7, PlaybackHandoffRejection::RuntimeFenceChanged))
        );
    }

    #[test]
    fn output_peak_latch_retains_between_poll_peak_and_clip_across_quieter_callback() {
        let status = Status::default();
        status.record_output_peaks([1.75, 0.4]);
        status.record_output_peaks([0.1, 0.9]);
        // Latest raw sample peaks reflect the second callback.
        assert_eq!(f32::from_bits(status.peak_left.load(Relaxed)), 0.1);
        assert_eq!(f32::from_bits(status.peak_right.load(Relaxed)), 0.9);
        // Drained latch preserves the transient left clip & max peaks across both callbacks.
        assert_eq!(
            status.take_latched_output_peaks(),
            ([1.75, 0.9], [true, false])
        );
        // Second drain without intervening callbacks yields silence and cleared clip flags.
        assert_eq!(
            status.take_latched_output_peaks(),
            ([0.0, 0.0], [false, false])
        );
        // Non-finite, negative, or -0.0 values must not corrupt the latch.
        status.record_output_peaks([f32::NAN, -2.0]);
        status.record_output_peaks([-0.0, -0.0]);
        status.record_output_peaks([0.5, 0.25]);
        assert_eq!(
            status.take_latched_output_peaks(),
            ([0.5, 0.25], [false, false])
        );
        // -0.0 alone must report +0.0 (zero bits) rather than 0x8000_0000.
        status.record_output_peaks([-0.0, -0.0]);
        assert_eq!(status.peak_left.load(Relaxed), 0);
        assert_eq!(status.peak_right.load(Relaxed), 0);
        assert_eq!(
            status.take_latched_output_peaks(),
            ([0.0, 0.0], [false, false])
        );
    }

    #[test]
    fn status_isolates_control_and_callback_atomics_on_distinct_128_byte_cache_lines() {
        assert!(std::mem::align_of::<Status>() >= 128);
        let control_start = std::mem::offset_of!(Status, _pad_control);
        let callback_start = std::mem::offset_of!(Status, _pad_callback);
        assert_eq!(control_start % 128, 0);
        assert_eq!(callback_start % 128, 0);
        assert!(callback_start > control_start);

        let control_offsets = [
            std::mem::offset_of!(Status, diagnostics_flags),
            std::mem::offset_of!(Status, pending_stop_marker),
            std::mem::offset_of!(Status, admitted_ticket),
            std::mem::offset_of!(Status, closing),
            std::mem::offset_of!(Status, publication_pending),
            std::mem::offset_of!(Status, submitted_revision),
            std::mem::offset_of!(Status, device_fault),
        ];
        let callback_offsets = [
            std::mem::offset_of!(Status, consumed_stop_generation),
            std::mem::offset_of!(Status, position),
            std::mem::offset_of!(Status, audible_position),
            std::mem::offset_of!(Status, performance_frame),
            std::mem::offset_of!(Status, peak_left),
            std::mem::offset_of!(Status, peak_right),
            std::mem::offset_of!(Status, playing),
            std::mem::offset_of!(Status, consumed_command),
            std::mem::offset_of!(Status, applied_revision),
        ];
        for c in control_offsets {
            assert!(c >= control_start && c < callback_start);
            for cb in callback_offsets {
                assert!(cb >= callback_start);
                assert_ne!(
                    c / 128,
                    cb / 128,
                    "control field at {c} shares 128B cache line with callback field at {cb}"
                );
            }
        }
    }
}
