//! Carried occurrence suppression keys for analytic and mutable MIDI voices.
use super::*;

/// Identity of a carried occurrence that must not be emitted again by the
/// newly prepared source while its copied voice is still sounding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub(crate) struct MidiOccurrenceSuppression {
    pub(crate) track: hex_project::TrackId,
    pub(crate) clip: hex_project::ClipId,
    pub(crate) note: hex_project::NoteId,
    pub(crate) iteration: u64,
    pub(crate) loop_pass: u64,
    pub(crate) until_frame: u64,
    // One key serves both identity lookup and reconstructed mutable signature.
    // Analytic records canonicalize every unused detail, including padding.
    onset_beat: BeatTime,
    gate_end_beat: BeatTime,
    pitch: u8,
    channel: u8,
    velocity: u8,
    kind: u8,
    padding: [u8; 4],
    // Only kind2 carries an admitted retained-prefix gate cut. Separate from
    // suppression expiry: merging expiry must never delay the NoteOff.
    gate_cutoff_frame: u64,
}

impl MidiOccurrenceSuppression {
    pub(crate) const fn analytic(
        key: crate::mutable_instrument::MutableOccurrenceKey,
        until_frame: u64,
    ) -> Self {
        Self {
            track: key.track,
            clip: key.clip,
            note: key.note,
            iteration: key.iteration,
            loop_pass: key.loop_pass,
            until_frame,
            onset_beat: BeatTime::ZERO,
            gate_end_beat: BeatTime::ZERO,
            pitch: 0,
            channel: 0,
            velocity: 0,
            kind: 0,
            padding: [0; 4],
            gate_cutoff_frame: 0,
        }
    }

    pub(crate) const fn mutable(
        signature: crate::mutable_instrument::MutableOccurrenceSignature,
        until_frame: u64,
    ) -> Self {
        let (onset_beat, gate_end_beat, pitch, channel, velocity) = signature.details();
        Self {
            onset_beat,
            gate_end_beat,
            pitch,
            channel,
            velocity,
            kind: 1,
            ..Self::analytic(signature.key(), until_frame)
        }
    }

    pub(crate) const fn mutable_shortening(
        signature: crate::mutable_instrument::MutableOccurrenceSignature,
        until_frame: u64,
        gate_cutoff_frame: u64,
    ) -> Self {
        Self {
            kind: 2,
            gate_cutoff_frame,
            ..Self::mutable(signature, until_frame)
        }
    }
    pub(crate) const fn gate_cutoff_frame(self) -> Option<u64> {
        if self.kind == 2 {
            Some(self.gate_cutoff_frame)
        } else {
            None
        }
    }
    pub(crate) fn merge_expiry_and_cutoff(&mut self, entry: Self) {
        self.until_frame = self.until_frame.max(entry.until_frame);
        if let Some(cutoff) = entry.gate_cutoff_frame() {
            self.gate_cutoff_frame = self
                .gate_cutoff_frame()
                .map_or(cutoff, |old| old.min(cutoff));
            self.kind = 2;
        }
    }

    /// Exact original value, including every key/beat/MIDI bit. No allocation
    /// or provider lookup, and no integer/beat/velocity precision reduction.
    pub(crate) const fn mutable_signature(
        self,
    ) -> Option<crate::mutable_instrument::MutableOccurrenceSignature> {
        if self.kind == 1 || self.kind == 2 {
            Some(
                crate::mutable_instrument::MutableOccurrenceSignature::from_parts(
                    crate::mutable_instrument::MutableOccurrenceKey {
                        track: self.track,
                        clip: self.clip,
                        note: self.note,
                        iteration: self.iteration,
                        loop_pass: self.loop_pass,
                    },
                    self.onset_beat,
                    self.gate_end_beat,
                    self.pitch,
                    self.channel,
                    self.velocity,
                ),
            )
        } else {
            None
        }
    }
}

#[cfg(test)]
#[path = "suppression_tests.rs"]
mod suppression_tests;
