//! Transactional, borrowed delivery of prepared source outputs and routes.
//!
//! Construction, admission, and destruction belong to control. The enclosing
//! graph owns transport policy, source-index resolution, and block transactions.
//! A failed consumer abandons the entire source transaction; later host failures
//! must call `rollback` before beginning the next block.
use crate::{
    MAX_MODULATION_BLOCK_FRAMES, MAX_MODULATION_SOURCES, ModulationBlock, ModulationSourceBank,
    ModulationSourceId, NativeInstrumentEvent, NativeParameterAutomation, PreparedModulation,
    PreparedModulationSource,
    modulation_source_routes::{PreparedSourceRoute, target_mask},
};
use hex_lattice_contract::DeviceContractError as Error;

#[derive(Default)]
pub(crate) struct AudioTaps<'a> {
    pub local: Option<&'a [crate::StereoFrame]>,
    pub routed: crate::ModulationInputs<'a>,
}

/// A device-local bank and program. Route indices name sorted source/output
/// pairs that the preparing host resolves and validates.
pub struct ModulationRuntime {
    bank: ModulationSourceBank,
    program: PreparedModulation,
    source_routes: Vec<PreparedSourceRoute>,
    routed_targets: u32,
}

impl ModulationRuntime {
    /// Refuse incompatible inventories before either prepared object is used.
    pub fn new(bank: ModulationSourceBank, program: PreparedModulation) -> Result<Self, Error> {
        Self::with_prepared_source_routes(bank, program, Vec::new())
    }

    pub(crate) fn with_prepared_source_routes(
        bank: ModulationSourceBank,
        program: PreparedModulation,
        source_routes: Vec<PreparedSourceRoute>,
    ) -> Result<Self, Error> {
        if bank.source_count() != program.source_count()
            || bank.source_count() > MAX_MODULATION_SOURCES
            || bank.chunk_frames() > MAX_MODULATION_BLOCK_FRAMES
        {
            return Err(Error::InvalidDescriptor);
        }
        Ok(Self {
            bank,
            program,
            routed_targets: target_mask(&source_routes),
            source_routes,
        })
    }

    pub(crate) fn matches_prepared(
        &self,
        sources: &[PreparedModulationSource],
        program: &PreparedModulation,
        source_routes: &[PreparedSourceRoute],
        chunk_frames: usize,
    ) -> bool {
        self.program == *program
            && self.source_routes == source_routes
            && self.bank.matches_prepared(sources, chunk_frames)
    }

    pub(crate) fn same_declaration(&self, other: &Self) -> bool {
        self.program == other.program
            && self.source_routes == other.source_routes
            && self.bank.same_declaration(&other.bank)
    }

    /// Physical inline and reserved owned storage, excluding allocator metadata.
    pub fn storage_bytes(&self) -> Option<usize> {
        std::mem::size_of::<Self>().checked_add(self.heap_storage_bytes()?)
    }

    pub fn heap_storage_bytes(&self) -> Option<usize> {
        self.bank
            .storage_bytes()
            .ok()?
            .checked_add(self.program.storage_bytes()?)?
            .checked_add(
                self.source_routes
                    .capacity()
                    .checked_mul(std::mem::size_of::<PreparedSourceRoute>())?,
            )
    }

    /// Borrow the prepared program for host admission against the real provider.
    pub fn program(&self) -> &PreparedModulation {
        &self.program
    }

    /// Inspect the bank's sorted source identity at an admitted route index.
    pub fn source_id(&self, index: usize) -> Option<ModulationSourceId> {
        self.bank.source_id(index)
    }

    /// Maximum frames accepted by one synchronous render call.
    pub fn chunk_frames(&self) -> usize {
        self.bank.chunk_frames()
    }

    pub(crate) fn follows_input(&self) -> bool {
        self.bank.follows_input()
    }

    pub fn begin(&mut self) {
        self.bank.begin();
    }

    /// Render one bounded chunk and lend its values to the synchronous consumer.
    /// On consumer or composition refusal, the whole transaction is abandoned.
    pub fn render_chunk(
        &mut self,
        frames: usize,
        upstream: Option<&dyn NativeParameterAutomation>,
        consume: impl FnOnce(&dyn NativeParameterAutomation) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.render_chunk_with_clock(frames, upstream, None, consume)
    }

    /// Render with the host's sample-local tempo; unavailable tempo uses each
    /// source's prepared fallback. The clock is borrowed only during this call.
    /// Refused tempo leaves the bank unchanged so the host can retry or roll back.
    pub fn render_chunk_with_clock(
        &mut self,
        frames: usize,
        upstream: Option<&dyn NativeParameterAutomation>,
        clock: Option<&dyn crate::NativeInstrumentClock>,
        consume: impl FnOnce(&dyn NativeParameterAutomation) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.render_sources(frames, upstream, clock, None, None)?;
        self.consume_values(frames, upstream, |values| consume(values))
    }

    /// Render against the ordinary instrument host's current event batch.
    /// Offsets are relative to this chunk. The same ordered events are
    /// passed to the instrument consumer synchronously.
    pub fn render_instrument_chunk(
        &mut self,
        frames: usize,
        upstream: Option<&dyn NativeParameterAutomation>,
        clock: Option<&dyn crate::NativeInstrumentClock>,
        events: &[NativeInstrumentEvent],
        consume: impl FnOnce(&ModulationBlock<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.render_sources(frames, upstream, clock, None, Some(events))?;
        self.consume_values(frames, upstream, consume)
    }

    /// Render against the owning device's input tap. A modulated input gain
    /// uses the independently evaluated, unmodulated tap to avoid feedback.
    /// Otherwise the same mutable block goes to the provider after source reads.
    pub(crate) fn render_audio_chunk(
        &mut self,
        input: &mut [crate::StereoFrame],
        tap: AudioTaps<'_>,
        upstream: Option<&dyn NativeParameterAutomation>,
        clock: Option<&dyn crate::NativeInstrumentClock>,
        consume: impl FnOnce(&mut [crate::StereoFrame], &ModulationBlock<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        self.render_audio_chunk_with_notes(input, tap, upstream, clock, None, consume)
    }

    pub(crate) fn render_audio_chunk_with_notes(
        &mut self,
        input: &mut [crate::StereoFrame],
        tap: AudioTaps<'_>,
        upstream: Option<&dyn NativeParameterAutomation>,
        clock: Option<&dyn crate::NativeInstrumentClock>,
        note_events: Option<&[NativeInstrumentEvent]>,
        consume: impl FnOnce(&mut [crate::StereoFrame], &ModulationBlock<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let frames = input.len();
        let audio = crate::modulation_sources::AudioInput {
            local: tap.local.unwrap_or(input),
            routed: tap.routed,
        };
        self.render_sources(frames, upstream, clock, Some(audio), note_events)?;
        self.consume_values(frames, upstream, |values| consume(input, values))
    }

    fn render_sources(
        &mut self,
        frames: usize,
        upstream: Option<&dyn NativeParameterAutomation>,
        clock: Option<&dyn crate::NativeInstrumentClock>,
        input: Option<crate::modulation_sources::AudioInput<'_>>,
        note_events: Option<&[NativeInstrumentEvent]>,
    ) -> Result<(), Error> {
        if frames > self.bank.chunk_frames() || frames > MAX_MODULATION_BLOCK_FRAMES {
            return Err(Error::RuntimeBudgetExceeded);
        }
        if let Some(upstream) = upstream {
            let ids = upstream.parameter_ids();
            if ids.windows(2).any(|pair| pair[0] >= pair[1])
                || ids
                    .iter()
                    .any(|id| self.program.parameter_ids().binary_search(id).is_err())
            {
                return Err(Error::UnknownParameter);
            }
        }
        self.bank.render_chunk_with_routes(
            frames,
            clock,
            input,
            note_events,
            &self.source_routes,
            self.routed_targets,
        )
    }

    fn consume_values(
        &mut self,
        frames: usize,
        upstream: Option<&dyn NativeParameterAutomation>,
        consume: impl FnOnce(&ModulationBlock<'_>) -> Result<(), Error>,
    ) -> Result<(), Error> {
        let result = (|| {
            let mut sources: [&[f32]; MAX_MODULATION_SOURCES] = [&[]; MAX_MODULATION_SOURCES];
            for (index, slot) in sources
                .iter_mut()
                .take(self.bank.source_count())
                .enumerate()
            {
                *slot = self
                    .bank
                    .samples_at_index(index)
                    .ok_or(Error::InvalidParameterValue)?;
            }
            let source_block = sources
                .get(..self.bank.source_count())
                .ok_or(Error::RuntimeBudgetExceeded)?;
            let block = self.program.block_from_trusted_sources(
                self.bank.voice_sources(),
                upstream,
                source_block,
                frames,
            )?;
            consume(&block)
        })();
        if result.is_err() {
            self.bank.rollback();
        }
        result
    }

    pub fn commit(&mut self) -> Result<(), Error> {
        self.bank.commit()
    }

    /// Commit the bank and optionally publish its final samples to the audible device tap.
    pub fn commit_metered(&mut self, meter: Option<&crate::DeviceMeter>) -> Result<(), Error> {
        self.bank.commit_metered(meter)
    }

    pub fn rollback(&mut self) {
        self.bank.rollback();
    }

    /// Reset every source to its prepared initial history at a transport discontinuity.
    pub fn reset_all(&mut self) {
        self.bank.reset_all();
    }

    /// Retarget an active source without resetting its speculative history.
    pub fn retarget(&mut self, source: PreparedModulationSource) -> Result<(), Error> {
        if self.source_routes.iter().any(|route| {
            self.bank.source_key(route.target) == Some(source.key())
                && !source.supports_modulation_parameter(route.parameter)
        }) {
            return Err(Error::UnsupportedProcessingClass);
        }
        self.bank.retarget(source)
    }

    /// Explicitly reset an oscillator phase outside a transaction.
    pub fn reset(&mut self, id: ModulationSourceId, phase: f64) -> Result<(), Error> {
        self.bank.reset(id, phase)
    }

    /// Carry compatible committed source IDs across a graph edit. The host
    /// proves stable device ownership before borrowing the old bank.
    pub fn inherit_graph_committed(&mut self, previous: &Self) {
        self.bank.inherit_graph_committed(&previous.bank);
    }

    /// The host establishes matching device ownership before calling this.
    pub fn inherit_committed(&mut self, previous: &Self) -> Result<(), Error> {
        self.bank.inherit_committed(&previous.bank)
    }
}

#[cfg(test)]
mod tests;
