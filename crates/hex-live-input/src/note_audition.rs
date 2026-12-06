//! One-shot exact-note banks inside the existing live-keyboard lease. Banks are
//! immutable after control construction and identity is the enclosing input Arc.
//! The audio-owned commit latch expires one trigger without cutting release tails.
use super::*;
use std::sync::atomic::Ordering::SeqCst;

/// Finite audition storage/work budget; larger selections are refused as a whole.
pub const MAX_NOTE_AUDITION_NOTES: usize = COMPUTER_KEY_COUNT;
/// Hard frame ceiling independent of UI progress. The UI normally requests 250 ms.
pub const MAX_NOTE_AUDITION_GATE_FRAMES: u64 = 768_000;

#[derive(Debug)]
pub struct NoteAudition {
    notes: [(u8, u8); MAX_NOTE_AUDITION_NOTES],
    len: usize,
    gate_frames: u64,
}

/// Control-written alongside the physical snapshot sequence. Callback reads
/// are bounded and never take ownership of the input or hardware queue.
#[derive(Debug, Default)]
pub struct LiveAudition {
    id: AtomicU64,
    frames: AtomicU64,
    words: [AtomicU64; COMPUTER_KEY_COUNT],
    refused: AtomicU64,
}

#[derive(Clone, Copy)]
pub struct AuditionRequest {
    id: u64,
    frames: u64,
}

#[derive(Clone, Copy, Default)]
pub struct AuditionGate {
    request: Option<AuditionRequest>,
    rendered: u64,
    refused: bool,
}

impl AuditionGate {
    pub fn observe(
        &mut self,
        request: Option<AuditionRequest>,
        input: Option<&ComputerKeyboardInput>,
    ) {
        if self.request.map(|gate| gate.id) != request.map(|gate| gate.id) {
            self.refused = false;
            self.rendered = request.map_or(0, |gate| {
                if input.is_some_and(|input| input.audition_started.load(Acquire) >= gate.id) {
                    // A rebuilt runtime without inherited progress cannot replay a trigger.
                    gate.frames
                } else {
                    0
                }
            });
        }
        self.request = request;
    }

    pub fn active(self) -> bool {
        self.request.is_some()
    }

    pub fn expired(self) -> bool {
        self.request
            .is_some_and(|gate| self.rendered >= gate.frames)
    }

    pub fn advance(&mut self, frames: u64) {
        if let Some(gate) = self.request {
            self.rendered = self.rendered.saturating_add(frames).min(gate.frames);
        }
    }

    pub fn starting(self) -> bool {
        self.request.is_some() && self.rendered == 0
    }

    pub fn refuse(&mut self) {
        self.refused = true;
        self.finish();
    }

    pub fn finish(&mut self) {
        if let Some(gate) = self.request {
            self.rendered = gate.frames;
        }
    }

    pub fn commit(self, input: &ComputerKeyboardInput) {
        if let Some(gate) = self.request.filter(|_| self.rendered != 0) {
            if self.refused
                && let Some(bank) = &input.live_audition
            {
                bank.refused.fetch_max(gate.id, Release);
            }
            if input.audition_started.load(Acquire) < gate.id {
                input.audition_started.fetch_max(gate.id, Release);
            }
            if self.expired() && input.audition_finished.load(Acquire) < gate.id {
                input.audition_finished.fetch_max(gate.id, Release);
            }
        }
    }
}

fn valid_bank(notes: &[(u8, u8)], frames: u64) -> bool {
    !notes.is_empty()
        && notes.len() <= MAX_NOTE_AUDITION_NOTES
        && notes
            .iter()
            .all(|(pitch, velocity)| *pitch <= 127 && (1..=127).contains(velocity))
        && (1..=MAX_NOTE_AUDITION_GATE_FRAMES).contains(&frames)
}

impl ComputerKeyboardInput {
    /// Turn a fresh control-created input into one immutable exact-velocity chord.
    /// No source/runtime authority changes. Each selection uses a fresh input Arc;
    /// the private CURRENT mailbox intentionally retains its physical-key protocol.
    /// The gate starts at first accepted audio, expires at the next render-block
    /// boundary after `gate_frames`, and then uses the instrument's normal release.
    /// Failed audio transactions do not consume the gate or latch completion.
    pub fn with_note_audition(
        mut self,
        notes: &[(u8, u8)],
        gate_frames: u64,
    ) -> Result<Self, Invalid> {
        if !valid_bank(notes, gate_frames)
            || self.native_activation.is_some()
            || self.sequence.load(Acquire) != 0
            || self.is_cancelled()
            || self.audition.is_some()
            || self.live_notes.is_some()
            || self.live_audition.is_some()
        {
            return Err(Invalid(
                "note audition requires 1–17 valid notes and a fresh ordinary input",
            ));
        }
        let mut bank = NoteAudition {
            notes: [(0, 0); MAX_NOTE_AUDITION_NOTES],
            len: notes.len(),
            gate_frames,
        };
        bank.notes[..notes.len()].copy_from_slice(notes);
        self.audition = Some(bank);
        Ok(self)
    }
    pub fn is_note_audition(&self) -> bool {
        self.audition.is_some()
    }

    pub fn note_audition_finished(&self) -> bool {
        self.is_note_audition() && self.audition_finished.load(Acquire) != 0
    }

    /// Audition on the already admitted live root. This replaces only the
    /// preceding preview and never writes to the hardware or recording queues.
    /// Physical keys take priority over the preview. Returns the trigger identity for its audio outcome.
    pub fn trigger_live_note_audition_on_control(
        &self,
        notes: &[(u8, u8)],
        gate_frames: u64,
    ) -> Result<u64, Invalid> {
        let bank = self.live_audition.as_ref().ok_or(Invalid(
            "live note audition requires a prepared controller input",
        ))?;
        if !valid_bank(notes, gate_frames)
            || self.is_cancelled()
            || self
                .ordered_keys
                .as_ref()
                .is_some_and(|keys| keys.has_recording_prefix())
            || self.sequence.load(Acquire) >= (u64::MAX >> 15) - 1
            || self.notes.iter().any(|word| word.load(Acquire) != 0)
        {
            return Err(Invalid("live note audition is unavailable for this input"));
        }
        if self.output_activation.is_some() {
            self.ensure_output_activation_on_control()?;
        }
        let after = self.begin_write()?;
        for (index, destination) in bank.words.iter().enumerate() {
            // Slot identity is separate from physical words. A change of bank
            // releases even an identical pitch/velocity before retriggering.
            let word = notes.get(index).map_or(0, |&(pitch, velocity)| {
                ((after >> 1) << 16) | (u64::from(velocity) << 8) | u64::from(pitch + 1)
            });
            destination.store(word, SeqCst);
        }
        bank.frames.store(gate_frames, SeqCst);
        bank.id.store(after, SeqCst);
        self.sequence.store(after, SeqCst);
        Ok(after)
    }

    /// True only for the identified preview after the audio transaction commits its refusal.
    pub fn live_note_audition_refused(&self, trigger: u64) -> bool {
        trigger != 0
            && self
                .live_audition
                .as_ref()
                .is_some_and(|bank| bank.refused.load(Acquire) == trigger)
    }

    pub fn cancel_live_note_audition_on_control(&self) {
        // The sole control writer publishes a scalar revocation. The snapshot
        // verifies this identity after reading the words, as well as its sequence.
        if let Some(bank) = &self.live_audition {
            bank.id.store(0, SeqCst);
        }
    }

    /// Monotonic trigger identity of the currently active live audition, or 0
    /// when cancelled, expired, or never triggered.
    pub fn live_audition_id(&self) -> u64 {
        let Some(bank) = &self.live_audition else {
            return 0;
        };
        if self.is_cancelled() {
            return 0;
        }
        let id = bank.id.load(Acquire);
        if id == 0 || self.audition_finished.load(Acquire) >= id {
            0
        } else {
            id
        }
    }

    pub fn live_audition_word(&self, index: usize) -> Option<u64> {
        let bank = self.live_audition.as_ref()?;
        let slot = bank.words.get(index)?;
        if self.live_audition_id() == 0 {
            Some(0)
        } else {
            Some(slot.load(Acquire))
        }
    }

    pub fn audition_snapshot(
        &self,
        words: &mut [u64; COMPUTER_KEY_COUNT],
        sequence: u64,
    ) -> Option<AuditionRequest> {
        if let Some(bank) = &self.audition {
            if self.note_audition_finished() {
                words.fill(0);
                return None;
            }
            return (sequence != 0).then_some(AuditionRequest {
                id: 2,
                frames: bank.gate_frames,
            });
        }
        let bank = self.live_audition.as_ref()?;
        let id = bank.id.load(SeqCst);
        if id == 0
            || self.audition_finished.load(Acquire) >= id
            || words.iter().any(|word| *word != 0)
        {
            return None;
        }
        let frames = bank.frames.load(SeqCst);
        let preview = std::array::from_fn(|index| bank.words[index].load(SeqCst));
        if id != bank.id.load(SeqCst) {
            return None;
        }
        *words = preview;
        Some(AuditionRequest { id, frames })
    }
    /// Publish the whole bank in one coherent transaction, once per input.
    /// Control triggers only after its preparation ACK; cancellation always wins.
    pub fn trigger_note_audition(&self) -> Result<(), Invalid> {
        let bank = self
            .audition
            .as_ref()
            .ok_or(Invalid("input has no note audition bank"))?;
        if self.is_cancelled() || self.note_audition_finished() || self.sequence.load(Acquire) != 0
        {
            return Err(Invalid("note audition activation is no longer fresh"));
        }
        let after = self.begin_write()?;
        for (index, destination) in self.notes.iter().enumerate() {
            let word = if index < bank.len {
                let (pitch, velocity) = bank.notes[index];
                (((index + 1) as u64) << 16) | (u64::from(velocity) << 8) | u64::from(pitch + 1)
            } else {
                0
            };
            destination.store(word, SeqCst);
        }
        self.sequence.store(after, SeqCst);
        Ok(())
    }

    pub fn template_count(&self) -> usize {
        self.audition.as_ref().map_or(
            if self.has_full_note_table() {
                NOTES
            } else {
                COMPUTER_NOTES
            },
            |bank| bank.len,
        )
    }

    pub fn template_note(&self, index: usize) -> Option<(u8, u8)> {
        if let Some(bank) = &self.audition {
            return bank.notes.get(index).copied().filter(|_| index < bank.len);
        }
        if self.has_full_note_table() {
            return (index < NOTES).then_some(((index % 128) as u8, (index / 128 + 1) as u8));
        }
        Some((
            (index % 128) as u8,
            *COMPUTER_KEY_VELOCITIES.get(index / 128)?,
        ))
    }
}

impl KeyboardInput {
    pub fn sampler_index(&self, key: usize, pitch: u8, velocity: u8) -> Result<usize, Invalid> {
        if let Some(bank) = self.lease().and_then(|input| input.audition.as_ref()) {
            return bank
                .notes
                .get(key)
                .filter(|note| key < bank.len && **note == (pitch, velocity))
                .map(|_| key)
                .ok_or(Invalid("note audition word differs from its prepared bank"));
        }
        if pitch > 127 {
            return Err(Invalid("note pitch is out of range"));
        }
        if self
            .lease()
            .is_some_and(|input| input.has_full_note_table())
        {
            if !(1..=127).contains(&velocity) {
                return Err(Invalid("note velocity is out of range"));
            }
            return Ok((usize::from(velocity) - 1) * 128 + usize::from(pitch));
        }
        let velocity_index = COMPUTER_KEY_VELOCITIES
            .iter()
            .position(|value| *value == velocity)
            .ok_or(Invalid("computer keyboard velocity is invalid"))?;
        Ok(velocity_index * 128 + usize::from(pitch))
    }
}

#[cfg(test)]
mod sampler_index_tests {
    use crate::{ComputerKeyboardInput, KeyboardInput};
    use std::sync::Arc;

    #[test]
    fn sampler_index_rejects_zero_velocity_and_out_of_range_pitch_or_velocity() {
        let full = Arc::new(
            ComputerKeyboardInput::default()
                .with_live_audition()
                .unwrap(),
        );
        let input = KeyboardInput::Lease(full);
        assert!(input.sampler_index(0, 60, 0).is_err());
        assert!(input.sampler_index(0, 60, 128).is_err());
        assert!(input.sampler_index(0, 128, 100).is_err());
        assert_eq!(input.sampler_index(0, 60, 100).unwrap(), 99 * 128 + 60);

        let computer = Arc::new(ComputerKeyboardInput::default());
        let comp_input = KeyboardInput::Lease(computer);
        assert!(comp_input.sampler_index(0, 128, 100).is_err());
        assert!(comp_input.sampler_index(0, 60, 0).is_err());
    }
}
