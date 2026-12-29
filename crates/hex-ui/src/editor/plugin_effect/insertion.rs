//! Plugin and native catalog device insertion dispatch, destination resolution,
//! and terminal settlement.

use super::*;
use hex_session::service::{
    ArrangementDeviceDestination, PluginEffectControl, PluginEffectDestination,
    PluginEffectInsertion, PluginEffectSelection,
};
use std::rc::Rc;

impl EditorView {
    pub(in super::super) fn cancel_plugin_effect(&self) {
        if let Some(pending) = &self.device_panel.pending_plugin_effect {
            pending.control.cancel();
        }
    }

    pub(in super::super) fn plugin_effect_complete(&mut self, event: &hex_session::service::Event) {
        let Some(terminal) = self
            .device_panel
            .pending_plugin_effect
            .as_ref()
            .and_then(|pending| {
                event
                    .plugin_effect_complete
                    .iter()
                    .chain(event.device_insert_proposal_complete.iter())
                    .find(|terminal| Arc::ptr_eq(&pending.control, &terminal.control))
            })
        else {
            return;
        };
        if terminal.accepted
            && !event.project_replaced
            && let Some(done) = event.device_insert_complete.as_ref()
            && done.outcome == hex_session::service::DeviceInsertOutcome::Installed
            && done.submission.context.editor_revision == event.state.revision
            && done.submission.context.project_generation == self.project_generation
        {
            self.recording.audio.effect_installed(done.submission);
        }
        if terminal.accepted
            && !event.project_replaced
            && self.mode == EditorMode::Session
            && let Some((_, proposal)) = self.proposed_plugin_track()
        {
            self.retain_session_track_proposal_page(proposal);
        }
        if let Some(intent) = self.audio_pub.deferred_toggle_play.as_mut()
            && let TogglePlayTarget::DeviceProposal { output, .. } = intent.target
            && terminal.accepted
            && !event.project_replaced
            && event.device_insert_complete.as_ref().is_none_or(|done| {
                done.outcome == hex_session::service::DeviceInsertOutcome::Installed
                    && done.submission.output_identity == output
                    && done.submission.context.project_generation == intent.generation
                    && done.submission.context.editor_revision == event.state.revision
            })
        {
            intent.target = TogglePlayTarget::CommittedDevice {
                output,
                revision: event.state.revision,
                audio_revision: event
                    .device_insert_complete
                    .as_ref()
                    .map(|done| done.submission.audio_revision),
            };
        }
        self.retire_plugin_effect(&terminal.control, terminal.accepted, event.error.as_deref());
    }

    pub(in super::super) fn insert_plugin_track(
        &mut self,
        selection: &crate::editor::drag::PluginDrag,
        before_track: Option<TrackId>,
        cx: &App,
    ) {
        use hex_plugin_catalog::PluginRole;
        use hex_project::TrackDeviceSlot;
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let gain = match self.settings.track_defaults.captured_gain() {
            Ok(gain) => gain,
            Err(error) => {
                self.error = Some(error.into());
                return;
            }
        };
        self.insert_dragged_plugin(
            selection,
            PluginEffectDestination::NewTrack {
                before_track,
                slot: match selection.role() {
                    PluginRole::Instrument => TrackDeviceSlot::Instrument,
                    PluginRole::Effect => TrackDeviceSlot::Effect,
                },
                gain,
                track_identity: state.project.next_identity(),
            },
            None,
            cx,
        );
    }

    pub(in super::super) fn retire_plugin_effect(
        &mut self,
        control: &Arc<PluginEffectControl>,
        installed: bool,
        error: Option<&str>,
    ) -> bool {
        let settled = Self::settle_device_proposal(
            &mut self.device_panel.pending_plugin_effect,
            &mut self.device_panel.failed_plugin_proposal,
            control,
            installed,
            error,
        );
        if settled
            && let Some(intent) = self.audio_pub.deferred_toggle_play.as_mut()
            && let TogglePlayTarget::DeviceProposal {
                output,
                resume_revision,
            } = intent.target
        {
            if let Some(revision) = resume_revision {
                intent.target = TogglePlayTarget::CommittedDevice {
                    output,
                    revision,
                    audio_revision: None,
                };
            } else {
                self.audio_pub.deferred_toggle_play = None;
            }
        }
        settled
    }

    pub(in super::super) fn settle_device_proposal(
        pending: &mut Option<PendingPluginEffect>,
        failed: &mut Option<FailedPluginProposal>,
        control: &Arc<PluginEffectControl>,
        installed: bool,
        error: Option<&str>,
    ) -> bool {
        if pending
            .as_ref()
            .is_none_or(|pending| !Arc::ptr_eq(&pending.control, control))
        {
            return false;
        }
        let Some(pending) = pending.take() else {
            return false;
        };
        if let Some(trace) = &pending.trace {
            trace.complete(installed);
        }
        if !installed && !pending.control.is_cancelled() {
            *failed = Some(FailedPluginProposal {
                proposal: pending.proposal.clone(),
                control: Arc::clone(control),
                error: error.unwrap_or("device load failed").into(),
            });
        }
        true
    }

    pub(in super::super) fn insert_builtin_arrangement_device(
        &mut self,
        context: hex_engine::AudioSourceContext,
        class: hex_engine::NativeDeviceClass,
        type_id: hex_lattice_contract::DeviceTypeId,
        target: ArrangementDeviceDestination,
        new_track_gain: Option<f32>,
    ) {
        self.enqueue_catalog_device(Request::DropBrowserDeviceOnArrangement {
            project_generation: context.project_generation,
            revision: context.editor_revision,
            source: hex_session::service::ArrangementDeviceSource::Catalog { class, type_id },
            destination: target,
            new_track_gain,
            control: None,
        });
    }

    /// Capture only catalog insertions. Moves, copies and preset replacement
    /// retain their original request and independently owned terminal.
    pub(in super::super) fn enqueue_catalog_device(&mut self, mut request: Request) -> bool {
        use PluginEffectDestination as Destination;
        use hex_engine::NativeDeviceClass;
        use hex_project::TrackDeviceSlot;
        use hex_session::service::{
            EffectBusDestination, NativeDeviceDropSource, TrackCatalogPlacement,
        };

        let Some(state) = &self.state else {
            return self.enqueue_device_barrier(request);
        };
        let new_track = |before_track, class, gain: Option<f32>| Destination::NewTrack {
            before_track,
            slot: match class {
                NativeDeviceClass::Effect | NativeDeviceClass::MidiProcessor => {
                    TrackDeviceSlot::Effect
                }
                NativeDeviceClass::Instrument => TrackDeviceSlot::Instrument,
            },
            gain: gain.unwrap_or(1.0),
            track_identity: state.project.next_identity(),
        };
        let track_slot = |track, class, replace: Option<hex_project::DeviceId>| match class {
            NativeDeviceClass::Effect | NativeDeviceClass::MidiProcessor => {
                Destination::Track(track)
            }
            NativeDeviceClass::Instrument => replace
                .map_or(Destination::Instrument(track), |instrument| {
                    Destination::ReplaceInstrument { track, instrument }
                }),
        };
        if let Request::LoadTrackCatalogDevice {
            track,
            class,
            type_id,
            placement,
            control,
            ..
        } = &request
        {
            let (before, replace, destination) = match *placement {
                TrackCatalogPlacement::Insert { before } => {
                    (before, None, track_slot(*track, *class, None))
                }
                TrackCatalogPlacement::InsertInOut { before } => {
                    (before, None, Destination::TrackOut(*track))
                }
                TrackCatalogPlacement::ReplaceInstrument(device)
                | TrackCatalogPlacement::ReplaceMidiProcessor(device) => {
                    (None, Some(device), track_slot(*track, *class, Some(device)))
                }
            };
            let _ = replace;
            let (class, type_id, control) = (*class, *type_id, Arc::clone(control));
            return self.enqueue_builtin_proposal(
                request,
                control,
                class,
                type_id,
                destination,
                before,
            );
        }
        let (class, type_id, destination, before, slot_control) = match &mut request {
            Request::DropBrowserDeviceOnArrangement {
                source: hex_session::service::ArrangementDeviceSource::Catalog { class, type_id },
                destination,
                new_track_gain,
                control,
                ..
            } => {
                let position = match *destination {
                    ArrangementDeviceDestination::NewTrack { before_track } => {
                        new_track(before_track, *class, *new_track_gain)
                    }
                    ArrangementDeviceDestination::ExistingTrack { track, instrument } => {
                        track_slot(track, *class, instrument)
                    }
                };
                (*class, *type_id, position, None, control)
            }
            Request::InsertBrowserInstrumentTrack {
                class,
                type_id,
                new_track_gain,
                control,
                ..
            } => (
                *class,
                *type_id,
                new_track(None, *class, *new_track_gain),
                None,
                control,
            ),
            Request::InsertEffectBusDevice {
                class,
                type_id,
                destination,
                before,
                control,
                ..
            } => {
                let position = match *destination {
                    EffectBusDestination::Main => Destination::Main,
                    EffectBusDestination::MainOut => Destination::MainOut,
                    EffectBusDestination::Return(id) => Destination::Return(id),
                    EffectBusDestination::ReturnOut(id) => Destination::ReturnOut(id),
                };
                (*class, *type_id, position, *before, control)
            }
            Request::DropNativeDevice {
                source: NativeDeviceDropSource::Browser { class, type_id },
                track,
                replace,
                before,
                control,
                ..
            } => (
                *class,
                *type_id,
                track_slot(*track, *class, *replace),
                *before,
                control,
            ),
            Request::InsertNestedCatalogDevice {
                type_id, control, ..
            } => {
                let recent = super::super::recent_devices::native_recent_device(*type_id);
                let control = control.as_ref().map(Arc::clone);
                let queued = self.enqueue_device_barrier(request);
                if queued && let (Some(control), Some(device)) = (control, recent) {
                    self.track_pending_recent_device(control, device);
                }
                return queued;
            }
            _ => return self.enqueue_device_barrier(request),
        };
        // A browser append never implies replacement. The picker supplies
        // an explicit ReplaceMidiProcessor placement above for that action.
        if class == NativeDeviceClass::MidiProcessor {
            let Destination::Track(track) = destination else {
                self.error = Some("choose an existing track for the midi processor".into());
                return false;
            };
            let Some(target) = state.project.track(track).filter(|track| !track.is_group()) else {
                self.error = Some("choose an ordinary track for the midi processor".into());
                return false;
            };
            if target.midi_processors().len() >= hex_project::MAX_MIDI_PROCESSORS_PER_TRACK {
                self.error = Some("track midi processor limit reached".into());
                return false;
            }
        }
        let control = Arc::new(PluginEffectControl::default());
        *slot_control = Some(Arc::clone(&control));
        self.enqueue_builtin_proposal(request, control, class, type_id, destination, before)
    }

    fn enqueue_builtin_proposal(
        &mut self,
        request: Request,
        control: Arc<PluginEffectControl>,
        class: hex_engine::NativeDeviceClass,
        type_id: hex_lattice_contract::DeviceTypeId,
        destination: PluginEffectDestination,
        before: Option<hex_project::DeviceId>,
    ) -> bool {
        if self.device_panel.pending_plugin_effect.is_some() {
            self.error = Some("wait for the pending device insertion".into());
            return false;
        }
        let name = hex_engine::native_device_catalog_for_class(class)
            .ok()
            .and_then(|entries| entries.into_iter().find(|entry| entry.type_id == type_id))
            .map_or_else(
                || type_id.as_str().unwrap_or("device").to_owned(),
                |entry| entry.name,
            );
        let Ok(waiting) = self.submit_or_wait_for_device(request) else {
            return false;
        };
        if let Some(device) = super::super::recent_devices::native_recent_device(type_id) {
            self.track_pending_recent_device(Arc::clone(&control), device);
        }
        let loading = if waiting.is_some() {
            "refreshing audio"
        } else {
            "loading device"
        };
        let status = format!("{loading} · {name}");
        self.device_panel.pending_plugin_effect = Some(PendingPluginEffect {
            waiting,
            control,
            trace: None,
            status,
            proposal: PluginProposal {
                destination,
                before,
                name,
                loading,
                before_empty: self.pending_edits.next_empty_track_id,
            },
        });
        self.device_panel.failed_plugin_proposal = None;
        self.error = None;
        true
    }

    /// Only a captured proposal for the exact refused revision can wait.
    /// All other requests still pass through the normal admission checks.
    fn submit_or_wait_for_device(&mut self, request: Request) -> Result<Option<WaitingEffect>, ()> {
        if let Some(audio_admission::PausedRepublish::WaitingForPause {
            project, output, ..
        }) = self.audio_pub.paused_republish
            && crate::editor::device_gesture::catalog_stamps(&request)
                == Some((project.generation, project.revision))
            && self.paused_republish_matches_current(project, output)
        {
            return Ok(Some(WaitingEffect {
                project,
                output,
                request: Box::new(request),
            }));
        }
        if !self.enqueue_device_barrier(request) {
            return Err(());
        }
        Ok(None)
    }

    pub(in crate::editor) fn device_waits_for_audio(
        &self,
        project: audio_admission::ProjectRevision,
        output: u64,
    ) -> bool {
        self.device_panel
            .pending_plugin_effect
            .as_ref()
            .is_some_and(|pending| {
                !pending.control.is_cancelled()
                    && pending.waiting.as_ref().is_some_and(|waiting| {
                        waiting.project == project && waiting.output == output
                    })
            })
    }

    /// Re-enter normal gesture and submission handling only after the sound
    /// owner has acknowledged this exact project on the original output.
    pub(in super::super) fn tick_waiting_effect(&mut self) -> bool {
        let Some(pending) = &self.device_panel.pending_plugin_effect else {
            return false;
        };
        let Some(waiting) = &pending.waiting else {
            return false;
        };
        if pending.control.is_cancelled()
            || !self.paused_republish_matches_current(waiting.project, waiting.output)
        {
            let control = Arc::clone(&pending.control);
            return self.retire_plugin_effect(
                &control,
                false,
                Some("project or audio output changed · insert the device again"),
            );
        }
        if self.audio_pub.stopped_playback_restore.is_some() {
            return false;
        }
        if self.applied_project_revision() != Some(waiting.project.revision) {
            if self.audio_pub.paused_republish.is_some()
                && !self.paused_republish_exhausted_for_current()
            {
                return false;
            }
            let control = Arc::clone(&pending.control);
            return self.retire_plugin_effect(
                &control,
                false,
                Some("audio update failed · stop playback and insert the device again"),
            );
        }
        let Some(pending) = self.device_panel.pending_plugin_effect.as_mut() else {
            return false;
        };
        let Some(waiting) = pending.waiting.take() else {
            return false;
        };
        let control = Arc::clone(&pending.control);
        pending.proposal.loading = "loading device";
        pending.status = format!("loading device · {}", pending.proposal.name);
        if !self.enqueue_device_barrier(*waiting.request) {
            let error = self.error.clone();
            self.retire_plugin_effect(&control, false, error.as_deref());
        } else if let Some(trace) = self
            .device_panel
            .pending_plugin_effect
            .as_ref()
            .and_then(|pending| pending.trace.as_ref())
        {
            trace.submitted();
        }
        true
    }

    pub(in super::super) fn insert_browser_plugin_effect(
        &mut self,
        selection: hex_plugin_catalog::PluginSelection,
        cx: &App,
    ) {
        if let Some(destination) = self.browser_effect_destination() {
            self.insert_plugin_effect(&selection, destination, None, cx);
        }
    }

    pub(in super::super) fn insert_browser_clap_effect(
        &mut self,
        selection: hex_plugin_catalog::ClapEffectSelection,
        cx: &App,
    ) {
        if let Some(destination) = self.browser_effect_destination() {
            self.insert_clap_effect(&selection, destination, None, cx);
        }
    }

    pub(in super::super) fn insert_dragged_plugin(
        &mut self,
        selection: &crate::editor::drag::PluginDrag,
        destination: PluginEffectDestination,
        before: Option<hex_project::DeviceId>,
        cx: &App,
    ) {
        use crate::editor::drag::PluginDrag;
        match selection {
            PluginDrag::Vst3(choice) => self.insert_plugin_effect(choice, destination, before, cx),
            PluginDrag::Clap(choice) => self.insert_clap_effect(choice, destination, before, cx),
        }
    }

    pub(in super::super) fn insert_clap_effect(
        &mut self,
        selection: &hex_plugin_catalog::ClapEffectSelection,
        destination: PluginEffectDestination,
        before: Option<hex_project::DeviceId>,
        cx: &App,
    ) {
        let bundle = &selection.bundle;
        self.submit_plugin_effect(
            hex_session::service::PluginSourceSelection::Clap {
                module: bundle.supplied_path.clone(),
                plugin_id: selection.plugin_id.clone(),
                executable_sha256: bundle.executable_sha256.clone(),
                info_sha256: bundle.info_plist_sha256.clone(),
            },
            &selection.name,
            None,
            destination,
            before,
            cx,
        );
    }

    fn browser_effect_destination(&mut self) -> Option<PluginEffectDestination> {
        let state = self.state.as_ref()?;
        let destination = match device_panel::selected_owner(self, state) {
            Some(device_panel::DevicePanelOwner::Track(id)) => PluginEffectDestination::Track(id),
            Some(device_panel::DevicePanelOwner::Return(id)) => PluginEffectDestination::Return(id),
            Some(device_panel::DevicePanelOwner::Main) => PluginEffectDestination::Main,
            None => {
                self.error =
                    Some("select a track, return or main before inserting an effect".into());
                return None;
            }
        };
        Some(destination)
    }

    pub(in super::super) fn resolve_plugin_destination(
        project: &hex_project::Project,
        role: hex_plugin_catalog::PluginRole,
        destination: PluginEffectDestination,
        before: Option<hex_project::DeviceId>,
    ) -> Result<(PluginEffectDestination, Option<hex_project::DeviceId>), &'static str> {
        match (role, destination) {
            (
                hex_plugin_catalog::PluginRole::Instrument,
                PluginEffectDestination::Track(track) | PluginEffectDestination::Instrument(track),
            ) => {
                let Some(target) = project.track(track) else {
                    return Err("select a track for the vst3 instrument");
                };
                if let Some(instrument) = project.own_instrument(track).map(hex_project::Device::id)
                {
                    if !target.receives_source_audio() {
                        return Err("select the track that owns the instrument");
                    }
                    Ok((
                        PluginEffectDestination::ReplaceInstrument { track, instrument },
                        None,
                    ))
                } else {
                    Ok((PluginEffectDestination::Instrument(track), None))
                }
            }
            (
                hex_plugin_catalog::PluginRole::Instrument,
                PluginEffectDestination::ReplaceInstrument { .. }
                | PluginEffectDestination::NewDrumPad { .. }
                | PluginEffectDestination::NewTrack {
                    slot: hex_project::TrackDeviceSlot::Instrument,
                    ..
                },
            ) => Ok((destination, None)),
            (hex_plugin_catalog::PluginRole::Instrument, _) => {
                Err("select a track for the vst3 instrument")
            }
            _ => Ok((destination, before)),
        }
    }

    pub(in super::super) fn insert_plugin_effect(
        &mut self,
        selection: &hex_plugin_catalog::PluginSelection,
        destination: PluginEffectDestination,
        before: Option<hex_project::DeviceId>,
        cx: &App,
    ) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let (destination, before) = match Self::resolve_plugin_destination(
            &state.project,
            selection.role,
            destination,
            before,
        ) {
            Ok(resolved) => resolved,
            Err(message) => {
                self.error = Some(message.into());
                return;
            }
        };
        self.submit_plugin_effect(
            PluginEffectSelection {
                module: selection.module.clone(),
                executable: selection.executable_relative_path.clone(),
                cid: selection.cid,
                executable_sha256: selection.executable_sha256.clone(),
                info_sha256: selection.info_sha256.clone(),
            }
            .into(),
            &selection.class_name,
            Some(super::super::recent_devices::vst3_recent_device(selection)),
            destination,
            before,
            cx,
        );
    }

    fn submit_plugin_effect(
        &mut self,
        selection: hex_session::service::PluginSourceSelection,
        name: &str,
        recent: Option<hex_preferences::RecentDevice>,
        destination: PluginEffectDestination,
        before: Option<hex_project::DeviceId>,
        cx: &App,
    ) {
        let Some(state) = self.state.as_ref() else {
            return;
        };
        let clap = matches!(
            selection,
            hex_session::service::PluginSourceSelection::Clap { .. }
        );
        if self.device_panel.pending_plugin_effect.is_some() {
            self.error = Some("wait for the pending device insertion".into());
            return;
        }
        let control = Arc::new(PluginEffectControl::opening_editor());
        let request = PluginEffectInsertion {
            context: hex_engine::AudioSourceContext {
                project_generation: self.project_generation,
                editor_revision: state.revision,
            },
            selection,
            destination,
            before,
            track_device_name: destination.creates_track().then(|| name.to_owned()),
            control: Arc::clone(&control),
        };
        let trace = crate::diagnostics::PluginLoad::new(
            cx,
            name,
            request.context,
            destination,
            state.project.sample_rate(),
        );
        if let Ok(waiting) = self.submit_or_wait_for_device(Request::InsertPluginEffect(request)) {
            if let Some(recent) = recent {
                self.track_pending_recent_device(Arc::clone(&control), recent);
            }
            if waiting.is_none()
                && let Some(trace) = &trace
            {
                trace.submitted();
            }
            let loading = if waiting.is_some() {
                "refreshing audio"
            } else if matches!(
                destination,
                PluginEffectDestination::ReplaceTrackEffect { .. }
                    | PluginEffectDestination::ReplaceMainEffect { .. }
                    | PluginEffectDestination::ReplaceReturnEffect { .. }
            ) {
                "loading replacement"
            } else if clap {
                "loading clap"
            } else {
                "loading vst3"
            };
            let status = format!("{loading} · {name}");
            self.status.clone_from(&status);
            self.device_panel.pending_plugin_effect = Some(PendingPluginEffect {
                control,
                waiting,
                trace: trace.map(Rc::new),
                status,
                proposal: PluginProposal {
                    destination,
                    before,
                    name: name.to_owned(),
                    loading,
                    before_empty: self.pending_edits.next_empty_track_id,
                },
            });
            self.device_panel.failed_plugin_proposal = None;
            self.error = None;
        }
    }
}
