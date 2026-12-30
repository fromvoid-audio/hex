//! Modulator state mutation and canonical edit submission.
use super::*;

pub(in crate::editor) fn submit(
    view: &mut EditorView,
    generation: u64,
    revision: u64,
    device: DeviceId,
    edit: Edit,
) {
    let Some(state) = view
        .state
        .as_ref()
        .filter(|state| view.project_generation == generation && state.revision == revision)
    else {
        return;
    };
    match apply(&state.project, device, edit) {
        Ok(modulation) => {
            let added = matches!(edit, Edit::Add(_) | Edit::DuplicateSource(_))
                .then(|| ModulationSourceId::new(state.project.next_identity()).ok())
                .flatten();
            if view.enqueue(Request::ReplaceDeviceModulation {
                project_generation: generation,
                revision,
                device,
                modulation,
            }) {
                if let Some(added) = added {
                    select_source(view, Some((device, added)));
                } else if let Edit::RemoveSource(id) = edit
                    && view.device_panel.selected_modulator == Some((device, id))
                {
                    select_source(view, None);
                }
            }
        }
        Err(error) => view.error = Some(error.0.into()),
    }
}

pub(in crate::editor) fn apply(
    project: &hex_project::Project,
    id: DeviceId,
    edit: Edit,
) -> Result<DeviceModulation, Invalid> {
    let device = project
        .device(id)
        .ok_or(Invalid("device no longer exists"))?;
    let bank = device.modulation();
    let mut sources = bank.sources().to_vec();
    let mut routes = bank.routes().to_vec();
    let unsupported = |_| Invalid("modulator settings are unsupported");
    let maximum_hz = f64::from(project.sample_rate()) * 0.5;
    match edit {
        Edit::Add(SourceChoice { kind, preset }) => {
            if kind.required_outputs() > hex_engine::device_available_modulation_outputs(device) {
                return Err(Invalid("device modulator output capacity reached"));
            }
            if (preset.is_some_and(source_needs_note_events)
                || matches!(
                    kind,
                    SourceKind::NoteCounter
                        | SourceKind::NoteSnapshots
                        | SourceKind::Ramp
                        | SourceKind::AhdRelease
                        | SourceKind::Adsr
                ))
                && !hex_engine::project_device_has_modulation_note_events(project, id)
            {
                return Err(Invalid("this modulator requires instrument note events"));
            }
            let source_id =
                ModulationSourceId::new(project.next_identity()).map_err(unsupported)?;
            if preset.is_some_and(per_voice)
                && !hex_engine::voice_modulation_supported(device, source_id, None)
            {
                return Err(Invalid("per-note presets require a compatible instrument"));
            }
            let color = hex_project::ElementColor::TRACK_CHOICES
                [sources.len() % hex_project::ElementColor::TRACK_CHOICES.len()];
            sources.push(Modulator {
                input_track: None,
                scale: Default::default(),
                color,
                id: source_id,
                enabled: true,
                state: match preset {
                    Some(state) => state.clone(),
                    None => kind
                        .default_state(project.next_identity())
                        .map_err(unsupported)?,
                },
            });
        }
        Edit::Scale(id, value) => {
            find_source(&mut sources, id)?.scale = hex_project::ModulationScale::new(value)?;
        }
        Edit::ToggleSource(id) => {
            let source = find_source(&mut sources, id)?;
            source.enabled = !source.enabled;
        }
        Edit::ToggleButton(id) => {
            let source = find_source(&mut sources, id)?;
            let mut settings =
                manual_button::Settings::decode(&source.state).map_err(unsupported)?;
            settings.on = !settings.on;
            source.state = settings.encode().map_err(unsupported)?;
        }
        Edit::ButtonSmoothing(id, micros) => {
            let source = find_source(&mut sources, id)?;
            source.state = match source.state.type_id() {
                manual_button::TYPE_ID => {
                    let mut settings =
                        manual_button::Settings::decode(&source.state).map_err(unsupported)?;
                    settings.smoothing_micros = micros;
                    settings.encode()
                }
                buttons::TYPE_ID => {
                    let mut settings =
                        buttons::Settings::decode(&source.state).map_err(unsupported)?;
                    settings.smoothing_micros = micros;
                    settings.encode()
                }
                _ => return Err(Invalid("button source is unsupported")),
            }
            .map_err(unsupported)?;
        }
        Edit::ToggleButtons(output) => {
            let source = find_source(&mut sources, output.source)?;
            let mut settings = buttons::Settings::decode(&source.state).map_err(unsupported)?;
            let index = buttons::index_for_output(output.output)
                .ok_or(Invalid("button output is unsupported"))?;
            settings.on[index] = !settings.on[index];
            source.state = settings.encode().map_err(unsupported)?;
        }
        Edit::NoteCounter(id, edit) => {
            let source = find_source(&mut sources, id)?;
            let mut settings =
                note_counter::Settings::decode(&source.state).map_err(unsupported)?;
            match edit {
                CounterEdit::Steps(value) => settings.steps = value,
                CounterEdit::Increment(value) => settings.increment = value,
                CounterEdit::TogglePolarity => settings.bipolar = !settings.bipolar,
            }
            source.state = settings.encode().map_err(unsupported)?;
        }
        Edit::NoteSnapshots(id, edit) => {
            let source = find_source(&mut sources, id)?;
            let mut settings =
                note_snapshots::Settings::decode(&source.state).map_err(unsupported)?;
            match edit {
                NoteSnapshotsEdit::Glide(micros) => settings.glide_micros = micros,
                NoteSnapshotsEdit::Paste(note) => {
                    match settings
                        .snapshots
                        .binary_search_by_key(&note.pitch, |n| n.pitch)
                    {
                        Ok(i) => settings.snapshots[i] = note,
                        Err(i) if settings.snapshots.len() < note_snapshots::MAX_NOTES => {
                            settings.snapshots.insert(i, note)
                        }
                        Err(_) => return Err(Invalid("note snapshot table is full")),
                    }
                }
                NoteSnapshotsEdit::Offset {
                    pitch,
                    output,
                    amount,
                } => {
                    let index = note_snapshots::index_for_output(output)
                        .ok_or(Invalid("invalid note snapshot output"))?;
                    settings
                        .set_offset(pitch, index, amount)
                        .map_err(|_| Invalid("note snapshot table is full or offset is invalid"))?;
                }
                NoteSnapshotsEdit::RemoveNote(pitch) => {
                    settings.remove_note(pitch);
                }
            }
            source.state = settings.encode().map_err(unsupported)?;
        }
        Edit::Ramp(id, edit) => {
            let source = find_source(&mut sources, id)?;
            let mut settings = ramp::Settings::decode(&source.state).map_err(unsupported)?;
            match edit {
                RampEdit::Duration(micros) => settings.duration_micros = micros,
                RampEdit::Curve(curve) => settings.curve = curve,
                RampEdit::ToggleDirection => settings.falling = !settings.falling,
                RampEdit::ToggleLoop => settings.looping = !settings.looping,
            }
            source.state = settings.encode().map_err(unsupported)?;
        }
        Edit::AhdRelease(id, edit) => {
            let source = find_source(&mut sources, id)?;
            let mut settings = ahd_release::Settings::decode(&source.state).map_err(unsupported)?;
            match edit {
                AhdEdit::Duration { segment, micros } => {
                    let duration = settings
                        .durations_micros
                        .get_mut(segment)
                        .ok_or(Invalid("envelope segment is unsupported"))?;
                    *duration = micros;
                    if settings.durations_micros == [0; 3] {
                        settings.durations_micros[segment] = ramp::MIN_MICROS;
                    }
                }
                AhdEdit::Curve { index, curve } => {
                    let control = settings
                        .curves
                        .get_mut(index)
                        .ok_or(Invalid("envelope curve is unsupported"))?;
                    *control = curve;
                }
                AhdEdit::ToggleSingleTrigger => settings.single_trigger = !settings.single_trigger,
            }
            source.state = settings.encode().map_err(unsupported)?;
        }
        Edit::Adsr(id, edit) => {
            let source = find_source(&mut sources, id)?;
            let mut settings = adsr::Settings::decode(&source.state).map_err(unsupported)?;
            match edit {
                AdsrEdit::PreDelay(delay) => settings.pre_delay = delay,
                AdsrEdit::ToggleDelayUnit => {
                    let beats_per_second = f64::from(
                        project
                            .tempo_map()
                            .tempo_at(hex_project::BeatTime::ZERO)
                            .micro_bpm(),
                    ) / 60e6;
                    settings.pre_delay = match settings.pre_delay {
                        adsr::PreDelay::Micros(0) => adsr::PreDelay::Microbeats(250_000),
                        adsr::PreDelay::Micros(us) => adsr::PreDelay::Microbeats(
                            (f64::from(us) * beats_per_second)
                                .round()
                                .clamp(62_500., 64_000_000.) as u32,
                        ),
                        adsr::PreDelay::Microbeats(beats) => adsr::PreDelay::Micros(
                            (f64::from(beats) / beats_per_second)
                                .round()
                                .clamp(125., 60_000_000.) as u32,
                        ),
                    };
                }
                AdsrEdit::Duration { segment, micros } => {
                    let duration = settings
                        .durations_micros
                        .get_mut(segment)
                        .ok_or(Invalid("envelope segment is unsupported"))?;
                    *duration = micros;
                }
                AdsrEdit::Sustain(value) => {
                    settings.sustain = value;
                }
                AdsrEdit::ToggleSingleTrigger => settings.single_trigger = !settings.single_trigger,
            }
            source.state = settings.encode().map_err(unsupported)?;
        }
        Edit::Curve(source_id, settings) => {
            if settings.options.needs_notes()
                && (!hex_engine::project_device_has_modulation_note_events(project, id)
                    || has_external_route(bank, source_id))
            {
                return Err(Invalid("curve note modes require local instrument notes"));
            }
            let source = find_source(&mut sources, source_id)?;
            if source.state.type_id() != curve::TYPE_ID {
                return Err(Invalid("curve source changed"));
            }
            source.state = settings.encode().map_err(unsupported)?;
        }
        Edit::Steps(source_id, edit) => {
            let source = find_source(&mut sources, source_id)?;
            let mut settings = steps::Settings::decode(&source.state).map_err(unsupported)?;
            match edit {
                StepsEdit::Phase(tenths) => settings.options.phase_tenths = tenths,
                StepsEdit::TogglePolarity => settings.options.positive = !settings.options.positive,
                StepsEdit::Swing(value) => settings.options.swing_percent = value,
                StepsEdit::Trigger(trigger) => {
                    if trigger != steps::Trigger::Free
                        && (!hex_engine::project_device_has_modulation_note_events(project, id)
                            || has_external_route(bank, source_id))
                    {
                        return Err(Invalid("step triggers require local instrument notes"));
                    }
                    settings.options.trigger = trigger;
                }
                StepsEdit::Time(timing) => settings.timing = timing,
                StepsEdit::ToggleTiming => {
                    settings.options.trigger = steps::Trigger::Free;
                    settings.options.swing_percent = 0;
                    settings.timing = match settings.timing {
                        steps::Timing::FreeMicros(_) => steps::Timing::DEFAULT_ARRANGEMENT,
                        steps::Timing::Arrangement { .. } => steps::Timing::DEFAULT_FREE,
                    };
                }
                StepsEdit::Length(count) => settings
                    .pattern
                    .resize(count.clamp(1, steps::MAX_MODULATION_STEPS), 0),
                StepsEdit::Value { index, value } => {
                    *settings
                        .pattern
                        .get_mut(index)
                        .ok_or(Invalid("step is unsupported"))? = value;
                }
                StepsEdit::CycleDirection => {
                    settings.direction = match settings.direction {
                        steps::Direction::Forward => steps::Direction::Backward,
                        steps::Direction::Backward => steps::Direction::PingPong,
                        steps::Direction::PingPong => steps::Direction::Forward,
                    };
                }
            }
            source.state = settings.encode().map_err(unsupported)?;
        }
        Edit::DuplicateSource(id) => {
            return bank.duplicate_source(id, project.next_identity());
        }
        Edit::RemoveSource(id) => {
            sources.retain(|source| source.id != id);
            routes.retain(|route| {
                route.source != id
                    && !matches!(route.destination, ModulationDestination::Modulator { source, .. } if source == id)
            });
        }
        Edit::Rate(id, _) | Edit::Sync(id) => {
            let source = find_source(&mut sources, id)?;
            let updated_rate = |rate: lfo::Rate| {
                if let Edit::Rate(_, value) = edit {
                    return match rate {
                        lfo::Rate::Hertz(_) => lfo::Rate::Hertz(value),
                        lfo::Rate::BeatsPerCycle(_) => lfo::Rate::BeatsPerCycle(value),
                    };
                }
                let beats_per_second = f64::from(
                    project
                        .tempo_map()
                        .tempo_at(hex_project::BeatTime::ZERO)
                        .micro_bpm(),
                ) / 60e6;
                match rate {
                    lfo::Rate::Hertz(0.0) => lfo::Rate::BeatsPerCycle(64.0),
                    lfo::Rate::Hertz(rate) => {
                        lfo::Rate::BeatsPerCycle((beats_per_second / rate).clamp(0.0625, 64.))
                    }
                    lfo::Rate::BeatsPerCycle(beats) => {
                        lfo::Rate::Hertz((beats_per_second / beats).clamp(0.01, maximum_hz))
                    }
                }
            };
            source.state = if source.state.type_id() == random::TYPE_ID {
                let mut settings = random::Settings::decode(&source.state).map_err(unsupported)?;
                settings.rate = updated_rate(settings.rate);
                settings.encode()
            } else {
                let mut settings = lfo::Settings::decode(&source.state).map_err(unsupported)?;
                settings.rate = updated_rate(settings.rate);
                settings.encode()
            }
            .map_err(unsupported)?;
        }
        Edit::LfoPhase(id, degrees) => {
            let source = find_source(&mut sources, id)?;
            let mut settings = lfo::Settings::decode(&source.state).map_err(unsupported)?;
            settings.phase = if degrees == 360. { 0. } else { degrees / 360. };
            source.state = settings.encode().map_err(unsupported)?;
        }
        Edit::LfoSettings(source_id, settings) => {
            if settings.per_voice
                && !hex_engine::voice_modulation_supported(device, source_id, None)
            {
                return Err(Invalid(
                    "per-note movement requires compatible instrument controls",
                ));
            }
            if settings.trigger.needs_notes()
                && (!hex_engine::project_device_has_modulation_note_events(project, id)
                    || has_external_route(bank, source_id))
            {
                return Err(Invalid(
                    "note restart requires a local instrument note stream",
                ));
            }
            let source = find_source(&mut sources, source_id)?;
            lfo::Settings::decode(&source.state).map_err(unsupported)?;
            source.state = settings.encode().map_err(unsupported)?;
        }
        Edit::LfoShape(id, waveform) => {
            let source = find_source(&mut sources, id)?;
            let mut settings = lfo::Settings::decode(&source.state).map_err(unsupported)?;
            settings.waveform = waveform;
            source.state = settings.encode().map_err(unsupported)?;
        }
        Edit::MacroValue(id, change) | Edit::SetMacroValue(id, change) => {
            let source = find_source(&mut sources, id)?;
            let mut settings = manual::Settings::decode(&source.state).map_err(unsupported)?;
            settings.value = match edit {
                Edit::SetMacroValue(_, value) => value,
                _ => (settings.value + change).clamp(0.0, 1.0),
            };
            source.state = settings.encode().map_err(unsupported)?;
        }
        Edit::MacroFourValue(id, parameter, next) => {
            let source = find_source(&mut sources, id)?;
            let mut settings = macro_four::Settings::decode(&source.state).map_err(unsupported)?;
            let index = macro_four::VALUE_PARAMETERS
                .iter()
                .position(|&candidate| candidate == parameter)
                .ok_or(Invalid("macro-4 control is unsupported"))?;
            let value = settings
                .values
                .get_mut(index)
                .ok_or(Invalid("macro-4 control is unsupported"))?;
            *value = next.clamp(0.0, 1.0);
            source.state = settings.encode().map_err(unsupported)?;
        }
        Edit::CompositionValue(id, parameter, next) => {
            let source = find_source(&mut sources, id)?;
            let unsupported_input = Invalid("modulator input is unsupported");
            source.state = match source.state.type_id() {
                math::TYPE_ID => {
                    let mut settings =
                        math::Settings::decode(&source.state).map_err(unsupported)?;
                    let value = match parameter {
                        math::INPUT_A => &mut settings.inputs[0],
                        math::INPUT_B => &mut settings.inputs[1],
                        _ => return Err(unsupported_input),
                    };
                    *value = next.clamp(-1.0, 1.0);
                    settings.encode()
                }
                mix::TYPE_ID => {
                    let mut settings = mix::Settings::decode(&source.state).map_err(unsupported)?;
                    let (value, minimum) = match parameter {
                        mix::INPUT_A => (&mut settings.inputs[0], -1.0),
                        mix::INPUT_B => (&mut settings.inputs[1], -1.0),
                        mix::BLEND => (&mut settings.blend, 0.0),
                        _ => return Err(unsupported_input),
                    };
                    *value = next.clamp(minimum, 1.0);
                    settings.encode()
                }
                _ => return Err(unsupported_input),
            }
            .map_err(unsupported)?;
        }
        Edit::MathOperation(id, operation) => {
            let source = find_source(&mut sources, id)?;
            let mut settings = math::Settings::decode(&source.state).map_err(unsupported)?;
            settings.operation = operation;
            source.state = settings.encode().map_err(unsupported)?;
        }
        Edit::AudioInputTrack(source_id, input) => {
            let source = find_source(&mut sources, source_id)?;
            audio_rate::Settings::decode(&source.state).map_err(unsupported)?;
            if input.is_some() && !audio_input::available(project, id) {
                return Err(Invalid(
                    "this effect cannot use an external modulation input",
                ));
            }
            source.input_track = input;
        }
        Edit::AudioInput(id, settings) => {
            let source = find_source(&mut sources, id)?;
            audio_rate::Settings::decode(&source.state).map_err(unsupported)?;
            source.state = settings.encode().map_err(unsupported)?;
        }
        Edit::FollowerInput(id, settings) => {
            let source = find_source(&mut sources, id)?;
            follower::Settings::decode(&source.state).map_err(unsupported)?;
            source.state = settings.encode().map_err(unsupported)?;
        }
        Edit::RandomSettings(source_id, settings) => {
            if settings.per_voice
                && !hex_engine::voice_modulation_supported(device, source_id, None)
            {
                return Err(Invalid(
                    "per-note movement requires compatible instrument controls",
                ));
            }
            if settings.trigger == random::Trigger::Note
                && (!hex_engine::project_device_has_modulation_note_events(project, id)
                    || has_external_route(bank, source_id))
            {
                return Err(Invalid(
                    "note restart requires a local instrument note stream",
                ));
            }
            let source = find_source(&mut sources, source_id)?;
            random::Settings::decode(&source.state).map_err(unsupported)?;
            source.state = settings.encode().map_err(unsupported)?;
        }
        Edit::Reseed(id) => {
            let source = find_source(&mut sources, id)?;
            let mut settings = random::Settings::decode(&source.state).map_err(unsupported)?;
            settings.seed = settings.seed.wrapping_add(0xd1b5_4a32_d192_ed03);
            source.state = settings.encode().map_err(unsupported)?;
        }
        Edit::Map(source, target, depth) => {
            routes.push(mapping_route(project, device, source, target, depth)?);
        }
        Edit::Remap(route_id, target) => {
            let route = find_route(&mut routes, route_id)?;
            let output = MappingOutput {
                source: route.source,
                output: route.output,
            };
            route.destination =
                mapping_destination(project, device, output, target, Some(route_id))?;
            route.amount = mapping_amount(project, device, output, target, route.amount.get())?;
        }
        Edit::SetDepth(id, depth) => {
            let route = find_route(&mut routes, id)?;
            route.amount = depth_for_route(route, depth)?;
        }
        Edit::Range(id) => {
            let route = find_route(&mut routes, id)?;
            if is_button_source(&sources, route.source)
                || sources
                    .iter()
                    .any(|s| s.id == route.source && s.state.type_id() == note_snapshots::TYPE_ID)
            {
                return Err(Invalid("this modulator uses identity range transfer"));
            }
            route.range = if route.range == ModulationRange::default() {
                unipolar_range()?
            } else {
                ModulationRange::default()
            };
        }
        Edit::ToggleRoute(id) => {
            let route = find_route(&mut routes, id)?;
            route.enabled = !route.enabled;
        }
        Edit::RemoveRoute(id) => routes.retain(|route| route.id != id),
    }
    DeviceModulation::new(
        sources.into_boxed_slice().into_vec(),
        routes.into_boxed_slice().into_vec(),
    )
}

pub(super) fn mapping_route(
    project: &hex_project::Project,
    device: &Device,
    source: MappingOutput,
    target: MappingTarget,
    depth: f32,
) -> Result<DeviceModulationRoute, Invalid> {
    let destination = mapping_destination(project, device, source, target, None)?;
    Ok(DeviceModulationRoute {
        id: ModulationRouteId::new(project.next_identity())?,
        source: source.source,
        output: source.output,
        destination,
        amount: mapping_amount(project, device, source, target, depth)?,
        range: ModulationRange::default(),
        enabled: true,
    })
}

pub(super) fn depth_for_route(
    route: &DeviceModulationRoute,
    depth: f32,
) -> Result<ModulationAmount, Invalid> {
    if route.amount.is_gain_depth() {
        ModulationAmount::gain_depth(depth)
    } else {
        ModulationAmount::new(depth)
    }
}

pub(super) fn mapping_amount(
    project: &hex_project::Project,
    owner: &Device,
    source: MappingOutput,
    target: MappingTarget,
    depth: f32,
) -> Result<ModulationAmount, Invalid> {
    // Per-note snapshots store offsets in the original control's coordinates.
    if owner
        .modulation()
        .sources()
        .iter()
        .any(|slot| slot.id == source.source && slot.state.type_id() == note_snapshots::TYPE_ID)
    {
        return ModulationAmount::new(depth);
    }
    let (device, id) = match target {
        MappingTarget::Device(id) => (owner.id(), id),
        MappingTarget::PeerDevice(peer, id) => (peer, id),
        MappingTarget::Mixer(
            MixerModulationTarget::TrackGain(_)
            | MixerModulationTarget::MainGain
            | MixerModulationTarget::ReturnGain(_)
            | MixerModulationTarget::TrackSend { .. },
        ) => return ModulationAmount::gain_depth(depth),
        _ => return ModulationAmount::new(depth),
    };
    if gain_scale_for(project, device, id).is_some() {
        ModulationAmount::gain_depth(depth)
    } else {
        ModulationAmount::new(depth)
    }
}

pub(super) fn gain_scale_for(
    project: &hex_project::Project,
    device: DeviceId,
    id: ParameterId,
) -> Option<hex_engine::GainModulationScale> {
    let metadata = mapping_device_view(project, device)?;
    let parameter = metadata
        .parameters
        .iter()
        .find(|row| row.descriptor.id == id)?;
    hex_engine::GainModulationScale::prepare(parameter.descriptor, parameter.semantics?)
}

pub(super) fn mapping_device_view(
    project: &hex_project::Project,
    device: DeviceId,
) -> Option<NativeDeviceView> {
    let location = project.device_location(device)?;
    let class = match location.class {
        hex_project::DeviceUnitClass::Instrument => hex_engine::NativeDeviceClass::Instrument,
        hex_project::DeviceUnitClass::Effect => hex_engine::NativeDeviceClass::Effect,
        hex_project::DeviceUnitClass::MidiProcessor => hex_engine::NativeDeviceClass::MidiProcessor,
    };
    hex_engine::native_device_view_for_class(class, location.device.state()).ok()
}

fn mapping_destination(
    project: &hex_project::Project,
    device: &Device,
    source: MappingOutput,
    target: MappingTarget,
    replacing: Option<ModulationRouteId>,
) -> Result<ModulationDestination, Invalid> {
    let id = device.id();
    let sources = device.modulation().sources();
    let routes = device.modulation().routes();
    let input = |target| {
        sources
            .iter()
            .find(|s| s.id == target)
            .ok_or(Invalid("modulator no longer exists"))
    };
    let unsupported = |_| Invalid("modulator settings are unsupported");
    if !sources.iter().any(|slot| source.valid_for(slot)) {
        return Err(Invalid("modulator source output is unsupported"));
    }
    let destination = match target {
        MappingTarget::Device(parameter) => {
            if !hex_engine::project_device_modulation_target_supported(project, id, parameter) {
                return Err(Invalid(
                    "this parameter does not support sample-rate modulation",
                ));
            }
            ModulationDestination::Device {
                device_type: device.state().type_id(),
                target: DeviceAutomationTarget::Parameter(parameter),
                vst3_class: None,
            }
        }
        MappingTarget::Vst3(target) => {
            vst3_route_destination(project, id, target.parameter, target.class, replacing)?
        }
        MappingTarget::HostGain(stage) => {
            let available = hex_engine::project_device_host_gain_modulation_supported(project, id)
                || (matches!(stage, HostGainTarget::Output)
                    && hex_engine::project_device_instrument_output_modulation_supported(
                        project, id,
                    ));
            if !available {
                return Err(Invalid("this device does not support this host gain stage"));
            }
            ModulationDestination::Device {
                device_type: device.state().type_id(),
                target: stage.mapping().0,
                vst3_class: None,
            }
        }
        MappingTarget::PeerDevice(peer_id, parameter) => {
            let slot = input(source.source)?;
            if !source_supports_daw_wide_targets(slot) {
                return Err(Invalid(
                    "audio-input and note-triggered modulators cannot target cross-device or mixer routes",
                ));
            }
            if peer_route_would_cycle(project, id, peer_id) {
                return Err(Invalid("cross-device modulation routes form a cycle"));
            }
            let peer = project
                .device(peer_id)
                .ok_or(Invalid("target device no longer exists"))?;
            if !hex_engine::project_device_modulation_target_supported(project, peer_id, parameter)
            {
                return Err(Invalid(
                    "this parameter does not support sample-rate modulation",
                ));
            }
            ModulationDestination::PeerDevice {
                device: peer_id,
                device_type: peer.state().type_id(),
                target: DeviceAutomationTarget::Parameter(parameter),
                vst3_class: None,
            }
        }
        MappingTarget::PeerHostGain(peer_id, stage) => {
            let slot = input(source.source)?;
            if !source_supports_daw_wide_targets(slot) {
                return Err(Invalid(
                    "audio-input and note-triggered modulators cannot target cross-device or mixer routes",
                ));
            }
            if peer_route_would_cycle(project, id, peer_id) {
                return Err(Invalid("cross-device modulation routes form a cycle"));
            }
            let peer = project
                .device(peer_id)
                .ok_or(Invalid("target device no longer exists"))?;
            if !hex_engine::project_device_host_gain_modulation_supported(project, peer_id) {
                return Err(Invalid("this device does not support this host gain stage"));
            }
            ModulationDestination::PeerDevice {
                device: peer_id,
                device_type: peer.state().type_id(),
                target: stage.mapping().0,
                vst3_class: None,
            }
        }
        MappingTarget::Mixer(mixer_target) => {
            let slot = input(source.source)?;
            if !source_supports_daw_wide_targets(slot) {
                return Err(Invalid(
                    "audio-input and note-triggered modulators cannot target cross-device or mixer routes",
                ));
            }
            let valid = match mixer_target {
                MixerModulationTarget::TrackGain(track)
                | MixerModulationTarget::TrackPan(track) => project.track(track).is_some(),
                MixerModulationTarget::TrackSend {
                    track,
                    return_track,
                } => {
                    project.track(track).is_some()
                        && project
                            .return_tracks()
                            .iter()
                            .any(|bus| bus.id() == return_track)
                }
                MixerModulationTarget::ReturnGain(ret) | MixerModulationTarget::ReturnPan(ret) => {
                    project.return_tracks().iter().any(|bus| bus.id() == ret)
                }
                MixerModulationTarget::MainGain => true,
            };
            if !valid {
                return Err(Invalid("mixer modulation target no longer exists"));
            }
            ModulationDestination::Mixer(mixer_target)
        }
        MappingTarget::Macro(target) => macro_destination(target),
        MappingTarget::MacroFour(target, parameter) => {
            let target = input(target)?;
            macro_four::Settings::decode(&target.state).map_err(unsupported)?;
            macro_four::output_for_parameter(parameter)
                .ok_or(Invalid("macro-4 control is unsupported"))?;
            macro_four_destination(target.id, parameter)
        }
        MappingTarget::CompositionInput(target, parameter) => {
            let target = input(target)?;
            let module_type = target.state.type_id();
            match module_type {
                math::TYPE_ID => {
                    math::Settings::decode(&target.state).map_err(unsupported)?;
                }
                mix::TYPE_ID => {
                    mix::Settings::decode(&target.state).map_err(unsupported)?;
                }
                _ => return Err(Invalid("modulator input is unsupported")),
            }
            composition_input_name(module_type, parameter)
                .ok_or(Invalid("modulator input is unsupported"))?;
            composition_destination(target.id, module_type, parameter)
        }
        MappingTarget::LfoRate(target) => {
            let source = input(target)?;
            lfo::Settings::decode(&source.state).map_err(unsupported)?;
            lfo_rate_destination(target)
        }
    };
    if !voice_route_allowed(device, source.source, destination) {
        return Err(Invalid(
            "per-note movement requires compatible instrument controls",
        ));
    }
    if routes.iter().any(|route| {
        Some(route.id) != replacing && source.owns(route) && route.destination == destination
    }) {
        return Err(Invalid("this source already modulates the parameter"));
    }
    Ok(destination)
}

pub(in crate::editor) fn find_source(
    sources: &mut [Modulator],
    id: ModulationSourceId,
) -> Result<&mut Modulator, Invalid> {
    sources
        .iter_mut()
        .find(|source| source.id == id)
        .ok_or(Invalid("modulator no longer exists"))
}

pub(in crate::editor) fn find_route(
    routes: &mut [DeviceModulationRoute],
    id: ModulationRouteId,
) -> Result<&mut DeviceModulationRoute, Invalid> {
    routes
        .iter_mut()
        .find(|route| route.id == id)
        .ok_or(Invalid("modulation route no longer exists"))
}
