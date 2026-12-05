//! Resolution of retained native-source and source-utility edits.
use super::*;

impl WorkerLoop {
    pub(super) fn resolve_native_source_edit(
        &self,
        request: &Request,
    ) -> Option<Result<Command, String>> {
        let WorkerLoopCore {
            doc:
                CoreDocumentState {
                    session,
                    revision,
                    project_generation,
                    ..
                },
            devices:
                CoreDeviceState {
                    device_gesture,
                    tuning_gesture,
                    pending_sampler_parameter,
                    ..
                },
            ..
        } = &self.core;
        let revision = *revision;
        let project_generation = *project_generation;
        match request {
            Request::CreateRetainedNativeSource {
                project_generation: captured_generation,
                revision: captured_revision,
                type_id,
                name,
            } => Some((|| {
                if *captured_generation != project_generation || *captured_revision != revision {
                    return Err("source creation canceled · project changed".into());
                }
                if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    return Err(
                        "finish or cancel the active gesture before creating a source".into(),
                    );
                }
                let state = hex_engine::default_native_device_state_for_class(
                    hex_engine::NativeDeviceClass::Instrument,
                    **type_id,
                )
                .map_err(|reason| format!("native instrument unavailable · {reason}"))?;
                Ok(Command::from(
                    hex_project::DeviceCommand::CreateNativeSource {
                        name: name.clone(),
                        devices: vec![state],
                        instrument_index: 0,
                    },
                ))
            })()),
            Request::RenameRetainedSource {
                project_generation: captured_generation,
                revision: captured_revision,
                source,
                ..
            }
            | Request::DeleteRetainedSource {
                project_generation: captured_generation,
                revision: captured_revision,
                source,
            } => Some((|| {
                if *captured_generation != project_generation || *captured_revision != revision {
                    return Err("source edit canceled · project changed".into());
                }
                if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    return Err(
                        "finish or cancel the active gesture before editing a source".into(),
                    );
                }
                if session.project().native_source(*source).is_none() {
                    return Err("source edit canceled · source no longer exists".into());
                }
                match &request {
                    Request::RenameRetainedSource { name, .. } => Ok(Command::from(
                        hex_project::DeviceCommand::RenameNativeSource {
                            source: *source,
                            name: name.clone(),
                        },
                    )),
                    Request::DeleteRetainedSource { .. } => Ok(Command::from(
                        hex_project::DeviceCommand::RemoveNativeSource(*source),
                    )),
                    _ => Err("source edit was not resolved".into()),
                }
            })()),
            Request::ChooseNativeSourceReceiver {
                project_generation: captured_generation,
                revision: captured_revision,
                source,
                expected_receiver,
                track,
            } => Some((|| {
                if *captured_generation != project_generation || *captured_revision != revision {
                    return Err("source receiver selection canceled · project changed".into());
                }
                if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    return Err(
                        "finish or cancel the active gesture before choosing a source receiver"
                            .into(),
                    );
                }
                let project = session.project();
                let definition = project
                    .native_source(*source)
                    .ok_or("source receiver selection canceled · source no longer exists")?;
                if definition.receiver() != *expected_receiver {
                    return Err("source receiver selection canceled · receiver changed".into());
                }
                let target = project
                    .track(*track)
                    .ok_or("source receiver selection canceled · track no longer exists")?;
                if target.source_id() != Some(*source) {
                    return Err(
                        "source receiver selection canceled · track is not linked to source".into(),
                    );
                }
                if *expected_receiver == Some(*track) {
                    return Err("source receiver is unchanged".into());
                }
                Ok(Command::from(
                    hex_project::DeviceCommand::SetNativeSourceReceiver {
                        source: *source,
                        track: Some(*track),
                    },
                ))
            })()),
            Request::AppendSourceUtility {
                project_generation: captured_generation,
                revision: captured_revision,
                track,
                source,
                instrument,
            } => Some((|| {
                if *captured_generation != project_generation || *captured_revision != revision {
                    return Err("source effect canceled · project changed".into());
                }
                if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    return Err(
                        "finish or cancel the active gesture before editing a source".into(),
                    );
                }
                let project = session.project();
                if project
                    .track(*track)
                    .is_none_or(|track| track.source_id() != Some(*source))
                {
                    return Err("source effect canceled · track binding changed".into());
                }
                let source = project
                    .native_source(*source)
                    .ok_or("source effect canceled · source no longer exists")?;
                let default_instrument = hex_project::default_instrument_state()
                    .map_err(|_| "source instrument unavailable")?;
                if source.receiver().is_none()
                    || source.instrument().id() != *instrument
                    || source.instrument().state().type_id() != default_instrument.type_id()
                    || source.devices().count() >= hex_project::MAX_SOURCE_DEVICES
                    || source.post_instrument_effects().iter().any(|effect| {
                        effect.state().type_id()
                            != hex_lattice_contract::DeviceTypeId::from_static("hex.utility")
                    })
                {
                    return Err(
                        "source effect canceled · source chain changed or unsupported".into(),
                    );
                }
                let state = hex_engine::default_native_device_state_for_class(
                    hex_engine::NativeDeviceClass::Effect,
                    hex_lattice_contract::DeviceTypeId::from_static("hex.utility"),
                )
                .map_err(|_| "mix is unavailable")?;
                Ok(Command::from(
                    hex_project::DeviceCommand::InsertNestedDevice {
                        parent: *instrument,
                        state,
                    },
                ))
            })()),
            Request::RemoveSourceUtility {
                project_generation: captured_generation,
                revision: captured_revision,
                track,
                source,
                instrument,
                effect,
            } => Some((|| {
                if *captured_generation != project_generation || *captured_revision != revision {
                    return Err("source effect canceled · project changed".into());
                }
                if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    return Err(
                        "finish or cancel the active gesture before editing a source".into(),
                    );
                }
                let project = session.project();
                if project
                    .track(*track)
                    .is_none_or(|track| track.source_id() != Some(*source))
                {
                    return Err("source effect canceled · track binding changed".into());
                }
                let source = project
                    .native_source(*source)
                    .ok_or("source effect canceled · source no longer exists")?;
                let default_instrument = hex_project::default_instrument_state()
                    .map_err(|_| "source instrument unavailable")?;
                let effects = source.post_instrument_effects();
                if source.receiver().is_none()
                    || source.instrument().id() != *instrument
                    || source.instrument().state().type_id() != default_instrument.type_id()
                    || !effects.iter().any(|item| item.id() == *effect)
                    || effects.iter().any(|item| {
                        item.state().type_id()
                            != hex_lattice_contract::DeviceTypeId::from_static("hex.utility")
                    })
                    || source.devices().any(|item| item.parent() == Some(*effect))
                {
                    return Err(
                        "source effect canceled · source chain changed or unsupported".into(),
                    );
                }
                Ok(Command::from(hex_project::DeviceCommand::RemoveDevice(
                    *effect,
                )))
            })()),
            Request::MoveSourceUtility {
                project_generation: captured_generation,
                revision: captured_revision,
                track,
                source,
                instrument,
                effect,
                neighbor,
                direction,
            } => Some((|| {
                if *captured_generation != project_generation || *captured_revision != revision {
                    return Err("source effect canceled · project changed".into());
                }
                if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    return Err(
                        "finish or cancel the active gesture before editing a source".into(),
                    );
                }
                let project = session.project();
                if project
                    .track(*track)
                    .is_none_or(|track| track.source_id() != Some(*source))
                {
                    return Err("source effect canceled · track binding changed".into());
                }
                let definition = project
                    .native_source(*source)
                    .ok_or("source effect canceled · source no longer exists")?;
                let default_instrument = hex_project::default_instrument_state()
                    .map_err(|_| "source instrument unavailable")?;
                let effects = definition.post_instrument_effects();
                if definition.receiver().is_none()
                    || definition.instrument().id() != *instrument
                    || definition.instrument().state().type_id() != default_instrument.type_id()
                    || effects.iter().any(|item| {
                        item.state().type_id()
                            != hex_lattice_contract::DeviceTypeId::from_static("hex.utility")
                    })
                {
                    return Err(
                        "source effect canceled · source chain changed or unsupported".into(),
                    );
                }
                let index = effects
                    .iter()
                    .position(|item| item.id() == *effect)
                    .ok_or("source effect canceled · source chain changed")?;
                let neighbor_index = match direction {
                    SourceUtilityMove::Earlier => index.checked_sub(1),
                    SourceUtilityMove::Later => index.checked_add(1),
                }
                .ok_or("source effect canceled · source chain changed")?;
                let target = effects
                    .get(index)
                    .ok_or("source effect canceled · source chain changed")?;
                let adjacent = effects
                    .get(neighbor_index)
                    .ok_or("source effect canceled · source chain changed")?;
                if adjacent.id() != *neighbor
                    || target.parent() != adjacent.parent()
                    || definition.devices().any(|item| {
                        item.parent() == Some(*effect) || item.parent() == Some(*neighbor)
                    })
                {
                    return Err(
                        "source effect canceled · source chain changed or contains children".into(),
                    );
                }
                let before = match direction {
                    SourceUtilityMove::Earlier => Some(*neighbor),
                    SourceUtilityMove::Later => index
                        .checked_add(2)
                        .and_then(|next| effects.get(next))
                        .map(hex_project::Device::id),
                };
                Ok(Command::from(
                    hex_project::DeviceCommand::MoveNativeSourceDevice {
                        source: *source,
                        device: *effect,
                        before,
                    },
                ))
            })()),
            Request::RebindNativeSource {
                project_generation: captured_generation,
                revision: captured_revision,
                track,
                expected_source,
                source,
            } => Some((|| {
                if *captured_generation != project_generation || *captured_revision != revision {
                    return Err("source assignment canceled · project changed".into());
                }
                if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    return Err(
                        "finish or cancel the active gesture before assigning a source".into(),
                    );
                }
                let project = session.project();
                let target = project
                    .track(*track)
                    .ok_or("source assignment canceled · track no longer exists")?;
                if target.is_group() {
                    return Err("group tracks cannot have an instrument source".into());
                }
                if target.source_id() != *expected_source {
                    return Err("source assignment canceled · track binding changed".into());
                }
                if *expected_source == *source {
                    return Err("source assignment is unchanged".into());
                }
                if source.is_some_and(|id| project.native_source(id).is_none()) {
                    return Err("source assignment canceled · source no longer exists".into());
                }
                if expected_source.is_some_and(|id| {
                    project
                        .native_source(id)
                        .is_some_and(|old| old.receiver() == Some(*track))
                        && project
                            .source_contributors(id)
                            .any(|contributor| contributor.id() != *track)
                }) {
                    return Err("choose another receiver before unlinking a shared source".into());
                }
                Ok(Command::from(hex_project::DeviceCommand::BindTrackSource {
                    track: *track,
                    source: *source,
                }))
            })()),
            Request::BindUnassignedNativeSource {
                project_generation: captured_generation,
                revision: captured_revision,
                track,
                source,
            } => Some(
                if *captured_generation != project_generation || *captured_revision != revision {
                    Err("source assignment canceled · project changed".into())
                } else if pending_sampler_parameter.is_some()
                    || device_gesture.snapshot().is_some()
                    || tuning_gesture.snapshot().is_some()
                {
                    Err("finish or cancel the active gesture before assigning a source".into())
                } else if session.project().track(*track).is_none() {
                    Err("source assignment canceled · track no longer exists".into())
                } else if session
                    .project()
                    .track(*track)
                    .is_some_and(|track| track.source_id().is_some())
                {
                    Err("source assignment canceled · track already has a source".into())
                } else if session.project().native_source(*source).is_none() {
                    Err("source assignment canceled · source no longer exists".into())
                } else {
                    Ok(Command::from(hex_project::DeviceCommand::BindTrackSource {
                        track: *track,
                        source: Some(*source),
                    }))
                },
            ),
            _ => None,
        }
    }
}
