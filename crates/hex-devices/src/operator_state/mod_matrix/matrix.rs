//! Vector modulation matrix storage, codec, LFO slot migration, and FM edge editing.

use super::*;

/// Fixed-size stack-resident representation of Vector's migrated and authored
/// modulation routes plus quality-flag retirement metadata.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModMatrix {
    pub quality_upgraded_from_legacy: bool,
    pub migrated_fixed_slots: bool,
    len: u8,
    routes: [VectorModRoute; MAX_ROUTES],
}

impl Default for ModMatrix {
    fn default() -> Self {
        Self {
            quality_upgraded_from_legacy: false,
            migrated_fixed_slots: false,
            len: 0,
            routes: [EMPTY_ROUTE; MAX_ROUTES],
        }
    }
}

impl ModMatrix {
    pub fn routes(&self) -> &[VectorModRoute] {
        &self.routes[..usize::from(self.len)]
    }

    pub fn push_route(&mut self, route: VectorModRoute) -> Result<(), VectorModError> {
        check_route_eligibility(route.source, route.target, route.depth, self.routes())?;
        let index = usize::from(self.len);
        if index >= MAX_ROUTES {
            return Err(VectorModError::TooManyRoutes);
        }
        self.routes[index] = route;
        self.len += 1;
        Ok(())
    }

    /// Deterministically derive the complete migrated route list from Vector's
    /// canonical settings (algorithm/custom matrix, LFO destinations, expression
    /// controller slots, `level<vel`/`osc<vel`, `pan<key`/`pan<rnd`, pitch/filter env).
    pub(in super::super::super) fn migrate_from_settings(
        settings: &OperatorSettings,
        quality_upgraded_from_legacy: bool,
    ) -> Self {
        let mut matrix = Self {
            quality_upgraded_from_legacy,
            migrated_fixed_slots: true,
            len: 0,
            routes: [EMPTY_ROUTE; MAX_ROUTES],
        };
        // 1. Algorithm choice / custom FM routing matrix -> Osc -> OscPitch routes.
        for src in 0..OPERATORS {
            for dst in 0..OPERATORS {
                if src == dst {
                    continue;
                }
                let depth = settings.fields[12 + src * OPERATORS + dst];
                if depth != 0.0
                    && let Some(source) = VectorModSource::osc(src)
                {
                    let _ = matrix.push_route(VectorModRoute {
                        source,
                        target: VectorModTarget::OscPitch(dst as u8),
                        depth,
                    });
                }
            }
        }
        // 2. Vector LFO -> Slot "lfo 1" pitch (a–d) and filter frequency routes.
        let lfo_amount = (settings.lfo.amount() * 100.0) as f32;
        if settings.lfo.active() && lfo_amount != 0.0 {
            for op in 0..OPERATORS {
                if settings.lfo.selected(op) {
                    let _ = matrix.push_route(VectorModRoute {
                        source: VectorModSource::SlotLfo1,
                        target: VectorModTarget::OscPitch(op as u8),
                        depth: lfo_amount,
                    });
                }
            }
            if settings.lfo_ext.dest_filter() {
                let _ = matrix.push_route(VectorModRoute {
                    source: VectorModSource::SlotLfo1,
                    target: VectorModTarget::FilterFrequency,
                    depth: lfo_amount,
                });
            }
        }
        // 3. In-device pitch envelope & filter envelope routes.
        if settings.pitch_env.enabled() && settings.pitch_env.amount() != 0.0 {
            let depth = settings.pitch_env.amount();
            for op in 0..OPERATORS {
                if settings.pitch_env.dest_operator(op) {
                    let _ = matrix.push_route(VectorModRoute {
                        source: VectorModSource::PitchEnv,
                        target: VectorModTarget::OscPitch(op as u8),
                        depth,
                    });
                }
            }
            if settings.pitch_env.dest_lfo() {
                let _ = matrix.push_route(VectorModRoute {
                    source: VectorModSource::PitchEnv,
                    target: VectorModTarget::LfoRate,
                    depth,
                });
            }
        }
        if settings.filter_env.amount() != 0.0 {
            let _ = matrix.push_route(VectorModRoute {
                source: VectorModSource::FilterEnv,
                target: VectorModTarget::FilterFrequency,
                depth: settings.filter_env.amount(),
            });
        }
        // 4. Controller destination slots (velocity, key, aftertouch, pitch bend, mod wheel)
        //    including fixed key -> time and pitch bend -> pitch assignments.
        let expr_sources = [
            VectorModSource::Velocity,
            VectorModSource::Key,
            VectorModSource::Aftertouch,
            VectorModSource::PitchBend,
            VectorModSource::ModWheel,
        ];
        for (row, source) in expr_sources.into_iter().enumerate() {
            for slot in 0..2 {
                let idx = row * 4 + slot * 2;
                let amount = f32::from_bits(settings.modulation.0[idx + 1]);
                if amount == 0.0 {
                    continue;
                }
                let dest_code = match (row, slot) {
                    (1, 1) => 13,
                    (3, 1) => 12,
                    _ => settings.modulation.0[idx],
                };
                if let Some(target) = controller_destination_target(dest_code) {
                    let _ = matrix.push_route(VectorModRoute {
                        source,
                        target,
                        depth: amount,
                    });
                }
            }
        }
        // 5. level<vel (74..=77) and osc<vel (358 + op*8) -> velocity mappings.
        for op in 0..OPERATORS {
            let vel_level = settings.amplitude_velocity[op];
            if vel_level != 0.0 {
                let _ = matrix.push_route(VectorModRoute {
                    source: VectorModSource::Velocity,
                    target: VectorModTarget::OscVelocityLevel(op as u8),
                    depth: vel_level * 100.0,
                });
            }
            let osc_vel = f32::from_bits(settings.companion.words[op][1]);
            if osc_vel != 0.0 {
                let _ = matrix.push_route(VectorModRoute {
                    source: VectorModSource::Velocity,
                    target: VectorModTarget::OscVelocityPitch(op as u8),
                    depth: osc_vel * 100.0,
                });
            }
        }
        // 6. pan<key -> Key -> Pan, pan<rnd -> NoteRandom -> Pan.
        if settings.global.key != 0.0 {
            let _ = matrix.push_route(VectorModRoute {
                source: VectorModSource::Key,
                target: VectorModTarget::Pan,
                depth: settings.global.key,
            });
        }
        if settings.global.random != 0.0 {
            let _ = matrix.push_route(VectorModRoute {
                source: VectorModSource::NoteRandom,
                target: VectorModTarget::Pan,
                depth: settings.global.random,
            });
        }
        matrix
    }

    pub(in super::super::super) fn append(&self, out: &mut Vec<u8>) {
        let mut flags = 0_u32;
        if self.quality_upgraded_from_legacy {
            flags |= FLAG_QUALITY_UPGRADED;
        }
        if self.migrated_fixed_slots {
            flags |= FLAG_MIGRATED_FIXED_SLOTS;
        }
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&u32::from(self.len).to_le_bytes());
        for route in self.routes() {
            let (target_tag, target_idx) = route.target.encode();
            out.push(route.source as u8);
            out.push(target_tag);
            out.push(target_idx);
            out.push(0);
            out.extend_from_slice(&route.depth.to_le_bytes());
        }
        let padding = (MAX_ROUTES - usize::from(self.len)) * ROUTE_BYTES;
        out.extend(std::iter::repeat_n(0_u8, padding));
    }

    pub(in super::super::super) fn decode(bytes: &[u8]) -> Result<Self, DeviceContractError> {
        if bytes.len() != BYTES {
            return Err(DeviceContractError::MalformedState);
        }
        let flags = u32::from_le_bytes(
            bytes[0..4]
                .try_into()
                .map_err(|_| DeviceContractError::MalformedState)?,
        );
        if (flags & !(FLAG_QUALITY_UPGRADED | FLAG_MIGRATED_FIXED_SLOTS)) != 0 {
            return Err(DeviceContractError::MalformedState);
        }
        let count = u32::from_le_bytes(
            bytes[4..8]
                .try_into()
                .map_err(|_| DeviceContractError::MalformedState)?,
        ) as usize;
        if count > MAX_ROUTES {
            return Err(DeviceContractError::MalformedState);
        }
        let used_end = HEADER_BYTES + count * ROUTE_BYTES;
        if bytes[used_end..].iter().any(|&b| b != 0) {
            return Err(DeviceContractError::MalformedState);
        }
        let mut matrix = Self {
            quality_upgraded_from_legacy: (flags & FLAG_QUALITY_UPGRADED) != 0,
            migrated_fixed_slots: (flags & FLAG_MIGRATED_FIXED_SLOTS) != 0,
            len: 0,
            routes: [EMPTY_ROUTE; MAX_ROUTES],
        };
        for chunk in bytes[HEADER_BYTES..used_end].chunks_exact(ROUTE_BYTES) {
            if chunk[3] != 0 {
                return Err(DeviceContractError::MalformedState);
            }
            let source = VectorModSource::from_tag(chunk[0])?;
            let target = VectorModTarget::decode(chunk[1], chunk[2])?;
            let depth = f32::from_le_bytes(
                chunk[4..8]
                    .try_into()
                    .map_err(|_| DeviceContractError::MalformedState)?,
            );
            matrix
                .push_route(VectorModRoute {
                    source,
                    target,
                    depth,
                })
                .map_err(|_| DeviceContractError::MalformedState)?;
        }
        Ok(matrix)
    }
}

fn controller_destination_target(code: u32) -> Option<VectorModTarget> {
    match code {
        1 => Some(VectorModTarget::OscLevel(0)),
        2 => Some(VectorModTarget::OscLevel(1)),
        3 => Some(VectorModTarget::OscLevel(2)),
        4 => Some(VectorModTarget::OscLevel(3)),
        5 => Some(VectorModTarget::FilterFrequency),
        6 => Some(VectorModTarget::FilterResonance),
        7 => Some(VectorModTarget::FilterMorph),
        8 => Some(VectorModTarget::LfoRate),
        9 => Some(VectorModTarget::LfoAmount),
        10 => Some(VectorModTarget::Volume),
        11 => Some(VectorModTarget::Pan),
        12 => Some(VectorModTarget::GlobalPitch),
        13 => Some(VectorModTarget::Time),
        _ => None,
    }
}

/// Translation of Vector's LFO settings into the shared `hex.modulator.lfo`
/// library slot format, recording any extended Vector LFO features whose
/// per-voice evaluation remains owned by Vector's runtime.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LfoSlotMigration {
    pub slot_state: NativeDeviceState,
    pub exact_slot_parity: bool,
    pub notes: &'static str,
}

pub fn migrate_lfo_to_shared_slot(
    settings: &OperatorSettings,
) -> Result<LfoSlotMigration, DeviceContractError> {
    use crate::modulation::lfo as shared_lfo;
    let waveform_choice = match settings.lfo.read(parameter::LFO_WAVEFORM) {
        Some(ParameterValue::Choice(choice)) => choice,
        _ => 0,
    };
    let (waveform, waveform_exact) = match waveform_choice {
        0 => (shared_lfo::Waveform::Sine, true),
        1 => (shared_lfo::Waveform::Triangle, true),
        2 => (shared_lfo::Waveform::RisingRamp, true),
        3 => (shared_lfo::Waveform::Square, true),
        _ => (shared_lfo::Waveform::Sine, false),
    };
    // Match Vector's DSP precedence (`non_uniform.rs`): `is_high()` overrides
    // `sync()` and multiplies the rate by 100.0 (clamped at 0.45 * sample_rate).
    // Bound migrated Hertz by the minimum device rate ceiling so every encoded
    // shared LFO state prepares cleanly at all supported sample rates.
    let max_safe_hz = 0.45 * f64::from(hex_lattice_contract::MIN_DEVICE_SAMPLE_RATE);
    let (rate, rate_clamped) = if settings.lfo_ext.is_high() {
        let hz = (settings.lfo.rate() * 100.0).max(0.01);
        let clamped = hz > max_safe_hz;
        (shared_lfo::Rate::Hertz(hz.min(max_safe_hz)), clamped)
    } else if settings.lfo.sync() || settings.lfo_ext.is_sync() {
        (shared_lfo::Rate::BeatsPerCycle(settings.lfo.beats()), false)
    } else {
        (
            shared_lfo::Rate::Hertz(settings.lfo.rate().max(0.01)),
            false,
        )
    };
    let slot_state = shared_lfo::Settings {
        rate,
        phase: 0.0,
        waveform,
        ..Default::default()
    }
    .encode()?;
    let has_per_voice_extras = settings.lfo.retrigger()
        || settings.lfo_ext.rate_key() != 0.0
        || settings.lfo_ext.amount_vel() != 0.0
        || settings.lfo_ext.env_enabled();
    let (exact_slot_parity, notes) = if !waveform_exact {
        (
            false,
            "extended operator lfo waveform (sample-and-hold, saw down or noise) remains evaluated per voice in vector",
        )
    } else if rate_clamped {
        (
            false,
            "high-range operator lfo frequency exceeds the minimum-rate shared lfo bound and remains evaluated per voice in vector",
        )
    } else if has_per_voice_extras {
        (
            false,
            "per-voice lfo retrigger, rate<key, amount<vel or lfo envelope remains evaluated per voice in vector",
        )
    } else {
        (true, "exact shared lfo slot parity")
    };
    Ok(LfoSlotMigration {
        slot_state,
        exact_slot_parity,
        notes,
    })
}

/// Inspect the canonical FM `osc -> pitch` routing summary of a Vector state.
pub fn operator_fm_summary(
    state: &NativeDeviceState,
) -> Result<OperatorFmSummary, DeviceContractError> {
    let settings = OperatorSettings::from_state(state)?;
    let matrix = std::array::from_fn(|src| {
        std::array::from_fn(|dst| settings.fields[12 + src * OPERATORS + dst])
    });
    let carriers = std::array::from_fn(|op| settings.fields[28 + op] > 0.0);
    let choice = algorithms::choice(&settings.fields[12..32]);
    Ok(OperatorFmSummary {
        matrix,
        carriers,
        algorithm_choice: (choice > 0).then_some(choice),
    })
}

/// Check whether adding/activating an FM edge `source -> target` is valid (acyclic, non-self).
pub fn operator_can_map_fm_edge(
    state: &NativeDeviceState,
    source: usize,
    target: usize,
) -> Result<(), VectorModError> {
    let settings =
        OperatorSettings::from_state(state).map_err(|_| VectorModError::InvalidOperatorIndex)?;
    if source >= OPERATORS || target >= OPERATORS {
        return Err(VectorModError::InvalidOperatorIndex);
    }
    if source == target {
        return Err(VectorModError::SelfModulationUseFeedback);
    }
    let Some(src) = VectorModSource::osc(source) else {
        return Err(VectorModError::InvalidOperatorIndex);
    };
    // Removing an already-active edge is always valid; otherwise check cycle freedom.
    if settings.fields[12 + source * OPERATORS + target] != 0.0 {
        return Ok(());
    }
    check_route_eligibility(
        src,
        VectorModTarget::OscPitch(target as u8),
        DEFAULT_FM_DEPTH_TURNS,
        settings.mod_matrix.routes(),
    )
}

fn apply_fm_edge_turns(
    state: &NativeDeviceState,
    source: usize,
    target: usize,
    turns: f32,
) -> Result<NativeDeviceState, VectorModError> {
    let mut settings =
        OperatorSettings::from_state(state).map_err(|_| VectorModError::InvalidOperatorIndex)?;
    if source >= OPERATORS || target >= OPERATORS {
        return Err(VectorModError::InvalidOperatorIndex);
    }
    if source == target {
        return Err(VectorModError::SelfModulationUseFeedback);
    }
    if !turns.is_finite()
        || !(-MAX_MOD_MODE_FM_DEPTH_TURNS..=MAX_MOD_MODE_FM_DEPTH_TURNS).contains(&turns)
    {
        return Err(VectorModError::NonFiniteOrOutOfRangeDepth);
    }
    let existing = settings.fields[12 + source * OPERATORS + target];
    if turns != 0.0 && existing == 0.0 {
        let Some(src) = VectorModSource::osc(source) else {
            return Err(VectorModError::InvalidOperatorIndex);
        };
        check_route_eligibility(
            src,
            VectorModTarget::OscPitch(target as u8),
            turns,
            settings.mod_matrix.routes(),
        )?;
    }
    settings.global.active = true;
    settings.fields[12 + source * OPERATORS + target] = turns;
    // Derive carrier membership strictly from outgoing FM edges:
    // an oscillator that modulates nothing is a carrier (heard).
    for op in 0..OPERATORS {
        let modulates_any = (0..OPERATORS)
            .any(|dst| dst != op && settings.fields[12 + op * OPERATORS + dst] != 0.0);
        settings.fields[28 + op] = if modulates_any { 0.0 } else { 1.0 };
    }
    // Validate the resulting DAG through fm::Routing before serializing.
    settings
        .kernel_parts()
        .map_err(|_| VectorModError::AudioRateCycleDetected)?;
    settings
        .to_state()
        .map_err(|_| VectorModError::AudioRateCycleDetected)
}

/// Toggle an FM `source -> target` mapping between off (`0.0`) and the catalog
/// `0.25`-turn depth in one canonical validated state transition.
pub fn operator_toggle_fm_edge(
    state: &NativeDeviceState,
    source: usize,
    target: usize,
) -> Result<NativeDeviceState, VectorModError> {
    let settings =
        OperatorSettings::from_state(state).map_err(|_| VectorModError::InvalidOperatorIndex)?;
    if source >= OPERATORS || target >= OPERATORS {
        return Err(VectorModError::InvalidOperatorIndex);
    }
    if source == target {
        return Err(VectorModError::SelfModulationUseFeedback);
    }
    let next_turns = if settings.fields[12 + source * OPERATORS + target] != 0.0 {
        0.0
    } else {
        DEFAULT_FM_DEPTH_TURNS
    };
    apply_fm_edge_turns(state, source, target, next_turns)
}

/// Set an FM `source -> target` mapping depth from a normalized mod-mode depth
/// (`-1.0..=1.0`, where `0.0` removes the edge and `+0.25` = `0.25` turns).
pub fn operator_set_fm_edge_depth(
    state: &NativeDeviceState,
    source: usize,
    target: usize,
    depth_norm: f32,
) -> Result<NativeDeviceState, VectorModError> {
    let turns = fm_depth_turns_from_mod_depth(depth_norm)?;
    apply_fm_edge_turns(state, source, target, turns)
}

/// True when `state` is a Vector (`hex.instrument.operator`) state that either
/// had `interpolation` or `antialias` disabled prior to v26, or was migrated
/// from such a state and carries the retired-quality-upgrade record.
pub fn operator_state_requires_quality_upgrade_warning(state: &NativeDeviceState) -> bool {
    if state.type_id() != OPERATOR_TYPE_ID {
        return false;
    }
    let Ok(settings) = OperatorSettings::from_state(state) else {
        return false;
    };
    if state.state_version() < MOD_MATRIX_STATE_VERSION {
        !settings.global.interpolation || !settings.global.antialias
    } else {
        settings.mod_matrix.quality_upgraded_from_legacy
    }
}
