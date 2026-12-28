//! Storage quoting, touch counting, and automation envelope preparation.

use super::*;

pub(crate) fn quote(device: &hex_project::Device) -> Result<usize, crate::AudioStorageError> {
    quote_with_input(device, None)
}
/// Persistent flat backing for retained target eligibility and optional arming.
/// Unread targets keep zero-point base-fallback metadata; a missing live provider
/// adds one ID/metadata slot. A host input arm adds neither.
pub(crate) fn quote_with_input(
    device: &hex_project::Device,
    input: Option<NativeParameterInputTarget>,
) -> Result<usize, crate::AudioStorageError> {
    quote_with_inputs_and_external(device, input, &[])
}
pub(crate) fn quote_with_inputs_and_external(
    device: &hex_project::Device,
    input: Option<NativeParameterInputTarget>,
    external: &[NativeParameterInputTarget],
) -> Result<usize, crate::AudioStorageError> {
    let (provider, host, points, _) = counts_with_external(device, input, external)?;
    hex_lattice::PreparedParameterAutomation::quoted_storage_bytes_with_host(provider, host, points)
        .and_then(|bytes| {
            bytes.checked_add(
                hex_lattice::PreparedParameterAutomation::quoted_touch_storage_bytes(
                    reading_touch_count(device),
                )?,
            )
        })
        .ok_or(crate::AudioStorageError::Overflow)
}
/// Additional temporary old-vector backing while unread targets, live input or
/// external targets add fallback slots. Points/touch buffers are not duplicated;
/// the final union bounds old ID/metadata vectors during sequential insertion.
/// The normalized/compiled point vectors are not duplicated by insertion.
pub(crate) fn input_construction_growth_overlap(
    device: &hex_project::Device,
    input: Option<NativeParameterInputTarget>,
) -> Result<usize, crate::AudioStorageError> {
    input_and_external_growth_overlap(device, input, &[])
}
pub(crate) fn input_and_external_growth_overlap(
    device: &hex_project::Device,
    input: Option<NativeParameterInputTarget>,
    external: &[NativeParameterInputTarget],
) -> Result<usize, crate::AudioStorageError> {
    let (provider, host, _, added_external) = counts_with_external(device, input, external)?;
    if added_external
        || device.playback_automation().iter().any(|lane| {
            !lane.is_reading() && !matches!(lane.target, DeviceAutomationTarget::Vst3 { .. })
        })
    {
        // Any previous vector during sequential insertion is no larger than
        // the final union. This bound covers its overlap with the new backing.
        return hex_lattice::PreparedParameterAutomation::quoted_storage_bytes_with_host(
            provider, host, 0,
        )
        .ok_or(crate::AudioStorageError::Overflow);
    }
    if !input_needs_provider_fallback(device, input)? {
        return Ok(0);
    }
    let (provider, host, _) = prepared_counts(device)?;
    hex_lattice::PreparedParameterAutomation::quoted_storage_bytes_with_host(provider, host, 0)
        .ok_or(crate::AudioStorageError::Overflow)
}

// A native device can expose its provider descriptors and three host controls.
// Check only its own keys, without allocating or scanning the whole project's
// preceding targets for every parameter. Preserve input order for preparation.
pub(super) const MAX_DEVICE_TARGETS: usize = hex_lattice_contract::MAX_PARAMETERS_PER_DEVICE + 3;

fn device_targets(
    device: hex_project::DeviceId,
    external: &[NativeParameterInputTarget],
) -> Result<impl Iterator<Item = &NativeParameterInputTarget>, crate::AudioStorageError> {
    let matching = external
        .iter()
        .filter(move |target| target.device == device);
    if external.is_empty() {
        return Ok(matching);
    }
    let mut keys = [DeviceAutomationTarget::HostBypass; MAX_DEVICE_TARGETS];
    let mut count = 0;
    for target in matching.clone() {
        let slot = keys
            .get_mut(count)
            .ok_or(crate::AudioStorageError::Capacity)?;
        *slot = target.target;
        count += 1;
    }
    let keys = &mut keys[..count];
    keys.sort_unstable();
    if keys.windows(2).any(|pair| pair[0] == pair[1]) {
        return Err(crate::AudioStorageError::SourceMismatch);
    }
    Ok(matching)
}

fn recorded_targets(
    device: hex_project::DeviceId,
    external: &[NativeParameterInputTarget],
) -> Result<impl Iterator<Item = &NativeParameterInputTarget>, Invalid> {
    device_targets(device, external).map_err(|error| match error {
        crate::AudioStorageError::Capacity => Invalid("recorded parameter target limit exceeded"),
        _ => Invalid("duplicate recorded automation target"),
    })
}

fn counts_with_external(
    device: &hex_project::Device,
    input: Option<NativeParameterInputTarget>,
    external: &[NativeParameterInputTarget],
) -> Result<(usize, usize, usize, bool), crate::AudioStorageError> {
    let (mut provider, mut host, points) = prepared_counts(device)?;
    let live_fallback = input_needs_provider_fallback(device, input)?;
    provider = provider
        .checked_add(usize::from(live_fallback))
        .ok_or(crate::AudioStorageError::Overflow)?;
    let mut added_external = false;
    for target in device_targets(device.id(), external)? {
        if target.device_type != device.state().type_id() {
            return Err(crate::AudioStorageError::SourceMismatch);
        }
        if device
            .playback_automation()
            .iter()
            .any(|lane| lane.target == target.target)
            || (live_fallback
                && input.is_some_and(|live| {
                    live.device == target.device && live.target == target.target
                }))
        {
            continue;
        }
        if target.target.provider_parameter().is_some() {
            provider = provider
                .checked_add(1)
                .ok_or(crate::AudioStorageError::Overflow)?;
        } else {
            host = host
                .checked_add(1)
                .ok_or(crate::AudioStorageError::Overflow)?;
        }
        added_external = true;
    }
    Ok((provider, host, points, added_external))
}
fn input_needs_provider_fallback(
    device: &hex_project::Device,
    input: Option<NativeParameterInputTarget>,
) -> Result<bool, crate::AudioStorageError> {
    let Some(input) = input.filter(|input| input.device == device.id()) else {
        return Ok(false);
    };
    if input.device_type != device.state().type_id() {
        return Err(crate::AudioStorageError::SourceMismatch);
    }
    Ok(input.target.provider_parameter().is_some()
        && !device
            .playback_automation()
            .iter()
            .any(|lane| lane.target == input.target))
}
fn reading_touch_count(device: &hex_project::Device) -> usize {
    device
        .reading_automation()
        .map(|lane| lane.touch.len())
        .sum()
}

fn prepared_counts(
    device: &hex_project::Device,
) -> Result<(usize, usize, usize), crate::AudioStorageError> {
    let points = device
        .reading_automation()
        .try_fold(0usize, |sum, lane| sum.checked_add(lane.point_count()))
        .ok_or(crate::AudioStorageError::Overflow)?;
    // Foreign programs retain their separate preflight/representation. Native
    // and host metadata remains eligible even while its authored data is muted.
    let eligible = || {
        device.playback_automation().iter().filter(|lane| {
            lane.is_reading() || !matches!(lane.target, DeviceAutomationTarget::Vst3 { .. })
        })
    };
    let provider = eligible().filter(|lane| !lane.target.is_host()).count();
    Ok((provider, eligible().count() - provider, points))
}
#[cfg(test)]
pub(crate) fn prepare(
    device: &hex_project::Device,
) -> Result<hex_lattice::PreparedParameterAutomation, Invalid> {
    let registry =
        hex_devices::native_registry().map_err(|_| Invalid("native effect registry is invalid"))?;
    prepare_with_registry(device, &registry)
}
#[cfg(test)]
pub(crate) fn prepare_with_registry(
    device: &hex_project::Device,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
) -> Result<hex_lattice::PreparedParameterAutomation, Invalid> {
    prepare_with_registry_and_input(device, registry, None)
}
/// Prepare reading envelopes first, then arm only the matching canonical
/// device. Provider fallback insertion adds one ID/opaque lane and zero points
/// when no reading lane exists. Budget callers must charge that slot plus the
/// old ID/metadata growth overlap returned before arm_provider_input; host-only
/// arming adds inline target metadata and never invents a provider runtime.
#[cfg(test)]
pub(crate) fn prepare_with_registry_and_input(
    device: &hex_project::Device,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
    input: Option<NativeParameterInputTarget>,
) -> Result<hex_lattice::PreparedParameterAutomation, Invalid> {
    prepare_with_registry_inputs_and_external(device, registry, input, &[])
}

/// Compile the factory's retained target union with reading data and one separate
/// live-input arm. External targets only add reading slots; they do not arm a
/// gesture, add authored points or own a source. Budget callers must account
/// for each missing slot and transient vector growth before using this path.
#[cfg(test)]
pub(crate) fn prepare_with_registry_inputs_and_external(
    device: &hex_project::Device,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
    input: Option<NativeParameterInputTarget>,
    external: &[NativeParameterInputTarget],
) -> Result<hex_lattice::PreparedParameterAutomation, Invalid> {
    prepare_with_reading_routes(
        device,
        registry,
        input,
        external,
        false,
        &crate::serial_effect_power::EffectiveBypassAutomation::Unchanged,
    )
}

pub(crate) fn prepare_with_registry_inputs_external_and_bypass(
    device: &hex_project::Device,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
    input: Option<NativeParameterInputTarget>,
    external: &[NativeParameterInputTarget],
    bypass_override: &crate::serial_effect_power::EffectiveBypassAutomation,
) -> Result<hex_lattice::PreparedParameterAutomation, Invalid> {
    prepare_with_reading_routes(device, registry, input, external, false, bypass_override)
}

pub(crate) fn prepare_closed_effect_with_bypass(
    device: &hex_project::Device,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
    input: Option<NativeParameterInputTarget>,
    bypass_override: &crate::serial_effect_power::EffectiveBypassAutomation,
) -> Result<hex_lattice::PreparedParameterAutomation, Invalid> {
    prepare_with_reading_routes(device, registry, input, &[], true, bypass_override)
}

/// Prepare only external parameter/host slots (e.g. DAW-wide peer modulation)
/// without reading authored automation envelopes when the owning chain's
/// console automation mode is `Off`.
pub(crate) fn prepare_external_only(
    device: &hex_project::Device,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
    external: &[NativeParameterInputTarget],
) -> Result<hex_lattice::PreparedParameterAutomation, Invalid> {
    let mut program = hex_lattice::PreparedParameterAutomation::default();
    for target in recorded_targets(device.id(), external)? {
        if target.device_type != device.state().type_id()
            || !target_supported(registry, device.state(), target.target)
        {
            return Err(Invalid(
                "recorded parameter target changed or is unsupported",
            ));
        }
        match target.target {
            DeviceAutomationTarget::Parameter(parameter) => {
                let (descriptor, semantics) = provider_description(device, registry, parameter)?;
                program
                    .prepare_external_provider(descriptor, semantics)
                    .map_err(|_| Invalid("recorded parameter preparation exceeds its budget"))?;
            }
            host => program
                .prepare_external_host(host)
                .map_err(|_| Invalid("recorded host parameter target is invalid"))?,
        }
    }
    Ok(program)
}

fn prepare_with_reading_routes(
    device: &hex_project::Device,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
    input: Option<NativeParameterInputTarget>,
    external: &[NativeParameterInputTarget],
    foreign_preflighted: bool,
    bypass_override: &crate::serial_effect_power::EffectiveBypassAutomation,
) -> Result<hex_lattice::PreparedParameterAutomation, Invalid> {
    let mut program =
        prepare_envelopes_with_registry(device, registry, foreign_preflighted, bypass_override)?;
    // Reading selects values; retained targets keep the same prepared family,
    // latency and resource promise through Base/Authored changes. Existing
    // base-fallback slots hold metadata without points, a clock or a live arm.
    for lane in device
        .playback_automation()
        .iter()
        .filter(|lane| !lane.is_reading())
    {
        match lane.target {
            DeviceAutomationTarget::Parameter(parameter) => {
                let (descriptor, semantics) = provider_description(device, registry, parameter)?;
                program
                    .prepare_external_provider(descriptor, semantics)
                    .map_err(|_| {
                        Invalid("retained native target preparation exceeds its budget")
                    })?;
            }
            DeviceAutomationTarget::HostInputGain
            | DeviceAutomationTarget::HostOutputGain
            | DeviceAutomationTarget::HostBypass => {
                if lane.target == DeviceAutomationTarget::HostBypass
                    && !matches!(
                        bypass_override,
                        crate::serial_effect_power::EffectiveBypassAutomation::Unchanged
                    )
                {
                    continue;
                }
                program
                    .prepare_external_host(lane.target)
                    .map_err(|_| Invalid("retained host target preparation exceeds its budget"))?;
            }
            DeviceAutomationTarget::Vst3 { .. } => {}
        }
    }

    if let Some(input) = input.filter(|input| input.device == device.id()) {
        if input.device_type != device.state().type_id()
            || !target_supported(registry, device.state(), input.target)
        {
            return Err(Invalid(
                "native parameter input target changed or is unsupported",
            ));
        }
        match input.target {
            DeviceAutomationTarget::Parameter(parameter) => {
                let (descriptor, semantics) = provider_description(device, registry, parameter)?;
                program
                    .arm_provider_input(descriptor, semantics)
                    .map_err(|_| {
                        Invalid("native parameter input program is invalid or exceeds its budget")
                    })?;
            }
            target => program
                .arm_host_gain_input(target)
                .map_err(|_| Invalid("native host gain input target is invalid"))?,
        }
    }
    for target in recorded_targets(device.id(), external)? {
        if target.device_type != device.state().type_id()
            || !target_supported(registry, device.state(), target.target)
        {
            return Err(Invalid(
                "recorded parameter target changed or is unsupported",
            ));
        }
        match target.target {
            DeviceAutomationTarget::Parameter(parameter) => {
                let (descriptor, semantics) = provider_description(device, registry, parameter)?;
                program
                    .prepare_external_provider(descriptor, semantics)
                    .map_err(|_| {
                        Invalid("recorded parameter program is invalid or exceeds its budget")
                    })?;
            }
            host => program.prepare_external_host(host).map_err(|_| {
                Invalid("recorded host gain program is invalid or exceeds its budget")
            })?,
        }
    }
    Ok(program)
}

fn provider_description(
    device: &hex_project::Device,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
    parameter: ParameterId,
) -> Result<
    (
        hex_lattice_contract::ParameterDescriptor,
        hex_lattice_contract::ParameterSemantics,
    ),
    Invalid,
> {
    let definition = registry
        .definition(device.state().type_id())
        .ok_or(Invalid("native parameter input device is unsupported"))?;
    let state = current_device_state(definition, device.state())
        .map_err(|_| Invalid("native parameter input state migration failed"))?;
    let descriptor = hex_lattice_contract::validated_state_descriptors(definition, &state)
        .map_err(|_| Invalid("native parameter input metadata is invalid"))?
        .into_iter()
        .find(|descriptor| descriptor.id == parameter)
        .ok_or(Invalid("native parameter input parameter no longer exists"))?;
    let semantics =
        hex_lattice_contract::validated_parameter_semantics(definition, &state, parameter)
            .map_err(|_| Invalid("native parameter input semantics are invalid"))?
            .ok_or(Invalid("native parameter input semantics are undeclared"))?;
    Ok((descriptor, semantics))
}
/// Compile a native MIDI processor's reading `HostBypass` and provider parameter
/// automation lanes (plus any recorded touch spans, live armed target, and
/// external recording targets). Returns `Ok(None)` when the processor has no
/// active automation lanes or live recording targets.
pub(crate) fn prepare_midi_processor(
    device: &hex_project::Device,
    registry: &hex_lattice::midi_processor::NativeMidiProcessorRegistry<'_>,
    input: Option<NativeParameterInputTarget>,
    external: &[NativeParameterInputTarget],
) -> Result<Option<hex_lattice::PreparedParameterAutomation>, Invalid> {
    let has_reading = device.reading_automation().next().is_some();
    let matching_input = input.filter(|candidate| candidate.device == device.id());
    let has_external = external
        .iter()
        .any(|candidate| candidate.device == device.id());
    if !has_reading && matching_input.is_none() && !has_external {
        return Ok(None);
    }
    let definition = registry
        .definition(device.state().type_id())
        .ok_or(Invalid(DEVICE_AUTOMATION_PLAYBACK_UNSUPPORTED))?;
    let state = current_device_state(definition, device.state())
        .map_err(|_| Invalid("midi processor automation state migration failed"))?;
    let descriptors = hex_lattice_contract::validated_state_descriptors(definition, &state)
        .map_err(|_| Invalid("midi processor automation parameter metadata is invalid"))?;
    let lookup_provider = |parameter: ParameterId| -> Result<
        (
            hex_lattice_contract::ParameterDescriptor,
            hex_lattice_contract::ParameterSemantics,
        ),
        Invalid,
    > {
        let descriptor = descriptors
            .iter()
            .copied()
            .find(|descriptor| descriptor.id == parameter)
            .ok_or(Invalid(
                "midi processor automation parameter no longer exists",
            ))?;
        let semantics =
            hex_lattice_contract::validated_parameter_semantics(definition, &state, parameter)
                .map_err(|_| Invalid("midi processor automation parameter semantics are invalid"))?
                .filter(|semantics| {
                    semantics.access == hex_lattice_contract::ParameterAccess::ReadWrite
                        && semantics.automation
                            == hex_lattice_contract::ParameterAutomation::DeviceArrangementEnvelope
                })
                .ok_or(Invalid(DEVICE_AUTOMATION_PLAYBACK_UNSUPPORTED))?;
        Ok((descriptor, semantics))
    };

    let count = device
        .reading_automation()
        .try_fold(0usize, |sum, lane| sum.checked_add(lane.point_count()))
        .ok_or(Invalid("midi processor automation point count overflow"))?;
    let mut lanes = Vec::new();
    lanes
        .try_reserve_exact(
            device
                .reading_automation()
                .filter(|lane| lane.target.provider_parameter().is_some())
                .count(),
        )
        .map_err(|_| Invalid("could not reserve midi processor automation lanes"))?;
    let mut host = Vec::new();
    host.try_reserve_exact(
        device
            .reading_automation()
            .filter(|lane| lane.target == DeviceAutomationTarget::HostBypass)
            .count(),
    )
    .map_err(|_| Invalid("could not reserve midi processor host lanes"))?;
    let mut points = Vec::new();
    points
        .try_reserve_exact(count)
        .map_err(|_| Invalid("could not reserve midi processor automation points"))?;
    for lane in device.reading_automation() {
        let start = points.len();
        points.extend(
            lane.points
                .iter()
                .map(|point| hex_lattice::ParameterAutomationPoint {
                    beat_raw: point.beat.raw(),
                    normalized: point.value.get(),
                    step: point.outgoing == hex_project::AutomationInterpolation::Step,
                    curve_tension_millis: point.outgoing.curve_tension_millis(),
                }),
        );
        match lane.target {
            DeviceAutomationTarget::Parameter(parameter) => {
                let (descriptor, semantics) = lookup_provider(parameter)?;
                lanes.push(hex_lattice::ParameterAutomationLane {
                    descriptor,
                    semantics,
                    points: start..points.len(),
                });
            }
            DeviceAutomationTarget::HostBypass => {
                host.push(hex_lattice::HostAutomationLane {
                    target: DeviceAutomationTarget::HostBypass,
                    points: start..points.len(),
                });
            }
            _ => return Err(Invalid(DEVICE_AUTOMATION_PLAYBACK_UNSUPPORTED)),
        }
    }
    let mut touch = Vec::new();
    let touch_count: usize = device
        .reading_automation()
        .map(|lane| lane.touch.len())
        .sum();
    touch
        .try_reserve_exact(touch_count)
        .map_err(|_| Invalid("could not reserve midi processor automation touch spans"))?;
    for lane in device.reading_automation() {
        for span in &lane.touch {
            let start = points.len();
            points.extend(
                span.steps
                    .iter()
                    .map(|step| hex_lattice::ParameterAutomationPoint {
                        beat_raw: step.beat.raw(),
                        normalized: step.value.get(),
                        step: true,
                        curve_tension_millis: 0,
                    }),
            );
            touch.push(hex_lattice::ParameterAutomationTouchSpan {
                target: lane.target,
                start_beat: span.start.raw(),
                end_beat: span.end.raw(),
                points: start..points.len(),
            });
        }
    }
    let mut program = hex_lattice::PreparedParameterAutomation::new_with_host_and_touch(
        lanes, host, points, touch,
    )
    .map_err(|_| Invalid("midi processor automation program is invalid or exceeds its budget"))?;

    if let Some(target) = matching_input {
        if target.device_type != device.state().type_id() {
            return Err(Invalid(
                "midi processor parameter input target changed or is unsupported",
            ));
        }
        match target.target {
            DeviceAutomationTarget::Parameter(parameter) => {
                let (descriptor, semantics) = lookup_provider(parameter)?;
                program
                    .arm_provider_input(descriptor, semantics)
                    .map_err(|_| {
                        Invalid("midi processor parameter input program exceeds its budget")
                    })?;
            }
            DeviceAutomationTarget::HostBypass => {
                program
                    .arm_host_gain_input(DeviceAutomationTarget::HostBypass)
                    .map_err(|_| Invalid("midi processor bypass input target is invalid"))?;
            }
            _ => return Err(Invalid(DEVICE_AUTOMATION_PLAYBACK_UNSUPPORTED)),
        }
    }
    for target in recorded_targets(device.id(), external)? {
        if target.device_type != device.state().type_id() {
            return Err(Invalid(
                "recorded midi processor parameter target changed or is unsupported",
            ));
        }
        match target.target {
            DeviceAutomationTarget::Parameter(parameter) => {
                let (descriptor, semantics) = lookup_provider(parameter)?;
                program
                    .prepare_external_provider(descriptor, semantics)
                    .map_err(|_| {
                        Invalid("recorded midi processor parameter program exceeds its budget")
                    })?;
            }
            DeviceAutomationTarget::HostBypass => {
                program
                    .prepare_external_host(DeviceAutomationTarget::HostBypass)
                    .map_err(|_| Invalid("recorded midi processor bypass target is invalid"))?;
            }
            _ => return Err(Invalid(DEVICE_AUTOMATION_PLAYBACK_UNSUPPORTED)),
        }
    }
    Ok(Some(program))
}

/// Compile only a device's reading `HostBypass` automation lane (plus any
/// recorded touch spans), independent of provider descriptor lookup. Used for
/// MIDI processors and foreign instruments whose provider parameters travel
/// on separate paths.
pub(crate) fn prepare_host_bypass_only(
    device: &hex_project::Device,
) -> Result<Option<hex_lattice::PreparedParameterAutomation>, Invalid> {
    let Some(lane) = device
        .playback_automation_target(DeviceAutomationTarget::HostBypass)
        .filter(|lane| lane.is_reading())
    else {
        return Ok(None);
    };
    let count = lane.point_count();
    let mut points = Vec::new();
    points
        .try_reserve_exact(count)
        .map_err(|_| Invalid("could not reserve bypass automation points"))?;
    points.extend(
        lane.points
            .iter()
            .map(|point| hex_lattice::ParameterAutomationPoint {
                beat_raw: point.beat.raw(),
                normalized: point.value.get(),
                step: point.outgoing == hex_project::AutomationInterpolation::Step,
                curve_tension_millis: point.outgoing.curve_tension_millis(),
            }),
    );
    let host = vec![hex_lattice::HostAutomationLane {
        target: DeviceAutomationTarget::HostBypass,
        points: 0..points.len(),
    }];
    let mut touch = Vec::new();
    touch
        .try_reserve_exact(lane.touch.len())
        .map_err(|_| Invalid("could not reserve bypass automation touch spans"))?;
    for span in &lane.touch {
        let start = points.len();
        points.extend(
            span.steps
                .iter()
                .map(|step| hex_lattice::ParameterAutomationPoint {
                    beat_raw: step.beat.raw(),
                    normalized: step.value.get(),
                    step: true,
                    curve_tension_millis: 0,
                }),
        );
        touch.push(hex_lattice::ParameterAutomationTouchSpan {
            target: DeviceAutomationTarget::HostBypass,
            start_beat: span.start.raw(),
            end_beat: span.end.raw(),
            points: start..points.len(),
        });
    }
    hex_lattice::PreparedParameterAutomation::new_with_host_and_touch(
        Vec::new(),
        host,
        points,
        touch,
    )
    .map(Some)
    .map_err(|_| Invalid("device bypass automation program is invalid or exceeds its budget"))
}

fn prepare_envelopes_with_registry(
    device: &hex_project::Device,
    registry: &hex_lattice::NativeDeviceRegistry<'_>,
    foreign_preflighted: bool,
    bypass_override: &crate::serial_effect_power::EffectiveBypassAutomation,
) -> Result<hex_lattice::PreparedParameterAutomation, Invalid> {
    use crate::serial_effect_power::EffectiveBypassAutomation;
    let skip_own_bypass = !matches!(bypass_override, EffectiveBypassAutomation::Unchanged);
    let merged_bypass = match bypass_override {
        EffectiveBypassAutomation::Merged(lane) => Some(lane),
        EffectiveBypassAutomation::Unchanged
        | EffectiveBypassAutomation::SuppressedByStaticAncestor => None,
    };
    let local = |lane: &&hex_project::DeviceAutomation| {
        (!foreign_preflighted || !matches!(lane.target, DeviceAutomationTarget::Vst3 { .. }))
            && (!skip_own_bypass || lane.target != DeviceAutomationTarget::HostBypass)
    };
    if !device.playback_automation().iter().any(|lane| local(&lane)) && merged_bypass.is_none() {
        return Ok(Default::default());
    }
    let needs_provider_definition = device
        .reading_automation()
        .filter(local)
        .any(|lane| lane.target.provider_parameter().is_some());
    let provider = if needs_provider_definition {
        let definition = registry
            .definition(device.state().type_id())
            .ok_or(Invalid(DEVICE_AUTOMATION_PLAYBACK_UNSUPPORTED))?;
        let state = current_device_state(definition, device.state())
            .map_err(|_| Invalid("automation parameter state migration failed"))?;
        Some((definition, state))
    } else {
        None
    };
    let count = device
        .reading_automation()
        .filter(local)
        .chain(merged_bypass)
        .try_fold(0usize, |sum, lane| sum.checked_add(lane.point_count()))
        .ok_or(Invalid("device automation point count overflow"))?;
    let mut lanes = Vec::new();
    lanes
        .try_reserve_exact(
            device
                .reading_automation()
                .filter(local)
                .filter(|lane| !lane.target.is_host())
                .count(),
        )
        .map_err(|_| Invalid("could not reserve device automation lanes"))?;
    let mut host = Vec::new();
    host.try_reserve_exact(
        device
            .reading_automation()
            .filter(local)
            .filter(|lane| lane.target.is_host())
            .count()
            + usize::from(merged_bypass.is_some()),
    )
    .map_err(|_| Invalid("could not reserve host automation lanes"))?;
    let mut points = Vec::new();
    points
        .try_reserve_exact(count)
        .map_err(|_| Invalid("could not reserve device automation points"))?;
    let mut cached_descriptors: Option<
        std::borrow::Cow<'static, [hex_lattice_contract::ParameterDescriptor]>,
    > = None;
    for lane in device.playback_automation().iter().filter(local) {
        if !target_supported(registry, device.state(), lane.target) {
            return Err(Invalid(DEVICE_AUTOMATION_PLAYBACK_UNSUPPORTED));
        }
        if !lane.is_reading() {
            continue;
        }
        let start = points.len();
        points.extend(
            lane.points
                .iter()
                .map(|point| hex_lattice::ParameterAutomationPoint {
                    beat_raw: point.beat.raw(),
                    normalized: point.value.get(),
                    step: point.outgoing == hex_project::AutomationInterpolation::Step,
                    curve_tension_millis: point.outgoing.curve_tension_millis(),
                }),
        );
        if let Some(parameter) = lane.target.provider_parameter() {
            let (definition, state) = provider
                .as_ref()
                .ok_or(Invalid(DEVICE_AUTOMATION_PLAYBACK_UNSUPPORTED))?;
            if cached_descriptors.is_none() {
                let resolved = match definition
                    .static_descriptors_for_state(state)
                    .map_err(|_| Invalid("automation parameter metadata is invalid"))?
                {
                    Some(slice) => {
                        if !slice.is_empty() && !std::ptr::eq(slice, definition.descriptors()) {
                            hex_lattice_contract::validate_parameter_descriptors(slice)
                                .map_err(|_| Invalid("automation parameter metadata is invalid"))?;
                        }
                        std::borrow::Cow::Borrowed(slice)
                    }
                    None => std::borrow::Cow::Owned(
                        hex_lattice_contract::validated_state_descriptors(*definition, state)
                            .map_err(|_| Invalid("automation parameter metadata is invalid"))?,
                    ),
                };
                cached_descriptors = Some(resolved);
            }
            let descriptors = cached_descriptors
                .as_deref()
                .ok_or(Invalid("automation parameter metadata is invalid"))?;
            let descriptor = *descriptors
                .iter()
                .find(|d| d.id == parameter)
                .ok_or(Invalid("automation parameter no longer exists"))?;
            let semantics = definition
                .parameter_semantics_for_state(state, parameter)
                .map_err(|_| Invalid("automation parameter semantics are invalid"))?
                .ok_or(Invalid("automation parameter semantics are undeclared"))?;
            lanes.push(hex_lattice::ParameterAutomationLane {
                descriptor,
                semantics,
                points: start..points.len(),
            });
        } else {
            host.push(hex_lattice::HostAutomationLane {
                target: lane.target,
                points: start..points.len(),
            });
        }
    }
    if let Some(lane) = merged_bypass {
        let start = points.len();
        points.extend(
            lane.points
                .iter()
                .map(|point| hex_lattice::ParameterAutomationPoint {
                    beat_raw: point.beat.raw(),
                    normalized: point.value.get(),
                    step: point.outgoing == hex_project::AutomationInterpolation::Step,
                    curve_tension_millis: point.outgoing.curve_tension_millis(),
                }),
        );
        host.push(hex_lattice::HostAutomationLane {
            target: DeviceAutomationTarget::HostBypass,
            points: start..points.len(),
        });
    }
    let mut touch = Vec::new();
    let local_touch_count: usize = device
        .reading_automation()
        .filter(local)
        .map(|lane| lane.touch.len())
        .sum();
    touch
        .try_reserve_exact(local_touch_count)
        .map_err(|_| Invalid("could not reserve device automation touch spans"))?;
    for lane in device.reading_automation().filter(local) {
        for span in &lane.touch {
            let start = points.len();
            points.extend(
                span.steps
                    .iter()
                    .map(|step| hex_lattice::ParameterAutomationPoint {
                        beat_raw: step.beat.raw(),
                        normalized: step.value.get(),
                        step: true,
                        curve_tension_millis: 0,
                    }),
            );
            touch.push(hex_lattice::ParameterAutomationTouchSpan {
                target: lane.target,
                start_beat: span.start.raw(),
                end_beat: span.end.raw(),
                points: start..points.len(),
            });
        }
    }
    hex_lattice::PreparedParameterAutomation::new_with_host_and_touch(lanes, host, points, touch)
        .map_err(|_| Invalid("device automation program is invalid or exceeds its budget"))
}
