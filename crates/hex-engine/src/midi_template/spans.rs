//! Prepared, stateless source-note spans for ongoing MIDI instruments.
use super::{
    MIDI_TEMPLATE_QUERY_FRAMES, MidiTemplateError, PreparedMidiSourceTemplate, SessionMidiOrigin,
    SourceSpan, require_positive_frame_advance,
};
mod current_sampler;
mod density;
mod gates;
mod prepare;
mod query;
mod release;
mod suppression;
mod volume;
use crate::{
    MidiTiming, NoteChase, PreparedTempoMap, PreparedTrackMix, midi_note_bank::PreparedMidiNote,
};
pub(crate) use current_sampler::CurrentSamplerEventCustody;
use density::{admit_held_voice_density, admit_voice_density};
pub(crate) use gates::PreparedMidiGateTemplate;
use hex_devices::SineTable;
use hex_lattice::{PreparedAnalyticNote, PreparedNativeInstrument};
use hex_project::{BeatTime, TempoMap};
use std::num::NonZeroU32;

/// Maximum sounding note spans returned for one 256-frame window.
pub const MIDI_SPAN_BUFFER_CAPACITY: usize = 192;
// A balanced tree of at most 2^20 notes has height <= 21. Charge one
// path per match and two boundary paths per intro or repeat window.
const MIDI_SPAN_MAX_QUERY_VISITS: usize =
    21 * (MIDI_SPAN_BUFFER_CAPACITY + 2 * (1 + MIDI_SPAN_MAX_PERIOD_WINDOWS as usize));
const MIDI_SPAN_MAX_PERIOD_WINDOWS: u128 = 326;
const Q32: u128 = 1_u128 << 32;
const FRAME_DENOMINATOR: u128 = 60_000_000;

pub(crate) use density::DensitySpan as TransportDensitySpan;

pub(crate) fn admit_transport_loop_density(
    intro: &[TransportDensitySpan],
    repeats: &[TransportDensitySpan],
    first_pass: u64,
    period: u64,
    release_raw: u64,
) -> Result<usize, MidiTemplateError> {
    density::admit_transport_loop_density(intro, repeats, first_pass, period, release_raw)
}

/// Held-only transport-loop density for instruments that steal releasing voices.
pub(crate) fn admit_held_transport_loop_density(
    intro: &[TransportDensitySpan],
    repeats: &[TransportDensitySpan],
    first_pass: u64,
    period: u64,
) -> Result<usize, MidiTemplateError> {
    density::admit_held_transport_loop_density(intro, repeats, first_pass, period)
}

#[derive(Clone, Copy, Debug)]
struct VoiceSpan {
    starts_inside_gate: bool,
    start: u64,
    gate_end: u64,
    raw_end: u128,
    note: hex_project::NoteId,
    pitch: u8,
    channel: u8,
    velocity: u8,
    expression: hex_project::NoteExpression,
    sampler_index: u16,
}

#[derive(Clone, Copy, Debug)]
struct IntervalNode {
    span: usize,
    min_start: u64,
    max_end: u128,
    left: Option<usize>,
    right: Option<usize>,
}

/// An immutable ongoing instrument source. It retains no owning device handle;
/// rendering borrows the graph-owned sine table.
#[derive(Debug)]
pub struct PreparedMidiInstrumentTemplate {
    track: hex_project::TrackId,
    clip: hex_project::ClipId,
    sample_rate: u32,
    admitted_max_micro_bpm: u64,
    first_pass: u64,
    intro_iteration: u64,
    repeat_iteration: u64,
    period: Option<u64>,
    release_raw: u64,
    intro: Vec<VoiceSpan>,
    repeats: Vec<VoiceSpan>,
    intro_nodes: Vec<IntervalNode>,
    repeat_nodes: Vec<IntervalNode>,
    intro_root: Option<usize>,
    repeat_root: Option<usize>,
    max_active_voices: usize,
    admitted_voices: usize,
    max_query_onsets: usize,
    max_span_hits: usize,
    max_query_visits: usize,
    max_period_windows: usize,
    bank: std::sync::Arc<crate::midi_note_bank::PreparedMidiNoteBank>,
    shared_contexts: std::sync::Arc<crate::shared_analytic::SharedAnalyticContextTable>,
    release_frames: u64,
    event_source: bool,
}

pub use release::{MidiReleaseVoice, MidiRenderSpan};
pub(crate) use suppression::MidiOccurrenceSuppression;

struct QueryContext<'a, T: MidiTiming + ?Sized> {
    origin: SessionMidiOrigin,
    note_chase: NoteChase,
    timing: &'a T,
    start_frame: u64,
    end_frame: u64,
    buffer: &'a mut MidiSpanBuffer,
    visits: usize,
    onset_floor_exclusive: Option<u64>,
    cached_start_beat: Option<(u64, u64)>,
    cached_gate_beat: Option<(u64, u64)>,
}

impl PreparedMidiInstrumentTemplate {
    #[inline]
    pub(crate) fn span_voice_ref(&self, span: &MidiRenderSpan) -> Option<&PreparedMidiNote> {
        span.sampler_index
            .and_then(|index| self.bank.sampler_ref(index))
    }

    #[inline]
    pub(crate) fn span_voice(&self, span: &MidiRenderSpan) -> Option<PreparedMidiNote> {
        self.span_voice_ref(span).copied()
    }
}

/// Borrowed timing and oscillator context for additive ongoing-source renders.
/// The context owns no buffers or graph state and performs no preparation.
pub struct MidiInstrumentRenderContext<'a, T: MidiTiming + ?Sized = PreparedTempoMap> {
    origin: SessionMidiOrigin,
    note_chase: NoteChase,
    timing: &'a T,
    onset_floor_exclusive: Option<BeatTime>,
    suppressions: &'a [MidiOccurrenceSuppression],
    continuations: &'a [Option<hex_lattice::analytic::AnalyticContinuation>],
    overdub: Option<crate::midi_capture::replay::Scheduled<'a>>,
}

impl<T: MidiTiming + ?Sized> Copy for MidiInstrumentRenderContext<'_, T> {}

impl<T: MidiTiming + ?Sized> Clone for MidiInstrumentRenderContext<'_, T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<'a, T: MidiTiming + ?Sized> MidiInstrumentRenderContext<'a, T> {
    pub fn new(launch: BeatTime, timing: &'a T, table: &'a SineTable) -> Self {
        Self::with_origin(SessionMidiOrigin::launch(launch), timing, table)
    }
    /// Keep timing and output span metadata on the global performance clock;
    /// only the elapsed source origin changes, with no historical-note chase.
    pub fn with_origin(origin: SessionMidiOrigin, timing: &'a T, _table: &'a SineTable) -> Self {
        Self {
            origin,
            timing,
            note_chase: NoteChase::On,
            onset_floor_exclusive: None,
            suppressions: &[],
            continuations: &[],
            overdub: None,
        }
    }

    /// Select whether to admit gates clipped at the initial source-window
    /// boundary. Later repeats, cue floors and owned continuations are unchanged.
    pub fn with_note_chase(self, note_chase: NoteChase) -> Self {
        Self { note_chase, ..self }
    }

    /// Skip source occurrences strictly before the handoff beat before converting
    /// them through an anchored clock. This prevents historical note onsets
    /// from underflowing when an edit shifts the effective tempo origin.
    pub fn after_onset(self, beat: BeatTime) -> Self {
        Self {
            onset_floor_exclusive: Some(beat),
            ..self
        }
    }

    pub(crate) fn with_overdub(
        self,
        overdub: Option<crate::midi_capture::replay::Scheduled<'a>>,
    ) -> Self {
        Self { overdub, ..self }
    }

    pub(crate) fn with_continuations(
        self,
        continuations: &'a [Option<hex_lattice::analytic::AnalyticContinuation>],
    ) -> Self {
        Self {
            continuations,
            ..self
        }
    }

    pub(crate) fn with_suppressions(self, suppressions: &'a [MidiOccurrenceSuppression]) -> Self {
        Self {
            suppressions,
            ..self
        }
    }
}

/// Reusable fixed output storage for stateless MIDI span queries.
#[derive(Clone, Debug)]
pub struct MidiSpanBuffer {
    slots: [Option<MidiRenderSpan>; MIDI_SPAN_BUFFER_CAPACITY],
    len: usize,
}

impl Default for MidiSpanBuffer {
    fn default() -> Self {
        Self {
            slots: [None; MIDI_SPAN_BUFFER_CAPACITY],
            len: 0,
        }
    }
}

impl MidiSpanBuffer {
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn spans(&self) -> impl Iterator<Item = &MidiRenderSpan> {
        self.slots[..self.len].iter().filter_map(Option::as_ref)
    }

    fn suppress_carried(&mut self, suppressions: &[MidiOccurrenceSuppression], frame: u64) {
        if suppressions.is_empty() || self.len == 0 {
            return;
        }
        let mut write = 0;
        for read in 0..self.len {
            let Some(span) = self.slots[read].as_ref() else {
                continue;
            };
            let suppressed = suppressions
                .binary_search_by(|entry| {
                    (entry.track, entry.clip, entry.note, entry.iteration).cmp(&(
                        span.track,
                        span.clip,
                        span.note,
                        span.iteration,
                    ))
                })
                .ok()
                .and_then(|index| suppressions.get(index))
                .is_some_and(|entry| entry.until_frame > frame);
            if !suppressed {
                if write != read {
                    self.slots[write] = self.slots[read];
                }
                write += 1;
            }
        }
        for slot in &mut self.slots[write..self.len] {
            *slot = None;
        }
        self.len = write;
    }
}

impl MidiSpanBuffer {
    /// Apply the same gate to an analytic voice and a mutable instrument
    /// before the latter allocates a note identity. Preserve release length.
    pub(crate) fn apply_overdub<T: MidiTiming + ?Sized>(
        &mut self,
        schedule: Option<crate::midi_capture::replay::Scheduled<'_>>,
        timing: &T,
        first: u64,
    ) -> Result<(), MidiTemplateError> {
        let Some(overdub) = schedule else {
            return Ok(());
        };
        let mut keep = 0;
        for i in 0..self.len {
            let Some(span) = self.slots[i].as_mut() else {
                continue;
            };
            let Some(end) = overdub
                .original_gate(timing, span.pitch, span.onset_beat, span.gate_end_beat)
                .map_err(|e| MidiTemplateError::InvalidSource(e.0))?
            else {
                continue;
            };
            if end != span.gate_end_beat {
                let frame = timing
                    .beat_to_frame(end)
                    .map_err(|_| MidiTemplateError::TempoConversion)?;
                if frame <= span.start_frame {
                    continue;
                }
                let tail = span.end_frame.saturating_sub(span.gate_end_frame);
                span.gate_end_beat = end;
                span.gate_end_frame = frame;
                span.end_frame = frame
                    .checked_add(tail)
                    .ok_or(MidiTemplateError::ArithmeticOverflow)?;
                if span.end_frame <= first {
                    continue;
                }
            }
            if keep != i {
                self.slots[keep] = self.slots[i];
            }
            keep += 1;
        }
        self.slots[keep..self.len].fill(None);
        self.len = keep;
        Ok(())
    }
}
