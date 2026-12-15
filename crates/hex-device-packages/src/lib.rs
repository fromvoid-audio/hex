//! # Purpose
//! Generic host adapters allowing installed `.hexdevice` C ABI v1 packages
//! (effects, instruments and MIDI processors) to execute through the ordinary `hex-lattice` /
//! `hex-engine` registry, preparation, and callback publication paths (`#2992`).
//!
//! # Dependencies
//! - `hex-device-abi`: excluded narrow FFI boundary owning native library loading and unloading
//!   and C vtable invocation.
//! - `hex-lattice` and `hex-lattice-contract`: neutral device metadata, parameter,
//!   resource, and runtime traits/contracts.
//!
//! # Does not own
//! - Built-in Rust DSP device algorithms (owned by `hex-devices`).
//! - On-disk package catalog admission, verification, or archive extraction (owned by `hex-storage`).
//! - Audio engine routing, scheduling, or callback orchestration (owned by `hex-engine` and `hex-audio`).
//!
//! # Ownership & Safety Contract
//! - All native library loading and unloading and C vtable calls stay inside the
//!   excluded `third_party/hex-device-abi` crate; this module contains zero
//!   `unsafe` code.
//! - Loading, descriptor negotiation, and instance creation happen strictly on
//!   control threads (never on Play or audio callbacks).
//! - Each prepared runtime holds an immutable `Arc`-backed [`PackageModule`]
//!   generation lease; destruction and `dlclose` occur only on control once
//!   every live instance has retired.
//! - Audio-callback processing uses fixed preallocated buffers (`512` stereo
//!   frames, `64` note/parameter events, `4096` state transfer bytes) with zero
//!   heap allocations or frees. Any C ABI fault or non-finite output silences
//!   the block rather than replaying stale audio.
//! - Canonical `NativeDeviceState` payloads wrap opaque device state with an
//!   exact [`PackageIdentityEnvelope`] (`publisher_id`, `type_id`, versions,
//!   `package_sha256`); mismatched or unresolved generations refuse
//!   nondestructively without modifying stored state.

use hex_device_abi::{BorrowedAbiPcm, BorrowedAbiResource, PackageInstance, PackageModule};
use hex_lattice::midi_processor::NativeMidiProcessorDefinition;
use hex_lattice::{
    DevicePreparationContext, DeviceResourcePcm, DeviceResources, InstrumentParameterRuntime,
    MutableInstrumentRuntime, NativeDeviceDefinition, NativeInstrumentClock,
    NativeInstrumentDefinition, NativeInstrumentEvent, NativeInstrumentExpression,
    NativeInstrumentOccurrenceGain, NativeInstrumentRuntimeError, NativeParameterAutomation,
    OutputTail, OwnedProcessorRuntime, PreparedAnalyticNote, PreparedMutableInstrumentRuntime,
    PreparedNativeInstrument, PreparedOwnedProcessorRuntime, PreparedProcessorFactory, StereoFrame,
    StereoMatrix,
};
use hex_lattice_contract::package_abi::{
    AbiDescriptor, AbiNoteEvent, AbiParamEvent, AbiParameterDescriptor, AbiResourceDescriptor,
    AbiStatus, CAP_BORROWED_RESOURCES, CAP_CHANNEL_EXPRESSION, CAP_NOTE_EXPRESSION,
    CAP_PARAMETER_EVENTS, CAP_STATE_PERSISTENCE, CAP_STEREO_SIDECHAIN, DEVICE_KIND_AUDIO_EFFECT,
    DEVICE_KIND_INSTRUMENT, NOTE_EVENT_ALL_NOTES_OFF, NOTE_EVENT_CC, NOTE_EVENT_CC_TIMBRE,
    NOTE_EVENT_CHANNEL_WIDE, NOTE_EVENT_OFF, NOTE_EVENT_ON, NOTE_EVENT_PITCH_BEND,
    NOTE_EVENT_PRESSURE, PACKAGE_ABI_MAX_FRAMES, PACKAGE_ABI_MAX_NOTE_EVENTS,
    PACKAGE_ABI_MAX_PARAM_EVENTS, PACKAGE_ABI_MAX_PARAMS, PACKAGE_ABI_MAX_STATE_BYTES,
    PackageIdentityEnvelope, RESOURCE_LAYOUT_MONO, RESOURCE_LAYOUT_STEREO_INTERLEAVED,
};
use hex_lattice_contract::{
    DeviceContractError, DeviceTypeId, MAX_DEVICE_ASSET_REFERENCES, NativeDeviceMetadata,
    NativeDeviceState, ParameterDescriptor, ParameterId, ParameterKind, ParameterLabel,
    ParameterPresentation, ParameterValue,
};
use std::any::Any;
use std::path::Path;
use std::sync::Arc;

const MAX_PACKAGE_VOICES: usize = hex_lattice_contract::package_abi::NOTE_SLOT_COUNT as usize;
const PARAM_TABLE_MAGIC: [u8; 4] = *b"HXPM";
const EMPTY_MONO_PCM: &[f32] = &[];

mod effect;
mod instrument;
mod midi;
mod shared;
mod unavailable;

pub use effect::InstalledPackageEffect;
pub use instrument::InstalledPackageInstrument;
pub use midi::InstalledPackageMidiProcessor;
pub use unavailable::{UnavailablePackageEffect, UnavailablePackageInstrument};

/// Neutral control-side load specification for one admitted installed package
/// module (`#3004`). Carries only verified catalog paths and identity digests —
/// zero hardcoded device types or static device switches.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstalledPackageLoadEntry {
    pub dylib_path: std::path::PathBuf,
    pub publisher_id: String,
    pub package_sha256: [u8; 32],
    pub device_kind: u32,
}

/// Control-loaded bank of admitted effects, instruments and MIDI processors.
/// Provides definition references for each ordinary Lattice registry.
pub struct InstalledPackageRuntimeBank {
    effects: Vec<InstalledPackageEffect>,
    instruments: Vec<InstalledPackageInstrument>,
    midi: Vec<InstalledPackageMidiProcessor>,
}

impl InstalledPackageRuntimeBank {
    /// Load all admitted catalog entries on control. Never call on audio callbacks.
    pub fn load_on_control(
        entries: &[InstalledPackageLoadEntry],
    ) -> Result<Self, DeviceContractError> {
        let mut effects = Vec::new();
        let mut instruments = Vec::new();
        let mut midi = Vec::new();
        for entry in entries {
            match entry.device_kind {
                DEVICE_KIND_AUDIO_EFFECT => {
                    effects.push(InstalledPackageEffect::load_on_control(
                        &entry.dylib_path,
                        entry.publisher_id.clone(),
                        entry.package_sha256,
                    )?);
                }
                DEVICE_KIND_INSTRUMENT => {
                    instruments.push(InstalledPackageInstrument::load_on_control(
                        &entry.dylib_path,
                        entry.publisher_id.clone(),
                        entry.package_sha256,
                    )?);
                }
                hex_lattice_contract::package_abi::DEVICE_KIND_MIDI_PROCESSOR => {
                    midi.push(InstalledPackageMidiProcessor::load_on_control(
                        &entry.dylib_path,
                        entry.publisher_id.clone(),
                        entry.package_sha256,
                    )?)
                }
                _ => return Err(DeviceContractError::WrongDeviceType),
            }
        }
        Ok(Self {
            effects,
            instruments,
            midi,
        })
    }

    pub fn effects(&self) -> &[InstalledPackageEffect] {
        &self.effects
    }

    pub fn instruments(&self) -> &[InstalledPackageInstrument] {
        &self.instruments
    }

    pub fn midi_processors(&self) -> &[InstalledPackageMidiProcessor] {
        &self.midi
    }
    pub fn midi_refs(&self) -> Vec<&dyn NativeMidiProcessorDefinition> {
        self.midi
            .iter()
            .map(|d| d as &dyn NativeMidiProcessorDefinition)
            .collect()
    }
    pub fn effect_refs(&self) -> Vec<&dyn NativeDeviceDefinition> {
        self.effects
            .iter()
            .map(|e| e as &dyn NativeDeviceDefinition)
            .collect()
    }

    pub fn instrument_refs(&self) -> Vec<&dyn NativeInstrumentDefinition> {
        self.instruments
            .iter()
            .map(|i| i as &dyn NativeInstrumentDefinition)
            .collect()
    }
}

#[cfg(test)]
mod tests;
