//! Begin transitions across track-gain, snapshot, and scalar/pair gesture families.
use super::*;

impl GestureMachine {
    pub(super) fn apply_begin_track_gains(
        &mut self,
        session: &Session,
        key: GestureKey,
        generation: u64,
        group: hex_project::RelativeTrackGains,
    ) -> Result<(), SessionError> {
        if self.active.is_some()
            || self
                .last_key
                .is_some_and(|last| last.generation == generation && key.token <= last.token)
        {
            return Err(SessionError::Invalid(
                "selected gain gesture is active or stale",
            ));
        }
        group.validate_current(session.project())?;
        self.active = Some(Active {
            snapshot: GestureSnapshot {
                touched_parameters: TouchedParameters::default(),
                manual_edit: false,
                key,
                target: GestureTarget::TrackGains {
                    track: group.anchor(),
                },
                sequence: 0,
                value: ParameterValue::Float(group.anchor_gain()),
                secondary_value: None,
                parameters: None,
                creation: None,
                track_gains: Some(group),
                plugin_value: None,
            },
            kind: ActiveKind::TrackGains,
            creation_origin: None,
            origin_parameters: None,
            state_origin: None,
            plugin_initial: None,
            accepted_pair_preview: None,
        });
        self.last_key = Some(key);
        Ok(())
    }

    pub(super) fn apply_begin_snapshot(
        &mut self,
        session: &Session,
        key: GestureKey,
        generation: u64,
        device: DeviceId,
        snapshot: DeviceParameterSnapshot,
    ) -> Result<(), SessionError> {
        if self.active.is_some()
            || self
                .last_key
                .is_some_and(|last| last.generation == generation && key.token <= last.token)
        {
            return Err(SessionError::Invalid("snapshot gesture is active or stale"));
        }
        let class = session.native_device_class(device)?;
        let state = session
            .project()
            .device(device)
            .ok_or(SessionError::Invalid("device no longer exists"))?
            .state();
        // Read canonical values rather than trusting caller's begin values.
        let mut entries = [(ParameterId::from_static(1), ParameterValue::Float(0.0)); 64];
        for (index, &(id, _)) in snapshot.entries().iter().enumerate() {
            entries[index] = (
                id,
                hex_engine::native_device_parameter_for_class(class, state, id)?,
            );
        }
        let initial = DeviceParameterSnapshot::new(&entries[..snapshot.entries().len()])
            .map_err(|_| SessionError::Invalid("invalid snapshot parameters"))?;
        // Validate caller values before accepting ownership, without publication.
        hex_engine::patch_native_device_snapshot_for_class(class, state, &snapshot)?;
        self.active = Some(Active {
            snapshot: GestureSnapshot {
                track_gains: None,
                touched_parameters: crate::device_gesture::TouchedParameters::default(),
                manual_edit: false,
                key,
                target: GestureTarget::DeviceParameterSnapshot { device },
                sequence: 0,
                value: ParameterValue::Float(0.0),
                secondary_value: None,
                parameters: Some(initial),
                creation: None,
                plugin_value: None,
            },
            kind: ActiveKind::Device {
                class,
                type_id: state.type_id(),
            },
            creation_origin: None,
            origin_parameters: Some(initial),
            state_origin: None,
            plugin_initial: None,
            accepted_pair_preview: None,
        });
        self.last_key = Some(key);
        Ok(())
    }

    pub(super) fn apply_begin_target(
        &mut self,
        session: &Session,
        key: GestureKey,
        generation: u64,
        target: GestureTarget,
    ) -> Result<(), SessionError> {
        if self.active.is_some() {
            return Err(SessionError::Invalid("another device gesture is active"));
        }
        if self
            .last_key
            .is_some_and(|last| last.generation == generation && key.token <= last.token)
        {
            return Err(SessionError::Invalid("device gesture token is stale"));
        }
        let (kind, value, secondary_value) = match target {
            GestureTarget::TrackGains { .. }
            | GestureTarget::DeviceParameterSnapshot { .. }
            | GestureTarget::EqNodeCreation { .. } => {
                return Err(SessionError::Invalid(
                    "snapshot gesture requires initial parameters",
                ));
            }
            GestureTarget::PluginParameter { .. } => {
                return Err(SessionError::Invalid(
                    "plugin gesture requires source context",
                ));
            }
            GestureTarget::DeviceParameter { device, parameter } => {
                let class = session.native_device_class(device)?;
                let device_state = session
                    .project()
                    .device(device)
                    .ok_or(SessionError::Invalid("device no longer exists"))?;
                let value = hex_engine::native_device_parameter_for_class(
                    class,
                    device_state.state(),
                    parameter,
                )?;
                (
                    ActiveKind::Device {
                        class,
                        type_id: device_state.state().type_id(),
                    },
                    value,
                    None,
                )
            }
            GestureTarget::PadFilter { device, pad, slot } => {
                use hex_devices::filter::parameter::{CUTOFF, RESONANCE};
                let child = preparation::pad_filter(session.project(), device, pad, slot)?;
                (
                    ActiveKind::PadFilter,
                    hex_engine::native_device_parameter(&child, CUTOFF)?,
                    Some(hex_engine::native_device_parameter(&child, RESONANCE)?),
                )
            }
            GestureTarget::DeviceParameterPair {
                device,
                first,
                second,
            } => {
                if first == second {
                    return Err(SessionError::Invalid(
                        "paired device gesture needs distinct parameters",
                    ));
                }
                let class = session.native_device_class(device)?;
                let device_state = session
                    .project()
                    .device(device)
                    .ok_or(SessionError::Invalid("device no longer exists"))?;
                let first_value = hex_engine::native_device_parameter_for_class(
                    class,
                    device_state.state(),
                    first,
                )?;
                let second_value = hex_engine::native_device_parameter_for_class(
                    class,
                    device_state.state(),
                    second,
                )?;
                (
                    ActiveKind::Device {
                        class,
                        type_id: device_state.state().type_id(),
                    },
                    first_value,
                    Some(second_value),
                )
            }
            GestureTarget::MainGain => {
                require_resident_mix(session)?;
                (
                    ActiveKind::MainGain,
                    ParameterValue::Float(session.project().master_gain()),
                    None,
                )
            }
            GestureTarget::TrackBalance { track } => (
                ActiveKind::TrackBalance,
                ParameterValue::Float(static_track_balance(session, track)?),
                None,
            ),
            GestureTarget::ReturnGain { return_track } => (
                ActiveKind::ReturnGain,
                ParameterValue::Float(static_return_gain(session, return_track)?),
                None,
            ),
            GestureTarget::TrackGain { track } => (
                ActiveKind::TrackGain,
                ParameterValue::Float(static_track_gain(session, track)?),
                None,
            ),
            GestureTarget::ReturnSend {
                track,
                return_track,
            } => {
                let source = session
                    .project()
                    .track(track)
                    .ok_or(SessionError::Invalid("return send source no longer exists"))?;
                if !session
                    .project()
                    .return_tracks()
                    .iter()
                    .any(|candidate| candidate.id() == return_track)
                {
                    return Err(SessionError::Invalid("return send target no longer exists"));
                }
                let gain = source
                    .sends()
                    .iter()
                    .find(|send| send.return_track() == return_track)
                    .map_or(0.0, hex_project::SendLevel::gain);
                (ActiveKind::ReturnSend, ParameterValue::Float(gain), None)
            }
        };
        self.active = Some(Active {
            snapshot: GestureSnapshot {
                track_gains: None,
                touched_parameters: crate::device_gesture::TouchedParameters::default(),
                manual_edit: false,
                key,
                target,
                sequence: 0,
                value,
                secondary_value,
                parameters: None,
                creation: None,
                plugin_value: None,
            },
            kind,
            creation_origin: None,
            origin_parameters: None,
            state_origin: None,
            plugin_initial: None,
            accepted_pair_preview: None,
        });
        self.last_key = Some(key);
        Ok(())
    }
}
