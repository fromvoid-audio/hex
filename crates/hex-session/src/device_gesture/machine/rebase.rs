//! Rebase active gesture overlays across external canonical session edits.
use super::*;

impl GestureMachine {
    /// Rebase a still-active overlay after an independent canonical edit. If
    /// that edit removes its target or makes the overlay invalid, retire only
    /// the overlay; the successful canonical edit and history remain intact.
    pub fn rebase(
        &mut self,
        session: &mut Session,
        previous: Option<&Arc<PreparedRevision>>,
        generation: u64,
    ) -> Option<GestureOutcome> {
        let active = self.snapshot()?;
        if active.plugin_value.is_some() {
            return self.rebase_prepared(session, previous, &mut |_, _| {
                Err(SessionError::PluginSourceLost(
                    "plugin gesture requires its original native host".into(),
                ))
            });
        }
        let result = self.checked_active(session, active.key).and_then(|_| {
            if active.track_gains.is_some()
                || active.creation.is_some()
                || active.manual_edit
                    && matches!(
                        active.target,
                        GestureTarget::DeviceParameter { .. }
                            | GestureTarget::DeviceParameterPair { .. }
                            | GestureTarget::DeviceParameterSnapshot { .. }
                    )
            {
                session.preview_mix_command(
                    command_for_snapshot(session, active)?,
                    previous.map(Arc::as_ref),
                )
            } else if let Some(parameters) = active.parameters {
                let GestureTarget::DeviceParameterSnapshot { device } = active.target else {
                    return Err(SessionError::Invalid("snapshot target changed"));
                };
                session.preview_device_snapshot(device, &parameters, previous.map(Arc::as_ref))
            } else if let Some(second) = active.secondary_value {
                preview_pair_target(
                    session,
                    active.target,
                    ParameterPairValue {
                        first: active.value,
                        second,
                    },
                    previous.map(Arc::as_ref),
                )
            } else {
                preview_target(
                    session,
                    active.target,
                    active.value,
                    previous.map(Arc::as_ref),
                )
            }
        });
        match result {
            Ok((project, prepared)) => {
                if let Some(current) = self.active.as_mut()
                    && matches!(
                        current.snapshot.target,
                        GestureTarget::DeviceParameterPair { .. }
                    )
                    && current.snapshot.manual_edit
                    && current.snapshot.sequence > 0
                {
                    current.accepted_pair_preview =
                        Some(AcceptedPairPreview::capture(session, previous));
                }
                Some(GestureOutcome {
                    ack: GestureAck {
                        preview_retained: false,
                        source_lost: false,
                        key: active.key,
                        phase: GesturePhase::Change,
                        sequence: active.sequence,
                        accepted: true,
                        reason: None,
                    },
                    playback: Some(prepared),
                    preview_project: Some(project),
                    canonical_changed: false,
                })
            }
            Err(error) => {
                let mut result = self.handle(
                    session,
                    GestureRequest::Cancel { key: active.key },
                    previous,
                    generation,
                );
                result.ack.reason = Some(hex_storage::text::lowercase_outside_verbatim(
                    &error.to_string(),
                ));
                Some(result)
            }
        }
    }

    pub(crate) fn rebase_prepared(
        &mut self,
        session: &mut Session,
        previous: Option<&Arc<PreparedRevision>>,
        prepare: &mut impl FnMut(&mut Session, GesturePreparation) -> PreparedGesture,
    ) -> Option<GestureOutcome> {
        let active = self.snapshot()?;
        let plugin = active.plugin_value.is_some();
        let result = self
            .checked_active(session, active.key)
            .and_then(|_| {
                prepare(
                    session,
                    if plugin {
                        GesturePreparation::Plugin(PluginGesturePreparation::Preview(active))
                    } else {
                        GesturePreparation::Preview(active)
                    },
                )
            })
            .and_then(|prepared| {
                if prepared.is_none() && !plugin {
                    Err(SessionError::Invalid(
                        "gesture preview produced no revision",
                    ))
                } else {
                    Ok(prepared)
                }
            });
        match result {
            Ok(prepared) => {
                if let Some(current) = self.active.as_mut()
                    && matches!(
                        current.snapshot.target,
                        GestureTarget::DeviceParameterPair { .. }
                    )
                    && current.snapshot.manual_edit
                    && current.snapshot.sequence > 0
                {
                    current.accepted_pair_preview =
                        Some(AcceptedPairPreview::capture(session, previous));
                }
                let (project, playback) = match prepared {
                    Some((project, playback)) => (Some(project), Some(playback)),
                    None => (None, None),
                };
                Some(GestureOutcome {
                    ack: GestureAck {
                        preview_retained: false,
                        source_lost: false,
                        key: active.key,
                        phase: GesturePhase::Change,
                        sequence: active.sequence,
                        accepted: true,
                        reason: None,
                    },
                    playback,
                    preview_project: (!plugin).then_some(project).flatten(),
                    canonical_changed: false,
                })
            }
            Err(error) if plugin && !matches!(error, SessionError::PluginSourceLost(_)) => {
                // The independent canonical publication can retain this same
                // native instance. A temporary validation refusal cannot erase
                // its admitted SDK preview or pretend the source disappeared.
                Some(GestureOutcome {
                    ack: GestureAck {
                        preview_retained: false,
                        source_lost: false,
                        key: active.key,
                        phase: GesturePhase::Change,
                        sequence: active.sequence,
                        accepted: false,
                        reason: Some(error.to_string()),
                    },
                    playback: None,
                    preview_project: None,
                    canonical_changed: false,
                })
            }
            Err(error) => {
                // The caller has already accepted an independent canonical graph, so its normal
                // publication retires this invalid overlay. Never claim that edit rolled back.
                self.active = None;
                Some(GestureOutcome {
                    ack: GestureAck {
                        preview_retained: false,
                        source_lost: plugin,
                        key: active.key,
                        phase: GesturePhase::Cancel,
                        sequence: 0,
                        accepted: false,
                        reason: Some(error.to_string()),
                    },
                    playback: previous.cloned(),
                    preview_project: None,
                    canonical_changed: false,
                })
            }
        }
    }
}
