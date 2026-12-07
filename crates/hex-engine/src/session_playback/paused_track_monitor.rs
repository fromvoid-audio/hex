//! Control-prepared input routing with its own effects and compensation state.
use super::{
    Frame, MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES, MAX_FINITE_EFFECT_TAIL_SECONDS, PreparedRevision,
    SessionPlayback, SessionPlaybackError, TrackId,
    preroll::arrangement_runtime_storage_preflight_bytes,
};
use crate::live_keyboard_runtime::{ComputerKeyboardInput, ComputerKeyboardRuntime};
use crate::native_device_resources::{DeviceResourceAdmission, PreparedDeviceResources};
use hex_lattice::{
    NativeRuntimeChain, PreparedProcessorFactory, PreparedRuntimeInstance,
    foreign::ForeignProcessors, foreign::PreparedForeignProcessor, foreign::RefuseForeign,
};
use hex_lattice_contract::ForeignProcessorBinding;
use std::sync::Arc;

/// The exact selected input in a fresh, independent PCM monitor. Authored
/// Arrangement runtimes never acquire this witness or inherit its history.
mod control;
use control::Cursor;
pub(super) use control::build_monitor_chain;

#[derive(Clone, Copy)]
pub(super) struct StoppedInputHistory {
    pub(super) track: TrackId,
    pub(super) rendered: bool,
}

/// A separate, owned monitor for one prepared revision and one track. The
/// host retains it for one paused activation, returns it to control on a
/// transport or source change, and destroys it on control. Zero-input blocks
/// let the host drain retained monitor audio before returning the owner.
pub struct PausedTrackMonitor {
    playback: Box<SessionPlayback>,
    track: TrackId,
    cursor: Option<Cursor>,
    release_remaining: Option<u64>,
    handoff_release: bool,
    // Drop after the private playback releases its prepared revision and buffers.
    _admission_lifetime: Option<Arc<()>>,
}

/// One separately admitted keyboard and track-to-Main graph for a paused
/// Arrangement. Its owner gives this monitor exclusive use of the keyboard
/// lease and retires it on resume, Stop, seek, or source replacement.
pub struct PausedKeyboardMonitor(PausedTrackMonitor);

/// One paused interval's private effects and compensation for resident
/// instruments. The original playback still owns all note and voice state.
pub struct PausedSourceMonitor(PausedTrackMonitor);

impl PausedTrackMonitor {
    pub(crate) fn resident_allowance(
        revision: &PreparedRevision,
        resources: Option<&PreparedDeviceResources>,
        bindings: &[PausedMonitorForeignBinding],
    ) -> Result<usize, SessionPlaybackError> {
        if Self::resident_source_track(revision).is_none()
            || !Self::accepts_effect_graph(revision, resources, bindings)
            || !Self::resident_instruments_are_isolatable(revision)
        {
            return Ok(0);
        }
        SessionPlayback::runtime_allowance_for(
            revision,
            super::RenderConstruction::BorrowedPauseSources,
        )?
        .checked_add(size_of::<Self>())
        .filter(|bytes| *bytes <= MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES)
        .ok_or(SessionPlaybackError::Allocation)
    }

    fn resident_source_track(revision: &PreparedRevision) -> Option<TrackId> {
        let arrangement = revision.arrangement();
        if arrangement.main_latency_frames() == 0 {
            return None;
        }
        arrangement.tracks().iter().find_map(|row| {
            if row.instrument_state.is_some() && !row.instrument_bypassed
                || row
                    .foreign_instrument
                    .as_ref()
                    .is_some_and(|node| !node.bypassed)
            {
                row.canonical_track_id()
            } else {
                None
            }
        })
    }

    fn resident_instruments_are_isolatable(revision: &PreparedRevision) -> bool {
        revision
            .arrangement()
            .tracks()
            .iter()
            .filter_map(|row| row.foreign_instrument.as_ref())
            .all(|node| node.automation.foreign().is_none() && node.modulation.is_none())
    }

    pub(crate) fn prepare_resident_graph(
        revision: Arc<PreparedRevision>,
        resources: Option<&PreparedDeviceResources>,
        bindings: &[PausedMonitorForeignBinding],
        allowance: usize,
    ) -> Result<Self, SessionPlaybackError> {
        // The prepared revision supplies the native receiver recipes as well
        // as the Track, Return, and Main chains. Construct fresh state for all
        // of them; only the resident's instrument voices are loaned.
        let track =
            Self::resident_source_track(&revision).ok_or(SessionPlaybackError::UnknownTrack)?;
        let playback = SessionPlayback::new_with_render_policy_and_source_effects(
            revision,
            super::RenderConstruction::BorrowedPauseSources,
            resources,
            None,
            None,
            bindings,
        )?;
        Self::from_runtime(playback, track, allowance)
    }

    pub(super) fn runtime_storage_bytes(&self) -> Option<usize> {
        self.playback
            .accounted_runtime_storage_bytes()?
            .checked_add(size_of::<Self>())
    }

    // The release offsets and shared context indices belong to the same
    // source owner in both transport modes. Lend the existing buffers as a
    // unit so that rollback, note age, and context custody travel together.
    pub(super) fn render_resident(
        &mut self,
        arrangement: &mut SessionPlayback,
        output: &mut [Frame],
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        capture: Option<&mut dyn super::capture::CaptureSink>,
        foreign: &mut dyn ForeignProcessors,
    ) -> Result<(), SessionPlaybackError> {
        if !Arc::ptr_eq(&self.playback.revision, &arrangement.revision) {
            output.fill([0.0; 2]);
            return Err(SessionPlaybackError::InvalidCommand);
        }
        let cursor = Cursor::of(arrangement);
        if self.cursor != Some(cursor) {
            self.end_resident_interval();
            self.set_cursor_on_private_playback(cursor);
            self.playback.route_state.track_faders = arrangement.route_state.track_faders;
            self.playback
                .route_state
                .routes
                .copy_from_slice(&arrangement.route_state.routes);
            self.cursor = Some(cursor);
        }
        swap_pause_sources(&mut self.playback, arrangement);
        let result = self
            .playback
            .render_resident_source_block(output, observer, capture, foreign);
        swap_pause_sources(&mut self.playback, arrangement);
        result
    }

    pub(super) fn end_resident_interval(&mut self) {
        if self.cursor.take().is_some() {
            self.playback.stop_transport();
        }
    }
}

impl PausedSourceMonitor {
    /// Admit private engine state for a complete, independently owned hosted
    /// effect overlay. The caller authenticates and retains the native workers
    /// and holds the engine reservation until control destroys this monitor.
    pub fn prepare_admitted_on_control<E>(
        revision: Arc<PreparedRevision>,
        resources: Option<&PreparedDeviceResources>,
        bindings: &[PausedMonitorForeignBinding],
        prepared_metadata_bytes: usize,
        admit: impl FnOnce(DeviceResourceAdmission<'_>) -> Result<(), E>,
    ) -> Result<(Self, PausedMonitorStorageHold), PausedMonitorAdmissionError<E>> {
        use PausedMonitorAdmissionError::{Admission, Preparation};

        let runtime = PausedTrackMonitor::resident_allowance(&revision, resources, bindings)
            .map_err(Preparation)?;
        if runtime == 0 || bindings.is_empty() {
            return Err(Preparation(SessionPlaybackError::InvalidCommand));
        }
        let hold = PausedMonitorStorageHold::new(&revision, runtime, prepared_metadata_bytes)
            .map_err(Preparation)?;
        admit(DeviceResourceAdmission::default().with_paused_monitor(&hold)).map_err(Admission)?;
        let mut monitor =
            PausedTrackMonitor::prepare_resident_graph(revision, resources, bindings, runtime)
                .map_err(Preparation)?;
        monitor._admission_lifetime = Some(Arc::clone(&hold.lifetime));
        Ok((Self(monitor), hold))
    }

    /// The private effect bindings installed in the actual monitor graph.
    /// Hosted instruments continue to render on their original endpoints.
    pub fn foreign_effect_bindings(&self) -> impl Iterator<Item = ForeignProcessorBinding> + '_ {
        self.0.foreign_effect_bindings()
    }

    /// Check the static shape before an output opts into isolated pause
    /// rendering. Actual replacement bindings are validated at admission.
    pub fn supports_revision_on_control(revision: &PreparedRevision) -> bool {
        if revision.resource_scope.is_some()
            || revision.scalar_automation.is_some()
            || !revision.foreign_automation.is_empty()
            || PausedTrackMonitor::resident_source_track(revision).is_none()
            || !PausedTrackMonitor::resident_instruments_are_isolatable(revision)
        {
            return false;
        }
        let mut nodes = PausedTrackMonitor::foreign_effect_nodes_on_control(revision).peekable();
        nodes.peek().is_some()
            && nodes.all(|node| {
                node.automation.foreign().is_none()
                    && node.modulation.is_none()
                    && node.foreign_processor().is_some_and(|processor| {
                        !processor.is_instrument_profile() && processor.binding().is_some()
                    })
            })
    }

    pub(crate) fn render(
        &mut self,
        arrangement: &mut SessionPlayback,
        output: &mut [Frame],
        observer: Option<&mut crate::NodeSignalObserver<'_>>,
        mut project: Option<&mut super::capture::ProjectOutputTap<'_, '_>>,
        foreign: &mut dyn ForeignProcessors,
    ) -> Result<(), SessionPlaybackError> {
        if output.len() > super::MAX_OUTPUT_CAPTURE_FRAMES
            || !Arc::ptr_eq(&self.0.playback.revision, &arrangement.revision)
            || !arrangement.permits_resident_pause_source_monitor()
            || self
                .0
                .cursor
                .is_some_and(|bound| bound != Cursor::of(arrangement))
        {
            return Err(SessionPlaybackError::InvalidCommand);
        }
        if output.is_empty() {
            return Ok(());
        }
        let capture = project
            .as_mut()
            .map(|tap| &mut **tap as &mut dyn super::capture::CaptureSink);
        self.0
            .render_resident(arrangement, output, observer, capture, foreign)?;
        if let Some(project) = project {
            project.main(output);
        }
        Ok(())
    }
}

fn swap_pause_sources(private: &mut SessionPlayback, arrangement: &mut SessionPlayback) {
    use std::mem::swap;

    swap(
        &mut private.live_input.computer_keyboard,
        &mut arrangement.live_input.computer_keyboard,
    );
    swap(
        &mut private.live_input.live_expression,
        &mut arrangement.live_input.live_expression,
    );
    swap(
        &mut private.route_state.releases,
        &mut arrangement.route_state.releases,
    );
    // The source pair, occurrence ledger, and resource lease travel as one
    // owner. Pausing cuts gates on that owner, even when it renders elsewhere.
    swap(
        &mut private.mutable_instruments,
        &mut arrangement.mutable_instruments,
    );
    // The foreign ledger sends its note-offs and live notes to the same
    // audio-owned worker. Only the host's built-in routing advances here.
    swap(
        &mut private.foreign_arrangement,
        &mut arrangement.foreign_arrangement,
    );
    swap(
        &mut private.scratch.releases,
        &mut arrangement.scratch.releases,
    );
    swap(
        &mut private.analytic_state.retained_contexts,
        &mut arrangement.analytic_state.retained_contexts,
    );
    swap(
        &mut private.analytic_state.analytic_continuations,
        &mut arrangement.analytic_state.analytic_continuations,
    );
    swap(
        &mut private.telemetry.render_work,
        &mut arrangement.telemetry.render_work,
    );
}

impl PausedKeyboardMonitor {
    /// Prepare a private built-in keyboard route from the exact compiled
    /// instrument, tuning, and graph. Only ordinary, unshared native analytic
    /// sources and owned effects are supported. The caller admits the private
    /// runtime and retains the returned hold until it is destroyed on control.
    pub fn prepare_admitted_on_control<E>(
        revision: Arc<PreparedRevision>,
        resources: Option<&PreparedDeviceResources>,
        project: &hex_project::Project,
        track: TrackId,
        input: Arc<ComputerKeyboardInput>,
        prepared_metadata_bytes: usize,
        admit: impl FnOnce(DeviceResourceAdmission<'_>) -> Result<(), E>,
    ) -> Result<(Self, PausedMonitorStorageHold), PausedMonitorAdmissionError<E>> {
        use PausedMonitorAdmissionError::{Admission, Preparation};

        let arrangement = revision.arrangement();
        let instrument = project
            .track(track)
            .filter(|row| !row.retained_source_path())
            .and_then(hex_project::Track::instrument)
            .filter(|device| !device.bypassed())
            .ok_or(Preparation(SessionPlaybackError::InvalidCommand))?;
        let (index, compiled) = arrangement
            .tracks()
            .iter()
            .enumerate()
            .find(|(_, row)| row.canonical_track_id() == Some(track))
            .ok_or(Preparation(SessionPlaybackError::UnknownTrack))?;
        let tuning = project
            .tuning()
            .table()
            .map_err(|error| Preparation(SessionPlaybackError::Arrangement(error.0)))?;
        if project.sample_rate() != arrangement.sample_rate()
            || arrangement.shared_contexts().tuning() != &tuning
            || revision.source_routing().is_shared(index)
            || compiled.instrument_id != Some(instrument.id())
            || compiled.instrument_state.as_ref() != Some(instrument.state())
            || compiled.instrument_bypassed
        {
            return Err(Preparation(SessionPlaybackError::InvalidCommand));
        }
        let graph = PausedTrackMonitor::runtime_allowance(&revision, track, resources, &[])
            .map_err(Preparation)?;
        let runtime = graph
            .checked_add(input.runtime_storage_limit_on_control())
            .filter(|bytes| *bytes <= MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES)
            .ok_or(Preparation(SessionPlaybackError::Allocation))?;
        let hold = PausedMonitorStorageHold::new(&revision, runtime, prepared_metadata_bytes)
            .map_err(Preparation)?;
        admit(DeviceResourceAdmission::default().with_paused_monitor(&hold)).map_err(Admission)?;
        let mut monitor = PausedTrackMonitor::construct(revision, resources, track, &[], graph)
            .map_err(Preparation)?;
        let keyboard = ComputerKeyboardRuntime::prepare(project, track, input)
            .map_err(|error| Preparation(SessionPlaybackError::Arrangement(error.0)))?;
        monitor.playback.live_input.computer_keyboard = Some(Box::new(keyboard));
        monitor._admission_lifetime = Some(Arc::clone(&hold.lifetime));
        Ok((Self(monitor), hold))
    }

    /// Render at most 512 frames without advancing the Arrangement.
    /// Release envelopes and downstream history remain on the private graph.
    /// Refusal silences output and leaves the Arrangement untouched.
    pub fn render(
        &mut self,
        arrangement: &SessionPlayback,
        output: &mut [Frame],
    ) -> Result<(), SessionPlaybackError> {
        if output.len() > 512 {
            output.fill([0.0; 2]);
            return Err(SessionPlaybackError::InvalidCommand);
        }
        let cursor = self.0.validate_cursor(arrangement, output)?;
        if !output.is_empty() {
            self.0.set_cursor_on_private_playback(cursor);
            self.0.playback.render(output)?;
            self.0.cursor = Some(cursor);
        }
        Ok(())
    }
}

/// Control-side storage obligation for an admitted paused monitor. Keep this
/// in the ordinary resource inventory across replacement and output teardown
/// until the matching monitor has actually been destroyed on control.
pub struct PausedMonitorStorageHold {
    pub(crate) revision: Arc<PreparedRevision>,
    pub(crate) allowance_bytes: usize,
    lifetime: Arc<()>,
}
impl PausedMonitorStorageHold {
    fn new(
        revision: &Arc<PreparedRevision>,
        runtime: usize,
        prepared_metadata_bytes: usize,
    ) -> Result<Self, SessionPlaybackError> {
        let allowance_bytes = runtime
            .checked_add(prepared_metadata_bytes)
            .and_then(|bytes| bytes.checked_add(size_of::<Self>()))
            .and_then(|bytes| bytes.checked_add(2 * size_of::<usize>()))
            .ok_or(SessionPlaybackError::Allocation)?;
        Ok(Self {
            revision: Arc::clone(revision),
            allowance_bytes,
            lifetime: Arc::new(()),
        })
    }

    /// A terminal or return-queue message alone cannot release this hold.
    pub fn released_on_control(&self) -> bool {
        Arc::strong_count(&self.lifetime) == 1
    }
}

#[derive(Debug)]
pub enum PausedMonitorAdmissionError<E> {
    Preparation(SessionPlaybackError),
    Admission(E),
}

/// One independently prepared same-device effect. Order a complete overlay by
/// original binding. The engine checks equal processing facts and distinct
/// epochs. Control must authenticate the actual workers, exact configuration
/// and ownership in the output root before supplying a private callback view.
#[derive(Clone, Copy)]
pub struct PausedMonitorForeignBinding {
    pub original: ForeignProcessorBinding,
    pub replacement: PreparedForeignProcessor,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::signal_graph::tests::{fixture, prepare};

    #[test]
    fn paused_input_handoff_drains_private_compensation_after_input_removal() {
        let fixture = fixture(&[&[7], &[]], 512);
        let revision = prepare(&fixture).unwrap();
        let arrangement = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        let new_monitor = |track| {
            PausedTrackMonitor::prepare_on_control(
                Arc::clone(&revision),
                track,
                MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES,
            )
            .unwrap()
        };
        let monitored_track = fixture.tracks[1];
        let mut previous = new_monitor(monitored_track);
        let mut oracle = new_monitor(monitored_track);
        let marker = [0.4, -0.2];
        for monitor in [&mut previous, &mut oracle] {
            let mut prefix = [[9.0; 2]; 1];
            monitor
                .render(&arrangement, &[marker], &mut prefix)
                .unwrap();
            assert_eq!(prefix, [[0.0; 2]; 1]);
        }
        let mut wrong_track = new_monitor(fixture.tracks[0]);
        assert_eq!(
            wrong_track
                .playback
                .try_inherit_state_live_from(&mut previous.playback),
            Err(SessionPlaybackError::InvalidCommand)
        );
        let mut ordinary = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        assert_eq!(
            ordinary.try_inherit_state_live_from(&mut previous.playback),
            Err(SessionPlaybackError::InvalidCommand)
        );
        let mut candidate = new_monitor(monitored_track);
        candidate
            .playback
            .try_inherit_state_live_from(&mut previous.playback)
            .unwrap();
        let mut expected = [[0.0; 2]; 16];
        oracle.drain(&arrangement, &mut expected).unwrap();
        let mut actual = [[0.0; 2]; 16];
        candidate.playback.render(&mut actual).unwrap();
        assert_eq!(expected[6], marker);
        assert_eq!(actual, expected);
        assert_eq!(candidate.playback.performance_frame(), 0);
    }

    #[test]
    fn paused_monitor_horizon_keeps_full_callback_extent_and_mutes_the_suffix() {
        let fixture = fixture(&[&[7]], 512);
        let revision = prepare(&fixture).unwrap();
        let playback = SessionPlayback::new(Arc::clone(&revision)).unwrap();
        let mut monitor = PausedTrackMonitor::prepare_on_control(
            revision,
            fixture.tracks[0],
            MAX_ARRANGEMENT_PREROLL_STORAGE_BYTES,
        )
        .unwrap();
        let mut output = [[0.0; 2]; 8];
        monitor
            .render(&playback, &[[0.5; 2]; 8], &mut output)
            .unwrap();
        monitor.release_remaining = Some(2);
        assert!(!monitor.drain(&playback, &mut output).unwrap());
        assert_eq!(output[..2], [[0.5; 2]; 2]);
        assert_eq!(output[2..], [[0.0; 2]; 6]);
        assert!(
            monitor.is_quiescent(),
            "the unexposed suffix still advances the full physical callback"
        );
        assert_eq!(playback.arrangement_frame(), 0);
    }
}
