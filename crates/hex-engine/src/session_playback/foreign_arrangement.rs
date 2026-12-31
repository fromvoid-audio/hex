//! Authored and physical-key gate ownership for prepared VST3 generators. The engine owns
//! the bounded note ledger. The audio host owns the worker and accepts or
//! revokes staged events with the complete physical callback.
use super::{PreparedRevision, RouteOwner, SessionPlaybackError};
use crate::Track;
use crate::live_keyboard_runtime::{
    COMPUTER_KEY_COUNT, ComputerKeyboardInput, KeyboardActivationClock,
    note_audition::HostedPadAudition,
};
use crate::mutable_instrument::{
    MutableInstrumentRuntimeError, MutableOccurrence, authored_gate::MAX_FOREIGN_NOTES,
};
use hex_lattice::{
    PreparedProcessorFactory, foreign::ForeignNote, foreign::PreparedForeignProcessor,
};
use hex_lattice_contract::ForeignProcessorBinding;
use hex_project::TrackId;
use std::{mem::size_of, num::NonZeroU32, sync::Arc};

pub(super) mod held_removal;

mod authored_clock;
mod capture;
mod gate_reconcile;
mod handoff;
mod handoff_plan;
mod hardware;
mod live_keys;
mod render;
mod replay;

pub(super) use handoff::{Handoff, HeldInstrumentCut, INCOMPATIBLE_HANDOFF};
pub(super) use handoff_plan::HandoffPlanRequest;
use live_keys::Input;
pub(super) use render::{BlockRenderIo, FrameRenderIo, SessionRoute};

const MAX_AUTHORED_EVENTS_AT_CUT: usize = 2 * MAX_FOREIGN_NOTES;
const MAX_RENDER_EVENTS: usize = MAX_AUTHORED_EVENTS_AT_CUT
    + 2 * COMPUTER_KEY_COUNT
    + hardware::NOTE_BUDGET
    + replay::RESERVED
    + hex_lattice::foreign::MAX_FOREIGN_OUTPUT_NOTES;

/// Encode the signed ±48-semitone tuning range used for an identified note.
/// Rounding preserves each integer cent through the SDK worker's inverse.
fn note_pitch_bend(cents: i16) -> i16 {
    let span = if cents < 0 { 8192.0 } else { 8191.0 };
    (f64::from(cents) * span / 4800.0).round() as i16
}

fn next_note_id(next: &mut u64) -> Result<NonZeroU32, MutableInstrumentRuntimeError> {
    let id = next
        .checked_add(1)
        .and_then(|id| i32::try_from(id).ok())
        .and_then(|id| NonZeroU32::new(id as u32))
        .ok_or(MutableInstrumentRuntimeError::IdentityExhausted)?;
    *next = u64::from(id.get());
    Ok(id)
}

#[derive(Default)]
struct Ledger {
    notes: Vec<MutableOccurrence>,
    next_id: u64,
    loop_pass: Option<u64>,
    route: Option<RouteOwner>,
    cut: bool,
    retimed_cursor: bool,
    reconciled_gates: bool,
    live: live_keys::Gates,
    hardware: hardware::Gates,
    replay: replay::Gates,
    quantum_offset: u16,
    authored_quantum: authored_clock::Quantum,
}

impl Ledger {
    fn has_held_notes(&self) -> bool {
        self.notes.iter().any(|note| !note.note_off_sent)
    }

    fn has_any_held_notes(&self) -> bool {
        self.has_held_notes() || self.live.held() || self.hardware.held() || self.replay.held()
    }
}

struct Generator {
    track: TrackId,
    instrument_id: Option<hex_project::DeviceId>,
    processor: PreparedForeignProcessor,
    retires_on_return: bool,
    has_authored_automation: bool,
    committed: Ledger,
    scratch: Ledger,
}

impl Generator {
    fn prepare(track: &Track) -> Result<Self, SessionPlaybackError> {
        fn ledger() -> Result<Ledger, SessionPlaybackError> {
            let mut ledger = Ledger::default();
            ledger
                .notes
                .try_reserve_exact(MAX_FOREIGN_NOTES)
                .map_err(|_| SessionPlaybackError::Allocation)?;
            Ok(ledger)
        }
        let track_id = track
            .canonical_track_id()
            .ok_or(SessionPlaybackError::RevisionTrackMismatch)?;
        let node = track
            .foreign_instrument
            .as_ref()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let Some(PreparedProcessorFactory::Foreign(processor)) = node.definition.as_ref() else {
            return Err(SessionPlaybackError::DeviceRuntime);
        };
        if processor.binding().is_none() {
            return Err(SessionPlaybackError::DeviceRuntime);
        }
        Ok(Self {
            track: track_id,
            instrument_id: track.instrument_id,
            processor: *processor,
            retires_on_return: false,
            has_authored_automation: node.automation.foreign().is_some(),
            committed: ledger()?,
            scratch: ledger()?,
        })
    }
}

#[derive(Default)]
pub(super) struct ForeignArrangement {
    generators: Vec<Option<Generator>>,
    events: Vec<ForeignNote>,
    keyboard: Option<live_keys::Input>,
    pub(super) pad_audition: Option<HostedPadAudition>,
    hardware_batch: hardware::Batch,
    capture: Option<Box<crate::midi_capture::CaptureStorage>>,
}

fn has_generator(track: &Track) -> bool {
    track.foreign_instrument.is_some()
}

impl ForeignArrangement {
    pub(super) fn can_retire_direct_move(&self, index: usize) -> bool {
        let Some(generator) = self.generators.get(index).and_then(Option::as_ref) else {
            return false;
        };
        let ledger = &generator.committed;
        ledger
            .route
            .is_none_or(|route| route == RouteOwner::Arrangement)
            && !ledger.live.held()
            && !ledger.hardware.held()
            && !ledger.replay.held()
    }

    pub(super) fn prepare(revision: &PreparedRevision) -> Result<Self, SessionPlaybackError> {
        let tracks = revision.arrangement().tracks();
        let mut generators = Vec::new();
        let mut events = Vec::new();
        if tracks.iter().any(has_generator) {
            events
                .try_reserve_exact(MAX_RENDER_EVENTS)
                .map_err(|_| SessionPlaybackError::Allocation)?;
            generators
                .try_reserve_exact(tracks.len())
                .map_err(|_| SessionPlaybackError::Allocation)?;
            for (index, track) in tracks.iter().enumerate() {
                if has_generator(track) {
                    // A pad owns independent Arrangement and Console events,
                    // already filtered and transposed from its rack on control.
                    let pad = matches!(
                        track.midi_destination_kind,
                        hex_project::TrackKind::DrumPad { .. }
                    );
                    if revision.source_routing().is_shared(index)
                        || (track.midi_source_index.is_some() && !pad)
                    {
                        return Err(SessionPlaybackError::MutableInstrumentDiagnostic(
                            "routed vst3 instrument sources are unavailable",
                        ));
                    }
                    generators.push(Some(Generator::prepare(track)?));
                } else {
                    generators.push(None);
                }
            }
        }
        Ok(Self {
            generators,
            events,
            keyboard: None,
            pad_audition: None,
            hardware_batch: hardware::Batch::default(),
            capture: None,
        })
    }

    pub(super) fn preflight_bytes(revision: &PreparedRevision) -> Option<usize> {
        let tracks = revision.arrangement().tracks();
        let count = tracks.iter().filter(|track| has_generator(track)).count();
        if count == 0 {
            return Some(0);
        }
        tracks
            .len()
            .checked_mul(size_of::<Option<Generator>>())?
            .checked_add(
                count.checked_mul(2 * MAX_FOREIGN_NOTES * size_of::<MutableOccurrence>())?,
            )?
            .checked_add(MAX_RENDER_EVENTS * size_of::<ForeignNote>())
    }

    pub(super) fn storage_bytes(&self) -> Option<usize> {
        self.generators.iter().flatten().try_fold(
            self.generators
                .capacity()
                .checked_mul(size_of::<Option<Generator>>())?
                .checked_add(
                    self.events
                        .capacity()
                        .checked_mul(size_of::<ForeignNote>())?,
                )?
                .checked_add(
                    self.keyboard
                        .as_ref()
                        .map_or(0, |input| input.root.control_storage_bytes()),
                )?
                .checked_add(
                    self.capture
                        .as_ref()
                        .map_or(0, |_| size_of::<crate::midi_capture::CaptureStorage>()),
                )?,
            |bytes, generator| {
                bytes.checked_add(
                    generator
                        .committed
                        .notes
                        .capacity()
                        .checked_add(generator.scratch.notes.capacity())?
                        .checked_mul(size_of::<MutableOccurrence>())?,
                )
            },
        )
    }

    pub(super) fn is_empty(&self) -> bool {
        self.generators.is_empty()
    }

    pub(super) fn has_started(&self) -> bool {
        self.generators
            .iter()
            .flatten()
            .any(|generator| generator.committed.loop_pass.is_some())
    }

    pub(super) fn has_held_notes(&self) -> bool {
        self.generators
            .iter()
            .flatten()
            .any(|generator| generator.committed.has_any_held_notes())
    }

    pub(super) fn has_keyboard(&self) -> bool {
        self.keyboard
            .as_ref()
            .is_some_and(|input| !input.detached && !input.root.is_cancelled())
    }

    pub(super) fn attach_keyboard(
        &mut self,
        track: TrackId,
        root: Arc<ComputerKeyboardInput>,
    ) -> Result<(), crate::Invalid> {
        if self.keyboard.is_some()
            || root.is_cancelled()
            || !self
                .generators
                .iter()
                .flatten()
                .any(|generator| generator.track == track)
        {
            return Err(crate::Invalid(
                "vst3 computer keyboard target is unavailable",
            ));
        }
        self.capture = root
            .ordered_keys
            .is_some()
            .then(capture::alloc_capture_storage);
        self.keyboard = Some(live_keys::Input {
            track,
            root,
            detached: false,
        });
        Ok(())
    }

    pub(super) fn has_live_gates(&self) -> bool {
        self.generators
            .iter()
            .flatten()
            .any(|generator| generator.committed.live.held() || generator.committed.hardware.held())
    }

    pub(super) fn swap_keyboard(&mut self, running: &mut Self) {
        // A new physical input has its own activation and audition sequence.
        for generator in running.generators.iter_mut().flatten() {
            generator.committed.live.disconnect();
            generator.committed.hardware.disconnect();
        }
        std::mem::swap(&mut self.keyboard, &mut running.keyboard);
        std::mem::swap(&mut self.capture, &mut running.capture);
        std::mem::swap(&mut self.hardware_batch, &mut running.hardware_batch);
    }

    pub(super) fn remove_keyboard_on_control(&mut self) {
        self.keyboard = None;
        self.capture = None;
    }

    pub(super) fn shares_keyboard(&self, previous: &Self) -> bool {
        self.keyboard
            .as_ref()
            .zip(previous.keyboard.as_ref())
            .is_some_and(|(next, old)| {
                !next.detached && !old.detached && Arc::ptr_eq(&next.root, &old.root)
            })
    }

    pub(super) fn detach_keyboard(&mut self) {
        if let Some(input) = self.keyboard.as_mut() {
            input.detached = true;
        }
    }

    pub(super) fn cancel_keyboard(&self, keep_clock: Option<&KeyboardActivationClock>) {
        if let Some(input) = &self.keyboard
            && !input.detached
            && keep_clock.is_none_or(|clock| !input.root.bound_to_clock(clock))
        {
            input.root.cancel();
        }
    }

    pub(super) fn retired_instruments(&self) -> impl Iterator<Item = ForeignProcessorBinding> + '_ {
        self.generators
            .iter()
            .flatten()
            .filter(|generator| generator.retires_on_return)
            .filter_map(|generator| generator.processor.binding())
    }

    pub(super) fn begin(&mut self) {
        self.pad_audition = None;
        if self.generators.is_empty()
            && self.keyboard.is_none()
            && self.capture.is_none()
            && !self.hardware_batch.has_notes()
        {
            return;
        }
        self.hardware_batch.begin(self.keyboard.as_ref());
        self.begin_capture_block();
        for generator in self.generators.iter_mut().flatten() {
            let Generator {
                committed, scratch, ..
            } = generator;
            scratch.notes.clear();
            scratch.notes.extend_from_slice(&committed.notes);
            scratch.next_id = committed.next_id;
            scratch.loop_pass = committed.loop_pass;
            scratch.route = committed.route;
            scratch.cut = committed.cut;
            scratch.retimed_cursor = committed.retimed_cursor;
            scratch.reconciled_gates = committed.reconciled_gates;
            scratch.live = committed.live;
            scratch.hardware = committed.hardware;
            scratch.replay = committed.replay;
            scratch.quantum_offset = committed.quantum_offset;
            scratch.authored_quantum = committed.authored_quantum;
        }
    }

    pub(super) fn commit(&mut self) {
        self.hardware_batch.commit(self.keyboard.as_ref());
        self.commit_capture_block();
        for generator in self.generators.iter_mut().flatten() {
            std::mem::swap(&mut generator.committed, &mut generator.scratch);
            if let Some(input) = self
                .keyboard
                .as_ref()
                .filter(|input| !input.detached && input.track == generator.track)
            {
                generator.committed.live.commit_audition(input);
            }
        }
    }

    pub(super) fn cut(&mut self) {
        for generator in self.generators.iter_mut().flatten() {
            generator.committed.cut = true;
        }
    }

    /// A fresh Arrangement seek on the same revision keeps the worker but
    /// restarts its authored clock. Keep the physical quantum phase and note
    /// IDs, so the first destination frame releases old authored gates before
    /// chasing new ones. A rebound monitor input keeps its own held gates.
    pub(super) fn cut_retained_gates_from(&mut self, previous: &mut Self) {
        let shares_input = self.shares_keyboard(previous);
        let input_track = self.keyboard.as_ref().map(|input| input.track);
        for (next, old) in self.generators.iter_mut().zip(&mut previous.generators) {
            let (Some(next), Some(old)) = (next, old) else {
                continue;
            };
            if next.track != old.track || next.processor != old.processor {
                continue;
            }
            std::mem::swap(&mut next.committed, &mut old.committed);
            next.committed.cut = true;
            if !shares_input || input_track != Some(next.track) {
                next.committed.live.disconnect();
                next.committed.hardware.disconnect();
            }
        }
    }
}

pub(super) struct FrameContext {
    pub(super) performance: u64,
    pub(super) arrangement: u64,
    pub(super) loop_pass: u64,
    pub(super) playing: bool,
    pub(super) chase: bool,
    pub(super) interactive_onset_floor: Option<crate::midi_compile::InteractiveOnsetFloor>,
}
