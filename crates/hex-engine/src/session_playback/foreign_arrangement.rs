//! Authored and physical-key gate ownership for prepared VST3 generators. The engine owns
//! the bounded note ledger. The audio host owns the worker and accepts or
//! revokes staged events with the complete physical callback.
use super::{
    MAX_TRACKS, MidiSpanBuffer, PreparedRevision, RouteOwner, SessionPlayback,
    SessionPlaybackError, TrackRoute, effective_midi_route,
};
use crate::computer_keyboard::{
    COMPUTER_KEY_COUNT, ComputerKeyboardInput, KeyboardActivationClock,
};
use crate::mutable_instrument::{
    MutableInstrumentRuntimeError, MutableNoteOnset, MutableOccurrence, MutableOccurrenceKey,
    MutableOccurrenceSignature, MutableOnsetBuffer,
    authored_gate::{AuthoredGate, AuthoredGateContext, MAX_FOREIGN_NOTES, stage_authored_gates},
};
use crate::{Frame, MidiTiming, Track, session_inventory::EffectiveSessionMidi};
use hex_lattice::{
    NativeInstrumentClock, PreparedProcessorFactory, foreign::ForeignNote,
    foreign::ForeignProcessorNode, foreign::ForeignProcessors, foreign::PreparedForeignProcessor,
};
use hex_lattice_contract::ForeignProcessorBinding;
use hex_project::TrackId;
use std::{mem::size_of, num::NonZeroU32, sync::Arc};

pub(super) mod held_removal;

mod authored_clock;
mod capture;
mod hardware;
mod live_keys;
use live_keys::Input;

const MAX_AUTHORED_EVENTS_AT_CUT: usize = 2 * MAX_FOREIGN_NOTES;
const MAX_RENDER_EVENTS: usize = MAX_AUTHORED_EVENTS_AT_CUT
    + 2 * COMPUTER_KEY_COUNT
    + hardware::NOTE_BUDGET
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
    quantum_offset: u16,
    authored_quantum: authored_clock::Quantum,
}

impl Ledger {
    fn has_held_notes(&self) -> bool {
        self.notes.iter().any(|note| !note.note_off_sent)
    }

    fn has_any_held_notes(&self) -> bool {
        self.has_held_notes() || self.live.held() || self.hardware.held()
    }
}

struct Generator {
    track: TrackId,
    instrument_id: Option<hex_project::DeviceId>,
    processor: PreparedForeignProcessor,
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
            has_authored_automation: node.automation.foreign().is_some(),
            committed: ledger()?,
            scratch: ledger()?,
        })
    }
}

/// Maps retained generators and identifies deadlines staged in candidate scratch.
/// No borrowed or owned endpoint crosses this boundary.
pub(super) struct Handoff {
    old_indices: [Option<usize>; MAX_TRACKS],
    held_session_for_old: [bool; MAX_TRACKS],
    reconciled_gates: [bool; MAX_TRACKS],
    retired_instrument: Option<ForeignProcessorBinding>,
    fresh_move_receiver: Option<usize>,
    retimed_cursor: bool,
    pub(super) requires_clock_continuity: bool,
    pub(super) keeps_first_pass_loop_clock: bool,
    pub(super) keeps_unautomated_loop_clock: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HeldInstrumentCut {
    Unsupported,
    Offer,
    Confirmed,
}

impl Handoff {
    pub(super) fn empty() -> Self {
        Self {
            old_indices: [None; MAX_TRACKS],
            held_session_for_old: [false; MAX_TRACKS],
            reconciled_gates: [false; MAX_TRACKS],
            retired_instrument: None,
            fresh_move_receiver: None,
            retimed_cursor: false,
            requires_clock_continuity: false,
            keeps_first_pass_loop_clock: true,
            keeps_unautomated_loop_clock: true,
        }
    }

    pub(super) fn reset(&mut self, fresh_move_receiver: Option<usize>, retimed_cursor: bool) {
        self.old_indices.fill(None);
        self.held_session_for_old.fill(false);
        self.reconciled_gates.fill(false);
        self.retired_instrument = None;
        self.fresh_move_receiver = fresh_move_receiver;
        self.retimed_cursor = retimed_cursor;
        self.requires_clock_continuity = false;
        self.keeps_first_pass_loop_clock = true;
        self.keeps_unautomated_loop_clock = true;
    }

    pub(super) fn carries_held_session_from(&self, old_index: usize) -> bool {
        self.held_session_for_old[old_index]
    }

    pub(super) fn has_held_session(&self) -> bool {
        self.held_session_for_old.contains(&true)
    }

    /// Check the effective route after all candidate route ownership is staged.
    /// With the same clock, origin, and complete MIDI source, the donor's gate
    /// identity and deadline remain valid at the candidate's first frame.
    pub(super) fn validate_held_session_sources(
        &self,
        previous: &SessionPlayback,
        candidate: &SessionPlayback,
    ) -> Result<(), SessionPlaybackError> {
        let old_midi = EffectiveSessionMidi::new(
            previous.revision.session(),
            previous.midi_admission.as_ref(),
        );
        let new_midi = EffectiveSessionMidi::new(
            candidate.revision.session(),
            candidate.midi_admission.as_ref(),
        );
        for (new_index, old_index) in self.old_indices.iter().copied().enumerate() {
            let Some(old_index) = old_index.filter(|&index| self.carries_held_session_from(index))
            else {
                continue;
            };
            let old =
                effective_midi_route(&previous.revision, &previous.route_state.routes, old_index)?;
            let new =
                effective_midi_route(&candidate.revision, &candidate.scratch.routes, new_index)?;
            let RouteOwner::Session { clip, .. } = old.owner else {
                return Err(INCOMPATIBLE_HANDOFF);
            };
            let held_owner = previous.foreign_arrangement.generators[old_index]
                .as_ref()
                .and_then(|generator| generator.committed.route);
            if old.id != new.id
                || held_owner != Some(old.owner)
                || old.owner != new.owner
                || old.current_incarnation != new.current_incarnation
                || old.current_first_frame != new.current_first_frame
                || !old_midi
                    .midi_clip_for_track(clip, old.id)
                    .zip(new_midi.midi_clip_for_track(clip, new.id))
                    .is_some_and(|(old, new)| {
                        old.source_content_matches(&new)
                            && old.instrument_retarget_compatible(&new)
                            && new.instrument_enabled()
                    })
            {
                return Err(INCOMPATIBLE_HANDOFF);
            }
        }
        Ok(())
    }
}

pub(super) const INCOMPATIBLE_HANDOFF: SessionPlaybackError =
    SessionPlaybackError::MutableInstrumentDiagnostic(
        "vst3 instrument graph change requires stopped playback and released notes",
    );

#[derive(Default)]
pub(super) struct ForeignArrangement {
    generators: Vec<Option<Generator>>,
    events: Vec<ForeignNote>,
    keyboard: Option<live_keys::Input>,
    hardware_batch: hardware::Batch,
    capture: Option<Box<crate::midi_capture::CaptureStorage>>,
    retired_instrument: Option<ForeignProcessorBinding>,
}

fn has_generator(track: &Track) -> bool {
    track.foreign_instrument.is_some()
}

fn direct_replacement_predecessor<'a>(
    track: TrackId,
    index: usize,
    tracks: &[Track],
    old_tracks: &'a [Track],
) -> Option<&'a Track> {
    let (next, old) = tracks.get(index).zip(
        old_tracks
            .iter()
            .find(|old| old.canonical_track_id() == Some(track)),
    )?;
    let source = old.source_id()?;
    ((old.instrument_slot_enabled() || old.foreign_instrument.is_some())
        && next.instrument_id.is_some()
        && (next.instrument_id != old.instrument_id || old.foreign_instrument.is_none())
        && old.midi_source_index.is_none()
        && next.midi_source_index.is_none()
        && next.source_id() == Some(source)
        && old.receives_source_audio()
        && next.receives_source_audio()
        && [old_tracks, tracks].into_iter().all(|members| {
            members
                .iter()
                .filter(|member| member.source_id() == Some(source))
                .take(2)
                .count()
                == 1
        }))
    .then_some(old)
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
                    if revision.source_routing().is_shared(index)
                        || track.midi_source_index.is_some()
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
            hardware_batch: hardware::Batch::default(),
            capture: None,
            retired_instrument: None,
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

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)] // Transport retiming and parameter continuation have distinct proofs.
    pub(super) fn plan_handoff(
        &mut self,
        old: &Self,
        revisions: [&PreparedRevision; 2],
        cut: FrameContext,
        fresh: Option<TrackId>,
        may_offer_device_cut: bool,
        hosted_cut: HeldInstrumentCut,
        held_removal: Option<TrackId>,
        hosted_move: Option<super::hosted_instrument_move::HostedTrackCut>,
        loops: [Option<hex_project::LoopRegion>; 2],
        tempo_cut: Option<(u64, u64)>,
        parameter_continuation: Option<&hex_lattice::ForeignConfigurationContinuation<'_>>,
    ) -> Result<Handoff, SessionPlaybackError> {
        let mut plan = Handoff::empty();
        self.plan_handoff_into(
            old,
            revisions,
            cut,
            fresh,
            may_offer_device_cut,
            hosted_cut,
            held_removal,
            hosted_move,
            loops,
            tempo_cut,
            parameter_continuation,
            &mut plan,
        )?;
        Ok(plan)
    }

    #[allow(clippy::too_many_arguments)] // Transport retiming and parameter continuation have distinct proofs.
    pub(super) fn plan_handoff_into(
        &mut self,
        old: &Self,
        revisions: [&PreparedRevision; 2],
        cut: FrameContext,
        fresh: Option<TrackId>,
        may_offer_device_cut: bool,
        hosted_cut: HeldInstrumentCut,
        held_removal: Option<TrackId>,
        hosted_move: Option<super::hosted_instrument_move::HostedTrackCut>,
        loops: [Option<hex_project::LoopRegion>; 2],
        tempo_cut: Option<(u64, u64)>,
        parameter_continuation: Option<&hex_lattice::ForeignConfigurationContinuation<'_>>,
        plan: &mut Handoff,
    ) -> Result<(), SessionPlaybackError> {
        let [revision, old_revision] = revisions;
        let tracks = revision.arrangement().tracks();
        let old_tracks = old_revision.arrangement().tracks();
        plan.reset(
            hosted_move.map(|movement| movement.destination),
            tempo_cut.is_some(),
        );
        let mut retained = [false; MAX_TRACKS];
        let mut held_edit_needs_cut = false;
        let mut displaced_index = hosted_move.map(|movement| {
            // The paired cut has already proved both bindings and faded the
            // old route. Its returned graph releases the old worker's gates.
            plan.retired_instrument = Some(movement.request.donor_binding);
            movement.source
        });
        for (index, candidate) in self.generators.iter_mut().enumerate() {
            let Some(candidate) = candidate else { continue };
            if hosted_move.is_some_and(|movement| movement.destination == index) {
                continue;
            }
            let matched = old.generators.iter().enumerate().find_map(|(index, old)| {
                let old = old.as_ref()?;
                (old.track == candidate.track && old.processor == candidate.processor)
                    .then_some((index, old))
            });
            let node = tracks
                .get(index)
                .and_then(|track| track.foreign_instrument.as_ref())
                .ok_or(INCOMPATIBLE_HANDOFF)?;
            if node.owner != crate::ProcessorChainOwner::Track(candidate.track.value()) {
                return Err(INCOMPATIBLE_HANDOFF);
            }
            let Some((old_index, donor)) = matched else {
                let replacement = (!held_edit_needs_cut
                    && displaced_index.is_none()
                    && fresh.is_none()
                    && tempo_cut.is_none()
                    && (may_offer_device_cut || hosted_cut == HeldInstrumentCut::Confirmed))
                    .then(|| {
                        direct_replacement_predecessor(candidate.track, index, tracks, old_tracks)
                    })
                    .flatten();
                if hosted_cut != HeldInstrumentCut::Unsupported
                    && replacement.is_some_and(|track| track.foreign_instrument.is_some())
                    && let Some(next_binding) = candidate.processor.binding()
                    && let Some((index, binding)) =
                        old.generators.iter().enumerate().find_map(|(index, old)| {
                            let old = old.as_ref()?;
                            let binding = old.processor.binding()?;
                            let ledger = &old.committed;
                            let route_ok = if ledger.has_held_notes() {
                                ledger.route == Some(RouteOwner::Arrangement)
                            } else {
                                matches!(
                                    ledger.route,
                                    Some(RouteOwner::Arrangement | RouteOwner::Silence) | None
                                )
                            };
                            (old.track == candidate.track
                                && next_binding.root == binding.root
                                && next_binding.instance != binding.instance
                                && route_ok
                                && !ledger.live.held()
                                && !ledger.hardware.held())
                            .then_some((index, binding))
                        })
                {
                    displaced_index = Some(index);
                    held_edit_needs_cut = cut.playing;
                    if hosted_cut == HeldInstrumentCut::Confirmed && !cut.playing {
                        plan.retired_instrument = Some(binding);
                    }
                    continue;
                }
                if cut.playing && (tempo_cut.is_some() || fresh != Some(candidate.track)) {
                    let insert_on_existing_empty_track = !held_edit_needs_cut
                        && displaced_index.is_none()
                        && fresh.is_none()
                        && tempo_cut.is_none()
                        && tracks.get(index).is_some_and(|next| {
                            next.midi_source_index.is_none()
                                && next.receives_source_audio()
                                && next.source_id().is_some_and(|source| {
                                    tracks
                                        .iter()
                                        .filter(|member| member.source_id() == Some(source))
                                        .take(2)
                                        .count()
                                        == 1
                                })
                                && old_tracks
                                    .iter()
                                    .find(|old| old.canonical_track_id() == Some(candidate.track))
                                    .is_some_and(|old| {
                                        old.instrument_id.is_none()
                                            && old.source_id().is_none()
                                            && old.midi_source_index.is_none()
                                    })
                        });
                    if !may_offer_device_cut
                        || (!insert_on_existing_empty_track
                            && !replacement.is_some_and(|track| {
                                track.instrument_enabled() && track.foreign_instrument.is_none()
                            }))
                    {
                        return Err(INCOMPATIBLE_HANDOFF);
                    }
                    // No generator or ledger transfers here. The audio owner
                    // can offer a cut and repeat the proof at its silent hold.
                    held_edit_needs_cut = true;
                }
                continue;
            };
            *plan
                .old_indices
                .get_mut(index)
                .ok_or(SessionPlaybackError::RevisionTrackMismatch)? = Some(old_index);
            *retained
                .get_mut(old_index)
                .ok_or(SessionPlaybackError::RevisionTrackMismatch)? = true;
            let ledger = &donor.committed;
            if ledger.loop_pass.is_some() && (cut.playing || ledger.has_any_held_notes()) {
                plan.requires_clock_continuity = true;
                let arrangement_or_silent = matches!(
                    ledger.route,
                    Some(RouteOwner::Arrangement | RouteOwner::Silence)
                );
                let unautomated =
                    !candidate.has_authored_automation && !donor.has_authored_automation;
                // An Arrangement (or silent) gate keeps its performance-frame
                // deadline at the same cursor. A future wrap releases it
                // through the normal renderer. Without an authored program, a
                // changed loop does not affect the worker's parameter-origin
                // budget.
                plan.keeps_unautomated_loop_clock &= arrangement_or_silent && unautomated;
                // These held gates are timed against the canonical first pass.
                // Keep their IDs and deadlines on the original worker. An
                // unautomated generator does not restrict automated generators
                // in the same project, and enabled loops already behind the
                // linear first-pass cursor cannot wrap before or after the cut.
                let inactive_linear_loop = loops
                    .into_iter()
                    .flatten()
                    .all(|region| !region.enabled() || cut.arrangement >= region.end());
                let active_first_pass_loop = loops
                    .into_iter()
                    .flatten()
                    .all(|region| !region.enabled() || cut.arrangement < region.end())
                    && crate::foreign_automation::QuantumProfile::keeps_instrument_epoch(
                        candidate.processor.quantum_frames(),
                        loops[0],
                        loops[1],
                    );
                plan.keeps_first_pass_loop_clock &= if unautomated {
                    arrangement_or_silent
                } else {
                    cut.loop_pass == 0
                        && cut.performance == cut.arrangement
                        && arrangement_or_silent
                        && !ledger.live.held()
                        && !ledger.hardware.held()
                        && candidate.has_authored_automation
                        && (inactive_linear_loop || active_first_pass_loop)
                };
            }
            if !ledger.cut
                && !node.bypassed
                && matches!(ledger.route, Some(RouteOwner::Session { .. }))
                && ledger.has_held_notes()
            {
                let proof = parameter_continuation.ok_or(INCOMPATIBLE_HANDOFF)?;
                if candidate.has_authored_automation || donor.has_authored_automation {
                    let next = tracks
                        .get(index)
                        .and_then(|track| track.foreign_instrument.as_ref());
                    let old = old_tracks
                        .get(old_index)
                        .and_then(|track| track.foreign_instrument.as_ref());
                    let (old, next) = old
                        .zip(next)
                        .filter(|(old, next)| proof.matches_instrument(old, next))
                        .ok_or(INCOMPATIBLE_HANDOFF)?;
                    let (old_program, next_program) = old
                        .automation
                        .foreign()
                        .zip(next.automation.foreign())
                        .ok_or(INCOMPATIBLE_HANDOFF)?;
                    if !ledger.authored_quantum.retains_open_programs(
                        ledger.quantum_offset,
                        next_program.borrow(),
                        old_program.borrow(),
                    ) {
                        return Err(INCOMPATIBLE_HANDOFF);
                    }
                }
                plan.held_session_for_old[old_index] = true;
            }
            if let Some((arrangement, pass)) = tempo_cut {
                let prepared_track = tracks
                    .get(index)
                    .ok_or(SessionPlaybackError::RevisionTrackMismatch)?;
                let next_program = prepared_track
                    .foreign_instrument
                    .as_ref()
                    .and_then(|node| node.automation.foreign())
                    .map(hex_lattice::foreign::PreparedForeignAutomation::borrow);
                let old_program = old_tracks
                    .get(old_index)
                    .and_then(|track| track.foreign_instrument.as_ref())
                    .and_then(|node| node.automation.foreign())
                    .map(hex_lattice::foreign::PreparedForeignAutomation::borrow);
                match (next_program, old_program) {
                    (Some(next), Some(old)) => {
                        ledger
                            .authored_quantum
                            .preflight(ledger.quantum_offset, next, old)?;
                    }
                    (None, None) => {}
                    _ => return Err(INCOMPATIBLE_HANDOFF),
                }
                let notes = &mut candidate.scratch.notes;
                notes.clear();
                notes.extend_from_slice(&ledger.notes);
                if !ledger.cut
                    && ledger.route == Some(RouteOwner::Arrangement)
                    && ledger.loop_pass == Some(pass)
                {
                    retime_held_gates(prepared_track, candidate.track, notes, &cut, arrangement)?;
                }
            } else if !ledger.cut
                && ledger.route == Some(RouteOwner::Arrangement)
                && ledger.loop_pass == Some(cut.loop_pass)
            {
                let track = tracks
                    .get(index)
                    .ok_or(SessionPlaybackError::RevisionTrackMismatch)?;
                let notes = &mut candidate.scratch.notes;
                notes.clear();
                notes.extend_from_slice(&ledger.notes);
                if reconcile_held_gates(track, donor.track, node.bypassed, notes, &cut)? {
                    *plan
                        .reconciled_gates
                        .get_mut(index)
                        .ok_or(SessionPlaybackError::RevisionTrackMismatch)? = true;
                }
            }
        }
        for (index, generator) in old.generators.iter().enumerate() {
            if let Some(generator) = generator
                && !retained.get(index).copied().unwrap_or(false)
                && displaced_index != Some(index)
                && generator.committed.loop_pass.is_some()
                && (cut.playing || generator.committed.has_any_held_notes())
            {
                let ledger = &generator.committed;
                let route_ok = if ledger.has_held_notes() {
                    ledger.route == Some(RouteOwner::Arrangement)
                } else {
                    matches!(
                        ledger.route,
                        Some(RouteOwner::Arrangement | RouteOwner::Silence) | None
                    )
                };
                if held_removal == Some(generator.track)
                    && displaced_index.is_none()
                    && !held_edit_needs_cut
                    && route_ok
                    && !ledger.live.held()
                    && !ledger.hardware.held()
                    && let Some(binding) = generator.processor.binding()
                {
                    match hosted_cut {
                        HeldInstrumentCut::Offer if cut.playing => {
                            held_edit_needs_cut = true;
                            continue;
                        }
                        HeldInstrumentCut::Confirmed if !cut.playing => {
                            plan.retired_instrument = Some(binding);
                            continue;
                        }
                        _ => {}
                    }
                }
                return Err(INCOMPATIBLE_HANDOFF);
            }
        }
        if held_edit_needs_cut {
            return Err(SessionPlaybackError::DeviceInsertNeedsConfirmation);
        }
        Ok(())
    }

    /// Commit only after the graph preflight. Both graphs keep their reserved
    /// buffers, and the host retains the exact worker on its existing binding.
    pub(super) fn inherit_handoff(&mut self, old: &mut Self, plan: &Handoff, keep_clock: bool) {
        old.retired_instrument = plan.retired_instrument;
        if let Some(receiver) = plan.fresh_move_receiver
            && let Some(generator) = self.generators.get_mut(receiver).and_then(Option::as_mut)
        {
            // This receiver enters an already running Arrangement. Its empty
            // ledger admits new onsets without chasing spans across the cut.
            generator.committed.route = Some(RouteOwner::Arrangement);
        }
        let same_keyboard = self
            .keyboard
            .as_ref()
            .zip(old.keyboard.as_ref())
            .is_some_and(|(next, previous)| {
                next.track == previous.track && Arc::ptr_eq(&next.root, &previous.root)
            });
        for (index, (candidate, old_index)) in self
            .generators
            .iter_mut()
            .zip(plan.old_indices.iter().copied())
            .enumerate()
        {
            if let Some((candidate, donor)) = candidate.as_mut().zip(
                old_index
                    .and_then(|index| old.generators.get_mut(index))
                    .and_then(Option::as_mut),
            ) {
                if keep_clock {
                    std::mem::swap(&mut candidate.committed, &mut donor.committed);
                    if plan.retimed_cursor {
                        std::mem::swap(
                            &mut candidate.committed.notes,
                            &mut candidate.scratch.notes,
                        );
                        candidate.committed.retimed_cursor = true;
                    } else if plan.reconciled_gates.get(index).copied().unwrap_or(false) {
                        std::mem::swap(
                            &mut candidate.committed.notes,
                            &mut candidate.scratch.notes,
                        );
                        candidate.committed.reconciled_gates = true;
                    }
                    if !same_keyboard {
                        candidate.committed.live.disconnect();
                        candidate.committed.hardware.disconnect();
                    }
                } else {
                    // Restart arrangement history while retaining worker note IDs.
                    candidate.committed.next_id = donor.committed.next_id;
                    candidate.committed.quantum_offset = donor.committed.quantum_offset;
                    candidate.committed.authored_quantum = donor.committed.authored_quantum;
                    // The retained worker still owns monitor notes even when the
                    // arrangement clock restarts. Preserve them to release safely.
                    candidate.committed.live = donor.committed.live;
                    if !same_keyboard {
                        candidate.committed.live.disconnect();
                    }
                    candidate
                        .committed
                        .hardware
                        .inherit_budget(&donor.committed.hardware);
                }
            }
        }
    }

    pub(super) fn retired_instrument(&self) -> Option<ForeignProcessorBinding> {
        self.retired_instrument
    }

    pub(super) fn begin(&mut self) {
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

    #[allow(clippy::too_many_arguments)] // Borrow the existing callback and its disjoint scratch.
    pub(super) fn render_frame(
        &mut self,
        index: usize,
        track: &Track,
        context: FrameContext,
        session: SessionRoute<'_>,
        output: &mut [Frame; 1],
        onsets: &mut MutableOnsetBuffer,
        offset: usize,
        routed_notes: &[ForeignNote],
        foreign: &mut dyn ForeignProcessors,
        clock: &dyn NativeInstrumentClock,
    ) -> Result<(), SessionPlaybackError> {
        let Some(runtime) = self.generators.get_mut(index).and_then(Option::as_mut) else {
            return Ok(());
        };
        let ledger = &mut runtime.scratch;
        let node = track
            .foreign_instrument
            .as_ref()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let Some(PreparedProcessorFactory::Foreign(prepared)) = node.definition else {
            return Err(SessionPlaybackError::DeviceRuntime);
        };
        let configuration = node
            .configuration
            .as_deref()
            .ok_or(SessionPlaybackError::DeviceRuntime)?;
        let keyboard = (!node.bypassed)
            .then(|| {
                self.keyboard
                    .as_ref()
                    .filter(|input| !input.detached && input.track == runtime.track)
            })
            .flatten();
        if !context.playing
            && ledger.loop_pass.is_none()
            && !ledger.has_any_held_notes()
            && routed_notes.is_empty()
            && keyboard.is_none_or(|input| input.root.is_cancelled())
        {
            return Ok(());
        }
        let events = &mut self.events;
        events.clear();
        let reconciled_gates = std::mem::take(&mut ledger.reconciled_gates);
        let authored_capacity = if ledger.cut || reconciled_gates {
            MAX_AUTHORED_EVENTS_AT_CUT
        } else {
            MAX_FOREIGN_NOTES
        };
        let mut emit = |gate: AuthoredGate| -> Result<(), MutableInstrumentRuntimeError> {
            if events.len() == authored_capacity {
                return Err(MutableInstrumentRuntimeError::OccurrenceCapacity);
            }
            let foreign_note = ForeignNote::try_from(gate)?;
            events.push(foreign_note);
            if gate.is_on() && !gate.expression().is_default() {
                let expr = gate.expression();
                let frame = foreign_note.frame;
                let channel = gate.channel();
                if expr.pitch_offset_cents != 0 {
                    if events.len() == authored_capacity {
                        return Err(MutableInstrumentRuntimeError::OccurrenceCapacity);
                    }
                    events.push(ForeignNote::pitch_bend(
                        frame,
                        channel,
                        note_pitch_bend(expr.pitch_offset_cents),
                        foreign_note.note_id,
                        false,
                    ));
                }
                if expr.timbre != 0 {
                    if events.len() == authored_capacity {
                        return Err(MutableInstrumentRuntimeError::OccurrenceCapacity);
                    }
                    events.push(ForeignNote::control_change(
                        frame,
                        channel,
                        74,
                        expr.timbre,
                        foreign_note.note_id,
                        false,
                    ));
                }
                if expr.pressure != 0 {
                    if events.len() == authored_capacity {
                        return Err(MutableInstrumentRuntimeError::OccurrenceCapacity);
                    }
                    events.push(ForeignNote {
                        frame,
                        channel,
                        pitch: gate.pitch(),
                        value: expr.pressure,
                        kind: hex_lattice::foreign::ForeignNoteKind::PolyPressure,
                        note_id: foreign_note.note_id,
                        is_live: false,
                    });
                }
            }
            Ok(())
        };
        let route_changed = ledger.route.is_some_and(|old| old != session.route.owner);
        // A fresh generator can first appear at a running Arrangement cursor.
        // Chase its current span without changing any retained generator's gate.
        let first_route = ledger.route.is_none();
        // A same-clock audio restart can keep this ledger. Only chase an
        // interactive start if this generator also cut its authored gates.
        let chase = context.chase && ledger.cut;
        let wrapped = session.route.owner == RouteOwner::Arrangement
            && !route_changed
            && !ledger.cut
            && ledger
                .loop_pass
                .is_some_and(|pass| pass != context.loop_pass);
        let retimed_cursor = std::mem::take(&mut ledger.retimed_cursor);
        if ledger.cut || wrapped || route_changed || node.bypassed {
            for occurrence in ledger.notes.drain(..).filter(|note| !note.note_off_sent) {
                emit(AuthoredGate::release_now(occurrence))
                    .map_err(|error| error.render_error())?;
            }
            ledger.cut = false;
        }
        if context.playing && !node.bypassed {
            let id = track
                .canonical_track_id()
                .ok_or(SessionPlaybackError::RevisionTrackMismatch)?;
            onsets.clear();
            let source_start = match session.route.owner {
                RouteOwner::Arrangement => context.arrangement,
                _ => context.performance,
            };
            let end = source_start
                .checked_add(1)
                .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
            match session.route.owner {
                RouteOwner::Arrangement => {
                    let mut overflow = false;
                    track
                        .for_each_mutable_midi_span(context.arrangement, end, |span| {
                            if !span.admitted_at_interactive_start(context.interactive_onset_floor)
                            {
                                return;
                            }
                            if span.start < context.arrangement
                                && !(chase || wrapped || first_route)
                            {
                                return;
                            }
                            let key = MutableOccurrenceKey::new(
                                id,
                                span.clip,
                                span.note,
                                span.iteration,
                                context.loop_pass,
                            );
                            // A faster tempo can round a held occurrence's
                            // start to the new cursor. It already has a gate.
                            if retimed_cursor
                                && ledger
                                    .notes
                                    .iter()
                                    .any(|note| !note.note_off_sent && note.signature.key() == key)
                            {
                                return;
                            }
                            overflow |= onsets
                                .push(MutableNoteOnset {
                                    key,
                                    onset_beat: span.onset_beat,
                                    gate_end_beat: span.gate_end_beat,
                                    source_start: span.start.max(context.arrangement),
                                    source_gate_end: span.gate_end,
                                    pitch: span.pitch,
                                    channel: span.channel,
                                    velocity: span.velocity,
                                    expression: span.expression,
                                    contributor_fade_in: false,
                                })
                                .is_err();
                        })
                        .map_err(|_| SessionPlaybackError::MutableInstrumentEvents)?;
                    if overflow {
                        return Err(SessionPlaybackError::MutableInstrumentEvents);
                    }
                }
                RouteOwner::Session { .. } => super::render::collect_console_midi_onsets(
                    &session.midi,
                    session.route,
                    session.timing,
                    source_start,
                    end,
                    session.spans,
                    onsets,
                )?,
                RouteOwner::SessionAudio { .. } | RouteOwner::Silence => {}
            }
            stage_authored_gates(
                &mut ledger.notes,
                &mut ledger.next_id,
                onsets,
                AuthoredGateContext {
                    track: Some(id),
                    performance_start: context.performance,
                    source_start,
                    width: 1,
                    source_age: None,
                    contributor_fade_rate: None,
                    tail_frames: 0,
                    max_active: MAX_FOREIGN_NOTES,
                    steals_releasing: true,
                    live: 0,
                    suppressions: &[],
                },
                emit,
            )
            .map_err(|error| error.render_error())?;
            if session.route.owner == RouteOwner::Arrangement {
                for expr in track.expression_events_in_range(context.arrangement, end) {
                    if events.len() == authored_capacity {
                        return Err(
                            MutableInstrumentRuntimeError::OccurrenceCapacity.render_error()
                        );
                    }
                    let note = match expr.kind {
                        crate::midi_compile::CompiledExpressionKind::ControlChange {
                            cc,
                            value,
                        } => ForeignNote::control_change(0, expr.channel, cc, value, None, false),
                        crate::midi_compile::CompiledExpressionKind::PitchBend { value } => {
                            ForeignNote::pitch_bend(0, expr.channel, value, None, false)
                        }
                    };
                    events.push(note);
                }
            }
        }
        // One physical callback spans at most one quantum boundary. Preserve
        // headroom for this snapshot even when the authored slice is full.
        if ledger.quantum_offset == 0 && (keyboard.is_some() || ledger.live.held()) {
            let capture = keyboard
                .and(self.capture.as_deref_mut())
                .filter(|capture| capture.is_active())
                .map(|capture| (capture, context.performance));
            ledger
                .live
                .stage(keyboard, &mut ledger.next_id, events, capture)
                .map_err(|error| error.render_error())?;
        }
        ledger.live.advance_audition();
        if (self.hardware_batch.has_events() && keyboard.is_some()) || ledger.hardware.held() {
            let capture = keyboard
                .and(self.capture.as_deref_mut())
                .filter(|capture| capture.is_active())
                .map(|capture| (capture, context.performance));
            ledger
                .hardware
                .stage(
                    keyboard,
                    &mut self.hardware_batch,
                    &mut ledger.next_id,
                    events,
                    capture,
                )
                .map_err(|error| error.render_error())?;
        }
        for &routed in routed_notes {
            if node.bypassed && !matches!(routed.kind, hex_lattice::foreign::ForeignNoteKind::Off) {
                continue;
            }
            if events.len() >= events.capacity() {
                return Err(SessionPlaybackError::ProcessorMidiRouting(
                    crate::processor_midi_routing::ProcessorMidiRoutingError::OutputBufferOverflow,
                ));
            }
            events.push(ForeignNote { frame: 0, ..routed });
        }
        let automation = node.automation.foreign().map(|automation| {
            let mut view = automation.borrow();
            view.authored_clock_epoch = clock.authored_clock_epoch_at_offset(0);
            view
        });
        ledger
            .authored_quantum
            .observe(ledger.quantum_offset, context.playing, automation)?;
        ledger.quantum_offset += 1;
        if ledger.quantum_offset == prepared.quantum_frames() {
            ledger.quantum_offset = 0;
            ledger.hardware.reset_budget();
        }
        ledger.loop_pass = Some(context.loop_pass);
        ledger.route = Some(session.route.owner);
        let node = ForeignProcessorNode {
            owner: node.owner,
            device_id: node.device_id,
            device_type: node.device_type,
            sample_rate: node.sample_rate,
            configuration,
            prepared,
            automation,
            bypassed: node.bypassed,
            // The compensated generator merge owns the instrument output gain.
            input_gain: 1.0,
            output_gain: 1.0,
        };
        output.fill([0.0; 2]);
        foreign
            .process_segment_with_notes(node, offset, output, &[], events, Some(clock))
            .map_err(|_| SessionPlaybackError::DeviceRuntime)
    }
}

pub(super) struct SessionRoute<'a> {
    pub(super) route: TrackRoute,
    pub(super) midi: EffectiveSessionMidi<'a>,
    pub(super) timing: &'a dyn MidiTiming,
    pub(super) spans: &'a mut MidiSpanBuffer,
}

/// Reconcile still-held Arrangement gates against the candidate track at `cut`.
///
/// Exact matches stay untouched; same-occurrence gate-end edits adopt their
/// updated deadline; and vanished, muted, or pitch/channel/velocity-changed
/// held notes cut to `cut.performance` so the first candidate frame emits
/// their exact matching `NoteOff` (`note_id`, pitch, channel) at offset 0.
fn reconcile_held_gates(
    track: &Track,
    track_id: TrackId,
    bypassed: bool,
    notes: &mut [MutableOccurrence],
    cut: &FrameContext,
) -> Result<bool, SessionPlaybackError> {
    let mut unmatched = [false; MAX_FOREIGN_NOTES];
    for (flag, note) in unmatched.iter_mut().zip(notes.iter()) {
        *flag = !note.note_off_sent && note.gate_end_frame > cut.performance;
    }
    if !unmatched.contains(&true) {
        return Ok(false);
    }
    let mut changed = false;
    if !bypassed {
        let end = cut
            .arrangement
            .checked_add(1)
            .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
        let mut overflow = false;
        track
            .for_each_mutable_midi_span(cut.arrangement, end, |span| {
                let signature = arrangement_signature(track_id, cut.loop_pass, span);
                let Some(deadline) = span
                    .gate_end
                    .checked_sub(cut.arrangement)
                    .and_then(|remaining| cut.performance.checked_add(remaining))
                else {
                    overflow = true;
                    return;
                };
                let (new_onset, _, new_pitch, new_channel, new_velocity) = signature.details();
                for (flag, note) in unmatched.iter_mut().zip(notes.iter_mut()) {
                    if !*flag {
                        continue;
                    }
                    if note.signature == signature && note.gate_end_frame == deadline {
                        *flag = false;
                        continue;
                    }
                    let (old_onset, _, old_pitch, old_channel, old_velocity) =
                        note.signature.details();
                    if note.signature.key() == signature.key()
                        && (old_onset, old_pitch, old_channel, old_velocity)
                            == (new_onset, new_pitch, new_channel, new_velocity)
                    {
                        note.signature = signature;
                        note.gate_end_frame = deadline;
                        // Foreign authored gates have no engine release tail.
                        note.quiet_deadline_frame = deadline;
                        changed = true;
                        *flag = false;
                    }
                }
            })
            .map_err(|_| SessionPlaybackError::MutableInstrumentEvents)?;
        if overflow {
            return Err(SessionPlaybackError::ArithmeticOverflow);
        }
    }
    for (flag, note) in unmatched.into_iter().zip(notes.iter_mut()) {
        if flag {
            note.gate_end_frame = cut.performance;
            note.quiet_deadline_frame = cut.performance;
            changed = true;
        }
    }
    Ok(changed)
}

fn arrangement_signature(
    track: TrackId,
    loop_pass: u64,
    span: &crate::midi_compile::CompiledNoteSpan,
) -> MutableOccurrenceSignature {
    MutableOccurrenceSignature::from_parts(
        MutableOccurrenceKey::new(track, span.clip, span.note, span.iteration, loop_pass),
        span.onset_beat,
        span.gate_end_beat,
        span.pitch,
        span.channel,
        span.velocity,
    )
}

fn retime_held_gates(
    track: &Track,
    track_id: TrackId,
    notes: &mut [MutableOccurrence],
    cut: &FrameContext,
    arrangement: u64,
) -> Result<(), SessionPlaybackError> {
    let mut unmatched = [false; MAX_FOREIGN_NOTES];
    for (flag, note) in unmatched.iter_mut().zip(notes.iter()) {
        *flag = !note.note_off_sent && note.gate_end_frame >= cut.performance;
    }
    if !unmatched.contains(&true) {
        return Ok(());
    }
    let end = arrangement
        .checked_add(1)
        .ok_or(SessionPlaybackError::ArithmeticOverflow)?;
    // Include the preceding frame so a note ending exactly at the new
    // cursor can send its original NoteOff at the first candidate sample.
    track
        .for_each_mutable_midi_span(arrangement.saturating_sub(1), end, |span| {
            let signature = arrangement_signature(track_id, cut.loop_pass, span);
            if let Some(deadline) = span
                .gate_end
                .checked_sub(arrangement)
                .and_then(|remaining| cut.performance.checked_add(remaining))
            {
                for (flag, note) in unmatched.iter_mut().zip(notes.iter_mut()) {
                    if *flag && note.signature == signature {
                        note.gate_end_frame = deadline;
                        // Foreign authored gates have no engine release tail.
                        note.quiet_deadline_frame = deadline;
                        *flag = false;
                    }
                }
            }
        })
        .map_err(|_| SessionPlaybackError::MutableInstrumentEvents)?;
    if unmatched
        .iter()
        .zip(notes)
        .any(|(unmatched, note)| *unmatched && note.gate_end_frame > cut.performance)
    {
        return Err(INCOMPATIBLE_HANDOFF);
    }
    Ok(())
}

pub(super) struct FrameContext {
    pub(super) performance: u64,
    pub(super) arrangement: u64,
    pub(super) loop_pass: u64,
    pub(super) playing: bool,
    pub(super) chase: bool,
    pub(super) interactive_onset_floor: Option<crate::midi_compile::InteractiveOnsetFloor>,
}
