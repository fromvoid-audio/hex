//! Registered native wavetable instrument (`hex.instrument.wavetable`).
//!
//! Original bounded wavetable instrument built on top of `#3481`'s
//! `PreparedWavetableSource` and `hex_lattice`'s borrowed-resource host lease
//! contract. Exposes two independently scanned and warped oscillators,
//! a centered sub, original factory banks or shared borrowed PCM,
//! linear/cubic-Hermite interpolation, three looping envelopes, dual filters and a bipolar matrix,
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
//!   - **v2 (28 bytes):** HWT2 retains v1 semantics. HWF2 selects the
//!     immutable factory bank with no asset references.
//!   - **v3 (68 bytes):** HWF3 and HWT3 append ten mix scalars. Older
//!     states retain unity A, centered tuning, muted B and muted sub.
//!   - **v4 (92 bytes):** HWF4 and HWT4 append two bank choices and
//!     two warp mode/depth pairs. Earlier patches retain basic shapes and no warp.
//!   - **v5 (140 bytes):** HWF5/HWT5 add two filters, routing and link.
//!     Both stages default to bypass when migrating earlier patches.
//!   - **v6 (212 bytes):** HWF6/HWT6 add ADSR, contours and signed depths.
//!     Earlier patches retain linear attack/release, unity sustain and no motion.
//!   - **v7 (348 bytes):** HWF7/HWT7 append two LFOs and eight routes.
//!     All modulation routes start disconnected for earlier patches.
//!   - **v8 (372 bytes):** HWF8/HWT8 add mono, glide and stereo stacks.
//!     Earlier patches retain polyphonic single-oscillator-pair playback.
//!   - **v9 (380 bytes, current):** HWF9/HWT9 preserve earlier source semantics.
//!     HWS9 scans a borrowed sample, with factory/smooth/raw routing per oscillator.
//!   - Version 0 and versions > 9 are explicitly rejected (`UnsupportedStateVersion`).

mod bank;
mod presets;
pub use presets::{preset_for, preset_names};
mod unison;
pub use unison::{Strand, stack};
mod envelope;
pub use envelope::Envelope;
mod filters;
pub use filters::Filter;
mod definition;
mod runtime;
mod state;
mod tables;

pub use definition::{
    PreparedWavetableInstrumentRuntime, WAVETABLE_DEFINITION, WavetableDefinition,
};
pub use runtime::{WavetableInstrumentRuntime, lfo_wave, supports_voice_modulation};
pub use state::{
    A_AMOUNT, A_BANK, A_COARSE, A_FINE, A_LEVEL, A_PAN, A_SOURCE, A_WARP, ATTACK, B_AMOUNT, B_BANK,
    B_COARSE, B_FINE, B_LEVEL, B_PAN, B_POSITION, B_SOURCE, B_WARP, DEFAULT_WAVETABLE_FRAME_SIZE,
    DEFAULT_WAVETABLE_VOICES, DETUNE, ENVELOPES, F1_CUTOFF, F1_DRIVE, F1_MODE, F1_RES, F1_SLOPE,
    F2_CUTOFF, F2_DRIVE, F2_MODE, F2_RES, F2_SLOPE, FILTER_DEPTH, GAIN, GLIDE, INTERPOLATION, LFOS,
    LINK, MAX_WAVETABLE_EVENTS, MAX_WAVETABLE_VOICES, OscillatorMix, RELEASE, ROUTES, ROUTING,
    SCAN_DEPTH, STACK_COUNT, SUB_LEVEL, TABLE_POSITION, UNISON, VOICE_LIMIT, VOICE_MODE,
    WAVETABLE_STATE_VERSION, WAVETABLE_TYPE_ID, WIDTH, WavetableSource, WavetableState,
};

#[cfg(test)]
mod tests;
