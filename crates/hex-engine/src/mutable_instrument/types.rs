//! Occurrence identity, onset buffering, fade proofs, and runtime error types
//! for prepared mutable instruments.

use super::{MAX_MUTABLE_EXPRESSION_EVENTS_PER_QUERY, MAX_MUTABLE_SPANS_PER_QUERY};
use hex_lattice::NativeInstrumentRuntimeError;
use hex_project::{BeatTime, ClipId, NoteId, TrackId};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct MutableOccurrenceKey {
    pub(crate) track: TrackId,
    pub(crate) clip: ClipId,
    pub(crate) note: NoteId,
    pub(crate) iteration: u64,
    pub(crate) loop_pass: u64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct MutableNoteOnset {
    pub(crate) key: MutableOccurrenceKey,
    pub(crate) onset_beat: BeatTime,
    pub(crate) gate_end_beat: BeatTime,
    pub(crate) source_start: u64,
    pub(crate) source_gate_end: u64,
    pub(crate) pitch: u8,
    pub(crate) channel: u8,
    pub(crate) velocity: u8,
    pub(crate) expression: hex_project::NoteExpression,
    /// An explicitly admitted source-bound onset requiring a 5 ms fade-in.
    pub(crate) contributor_fade_in: bool,
}

/// A bounded 5 ms fade for a source-owned onset, derived from its project rate.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ContributorFadeIn(std::num::NonZeroU16);
impl ContributorFadeIn {
    pub(crate) fn new(sample_rate: u32) -> Option<Self> {
        if !hex_lattice_contract::is_supported_device_sample_rate(sample_rate) {
            return None;
        }
        std::num::NonZeroU16::new(u16::try_from(sample_rate.div_ceil(200)).ok()?).map(Self)
    }
    pub(super) fn frames(self) -> u64 {
        u64::from(self.0.get())
    }
}

/// Owned proof that this exact authored occurrence was dispatched by a
/// mutable runtime. It deliberately contains no source `Arc` or revision
/// pointer, so it remains valid after its prepared graph retires.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct MutableOccurrenceSignature {
    // A warm section jump restarts the Arrangement pass counter. Retained
    // releases still own their voice IDs, but cannot prove a new onset.
    pub(super) before_jump: bool,
    pub(super) key: MutableOccurrenceKey,
    pub(super) onset_beat: BeatTime,
    pub(super) gate_end_beat: BeatTime,
    pub(super) pitch: u8,
    pub(super) channel: u8,
    pub(super) velocity: u8,
}

impl MutableOccurrenceSignature {
    pub(crate) fn new(onset: MutableNoteOnset) -> Self {
        Self {
            before_jump: false,
            key: onset.key,
            onset_beat: onset.onset_beat,
            gate_end_beat: onset.gate_end_beat,
            pitch: onset.pitch,
            channel: onset.channel,
            velocity: onset.velocity,
        }
    }

    pub(crate) const fn from_parts(
        key: MutableOccurrenceKey,
        onset_beat: BeatTime,
        gate_end_beat: BeatTime,
        pitch: u8,
        channel: u8,
        velocity: u8,
    ) -> Self {
        Self {
            before_jump: false,
            key,
            onset_beat,
            gate_end_beat,
            pitch,
            channel,
            velocity,
        }
    }

    pub(crate) fn matches_current_key(self, key: MutableOccurrenceKey) -> bool {
        !self.before_jump && self.key == key
    }

    pub(crate) const fn key(self) -> MutableOccurrenceKey {
        self.key
    }

    pub(crate) const fn details(self) -> (BeatTime, BeatTime, u8, u8, u8) {
        (
            self.onset_beat,
            self.gate_end_beat,
            self.pitch,
            self.channel,
            self.velocity,
        )
    }
}

/// Exact source-DSP release instant for a released occurrence or live voice.
///
/// Retaining the release origin instead of only `origin + old_tail` lets
/// `MutableInstrumentTrackRuntime::retarget_from` recompute exact quiet
/// deadlines across lengthening, shortening, zero-release, and repeated edits
/// without cumulative clamping drift or callback allocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReleaseOrigin {
    /// NoteOff was emitted at this exact advancing source DSP age.
    AtAge(u64),
    /// NoteOff occurred this many frames before source DSP age 0 (analytic import).
    BeforeAgeZero(u64),
}

impl ReleaseOrigin {
    /// Compute the exact source-age quiet deadline for `tail_frames`, returning
    /// `None` on `u64` overflow.
    pub(crate) fn quiet_age(self, tail_frames: u64) -> Option<u64> {
        match self {
            Self::AtAge(age) => age.checked_add(tail_frames),
            Self::BeforeAgeZero(elapsed) => Some(tail_frames.saturating_sub(elapsed)),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct MutableOccurrence {
    pub(crate) signature: MutableOccurrenceSignature,
    pub(crate) id: u64,
    pub(crate) onset_frame: u64,
    pub(crate) gate_end_frame: u64,
    pub(crate) quiet_deadline_frame: u64,
    /// Exact source-age release origin for shared-source deadline reconciliation.
    pub(crate) release_origin: Option<ReleaseOrigin>,
    /// Shared sources expire released proofs on their advancing DSP clock.
    pub(crate) quiet_deadline_age: Option<u64>,
    pub(crate) note_off_sent: bool,
    /// Fixed left-limit gain survives source/graph retirement without a curve owner.
    pub(crate) gain_at_end_bits: u64,
    pub(crate) gain_frozen: bool,
    pub(crate) contributor_fade: Option<ContributorFade>,
}

/// Reconcile one committed authored occurrence's quiet deadlines from
/// `previous_tail` to `target_tail` without changing identity, gate timing, or
/// gain custody. Returns `None` on invalid invariants or `u64` overflow so
/// `can_retarget_from` / `retarget_from` can refuse atomically before mutating.
pub(super) fn reconcile_occurrence_deadline(
    occurrence: MutableOccurrence,
    previous_tail: u64,
    target_tail: u64,
) -> Option<MutableOccurrence> {
    if !occurrence.note_off_sent
        && (occurrence.quiet_deadline_age.is_some() || occurrence.release_origin.is_some())
    {
        return None;
    }
    let quiet_deadline_frame = occurrence.gate_end_frame.checked_add(target_tail)?;
    let quiet_deadline_age = if occurrence.note_off_sent {
        if let Some(origin) = occurrence.release_origin {
            Some(origin.quiet_age(target_tail)?)
        } else if let Some(old_quiet_age) = occurrence.quiet_deadline_age {
            if target_tail >= previous_tail {
                Some(old_quiet_age.checked_add(target_tail - previous_tail)?)
            } else {
                Some(old_quiet_age.saturating_sub(previous_tail - target_tail))
            }
        } else {
            None
        }
    } else {
        None
    };
    Some(MutableOccurrence {
        quiet_deadline_frame,
        quiet_deadline_age,
        ..occurrence
    })
}

/// Source-age attenuation for an already sounding authored contributor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ContributorFade {
    pub(super) start_age: u64,
    pub(super) frames: u64,
    pub(super) start_bits: u64,
    pub(super) muted: bool,
}

impl ContributorFade {
    pub(super) fn value(self, age: u64) -> f64 {
        let elapsed = age.saturating_sub(self.start_age).min(self.frames);
        let start = f64::from_bits(self.start_bits);
        let target = if self.muted { 0.0 } else { 1.0 };
        start + (target - start) * elapsed as f64 / self.frames as f64
    }
}

/// One source query's maximum admitted sounding intervals. This is shared by
/// tracks, so its fixed storage does not multiply by the project track count.
#[derive(Clone)]
pub(crate) struct MutableOnsetBuffer {
    pub(super) spans: [Option<MutableNoteOnset>; MAX_MUTABLE_SPANS_PER_QUERY],
    pub(super) len: usize,
    pub(super) has_contributor_fade_in: bool,
    clip_expression: [Option<crate::midi_compile::CompiledExpressionEvent>;
        MAX_MUTABLE_EXPRESSION_EVENTS_PER_QUERY],
    clip_expression_len: usize,
}

impl Default for MutableOnsetBuffer {
    fn default() -> Self {
        Self {
            spans: [None; MAX_MUTABLE_SPANS_PER_QUERY],
            len: 0,
            has_contributor_fade_in: false,
            clip_expression: [None; MAX_MUTABLE_EXPRESSION_EVENTS_PER_QUERY],
            clip_expression_len: 0,
        }
    }
}

impl MutableOnsetBuffer {
    pub(crate) fn candidate_storage_empty(&self) -> bool {
        let Self {
            spans,
            len,
            has_contributor_fade_in,
            clip_expression,
            clip_expression_len,
        } = self;
        *len == 0
            && !has_contributor_fade_in
            && spans.iter().all(Option::is_none)
            && *clip_expression_len == 0
            && clip_expression.iter().all(Option::is_none)
    }
    pub(crate) fn clear(&mut self) {
        self.len = 0;
        self.has_contributor_fade_in = false;
        self.clip_expression_len = 0;
    }

    pub(crate) fn push(&mut self, onset: MutableNoteOnset) -> Result<(), ()> {
        let Some(slot) = self.spans.get_mut(self.len) else {
            return Err(());
        };
        *slot = Some(onset);
        self.len += 1;
        self.has_contributor_fade_in |= onset.contributor_fade_in;
        Ok(())
    }

    pub(crate) fn push_expression(
        &mut self,
        event: crate::midi_compile::CompiledExpressionEvent,
    ) -> Result<(), ()> {
        let Some(slot) = self.clip_expression.get_mut(self.clip_expression_len) else {
            return Err(());
        };
        *slot = Some(event);
        self.clip_expression_len += 1;
        Ok(())
    }

    pub(super) fn expression_iter(
        &self,
    ) -> impl Iterator<Item = crate::midi_compile::CompiledExpressionEvent> + '_ {
        self.clip_expression[..self.clip_expression_len]
            .iter()
            .filter_map(|event| *event)
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = MutableNoteOnset> + '_ {
        self.spans[..self.len].iter().filter_map(|span| *span)
    }

    pub(super) fn sort_canonically(&mut self) {
        self.spans[..self.len].sort_unstable_by_key(|span| {
            span.map(|onset| {
                (
                    onset.source_start,
                    onset.key.track.value(),
                    onset.key.clip.value(),
                    onset.key.note.value(),
                    onset.key.iteration,
                    onset.key.loop_pass,
                )
            })
            .unwrap_or((u64::MAX, u64::MAX, u64::MAX, u64::MAX, u64::MAX, u64::MAX))
        });
    }
}

impl MutableOccurrenceKey {
    pub(crate) fn new(
        track: TrackId,
        clip: ClipId,
        note: NoteId,
        iteration: u64,
        loop_pass: u64,
    ) -> Self {
        Self {
            track,
            clip,
            note,
            iteration,
            loop_pass,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum MutableInstrumentRuntimeError {
    Allocation,
    Budget,
    Arithmetic,
    OrphanedGate,
    DuplicateOccurrence,
    OccurrenceCapacity,
    IdentityExhausted,
    InvalidSourceSpan,
    EventCapacity,
    Runtime(NativeInstrumentRuntimeError),
    MidiProcessor(hex_lattice::midi_processor::NativeMidiProcessorError),
}

impl MutableInstrumentRuntimeError {
    /// Render-only cause preservation; admission classifications stay unchanged.
    pub(crate) fn render_error(self) -> crate::SessionPlaybackError {
        crate::SessionPlaybackError::MutableInstrumentDiagnostic(match self {
            Self::Allocation => "mutable instrument storage allocation failed",
            Self::Budget => "mutable instrument runtime exceeds its storage budget",
            Self::Arithmetic => "mutable instrument frame arithmetic overflow",
            Self::OrphanedGate => "mutable instrument note-off has no occurrence",
            Self::DuplicateOccurrence => "mutable instrument occurrence was dispatched twice",
            Self::OccurrenceCapacity => "mutable instrument occurrence capacity exceeded",
            Self::IdentityExhausted => "mutable instrument occurrence identity exhausted",
            Self::InvalidSourceSpan => "mutable instrument source span is invalid",
            Self::EventCapacity => "mutable instrument event query capacity exceeded",
            Self::Runtime(error) => error.diagnostic_message(),
            Self::MidiProcessor(error) => error.diagnostic_message(),
        })
    }
}

impl From<MutableInstrumentRuntimeError> for crate::SessionPlaybackError {
    fn from(error: MutableInstrumentRuntimeError) -> Self {
        match error {
            MutableInstrumentRuntimeError::Allocation => Self::Allocation,
            MutableInstrumentRuntimeError::Budget
            | MutableInstrumentRuntimeError::Runtime(_)
            | MutableInstrumentRuntimeError::MidiProcessor(_) => Self::MutableInstrumentRuntime,
            MutableInstrumentRuntimeError::Arithmetic
            | MutableInstrumentRuntimeError::IdentityExhausted => Self::ArithmeticOverflow,
            MutableInstrumentRuntimeError::OrphanedGate
            | MutableInstrumentRuntimeError::DuplicateOccurrence
            | MutableInstrumentRuntimeError::OccurrenceCapacity
            | MutableInstrumentRuntimeError::InvalidSourceSpan
            | MutableInstrumentRuntimeError::EventCapacity => Self::MutableInstrumentEvents,
        }
    }
}
