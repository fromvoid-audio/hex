//! Source-global borrowed Arrangement controls, independent of note/DSP clocks.
//!
//! Lookup is a fixed prepared index. Programs and tempo remain revision-owned;
//! stack views neither acquire leases nor retain a borrow beyond this segment.
//! Callers supply the source-generation origin before downstream compensation.
use super::*;
use crate::effect_clock::ArrangementEffectClock;

#[derive(Clone, Copy)]
pub(super) struct Origin {
    pub(super) arrangement: Option<u64>,
    pub(super) performance: u64,
    pub(super) pass: u64,
    pub(super) running: bool,
}

pub(super) struct SourceAutomation<'a> {
    program: Option<&'a hex_lattice::PreparedParameterAutomation>,
    device: Option<hex_project::DeviceId>,
    clock: Option<ArrangementEffectClock<'a>>,
    frames: usize,
}
impl<'a> SourceAutomation<'a> {
    pub(super) fn new(
        revision: &'a crate::PreparedRevision,
        index: usize,
        origin: Origin,
        frames: usize,
    ) -> Result<Self, SessionPlaybackError> {
        let track = revision
            .arrangement()
            .tracks()
            .get(index)
            .ok_or(SessionPlaybackError::UnknownTrack)?;
        let program = if revision.session().instrument_automation_storage_bytes() == 0 {
            None
        } else {
            track
                .instrument_id
                .and_then(|device| revision.session().instrument_automation_at(index, device))
        };
        let mut this = Self::with_program(program, revision.session().timing(), origin, frames);
        this.device = track.instrument_id;
        Ok(this)
    }
    fn with_program(
        program: Option<&'a hex_lattice::PreparedParameterAutomation>,
        timing: &'a crate::PreparedTempoMap,
        origin: Origin,
        frames: usize,
    ) -> Self {
        Self {
            program,
            device: None,
            clock: origin.arrangement.map(|arrangement| {
                ArrangementEffectClock::session(
                    timing,
                    arrangement,
                    origin.performance,
                    origin.pass,
                    origin.running,
                )
            }),
            frames,
        }
    }
    pub(super) fn arrangement_clock(&self) -> Option<&dyn hex_lattice::NativeInstrumentClock> {
        self.clock
            .as_ref()
            .map(|clock| clock as &dyn hex_lattice::NativeInstrumentClock)
    }
    pub(super) fn block_with_input_and_daw(
        &'a self,
        input: Option<crate::native_parameter_input::InstrumentInput>,
        daw: Option<&'a crate::daw_modulation::DawModulationRuntime>,
    ) -> Result<Option<hex_lattice::ParameterAutomationBlock<'a>>, SessionPlaybackError> {
        let external = daw
            .zip(self.device)
            .and_then(|(daw, device)| daw.peer_window_for_device(device));
        if let Some(input) = input {
            let program = self
                .program
                .filter(|program| program.supports_transient_input(input.first.operation.target()))
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let clock = self
                .clock
                .as_ref()
                .ok_or(SessionPlaybackError::DeviceRuntime)?;
            let mut block = if let Some(ext) = external {
                program.block_with_external(
                    Some(clock),
                    self.frames,
                    input.first.operation.value(),
                    ext.values,
                )
            } else {
                program.block_with_input(Some(clock), self.frames, input.first.operation.value())
            }
            .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
            if let Some(second) = input.second.and_then(|op| op.value()) {
                block
                    .set_second_parameter(second)
                    .map_err(|_| SessionPlaybackError::DeviceRuntime)?;
            }
            return Ok(Some(block));
        }
        if let (Some(program), Some(ext)) = (self.program, external) {
            return program
                .block_with_external(
                    self.clock
                        .as_ref()
                        .map(|clock| clock as &dyn hex_lattice::NativeInstrumentClock),
                    self.frames,
                    None,
                    ext.values,
                )
                .map(Some)
                .map_err(|_| SessionPlaybackError::DeviceRuntime);
        }
        Ok(self.block())
    }

    pub(super) fn block(&self) -> Option<hex_lattice::ParameterAutomationBlock<'_>> {
        self.program.map(|program| {
            program.block(
                self.clock
                    .as_ref()
                    .map(|clock| clock as &dyn hex_lattice::NativeInstrumentClock),
                self.frames,
            )
        })
    }
}

#[cfg(test)]
mod tests;
