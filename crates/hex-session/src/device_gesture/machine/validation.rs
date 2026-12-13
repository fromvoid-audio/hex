//! Active gesture key and canonical-target validation.
use super::*;

impl GestureMachine {
    pub(in crate::device_gesture) fn checked_key(
        &self,
        key: GestureKey,
    ) -> Result<GestureSnapshot, SessionError> {
        self.snapshot()
            .filter(|active| active.key == key)
            .ok_or(SessionError::Invalid("device gesture is no longer active"))
    }
    pub(in crate::device_gesture) fn checked_active(
        &self,
        session: &Session,
        key: GestureKey,
    ) -> Result<GestureSnapshot, SessionError> {
        let snapshot = self.checked_key(key)?;
        let active = self
            .active
            .as_ref()
            .ok_or(SessionError::Invalid("device gesture is no longer active"))?;
        match (snapshot.target, active.kind) {
            (GestureTarget::PadFilter { device, pad, slot }, ActiveKind::PadFilter) => {
                preparation::pad_filter(session.project(), device, pad, slot)?;
            }
            (GestureTarget::EqNodeCreation { device }, ActiveKind::Device { class, .. }) => {
                self.validate_creation_origin(session, snapshot, device)?;
                if session.native_device_class(device)? != class {
                    return Err(SessionError::Invalid(
                        "eq creation target changed native class",
                    ));
                }
            }
            (GestureTarget::MainGain, ActiveKind::MainGain) => {
                require_resident_mix(session)?;
            }
            (GestureTarget::TrackBalance { track }, ActiveKind::TrackBalance) => {
                static_track_balance(session, track)?;
            }
            (GestureTarget::ReturnGain { return_track }, ActiveKind::ReturnGain) => {
                static_return_gain(session, return_track)?;
            }
            (GestureTarget::TrackGains { track }, ActiveKind::TrackGains) => {
                let group = snapshot
                    .track_gains
                    .filter(|group| group.anchor() == track)
                    .ok_or(SessionError::Invalid("selected gain cohort changed"))?;
                group.validate_current(session.project())?;
            }
            (GestureTarget::TrackGain { track }, ActiveKind::TrackGain) => {
                static_track_gain(session, track)?;
            }
            (
                GestureTarget::DeviceParameterSnapshot { device },
                ActiveKind::Device { class, type_id },
            ) => {
                let state = session
                    .project()
                    .device(device)
                    .filter(|device| device.state().type_id() == type_id)
                    .ok_or(SessionError::Invalid(
                        "device gesture target was removed or replaced",
                    ))?
                    .state();
                if session.native_device_class(device)? != class {
                    return Err(SessionError::Invalid(
                        "device gesture target changed native class",
                    ));
                }
                for &(id, _) in snapshot
                    .parameters
                    .ok_or(SessionError::Invalid("missing snapshot parameters"))?
                    .entries()
                {
                    hex_engine::native_device_parameter_for_class(class, state, id)?;
                }
            }

            (
                GestureTarget::DeviceParameter { device, parameter },
                ActiveKind::Device { class, type_id },
            ) => {
                let device_state = session
                    .project()
                    .device(device)
                    .filter(|device| device.state().type_id() == type_id)
                    .ok_or(SessionError::Invalid(
                        "device gesture target was removed or replaced",
                    ))?;
                if session.native_device_class(device)? != class {
                    return Err(SessionError::Invalid(
                        "device gesture target changed native class",
                    ));
                }
                hex_engine::native_device_parameter_for_class(
                    class,
                    device_state.state(),
                    parameter,
                )?;
            }
            (
                GestureTarget::DeviceParameterPair {
                    device,
                    first,
                    second,
                },
                ActiveKind::Device { class, type_id },
            ) => {
                let device_state = session
                    .project()
                    .device(device)
                    .filter(|device| device.state().type_id() == type_id)
                    .ok_or(SessionError::Invalid(
                        "device gesture target was removed or replaced",
                    ))?;
                if first == second || session.native_device_class(device)? != class {
                    return Err(SessionError::Invalid(
                        "paired device gesture target changed",
                    ));
                }
                hex_engine::native_device_parameter_for_class(class, device_state.state(), first)?;
                hex_engine::native_device_parameter_for_class(class, device_state.state(), second)?;
            }
            (
                GestureTarget::ReturnSend {
                    track,
                    return_track,
                },
                ActiveKind::ReturnSend,
            ) => {
                if session.project().track(track).is_none() {
                    return Err(SessionError::Invalid("return send source was removed"));
                }
                if !session
                    .project()
                    .return_tracks()
                    .iter()
                    .any(|candidate| candidate.id() == return_track)
                {
                    return Err(SessionError::Invalid("return send target was removed"));
                }
            }
            (GestureTarget::PluginParameter { device, .. }, ActiveKind::Plugin { .. }) => {
                let origin = active
                    .state_origin
                    .as_ref()
                    .ok_or(SessionError::Invalid("plugin gesture origin is missing"))?;
                if snapshot.plugin_value.is_none()
                    || session
                        .project()
                        .device(device)
                        .is_none_or(|device| !device.state().processing_eq(origin))
                {
                    return Err(SessionError::PluginSourceLost(
                        "plugin gesture target was removed or replaced".into(),
                    ));
                }
            }
            _ => return Err(SessionError::Invalid("numeric gesture target changed kind")),
        }
        Ok(snapshot)
    }
}
