//! Registered native wavetable instrument (`hex.instrument.wavetable`).
//!
//! Original bounded wavetable instrument built on top of `#3481`'s
//! `PreparedWavetableSource` and `hex_lattice`'s borrowed-resource host lease
//! contract. Exposes one finite `table position` control (`0.0..=1.0`),
//! linear/cubic-Hermite interpolation, linear attack/release envelope,
//! bounded polyphony with oldest-releasing voice stealing, and exact host
//! resource identity verification.
//!
//! # Ownership & Supported Persisted Schemas
//! - All imported PCM and source leases stay exclusively with the host
//!   (`ResidentDeviceAssets` / `PreparedDeviceResources`). The opaque
//!   `NativeDeviceState` payload stores only scalar settings and binds its
//!   asset slot via `NativeDeviceState::asset_references()`.
//! - `PreparedWavetableInstrumentRuntime` and `WavetableInstrumentRuntime`
//!   are 100% inline fixed storage with zero heap children.
//! - **Supported persisted state versions:**
//!   - **v1 (`HWT1`, 28 bytes):** unbound remains silent, bound retains the original slot.
//!   - **v2 (28 bytes, current):** HWT2 retains v1 semantics. HWF2 selects the
//!     immutable factory bank with no asset references.
//!   - Version 0 and versions > 2 are explicitly rejected (`UnsupportedStateVersion`).

mod bank;
mod definition;
mod runtime;
mod state;
mod tables;

pub use definition::{
    PreparedWavetableInstrumentRuntime, WAVETABLE_DEFINITION, WavetableDefinition,
};
pub use runtime::WavetableInstrumentRuntime;
pub use state::{
    ATTACK, DEFAULT_WAVETABLE_FRAME_SIZE, DEFAULT_WAVETABLE_VOICES, GAIN, INTERPOLATION,
    MAX_WAVETABLE_EVENTS, MAX_WAVETABLE_VOICES, RELEASE, TABLE_POSITION, VOICE_LIMIT,
    WAVETABLE_STATE_VERSION, WAVETABLE_TYPE_ID, WavetableSource, WavetableState,
};

#[cfg(test)]
mod tests;
