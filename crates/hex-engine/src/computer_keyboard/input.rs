//! Transient keyboard audition input roots, scalar snapshots, and lease state.
use super::*;

/// One transient input root with terminal lifecycle cancellation. An ordinary output-bound
/// root may reserve fresh scalar epochs after priority Stop; default/unbound inputs and the
/// legacy native sampler activation retain terminal Stop semantics. Control is the sole
/// desired-note writer; no source, runtime or admission authority lives here.
#[derive(Debug)]
pub struct ComputerKeyboardInput {
    pub(super) cancelled: AtomicBool,
    pub(super) notes: [AtomicU64; COMPUTER_KEY_COUNT],
    pub(super) rejected: AtomicBool,
    pub(super) native_activation: Option<(u64, u64)>,
    pub(super) output_activation: Option<activation::OutputActivation>,
    pub(super) sequence: AtomicU64,
    pub(super) audition: Option<note_audition::NoteAudition>,
    pub(super) live_notes: Option<LiveNoteInput>,
    pub(super) live_audition: Option<note_audition::LiveAudition>,
    pub(super) audition_started: AtomicU64,
    pub(super) audition_finished: AtomicU64,
    pub(super) live_output_epoch: AtomicU64,
    pub(crate) ordered_keys: Option<Box<ordered_keys::OrderedKeys>>,
}
impl Default for ComputerKeyboardInput {
    fn default() -> Self {
        Self {
            cancelled: AtomicBool::new(false),
            notes: std::array::from_fn(|_| AtomicU64::new(0)),
            rejected: AtomicBool::new(false),
            native_activation: None,
            output_activation: None,
            sequence: AtomicU64::new(0),
            audition: None,
            live_notes: None,
            live_audition: None,
            audition_started: AtomicU64::new(0),
            audition_finished: AtomicU64::new(0),
            live_output_epoch: AtomicU64::new(0),
            ordered_keys: None,
        }
    }
}
impl ComputerKeyboardInput {
    pub(crate) fn validate_output_and_hardware_for_capture(
        &self,
        output_epoch: u64,
        hardware: Option<LiveNoteActivation>,
        clock: Option<&KeyboardActivationClock>,
    ) -> bool {
        let Some(output) = self.output_activation.as_ref() else {
            return false;
        };
        if self.is_cancelled()
            || self.is_note_audition()
            || self.native_activation.is_some()
            || output.epoch.load(Acquire) != output_epoch
            || !output.clock.permits(output_epoch)
            || clock.is_some_and(|clock| !self.bound_to_clock(clock))
        {
            return false;
        }
        match hardware {
            Some(token) => {
                self.live_notes
                    .as_ref()
                    .is_some_and(|live| live.same_current_activation(token))
                    && self.live_output_epoch.load(Acquire) == output_epoch
            }
            None => self
                .live_notes
                .as_ref()
                .is_none_or(|live| live.is_cancelled()),
        }
    }

    /// Opt a fresh ordinary input into ordered hardware notes before admission.
    /// Native input opens only after this exact root's preparation succeeds.
    pub fn with_live_notes(mut self) -> Result<Self, Invalid> {
        if self.native_activation.is_some()
            || self.audition.is_some()
            || self.live_notes.is_some()
            || self.live_audition.is_some()
            || self.sequence.load(Acquire) != 0
            || self.is_cancelled()
        {
            return Err(Invalid("live notes require a fresh ordinary input"));
        }
        self.live_output_epoch.store(
            self.output_activation
                .as_ref()
                .map_or(0, |a| a.epoch.load(Acquire)),
            Release,
        );
        self.live_notes = Some(LiveNoteInput::default());
        self.live_audition = Some(note_audition::LiveAudition::default());
        Ok(self)
    }
    /// Opt a fresh ordinary input into reusable clip-editor note audition without
    /// opening a hardware MIDI queue. Control may trigger bounded exact-velocity
    /// chords on the already admitted root without re-preparing playback.
    pub fn with_live_audition(mut self) -> Result<Self, Invalid> {
        if self.native_activation.is_some()
            || self.audition.is_some()
            || self.live_notes.is_some()
            || self.live_audition.is_some()
            || self.sequence.load(Acquire) != 0
            || self.is_cancelled()
        {
            return Err(Invalid("live audition requires a fresh ordinary input"));
        }
        self.live_audition = Some(note_audition::LiveAudition::default());
        Ok(self)
    }
    pub fn has_live_audition(&self) -> bool {
        self.live_audition.is_some()
    }
    pub(super) fn has_full_note_table(&self) -> bool {
        self.live_notes.is_some() || self.live_audition.is_some()
    }
    /// Reconnect one hardware activation on control, retaining physical voices.
    /// After Stop, reserve a fresh output epoch before opening native input.
    pub fn begin_live_notes_activation_on_control(&self) -> Result<LiveNoteActivation, Invalid> {
        if self.is_cancelled() {
            return Err(Invalid("live note input is retired"));
        }
        if self.output_activation.is_some() {
            self.ensure_output_activation_on_control()?;
        }
        let input = self
            .live_notes
            .as_ref()
            .ok_or(Invalid("live note input is unavailable"))?;
        let activation = input
            .begin_activation_on_control()
            .map_err(|_| Invalid("live note activation is busy or unavailable"))?;
        self.live_output_epoch.store(
            self.output_activation
                .as_ref()
                .map_or(0, |a| a.epoch.load(Acquire)),
            Release,
        );
        Ok(activation)
    }
    pub fn live_notes(&self) -> Option<&LiveNoteInput> {
        self.live_notes.as_ref()
    }
    pub fn runtime_storage_limit_on_control(&self) -> usize {
        if self.has_full_note_table() {
            MAX_LIVE_KEYBOARD_STORAGE_BYTES
        } else {
            MAX_COMPUTER_KEYBOARD_STORAGE_BYTES
        }
    }

    pub fn with_native_sampler_activation(output: u64, epoch: u64) -> Result<Self, Invalid> {
        if output == 0 || epoch == 0 {
            return Err(Invalid("sampler keyboard activation identity is invalid"));
        }
        Ok(Self {
            native_activation: Some((output, epoch)),
            ..Self::default()
        })
    }
    pub fn native_sampler_activation(&self) -> Option<(u64, u64)> {
        self.native_activation
    }
    pub fn key_word(&self, index: usize) -> Option<u64> {
        self.notes.get(index).map(|n| n.load(Acquire))
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Release);
        if let Some(input) = &self.live_notes {
            input.cancel();
        }
    }
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Acquire)
    }
    pub fn rejected(&self) -> bool {
        self.rejected.load(Acquire)
    }
    /// Token must be nonzero and monotonically unique for this activation.
    pub fn set_key(&self, key: usize, note: Option<(u8, u8, u64)>) -> Result<(), Invalid> {
        if self.is_note_audition() {
            return Err(Invalid("note audition must be triggered as one chord"));
        }
        let slot = self
            .notes
            .get(key)
            .ok_or(Invalid("computer keyboard key is out of range"))?;
        let word = match note {
            None => 0,
            Some((pitch, velocity, token))
                if pitch <= 127
                    && COMPUTER_KEY_VELOCITIES.contains(&velocity)
                    && token > 0
                    && token <= (u64::MAX >> 16) =>
            {
                (token << 16) | (u64::from(velocity) << 8) | u64::from(pitch + 1)
            }
            Some(_) => return Err(Invalid("computer keyboard note is out of range")),
        };
        let after = self.begin_write()?;
        if word != 0 {
            self.cancel_live_note_audition_on_control();
        }
        let before = slot.swap(word, std::sync::atomic::Ordering::SeqCst);
        if let Some(queue) = &self.ordered_keys {
            queue.publish_change(key, before, word);
        }
        self.sequence
            .store(after, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

/// Native CURRENT has no UI input owner. Its copied desired words arrive only
/// through the already-rooted output mailbox; ordinary playback keeps its lease.
pub(crate) enum NoteSnapshot {
    Active(u64, [u64; COMPUTER_KEY_COUNT], Option<AuditionRequest>),
    Inactive,
    Deferred(u64),
}
pub(crate) enum KeyboardInput {
    Lease(Arc<ComputerKeyboardInput>),
    Current {
        words: [u64; COMPUTER_KEY_COUNT],
        cancelled: bool,
        rejected: bool,
    },
}
impl KeyboardInput {
    pub(crate) fn lease(&self) -> Option<&Arc<ComputerKeyboardInput>> {
        match self {
            Self::Lease(input) => Some(input),
            Self::Current { .. } => None,
        }
    }
    pub(super) fn same_lease(&self, other: &Self) -> bool {
        match (self.lease(), other.lease()) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
    pub(super) fn cancel(&mut self) {
        match self {
            Self::Lease(input) => input.cancel(),
            Self::Current { cancelled, .. } => *cancelled = true,
        }
    }
    pub(super) fn is_cancelled(&self) -> bool {
        match self {
            Self::Lease(input) => input.is_cancelled(),
            Self::Current { cancelled, .. } => *cancelled,
        }
    }
    pub(super) fn reject(&mut self) {
        match self {
            Self::Lease(input) => input.rejected.store(true, Release),
            Self::Current { rejected, .. } => *rejected = true,
        }
    }
    pub(super) fn snapshot(&self) -> NoteSnapshot {
        match self {
            Self::Lease(input) => input.note_snapshot(),
            Self::Current {
                words, cancelled, ..
            } => {
                if *cancelled {
                    NoteSnapshot::Inactive
                } else {
                    NoteSnapshot::Active(0, *words, None)
                }
            }
        }
    }
}
