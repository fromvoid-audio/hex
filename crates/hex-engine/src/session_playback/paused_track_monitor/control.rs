//! Control-side admission, rendering, draining, and monitor-chain construction for `PausedTrackMonitor`.

use super::*;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Cursor {
    performance: u64,
    arrangement: u64,
    loop_pass: u64,
    routes: u64,
    capture_epoch: u64,
}

impl Cursor {
    pub(super) fn of(playback: &SessionPlayback) -> Self {
        Self {
            performance: playback.clocks.performance_frame,
            arrangement: playback.clocks.arrangement_frame,
            loop_pass: playback.clocks.arrangement_loop_pass,
            routes: playback.route_state.generation,
            capture_epoch: playback.capture_gain.capture_epoch,
        }
    }
}

impl PausedTrackMonitor {
    /// Create fresh built-in processor and delay history under the supplied
    /// runtime DATA reservation. No copy of an Arrangement runtime is taken.
    /// The revision and its assets are shared. A monitor with foreign or
    /// separately owned source processors requires its own admission path.
    pub fn prepare_on_control(
        revision: Arc<PreparedRevision>,
        track: TrackId,
        max_runtime_bytes: usize,
    ) -> Result<Self, SessionPlaybackError> {
        Self::prepare(revision, track, None, &[], max_runtime_bytes)
    }

    /// Check the ordinary resident graph's eligibility and quote the
    /// independent monitor runtime before construction. The caller also
    /// accounts for the shared prepared data through control-side retirement.
    pub fn resident_runtime_allowance_on_control(
        revision: &PreparedRevision,
        resources: &PreparedDeviceResources,
        track: TrackId,
    ) -> Result<usize, SessionPlaybackError> {
        Self::runtime_allowance(revision, track, Some(resources), &[])
    }

    /// Prepare a monitor for the exact scoped resident revision. The compiler's
    /// resource set is borrowed only during construction. The monitor acquires
    /// no resource leases and uses no foreign or mutable instrument endpoints.
    pub fn prepare_resident_on_control(
        revision: Arc<PreparedRevision>,
        resources: &PreparedDeviceResources,
        track: TrackId,
        max_runtime_bytes: usize,
    ) -> Result<Self, SessionPlaybackError> {
        Self::prepare(revision, track, Some(resources), &[], max_runtime_bytes)
    }

    /// Admit the exact PCM leaves and the private runtime allowance before
    /// constructing the monitor. The caller supplies the ordinary immutable
    /// graph metadata allowance and checks its whole resource union in
    /// `admit`. Keep the returned hold in that union until its monitor releases.
    pub fn prepare_admitted_resident_on_control<E>(
        revision: Arc<PreparedRevision>,
        resources: &PreparedDeviceResources,
        track: TrackId,
        prepared_metadata_bytes: usize,
        admit: impl FnOnce(DeviceResourceAdmission<'_>) -> Result<(), E>,
    ) -> Result<(Self, PausedMonitorStorageHold), PausedMonitorAdmissionError<E>> {
        Self::prepare_admitted(
            revision,
            Some(resources),
            track,
            &[],
            prepared_metadata_bytes,
            admit,
        )
    }

    /// Borrow the exact authored Track, Return and Main foreign effect recipes.
    /// These definitions share immutable configuration only, and supply no
    /// authority to reuse a live worker or open a new one.
    pub fn foreign_effect_nodes_on_control(
        revision: &PreparedRevision,
    ) -> impl Iterator<Item = &PreparedRuntimeInstance> {
        let arrangement = revision.arrangement();
        arrangement
            .tracks()
            .iter()
            .flat_map(|track| track.device_chain.iter())
            .chain(
                arrangement
                    .return_buses()
                    .iter()
                    .flat_map(|bus| bus.device_chain.iter()),
            )
            .chain(arrangement.main_device_chain.iter())
            .filter(|entry| matches!(entry.definition, Some(PreparedProcessorFactory::Foreign(_))))
    }

    /// Prepare and charge a private monitor for the exact resident source.
    /// The overlay changes only its runtime bindings. It must cover every
    /// foreign effect in the graph. Instruments and source-bound automation
    /// require their own admission contract. This hold charges engine state;
    /// native source/worker admission and retirement remain with the host.
    pub fn prepare_admitted_with_foreign_effects_on_control<E>(
        revision: Arc<PreparedRevision>,
        resources: Option<&PreparedDeviceResources>,
        track: TrackId,
        bindings: &[PausedMonitorForeignBinding],
        prepared_metadata_bytes: usize,
        admit: impl FnOnce(DeviceResourceAdmission<'_>) -> Result<(), E>,
    ) -> Result<(Self, PausedMonitorStorageHold), PausedMonitorAdmissionError<E>> {
        if bindings.is_empty() {
            return Err(PausedMonitorAdmissionError::Preparation(
                SessionPlaybackError::InvalidCommand,
            ));
        }
        Self::prepare_admitted(
            revision,
            resources,
            track,
            bindings,
            prepared_metadata_bytes,
            admit,
        )
    }

    fn prepare_admitted<E>(
        revision: Arc<PreparedRevision>,
        resources: Option<&PreparedDeviceResources>,
        track: TrackId,
        bindings: &[PausedMonitorForeignBinding],
        prepared_metadata_bytes: usize,
        admit: impl FnOnce(DeviceResourceAdmission<'_>) -> Result<(), E>,
    ) -> Result<(Self, PausedMonitorStorageHold), PausedMonitorAdmissionError<E>> {
        use PausedMonitorAdmissionError::{Admission, Preparation};

        let runtime =
            Self::runtime_allowance(&revision, track, resources, bindings).map_err(Preparation)?;
        let hold = PausedMonitorStorageHold::new(&revision, runtime, prepared_metadata_bytes)
            .map_err(Preparation)?;
        admit(DeviceResourceAdmission::default().with_paused_monitor(&hold)).map_err(Admission)?;
        let mut monitor = Self::construct_pcm(revision, resources, track, bindings, runtime)
            .map_err(Preparation)?;
        monitor._admission_lifetime = Some(Arc::clone(&hold.lifetime));
        Ok((monitor, hold))
    }

    pub(super) fn runtime_allowance(
        revision: &PreparedRevision,
        track: TrackId,
        resources: Option<&PreparedDeviceResources>,
        bindings: &[PausedMonitorForeignBinding],
    ) -> Result<usize, SessionPlaybackError> {
        let tracks = revision.arrangement().tracks();
        if !tracks
            .iter()
            .any(|row| row.canonical_track_id() == Some(track))
            || revision.session().has_mutable_instruments()
            || tracks.iter().any(crate::Track::has_mutable_instrument)
            || tracks.iter().any(|row| row.foreign_instrument.is_some())
            || !revision.arrangement().source_effects.is_empty()
            || !Self::accepts_effect_graph(revision, resources, bindings)
        {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        arrangement_runtime_storage_preflight_bytes(revision)
            .and_then(|bytes| bytes.checked_add(size_of::<Self>()))
            .filter(|bytes| *bytes <= MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES)
            .ok_or(SessionPlaybackError::Allocation)
    }

    pub(super) fn accepts_effect_graph(
        revision: &PreparedRevision,
        resources: Option<&PreparedDeviceResources>,
        bindings: &[PausedMonitorForeignBinding],
    ) -> bool {
        revision.resource_scope.is_none()
            && revision.device_resource_scope == resources.map(PreparedDeviceResources::id)
            && revision.scalar_automation.is_none()
            && revision.foreign_automation.is_empty()
            && Self::validate_foreign_bindings(revision, bindings)
    }

    fn prepare(
        revision: Arc<PreparedRevision>,
        track: TrackId,
        resources: Option<&PreparedDeviceResources>,
        bindings: &[PausedMonitorForeignBinding],
        max_runtime_bytes: usize,
    ) -> Result<Self, SessionPlaybackError> {
        let limit = max_runtime_bytes.min(MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES);
        let allowance = Self::runtime_allowance(&revision, track, resources, bindings)?;
        if allowance > limit {
            return Err(SessionPlaybackError::Allocation);
        }
        Self::construct_pcm(revision, resources, track, bindings, limit)
    }

    fn construct_pcm(
        revision: Arc<PreparedRevision>,
        resources: Option<&PreparedDeviceResources>,
        track: TrackId,
        bindings: &[PausedMonitorForeignBinding],
        limit: usize,
    ) -> Result<Self, SessionPlaybackError> {
        let mut monitor = Self::construct(revision, resources, track, bindings, limit)?;
        monitor.playback.handoff_policy.stopped_input = Some(StoppedInputHistory {
            track,
            rendered: false,
        });
        Ok(monitor)
    }

    pub(super) fn construct(
        revision: Arc<PreparedRevision>,
        resources: Option<&PreparedDeviceResources>,
        track: TrackId,
        bindings: &[PausedMonitorForeignBinding],
        limit: usize,
    ) -> Result<Self, SessionPlaybackError> {
        let playback = match (resources, bindings.is_empty()) {
            (Some(resources), true) => {
                SessionPlayback::new_with_device_resources(revision, resources)?
            }
            (None, true) => SessionPlayback::new(revision)?,
            _ => SessionPlayback::new_with_render_policy_and_source_effects(
                revision,
                super::super::RenderConstruction::Interactive,
                resources,
                None,
                None,
                bindings,
            )?,
        };
        Self::from_runtime(playback, track, limit)
    }

    pub(super) fn from_runtime(
        playback: SessionPlayback,
        track: TrackId,
        limit: usize,
    ) -> Result<Self, SessionPlaybackError> {
        if playback
            .accounted_runtime_storage_bytes()
            .and_then(|bytes| bytes.checked_add(size_of::<Self>()))
            .is_none_or(|bytes| bytes > limit)
        {
            return Err(SessionPlaybackError::Allocation);
        }
        Ok(Self {
            playback: Box::new(playback),
            track,
            cursor: None,
            release_remaining: None,
            handoff_release: false,
            _admission_lifetime: None,
        })
    }

    fn validate_foreign_bindings(
        revision: &PreparedRevision,
        bindings: &[PausedMonitorForeignBinding],
    ) -> bool {
        if bindings
            .windows(2)
            .any(|pair| pair[0].original >= pair[1].original)
        {
            return false;
        }
        let mut count = 0;
        for node in Self::foreign_effect_nodes_on_control(revision) {
            let Some(PreparedProcessorFactory::Foreign(prepared)) = node.definition else {
                return false;
            };
            let Some(original) = prepared.binding() else {
                return false;
            };
            let Some(replacement) = replacement_binding(bindings, original) else {
                return false;
            };
            let Some(new) = replacement.binding() else {
                return false;
            };
            if original.root != new.root
                || original.instance != node.device_id
                || original.instance != new.instance
                || original.epoch == new.epoch
                || prepared.is_instrument_profile()
                || prepared.with_binding(new) != Ok(replacement)
                || node.automation.foreign().is_some()
                || node.modulation.is_some()
            {
                return false;
            }
            count += 1;
        }
        count == bindings.len()
    }

    /// Render at most one 256-frame input quantum. Even identical prepared
    /// content cannot replace this owner's revision. Refusal is silent and
    /// leaves the Arrangement and the monitor's committed history intact.
    /// The first successful block binds the paused cursor. The host must
    /// retire the owner on Stop and same-position seeks too, since those can
    /// leave the observed coordinates identical.
    pub fn render(
        &mut self,
        arrangement: &SessionPlayback,
        input: &[Frame],
        output: &mut [Frame],
    ) -> Result<(), SessionPlaybackError> {
        self.render_with_foreign(arrangement, input, output, None, &mut RefuseForeign)
    }

    pub(crate) fn render_with_foreign(
        &mut self,
        arrangement: &SessionPlayback,
        input: &[Frame],
        output: &mut [Frame],
        project: Option<&mut super::super::capture::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn ForeignProcessors,
    ) -> Result<(), SessionPlaybackError> {
        let cursor = self.validate_cursor(arrangement, output)?;
        if self.handoff_release
            || self.release_remaining.is_some()
            || output.len() > 256
            || input.len() != output.len()
            || input.iter().flatten().any(|value| !value.is_finite())
        {
            output.fill([0.0; 2]);
            return Err(SessionPlaybackError::InvalidCommand);
        }
        self.render_input(cursor, input, output, project, foreign)
    }

    /// Feed silence through the same paused route. The rendered block is valid
    /// even when `false` reports that no further drain is needed. Only this
    /// private runtime advances. The existing bounded effect horizon also
    /// retires processors with indefinite or conservatively reported tails.
    #[cfg(test)]
    pub(crate) fn drain(
        &mut self,
        arrangement: &SessionPlayback,
        output: &mut [Frame],
    ) -> Result<bool, SessionPlaybackError> {
        self.drain_with_foreign(arrangement, output, None, &mut RefuseForeign)
    }

    pub(crate) fn drain_with_foreign(
        &mut self,
        arrangement: &SessionPlayback,
        output: &mut [Frame],
        project: Option<&mut super::super::capture::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn ForeignProcessors,
    ) -> Result<bool, SessionPlaybackError> {
        let cursor = if self.handoff_release {
            // This branch holds the predecessor's timing and must never
            // borrow positions or input from the successor.
            match self
                .cursor
                .filter(|_| arrangement.renders_no_device_chains())
            {
                Some(cursor) => cursor,
                None => {
                    output.fill([0.0; 2]);
                    return Err(SessionPlaybackError::InvalidCommand);
                }
            }
        } else {
            self.validate_cursor(arrangement, output)?
        };
        if output.len() > 256 {
            output.fill([0.0; 2]);
            return Err(SessionPlaybackError::InvalidCommand);
        }
        if self.cursor.is_none()
            || self.release_remaining == Some(0)
            || (self.release_remaining.is_none() && self.is_quiescent())
        {
            self.release_remaining = Some(0);
            output.fill([0.0; 2]);
            if let Some(project) = project {
                project.main(output);
            }
            return Ok(false);
        }
        let remaining = match self.release_remaining {
            Some(remaining) => remaining,
            None => {
                for chain in self
                    .playback
                    .device_chains
                    .iter_mut()
                    .chain(&mut self.playback.return_chains)
                    .chain(std::iter::once(&mut self.playback.main_chain))
                {
                    chain.begin_output_tail();
                }
                u64::from(self.playback.revision.arrangement().sample_rate())
                    * MAX_FINITE_EFFECT_TAIL_SECONDS
            }
        };
        let frames = remaining.min(output.len() as u64) as usize;
        // Finish the physical extent even at the horizon so copied foreign
        // transports can accept a complete block. Mute PCM past the bound.
        self.render_input(
            cursor,
            &[[0.0; 2]; 256][..output.len()],
            output,
            project,
            foreign,
        )?;
        output[frames..].fill([0.0; 2]);
        let remaining = remaining - frames as u64;
        let active = remaining != 0 && !self.is_quiescent();
        self.release_remaining = Some(if active { remaining } else { 0 });
        Ok(active)
    }

    /// Inspect the private audible predecessor before attempting to install
    /// the candidate. Never settle either graph from this query.
    pub(crate) fn blocks_graph_replacement(&self, candidate: &SessionPlayback) -> bool {
        self.playback.stopped_input_has_history()
            && self.release_remaining != Some(0)
            && candidate.device_transition_busy(&self.playback)
    }

    /// Seal the admitted live history for zero-input release after an
    /// inheriting graph edit. The output owner must still reject on source
    /// or transport discontinuities and return this owner to control.
    pub fn seal_for_graph_replacement(&mut self) -> bool {
        if self.cursor.is_none() || self.release_remaining == Some(0) || self.is_quiescent() {
            return false;
        }
        self.handoff_release = true;
        true
    }

    pub(super) fn is_quiescent(&self) -> bool {
        self.playback
            .compensation
            .as_ref()
            .is_none_or(|runtime| runtime.delays.pcm_history_is_silent())
            && self
                .playback
                .device_chains
                .iter()
                .chain(&self.playback.return_chains)
                .chain(std::iter::once(&self.playback.main_chain))
                .all(|chain| chain.committed_range_is_quiescent(0..chain.len()))
    }

    pub(super) fn validate_cursor(
        &self,
        arrangement: &SessionPlayback,
        output: &mut [Frame],
    ) -> Result<Cursor, SessionPlaybackError> {
        let cursor = Cursor::of(arrangement);
        if !Arc::ptr_eq(&self.playback.revision, &arrangement.revision)
            || !arrangement.renders_no_device_chains()
            || arrangement.handoff_policy.linear_arrangement_export
            || arrangement.clocks.anchor.is_some()
            || arrangement.handoff_policy.transient_loop.is_some()
            || self.cursor.is_some_and(|bound| bound != cursor)
        {
            output.fill([0.0; 2]);
            return Err(SessionPlaybackError::InvalidCommand);
        }
        Ok(cursor)
    }

    pub(super) fn set_cursor_on_private_playback(&mut self, cursor: Cursor) {
        self.playback.clocks.performance_frame = cursor.performance;
        self.playback.clocks.arrangement_frame = cursor.arrangement;
        self.playback.clocks.arrangement_loop_pass = cursor.loop_pass;
    }

    fn render_input(
        &mut self,
        cursor: Cursor,
        input: &[Frame],
        output: &mut [Frame],
        project: Option<&mut super::super::capture::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn ForeignProcessors,
    ) -> Result<(), SessionPlaybackError> {
        if !input.is_empty() {
            self.set_cursor_on_private_playback(cursor);
            self.playback
                .render_paused_pcm_with_tap(self.track, input, output, project, foreign)?;
            self.cursor = Some(cursor);
        }
        Ok(())
    }

    /// Observe the actual private runtime bindings without transferring the
    /// monitor or proving that an endpoint belongs to the host callback.
    pub fn foreign_effect_bindings(&self) -> impl Iterator<Item = ForeignProcessorBinding> + '_ {
        self.playback
            .device_chains
            .iter()
            .chain(&self.playback.return_chains)
            .chain(std::iter::once(&self.playback.main_chain))
            .flat_map(NativeRuntimeChain::foreign_bindings)
            .flatten()
    }

    #[cfg(test)]
    pub(in super::super) fn pcm_runtime_for_test(&mut self) -> &mut SessionPlayback {
        &mut self.playback
    }
}

fn replacement_binding(
    bindings: &[PausedMonitorForeignBinding],
    original: ForeignProcessorBinding,
) -> Option<PreparedForeignProcessor> {
    let index = bindings
        .binary_search_by_key(&original, |binding| binding.original)
        .ok()?;
    Some(bindings[index].replacement)
}

pub(in super::super) fn build_monitor_chain(
    nodes: &[PreparedRuntimeInstance],
    bindings: &[PausedMonitorForeignBinding],
) -> Result<NativeRuntimeChain, SessionPlaybackError> {
    let mut instances = Vec::new();
    instances
        .try_reserve_exact(nodes.len())
        .map_err(|_| SessionPlaybackError::Allocation)?;
    for mut entry in nodes.iter().cloned() {
        if !bindings.is_empty()
            && let Some(PreparedProcessorFactory::Foreign(prepared)) = entry.definition
        {
            let replacement = prepared
                .binding()
                .and_then(|original| replacement_binding(bindings, original))
                .ok_or(SessionPlaybackError::InvalidCommand)?;
            entry.definition = Some(PreparedProcessorFactory::Foreign(replacement));
        }
        instances.push(entry);
    }
    NativeRuntimeChain::new_prepared(instances).map_err(|_| SessionPlaybackError::DeviceRuntime)
}
