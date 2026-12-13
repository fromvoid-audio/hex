//! Bounded native Drum Rack for one retained native source.
//!
//! Routes a single host MIDI event stream (`NativeInstrumentEvent` with stable
//! `occurrence_id`s, paired note-offs, MPE, and shared controller events) across
//! up to `DRUM_RACK_MAX_PADS` independent native pad instruments (including
//! sample-backed `Sampler` pads) prepared through the existing
//! `NativeInstrumentRegistry` and host `DeviceResources` custody.
//!
//! # Contract & Semantics
//! - **Pad identity & mapping**: Each pad owns a unique non-zero `pad_id`,
//!   unique non-zero `device_id`, bounded non-empty display `name`, unique
//!   incoming `receive_note` (`0..=127`), outgoing `play_note` (`0..=127`),
//!   optional `choke_group` (`1..=DRUM_RACK_MAX_CHOKE_GROUPS`), linear `gain`,
//!   `muted` flag, and optional child `NativeDeviceState`.
//! - **Same-pitch overlap**: Overlapping `NoteOn`s on the same `receive_note`
//!   carry distinct `occurrence_id`s and route independently to the matched pad;
//!   each `NoteOff` targets only its matching `occurrence_id`.
//! - **Choke groups**: When a pad in choke group `g` receives a `NoteOn`, every
//!   currently held occurrence on *other* active pads in the same choke group `g`
//!   receives an immediate `NoteOff` at the exact same `frame_offset`. Its
//!   routed entry is marked released so a subsequent clip `NoteOff` never
//!   produces an orphaned note-off or stuck note.
//! - **Empty / muted / unmapped pads**: `NoteOn` for an unmapped pitch, empty
//!   pad, or muted pad is ignored; its paired `NoteOff` is ignored cleanly.
//! - **Velocity**: Incoming `velocity` is preserved verbatim to the matched pad.
//! - **Asset custody**: Child `DeviceAssetReference`s are aggregated onto the
//!   outer Drum Rack `NativeDeviceState` with deterministic non-zero outer
//!   `DeviceAssetSlot`s (`1..=N`) and remapped back to each pad's original child
//!   slots through a zero-allocation stack `DeviceResources` view. No parallel
//!   sample storage owner is created; missing assets fail preparation with
//!   `DeviceContractError::AssetResourcesUnavailable`.
//! - **Nesting**: Nested Drum Racks and Instrument Racks are refused explicitly
//!   (`UnsupportedProcessingClass`).
//! - **Real-time safety**: All child runtimes, delay rings, and event scratch
//!   buffers are allocated on control. Callback processing performs zero heap
//!   allocations, locks, I/O, or final drops.

mod analytic;
mod definition;
mod delay;
mod effects;
pub use effects::validate_pad_effect;
mod multi_output;
mod runtime;
mod signals;
pub use signals::PadSignals;
mod spec;
#[cfg(test)]
mod tests;

use definition::DrumRackAssetBindings;
pub use definition::{DrumRackDefinition, PreparedDrumRackMultiOutput};
pub use runtime::DrumRackRuntime;

use crate::{
    DevicePreparationContext, DeviceResourceView, DeviceResources,
    InstrumentHistoryRetargetPreparation, MAX_MAIN_PASS_DELAY_FRAMES, MutableInstrumentRuntime,
    NativeInstrumentClock, NativeInstrumentDefinition, NativeInstrumentEvent,
    NativeInstrumentOccurrenceGain, NativeInstrumentRegistry, NativeInstrumentRuntimeError,
    NativeInstrumentRuntimeLimits, OffsetClock, PreparedAnalyticNote,
    PreparedInstrumentHistoryRetarget, PreparedMutableInstrumentRuntime, PreparedNativeInstrument,
    StereoFrame, instrument_rack::INSTRUMENT_RACK_TYPE_ID, multi_output::MAX_NATIVE_OUTPUT_PORTS,
    multi_output::MultiOutputInstrumentRuntime, multi_output::NativeOutputChannelLayout,
    multi_output::NativeOutputPortDescriptor, multi_output::NativeOutputPortId,
};
use hex_lattice_contract::{
    DeviceAssetKey, DeviceAssetReference, DeviceAssetSlot, DeviceContractError, DeviceTypeId,
    MAX_DEVICE_ASSET_REFERENCES, NativeDeviceMetadata, NativeDeviceState, ParameterDescriptor,
    ParameterId, ParameterKind, ParameterPresentation, ParameterValue,
};
use std::{
    any::Any,
    num::{NonZeroU8, NonZeroU64},
    sync::Arc,
};

/// Reserved native instrument type ID for a bounded Drum Rack.
pub use hex_lattice_contract::DRUM_RACK_TYPE_ID;
/// Prior v1 wire format (single main output per pad) migrated cleanly to v2.
pub const DRUM_RACK_STATE_VERSION_V1: u32 = 1;
/// v2 introduced output ports. v3 preserves the same fields, lifting the
/// historical sixteen-slot admission bound to the complete MIDI note range.
pub const DRUM_RACK_STATE_VERSION_V2: u32 = 2;
pub const DRUM_RACK_STATE_VERSION_V3: u32 = 3;
/// v4 adds per-pad solo and a palette index. Older pads start uncoloured and unsoloed.
pub const DRUM_RACK_STATE_VERSION_V4: u32 = 4;
/// Version 5 appends an ordered stereo effect chain to each pad.
pub const DRUM_RACK_STATE_VERSION: u32 = 5;
pub const MAX_PAD_EFFECTS: usize = 8;
pub const DRUM_RACK_RUNTIME_VERSION: u32 = 2;
pub const DRUM_RACK_MAX_PADS: usize = 128;
pub const DRUM_RACK_MAX_CHOKE_GROUPS: u8 = 16;
pub const DRUM_RACK_MAX_PAD_NAME_BYTES: usize = 48;
pub const DRUM_RACK_MAX_PAD_GAIN: f32 = 4.0;
pub const DRUM_RACK_MAX_COMPENSATION_DELAY_FRAMES: u32 = MAX_MAIN_PASS_DELAY_FRAMES;
pub const DRUM_RACK_MAX_EVENTS_PER_BLOCK: usize = 259;
pub const DRUM_RACK_MAX_ACTIVE_OCCURRENCES: usize = 64;
const DRUM_RACK_CHUNK_FRAMES: usize = 256;
const DRUM_RACK_STATE_MAGIC: &[u8; 4] = b"HXDR";

pub const PARAM_DRUM_RACK_GAIN: ParameterId = ParameterId::from_static(1);

const DESCRIPTORS: [ParameterDescriptor; 1] = [ParameterDescriptor {
    id: PARAM_DRUM_RACK_GAIN,
    label: hex_lattice_contract::ParameterLabel::from_static("drum rack gain"),
    kind: ParameterKind::Float {
        min: 0.0,
        max: DRUM_RACK_MAX_PAD_GAIN,
        unit: None,
    },
    default: ParameterValue::Float(1.0),
    presentation: ParameterPresentation::Linear,
}];

/// One stereo insert after the pad instrument.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PadEffect {
    /// Local to a single pad, retained across parameter edits and moves.
    pub id: NonZeroU8,
    pub bypassed: bool,
    pub state: NativeDeviceState,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DrumRackPadSpec {
    pub pad_id: NonZeroU64,
    pub device_id: NonZeroU64,
    pub name: String,
    pub receive_note: u8,
    pub play_note: u8,
    pub choke_group: Option<NonZeroU8>,
    pub gain: f32,
    pub muted: bool,
    pub soloed: bool,
    pub color: u8,
    /// Explicit native output port (`MAIN_STEREO` or `AUX_STEREO`).
    pub output_port: NativeOutputPortId,
    /// `None` represents an empty or cleared pad slot.
    pub state: Option<NativeDeviceState>,
    pub effects: Vec<PadEffect>,
}

/// Authored specification for a bounded Drum Rack.
#[derive(Clone, Debug, PartialEq)]
pub struct DrumRackSpec {
    pub rack_id: NonZeroU64,
    pub gain: f32,
    pub pads: Vec<DrumRackPadSpec>,
}
