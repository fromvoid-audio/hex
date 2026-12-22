//! Deferred graph-edit admission and submission across output recovery.
use super::*;

impl EditorView {
    pub(in crate::editor) fn recoverable_graph_edit(
        &self,
        request: &Request,
    ) -> Option<DeferredEditKind> {
        let output_fault = self.has_output_fault_requiring_recovery();
        if clip_play_start(request).is_some()
            && self.pending_clip_loop_matches(request)
            && output_fault
        {
            return Some(DeferredEditKind::ClipPlayStart);
        }
        if !output_fault && self.audio_pub.recovery.deferred_edit.is_none() {
            if is_track_switch_edit(request) && self.has_degraded_stranded_device_gesture() {
                return Some(DeferredEditKind::GraphEdit);
            }
            return None;
        }
        if self.pending_time_duplicate_matches(request) {
            return Some(DeferredEditKind::TimeDuplicate);
        }
        if self.pending_loop_matches(request) {
            return Some(DeferredEditKind::LoopRegion);
        }
        if matches!(
            self.sample_drop_target(),
            Some(
                BrowserDropDestination::ExistingTrack { .. }
                    | BrowserDropDestination::NewTrack { .. }
            )
        ) && self.pending_sample_drop_matches(request)
        {
            return Some(DeferredEditKind::SampleDrop);
        }
        if let Request::Edit(command) = request {
            if matches!(command.as_device(), Some(DeviceCommand::RemoveDevice(_))) {
                return Some(DeferredEditKind::RemoveDevice);
            }
            if matches!(
                command.as_device(),
                Some(DeviceCommand::ToggleDeviceBypass { .. })
            ) {
                return Some(DeferredEditKind::ToggleDeviceBypass);
            }
        }
        if is_mixer_control_edit(request) {
            return Some(DeferredEditKind::MixerControl);
        }
        if matches!(request, Request::InsertPluginEffect(_)) {
            return Some(DeferredEditKind::PluginEffect);
        }
        if matches!(
            request,
            Request::DropBrowserDeviceOnArrangement {
                source: hex_session::service::ArrangementDeviceSource::Catalog {
                    class: NativeDeviceClass::Effect,
                    ..
                },
                ..
            } | Request::DropNativeDevice {
                source: NativeDeviceDropSource::Browser {
                    class: NativeDeviceClass::Effect,
                    ..
                },
                ..
            } | Request::AddNativeDevice {
                class: NativeDeviceClass::Effect,
                ..
            } | Request::LoadTrackCatalogDevice {
                class: NativeDeviceClass::Effect,
                ..
            } | Request::InsertNestedCatalogDevice {
                class: NativeDeviceClass::Effect,
                ..
            }
        ) {
            return Some(DeferredEditKind::NativeEffect);
        }
        is_graph_republishing_edit(request).then_some(DeferredEditKind::GraphEdit)
    }

    pub(in crate::editor) fn recovering_clip_play_start(&self, clip: ClipId) -> bool {
        self.state.as_ref().is_some_and(|state| {
            self.audio_pub.recovery.admits_clip_play_start(
                AudioSourceContext {
                    project_generation: self.project_generation,
                    editor_revision: state.revision,
                },
                clip,
            )
        })
    }

    pub(in crate::editor) fn recovering_clip_play_start_request(&self, request: &Request) -> bool {
        clip_play_start(request).is_some_and(|clip| self.recovering_clip_play_start(clip))
            && self.pending_clip_loop_matches(request)
    }

    pub(in crate::editor) fn recovering_mixer_edit_request(&self, request: &Request) -> bool {
        is_mixer_control_edit(request)
            && self.pending_mixer_edit_matches(request)
            && self.state.as_ref().is_some_and(|state| {
                self.audio_pub
                    .recovery
                    .admits_mixer_edit(AudioSourceContext {
                        project_generation: self.project_generation,
                        editor_revision: state.revision,
                    })
            })
    }

    /// Hold one admitted edit through the fresh graph and cursor. The sample
    /// request already carries the policy captured at its original drop.
    pub(in crate::editor) fn recover_before_graph_edit(
        &mut self,
        kind: DeferredEditKind,
        request: Request,
    ) -> bool {
        let retire_refused = |view: &mut Self, request: &Request| {
            if kind == DeferredEditKind::MixerControl {
                view.retire_deferred_mixer_edit();
            }
            let error = view.error.as_ref().map(ToString::to_string);
            view.retire_unsubmitted_request(request, error.as_deref());
        };
        let continuing_play_start = kind == DeferredEditKind::ClipPlayStart
            && clip_play_start(&request).is_some_and(|clip| self.recovering_clip_play_start(clip));
        let continuing_mixer_edit =
            kind == DeferredEditKind::MixerControl && self.recovering_mixer_edit_request(&request);
        let continuing = continuing_play_start || continuing_mixer_edit;
        if self.audio_pub.recovery.generation().is_some()
            && (!continuing || self.audio_pub.recovery.deferred_edit.is_some())
        {
            self.error = Some("audio recovery pending · wait before editing".into());
            retire_refused(self, &request);
            return false;
        }
        let stranded_gesture = (!continuing
            && is_track_switch_edit(&request)
            && self.has_degraded_stranded_device_gesture())
        .then(|| {
            let snapshot = self.device_panel.gesture.snapshot()?;
            Some(StrandedGestureRecovery {
                key: snapshot.key,
                reconcilable: self.device_panel.gesture.reconcilable_snapshot(),
                had_stranded_commit: self.device_panel.gesture.has_stranded_commit(),
                is_plugin: matches!(
                    snapshot.target,
                    hex_session::device_gesture::GestureTarget::PluginParameter { .. }
                ),
            })
        })
        .flatten();
        let blocked_by_edit = if stranded_gesture.is_some() {
            self.edit_pending_excluding_device_gesture()
        } else {
            self.edit_pending()
        };
        if !continuing && (blocked_by_edit || self.audio_pub.pending_restart_request.is_some()) {
            self.error = Some("finish the current edit before restarting audio".into());
            retire_refused(self, &request);
            return false;
        }
        let Some(state) = self.state.as_ref() else {
            retire_refused(self, &request);
            return false;
        };
        let context = AudioSourceContext {
            project_generation: self.project_generation,
            editor_revision: state.revision,
        };
        let current = match kind {
            DeferredEditKind::SampleDrop => self.pending_sample_drop_matches(&request),
            DeferredEditKind::TimeDuplicate => self.pending_time_duplicate_matches(&request),
            DeferredEditKind::LoopRegion => self.pending_loop_matches(&request),
            DeferredEditKind::ClipPlayStart => self.pending_clip_loop_matches(&request),
            DeferredEditKind::NativeEffect
            | DeferredEditKind::PluginEffect
            | DeferredEditKind::RemoveDevice
            | DeferredEditKind::ToggleDeviceBypass
            | DeferredEditKind::MixerControl
            | DeferredEditKind::GraphEdit => {
                request_is_current_for_recovery(&request, state, context)
            }
        };
        if !current {
            self.error = Some("edit canceled · project changed".into());
            retire_refused(self, &request);
            return false;
        }

        if !continuing {
            let playing = self
                .audio_status()
                .is_some_and(|status| status.playing.load(Acquire));
            self.recover_audio();
            if self.audio_pub.recovery.generation().is_none() {
                retire_refused(self, &request);
                return false;
            }
            if kind == DeferredEditKind::TimeDuplicate {
                self.mark_time_duplicate_recovery_started();
            }
            if playing {
                self.defer_play_until_audio_recovers();
            }
        }
        let is_pan = matches!(
            &request,
            Request::Edit(command)
                if matches!(command.as_track(), Some(TrackCommand::Balance { .. }))
        );
        let graph_status = deferred_graph_edit_waiting_status(&request);
        self.audio_pub.recovery.deferred_edit = Some(DeferredGraphEdit {
            kind,
            context,
            request: Box::new(request),
            stranded_gesture,
        });
        self.status = match kind {
            DeferredEditKind::NativeEffect => "restarting audio · device will be added when ready",
            DeferredEditKind::PluginEffect => "restarting audio · plug-in will be added when ready",
            DeferredEditKind::RemoveDevice => {
                "restarting audio · device will be removed when ready"
            }
            DeferredEditKind::ToggleDeviceBypass => {
                "restarting audio · device bypass will update when ready"
            }
            DeferredEditKind::SampleDrop => "restarting audio · sample will be imported when ready",
            DeferredEditKind::TimeDuplicate => {
                "restarting audio · time will be duplicated when ready"
            }
            DeferredEditKind::LoopRegion => "restarting audio · loop will change when ready",
            DeferredEditKind::ClipPlayStart => {
                "restarting audio · play start will change when ready"
            }
            DeferredEditKind::MixerControl => {
                if is_pan {
                    "restarting audio · pan will update when ready"
                } else {
                    "restarting audio · volume will update when ready"
                }
            }
            DeferredEditKind::GraphEdit => graph_status,
        }
        .into();
        true
    }

    pub(super) fn submit_recovered_graph_edit(&mut self) {
        let Some(pending) = self.audio_pub.recovery.deferred_edit.take() else {
            return;
        };
        let sample_drop = pending.kind == DeferredEditKind::SampleDrop;
        let time_duplicate = pending.kind == DeferredEditKind::TimeDuplicate;
        let loop_region = pending.kind == DeferredEditKind::LoopRegion;
        let clip_play_start = pending.kind == DeferredEditKind::ClipPlayStart;
        let remove_device = pending.kind == DeferredEditKind::RemoveDevice;
        let toggle_bypass = pending.kind == DeferredEditKind::ToggleDeviceBypass;
        let plugin_effect = pending.kind == DeferredEditKind::PluginEffect;
        let mixer_control = pending.kind == DeferredEditKind::MixerControl;
        let graph_edit = pending.kind == DeferredEditKind::GraphEdit;
        let is_pan = matches!(
            pending.request.as_ref(),
            Request::Edit(command)
                if matches!(command.as_track(), Some(TrackCommand::Balance { .. }))
        );
        let graph_status = deferred_graph_edit_applying_status(pending.request.as_ref());
        if (sample_drop && !self.pending_sample_drop_matches(&pending.request))
            || (time_duplicate && !self.pending_time_duplicate_matches(&pending.request))
            || (loop_region && !self.pending_loop_matches(&pending.request))
            || (clip_play_start && !self.pending_clip_loop_matches(&pending.request))
            || (mixer_control
                && self.tracks.gain_controls.has_queued_recovery()
                && !self.pending_mixer_edit_matches(&pending.request))
        {
            return;
        }
        let refusal_error = if time_duplicate && !self.pending_time_duplicate_intent_current() {
            Some("edit canceled · time selection changed during audio recovery")
        } else if pending.context.project_generation != self.project_generation
            || self
                .state
                .as_ref()
                .is_none_or(|state| state.revision != pending.context.editor_revision)
        {
            Some("edit canceled · project changed during audio recovery")
        } else if (sample_drop
            || time_duplicate
            || loop_region
            || clip_play_start
            || remove_device
            || toggle_bypass
            || mixer_control
            || graph_edit)
            && self.edit_pending()
        {
            // A worker edit without an installed reply can already have
            // changed the captured revision for these unversioned requests.
            Some("edit canceled · project work pending during audio recovery")
        } else if self.has_output_fault_requiring_recovery() {
            Some("audio output failed during recovery · edit was canceled")
        } else {
            None
        };
        if let Some(message) = refusal_error {
            self.error = Some(message.into());
            if loop_region {
                self.loop_state_installed(false);
            }
            if mixer_control {
                self.retire_deferred_mixer_edit();
            }
            self.retire_unsubmitted_request(&pending.request, Some(message));
            return;
        }
        if matches!(
            pending.request.as_ref(),
            Request::Edit(command)
                if matches!(
                    command.as_clip(),
                    Some(ClipCommand::ResizeAudioClipView { .. })
                )
        ) {
            self.mark_replayed_trim(&pending.request);
            self.mark_replayed_clip_loop(&pending.request);
        }
        let mut stranded_reconcile_note: Option<&'static str> = None;
        if let Some(stranded) = pending.stranded_gesture
            && stranded.had_stranded_commit
        {
            match (self.state.as_ref(), stranded.reconcilable) {
                (Some(state), Some(snapshot)) if snapshot.manual_edit => {
                    match hex_session::device_gesture::reconcile_command_for_project(
                        &state.project,
                        snapshot,
                    ) {
                        Ok(Some(command)) => {
                            if !self.enqueue_request(Request::Edit(command), false) {
                                stranded_reconcile_note = Some(
                                    "interrupted parameter edit could not be restored · audio restarted",
                                );
                            }
                        }
                        Ok(None) => {
                            stranded_reconcile_note = Some(if stranded.is_plugin {
                                "interrupted plug-in parameter edit was not saved · audio restarted"
                            } else {
                                "interrupted parameter edit was not saved · audio restarted"
                            });
                        }
                        Err(_) => {
                            stranded_reconcile_note = Some(
                                "interrupted parameter edit could not be restored · audio restarted",
                            );
                        }
                    }
                }
                (Some(_), Some(_)) => {}
                _ => {
                    stranded_reconcile_note = Some(if stranded.is_plugin {
                        "interrupted plug-in parameter edit was not saved · audio restarted"
                    } else {
                        "interrupted parameter edit was not saved · audio restarted"
                    });
                }
            }
        }
        if self.enqueue_request(*pending.request, false) {
            self.status = if sample_drop {
                "importing sample to arrangement".into()
            } else if time_duplicate {
                "duplicating time".into()
            } else if loop_region {
                "applying loop".into()
            } else if clip_play_start {
                "applying play start".into()
            } else if remove_device {
                "removing device".into()
            } else if toggle_bypass {
                "updating device bypass".into()
            } else if mixer_control {
                if is_pan {
                    "updating pan".into()
                } else {
                    "updating volume".into()
                }
            } else if plugin_effect {
                "adding plug-in".into()
            } else if graph_edit {
                graph_status.into()
            } else {
                "adding device".into()
            };
        } else if loop_region {
            self.loop_state_installed(false);
        } else if mixer_control {
            self.retire_deferred_mixer_edit();
        }
        if let Some(note) = stranded_reconcile_note
            && self.error.is_none()
        {
            self.error = Some(note.into());
        }
    }
}
