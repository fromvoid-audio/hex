//! Version-gated encode/decode codec for device modulation banks.
use super::*;

pub(crate) fn encode(project: &Project) -> Result<serde_json::Value, StorageError> {
    let version = if contains_operator_modulation(project) {
        crate::OPERATOR_MODULATION_SCHEMA_VERSION
    } else if contains_arrangement_steps(project) {
        crate::ARRANGEMENT_STEPS_SCHEMA_VERSION
    } else if contains_steps(project) {
        crate::STEPS_MODULATOR_SCHEMA_VERSION
    } else if contains_adsr(project) {
        crate::ADSR_MODULATOR_SCHEMA_VERSION
    } else if contains_ahd_release(project) {
        crate::AHD_RELEASE_MODULATOR_SCHEMA_VERSION
    } else if contains_ramp(project) {
        crate::RAMP_MODULATOR_SCHEMA_VERSION
    } else if contains_note_counter(project) {
        crate::NOTE_COUNTER_MODULATOR_SCHEMA_VERSION
    } else if contains_mix(project) {
        crate::MIX_MODULATOR_SCHEMA_VERSION
    } else if contains_buttons(project) {
        crate::BUTTONS_MODULATOR_SCHEMA_VERSION
    } else if contains_math(project) {
        crate::MATH_MODULATOR_SCHEMA_VERSION
    } else if contains_sampler_modulation(project) {
        crate::SAMPLER_MODULATION_SCHEMA_VERSION
    } else if contains_macro_four(project) {
        crate::MACRO_FOUR_MODULATOR_SCHEMA_VERSION
    } else if contains_button(project) {
        crate::BUTTON_MODULATOR_SCHEMA_VERSION
    } else if contains_note_pressure(project) {
        crate::NOTE_PRESSURE_MODULATOR_SCHEMA_VERSION
    } else if contains_instrument_modulation(project) {
        crate::INSTRUMENT_MODULATION_SCHEMA_VERSION
    } else if contains_audio_rate(project) {
        crate::AUDIO_RATE_MODULATOR_SCHEMA_VERSION
    } else if let Some(version) = lfo_rate_route_schema(project) {
        version
    } else if contains_newer_lfo(project) {
        crate::LFO_SHAPE_SCHEMA_VERSION
    } else if contains_colors(project) {
        crate::MODULATION_SLOT_COLOR_SCHEMA_VERSION
    } else {
        crate::DEVICE_MODULATION_SCHEMA_VERSION
    };
    let colored = version != crate::DEVICE_MODULATION_SCHEMA_VERSION;
    let mut snapshot = project.snapshot();
    let rows = crate::schema::device_automation::devices(&mut snapshot)
        .map(|device| {
            let row = Row::from_model(device.id, &device.modulation, colored)?;
            device.modulation = DeviceModulation::default();
            Ok(row)
        })
        .collect::<Result<Vec<_>, StorageError>>()?;
    let flat = Project::from_snapshot(snapshot).map_err(invalid)?;
    let core = if version >= crate::INSTRUMENT_MODULATION_SCHEMA_VERSION
        && (crate::schema::device_automation_touch::contains_native_instrument(&flat)
            || crate::schema::device_automation_touch::contains_extended(&flat))
    {
        crate::encode(&flat)?
    } else {
        crate::encode_base(&flat)?
    };
    let mut value: serde_json::Value = serde_json::from_slice(&core)?;
    let base = value["version"].clone();
    value["version"] = version.into();
    value["modulation_base_version"] = base;
    value["device_modulation"] = serde_json::to_value(rows)?;
    Ok(value)
}
pub(crate) fn decode(bytes: &[u8], version: u32) -> Result<Project, StorageError> {
    let colored = version != crate::DEVICE_MODULATION_SCHEMA_VERSION;
    let mut value = crate::schema::audio_events::parse_unique(bytes)?;
    let object = value
        .as_object_mut()
        .ok_or(StorageError::Invalid("invalid modulation document"))?;
    let base = object
        .remove("modulation_base_version")
        .and_then(|v| v.as_u64())
        .filter(|v| {
            (u64::from(crate::CURRENT_SCHEMA_VERSION)
                ..u64::from(crate::DEVICE_MODULATION_SCHEMA_VERSION))
                .contains(v)
                || version >= crate::INSTRUMENT_MODULATION_SCHEMA_VERSION
                    && (u64::from(crate::NATIVE_INSTRUMENT_TOUCH_SCHEMA_VERSION)
                        ..u64::from(crate::INSTRUMENT_MODULATION_SCHEMA_VERSION))
                        .contains(v)
        })
        .ok_or(StorageError::Invalid("invalid modulation base schema"))?;
    let Rows(rows) = serde_json::from_value(
        object
            .remove("device_modulation")
            .ok_or(StorageError::Invalid("modulation inventory missing"))?,
    )?;
    object.insert("version".into(), base.into());
    let core = serde_json::to_vec(&value)?;
    let flat = if base >= u64::from(crate::NATIVE_INSTRUMENT_TOUCH_SCHEMA_VERSION) {
        crate::decode(&core)?
    } else {
        crate::decode_base(&core)?
    };
    let mut snapshot = flat.snapshot();
    let mut rows = rows.into_iter();
    for device in crate::schema::device_automation::devices(&mut snapshot) {
        let row = rows
            .next()
            .ok_or(StorageError::Invalid("device modulation entry missing"))?;
        if row.device != device.id {
            return Err(StorageError::Invalid(
                "modulation inventory differs from canonical device order",
            ));
        }
        device.modulation = row.into_model(colored)?;
    }
    if rows.next().is_some() {
        return Err(StorageError::Invalid(
            "modulation inventory names a missing device",
        ));
    }
    let project = Project::from_snapshot(snapshot).map_err(invalid)?;
    if !contains(&project) {
        return Err(StorageError::Invalid(
            "modulation inventory must be nonempty",
        ));
    }
    if contains_note_snapshots(&project) {
        return Err(StorageError::Invalid(
            "note snapshots modulators require schema 138 or newer",
        ));
    }
    if version == crate::OPERATOR_MODULATION_SCHEMA_VERSION {
        return if contains_operator_modulation(&project) {
            Ok(project)
        } else {
            Err(StorageError::Invalid(
                "operator modulation inventory is missing",
            ))
        };
    }
    let arrangement_steps_schema = version == crate::ARRANGEMENT_STEPS_SCHEMA_VERSION;
    if contains_arrangement_steps(&project) != arrangement_steps_schema {
        return Err(StorageError::Invalid(
            "arrangement steps require their matching project schema",
        ));
    }
    if arrangement_steps_schema {
        return Ok(project);
    }
    let steps_schema = version == crate::STEPS_MODULATOR_SCHEMA_VERSION;
    if contains_steps(&project) != steps_schema {
        return Err(StorageError::Invalid(
            "steps modulators require their matching project schema",
        ));
    }
    if steps_schema {
        return Ok(project);
    }
    let adsr_schema = version == crate::ADSR_MODULATOR_SCHEMA_VERSION;
    if contains_adsr(&project) != adsr_schema {
        return Err(StorageError::Invalid(
            "adsr modulators require their matching project schema",
        ));
    }
    if adsr_schema {
        return Ok(project);
    }
    let ahd_schema = version == crate::AHD_RELEASE_MODULATOR_SCHEMA_VERSION;
    if contains_ahd_release(&project) != ahd_schema {
        return Err(StorageError::Invalid(
            "ahd release modulators require their matching project schema",
        ));
    }
    if ahd_schema {
        return Ok(project);
    }
    let ramp_schema = version == crate::RAMP_MODULATOR_SCHEMA_VERSION;
    if contains_ramp(&project) != ramp_schema {
        return Err(StorageError::Invalid(
            "ramp modulators require their matching project schema",
        ));
    }
    if ramp_schema {
        return Ok(project);
    }
    let note_counter_schema = version == crate::NOTE_COUNTER_MODULATOR_SCHEMA_VERSION;
    if contains_note_counter(&project) != note_counter_schema {
        return Err(StorageError::Invalid(
            "note counter modulators require their matching project schema",
        ));
    }
    if note_counter_schema {
        return Ok(project);
    }
    let mix_schema = version == crate::MIX_MODULATOR_SCHEMA_VERSION;
    if contains_mix(&project) != mix_schema {
        return Err(StorageError::Invalid(
            "mix modulators require their matching project schema",
        ));
    }
    if mix_schema {
        return Ok(project);
    }
    let buttons_schema = version == crate::BUTTONS_MODULATOR_SCHEMA_VERSION;
    if contains_buttons(&project) != buttons_schema {
        return Err(StorageError::Invalid(
            "buttons modulators require their matching project schema",
        ));
    }
    if buttons_schema {
        return Ok(project);
    }
    let math_schema = version == crate::MATH_MODULATOR_SCHEMA_VERSION;
    if contains_math(&project) != math_schema {
        return Err(StorageError::Invalid(
            "math modulators require their matching project schema",
        ));
    }
    if math_schema {
        return Ok(project);
    }
    if version == crate::SAMPLER_MODULATION_SCHEMA_VERSION {
        if !contains_sampler_modulation(&project) {
            return Err(StorageError::Invalid(
                "sampler modulation requires its matching project schema",
            ));
        }
        return Ok(project);
    }
    let macro_four_schema = version == crate::MACRO_FOUR_MODULATOR_SCHEMA_VERSION;
    if contains_macro_four(&project) != macro_four_schema {
        return Err(StorageError::Invalid(
            "macro-4 modulators require their matching project schema",
        ));
    }
    if macro_four_schema {
        return Ok(project);
    }
    let button_schema = version == crate::BUTTON_MODULATOR_SCHEMA_VERSION;
    if contains_button(&project) != button_schema {
        return Err(StorageError::Invalid(
            "button modulators require their matching project schema",
        ));
    }
    if button_schema {
        return Ok(project);
    }
    if version == crate::NOTE_PRESSURE_MODULATOR_SCHEMA_VERSION && !contains_note_pressure(&project)
    {
        return Err(StorageError::Invalid(
            "note pressure requires its matching project schema",
        ));
    }
    let instrument_schema = version >= crate::INSTRUMENT_MODULATION_SCHEMA_VERSION;
    if instrument_schema && !contains_instrument_modulation(&project) {
        return Err(StorageError::Invalid(
            "instrument modulation requires its matching project schema",
        ));
    }
    if instrument_schema {
        return Ok(project);
    }
    let audio_rate_schema = version == crate::AUDIO_RATE_MODULATOR_SCHEMA_VERSION;
    if contains_audio_rate(&project) != audio_rate_schema {
        return Err(StorageError::Invalid(
            "audio rate modulators require their matching project schema",
        ));
    }
    if audio_rate_schema {
        return Ok(project);
    }
    let rate_schema = lfo_rate_route_schema(&project);
    let declared_rate_schema = matches!(
        version,
        crate::LFO_RATE_ROUTE_SCHEMA_VERSION | crate::TEMPO_LFO_RATE_ROUTE_SCHEMA_VERSION
    )
    .then_some(version);
    if rate_schema != declared_rate_schema {
        return Err(StorageError::Invalid(
            "lfo rate assignments require their matching project schema",
        ));
    }
    if rate_schema.is_none()
        && contains_newer_lfo(&project) != (version == crate::LFO_SHAPE_SCHEMA_VERSION)
    {
        return Err(StorageError::Invalid(
            "lfos with newer payloads require their matching project schema",
        ));
    }
    Ok(project)
}
