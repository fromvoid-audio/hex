//! MIDI instrument template preparation, interval-tree indexing, and readmission accounting.
use super::*;

struct SilentInstrument;
impl PreparedNativeInstrument for SilentInstrument {
    fn prepare_note(
        &self,
        _pitch: u8,
        _velocity: u8,
    ) -> Result<PreparedAnalyticNote, hex_lattice_contract::DeviceContractError> {
        Ok(PreparedAnalyticNote::new(
            [0; hex_lattice::ANALYTIC_NOTE_PAYLOAD_WORDS],
            0,
            silent_note_sample,
        ))
    }
}

fn silent_note_sample(
    _payload: &[u64; hex_lattice::ANALYTIC_NOTE_PAYLOAD_WORDS],
    _age_frames: u64,
    _gate_frames: u64,
    _release_frames: u64,
    _resources: &dyn hex_lattice::DeviceResources,
) -> [f32; 2] {
    [0.0; 2]
}

impl PreparedMidiInstrumentTemplate {
    pub(crate) fn readmission_quote(&self) -> Result<(usize, usize), MidiTemplateError> {
        let spans = self
            .intro
            .len()
            .checked_add(self.repeats.len())
            .ok_or(MidiTemplateError::ArithmeticOverflow)?;
        let retained = std::mem::size_of::<Self>()
            .checked_add(
                spans
                    .checked_mul(
                        std::mem::size_of::<VoiceSpan>() + std::mem::size_of::<IntervalNode>(),
                    )
                    .ok_or(MidiTemplateError::ArithmeticOverflow)?,
            )
            .ok_or(MidiTemplateError::ArithmeticOverflow)?;
        let scratch = density::current_sampler_workspace_quote(spans)
            .map_err(|_| MidiTemplateError::ArithmeticOverflow)?;
        Ok((retained, scratch))
    }

    pub(crate) fn retained_readmission_bytes(&self) -> Option<usize> {
        std::mem::size_of::<Self>()
            .checked_add(
                self.intro
                    .capacity()
                    .checked_mul(std::mem::size_of::<VoiceSpan>())?,
            )?
            .checked_add(
                self.repeats
                    .capacity()
                    .checked_mul(std::mem::size_of::<VoiceSpan>())?,
            )?
            .checked_add(
                self.intro_nodes
                    .capacity()
                    .checked_mul(std::mem::size_of::<IntervalNode>())?,
            )?
            .checked_add(
                self.repeat_nodes
                    .capacity()
                    .checked_mul(std::mem::size_of::<IntervalNode>())?,
            )
    }

    pub(crate) fn reprepare_for_source_on_control(
        &self,
        source: &PreparedMidiSourceTemplate,
        limits: Option<crate::midi_compile::MutableInstrumentLimits>,
    ) -> Result<Self, MidiTemplateError> {
        let result = Self::prepare_with_bank_mode(
            source,
            std::sync::Arc::clone(&self.bank),
            std::sync::Arc::clone(&self.shared_contexts),
            self.event_source.then_some(self.release_frames),
            self.event_source,
            limits,
        )?;
        if result
            .retained_readmission_bytes()
            .is_none_or(|bytes| bytes > self.readmission_quote().map_or(0, |quote| quote.0))
        {
            return Err(MidiTemplateError::Allocation);
        }
        Ok(result)
    }
    /// Prepare test instrument voices and interval indexes from an already
    /// admitted ongoing source template. Authored notes are never rescanned.
    #[cfg(any(test, feature = "instrument-test-support"))]
    pub fn prepare(
        source: &PreparedMidiSourceTemplate,
        table: &SineTable,
    ) -> Result<Self, MidiTemplateError> {
        let _ = table;
        let instrument = hex_devices::prepare_test_instrument(source.sample_rate)
            .map_err(|_| MidiTemplateError::InvalidSource("sine instrument cannot be prepared"))?;
        Self::prepare_with_instrument(source, instrument.as_ref())
    }

    /// Prepare authored note spans through the selected registered instrument
    /// configuration. Each note retains its own bounded analytic sampler.
    pub fn prepare_with_instrument(
        source: &PreparedMidiSourceTemplate,
        instrument: &dyn PreparedNativeInstrument,
    ) -> Result<Self, MidiTemplateError> {
        let mut keys = crate::midi_note_bank::PreparedMidiNoteBank::empty_keys();
        for span in source.intro_spans.iter().chain(&source.repeat_spans) {
            crate::midi_note_bank::PreparedMidiNoteBank::add_key(
                &mut keys,
                span.pitch,
                span.velocity,
            )
            .map_err(|_| MidiTemplateError::InvalidSource("invalid midi note bank key"))?;
        }
        let bank =
            crate::midi_note_bank::PreparedMidiNoteBank::prepare(&mut keys, instrument, None, None)
                .map_err(|error| match error {
                    crate::midi_note_bank::MidiNoteBankPrepareError::Allocation => {
                        MidiTemplateError::Allocation
                    }
                    crate::midi_note_bank::MidiNoteBankPrepareError::Invalid(reason) => {
                        MidiTemplateError::InvalidSource(reason)
                    }
                })?;
        Self::prepare_with_bank(source, bank)
    }

    /// Prepare source intervals by resolving compact note-bank indices. The
    /// caller owns a bank scoped to this track, state and sample rate.
    pub(crate) fn prepare_with_bank(
        source: &PreparedMidiSourceTemplate,
        bank: std::sync::Arc<crate::midi_note_bank::PreparedMidiNoteBank>,
    ) -> Result<Self, MidiTemplateError> {
        Self::prepare_with_bank_and_contexts(
            source,
            bank,
            crate::shared_analytic::SharedAnalyticContextTable::empty(),
        )
    }

    pub(crate) fn prepare_with_bank_and_contexts(
        source: &PreparedMidiSourceTemplate,
        bank: std::sync::Arc<crate::midi_note_bank::PreparedMidiNoteBank>,
        shared_contexts: std::sync::Arc<crate::shared_analytic::SharedAnalyticContextTable>,
    ) -> Result<Self, MidiTemplateError> {
        Self::prepare_with_bank_mode(source, bank, shared_contexts, None, false, None)
    }

    /// Prepare a timing-only source for a mutable instrument event owner.
    /// This contains no analytic sampler and cannot be rendered by the legacy
    /// analytic path.
    pub(crate) fn prepare_events(
        source: &PreparedMidiSourceTemplate,
        limits: crate::midi_compile::MutableInstrumentLimits,
    ) -> Result<Self, MidiTemplateError> {
        let bank = crate::midi_note_bank::PreparedMidiNoteBank::empty();
        Self::prepare_with_bank_mode(
            source,
            bank,
            crate::shared_analytic::SharedAnalyticContextTable::empty(),
            Some(limits.max_release_tail_frames),
            true,
            Some(limits),
        )
    }

    pub(crate) fn is_event_source(&self) -> bool {
        self.event_source
    }

    pub(super) fn prepare_with_bank_mode(
        source: &PreparedMidiSourceTemplate,
        bank: std::sync::Arc<crate::midi_note_bank::PreparedMidiNoteBank>,
        shared_contexts: std::sync::Arc<crate::shared_analytic::SharedAnalyticContextTable>,
        event_release_frames: Option<u64>,
        event_source: bool,
        mutable_limits: Option<crate::midi_compile::MutableInstrumentLimits>,
    ) -> Result<Self, MidiTemplateError> {
        let intro = prepare_spans(
            &source.intro_spans,
            source.sample_rate,
            source.admitted_max_micro_bpm,
            &bank,
            event_release_frames,
        )?;
        let repeats = prepare_spans(
            &source.repeat_spans,
            source.sample_rate,
            source.admitted_max_micro_bpm,
            &bank,
            event_release_frames,
        )?;
        let release_frames = event_release_frames.unwrap_or_else(|| {
            intro
                .iter()
                .chain(&repeats)
                .filter_map(|span| bank.sampler(span.sampler_index))
                .map(|sampler| sampler.release_frames())
                .max()
                .unwrap_or_else(|| u64::from(source.sample_rate / 20).max(1))
        });
        let mut release_raw = release_window_raw(
            release_frames,
            source.sample_rate,
            source.admitted_max_micro_bpm,
        )?;
        let mut intro = intro;
        let mut repeats = repeats;
        intro.sort_unstable_by_key(|span| (span.start, span.note));
        repeats.sort_unstable_by_key(|span| (span.start, span.note));
        if intro.len() > hex_project::midi_note_capacity()
            || repeats.len() > hex_project::midi_note_capacity()
        {
            return Err(MidiTemplateError::TooManySourceNotes);
        }
        let sounding = admit_voice_density(
            &intro,
            &repeats,
            source.first_pass,
            source.period,
            release_raw,
        );
        let mut query_release_frames = release_frames;
        let (max_active_voices, admitted_voices) = if let Some(limits) = mutable_limits {
            let max_events = limits
                .max_events_per_query
                .min(crate::mutable_instrument::MAX_MUTABLE_EVENTS_PER_QUERY);
            if source.max_query_edges() > max_events {
                return Err(MidiTemplateError::InvalidSource(
                    "mutable midi source exceeds instrument event capacity",
                ));
            }
            let max_voices = limits
                .max_active_occurrences
                .min(crate::midi_compile::MAX_SIMULTANEOUS_VOICES_PER_TRACK);
            let slots = if limits.steals_releasing_voices {
                admit_held_voice_density(&intro, &repeats, source.first_pass, source.period)?
            } else {
                sounding?
            };
            if slots > max_voices {
                return Err(MidiTemplateError::InvalidSource(
                    "mutable midi source exceeds instrument voice capacity",
                ));
            }
            match sounding {
                Err(MidiTemplateError::TooManyVoices)
                    if limits.can_reclaim_releases(slots, source.max_query_edges()) =>
                {
                    // The runtime owns releases and retires confirmed inactive IDs.
                    // Index gates only, so a long tail cannot fill the span buffer
                    // or force a scan of hundreds of previous loop iterations.
                    // Keep the actual release deadline for each reported gate and
                    // reserve the full voice pool for aggregate source admission.
                    for span in intro.iter_mut().chain(&mut repeats) {
                        span.raw_end = u128::from(span.gate_end);
                    }
                    release_raw = 0;
                    query_release_frames = 0;
                    (max_voices, slots)
                }
                result => (result?, slots),
            }
        } else {
            let voices = sounding?;
            (voices, voices)
        };
        let max_query_onsets = source.max_query_onsets();
        let max_span_hits = max_active_voices
            .checked_add(max_query_onsets)
            .ok_or(MidiTemplateError::ArithmeticOverflow)?;
        if max_span_hits > MIDI_SPAN_BUFFER_CAPACITY {
            return Err(MidiTemplateError::TooManySpans);
        }
        if let Some(period) = source.period {
            require_positive_frame_advance(
                period,
                source.sample_rate,
                source.admitted_max_micro_bpm,
            )
            .map_err(|_| MidiTemplateError::LoopPeriodTooShortForAdmission)?;
            if !repeats.is_empty() {
                require_period_query_bound(
                    period,
                    query_release_frames,
                    source.sample_rate,
                    source.admitted_max_micro_bpm,
                )?;
            }
        }
        let mut intro_nodes = Vec::new();
        intro_nodes
            .try_reserve_exact(intro.len())
            .map_err(|_| MidiTemplateError::Allocation)?;
        let intro_root = build_index(&intro, 0, intro.len(), &mut intro_nodes);
        let mut repeat_nodes = Vec::new();
        repeat_nodes
            .try_reserve_exact(repeats.len())
            .map_err(|_| MidiTemplateError::Allocation)?;
        let repeat_root = build_index(&repeats, 0, repeats.len(), &mut repeat_nodes);
        let has_sources = !intro.is_empty() || !repeats.is_empty();
        let max_period_windows = if repeats.is_empty() {
            0
        } else {
            usize::try_from(MIDI_SPAN_MAX_PERIOD_WINDOWS)
                .map_err(|_| MidiTemplateError::ArithmeticOverflow)?
        };
        Ok(Self {
            track: source.track,
            clip: source.clip,
            sample_rate: source.sample_rate,
            admitted_max_micro_bpm: source.admitted_max_micro_bpm,
            first_pass: source.first_pass,
            intro_iteration: source.intro_iteration,
            repeat_iteration: source.repeat_iteration,
            period: source.period,
            release_raw,
            intro,
            repeats,
            intro_nodes,
            repeat_nodes,
            intro_root,
            repeat_root,
            max_active_voices,
            admitted_voices,
            max_query_onsets,
            max_span_hits,
            max_query_visits: if has_sources {
                MIDI_SPAN_MAX_QUERY_VISITS
            } else {
                0
            },
            max_period_windows,
            bank,
            shared_contexts,
            release_frames,
            event_source,
        })
    }

    /// Prepare an explicit silent slot for a missing or bypassed instrument.
    pub fn prepare_silent(source: &PreparedMidiSourceTemplate) -> Result<Self, MidiTemplateError> {
        Self::prepare_with_instrument(source, &SilentInstrument)
    }

    /// Conservative reservation for the source, including the full voice
    /// pool when the runtime reclaims releases beyond the span-query limit.
    pub fn max_active_voices(&self) -> usize {
        self.max_active_voices
    }

    /// Held density for a provider that steals releases. Other providers need
    /// a voice slot for each sounding interval, including releases.
    pub(crate) fn admitted_voices(&self) -> usize {
        self.admitted_voices
    }

    pub(crate) fn note_bank(&self) -> &std::sync::Arc<crate::midi_note_bank::PreparedMidiNoteBank> {
        &self.bank
    }

    pub(crate) fn index_reference_count(&self) -> Result<usize, MidiTemplateError> {
        if self.event_source {
            return Ok(0);
        }
        self.intro
            .len()
            .checked_add(self.repeats.len())
            .ok_or(MidiTemplateError::ArithmeticOverflow)
    }

    pub fn max_query_onsets(&self) -> usize {
        self.max_query_onsets
    }

    /// Conservative bound on raw interval matches before exact frame filtering.
    pub fn max_span_hits(&self) -> usize {
        self.max_span_hits
    }

    /// Explicit per-query traversal guard ceiling; this is not a CPU budget.
    pub fn query_visit_ceiling(&self) -> usize {
        self.max_query_visits
    }

    /// Explicit repeat-window guard ceiling for this source.
    pub fn period_window_ceiling(&self) -> usize {
        self.max_period_windows
    }
}

fn prepare_spans(
    source: &[SourceSpan],
    sample_rate: u32,
    admitted_max_micro_bpm: u64,
    bank: &crate::midi_note_bank::PreparedMidiNoteBank,
    event_release_frames: Option<u64>,
) -> Result<Vec<VoiceSpan>, MidiTemplateError> {
    if source.len() > hex_project::midi_note_capacity() {
        return Err(MidiTemplateError::TooManySourceNotes);
    }
    let mut result = Vec::new();
    result
        .try_reserve_exact(source.len())
        .map_err(|_| MidiTemplateError::Allocation)?;
    for span in source {
        let sampler_index = if event_release_frames.is_some() {
            0
        } else {
            bank.index(span.pitch, span.velocity)
                .ok_or(MidiTemplateError::InvalidSource(
                    "midi note sampler is missing from bank",
                ))?
        };
        let release_frames = if let Some(release_frames) = event_release_frames {
            release_frames
        } else {
            bank.sampler(sampler_index)
                .ok_or(MidiTemplateError::InvalidSource(
                    "midi note sampler index is invalid",
                ))?
                .release_frames()
        };
        let release_raw = release_window_raw(release_frames, sample_rate, admitted_max_micro_bpm)?;
        let raw_end = u128::from(span.gate_end)
            .checked_add(u128::from(release_raw))
            .ok_or(MidiTemplateError::ArithmeticOverflow)?;
        result.push(VoiceSpan {
            starts_inside_gate: span.starts_inside_gate,
            start: span.start,
            gate_end: span.gate_end,
            raw_end,
            note: span.note,
            pitch: span.pitch,
            channel: span.channel,
            velocity: span.velocity,
            expression: span.expression,
            sampler_index,
        });
    }
    Ok(result)
}

fn build_index(
    spans: &[VoiceSpan],
    start: usize,
    end: usize,
    nodes: &mut Vec<IntervalNode>,
) -> Option<usize> {
    if start == end {
        return None;
    }
    let middle = start + (end - start) / 2;
    let index = nodes.len();
    nodes.push(IntervalNode {
        span: middle,
        min_start: spans[middle].start,
        max_end: spans[middle].raw_end,
        left: None,
        right: None,
    });
    let left = build_index(spans, start, middle, nodes);
    let right = build_index(spans, middle + 1, end, nodes);
    let max_end = [
        Some(spans[middle].raw_end),
        left.map(|child| nodes[child].max_end),
        right.map(|child| nodes[child].max_end),
    ]
    .into_iter()
    .flatten()
    .max()
    .unwrap_or(spans[middle].raw_end);
    let min_start = [
        Some(spans[middle].start),
        left.map(|child| nodes[child].min_start),
        right.map(|child| nodes[child].min_start),
    ]
    .into_iter()
    .flatten()
    .min()
    .unwrap_or(spans[middle].start);
    nodes[index].left = left;
    nodes[index].right = right;
    nodes[index].min_start = min_start;
    nodes[index].max_end = max_end;
    Some(index)
}

fn release_window_raw(
    release_frames: u64,
    sample_rate: u32,
    max_micro_bpm: u64,
) -> Result<u64, MidiTemplateError> {
    let numerator = u128::from(release_frames)
        .checked_add(2)
        .and_then(|frames| frames.checked_mul(Q32))
        .and_then(|value| value.checked_mul(u128::from(max_micro_bpm)))
        .ok_or(MidiTemplateError::ArithmeticOverflow)?;
    let denominator = FRAME_DENOMINATOR
        .checked_mul(u128::from(sample_rate))
        .ok_or(MidiTemplateError::ArithmeticOverflow)?;
    let quotient = numerator / denominator;
    let rounded = quotient + u128::from(numerator % denominator != 0);
    u64::try_from(rounded).map_err(|_| MidiTemplateError::ArithmeticOverflow)
}

fn require_period_query_bound(
    period: u64,
    release_frames: u64,
    sample_rate: u32,
    max_micro_bpm: u64,
) -> Result<(), MidiTemplateError> {
    let required_frames = release_frames
        .checked_add(MIDI_TEMPLATE_QUERY_FRAMES + 2)
        .ok_or(MidiTemplateError::ArithmeticOverflow)?;
    let numerator = u128::from(required_frames)
        .checked_mul(Q32)
        .and_then(|value| value.checked_mul(u128::from(max_micro_bpm)))
        .ok_or(MidiTemplateError::ArithmeticOverflow)?;
    let denominator = FRAME_DENOMINATOR
        .checked_mul(u128::from(sample_rate))
        .and_then(|value| value.checked_mul(MIDI_SPAN_MAX_PERIOD_WINDOWS - 2))
        .ok_or(MidiTemplateError::ArithmeticOverflow)?;
    let required_raw = numerator / denominator + u128::from(numerator % denominator != 0);
    if u128::from(period) <= required_raw + 1_024 {
        return Err(MidiTemplateError::LoopPeriodTooShortForSpanAdmission);
    }
    Ok(())
}
