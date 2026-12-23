//! Current authored sampler state. No historical-alpha format conversion,
//! embedded PCM, file paths or registry admission lives in this codec.
use super::*;
use hex_lattice_contract::{DeviceContractError as Error, DeviceTypeId, NativeDeviceState};

pub const TYPE_ID: DeviceTypeId = DeviceTypeId::from_static("hex.instrument.sampler");
/// Current (registry) state version. Supported saved versions (Pulse #3956):
/// - v1 (20 Oct 2026): a classic loop region existed only while looping; off
///   stored (0, 0). It migrates with the loop off and a dormant loop region
///   equal to the playback region, so it plays exactly as before.
/// - v2 (21 Oct 2026): the classic loop region is kept while the loop is off.
///   Its 96-byte prefix has no crossfade; it migrates with the crossfade off.
///   Its `empty` catalog marker migrates to the current empty marker.
/// - v3 (2 Nov 2026, Pulse #4088): the prefix grows to 104 bytes, appending
///   the authored loop crossfade (f64 source milliseconds) at offset 96.
/// - v4 (Pulse #15806): the prefix grows by [`v4::V4_EXTENSION_BYTES`] (208
///   bytes) to 312 bytes, appending filter/env, pitch env, mono/legato/glide,
///   choke, ping-pong loop, equal-power crossfade, cubic down-pitch, curved
///   amp ADSR + hold, source fade-in/out, LFO, Mod Wheel routing, and
///   `source_frames`.
///
/// Saved form: [`SamplerState::to_native`] and [`empty_state`] write the
/// oldest version that represents the state: [`COMPATIBLE_STATE_VERSION`] (v2)
/// when crossfade is off and all v4 settings are default, [`V3_STATE_VERSION`]
/// (v3) when crossfade is on and v4 settings are default, and [`V4_STATE_VERSION`]
/// (v4) only when any v4 setting is non-default. The project storage codec
/// gates fresh schemas (67 for v3, 158 for v4) on saved states. The registry
/// still migrates every saved version to [`STATE_VERSION`] in memory.
/// v5 appends one little-endian f64 (quarter notes) before slice offsets.
/// Earlier states migrate with sync off. Only synced states require schema 171.
/// v6 appends enabled, overlap count and three little-endian f64 values
/// (position fraction, window milliseconds, spread fraction). Older payloads
/// default to disabled grains and retain their original minimum saved schema.
pub const STATE_VERSION: u32 = 6;
pub const V5_STATE_VERSION: u32 = 5;
const PREFIX_V6: usize = PREFIX_V5 + 26;
pub const V4_STATE_VERSION: u32 = 4;
const PREFIX_V5: usize = PREFIX_V4 + 8;
/// Saved version for states with a loop crossfade and default v4 settings.
pub const V3_STATE_VERSION: u32 = 3;
/// Saved version for every state without a loop crossfade or v4 settings.
pub const COMPATIBLE_STATE_VERSION: u32 = 2;
pub const SOURCE_SLOT: u32 = 1;
const PREFIX_V4: usize = PREFIX_V3 + v4::V4_EXTENSION_BYTES;
const PREFIX_V3: usize = 104;
const PREFIX_V2: usize = 96;
const EMPTY: &[u8] = b"empty";

/// An explicit source-free catalog state, distinct from an unbound authored
/// source, in its saved (v2) form.
pub fn empty_state() -> Result<NativeDeviceState, Error> {
    NativeDeviceState::new(TYPE_ID, COMPATIBLE_STATE_VERSION, EMPTY.to_vec())
}
/// The registry-current (v3) empty marker; never needed in saved projects.
pub(super) fn current_empty_state() -> Result<NativeDeviceState, Error> {
    NativeDeviceState::new(TYPE_ID, STATE_VERSION, EMPTY.to_vec())
}
/// The saved form of any supported sampler state: v2 unless its crossfade is
/// on, keeping host gains and the source binding. Use it where a registry
/// (always v3) state enters a project, such as a new default instrument.
pub fn saved_form(state: &NativeDeviceState) -> Result<NativeDeviceState, Error> {
    if is_empty_state(state) {
        return empty_state()?.with_host_metadata_from(state);
    }
    SamplerState::from_native(state)?
        .to_native()?
        .with_host_metadata_from(state)
}
/// Host gains are ordinary metadata; no reference, altered marker or other
/// payload can masquerade as an empty sampler. Saved v2 and registry v3/v4
/// empty markers are all recognized.
pub fn is_empty_state(state: &NativeDeviceState) -> bool {
    state.type_id() == TYPE_ID
        && matches!(
            state.state_version(),
            COMPATIBLE_STATE_VERSION
                | V3_STATE_VERSION
                | V4_STATE_VERSION
                | V5_STATE_VERSION
                | STATE_VERSION
        )
        && state.payload() == EMPTY
        && state.asset_references().is_empty()
}
/// Conservative private-source classification: malformed sampler states still
/// enter the strict refusal path rather than silently becoming empty.
pub fn requires_source(state: &NativeDeviceState) -> bool {
    state.type_id() == TYPE_ID && !is_empty_state(state)
}

/// Prepare the actual authored configuration against a retained host inventory.
/// This returns scalar storage only; it is not a native root admission API.
pub fn prepare_runtime_on_control(
    state: &NativeDeviceState,
    context: &hex_lattice::DevicePreparationContext<'_>,
    max_events: usize,
) -> Result<PreparedSamplerRuntime, Error> {
    let authored = SamplerState::from_native(state)?;
    let reference = state
        .asset_references()
        .first()
        .ok_or(Error::AssetResourcesUnavailable)?;
    if context.resources.len() != 1 {
        return Err(Error::AssetResourcesUnavailable);
    }
    let view = context
        .resources
        .get(0)
        .ok_or(Error::AssetResourcesUnavailable)?;
    if view.slot != reference.slot || view.identity.asset != reference.asset {
        return Err(Error::AssetResourcesUnavailable);
    }
    let channels = match view.pcm {
        hex_lattice::DeviceResourcePcm::Mono(_) => SampleChannels::Mono,
        hex_lattice::DeviceResourcePcm::Stereo(_) => SampleChannels::Stereo,
    };
    authored.validate_loop_source_extent(view.pcm.frames())?;
    let shape = SampleShape::new(view.pcm.frames(), view.sample_rate, channels)
        .map_err(|_| Error::AssetResourcesUnavailable)?;
    let plan = PreparedSamplerPlan::new(shape, context.sample_rate, authored.settings())
        .map_err(|_| Error::InvalidParameterValue)?;
    // Reuse host-verified finite resident PCM on control edits; unverified
    // inventories still run a single bounded scan on control, never on audio.
    plan.bind_source_from_resources(context.resources, 0)
        .map_err(|_| Error::AssetResourcesUnavailable)?
        .prepare_runtime_on_control(usize::from(authored.voices), max_events, context.tuning)
        .map_err(|_| Error::InvalidParameterValue)
}

#[derive(Clone, Debug, PartialEq)]
pub enum AuthoredMode {
    Classic {
        loop_enabled: bool,
        loop_region: Region,
    },
    OneShot {
        gate: GateMode,
    },
    Slice {
        starts: Vec<usize>,
        base_note: u8,
        gate: GateMode,
    },
}

#[cfg(test)]
mod tests;
#[derive(Clone, Debug, PartialEq)]
pub struct SamplerState {
    pub region: Region,
    pub mode: AuthoredMode,
    pub reverse: bool,
    pub root_note: u8,
    pub transpose_semitones: f64,
    pub detune_cents: f64,
    pub gain: f64,
    pub pan: f64,
    pub velocity_amount: f64,
    pub envelope: Envelope,
    pub voices: u8,
    /// Classic loop seam crossfade, see [`Settings::loop_crossfade_ms`]. It is
    /// kept (dormant) in other modes, like the classic loop region.
    pub loop_crossfade_ms: f64,
    /// Sampler v4 DSP configuration; defaults preserve v2/v3 behavior and saved form.
    pub v4: v4::SamplerV4Config,
}
impl SamplerState {
    /// Start a new instrument in trigger mode. An immediate attack and full
    /// sustain preserve the original transient and tail, even for short notes.
    pub fn for_first_load(frames: usize) -> Result<Self, Error> {
        Ok(Self {
            mode: AuthoredMode::OneShot {
                gate: GateMode::Trigger,
            },
            envelope: super::envelope::FIRST_LOAD,
            ..Self::for_source_frames(frames)?
        })
    }

    /// Source replacement starts with the whole original source and no loop.
    /// The host performs the asset+state assignment as one canonical edit.
    pub fn for_source_frames(frames: usize) -> Result<Self, Error> {
        let state = Self {
            region: Region {
                start: 0,
                end: frames,
            },
            mode: AuthoredMode::Classic {
                loop_enabled: false,
                loop_region: Region {
                    start: 0,
                    end: frames,
                },
            },
            reverse: false,
            root_note: 60,
            transpose_semitones: 0.0,
            detune_cents: 0.0,
            gain: 1.0,
            pan: 0.0,
            velocity_amount: 1.0,
            envelope: Envelope::default(),
            voices: 16,
            loop_crossfade_ms: 0.0,
            v4: v4::SamplerV4Config::default(),
        };
        state.validate()?;
        Ok(state)
    }
    pub fn settings(&self) -> Settings<'_> {
        Settings {
            region: self.region,
            mode: match &self.mode {
                AuthoredMode::Classic {
                    loop_enabled,
                    loop_region,
                } => Mode::Classic {
                    loop_region: loop_enabled.then_some(*loop_region),
                },
                AuthoredMode::OneShot { gate } => Mode::OneShot { gate: *gate },
                AuthoredMode::Slice {
                    starts,
                    base_note,
                    gate,
                } => Mode::Slice {
                    starts,
                    base_note: *base_note,
                    gate: *gate,
                },
            },
            reverse: self.reverse,
            root_note: self.root_note,
            transpose_semitones: self.transpose_semitones,
            detune_cents: self.detune_cents,
            gain: self.gain,
            pan: self.pan,
            velocity_amount: self.velocity_amount,
            envelope: self.envelope,
            loop_crossfade_ms: self.loop_crossfade_ms,
            v4: self.v4,
        }
    }
    fn validate(&self) -> Result<(), Error> {
        if !(1..=MAX_SAMPLER_RUNTIME_VOICES as u8).contains(&self.voices) {
            return Err(Error::InvalidParameterValue);
        }
        self.v4.validate(self.region.end)?;
        self.validate_loop_source_extent(MAX_SAMPLE_FRAMES)?;
        PreparedSamplerPlan::new(
            SampleShape::new(MAX_SAMPLE_FRAMES, 48_000, SampleChannels::Stereo)
                .map_err(|_| Error::MalformedState)?,
            48_000,
            self.settings(),
        )
        .map_err(|_| Error::InvalidParameterValue)?;
        Ok(())
    }
    // Dormant loop coordinates still belong to the original PCM, even when
    // outside the currently trimmed playback region. They never grant custody.
    fn validate_loop_source_extent(&self, frames: usize) -> Result<(), Error> {
        if let AuthoredMode::Classic { loop_region, .. } = self.mode
            && !loop_region.valid(frames)
        {
            return Err(Error::InvalidParameterValue);
        }
        if self.v4.source_frames != 0 && self.v4.source_frames > frames {
            return Err(Error::InvalidParameterValue);
        }
        Ok(())
    }
    /// Saved form: v2 while crossfade is off and v4 settings are default, v3
    /// while crossfade is on and v4 settings are default, v4 for extended sound design and v5 for tempo sync.
    pub fn to_native(&self) -> Result<NativeDeviceState, Error> {
        if self.v4.grains != v4::Grains::default() {
            self.encode(STATE_VERSION)
        } else if self.v4.sync_beats != 0. {
            self.encode(V5_STATE_VERSION)
        } else if !self.v4.is_legacy_compatible() {
            self.encode(V4_STATE_VERSION)
        } else if self.loop_crossfade_ms != 0.0 {
            self.encode(V3_STATE_VERSION)
        } else {
            self.encode(COMPATIBLE_STATE_VERSION)
        }
    }
    /// Registry form: always the current version.
    pub(super) fn to_current_native(&self) -> Result<NativeDeviceState, Error> {
        self.encode(STATE_VERSION)
    }
    fn encode(&self, version: u32) -> Result<NativeDeviceState, Error> {
        self.validate()?;
        let prefix = match version {
            COMPATIBLE_STATE_VERSION => PREFIX_V2,
            V3_STATE_VERSION => PREFIX_V3,
            V4_STATE_VERSION => PREFIX_V4,
            V5_STATE_VERSION => PREFIX_V5,
            STATE_VERSION => PREFIX_V6,
            _ => return Err(Error::InvalidStateVersion),
        };
        let (mode, gate, loop_region, starts, base) = match &self.mode {
            AuthoredMode::Classic {
                loop_enabled,
                loop_region,
            } => (
                u8::from(*loop_enabled),
                GateMode::Gate,
                Some(*loop_region),
                &[][..],
                0,
            ),
            AuthoredMode::OneShot { gate } => (2, *gate, None, &[][..], 0),
            AuthoredMode::Slice {
                starts,
                base_note,
                gate,
            } => (3, *gate, None, starts.as_slice(), *base_note),
        };
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(prefix + starts.len() * 4)
            .map_err(|_| Error::StateTooLarge)?;
        bytes.extend_from_slice(&[
            mode,
            u8::from(gate == GateMode::Trigger),
            u8::from(self.reverse),
            self.root_note,
            self.voices,
            base,
        ]);
        bytes.extend_from_slice(&(starts.len() as u16).to_le_bytes());
        let loop_region = loop_region.unwrap_or(Region { start: 0, end: 0 });
        for value in [
            self.region.start,
            self.region.end,
            loop_region.start,
            loop_region.end,
        ] {
            bytes.extend_from_slice(&(value as u32).to_le_bytes());
        }
        for value in [
            self.transpose_semitones,
            self.detune_cents,
            self.gain,
            self.pan,
            self.velocity_amount,
            self.envelope.attack_seconds,
            self.envelope.decay_seconds,
            self.envelope.sustain,
            self.envelope.release_seconds,
        ] {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        if version >= V3_STATE_VERSION {
            bytes.extend_from_slice(&self.loop_crossfade_ms.to_le_bytes());
        }
        if version >= V4_STATE_VERSION {
            self.v4.encode(&mut bytes);
        }
        if version >= V5_STATE_VERSION {
            bytes.extend_from_slice(&self.v4.sync_beats.to_le_bytes());
        }
        if version == STATE_VERSION {
            let g = self.v4.grains;
            bytes.extend_from_slice(&[u8::from(g.enabled), g.density]);
            for value in [g.position, g.size_ms, g.spread] {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        for &start in starts {
            bytes.extend_from_slice(&(start as u32).to_le_bytes());
        }
        NativeDeviceState::new(TYPE_ID, version, bytes)
    }
    /// Preserve current host gains and the actual authored asset binding when
    /// patching settings. Loading/replacing assets is a separate explicit edit.
    pub fn replace_in(&self, original: &NativeDeviceState) -> Result<NativeDeviceState, Error> {
        Self::from_native(original)?;
        self.to_native()?.with_host_metadata_from(original)
    }
    pub fn from_native(state: &NativeDeviceState) -> Result<Self, Error> {
        if state.type_id() != TYPE_ID {
            return Err(Error::WrongDeviceType);
        }
        let version = state.state_version();
        let (legacy, prefix) = match version {
            1 => (true, PREFIX_V2),
            COMPATIBLE_STATE_VERSION => (false, PREFIX_V2),
            V3_STATE_VERSION => (false, PREFIX_V3),
            V4_STATE_VERSION => (false, PREFIX_V4),
            V5_STATE_VERSION => (false, PREFIX_V5),
            STATE_VERSION => (false, PREFIX_V6),
            _ => return Err(Error::InvalidStateVersion),
        };
        if state.asset_references().len() > 1
            || state
                .asset_references()
                .first()
                .is_some_and(|reference| reference.slot.value() != SOURCE_SLOT)
        {
            return Err(Error::MalformedState);
        }
        let bytes = state.payload();
        if bytes.len() < prefix || bytes.len() > prefix + MAX_SLICES * 4 {
            return Err(Error::MalformedState);
        }
        let count = u16::from_le_bytes([bytes[6], bytes[7]]) as usize;
        if bytes.len() != prefix + count * 4 || bytes[0] > 3 || bytes[1] > 1 || bytes[2] > 1 {
            return Err(Error::MalformedState);
        }
        let read_u32 = |offset| {
            u32::from_le_bytes([
                bytes[offset],
                bytes[offset + 1],
                bytes[offset + 2],
                bytes[offset + 3],
            ]) as usize
        };
        let region = Region {
            start: read_u32(8),
            end: read_u32(12),
        };
        let loop_region = Region {
            start: read_u32(16),
            end: read_u32(20),
        };
        let gate = if bytes[1] == 0 {
            GateMode::Gate
        } else {
            GateMode::Trigger
        };
        let unset = Region { start: 0, end: 0 };
        if (bytes[0] != 3 && (count != 0 || bytes[5] != 0))
            || (bytes[0] > 1 && loop_region != unset)
            || (bytes[0] <= 1 && gate != GateMode::Gate)
            // v1 stored loop coordinates only while a classic loop was on.
            || (legacy && bytes[0] == 0 && loop_region != unset)
        {
            return Err(Error::MalformedState);
        }
        let loop_region = if legacy && bytes[0] == 0 {
            region
        } else {
            loop_region
        };
        let mode = match bytes[0] {
            0 | 1 => AuthoredMode::Classic {
                loop_enabled: bytes[0] == 1,
                loop_region,
            },
            2 => AuthoredMode::OneShot { gate },
            _ => {
                let mut starts = Vec::new();
                starts
                    .try_reserve_exact(count)
                    .map_err(|_| Error::StateTooLarge)?;
                for index in 0..count {
                    starts.push(read_u32(prefix + index * 4));
                }
                AuthoredMode::Slice {
                    starts,
                    base_note: bytes[5],
                    gate,
                }
            }
        };
        // v1/v2 have no crossfade: the tenth value stays zero (off).
        let mut values = [0.0; 10];
        let stored = if version >= V3_STATE_VERSION { 10 } else { 9 };
        for (index, value) in values.iter_mut().take(stored).enumerate() {
            let offset = 24 + index * 8;
            let array: [u8; 8] = bytes[offset..offset + 8]
                .try_into()
                .map_err(|_| Error::MalformedState)?;
            *value = f64::from_le_bytes(array);
        }
        let mut v4 = if version >= V4_STATE_VERSION {
            v4::SamplerV4Config::decode(&bytes[PREFIX_V3..PREFIX_V4])?
        } else {
            v4::SamplerV4Config::default()
        };
        if version >= V5_STATE_VERSION {
            v4.sync_beats = f64::from_le_bytes(
                bytes[PREFIX_V4..PREFIX_V5]
                    .try_into()
                    .map_err(|_| Error::MalformedState)?,
            );
        }
        if version == STATE_VERSION {
            let data = &bytes[PREFIX_V5..PREFIX_V6];
            if data[0] > 1 {
                return Err(Error::MalformedState);
            }
            let number = |start: usize| -> Result<f64, Error> {
                Ok(f64::from_le_bytes(
                    data[start..start + 8]
                        .try_into()
                        .map_err(|_| Error::MalformedState)?,
                ))
            };
            v4.grains = v4::Grains {
                enabled: data[0] == 1,
                density: data[1],
                position: number(2)?,
                size_ms: number(10)?,
                spread: number(18)?,
            };
        }
        let result = Self {
            region,
            mode,
            reverse: bytes[2] == 1,
            root_note: bytes[3],
            voices: bytes[4],
            transpose_semitones: values[0],
            detune_cents: values[1],
            gain: values[2],
            pan: values[3],
            velocity_amount: values[4],
            envelope: Envelope {
                attack_seconds: values[5],
                decay_seconds: values[6],
                sustain: values[7],
                release_seconds: values[8],
            },
            loop_crossfade_ms: values[9],
            v4,
        };
        result.validate()?;
        Ok(result)
    }
}
