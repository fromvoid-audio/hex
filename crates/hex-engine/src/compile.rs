//! Control-side compilation of a canonical edit snapshot into offline playback.
//! This allocates and retains PCM references; it must never run in a callback.

mod effects;
mod entrypoints;
mod project;
mod source_instruments;
#[cfg(test)]
mod tests;

pub use crate::midi_compile::midi_events;
pub use effects::prepare_source_effect_suffix;
#[cfg(feature = "instrument-test-support")]
#[doc(hidden)]
pub use effects::test_retained_track_effect_alignment;
pub(crate) use effects::{
    CompiledEffectPlan, PreviousEffectChain, compile_device_effects,
    compile_device_effects_reusing_previous, compile_effect_devices,
    compile_effect_devices_reusing_previous, prepare_source_effect_recipes,
};
pub(crate) use entrypoints::{
    CompileOptions, PreparedAudioSourceRef, SourceBank, project_with_pitch_sources_and_effects,
    project_with_source_bank_and_instruments, resolve_prepared, resolve_resident,
};
pub use entrypoints::{
    PreparedAudioSource, project, project_with_instrument_registry, project_with_midi_preview,
    project_with_midi_preview_and_table, project_with_prepared_audio_sources,
    project_with_prepared_audio_sources_and_midi_preview_and_table,
    project_with_prepared_pitch_sources, project_with_registry,
};
#[cfg(test)]
pub(crate) use entrypoints::{
    project_with_midi_preview_and_table_and_instrument_registry, project_with_source_bank,
};
use project::compile_project_inner;
use source_instruments::prepare_foreign_instrument;
#[cfg(test)]
pub(crate) use source_instruments::prepare_source_instruments;
pub(crate) use source_instruments::{
    PreparedSourceInstruments, is_vst3_instrument, prepare_source_instruments_with_cache,
    validate_source_midi_roots,
};

use crate::Invalid;
use std::sync::OnceLock;

static BUILTIN_DEVICE_REGISTRY: OnceLock<hex_lattice::NativeDeviceRegistry<'static>> =
    OnceLock::new();
static BUILTIN_INSTRUMENT_REGISTRY: OnceLock<hex_lattice::NativeInstrumentRegistry<'static>> =
    OnceLock::new();

pub(crate) fn builtin_native_registry()
-> Result<&'static hex_lattice::NativeDeviceRegistry<'static>, Invalid> {
    if let Some(registry) = BUILTIN_DEVICE_REGISTRY.get() {
        return Ok(registry);
    }
    let created = hex_devices::native_registry()
        .map_err(|_| Invalid("invalid built-in native device registry"))?;
    let _ = BUILTIN_DEVICE_REGISTRY.set(created);
    BUILTIN_DEVICE_REGISTRY
        .get()
        .ok_or(Invalid("invalid built-in native device registry"))
}

pub(crate) fn builtin_native_instrument_registry()
-> Result<&'static hex_lattice::NativeInstrumentRegistry<'static>, Invalid> {
    if let Some(registry) = BUILTIN_INSTRUMENT_REGISTRY.get() {
        return Ok(registry);
    }
    let created = hex_devices::native_instrument_registry()
        .map_err(|_| Invalid("invalid built-in native instrument registry"))?;
    let _ = BUILTIN_INSTRUMENT_REGISTRY.set(created);
    BUILTIN_INSTRUMENT_REGISTRY
        .get()
        .ok_or(Invalid("invalid built-in native instrument registry"))
}
