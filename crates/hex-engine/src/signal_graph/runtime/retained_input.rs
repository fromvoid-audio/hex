//! Pass-local delay for a retiring track processor. Only timing and PCM
//! differ between the live and normal graphs. Scratch and routing are shared.
use super::*;
use crate::{
    AudioRootStorageLedger, AudioStorageError,
    audio_storage::{Location, Owner},
    owned_shared::{OwnedShared, SharedDeclaration},
};

#[derive(Debug)]
pub(super) struct RetainedInput {
    track: usize,
    edge: usize,
    active: bool,
    primed: bool,
    graph: Arc<SignalGraph>,
    delay_graph: Arc<SignalGraph>,
    delays: CompensationRuntime,
    declaration: SharedDeclaration,
    handle: u64,
}

impl RetainedInput {
    pub(super) fn storage_bytes(&self) -> Option<usize> {
        size_of::<Self>()
            .checked_add(self.graph.table_bytes()?)?
            .checked_add(self.delays.storage_bytes())
    }

    pub(super) fn visit_storage<'a>(
        &'a self,
        original: &'a Arc<SignalGraph>,
        held: &'a Arc<SignalGraph>,
        ledger: &mut AudioRootStorageLedger<'a>,
    ) -> Result<(), AudioStorageError> {
        if !self.active
            || !Arc::ptr_eq(original, &self.graph)
            || !Arc::ptr_eq(original, &self.delay_graph)
        {
            return Err(AudioStorageError::SourceMismatch);
        }
        let owner = Owner::exclusive(self);
        ledger.bytes(
            owner,
            Location("retained-track-input", 0),
            size_of::<Self>(),
        )?;
        ledger.existing_shared(&self.graph, owner, Location("original-track-graph", 0))?;
        ledger.existing_shared(
            &self.delay_graph,
            owner,
            Location("original-track-delays", 0),
        )?;
        self.delays.visit_owned_candidate_storage(ledger)?;
        ledger.shared(
            held,
            self.declaration.parts(held),
            Owner::exclusive(held),
            self.handle,
            None,
        )?;
        ledger.bytes(
            Owner::exclusive(held),
            Location("signal-graph-nested", 0),
            held.nested_bytes().ok_or(AudioStorageError::Overflow)?,
        )
    }
}

impl SignalRuntime {
    pub(crate) fn retain_input_on_control(
        &mut self,
        track: TrackId,
        frames: u32,
    ) -> Result<(), Invalid> {
        if self.retained_input.is_some()
            || !Arc::ptr_eq(&self.graph, &self.delay_graph)
            || !self.delays.is_closed()
            || self.delays.latest_stamp().is_some()
        {
            return Err(Invalid("track delay needs a fresh compensation runtime"));
        }
        let track = self
            .graph
            .track_index(track)
            .ok_or(Invalid("unknown track delay target"))?;
        let row = &self.graph.tracks[track];
        if row.printed_merge.is_some() {
            return Err(Invalid("track delay cannot cross a printed branch"));
        }
        let (plan, edge) = self
            .graph
            .plan
            .with_serial_input_delay(row.fader, frames, CompensationLimits::default())
            .map_err(error)?;
        let (graph, declaration) =
            OwnedShared::new_owned(self.graph.with_plan(plan)).into_paired_parts_on_control();
        let budget = MAX_COMPENSATION_BYTES
            .checked_sub(
                self.storage_bytes()
                    .ok_or(Invalid("track delay storage overflow"))?,
            )
            .and_then(|n| n.checked_sub(size_of::<RetainedInput>()))
            .and_then(|n| n.checked_sub(graph.table_bytes()?))
            .ok_or(Invalid(
                "retained track delay exceeds the compensation budget",
            ))?;
        let delays = CompensationRuntime::new(
            graph.plan.try_clone().map_err(error)?,
            CompensationLimits {
                max_storage_bytes: budget,
                ..CompensationLimits::default()
            },
        )
        .map_err(error)?;
        let handle = crate::audio_only_inputs::handle()
            .map_err(|_| Invalid("track delay storage handle unavailable"))?;
        self.retained_input = Some(Box::new(RetainedInput {
            track,
            edge,
            active: true,
            primed: false,
            declaration,
            handle,
            graph: std::mem::replace(&mut self.graph, Arc::clone(&graph)),
            delay_graph: std::mem::replace(&mut self.delay_graph, graph),
            delays: std::mem::replace(&mut self.delays, delays),
        }));
        Ok(())
    }

    // Keep the superseded allocation with this owner until control retires
    // it. Stop can run on the audio thread, including repeated Stop commands.
    pub(crate) fn release_retained_input(&mut self) {
        if let Some(held) = self
            .retained_input
            .as_deref_mut()
            .filter(|held| held.active)
        {
            std::mem::swap(&mut self.graph, &mut held.graph);
            std::mem::swap(&mut self.delay_graph, &mut held.delay_graph);
            std::mem::swap(&mut self.delays, &mut held.delays);
            held.active = false;
        }
    }

    pub(crate) fn prime_retained_input(
        &mut self,
        id: TrackId,
        first: &[Frame],
        last: &[Frame],
    ) -> Result<(), Invalid> {
        let held = self
            .retained_input
            .as_deref_mut()
            .filter(|held| held.active && self.graph.tracks[held.track].id == Some(id))
            .ok_or(Invalid("track delay target changed"))?;
        self.delays
            .prime_edge_history(held.edge, first, last)
            .map_err(error)?;
        held.primed = true;
        Ok(())
    }

    pub(super) fn retained_fader_cut(&self, old: &Self, preview: bool) -> Option<RetainedFaderCut> {
        let held = self.retained_input.as_deref()?;
        if !held.active
            || (!preview && !held.primed)
            || old.retained_graph().is_some()
            || !Arc::ptr_eq(&self.graph, &self.delay_graph)
            || !Arc::ptr_eq(&old.graph, &old.delay_graph)
        {
            return None;
        }
        let (new, old) = (&self.graph, &old.graph);
        let row = &new.tracks[held.track];
        let before = old.tracks.get(held.track)?;
        let (&removed, prefix) = before.devices.split_last()?;
        let edge = new.plan.edges()[held.edge];
        if row.id != before.id
            || before.printed_merge.is_some()
            || edge.to_index != row.fader
            || edge.delay_frames != old.plan.nodes()[removed].latency_frames
            || !row
                .devices
                .iter()
                .map(|&i| new.typed[i])
                .eq(prefix.iter().map(|&i| old.typed[i]))
            || !new
                .typed
                .iter()
                .eq(old.typed[..removed].iter().chain(&old.typed[removed + 1..]))
        {
            return None;
        }
        // The retiring stage must have been directly between the new
        // endpoints. A pre-instrument processor cannot supply these samples.
        let connected = |from, to| {
            old.plan.edges().iter().any(|e| {
                old.typed[e.from_index] == from
                    && old.typed[e.to_index] == to
                    && e.delay_frames == 0
            })
        };
        (connected(new.typed[edge.from_index], old.typed[removed])
            && connected(old.typed[removed], new.typed[edge.to_index]))
        .then_some(RetainedFaderCut {
            edge: held.edge,
            removed,
        })
    }

    #[inline]
    pub(crate) fn retained_fader_edge(&self, track: usize) -> Option<usize> {
        self.retained_input
            .as_deref()
            .filter(|held| held.active && held.track == track)
            .map(|held| held.edge)
    }

    #[inline]
    pub(crate) fn delay_fader_input(
        &mut self,
        track: usize,
        audio: &mut [Frame],
    ) -> Result<(), Invalid> {
        if let Some(edge) = self.retained_fader_edge(track) {
            self.delays
                .process_edge_in_place(edge, audio)
                .map_err(error)?;
        }
        Ok(())
    }

    pub(crate) fn retained_track_input(&self) -> Option<(TrackId, u32)> {
        let held = self.retained_input.as_deref().filter(|held| held.active)?;
        Some((
            self.graph.tracks[held.track].id?,
            self.graph.plan.edges()[held.edge].delay_frames,
        ))
    }

    pub(crate) fn retained_graph(&self) -> Option<&SignalGraph> {
        self.retained_input
            .as_deref()
            .filter(|held| held.active)
            .map(|_| self.graph.as_ref())
    }
}
